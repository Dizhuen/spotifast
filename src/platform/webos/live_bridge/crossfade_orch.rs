//! Deterministic finite-state machine for crossfade capture & handoff orchestration.
//!
//! Replaces loose `Option` locals in the live worker loop with a self-contained
//! state machine that enforces:
//! - 5-second handoff timeout -> abort handoff (never deadlocks audio write-gate),
//! - automatic skip for non-music URIs (`spotify:episode:`, `spotify:ad:`),
//! - Repeat-One loop restart support,
//! - explicit manual reset on seek/skip/pause/clear.

use std::time::{Duration, Instant};

use crate::platform::webos::player_engine::RepeatMode;

pub(super) const HANDOFF_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const MIN_TRACK_SEEN_AGE: Duration = Duration::from_millis(4_000);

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
    BeginCapture {
        uri: String,
    },
    DispatchNext {
        tail_ready: bool,
        timed_out: bool,
        elapsed_ms: u128,
    },
    DispatchRepeatRestart {
        tail_ready: bool,
        timed_out: bool,
        elapsed_ms: u128,
    },
    AbortHandoff {
        old_uri: String,
        elapsed_ms: u128,
    },
    Cancel,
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
    pub(super) is_crossfade_active: bool,
    pub(super) tail_ready: bool,
    pub(super) has_captured_tail: bool,
    pub(super) ring_buffered_ms: u32,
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

    pub(super) fn clear_active_only(&mut self) {
        self.capture_state = None;
        self.handoff_pending = None;
    }

    pub(super) fn is_music_track_uri(uri: &str) -> bool {
        !uri.is_empty() && !uri.starts_with("spotify:episode:") && !uri.starts_with("spotify:ad:")
    }

    /// Evaluates one deterministic FSM tick against `input`.
    pub(super) fn evaluate_tick(&mut self, input: &CrossfadeTickInput<'_>) -> CrossfadeDecision {
        // 1. Track-seen timestamp bookkeeping so a newly started track cannot trigger
        //    an outgoing crossfade in its opening seconds.
        if let Some(uri) = input.current_uri.filter(|u| !u.is_empty()) {
            if self.track_seen_at.as_ref().map(|(u, _)| u.as_str()) != Some(uri) {
                self.track_seen_at = Some((uri.to_string(), input.now));
            }
        } else {
            self.track_seen_at = None;
        }

        // 2. Clear leaked capture state if Track A transitioned naturally to Track B.
        if let Some((ref cap_uri, _)) = self.capture_state
            && input.current_uri != Some(cap_uri.as_str())
        {
            self.capture_state = None;
        }

        // 3. Check active handoff completion / Repeat-One restart / 5-second timeout.
        if let Some((ref old_uri, issued_at)) = self.handoff_pending {
            let switched = input.current_uri != Some(old_uri.as_str());
            let repeated_restart =
                input.repeat_mode == RepeatMode::Track && input.position_ms < 2_500;
            let elapsed = input.now.saturating_duration_since(issued_at);
            let timed_out = elapsed >= HANDOFF_TIMEOUT;
            if switched || repeated_restart || timed_out {
                let old_uri_owned = old_uri.clone();
                self.handoff_pending = None;
                if repeated_restart {
                    self.completed_uri = None;
                    return CrossfadeDecision::None;
                }
                if !switched && timed_out {
                    self.completed_uri = None;
                    return CrossfadeDecision::AbortHandoff {
                        old_uri: old_uri_owned,
                        elapsed_ms: elapsed.as_millis(),
                    };
                }
            }
            return CrossfadeDecision::None;
        }

        // 4. Require active music playback, enabled crossfade, and sufficient track length.
        if !input.is_playing || input.crossfade_ms == 0 {
            self.clear_active_only();
            return CrossfadeDecision::None;
        }
        let min_duration = input
            .crossfade_ms
            .saturating_add(input.effective_cushion_ms)
            .saturating_add(1_000);
        if input.duration_ms <= min_duration {
            return CrossfadeDecision::None;
        }
        let Some(uri) = input.current_uri else {
            return CrossfadeDecision::None;
        };
        if !Self::is_music_track_uri(uri) {
            self.capture_state = None;
            return CrossfadeDecision::None;
        }

        // 5. If capturing current track, check tail_ready / scaled timeout / low ring cushion.
        if let Some((ref cap_uri, started_at)) = self.capture_state
            && cap_uri == uri
        {
            let timeout_ms = 2_500u64 + (u64::from(input.crossfade_ms) / 3);
            let elapsed = input.now.saturating_duration_since(started_at);
            let timed_out = elapsed >= Duration::from_millis(timeout_ms);
            let ring_low = input.ring_buffered_ms <= 450 && input.has_captured_tail;
            if input.tail_ready || timed_out || ring_low {
                self.capture_state = None;
                self.completed_uri = Some(uri.to_string());
                if input.tail_ready || input.has_captured_tail {
                    self.handoff_pending = Some((uri.to_string(), input.now));
                    let elapsed_ms = elapsed.as_millis();
                    return if input.repeat_mode == RepeatMode::Track {
                        CrossfadeDecision::DispatchRepeatRestart {
                            tail_ready: input.tail_ready,
                            timed_out,
                            elapsed_ms,
                        }
                    } else {
                        CrossfadeDecision::DispatchNext {
                            tail_ready: input.tail_ready,
                            timed_out,
                            elapsed_ms,
                        }
                    };
                }
                return CrossfadeDecision::Cancel;
            }
            return CrossfadeDecision::None;
        }

        // 6. Arm capture when remaining time enters crossfade + cushion + 600ms window.
        let trigger_window_ms = input
            .crossfade_ms
            .saturating_add(input.effective_cushion_ms)
            .saturating_add(600);
        let remaining_ms = input.duration_ms.saturating_sub(input.position_ms);
        let seen_long_enough = self.track_seen_at.as_ref().is_some_and(|(u, t)| {
            u == uri && input.now.saturating_duration_since(*t) >= MIN_TRACK_SEEN_AGE
        });
        let can_advance = input.has_next_track || input.repeat_mode != RepeatMode::Off;
        if !input.is_crossfade_active
            && input.position_ms >= 3_000
            && seen_long_enough
            && remaining_ms <= trigger_window_ms
            && remaining_ms > 500
            && self.completed_uri.as_deref() != Some(uri)
            && can_advance
        {
            self.capture_state = Some((uri.to_string(), input.now));
            return CrossfadeDecision::BeginCapture {
                uri: uri.to_string(),
            };
        }

        CrossfadeDecision::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input<'a>(now: Instant, uri: Option<&'a str>) -> CrossfadeTickInput<'a> {
        CrossfadeTickInput {
            now,
            is_playing: true,
            current_uri: uri,
            position_ms: 170_000,
            duration_ms: 180_000,
            crossfade_ms: 3_000,
            effective_cushion_ms: 1_500,
            is_crossfade_active: false,
            tail_ready: false,
            has_captured_tail: false,
            ring_buffered_ms: 1_200,
            has_next_track: true,
            repeat_mode: RepeatMode::Off,
        }
    }

    #[test]
    fn handoff_timeout_after_5s_aborts_cleanly() {
        let mut fsm = CrossfadeOrchestrator::new();
        let t0 = Instant::now();
        let mut inp = base_input(t0, Some("spotify:track:A"));
        assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::None);

        // After 5s, remaining = 4s <= 5.1s -> BeginCapture
        inp.now = t0 + Duration::from_secs(5);
        inp.position_ms = 176_000;
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::BeginCapture {
                uri: "spotify:track:A".to_string()
            }
        );

        // Tail becomes ready -> DispatchNext
        inp.now = t0 + Duration::from_secs(6);
        inp.tail_ready = true;
        inp.has_captured_tail = true;
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::DispatchNext {
                tail_ready: true,
                timed_out: false,
                elapsed_ms: 1_000,
            }
        );
        assert!(fsm.is_active());

        // Track never switches for 5s -> AbortHandoff
        inp.now = t0 + Duration::from_secs(11);
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::AbortHandoff {
                old_uri: "spotify:track:A".to_string(),
                elapsed_ms: 5_000,
            }
        );
        assert!(!fsm.is_active());
    }

    #[test]
    fn episodes_and_ads_are_skipped_by_crossfade_fsm() {
        let mut fsm = CrossfadeOrchestrator::new();
        let t0 = Instant::now();
        for uri in ["spotify:episode:12345", "spotify:ad:99999"] {
            let mut inp = base_input(t0, Some(uri));
            assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::None);
            inp.now = t0 + Duration::from_secs(5);
            inp.position_ms = 176_000;
            assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::None);
            assert!(!fsm.is_active());
        }
    }

    #[test]
    fn repeat_one_loops_even_without_next_track() {
        let mut fsm = CrossfadeOrchestrator::new();
        let t0 = Instant::now();
        let mut inp = base_input(t0, Some("spotify:track:LOOP"));
        inp.has_next_track = false;
        inp.repeat_mode = RepeatMode::Track;
        assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::None);

        inp.now = t0 + Duration::from_secs(5);
        inp.position_ms = 176_000;
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::BeginCapture {
                uri: "spotify:track:LOOP".to_string()
            }
        );

        inp.now = t0 + Duration::from_secs(6);
        inp.tail_ready = true;
        inp.has_captured_tail = true;
        assert_eq!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::DispatchRepeatRestart {
                tail_ready: true,
                timed_out: false,
                elapsed_ms: 1_000,
            }
        );

        // Repeat-One restarts position < 2500ms -> clears handoff & completed_uri
        inp.now = t0 + Duration::from_secs(7);
        inp.position_ms = 500;
        assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::None);
        assert!(!fsm.is_active());
        assert!(fsm.completed_uri.is_none());
    }

    #[test]
    fn capture_timeout_without_tail_cancels_cleanly() {
        let mut fsm = CrossfadeOrchestrator::new();
        let t0 = Instant::now();
        let mut inp = base_input(t0, Some("spotify:track:STALL"));
        assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::None);

        inp.now = t0 + Duration::from_secs(5);
        inp.position_ms = 176_000;
        assert!(matches!(
            fsm.evaluate_tick(&inp),
            CrossfadeDecision::BeginCapture { .. }
        ));

        // Capture times out after 3500ms (2500 + 3000/3) with no tail -> Cancel
        inp.now = t0 + Duration::from_secs(9);
        assert_eq!(fsm.evaluate_tick(&inp), CrossfadeDecision::Cancel);
        assert!(!fsm.is_active());
    }
}
