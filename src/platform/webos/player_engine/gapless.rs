use super::*;

/// Distinguishes seamless gapless track boundaries from manual interruptions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionKind {
    /// Natural end-of-track promotion of a preloaded track; keeps DSP & sink continuous.
    GaplessNatural,
    /// Manual skip, previous, seek, or explicit load; flushes sink and triggers fade.
    ManualInterrupt,
}

/// Action produced by [`GaplessQueueController`] on queue or player boundary events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GaplessAction {
    /// Issue `Player::preload` for the upcoming track URI.
    Preload(String),
    /// Promote the next track seamlessly without resetting the sink.
    /// `was_preloaded` is `true` when `Player::preload` already buffered it;
    /// when `false`, a standalone `Player` should fall back to `Player::load`.
    AdvanceGapless { uri: String, was_preloaded: bool },
    /// Load a track fresh (with explicit start offset and transition semantics).
    LoadFresh {
        uri: String,
        start_ms: u32,
        transition: TransitionKind,
    },
    /// Queue has no further playable tracks under the active repeat mode.
    QueueExhausted,
}

/// Explicit gapless queue and preload state machine.
///
/// Tracks queue order, unavailable-track skipping, repeat/shuffle semantics,
/// and distinguishes natural gapless boundaries (`sink_resets` unchanged) from
/// manual skip/seek transitions (`sink_resets` incremented).
#[derive(Clone, Debug, Default)]
pub struct GaplessQueueController {
    queue: Vec<String>,
    current_index: Option<usize>,
    unavailable: HashSet<String>,
    preloaded_uri: Option<String>,
    /// Tracks the URI just promoted by `on_end_of_track()` so a subsequent
    /// `TrackChanged` for the same URI is accurately classified as
    /// [`TransitionKind::GaplessNatural`] without double-counting.
    last_gapless_promoted_uri: Option<String>,
    shuffle: bool,
    shuffle_order: Vec<usize>,
    repeat_mode: RepeatMode,
    gapless_enabled: bool,
    gapless_transitions: u64,
    sink_resets: u64,
}

impl GaplessQueueController {
    pub fn new(gapless_enabled: bool) -> Self {
        Self {
            gapless_enabled,
            ..Self::default()
        }
    }

    pub fn set_queue(&mut self, uris: Vec<String>, start_index: usize) {
        self.queue = uris;
        self.current_index = if self.queue.is_empty() {
            None
        } else {
            Some(start_index.min(self.queue.len() - 1))
        };
        self.unavailable.clear();
        self.preloaded_uri = None;
        self.last_gapless_promoted_uri = None;
        self.rebuild_shuffle_order();
    }

    pub fn enqueue(&mut self, uri: String) {
        self.queue.push(uri);
        if self.current_index.is_none() {
            self.current_index = Some(0);
        }
        self.rebuild_shuffle_order();
    }

    pub fn queue(&self) -> &[String] {
        &self.queue
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn current_uri(&self) -> Option<&str> {
        self.current_index
            .and_then(|idx| self.queue.get(idx))
            .map(String::as_str)
    }

    pub fn preloaded_uri(&self) -> Option<&str> {
        self.preloaded_uri.as_deref()
    }

    pub fn gapless_transitions(&self) -> u64 {
        self.gapless_transitions
    }

    pub fn sink_resets(&self) -> u64 {
        self.sink_resets
    }

    pub fn set_gapless(&mut self, enabled: bool) {
        self.gapless_enabled = enabled;
        if !enabled {
            self.preloaded_uri = None;
            self.last_gapless_promoted_uri = None;
        }
    }

    pub fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat_mode = mode;
    }

    pub fn set_shuffle(&mut self, enabled: bool) {
        if self.shuffle != enabled {
            self.shuffle = enabled;
            self.rebuild_shuffle_order();
        }
    }

    pub fn mark_unavailable(&mut self, uri: &str) {
        self.unavailable.insert(uri.to_string());
        if self.preloaded_uri.as_deref() == Some(uri) {
            self.preloaded_uri = None;
        }
        if self.last_gapless_promoted_uri.as_deref() == Some(uri) {
            self.last_gapless_promoted_uri = None;
        }
    }

    pub fn set_preloaded_uri(&mut self, uri: Option<String>) {
        self.preloaded_uri = uri;
    }

    fn fresh_shuffle_seed() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0xD1B5_4A32_D192_ED03);
        let seq = COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
        nanos ^ seq.rotate_left(17)
    }

    pub fn rebuild_shuffle_order_with_seed(&mut self, seed: u64) {
        let len = self.queue.len();
        self.shuffle_order.clear();
        if len == 0 {
            return;
        }
        if !self.shuffle {
            self.shuffle_order.extend(0..len);
            return;
        }
        let current = self.current_index.unwrap_or(0).min(len - 1);
        self.shuffle_order.reserve(len);
        self.shuffle_order.push(current);
        for idx in 0..len {
            if idx != current {
                self.shuffle_order.push(idx);
            }
        }
        // True Fisher-Yates shuffle on tail [1..len] using splitmix64 PRNG so every
        // permutation is uniform, current stays anchored at slot 0, and every track
        // is visited exactly once.
        let mut state = seed;
        let tail_len = self.shuffle_order.len();
        for i in (2..tail_len).rev() {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            // Choose j uniformly in 1..=i
            let j = 1 + (z as usize % i);
            self.shuffle_order.swap(i, j);
        }
    }

    fn rebuild_shuffle_order(&mut self) {
        let seed = Self::fresh_shuffle_seed();
        self.rebuild_shuffle_order_with_seed(seed);
    }

    pub(super) fn order(&self) -> Vec<usize> {
        if self.shuffle && self.shuffle_order.len() == self.queue.len() {
            self.shuffle_order.clone()
        } else {
            (0..self.queue.len()).collect()
        }
    }

    fn resolve_next_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        let current = self.current_index?;

        if self.repeat_mode == RepeatMode::Track {
            let uri = &self.queue[current];
            if !self.unavailable.contains(uri) {
                return Some(current);
            }
        }

        let order = self.order();
        let pos = order.iter().position(|&idx| idx == current)?;
        let len = order.len();

        // Forward scan after current position.
        for offset in 1..len {
            let next_pos = pos + offset;
            if next_pos < len {
                let candidate = order[next_pos];
                if !self.unavailable.contains(&self.queue[candidate]) {
                    return Some(candidate);
                }
            } else if self.repeat_mode == RepeatMode::Context {
                let candidate = order[next_pos % len];
                if !self.unavailable.contains(&self.queue[candidate]) {
                    return Some(candidate);
                }
            } else {
                break;
            }
        }

        // Context repeat with a single playable track wraps back to current.
        if self.repeat_mode == RepeatMode::Context
            && !self.unavailable.contains(&self.queue[current])
        {
            return Some(current);
        }

        None
    }

    fn resolve_previous_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        let current = self.current_index?;
        let order = self.order();
        let pos = order.iter().position(|&idx| idx == current)?;
        let len = order.len();

        for offset in 1..=len {
            if pos >= offset {
                let candidate = order[pos - offset];
                if !self.unavailable.contains(&self.queue[candidate]) {
                    return Some(candidate);
                }
            } else if self.repeat_mode == RepeatMode::Context {
                let candidate = order[(pos + len - offset) % len];
                if !self.unavailable.contains(&self.queue[candidate]) {
                    return Some(candidate);
                }
            } else {
                // At the start of the queue without Context repeat: stay on
                // `current` only if it is actually playable.
                return (!self.unavailable.contains(&self.queue[current])).then_some(current);
            }
        }
        None
    }

    /// Resolves the next playable track URI respecting repeat, shuffle, and
    /// unavailable-track skipping.
    pub fn resolve_next_uri(&self) -> Option<String> {
        self.resolve_next_index()
            .and_then(|idx| self.queue.get(idx).cloned())
    }

    /// Handles `PlayerEvent::TimeToPreloadNextTrack`.
    pub fn on_time_to_preload(&mut self) -> Option<GaplessAction> {
        if !self.gapless_enabled {
            return None;
        }
        let next_uri = self.resolve_next_uri()?;
        self.preloaded_uri = Some(next_uri.clone());
        Some(GaplessAction::Preload(next_uri))
    }

    /// Handles `PlayerEvent::EndOfTrack`, promoting a preloaded track seamlessly
    /// without resetting the audio sink or DSP pipeline.
    pub fn on_end_of_track(&mut self) -> GaplessAction {
        if self.gapless_enabled
            && let Some(preloaded) = self.preloaded_uri.take()
            && !self.unavailable.contains(&preloaded)
        {
            if let Some(idx) = self.queue.iter().position(|u| u == &preloaded) {
                self.current_index = Some(idx);
            }
            self.last_gapless_promoted_uri = Some(preloaded.clone());
            self.gapless_transitions = self.gapless_transitions.saturating_add(1);
            return GaplessAction::AdvanceGapless {
                uri: preloaded,
                was_preloaded: true,
            };
        }

        if let Some(next_idx) = self.resolve_next_index() {
            self.current_index = Some(next_idx);
            let uri = self.queue[next_idx].clone();
            if self.gapless_enabled {
                self.last_gapless_promoted_uri = Some(uri.clone());
                self.gapless_transitions = self.gapless_transitions.saturating_add(1);
                GaplessAction::AdvanceGapless {
                    uri,
                    was_preloaded: false,
                }
            } else {
                self.last_gapless_promoted_uri = None;
                self.sink_resets = self.sink_resets.saturating_add(1);
                GaplessAction::LoadFresh {
                    uri,
                    start_ms: 0,
                    transition: TransitionKind::ManualInterrupt,
                }
            }
        } else {
            self.preloaded_uri = None;
            self.last_gapless_promoted_uri = None;
            GaplessAction::QueueExhausted
        }
    }

    /// Returns `true` if `uri` was already promoted gaplessly by `on_end_of_track`.
    pub fn is_promoted_uri(&self, uri: &str) -> bool {
        self.last_gapless_promoted_uri.as_deref() == Some(uri)
    }

    /// Handles `PlayerEvent::TrackChanged`, identifying whether the boundary
    /// was a natural gapless promotion or a manual interruption.
    pub fn on_track_changed(&mut self, new_uri: &str) -> TransitionKind {
        if let Some(idx) = self.queue.iter().position(|u| u == new_uri) {
            self.current_index = Some(idx);
        }
        // Case 1: `EndOfTrack` already promoted this URI gaplessly.
        if self.last_gapless_promoted_uri.as_deref() == Some(new_uri) {
            self.last_gapless_promoted_uri = None;
            return TransitionKind::GaplessNatural;
        }
        // Case 2: `TrackChanged` arrived before `EndOfTrack` for the preloaded URI.
        if self.gapless_enabled && self.preloaded_uri.as_deref() == Some(new_uri) {
            self.preloaded_uri = None;
            self.last_gapless_promoted_uri = None;
            self.gapless_transitions = self.gapless_transitions.saturating_add(1);
            return TransitionKind::GaplessNatural;
        }
        self.last_gapless_promoted_uri = None;
        TransitionKind::ManualInterrupt
    }

    /// Manual next-track skip: cancels any preload and increments `sink_resets`.
    pub fn manual_next(&mut self) -> GaplessAction {
        self.preloaded_uri = None;
        self.last_gapless_promoted_uri = None;
        self.sink_resets = self.sink_resets.saturating_add(1);
        match self.resolve_next_index() {
            Some(next_idx) => {
                self.current_index = Some(next_idx);
                GaplessAction::LoadFresh {
                    uri: self.queue[next_idx].clone(),
                    start_ms: 0,
                    transition: TransitionKind::ManualInterrupt,
                }
            }
            None => GaplessAction::QueueExhausted,
        }
    }

    /// Manual previous-track skip: cancels any preload and increments `sink_resets`.
    pub fn manual_previous(&mut self) -> GaplessAction {
        self.preloaded_uri = None;
        self.last_gapless_promoted_uri = None;
        self.sink_resets = self.sink_resets.saturating_add(1);
        match self.resolve_previous_index() {
            Some(prev_idx) => {
                self.current_index = Some(prev_idx);
                GaplessAction::LoadFresh {
                    uri: self.queue[prev_idx].clone(),
                    start_ms: 0,
                    transition: TransitionKind::ManualInterrupt,
                }
            }
            None => GaplessAction::QueueExhausted,
        }
    }

    /// Manual seek: triggers sink flush + fade without discarding the queue.
    pub fn manual_seek(&mut self) -> TransitionKind {
        self.sink_resets = self.sink_resets.saturating_add(1);
        TransitionKind::ManualInterrupt
    }

    /// Manual URI load: cancels any preload, inserts/selects URI, and resets sink.
    pub fn manual_load(&mut self, uri: String, start_ms: u32) -> GaplessAction {
        self.preloaded_uri = None;
        self.last_gapless_promoted_uri = None;
        self.sink_resets = self.sink_resets.saturating_add(1);
        if let Some(idx) = self.queue.iter().position(|existing| existing == &uri) {
            self.current_index = Some(idx);
        } else {
            self.queue.push(uri.clone());
            self.current_index = Some(self.queue.len() - 1);
            self.rebuild_shuffle_order();
        }
        GaplessAction::LoadFresh {
            uri,
            start_ms,
            transition: TransitionKind::ManualInterrupt,
        }
    }
}
