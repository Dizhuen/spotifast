//! Real-time gain envelopes, transport fades, and lock-free RT audio state.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use super::sdl_backend::fade_frames_for_rate;
use super::{DUCKING_RAMP_MS, GAIN_SCALE, TRANSPORT_FADE_MS, WEBOS_CHANNELS, WEBOS_SAMPLE_RATE};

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
    pub(super) fn begin_buffer_rt(&self) -> RtGainCursor {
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
    pub(super) fn commit_buffer_rt(&self, cursor: RtGainCursor, initial_level: u32) {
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
pub(super) struct RtGainCursor {
    pub(super) level: u32,
    target: u32,
    step: u32,
}

impl RtGainCursor {
    #[inline]
    pub(super) fn is_stationary(&self) -> bool {
        self.level == self.target
    }

    #[inline]
    pub(super) fn is_stationary_unity(&self) -> bool {
        self.level == GAIN_SCALE && self.target == GAIN_SCALE
    }

    #[inline]
    pub(super) fn is_stationary_silent(&self) -> bool {
        self.level == 0 && self.target == 0
    }

    #[inline]
    pub(super) fn next_fixed(&mut self) -> u32 {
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
    pub(super) fn advance_frames(&mut self, frames: usize) {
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
    pub(super) underrun_active: AtomicBool,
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
