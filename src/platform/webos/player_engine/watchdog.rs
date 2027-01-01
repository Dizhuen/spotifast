use super::*;

// ---------------------------------------------------------------------------
// Shared PlayerEvent processor (used by both live async loop and direct calls)
// ---------------------------------------------------------------------------

pub(super) fn fire_notify(notify_slot: &Arc<Mutex<Option<StateNotify>>>, snapshot: LocalState) {
    let cb = lock_unpoisoned(notify_slot).clone();
    if let Some(notify) = cb {
        notify(snapshot);
    }
}

// ---------------------------------------------------------------------------
// 7s Stall Watchdog & Reconnect Backoff (mirrors upstream `src/player.rs`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReloadState {
    request: Option<u64>,
    stop_pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchSeen {
    Apply,
    Ignore,
    Stalled,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Watch {
    heard_at: Option<Instant>,
    request: Option<u64>,
    loading: Option<(String, u32)>,
    pub(super) stalled: bool,
    reloading: Option<ReloadState>,
    reloaded_from: Option<u64>,
    recovered: bool,
}

fn watched_playback(state: &LocalState) -> bool {
    matches!(state.playback, Playback::Playing | Playback::Loading)
}

fn freeze_for_stall(state: &mut LocalState) {
    state.position_updated_at = None;
    state.loading = true;
    state.stalled = true;
}

impl Watch {
    fn observe(&mut self, event: &PlayerEvent, state: &mut LocalState, now: Instant) -> WatchSeen {
        self.heard_at = Some(now);
        if let PlayerEvent::PlayRequestIdChanged { play_request_id } = event {
            self.request = Some(*play_request_id);
        }
        if let Some(reload) = &mut self.reloading
            && event.get_play_request_id() == reload.request
        {
            match event {
                PlayerEvent::Stopped { .. } if std::mem::take(&mut reload.stop_pending) => {
                    return WatchSeen::Ignore;
                }
                PlayerEvent::Unavailable { .. } | PlayerEvent::EndOfTrack { .. } => {
                    return WatchSeen::Ignore;
                }
                _ => {}
            }
        }
        match event {
            PlayerEvent::Loading {
                track_id,
                position_ms,
                ..
            } => {
                self.loading = Some((track_id.to_uri(), *position_ms));
                self.stalled = false;
                self.reloading = None;
                state.stalled = false;
            }
            PlayerEvent::Playing { .. } | PlayerEvent::Paused { .. } => {
                self.loading = None;
                self.stalled = false;
                self.reloading = None;
                state.stalled = false;
            }
            PlayerEvent::PositionChanged {
                play_request_id, ..
            } if self.reloaded_from.is_some() && self.reloaded_from != Some(*play_request_id) => {
                self.reloaded_from = None;
                self.recovered = true;
                self.stalled = false;
                state.stalled = false;
            }
            PlayerEvent::PositionChanged { .. }
            | PlayerEvent::PositionCorrection { .. }
            | PlayerEvent::Seeked { .. } => {
                if std::mem::take(&mut self.stalled) && self.loading.is_none() {
                    state.loading = false;
                    state.stalled = false;
                }
            }
            PlayerEvent::Stopped { .. } => {
                self.loading = None;
                self.stalled = false;
                self.reloading = None;
                state.stalled = false;
            }
            PlayerEvent::Unavailable { .. } if self.stalled => return WatchSeen::Ignore,
            PlayerEvent::Unavailable { track_id, .. } if !state.session_connected => {
                let uri = track_id.to_uri();
                if self
                    .loading
                    .as_ref()
                    .is_some_and(|(loading, _)| *loading == uri)
                {
                    self.stalled = true;
                    freeze_for_stall(state);
                    return WatchSeen::Stalled;
                }
                return WatchSeen::Apply;
            }
            _ => {}
        }
        WatchSeen::Apply
    }

    pub(super) fn check(&mut self, state: &mut LocalState, now: Instant, excused: bool) -> bool {
        if !watched_playback(state) {
            self.heard_at = None;
            return false;
        }
        if excused {
            self.heard_at = Some(now);
            return false;
        }
        let heard_at = *self.heard_at.get_or_insert(now);
        if self.stalled || now.duration_since(heard_at) < STALL_AFTER {
            return false;
        }
        self.stalled = true;
        freeze_for_stall(state);
        true
    }

    pub(super) fn begin_reload(&mut self, now: Instant) -> bool {
        if !std::mem::take(&mut self.stalled) {
            return false;
        }
        self.reloading = Some(ReloadState {
            request: self.request,
            stop_pending: true,
        });
        self.reloaded_from = self.request;
        self.recovered = false;
        self.heard_at = Some(now);
        true
    }

    #[allow(dead_code)]
    fn pickup(&self, state: &LocalState) -> Option<InterruptedPlayback> {
        match &self.loading {
            Some((uri, position_ms)) if state.playback != Playback::Stopped => {
                Some(InterruptedPlayback {
                    track_uri: Some(uri.clone()),
                    position_ms: *position_ms,
                    was_playing: matches!(state.playback, Playback::Playing | Playback::Loading),
                })
            }
            _ => state.track_uri.as_ref().map(|uri| InterruptedPlayback {
                track_uri: Some(uri.clone()),
                position_ms: state.position_ms,
                was_playing: matches!(state.playback, Playback::Playing | Playback::Loading),
            }),
        }
    }
}

/// Exponential backoff policy for automatic Spotify session reconnects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconnectBackoff {
    pub initial: Duration,
    pub max: Duration,
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self {
            initial: RECONNECT_INITIAL_BACKOFF,
            max: RECONNECT_MAX_BACKOFF,
        }
    }
}

impl ReconnectBackoff {
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.min(16);
        let mult = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial.saturating_mul(mult).min(self.max)
    }
}

pub(super) struct EventContext<'a> {
    pub(super) state: &'a Arc<Mutex<LocalState>>,
    pub(super) gapless: &'a Arc<Mutex<GaplessQueueController>>,
    pub(super) watch: &'a Arc<Mutex<Watch>>,
    pub(super) sink_bridge: &'a Arc<SinkBridge>,
    pub(super) player: Option<&'a Arc<Player>>,
    pub(super) spirc_active: bool,
    pub(super) notify: &'a Arc<Mutex<Option<StateNotify>>>,
}

pub(super) fn process_player_event(
    ctx: &EventContext<'_>,
    event: &PlayerEvent,
    now: Instant,
) -> Option<GaplessAction> {
    let mut state = lock_unpoisoned(ctx.state);
    if state.is_stale_event(event) {
        return None;
    }

    let seen = lock_unpoisoned(ctx.watch).observe(event, &mut state, now);
    match seen {
        WatchSeen::Ignore => return None,
        WatchSeen::Stalled => {
            let snapshot = state.clone();
            drop(state);
            fire_notify(ctx.notify, snapshot);
            return None;
        }
        WatchSeen::Apply => {}
    }

    let mut changed = state.apply_player_event(event, now);

    let mut gapless = lock_unpoisoned(ctx.gapless);
    let action = match event {
        PlayerEvent::VolumeChanged { volume } => {
            ctx.sink_bridge.set_volume(*volume);
            None
        }
        PlayerEvent::ShuffleChanged { shuffle } => {
            gapless.set_shuffle(*shuffle);
            None
        }
        PlayerEvent::RepeatChanged { context, track } => {
            let mode = if *track {
                RepeatMode::Track
            } else if *context {
                RepeatMode::Context
            } else {
                RepeatMode::Off
            };
            gapless.set_repeat(mode);
            None
        }
        PlayerEvent::Unavailable { track_id, .. } => {
            gapless.mark_unavailable(&track_id.to_uri());
            let next_preloaded = gapless.preloaded_uri().map(str::to_string);
            changed |= set_if_changed(&mut state.preloaded_uri, next_preloaded);
            None
        }
        PlayerEvent::Preloading { track_id } => {
            gapless.set_preloaded_uri(Some(track_id.to_uri()));
            None
        }
        PlayerEvent::TimeToPreloadNextTrack { .. } => {
            // When Spirc is active, Spirc owns the Connect queue and issues its
            // own preloads; do not issue conflicting local preloads.
            if ctx.spirc_active {
                None
            } else {
                let action = gapless.on_time_to_preload();
                if let Some(GaplessAction::Preload(ref uri)) = action {
                    changed |= set_if_changed(&mut state.preloaded_uri, Some(uri.clone()));
                    if let Some(player) = ctx.player
                        && let Ok(parsed) = SpotifyUri::from_uri(uri)
                    {
                        player.preload(parsed);
                    }
                }
                action
            }
        }
        PlayerEvent::TrackChanged { audio_item } => {
            crate::platform::webos::log_server::push_log(
                "INFO",
                &format!(
                    "[PLAYER] TrackChanged: \"{}\" (uri={}, dur={}ms, ring={}ms, cf={})",
                    audio_item.name,
                    audio_item.uri,
                    audio_item.duration_ms,
                    crate::platform::webos::audio::current_ring_buffered_ms(),
                    crate::platform::webos::audio::crossfade_status_label(),
                ),
            );
            ctx.sink_bridge.track_changed();
            let already_promoted = gapless.is_promoted_uri(&audio_item.uri);
            let transition = gapless.on_track_changed(&audio_item.uri);
            let next_preloaded = gapless.preloaded_uri().map(str::to_string);
            changed |= set_if_changed(&mut state.preloaded_uri, next_preloaded);
            if transition == TransitionKind::GaplessNatural && !already_promoted {
                ctx.sink_bridge.request_track_boundary();
            }
            None
        }
        PlayerEvent::Playing { position_ms, .. } => {
            crate::platform::webos::log_server::push_log(
                "INFO",
                &format!(
                    "[PLAYER] Playing (pos={position_ms}ms, ring={}ms, cf={})",
                    crate::platform::webos::audio::current_ring_buffered_ms(),
                    crate::platform::webos::audio::crossfade_status_label(),
                ),
            );
            if ctx.sink_bridge.waiting_for_track() {
                ctx.sink_bridge.on_playing();
            }
            None
        }
        PlayerEvent::Seeked { position_ms, .. } => {
            crate::platform::webos::log_server::push_log(
                "INFO",
                &format!(
                    "[PLAYER] Seeked (pos={position_ms}ms, ring={}ms, cf={})",
                    crate::platform::webos::audio::current_ring_buffered_ms(),
                    crate::platform::webos::audio::crossfade_status_label(),
                ),
            );
            ctx.sink_bridge.track_changed();
            None
        }
        PlayerEvent::Stopped { .. } => {
            crate::platform::webos::log_server::push_log(
                "INFO",
                &format!(
                    "[PLAYER] Stopped (ring={}ms, cf={})",
                    crate::platform::webos::audio::current_ring_buffered_ms(),
                    crate::platform::webos::audio::crossfade_status_label(),
                ),
            );
            ctx.sink_bridge.stopped();
            None
        }
        PlayerEvent::EndOfTrack { .. } => {
            if ctx.spirc_active {
                None
            } else {
                let action = gapless.on_end_of_track();
                let next_preloaded = gapless.preloaded_uri().map(str::to_string);
                changed |= set_if_changed(&mut state.preloaded_uri, next_preloaded);
                match &action {
                    GaplessAction::AdvanceGapless { uri, .. } => {
                        changed |= set_if_changed(&mut state.track_uri, Some(uri.clone()));
                        changed |= set_if_changed(&mut state.position_ms, 0);
                        ctx.sink_bridge.request_track_boundary();
                        // librespot 0.8 requires `player.load(parsed, true, 0)` even when
                        // `was_preloaded == true` to promote the preloaded track.
                        if let Some(player) = ctx.player
                            && let Ok(parsed) = SpotifyUri::from_uri(uri)
                        {
                            player.load(parsed, true, 0);
                        }
                    }
                    GaplessAction::LoadFresh { uri, start_ms, .. } => {
                        changed |= set_if_changed(&mut state.track_uri, Some(uri.clone()));
                        changed |= set_if_changed(&mut state.position_ms, *start_ms);
                        ctx.sink_bridge.request_seek_flush();
                        if let Some(player) = ctx.player
                            && let Ok(parsed) = SpotifyUri::from_uri(uri)
                        {
                            player.load(parsed, true, *start_ms);
                        }
                    }
                    GaplessAction::QueueExhausted => {
                        changed |= set_if_changed(&mut state.playback, Playback::Stopped);
                        changed |= set_if_changed(&mut state.playing, false);
                        changed |= set_if_changed(&mut state.position_ms, 0);
                        changed |= set_if_changed(&mut state.position_updated_at, None);
                    }
                    GaplessAction::Preload(_) => {}
                }
                Some(action)
            }
        }
        _ => None,
    };

    let snapshot = changed.then(|| state.clone());
    drop(gapless);
    drop(state);

    if let Some(snapshot) = snapshot {
        fire_notify(ctx.notify, snapshot);
    }

    action
}

pub(super) fn record_spirc_result<T, E: fmt::Display>(
    state: &Arc<Mutex<LocalState>>,
    notify: &Arc<Mutex<Option<StateNotify>>>,
    op: &str,
    res: std::result::Result<T, E>,
) -> Result<T> {
    res.map_err(|err| {
        let msg = format!("Spotify Connect {op} failed: {err}");
        log::warn!("{msg}");
        let snapshot = {
            let mut guard = lock_unpoisoned(state);
            guard.last_error = Some(msg.clone());
            guard.clone()
        };
        fire_notify(notify, snapshot);
        anyhow!(msg)
    })
}
