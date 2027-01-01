//! Queue editing, playlist mutation, search, lyrics, storage, and settings command handlers.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use librespot_core::SpotifyUri;
use serde_json::Value;

use super::catalog_sync::*;
use super::covers::*;
use super::lyrics_providers::*;
use super::parsers::*;
use super::persistence::*;
use super::session_sync::*;
use super::transport::*;
use super::types::*;
use super::worker::WorkerCtx;
use super::*;
use crate::lyrics::Query as LyricsQuery;
use crate::platform::webos::local_files;
use crate::platform::webos::log_server;
use crate::platform::webos::paths as webos_paths;
use crate::platform::webos::player_engine::PlaybackCommand;
use crate::platform::webos::storage_cache;

impl WorkerCtx {
    pub(super) fn handle_misc_command(&mut self, cmd: LiveCommand) {
        match cmd {
            LiveCommand::ToggleSaveActiveContext => {
                let (kind, id, uri, was_saved) = {
                    let g = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        g.active_context_kind,
                        g.active_context_id.clone(),
                        g.active_context_uri.clone(),
                        g.active_context_saved,
                    )
                };
                if let (Some(kind), Some(id), Some(uri)) = (kind, id, uri)
                    && kind != LiveItemKind::LikedSongs
                    && let Ok(token) = (self.auth.fresh_web_token)()
                {
                    let res = match kind {
                        LiveItemKind::Artist => {
                            let path = format!("/me/following?type=artist&ids={id}");
                            if was_saved {
                                self.rt.block_on(self.transport.delete_empty(&token, &path))
                            } else {
                                self.rt.block_on(self.transport.put_empty(&token, &path))
                            }
                        }
                        _ => {
                            let path = format!("/me/library?uris={}", urlencoding::encode(&uri));
                            if was_saved {
                                self.rt.block_on(self.transport.delete_empty(&token, &path))
                            } else {
                                self.rt.block_on(self.transport.put_empty(&token, &path))
                            }
                        }
                    };
                    if res.is_ok() {
                        update_snapshot(&self.snapshot, &self.on_change, |s| {
                            s.active_context_saved = !was_saved;
                        });
                    }
                }
            }
            LiveCommand::ToggleLikeTrack { uri, track } => {
                let was_liked = self
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .liked_uris
                    .contains(&uri);
                if let Ok(token) = (self.auth.fresh_web_token)() {
                    let path = format!("/me/library?uris={}", urlencoding::encode(&uri));
                    let res = if was_liked {
                        self.rt.block_on(self.transport.delete_empty(&token, &path))
                    } else {
                        self.rt.block_on(self.transport.put_empty(&token, &path))
                    };
                    if res.is_ok() {
                        update_snapshot(&self.snapshot, &self.on_change, |s| {
                            if was_liked {
                                Arc::make_mut(&mut s.liked_uris).remove(&uri);
                                Arc::make_mut(&mut s.saved_tracks).retain(|t| t.uri != uri);
                                s.saved_tracks_total = s.saved_tracks_total.saturating_sub(1);
                            } else {
                                Arc::make_mut(&mut s.liked_uris).insert(uri.clone());
                                if let Some(tr) = track {
                                    Arc::make_mut(&mut s.saved_tracks).insert(0, tr);
                                    s.saved_tracks_total = s.saved_tracks_total.saturating_add(1);
                                }
                            }
                            if s.active_context_kind == Some(LiveItemKind::LikedSongs) {
                                s.active_tracks = Arc::clone(&s.saved_tracks);
                                s.active_list_subtitle = format!(
                                    "Ваша медиатека • {} треков",
                                    s.saved_tracks_total.max(s.saved_tracks.len())
                                );
                            }
                        });
                    }
                }
            }
            LiveCommand::OpenTrackRadio {
                track_uri,
                track_title,
                artist,
                image_url,
            } => {
                let load_gen = self.context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let Some(station_uri) = station_uri_for_track(&track_uri) else {
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        s.active_list_title = format!("Радио: {track_title}");
                        s.active_list_subtitle =
                            "Радио недоступно для локального трека".to_string();
                        s.loading = false;
                    });
                    return;
                };
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.active_context_kind = Some(LiveItemKind::Playlist);
                    s.active_context_id = None;
                    s.active_context_uri = Some(station_uri.clone());
                    s.active_context_image_url = image_url.clone();
                    s.active_context_saved = false;
                    s.active_list_title = format!("Радио: {track_title}");
                    s.active_list_subtitle = format!("По треку · {artist} • Загрузка...");
                    s.active_tracks = Arc::new(Vec::new());
                    s.loading = true;
                });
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
                        let _ = eng.execute_command(PlaybackCommand::SetRepeat(self.repeat_wanted));
                        let _ =
                            eng.execute_command(PlaybackCommand::SetShuffle(self.shuffle_wanted));
                    }
                }
                let session_owned = self
                    .local_engine
                    .as_ref()
                    .and_then(|e| e.session())
                    .cloned();
                let snap_c = Arc::clone(&self.snapshot);
                let cb_c = self.on_change.clone();
                let gen_c = Arc::clone(&self.context_load_gen);
                let title_c = track_title;
                let artist_c = artist;
                let img_c = image_url;
                self.rt.spawn(async move {
                    let Some(sess) = session_owned else {
                        if gen_c.load(Ordering::Acquire) == load_gen {
                            update_snapshot(&snap_c, &cb_c, |s| {
                                s.active_list_subtitle =
                                    "Войдите в Playback для запуска радио по треку".to_string();
                                s.loading = false;
                            });
                        }
                        return;
                    };
                    match fetch_track_radio_via_session(&sess, &station_uri).await {
                        Ok(tracks) => {
                            let n = tracks.len();
                            let cover =
                                img_c.or_else(|| tracks.first().and_then(|t| t.image_url.clone()));
                            let tracks_arc = Arc::new(tracks);
                            if gen_c.load(Ordering::Acquire) == load_gen {
                                update_snapshot(&snap_c, &cb_c, |s| {
                                    s.active_list_title = format!("Радио: {title_c}");
                                    s.active_list_subtitle =
                                        format!("По треку · {artist_c} • {n} треков");
                                    s.active_context_image_url = cover;
                                    s.active_tracks = tracks_arc;
                                    s.loading = false;
                                });
                            }
                        }
                        Err(e) => {
                            if gen_c.load(Ordering::Acquire) == load_gen {
                                update_snapshot(&snap_c, &cb_c, |s| {
                                    s.active_list_subtitle = format!("Ошибка радио: {e}");
                                    s.loading = false;
                                });
                            }
                        }
                    }
                });
            }
            LiveCommand::AddToQueue { track } => {
                let mut queued = false;
                if let Some(ref mut engine) = self.local_engine
                    && engine.has_live_player()
                    && engine
                        .execute_command(PlaybackCommand::AddToQueue(track.uri.clone()))
                        .is_ok()
                {
                    queued = true;
                }
                if !queued && let Ok(token) = (self.auth.fresh_web_token)() {
                    let path = format!("/me/player/queue?uri={}", urlencoding::encode(&track.uri));
                    if self
                        .rt
                        .block_on(self.transport.post_empty(&token, &path))
                        .is_ok()
                    {
                        queued = true;
                    }
                }
                if queued {
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        let insert_at = (s.queue_index + 1).min(s.queue_tracks.len());
                        Arc::make_mut(&mut s.queue_tracks).insert(insert_at, track);
                    });
                }
            }
            LiveCommand::RemoveFromQueue { index } => {
                let removed = {
                    let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    let cur = snap
                        .queue_index
                        .min(snap.queue_tracks.len().saturating_sub(1));
                    if index > cur && index < snap.queue_tracks.len() {
                        let rel_idx = index - (cur + 1);
                        let tr = Arc::make_mut(&mut snap.queue_tracks).remove(index);
                        Some((rel_idx, tr.uri))
                    } else {
                        None
                    }
                };
                if let Some((rel_idx, uri)) = removed {
                    if rel_idx == 0 {
                        crate::platform::webos::audio::cancel_crossfade();
                        self.crossfade_orch.capture_state = None;
                        self.crossfade_orch.handoff_pending = None;
                    }
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    if let Some(ref cb) = self.on_change {
                        cb();
                    }
                    if let Some(ref mut engine) = self.local_engine
                        && engine.has_spirc()
                    {
                        let _ = engine.execute_command(PlaybackCommand::RemoveNextTrack {
                            index: rel_idx,
                            uri,
                        });
                    }
                }
            }
            LiveCommand::MoveQueueItem {
                from_index,
                to_index,
            } => {
                let reorder = {
                    let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    let cur = snap
                        .queue_index
                        .min(snap.queue_tracks.len().saturating_sub(1));
                    let len = snap.queue_tracks.len();
                    if from_index > cur
                        && to_index > cur
                        && from_index < len
                        && to_index < len
                        && from_index != to_index
                    {
                        let prefix_end = from_index.max(to_index);
                        let remove_uris: Vec<String> = snap.queue_tracks[cur + 1..=prefix_end]
                            .iter()
                            .map(|t| t.uri.clone())
                            .collect();
                        let q = Arc::make_mut(&mut snap.queue_tracks);
                        let item = q.remove(from_index);
                        q.insert(to_index, item);
                        let readd_uris: Vec<String> = q[cur + 1..=prefix_end]
                            .iter()
                            .map(|t| t.uri.clone())
                            .collect();
                        let touches_next = from_index == cur + 1 || to_index == cur + 1;
                        Some((remove_uris, readd_uris, touches_next))
                    } else {
                        None
                    }
                };
                if let Some((remove_uris, readd_uris, touches_next)) = reorder {
                    if touches_next {
                        crate::platform::webos::audio::cancel_crossfade();
                        self.crossfade_orch.capture_state = None;
                        self.crossfade_orch.handoff_pending = None;
                    }
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    if let Some(ref cb) = self.on_change {
                        cb();
                    }
                    if let Some(ref mut engine) = self.local_engine
                        && engine.has_spirc()
                    {
                        let _ = engine.execute_command(PlaybackCommand::ReorderUpcomingQueue {
                            remove_uris,
                            readd_uris,
                        });
                    }
                }
            }
            LiveCommand::ClearUpcomingQueue => {
                let cleared = {
                    let mut snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    let keep = (snap.queue_index + 1).min(snap.queue_tracks.len());
                    if keep < snap.queue_tracks.len() {
                        Arc::make_mut(&mut snap.queue_tracks).truncate(keep);
                        true
                    } else {
                        false
                    }
                };
                if cleared {
                    crate::platform::webos::audio::cancel_crossfade();
                    self.crossfade_orch.capture_state = None;
                    self.crossfade_orch.handoff_pending = None;
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    if let Some(ref cb) = self.on_change {
                        cb();
                    }
                    if let Some(ref mut engine) = self.local_engine
                        && engine.has_spirc()
                    {
                        let _ = engine.execute_command(PlaybackCommand::ClearQueue);
                    }
                }
            }
            LiveCommand::AddTrackToPlaylist {
                playlist_id,
                playlist_title,
                track_uri,
            } => {
                if let Ok(token) = (self.auth.fresh_web_token)() {
                    let url = format!("{SPOTIFY_API_BASE}/playlists/{playlist_id}/tracks");
                    let body = serde_json::json!({ "uris": [track_uri] });
                    let http_c = self.http.clone();
                    let pl_id_c = playlist_id.clone();
                    let cache_c = Arc::clone(&self.tracklist_cache);
                    self.rt.spawn(async move {
                        let resp = http_c
                            .post(&url)
                            .bearer_auth(&token)
                            .json(&body)
                            .send()
                            .await;
                        match resp {
                            Ok(r) if r.status().is_success() => {
                                cache_c
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .invalidate(&format!("playlist:{pl_id_c}"));
                                log_server::push_log(
                                    "INFO",
                                    &format!(
                                        "[PLAYLIST] Added track to {playlist_title} ({pl_id_c})"
                                    ),
                                );
                            }
                            Ok(r) => {
                                log_server::push_log(
                                    "WARN",
                                    &format!(
                                        "[PLAYLIST] Add track failed HTTP {} for {pl_id_c}",
                                        r.status()
                                    ),
                                );
                            }
                            Err(e) => {
                                log_server::push_log(
                                    "WARN",
                                    &format!("[PLAYLIST] Add track network error: {e}"),
                                );
                            }
                        }
                    });
                }
            }
            LiveCommand::RemoveTrackFromPlaylist {
                playlist_id,
                track_uri,
                is_liked,
            } => {
                if is_liked {
                    if let Ok(token) = (self.auth.fresh_web_token)() {
                        let path = format!("/me/library?uris={}", urlencoding::encode(&track_uri));
                        if self
                            .rt
                            .block_on(self.transport.delete_empty(&token, &path))
                            .is_ok()
                        {
                            update_snapshot(&self.snapshot, &self.on_change, |s| {
                                Arc::make_mut(&mut s.liked_uris).remove(&track_uri);
                                Arc::make_mut(&mut s.saved_tracks).retain(|t| t.uri != track_uri);
                                s.saved_tracks_total = s.saved_tracks_total.saturating_sub(1);
                                if s.active_context_kind == Some(LiveItemKind::LikedSongs) {
                                    s.active_tracks = Arc::clone(&s.saved_tracks);
                                    s.active_list_subtitle = format!(
                                        "Ваша медиатека • {} треков",
                                        s.saved_tracks_total.max(s.saved_tracks.len())
                                    );
                                }
                            });
                        }
                    }
                } else if let Some(pl_id) = playlist_id
                    && let Ok(token) = (self.auth.fresh_web_token)()
                {
                    let url = format!("{SPOTIFY_API_BASE}/playlists/{pl_id}/tracks");
                    let body = serde_json::json!({ "tracks": [{ "uri": track_uri }] });
                    let http_c = self.http.clone();
                    let snap_c = Arc::clone(&self.snapshot);
                    let cb_c = self.on_change.clone();
                    let cache_c = Arc::clone(&self.tracklist_cache);
                    self.rt.spawn(async move {
                        let resp = http_c
                            .delete(&url)
                            .bearer_auth(&token)
                            .json(&body)
                            .send()
                            .await;
                        if let Ok(r) = resp
                            && r.status().is_success()
                        {
                            cache_c
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .invalidate(&format!("playlist:{pl_id}"));
                            update_snapshot(&snap_c, &cb_c, |s| {
                                if s.active_context_id.as_deref() == Some(pl_id.as_str()) {
                                    Arc::make_mut(&mut s.active_tracks)
                                        .retain(|t| t.uri != track_uri);
                                }
                            });
                        }
                    });
                }
            }
            LiveCommand::OpenTrackAlbum {
                track_uri,
                fallback_album,
            } => {
                let load_gen = self.context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.active_context_kind = Some(LiveItemKind::Album);
                    s.active_list_title = if fallback_album.is_empty() {
                        "Альбом".to_string()
                    } else {
                        fallback_album.clone()
                    };
                    s.active_list_subtitle = "Загрузка альбома...".to_string();
                    s.active_tracks = Arc::new(Vec::new());
                    s.loading = true;
                });
                let session_owned = self
                    .local_engine
                    .as_ref()
                    .and_then(|e| e.session())
                    .cloned();
                let auth_fn = Arc::clone(&self.auth.fresh_web_token);
                let http_c = self.http.clone();
                let snap_c = Arc::clone(&self.snapshot);
                let cb_c = self.on_change.clone();
                let cache_c = Arc::clone(&self.tracklist_cache);
                let gen_c = Arc::clone(&self.context_load_gen);
                self.rt.spawn(async move {
                    let mut album_info: Option<(String, String, String, Option<String>)> = None;
                    if let Some(ref sess) = session_owned
                        && let Ok(parsed) = SpotifyUri::from_uri(&track_uri)
                        && let Ok(tr) =
                            <librespot_metadata::Track as librespot_metadata::Metadata>::get(
                                sess, &parsed,
                            )
                            .await
                    {
                        let alb_uri = tr.album.id.to_uri();
                        if let Some(alb_id) = alb_uri.strip_prefix("spotify:album:") {
                            let img = tr
                                .album
                                .covers
                                .0
                                .first()
                                .map(|c| format!("https://i.scdn.co/image/{}", c.id));
                            album_info =
                                Some((alb_id.to_string(), alb_uri, tr.album.name.clone(), img));
                        }
                    }
                    if album_info.is_none()
                        && let Some(tid) = track_uri.strip_prefix("spotify:track:")
                        && let Ok(token) = (auth_fn)()
                    {
                        let mut bg_t = QuotaTransport::new(http_c.clone());
                        if let Ok(v) = bg_t.get_json(&token, &format!("/tracks/{tid}")).await
                            && let Some(alb) = v.get("album")
                            && let Some(id) = alb.get("id").and_then(Value::as_str)
                        {
                            let uri = alb
                                .get("uri")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("spotify:album:{id}"));
                            let name = alb
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or(&fallback_album)
                                .to_string();
                            let img = alb
                                .pointer("/images/0/url")
                                .and_then(Value::as_str)
                                .and_then(normalize_spotify_image_url);
                            album_info = Some((id.to_string(), uri, name, img));
                        }
                    }
                    let Some((alb_id, alb_uri, alb_name, alb_img)) = album_info else {
                        if gen_c.load(Ordering::Acquire) == load_gen {
                            update_snapshot(&snap_c, &cb_c, |s| {
                                s.active_list_subtitle = "Не удалось открыть альбом".to_string();
                                s.loading = false;
                            });
                        }
                        return;
                    };
                    let res = match (auth_fn)() {
                        Ok(token) => {
                            let mut bg_t = QuotaTransport::new(http_c);
                            fetch_album_tracks(
                                &mut bg_t,
                                &token,
                                &alb_id,
                                &alb_name,
                                alb_img.as_deref(),
                            )
                            .await
                        }
                        Err(e) => Err(e),
                    };
                    if gen_c.load(Ordering::Acquire) == load_gen {
                        match res {
                            Ok(list) => {
                                let n = list.len();
                                let list = Arc::new(list);
                                cache_c
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(format!("album:{alb_id}"), Arc::clone(&list));
                                update_snapshot(&snap_c, &cb_c, |s| {
                                    s.active_context_kind = Some(LiveItemKind::Album);
                                    s.active_context_id = Some(alb_id);
                                    s.active_context_uri = Some(alb_uri);
                                    s.active_context_image_url = alb_img;
                                    s.active_list_title = alb_name;
                                    s.active_list_subtitle = format!("Альбом • {n} треков");
                                    s.active_tracks = list;
                                    s.loading = false;
                                });
                            }
                            Err(e) => {
                                update_snapshot(&snap_c, &cb_c, |s| {
                                    s.active_list_subtitle = format!("Ошибка альбома: {e}");
                                    s.loading = false;
                                });
                            }
                        }
                    }
                });
            }
            LiveCommand::OpenTrackArtist {
                track_uri,
                fallback_artist,
            } => {
                let load_gen = self.context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.active_context_kind = Some(LiveItemKind::Artist);
                    s.active_list_title = if fallback_artist.is_empty() {
                        "Исполнитель".to_string()
                    } else {
                        fallback_artist.clone()
                    };
                    s.active_list_subtitle = "Загрузка исполнителя...".to_string();
                    s.active_tracks = Arc::new(Vec::new());
                    s.loading = true;
                });
                let session_owned = self
                    .local_engine
                    .as_ref()
                    .and_then(|e| e.session())
                    .cloned();
                let auth_fn = Arc::clone(&self.auth.fresh_web_token);
                let http_c = self.http.clone();
                let snap_c = Arc::clone(&self.snapshot);
                let cb_c = self.on_change.clone();
                let gen_c = Arc::clone(&self.context_load_gen);
                self.rt.spawn(async move {
                    let mut artist_info: Option<(String, String, String)> = None;
                    if let Some(ref sess) = session_owned
                        && let Ok(parsed) = SpotifyUri::from_uri(&track_uri)
                        && let Ok(tr) =
                            <librespot_metadata::Track as librespot_metadata::Metadata>::get(
                                sess, &parsed,
                            )
                            .await
                        && let Some(first_a) = tr.artists.0.first()
                    {
                        let a_uri = first_a.id.to_uri();
                        if let Some(a_id) = a_uri.strip_prefix("spotify:artist:") {
                            artist_info = Some((a_id.to_string(), a_uri, first_a.name.clone()));
                        }
                    }
                    if artist_info.is_none()
                        && let Some(tid) = track_uri.strip_prefix("spotify:track:")
                        && let Ok(token) = (auth_fn)()
                    {
                        let mut bg_t = QuotaTransport::new(http_c.clone());
                        if let Ok(v) = bg_t.get_json(&token, &format!("/tracks/{tid}")).await
                            && let Some(a) = v.pointer("/artists/0")
                            && let Some(id) = a.get("id").and_then(Value::as_str)
                        {
                            let uri = a
                                .get("uri")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| format!("spotify:artist:{id}"));
                            let name = a
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or(&fallback_artist)
                                .to_string();
                            artist_info = Some((id.to_string(), uri, name));
                        }
                    }
                    let Some((a_id, a_uri, a_name)) = artist_info else {
                        if gen_c.load(Ordering::Acquire) == load_gen {
                            update_snapshot(&snap_c, &cb_c, |s| {
                                s.active_list_subtitle =
                                    "Не удалось открыть исполнителя".to_string();
                                s.loading = false;
                            });
                        }
                        return;
                    };
                    let mut bg_t = QuotaTransport::new(http_c.clone());
                    let tok = (auth_fn)().ok();
                    let top_tracks = if let Some(ref sess) = session_owned
                        && let Ok(mapped) = fetch_artist_top_tracks_via_session(sess, &a_id).await
                        && !mapped.is_empty()
                    {
                        mapped
                    } else if let Some(ref t) = tok {
                        fetch_artist_top_tracks_with_fallback(&mut bg_t, t, &a_id)
                            .await
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let disc = if let Some(ref sess) = session_owned {
                        let via_sess = fetch_artist_discography_via_session(sess, &a_id).await;
                        if !via_sess.is_empty() {
                            via_sess
                        } else if let Some(ref t) = tok {
                            fetch_artist_discography_web_api(&http_c, t, &a_id).await
                        } else {
                            Vec::new()
                        }
                    } else if let Some(ref t) = tok {
                        fetch_artist_discography_web_api(&http_c, t, &a_id).await
                    } else {
                        Vec::new()
                    };
                    if gen_c.load(Ordering::Acquire) == load_gen {
                        let n = top_tracks.len();
                        update_snapshot(&snap_c, &cb_c, |s| {
                            s.active_context_kind = Some(LiveItemKind::Artist);
                            s.active_context_id = Some(a_id.clone());
                            s.active_context_uri = Some(a_uri);
                            s.active_context_saved = s.artists.iter().any(|a| a.id == a_id);
                            s.active_list_title = a_name;
                            s.active_list_subtitle = format!("Исполнитель • {n} топ-треков");
                            s.active_tracks = Arc::new(top_tracks);
                            s.active_artist_albums = Arc::new(disc);
                            s.loading = false;
                        });
                    }
                });
            }
            LiveCommand::FetchLyrics {
                uri,
                title,
                artist,
                album,
                duration_ms,
            } => {
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.lyrics = LiveLyricsState {
                        uri: Some(uri.clone()),
                        loading: true,
                        source: None,
                        synced: false,
                        instrumental: false,
                        lines: Arc::new(Vec::new()),
                        error: None,
                    };
                });
                let session_owned = self
                    .local_engine
                    .as_ref()
                    .and_then(|e| e.session())
                    .cloned();
                let http_c = self.http.clone();
                let lyr_dir_c = self.lyrics_cache_dir.clone();
                let snap_c = Arc::clone(&self.snapshot);
                let on_change_c = self.on_change.clone();
                let uri_c = uri.clone();
                self.rt.spawn(async move {
                    let result = fetch_lyrics_cascade(
                        &http_c,
                        &lyr_dir_c,
                        session_owned.as_ref(),
                        &uri_c,
                        &LyricsQuery {
                            artist,
                            title,
                            album,
                            duration_ms,
                        },
                    )
                    .await;
                    update_snapshot(&snap_c, &on_change_c, |s| {
                        // Discard stale fetch if the user already skipped to another track.
                        if s.lyrics.uri.as_deref() != Some(uri_c.as_str()) {
                            return;
                        }
                        s.lyrics.loading = false;
                        match result {
                            Ok(Some((source, lyr))) => {
                                s.lyrics.source = Some(source);
                                s.lyrics.synced = lyr.synced;
                                s.lyrics.instrumental = lyr.instrumental;
                                s.lyrics.lines = Arc::new(lyr.lines);
                            }
                            Ok(None) => {
                                s.lyrics.error = Some("Текст не найден".to_string());
                            }
                            Err(e) => {
                                s.lyrics.error = Some(e);
                            }
                        }
                    });
                });
            }
            LiveCommand::Search { query } => {
                let trimmed = query.trim().to_string();
                if trimmed.is_empty() {
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        s.search = Arc::new(LiveSearchResults::default());
                    });
                } else {
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        let search = Arc::make_mut(&mut s.search);
                        search.query = trimmed.clone();
                        search.loading = true;
                        search.error = None;
                    });
                    match (self.auth.fresh_web_token)() {
                        Ok(token) => {
                            let encoded = percent_encode_query(&trimmed);
                            let path = format!(
                                "/search?q={encoded}&type=track,artist,album,playlist&limit=10"
                            );
                            match self.rt.block_on(self.transport.get_json(&token, &path)) {
                                Ok(val) => {
                                    let parsed = parse_search_results(&trimmed, &val);
                                    log_server::push_log(
                                        "INFO",
                                        &format!(
                                            "[LIVE] Search {:?}: tracks={} artists={} albums={} playlists={}",
                                            trimmed,
                                            parsed.tracks.len(),
                                            parsed.artists.len(),
                                            parsed.albums.len(),
                                            parsed.playlists.len()
                                        ),
                                    );
                                    let parsed = Arc::new(parsed);
                                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                                        s.search = parsed;
                                    });
                                }
                                Err(e) => {
                                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                                        let search = Arc::make_mut(&mut s.search);
                                        search.loading = false;
                                        search.error = Some(e);
                                    });
                                }
                            }
                        }
                        Err(e) => {
                            update_snapshot(&self.snapshot, &self.on_change, |s| {
                                let search = Arc::make_mut(&mut s.search);
                                search.loading = false;
                                search.error = Some(e);
                            });
                        }
                    }
                }
            }
            LiveCommand::ClearSearch => {
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.search = Arc::new(LiveSearchResults::default());
                });
            }
            LiveCommand::UpdateEq(settings) => {
                save_persisted_eq(&self.eq_config_dir, &settings);
                if let Some(ref engine) = self.local_engine {
                    let handle = engine.eq_handle();
                    if let Ok(mut g) = handle.lock() {
                        *g = settings;
                    }
                }
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.eq = settings;
                });
            }
            LiveCommand::UpdateSleep(settings) => {
                let cfg_dir = self.eq_config_dir.clone();
                self.rt.spawn_blocking(move || {
                    save_persisted_sleep(&cfg_dir, &settings);
                });
            }
            LiveCommand::RequestCover(_) | LiveCommand::RequestCoverHighRes(_) => {}
            LiveCommand::PauseForBackground => {
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                let live_pos = self
                    .local_engine
                    .as_ref()
                    .filter(|e| e.has_live_player())
                    .map(|e| e.effective_position_ms(Instant::now()));
                if let Some(sess) = build_persisted_session_from_snapshot(
                    &self.snapshot,
                    self.active_account_id.as_deref(),
                    self.playback_is_liked_context,
                    live_pos,
                ) {
                    save_persisted_playback_session(&self.eq_config_dir, &sess);
                }
                if let Some(ref mut engine) = self.local_engine {
                    let _ = engine.execute_command(PlaybackCommand::PauseForBackground);
                }
            }
            LiveCommand::ResumeFromForeground => {
                if let Some(ref mut engine) = self.local_engine {
                    let _ = engine.execute_command(PlaybackCommand::ResumeFromForeground);
                }
            }
            LiveCommand::ReleaseAudioFocus => {
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                if let Some(ref mut engine) = self.local_engine {
                    let _ = engine.execute_command(PlaybackCommand::ReleaseFocus);
                }
            }
            LiveCommand::ClearAudioCache => {
                let live_cache = self.local_engine.as_ref().and_then(|e| e.session_cache());
                let snap_c = Arc::clone(&self.snapshot);
                let cb_c = self.on_change.clone();
                self.rt.spawn_blocking(move || {
                    let dirs = webos_paths::discover();
                    let protected = std::collections::HashSet::new();
                    let clearing = std::sync::atomic::AtomicBool::new(false);
                    match storage_cache::clear_audio_cache(
                        &dirs,
                        live_cache.as_deref(),
                        &protected,
                        &clearing,
                        false,
                        None,
                    ) {
                        Ok(_) => log_server::push_log("INFO", "[CACHE] Audio cache cleared safely"),
                        Err(e) => log_server::push_log(
                            "WARN",
                            &format!("[CACHE] Clear audio cache failed: {e}"),
                        ),
                    }
                    let audio_b =
                        storage_cache::measure_path(&dirs.audio_cache_dir(), true).unwrap_or(0);
                    let art_b =
                        storage_cache::measure_path(&dirs.art_cache_dir(), true).unwrap_or(0);
                    update_snapshot(&snap_c, &cb_c, |s| {
                        s.audio_cache_bytes = audio_b;
                        s.art_cache_bytes = art_b;
                    });
                });
            }
            LiveCommand::ClearArtworkCache => {
                self.cover_fail_counts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                let snap_c = Arc::clone(&self.snapshot);
                let cb_c = self.on_change.clone();
                self.rt.spawn_blocking(move || {
                    let dirs = webos_paths::discover();
                    let clearing = std::sync::atomic::AtomicBool::new(false);
                    match storage_cache::clear_image_cache(&dirs, &clearing, None) {
                        Ok(_) => {
                            log_server::push_log("INFO", "[CACHE] Artwork cache cleared safely")
                        }
                        Err(e) => log_server::push_log(
                            "WARN",
                            &format!("[CACHE] Clear artwork cache failed: {e}"),
                        ),
                    }
                    let audio_b =
                        storage_cache::measure_path(&dirs.audio_cache_dir(), true).unwrap_or(0);
                    let art_b =
                        storage_cache::measure_path(&dirs.art_cache_dir(), true).unwrap_or(0);
                    update_snapshot(&snap_c, &cb_c, |s| {
                        s.audio_cache_bytes = audio_b;
                        s.art_cache_bytes = art_b;
                    });
                });
            }
            LiveCommand::ClearPlayHistory => {
                self.rt.spawn_blocking(move || {
                    let dirs = webos_paths::discover();
                    match storage_cache::clear_play_history(&dirs, None) {
                        Ok(_) => {
                            log_server::push_log("INFO", "[CACHE] Play history cleared safely")
                        }
                        Err(e) => log_server::push_log(
                            "WARN",
                            &format!("[CACHE] Clear play history failed: {e}"),
                        ),
                    }
                });
            }
            LiveCommand::RefreshStorageUsage => {
                let snap_c = Arc::clone(&self.snapshot);
                let cb_c = self.on_change.clone();
                self.rt.spawn_blocking(move || {
                    let dirs = webos_paths::discover();
                    let audio_b =
                        storage_cache::measure_path(&dirs.audio_cache_dir(), true).unwrap_or(0);
                    let art_b =
                        storage_cache::measure_path(&dirs.art_cache_dir(), true).unwrap_or(0);
                    log_server::push_log(
                        "INFO",
                        &format!(
                            "[CACHE] Usage audio={} art={}",
                            storage_cache::format_bytes(audio_b),
                            storage_cache::format_bytes(art_b)
                        ),
                    );
                    update_snapshot(&snap_c, &cb_c, |s| {
                        s.audio_cache_bytes = audio_b;
                        s.art_cache_bytes = art_b;
                    });
                });
            }
            LiveCommand::SetAudioCacheQuotaMb(mb) => {
                let clamped = mb.clamp(
                    storage_cache::MIN_AUDIO_CACHE_MB,
                    storage_cache::WEBOS_MAX_AUDIO_CACHE_MB,
                );
                self.playback_settings.audio_cache_quota_mb = clamped;
                save_persisted_playback_settings(&self.eq_config_dir, &self.playback_settings);
                {
                    let mut mgr = self
                        .audio_cache_manager
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    mgr.set_policy(storage_cache::CacheQuotaPolicy::with_mb(clamped));
                }
                let mgr_c = Arc::clone(&self.audio_cache_manager);
                let live_cache = self.local_engine.as_ref().and_then(|e| e.session_cache());
                let snap_c = Arc::clone(&self.snapshot);
                let cb_c = self.on_change.clone();
                self.rt.spawn_blocking(move || {
                    let res = {
                        let mgr = mgr_c.lock().unwrap_or_else(|e| e.into_inner());
                        mgr.enforce_quota(live_cache.as_deref())
                    };
                    if let Err(e) = res {
                        log_server::push_log(
                            "WARN",
                            &format!("[CACHE] Enforce quota ({clamped} MiB) failed: {e}"),
                        );
                    }
                    let dirs = webos_paths::discover();
                    let audio_b =
                        storage_cache::measure_path(&dirs.audio_cache_dir(), true).unwrap_or(0);
                    let art_b =
                        storage_cache::measure_path(&dirs.art_cache_dir(), true).unwrap_or(0);
                    update_snapshot(&snap_c, &cb_c, |s| {
                        s.audio_cache_bytes = audio_b;
                        s.art_cache_bytes = art_b;
                    });
                    log_server::push_log(
                        "INFO",
                        &format!("[CACHE] Audio cache quota set to {clamped} MiB"),
                    );
                });
            }
            LiveCommand::SetLocalFilesFolder(dir_opt) => {
                let dirs: Vec<PathBuf> = dir_opt.into_iter().map(PathBuf::from).collect();
                if let Some(ref mut engine) = self.local_engine {
                    engine.set_local_files_dirs(dirs.clone());
                }
                self.rt.spawn_blocking(move || {
                    let index = local_files::scan_local_folders(&dirs);
                    log_server::push_log(
                        "INFO",
                        &format!("[LOCAL] Indexed {} local audio tracks", index.len()),
                    );
                });
            }
            LiveCommand::RescanLocalFiles => {
                self.rt.spawn_blocking(move || {
                    let app_dirs = webos_paths::discover();
                    let dirs = webos_paths::default_local_files_dirs_for(&app_dirs);
                    let index = local_files::scan_local_folders(&dirs);
                    log_server::push_log(
                        "INFO",
                        &format!("[LOCAL] Rescanned {} local audio tracks", index.len()),
                    );
                });
            }
            _ => {}
        }
    }
}
