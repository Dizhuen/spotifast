//! Real-time safe LG webOS 3.5 SDL2 audio backend and `librespot` sink.
//!
//! Organized into focused submodules:
//! - [`ring_buffer`]: Lock-free SPSC PCM ring buffer with cache-line padding and Q15 scaling.
//! - [`envelopes`]: RT gain envelopes, transport fades, and post-DSP volume ramp.
//! - [`focus`]: Audio focus state machine, backpressure signaling, and Luna focus hook.
//! - [`tap`]: Lock-free visualizer audio tap.
//! - [`sdl_backend`]: Dynamic SDL2 audio FFI, spec validation, RT callback, and SDL handle.
//! - [`output`]: [`WebOsAudioOutput`] lifecycle, ring pacing, and telemetry.
//! - [`sink`]: `librespot` [`WebOsAudioSink`] with TPDF dithering, EQ, Auto-EQ, karaoke, and crossfade.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::platform::webos::crossfade::PHASE_IDLE;

pub mod envelopes;
pub mod focus;
pub mod output;
pub mod ring_buffer;
pub mod sdl_backend;
pub mod sink;
pub mod tap;
#[cfg(test)]
mod tests;

pub use envelopes::{RtAudioState, RtGainEnvelope, TransportFade};
pub use focus::{AudioFocusController, AudioFocusState, LunaAudioFocusHook, WebOsAudioFocusHook};
pub use output::WebOsAudioOutput;
pub use ring_buffer::AudioRingBuffer;
pub use sdl_backend::{
    AudioTelemetrySnapshot, NegotiatedAudioSpec, fade_frames_for_rate, fill_sdl_audio_stream,
    queue_ahead_samples_for, validate_obtained_spec,
};
pub use sink::{WebOsAudioSink, f32_to_s16, f32_to_s16_tpdf, parse_quantum_samples};
pub use tap::{AudioTap, is_visualizer_active, set_visualizer_active, shared_audio_tap};

pub use super::crossfade::{
    CROSSFADE_CUSHION_MS, CrossfadeCurve, CrossfadeTelemetry, CrossfadeUiPhase,
    DEFAULT_CROSSFADE_MS, MAX_CROSSFADE_MS, arm_crossfade_handoff, begin_crossfade_capture,
    cancel_crossfade, crossfade_curve, crossfade_ms, crossfade_progress, crossfade_smart_silence,
    crossfade_status_label, crossfade_telemetry, crossfade_telemetry_at_frame,
    crossfade_ui_snapshot, effective_cushion_ms, has_captured_crossfade_tail, is_crossfade_active,
    is_crossfade_capturing_or_ready, is_crossfade_tail_ready, set_crossfade_curve,
    set_crossfade_ms, set_crossfade_smart_silence,
};
pub use super::karaoke::{karaoke_enabled, set_karaoke_enabled};

/// Spotify / librespot native PCM sample rate.
pub const SOURCE_SAMPLE_RATE: u32 = 44_100;
pub const MIN_SOURCE_SAMPLE_RATE: u32 = 8_000;
pub const MAX_SOURCE_SAMPLE_RATE: u32 = 384_000;
/// LG webOS 3.5 PulseAudio/SDL2 native hardware output rate.
pub const WEBOS_SAMPLE_RATE: u32 = 48_000;
pub const WEBOS_CHANNELS: usize = 2;
pub const DEFAULT_BUFFER_SAMPLES: u16 = 1024;
pub const MIN_BUFFER_SAMPLES: u16 = 512;
pub const MAX_BUFFER_SAMPLES: u16 = 2048;

/// Default ring buffer capacity in interleaved `i16` samples (power of two).
pub const DEFAULT_RING_CAPACITY: usize = 524_288;
/// Target queue-ahead depth in milliseconds.
pub const QUEUE_AHEAD_MS: u64 = 200;
/// Target queue-ahead depth in interleaved `i16` samples at 48 kHz stereo.
pub const QUEUE_AHEAD_SAMPLES: usize = (WEBOS_SAMPLE_RATE as usize * WEBOS_CHANNELS * 200) / 1000;
/// Standard transport fade duration in milliseconds (pause/resume/seek).
pub const TRANSPORT_FADE_MS: u32 = 10;
/// Stop/track-change fade-out duration in milliseconds.
pub const STOP_FADE_MS: u32 = 20;
/// Post-DSP volume ramp duration in milliseconds.
pub const VOLUME_RAMP_MS: u32 = 30;
/// Transport fade duration in stereo frames at 48 kHz.
pub const TRANSPORT_FADE_FRAMES: usize =
    (WEBOS_SAMPLE_RATE as usize * TRANSPORT_FADE_MS as usize) / 1000;
/// Target ducking gain during transient audio-focus loss (-12 dB).
pub const DUCKING_GAIN: f32 = 0.25;
/// Ducking ramp duration in milliseconds.
pub const DUCKING_RAMP_MS: u32 = 15;
/// Default visualizer tap capacity in mono f32 samples.
pub const DEFAULT_TAP_CAPACITY: usize = 8_192;
/// Human-readable message when SDL2 audio cannot open any output device.
pub const NO_DEVICE: &str =
    "Unable to open LG webOS SDL2 audio device. Check TV audio output and PulseAudio status.";
/// Optional callback invoked when the audio device enters a fault/disconnected state.
pub type AudioErrorHook = Arc<dyn Fn(String) + Send + Sync>;

pub(crate) const BACKPRESSURE_MIN_WAIT_MS: u64 = 10;
pub(crate) const BACKPRESSURE_MAX_WAIT_MS: u64 = 45;
pub const TRACK_TRANSITION_FADE_IN_MS: u32 = 450;
pub(super) const BACKPRESSURE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);
pub(super) const FADE_OUT_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(35);
pub(super) const CALLBACK_JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(50);
pub(super) const SDL_INIT_AUDIO: u32 = 0x0000_0010;
pub(super) const AUDIO_S16LSB: u16 = 0x8010;
pub(super) const SDL_AUDIO_STOPPED: std::ffi::c_int = 0;
pub(super) const GAIN_SCALE: u32 = 1 << 24;

/// Consolidated lock-free runtime control & telemetry bus for an audio pipeline instance.
///
/// Production uses [`default_audio_bus()`]; tests can construct isolated instances via
/// [`AudioRuntimeBus::new()`] so parallel tests never contend on process-global atomics.
pub struct AudioRuntimeBus {
    pub(crate) ring_buffered_ms: AtomicU32,
    pub(crate) speaker_frame: AtomicU64,
    pub(crate) speaker_sample_rate: AtomicU32,
    pub(crate) sleep_peak_cap_bits: AtomicU32,
    pub(crate) sleep_fade_gain_bits: AtomicU32,
    pub(crate) track_transition_fade_ms: AtomicU32,
    pub(crate) visualizer_active: AtomicBool,
    pub(crate) karaoke_enabled: AtomicBool,
    pub(crate) crossfade_ms: AtomicU32,
    pub(crate) crossfade_curve: AtomicU8,
    pub(crate) crossfade_smart_silence: AtomicBool,
    pub(crate) crossfade_phase: AtomicU8,
    pub(crate) crossfade_seq: AtomicU64,
    pub(crate) crossfade_capture_seq: AtomicU64,
    pub(crate) crossfade_cancel_seq: AtomicU64,
    pub(crate) crossfade_progress_per_mille: AtomicU32,
    pub(crate) crossfade_tail_captured_samples: AtomicU32,
    pub(crate) crossfade_tail_sample_rate: AtomicU32,
    pub(crate) mix_start_speaker_frame: AtomicU64,
    pub(crate) mix_total_speaker_frames: AtomicU64,
    pub(crate) mix_speaker_sample_rate: AtomicU32,
    pub(crate) mix_generation: AtomicU64,
}

impl AudioRuntimeBus {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            ring_buffered_ms: AtomicU32::new(0),
            speaker_frame: AtomicU64::new(0),
            speaker_sample_rate: AtomicU32::new(WEBOS_SAMPLE_RATE),
            sleep_peak_cap_bits: AtomicU32::new(0),
            sleep_fade_gain_bits: AtomicU32::new(1.0_f32.to_bits()),
            track_transition_fade_ms: AtomicU32::new(450),
            visualizer_active: AtomicBool::new(false),
            karaoke_enabled: AtomicBool::new(false),
            crossfade_ms: AtomicU32::new(DEFAULT_CROSSFADE_MS),
            crossfade_curve: AtomicU8::new(CrossfadeCurve::EqualPower as u8),
            crossfade_smart_silence: AtomicBool::new(true),
            crossfade_phase: AtomicU8::new(PHASE_IDLE),
            crossfade_seq: AtomicU64::new(0),
            crossfade_capture_seq: AtomicU64::new(0),
            crossfade_cancel_seq: AtomicU64::new(0),
            crossfade_progress_per_mille: AtomicU32::new(0),
            crossfade_tail_captured_samples: AtomicU32::new(0),
            crossfade_tail_sample_rate: AtomicU32::new(WEBOS_SAMPLE_RATE),
            mix_start_speaker_frame: AtomicU64::new(0),
            mix_total_speaker_frames: AtomicU64::new(0),
            mix_speaker_sample_rate: AtomicU32::new(WEBOS_SAMPLE_RATE),
            mix_generation: AtomicU64::new(0),
        })
    }

    pub fn current_ring_buffered_ms(&self) -> u32 {
        self.ring_buffered_ms.load(Ordering::Relaxed)
    }

    pub fn current_speaker_frame(&self) -> u64 {
        self.speaker_frame.load(Ordering::Acquire)
    }

    pub fn current_speaker_sample_rate(&self) -> u32 {
        self.speaker_sample_rate.load(Ordering::Relaxed).max(1)
    }

    pub fn set_speaker_frame(&self, frame: u64, sample_rate: u32) {
        self.speaker_sample_rate
            .store(sample_rate.max(1), Ordering::Relaxed);
        self.speaker_frame.store(frame, Ordering::Release);
    }

    pub fn set_sleep_peak_cap(&self, enabled: bool, ceiling: f32) {
        let bits = if enabled {
            ceiling.clamp(0.05, 1.0).to_bits()
        } else {
            0
        };
        self.sleep_peak_cap_bits.store(bits, Ordering::Relaxed);
    }

    pub fn sleep_peak_cap(&self) -> Option<f32> {
        let bits = self.sleep_peak_cap_bits.load(Ordering::Relaxed);
        if bits == 0 {
            None
        } else {
            Some(f32::from_bits(bits))
        }
    }

    pub fn set_sleep_fade_gain(&self, gain: f32) {
        self.sleep_fade_gain_bits
            .store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn sleep_fade_gain(&self) -> f32 {
        f32::from_bits(self.sleep_fade_gain_bits.load(Ordering::Relaxed))
    }

    pub fn set_track_transition_fade_ms(&self, ms: u32) {
        self.track_transition_fade_ms
            .store(ms.min(2000), Ordering::Relaxed);
    }

    pub fn track_transition_fade_ms(&self) -> u32 {
        self.track_transition_fade_ms.load(Ordering::Relaxed)
    }

    pub fn set_karaoke_enabled(&self, enabled: bool) {
        self.karaoke_enabled.store(enabled, Ordering::Release);
    }

    pub fn karaoke_enabled(&self) -> bool {
        self.karaoke_enabled.load(Ordering::Acquire)
    }

    pub fn cancel_crossfade(&self) {
        super::crossfade::cancel_crossfade_on(self);
    }

    pub fn arm_crossfade_handoff(&self) {
        super::crossfade::arm_crossfade_handoff_on(self);
    }

    pub fn is_crossfade_capturing_or_ready(&self) -> bool {
        super::crossfade::is_crossfade_capturing_or_ready_on(self)
    }

    pub fn set_crossfade_ms(&self, ms: u32) {
        super::crossfade::set_crossfade_ms_on(self, ms);
    }

    pub fn begin_crossfade_capture(&self) {
        super::crossfade::begin_crossfade_capture_on(self);
    }

    pub fn is_crossfade_tail_ready(&self) -> bool {
        super::crossfade::is_crossfade_tail_ready_on(self)
    }

    pub fn is_crossfade_active(&self) -> bool {
        super::crossfade::is_crossfade_active_on(self)
    }

    pub fn crossfade_progress(&self) -> f32 {
        super::crossfade::crossfade_progress_on(self)
    }
}

/// Process-wide default [`AudioRuntimeBus`].
pub fn default_audio_bus() -> &'static Arc<AudioRuntimeBus> {
    static BUS: OnceLock<Arc<AudioRuntimeBus>> = OnceLock::new();
    BUS.get_or_init(AudioRuntimeBus::new)
}

pub fn current_ring_buffered_ms() -> u32 {
    default_audio_bus().current_ring_buffered_ms()
}

pub fn current_speaker_frame() -> u64 {
    default_audio_bus().current_speaker_frame()
}

pub fn current_speaker_sample_rate() -> u32 {
    default_audio_bus().current_speaker_sample_rate()
}

#[cfg(test)]
pub(crate) fn set_test_speaker_frame(frame: u64, sample_rate: u32) {
    default_audio_bus().set_speaker_frame(frame, sample_rate.max(8_000));
}

#[cfg(test)]
pub fn set_speaker_frame_for_test(frame: u64, sample_rate: u32) {
    default_audio_bus().set_speaker_frame(frame, sample_rate);
}

pub fn set_sleep_peak_cap(enabled: bool, ceiling: f32) {
    default_audio_bus().set_sleep_peak_cap(enabled, ceiling);
}

pub fn sleep_peak_cap() -> Option<f32> {
    default_audio_bus().sleep_peak_cap()
}

pub fn set_sleep_fade_gain(gain: f32) {
    default_audio_bus().set_sleep_fade_gain(gain);
}

pub fn sleep_fade_gain() -> f32 {
    default_audio_bus().sleep_fade_gain()
}

pub fn set_track_transition_fade_ms(ms: u32) {
    default_audio_bus().set_track_transition_fade_ms(ms);
}

pub fn track_transition_fade_ms() -> u32 {
    default_audio_bus().track_transition_fade_ms()
}
