//! Playback transport, seek, shuffle, repeat, and crossfade command handlers.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::catalog_sync::*;
use super::persistence::*;
use super::queue_sync::*;
use super::session_sync::*;
use super::types::*;
use super::worker::WorkerCtx;
use super::*;
use crate::platform::webos::local_files;
use crate::platform::webos::log_server;
use crate::platform::webos::player_engine::{PlaybackCommand, RepeatMode};

impl WorkerCtx {
    pub(super) fn handle_playback_command(&mut self, cmd: LiveCommand) {
        let spawn_check_liked =
            |uri: String,
             checked: &mut HashSet<String>,
             auth_fn: &Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
             http_c: &reqwest::Client,
             snap_c: &Arc<Mutex<LiveCatalogSnapshot>>,
             on_change_c: &Option<Arc<dyn Fn() + Send + Sync>>,
             rt_handle: &tokio::runtime::Runtime| {
                if uri.is_empty()
                    || local_files::is_local_uri(&uri)
                    || !uri.starts_with("spotify:track:")
                    || !checked.insert(uri.clone())
                {
                    return;
                }
                let Ok(token) = (auth_fn)() else {
                    return;
                };
                let client = http_c.clone();
                let snap = Arc::clone(snap_c);
                let cb = on_change_c.clone();
                rt_handle.spawn(async move {
                    let url = format!(
                        "https://api.spotify.com/v1/me/library/contains?uris={}",
                        urlencoding::encode(&uri)
                    );
                    if let Ok(resp) = client.get(&url).bearer_auth(&token).send().await
                        && resp.status().is_success()
                        && let Ok(arr) = resp.json::<Vec<bool>>().await
                        && let Some(&is_saved) = arr.first()
                    {
                        update_snapshot(&snap, &cb, |s| {
                            let set = Arc::make_mut(&mut s.liked_uris);
                            if is_saved {
                                set.insert(uri);
                            } else {
                                set.remove(&uri);
                            }
                        });
                    }
                });
            };

        match cmd {
            LiveCommand::PlayTracks {
                uris,
                tracks,
                start_index,
                track,
                is_liked_context,
                context_uri,
                shuffle,
                pick_random_first,
            } => {
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                self.crossfade_orch.completed_uri = None;
                self.crossfade_orch.track_seen_at = None;
                self.pending_session_restore = None;
                self.playback_is_liked_context = is_liked_context;

                if self.local_engine.is_none()
                    && let Some(creds) = (self.auth.playback_credentials)()
                {
                    let initial_eq = self.snapshot.lock().unwrap_or_else(|e| e.into_inner()).eq;
                    self.local_engine = self.rt.block_on(try_start_local_engine(
                        creds,
                        &self.cache_dir,
                        initial_eq,
                        self.playback_settings.audio_cache_quota_mb,
                        Arc::clone(&self.audio_cache_manager),
                        self.on_change.clone(),
                        &self.auth.on_playback_connected,
                    ));
                    if let Some(ref mut eng) = self.local_engine {
                        let _ = eng.execute_command(PlaybackCommand::SetRepeat(
                            self.playback_settings.repeat_enum(),
                        ));
                        let _ = eng.execute_command(PlaybackCommand::SetShuffle(
                            self.playback_settings.shuffle,
                        ));
                    }
                    if let Some(session) = self
                        .local_engine
                        .as_ref()
                        .and_then(|e| e.session())
                        .cloned()
                    {
                        let snap_c = Arc::clone(&self.snapshot);
                        let on_change_c = self.on_change.clone();
                        let acct_c = self.active_account_id.clone();
                        self.rt.spawn(async move {
                            sync_playlists_from_session(
                                &session,
                                &snap_c,
                                &on_change_c,
                                acct_c.as_deref(),
                            )
                            .await;
                        });
                    }
                }

                let original_tracks = Arc::clone(&tracks);
                let (active_tracks_vec, active_start_index, chosen_track) = if tracks.is_empty() {
                    (vec![track.clone()], 0usize, track.clone())
                } else if shuffle && pick_random_first {
                    let nanos = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.subsec_nanos() as usize)
                        .unwrap_or(0);
                    let idx = nanos % tracks.len();
                    ((*tracks).clone(), idx, tracks[idx].clone())
                } else {
                    let clamped = start_index.min(tracks.len() - 1);
                    ((*tracks).clone(), clamped, tracks[clamped].clone())
                };
                let active_uris: Vec<String> = if active_tracks_vec.is_empty() {
                    uris
                } else {
                    active_tracks_vec.iter().map(|t| t.uri.clone()).collect()
                };

                self.shuffle_wanted = shuffle;
                self.shuffle_set_at = Some(Instant::now());
                self.queue_shuffle_pending = None;
                if self.playback_settings.shuffle != shuffle {
                    self.playback_settings.shuffle = shuffle;
                    save_persisted_playback_settings(&self.eq_config_dir, &self.playback_settings);
                }

                let mut played_locally = false;
                let mut status_hint: Option<String> = None;
                let start_uri = (!pick_random_first && !chosen_track.uri.is_empty())
                    .then(|| chosen_track.uri.clone());
                // Use native Spirc `LoadContext` for Liked Songs, Spotify playlists, and albums
                // (even when `pick_random_first == true` or >50/>200 tracks exist) so Spotify's
                // server/Spirc resolves and shuffles the ENTIRE playlist with zero UI/RAM lag.
                let is_local_track = local_files::is_local_uri(&chosen_track.uri);
                let collection_ctx = if is_local_track {
                    None
                } else if is_liked_context {
                    liked_collection_uri(self.active_account_id.as_deref())
                } else {
                    context_uri.filter(|u| {
                        u.starts_with("spotify:playlist:") || u.starts_with("spotify:album:")
                    })
                };

                if let Some(ref mut engine) = self.local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::SetRepeat(self.repeat_wanted));
                    let cmd = if let Some(ref ctx_uri) = collection_ctx
                        && engine.has_spirc()
                    {
                        PlaybackCommand::LoadContext {
                            context_uri: ctx_uri.clone(),
                            offset_uri: start_uri.clone(),
                            start_ms: 0,
                            shuffle,
                        }
                    } else {
                        // Upstream Spotifast `local_load`: load ordered tracks straight at the
                        // chosen URI so librespot plays the exact selected song, then immediately
                        // calls `spirc.shuffle(true)` when `shuffle` is enabled.
                        PlaybackCommand::LoadTracks {
                            uris: active_uris.clone(),
                            start_index: active_start_index,
                            start_ms: 0,
                            shuffle,
                        }
                    };
                    match engine.execute_command(cmd) {
                        Ok(_) => {
                            played_locally = true;
                            log_server::push_log(
                                "INFO",
                                &format!(
                                    "[LIVE] Playing locally on TV (tracks={} shuffle={} pick_random={}): {}",
                                    active_uris.len(),
                                    shuffle,
                                    pick_random_first,
                                    chosen_track.title
                                ),
                            );
                        }
                        Err(e) => {
                            log_server::push_log(
                                "WARN",
                                &format!("[LIVE] Local playback failed: {e}"),
                            );
                            status_hint = Some(format!("Ошибка ТВ-аудио: {e}"));
                        }
                    }
                }

                if !played_locally && let Ok(token) = (self.auth.fresh_web_token)() {
                    let remote_uris: Vec<String> = active_uris
                        .iter()
                        .filter(|u| !local_files::is_local_uri(u))
                        .cloned()
                        .collect();
                    let connect_res = if remote_uris.is_empty() {
                        Err(
                            "локальные треки нельзя отправить на удалённое устройство Connect"
                                .to_string(),
                        )
                    } else {
                        let remote_start = active_uris
                            .get(active_start_index)
                            .and_then(|sel| remote_uris.iter().position(|u| u == sel))
                            .unwrap_or(0);
                        self.rt.block_on(self.transport.connect_play_uris(
                            &token,
                            &remote_uris,
                            remote_start,
                        ))
                    };
                    match connect_res {
                        Ok(()) => {
                            status_hint = Some("Воспроизведение через Spotify Connect".into());
                        }
                        Err(e) => {
                            log_server::push_log(
                                "WARN",
                                &format!("[LIVE] Connect play fallback failed: {e}"),
                            );
                            status_hint = Some(
                                "Для звука на ТВ завершите шаг Playback в Настройки → Аккаунт"
                                    .into(),
                            );
                        }
                    }
                }

                let chosen_uri_for_like = chosen_track.uri.clone();
                let playing_ctx_for_snap = collection_ctx.clone();
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.queue_original_tracks = original_tracks;
                    s.queue_tracks = Arc::new(active_tracks_vec);
                    s.queue_index = active_start_index;
                    s.shuffle = shuffle;
                    s.playing_context_uri =
                        playing_ctx_for_snap.or_else(|| s.active_context_uri.clone());
                    if is_liked_context && !chosen_track.uri.is_empty() {
                        Arc::make_mut(&mut s.liked_uris).insert(chosen_track.uri.clone());
                    }
                    s.now_playing = Some(LiveNowPlaying {
                        uri: Some(chosen_track.uri),
                        title: chosen_track.title,
                        artist: chosen_track.artist,
                        album: chosen_track.album,
                        duration_ms: chosen_track.duration_ms.max(1000),
                        position_ms: 0,
                        is_playing: true,
                        local_audio_active: played_locally,
                        status_hint,
                        image_url: chosen_track.image_url,
                    });
                });
                if !is_liked_context {
                    spawn_check_liked(
                        chosen_uri_for_like,
                        &mut self.checked_liked_uris,
                        &self.auth.fresh_web_token,
                        &self.http,
                        &self.snapshot,
                        &self.on_change,
                        &self.rt,
                    );
                }
                self.last_published_pos_ms = u32::MAX;
            }
            LiveCommand::JumpToQueueIndex(idx) => {
                self.pending_session_restore = None;
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                self.crossfade_orch.completed_uri = None;
                self.crossfade_orch.track_seen_at = None;
                self.last_published_pos_ms = u32::MAX;
                let engine_cur_uri = self
                    .local_engine
                    .as_ref()
                    .and_then(|e| e.state_snapshot().track_uri);
                let (skip_uris, reload_uris, reload_idx, cur_shuffle, chosen) = {
                    let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    if idx < snap.queue_tracks.len() {
                        let prev_idx = snap.queue_index.min(snap.queue_tracks.len() - 1);
                        if idx == prev_idx {
                            if let Some(ref mut np) = snap.now_playing {
                                np.position_ms = 0;
                            }
                            if let Some(ref mut engine) = self.local_engine
                                && engine.has_live_player()
                            {
                                let _ = engine.execute_command(PlaybackCommand::Seek(0));
                            }
                            SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                            if let Some(ref cb) = self.on_change {
                                cb();
                            }
                            return;
                        }
                        let chosen = snap.queue_tracks[idx].clone();
                        // Exact Spotifast `play_queue_item` precondition: only issue
                        // `remove_next_track(0, ...)` skips when our queue's current row
                        // matches the engine's live playing track.
                        let queue_in_sync = engine_cur_uri.as_deref()
                            == Some(snap.queue_tracks[prev_idx].uri.as_str());
                        let skip_uris = if idx > prev_idx && queue_in_sync {
                            Some(
                                snap.queue_tracks[prev_idx + 1..idx]
                                    .iter()
                                    .map(|t| t.uri.clone())
                                    .collect::<Vec<_>>(),
                            )
                        } else {
                            None
                        };
                        let cur_shuffle = snap.shuffle;
                        let (reload_uris, reload_idx, cur_shuffle) = {
                            self.queue_shuffle_pending = None;
                            self.shuffle_wanted = cur_shuffle;
                            self.shuffle_set_at = Some(Instant::now());
                            let base_list = if !snap.queue_original_tracks.is_empty() {
                                &snap.queue_original_tracks
                            } else {
                                &snap.queue_tracks
                            };
                            let uris: Vec<String> =
                                base_list.iter().map(|t| t.uri.clone()).collect();
                            let r_idx = uris.iter().position(|u| u == &chosen.uri).unwrap_or(0);
                            (uris, r_idx, cur_shuffle)
                        };
                        snap.queue_index = idx;
                        snap.now_playing = Some(LiveNowPlaying {
                            uri: Some(chosen.uri.clone()),
                            title: chosen.title.clone(),
                            artist: chosen.artist.clone(),
                            album: chosen.album.clone(),
                            image_url: chosen.image_url.clone(),
                            duration_ms: chosen.duration_ms.max(1_000),
                            position_ms: 0,
                            is_playing: true,
                            local_audio_active: self.local_engine.is_some(),
                            status_hint: None,
                        });
                        (
                            skip_uris,
                            reload_uris,
                            reload_idx,
                            cur_shuffle,
                            Some(chosen),
                        )
                    } else {
                        (None, Vec::new(), 0, false, None)
                    }
                };
                if let Some(chosen) = chosen {
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    if let Some(ref cb) = self.on_change {
                        cb();
                    }
                    if let Some(ref mut engine) = self.local_engine {
                        if let Some(skip_uris) = skip_uris
                            && engine.has_spirc()
                        {
                            // Upstream Spotifast `play_queue_item`: drop skipped rows via
                            // `remove_next_track` and advance once, keeping context & shuffle.
                            let _ = engine
                                .execute_command(PlaybackCommand::PlayQueueItem { skip_uris });
                        } else if !reload_uris.is_empty() {
                            let _ = engine.execute_command(PlaybackCommand::LoadTracks {
                                uris: reload_uris,
                                start_index: reload_idx,
                                start_ms: 0,
                                shuffle: cur_shuffle,
                            });
                        }
                    }
                    spawn_check_liked(
                        chosen.uri,
                        &mut self.checked_liked_uris,
                        &self.auth.fresh_web_token,
                        &self.http,
                        &self.snapshot,
                        &self.on_change,
                        &self.rt,
                    );
                }
            }
            LiveCommand::Play => {
                if let Some(restored) = self.pending_session_restore.take() {
                    if self.local_engine.is_none()
                        && let Some(creds) = (self.auth.playback_credentials)()
                    {
                        let initial_eq = self.snapshot.lock().unwrap_or_else(|e| e.into_inner()).eq;
                        self.local_engine = self.rt.block_on(try_start_local_engine(
                            creds,
                            &self.cache_dir,
                            initial_eq,
                            self.playback_settings.audio_cache_quota_mb,
                            Arc::clone(&self.audio_cache_manager),
                            self.on_change.clone(),
                            &self.auth.on_playback_connected,
                        ));
                        if let Some(ref mut eng) = self.local_engine {
                            let _ = eng.execute_command(PlaybackCommand::SetRepeat(
                                self.playback_settings.repeat_enum(),
                            ));
                            let _ = eng.execute_command(PlaybackCommand::SetShuffle(
                                self.playback_settings.shuffle,
                            ));
                        }
                    }
                    let start_ms = restored
                        .now_playing
                        .as_ref()
                        .map(|n| n.position_ms)
                        .unwrap_or(0);
                    let start_uri = restored.now_playing.as_ref().and_then(|n| n.uri.clone());
                    let uris: Vec<String> = if !restored.queue_tracks.is_empty() {
                        restored
                            .queue_tracks
                            .iter()
                            .map(|t| t.uri.clone())
                            .collect()
                    } else {
                        start_uri.clone().into_iter().collect()
                    };
                    let start_idx = start_uri
                        .as_deref()
                        .and_then(|u| uris.iter().position(|x| x == u))
                        .unwrap_or_else(|| restored.queue_index.min(uris.len().saturating_sub(1)));
                    let mut resumed_locally = false;
                    if let Some(ref mut engine) = self.local_engine
                        && engine.has_live_player()
                        && !uris.is_empty()
                    {
                        let collection_ctx = if restored.is_liked_context && engine.has_spirc() {
                            liked_collection_uri(self.active_account_id.as_deref())
                        } else {
                            None
                        };
                        let cmd = if let Some(ctx_uri) = collection_ctx {
                            PlaybackCommand::LoadContext {
                                context_uri: ctx_uri,
                                offset_uri: start_uri.clone(),
                                start_ms,
                                shuffle: self.playback_settings.shuffle,
                            }
                        } else {
                            PlaybackCommand::LoadTracks {
                                uris,
                                start_index: start_idx,
                                start_ms,
                                shuffle: self.playback_settings.shuffle,
                            }
                        };
                        resumed_locally = engine.execute_command(cmd).is_ok();
                        self.last_published_pos_ms = u32::MAX;
                        log_server::push_log(
                            "INFO",
                            &format!(
                                "[SESSION] Resumed restored session (ok={resumed_locally} pos={start_ms}ms idx={start_idx})"
                            ),
                        );
                    }
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        if let Some(ref mut np) = s.now_playing {
                            np.is_playing = resumed_locally;
                            np.local_audio_active = resumed_locally;
                        }
                    });
                } else {
                    if let Some(ref mut engine) = self.local_engine
                        && engine.has_live_player()
                    {
                        let _ = engine.execute_command(PlaybackCommand::Play);
                    } else if let Ok(token) = (self.auth.fresh_web_token)() {
                        let _ = self
                            .rt
                            .block_on(self.transport.put_empty(&token, "/me/player/play"));
                    }
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        if let Some(ref mut np) = s.now_playing {
                            np.is_playing = true;
                        }
                    });
                }
            }
            LiveCommand::Pause => {
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                if let Some(ref mut engine) = self.local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::Pause);
                } else if let Ok(token) = (self.auth.fresh_web_token)() {
                    let _ = self
                        .rt
                        .block_on(self.transport.put_empty(&token, "/me/player/pause"));
                }
                let live_pos = self
                    .local_engine
                    .as_ref()
                    .filter(|e| e.has_live_player())
                    .map(|e| e.effective_position_ms(Instant::now()));
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    if let Some(ref mut np) = s.now_playing {
                        np.is_playing = false;
                        if let Some(p) = live_pos {
                            np.position_ms = p;
                        }
                    }
                });
                if let Some(sess) = build_persisted_session_from_snapshot(
                    &self.snapshot,
                    self.active_account_id.as_deref(),
                    self.playback_is_liked_context,
                    live_pos,
                ) {
                    self.last_session_save_at = Instant::now();
                    let dir_bg = self.eq_config_dir.clone();
                    self.rt.spawn_blocking(move || {
                        save_persisted_playback_session(&dir_bg, &sess);
                    });
                }
            }
            LiveCommand::TogglePlayPause => {
                let currently_playing = self
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .now_playing
                    .as_ref()
                    .is_some_and(|np| np.is_playing);
                if !currently_playing && self.pending_session_restore.is_some() {
                    self.pending_cmds.push_front(LiveCommand::Play);
                    return;
                }
                if currently_playing {
                    crate::platform::webos::audio::cancel_crossfade();
                    self.crossfade_orch.capture_state = None;
                    self.crossfade_orch.handoff_pending = None;
                }

                if let Some(ref mut engine) = self.local_engine
                    && engine.has_live_player()
                {
                    let cmd = if currently_playing {
                        PlaybackCommand::Pause
                    } else {
                        PlaybackCommand::Play
                    };
                    let _ = engine.execute_command(cmd);
                } else if let Ok(token) = (self.auth.fresh_web_token)() {
                    let path = if currently_playing {
                        "/me/player/pause"
                    } else {
                        "/me/player/play"
                    };
                    let _ = self.rt.block_on(self.transport.put_empty(&token, path));
                }

                let live_pos = if currently_playing {
                    self.local_engine
                        .as_ref()
                        .filter(|e| e.has_live_player())
                        .map(|e| e.effective_position_ms(Instant::now()))
                } else {
                    None
                };
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    if let Some(ref mut np) = s.now_playing {
                        np.is_playing = !currently_playing;
                        if let Some(p) = live_pos {
                            np.position_ms = p;
                        }
                    }
                });
                if currently_playing
                    && let Some(sess) = build_persisted_session_from_snapshot(
                        &self.snapshot,
                        self.active_account_id.as_deref(),
                        self.playback_is_liked_context,
                        live_pos,
                    )
                {
                    self.last_session_save_at = Instant::now();
                    let dir_bg = self.eq_config_dir.clone();
                    self.rt.spawn_blocking(move || {
                        save_persisted_playback_session(&dir_bg, &sess);
                    });
                }
            }
            LiveCommand::NextTrack => {
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                self.crossfade_orch.completed_uri = None;
                self.crossfade_orch.track_seen_at = None;
                if self
                    .last_track_switch
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(350))
                {
                    return;
                }
                self.last_track_switch = Some(Instant::now());
                if let Some(mut restored) = self.pending_session_restore.take() {
                    if !restored.queue_tracks.is_empty() {
                        let next_idx = (restored.queue_index + 1) % restored.queue_tracks.len();
                        restored.queue_index = next_idx;
                        if let Some(tr) = restored.queue_tracks.get(next_idx).cloned() {
                            restored.now_playing = Some(PersistedNowPlaying {
                                uri: Some(tr.uri.clone()),
                                title: tr.title.clone(),
                                artist: tr.artist.clone(),
                                album: tr.album.clone(),
                                duration_ms: tr.duration_ms.max(1000),
                                position_ms: 0,
                                image_url: tr.image_url.clone(),
                            });
                            update_snapshot(&self.snapshot, &self.on_change, |s| {
                                s.queue_index = next_idx;
                                s.now_playing = Some(LiveNowPlaying {
                                    uri: Some(tr.uri),
                                    title: tr.title,
                                    artist: tr.artist,
                                    album: tr.album,
                                    duration_ms: tr.duration_ms.max(1000),
                                    position_ms: 0,
                                    is_playing: true,
                                    local_audio_active: false,
                                    status_hint: None,
                                    image_url: tr.image_url,
                                });
                            });
                        }
                    }
                    self.pending_session_restore = Some(restored);
                    self.pending_cmds.push_front(LiveCommand::Play);
                    return;
                }
                let spirc_active = self.local_engine.as_ref().is_some_and(|e| e.has_spirc());
                if let Some(ref mut engine) = self.local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::Next);
                } else if let Ok(token) = (self.auth.fresh_web_token)() {
                    let _ = self
                        .rt
                        .block_on(self.transport.post_empty(&token, "/me/player/next"));
                }
                if !spirc_active {
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        if !s.queue_tracks.is_empty() {
                            s.queue_index = (s.queue_index + 1) % s.queue_tracks.len();
                            if let Some(tr) = s.queue_tracks.get(s.queue_index).cloned() {
                                s.now_playing = Some(LiveNowPlaying {
                                    uri: Some(tr.uri),
                                    title: tr.title,
                                    artist: tr.artist,
                                    album: tr.album,
                                    duration_ms: tr.duration_ms.max(1000),
                                    position_ms: 0,
                                    is_playing: true,
                                    local_audio_active: self
                                        .local_engine
                                        .as_ref()
                                        .is_some_and(|e| e.has_live_player()),
                                    status_hint: None,
                                    image_url: tr.image_url,
                                });
                            }
                        }
                    });
                }
                self.last_published_pos_ms = u32::MAX;
            }
            LiveCommand::PrevTrack => {
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                self.crossfade_orch.completed_uri = None;
                self.crossfade_orch.track_seen_at = None;
                if self
                    .last_track_switch
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(350))
                {
                    return;
                }
                self.last_track_switch = Some(Instant::now());
                if let Some(mut restored) = self.pending_session_restore.take() {
                    let cur_pos = restored
                        .now_playing
                        .as_ref()
                        .map(|n| n.position_ms)
                        .unwrap_or(0);
                    if cur_pos > 3_000 {
                        if let Some(ref mut np) = restored.now_playing {
                            np.position_ms = 0;
                        }
                        update_snapshot(&self.snapshot, &self.on_change, |s| {
                            if let Some(ref mut np) = s.now_playing {
                                np.position_ms = 0;
                            }
                        });
                    } else if !restored.queue_tracks.is_empty() {
                        let len = restored.queue_tracks.len();
                        let prev_idx = (restored.queue_index + len - 1) % len;
                        restored.queue_index = prev_idx;
                        if let Some(tr) = restored.queue_tracks.get(prev_idx).cloned() {
                            restored.now_playing = Some(PersistedNowPlaying {
                                uri: Some(tr.uri.clone()),
                                title: tr.title.clone(),
                                artist: tr.artist.clone(),
                                album: tr.album.clone(),
                                duration_ms: tr.duration_ms.max(1000),
                                position_ms: 0,
                                image_url: tr.image_url.clone(),
                            });
                            update_snapshot(&self.snapshot, &self.on_change, |s| {
                                s.queue_index = prev_idx;
                                s.now_playing = Some(LiveNowPlaying {
                                    uri: Some(tr.uri),
                                    title: tr.title,
                                    artist: tr.artist,
                                    album: tr.album,
                                    duration_ms: tr.duration_ms.max(1000),
                                    position_ms: 0,
                                    is_playing: true,
                                    local_audio_active: false,
                                    status_hint: None,
                                    image_url: tr.image_url,
                                });
                            });
                        }
                    }
                    self.pending_session_restore = Some(restored);
                    self.pending_cmds.push_front(LiveCommand::Play);
                    return;
                }
                // Match upstream Spotifast (`PREVIOUS_RESTART_MS = 3_000`):
                // past 3 seconds, restart the current track; within the first 3 seconds,
                // step back to the previous track.
                const PREVIOUS_RESTART_MS: u32 = 3_000;
                let current_pos_ms = if let Some(ref engine) = self.local_engine
                    && engine.has_live_player()
                {
                    engine.effective_position_ms(Instant::now())
                } else {
                    self.snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .now_playing
                        .as_ref()
                        .map(|np| np.position_ms)
                        .unwrap_or(0)
                };
                if current_pos_ms > PREVIOUS_RESTART_MS {
                    if let Some(ref mut engine) = self.local_engine
                        && engine.has_live_player()
                    {
                        let _ = engine.execute_command(PlaybackCommand::Seek(0));
                    } else if let Ok(token) = (self.auth.fresh_web_token)() {
                        let _ = self.rt.block_on(
                            self.transport
                                .put_empty(&token, "/me/player/seek?position_ms=0"),
                        );
                    }
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        if let Some(ref mut np) = s.now_playing {
                            np.position_ms = 0;
                        }
                    });
                } else {
                    let spirc_active = self.local_engine.as_ref().is_some_and(|e| e.has_spirc());
                    if let Some(ref mut engine) = self.local_engine
                        && engine.has_live_player()
                    {
                        let _ = engine.execute_command(PlaybackCommand::Previous);
                    } else if let Ok(token) = (self.auth.fresh_web_token)() {
                        let _ = self
                            .rt
                            .block_on(self.transport.post_empty(&token, "/me/player/previous"));
                    }
                    if !spirc_active {
                        update_snapshot(&self.snapshot, &self.on_change, |s| {
                            if !s.queue_tracks.is_empty() {
                                s.queue_index = (s.queue_index + s.queue_tracks.len() - 1)
                                    % s.queue_tracks.len();
                                if let Some(tr) = s.queue_tracks.get(s.queue_index).cloned() {
                                    s.now_playing = Some(LiveNowPlaying {
                                        uri: Some(tr.uri),
                                        title: tr.title,
                                        artist: tr.artist,
                                        album: tr.album,
                                        duration_ms: tr.duration_ms.max(1000),
                                        position_ms: 0,
                                        is_playing: true,
                                        local_audio_active: self
                                            .local_engine
                                            .as_ref()
                                            .is_some_and(|e| e.has_live_player()),
                                        status_hint: None,
                                        image_url: tr.image_url,
                                    });
                                }
                            }
                        });
                    }
                    self.last_published_pos_ms = u32::MAX;
                }
            }
            LiveCommand::SeekToMs(initial_ms) => {
                self.last_published_pos_ms = u32::MAX;
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                self.crossfade_orch.completed_uri = None;
                self.crossfade_orch.track_seen_at = None;
                let (cur_pos, max_dur) = self
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .now_playing
                    .as_ref()
                    .map(|np| (np.position_ms as i64, np.duration_ms as i64))
                    .unwrap_or((initial_ms as i64, u32::MAX as i64));
                let mut acc = (initial_ms as i64).clamp(0, max_dur.max(0));
                let _ = cur_pos;
                while let Ok(extra) = self.cmd_rx.try_recv() {
                    match extra {
                        LiveCommand::SeekToMs(ms) => {
                            acc = (ms as i64).clamp(0, max_dur.max(0));
                        }
                        LiveCommand::SeekRelativeMs(d) => {
                            acc = (acc + d).clamp(0, max_dur.max(0));
                        }
                        other => {
                            self.pending_cmds.push_back(other);
                            break;
                        }
                    }
                }
                let target_ms = acc as u32;

                if let Some(ref mut restored) = self.pending_session_restore {
                    if let Some(ref mut np) = restored.now_playing {
                        np.position_ms = target_ms;
                    }
                } else if let Some(ref mut engine) = self.local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::Seek(target_ms));
                } else if let Ok(token) = (self.auth.fresh_web_token)() {
                    let _ = self.rt.block_on(
                        self.transport
                            .put_empty(&token, &format!("/me/player/seek?position_ms={target_ms}")),
                    );
                }

                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    if let Some(ref mut np) = s.now_playing {
                        np.position_ms = target_ms;
                    }
                });
                if let Some(sess) = build_persisted_session_from_snapshot(
                    &self.snapshot,
                    self.active_account_id.as_deref(),
                    self.playback_is_liked_context,
                    Some(target_ms),
                ) {
                    self.last_session_save_at = Instant::now();
                    self.last_session_saved_pos_ms = target_ms;
                    let dir_bg = self.eq_config_dir.clone();
                    self.rt.spawn_blocking(move || {
                        save_persisted_playback_session(&dir_bg, &sess);
                    });
                }
            }
            LiveCommand::SeekRelativeMs(delta) => {
                self.last_published_pos_ms = u32::MAX;
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                self.crossfade_orch.completed_uri = None;
                self.crossfade_orch.track_seen_at = None;
                let (cur_pos, max_dur) = self
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .now_playing
                    .as_ref()
                    .map(|np| (np.position_ms as i64, np.duration_ms as i64))
                    .unwrap_or((0, u32::MAX as i64));
                let mut acc = (cur_pos + delta).clamp(0, max_dur.max(0));
                while let Ok(extra) = self.cmd_rx.try_recv() {
                    match extra {
                        LiveCommand::SeekRelativeMs(d) => {
                            acc = (acc + d).clamp(0, max_dur.max(0));
                        }
                        LiveCommand::SeekToMs(ms) => {
                            acc = (ms as i64).clamp(0, max_dur.max(0));
                        }
                        other => {
                            self.pending_cmds.push_back(other);
                            break;
                        }
                    }
                }
                let target_ms = acc as u32;

                if let Some(ref mut restored) = self.pending_session_restore {
                    if let Some(ref mut np) = restored.now_playing {
                        np.position_ms = target_ms;
                    }
                } else if let Some(ref mut engine) = self.local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::Seek(target_ms));
                } else if let Ok(token) = (self.auth.fresh_web_token)() {
                    let _ = self.rt.block_on(
                        self.transport
                            .put_empty(&token, &format!("/me/player/seek?position_ms={target_ms}")),
                    );
                }

                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    if let Some(ref mut np) = s.now_playing {
                        np.position_ms = target_ms;
                    }
                });
                if let Some(sess) = build_persisted_session_from_snapshot(
                    &self.snapshot,
                    self.active_account_id.as_deref(),
                    self.playback_is_liked_context,
                    Some(target_ms),
                ) {
                    self.last_session_save_at = Instant::now();
                    self.last_session_saved_pos_ms = target_ms;
                    let dir_bg = self.eq_config_dir.clone();
                    self.rt.spawn_blocking(move || {
                        save_persisted_playback_session(&dir_bg, &sess);
                    });
                }
            }
            LiveCommand::SetShuffle(enabled) => {
                self.shuffle_wanted = enabled;
                self.shuffle_set_at = Some(Instant::now());
                self.queue_shuffle_pending = {
                    let g = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    let cur_uri = g.now_playing.as_ref().and_then(|np| np.uri.clone());
                    let cur_idx = cur_uri
                        .as_deref()
                        .and_then(|u| g.queue_tracks.iter().position(|t| t.uri == u))
                        .unwrap_or(g.queue_index);
                    let context_uris: Vec<String> = g
                        .queue_tracks
                        .iter()
                        .skip(cur_idx.saturating_add(1))
                        .map(|t| t.uri.clone())
                        .collect();
                    if context_uris.len() > 1 && context_uris.iter().any(|u| u != &context_uris[0])
                    {
                        Some(QueueShufflePending {
                            current_uri: cur_uri,
                            context_uris,
                            at: Instant::now(),
                        })
                    } else {
                        None
                    }
                };
                self.playback_settings.shuffle = enabled;
                self.last_published_shuffle = enabled;
                if let Some(ref mut engine) = self.local_engine {
                    let _ = engine.execute_command(PlaybackCommand::SetShuffle(enabled));
                }
                if !self
                    .local_engine
                    .as_ref()
                    .is_some_and(|e| e.has_live_player())
                    && let Ok(token) = (self.auth.fresh_web_token)()
                {
                    let _ = self.rt.block_on(
                        self.transport
                            .put_empty(&token, &format!("/me/player/shuffle?state={enabled}")),
                    );
                }
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.shuffle = enabled;
                    if !enabled && !s.queue_original_tracks.is_empty() {
                        let cur_uri = s.now_playing.as_ref().and_then(|np| np.uri.as_deref());
                        let new_idx = cur_uri
                            .and_then(|u| s.queue_original_tracks.iter().position(|t| t.uri == u))
                            .unwrap_or(0);
                        s.queue_tracks = Arc::clone(&s.queue_original_tracks);
                        s.queue_index = new_idx;
                    }
                });
                let dir_bg = self.eq_config_dir.clone();
                let prefs_bg = self.playback_settings;
                self.rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            LiveCommand::SetRepeat(mode) => {
                self.repeat_wanted = mode;
                self.repeat_set_at = Some(Instant::now());
                self.last_published_repeat = mode;
                self.playback_settings.set_repeat_enum(mode);
                if let Some(ref mut engine) = self.local_engine {
                    let _ = engine.execute_command(PlaybackCommand::SetRepeat(mode));
                }
                if !self
                    .local_engine
                    .as_ref()
                    .is_some_and(|e| e.has_live_player())
                    && let Ok(token) = (self.auth.fresh_web_token)()
                {
                    let state_str = match mode {
                        RepeatMode::Off => "off",
                        RepeatMode::Context => "context",
                        RepeatMode::Track => "track",
                    };
                    let _ = self.rt.block_on(
                        self.transport
                            .put_empty(&token, &format!("/me/player/repeat?state={state_str}")),
                    );
                }
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.repeat_mode = mode;
                });
                let dir_bg = self.eq_config_dir.clone();
                let prefs_bg = self.playback_settings;
                self.rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            LiveCommand::SetCrossfadeMs(ms) => {
                let clamped = ms.min(crate::platform::webos::audio::MAX_CROSSFADE_MS);
                self.playback_settings.crossfade_ms = clamped;
                crate::platform::webos::audio::set_crossfade_ms(clamped);
                if clamped == 0 {
                    crate::platform::webos::audio::cancel_crossfade();
                    self.crossfade_orch.capture_state = None;
                    self.crossfade_orch.handoff_pending = None;
                }
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.crossfade_ms = clamped;
                });
                let dir_bg = self.eq_config_dir.clone();
                let prefs_bg = self.playback_settings;
                self.rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            LiveCommand::SetCrossfadeCurve(curve) => {
                self.playback_settings.crossfade_curve = curve;
                crate::platform::webos::audio::set_crossfade_curve(curve);
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.crossfade_curve = curve;
                });
                let dir_bg = self.eq_config_dir.clone();
                let prefs_bg = self.playback_settings;
                self.rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            LiveCommand::SetCrossfadeSmartSilence(enabled) => {
                self.playback_settings.crossfade_smart_silence = enabled;
                crate::platform::webos::audio::set_crossfade_smart_silence(enabled);
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.crossfade_smart_silence = enabled;
                });
                let dir_bg = self.eq_config_dir.clone();
                let prefs_bg = self.playback_settings;
                self.rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            _ => {}
        }
    }
}
