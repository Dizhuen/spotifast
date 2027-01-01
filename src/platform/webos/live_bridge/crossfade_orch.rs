#![allow(dead_code)]
//! Deterministic finite-state machine for crossfade capture & handoff orchestration.
//!
//! Replaces 4 loose `Option` locals in the live worker loop with a self-contained
//! state machine that enforces:
//! - 5-second handoff timeout -> abort handoff (never deadlocks audio write-gate),
//! - automatic skip for non-music URIs (`spotify:episode:`, `spotify:ad:`),
//! - Repeat-One loop restart support,
//! - explicit manual reset on seek/skip/pause/clear.

use std::time::{Duration, Instant};

use crate::platform::webos::player_engine::RepeatMode;

pub(super) const HANDOFF_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const MIN_TRACK_SEEN_AGE: Duration = Duration::from_millis(1_500);

#[derive(Clone, Debug, Default)]
pub(super) struct CrossfadeOrchestrator {
    pub(super) capture_state: Option<(String, Instant)>,
    pub(super) handoff_pending: Option<(String, Instant)>,
    pub(super) completed_uri: Option<String>,
    pub(super) track_seen_at: Option<(String, Instant)>,
}

/// Pure decision produced by [`CrossfadeOrchestrator::evaluate_tick`] for unit testing
/// and deterministic worker orchestration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CrossfadeDecision {
    None,
    AbortHandoffTimeout,
    StartCapture { uri: String },
    TriggerNextTrack { repeat_one: bool },
}

/// Pure input snapshot for [`CrossfadeOrchestrator::evaluate_tick`].
#[derive(Clone, Debug)]
pub(super) struct CrossfadeTickInput<'a> {
    pub(super) now: Instant,
    pub(super) is_playing: bool,
    pub(super) current_uri: Option<&'a str>,
    pub(super) position_ms: u32,
    pub(super) duration_ms: u32,
    pub(super) crossfade_ms: u32,
    pub(super) effective_cushion_ms: u32,
    pub(super) tail_ready: bool,
    pub(super) has_next_track: bool,
    pub(super) repeat_mode: RepeatMode,
}

impl CrossfadeOrchestrator {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn is_active(&self) -> bool {
        self.capture_state.is_some() || self.handoff_pending.is_some()
    }

    pub(super) fn in_handoff(&self) -> bool {
        self.handoff_pending.is_some()
    }

    pub(super) fn reset(&mut self) {
        self.capture_state = None;
        self.handoff_pending = None;
        self.completed_uri = None;
        self.track_seen_at = None;
    }

    pub(super) fn clear_active_only(&mut self) {
        self.capture_state = None;
        self.handoff_pending = None;
    }

    pub(super) fn is_music_track_uri(uri: &str) -> bool {
        !uri.is_empty() && !uri.starts_with("spotify:episode:") && !uri.starts_with("spotify:ad:")
    }

    /// Evaluates one deterministic FSM tick against `input`.
    pub(super) fn evaluate_tick(&mut self, input: &CrossfadeTickInput<'_>) -> CrossfadeDecision {
        // 1. Track-seen timestamp bookkeeping
        if let Some(uri) = input.current_uri.filter(|u| !u.is_empty()) {
            if self.track_seen_at.as_ref().map(|(u, _)| u.as_str()) != Some(uri) {
                self.track_seen_at = Some((uri.to_string(), input.now));
            }
        } else {
            self.track_seen_at = None;
        }

        // 2. Drop stale capture if track changed
        if let Some((ref cap_uri, _)) = self.capture_state
            && input.current_uri != Some(cap_uri.as_str())
        {
            self.capture_state = None;
        }

        // 3. Check active handoff timeout / completion
        if let Some((ref old_uri, issued_at)) = self.handoff_pending {
            let track_switched = input.current_uri.is_some_and(|u| u != old_uri.as_str());
            let timed_out = input.now.saturating_duration_since(issued_at) >= HANDOFF_TIMEOUT;
            if track_switched {
                self.handoff_pending = None;
                return CrossfadeDecision::None;
            }
            if timed_out {
                self.handoff_pending = None;
                self.completed_uri = None;
                return CrossfadeDecision::AbortHandoffTimeout;
            }
            return CrossfadeDecision::None;
        }

        // 4. Require active music playback and enabled crossfade
        let Some(uri) = input.current_uri.filter(|u| Self::is_music_track_uri(u)) else {
            self.clear_active_only();
            return CrossfadeDecision::None;
        };
        if !input.is_playing || input.crossfade_ms == 0 || input.duration_ms == 0 {
            self.clear_active_only();
            return CrossfadeDecision::None;
        }
        let can_advance = input.has_next_track || input.repeat_mode == RepeatMode::Track;
        if !can_advance {
            self.clear_active_only();
            return CrossfadeDecision::None;
        }

        // 5. If capturing and tail is ready -> trigger handoff
        if let Some((ref cap_uri, _)) = self.capture_state
            && cap_uri == uri
            && input.tail_ready
        {
            self.capture_state = None;
            self.completed_uri = Some(uri.to_string());
            self.handoff_pending = Some((uri.to_string(), input.now));
            return CrossfadeDecision::TriggerNextTrack {
                repeat_one: input.repeat_mode == RepeatMode::Track,
            };
        }

        // 6. Arm capture when remaining time enters crossfade + cushion window
        let trigger_window_ms = input
            .crossfade_ms
            .saturating_add(input.effective_cushion_ms);
        let remaining_ms = input.duration_ms.saturating_sub(input.position_ms);
        let seen_long_enough = self.track_seen_at.as_ref().is_some_and(|(u, t)| {
            u == uri && input.now.saturating_duration_since(*t) >= MIN_TRACK_SEEN_AGE
        });
        if self.capture_state.is_none()
            && self.completed_uri.as_deref() != Some(uri)
            && seen_long_enough
            && remaining_ms <= trigger_window_ms
            && remaining_ms > 500
        {
            self.capture_state = Some((uri.to_string(), input.now));
            return CrossfadeDecision::StartCapture {
                uri: uri.to_string(),
            };
        }

        CrossfadeDecision::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_timeout_after_5s_aborts_cleanly() {
        let mut fsm = CrossfadeOrchestrator::new();
        let t0 = Instant::now();
        // Prime track_seen_at
        let mut inp = CrossfadeTickInput {
            now: t0,
            is_playing: true,
            current_uri: Some("spotify:track:A"),
            position_ms: 170_000,
            duration_ms: 180_000,
            crossfade_ms: 3_000,
            effective_cushion_ms: 1_500,
            tail_ready: false,
            has_next_track: true,
            repeat_mode: RepeatMode::Off,
        };
        assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::None);

        // After 2s, remaining = 4s <= 4.5s -> StartCapture
        inp.now = t0 + Duration::from_secs(2);
        inp.position_ms = 176_000;
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::StartCapture {
                uri: "spotify:track:A".to_string()
            }
        );

        // Tail becomes ready -> TriggerNextTrack
        inp.now = t0 + Duration::from_secs(3);
        inp.tail_ready = true;
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::TriggerNextTrack { repeat_one: false }
        );
        assert!(fsm.in_handoff());

        // Track never switches for 5s -> AbortHandoffTimeout
        inp.now = t0 + Duration::from_secs(8);
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::AbortHandoffTimeout
        );
        assert!(!fsm.in_handoff());
    }

    #[test]
    fn episodes_and_ads_are_skipped_by_crossfade_fsm() {
        let mut fsm = CrossfadeOrchestrator::new();
        let t0 = Instant::now();
        for uri in ["spotify:episode:12345", "spotify:ad:99999"] {
            let inp = CrossfadeTickInput {
                now: t0 + Duration::from_secs(5),
                is_playing: true,
                current_uri: Some(uri),
                position_ms: 176_000,
                duration_ms: 180_000,
                crossfade_ms: 3_000,
                effective_cushion_ms: 1_500,
                tail_ready: false,
                has_next_track: true,
                repeat_mode: RepeatMode::Off,
            };
            assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::None);
            assert!(!fsm.is_active());
        }
    }

    #[test]
    fn repeat_one_loops_even_without_next_track() {
        let mut fsm = CrossfadeOrchestrator::new();
        let t0 = Instant::now();
        let mut inp = CrossfadeTickInput {
            now: t0,
            is_playing: true,
            current_uri: Some("spotify:track:LOOP"),
            position_ms: 170_000,
            duration_ms: 180_000,
            crossfade_ms: 3_000,
            effective_cushion_ms: 1_500,
            tail_ready: false,
            has_next_track: false,
            repeat_mode: RepeatMode::Track,
        };
        assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::None);
        inp.now = t0 + Duration::from_secs(2);
        inp.position_ms = 176_000;
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::StartCapture {
                uri: "spotify:track:LOOP".to_string()
            }
        );
        inp.now = t0 + Duration::from_secs(3);
        inp.tail_ready = true;
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::TriggerNextTrack { repeat_one: true }
        );
    }

    #[test]
    fn manual_reset_clears_all_fsm_state() {
        let mut fsm = CrossfadeOrchestrator::new();
        let t0 = Instant::now();
        fsm.capture_state = Some(("spotify:track:X".to_string(), t0));
        fsm.handoff_pending = Some(("spotify:track:X".to_string(), t0));
        fsm.completed_uri = Some("spotify:track:X".to_string());
        fsm.track_seen_at = Some(("spotify:track:X".to_string(), t0));
        assert!(fsm.is_active());
        fsm.reset();
        assert!(!fsm.is_active());
        assert!(fsm.completed_uri.is_none());
        assert!(fsm.track_seen_at.is_none());
    }
}
