//! Catalog, library, playlist, album, artist, and session clear command handlers.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use serde_json::Value;

use super::catalog_sync::*;
use super::parsers::*;
use super::persistence::*;
use super::queue_sync::*;
use super::session_sync::*;
use super::transport::*;
use super::types::*;
use super::worker::WorkerCtx;
use super::*;
use crate::account_cache;
use crate::platform::webos::log_server;
use crate::platform::webos::player_engine::PlaybackCommand;

impl WorkerCtx {
    pub(super) fn handle_catalog_command(&mut self, cmd: LiveCommand) {
        match cmd {
            LiveCommand::ClearSession => {
                crate::platform::webos::audio::cancel_crossfade();
                self.crossfade_orch.capture_state = None;
                self.crossfade_orch.handoff_pending = None;
                self.crossfade_orch.completed_uri = None;
                self.crossfade_orch.track_seen_at = None;
                self.cover_fail_counts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                self.local_engine = None;
                self.context_load_gen.fetch_add(1, Ordering::AcqRel);
                self.last_published_pos_ms = u32::MAX;
                self.tracklist_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                self.loaded_albums = false;
                self.loaded_artists = false;
                self.last_track_switch = None;
                self.queue_shuffle_pending = None;
                self.shuffle_set_at = None;
                self.resolved_track_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                self.fetching_metadata_uris
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                self.liked_next_offset = None;
                self.liked_refreshed_at = 0;
                self.liked_saved_through = 0;
                self.liked_more_requested = false;
                self.next_liked_page_at = None;
                self.last_refresh_at = None;
                self.active_account_id = None;
                self.pending_session_restore = None;
                self.playback_is_liked_context = false;
                self.last_session_saved_uri = None;
                self.last_session_saved_pos_ms = 0;
                clear_persisted_playback_session(&self.eq_config_dir);
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    *s = LiveCatalogSnapshot::default();
                });
            }
            LiveCommand::RefreshAll {
                account_id,
                display_name,
            } => {
                self.cover_fail_counts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                if let Some(ref acc) = account_id {
                    self.active_account_id = Some(acc.clone());
                    if let Some(cached) = self.rt.block_on(account_cache::read::<PersistedCatalog>(
                        &self.cache_path,
                        acc,
                    )) {
                        log_server::push_log(
                            "INFO",
                            &format!(
                                "[LIVE] Restored account_cache snapshot: playlists={} liked={} albums={} artists={}",
                                cached.playlists.len(),
                                cached.saved_tracks.len(),
                                cached.albums.len(),
                                cached.artists.len(),
                            ),
                        );
                        self.loaded_albums = !cached.albums.is_empty();
                        self.loaded_artists = !cached.artists.is_empty();
                        let restored_len = cached.saved_tracks.len();
                        let restored_total = cached.saved_tracks_total.max(restored_len);
                        self.liked_refreshed_at = cached.saved_tracks_refreshed_at;
                        self.liked_saved_through = restored_len;
                        self.liked_next_offset = cached
                            .saved_tracks_next_offset
                            .or_else(|| (restored_len < restored_total).then_some(restored_len));
                        let liked_uri = liked_collection_uri(Some(acc))
                            .unwrap_or_else(|| "spotify:collection:tracks".to_string());
                        let saved_arc = Arc::new(cached.saved_tracks);
                        let liked_set: HashSet<String> =
                            saved_arc.iter().map(|t| t.uri.clone()).collect();
                        update_snapshot(&self.snapshot, &self.on_change, |s| {
                            s.signed_in = true;
                            s.display_name = cached.display_name.or_else(|| display_name.clone());
                            s.home_cards = Arc::new(
                                cached
                                    .home_cards
                                    .into_iter()
                                    .filter(|c| c.kind != LiveItemKind::LikedSongs)
                                    .collect(),
                            );
                            s.home_top_artists = Arc::new(cached.home_top_artists);
                            s.home_made_for_you = Arc::new(cached.home_made_for_you);
                            s.home_top_mixes = Arc::new(cached.home_top_mixes);
                            s.home_new_releases = Arc::new(cached.home_new_releases);
                            s.home_recently_played = Arc::new(cached.home_recently_played);
                            s.home_top_tracks = Arc::new(cached.home_top_tracks);
                            s.playlists = Arc::new(cached.playlists);
                            s.albums = Arc::new(cached.albums);
                            s.artists = Arc::new(cached.artists);
                            s.saved_tracks_total = restored_total;
                            s.liked_uris = Arc::new(liked_set);
                            if s.active_tracks.is_empty() && !saved_arc.is_empty() {
                                s.active_context_kind = Some(LiveItemKind::LikedSongs);
                                s.active_context_id = Some("liked".to_string());
                                s.active_context_uri = Some(liked_uri.clone());
                                s.active_context_saved = true;
                                s.active_list_title = "Любимые треки".to_string();
                                s.active_list_subtitle =
                                    format!("Ваша медиатека • {} треков", restored_total);
                                s.active_tracks = Arc::clone(&saved_arc);
                            }
                            s.saved_tracks = saved_arc;
                        });
                    }
                }

                let needs_session_restore = self.pending_session_restore.is_none()
                    && self
                        .snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .now_playing
                        .is_none();
                if needs_session_restore
                    && let Some(sess) = load_persisted_playback_session(&self.eq_config_dir)
                {
                    let account_matches = sess.account_id.is_none()
                        || self.active_account_id.is_none()
                        || sess.account_id.as_deref() == self.active_account_id.as_deref();
                    if account_matches && let Some(ref np) = sess.now_playing {
                        let restored_np = LiveNowPlaying {
                            uri: np.uri.clone(),
                            title: np.title.clone(),
                            artist: np.artist.clone(),
                            album: np.album.clone(),
                            duration_ms: np.duration_ms.max(1000),
                            position_ms: np.position_ms.min(np.duration_ms.max(1000)),
                            is_playing: false,
                            local_audio_active: false,
                            status_hint: None,
                            image_url: np.image_url.clone(),
                        };
                        let q_tracks_arc = Arc::new(sess.queue_tracks.clone());
                        let q_orig_arc = if sess.queue_original_tracks.is_empty() {
                            Arc::clone(&q_tracks_arc)
                        } else {
                            Arc::new(sess.queue_original_tracks.clone())
                        };
                        let q_idx = if q_tracks_arc.is_empty() {
                            0
                        } else {
                            sess.queue_index.min(q_tracks_arc.len() - 1)
                        };
                        let sess_clone = sess.clone();
                        update_snapshot(&self.snapshot, &self.on_change, |s| {
                            if s.now_playing.is_none() {
                                s.now_playing = Some(restored_np);
                                s.queue_tracks = Arc::clone(&q_tracks_arc);
                                s.queue_original_tracks = Arc::clone(&q_orig_arc);
                                s.queue_index = q_idx;
                                if sess_clone.source_context_uri.is_some() && !q_orig_arc.is_empty()
                                {
                                    s.active_context_kind = sess_clone.source_context_kind;
                                    s.active_context_id = sess_clone.source_context_id.clone();
                                    s.active_context_uri = sess_clone.source_context_uri.clone();
                                    s.active_context_image_url =
                                        sess_clone.source_context_image_url.clone();
                                    s.active_context_saved = sess_clone.source_context_saved;
                                    if !sess_clone.source_list_title.is_empty() {
                                        s.active_list_title = sess_clone.source_list_title.clone();
                                        s.active_list_subtitle =
                                            sess_clone.source_list_subtitle.clone();
                                    }
                                    s.active_tracks = Arc::clone(&q_orig_arc);
                                }
                                s.playing_context_uri =
                                    sess_clone.source_context_uri.clone().or_else(|| {
                                        sess_clone.is_liked_context.then(|| {
                                            liked_collection_uri(self.active_account_id.as_deref())
                                                .unwrap_or_else(|| {
                                                    "spotify:collection:tracks".to_string()
                                                })
                                        })
                                    });
                            }
                        });
                        self.playback_is_liked_context = sess.is_liked_context;
                        self.last_session_saved_uri = np.uri.clone();
                        self.last_session_saved_pos_ms = np.position_ms;
                        log_server::push_log(
                            "INFO",
                            &format!(
                                "[SESSION] Restored last playback: '{}' @ {}ms (queue={} idx={} source='{}')",
                                np.title,
                                np.position_ms,
                                sess.queue_tracks.len(),
                                q_idx,
                                sess.source_list_title
                            ),
                        );
                        self.pending_session_restore = Some(sess);
                    }
                }

                if let Some(last) = self.last_refresh_at
                    && last.elapsed() < MIN_REFRESH_INTERVAL
                {
                    return;
                }

                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.signed_in = true;
                    s.loading = s.playlists.is_empty();
                    s.last_error = None;
                    if s.display_name.is_none() {
                        s.display_name = display_name.clone();
                    }
                });

                let token = match (self.auth.fresh_web_token)() {
                    Ok(t) => t,
                    Err(e) => {
                        log_server::push_log(
                            "WARN",
                            &format!("[LIVE] Could not get Spotify web token: {e}"),
                        );
                        update_snapshot(&self.snapshot, &self.on_change, |s| {
                            s.loading = false;
                            s.last_error = Some(e);
                        });
                        return;
                    }
                };

                let now_secs = now_unix_secs();
                let skip_liked_fetch = liked_cache_is_fresh(self.liked_refreshed_at, now_secs)
                    && !self
                        .snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .saved_tracks
                        .is_empty();
                let refreshed_liked_next = self.rt.block_on(refresh_core_catalog(
                    &self.transport,
                    &token,
                    &self.snapshot,
                    &self.on_change,
                    display_name,
                    self.active_account_id.as_deref(),
                    skip_liked_fetch,
                ));
                if !skip_liked_fetch {
                    self.liked_next_offset = refreshed_liked_next;
                    self.liked_refreshed_at = now_secs;
                    self.liked_saved_through = self
                        .snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .saved_tracks
                        .len();
                }
                self.last_refresh_at = Some(Instant::now());

                if let Some(ref acc) = self.active_account_id {
                    persist_snapshot(
                        &self.rt,
                        &self.cache_path,
                        acc,
                        &self.snapshot,
                        self.liked_next_offset,
                        self.liked_refreshed_at,
                    );
                }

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
                if let Some(session) = self.local_engine.as_ref().and_then(|e| e.session()) {
                    self.rt.block_on(sync_playlists_from_session(
                        session,
                        &self.snapshot,
                        &self.on_change,
                        self.active_account_id.as_deref(),
                    ));
                    {
                        let http_c = self.http.clone();
                        let session_c = session.clone();
                        let token_c = token.clone();
                        let snap_c = Arc::clone(&self.snapshot);
                        let on_change_c = self.on_change.clone();
                        let cache_path_c = self.cache_path.clone();
                        let acc_c = self.active_account_id.clone();
                        let liked_next_c = self.liked_next_offset;
                        let liked_at_c = self.liked_refreshed_at;
                        self.rt.spawn(async move {
                            sync_home_shelves_from_session(
                                &http_c,
                                &session_c,
                                &token_c,
                                &snap_c,
                                &on_change_c,
                            )
                            .await;
                            if let Some(ref acc) = acc_c {
                                persist_snapshot_async(
                                    &cache_path_c,
                                    acc,
                                    &snap_c,
                                    liked_next_c,
                                    liked_at_c,
                                )
                                .await;
                            }
                        });
                    }
                    if let Some(ref acc) = self.active_account_id {
                        persist_snapshot(
                            &self.rt,
                            &self.cache_path,
                            acc,
                            &self.snapshot,
                            self.liked_next_offset,
                            self.liked_refreshed_at,
                        );
                    }
                }
            }
            LiveCommand::LoadLibrarySection(section) => {
                let already = match section {
                    LiveLibrarySection::Albums => self.loaded_albums,
                    LiveLibrarySection::Artists => self.loaded_artists,
                };
                if already {
                    return;
                }
                let Ok(token) = (self.auth.fresh_web_token)() else {
                    return;
                };
                match section {
                    LiveLibrarySection::Albums => {
                        if let Ok(val) = self
                            .rt
                            .block_on(self.transport.get_json(&token, "/me/albums?limit=30"))
                        {
                            let albums = parse_saved_albums(&val);
                            self.loaded_albums = true;
                            log_server::push_log(
                                "INFO",
                                &format!("[LIVE] Lazy-loaded {} saved albums", albums.len()),
                            );
                            let albums = Arc::new(albums);
                            update_snapshot(&self.snapshot, &self.on_change, |s| s.albums = albums);
                        }
                    }
                    LiveLibrarySection::Artists => {
                        if let Ok(val) = self.rt.block_on(
                            self.transport
                                .get_json(&token, "/me/following?type=artist&limit=30"),
                        ) {
                            let artists = parse_followed_artists(&val);
                            self.loaded_artists = true;
                            log_server::push_log(
                                "INFO",
                                &format!("[LIVE] Lazy-loaded {} followed artists", artists.len()),
                            );
                            let top_fallback = Arc::new(artists.iter().take(6).cloned().collect());
                            let artists = Arc::new(artists);
                            update_snapshot(&self.snapshot, &self.on_change, |s| {
                                if s.home_top_artists.is_empty() {
                                    s.home_top_artists = top_fallback;
                                }
                                s.artists = artists;
                            });
                        }
                    }
                }
                if let Some(ref acc) = self.active_account_id {
                    persist_snapshot(
                        &self.rt,
                        &self.cache_path,
                        acc,
                        &self.snapshot,
                        self.liked_next_offset,
                        self.liked_refreshed_at,
                    );
                }
            }
            LiveCommand::OpenLikedSongs => {
                self.context_load_gen.fetch_add(1, Ordering::AcqRel);
                let (tracks, total) = {
                    let g = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    (Arc::clone(&g.saved_tracks), g.saved_tracks_total)
                };
                let ctx_uri = liked_collection_uri(self.active_account_id.as_deref())
                    .unwrap_or_else(|| "spotify:collection:tracks".to_string());
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.active_context_kind = Some(LiveItemKind::LikedSongs);
                    s.active_context_id = Some("liked".to_string());
                    s.active_context_uri = Some(ctx_uri);
                    s.active_context_image_url = None;
                    s.active_context_saved = true;
                    s.active_list_title = "Любимые треки".to_string();
                    s.active_list_subtitle =
                        format!("Ваша медиатека • {} треков", total.max(tracks.len()));
                    s.active_tracks = tracks;
                    s.loading = false;
                });
            }
            LiveCommand::LoadMoreLikedSongs => {
                if self.liked_next_offset.is_some() && !self.liked_more_requested {
                    self.liked_more_requested = true;
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        s.saved_tracks_syncing = true;
                    });
                }
            }
            LiveCommand::OpenPlaylist {
                id,
                uri,
                title,
                subtitle,
                image_url,
            } => {
                let load_gen = self.context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let cache_key = format!("playlist:{id}");
                let cached = self
                    .tracklist_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cache_key)
                    .clone();
                if let Some(cached) = cached {
                    let n = cached.len();
                    let resolved_img = image_url
                        .clone()
                        .or_else(|| cached.iter().find_map(|t| t.image_url.clone()));
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        s.active_context_kind = Some(LiveItemKind::Playlist);
                        s.active_context_id = Some(id.clone());
                        s.active_context_uri = Some(uri.clone());
                        s.active_context_image_url = resolved_img.clone();
                        if let Some(ref img) = resolved_img {
                            for p in Arc::make_mut(&mut s.playlists).iter_mut() {
                                if p.id == id && p.image_url.is_none() {
                                    p.image_url = Some(img.clone());
                                }
                            }
                        }
                        s.active_context_saved = s.playlists.iter().any(|p| p.id == id);
                        s.active_list_title = title;
                        s.active_list_subtitle = format!("{subtitle} • {n} треков");
                        s.active_tracks = cached;
                        s.loading = false;
                    });
                } else {
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        s.active_context_kind = Some(LiveItemKind::Playlist);
                        s.active_context_id = Some(id.clone());
                        s.active_context_uri = Some(uri.clone());
                        s.active_context_image_url = image_url.clone();
                        s.active_context_saved = s.playlists.iter().any(|p| p.id == id);
                        s.active_list_title = title.clone();
                        s.active_list_subtitle = format!("{subtitle} • Загрузка...");
                        s.active_tracks = Arc::new(Vec::new());
                        s.loading = true;
                    });
                    let session_opt = self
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
                        let mut loaded: Result<Vec<LiveTrackItem>, String> =
                            Err("Сессия не готова".to_string());
                        if let Some(session) = session_opt
                            && let Ok(list) = fetch_playlist_tracks_via_session(&session, &id).await
                            && !list.is_empty()
                        {
                            loaded = Ok(list);
                        }
                        if loaded.is_err()
                            && let Ok(token) = (auth_fn)()
                        {
                            let mut bg_transport = QuotaTransport::new(http_c);
                            loaded = fetch_playlist_tracks(&mut bg_transport, &token, &id).await;
                        }
                        match loaded {
                            Ok(list) => {
                                let n = list.len();
                                let fallback_img = list.iter().find_map(|t| t.image_url.clone());
                                let list = Arc::new(list);
                                cache_c
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(cache_key, Arc::clone(&list));
                                if gen_c.load(Ordering::Acquire) == load_gen {
                                    update_snapshot(&snap_c, &cb_c, |s| {
                                        s.active_list_title = title;
                                        s.active_list_subtitle = format!("{subtitle} • {n} треков");
                                        if s.active_context_image_url.is_none()
                                            && let Some(ref img) = fallback_img
                                        {
                                            s.active_context_image_url = Some(img.clone());
                                            for p in Arc::make_mut(&mut s.playlists).iter_mut() {
                                                if p.id == id && p.image_url.is_none() {
                                                    p.image_url = Some(img.clone());
                                                }
                                            }
                                            for c in Arc::make_mut(&mut s.home_cards).iter_mut() {
                                                if c.id == id && c.image_url.is_none() {
                                                    c.image_url = Some(img.clone());
                                                }
                                            }
                                        }
                                        s.active_tracks = list;
                                        s.loading = false;
                                    });
                                }
                            }
                            Err(e) => {
                                if gen_c.load(Ordering::Acquire) == load_gen {
                                    update_snapshot(&snap_c, &cb_c, |s| {
                                        s.active_list_subtitle = format!("Ошибка загрузки: {e}");
                                        s.loading = false;
                                    });
                                }
                            }
                        }
                    });
                }
            }
            LiveCommand::OpenAlbum {
                id,
                uri,
                title,
                subtitle,
                image_url,
            } => {
                let load_gen = self.context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let cache_key = format!("album:{id}");
                let cached = self
                    .tracklist_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cache_key)
                    .clone();
                if let Some(cached) = cached {
                    let n = cached.len();
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        s.active_context_kind = Some(LiveItemKind::Album);
                        s.active_context_id = Some(id.clone());
                        s.active_context_uri = Some(uri.clone());
                        s.active_context_image_url = image_url.clone();
                        s.active_context_saved = s.albums.iter().any(|a| a.id == id);
                        s.active_list_title = title;
                        s.active_list_subtitle = format!("{subtitle} • {n} треков");
                        s.active_tracks = cached;
                        s.loading = false;
                    });
                } else {
                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                        s.active_context_kind = Some(LiveItemKind::Album);
                        s.active_context_id = Some(id.clone());
                        s.active_context_uri = Some(uri.clone());
                        s.active_context_image_url = image_url.clone();
                        s.active_context_saved = s.albums.iter().any(|a| a.id == id);
                        s.active_list_title = title.clone();
                        s.active_list_subtitle = format!("{subtitle} • Загрузка...");
                        s.active_tracks = Arc::new(Vec::new());
                        s.loading = true;
                    });
                    let auth_fn = Arc::clone(&self.auth.fresh_web_token);
                    let http_c = self.http.clone();
                    let snap_c = Arc::clone(&self.snapshot);
                    let cb_c = self.on_change.clone();
                    let cache_c = Arc::clone(&self.tracklist_cache);
                    let gen_c = Arc::clone(&self.context_load_gen);
                    self.rt.spawn(async move {
                        let res = match (auth_fn)() {
                            Ok(token) => {
                                let mut bg_transport = QuotaTransport::new(http_c);
                                fetch_album_tracks(
                                    &mut bg_transport,
                                    &token,
                                    &id,
                                    &title,
                                    image_url.as_deref(),
                                )
                                .await
                            }
                            Err(e) => Err(e),
                        };
                        match res {
                            Ok(list) => {
                                let n = list.len();
                                let list = Arc::new(list);
                                cache_c
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(cache_key, Arc::clone(&list));
                                if gen_c.load(Ordering::Acquire) == load_gen {
                                    update_snapshot(&snap_c, &cb_c, |s| {
                                        s.active_list_title = title;
                                        s.active_list_subtitle = format!("{subtitle} • {n} треков");
                                        s.active_tracks = list;
                                        s.loading = false;
                                    });
                                }
                            }
                            Err(e) => {
                                if gen_c.load(Ordering::Acquire) == load_gen {
                                    update_snapshot(&snap_c, &cb_c, |s| {
                                        s.active_list_subtitle = format!("Ошибка загрузки: {e}");
                                        s.loading = false;
                                    });
                                }
                            }
                        }
                    });
                }
            }
            LiveCommand::OpenArtist {
                id,
                uri,
                name,
                image_url,
            } => {
                let load_gen = self.context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let cache_key = format!("artist:{id}");
                let cached_tracks = self
                    .tracklist_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cache_key)
                    .clone();
                update_snapshot(&self.snapshot, &self.on_change, |s| {
                    s.active_context_kind = Some(LiveItemKind::Artist);
                    s.active_context_id = Some(id.clone());
                    s.active_context_uri = Some(uri.clone());
                    s.active_context_image_url = image_url.clone();
                    s.active_context_saved = s.artists.iter().any(|a| a.id == id);
                    s.active_list_title = name.clone();
                    s.active_artist_followers = None;
                    s.active_artist_genres.clear();
                    s.active_artist_albums = Arc::new(Vec::new());
                    s.active_artist_related = Arc::new(Vec::new());
                    if let Some(ref trs) = cached_tracks {
                        s.active_list_subtitle =
                            format!("Исполнитель • {} популярных треков", trs.len());
                        s.active_tracks = Arc::clone(trs);
                        s.loading = false;
                    } else {
                        s.active_list_subtitle = "Исполнитель • Загрузка...".to_string();
                        s.active_tracks = Arc::new(Vec::new());
                        s.loading = true;
                    }
                });

                let session_opt = self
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
                    let web_token = (auth_fn)().ok();

                    let tracks_fut = async {
                        if let Some(trs) = cached_tracks {
                            return Ok((*trs).clone());
                        }
                        if let Some(ref session) = session_opt
                            && let Ok(mapped) =
                                fetch_artist_top_tracks_via_session(session, &id).await
                            && !mapped.is_empty()
                        {
                            return Ok(mapped);
                        }
                        if let Some(ref token) = web_token {
                            let mut t = QuotaTransport::new(http_c.clone());
                            return fetch_artist_top_tracks_with_fallback(&mut t, token, &id).await;
                        }
                        Err("Сессия не готова".to_string())
                    };

                    let meta_fut = async {
                        let mut followers: Option<u64> = None;
                        let mut genres: Vec<String> = Vec::new();
                        let mut resolved_avatar = image_url.clone();
                        if let Some(ref token) = web_token {
                            let mut t = QuotaTransport::new(http_c.clone());
                            if let Ok(meta) = t.get_json(token, &format!("/artists/{id}")).await {
                                followers = meta
                                    .get("followers")
                                    .and_then(|f| f.get("total"))
                                    .and_then(Value::as_u64);
                                if let Some(arr) = meta.get("genres").and_then(Value::as_array) {
                                    genres = arr
                                        .iter()
                                        .filter_map(Value::as_str)
                                        .take(3)
                                        .map(ToString::to_string)
                                        .collect();
                                }
                                if resolved_avatar.is_none() {
                                    resolved_avatar = first_image_url(&meta);
                                }
                            }
                        }
                        (followers, genres, resolved_avatar)
                    };

                    let albums_fut = async {
                        if let Some(ref session) = session_opt {
                            let via_session =
                                fetch_artist_discography_via_session(session, &id).await;
                            if !via_session.is_empty() {
                                return via_session;
                            }
                        }
                        if let Some(ref token) = web_token {
                            return fetch_artist_discography_web_api(&http_c, token, &id).await;
                        }
                        Vec::new()
                    };

                    let related_fut = async {
                        if let Some(ref session) = session_opt {
                            fetch_related_artists_via_session(&http_c, session, &id).await
                        } else {
                            Vec::new()
                        }
                    };

                    let (loaded_list, (followers, genres, resolved_avatar), discography, related) =
                        tokio::join!(tracks_fut, meta_fut, albums_fut, related_fut);

                    let sub_label = match followers {
                        Some(n) if n > 0 => format!("{} подписчиков", format_ru_count(n)),
                        _ => match &loaded_list {
                            Ok(list) => format!("Исполнитель • {} популярных треков", list.len()),
                            Err(e) => format!("Ошибка загрузки: {e}"),
                        },
                    };

                    match loaded_list {
                        Ok(list) => {
                            let list = Arc::new(list);
                            cache_c
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(cache_key, Arc::clone(&list));
                            if gen_c.load(Ordering::Acquire) == load_gen {
                                update_snapshot(&snap_c, &cb_c, |s| {
                                    s.active_list_title = name;
                                    s.active_list_subtitle = sub_label;
                                    s.active_context_image_url = resolved_avatar;
                                    s.active_artist_followers = followers;
                                    s.active_artist_genres = genres;
                                    s.active_artist_albums = Arc::new(discography);
                                    s.active_artist_related = Arc::new(related);
                                    s.active_tracks = list;
                                    s.loading = false;
                                });
                            }
                        }
                        Err(e) => {
                            if gen_c.load(Ordering::Acquire) == load_gen {
                                update_snapshot(&snap_c, &cb_c, |s| {
                                    s.active_list_subtitle = format!("Ошибка загрузки: {e}");
                                    s.active_context_image_url = resolved_avatar;
                                    s.active_artist_followers = followers;
                                    s.active_artist_genres = genres;
                                    s.active_artist_albums = Arc::new(discography);
                                    s.active_artist_related = Arc::new(related);
                                    s.loading = false;
                                });
                            }
                        }
                    }
                });
            }
            _ => {}
        }
    }
}
