use std::cell::RefCell;

use egui::epaint::{Mesh, Shape, Vertex};
use egui::{Align2, Color32, CornerRadius, Pos2, Rect, Stroke, StrokeKind, Vec2};

use super::*;
use crate::platform::webos::audio::{CrossfadeTelemetry, CrossfadeUiPhase};
use crate::platform::webos::live_bridge::LiveNowPlaying;

// ============================================================================
// Sub-quantum 60 FPS Speaker Clock Smoother (zero syscalls in RT audio thread)
// ============================================================================

/// Smooths the 46.8 Hz (21.33 ms SDL quantum) hardware speaker ring frame counter
/// into a continuous 60 FPS monotonic frame index without any syscalls in the
/// real-time audio callback.
#[derive(Clone, Debug, Default)]
pub(super) struct SpeakerClockSmoother {
    last_raw_frame: u64,
    smooth_frame: f64,
    stale_secs: f32,
    initialized: bool,
}

impl SpeakerClockSmoother {
    pub(super) fn sample(&mut self, dt: f32, is_playing: bool) -> CrossfadeTelemetry {
        let dt_clamped = dt.clamp(0.0, 0.1);
        let raw = crate::platform::webos::audio::current_speaker_frame();
        let sr = f64::from(crate::platform::webos::audio::current_speaker_sample_rate().max(8_000));

        if !self.initialized || raw < self.last_raw_frame {
            self.last_raw_frame = raw;
            self.smooth_frame = raw as f64;
            self.stale_secs = 0.0;
            self.initialized = true;
        } else if raw != self.last_raw_frame {
            self.last_raw_frame = raw;
            self.stale_secs = 0.0;
            let raw_f = raw as f64;
            let err = raw_f - self.smooth_frame;
            if err.abs() > sr * 0.085 {
                // Flush / seek / reopen discontinuity: snap cleanly.
                self.smooth_frame = raw_f;
            } else if err > 0.0 {
                // Gentle monotonic catch-up.
                self.smooth_frame += err * 0.50;
            } else {
                // Slightly ahead of callback edge: hold until callback catches up (never move backward).
                self.smooth_frame = self.smooth_frame.min(raw_f + sr * 0.025);
            }
        } else {
            self.stale_secs = (self.stale_secs + dt_clamped).min(1.0);
        }

        if is_playing && self.stale_secs < 0.065 {
            let max_lead = (self.last_raw_frame as f64) + sr * 0.026;
            self.smooth_frame = (self.smooth_frame + f64::from(dt_clamped) * sr).min(max_lead);
        }

        crate::platform::webos::audio::crossfade_telemetry_at_frame(
            self.smooth_frame.max(0.0).round() as u64,
        )
    }
}

// ============================================================================
// 60 FPS Phase-Locked Timeline Clock with Exact 50/50 Crossfade Handoff
// ============================================================================

/// Holds the outgoing Track A SeekBar across the first half of a crossfade
/// (`Preparing` cushion drain + `Mixing 0.0 -> 0.5`) so Track A reaches exact
/// `100%` at the 50/50 acoustic midpoint and Track B starts cleanly at `0:00`.
#[derive(Clone, Debug)]
pub(super) struct CrossfadeMidpointHold {
    /// Outgoing Track A effective duration (`raw_dur_A - out_trim_A`).
    pub(super) eff_dur_ms: u32,
    /// Current displayed SeekBar position for Track A in milliseconds.
    pub(super) hold_pos_ms: f64,
    /// Snapshot of `hold_pos_ms` at the exact frame audible `Mixing` started.
    pub(super) mix_enter_pos_ms: Option<f64>,
    /// Half-crossfade duration in milliseconds (`cf_eff_ms / 2`).
    pub(super) half_cf_ms: u32,
    /// Elapsed wall-clock time spent inside `Mixing` (fallback only when `!speaker_locked`).
    pub(super) mix_elapsed_secs: f32,
    /// Snapshot of outgoing Track 1 metadata held on the player screen until the exact 50/50 midpoint.
    pub(super) outgoing_np: Option<LiveNowPlaying>,
}

/// Single-source-of-truth 60 FPS playback timeline engine.
///
/// Guarantees:
/// - Smooth 60 FPS motion with symmetric dead-band PLL phase lock (never lags behind
///   the track, never moves backward on micro-jitter or pause).
/// - Exact 50/50 crossfade handoff: Track A reaches `100%` at `cf.progress == 0.5`
///   and Track B starts at `0:00` (`0%`) while Track A's glowing bar fades out cleanly.
/// - Works identically for normal queue transitions and `RepeatMode::Track` restarts.
/// - Zero bounce on slow-Wi-Fi seeks via debounced preview + commit hold.
#[derive(Clone, Debug, Default)]
pub(super) struct TimelineClock {
    pub(super) uri: Option<String>,
    pub(super) duration_ms: u32,
    /// Incoming half-crossfade trimmed from the start of this track (`cf_eff_ms - cf_eff_ms / 2`).
    pub(super) in_trim_ms: u32,
    /// Outgoing half-crossfade trimmed from the end of this track (`cf_ms / 2`).
    pub(super) out_trim_ms: u32,
    /// Effective displayed duration (`duration_ms - in_trim_ms - out_trim_ms`).
    pub(super) effective_duration_ms: u32,
    /// Active outgoing Track A hold during the first half of a crossfade.
    pub(super) midpoint_hold: Option<CrossfadeMidpointHold>,
    /// Latest LiveNowPlaying seen before a track switch (used to populate `midpoint_hold.outgoing_np`).
    last_np: Option<LiveNowPlaying>,
    /// Last confirmed engine position from `LiveNowPlaying.position_ms`.
    pub(super) engine_pos_ms: f64,
    /// Continuous 60 FPS playback position in raw track milliseconds.
    pub(super) display_pos_ms: f64,
    /// Visual progress fraction (`0.0..=1.0`) rendered by the SeekBar fill & knob.
    pub(super) visual_frac: f32,
    /// Outgoing track bar fraction (`0.0..=1.0`) fading out behind the new track.
    pub(super) outgoing_frac: f32,
    /// Outgoing track bar opacity (`1.0 -> 0.0`).
    pub(super) outgoing_alpha: f32,
    /// Subtle luminous crossfade glow on the SeekBar (`0.0..=1.0`).
    pub(super) crossfade_glow: f32,
    /// True while Track B is in the second half (`0.5 -> 1.0`) of an active crossfade mix.
    pub(super) in_crossfade_track_b: bool,
    /// Post-crossfade handoff grace timer (seconds): prevents backward hard-snaps right
    /// after `in_crossfade_track_b` hands off to the PLL if engine `position_ms` lagged.
    post_cf_grace_secs: f32,
    /// Monotonic crossfade generation observed on the last track transition.
    last_mix_generation: u64,
    /// Time elapsed since the last `engine_pos_ms` change (for accurate anchor extrapolation).
    anchor_age_secs: f32,
    pub(super) initialized: bool,
    #[cfg(test)]
    pub(super) last_eval_time: Option<f64>,
}

impl TimelineClock {
    /// Raw track playback position in milliseconds (for lyrics, vinyl, scrub origin).
    #[inline]
    pub(super) fn pos_ms(&self) -> u32 {
        self.display_pos_ms
            .clamp(0.0, f64::from(self.duration_ms))
            .round() as u32
    }

    /// Displayed SeekBar elapsed position in milliseconds (honors midpoint hold & crossfade trim).
    #[inline]
    pub(super) fn seekbar_pos_ms(&self) -> u32 {
        if let Some(ref hold) = self.midpoint_hold {
            return hold
                .hold_pos_ms
                .clamp(0.0, f64::from(hold.eff_dur_ms))
                .round() as u32;
        }
        let eff = self.effective_duration_ms.max(1);
        let raw = self
            .display_pos_ms
            .clamp(0.0, f64::from(self.duration_ms))
            .round() as u32;
        raw.saturating_sub(self.in_trim_ms).min(eff)
    }

    /// Displayed SeekBar total duration in milliseconds.
    #[inline]
    pub(super) fn seekbar_duration_ms(&self) -> u32 {
        if let Some(ref hold) = self.midpoint_hold {
            return hold.eff_dur_ms.max(1_000);
        }
        self.effective_duration_ms.max(1_000)
    }

    /// Returns `true` when the timeline has active visual transitions that need 60 FPS.
    #[inline]
    pub(super) fn is_visual_settling(&self) -> bool {
        if self.midpoint_hold.is_some()
            || self.in_crossfade_track_b
            || self.outgoing_alpha > 0.008
            || (self.crossfade_glow > 0.008 && self.crossfade_glow < 0.992)
        {
            return true;
        }
        let target = self.target_visual_frac();
        (target - self.visual_frac).abs() > 0.0008
    }

    /// Immediately previews a user D-pad scrub target on the SeekBar.
    pub(super) fn set_scrub_preview(&mut self, target_ms: u32, dur_ms: u32, uri: Option<String>) {
        let dur = dur_ms.max(1_000);
        let clamped = target_ms.min(dur);
        self.midpoint_hold = None;
        self.in_crossfade_track_b = false;
        self.post_cf_grace_secs = 0.0;
        self.duration_ms = dur;
        if clamped < self.in_trim_ms {
            self.in_trim_ms = 0;
        }
        self.effective_duration_ms =
            compute_effective_duration(dur, self.in_trim_ms, self.out_trim_ms);
        self.display_pos_ms = f64::from(clamped);
        self.engine_pos_ms = f64::from(clamped);
        self.anchor_age_secs = 0.0;
        if uri.is_some() {
            self.uri = uri;
        }
        self.initialized = true;
    }

    #[inline]
    fn target_visual_frac(&self) -> f32 {
        if let Some(ref hold) = self.midpoint_hold {
            let eff = f64::from(hold.eff_dur_ms.max(1));
            return (hold.hold_pos_ms / eff).clamp(0.0, 1.0) as f32;
        }
        let eff = f64::from(self.effective_duration_ms.max(1));
        let shifted = (self.display_pos_ms - f64::from(self.in_trim_ms)).clamp(0.0, eff);
        (shifted / eff).clamp(0.0, 1.0) as f32
    }

    /// Advances the 60 FPS timeline clock by `dt` seconds.
    /// Returns `true` if a pending post-commit scrub target has converged and should be cleared.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn step(
        &mut self,
        dt: f32,
        np: Option<&LiveNowPlaying>,
        fallback_pos_ms: u32,
        fallback_dur_ms: u32,
        scrub_target_ms: Option<u32>,
        scrub_debounce_secs: f32,
        cf: CrossfadeTelemetry,
        out_trim_ms: u32,
        is_repeat_track: bool,
    ) -> bool {
        let dt_clock = dt.clamp(0.0, 10.0);
        let dt_vis = dt.clamp(0.0, 0.1);

        // Effective crossfade duration for timeline math (prefers actual post-trim duration).
        let cf_eff_ms = if cf.duration_ms > 0 {
            cf.duration_ms
        } else {
            cf.configured_ms
        };

        let (np_uri, raw_dur_ms, base_ms, is_playing) = if let Some(n) = np {
            let d = n.duration_ms.max(1_000);
            (
                n.uri.as_deref(),
                d,
                f64::from(n.position_ms.min(d)),
                n.is_playing,
            )
        } else {
            let d = fallback_dur_ms.max(1_000);
            (None, d, f64::from(fallback_pos_ms.min(d)), false)
        };

        // Detect track changes, including Repeat-One crossfade restarts on the same URI.
        // Guard `mix_generation` with `is_repeat_track` so delayed Track B metadata during a
        // normal Track A -> Track B crossfade never falsely resets Track A back to 0:00.
        let uri_changed = self.initialized && np_uri.is_some() && np_uri != self.uri.as_deref();
        let repeat_cf_restart = self.initialized
            && !uri_changed
            && cf.phase != CrossfadeUiPhase::Idle
            && ((is_repeat_track
                && cf.mix_generation > 0
                && cf.mix_generation != self.last_mix_generation)
                || (base_ms + 3_000.0 < self.engine_pos_ms
                    && self.display_pos_ms > f64::from(cf_eff_ms.max(1_000))));

        let mut snapped_on_switch = false;

        if !self.initialized {
            self.last_np = np.cloned();
            self.uri = np_uri.map(str::to_owned);
            self.duration_ms = raw_dur_ms;
            self.in_trim_ms = 0;
            self.out_trim_ms = out_trim_ms.min(raw_dur_ms / 3);
            self.effective_duration_ms =
                compute_effective_duration(raw_dur_ms, self.in_trim_ms, self.out_trim_ms);
            self.engine_pos_ms = base_ms;
            self.display_pos_ms = base_ms;
            self.anchor_age_secs = 0.0;
            self.visual_frac = self.target_visual_frac();
            self.last_mix_generation = cf.mix_generation;
            self.initialized = true;
            snapped_on_switch = true;
        } else if uri_changed || repeat_cf_restart {
            let prev_eff_dur = self.seekbar_duration_ms().max(1_000);
            let prev_seek_pos = f64::from(self.seekbar_pos_ms());
            let prev_vis_frac = self.visual_frac;

            let entered_via_cf = cf_eff_ms > 0
                && cf.phase != CrossfadeUiPhase::Idle
                && raw_dur_ms > cf_eff_ms.saturating_add(1_500);
            let half_in_ms = if entered_via_cf {
                cf_eff_ms - cf_eff_ms / 2
            } else {
                0
            };

            self.uri = np_uri.map(str::to_owned);
            self.duration_ms = raw_dur_ms;
            self.in_trim_ms = half_in_ms;
            self.out_trim_ms = out_trim_ms.min(raw_dur_ms / 3);
            self.effective_duration_ms =
                compute_effective_duration(raw_dur_ms, self.in_trim_ms, self.out_trim_ms);
            self.engine_pos_ms = base_ms;
            self.anchor_age_secs = 0.0;
            self.last_mix_generation = cf.mix_generation;

            if entered_via_cf && (cf.phase == CrossfadeUiPhase::Preparing || cf.progress < 0.5) {
                // Hold Track A on the SeekBar until exact 50/50 midpoint (cf.progress == 0.5).
                self.midpoint_hold = Some(CrossfadeMidpointHold {
                    eff_dur_ms: prev_eff_dur,
                    hold_pos_ms: prev_seek_pos.min(f64::from(prev_eff_dur)),
                    mix_enter_pos_ms: if cf.phase == CrossfadeUiPhase::Mixing {
                        Some(prev_seek_pos.min(f64::from(prev_eff_dur)))
                    } else {
                        None
                    },
                    half_cf_ms: (cf_eff_ms / 2).max(1),
                    mix_elapsed_secs: 0.0,
                    outgoing_np: self.last_np.clone(),
                });
                self.display_pos_ms = base_ms;
                self.in_crossfade_track_b = false;
            } else if entered_via_cf {
                // UI woke up at or past the 50/50 midpoint: finish Track A cleanly and start Track B at 0:00.
                self.midpoint_hold = None;
                self.outgoing_frac = 1.0;
                self.outgoing_alpha = 1.0;
                let extra_ms = ((cf.progress - 0.5).max(0.0) * cf_eff_ms as f32) as f64;
                self.display_pos_ms =
                    (f64::from(self.in_trim_ms) + extra_ms).min(f64::from(raw_dur_ms));
                self.visual_frac = self.target_visual_frac();
                self.in_crossfade_track_b = cf.phase == CrossfadeUiPhase::Mixing;
                snapped_on_switch = true;
            } else {
                // Standard (non-crossfade) track switch or manual Next/Prev.
                self.midpoint_hold = None;
                self.in_crossfade_track_b = false;
                if prev_vis_frac > 0.02 {
                    self.outgoing_frac = prev_vis_frac;
                    self.outgoing_alpha = 0.85;
                }
                self.display_pos_ms = base_ms;
                self.visual_frac = self.target_visual_frac();
                snapped_on_switch = true;
            }
        } else {
            // Same track: keep duration/trim and last_np snapshot synchronized cleanly.
            if self.midpoint_hold.is_none()
                && let Some(n) = np
            {
                self.last_np = Some(n.clone());
            }
            self.duration_ms = raw_dur_ms;
            self.out_trim_ms = out_trim_ms.min(raw_dur_ms / 3);
            self.effective_duration_ms =
                compute_effective_duration(raw_dur_ms, self.in_trim_ms, self.out_trim_ms);
        }

        // 1. User scrubbing preview & post-commit convergence.
        let mut clear_scrub = false;
        if let Some(target_ms) = scrub_target_ms {
            self.midpoint_hold = None;
            self.in_crossfade_track_b = false;
            let clamped = target_ms.min(self.duration_ms);
            if clamped < self.in_trim_ms {
                self.in_trim_ms = 0;
                self.effective_duration_ms =
                    compute_effective_duration(self.duration_ms, 0, self.out_trim_ms);
            }
            self.display_pos_ms = f64::from(clamped);
            self.engine_pos_ms = base_ms;
            self.anchor_age_secs = 0.0;
            if scrub_debounce_secs <= 0.0 && (base_ms - f64::from(clamped)).abs() <= 1_500.0 {
                clear_scrub = true;
            }
            let target_f = self.target_visual_frac();
            let alpha = 1.0 - (-dt_vis * 26.0).exp();
            self.visual_frac += (target_f - self.visual_frac) * alpha;
            if (target_f - self.visual_frac).abs() < 0.0003 {
                self.visual_frac = target_f;
            }
            self.step_visual_accents(dt_vis, cf.phase);
            return clear_scrub;
        }

        // On an immediate init or track switch snap, hold the freshly snapped anchor on this
        // frame without integrating the previous track's elapsed `dt` onto the new track.
        if snapped_on_switch {
            self.step_visual_accents(dt_vis, cf.phase);
            return false;
        }

        // Track engine anchor updates cleanly and detect genuine external/user seeks
        // (discrete backward or large forward jump in engine `position_ms`).
        let prev_engine_pos = self.engine_pos_ms;
        let engine_updated = (base_ms - prev_engine_pos).abs() >= 0.5;
        let expected_prev_engine =
            prev_engine_pos + f64::from(self.anchor_age_secs + dt_clock) * 1_000.0;
        let engine_seeked = engine_updated
            && (base_ms + 1_800.0 < prev_engine_pos || base_ms > expected_prev_engine + 1_800.0);
        if engine_updated {
            self.engine_pos_ms = base_ms;
            self.anchor_age_secs = 0.0;
        } else if is_playing {
            self.anchor_age_secs = (self.anchor_age_secs + dt_clock).min(6.0);
        }

        // 2. First half of crossfade (`CrossfadeMidpointHold`: Track A gliding to exact 100% at midpoint).
        if let Some(mut hold) = self.midpoint_hold.take() {
            let mut completed_midpoint = false;

            match cf.phase {
                CrossfadeUiPhase::Preparing => {
                    // Speakers are still playing Track A's cushion! Advance smoothly at 1.0x
                    // without ever crossing 100% before audible mixing even begins.
                    if is_playing {
                        let cushion_cap = f64::from(hold.eff_dur_ms.saturating_sub(40));
                        hold.hold_pos_ms =
                            (hold.hold_pos_ms + f64::from(dt_clock) * 1_000.0).min(cushion_cap);
                    }
                }
                CrossfadeUiPhase::Mixing => {
                    // Snapshot exact entry position when audible mixing starts so there is zero jump.
                    let enter_pos = *hold.mix_enter_pos_ms.get_or_insert(hold.hold_pos_ms);
                    if is_playing {
                        hold.mix_elapsed_secs += dt_clock;
                    }
                    // Speaker-locked progress is authoritative; fall back to wall-clock only if
                    // non-speaker-locked progress stalls.
                    let prog = if cf.speaker_locked {
                        cf.progress
                    } else {
                        let wall_prog = hold.mix_elapsed_secs
                            / ((hold.half_cf_ms.max(1) as f32 * 2.0) / 1_000.0).max(0.1);
                        cf.progress.max(wall_prog.min(0.5))
                    };

                    if prog >= 0.5 {
                        hold.hold_pos_ms = f64::from(hold.eff_dur_ms);
                        completed_midpoint = true;
                    } else {
                        let half_t = (prog * 2.0).clamp(0.0, 1.0);
                        let span = (f64::from(hold.eff_dur_ms) - enter_pos).max(0.0);
                        hold.hold_pos_ms = enter_pos + span * f64::from(half_t);
                    }
                }
                CrossfadeUiPhase::Idle => {
                    // Crossfade finished early (e.g. Smart Silence short tail) or was cancelled.
                    completed_midpoint = true;
                }
            }

            if completed_midpoint {
                if let Some(n) = np {
                    self.last_np = Some(n.clone());
                }
                // Exact 50/50 handoff: Track A reached 100% -> fades out; Track B starts cleanly at 0:00.
                self.outgoing_frac = 1.0;
                self.outgoing_alpha = 1.0;
                let post_mid_ms = if cf.phase == CrossfadeUiPhase::Mixing {
                    f64::from(((cf.progress - 0.5).max(0.0)) * cf_eff_ms as f32)
                } else {
                    0.0
                };
                self.display_pos_ms =
                    (f64::from(self.in_trim_ms) + post_mid_ms).min(f64::from(self.duration_ms));
                self.visual_frac = self.target_visual_frac();
                self.in_crossfade_track_b = cf.phase == CrossfadeUiPhase::Mixing;
                self.step_visual_accents(dt_vis, cf.phase);
                return false;
            } else {
                // Stay in midpoint hold: direct 60 FPS visual lock, zero lag.
                let hold_frac =
                    (hold.hold_pos_ms / f64::from(hold.eff_dur_ms.max(1))).clamp(0.0, 1.0) as f32;
                self.visual_frac = hold_frac;
                self.midpoint_hold = Some(hold);
                self.step_visual_accents(dt_vis, cf.phase);
                return false;
            }
        }

        // 3. Second half of crossfade (Track B locked to speaker crossfade 0.5 -> 1.0).
        if self.in_crossfade_track_b {
            if cf.phase == CrossfadeUiPhase::Mixing && cf.progress >= 0.5 && cf_eff_ms > 0 {
                let target_b_ms =
                    f64::from(self.in_trim_ms) + f64::from((cf.progress - 0.5) * cf_eff_ms as f32);
                self.display_pos_ms = target_b_ms
                    .max(self.display_pos_ms)
                    .min(f64::from(self.duration_ms));
                self.visual_frac = self.target_visual_frac();
                self.step_visual_accents(dt_vis, cf.phase);
                return false;
            } else {
                // Crossfade completed (or cancelled): seamlessly hand off to the 60 FPS PLL clock
                // with a 2.5s grace window so slightly lagging engine `position_ms` converges via
                // gentle 0.78x PLL pacing instead of snapping the SeekBar backward.
                self.in_crossfade_track_b = false;
                self.post_cf_grace_secs = 2.5;
            }
        }
        if self.post_cf_grace_secs > 0.0 {
            self.post_cf_grace_secs = (self.post_cf_grace_secs - dt_clock).max(0.0);
        }

        // 4. Steady-state 60 FPS Phase-Locked Loop (PLL) playback clock.
        if is_playing {
            let dt_ms = f64::from(dt_clock) * 1_000.0;
            let expected_ms = (self.engine_pos_ms + f64::from(self.anchor_age_secs) * 1_000.0)
                .min(f64::from(self.duration_ms));
            // Compare expected position at `t_now` against our 1.0x predicted position at `t_now`
            // so frame duration (`dt_clock`) never masquerades as phase error.
            let predicted_ms = self.display_pos_ms + dt_ms;
            let err = expected_ms - predicted_ms;

            // Hard-snap on a genuine seek or large forward deficit. If display is merely ahead
            // of a continuously advancing engine (e.g. post-crossfade delayed metadata or Smart
            // Silence trim), NEVER snap backward — smoothly ease via PLL until locked.
            let should_hard_snap = engine_seeked
                || err >= 1_800.0
                || (err <= -12_500.0 && self.post_cf_grace_secs <= 0.0);
            if should_hard_snap {
                // External seek or large jump: snap cleanly.
                self.display_pos_ms = expected_ms;
                if self.display_pos_ms < f64::from(self.in_trim_ms) {
                    self.in_trim_ms = 0;
                    self.effective_duration_ms =
                        compute_effective_duration(self.duration_ms, 0, self.out_trim_ms);
                }
            } else {
                // Symmetric dead-band PLL with anti-overshoot clamping:
                // - Within +/-35ms: exact 1.000x speed.
                // - Behind (> +35ms): smoothly accelerate up to 1.35x without overshooting.
                // - Ahead (< -35ms): smoothly ease down to 0.78x so the bar NEVER moves backward.
                let step_ms = if err > 35.0 {
                    let rate = 1.0 + ((err - 35.0) / 500.0).clamp(0.0, 0.35);
                    (dt_ms * rate).min(dt_ms + err)
                } else if err < -35.0 {
                    let max_slowdown = if err < -1_500.0 { -0.28 } else { -0.22 };
                    let rate = 1.0 + ((err + 35.0) / 600.0).clamp(max_slowdown, 0.0);
                    (dt_ms * rate).max((dt_ms + err).max(0.0))
                } else {
                    dt_ms
                };
                let stall_cap = (self.engine_pos_ms + 5_500.0).min(f64::from(self.duration_ms));
                self.display_pos_ms = (self.display_pos_ms + step_ms).min(stall_cap);
            }
        } else {
            // Paused: freeze cleanly in place (zero backward jerk!), only snapping on large external seeks.
            if (base_ms - self.display_pos_ms).abs() >= 1_800.0 {
                self.display_pos_ms = base_ms;
            }
        }

        // 5. Crisp 60 FPS visual fraction:
        //    - Direct lock during normal playback (0 ms visual lag behind the track).
        //    - Smooth exponential glide on large discrete jumps (seek / external jump).
        if !snapped_on_switch {
            let target_f = self.target_visual_frac();
            let diff = target_f - self.visual_frac;
            if diff.abs() < 0.015 {
                self.visual_frac = target_f;
            } else {
                let alpha = 1.0 - (-dt_vis * 24.0).exp();
                self.visual_frac += diff * alpha;
            }
        }

        self.step_visual_accents(dt_vis, cf.phase);
        false
    }

    #[inline]
    fn step_visual_accents(&mut self, dt_vis: f32, cf_phase: CrossfadeUiPhase) {
        if self.outgoing_alpha > 0.0 {
            self.outgoing_alpha = (self.outgoing_alpha - dt_vis * 1.85).max(0.0);
            if self.outgoing_alpha <= 0.001 {
                self.outgoing_alpha = 0.0;
                self.outgoing_frac = 0.0;
            }
        }
        let glow_target = match cf_phase {
            CrossfadeUiPhase::Mixing => 1.0,
            CrossfadeUiPhase::Preparing => 0.35,
            CrossfadeUiPhase::Idle => 0.0,
        };
        let glow_diff = glow_target - self.crossfade_glow;
        if glow_diff.abs() < 0.005 {
            self.crossfade_glow = glow_target;
        } else {
            self.crossfade_glow += glow_diff * (1.0 - (-dt_vis * 7.5).exp());
        }
    }
}

#[inline]
fn compute_effective_duration(raw_dur_ms: u32, in_trim_ms: u32, out_trim_ms: u32) -> u32 {
    let total_trim = in_trim_ms.saturating_add(out_trim_ms);
    if raw_dur_ms > total_trim.saturating_add(1_000) {
        raw_dur_ms - total_trim
    } else {
        raw_dur_ms.max(1_000)
    }
}

// ============================================================================
// Up-Next Droplet ("Blob") Controller — 1:1 Crossfade Outline Synchronization
// ============================================================================

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DropletPhase {
    #[default]
    Idle,
    /// Crossfade is arming (cushion draining before audible mix starts) or short 3s zero-cf countdown.
    Arming,
    /// Audible crossfade is actively mixing: `ring_progress` is locked 1:1 to `cf.progress`
    /// (`0.0` at start, exact `0.5` at midpoint / track switch, exact `1.0` at crossfade end).
    CrossfadeSweep,
    /// Crisp full-ring completion bloom (0.16s) followed by smooth upward fade-out (0.34s).
    CompletingOut,
    /// New Up-Next track glides smoothly in from below (0.38s) with zero outline.
    RevealingIn,
    /// Calm post-transition hold (2.2s) followed by smooth decay back to idle chrome.
    PostRevealHold,
}

/// Manages the fullscreen player's top-right Up-Next droplet ("blob") and its
/// crossfade-synchronized perimeter outline.
#[derive(Clone, Debug)]
pub(super) struct DropletOutlineController {
    pub(super) displayed: Option<LiveTrackItem>,
    pub(super) last_active_uri: Option<String>,
    pub(super) phase: DropletPhase,
    pub(super) fade_alpha: f32,
    pub(super) slide_y_px: f32,
    /// Outline completion in `0.0..=1.0`:
    /// - `0.0` at crossfade start (`t = 0s`)
    /// - `0.5` at crossfade midpoint / track switch (`t = D/2`, e.g. `6s` for `12s` cf)
    /// - `1.0` at crossfade end (`t = D`, e.g. `12s` for `12s` cf)
    pub(super) ring_progress: f32,
    pub(super) ring_alpha: f32,
    /// Smooth completion bloom intensity (`0.0..=1.0`) when closing at 100%.
    pub(super) completion_pulse: f32,
    /// Independent visibility alpha keeping the droplet visible during idle mode.
    pub(super) hold_alpha: f32,
    /// Elapsed timer inside timed animation phases (`CompletingOut`, `RevealingIn`, `PostRevealHold`).
    phase_timer: f32,
    /// Prevents re-entering `CrossfadeSweep` for a mix generation that already completed.
    completed_mix_generation: u64,
    /// Prevents re-entering `CrossfadeSweep` while a non-speaker-locked `Mixing` flag drains.
    await_cf_idle: bool,
    /// URI of the track that was just crossfaded into (guards delayed metadata arrival).
    last_crossfaded_uri: Option<String>,
}

impl Default for DropletOutlineController {
    fn default() -> Self {
        Self {
            displayed: None,
            last_active_uri: None,
            phase: DropletPhase::Idle,
            fade_alpha: 1.0,
            slide_y_px: 0.0,
            ring_progress: 0.0,
            ring_alpha: 0.0,
            completion_pulse: 0.0,
            hold_alpha: 0.0,
            phase_timer: 0.0,
            completed_mix_generation: 0,
            await_cf_idle: false,
            last_crossfaded_uri: None,
        }
    }
}

impl DropletOutlineController {
    /// Returns `true` while any droplet transition, outline sweep, or calm hold is active.
    #[inline]
    pub(super) fn is_animating(&self) -> bool {
        self.phase != DropletPhase::Idle
            || self.ring_progress > 0.002
            || self.ring_alpha > 0.008
            || self.hold_alpha > 0.008
            || self.slide_y_px.abs() > 0.05
    }

    #[inline]
    pub(super) fn is_ring_visible(&self) -> bool {
        self.ring_alpha > 0.008 && self.ring_progress > 0.002
    }

    /// Returns the track that should be painted inside the droplet pill.
    /// Respects controller ownership during transitions; falls back to `up_next` only in `Idle`.
    #[inline]
    pub(super) fn visible_track(
        &self,
        up_next_fallback: Option<LiveTrackItem>,
    ) -> Option<LiveTrackItem> {
        match self.phase {
            DropletPhase::Idle => self.displayed.clone().or(up_next_fallback),
            _ => self.displayed.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn step(
        &mut self,
        dt: f32,
        active_uri: Option<&str>,
        up_next: Option<LiveTrackItem>,
        is_playing: bool,
        pos_ms: u32,
        dur_ms: u32,
        cf: CrossfadeTelemetry,
    ) {
        let dt = dt.clamp(0.0, 0.1);
        let cf_ms = if cf.configured_ms > 0 {
            cf.configured_ms
        } else {
            cf.duration_ms
        };
        let rem_ms = dur_ms.saturating_sub(pos_ms);

        // Clear post-completion lockout once audio returns to Idle (or a brand-new generation starts).
        if cf.phase == CrossfadeUiPhase::Idle {
            self.await_cf_idle = false;
        }
        let cf_already_completed = self.await_cf_idle
            || (cf.mix_generation > 0 && cf.mix_generation == self.completed_mix_generation);

        let track_switched = active_uri.is_some() && self.last_active_uri.as_deref() != active_uri;
        let had_prev_active = self.last_active_uri.is_some();
        if let Some(u) = active_uri
            && self.last_active_uri.as_deref() != Some(u)
        {
            self.last_active_uri = Some(u.to_owned());
        }

        // First-frame / idle initialization.
        if self.displayed.is_none() && self.phase == DropletPhase::Idle {
            self.displayed = up_next.clone();
        }

        // Guard against stale delayed track-switch metadata re-triggering a reveal right after
        // a crossfade already completed for that exact track.
        let is_post_cf_same_track =
            active_uri.is_some() && active_uri == self.last_crossfaded_uri.as_deref();

        // Manual / non-crossfade track switch while idle or in zero-cf countdown.
        if track_switched && had_prev_active && !is_post_cf_same_track {
            let in_active_cf =
                cf_ms > 0 && !cf_already_completed && cf.phase != CrossfadeUiPhase::Idle;
            if !in_active_cf {
                match self.phase {
                    DropletPhase::Idle => {
                        let displayed_changed = self.displayed.as_ref().map(|t| t.uri.as_str())
                            != up_next.as_ref().map(|t| t.uri.as_str());
                        if displayed_changed {
                            if self.displayed.is_some() {
                                self.phase = DropletPhase::CompletingOut;
                                self.phase_timer = 0.16; // Skip completion bloom; glide straight out.
                                self.ring_progress = 0.0;
                                self.ring_alpha = 0.0;
                                self.completion_pulse = 0.0;
                                self.hold_alpha = self.hold_alpha.max(1.0);
                            } else if up_next.is_some() {
                                self.displayed = up_next.clone();
                                self.phase = DropletPhase::RevealingIn;
                                self.phase_timer = 0.0;
                                self.fade_alpha = 0.0;
                                self.slide_y_px = 8.0;
                                self.ring_progress = 0.0;
                                self.ring_alpha = 0.0;
                                self.hold_alpha = 1.0;
                            }
                        }
                    }
                    DropletPhase::Arming if cf_ms == 0 => {
                        // Zero-crossfade countdown reached track switch: close ring cleanly and swap.
                        self.ring_progress = 1.0;
                        self.ring_alpha = 1.0;
                        self.hold_alpha = 1.0;
                        self.completion_pulse = 1.0;
                        self.phase = DropletPhase::CompletingOut;
                        self.phase_timer = 0.0;
                    }
                    _ => {}
                }
            }
        }

        match self.phase {
            DropletPhase::Idle => {
                self.completion_pulse = 0.0;
                self.slide_y_px *= (1.0 - dt * 14.0).max(0.0);
                if self.slide_y_px.abs() < 0.05 {
                    self.slide_y_px = 0.0;
                }
                self.hold_alpha = (self.hold_alpha - dt * 2.4).max(0.0);
                self.ring_alpha = (self.ring_alpha - dt * 4.5).max(0.0);
                if self.ring_alpha <= 0.008 {
                    self.ring_progress = 0.0;
                    self.ring_alpha = 0.0;
                }

                let can_crossfade = cf_ms > 0 && !cf_already_completed;
                let entering_cf_on_switch = can_crossfade
                    && cf.phase != CrossfadeUiPhase::Idle
                    && track_switched
                    && self.displayed.is_some();

                // Keep displayed Up-Next fresh while Idle, smoothly fading out if queue becomes empty
                // instead of popping out in a single frame.
                if !entering_cf_on_switch {
                    if up_next.is_some() {
                        self.displayed = up_next.clone();
                        self.fade_alpha = (self.fade_alpha + dt * 3.5).min(1.0);
                    } else if self.displayed.is_some() {
                        self.fade_alpha = (self.fade_alpha - dt * 4.5).max(0.0);
                        if self.fade_alpha <= 0.01 {
                            self.fade_alpha = 0.0;
                            self.displayed = None;
                        }
                    } else {
                        self.fade_alpha = 0.0;
                    }
                } else {
                    self.fade_alpha = (self.fade_alpha + dt * 3.5).min(1.0);
                }

                if can_crossfade && cf.phase == CrossfadeUiPhase::Mixing && self.displayed.is_some()
                {
                    // Audible crossfade just started (t = 0.0, Track 1): glide droplet in right now!
                    self.phase = DropletPhase::CrossfadeSweep;
                    self.ring_progress = cf.progress.clamp(0.0, 1.0);
                    self.ring_alpha = 0.0;
                    if self.hold_alpha < 0.05 {
                        self.slide_y_px = 8.0;
                    }
                    self.phase_timer = 0.0;
                } else if can_crossfade
                    && cf.phase == CrossfadeUiPhase::Preparing
                    && self.displayed.is_some()
                {
                    // Crossfade is preparing (tail capture / cushion draining): silently lock Track B
                    // WITHOUT waking `hold_alpha`, so the droplet stays hidden until crossfade starts!
                    self.phase = DropletPhase::Arming;
                    self.ring_progress = 0.0;
                    self.ring_alpha = 0.0;
                    self.phase_timer = 0.0;
                } else if cf_ms == 0
                    && is_playing
                    && dur_ms >= 8_000
                    && rem_ms <= 3_000
                    && self.displayed.is_some()
                {
                    // Zero-crossfade mode: clean 3-second countdown sweep before track end.
                    self.phase = DropletPhase::Arming;
                    self.ring_progress = (1.0 - (rem_ms as f32 / 3_000.0)).clamp(0.0, 0.98);
                    self.ring_alpha = 0.0;
                    self.phase_timer = 0.0;
                }
            }

            DropletPhase::Arming => {
                if self.displayed.is_some() {
                    self.fade_alpha = (self.fade_alpha + dt * 3.5).min(1.0);
                } else {
                    self.fade_alpha = 0.0;
                }
                self.completion_pulse = 0.0;
                self.slide_y_px *= (1.0 - dt * 14.0).max(0.0);

                if cf_ms > 0 {
                    // Stay hidden while idle during Preparing (tail capture & cushion drain):
                    // droplet must only appear at the exact start of audible Mixing (`cf.progress == 0.0`).
                    self.hold_alpha = (self.hold_alpha - dt * 2.4).max(0.0);
                    self.ring_progress = 0.0;
                    self.ring_alpha = 0.0;

                    match cf.phase {
                        CrossfadeUiPhase::Mixing if !cf_already_completed => {
                            self.phase = DropletPhase::CrossfadeSweep;
                            self.ring_progress = cf.progress.clamp(0.0, 1.0);
                            self.ring_alpha = 0.0;
                            if self.hold_alpha < 0.05 {
                                self.slide_y_px = 8.0;
                            }
                            self.phase_timer = 0.0;
                        }
                        CrossfadeUiPhase::Preparing => {
                            // Keep displayed locked to the incoming track once captured,
                            // unless it is still empty.
                            if self.displayed.is_none() {
                                self.displayed = up_next;
                            }
                        }
                        CrossfadeUiPhase::Idle => {
                            // Crossfade was cancelled before mixing started.
                            self.phase = DropletPhase::Idle;
                        }
                        _ => {}
                    }
                } else {
                    // Zero-crossfade 3-second countdown: wake droplet smoothly for the 3s sweep.
                    self.hold_alpha = (self.hold_alpha + dt * 3.2).min(1.0);
                    if !is_playing {
                        // Pause holds countdown in place cleanly.
                    } else if rem_ms > 3_500 || self.displayed.is_none() {
                        // User sought backward or cleared queue.
                        self.phase = DropletPhase::Idle;
                    } else {
                        let target = (1.0 - (rem_ms as f32 / 3_000.0)).clamp(0.0, 0.99);
                        self.ring_progress = self.ring_progress.max(target);
                        self.ring_alpha = (self.ring_alpha + dt * 5.0).min(1.0);
                    }
                }
            }

            DropletPhase::CrossfadeSweep => {
                self.fade_alpha = (self.fade_alpha + dt * 4.5).min(1.0);
                self.hold_alpha = (self.hold_alpha + dt * 4.5).min(1.0);
                self.slide_y_px *= (1.0 - dt * 12.0).max(0.0);
                if self.slide_y_px.abs() < 0.05 {
                    self.slide_y_px = 0.0;
                }
                self.ring_alpha = (self.ring_alpha + dt * 6.0).min(1.0);
                self.completion_pulse = 0.0;

                match cf.phase {
                    CrossfadeUiPhase::Mixing => {
                        // EXACT 1:1 LOCK TO SPEAKER CROSSFADE PROGRESS:
                        // - 0.000 at t = 0s (crossfade start)
                        // - 0.500 at t = D/2 (6s for 12s cf, exact track switch)
                        // - 1.000 at t = D (12s for 12s cf, exact crossfade end)
                        let target = cf.progress.clamp(0.0, 1.0);
                        // Monotonic guard against tiny float noise while never running ahead of audio.
                        if target >= self.ring_progress {
                            self.ring_progress = target;
                        }
                        if self.ring_progress >= 0.997 {
                            self.finish_crossfade_sweep(cf, true);
                        }
                    }
                    CrossfadeUiPhase::Idle => {
                        if self.ring_progress >= 0.50 {
                            // Normal completion or Smart Silence early finish past midpoint:
                            // close ring cleanly, fade out, and reveal next track without outline.
                            self.finish_crossfade_sweep(cf, false);
                        } else {
                            // Crossfade was cancelled in first half (user seek / skip / stop):
                            // immediately clear outline so no stale partial ring is drawn on another track.
                            self.ring_progress = 0.0;
                            self.ring_alpha = 0.0;
                            self.completion_pulse = 0.0;
                            self.phase = DropletPhase::Idle;
                            self.displayed = up_next;
                        }
                    }
                    CrossfadeUiPhase::Preparing => {
                        // Should not happen mid-sweep; hold calmly.
                    }
                }
            }

            DropletPhase::CompletingOut => {
                const BLOOM_SECS: f32 = 0.16;
                const FADE_OUT_SECS: f32 = 0.34;
                const TOTAL_SECS: f32 = BLOOM_SECS + FADE_OUT_SECS;

                self.phase_timer += dt;
                self.hold_alpha = 1.0;

                if self.phase_timer < BLOOM_SECS {
                    // Brief luminous completion bloom with closed 100% ring.
                    let t = (self.phase_timer / BLOOM_SECS).clamp(0.0, 1.0);
                    self.fade_alpha = 1.0;
                    self.slide_y_px = 0.0;
                    self.completion_pulse = (t * std::f32::consts::PI).sin();
                } else {
                    let t = ((self.phase_timer - BLOOM_SECS) / FADE_OUT_SECS).clamp(0.0, 1.0);
                    let eased = ease_in_out_cubic(t);
                    self.fade_alpha = (1.0 - eased).clamp(0.0, 1.0);
                    self.slide_y_px = -8.0 * eased;
                    self.completion_pulse = (1.0 - t).max(0.0) * 0.4;
                }

                if self.phase_timer >= TOTAL_SECS {
                    // Swap cleanly to the new Up-Next track with ZERO outline ring.
                    self.displayed = up_next;
                    self.ring_progress = 0.0;
                    self.ring_alpha = 0.0;
                    self.completion_pulse = 0.0;
                    self.fade_alpha = 0.0;
                    self.phase_timer = 0.0;
                    if self.displayed.is_some() {
                        self.slide_y_px = 8.0;
                        self.phase = DropletPhase::RevealingIn;
                    } else {
                        self.slide_y_px = 0.0;
                        self.hold_alpha = 0.0;
                        self.phase = DropletPhase::Idle;
                    }
                }
            }

            DropletPhase::RevealingIn => {
                const REVEAL_SECS: f32 = 0.38;
                self.phase_timer += dt;
                self.ring_progress = 0.0;
                self.ring_alpha = 0.0;
                self.completion_pulse = 0.0;
                self.hold_alpha = 1.0;

                let t = (self.phase_timer / REVEAL_SECS).clamp(0.0, 1.0);
                let eased = ease_out_cubic(t);
                self.fade_alpha = eased;
                self.slide_y_px = 8.0 * (1.0 - eased);

                if self.displayed.is_none() && up_next.is_some() {
                    self.displayed = up_next;
                }

                if self.phase_timer >= REVEAL_SECS {
                    self.fade_alpha = 1.0;
                    self.slide_y_px = 0.0;
                    self.phase_timer = 0.0;
                    self.phase = DropletPhase::PostRevealHold;
                }
            }

            DropletPhase::PostRevealHold => {
                const HOLD_SECS: f32 = 2.2;
                const DECAY_SECS: f32 = 0.65;

                // If a brand-new back-to-back crossfade starts mixing during calm hold,
                // transition straight into CrossfadeSweep so its outline starts cleanly at t = 0.
                if cf_ms > 0
                    && !cf_already_completed
                    && cf.phase == CrossfadeUiPhase::Mixing
                    && self.displayed.is_some()
                {
                    self.phase = DropletPhase::CrossfadeSweep;
                    self.ring_progress = cf.progress.clamp(0.0, 1.0);
                    self.ring_alpha = 0.0;
                    self.phase_timer = 0.0;
                    return;
                }

                self.phase_timer += dt;
                self.fade_alpha = 1.0;
                self.slide_y_px = 0.0;
                self.ring_progress = 0.0;
                self.ring_alpha = 0.0;
                self.completion_pulse = 0.0;

                // Keep displayed synced if user edits queue during calm hold.
                if up_next.is_some() {
                    self.displayed = up_next;
                }

                if self.phase_timer <= HOLD_SECS {
                    self.hold_alpha = 1.0;
                } else {
                    let t = ((self.phase_timer - HOLD_SECS) / DECAY_SECS).clamp(0.0, 1.0);
                    self.hold_alpha = (1.0 - ease_in_out_cubic(t)).clamp(0.0, 1.0);
                    if t >= 1.0 {
                        self.hold_alpha = 0.0;
                        self.last_crossfaded_uri = None;
                        self.phase = DropletPhase::Idle;
                    }
                }
            }
        }
    }

    fn finish_crossfade_sweep(&mut self, cf: CrossfadeTelemetry, still_mixing: bool) {
        self.ring_progress = 1.0;
        self.ring_alpha = 1.0;
        self.hold_alpha = 1.0;
        self.completion_pulse = 0.0;
        self.phase_timer = 0.0;
        self.await_cf_idle = still_mixing;
        if cf.mix_generation > 0 {
            self.completed_mix_generation = cf.mix_generation;
        }
        self.last_crossfaded_uri = self.displayed.as_ref().map(|t| t.uri.clone());
        self.phase = DropletPhase::CompletingOut;
    }
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[inline]
fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        let f = -2.0 * t + 2.0;
        1.0 - (f * f * f) * 0.5
    }
}

// ============================================================================
// Zero-Alloc Mali-400 MP 3-Band Anti-Aliased Glowing Pill Outline Mesh
// ============================================================================

#[derive(Clone, Copy)]
struct PerimeterSample {
    pos: Pos2,
    normal: Vec2,
    /// Normalized arc position along the currently drawn sweep (`0.0` = tail, `1.0` = leading head).
    sweep_u: f32,
}

thread_local! {
    static OUTLINE_SAMPLES: RefCell<Vec<PerimeterSample>> = RefCell::new(Vec::with_capacity(64));
}

/// Samples a stadium/pill perimeter clockwise starting at top-center `(cx, top_y)` up to
/// `frac` (`0.0..=1.0`) of total perimeter length into `out` with zero heap allocations.
///
/// Exact geometric milestones:
/// - `frac = 0.00`: top-center
/// - `frac = 0.50`: exact bottom-center (visually unmistakable 50% halfway mark!)
/// - `frac = 1.00`: exact closed full perimeter back at top-center
fn sample_pill_perimeter(rect: Rect, frac: f32, out: &mut Vec<PerimeterSample>) {
    out.clear();
    let frac = frac.clamp(0.0, 1.0);
    if frac <= 0.001 {
        return;
    }

    let r = (rect.height() * 0.5).max(1.0);
    let straight = (rect.width() - rect.height()).max(0.0);
    let half_straight = straight * 0.5;
    let arc_len = std::f32::consts::PI * r;
    let perim = 2.0 * straight + 2.0 * arc_len;
    if perim <= 1.0 {
        return;
    }

    let sweep_len = perim * frac;
    let inv_sweep = 1.0 / sweep_len.max(1e-3);
    let cx = rect.center().x;
    let cy = rect.center().y;
    let top_y = rect.top();
    let bot_y = rect.bottom();
    let right_cx = rect.right() - r;
    let left_cx = rect.left() + r;

    let mut covered = 0.0_f32;
    let push_sample = |out: &mut Vec<PerimeterSample>, pos: Pos2, normal: Vec2, dist: f32| {
        out.push(PerimeterSample {
            pos,
            normal,
            sweep_u: (dist * inv_sweep).clamp(0.0, 1.0),
        });
    };

    // Start at exact top-center.
    push_sample(out, Pos2::new(cx, top_y), Vec2::new(0.0, -1.0), 0.0);

    // 1. Top-right straight segment.
    let seg1 = (sweep_len - covered).clamp(0.0, half_straight);
    if seg1 > 0.0 {
        covered += seg1;
        push_sample(
            out,
            Pos2::new(cx + seg1, top_y),
            Vec2::new(0.0, -1.0),
            covered,
        );
    }
    if covered >= sweep_len - 0.01 {
        return;
    }

    // 2. Right semicircle (24 smooth segments, -PI/2 -> +PI/2).
    const ARC_SEGS: usize = 24;
    let seg2 = (sweep_len - covered).clamp(0.0, arc_len);
    if seg2 > 0.0 {
        let end_frac = seg2 / arc_len;
        let steps = ((ARC_SEGS as f32) * end_frac).ceil().max(1.0) as usize;
        for i in 1..=steps {
            let local_f = (i as f32 / steps as f32) * end_frac;
            let angle = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * local_f;
            let (sa, ca) = angle.sin_cos();
            let normal = Vec2::new(ca, sa);
            let pos = Pos2::new(right_cx + r * ca, cy + r * sa);
            push_sample(out, pos, normal, covered + arc_len * local_f);
        }
        covered += seg2;
    }
    if covered >= sweep_len - 0.01 {
        return;
    }

    // 3. Bottom straight segment (right -> left).
    // Include midpoint sample at exact bottom-center when passing through 50% for crisp symmetry.
    let seg3 = (sweep_len - covered).clamp(0.0, straight);
    if seg3 > 0.0 {
        if seg3 > half_straight && half_straight > 0.5 {
            push_sample(
                out,
                Pos2::new(cx, bot_y),
                Vec2::new(0.0, 1.0),
                covered + half_straight,
            );
        }
        covered += seg3;
        push_sample(
            out,
            Pos2::new(right_cx - seg3, bot_y),
            Vec2::new(0.0, 1.0),
            covered,
        );
    }
    if covered >= sweep_len - 0.01 {
        return;
    }

    // 4. Left semicircle (24 smooth segments, +PI/2 -> +3*PI/2).
    let seg4 = (sweep_len - covered).clamp(0.0, arc_len);
    if seg4 > 0.0 {
        let end_frac = seg4 / arc_len;
        let steps = ((ARC_SEGS as f32) * end_frac).ceil().max(1.0) as usize;
        for i in 1..=steps {
            let local_f = (i as f32 / steps as f32) * end_frac;
            let angle = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * local_f;
            let (sa, ca) = angle.sin_cos();
            let normal = Vec2::new(ca, sa);
            let pos = Pos2::new(left_cx + r * ca, cy + r * sa);
            push_sample(out, pos, normal, covered + arc_len * local_f);
        }
        covered += seg4;
    }
    if covered >= sweep_len - 0.01 {
        return;
    }

    // 5. Top-left straight segment back to exact top-center.
    let seg5 = (sweep_len - covered).clamp(0.0, half_straight);
    if seg5 > 0.0 {
        covered += seg5;
        push_sample(
            out,
            Pos2::new(left_cx + seg5, top_y),
            Vec2::new(0.0, -1.0),
            covered,
        );
    }
}

/// Renders the progressive crossfade outline around the pill as a single zero-alloc
/// 3-band anti-aliased glowing ribbon `Mesh` (1 untextured draw batch on Mali-400 MP).
fn paint_pill_progress_outline(
    painter: &egui::Painter,
    rect: Rect,
    frac: f32,
    alpha_mul: f32,
    time: f64,
    completion_pulse: f32,
) {
    let frac = frac.clamp(0.0, 1.0);
    if frac <= 0.002 || alpha_mul <= 0.008 {
        return;
    }

    let inset_rect = rect.shrink(0.5);
    let closed = frac >= 0.997;

    // Subtle organic breathing + crisp completion bloom.
    let breathe = 0.88 + 0.12 * (time as f32 * 3.8).sin();
    let bloom = 1.0 + 0.32 * completion_pulse.clamp(0.0, 1.0);

    // 4-ring ribbon offsets (px along outward normal):
    // [outer_glow_zero, outer_core, inner_core, inner_glow_zero]
    let core_half = 1.25 + 0.25 * completion_pulse;
    let outer_glow = 4.2 + 1.4 * completion_pulse;
    let inner_glow = 3.2 + 0.8 * completion_pulse;

    OUTLINE_SAMPLES.with(|cell| {
        let mut samples = cell.borrow_mut();
        sample_pill_perimeter(inset_rect, if closed { 1.0 } else { frac }, &mut samples);
        let n = samples.len();
        if n < 2 {
            return;
        }

        let mut mesh = Mesh::default();
        mesh.vertices.reserve(n * 4);
        mesh.indices.reserve((n - 1) * 18);

        for s in samples.iter() {
            // Subtle tail-to-head luminance gradient (uniform bright when closed at 100%).
            let head_boost = if closed { 1.0 } else { 0.78 + 0.22 * s.sweep_u };
            // Gentle taper on the very start of the open trail so it looks sculpted, not chopped.
            let tail_fade = if closed {
                1.0
            } else {
                (s.sweep_u * 18.0).clamp(0.55, 1.0)
            };

            let core_a = (248.0 * head_boost * tail_fade * alpha_mul).clamp(0.0, 255.0) as u8;
            let glow_a = (108.0 * breathe * bloom * head_boost * tail_fade * alpha_mul)
                .clamp(0.0, 225.0) as u8;

            // Core shifts slightly brighter mint-green near the leading comet tip and on completion bloom.
            let tip_whiten = if closed {
                completion_pulse * 0.35
            } else {
                (s.sweep_u.powi(4) * 0.28).clamp(0.0, 0.28)
            };
            let cr = (30.0 + tip_whiten * 195.0).clamp(0.0, 255.0) as u8;
            let cg = (215.0 + tip_whiten * 40.0).clamp(0.0, 255.0) as u8;
            let cb = (96.0 + tip_whiten * 135.0).clamp(0.0, 255.0) as u8;

            let core_col = Color32::from_rgba_unmultiplied(cr, cg, cb, core_a);
            let outer_col = Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 0);
            let inner_col = Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 0);
            // Mid-glow is naturally achieved by interpolating from `core_col` to transparent edge;
            // we modulate edge radius with `glow_a` weight for crisp Mali-400 AA with zero overdraw.
            let glow_scale = (glow_a as f32 / 120.0).clamp(0.35, 1.35);

            let p_out_aa = s.pos + s.normal * (outer_glow * glow_scale);
            let p_out_core = s.pos + s.normal * core_half;
            let p_in_core = s.pos - s.normal * core_half;
            let p_in_aa = s.pos - s.normal * (inner_glow * glow_scale);

            mesh.vertices.push(Vertex {
                pos: p_out_aa,
                uv: Pos2::ZERO,
                color: outer_col,
            });
            mesh.vertices.push(Vertex {
                pos: p_out_core,
                uv: Pos2::ZERO,
                color: core_col,
            });
            mesh.vertices.push(Vertex {
                pos: p_in_core,
                uv: Pos2::ZERO,
                color: core_col,
            });
            mesh.vertices.push(Vertex {
                pos: p_in_aa,
                uv: Pos2::ZERO,
                color: inner_col,
            });
        }

        // Stitch 3 contiguous triangle strips (outer AA, luminous core, inner AA).
        for i in 0..(n - 1) {
            let a = (i * 4) as u32;
            let b = ((i + 1) * 4) as u32;
            for band in 0..3u32 {
                let a0 = a + band;
                let a1 = a + band + 1;
                let b0 = b + band;
                let b1 = b + band + 1;
                mesh.indices.extend_from_slice(&[a0, a1, b0, a1, b1, b0]);
            }
        }

        painter.add(Shape::mesh(mesh));

        // Leading luminous comet head (melts gracefully into the closed ring over 0.96..1.0).
        if !closed && let Some(tip) = samples.last() {
            let tip_fade = ((1.0 - frac) * 25.0).clamp(0.0, 1.0) * alpha_mul;
            if tip_fade > 0.02 {
                painter.circle_filled(
                    tip.pos,
                    5.2,
                    Color32::from_rgba_unmultiplied(
                        0x1E,
                        0xD7,
                        0x60,
                        (145.0 * breathe * tip_fade).clamp(0.0, 210.0) as u8,
                    ),
                );
                painter.circle_filled(
                    tip.pos,
                    2.4,
                    Color32::from_rgba_unmultiplied(
                        255,
                        255,
                        255,
                        (250.0 * tip_fade).clamp(0.0, 255.0) as u8,
                    ),
                );
            }
        }
    });
}

// ============================================================================
// Up-Next Droplet ("Blob") Renderer
// ============================================================================

/// Paints the top-right fullscreen player Up-Next droplet ("blob") with frosted
/// glass depth, circular cover thumbnail, and crossfade-synchronized perimeter outline.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_up_next_droplet(
    ui: &mut egui::Ui,
    state: &mut TvUiState,
    fallback_cover: &TextureHandle,
    next_track: &LiveTrackItem,
    cover_colors: [[u8; 3]; 2],
    sheet_rect: Rect,
    chrome_alpha: f32,
) {
    let ring_visible = state.droplet.is_ring_visible();
    let ring_alpha = state.droplet.ring_alpha.clamp(0.0, 1.0);
    let fade_alpha = state.droplet.fade_alpha.clamp(0.0, 1.0);
    let hold_alpha = state.droplet.hold_alpha.clamp(0.0, 1.0);
    let base_alpha = chrome_alpha
        .max(hold_alpha)
        .max(if ring_visible { ring_alpha } else { 0.0 });
    let alpha = (base_alpha * fade_alpha).clamp(0.0, 1.0);
    if alpha <= 0.015 {
        return;
    }

    let droplet_w = TvLayoutMetrics::from_rect(sheet_rect).timeline_droplet_w;
    let droplet_h = 56.0;
    let slide_y = state.droplet.slide_y_px;
    let droplet_rect = Rect::from_min_size(
        Pos2::new(
            sheet_rect.right() - 72.0 - droplet_w,
            sheet_rect.top() + 24.0 + slide_y,
        ),
        Vec2::new(droplet_w, droplet_h),
    );
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(droplet_rect.expand(14.0)));
    child.multiply_opacity(alpha);

    if state.droplet.is_animating() {
        child.ctx().request_repaint();
        // Pre-fetch next track HQ cover early so track switch lands with zero decode hitch.
        if let Some(ref url) = next_track.image_url {
            let _ = state.resolve_cover_hq(Some(url.as_str()), fallback_cover);
        }
    }

    // Soft ambient drop shadow.
    child.painter().rect_filled(
        droplet_rect.translate(Vec2::new(0.0, 4.0)),
        CornerRadius::same(28),
        Color32::from_black_alpha(56),
    );

    // Cover-tinted frosted glass surface.
    let [tr, tg, tb] = cover_colors[0];
    let bg = Color32::from_rgba_unmultiplied(
        (u16::from(tr) / 3 + 16) as u8,
        (u16::from(tg) / 3 + 18) as u8,
        (u16::from(tb) / 3 + 22) as u8,
        168,
    );
    child
        .painter()
        .rect_filled(droplet_rect, CornerRadius::same(28), bg);

    // Subtle specular hairline border (dims slightly while active green outline wraps it).
    let border_a = if ring_visible {
        (38.0 * (1.0 - 0.55 * ring_alpha)) as u8
    } else {
        38
    };
    child.painter().rect_stroke(
        droplet_rect,
        CornerRadius::same(28),
        Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(255, 255, 255, border_a),
        ),
        StrokeKind::Inside,
    );

    // Crossfade-synchronized glowing progressive perimeter outline.
    if ring_visible {
        let time = child.ctx().input(|i| i.time);
        paint_pill_progress_outline(
            child.painter(),
            droplet_rect,
            state.droplet.ring_progress,
            ring_alpha,
            time,
            state.droplet.completion_pulse,
        );
    }

    // Circular cover thumbnail on the left (deferred texture-sorted batch).
    let thumb_size = 38.0;
    let thumb_rect = Rect::from_center_size(
        Pos2::new(droplet_rect.left() + 28.0, droplet_rect.center().y),
        Vec2::splat(thumb_size),
    );
    let tex_id = state.resolve_cover(next_track.image_url.as_deref(), fallback_cover);
    paint_tv_cover(&mut child, thumb_rect, tex_id, 19.0);

    // Crisp "Далее" header + truncated clean track title.
    let text_x = thumb_rect.right() + 12.0;
    child.painter().text(
        Pos2::new(text_x, droplet_rect.center().y - 10.0),
        Align2::LEFT_CENTER,
        "Далее",
        theme::semibold(12.5),
        Color32::from_rgba_unmultiplied(255, 255, 255, 215),
    );
    let title = truncate_chars(clean_track_title(&next_track.title), 19);
    child.painter().text(
        Pos2::new(text_x, droplet_rect.center().y + 8.5),
        Align2::LEFT_CENTER,
        title,
        theme::semibold(15.0),
        Color32::WHITE,
    );
}
