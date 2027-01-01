//! Audio focus state machine, backpressure signaling, and Luna focus hook.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use super::envelopes::RtAudioState;
use super::{DUCKING_GAIN, DUCKING_RAMP_MS, STOP_FADE_MS, TRANSPORT_FADE_MS};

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
pub(super) struct BackpressureSignal {
    lock: Mutex<()>,
    condvar: Condvar,
}

impl BackpressureSignal {
    pub(super) fn new() -> Self {
        Self {
            lock: Mutex::new(()),
            condvar: Condvar::new(),
        }
    }

    pub(super) fn notify_all(&self) {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.condvar.notify_all();
    }

    pub(super) fn wait_timeout(&self, timeout: Duration) {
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
        let available = crate::platform::webos::luna::LunaClient::global().is_ls2_available();
        Self {
            luna_lib: usize::from(available),
        }
    }

    /// Returns `true` if `libluna-service2.so` was found and loaded at runtime.
    pub fn is_luna_available(&self) -> bool {
        self.luna_lib != 0
    }
}

impl WebOsAudioFocusHook for LunaAudioFocusHook {
    fn on_acquire(&self) -> bool {
        let client = crate::platform::webos::luna::LunaClient::global();
        if client.is_ls2_available() {
            let _ = client.audio_focus_acquire();
        }
        true
    }

    fn on_release(&self) {
        let client = crate::platform::webos::luna::LunaClient::global();
        if client.is_ls2_available() {
            let _ = client.audio_focus_release();
        }
    }

    fn on_background(&self) {
        let client = crate::platform::webos::luna::LunaClient::global();
        if client.is_ls2_available() {
            let _ = client.audio_focus_background();
        }
    }

    fn on_foreground(&self) {
        let client = crate::platform::webos::luna::LunaClient::global();
        if client.is_ls2_available() {
            let _ = client.audio_focus_foreground();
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

    pub(super) fn with_shared(
        rt: Arc<RtAudioState>,
        backpressure: Arc<BackpressureSignal>,
    ) -> Self {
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
