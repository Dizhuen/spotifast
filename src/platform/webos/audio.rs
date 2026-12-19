//! LG webOS 3.5 audio output adapter over SDL2 Audio (`48 kHz`, `s16le`, stereo).
//!
//! Uses a lock-free SPSC ring buffer (`AudioRingBuffer`) with atomic epoch/generation
//! flushing between the `librespot` / local-file decoder thread and the real-time
//! SDL2 audio callback (`sdl_audio_callback`), resamples arbitrary source sample rates
//! (default 44.1 kHz) to the negotiated output rate (default 48 kHz) via
//! [`crate::resample::Resampler`], applies EQ and look-ahead limiting, taps post-EQ
//! audio into a wait-free [`AudioTap`], manages webOS audio focus and lifecycle
//! pause-on-minimize, and calls `SDL_PauseAudioDevice(dev, 1)` when paused to
//! guarantee 0% CPU usage.

use std::cell::UnsafeCell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use librespot_playback::audio_backend::{Sink, SinkError, SinkResult};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;

use crate::eq::{Processor as EqProcessor, SharedEq};
use crate::limiter::LimiterF32;
use crate::platform::webos::display;
use crate::platform::webos::local_files::UniversalResampler;

pub const SOURCE_SAMPLE_RATE: u32 = 44_100;
pub const MIN_SOURCE_SAMPLE_RATE: u32 = 8_000;
pub const MAX_SOURCE_SAMPLE_RATE: u32 = 384_000;
pub const WEBOS_SAMPLE_RATE: u32 = 48_000;
pub const WEBOS_CHANNELS: usize = 2;
pub const DEFAULT_BUFFER_SAMPLES: u16 = 1024;
pub const MIN_BUFFER_SAMPLES: u16 = 512;
pub const MAX_BUFFER_SAMPLES: u16 = 2048;

fn shared_audio_tap_ref() -> &'static Arc<AudioTap> {
    static SHARED_TAP: std::sync::OnceLock<Arc<AudioTap>> = std::sync::OnceLock::new();
    SHARED_TAP.get_or_init(AudioTap::new)
}

/// Global wait-free audio tap shared between the active `WebOsAudioSink` and
/// the pixel-art MilkDrop visualizer (zero mutex contention).
pub fn shared_audio_tap() -> Arc<AudioTap> {
    Arc::clone(shared_audio_tap_ref())
}

/// Gates `WebOsAudioSink` visualizer tap writes so zero atomic stores happen
/// while the fullscreen visualizer is closed.
static VISUALIZER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Enables or disables live PCM tapping into [`shared_audio_tap`] from `WebOsAudioSink`.
pub fn set_visualizer_active(active: bool) {
    VISUALIZER_ACTIVE.store(active, Ordering::Release);
}

/// Returns `true` when the visualizer is actively consuming [`shared_audio_tap`].
#[must_use]
pub fn is_visualizer_active() -> bool {
    VISUALIZER_ACTIVE.load(Ordering::Relaxed)
}

/// Default SPSC ring capacity in `i16` samples (`65_536` = 128 KB ≈ 682 ms at 48 kHz stereo).
pub const DEFAULT_RING_CAPACITY: usize = 524_288;

/// Target queue-ahead duration matching upstream `src/sink.rs` (`QUEUE_AHEAD = 200ms`).
pub const QUEUE_AHEAD_MS: u64 = 200;

/// Target queue-ahead threshold (~200 ms at 48 kHz stereo = `19_200` samples).
pub const QUEUE_AHEAD_SAMPLES: usize = (WEBOS_SAMPLE_RATE as usize * WEBOS_CHANNELS * 200) / 1000;

/// Default linear transport fade duration in milliseconds (10 ms click-free ramp).
pub const TRANSPORT_FADE_MS: u32 = 10;

/// Smooth fade-out duration in milliseconds for `stop()` and `user_pause()` (20 ms).
pub const STOP_FADE_MS: u32 = 20;

/// Smooth volume ramp duration in milliseconds (matches upstream `VOLUME_RAMP = 30 ms`).
pub const VOLUME_RAMP_MS: u32 = 30;

/// Linear transport fade duration (10 ms at 48 kHz = 480 stereo frames).
pub const TRANSPORT_FADE_FRAMES: usize =
    (WEBOS_SAMPLE_RATE as usize * TRANSPORT_FADE_MS as usize) / 1000;

/// Default gain applied while ducking audio focus (e.g. system notification/TTS).
pub const DUCKING_GAIN: f32 = 0.25;

/// Smooth ramp duration when entering or leaving ducking mode.
pub const DUCKING_RAMP_MS: u32 = 15;

/// Default wait-free visualizer tap capacity in mono `f32` samples (32 KB ≈ 170 ms at 48 kHz).
pub const DEFAULT_TAP_CAPACITY: usize = 8_192;

/// Reported when the system has no audio output at all. Matches upstream `src/sink.rs`.
pub const NO_DEVICE: &str =
    "No audio output device was found. Connect or enable one, then press play again.";

/// Told about output failures, with a message fit for the interface. Matches upstream `src/sink.rs`.
pub type AudioErrorHook = Arc<dyn Fn(String) + Send + Sync>;

const BACKPRESSURE_MIN_WAIT_MS: u64 = 10;
const BACKPRESSURE_MAX_WAIT_MS: u64 = 45;
const BACKPRESSURE_TIMEOUT: Duration = Duration::from_millis(250);
const FADE_OUT_WAIT_TIMEOUT: Duration = Duration::from_millis(35);
const CALLBACK_JOIN_TIMEOUT: Duration = Duration::from_millis(50);

const SDL_INIT_AUDIO: u32 = 0x0000_0010;
const AUDIO_S16LSB: u16 = 0x8010;
const SDL_AUDIO_STOPPED: c_int = 0;

/// Fixed-point gain scale for lock-free real-time envelopes (matches upstream `src/sink.rs`).
const GAIN_SCALE: u32 = 1 << 24;

/// Default smooth fade-in duration on track transitions (450 ms).
pub const TRACK_TRANSITION_FADE_IN_MS: u32 = 450;

pub use super::crossfade::{
    CROSSFADE_CUSHION_MS, CrossfadeCurve, CrossfadeTelemetry, CrossfadeUiPhase,
    DEFAULT_CROSSFADE_MS, MAX_CROSSFADE_MS, arm_crossfade_handoff, begin_crossfade_capture,
    cancel_crossfade, crossfade_curve, crossfade_ms, crossfade_progress, crossfade_smart_silence,
    crossfade_status_label, crossfade_telemetry, crossfade_telemetry_at_frame,
    crossfade_ui_snapshot, effective_cushion_ms, has_captured_crossfade_tail, is_crossfade_active,
    is_crossfade_capturing_or_ready, is_crossfade_tail_ready, set_crossfade_curve,
    set_crossfade_ms, set_crossfade_smart_silence,
};

/// Lock-free snapshot of the current audio ring fill level in milliseconds (for diagnostics/FPS log).
static LAST_RING_BUFFERED_MS: AtomicU32 = AtomicU32::new(0);
/// Lock-free monotonic speaker stream frame counter updated inside the live SDL audio callback.
static ACTIVE_SPEAKER_FRAME: AtomicU64 = AtomicU64::new(0);
/// Negotiated output sample rate of the active live audio stream.
static ACTIVE_SPEAKER_SAMPLE_RATE: AtomicU32 = AtomicU32::new(48_000);

/// Returns the most recently observed audio ring buffer fill level in milliseconds.
#[must_use]
#[inline]
pub fn current_ring_buffered_ms() -> u32 {
    LAST_RING_BUFFERED_MS.load(Ordering::Relaxed)
}

/// Returns the monotonic stream frame index currently exiting the live SDL audio callback.
#[must_use]
#[inline]
pub fn current_speaker_frame() -> u64 {
    ACTIVE_SPEAKER_FRAME.load(Ordering::Acquire)
}

/// Returns the negotiated output sample rate of the live audio stream (default 48 kHz).
#[must_use]
#[inline]
pub fn current_speaker_sample_rate() -> u32 {
    ACTIVE_SPEAKER_SAMPLE_RATE
        .load(Ordering::Relaxed)
        .max(8_000)
}

#[cfg(test)]
pub(crate) fn set_test_speaker_frame(frame: u64, sample_rate: u32) {
    ACTIVE_SPEAKER_SAMPLE_RATE.store(sample_rate.max(8_000), Ordering::Relaxed);
    ACTIVE_SPEAKER_FRAME.store(frame, Ordering::Release);
}
use super::crossfade::{CaptureStep, CrossfadeEngine};

/// Global lock-free sleep peak ceiling in fixed-point `0..=GAIN_SCALE` (`0` = disabled).
static SLEEP_PEAK_CAP_FIXED: AtomicU32 = AtomicU32::new(0);

/// Global lock-free sleep timer fade-out gain in fixed-point `0..=GAIN_SCALE` (default `1.0`).
static SLEEP_FADE_GAIN_FIXED: AtomicU32 = AtomicU32::new(GAIN_SCALE);

/// Global lock-free track transition fade-in duration in milliseconds.
static TRACK_TRANSITION_FADE_MS: AtomicU32 = AtomicU32::new(TRACK_TRANSITION_FADE_IN_MS);

/// Enables or disables the real-time sleep peak volume limiter (`ceiling` in `0.05..=1.0`).
pub fn set_sleep_peak_cap(enabled: bool, ceiling: f32) {
    if !enabled {
        SLEEP_PEAK_CAP_FIXED.store(0, Ordering::Release);
    } else {
        let clamped = ceiling.clamp(0.05, 1.0);
        let fixed = ((clamped * GAIN_SCALE as f32).round() as u32).clamp(1, GAIN_SCALE);
        SLEEP_PEAK_CAP_FIXED.store(fixed, Ordering::Release);
    }
}

/// Returns the active sleep peak ceiling (`0.05..=1.0`) if enabled.
#[must_use]
pub fn sleep_peak_cap() -> Option<f32> {
    let raw = SLEEP_PEAK_CAP_FIXED.load(Ordering::Acquire);
    if raw == 0 {
        None
    } else {
        Some((raw as f32 / GAIN_SCALE as f32).clamp(0.05, 1.0))
    }
}

/// Sets the smooth sleep-timer fade-out gain (`0.0..=1.0`).
pub fn set_sleep_fade_gain(gain: f32) {
    let clamped = gain.clamp(0.0, 1.0);
    let fixed = ((clamped * GAIN_SCALE as f32).round() as u32).min(GAIN_SCALE);
    SLEEP_FADE_GAIN_FIXED.store(fixed, Ordering::Release);
}

/// Returns the current sleep-timer fade-out gain (`0.0..=1.0`).
#[must_use]
pub fn sleep_fade_gain() -> f32 {
    (SLEEP_FADE_GAIN_FIXED.load(Ordering::Acquire) as f32 / GAIN_SCALE as f32).clamp(0.0, 1.0)
}

/// Active hardware output sample rate negotiated with SDL2 (default 48 kHz on LG webOS 3.5).
static OUTPUT_SAMPLE_RATE: AtomicU32 = AtomicU32::new(48_000);
/// Tracks whether the main Spotify audio stream is currently paused/stopped.
static MAIN_AUDIO_PAUSED: AtomicBool = AtomicBool::new(true);
/// Lightweight handle to the currently open SDL2 device's pause callback so the
/// ambient layer can keep SDL2 running when main music is paused (and pause it
/// back to 0% CPU once both music and ambient stop).
static ACTIVE_SDL_PAUSE: Mutex<Option<(u32, SdlPauseAudioDeviceFn)>> = Mutex::new(None);

/// Returns the active SDL2 hardware output sample rate in Hz.
#[inline]
pub fn output_sample_rate() -> u32 {
    OUTPUT_SAMPLE_RATE.load(Ordering::Acquire).max(8_000)
}

/// Notifies the SDL2 audio device when background ambient playback starts or stops.
pub fn notify_ambient_playback_changed(ambient_playing: bool) {
    let guard = ACTIVE_SDL_PAUSE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((dev_id, pause_fn)) = *guard {
        if ambient_playing {
            unsafe {
                pause_fn(dev_id, 0);
            }
        } else if MAIN_AUDIO_PAUSED.load(Ordering::Acquire) {
            unsafe {
                pause_fn(dev_id, 1);
            }
        }
    }
}

/// Sets the smooth track transition fade-in duration in milliseconds (`0..=4000`).
pub fn set_track_transition_fade_ms(ms: u32) {
    TRACK_TRANSITION_FADE_MS.store(ms.min(4_000), Ordering::Release);
}

/// Returns the configured track transition fade-in duration in milliseconds.
#[must_use]
pub fn track_transition_fade_ms() -> u32 {
    TRACK_TRANSITION_FADE_MS.load(Ordering::Acquire)
}

use super::karaoke::KaraokeProcessor;
pub use super::karaoke::{karaoke_enabled, set_karaoke_enabled};

#[repr(C)]
struct SdlAudioSpec {
    freq: c_int,
    format: u16,
    channels: u8,
    silence: u8,
    samples: u16,
    padding: u16,
    size: u32,
    callback: Option<unsafe extern "C" fn(userdata: *mut c_void, stream: *mut u8, len: c_int)>,
    userdata: *mut c_void,
}

type SdlInitSubSystemFn = unsafe extern "C" fn(flags: u32) -> c_int;
type SdlOpenAudioDeviceFn = unsafe extern "C" fn(
    device: *const c_char,
    iscapture: c_int,
    desired: *const SdlAudioSpec,
    obtained: *mut SdlAudioSpec,
    allowed_changes: c_int,
) -> u32;
type SdlPauseAudioDeviceFn = unsafe extern "C" fn(dev: u32, pause_on: c_int);
type SdlCloseAudioDeviceFn = unsafe extern "C" fn(dev: u32);
type SdlGetAudioDeviceStatusFn = unsafe extern "C" fn(dev: u32) -> c_int;
type SdlGetErrorFn = unsafe extern "C" fn() -> *const c_char;

/// Validated audio format negotiated with SDL2 / PulseAudio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NegotiatedAudioSpec {
    pub sample_rate: u32,
    pub channels: u8,
    pub format: u16,
    pub quantum_samples: u16,
}

/// Validates an `obtained` `SDL_AudioSpec` returned by `SDL_OpenAudioDevice`.
///
/// Rejects unsupported sample formats or channel layouts, and adopts actual
/// negotiated frequency, channel count (mono or stereo), and quantum size.
pub fn validate_obtained_spec(
    desired_rate: u32,
    desired_channels: u8,
    desired_quantum: u16,
    obtained_rate: i32,
    obtained_format: u16,
    obtained_channels: u8,
    obtained_samples: u16,
) -> Result<NegotiatedAudioSpec, String> {
    if obtained_format != 0 && obtained_format != AUDIO_S16LSB {
        return Err(format!(
            "unsupported SDL2 audio format 0x{obtained_format:04x}; expected AUDIO_S16LSB (0x{AUDIO_S16LSB:04x})"
        ));
    }

    let sample_rate = if obtained_rate <= 0 {
        desired_rate
    } else if !(8_000..=192_000).contains(&obtained_rate) {
        return Err(format!(
            "unsupported SDL2 obtained sample rate {obtained_rate} Hz"
        ));
    } else {
        obtained_rate as u32
    };

    let channels = if obtained_channels == 0 {
        desired_channels
    } else if obtained_channels > 2 {
        return Err(format!(
            "unsupported SDL2 obtained channel count {obtained_channels}"
        ));
    } else {
        obtained_channels
    };

    let quantum_samples = if obtained_samples == 0 {
        desired_quantum
    } else if obtained_samples < MIN_BUFFER_SAMPLES {
        return Err(format!(
            "unsupported SDL2 obtained quantum {obtained_samples}; minimum is {MIN_BUFFER_SAMPLES}"
        ));
    } else {
        obtained_samples
    };

    Ok(NegotiatedAudioSpec {
        sample_rate,
        channels,
        format: AUDIO_S16LSB,
        quantum_samples,
    })
}

/// Computes the number of audio frames for a linear fade of `duration_ms` at `sample_rate`.
#[inline]
pub fn fade_frames_for_rate(sample_rate: u32, duration_ms: u32) -> usize {
    let rate = u64::from(sample_rate.max(1));
    ((rate * u64::from(duration_ms)) / 1_000).max(1) as usize
}

/// Computes the 200 ms queue-ahead sample threshold for any negotiated output format.
#[inline]
pub fn queue_ahead_samples_for(sample_rate: u32, channels: u8) -> usize {
    ((u64::from(sample_rate.max(1)) * u64::from(channels.max(1)) * QUEUE_AHEAD_MS) / 1_000) as usize
}

/// Lock-free real-time fixed-point gain envelope applied inside `sdl_audio_callback`.
///
/// Supports smooth mid-fade reversal with zero locks, zero allocations, and zero syscalls.
pub struct RtGainEnvelope {
    level: AtomicU32,
    target: AtomicU32,
    step: AtomicU32,
    sample_rate: AtomicU32,
}

impl RtGainEnvelope {
    pub fn new(sample_rate: u32, initial_gain: f32, default_ramp_ms: u32) -> Self {
        let rate = sample_rate.max(1);
        let init = gain_to_fixed(initial_gain);
        let frames = fade_frames_for_rate(rate, default_ramp_ms).min(u32::MAX as usize) as u32;
        let step = GAIN_SCALE.div_ceil(frames.max(1)).max(1);
        Self {
            level: AtomicU32::new(init),
            target: AtomicU32::new(init),
            step: AtomicU32::new(step),
            sample_rate: AtomicU32::new(rate),
        }
    }

    pub fn set_sample_rate(&self, sample_rate: u32) {
        self.sample_rate
            .store(sample_rate.max(1), Ordering::Relaxed);
    }

    /// Starts a smooth linear ramp from the current level to `target_gain` over `ramp_ms`.
    pub fn ramp_to(&self, target_gain: f32, ramp_ms: u32) {
        let rate = self.sample_rate.load(Ordering::Relaxed).max(1);
        let frames = fade_frames_for_rate(rate, ramp_ms).min(u32::MAX as usize) as u32;
        let step = GAIN_SCALE.div_ceil(frames.max(1)).max(1);
        let target = gain_to_fixed(target_gain);
        self.step.store(step, Ordering::Relaxed);
        self.target.store(target, Ordering::Release);
    }

    /// Immediately sets the gain without ramping (use only while paused/silent).
    pub fn set_immediate(&self, gain: f32) {
        let fixed = gain_to_fixed(gain);
        self.target.store(fixed, Ordering::Release);
        self.level.store(fixed, Ordering::Release);
    }

    pub fn current_gain(&self) -> f32 {
        self.level.load(Ordering::Acquire) as f32 / GAIN_SCALE as f32
    }

    pub fn target_gain(&self) -> f32 {
        self.target.load(Ordering::Acquire) as f32 / GAIN_SCALE as f32
    }

    pub fn is_silent(&self) -> bool {
        self.level.load(Ordering::Acquire) == 0
    }

    /// Estimates remaining ramp duration from the current level, target, step, and sample rate.
    pub fn remaining_ramp_duration(&self) -> Duration {
        let level = self.level.load(Ordering::Acquire);
        let target = self.target.load(Ordering::Acquire);
        let diff = level.abs_diff(target);
        if diff == 0 {
            return Duration::ZERO;
        }
        let step = self.step.load(Ordering::Relaxed).max(1);
        let frames = u64::from(diff.div_ceil(step));
        let rate = u64::from(self.sample_rate.load(Ordering::Relaxed).max(1));
        let micros = frames.saturating_mul(1_000_000) / rate;
        Duration::from_micros(micros.max(1_000))
    }

    /// Snapshots envelope state once per RT callback buffer (eliminating per-frame barriers).
    #[inline]
    fn begin_buffer_rt(&self) -> RtGainCursor {
        let level = self.level.load(Ordering::Relaxed);
        let target = self.target.load(Ordering::Acquire);
        let step = if level != target {
            self.step.load(Ordering::Relaxed).max(1)
        } else {
            0
        };
        RtGainCursor {
            level,
            target,
            step,
        }
    }

    /// Commits the final envelope level once per RT callback buffer when it changed.
    #[inline]
    fn commit_buffer_rt(&self, cursor: RtGainCursor, initial_level: u32) {
        if cursor.level != initial_level {
            self.level.store(cursor.level, Ordering::Release);
        }
    }

    /// Advances one frame on the real-time audio thread and returns the frame's gain.
    ///
    /// Real-time safe: zero locks, zero allocations, zero syscalls, zero panics.
    #[inline]
    pub fn next_gain_rt(&self) -> f32 {
        let level = self.level.load(Ordering::Relaxed);
        let target = self.target.load(Ordering::Acquire);
        if level == target {
            return level as f32 / GAIN_SCALE as f32;
        }
        let step = self.step.load(Ordering::Relaxed).max(1);
        let next = if level < target {
            level.saturating_add(step).min(target)
        } else {
            level.saturating_sub(step).max(target)
        };
        self.level.store(next, Ordering::Release);
        next as f32 / GAIN_SCALE as f32
    }
}

#[derive(Clone, Copy)]
struct RtGainCursor {
    level: u32,
    target: u32,
    step: u32,
}

impl RtGainCursor {
    #[inline]
    fn is_stationary(&self) -> bool {
        self.level == self.target
    }

    #[inline]
    fn is_stationary_unity(&self) -> bool {
        self.level == GAIN_SCALE && self.target == GAIN_SCALE
    }

    #[inline]
    fn is_stationary_silent(&self) -> bool {
        self.level == 0 && self.target == 0
    }

    #[inline]
    fn next_fixed(&mut self) -> u32 {
        if self.level != self.target {
            self.level = if self.level < self.target {
                self.level.saturating_add(self.step).min(self.target)
            } else {
                self.level.saturating_sub(self.step).max(self.target)
            };
        }
        self.level
    }

    #[inline]
    fn advance_frames(&mut self, frames: usize) {
        if self.level == self.target || frames == 0 {
            return;
        }
        let delta = u64::from(self.step)
            .saturating_mul(frames as u64)
            .min(u64::from(u32::MAX)) as u32;
        self.level = if self.level < self.target {
            self.level.saturating_add(delta).min(self.target)
        } else {
            self.level.saturating_sub(delta).max(self.target)
        };
    }
}

#[inline]
fn gain_to_fixed(gain: f32) -> u32 {
    let clamped = gain.clamp(0.0, 1.0);
    (clamped * GAIN_SCALE as f32).round() as u32
}

/// Shared real-time audio state read by `sdl_audio_callback`.
pub struct RtAudioState {
    pub transport_fade: RtGainEnvelope,
    pub ducking_gain: RtGainEnvelope,
    underrun_active: AtomicBool,
}

impl RtAudioState {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            transport_fade: RtGainEnvelope::new(sample_rate, 0.0, TRANSPORT_FADE_MS),
            ducking_gain: RtGainEnvelope::new(sample_rate, 1.0, DUCKING_RAMP_MS),
            underrun_active: AtomicBool::new(false),
        }
    }

    pub fn is_in_underrun(&self) -> bool {
        self.underrun_active.load(Ordering::Acquire)
    }

    pub fn set_sample_rate(&self, sample_rate: u32) {
        self.transport_fade.set_sample_rate(sample_rate);
        self.ducking_gain.set_sample_rate(sample_rate);
    }
}

/// Audio focus and lifecycle state for LG webOS 3.5 TV playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AudioFocusState {
    Idle = 0,
    Acquired = 1,
    PausedByLifecycle = 2,
    Lost = 3,
    Ducking = 4,
}

impl AudioFocusState {
    fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Acquired,
            2 => Self::PausedByLifecycle,
            3 => Self::Lost,
            4 => Self::Ducking,
            _ => Self::Idle,
        }
    }
}

/// Producer-side wakeup primitive for instant backpressure abort on stop/pause/flush.
///
/// NEVER touched from `sdl_audio_callback` (zero locks / zero syscalls on RT thread).
struct BackpressureSignal {
    lock: Mutex<()>,
    condvar: Condvar,
}

impl BackpressureSignal {
    fn new() -> Self {
        Self {
            lock: Mutex::new(()),
            condvar: Condvar::new(),
        }
    }

    fn notify_all(&self) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.condvar.notify_all();
    }

    fn wait_timeout(&self, timeout: Duration) {
        let guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.condvar.wait_timeout(guard, timeout);
    }
}

/// Hook interface for LG webOS Luna `audiofocus` (`com.webos.service.audiofocus` /
/// `libluna-service2.so`) or custom focus-management bridges.
pub trait WebOsAudioFocusHook: Send + Sync {
    fn on_acquire(&self) -> bool {
        true
    }
    fn on_release(&self) {}
    fn on_background(&self) {}
    fn on_foreground(&self) {}
}

/// Safe runtime `dlopen` probe for LG webOS Luna bus (`libluna-service2.so`) with
/// clean no-op fallback on non-webOS systems or headless tests.
pub struct LunaAudioFocusHook {
    luna_lib: usize,
}

impl Default for LunaAudioFocusHook {
    fn default() -> Self {
        Self::probe()
    }
}

impl LunaAudioFocusHook {
    /// Probes `libluna-service2.so` at runtime without `dlclose` (shared process-wide).
    pub fn probe() -> Self {
        let candidates = [c"libluna-service2.so.3", c"libluna-service2.so"];
        let mut found: usize = 0;
        for cand in candidates {
            unsafe {
                let _ = libc::dlerror();
                let handle = libc::dlopen(cand.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if !handle.is_null() {
                    let sym = libc::dlsym(handle, c"LSCallOneReply".as_ptr());
                    if !sym.is_null() {
                        found = handle as usize;
                        break;
                    }
                }
            }
        }
        Self { luna_lib: found }
    }

    /// Returns `true` if `libluna-service2.so` was found and loaded at runtime.
    pub fn is_luna_available(&self) -> bool {
        self.luna_lib != 0
    }
}

impl WebOsAudioFocusHook for LunaAudioFocusHook {
    fn on_acquire(&self) -> bool {
        if self.luna_lib != 0 {
            log::debug!("webOS Luna audiofocus: acquire");
        }
        true
    }

    fn on_release(&self) {
        if self.luna_lib != 0 {
            log::debug!("webOS Luna audiofocus: release");
        }
    }

    fn on_background(&self) {
        if self.luna_lib != 0 {
            log::debug!("webOS Luna audiofocus: background");
        }
    }

    fn on_foreground(&self) {
        if self.luna_lib != 0 {
            log::debug!("webOS Luna audiofocus: foreground");
        }
    }
}

/// Lock-free atomic controller coordinating audio focus, lifecycle background pause,
/// external focus loss, and smooth ducking between UI/lifecycle and decoder threads.
pub struct AudioFocusController {
    state: AtomicU8,
    user_paused: AtomicBool,
    was_playing_before_background: AtomicBool,
    was_playing_before_loss: AtomicBool,
    transient_loss: AtomicBool,
    ducking: AtomicBool,
    duck_gain_bits: AtomicU32,
    rt: Arc<RtAudioState>,
    backpressure: Arc<BackpressureSignal>,
    focus_hook: Mutex<Option<Arc<dyn WebOsAudioFocusHook>>>,
}

impl AudioFocusController {
    pub fn new(sample_rate: u32) -> Self {
        Self::with_shared(
            Arc::new(RtAudioState::new(sample_rate)),
            Arc::new(BackpressureSignal::new()),
        )
    }

    fn with_shared(rt: Arc<RtAudioState>, backpressure: Arc<BackpressureSignal>) -> Self {
        Self {
            state: AtomicU8::new(AudioFocusState::Idle as u8),
            user_paused: AtomicBool::new(false),
            was_playing_before_background: AtomicBool::new(false),
            was_playing_before_loss: AtomicBool::new(false),
            transient_loss: AtomicBool::new(false),
            ducking: AtomicBool::new(false),
            duck_gain_bits: AtomicU32::new(DUCKING_GAIN.to_bits()),
            rt,
            backpressure,
            focus_hook: Mutex::new(None),
        }
    }

    pub fn set_focus_hook(&self, hook: Option<Arc<dyn WebOsAudioFocusHook>>) {
        *self
            .focus_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = hook;
    }

    fn notify_hook_acquire(&self) -> bool {
        let hook = self
            .focus_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        hook.is_none_or(|h| h.on_acquire())
    }

    fn notify_hook_release(&self) {
        let hook = self
            .focus_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(h) = hook {
            h.on_release();
        }
    }

    fn notify_hook_background(&self) {
        let hook = self
            .focus_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(h) = hook {
            h.on_background();
        }
    }

    fn notify_hook_foreground(&self) {
        let hook = self
            .focus_hook
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(h) = hook {
            h.on_foreground();
        }
    }

    pub fn state(&self) -> AudioFocusState {
        AudioFocusState::from_u8(self.state.load(Ordering::Acquire))
    }

    pub fn is_user_paused(&self) -> bool {
        self.user_paused.load(Ordering::Acquire)
    }

    pub fn is_ducking(&self) -> bool {
        self.ducking.load(Ordering::Acquire)
    }

    pub fn rt_state(&self) -> &Arc<RtAudioState> {
        &self.rt
    }

    /// Configures the ducking gain factor (clamped to `[0.05, 1.0]`, default `0.25`).
    pub fn set_duck_gain(&self, gain: f32) {
        let clamped = gain.clamp(0.05, 1.0);
        self.duck_gain_bits
            .store(clamped.to_bits(), Ordering::Release);
        if self.ducking.load(Ordering::Acquire) {
            self.rt.ducking_gain.ramp_to(clamped, DUCKING_RAMP_MS);
        }
    }

    /// Acquires audio focus for active playback and ramps the RT transport envelope in.
    pub fn acquire_focus(&self) -> AudioFocusState {
        let _ = self.notify_hook_acquire();
        self.user_paused.store(false, Ordering::Release);
        self.was_playing_before_background
            .store(false, Ordering::Release);
        self.was_playing_before_loss.store(false, Ordering::Release);
        self.transient_loss.store(false, Ordering::Release);
        let next = if self.ducking.load(Ordering::Acquire) {
            let duck_gain = f32::from_bits(self.duck_gain_bits.load(Ordering::Acquire));
            self.rt.ducking_gain.ramp_to(duck_gain, DUCKING_RAMP_MS);
            AudioFocusState::Ducking
        } else {
            self.rt.ducking_gain.ramp_to(1.0, DUCKING_RAMP_MS);
            AudioFocusState::Acquired
        };
        self.state.store(next as u8, Ordering::Release);
        self.rt.transport_fade.ramp_to(1.0, TRANSPORT_FADE_MS);
        self.backpressure.notify_all();
        next
    }

    /// Atomically checks/transitions focus state for `WebOsAudioSink::write` via CAS
    /// so concurrent `user_pause()` or `on_lifecycle_background()` cannot be overwritten.
    ///
    /// Returns `Some((state, newly_activated))` if writing is permitted, or `None` if
    /// paused/backgrounded/focus-lost.
    pub fn try_ensure_active_for_write(&self) -> Option<(AudioFocusState, bool)> {
        loop {
            if self.user_paused.load(Ordering::Acquire) {
                return None;
            }
            let raw = self.state.load(Ordering::Acquire);
            match AudioFocusState::from_u8(raw) {
                AudioFocusState::Idle => {
                    let next = if self.ducking.load(Ordering::Acquire) {
                        AudioFocusState::Ducking
                    } else {
                        AudioFocusState::Acquired
                    };
                    if self
                        .state
                        .compare_exchange(
                            AudioFocusState::Idle as u8,
                            next as u8,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_err()
                    {
                        continue;
                    }
                    // Re-check user_paused after CAS to close any concurrent user_pause() window.
                    if self.user_paused.load(Ordering::Acquire) {
                        let _ = self.state.compare_exchange(
                            next as u8,
                            AudioFocusState::Idle as u8,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        );
                        return None;
                    }
                    let _ = self.notify_hook_acquire();
                    if next == AudioFocusState::Ducking {
                        let duck_gain = f32::from_bits(self.duck_gain_bits.load(Ordering::Acquire));
                        self.rt.ducking_gain.ramp_to(duck_gain, DUCKING_RAMP_MS);
                    } else {
                        self.rt.ducking_gain.ramp_to(1.0, DUCKING_RAMP_MS);
                    }
                    self.rt.transport_fade.ramp_to(1.0, TRANSPORT_FADE_MS);
                    self.backpressure.notify_all();
                    return Some((next, true));
                }
                state @ (AudioFocusState::Acquired | AudioFocusState::Ducking) => {
                    return Some((state, false));
                }
                AudioFocusState::PausedByLifecycle | AudioFocusState::Lost => {
                    return None;
                }
            }
        }
    }

    /// Marks an explicit user pause and triggers a click-free fade-out.
    pub fn user_pause(&self) {
        self.user_paused.store(true, Ordering::Release);
        self.was_playing_before_background
            .store(false, Ordering::Release);
        self.was_playing_before_loss.store(false, Ordering::Release);
        self.rt.transport_fade.ramp_to(0.0, STOP_FADE_MS);
        let cur = self.state();
        if matches!(cur, AudioFocusState::Acquired | AudioFocusState::Ducking) {
            let _ = self.state.compare_exchange(
                cur as u8,
                AudioFocusState::Idle as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
        self.notify_hook_release();
        self.backpressure.notify_all();
    }

    /// Releases focus cleanly (e.g. on stop or backgrounding).
    pub fn release_focus(&self) {
        self.was_playing_before_background
            .store(false, Ordering::Release);
        self.was_playing_before_loss.store(false, Ordering::Release);
        self.rt.transport_fade.ramp_to(0.0, STOP_FADE_MS);
        self.state
            .store(AudioFocusState::Idle as u8, Ordering::Release);
        self.notify_hook_release();
        self.backpressure.notify_all();
    }

    /// Handles webOS app minimize / backgrounding / HDMI input switch.
    ///
    /// Returns `true` if audio was actively playing and a click-free fade-out was initiated.
    pub fn on_lifecycle_background(&self) -> bool {
        let cur = self.state();
        let was_playing = matches!(cur, AudioFocusState::Acquired | AudioFocusState::Ducking)
            && !self.user_paused.load(Ordering::Acquire);
        self.was_playing_before_background
            .store(was_playing, Ordering::Release);
        if was_playing {
            self.rt.transport_fade.ramp_to(0.0, TRANSPORT_FADE_MS);
        }
        self.state
            .store(AudioFocusState::PausedByLifecycle as u8, Ordering::Release);
        self.notify_hook_background();
        self.backpressure.notify_all();
        was_playing
    }

    /// Handles returning to foreground on webOS.
    ///
    /// Resumes playback (with a smooth 10 ms fade-in) **only** if playback was active
    /// before backgrounding and the user did not explicitly pause. Returns `true` if
    /// playback should resume.
    pub fn on_lifecycle_foreground(&self) -> bool {
        self.notify_hook_foreground();
        let cur = self.state();
        if cur != AudioFocusState::PausedByLifecycle {
            return false;
        }
        let should_resume = self
            .was_playing_before_background
            .swap(false, Ordering::AcqRel)
            && !self.user_paused.load(Ordering::Acquire);
        if should_resume {
            let _ = self.notify_hook_acquire();
            let next = if self.ducking.load(Ordering::Acquire) {
                AudioFocusState::Ducking
            } else {
                AudioFocusState::Acquired
            };
            self.state.store(next as u8, Ordering::Release);
            self.rt.transport_fade.ramp_to(1.0, TRANSPORT_FADE_MS);
            self.backpressure.notify_all();
            true
        } else {
            self.state
                .store(AudioFocusState::Idle as u8, Ordering::Release);
            false
        }
    }

    /// Handles external audio focus loss (e.g. TV broadcast, voice assistant, HDMI audio).
    ///
    /// Returns `true` if playback was active and a fade-out was initiated.
    pub fn on_focus_lost(&self, transient: bool) -> bool {
        let cur = self.state();
        let was_playing = matches!(cur, AudioFocusState::Acquired | AudioFocusState::Ducking)
            && !self.user_paused.load(Ordering::Acquire);
        self.transient_loss.store(transient, Ordering::Release);
        self.was_playing_before_loss
            .store(transient && was_playing, Ordering::Release);
        if !transient {
            self.user_paused.store(true, Ordering::Release);
        }
        if was_playing {
            self.rt.transport_fade.ramp_to(0.0, TRANSPORT_FADE_MS);
        }
        self.state
            .store(AudioFocusState::Lost as u8, Ordering::Release);
        self.backpressure.notify_all();
        was_playing
    }

    /// Handles external audio focus being regained.
    ///
    /// Resumes with a smooth 10 ms fade-in only if the loss was transient and playback
    /// was active before focus was lost. Returns `true` if playback should resume.
    pub fn on_focus_regained(&self) -> bool {
        if self.state() != AudioFocusState::Lost {
            return false;
        }
        let was_transient = self.transient_loss.swap(false, Ordering::AcqRel);
        let should_resume = was_transient
            && self.was_playing_before_loss.swap(false, Ordering::AcqRel)
            && !self.user_paused.load(Ordering::Acquire);
        if should_resume {
            let next = if self.ducking.load(Ordering::Acquire) {
                AudioFocusState::Ducking
            } else {
                AudioFocusState::Acquired
            };
            self.state.store(next as u8, Ordering::Release);
            self.rt.transport_fade.ramp_to(1.0, TRANSPORT_FADE_MS);
            self.backpressure.notify_all();
            true
        } else {
            self.state
                .store(AudioFocusState::Idle as u8, Ordering::Release);
            false
        }
    }

    /// Enables or disables smooth audio ducking (default 0.25x gain).
    pub fn set_ducking(&self, duck: bool) {
        self.ducking.store(duck, Ordering::Release);
        let target_gain = if duck {
            f32::from_bits(self.duck_gain_bits.load(Ordering::Acquire))
        } else {
            1.0
        };
        self.rt.ducking_gain.ramp_to(target_gain, DUCKING_RAMP_MS);
        let cur = self.state();
        if duck && cur == AudioFocusState::Acquired {
            self.state
                .store(AudioFocusState::Ducking as u8, Ordering::Release);
        } else if !duck && cur == AudioFocusState::Ducking {
            self.state
                .store(AudioFocusState::Acquired as u8, Ordering::Release);
        }
    }
}

#[repr(align(64))]
struct CachePadded<T>(T);

impl<T> std::ops::Deref for CachePadded<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        &self.0
    }
}

struct SpscRingInner {
    buf: UnsafeCell<Box<[i16]>>,
    capacity: usize,
    mask: usize,
    channels: AtomicUsize,
    /// Consumer-owned cache line (`drain_into` / `drain_into_with_rt`).
    read_pos: CachePadded<AtomicUsize>,
    consumed_flush_generation: AtomicU64,
    played_frames: AtomicU64,
    /// Monotonic consumer stream frame position (`played_frames` + flushed frames),
    /// matching producer `written_frames` one-to-one even across seeks/flushes.
    stream_read_frames: AtomicU64,
    underrun_callbacks: AtomicU64,
    /// Producer-owned cache line (`push_s16` / `request_flush`).
    write_pos: CachePadded<AtomicUsize>,
    flush_target_pos: AtomicUsize,
    flush_generation: AtomicU64,
    written_frames: AtomicU64,
    dropped_samples: AtomicU64,
}

unsafe impl Send for SpscRingInner {}
unsafe impl Sync for SpscRingInner {}

/// Lock-free single-producer single-consumer ring buffer for `s16le` audio samples.
///
/// The producer (`librespot` decoder thread) calls [`Self::push_s16`] and
/// [`Self::request_flush`], while the consumer (real-time SDL2 audio callback)
/// calls [`Self::drain_into`] / [`Self::drain_into_with_rt`] without any mutex,
/// allocation, or syscall. The producer never mutates `read_pos`.
#[derive(Clone)]
pub struct AudioRingBuffer {
    inner: Arc<SpscRingInner>,
}

impl Default for AudioRingBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioRingBuffer {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_RING_CAPACITY)
    }

    /// Creates a ring buffer whose capacity is rounded up to a power of two (minimum 2).
    pub fn with_capacity(requested_capacity: usize) -> Self {
        let capacity = requested_capacity.max(2).next_power_of_two();
        Self {
            inner: Arc::new(SpscRingInner {
                buf: UnsafeCell::new(vec![0_i16; capacity].into_boxed_slice()),
                capacity,
                mask: capacity - 1,
                channels: AtomicUsize::new(WEBOS_CHANNELS),
                read_pos: CachePadded(AtomicUsize::new(0)),
                write_pos: CachePadded(AtomicUsize::new(0)),
                flush_target_pos: AtomicUsize::new(0),
                flush_generation: AtomicU64::new(0),
                consumed_flush_generation: AtomicU64::new(0),
                written_frames: AtomicU64::new(0),
                played_frames: AtomicU64::new(0),
                stream_read_frames: AtomicU64::new(0),
                underrun_callbacks: AtomicU64::new(0),
                dropped_samples: AtomicU64::new(0),
            }),
        }
    }

    pub fn set_channels(&self, channels: usize) {
        self.inner
            .channels
            .store(channels.max(1), Ordering::Release);
    }

    pub fn channels(&self) -> usize {
        self.inner.channels.load(Ordering::Acquire).max(1)
    }

    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }

    /// Logical number of unplayed samples queued (excluding samples invalidated by
    /// a pending atomic flush, while preserving post-flush samples).
    pub fn len(&self) -> usize {
        let r = self.inner.read_pos.load(Ordering::Acquire);
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let flush_gen = self.inner.flush_generation.load(Ordering::Acquire);
        let consumed_gen = self.inner.consumed_flush_generation.load(Ordering::Acquire);
        let effective_r = if flush_gen != consumed_gen {
            let target = self.inner.flush_target_pos.load(Ordering::Acquire);
            if target.wrapping_sub(r) <= w.wrapping_sub(r) {
                target
            } else {
                r
            }
        } else {
            r
        };
        w.wrapping_sub(effective_r)
    }

    /// Physical free capacity available to the producer without overwriting slots
    /// the consumer may still be reading.
    pub fn free_space(&self) -> usize {
        let r = self.inner.read_pos.load(Ordering::Acquire);
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let physical_used = w.wrapping_sub(r);
        self.inner.capacity.saturating_sub(physical_used)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn flush_generation(&self) -> u64 {
        self.inner.flush_generation.load(Ordering::Acquire)
    }

    pub fn consumed_flush_generation(&self) -> u64 {
        self.inner.consumed_flush_generation.load(Ordering::Acquire)
    }

    pub fn written_frames(&self) -> u64 {
        self.inner.written_frames.load(Ordering::Acquire)
    }

    pub fn played_frames(&self) -> u64 {
        self.inner.played_frames.load(Ordering::Acquire)
    }

    pub fn underrun_callbacks(&self) -> u64 {
        self.inner.underrun_callbacks.load(Ordering::Relaxed)
    }

    pub fn dropped_samples(&self) -> u64 {
        self.inner.dropped_samples.load(Ordering::Relaxed)
    }

    /// Non-blocking SPSC write from the producer thread. Returns the number of
    /// samples written; any excess samples are dropped and counted.
    pub fn push_s16(&self, samples: &[i16]) -> usize {
        let r = self.inner.read_pos.load(Ordering::Acquire);
        let w = self.inner.write_pos.load(Ordering::Relaxed);
        let used = w.wrapping_sub(r);
        let free = self.inner.capacity.saturating_sub(used);
        let to_write = samples.len().min(free);

        if to_write < samples.len() {
            let dropped = (samples.len() - to_write) as u64;
            self.inner
                .dropped_samples
                .fetch_add(dropped, Ordering::Relaxed);
        }

        if to_write > 0 {
            let start = w & self.inner.mask;
            let first = to_write.min(self.inner.capacity - start);
            let second = to_write - first;
            // SAFETY: Single producer owns `[w .. w + to_write]` exclusively;
            // the consumer only reads `[r .. w]` and `to_write <= free`.
            unsafe {
                let buf = &mut *self.inner.buf.get();
                buf[start..start + first].copy_from_slice(&samples[..first]);
                if second > 0 {
                    buf[..second].copy_from_slice(&samples[first..to_write]);
                }
            }
            self.inner
                .write_pos
                .store(w.wrapping_add(to_write), Ordering::Release);
            let ch = self.inner.channels.load(Ordering::Relaxed).max(1);
            let frames = if ch == 2 {
                to_write >> 1
            } else {
                to_write / ch
            };
            self.inner
                .written_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            let new_used = w.wrapping_add(to_write).wrapping_sub(r);
            LAST_RING_BUFFERED_MS.store((new_used / 96) as u32, Ordering::Relaxed);
        }

        to_write
    }

    /// Lock-free SPSC read from the SDL2 audio callback. Applies any pending
    /// atomic flush without racing the producer, zero-fills the tail on underflow,
    /// and updates `played_frames` and `underrun_callbacks`.
    ///
    /// Real-time safe: zero locks, zero allocations, zero syscalls, zero panics.
    pub fn drain_into(&self, out: &mut [i16]) {
        let _ = self.drain_into_raw(out);
    }

    fn drain_into_raw(&self, out: &mut [i16]) -> usize {
        if out.is_empty() {
            return 0;
        }

        let flush_gen = self.inner.flush_generation.load(Ordering::Acquire);
        let consumed_gen = self.inner.consumed_flush_generation.load(Ordering::Relaxed);
        let mut r = self.inner.read_pos.load(Ordering::Relaxed);
        if flush_gen != consumed_gen {
            let target = self.inner.flush_target_pos.load(Ordering::Acquire);
            let skipped = target.wrapping_sub(r);
            if skipped <= self.inner.capacity {
                let ch = self.inner.channels.load(Ordering::Relaxed).max(1);
                let skipped_frames = if ch == 2 { skipped >> 1 } else { skipped / ch };
                self.inner
                    .stream_read_frames
                    .fetch_add(skipped_frames as u64, Ordering::Relaxed);
                r = target;
                self.inner.read_pos.store(r, Ordering::Release);
            }
            self.inner
                .consumed_flush_generation
                .store(flush_gen, Ordering::Release);
        }
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r);
        let to_read = out.len().min(avail);

        if to_read > 0 {
            let start = r & self.inner.mask;
            let first = to_read.min(self.inner.capacity - start);
            let second = to_read - first;
            // SAFETY: Single consumer owns `[r .. r + to_read]` exclusively;
            // `write_pos` Acquire load ensures all producer writes are visible.
            unsafe {
                let buf = &*self.inner.buf.get();
                out[..first].copy_from_slice(&buf[start..start + first]);
                if second > 0 {
                    out[first..to_read].copy_from_slice(&buf[..second]);
                }
            }
            self.inner
                .read_pos
                .store(r.wrapping_add(to_read), Ordering::Release);
            let ch = self.inner.channels.load(Ordering::Relaxed).max(1);
            let frames = if ch == 2 { to_read >> 1 } else { to_read / ch };
            self.inner
                .played_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            self.inner
                .stream_read_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            let remaining = avail.saturating_sub(to_read);
            LAST_RING_BUFFERED_MS.store((remaining / 96) as u32, Ordering::Relaxed);
        }

        if to_read < out.len() {
            out[to_read..].fill(0);
            self.inner
                .underrun_callbacks
                .fetch_add(1, Ordering::Relaxed);
        }
        to_read
    }

    /// Real-time callback read that drains samples, applies underrun pop/click
    /// protection (short fade-out on partial underrun tail and short fade-in on
    /// recovery), and applies lock-free transport fade and ducking gain envelopes.
    ///
    /// Real-time safe: zero locks, zero allocations, zero syscalls, zero panics.
    pub fn drain_into_with_rt(&self, out: &mut [i16], rt: &RtAudioState) {
        let to_read = self.drain_into_raw(out);
        ACTIVE_SPEAKER_FRAME.store(
            self.inner.stream_read_frames.load(Ordering::Relaxed),
            Ordering::Release,
        );
        if out.is_empty() {
            return;
        }
        let ch = self.inner.channels.load(Ordering::Relaxed).max(1);
        let was_underrun = rt.underrun_active.load(Ordering::Relaxed);
        let is_underrun = to_read < out.len();

        if to_read == 0 {
            rt.underrun_active.store(true, Ordering::Relaxed);
        } else {
            let read_frames = to_read / ch;
            if was_underrun && read_frames > 0 {
                let fade_in_frames = read_frames.min(64);
                for frame_idx in 0..fade_in_frames {
                    let gain_q15 = (((frame_idx + 1) * 32_768) / fade_in_frames) as i32;
                    let base = frame_idx * ch;
                    for c in 0..ch {
                        out[base + c] = scale_i16_q15(out[base + c], gain_q15);
                    }
                }
            }
            if is_underrun && read_frames > 0 {
                let fade_out_frames = read_frames.min(64);
                let start_frame = read_frames - fade_out_frames;
                for k in 0..fade_out_frames {
                    let gain_q15 = (((fade_out_frames - 1 - k) * 32_768) / fade_out_frames) as i32;
                    let base = (start_frame + k) * ch;
                    for c in 0..ch {
                        out[base + c] = scale_i16_q15(out[base + c], gain_q15);
                    }
                }
                for sample in &mut out[read_frames * ch..to_read] {
                    *sample = 0;
                }
            }
            rt.underrun_active.store(is_underrun, Ordering::Relaxed);
        }

        // Hoist envelope atomics once per callback buffer (zero per-frame barriers).
        let mut fade = rt.transport_fade.begin_buffer_rt();
        let fade_init = fade.level;
        let mut duck = rt.ducking_gain.begin_buffer_rt();
        let duck_init = duck.level;

        if fade.is_stationary_unity() && duck.is_stationary_unity() {
            // Steady-state playback fast path: pure copy_from_slice, zero sample math.
            return;
        }
        if fade.is_stationary_silent() || duck.is_stationary_silent() {
            out.fill(0);
            let frame_count = if ch == 2 {
                out.len().div_ceil(2)
            } else {
                out.len()
            };
            if !fade.is_stationary() {
                fade.advance_frames(frame_count);
                rt.transport_fade.commit_buffer_rt(fade, fade_init);
            }
            if !duck.is_stationary() {
                duck.advance_frames(frame_count);
                rt.ducking_gain.commit_buffer_rt(duck, duck_init);
            }
            return;
        }
        if fade.is_stationary() && duck.is_stationary() {
            let gain_q15 = combine_gain_q15(fade.level, duck.level);
            if gain_q15 != 32_768 {
                for sample in out.iter_mut() {
                    *sample = scale_i16_q15(*sample, gain_q15);
                }
            }
            return;
        }

        if ch == 2 {
            let (frames, tail) = out.as_chunks_mut::<2>();
            for frame in frames {
                let gain_q15 = combine_gain_q15(fade.next_fixed(), duck.next_fixed());
                if gain_q15 != 32_768 {
                    frame[0] = scale_i16_q15(frame[0], gain_q15);
                    frame[1] = scale_i16_q15(frame[1], gain_q15);
                }
            }
            if !tail.is_empty() {
                let gain_q15 = combine_gain_q15(fade.next_fixed(), duck.next_fixed());
                if gain_q15 != 32_768 {
                    tail[0] = scale_i16_q15(tail[0], gain_q15);
                }
            }
        } else {
            for sample in out.iter_mut() {
                let gain_q15 = combine_gain_q15(fade.next_fixed(), duck.next_fixed());
                if gain_q15 != 32_768 {
                    *sample = scale_i16_q15(*sample, gain_q15);
                }
            }
        }

        rt.transport_fade.commit_buffer_rt(fade, fade_init);
        rt.ducking_gain.commit_buffer_rt(duck, duck_init);
    }

    /// Requests a lock-free atomic flush from any thread without ever mutating
    /// `read_pos`. Records the current `write_pos` as `flush_target_pos` so
    /// post-flush pushes are never wiped by `drain_into`.
    pub fn request_flush(&self) -> u64 {
        let target = self.inner.write_pos.load(Ordering::Acquire);
        self.inner.flush_target_pos.store(target, Ordering::Release);
        self.inner.flush_generation.fetch_add(1, Ordering::Release) + 1
    }

    /// Requests a safe lock-free flush (never mutates `read_pos` from the producer).
    pub fn clear(&self) {
        let _ = self.request_flush();
    }
}

/// Combines two `0..=GAIN_SCALE` (`1 << 24`) fixed-point gains into a Q15 (`0..=32768`) multiplier.
#[inline]
fn combine_gain_q15(a: u32, b: u32) -> i32 {
    (((u64::from(a) * u64::from(b)) >> 33) as i32).min(32_768)
}

/// Applies a Q15 (`0..=32768`) fixed-point gain to an `i16` sample without `f32`/`roundf`.
#[inline]
fn scale_i16_q15(sample: i16, gain_q15: i32) -> i16 {
    ((i32::from(sample) * gain_q15) >> 15) as i16
}

/// Wait-free, non-blocking audio tap for optional downstream spectrum/visualizer
/// consumers (matching upstream `src/vis.rs` concept without any mutex contention).
pub struct AudioTap {
    samples: Box<[AtomicU32]>,
    capacity: usize,
    mask: u64,
    write_pos: AtomicU64,
    valid_start: AtomicU64,
}

impl std::fmt::Debug for AudioTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioTap")
            .field("capacity", &self.capacity)
            .field("len", &self.len())
            .finish()
    }
}

impl Default for AudioTap {
    fn default() -> Self {
        Self::new_inner(DEFAULT_TAP_CAPACITY)
    }
}

impl AudioTap {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn with_capacity(requested_capacity: usize) -> Arc<Self> {
        Arc::new(Self::new_inner(requested_capacity))
    }

    fn new_inner(requested_capacity: usize) -> Self {
        let capacity = requested_capacity.max(64).next_power_of_two();
        let samples: Vec<AtomicU32> = (0..capacity).map(|_| AtomicU32::new(0)).collect();
        Self {
            samples: samples.into_boxed_slice(),
            capacity,
            mask: (capacity - 1) as u64,
            write_pos: AtomicU64::new(0),
            valid_start: AtomicU64::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        let w = self.write_pos.load(Ordering::Acquire);
        let start = self.valid_start.load(Ordering::Acquire);
        w.wrapping_sub(start).min(self.capacity as u64) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Wait-free push of interleaved stereo `i16` samples mixed down to mono.
    /// Called from the real-time SDL2 consumer callback so MilkDrop stays sample-accurate
    /// with speaker output (zero 200–3000 ms producer-side lead).
    pub fn push_stereo_i16(&self, interleaved: &[i16]) {
        const INV_TWO_I16: f32 = 1.0 / (2.0 * 32_768.0);
        let mut w = self.write_pos.load(Ordering::Relaxed);
        for frame in interleaved.as_chunks::<2>().0 {
            let mono = (f32::from(frame[0]) + f32::from(frame[1])) * INV_TWO_I16;
            self.samples[(w & self.mask) as usize].store(mono.to_bits(), Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write_pos.store(w, Ordering::Release);
    }

    /// Wait-free push of interleaved stereo `f32` samples mixed down to mono.
    pub fn push_stereo_f32(&self, interleaved: &[f32], gain: f32) {
        let mut w = self.write_pos.load(Ordering::Relaxed);
        for frame in interleaved.as_chunks::<2>().0 {
            let mono = (frame[0] + frame[1]) * 0.5 * gain;
            self.samples[(w & self.mask) as usize].store(mono.to_bits(), Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write_pos.store(w, Ordering::Release);
    }

    /// Wait-free push of interleaved stereo `f64` samples (matching upstream `vis::AudioTap::push`).
    pub fn push_stereo_f64(&self, interleaved: &[f64], gain: f32) {
        let mut w = self.write_pos.load(Ordering::Relaxed);
        for frame in interleaved.as_chunks::<2>().0 {
            let mono = ((frame[0] + frame[1]) * 0.5) as f32 * gain;
            self.samples[(w & self.mask) as usize].store(mono.to_bits(), Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write_pos.store(w, Ordering::Release);
    }

    /// Zero-allocation read of `dst.len()` mono samples ending `offset` samples
    /// before the newest, left-padded with silence when fewer samples are buffered.
    pub fn window_into(&self, dst: &mut [f32], offset: usize) {
        let count = dst.len();
        if count == 0 {
            return;
        }
        let w = self.write_pos.load(Ordering::Acquire);
        let start = self.valid_start.load(Ordering::Acquire);
        let available = w.wrapping_sub(start).min(self.capacity as u64) as usize;
        let end = available.saturating_sub(offset);
        let take_start = end.saturating_sub(count);
        let taken = end - take_start;
        let pad = count - taken;
        if pad > 0 {
            dst[..pad].fill(0.0);
        }
        let base = w
            .wrapping_sub(available as u64)
            .wrapping_add(take_start as u64);
        for (i, slot) in dst[pad..].iter_mut().enumerate() {
            let idx = (base.wrapping_add(i as u64) & self.mask) as usize;
            let bits = self.samples[idx].load(Ordering::Relaxed);
            *slot = f32::from_bits(bits);
        }
    }

    /// Returns `count` mono samples ending `lag` samples before the newest,
    /// left-padded with silence when fewer samples are buffered.
    pub fn window(&self, count: usize, lag: usize) -> Vec<f32> {
        let mut out = vec![0.0_f32; count];
        self.window_into(&mut out, lag);
        out
    }

    /// Wait-free clear of buffered tap history.
    pub fn clear(&self) {
        let w = self.write_pos.load(Ordering::Acquire);
        self.valid_start.store(w, Ordering::Release);
    }
}

/// Converts normalized `f32` audio samples to `i16` (`s16le`) with saturation.
#[inline]
pub fn f32_to_s16(sample: f32) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * 32767.0) as i16
}

/// Converts a normalized `f32` sample to `i16` (`s16le`) using zero-allocation 1-LSB
/// Triangular PDF (TPDF) dithering and nearest-integer rounding.
///
/// Digital silence (`|sample| <= 1e-7`) bypasses dither ("auto-black") so silent passages
/// remain bit-exact zero.
#[inline]
pub fn f32_to_s16_tpdf(sample: f32, prng_state: &mut u32) -> i16 {
    if sample.abs() <= 1e-7 {
        return 0;
    }
    let mut x = if *prng_state == 0 {
        0x6D2B_79F5
    } else {
        *prng_state
    };
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    let r1 = (x >> 8) as f32 * (1.0 / 16_777_216.0);
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    let r2 = (x >> 8) as f32 * (1.0 / 16_777_216.0);
    *prng_state = x;
    let dither = r1 - r2;
    let scaled = (sample.clamp(-1.0, 1.0) * 32767.0 + dither).round();
    scaled.clamp(-32768.0, 32767.0) as i16
}

/// Parses `SPOTIFAST_WEBOS_AUDIO_SAMPLES` into a power-of-two quantum in `[512, 2048]`.
pub fn parse_quantum_samples(raw: Option<&str>) -> u16 {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_BUFFER_SAMPLES;
    };
    let Ok(parsed) = val.parse::<u16>() else {
        return DEFAULT_BUFFER_SAMPLES;
    };
    if parsed == 0 {
        return DEFAULT_BUFFER_SAMPLES;
    }
    let clamped = parsed.clamp(MIN_BUFFER_SAMPLES, MAX_BUFFER_SAMPLES);
    clamped
        .next_power_of_two()
        .clamp(MIN_BUFFER_SAMPLES, MAX_BUFFER_SAMPLES)
}

/// Click-free 10 ms linear transport fade with sample-rate awareness and
/// continuous mid-fade reversal (never jumps gain when reversing direction).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TransportFade {
    #[default]
    Silent,
    FadingIn {
        pos: usize,
        total: usize,
        start_gain: f32,
    },
    Full,
    FadingOut {
        pos: usize,
        total: usize,
        start_gain: f32,
    },
}

impl TransportFade {
    /// Returns the instantaneous linear gain in `[0.0, 1.0]`.
    pub fn current_gain(&self) -> f32 {
        match *self {
            Self::Silent => 0.0,
            Self::Full => 1.0,
            Self::FadingIn {
                pos,
                total,
                start_gain,
            } => {
                let frac = (pos as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                (start_gain + (1.0 - start_gain) * frac).clamp(0.0, 1.0)
            }
            Self::FadingOut {
                pos,
                total,
                start_gain,
            } => {
                let frac = (pos as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                (start_gain * (1.0 - frac)).clamp(0.0, 1.0)
            }
        }
    }

    /// Starts a 10 ms fade-in at [`WEBOS_SAMPLE_RATE`], preserving current gain on reversal.
    pub fn fade_in(&mut self) {
        self.fade_in_at_rate(WEBOS_SAMPLE_RATE);
    }

    /// Starts a 10 ms fade-in at `sample_rate`, preserving current gain on reversal.
    pub fn fade_in_at_rate(&mut self, sample_rate: u32) {
        self.fade_in_ms(sample_rate, TRANSPORT_FADE_MS);
    }

    /// Starts a smooth linear fade-in of `duration_ms` at `sample_rate`,
    /// preserving current gain on reversal.
    pub fn fade_in_ms(&mut self, sample_rate: u32, duration_ms: u32) {
        let cur = self.current_gain();
        if cur >= 1.0 - 1e-6 {
            *self = Self::Full;
            return;
        }
        let full_frames = fade_frames_for_rate(sample_rate, duration_ms.max(TRANSPORT_FADE_MS));
        let remaining = ((full_frames as f32 * (1.0 - cur)).ceil() as usize).max(1);
        *self = Self::FadingIn {
            pos: 0,
            total: remaining,
            start_gain: cur,
        };
    }

    /// Starts a 10 ms fade-out at [`WEBOS_SAMPLE_RATE`], preserving current gain on reversal.
    pub fn fade_out(&mut self) {
        self.fade_out_at_rate(WEBOS_SAMPLE_RATE);
    }

    /// Starts a 10 ms fade-out at `sample_rate`, preserving current gain on reversal.
    pub fn fade_out_at_rate(&mut self, sample_rate: u32) {
        let cur = self.current_gain();
        if cur <= 1e-6 {
            *self = Self::Silent;
            return;
        }
        let full_frames = fade_frames_for_rate(sample_rate, TRANSPORT_FADE_MS);
        let remaining = ((full_frames as f32 * cur).ceil() as usize).max(1);
        *self = Self::FadingOut {
            pos: 0,
            total: remaining,
            start_gain: cur,
        };
    }

    /// Applies the current fade envelope in-place to interleaved stereo `f32` samples.
    pub fn apply_stereo(&mut self, samples: &mut [f32]) {
        for frame in samples.as_chunks_mut::<WEBOS_CHANNELS>().0 {
            match *self {
                Self::Full => break,
                Self::Silent => {
                    frame[0] = 0.0;
                    frame[1] = 0.0;
                }
                Self::FadingIn {
                    pos,
                    total,
                    start_gain,
                } => {
                    let next = pos + 1;
                    let frac = (next as f32 / total.max(1) as f32).min(1.0);
                    let gain = (start_gain + (1.0 - start_gain) * frac).min(1.0);
                    frame[0] *= gain;
                    frame[1] *= gain;
                    *self = if next >= total {
                        Self::Full
                    } else {
                        Self::FadingIn {
                            pos: next,
                            total,
                            start_gain,
                        }
                    };
                }
                Self::FadingOut {
                    pos,
                    total,
                    start_gain,
                } => {
                    let next = pos + 1;
                    let frac = (next as f32 / total.max(1) as f32).min(1.0);
                    let gain = (start_gain * (1.0 - frac)).max(0.0);
                    frame[0] *= gain;
                    frame[1] *= gain;
                    *self = if next >= total {
                        Self::Silent
                    } else {
                        Self::FadingOut {
                            pos: next,
                            total,
                            start_gain,
                        }
                    };
                }
            }
        }
    }
}

/// Diagnostic telemetry snapshot for the webOS audio pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioTelemetrySnapshot {
    pub sample_rate: u32,
    pub source_sample_rate: u32,
    pub channels: u8,
    pub quantum_samples: u16,
    pub paused: bool,
    pub focus_state: AudioFocusState,
    pub ring_buffered_ms: u32,
    pub written_frames: u64,
    pub played_frames: u64,
    pub flush_generation: u64,
    pub underrun_callbacks: u64,
    pub dropped_samples: u64,
    pub track_boundaries: u64,
    pub has_sdl_device: bool,
}

struct CallbackContext {
    ring: AudioRingBuffer,
    rt: Arc<RtAudioState>,
    in_callback: AtomicBool,
    shutting_down: AtomicBool,
}

/// Alignment-safe real-time stream writer for `sdl_audio_callback`.
///
/// # Safety
/// `stream` must be valid for writes of `len` bytes when `len > 0` and `!stream.is_null()`.
pub unsafe fn fill_sdl_audio_stream(
    ring: &AudioRingBuffer,
    rt: &RtAudioState,
    shutting_down: bool,
    stream: *mut u8,
    len: c_int,
) {
    if stream.is_null() || len <= 0 {
        return;
    }
    let byte_len = len as usize;
    if shutting_down {
        unsafe {
            std::ptr::write_bytes(stream, 0, byte_len);
        }
        return;
    }
    let sample_count = byte_len / std::mem::size_of::<i16>();
    if (stream as usize).is_multiple_of(std::mem::align_of::<i16>()) {
        let out = unsafe { std::slice::from_raw_parts_mut(stream.cast::<i16>(), sample_count) };
        ring.drain_into_with_rt(out, rt);
        super::ambient::mix_into_i16(out);
        if is_visualizer_active() {
            shared_audio_tap_ref().push_stereo_i16(out);
        }
        let written_bytes = sample_count * std::mem::size_of::<i16>();
        if written_bytes < byte_len {
            unsafe {
                std::ptr::write_bytes(stream.add(written_bytes), 0, byte_len - written_bytes);
            }
        }
    } else {
        // Unaligned SDL2 buffer fallback: drain into aligned stack scratch, then byte-copy.
        let mut aligned_buf = [0_i16; 1024];
        let mut remaining = sample_count;
        let mut byte_offset = 0usize;
        while remaining > 0 {
            let chunk_samples = remaining.min(aligned_buf.len());
            ring.drain_into_with_rt(&mut aligned_buf[..chunk_samples], rt);
            super::ambient::mix_into_i16(&mut aligned_buf[..chunk_samples]);
            if is_visualizer_active() {
                shared_audio_tap_ref().push_stereo_i16(&aligned_buf[..chunk_samples]);
            }
            let chunk_bytes = chunk_samples * std::mem::size_of::<i16>();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    aligned_buf.as_ptr().cast::<u8>(),
                    stream.add(byte_offset),
                    chunk_bytes,
                );
            }
            remaining -= chunk_samples;
            byte_offset += chunk_bytes;
        }
        if byte_offset < byte_len {
            unsafe {
                std::ptr::write_bytes(stream.add(byte_offset), 0, byte_len - byte_offset);
            }
        }
    }
}

/// Real-time SDL2 audio callback.
///
/// Strictly real-time safe on ARMv7 Cortex-A9: zero locks, zero allocations,
/// zero syscalls, zero panics, and alignment-safe for arbitrary `*mut u8` buffers.
unsafe extern "C" fn sdl_audio_callback(userdata: *mut c_void, stream: *mut u8, len: c_int) {
    if userdata.is_null() || stream.is_null() || len <= 0 {
        return;
    }
    let ctx = unsafe { &*(userdata as *const CallbackContext) };
    // Dekker handshake (SeqCst) paired with `SdlAudioHandle::drop` for weakly-ordered ARMv7.
    ctx.in_callback.store(true, Ordering::SeqCst);
    let shutting_down = ctx.shutting_down.load(Ordering::SeqCst);
    unsafe {
        fill_sdl_audio_stream(&ctx.ring, &ctx.rt, shutting_down, stream, len);
    }
    ctx.in_callback.store(false, Ordering::Release);
}

struct SdlAudioHandle {
    lib: *mut c_void,
    dev_id: u32,
    pause_fn: SdlPauseAudioDeviceFn,
    close_fn: SdlCloseAudioDeviceFn,
    status_fn: Option<SdlGetAudioDeviceStatusFn>,
    ctx_ptr: *mut CallbackContext,
    negotiated: NegotiatedAudioSpec,
}

unsafe impl Send for SdlAudioHandle {}
// SAFETY: All `&self` operations on `SdlAudioHandle` only call thread-safe SDL2
// device control/status APIs (`SDL_PauseAudioDevice`, `SDL_GetAudioDeviceStatus`);
// `ctx_ptr` and `lib` are only mutated/freed in `Drop` (`&mut self`).
unsafe impl Sync for SdlAudioHandle {}

impl SdlAudioHandle {
    fn is_stopped_unexpectedly(&self, expected_paused: bool) -> bool {
        if expected_paused {
            return false;
        }
        let Some(status_fn) = self.status_fn else {
            return false;
        };
        unsafe { status_fn(self.dev_id) == SDL_AUDIO_STOPPED }
    }
}

impl Drop for SdlAudioHandle {
    /// Strict teardown order:
    /// 1. Pause device (`SDL_PauseAudioDevice(dev, 1)`)
    /// 2. Signal callback shutdown & wait briefly for any active callback to exit
    /// 3. Close device (`SDL_CloseAudioDevice(dev)` — joins SDL audio thread)
    /// 4. Free `CallbackContext` userdata
    ///
    /// Note: `SDL_QuitSubSystem(SDL_INIT_AUDIO)` and `dlclose(libSDL2)` are
    /// intentionally never called mid-process because `libSDL2` is shared with
    /// the active Wayland/GLES2 window on LG webOS 3.5.
    fn drop(&mut self) {
        {
            let mut g = ACTIVE_SDL_PAUSE.lock().unwrap_or_else(|e| e.into_inner());
            if g.map(|(id, _)| id) == Some(self.dev_id) {
                *g = None;
            }
        }
        unsafe {
            (self.pause_fn)(self.dev_id, 1);
            (*self.ctx_ptr).shutting_down.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + CALLBACK_JOIN_TIMEOUT;
            while (*self.ctx_ptr).in_callback.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_micros(500));
            }
            (self.close_fn)(self.dev_id);
            let _ = self.lib;
            drop(Box::from_raw(self.ctx_ptr));
        }
    }
}

/// webOS 3.5 SDL2 audio output with dynamic polyphase resampling, atomic flush,
/// real-time fade/ducking envelopes, audio focus management, and wait-free visualizer tap.
pub struct WebOsAudioOutput {
    ring: AudioRingBuffer,
    rt: Arc<RtAudioState>,
    focus: Arc<AudioFocusController>,
    backpressure: Arc<BackpressureSignal>,
    resampler: Option<UniversalResampler>,
    source_sample_rate: u32,
    output_sample_rate: u32,
    output_channels: u8,
    requested_quantum_samples: u16,
    quantum_samples: u16,
    scratch_in_f32: Vec<f32>,
    scratch_f32: Vec<f32>,
    scratch_i16: Vec<i16>,
    paused: AtomicBool,
    stalled: AtomicBool,
    stall_count: AtomicU64,
    headless: bool,
    track_boundaries: AtomicU64,
    tap: Option<Arc<AudioTap>>,
    on_error: Option<AudioErrorHook>,
    last_error: Option<String>,
    sdl: Option<SdlAudioHandle>,
    last_reopen_attempt: Option<Instant>,
}

impl WebOsAudioOutput {
    /// Creates the audio output, opening an SDL2 audio device if available.
    pub fn new() -> Self {
        let requested_quantum_samples = parse_quantum_samples(
            std::env::var("SPOTIFAST_WEBOS_AUDIO_SAMPLES")
                .ok()
                .as_deref(),
        );
        let ring = AudioRingBuffer::new();
        let rt = Arc::new(RtAudioState::new(WEBOS_SAMPLE_RATE));
        let backpressure = Arc::new(BackpressureSignal::new());
        let focus = Arc::new(AudioFocusController::with_shared(
            Arc::clone(&rt),
            Arc::clone(&backpressure),
        ));

        let (sdl, negotiated, last_error) =
            match Self::try_open_sdl(&ring, &rt, requested_quantum_samples) {
                Ok(handle) => {
                    let spec = handle.negotiated;
                    (Some(handle), spec, None)
                }
                Err(err) => (
                    None,
                    NegotiatedAudioSpec {
                        sample_rate: WEBOS_SAMPLE_RATE,
                        channels: WEBOS_CHANNELS as u8,
                        format: AUDIO_S16LSB,
                        quantum_samples: requested_quantum_samples,
                    },
                    Some(err),
                ),
            };

        ring.set_channels(usize::from(negotiated.channels));
        rt.set_sample_rate(negotiated.sample_rate);

        Self {
            ring,
            rt,
            focus,
            backpressure,
            resampler: UniversalResampler::new(
                SOURCE_SAMPLE_RATE,
                negotiated.sample_rate,
                WEBOS_CHANNELS,
            )
            .ok(),
            source_sample_rate: SOURCE_SAMPLE_RATE,
            output_sample_rate: negotiated.sample_rate,
            output_channels: negotiated.channels,
            requested_quantum_samples,
            quantum_samples: negotiated.quantum_samples,
            scratch_in_f32: Vec::with_capacity(8192),
            scratch_f32: Vec::with_capacity(8192),
            scratch_i16: Vec::with_capacity(8192),
            paused: AtomicBool::new(true),
            stalled: AtomicBool::new(false),
            stall_count: AtomicU64::new(0),
            headless: false,
            track_boundaries: AtomicU64::new(0),
            tap: None,
            on_error: None,
            last_error,
            sdl,
            last_reopen_attempt: None,
        }
    }

    /// Creates a headless output without opening an SDL2 device (for unit & integration tests).
    pub fn headless() -> Self {
        Self::with_ring_capacity(DEFAULT_RING_CAPACITY)
    }

    /// Creates a headless output with a custom ring buffer capacity.
    pub fn with_ring_capacity(capacity: usize) -> Self {
        let ring = AudioRingBuffer::with_capacity(capacity);
        let rt = Arc::new(RtAudioState::new(WEBOS_SAMPLE_RATE));
        let backpressure = Arc::new(BackpressureSignal::new());
        let focus = Arc::new(AudioFocusController::with_shared(
            Arc::clone(&rt),
            Arc::clone(&backpressure),
        ));
        Self {
            ring,
            rt,
            focus,
            backpressure,
            resampler: UniversalResampler::new(
                SOURCE_SAMPLE_RATE,
                WEBOS_SAMPLE_RATE,
                WEBOS_CHANNELS,
            )
            .ok(),
            source_sample_rate: SOURCE_SAMPLE_RATE,
            output_sample_rate: WEBOS_SAMPLE_RATE,
            output_channels: WEBOS_CHANNELS as u8,
            requested_quantum_samples: DEFAULT_BUFFER_SAMPLES,
            quantum_samples: DEFAULT_BUFFER_SAMPLES,
            scratch_in_f32: Vec::with_capacity(8192),
            scratch_f32: Vec::with_capacity(8192),
            scratch_i16: Vec::with_capacity(8192),
            paused: AtomicBool::new(true),
            stalled: AtomicBool::new(false),
            stall_count: AtomicU64::new(0),
            headless: true,
            track_boundaries: AtomicU64::new(0),
            tap: None,
            on_error: None,
            last_error: None,
            sdl: None,
            last_reopen_attempt: None,
        }
    }

    pub fn with_error_hook(mut self, hook: AudioErrorHook) -> Self {
        self.on_error = Some(hook);
        self
    }

    pub fn set_error_hook(&mut self, hook: AudioErrorHook) {
        self.on_error = Some(hook);
    }

    pub fn with_tap(mut self, tap: Arc<AudioTap>) -> Self {
        self.tap = Some(tap);
        self
    }

    pub fn set_tap(&mut self, tap: Option<Arc<AudioTap>>) {
        self.tap = tap;
    }

    pub fn tap(&self) -> Option<&Arc<AudioTap>> {
        self.tap.as_ref()
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    fn report_error(&mut self, message: String) {
        self.last_error = Some(message.clone());
        if let Some(hook) = &self.on_error {
            hook(message);
        }
    }

    fn try_open_sdl(
        ring: &AudioRingBuffer,
        rt: &Arc<RtAudioState>,
        quantum_samples: u16,
    ) -> Result<SdlAudioHandle, String> {
        let mut last_detail: Option<String> = None;

        for cand in display::sdl2_candidate_paths() {
            let Ok(c_cand) = CString::new(cand.as_str()) else {
                continue;
            };
            unsafe {
                let _ = libc::dlerror();
                let lib = libc::dlopen(c_cand.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                if lib.is_null() {
                    continue;
                }
                let init_sub_sym = libc::dlsym(lib, c"SDL_InitSubSystem".as_ptr());
                let open_sym = libc::dlsym(lib, c"SDL_OpenAudioDevice".as_ptr());
                let pause_sym = libc::dlsym(lib, c"SDL_PauseAudioDevice".as_ptr());
                let close_sym = libc::dlsym(lib, c"SDL_CloseAudioDevice".as_ptr());
                let status_sym = libc::dlsym(lib, c"SDL_GetAudioDeviceStatus".as_ptr());
                let get_error_sym = libc::dlsym(lib, c"SDL_GetError".as_ptr());

                if init_sub_sym.is_null()
                    || open_sym.is_null()
                    || pause_sym.is_null()
                    || close_sym.is_null()
                {
                    // Never dlclose(libSDL2) mid-process: shared with active Wayland/GLES2 window.
                    continue;
                }

                let init_sub_fn: SdlInitSubSystemFn = std::mem::transmute(init_sub_sym);
                let open_fn: SdlOpenAudioDeviceFn = std::mem::transmute(open_sym);
                let pause_fn: SdlPauseAudioDeviceFn = std::mem::transmute(pause_sym);
                let close_fn: SdlCloseAudioDeviceFn = std::mem::transmute(close_sym);
                let status_fn: Option<SdlGetAudioDeviceStatusFn> = if status_sym.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*mut c_void, SdlGetAudioDeviceStatusFn>(status_sym))
                };
                let get_error_fn: Option<SdlGetErrorFn> = if get_error_sym.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*mut c_void, SdlGetErrorFn>(
                        get_error_sym,
                    ))
                };

                if init_sub_fn(SDL_INIT_AUDIO) != 0 {
                    if let Some(err_str) = read_sdl_error(get_error_fn) {
                        last_detail = Some(format!("SDL_InitSubSystem(AUDIO) failed: {err_str}"));
                    }
                    continue;
                }

                let ctx_ptr = Box::into_raw(Box::new(CallbackContext {
                    ring: ring.clone(),
                    rt: Arc::clone(rt),
                    in_callback: AtomicBool::new(false),
                    shutting_down: AtomicBool::new(false),
                }));
                let desired = SdlAudioSpec {
                    freq: WEBOS_SAMPLE_RATE as c_int,
                    format: AUDIO_S16LSB,
                    channels: WEBOS_CHANNELS as u8,
                    silence: 0,
                    samples: quantum_samples,
                    padding: 0,
                    size: 0,
                    callback: Some(sdl_audio_callback),
                    userdata: ctx_ptr.cast(),
                };
                let mut obtained = std::mem::zeroed::<SdlAudioSpec>();
                let dev_id = open_fn(std::ptr::null(), 0, &desired, &mut obtained, 0);
                if dev_id == 0 {
                    if let Some(err_str) = read_sdl_error(get_error_fn) {
                        last_detail = Some(format!("SDL_OpenAudioDevice failed: {err_str}"));
                    }
                    drop(Box::from_raw(ctx_ptr));
                    continue;
                }

                let negotiated = match validate_obtained_spec(
                    WEBOS_SAMPLE_RATE,
                    WEBOS_CHANNELS as u8,
                    quantum_samples,
                    obtained.freq,
                    obtained.format,
                    obtained.channels,
                    obtained.samples,
                ) {
                    Ok(spec) => spec,
                    Err(reason) => {
                        pause_fn(dev_id, 1);
                        close_fn(dev_id);
                        drop(Box::from_raw(ctx_ptr));
                        last_detail = Some(reason);
                        continue;
                    }
                };

                OUTPUT_SAMPLE_RATE.store(negotiated.sample_rate, Ordering::Release);
                {
                    let mut g = ACTIVE_SDL_PAUSE.lock().unwrap_or_else(|e| e.into_inner());
                    *g = Some((dev_id, pause_fn));
                }
                // Keep device running if ambient rain is already active; otherwise start paused.
                let start_paused = c_int::from(!super::ambient::is_playing());
                pause_fn(dev_id, start_paused);

                return Ok(SdlAudioHandle {
                    lib,
                    dev_id,
                    pause_fn,
                    close_fn,
                    status_fn,
                    ctx_ptr,
                    negotiated,
                });
            }
        }

        Err(last_detail.unwrap_or_else(|| NO_DEVICE.to_owned()))
    }

    /// Attempts to lazily reopen the SDL2 audio device if it was unavailable initially
    /// or stopped unexpectedly. No-op in headless mode.
    pub fn reopen_if_needed(&mut self) -> Result<bool, String> {
        if self.headless {
            return Ok(false);
        }
        let expected_paused = self.is_paused();
        let needs_reopen = match &self.sdl {
            None => true,
            Some(handle) => handle.is_stopped_unexpectedly(expected_paused),
        };
        if !needs_reopen {
            return Ok(false);
        }
        if self
            .last_reopen_attempt
            .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
        {
            return Ok(false);
        }
        self.last_reopen_attempt = Some(Instant::now());
        self.try_reopen()
    }

    /// Unconditionally closes any existing SDL2 device and opens a fresh one.
    /// Returns `Ok(true)` if reopened, `Ok(false)` in headless mode, or `Err` on failure.
    pub fn try_reopen(&mut self) -> Result<bool, String> {
        if self.headless {
            return Ok(false);
        }
        // Drop previous handle cleanly before opening a replacement.
        self.sdl = None;
        match Self::try_open_sdl(&self.ring, &self.rt, self.requested_quantum_samples) {
            Ok(handle) => {
                let negotiated = handle.negotiated;
                let format_changed = self.output_sample_rate != negotiated.sample_rate
                    || self.output_channels != negotiated.channels;
                self.output_sample_rate = negotiated.sample_rate;
                self.output_channels = negotiated.channels;
                self.quantum_samples = negotiated.quantum_samples;
                self.ring.set_channels(usize::from(negotiated.channels));
                self.rt.set_sample_rate(negotiated.sample_rate);
                if format_changed
                    && let Ok(resampler) = UniversalResampler::new(
                        self.source_sample_rate,
                        self.output_sample_rate,
                        WEBOS_CHANNELS,
                    )
                {
                    self.resampler = Some(resampler);
                }
                let paused = self.is_paused();
                MAIN_AUDIO_PAUSED.store(paused, Ordering::Release);
                let sdl_paused = paused && !super::ambient::is_playing();
                unsafe {
                    (handle.pause_fn)(handle.dev_id, c_int::from(sdl_paused));
                }
                self.sdl = Some(handle);
                self.last_error = None;
                Ok(true)
            }
            Err(err) => {
                self.report_error(err.clone());
                Err(err)
            }
        }
    }

    /// Updates the incoming source sample rate (validated in
    /// `MIN_SOURCE_SAMPLE_RATE..=MAX_SOURCE_SAMPLE_RATE`, i.e. `8_000..=384_000 Hz`)
    /// without reopening or pausing the SDL2 audio device.
    ///
    /// Uses [`UniversalResampler`] so coprime rates (e.g. `44_101 Hz -> 48_000 Hz`)
    /// automatically use the bounded-memory zero-trig LUT backend on ARMv7.
    /// Returns `false` if `hz` is outside the supported range.
    pub fn set_source_sample_rate(&mut self, hz: u32) -> bool {
        if !(MIN_SOURCE_SAMPLE_RATE..=MAX_SOURCE_SAMPLE_RATE).contains(&hz) {
            return false;
        }
        if hz == self.source_sample_rate {
            return true;
        }
        let Ok(resampler) = UniversalResampler::new(hz, self.output_sample_rate, WEBOS_CHANNELS)
        else {
            return false;
        };
        self.source_sample_rate = hz;
        self.resampler = Some(resampler);
        true
    }

    pub fn source_sample_rate(&self) -> u32 {
        self.source_sample_rate
    }

    pub fn output_sample_rate(&self) -> u32 {
        self.output_sample_rate
    }

    pub fn output_channels(&self) -> u8 {
        self.output_channels
    }

    pub fn queue_ahead_samples(&self) -> usize {
        queue_ahead_samples_for(self.output_sample_rate, self.output_channels)
    }

    /// Pushes interleaved stereo `f32` samples at the current [`Self::source_sample_rate`],
    /// resampling to [`Self::output_sample_rate`] and converting to `s16le`.
    pub fn push_f32(&mut self, samples: &[f32]) -> usize {
        self.prepare_output_f32(samples);
        self.convert_and_push_f32()
    }

    /// Pushes interleaved stereo `f32` samples with transport fade applied at output rate.
    pub fn push_f32_with_fade(&mut self, samples: &[f32], fade: &mut TransportFade) -> usize {
        self.prepare_output_f32(samples);
        fade.apply_stereo(&mut self.scratch_f32);
        self.convert_and_push_f32()
    }

    /// Pushes interleaved 44.1 kHz stereo `f32` samples, resampling to the output rate.
    pub fn push_44100_f32(&mut self, samples: &[f32]) -> usize {
        self.set_source_sample_rate(SOURCE_SAMPLE_RATE);
        self.push_f32(samples)
    }

    /// Pushes interleaved 44.1 kHz stereo `f32` samples with transport fade applied.
    pub fn push_44100_f32_with_fade(&mut self, samples: &[f32], fade: &mut TransportFade) -> usize {
        self.set_source_sample_rate(SOURCE_SAMPLE_RATE);
        self.push_f32_with_fade(samples, fade)
    }

    fn prepare_output_f32(&mut self, samples: &[f32]) {
        self.scratch_f32.clear();
        if let Some(resampler) = &mut self.resampler {
            resampler.process_into(samples, &mut self.scratch_f32);
        } else {
            self.scratch_f32.extend_from_slice(samples);
        }
    }

    fn convert_and_push_f32(&mut self) -> usize {
        self.scratch_i16.clear();
        if self.output_channels == 1 {
            self.scratch_i16.extend(
                self.scratch_f32
                    .as_chunks::<WEBOS_CHANNELS>()
                    .0
                    .iter()
                    .map(|frame| f32_to_s16((frame[0] + frame[1]) * 0.5)),
            );
        } else {
            self.scratch_i16
                .extend(self.scratch_f32.iter().copied().map(f32_to_s16));
        }
        self.ring.push_s16(&self.scratch_i16)
    }

    /// Applies pause/resume to the SDL2 audio device and notifies backpressure waiters.
    pub fn set_paused(&self, paused: bool) {
        MAIN_AUDIO_PAUSED.store(paused, Ordering::Release);
        let prev = self.paused.swap(paused, Ordering::AcqRel);
        if prev != paused
            && let Some(sdl) = &self.sdl
        {
            let sdl_paused = paused && !super::ambient::is_playing();
            unsafe {
                (sdl.pause_fn)(sdl.dev_id, c_int::from(sdl_paused));
            }
        }
        self.backpressure.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn is_user_paused(&self) -> bool {
        self.focus.is_user_paused()
    }

    pub fn set_focus_hook(&self, hook: Option<Arc<dyn WebOsAudioFocusHook>>) {
        self.focus.set_focus_hook(hook);
    }

    pub fn try_ensure_active_for_write(&self) -> Option<(AudioFocusState, bool)> {
        self.focus.try_ensure_active_for_write()
    }

    /// Unpauses the SDL2 device only if focus is still active and not user-paused.
    pub fn unpause_if_active(&self) -> bool {
        if self.is_user_paused()
            || !matches!(
                self.focus_state(),
                AudioFocusState::Acquired | AudioFocusState::Ducking
            )
        {
            return false;
        }
        self.set_paused(false);
        true
    }

    /// Acquires audio focus and unpauses playback with a smooth 10 ms RT fade-in.
    pub fn acquire_focus(&self) -> AudioFocusState {
        let state = self.focus.acquire_focus();
        self.set_paused(false);
        state
    }

    /// Releases audio focus with a click-free fade-out and pauses the SDL2 device.
    pub fn release_focus(&self) {
        self.focus.release_focus();
        self.wait_for_rt_fade_out_if_live();
        self.set_paused(true);
    }

    /// Explicit user pause (prevents auto-resume when returning from background).
    pub fn user_pause(&self) {
        self.focus.user_pause();
        self.wait_for_rt_fade_out_if_live();
        self.set_paused(true);
    }

    /// Explicit user resume after a user pause.
    pub fn user_resume(&self) -> AudioFocusState {
        self.acquire_focus()
    }

    /// Handles webOS app backgrounding / minimize / HDMI input switch:
    /// initiates a click-free 10 ms fade-out, pauses SDL2 (0% CPU), and marks
    /// [`AudioFocusState::PausedByLifecycle`].
    pub fn on_lifecycle_background(&self) {
        let was_playing = self.focus.on_lifecycle_background();
        if was_playing {
            self.wait_for_rt_fade_out_if_live();
        }
        self.set_paused(true);
    }

    /// Handles returning to foreground on webOS: re-acquires focus and resumes with a
    /// smooth 10 ms fade-in **only** if playback was active before backgrounding.
    pub fn on_lifecycle_foreground(&self) -> bool {
        let should_resume = self.focus.on_lifecycle_foreground();
        if should_resume {
            self.set_paused(false);
        } else {
            self.set_paused(true);
        }
        should_resume
    }

    /// Handles external audio focus loss (transient or permanent).
    pub fn on_focus_lost(&self, transient: bool) {
        let was_playing = self.focus.on_focus_lost(transient);
        if was_playing {
            self.wait_for_rt_fade_out_if_live();
        }
        self.set_paused(true);
    }

    /// Handles external audio focus regained (resumes only after transient loss).
    pub fn on_focus_regained(&self) -> bool {
        let should_resume = self.focus.on_focus_regained();
        if should_resume {
            self.set_paused(false);
        } else {
            self.set_paused(true);
        }
        should_resume
    }

    /// Enables or disables smooth RT audio ducking (default 0.25x gain).
    pub fn set_ducking(&self, duck: bool) {
        self.focus.set_ducking(duck);
    }

    pub fn is_ducking(&self) -> bool {
        self.focus.is_ducking()
    }

    pub fn focus_state(&self) -> AudioFocusState {
        self.focus.state()
    }

    pub fn focus_controller(&self) -> Arc<AudioFocusController> {
        Arc::clone(&self.focus)
    }

    pub fn rt_state(&self) -> &Arc<RtAudioState> {
        &self.rt
    }

    /// Waits up to `FADE_OUT_WAIT_TIMEOUT` for a live SDL2 callback to complete
    /// the 10 ms fade-out before pausing the hardware device.
    fn wait_for_rt_fade_out_if_live(&self) {
        if self.sdl.is_none() || self.is_paused() || self.rt.transport_fade.is_silent() {
            return;
        }
        let deadline = Instant::now() + FADE_OUT_WAIT_TIMEOUT;
        while !self.rt.transport_fade.is_silent() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            let wait = self
                .rt
                .transport_fade
                .remaining_ramp_duration()
                .min(remaining);
            std::thread::sleep(wait);
        }
    }

    /// Requests a lock-free atomic flush and immediately wakes any backpressure waiter.
    pub fn request_flush(&self) -> u64 {
        let flush_gen = self.ring.request_flush();
        self.backpressure.notify_all();
        flush_gen
    }

    /// Stops playback cleanly: fades out smoothly (`STOP_FADE_MS`), pauses SDL2
    /// (`SDL_PauseAudioDevice(dev, 1)` for 0% CPU), flushes the ring buffer
    /// atomically, and wakes any backpressure waiter.
    pub fn stop_and_flush(&self) {
        self.rt.transport_fade.ramp_to(0.0, STOP_FADE_MS);
        self.wait_for_rt_fade_out_if_live();
        MAIN_AUDIO_PAUSED.store(true, Ordering::Release);
        self.paused.store(true, Ordering::Release);
        self.stalled.store(false, Ordering::Release);
        if let Some(sdl) = &self.sdl {
            let sdl_paused = !super::ambient::is_playing();
            unsafe {
                (sdl.pause_fn)(sdl.dev_id, c_int::from(sdl_paused));
            }
        }
        let _ = self.ring.request_flush();
        if let Some(tap) = &self.tap {
            tap.clear();
        }
        self.focus.release_focus();
    }

    /// Soft-flushes queued PCM on a track transition without pausing the SDL2
    /// hardware device or releasing webOS audio focus. Rapid `SDL_PauseAudioDevice`
    /// toggles during `Next`/`Previous` can destabilize webOS 3.5 `audiod`.
    pub fn flush_for_track_change(&self) {
        self.rt.transport_fade.ramp_to(0.0, STOP_FADE_MS);
        self.wait_for_rt_fade_out_if_live();
        self.stalled.store(false, Ordering::Release);
        let _ = self.ring.request_flush();
        self.backpressure.notify_all();
        if let Some(tap) = &self.tap {
            tap.clear();
        }
    }

    /// Ensures the RT transport fade envelope is ramped back to `1.0` whenever
    /// playback resumes after [`Self::flush_for_track_change`] ramped it to `0.0`
    /// while keeping audio focus acquired and SDL2 running.
    #[inline]
    pub fn ensure_transport_fade_open(&self) {
        if self.rt.transport_fade.target_gain() < 0.999 {
            self.rt.transport_fade.ramp_to(1.0, TRANSPORT_FADE_MS);
        }
    }

    /// Marks a gapless track boundary without flushing, fading, or resetting DSP state.
    pub fn mark_track_boundary(&self) {
        self.track_boundaries.fetch_add(1, Ordering::Relaxed);
    }

    pub fn track_boundaries(&self) -> u64 {
        self.track_boundaries.load(Ordering::Relaxed)
    }

    /// Paces a discarded packet while paused, backgrounded, or focus-lost so the
    /// decoder thread never spins at 100% CPU or races to `EndOfTrack` (matches
    /// upstream `src/sink.rs:837-845`). Wakes immediately on resume, stop, or flush.
    pub fn pace_paused_packet(&self, frames: usize, sample_rate: u32) {
        if frames == 0 {
            return;
        }
        let duration = Duration::from_secs_f64(frames as f64 / f64::from(sample_rate.max(1)))
            .clamp(Duration::from_millis(1), BACKPRESSURE_TIMEOUT);
        let start_flush_gen = self.ring.flush_generation();
        let deadline = Instant::now() + duration;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            if self.ring.flush_generation() != start_flush_gen {
                break;
            }
            let focus = self.focus_state();
            if !self.is_paused()
                && !self.is_user_paused()
                && matches!(focus, AudioFocusState::Acquired | AudioFocusState::Ducking)
            {
                break;
            }
            self.backpressure.wait_timeout(remaining);
        }
    }

    /// Returns `true` if the audio output device stalled (no `played_frames` progress
    /// during backpressure timeout while unpaused).
    pub fn is_stalled(&self) -> bool {
        self.stalled.load(Ordering::Acquire)
    }

    pub fn stall_count(&self) -> u64 {
        self.stall_count.load(Ordering::Relaxed)
    }

    pub fn played_frames(&self) -> u64 {
        self.ring.played_frames()
    }

    pub fn written_frames(&self) -> u64 {
        self.ring.written_frames()
    }

    pub fn ring_buffered_ms(&self) -> u32 {
        let buffered_samples = self.ring.len() as u64;
        let samples_per_sec =
            u64::from(self.output_sample_rate.max(1)) * u64::from(self.output_channels.max(1));
        ((buffered_samples * 1000) / samples_per_sec) as u32
    }

    /// Cumulative playback position in milliseconds based on `played_frames()`.
    pub fn played_position_ms(&self) -> u64 {
        (self.ring.played_frames() * 1000) / u64::from(self.output_sample_rate.max(1))
    }

    /// Waits for ring buffer queue-ahead room (matching upstream 200 ms target),
    /// aborting immediately if paused or if a flush occurs, and detecting stalled
    /// audio devices when `played_frames()` fails to advance within `BACKPRESSURE_TIMEOUT`.
    ///
    /// Returns `true` if the flush generation changed while waiting (caller should
    /// discard stale samples).
    pub fn wait_for_backpressure(&self, start_flush_gen: u64) -> bool {
        let queue_ahead = self.queue_ahead_samples();
        let start_played = self.ring.played_frames();
        let ch = usize::from(self.output_channels.max(1));
        let rate = u64::from(self.output_sample_rate.max(1));
        let deadline = Instant::now() + BACKPRESSURE_TIMEOUT;
        while !self.is_paused() && self.ring.flush_generation() == start_flush_gen {
            let queued = self.ring.len();
            if queued <= queue_ahead {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let excess_frames = queued.saturating_sub(queue_ahead) / ch;
            let wait_ms = ((excess_frames as u64 * 1_000) / rate)
                .clamp(BACKPRESSURE_MIN_WAIT_MS, BACKPRESSURE_MAX_WAIT_MS);
            let remaining = deadline.saturating_duration_since(now);
            self.backpressure
                .wait_timeout(Duration::from_millis(wait_ms).min(remaining));
        }
        if self.ring.flush_generation() != start_flush_gen {
            self.stalled.store(false, Ordering::Release);
            return true;
        }
        let stalled = !self.is_paused()
            && self.ring.len() > queue_ahead
            && self.ring.played_frames() == start_played;
        self.stalled.store(stalled, Ordering::Release);
        if stalled {
            self.stall_count.fetch_add(1, Ordering::Relaxed);
        }
        false
    }

    /// Simulates one real-time SDL2 audio callback draining into `out` with RT envelopes.
    /// Useful for deterministic headless testing of fades, ducking, and atomic flush.
    pub fn drain_rt_callback(&self, out: &mut [i16]) {
        self.ring.drain_into_with_rt(out, &self.rt);
    }

    pub fn ring(&self) -> &AudioRingBuffer {
        &self.ring
    }

    pub fn has_sdl_device(&self) -> bool {
        self.sdl.is_some()
    }

    pub fn quantum_samples(&self) -> u16 {
        self.quantum_samples
    }

    pub fn telemetry(&self) -> AudioTelemetrySnapshot {
        let ring_buffered_ms = self.ring_buffered_ms();
        AudioTelemetrySnapshot {
            sample_rate: self.output_sample_rate,
            source_sample_rate: self.source_sample_rate,
            channels: self.output_channels,
            quantum_samples: self.quantum_samples,
            paused: self.is_paused(),
            focus_state: self.focus_state(),
            ring_buffered_ms,
            written_frames: self.ring.written_frames(),
            played_frames: self.ring.played_frames(),
            flush_generation: self.ring.flush_generation(),
            underrun_callbacks: self.ring.underrun_callbacks(),
            dropped_samples: self.ring.dropped_samples(),
            track_boundaries: self.track_boundaries(),
            has_sdl_device: self.has_sdl_device(),
        }
    }
}

impl Default for WebOsAudioOutput {
    fn default() -> Self {
        Self::new()
    }
}

unsafe fn read_sdl_error(get_error_fn: Option<SdlGetErrorFn>) -> Option<String> {
    let get_error = get_error_fn?;
    let ptr = unsafe { get_error() };
    if ptr.is_null() {
        return None;
    }
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Linear output-stage volume ramp (30 ms, matching upstream `src/sink.rs`).
#[derive(Clone, Copy, Debug)]
struct VolumeRamp {
    current: f32,
    target: f32,
    remaining: u32,
    sample_rate: u32,
}

impl Default for VolumeRamp {
    fn default() -> Self {
        Self::new(1.0)
    }
}

impl VolumeRamp {
    fn new(initial: f32) -> Self {
        let clamped = initial.clamp(0.0, 1.0);
        Self {
            current: clamped,
            target: clamped,
            remaining: 0,
            sample_rate: SOURCE_SAMPLE_RATE,
        }
    }

    #[inline]
    fn is_stationary_at(&self, target: f32, sample_rate: u32) -> bool {
        let target = target.clamp(0.0, 1.0);
        let rate = sample_rate.max(1);
        self.remaining == 0
            && rate == self.sample_rate
            && (target - self.target).abs() <= 1e-6
            && (target - self.current).abs() <= 1e-6
    }

    #[inline]
    fn next_gain(&mut self, target: f32, sample_rate: u32) -> f32 {
        let target = target.clamp(0.0, 1.0);
        let rate = sample_rate.max(1);
        if (target - self.target).abs() > 1e-6 || rate != self.sample_rate {
            self.target = target;
            self.sample_rate = rate;
            self.remaining =
                fade_frames_for_rate(rate, VOLUME_RAMP_MS).min(u32::MAX as usize) as u32;
        }
        let gain = self.current;
        if self.remaining > 0 {
            self.current += (self.target - self.current) / self.remaining as f32;
            self.remaining -= 1;
            if self.remaining == 0 {
                self.current = self.target;
            }
        }
        gain
    }
}

/// `librespot_playback::audio_backend::Sink` implementation for LG webOS 3.5.
pub struct WebOsAudioSink {
    output: WebOsAudioOutput,
    eq_shared: SharedEq,
    eq: EqProcessor,
    auto_eq: super::auto_eq::AutoEqEngine,
    karaoke: KaraokeProcessor,
    limiter: LimiterF32,
    limiter_rate: u32,
    dither_state: u32,
    sleep_peak_env: f32,
    sleep_peak_rate: u32,
    sleep_peak_attack: f32,
    sleep_peak_release: f32,
    fade: TransportFade,
    volume: Arc<AtomicU32>,
    normalisation_factor: Arc<AtomicU32>,
    volume_ramp: VolumeRamp,
    crossfade: CrossfadeEngine,
    mix_last_yield_at: Option<Instant>,
}

impl WebOsAudioSink {
    pub fn new(eq: SharedEq) -> Self {
        Self::with_output(WebOsAudioOutput::new().with_tap(shared_audio_tap()), eq)
    }

    pub fn with_output(output: WebOsAudioOutput, eq: SharedEq) -> Self {
        let source_rate = output.source_sample_rate();
        let out_rate = output.output_sample_rate();
        Self {
            output,
            eq: EqProcessor::at_rate(Arc::clone(&eq), source_rate),
            auto_eq: super::auto_eq::AutoEqEngine::new(source_rate),
            eq_shared: eq,
            karaoke: KaraokeProcessor::new(source_rate),
            limiter: LimiterF32::new(out_rate as f32),
            limiter_rate: out_rate,
            dither_state: 0x6D2B_79F5,
            sleep_peak_env: 0.0,
            sleep_peak_rate: 0,
            sleep_peak_attack: 0.0,
            sleep_peak_release: 0.0,
            fade: TransportFade::Silent,
            volume: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            normalisation_factor: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            volume_ramp: VolumeRamp::new(1.0),
            crossfade: CrossfadeEngine::new(),
            mix_last_yield_at: None,
        }
    }

    pub fn with_volume(self, volume: f32) -> Self {
        self.set_volume(volume);
        self
    }

    pub fn set_volume(&self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.volume.store(clamped.to_bits(), Ordering::Release);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Acquire)).clamp(0.0, 1.0)
    }

    pub fn with_normalisation_factor(self, factor: f32) -> Self {
        self.set_normalisation_factor(factor);
        self
    }

    pub fn set_normalisation_factor(&self, factor: f32) {
        let valid = if factor.is_finite() && factor >= 0.0 {
            factor
        } else {
            1.0
        };
        self.normalisation_factor
            .store(valid.to_bits(), Ordering::Release);
    }

    pub fn normalisation_factor(&self) -> f32 {
        f32::from_bits(self.normalisation_factor.load(Ordering::Acquire))
    }

    pub fn with_focus_hook(self, hook: Arc<dyn WebOsAudioFocusHook>) -> Self {
        self.output.set_focus_hook(Some(hook));
        self
    }

    pub fn set_focus_hook(&self, hook: Option<Arc<dyn WebOsAudioFocusHook>>) {
        self.output.set_focus_hook(hook);
    }

    pub fn with_error_hook(mut self, hook: AudioErrorHook) -> Self {
        self.output.set_error_hook(hook);
        self
    }

    pub fn set_error_hook(&mut self, hook: AudioErrorHook) {
        self.output.set_error_hook(hook);
    }

    pub fn with_tap(mut self, tap: Arc<AudioTap>) -> Self {
        self.output.set_tap(Some(tap));
        self
    }

    pub fn set_tap(&mut self, tap: Option<Arc<AudioTap>>) {
        self.output.set_tap(tap);
    }

    pub fn tap(&self) -> Option<&Arc<AudioTap>> {
        self.output.tap()
    }

    /// Updates the incoming source sample rate (`8_000..=384_000 Hz`) without
    /// reopening the SDL2 device. Returns `false` if `hz` is out of range.
    pub fn set_source_sample_rate(&mut self, hz: u32) -> bool {
        if hz == self.output.source_sample_rate() {
            return true;
        }
        if !self.output.set_source_sample_rate(hz) {
            return false;
        }
        self.eq = EqProcessor::at_rate(Arc::clone(&self.eq_shared), hz);
        self.auto_eq.set_sample_rate(hz);
        true
    }

    pub fn played_frames(&self) -> u64 {
        self.output.played_frames()
    }

    pub fn written_frames(&self) -> u64 {
        self.output.written_frames()
    }

    pub fn ring_buffered_ms(&self) -> u32 {
        self.output.ring_buffered_ms()
    }

    pub fn played_position_ms(&self) -> u64 {
        self.output.played_position_ms()
    }

    pub fn is_stalled(&self) -> bool {
        self.output.is_stalled()
    }

    /// Marks a gapless track boundary: preserves resampler, EQ, limiter, and fade
    /// continuity with zero flush and zero pause.
    pub fn mark_track_boundary(&mut self) {
        self.output.mark_track_boundary();
        self.auto_eq.on_new_track();
    }

    /// Performs a lock-free seek flush: discards stale queued audio and resets
    /// processing filters without pausing or closing the SDL2 device.
    pub fn flush_for_seek(&mut self) -> u64 {
        let flush_gen = self.output.request_flush();
        self.eq.reset();
        self.karaoke.reset_filter();
        self.limiter.reset();
        self.reset_resampler();
        if let Some(tap) = self.output.tap() {
            tap.clear();
        }
        self.clear_crossfade_state();
        self.fade.fade_in_at_rate(self.output.output_sample_rate());
        flush_gen
    }

    fn clear_crossfade_state(&mut self) {
        self.crossfade.clear();
    }

    fn reset_dsp_for_new_track(&mut self) {
        self.eq.reset();
        self.auto_eq.on_new_track();
        self.karaoke.reset_filter();
        self.limiter.reset();
        self.reset_resampler();
    }

    /// Applies live volume ramp, sleep fade, and sleep peak ceiling to stereo `f32` samples
    /// at `rate` Hz. Running this AFTER crossfade mixing guarantees live volume/sleep changes
    /// affect both tracks equally and the combined sum obeys `sleep_peak_cap`.
    fn apply_volume_and_sleep(&mut self, buf: &mut [f32], vol: f32, rate: u32) {
        let peak_cap = sleep_peak_cap();
        let sleep_fade = sleep_fade_gain();
        if let Some(cap) = peak_cap {
            let safe_rate = rate.max(1);
            if self.sleep_peak_rate != safe_rate {
                self.sleep_peak_rate = safe_rate;
                self.sleep_peak_attack = 1.0 - (-1.0 / (0.002 * safe_rate as f32)).exp();
                self.sleep_peak_release = 1.0 - (-1.0 / (0.160 * safe_rate as f32)).exp();
            }
            let attack = self.sleep_peak_attack;
            let release = self.sleep_peak_release;
            let stationary = self.volume_ramp.is_stationary_at(vol, safe_rate);
            let flat_gain = self.volume_ramp.current * sleep_fade;
            for frame in buf.as_chunks_mut::<WEBOS_CHANNELS>().0 {
                let gain = if stationary {
                    flat_gain
                } else {
                    self.volume_ramp.next_gain(vol, safe_rate) * sleep_fade
                };
                frame[0] *= gain;
                frame[1] *= gain;
                let peak = frame[0].abs().max(frame[1].abs());
                let coeff = if peak > self.sleep_peak_env {
                    attack
                } else {
                    release
                };
                self.sleep_peak_env += (peak - self.sleep_peak_env) * coeff;
                if self.sleep_peak_env > cap {
                    let lim_gain = cap / self.sleep_peak_env.max(1e-6);
                    frame[0] *= lim_gain;
                    frame[1] *= lim_gain;
                }
                frame[0] = frame[0].clamp(-cap, cap);
                frame[1] = frame[1].clamp(-cap, cap);
            }
        } else {
            self.sleep_peak_env = 0.0;
            if self.volume_ramp.is_stationary_at(vol, rate) {
                let total_gain = self.volume_ramp.current * sleep_fade;
                if (total_gain - 1.0).abs() > 1e-6 {
                    for sample in buf.iter_mut() {
                        *sample *= total_gain;
                    }
                }
            } else {
                for frame in buf.as_chunks_mut::<WEBOS_CHANNELS>().0 {
                    let gain = self.volume_ramp.next_gain(vol, rate) * sleep_fade;
                    frame[0] *= gain;
                    frame[1] *= gain;
                }
            }
        }
    }

    fn reset_resampler(&mut self) {
        if let Some(resampler) = &mut self.output.resampler {
            resampler.reset();
        }
    }

    pub fn acquire_focus(&self) -> AudioFocusState {
        self.output.acquire_focus()
    }

    pub fn release_focus(&self) {
        self.output.release_focus();
    }

    pub fn user_pause(&self) {
        self.output.user_pause();
    }

    pub fn user_resume(&self) -> AudioFocusState {
        self.output.user_resume()
    }

    pub fn on_lifecycle_background(&self) {
        self.output.on_lifecycle_background();
    }

    pub fn on_lifecycle_foreground(&self) -> bool {
        self.output.on_lifecycle_foreground()
    }

    pub fn on_focus_lost(&self, transient: bool) {
        self.output.on_focus_lost(transient);
    }

    pub fn on_focus_regained(&self) -> bool {
        self.output.on_focus_regained()
    }

    pub fn set_ducking(&self, duck: bool) {
        self.output.set_ducking(duck);
    }

    pub fn focus_state(&self) -> AudioFocusState {
        self.output.focus_state()
    }

    pub fn focus_controller(&self) -> Arc<AudioFocusController> {
        self.output.focus_controller()
    }

    pub fn telemetry(&self) -> AudioTelemetrySnapshot {
        self.output.telemetry()
    }

    pub fn output(&self) -> &WebOsAudioOutput {
        &self.output
    }

    pub fn output_mut(&mut self) -> &mut WebOsAudioOutput {
        &mut self.output
    }
}

impl Sink for WebOsAudioSink {
    /// Never fails (matching upstream `src/sink.rs`): an output that cannot open
    /// is reported on the first `write` instead so librespot never aborts.
    fn start(&mut self) -> SinkResult<()> {
        if let Err(err) = self.output.reopen_if_needed() {
            log::debug!("webOS audio output not open at start: {err}");
        }
        let out_rate = self.output.output_sample_rate();
        let underruns = self.output.ring().underrun_callbacks();
        if self.crossfade.is_mixing() && self.crossfade.has_tail() {
            // Duplicate `start()` call from librespot while crossfade is already active:
            // keep mixing intact instead of wiping the outgoing tail.
            self.fade = TransportFade::Full;
        } else if self.crossfade.try_activate_on_start(out_rate, underruns) {
            // Reset EQ, limiter look-ahead delay line (~8 ms), and resampler FIR state so
            // zero stale Track A samples leak into the start of Track B.
            self.reset_dsp_for_new_track();
            self.fade = TransportFade::Full;
        } else {
            self.clear_crossfade_state();
            let fade_ms = track_transition_fade_ms().max(TRANSPORT_FADE_MS);
            self.fade.fade_in_ms(out_rate, fade_ms);
        }
        if self.output.is_paused()
            || !matches!(
                self.output.focus_state(),
                AudioFocusState::Acquired | AudioFocusState::Ducking
            )
        {
            self.output.acquire_focus();
        } else {
            self.output.ensure_transport_fade_open();
        }
        Ok(())
    }

    fn stop(&mut self) -> SinkResult<()> {
        if self.crossfade.should_preserve_on_stop() {
            // Preserve the captured outgoing tail and live ring buffer across the
            // brief track load so the next `start()` or `write()` overlaps seamlessly.
            return Ok(());
        }
        self.clear_crossfade_state();
        // Keep the SDL2 audio device open and running (emitting silence from the flushed
        // ring buffer) across track switches. Rapid `SDL_PauseAudioDevice(1)/(0)` toggles
        // during Next/Previous destabilize webOS 3.5 `audiod` and can reboot/power off the TV.
        self.output.flush_for_track_change();
        // Reset producer fade to Silent so the next `start()` always ramps 0.0 -> 1.0.
        self.fade = TransportFade::Silent;
        self.reset_dsp_for_new_track();
        self.sleep_peak_env = 0.0;
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        let _ = converter;
        let samples = packet
            .samples()
            .map_err(|error| SinkError::OnWrite(error.to_string()))?;
        if samples.is_empty() {
            return Ok(());
        }

        if let Err(err) = self.output.reopen_if_needed() {
            return Err(SinkError::ConnectionRefused(err));
        }
        if !self.output.headless && !self.output.has_sdl_device() {
            let msg = self
                .output
                .last_error
                .clone()
                .unwrap_or_else(|| NO_DEVICE.to_owned());
            self.output.report_error(msg.clone());
            return Err(SinkError::ConnectionRefused(msg));
        }

        // Atomic CAS focus/pause check prevents TOCTOU race with concurrent
        // `user_pause()` or `on_lifecycle_background()`.
        let Some((_focus_state, newly_activated)) = self.output.try_ensure_active_for_write()
        else {
            let frames = samples.len() / WEBOS_CHANNELS;
            self.output
                .pace_paused_packet(frames, self.output.source_sample_rate());
            return Ok(());
        };
        if newly_activated || self.output.is_paused() {
            self.fade.fade_in_at_rate(self.output.output_sample_rate());
            if !self.output.unpause_if_active() {
                let frames = samples.len() / WEBOS_CHANNELS;
                self.output
                    .pace_paused_packet(frames, self.output.source_sample_rate());
                return Ok(());
            }
        }
        self.output.ensure_transport_fade_open();

        let out_rate = self.output.output_sample_rate();

        // Zero-overhead fast path when crossfade is idle: single Relaxed load, zero RMWs.
        if !self.crossfade.is_idle_fast() {
            let buffered = self.output.ring().len();
            let underruns = self.output.ring().underrun_callbacks();
            self.crossfade
                .poll_capture_trigger(out_rate, buffered, underruns);
            if self.crossfade.try_activate_handoff(out_rate, underruns) {
                // Reset EQ, limiter look-ahead delay line, and resampler FIR state so zero
                // stale Track A samples leak into the start of Track B.
                self.reset_dsp_for_new_track();
                self.fade = TransportFade::Full;
            }
            if self.crossfade.is_waiting_handoff() {
                // Outgoing tail is already captured: discard leftover Track A frames before
                // DSP/resampling so CPU drops to ~0% while Track B loads over Wi-Fi.
                if !self.output.headless {
                    std::thread::sleep(Duration::from_millis(4));
                }
                return Ok(());
            }
        }

        let start_flush_gen = self.output.ring().flush_generation();
        let norm = self.normalisation_factor();
        let vol = self.volume();

        self.output.scratch_in_f32.clear();
        if (norm - 1.0).abs() > 1e-6 {
            self.output
                .scratch_in_f32
                .extend(samples.iter().map(|&s| (s as f32) * norm));
        } else {
            self.output
                .scratch_in_f32
                .extend(samples.iter().map(|&s| s as f32));
        }

        // Per-track DSP: Auto-EQ -> EQ -> Karaoke -> Resampler -> Limiter(full_scale = 1.0)
        // -> Crossfade -> Volume/Sleep -> TPDF s16.
        // Running Limiter AFTER Resampler catches 44.1 -> 48 kHz inter-sample peaks before
        // quantization, and applying Volume/Sleep AFTER Crossfade guarantees:
        // 1. Live volume & sleep-fade changes affect BOTH tracks seamlessly during a 1–12 s fade.
        // 2. Auto-EQ, Karaoke, and pre-volume tail storage see full-scale signal at any volume.
        // 3. Sleep peak ceiling applies cleanly to the combined mixed output.
        self.auto_eq.process_stereo_f32(&self.output.scratch_in_f32);
        let auto_active = self.auto_eq.is_active();
        let auto_preamp = self.auto_eq.live_preamp_db();
        let auto_bands = *self.auto_eq.live_bands_db();
        self.eq.process_f32_with_offset(
            &mut self.output.scratch_in_f32,
            auto_preamp,
            &auto_bands,
            auto_active,
        );
        let in_rate = self.output.source_sample_rate();
        self.karaoke
            .process_f32(&mut self.output.scratch_in_f32, in_rate);

        self.output.scratch_f32.clear();
        if let Some(resampler) = &mut self.output.resampler {
            resampler.process_into(&self.output.scratch_in_f32, &mut self.output.scratch_f32);
        } else {
            self.output
                .scratch_f32
                .extend_from_slice(&self.output.scratch_in_f32);
        }
        if self.limiter_rate != out_rate {
            self.limiter_rate = out_rate;
            self.limiter = LimiterF32::new(out_rate as f32);
        }
        self.limiter.process_f32(&mut self.output.scratch_f32, 1.0);

        // Capture branch (active only during the net cushion + tail capture window).
        if self.crossfade.is_capturing() {
            let ring_buffered = self.output.ring().len();
            let underruns = self.output.ring().underrun_callbacks();
            match self.crossfade.process_capture_packet(
                &self.output.scratch_f32,
                ring_buffered,
                underruns,
            ) {
                CaptureStep::PassThrough => {}
                CaptureStep::DropWaitingHandoff => {
                    if !self.output.headless {
                        std::thread::sleep(Duration::from_millis(4));
                    }
                    return Ok(());
                }
                CaptureStep::AbsorbedIntoTail { should_yield } => {
                    if should_yield && !self.output.headless {
                        if current_ring_buffered_ms() >= 900 {
                            std::thread::sleep(Duration::from_millis(2));
                        } else {
                            std::thread::yield_now();
                        }
                    }
                    return Ok(());
                }
                CaptureStep::CushionSlice {
                    cushion_len,
                    should_yield,
                } => {
                    let mut cushion_buf = std::mem::take(&mut self.output.scratch_f32);
                    self.apply_volume_and_sleep(&mut cushion_buf[..cushion_len], vol, out_rate);
                    if let Some(tap) = &self.output.tap
                        && (self.output.headless || !Arc::ptr_eq(tap, shared_audio_tap_ref()))
                    {
                        tap.push_stereo_f32(&cushion_buf[..cushion_len], 1.0);
                    }
                    self.output.scratch_i16.clear();
                    if self.output.output_channels == 1 {
                        self.output.scratch_i16.extend(
                            cushion_buf[..cushion_len]
                                .as_chunks::<WEBOS_CHANNELS>()
                                .0
                                .iter()
                                .map(|frame| {
                                    f32_to_s16_tpdf(
                                        (frame[0] + frame[1]) * 0.5,
                                        &mut self.dither_state,
                                    )
                                }),
                        );
                    } else {
                        self.output.scratch_i16.extend(
                            cushion_buf[..cushion_len]
                                .iter()
                                .copied()
                                .map(|s| f32_to_s16_tpdf(s, &mut self.dither_state)),
                        );
                    }
                    self.output.scratch_f32 = cushion_buf;
                    if !self.output.scratch_i16.is_empty() {
                        self.output.ring().push_s16(&self.output.scratch_i16);
                    }
                    if should_yield && !self.output.headless {
                        if current_ring_buffered_ms() >= 900 {
                            std::thread::sleep(Duration::from_millis(2));
                        } else {
                            std::thread::yield_now();
                        }
                    }
                    return Ok(());
                }
            }
        }

        // Mix / TransportFade branch.
        let mut latch_speaker_mix_total_frames: u64 = 0;
        if self.crossfade.is_mixing() {
            let is_first_mix_packet = self.crossfade.mix_pos_frames() == 0;
            let planned_total_frames = self.crossfade.mix_total_frames() as u64;
            if self
                .crossfade
                .mix_incoming_in_place(&mut self.output.scratch_f32)
            {
                // Smart Silence skipped pure leading digital silence on Track B.
                return Ok(());
            }
            if is_first_mix_packet && planned_total_frames > 0 {
                latch_speaker_mix_total_frames = planned_total_frames;
            }
            // Cooperative UI-safe pacing during Track B burst decode/mixing on dual-core ARMv7:
            // when ring cushion is healthy (>= 900 ms), yield a 2 ms slice every 12 ms so the
            // UI thread & Mali-400 GLES driver never freeze during crossfade transitions.
            if !self.output.headless {
                let now = Instant::now();
                let due = self
                    .mix_last_yield_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(12));
                if due {
                    self.mix_last_yield_at = Some(now);
                    let ring_ms = current_ring_buffered_ms();
                    if ring_ms >= 900 {
                        std::thread::sleep(Duration::from_millis(2));
                    } else if ring_ms >= 500 {
                        std::thread::yield_now();
                    }
                }
            }
        } else {
            self.mix_last_yield_at = None;
            self.fade.apply_stereo(&mut self.output.scratch_f32);
        }

        // Apply live volume ramp, sleep fade, and sleep peak ceiling to final output.
        let mut mix_buf = std::mem::take(&mut self.output.scratch_f32);
        self.apply_volume_and_sleep(&mut mix_buf, vol, out_rate);
        self.output.scratch_f32 = mix_buf;

        // On real TV (!headless), shared_audio_tap is fed directly inside fill_sdl_audio_stream
        // so MilkDrop stays sample-accurate with actual speaker playback (no 200-3000ms lead).
        if let Some(tap) = &self.output.tap
            && (self.output.headless || !Arc::ptr_eq(tap, shared_audio_tap_ref()))
        {
            tap.push_stereo_f32(&self.output.scratch_f32, 1.0);
        }

        self.output.scratch_i16.clear();
        if self.output.output_channels == 1 {
            self.output.scratch_i16.extend(
                self.output
                    .scratch_f32
                    .as_chunks::<WEBOS_CHANNELS>()
                    .0
                    .iter()
                    .map(|frame| {
                        f32_to_s16_tpdf((frame[0] + frame[1]) * 0.5, &mut self.dither_state)
                    }),
            );
        } else {
            self.output.scratch_i16.extend(
                self.output
                    .scratch_f32
                    .iter()
                    .copied()
                    .map(|s| f32_to_s16_tpdf(s, &mut self.dither_state)),
            );
        }

        let flushed = self.output.wait_for_backpressure(start_flush_gen);
        if flushed || self.output.is_paused() || self.output.is_user_paused() {
            return Ok(());
        }
        if self.output.is_stalled()
            && !self.output.headless
            && let Err(err) = self.output.try_reopen()
        {
            return Err(SinkError::OnWrite(format!(
                "audio output stalled and failed to reopen: {err}"
            )));
        }

        if !self.output.headless {
            ACTIVE_SPEAKER_SAMPLE_RATE.store(out_rate.max(8_000), Ordering::Relaxed);
            if latch_speaker_mix_total_frames > 0 {
                super::crossfade::record_speaker_mix_window(
                    self.output.ring().written_frames(),
                    latch_speaker_mix_total_frames,
                    out_rate,
                );
            }
        }
        self.output.ring().push_s16(&self.output.scratch_i16);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq;

    #[test]
    fn f32_to_s16_saturates_out_of_range_samples() {
        assert_eq!(f32_to_s16(0.0), 0);
        assert_eq!(f32_to_s16(1.0), 32767);
        assert_eq!(f32_to_s16(2.5), 32767);
        assert_eq!(f32_to_s16(-1.0), -32767);
        assert_eq!(f32_to_s16(-2.5), -32767);
    }

    #[test]
    fn parse_quantum_samples_clamps_to_power_of_two_range() {
        assert_eq!(parse_quantum_samples(None), 1024);
        assert_eq!(parse_quantum_samples(Some("")), 1024);
        assert_eq!(parse_quantum_samples(Some("abc")), 1024);
        assert_eq!(parse_quantum_samples(Some("0")), 1024);
        assert_eq!(parse_quantum_samples(Some("256")), 512);
        assert_eq!(parse_quantum_samples(Some("512")), 512);
        assert_eq!(parse_quantum_samples(Some("1024")), 1024);
        assert_eq!(parse_quantum_samples(Some("1500")), 2048);
        assert_eq!(parse_quantum_samples(Some("4096")), 2048);
    }

    #[test]
    fn validate_obtained_spec_accepts_negotiated_rates_and_rejects_invalid_format() {
        let negotiated =
            validate_obtained_spec(48_000, 2, 1024, 44_100, AUDIO_S16LSB, 2, 512).unwrap();
        assert_eq!(negotiated.sample_rate, 44_100);
        assert_eq!(negotiated.channels, 2);
        assert_eq!(negotiated.quantum_samples, 512);

        let mono = validate_obtained_spec(48_000, 2, 1024, 48_000, AUDIO_S16LSB, 1, 1024).unwrap();
        assert_eq!(mono.channels, 1);

        // Wrong format rejected.
        assert!(validate_obtained_spec(48_000, 2, 1024, 48_000, 0x8120, 2, 1024).is_err());
        // Unsupported 6-channel surround rejected.
        assert!(validate_obtained_spec(48_000, 2, 1024, 48_000, AUDIO_S16LSB, 6, 1024).is_err());
        // Out-of-range frequency rejected.
        assert!(validate_obtained_spec(48_000, 2, 1024, 1_000, AUDIO_S16LSB, 2, 1024).is_err());
    }

    #[test]
    fn spsc_ring_wrap_around_and_drop_counting() {
        let ring = AudioRingBuffer::with_capacity(8);
        assert_eq!(ring.capacity(), 8);
        assert_eq!(ring.free_space(), 8);

        assert_eq!(ring.push_s16(&[1, 2, 3, 4, 5, 6]), 6);
        assert_eq!(ring.len(), 6);
        assert_eq!(ring.free_space(), 2);
        assert_eq!(ring.written_frames(), 3);

        let mut out = [0_i16; 4];
        ring.drain_into(&mut out);
        assert_eq!(out, [1, 2, 3, 4]);
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.played_frames(), 2);

        // Push 7 samples when only 6 slots are free -> wraps around and drops 1.
        assert_eq!(ring.push_s16(&[10, 20, 30, 40, 50, 60, 70]), 6);
        assert_eq!(ring.dropped_samples(), 1);
        assert_eq!(ring.len(), 8);

        let mut all = [0_i16; 8];
        ring.drain_into(&mut all);
        assert_eq!(all, [5, 6, 10, 20, 30, 40, 50, 60]);
        assert!(ring.is_empty());
        assert_eq!(ring.underrun_callbacks(), 0);
        assert_eq!(ring.played_frames(), 6);
    }

    #[test]
    fn ring_buffer_zero_fills_on_underflow_and_counts_underrun() {
        let ring = AudioRingBuffer::with_capacity(16);
        ring.push_s16(&[100, -200, 300]);
        let mut out = [999_i16; 6];
        ring.drain_into(&mut out);
        assert_eq!(out, [100, -200, 300, 0, 0, 0]);
        assert!(ring.is_empty());
        assert_eq!(ring.underrun_callbacks(), 1);
    }

    #[test]
    fn atomic_flush_discards_stale_samples_without_producer_mutating_read_pos() {
        let ring = AudioRingBuffer::with_capacity(32);
        ring.push_s16(&[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(ring.len(), 8);

        let flush_gen = ring.request_flush();
        assert_eq!(flush_gen, 1);
        assert_eq!(ring.flush_generation(), 1);
        assert_eq!(ring.consumed_flush_generation(), 0);
        // Logical length is immediately 0 even before consumer acknowledges.
        assert!(ring.is_empty());

        // Consumer drains: advances its own read_pos to write_pos and outputs silence.
        let mut flushed_out = [99_i16; 4];
        ring.drain_into(&mut flushed_out);
        assert_eq!(flushed_out, [0, 0, 0, 0]);
        assert_eq!(ring.consumed_flush_generation(), 1);
        assert!(ring.is_empty());

        // Post-flush samples pushed after acknowledgement are read cleanly.
        ring.push_s16(&[101, 102, 103, 104]);
        assert_eq!(ring.len(), 4);
        let mut out = [0_i16; 4];
        ring.drain_into(&mut out);
        assert_eq!(out, [101, 102, 103, 104]);
        assert!(ring.is_empty());
    }

    #[test]
    fn resampler_produces_48khz_from_44100hz_stereo() {
        let mut out = WebOsAudioOutput::headless();
        // 4410 stereo frames = 0.1s at 44.1 kHz
        let input = vec![0.25_f32; 4410 * 2];
        out.push_44100_f32(&input);
        let produced_frames = out.ring().len() / 2;
        assert!(
            (4700..=4850).contains(&produced_frames),
            "expected ~4800 48kHz frames, got {produced_frames}"
        );
    }

    #[test]
    fn transport_fade_ramps_smoothly_to_full_and_silent() {
        let mut fade = TransportFade::default();
        fade.fade_in();
        let mut samples = vec![1.0_f32; (TRANSPORT_FADE_FRAMES + 4) * 2];
        fade.apply_stereo(&mut samples);
        assert_eq!(fade, TransportFade::Full);
        assert!(samples[0] > 0.0 && samples[0] < 0.01);
        assert!((samples[samples.len() - 1] - 1.0).abs() < 1e-6);

        fade.fade_out();
        let mut tail = vec![1.0_f32; (TRANSPORT_FADE_FRAMES + 4) * 2];
        fade.apply_stereo(&mut tail);
        assert_eq!(fade, TransportFade::Silent);
        assert!((tail[tail.len() - 1]).abs() < 1e-6);
    }

    #[test]
    fn transport_fade_mid_reversal_has_no_click_discontinuity() {
        let mut fade = TransportFade::default();
        fade.fade_in_at_rate(48_000);

        // Ramp halfway up (240 frames of 480).
        let mut part1 = vec![1.0_f32; 240 * 2];
        fade.apply_stereo(&mut part1);
        let mid_gain = fade.current_gain();
        assert!((mid_gain - 0.5).abs() < 0.01, "mid_gain={mid_gain}");

        // Reverse to fade-out mid-ramp: must start from ~0.5, NOT jump to 1.0.
        fade.fade_out_at_rate(48_000);
        let mut part2 = vec![1.0_f32; 260 * 2];
        fade.apply_stereo(&mut part2);
        assert_eq!(fade, TransportFade::Silent);

        // Verify max sample-to-sample delta across the entire joined left channel.
        let left: Vec<f32> = part1
            .as_chunks::<2>()
            .0
            .iter()
            .chain(part2.as_chunks::<2>().0.iter())
            .map(|frame| frame[0])
            .collect();
        let max_delta = left
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max);
        let expected_step = 1.0 / TRANSPORT_FADE_FRAMES as f32;
        assert!(
            max_delta <= expected_step * 1.5,
            "click detected on mid-fade reversal: max_delta={max_delta}, expected<={}",
            expected_step * 1.5
        );
    }

    #[test]
    fn rt_gain_envelope_ramps_and_reverses_smoothly() {
        let env = RtGainEnvelope::new(48_000, 0.0, 10);
        env.ramp_to(1.0, 10);
        let mut prev = 0.0_f32;
        for _ in 0..240 {
            let g = env.next_gain_rt();
            assert!((g - prev).abs() < 0.005);
            prev = g;
        }
        assert!((prev - 0.5).abs() < 0.02);

        env.ramp_to(0.0, 10);
        for _ in 0..250 {
            let g = env.next_gain_rt();
            assert!((g - prev).abs() < 0.005);
            prev = g;
        }
        assert!(env.is_silent());
    }

    #[test]
    fn audio_tap_wait_free_window_and_clear() {
        let tap = AudioTap::with_capacity(128);
        assert!(tap.is_empty());

        let stereo: Vec<f32> = (0..64)
            .flat_map(|i| {
                let v = i as f32 / 64.0;
                [v, v]
            })
            .collect();
        tap.push_stereo_f32(&stereo, 1.0);
        assert_eq!(tap.len(), 64);

        let win = tap.window(16, 0);
        assert_eq!(win.len(), 16);
        assert!((win[15] - 63.0 / 64.0).abs() < 1e-6);

        let lagged = tap.window(8, 8);
        assert!((lagged[7] - 55.0 / 64.0).abs() < 1e-6);

        tap.clear();
        assert!(tap.is_empty());
        assert!(tap.window(8, 0).iter().all(|&s| s == 0.0));
    }

    #[test]
    fn webos_audio_sink_start_write_stop_and_paused_cpu_guarantee() {
        let output = WebOsAudioOutput::headless();
        let mut sink = WebOsAudioSink::with_output(output, eq::shared());
        assert!(sink.output().is_paused());
        assert!(sink.telemetry().paused);
        assert_eq!(sink.focus_state(), AudioFocusState::Idle);

        sink.start().expect("sink start");
        assert!(!sink.output().is_paused());
        assert_eq!(sink.focus_state(), AudioFocusState::Acquired);

        let mut converter = Converter::new(None);
        // 4410 stereo frames at 44.1 kHz (0.1s)
        let packet = AudioPacket::Samples(vec![0.3_f64; 4410 * 2]);
        sink.write(packet, &mut converter).expect("sink write");

        let telem = sink.telemetry();
        assert_eq!(telem.sample_rate, WEBOS_SAMPLE_RATE);
        assert_eq!(telem.source_sample_rate, SOURCE_SAMPLE_RATE);
        assert!(!telem.paused);
        assert!(telem.ring_buffered_ms > 0);
        assert!(telem.written_frames > 0);

        sink.stop().expect("sink stop");
        let stopped = sink.telemetry();
        assert!(stopped.paused);
        assert_eq!(stopped.focus_state, AudioFocusState::Idle);
        assert_eq!(stopped.ring_buffered_ms, 0);
        assert!(sink.output().ring().is_empty());
        assert_eq!(stopped.flush_generation, 1);
    }

    #[test]
    fn equal_power_crossfade_mixes_tail_and_incoming_smoothly() {
        set_crossfade_ms(200);
        let eq = eq::SharedEq::new(std::sync::Mutex::new(eq::EqSettings::default()));
        let mut sink = WebOsAudioSink::with_output(WebOsAudioOutput::headless(), eq);
        let mut conv = Converter::new(None);
        sink.start().unwrap();

        // Capture outgoing constant +0.5 signal into crossfade tail.
        begin_crossfade_capture();
        let out_pkt = AudioPacket::Samples(vec![0.5_f64; 44_100 * 2 * 4]);
        sink.write(out_pkt, &mut conv).unwrap();
        assert!(is_crossfade_tail_ready());

        // Arm handoff across stop() -> start() and write incoming -0.5 signal.
        arm_crossfade_handoff();
        sink.stop().unwrap();
        sink.start().unwrap();
        assert!(sink.crossfade.is_mixing());

        let in_pkt = AudioPacket::Samples(vec![-0.5_f64; 44_100 * 2]);
        sink.write(in_pkt, &mut conv).unwrap();
        assert!(!sink.crossfade.is_mixing());
        assert!(!sink.output.ring().is_empty());
        set_crossfade_ms(DEFAULT_CROSSFADE_MS);
    }
    #[test]
    fn stop_then_start_keeps_audio_audible_after_track_change_flush() {
        let eq = eq::SharedEq::new(std::sync::Mutex::new(eq::EqSettings::default()));
        let mut sink = WebOsAudioSink::with_output(WebOsAudioOutput::headless(), eq);
        let mut conv = Converter::new(None);

        sink.start().expect("first start");
        assert!(sink.output.rt_state().transport_fade.target_gain() > 0.99);

        // Simulate track switch: stop() calls flush_for_track_change() which ramps
        // rt.transport_fade to 0.0 without pausing SDL or releasing audio focus.
        sink.stop().expect("stop");
        assert!(
            sink.output.rt_state().transport_fade.target_gain() < 0.01,
            "stop() should ramp transport_fade to silence"
        );

        // Next track starts while focus is still Acquired and SDL is unpaused.
        sink.start().expect("second start");
        assert!(
            sink.output.rt_state().transport_fade.target_gain() > 0.99,
            "start() must ramp transport_fade back to 1.0 after flush_for_track_change()"
        );

        // Push loud stereo samples and verify rendered RT callback output is non-zero.
        let loud = vec![0.5_f64; 4096];
        sink.write(AudioPacket::Samples(loud), &mut conv)
            .expect("write after second start");
        let mut out = vec![0_i16; 4096];
        sink.output
            .ring()
            .drain_into_with_rt(&mut out, sink.output.rt_state());
        let peak = out.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(
            peak > 2000,
            "expected audible output after stop()->start(), got peak={peak}"
        );
    }
}
