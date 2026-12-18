use super::*;

/// Clean-slate 60 FPS playback timeline clock & visual SeekBar controller.
///
/// Decouples logical playback position (used for `MM:SS` readout, lyrics sync,
/// and crossfade countdown) from the rendered SeekBar fill. On track switches
/// (including crossfade handoffs), the outgoing track's fill completes smoothly
/// to the right edge (`100%`) and fades out while the incoming track's bar
/// grows cleanly forward from `0%` — never rewinding backward across the bar.
/// Holds the outgoing track's SeekBar during the first half (`0.0 -> 0.5`) of an
/// active crossfade so Track 1 reaches exact `100%` (`D_1 - cf/2`) at the 50/50
/// acoustic midpoint before Track 2 takes over cleanly at `0%` (`0:00`).
#[derive(Clone, Debug)]
pub(super) struct CrossfadeMidpointHold {
    pub(super) start_disp_ms: f64,
    pub(super) eff_dur_ms: u32,
    pub(super) half_cf_ms: u32,
    pub(super) elapsed_secs: f32,
}

#[derive(Clone, Debug)]
pub(super) struct TimelineClock {
    pub(super) uri: Option<String>,
    /// Raw track duration from Spotify/engine (used for lyrics sync & droplet triggers).
    pub(super) duration_ms: u32,
    /// Incoming half-crossfade (`cf_ms - cf_ms/2`) trimmed from the start when entered via crossfade.
    pub(super) in_trim_ms: u32,
    /// Outgoing half-crossfade (`cf_ms / 2`) trimmed from the end when crossfading into a next track.
    pub(super) out_trim_ms: u32,
    /// Displayed SeekBar duration (`duration_ms - in_trim_ms - out_trim_ms`).
    pub(super) effective_duration_ms: u32,
    pub(super) midpoint_hold: Option<CrossfadeMidpointHold>,
    pub(super) engine_pos_ms: f64,
    pub(super) display_pos_ms: f64,
    #[cfg(test)]
    pub(super) last_eval_time: Option<f64>,
    pub(super) visual_frac: f32,
    pub(super) outgoing_frac: f32,
    pub(super) outgoing_alpha: f32,
    pub(super) crossfade_glow: f32,
    pub(super) initialized: bool,
}

impl Default for TimelineClock {
    fn default() -> Self {
        Self {
            uri: None,
            duration_ms: 1_000,
            in_trim_ms: 0,
            out_trim_ms: 0,
            effective_duration_ms: 1_000,
            midpoint_hold: None,
            engine_pos_ms: 0.0,
            display_pos_ms: 0.0,
            #[cfg(test)]
            last_eval_time: None,
            visual_frac: 0.0,
            outgoing_frac: 0.0,
            outgoing_alpha: 0.0,
            crossfade_glow: 0.0,
            initialized: false,
        }
    }
}

impl TimelineClock {
    /// Raw logical playback position in ms (used for lyrics sync and droplet triggers).
    #[inline]
    pub(super) fn pos_ms(&self) -> u32 {
        (self.display_pos_ms.round().max(0.0) as u32).min(self.duration_ms.max(1))
    }

    /// Displayed SeekBar elapsed position in ms (trimmed by incoming/outgoing half-crossfade).
    #[inline]
    pub(super) fn seekbar_pos_ms(&self) -> u32 {
        if let Some(ref hold) = self.midpoint_hold {
            ((self.visual_frac * hold.eff_dur_ms as f32).round().max(0.0) as u32)
                .min(hold.eff_dur_ms)
        } else {
            ((self.display_pos_ms - f64::from(self.in_trim_ms))
                .round()
                .max(0.0) as u32)
                .min(self.effective_duration_ms.max(1))
        }
    }

    /// Displayed SeekBar total duration in ms (trimmed by incoming/outgoing half-crossfade).
    #[inline]
    pub(super) fn seekbar_duration_ms(&self) -> u32 {
        if let Some(ref hold) = self.midpoint_hold {
            hold.eff_dur_ms.max(1_000)
        } else {
            self.effective_duration_ms.max(1_000)
        }
    }

    #[inline]
    pub(super) fn is_visual_settling(&self) -> bool {
        if self.midpoint_hold.is_some() {
            return true;
        }
        let target = ((self.display_pos_ms - f64::from(self.in_trim_ms)).max(0.0) as f32
            / self.effective_duration_ms.max(1) as f32)
            .clamp(0.0, 1.0);
        (target - self.visual_frac).abs() > 0.001
            || self.outgoing_alpha > 0.01
            || (self.crossfade_glow > 0.01 && self.crossfade_glow < 0.99)
    }

    pub(super) fn set_scrub_preview(&mut self, target_ms: u32, dur_ms: u32, uri: Option<String>) {
        if !self.initialized {
            self.uri = uri;
            self.initialized = true;
        }
        self.midpoint_hold = None;
        self.duration_ms = dur_ms.max(1_000);
        if target_ms < self.in_trim_ms {
            self.in_trim_ms = 0;
        }
        self.effective_duration_ms = self
            .duration_ms
            .saturating_sub(self.in_trim_ms)
            .saturating_sub(self.out_trim_ms)
            .max(1_000);
        self.display_pos_ms = f64::from(target_ms.min(self.duration_ms));
    }

    /// Advances the timeline by `dt` seconds. Returns `true` if an active scrub
    /// target has been caught up by the engine and should be cleared.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn step(
        &mut self,
        dt: f32,
        np: Option<&crate::platform::webos::live_bridge::LiveNowPlaying>,
        fallback_pos_ms: u32,
        fallback_dur_ms: u32,
        scrub_target_ms: Option<u32>,
        scrub_debounce_secs: f32,
        cf_phase: super::audio::CrossfadeUiPhase,
        cf_audio_prog: f32,
        cf_ms: u32,
        out_trim_ms: u32,
    ) -> bool {
        let mut clear_scrub = false;
        let dt_clamped = dt.clamp(0.0, 10.0);

        if let Some(np) = np {
            let dur_ms = np.duration_ms.max(1_000);
            let base_ms = f64::from(np.position_ms.min(dur_ms));
            let uri_changed = !self.initialized || self.uri != np.uri;

            if uri_changed {
                clear_scrub = scrub_target_ms.is_some();
                let entered_via_cf = self.initialized
                    && cf_ms > 0
                    && cf_phase != super::audio::CrossfadeUiPhase::Idle
                    && dur_ms > cf_ms + 2_000;
                let out_half_ms = cf_ms / 2;
                let in_half_ms = if entered_via_cf {
                    cf_ms.saturating_sub(out_half_ms)
                } else {
                    0
                };
                let prev_eff_dur = self.effective_duration_ms.max(1_000);
                let prev_disp_ms = (self.display_pos_ms - f64::from(self.in_trim_ms))
                    .clamp(0.0, f64::from(prev_eff_dur));

                self.uri = np.uri.clone();
                self.duration_ms = dur_ms;
                self.in_trim_ms = in_half_ms;
                self.out_trim_ms = out_trim_ms;
                self.effective_duration_ms = dur_ms
                    .saturating_sub(self.in_trim_ms)
                    .saturating_sub(self.out_trim_ms)
                    .max(1_000);
                self.engine_pos_ms = base_ms;
                self.display_pos_ms = base_ms;

                if entered_via_cf
                    && cf_audio_prog < 0.5
                    && base_ms < f64::from(in_half_ms)
                    && out_half_ms > 0
                {
                    // First half of crossfade belongs to Track 1: glide its SeekBar smoothly
                    // to exact 100% (`prev_eff_dur`) at the 50/50 midpoint before handing off
                    // to Track 2 at exact 0% (`0:00`).
                    self.midpoint_hold = Some(CrossfadeMidpointHold {
                        start_disp_ms: prev_disp_ms,
                        eff_dur_ms: prev_eff_dur,
                        half_cf_ms: out_half_ms,
                        elapsed_secs: 0.0,
                    });
                } else {
                    self.midpoint_hold = None;
                    if self.initialized && self.visual_frac > 0.05 {
                        self.outgoing_frac = self.visual_frac.clamp(0.0, 1.0);
                        self.outgoing_alpha = 1.0;
                    }
                    self.visual_frac = ((base_ms - f64::from(self.in_trim_ms)).max(0.0) as f32
                        / self.effective_duration_ms as f32)
                        .clamp(0.0, 1.0);
                }
                self.initialized = true;
            } else if let Some(scrub_ms) = scrub_target_ms {
                self.midpoint_hold = None;
                let target_ms = f64::from(scrub_ms.min(dur_ms));
                self.duration_ms = dur_ms;
                if scrub_ms < self.in_trim_ms {
                    self.in_trim_ms = 0;
                }
                self.out_trim_ms = out_trim_ms;
                self.effective_duration_ms = dur_ms
                    .saturating_sub(self.in_trim_ms)
                    .saturating_sub(self.out_trim_ms)
                    .max(1_000);
                self.engine_pos_ms = base_ms;
                if scrub_debounce_secs <= 0.0 && (base_ms - target_ms).abs() <= 1_500.0 {
                    self.display_pos_ms = base_ms;
                    clear_scrub = true;
                } else {
                    self.display_pos_ms = target_ms;
                }
            } else {
                self.duration_ms = dur_ms;
                self.out_trim_ms = out_trim_ms;
                self.effective_duration_ms = dur_ms
                    .saturating_sub(self.in_trim_ms)
                    .saturating_sub(self.out_trim_ms)
                    .max(1_000);
                let engine_updated = (base_ms - self.engine_pos_ms).abs() >= 0.5;
                if np.is_playing {
                    let mut snapped_seek = false;
                    if engine_updated {
                        let err = base_ms - self.display_pos_ms;
                        if err.abs() >= 1_800.0 {
                            // Genuine external seek or track jump: land cleanly on exact target.
                            self.display_pos_ms = base_ms;
                            if base_ms < f64::from(self.in_trim_ms) {
                                self.in_trim_ms = 0;
                                self.effective_duration_ms =
                                    dur_ms.saturating_sub(self.out_trim_ms).max(1_000);
                            }
                            self.midpoint_hold = None;
                            snapped_seek = true;
                        } else if err > 600.0 {
                            self.display_pos_ms += err * 0.55;
                        } else if err > 0.0 {
                            self.display_pos_ms += err * 0.30;
                        }
                        self.engine_pos_ms = base_ms;
                    }
                    if !snapped_seek {
                        let skew_ahead = self.display_pos_ms - self.engine_pos_ms;
                        let rate = if skew_ahead > 250.0 { 0.85 } else { 1.0 };
                        let cap_ms = (self.engine_pos_ms + 6_000.0).min(f64::from(dur_ms));
                        let next = self.display_pos_ms + f64::from(dt_clamped) * 1_000.0 * rate;
                        self.display_pos_ms = next.min(cap_ms).clamp(0.0, f64::from(dur_ms));
                    }
                } else {
                    self.engine_pos_ms = base_ms;
                    self.display_pos_ms = base_ms;
                }
            }

            let mut snapped_from_hold = false;
            let target_frac = if let Some(ref mut hold) = self.midpoint_hold {
                hold.elapsed_secs += dt_clamped;
                let audio_half_t = (cf_audio_prog / 0.5).clamp(0.0, 1.0);
                let time_half_t = (hold.elapsed_secs
                    / (hold.half_cf_ms as f32 / 1_000.0).max(0.25))
                .clamp(0.0, 1.0);
                let half_t = if cf_phase == super::audio::CrossfadeUiPhase::Mixing {
                    audio_half_t.max(time_half_t)
                } else {
                    time_half_t
                };
                let past_midpoint = half_t >= 0.995
                    || self.display_pos_ms >= f64::from(self.in_trim_ms)
                    || cf_phase == super::audio::CrossfadeUiPhase::Idle
                    || scrub_target_ms.is_some();
                if past_midpoint {
                    self.midpoint_hold = None;
                    self.outgoing_frac = 1.0;
                    self.outgoing_alpha = 1.0;
                    snapped_from_hold = true;
                    ((self.display_pos_ms - f64::from(self.in_trim_ms)).max(0.0) as f32
                        / self.effective_duration_ms.max(1) as f32)
                        .clamp(0.0, 1.0)
                } else {
                    let held_disp_ms = hold.start_disp_ms
                        + (f64::from(hold.eff_dur_ms) - hold.start_disp_ms) * f64::from(half_t);
                    (held_disp_ms as f32 / hold.eff_dur_ms.max(1) as f32).clamp(0.0, 1.0)
                }
            } else {
                ((self.display_pos_ms - f64::from(self.in_trim_ms)).max(0.0) as f32
                    / self.effective_duration_ms.max(1) as f32)
                    .clamp(0.0, 1.0)
            };

            if snapped_from_hold {
                self.visual_frac = target_frac;
            }

            if dt_clamped > 0.0 {
                let dt_vis = dt_clamped.min(0.1);
                if !snapped_from_hold {
                    let speed = if scrub_target_ms.is_some() {
                        26.0
                    } else {
                        22.0
                    };
                    let k = 1.0 - (-dt_vis * speed).exp();
                    self.visual_frac += (target_frac - self.visual_frac) * k;
                    if (target_frac - self.visual_frac).abs() < 0.0005 {
                        self.visual_frac = target_frac;
                    }
                }

                // Smoothly finish the outgoing track's bar to 100% and fade it away.
                if self.outgoing_alpha > 0.0 {
                    let ok = 1.0 - (-dt_vis * 10.0).exp();
                    self.outgoing_frac += (1.0 - self.outgoing_frac) * ok;
                    self.outgoing_alpha = (self.outgoing_alpha - dt_vis * 1.85).max(0.0);
                }

                let target_glow = match cf_phase {
                    super::audio::CrossfadeUiPhase::Idle => 0.0,
                    super::audio::CrossfadeUiPhase::Preparing => 0.55,
                    super::audio::CrossfadeUiPhase::Mixing => 1.0,
                };
                let gk = 1.0 - (-dt_vis * 8.0).exp();
                self.crossfade_glow += (target_glow - self.crossfade_glow) * gk;
                if (target_glow - self.crossfade_glow).abs() < 0.002 {
                    self.crossfade_glow = target_glow;
                }
            }
        } else {
            self.duration_ms = fallback_dur_ms.max(1_000);
            self.in_trim_ms = 0;
            self.out_trim_ms = out_trim_ms;
            self.effective_duration_ms =
                self.duration_ms.saturating_sub(self.out_trim_ms).max(1_000);
            self.midpoint_hold = None;
            self.engine_pos_ms = f64::from(fallback_pos_ms.min(self.duration_ms));
            self.display_pos_ms = self.engine_pos_ms;
            self.visual_frac = (self.display_pos_ms as f32
                / self.effective_duration_ms.max(1) as f32)
                .clamp(0.0, 1.0);
            self.outgoing_alpha = 0.0;
            self.crossfade_glow = 0.0;
        }

        clear_scrub
    }
}

/// Lifecycle phase of the top-right Up-Next droplet and its progressive outline ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DropletPhase {
    #[default]
    Idle,
    Countdown,
    CrossfadeMix,
    FadingOut,
    FadingIn,
    /// Calm post-crossfade hold showing the new Up-Next track without any outline,
    /// then smoothly decaying `hold_alpha` to `0.0` so idle mode never snaps off.
    PostFadeHold,
}

/// Clean-slate Up-Next droplet & progressive perimeter outline state machine.
///
/// Updated once per frame in `TvUiState::tick` (never mutated during painting).
/// Maintains constant, stall-free angular velocity from `0% -> 100%` across
/// pre-crossfade lead-in and audio crossfade mixing, glides the finished track
/// out, floats the next track in WITHOUT any outline ring, and prevents any
/// duplicate ring trigger while the previous crossfade tail drains.
#[derive(Clone, Debug)]
pub(super) struct DropletOutlineController {
    pub(super) displayed: Option<LiveTrackItem>,
    pub(super) last_active_uri: Option<String>,
    pub(super) phase: DropletPhase,
    pub(super) fade_alpha: f32,
    pub(super) slide_y_px: f32,
    pub(super) ring_progress: f32,
    pub(super) ring_alpha: f32,
    pub(super) mix_start_progress: f32,
    pub(super) mix_elapsed: f32,
    /// Latched `true` when `CrossfadeMix` finishes so a lingering `cf_phase == Mixing`
    /// tail can NEVER re-trigger a second outline ring on the newly revealed Up-Next track.
    pub(super) await_cf_idle: bool,
    /// Seconds remaining to keep the newly revealed Up-Next track readable after `FadingIn`.
    pub(super) hold_timer: f32,
    /// Smooth visibility override (`0.0..=1.0`) blended with `chrome_alpha` via `max`,
    /// guaranteeing the droplet never snaps off in a single frame when idle.
    pub(super) hold_alpha: f32,
    /// URI of the track that just finished `CrossfadeMix` so a late `active_uri`
    /// update during `FadingIn`/`PostFadeHold` is not mistaken for a manual skip.
    pub(super) last_crossfaded_uri: Option<String>,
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
            mix_start_progress: 0.0,
            mix_elapsed: 0.0,
            await_cf_idle: false,
            hold_timer: 0.0,
            hold_alpha: 0.0,
            last_crossfaded_uri: None,
        }
    }
}

impl DropletOutlineController {
    #[inline]
    pub(super) fn is_animating(&self) -> bool {
        self.phase != DropletPhase::Idle
            || self.ring_progress > 0.002
            || self.ring_alpha > 0.01
            || self.hold_alpha > 0.01
            || self.slide_y_px.abs() > 0.05
    }

    #[inline]
    pub(super) fn is_ring_visible(&self) -> bool {
        self.ring_alpha > 0.01 && self.ring_progress > 0.002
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
        cf_ms: u32,
        cf_phase: super::audio::CrossfadeUiPhase,
        cf_audio_prog: f32,
    ) {
        let dt = dt.clamp(0.0, 0.1);
        let rem_ms = dur_ms.saturating_sub(pos_ms);
        let cf_cushion = if cf_ms > 0 {
            super::audio::effective_cushion_ms(cf_ms)
        } else {
            0
        };
        let pre_lead_ms: u32 = if cf_ms > 0 { 2_500 } else { 6_000 };
        let cf_trigger_ms: u32 = if cf_ms > 0 { cf_ms + cf_cushion } else { 0 };
        let countdown_start_ms: u32 = cf_trigger_ms + pre_lead_ms;
        let total_sweep_secs = ((pre_lead_ms as f32 + cf_ms as f32) / 1_000.0).max(1.0);
        let base_vel = 1.0 / total_sweep_secs;

        // Release the post-crossfade ring lockout only once audio crossfade is truly Idle.
        if cf_phase == super::audio::CrossfadeUiPhase::Idle {
            self.await_cf_idle = false;
        }

        // 1. Detect track switch.
        if active_uri != self.last_active_uri.as_deref() {
            let switched_to_displayed = active_uri.is_some()
                && self.displayed.as_ref().map(|t| t.uri.as_str()) == active_uri;
            let in_active_cf = cf_ms > 0
                && !self.await_cf_idle
                && (cf_phase != super::audio::CrossfadeUiPhase::Idle
                    || self.phase == DropletPhase::CrossfadeMix);
            self.last_active_uri = active_uri.map(str::to_string);

            let switched_to_crossfaded = active_uri.is_some()
                && self.last_crossfaded_uri.as_deref() == active_uri
                && matches!(
                    self.phase,
                    DropletPhase::FadingOut | DropletPhase::FadingIn | DropletPhase::PostFadeHold
                );

            if switched_to_crossfaded {
                // Delayed metadata arrival for the track we just crossfaded into:
                // keep the post-crossfade reveal animation running uninterrupted.
            } else if switched_to_displayed || in_active_cf {
                if cf_ms > 0 {
                    // Only enter CrossfadeMix from Idle/Countdown — never restart it
                    // if we are already finishing (FadingOut/FadingIn/PostFadeHold).
                    if matches!(self.phase, DropletPhase::Idle | DropletPhase::Countdown)
                        && !self.await_cf_idle
                    {
                        self.mix_start_progress = self.ring_progress.clamp(0.0, 0.90);
                        self.mix_elapsed = 0.0;
                        self.phase = DropletPhase::CrossfadeMix;
                        self.fade_alpha = 1.0;
                        self.hold_alpha = 1.0;
                        self.slide_y_px = 0.0;
                    }
                } else {
                    self.ring_progress = 1.0;
                    self.ring_alpha = 1.0;
                    self.hold_alpha = 1.0;
                    self.last_crossfaded_uri = self.displayed.as_ref().map(|t| t.uri.clone());
                    self.phase = DropletPhase::FadingOut;
                }
            } else {
                // Manual skip or jump to an unrelated track: reset cleanly without ring.
                self.displayed = up_next.clone();
                self.phase = DropletPhase::Idle;
                self.fade_alpha = 1.0;
                self.slide_y_px = 0.0;
                self.ring_progress = 0.0;
                self.ring_alpha = 0.0;
                self.mix_start_progress = 0.0;
                self.mix_elapsed = 0.0;
                self.hold_timer = 0.0;
                self.hold_alpha = 0.0;
                self.last_crossfaded_uri = None;
            }
        }

        // 2. Advance droplet & outline phase machine with constant, fluid motion.
        match self.phase {
            DropletPhase::Idle => {
                self.fade_alpha = 1.0;
                self.hold_alpha = (self.hold_alpha - dt * 2.5).max(0.0);
                self.slide_y_px += (0.0 - self.slide_y_px) * (1.0 - (-dt * 12.0).exp());
                if self.displayed.as_ref().map(|t| t.uri.as_str())
                    != up_next.as_ref().map(|t| t.uri.as_str())
                {
                    self.displayed = up_next;
                    self.ring_progress = 0.0;
                    self.ring_alpha = 0.0;
                }

                // Smooth decay if we just returned from a backward seek out of Countdown.
                if self.ring_alpha > 0.0 || self.ring_progress > 0.0 {
                    self.ring_alpha = (self.ring_alpha - dt * 4.0).max(0.0);
                    if self.ring_alpha <= 0.01 {
                        self.ring_progress = 0.0;
                    } else {
                        self.ring_progress = (self.ring_progress - dt * 2.5).max(0.0);
                    }
                }

                if is_playing && self.displayed.is_some() {
                    if cf_ms > 0
                        && !self.await_cf_idle
                        && cf_phase != super::audio::CrossfadeUiPhase::Idle
                    {
                        self.mix_start_progress = self.ring_progress.clamp(0.0, 0.90);
                        self.mix_elapsed = 0.0;
                        self.hold_alpha = 1.0;
                        self.phase = DropletPhase::CrossfadeMix;
                    } else if pos_ms >= 2_000
                        && dur_ms > countdown_start_ms.saturating_add(1_500)
                        && rem_ms > 0
                        && rem_ms <= countdown_start_ms
                    {
                        self.phase = DropletPhase::Countdown;
                    }
                }
            }
            DropletPhase::Countdown => {
                self.fade_alpha = 1.0;
                self.slide_y_px = 0.0;
                if cf_ms > 0
                    && !self.await_cf_idle
                    && cf_phase != super::audio::CrossfadeUiPhase::Idle
                {
                    // Seamless handoff into CrossfadeMix at the exact current ring_progress.
                    self.mix_start_progress = self.ring_progress.clamp(0.0, 0.90);
                    self.mix_elapsed = 0.0;
                    self.hold_alpha = 1.0;
                    self.phase = DropletPhase::CrossfadeMix;
                } else if !is_playing {
                    // Hold calmly while paused.
                } else if rem_ms > countdown_start_ms.saturating_add(1_500) {
                    // User sought backward outside the countdown window -> decay cleanly.
                    self.phase = DropletPhase::Idle;
                } else {
                    // Advance at continuous constant velocity matching total_sweep_secs
                    // so there is NEVER a speed drop or stall before crossfade handoff.
                    let time_frac = ((countdown_start_ms.saturating_sub(rem_ms)) as f32
                        / countdown_start_ms.max(1) as f32)
                        .clamp(0.0, 0.98);
                    let steady_next = (self.ring_progress + base_vel * dt).min(0.95);
                    let target = steady_next
                        .max(time_frac * (pre_lead_ms as f32 / total_sweep_secs / 1_000.0));
                    let k = 1.0 - (-dt * 16.0).exp();
                    self.ring_progress = (self.ring_progress + (target - self.ring_progress) * k)
                        .max(steady_next * 0.98)
                        .clamp(0.0, 0.98);
                    self.ring_alpha = (self.ring_alpha + dt * 5.0).min(1.0);
                    self.hold_alpha = self.hold_alpha.max(self.ring_alpha);
                }
            }
            DropletPhase::CrossfadeMix => {
                self.fade_alpha = 1.0;
                self.hold_alpha = 1.0;
                self.slide_y_px = 0.0;
                self.mix_elapsed += dt;
                let cf_secs = (cf_ms as f32 / 1_000.0).max(0.5);
                let clock_t = (self.mix_elapsed / cf_secs).clamp(0.0, 1.0);
                let mix_t = match cf_phase {
                    super::audio::CrossfadeUiPhase::Mixing => clock_t.max(cf_audio_prog),
                    super::audio::CrossfadeUiPhase::Preparing => clock_t,
                    super::audio::CrossfadeUiPhase::Idle => clock_t,
                };
                let span = (1.0 - self.mix_start_progress).max(0.05);
                let target = (self.mix_start_progress + span * mix_t)
                    .max(self.ring_progress + base_vel * dt * 0.65)
                    .clamp(0.0, 1.0);
                let k = 1.0 - (-dt * 16.0).exp();
                self.ring_progress =
                    (self.ring_progress + (target - self.ring_progress) * k).clamp(0.0, 1.0);
                self.ring_alpha = (self.ring_alpha + dt * 6.0).min(1.0);

                let audio_done = cf_phase == super::audio::CrossfadeUiPhase::Idle
                    && self.mix_elapsed >= (cf_secs * 0.60).max(0.45);
                let hard_cap = self.mix_elapsed >= (cf_secs + 1.2).min(13.2);
                if self.ring_progress >= 0.996 || audio_done || hard_cap {
                    self.ring_progress = 1.0;
                    self.ring_alpha = 1.0;
                    // Lock out re-entry until audio crossfade returns to Idle so the
                    // newly revealed Up-Next track NEVER replays the outline ring.
                    self.await_cf_idle = cf_phase != super::audio::CrossfadeUiPhase::Idle;
                    self.last_crossfaded_uri = self.displayed.as_ref().map(|t| t.uri.clone());
                    self.phase = DropletPhase::FadingOut;
                }
            }
            DropletPhase::FadingOut => {
                self.ring_progress = 1.0;
                self.hold_alpha = 1.0;
                self.fade_alpha = (self.fade_alpha - dt * 2.5).max(0.0);
                self.slide_y_px = -7.0 * (1.0 - self.fade_alpha);
                if self.fade_alpha <= 0.01 {
                    self.fade_alpha = 0.0;
                    self.displayed = up_next;
                    self.ring_progress = 0.0;
                    self.ring_alpha = 0.0;
                    self.mix_start_progress = 0.0;
                    self.mix_elapsed = 0.0;
                    self.slide_y_px = 7.0;
                    self.phase = DropletPhase::FadingIn;
                }
            }
            DropletPhase::FadingIn => {
                // Newly revealed Up-Next track glides in cleanly WITHOUT any outline ring.
                self.ring_progress = 0.0;
                self.ring_alpha = 0.0;
                self.hold_alpha = 1.0;
                if self.displayed.as_ref().map(|t| t.uri.as_str())
                    != up_next.as_ref().map(|t| t.uri.as_str())
                    && up_next.is_some()
                {
                    self.displayed = up_next;
                }
                self.fade_alpha = (self.fade_alpha + dt * 2.5).min(1.0);
                self.slide_y_px = 7.0 * (1.0 - self.fade_alpha);
                if self.fade_alpha >= 0.99 {
                    self.fade_alpha = 1.0;
                    self.slide_y_px = 0.0;
                    self.hold_timer = 2.2;
                    self.phase = DropletPhase::PostFadeHold;
                }
            }
            DropletPhase::PostFadeHold => {
                // Keep the newly revealed Up-Next track calmly visible (no outline), then
                // smoothly decay `hold_alpha` so idle mode fades out softly instead of popping.
                self.ring_progress = 0.0;
                self.ring_alpha = 0.0;
                self.fade_alpha = 1.0;
                self.slide_y_px = 0.0;
                if self.displayed.as_ref().map(|t| t.uri.as_str())
                    != up_next.as_ref().map(|t| t.uri.as_str())
                {
                    self.displayed = up_next;
                }
                if self.hold_timer > 0.0 {
                    self.hold_timer = (self.hold_timer - dt).max(0.0);
                    self.hold_alpha = 1.0;
                } else {
                    self.hold_alpha = (self.hold_alpha - dt * 1.6).max(0.0);
                    if self.hold_alpha <= 0.01 {
                        self.hold_alpha = 0.0;
                        self.last_crossfaded_uri = None;
                        self.phase = DropletPhase::Idle;
                    }
                }
            }
        }
    }
}

/// Paints a smooth clockwise progressive outline hugging the exact pill border.
/// Uses 20 segments per semicircle for silky Mali-400 curves and zero miter seams.
pub(super) fn paint_pill_progress_outline(
    painter: &egui::Painter,
    rect: Rect,
    progress: f32,
    alpha_mul: f32,
    pulse: f32,
    completing: bool,
) {
    let frac = progress.clamp(0.0, 1.0);
    if frac <= 0.002 || alpha_mul <= 0.01 {
        return;
    }

    let inset_rect = rect.shrink(0.5);
    let r = (inset_rect.height() * 0.5).max(1.0);
    let straight = (inset_rect.width() - inset_rect.height()).max(0.0);
    let half_straight = straight * 0.5;
    let arc_len = std::f32::consts::PI * r;
    let perim = 2.0 * straight + 2.0 * arc_len;
    let sweep_len = (perim * frac).clamp(0.0, perim);

    let cx = inset_rect.center().x;
    let cy = inset_rect.center().y;
    let left_cx = inset_rect.left() + r;
    let right_cx = inset_rect.right() - r;
    let top_y = inset_rect.top();
    let bot_y = inset_rect.bottom();

    const ARC_SEGS: usize = 20;
    let mut pts = Vec::with_capacity(ARC_SEGS * 2 + 6);
    let mut rem = sweep_len;
    pts.push(Pos2::new(cx, top_y));

    // 1. Top-right straight
    if rem > 0.0 && half_straight > 0.0 {
        let take = rem.min(half_straight);
        pts.push(Pos2::new(cx + take, top_y));
        rem -= take;
    }
    // 2. Right semicircle
    if rem > 0.0 && arc_len > 0.0 {
        let take = rem.min(arc_len);
        let steps = ((take / arc_len) * ARC_SEGS as f32).ceil().max(1.0) as usize;
        for k in 1..=steps {
            let s = take * (k as f32 / steps as f32);
            let a = -std::f32::consts::FRAC_PI_2 + s / r;
            pts.push(Pos2::new(right_cx + r * a.cos(), cy + r * a.sin()));
        }
        rem -= take;
    }
    // 3. Bottom straight
    if rem > 0.0 && straight > 0.0 {
        let take = rem.min(straight);
        pts.push(Pos2::new(right_cx - take, bot_y));
        rem -= take;
    }
    // 4. Left semicircle
    if rem > 0.0 && arc_len > 0.0 {
        let take = rem.min(arc_len);
        let steps = ((take / arc_len) * ARC_SEGS as f32).ceil().max(1.0) as usize;
        for k in 1..=steps {
            let s = take * (k as f32 / steps as f32);
            let a = std::f32::consts::FRAC_PI_2 + s / r;
            pts.push(Pos2::new(left_cx + r * a.cos(), cy + r * a.sin()));
        }
        rem -= take;
    }
    // 5. Top-left straight closing back to top-center
    if rem > 0.0 && half_straight > 0.0 {
        let take = rem.min(half_straight);
        pts.push(Pos2::new(left_cx + take, top_y));
    }

    if let Some(&head) = pts.last() {
        let peak = if completing { 1.18 } else { 1.0 };
        let glow_a = (88.0 * pulse * peak * alpha_mul).clamp(0.0, 220.0) as u8;
        let core_a = (248.0 * alpha_mul).clamp(0.0, 255.0) as u8;

        let glow_stroke = Stroke::new(
            4.6,
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, glow_a),
        );
        let core_stroke = Stroke::new(
            2.3,
            Color32::from_rgba_unmultiplied(0x1E, 0xD7, 0x60, core_a),
        );

        if frac >= 0.998 {
            // Closed ring: use closed PathShape so there is zero seam at top-center.
            painter.add(egui::epaint::PathShape::closed_line(
                pts.clone(),
                glow_stroke,
            ));
            painter.add(egui::epaint::PathShape::closed_line(pts, core_stroke));
        } else {
            painter.add(egui::epaint::PathShape::line(pts.clone(), glow_stroke));
            painter.add(egui::epaint::PathShape::line(pts, core_stroke));
            // Luminous comet head fades smoothly as the ring closes at 100%.
            let tip_fade = ((1.0 - frac) * 14.0).clamp(0.0, 1.0) * alpha_mul;
            if tip_fade > 0.03 {
                painter.circle_filled(
                    head,
                    4.4,
                    Color32::from_rgba_unmultiplied(
                        0x1E,
                        0xD7,
                        0x60,
                        (165.0 * pulse * tip_fade) as u8,
                    ),
                );
                painter.circle_filled(
                    head,
                    2.1,
                    Color32::from_rgba_unmultiplied(255, 255, 255, (245.0 * tip_fade) as u8),
                );
            }
        }
    }
}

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
    let ring_prog = state.droplet.ring_progress;
    let ring_alpha = state.droplet.ring_alpha;
    let hold_alpha = state.droplet.hold_alpha.clamp(0.0, 1.0);
    let completing = state.droplet.phase == DropletPhase::FadingOut;
    let fade_alpha = state.droplet.fade_alpha;
    let slide_y = state.droplet.slide_y_px;

    // Smoothly blend chrome visibility with crossfade/post-fade hold visibility so the
    // droplet never snaps off abruptly in idle mode when FadingIn finishes.
    let base_alpha = chrome_alpha
        .max(hold_alpha)
        .max(if ring_visible { ring_alpha } else { 0.0 });
    let alpha = (base_alpha * fade_alpha).clamp(0.0, 1.0);
    if alpha <= 0.02 {
        return;
    }

    let droplet_w = 264.0;
    let droplet_h = 56.0;
    let droplet_rect = Rect::from_min_size(
        Pos2::new(
            sheet_rect.right() - 72.0 - droplet_w,
            sheet_rect.top() + 24.0 + slide_y,
        ),
        Vec2::new(droplet_w, droplet_h),
    );

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(droplet_rect.expand(14.0)));
    child.multiply_opacity(alpha);

    let time = child.ctx().input(|i| i.time) as f32;
    if state.droplet.is_animating() {
        child.ctx().request_repaint();
        // Pre-fetch next track's HQ cover before track switch so glTexImage2D never stalls fade.
        if let Some(url) = next_track.image_url.as_deref() {
            let _ = state.resolve_cover_hq(Some(url), fallback_cover);
        }
    }

    // Harmonized tinted glass droplet blending softly with the active cover gradient.
    let base_rgb = cover_colors[0];
    let glass_bg = Color32::from_rgba_unmultiplied(
        (u16::from(base_rgb[0]) / 3 + 16).min(255) as u8,
        (u16::from(base_rgb[1]) / 3 + 18).min(255) as u8,
        (u16::from(base_rgb[2]) / 3 + 22).min(255) as u8,
        164,
    );
    child.painter().rect_filled(
        droplet_rect.translate(Vec2::new(0.0, 4.0)),
        CornerRadius::same(28),
        Color32::from_black_alpha(52),
    );
    child
        .painter()
        .rect_filled(droplet_rect, CornerRadius::same(28), glass_bg);
    child.painter().rect_stroke(
        droplet_rect,
        CornerRadius::same(28),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
        egui::StrokeKind::Inside,
    );

    if ring_visible {
        let pulse = 0.80 + 0.20 * (time * 4.2).sin();
        paint_pill_progress_outline(
            child.painter(),
            droplet_rect,
            ring_prog,
            ring_alpha,
            pulse,
            completing,
        );
    }

    // Cover thumbnail (38x38 rounded) + "Далее" label + Track title.
    let thumb_rect = Rect::from_center_size(
        Pos2::new(droplet_rect.left() + 28.0, droplet_rect.center().y),
        Vec2::splat(38.0),
    );
    let tex_id = state.resolve_cover(next_track.image_url.as_deref(), fallback_cover);
    paint_tv_cover(&mut child, thumb_rect, tex_id, 19.0);
    let text_x = thumb_rect.right() + 12.0;
    child.painter().text(
        Pos2::new(text_x, droplet_rect.center().y - 10.0),
        Align2::LEFT_CENTER,
        "Далее",
        theme::semibold(12.5),
        Color32::from_rgba_unmultiplied(255, 255, 255, 215),
    );
    child.painter().text(
        Pos2::new(text_x, droplet_rect.center().y + 8.5),
        Align2::LEFT_CENTER,
        truncate_chars(clean_track_title(&next_track.title), 19),
        theme::semibold(15.0),
        Color32::WHITE,
    );
}
