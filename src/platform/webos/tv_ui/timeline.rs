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
