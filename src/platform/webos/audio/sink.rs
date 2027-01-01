//! `librespot` [`WebOsAudioSink`] with TPDF dithering, EQ, Auto-EQ, karaoke, and crossfade.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use librespot_playback::audio_backend::{Sink, SinkError, SinkResult};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;

use crate::eq::{Processor as EqProcessor, SharedEq};
use crate::limiter::LimiterF32;
use crate::platform::webos::crossfade::{CaptureStep, CrossfadeEngine};
use crate::platform::webos::karaoke::KaraokeProcessor;

use super::envelopes::TransportFade;
use super::focus::{AudioFocusController, AudioFocusState, WebOsAudioFocusHook};
use super::output::WebOsAudioOutput;
use super::sdl_backend::AudioTelemetrySnapshot;
use super::sdl_backend::fade_frames_for_rate;
use super::tap::{AudioTap, shared_audio_tap, shared_audio_tap_ref};
use super::{
    AudioErrorHook, AudioRuntimeBus, DEFAULT_BUFFER_SAMPLES, MAX_BUFFER_SAMPLES,
    MIN_BUFFER_SAMPLES, NO_DEVICE, SOURCE_SAMPLE_RATE, TRANSPORT_FADE_MS, VOLUME_RAMP_MS,
    WEBOS_CHANNELS, current_ring_buffered_ms,
};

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
    bus: Arc<AudioRuntimeBus>,
    pub(super) output: WebOsAudioOutput,
    eq_shared: SharedEq,
    eq: EqProcessor,
    auto_eq: crate::platform::webos::auto_eq::AutoEqEngine,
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
    pub(super) crossfade: CrossfadeEngine,
    mix_last_yield_at: Option<Instant>,
}

impl WebOsAudioSink {
    pub fn new(eq: SharedEq) -> Self {
        Self::with_output(WebOsAudioOutput::new().with_tap(shared_audio_tap()), eq)
    }

    pub fn with_output(output: WebOsAudioOutput, eq: SharedEq) -> Self {
        let bus = Arc::clone(output.bus());
        let source_rate = output.source_sample_rate();
        let out_rate = output.output_sample_rate();
        Self {
            bus: Arc::clone(&bus),
            output,
            eq: EqProcessor::at_rate(Arc::clone(&eq), source_rate),
            auto_eq: crate::platform::webos::auto_eq::AutoEqEngine::new(source_rate),
            eq_shared: eq,
            karaoke: KaraokeProcessor::with_bus(source_rate, Arc::clone(&bus)),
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
            crossfade: CrossfadeEngine::with_bus(Arc::clone(&bus)),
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
        let peak_cap = self.bus.sleep_peak_cap();
        let sleep_fade = self.bus.sleep_fade_gain();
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

    /// Full hardware stop: clears crossfade/DSP state, fades out, pauses SDL2 (0% CPU),
    /// flushes the ring buffer, clears the tap, and releases audio focus (`AudioFocusState::Idle`).
    pub fn stop_and_flush(&mut self) {
        self.clear_crossfade_state();
        self.output.stop_and_flush();
        self.fade = TransportFade::Silent;
        self.reset_dsp_for_new_track();
        self.sleep_peak_env = 0.0;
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
            let fade_ms = self.bus.track_transition_fade_ms().max(TRANSPORT_FADE_MS);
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
            self.bus
                .speaker_sample_rate
                .store(out_rate.max(8_000), Ordering::Relaxed);
            if latch_speaker_mix_total_frames > 0 {
                crate::platform::webos::crossfade::record_speaker_mix_window(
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
