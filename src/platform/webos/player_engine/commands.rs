use super::watchdog::record_spirc_result;
use super::*;

/// Playback commands accepted by [`WebOsPlaybackEngine`].
#[derive(Clone, Debug, PartialEq)]
pub enum PlaybackCommand {
    Play,
    Pause,
    TogglePlayPause,
    Next,
    CrossfadeNext,
    CrossfadeRepeatRestart,
    Previous,
    Seek(u32),
    SeekCoalesced(u32),
    FlushPendingSeek,
    SetVolume(u16),
    SetShuffle(bool),
    SetRepeat(RepeatMode),
    LoadUri {
        uri: String,
        start_ms: u32,
    },
    LoadContext {
        context_uri: String,
        offset_uri: Option<String>,
        start_ms: u32,
        shuffle: bool,
    },
    LoadTracks {
        uris: Vec<String>,
        start_index: usize,
        start_ms: u32,
        shuffle: bool,
    },
    ReplaceQueue {
        uris: Vec<String>,
        current_index: usize,
    },
    AddToQueue(String),
    RemoveNextTrack {
        index: usize,
        uri: String,
    },
    ClearQueue,
    /// Reorders an upcoming queue prefix without interrupting the currently playing track
    /// by removing `remove_uris` from the front of `next_tracks` and re-queuing `readd_uris`.
    ReorderUpcomingQueue {
        remove_uris: Vec<String>,
        readd_uris: Vec<String>,
    },
    /// Upstream Spotifast `play_queue_item`: drop skipped upcoming rows via
    /// `spirc.remove_next_track(0, uri)` and advance once via `spirc.next()`,
    /// preserving the active context, shuffle state, and remaining queue.
    PlayQueueItem {
        skip_uris: Vec<String>,
    },
    PreloadNext(String),
    UpdateBitrate(u16),
    SetNormalisation(bool),
    SetNormalisationType(NormalisationType),
    SetNormalisationMethod(NormalisationMethod),
    SetNormalisationPregainDb(f64),
    SetGapless(bool),
    PauseForBackground,
    ResumeFromForeground,
    DuckAudio,
    UnduckAudio,
    ReleaseFocus,
    Disconnect,
    Reconnect,
}

/// Outcome of executing a [`PlaybackCommand`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutcome {
    pub transition: Option<TransitionKind>,
    pub gapless_action: Option<GaplessAction>,
    pub requires_player_reload: bool,
    /// `true` when `PlaybackCommand::Reconnect` was requested synchronously
    /// without a live reconnected session/Spirc — caller must invoke the async
    /// [`WebOsPlaybackEngine::reconnect`] method with credentials.
    pub reconnect_required: bool,
}

impl CommandOutcome {
    fn none() -> Self {
        Self {
            transition: None,
            gapless_action: None,
            requires_player_reload: false,
            reconnect_required: false,
        }
    }
}

/// Saved playback snapshot used to recover cleanly across network disconnects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterruptedPlayback {
    pub track_uri: Option<String>,
    pub position_ms: u32,
    pub was_playing: bool,
}

impl WebOsPlaybackEngine {
    /// Executes a [`PlaybackCommand`], validating bounds, updating local state
    /// and gapless queue transitions, signaling the sink bridge, and forwarding
    /// to any active `librespot` `Player` / `Spirc` / `SoftMixer`.
    pub fn execute_command(&mut self, command: PlaybackCommand) -> Result<CommandOutcome> {
        let now = Instant::now();
        match command {
            PlaybackCommand::Play => {
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        record_spirc_result(&self.state, &self.notify, "play", spirc.play())?;
                    } else {
                        runtime.player.play();
                    }
                }
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.playback = Playback::Playing;
                    state.playing = true;
                    state.position_updated_at = Some(now);
                }
                self.watchdog_wake.notify_one();
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::Pause => {
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        record_spirc_result(&self.state, &self.notify, "pause", spirc.pause())?;
                    } else {
                        runtime.player.pause();
                    }
                }
                let mut state = lock_unpoisoned(&self.state);
                state.position_ms = state.effective_position_ms(now);
                state.position_updated_at = None;
                state.playback = Playback::Paused;
                state.playing = false;
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::TogglePlayPause => {
                let is_playing = lock_unpoisoned(&self.state).playing;
                if is_playing {
                    self.execute_command(PlaybackCommand::Pause)
                } else {
                    self.execute_command(PlaybackCommand::Play)
                }
            }
            PlaybackCommand::CrossfadeNext => {
                self.sink_bridge.begin_crossfade_handoff();
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    if let Err(err) =
                        record_spirc_result(&self.state, &self.notify, "next", spirc.next())
                    {
                        self.sink_bridge.abort_crossfade_handoff();
                        return Err(err);
                    }
                    let mut state = lock_unpoisoned(&self.state);
                    state.preloaded_uri = None;
                    return Ok(CommandOutcome {
                        transition: Some(TransitionKind::GaplessNatural),
                        gapless_action: None,
                        requires_player_reload: false,
                        reconnect_required: false,
                    });
                }
                let action = lock_unpoisoned(&self.gapless).manual_next();
                if let Some(runtime) = &self.runtime
                    && let GaplessAction::LoadFresh {
                        ref uri, start_ms, ..
                    } = action
                    && let Ok(parsed) = SpotifyUri::from_uri(uri)
                {
                    runtime.player.load(parsed, true, start_ms);
                }
                let mut state = lock_unpoisoned(&self.state);
                state.preloaded_uri = None;
                match &action {
                    GaplessAction::LoadFresh { uri, start_ms, .. } => {
                        state.track_uri = Some(uri.clone());
                        state.position_ms = *start_ms;
                        state.position_updated_at = state.playing.then_some(now);
                    }
                    GaplessAction::QueueExhausted => {
                        self.sink_bridge.abort_crossfade_handoff();
                        state.playback = Playback::Stopped;
                        state.playing = false;
                        state.position_ms = 0;
                        state.position_updated_at = None;
                    }
                    _ => {}
                }
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::GaplessNatural),
                    gapless_action: Some(action),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::CrossfadeRepeatRestart => {
                self.sink_bridge.begin_crossfade_handoff();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "seek",
                            spirc.set_position_ms(0),
                        ) {
                            self.sink_bridge.abort_crossfade_handoff();
                            return Err(err);
                        }
                    } else {
                        runtime.player.seek(0);
                    }
                }
                let mut state = lock_unpoisoned(&self.state);
                state.position_ms = 0;
                state.position_updated_at = state.playing.then_some(now);
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::GaplessNatural),
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::Next => {
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    if let Err(err) =
                        record_spirc_result(&self.state, &self.notify, "next", spirc.next())
                    {
                        self.sink_bridge.stopped();
                        return Err(err);
                    }
                    let mut state = lock_unpoisoned(&self.state);
                    state.preloaded_uri = None;
                    return Ok(CommandOutcome {
                        transition: Some(TransitionKind::ManualInterrupt),
                        gapless_action: None,
                        requires_player_reload: false,
                        reconnect_required: false,
                    });
                }
                let action = lock_unpoisoned(&self.gapless).manual_next();
                if let Some(runtime) = &self.runtime
                    && let GaplessAction::LoadFresh {
                        ref uri, start_ms, ..
                    } = action
                    && let Ok(parsed) = SpotifyUri::from_uri(uri)
                {
                    runtime.player.load(parsed, true, start_ms);
                }
                let mut state = lock_unpoisoned(&self.state);
                state.preloaded_uri = None;
                match &action {
                    GaplessAction::LoadFresh { uri, start_ms, .. } => {
                        state.track_uri = Some(uri.clone());
                        state.position_ms = *start_ms;
                        state.position_updated_at = state.playing.then_some(now);
                    }
                    GaplessAction::QueueExhausted => {
                        self.sink_bridge.stopped();
                        state.playback = Playback::Stopped;
                        state.playing = false;
                        state.position_ms = 0;
                        state.position_updated_at = None;
                    }
                    _ => {}
                }
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: Some(action),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::Previous => {
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    if let Err(err) =
                        record_spirc_result(&self.state, &self.notify, "previous", spirc.prev())
                    {
                        self.sink_bridge.stopped();
                        return Err(err);
                    }
                    let mut state = lock_unpoisoned(&self.state);
                    state.preloaded_uri = None;
                    return Ok(CommandOutcome {
                        transition: Some(TransitionKind::ManualInterrupt),
                        gapless_action: None,
                        requires_player_reload: false,
                        reconnect_required: false,
                    });
                }
                let action = lock_unpoisoned(&self.gapless).manual_previous();
                if let Some(runtime) = &self.runtime
                    && let GaplessAction::LoadFresh {
                        ref uri, start_ms, ..
                    } = action
                    && let Ok(parsed) = SpotifyUri::from_uri(uri)
                {
                    runtime.player.load(parsed, true, start_ms);
                }
                let mut state = lock_unpoisoned(&self.state);
                state.preloaded_uri = None;
                match &action {
                    GaplessAction::LoadFresh { uri, start_ms, .. } => {
                        state.track_uri = Some(uri.clone());
                        state.position_ms = *start_ms;
                        state.position_updated_at = state.playing.then_some(now);
                    }
                    GaplessAction::QueueExhausted => {
                        self.sink_bridge.stopped();
                        state.playback = Playback::Stopped;
                        state.playing = false;
                        state.position_ms = 0;
                        state.position_updated_at = None;
                    }
                    _ => {}
                }
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: Some(action),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::Seek(requested_ms) => {
                self.pending_seek_ms = None;
                self.last_seek_dispatched_at = Some(now);
                self.execute_seek_immediate(requested_ms, now)
            }
            PlaybackCommand::SeekCoalesced(requested_ms) => Ok(self
                .queue_seek(requested_ms, now)?
                .unwrap_or_else(CommandOutcome::none)),
            PlaybackCommand::FlushPendingSeek => Ok(self
                .flush_pending_seek(now)?
                .unwrap_or_else(CommandOutcome::none)),
            PlaybackCommand::SetVolume(volume) => {
                if let Some(runtime) = &self.runtime {
                    runtime.mixer.set_volume(volume);
                }
                self.sink_bridge.set_volume(volume);
                self.config.initial_volume = volume;
                lock_unpoisoned(&self.state).volume = volume;
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "set_volume",
                        spirc.set_volume(volume),
                    )?;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::SetShuffle(enabled) => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "shuffle",
                        spirc.shuffle(enabled),
                    )?;
                }
                lock_unpoisoned(&self.gapless).set_shuffle(enabled);
                lock_unpoisoned(&self.state).shuffle = enabled;
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::SetRepeat(mode) => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    match mode {
                        RepeatMode::Off => {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat_track",
                                spirc.repeat_track(false),
                            )?;
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat",
                                spirc.repeat(false),
                            )?;
                        }
                        RepeatMode::Context => {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat_track",
                                spirc.repeat_track(false),
                            )?;
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat",
                                spirc.repeat(true),
                            )?;
                        }
                        RepeatMode::Track => {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat",
                                spirc.repeat(false),
                            )?;
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat_track",
                                spirc.repeat_track(true),
                            )?;
                        }
                    }
                }
                lock_unpoisoned(&self.gapless).set_repeat(mode);
                lock_unpoisoned(&self.state).set_repeat_mode(mode);
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::LoadUri { uri, start_ms } => {
                let parsed = SpotifyUri::from_uri(&uri)
                    .with_context(|| format!("invalid Spotify URI: {uri}"))?;
                let action = lock_unpoisoned(&self.gapless).manual_load(uri.clone(), start_ms);
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        let repeat = lock_unpoisoned(&self.state).repeat_mode();
                        let shuffle = lock_unpoisoned(&self.state).shuffle;
                        let options = LoadRequestOptions {
                            start_playing: true,
                            seek_to: start_ms,
                            playing_track: None,
                            context_options: Some(LoadContextOptions::Options(Options {
                                shuffle,
                                repeat: repeat == RepeatMode::Context,
                                repeat_track: repeat == RepeatMode::Track,
                            })),
                        };
                        let request = LoadRequest::from_tracks(vec![uri.clone()], options);
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "activate",
                            spirc.activate(),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "load",
                            spirc.load(request),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                    } else {
                        runtime.player.load(parsed, true, start_ms);
                    }
                }
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.playback = Playback::Loading;
                    state.loading = true;
                    state.loading_uri = Some(uri.clone());
                    state.track_uri = Some(uri.clone());
                    state.track_name.clear();
                    state.artist_names.clear();
                    state.album_name.clear();
                    state.is_local_track = uri.starts_with("spotify:local:");
                    state.position_ms = start_ms;
                    state.position_updated_at = None;
                    state.preloaded_uri = None;
                    state.last_error = None;
                }
                self.watchdog_wake.notify_one();
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: Some(action),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::LoadContext {
                context_uri,
                offset_uri,
                start_ms,
                shuffle,
            } => {
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        let repeat = lock_unpoisoned(&self.state).repeat_mode();
                        let options = LoadRequestOptions {
                            start_playing: true,
                            seek_to: start_ms,
                            playing_track: offset_uri.clone().map(PlayingTrack::Uri),
                            context_options: Some(LoadContextOptions::Options(Options {
                                shuffle,
                                repeat: repeat == RepeatMode::Context,
                                repeat_track: repeat == RepeatMode::Track,
                            })),
                        };
                        let request = LoadRequest::from_context_uri(context_uri.clone(), options);
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "activate",
                            spirc.activate(),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "load",
                            spirc.load(request),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                    } else if let Some(ref uri) = offset_uri
                        && let Ok(parsed) = SpotifyUri::from_uri(uri)
                    {
                        runtime.player.load(parsed, true, start_ms);
                    }
                }
                lock_unpoisoned(&self.gapless).set_shuffle(shuffle);
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.playback = Playback::Loading;
                    state.loading = true;
                    state.shuffle = shuffle;
                    state.loading_uri = offset_uri.clone();
                    state.track_uri = offset_uri;
                    state.track_name.clear();
                    state.artist_names.clear();
                    state.album_name.clear();
                    state.is_local_track = false;
                    state.position_ms = start_ms;
                    state.position_updated_at = None;
                    state.preloaded_uri = None;
                    state.last_error = None;
                }
                self.watchdog_wake.notify_one();
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::LoadTracks {
                uris,
                start_index,
                start_ms,
                shuffle,
            } => {
                if uris.is_empty() {
                    return Ok(CommandOutcome::none());
                }
                let clamped = start_index.min(uris.len().saturating_sub(1));
                let chosen_uri = uris[clamped].clone();
                {
                    let mut gapless = lock_unpoisoned(&self.gapless);
                    gapless.set_queue(uris.clone(), clamped);
                    gapless.set_shuffle(shuffle);
                }
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        let repeat = lock_unpoisoned(&self.state).repeat_mode();
                        let options = LoadRequestOptions {
                            start_playing: true,
                            seek_to: start_ms,
                            playing_track: Some(PlayingTrack::Uri(chosen_uri.clone())),
                            context_options: Some(LoadContextOptions::Options(Options {
                                shuffle,
                                repeat: repeat == RepeatMode::Context,
                                repeat_track: repeat == RepeatMode::Track,
                            })),
                        };
                        let request = LoadRequest::from_tracks(uris, options);
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "activate",
                            spirc.activate(),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "load",
                            spirc.load(request),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                    } else if let Ok(parsed) = SpotifyUri::from_uri(&chosen_uri) {
                        runtime.player.load(parsed, true, start_ms);
                    }
                }
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.playback = Playback::Loading;
                    state.loading = true;
                    state.shuffle = shuffle;
                    state.loading_uri = Some(chosen_uri.clone());
                    state.track_uri = Some(chosen_uri.clone());
                    state.track_name.clear();
                    state.artist_names.clear();
                    state.album_name.clear();
                    state.is_local_track = chosen_uri.starts_with("spotify:local:");
                    state.position_ms = start_ms;
                    state.position_updated_at = None;
                    state.preloaded_uri = None;
                    state.last_error = None;
                }
                self.watchdog_wake.notify_one();
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::ReplaceQueue {
                uris,
                current_index,
            } => {
                if !uris.is_empty() {
                    let clamped = current_index.min(uris.len().saturating_sub(1));
                    let mut gapless = lock_unpoisoned(&self.gapless);
                    gapless.set_queue(uris, clamped);
                    gapless.set_shuffle(false);
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::AddToQueue(uri) => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    let parsed = SpotifyUri::from_uri(&uri)
                        .with_context(|| format!("invalid queue Spotify URI: {uri}"))?;
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "add_to_queue",
                        spirc.add_to_queue(parsed),
                    )?;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::RemoveNextTrack { index, uri } => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    let parsed = SpotifyUri::from_uri(&uri)
                        .with_context(|| format!("invalid remove_next_track URI: {uri}"))?;
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "remove_next_track",
                        spirc.remove_next_track(index, parsed),
                    )?;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::ClearQueue => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "clear_queue",
                        spirc.clear_queue(),
                    )?;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::ReorderUpcomingQueue {
                remove_uris,
                readd_uris,
            } => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    for uri in &remove_uris {
                        if let Ok(parsed) = SpotifyUri::from_uri(uri) {
                            let _ = record_spirc_result(
                                &self.state,
                                &self.notify,
                                "remove_next_track",
                                spirc.remove_next_track(0, parsed),
                            );
                        }
                    }
                    for uri in &readd_uris {
                        if let Ok(parsed) = SpotifyUri::from_uri(uri) {
                            let _ = record_spirc_result(
                                &self.state,
                                &self.notify,
                                "add_to_queue",
                                spirc.add_to_queue(parsed),
                            );
                        }
                    }
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::PlayQueueItem { skip_uris } => {
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    for uri in &skip_uris {
                        if let Ok(parsed) = SpotifyUri::from_uri(uri) {
                            let _ = record_spirc_result(
                                &self.state,
                                &self.notify,
                                "remove_next_track",
                                spirc.remove_next_track(0, parsed),
                            );
                        }
                    }
                    if let Err(err) =
                        record_spirc_result(&self.state, &self.notify, "next", spirc.next())
                    {
                        self.sink_bridge.stopped();
                        return Err(err);
                    }
                }
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::PreloadNext(uri) => {
                let parsed = SpotifyUri::from_uri(&uri)
                    .with_context(|| format!("invalid preload Spotify URI: {uri}"))?;
                if let Some(runtime) = &self.runtime
                    && !runtime.spirc_active.load(Ordering::Acquire)
                {
                    runtime.player.preload(parsed);
                }
                lock_unpoisoned(&self.gapless).set_preloaded_uri(Some(uri.clone()));
                lock_unpoisoned(&self.state).preloaded_uri = Some(uri.clone());
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: Some(GaplessAction::Preload(uri)),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::UpdateBitrate(bitrate_kbps) => {
                let canonical = canonical_bitrate_kbps(bitrate_kbps);
                let changed = self.config.bitrate_kbps != canonical;
                self.config.bitrate_kbps = canonical;
                lock_unpoisoned(&self.state).bitrate_kbps = canonical;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetNormalisation(enabled) => {
                let changed = self.config.normalisation != enabled;
                self.config.normalisation = enabled;
                lock_unpoisoned(&self.state).normalisation_enabled = enabled;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetNormalisationType(norm_type) => {
                let changed = self.config.normalisation_type != norm_type;
                self.config.normalisation_type = norm_type;
                lock_unpoisoned(&self.state).normalisation_type = norm_type;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetNormalisationMethod(method) => {
                let changed = self.config.normalisation_method != method;
                self.config.normalisation_method = method;
                lock_unpoisoned(&self.state).normalisation_method = method;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetNormalisationPregainDb(pregain_db) => {
                let changed =
                    (self.config.normalisation_pregain_db - pregain_db).abs() > f64::EPSILON;
                self.config.normalisation_pregain_db = pregain_db;
                lock_unpoisoned(&self.state).normalisation_pregain_db = pregain_db;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetGapless(enabled) => {
                let changed = self.config.gapless != enabled;
                self.config.gapless = enabled;
                lock_unpoisoned(&self.gapless).set_gapless(enabled);
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.gapless_enabled = enabled;
                    if !enabled {
                        state.preloaded_uri = None;
                    }
                }
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::PauseForBackground => {
                self.sink_bridge.on_lifecycle_background();
                let was_playing = lock_unpoisoned(&self.state).playing;
                if was_playing {
                    if let Some(runtime) = &self.runtime {
                        if let Some(spirc) = &runtime.spirc {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "background_pause",
                                spirc.pause(),
                            )?;
                        } else {
                            runtime.player.pause();
                        }
                    }
                    let mut state = lock_unpoisoned(&self.state);
                    state.position_ms = state.effective_position_ms(now);
                    state.position_updated_at = None;
                    state.playback = Playback::Paused;
                    state.playing = false;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::ResumeFromForeground => {
                let should_resume = self.sink_bridge.on_lifecycle_foreground();
                if should_resume {
                    if let Some(runtime) = &self.runtime {
                        if let Some(spirc) = &runtime.spirc {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "foreground_resume",
                                spirc.play(),
                            )?;
                        } else {
                            runtime.player.play();
                        }
                    }
                    let resumed_playing = {
                        let mut state = lock_unpoisoned(&self.state);
                        if state.track_uri.is_some() {
                            state.playback = Playback::Playing;
                            state.playing = true;
                            state.position_updated_at = Some(now);
                            true
                        } else {
                            false
                        }
                    };
                    if resumed_playing {
                        self.watchdog_wake.notify_one();
                    }
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::DuckAudio => {
                self.sink_bridge.set_ducking(true);
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::UnduckAudio => {
                self.sink_bridge.set_ducking(false);
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::ReleaseFocus => {
                self.sink_bridge.release_focus();
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::Disconnect => {
                let mut state = lock_unpoisoned(&self.state);
                let position_ms = state.effective_position_ms(now);
                self.interrupted = Some(InterruptedPlayback {
                    track_uri: state.track_uri.clone(),
                    position_ms,
                    was_playing: state.playing || state.playback == Playback::Loading,
                });
                state.session_connected = false;
                state.active_client.clear();
                state.active_device_id = None;
                state.position_ms = position_ms;
                state.position_updated_at = None;
                if let Some(runtime) = &mut self.runtime {
                    runtime.spirc_active.store(false, Ordering::Release);
                    if let Some(task) = runtime.cluster_task.take() {
                        task.abort();
                    }
                    if let Some(task) = runtime.spirc_task.take() {
                        task.abort();
                    }
                    if let Some(spirc) = runtime.spirc.take() {
                        self.disconnected_snapshot = spirc.disconnected_playback();
                        if let Err(err) = spirc.shutdown() {
                            log::warn!("Spotify Connect disconnect shutdown failed: {err}");
                        }
                    }
                    runtime.session.shutdown();
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::Reconnect => {
                let connected = self
                    .runtime
                    .as_ref()
                    .is_some_and(|rt| rt.spirc.is_some() && !rt.session.is_invalid());
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: !connected,
                })
            }
        }
    }
}
