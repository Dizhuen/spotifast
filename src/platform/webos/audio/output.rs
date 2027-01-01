//! [`WebOsAudioOutput`] lifecycle, SDL2 device open/recovery, and ring pacing.

use std::ffi::{CStr, CString, c_int, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::platform::webos::display;
use crate::platform::webos::local_files::UniversalResampler;

use super::envelopes::{RtAudioState, TransportFade};
use super::focus::{
    AudioFocusController, AudioFocusState, BackpressureSignal, WebOsAudioFocusHook,
};
use super::ring_buffer::AudioRingBuffer;
use super::sdl_backend::{
    AudioTelemetrySnapshot, CallbackContext, NegotiatedAudioSpec, SdlAudioHandle, SdlAudioSpec,
    SdlCloseAudioDeviceFn, SdlGetAudioDeviceStatusFn, SdlGetErrorFn, SdlInitSubSystemFn,
    SdlOpenAudioDeviceFn, SdlPauseAudioDeviceFn, queue_ahead_samples_for, sdl_audio_callback,
    validate_obtained_spec,
};
use super::sink::{f32_to_s16, parse_quantum_samples};
use super::tap::AudioTap;
use super::{
    AUDIO_S16LSB, AudioErrorHook, AudioRuntimeBus, BACKPRESSURE_MAX_WAIT_MS,
    BACKPRESSURE_MIN_WAIT_MS, BACKPRESSURE_TIMEOUT, DEFAULT_BUFFER_SAMPLES, DEFAULT_RING_CAPACITY,
    FADE_OUT_WAIT_TIMEOUT, MAX_SOURCE_SAMPLE_RATE, MIN_SOURCE_SAMPLE_RATE, NO_DEVICE,
    SDL_INIT_AUDIO, SOURCE_SAMPLE_RATE, STOP_FADE_MS, TRANSPORT_FADE_MS, WEBOS_CHANNELS,
    WEBOS_SAMPLE_RATE, default_audio_bus,
};

/// webOS 3.5 SDL2 audio output with dynamic polyphase resampling, atomic flush,
/// real-time fade/ducking envelopes, audio focus management, and wait-free visualizer tap.
pub struct WebOsAudioOutput {
    pub(super) bus: Arc<AudioRuntimeBus>,
    pub(super) ring: AudioRingBuffer,
    pub(super) rt: Arc<RtAudioState>,
    pub(super) focus: Arc<AudioFocusController>,
    pub(super) backpressure: Arc<BackpressureSignal>,
    pub(super) resampler: Option<UniversalResampler>,
    pub(super) source_sample_rate: u32,
    pub(super) output_sample_rate: u32,
    pub(super) output_channels: u8,
    pub(super) requested_quantum_samples: u16,
    pub(super) quantum_samples: u16,
    pub(super) scratch_in_f32: Vec<f32>,
    pub(super) scratch_f32: Vec<f32>,
    pub(super) scratch_i16: Vec<i16>,
    pub(super) paused: AtomicBool,
    pub(super) stalled: AtomicBool,
    pub(super) stall_count: AtomicU64,
    pub(super) headless: bool,
    pub(super) track_boundaries: AtomicU64,
    pub(super) tap: Option<Arc<AudioTap>>,
    pub(super) on_error: Option<AudioErrorHook>,
    pub(super) last_error: Option<String>,
    pub(super) sdl: Option<SdlAudioHandle>,
    pub(super) last_reopen_attempt: Option<Instant>,
}

impl WebOsAudioOutput {
    /// Creates the audio output using the process-wide default [`AudioRuntimeBus`].
    pub fn new() -> Self {
        Self::with_bus(Arc::clone(default_audio_bus()))
    }

    /// Creates the audio output bound to a specific [`AudioRuntimeBus`], opening an SDL2 device if available.
    pub fn with_bus(bus: Arc<AudioRuntimeBus>) -> Self {
        let requested_quantum_samples = parse_quantum_samples(
            std::env::var("SPOTIFAST_WEBOS_AUDIO_SAMPLES")
                .ok()
                .as_deref(),
        );
        let ring = AudioRingBuffer::with_capacity_and_bus(DEFAULT_RING_CAPACITY, Arc::clone(&bus));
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
            bus,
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
    pub fn headless_with_bus(bus: Arc<AudioRuntimeBus>) -> Self {
        Self::with_ring_capacity_and_bus(DEFAULT_RING_CAPACITY, bus)
    }

    pub fn with_ring_capacity(capacity: usize) -> Self {
        Self::with_ring_capacity_and_bus(capacity, Arc::clone(default_audio_bus()))
    }

    pub fn with_ring_capacity_and_bus(capacity: usize, bus: Arc<AudioRuntimeBus>) -> Self {
        let ring = AudioRingBuffer::with_capacity_and_bus(capacity, Arc::clone(&bus));
        let rt = Arc::new(RtAudioState::new(WEBOS_SAMPLE_RATE));
        let backpressure = Arc::new(BackpressureSignal::new());
        let focus = Arc::new(AudioFocusController::with_shared(
            Arc::clone(&rt),
            Arc::clone(&backpressure),
        ));
        Self {
            bus,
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

    pub(super) fn report_error(&mut self, message: String) {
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
            // SAFETY: `dlopen`/`dlsym` are called with valid NUL-terminated strings;
            // all SDL2 symbol pointers are verified non-null before transmuting, and
            // `ctx_ptr` is freed on open failure or owned by `SdlAudioHandle` on success.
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

                // Ensure the device starts paused (0% CPU until playback starts).
                pause_fn(dev_id, 1);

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
                // SAFETY: `handle.dev_id` is a valid open SDL2 audio device ID.
                unsafe {
                    (handle.pause_fn)(handle.dev_id, c_int::from(paused));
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
        let prev = self.paused.swap(paused, Ordering::AcqRel);
        if prev != paused
            && let Some(sdl) = &self.sdl
        {
            // SAFETY: `sdl.dev_id` is a live SDL2 audio device ID; `SDL_PauseAudioDevice` is thread-safe.
            unsafe {
                (sdl.pause_fn)(sdl.dev_id, c_int::from(paused));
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
        self.paused.store(true, Ordering::Release);
        self.stalled.store(false, Ordering::Release);
        if let Some(sdl) = &self.sdl {
            // SAFETY: `sdl.dev_id` is a live SDL2 audio device ID; `SDL_PauseAudioDevice` is thread-safe.
            unsafe {
                (sdl.pause_fn)(sdl.dev_id, 1);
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

    pub fn bus(&self) -> &Arc<AudioRuntimeBus> {
        &self.bus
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
    // SAFETY: `SDL_GetError` returns a thread-local NUL-terminated static/TLS C string.
    let ptr = unsafe { get_error() };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` was checked non-null and points to a valid NUL-terminated C string from SDL2.
    let text = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}
