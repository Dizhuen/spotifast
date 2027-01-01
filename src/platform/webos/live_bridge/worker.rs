//! Main background live worker loop and [`WorkerCtx`] state container.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::covers::*;
use super::crossfade_orch::CrossfadeOrchestrator;
use super::parsers::*;
use super::persistence::*;
use super::queue_sync::*;
use super::transport::*;
use super::types::*;
use super::*;
use crate::platform::webos::local_files;
use crate::platform::webos::log_server;
use crate::platform::webos::paths as webos_paths;
use crate::platform::webos::player_engine::{PlaybackCommand, RepeatMode, WebOsPlaybackEngine};
use crate::platform::webos::storage_cache;

pub(super) struct WorkerCtx {
    pub(super) rt: Arc<tokio::runtime::Runtime>,
    pub(super) http: reqwest::Client,
    pub(super) cache_dir: PathBuf,
    pub(super) auth: AuthTokenFetcher,
    pub(super) snapshot: Arc<Mutex<LiveCatalogSnapshot>>,
    pub(super) on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) cmd_rx: mpsc::Receiver<LiveCommand>,
    pub(super) shutdown: Arc<AtomicBool>,
    pub(super) cover_fail_counts: Arc<Mutex<HashMap<String, u8>>>,
    pub(super) cache_path: PathBuf,
    pub(super) eq_config_dir: PathBuf,
    pub(super) playback_settings: PlaybackSettings,
    pub(super) audio_cache_manager: Arc<Mutex<storage_cache::AudioCacheManager>>,
    pub(super) lyrics_cache_dir: PathBuf,
    pub(super) transport: QuotaTransport,
    pub(super) local_engine: Option<WebOsPlaybackEngine>,
    pub(super) tracklist_cache: Arc<Mutex<BoundedTracklistCache>>,
    pub(super) context_load_gen: Arc<AtomicUsize>,
    pub(super) loaded_albums: bool,
    pub(super) loaded_artists: bool,
    pub(super) last_track_switch: Option<Instant>,
    pub(super) liked_next_offset: Option<usize>,
    pub(super) liked_refreshed_at: i64,
    pub(super) liked_saved_through: usize,
    pub(super) liked_more_requested: bool,
    pub(super) next_liked_page_at: Option<Instant>,
    pub(super) last_refresh_at: Option<Instant>,
    pub(super) active_account_id: Option<String>,
    pub(super) checked_liked_uris: HashSet<String>,
    pub(super) crossfade_orch: CrossfadeOrchestrator,
    pub(super) pending_cmds: VecDeque<LiveCommand>,
    pub(super) last_synced_queue_seq: u64,
    pub(super) pending_like_check_uri: Option<String>,
    pub(super) last_published_pos_ms: u32,
    pub(super) last_published_playing: bool,
    pub(super) last_published_duration_ms: u32,
    pub(super) last_published_shuffle: bool,
    pub(super) shuffle_wanted: bool,
    pub(super) shuffle_set_at: Option<Instant>,
    pub(super) last_published_repeat: RepeatMode,
    pub(super) repeat_wanted: RepeatMode,
    pub(super) repeat_set_at: Option<Instant>,
    pub(super) queue_shuffle_pending: Option<QueueShufflePending>,
    pub(super) playback_is_liked_context: bool,
    pub(super) pending_session_restore: Option<PersistedPlaybackSession>,
    pub(super) last_session_save_at: Instant,
    pub(super) last_session_saved_uri: Option<String>,
    pub(super) last_session_saved_pos_ms: u32,
    pub(super) resolved_track_cache: Arc<Mutex<HashMap<String, LiveTrackItem>>>,
    pub(super) fetching_metadata_uris: Arc<Mutex<HashSet<String>>>,
}

impl WorkerCtx {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn init(
        rt: Arc<tokio::runtime::Runtime>,
        http: reqwest::Client,
        cache_dir: PathBuf,
        auth: AuthTokenFetcher,
        snapshot: Arc<Mutex<LiveCatalogSnapshot>>,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
        cmd_rx: mpsc::Receiver<LiveCommand>,
        shutdown: Arc<AtomicBool>,
        cover_fail_counts: Arc<Mutex<HashMap<String, u8>>>,
    ) -> Self {
        let cache_path = cache_dir.join("webos_live_catalog.json");
        let app_dirs_init = webos_paths::discover();
        let eq_config_dir = app_dirs_init.config.clone();
        let persisted_eq = load_persisted_eq(&eq_config_dir);
        let playback_settings = load_persisted_playback_settings(&eq_config_dir);
        let audio_cache_manager = Arc::new(Mutex::new(storage_cache::AudioCacheManager::new(
            app_dirs_init,
            storage_cache::CacheQuotaPolicy::with_mb(playback_settings.audio_cache_quota_mb),
        )));
        crate::platform::webos::audio::set_crossfade_ms(playback_settings.crossfade_ms);
        crate::platform::webos::audio::set_crossfade_curve(playback_settings.crossfade_curve);
        crate::platform::webos::audio::set_crossfade_smart_silence(
            playback_settings.crossfade_smart_silence,
        );
        update_snapshot(&snapshot, &on_change, |s| {
            s.eq = persisted_eq;
            s.shuffle = playback_settings.shuffle;
            s.repeat_mode = playback_settings.repeat_enum();
            s.crossfade_ms = playback_settings.crossfade_ms;
            s.crossfade_curve = playback_settings.crossfade_curve;
            s.crossfade_smart_silence = playback_settings.crossfade_smart_silence;
        });
        let lyrics_cache_dir = cache_dir.join("lyrics");
        let _ = std::fs::create_dir_all(&lyrics_cache_dir);

        // Non-blocking background check for the latest webOS .ipk release on GitHub.
        {
            let http_u = http.clone();
            let snap_u = Arc::clone(&snapshot);
            let cb_u = on_change.clone();
            rt.spawn(async move {
                tokio::time::sleep(Duration::from_secs(6)).await;
                let resp = http_u
                    .get("https://api.github.com/repos/Dizhuen/spotifast/releases?per_page=10")
                    .header("User-Agent", "spotifast-webos")
                    .header("Accept", "application/vnd.github+json")
                    .timeout(Duration::from_secs(10))
                    .send()
                    .await;
                let Ok(resp) = resp else {
                    return;
                };
                if !resp.status().is_success() {
                    return;
                }
                let Ok(releases) = resp.json::<Vec<Value>>().await else {
                    return;
                };
                let mut best: Option<(String, String)> = None;
                for rel in releases {
                    if rel.get("draft").and_then(Value::as_bool).unwrap_or(false) {
                        continue;
                    }
                    let tag = rel
                        .get("tag_name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let Some(assets) = rel.get("assets").and_then(Value::as_array) else {
                        continue;
                    };
                    for asset in assets {
                        let name = asset
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if name.starts_with("rocks.spotifast.app_") && name.ends_with(".ipk") {
                            let updated = asset
                                .get("updated_at")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if best
                                .as_ref()
                                .is_none_or(|(_, prev_ts)| updated > prev_ts.as_str())
                            {
                                best = Some((tag.to_string(), updated.to_string()));
                            }
                        }
                    }
                }
                if let Some((tag, updated)) = best {
                    let date_short = updated.get(..10).unwrap_or(&updated);
                    let current_ver = env!("CARGO_PKG_VERSION");
                    let label = if tag == format!("webos-v{current_ver}")
                        || tag == format!("v{current_ver}")
                    {
                        format!("{tag} ({date_short})")
                    } else {
                        format!("Доступно: {tag} ({date_short})")
                    };
                    update_snapshot(&snap_u, &cb_u, |s| {
                        s.update_status = Some(label);
                    });
                }
            });
        }

        let transport = QuotaTransport::new(http.clone());
        let local_engine: Option<WebOsPlaybackEngine> = None;
        let tracklist_cache: Arc<Mutex<BoundedTracklistCache>> =
            Arc::new(Mutex::new(BoundedTracklistCache::default()));
        let context_load_gen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let loaded_albums = false;
        let loaded_artists = false;
        let last_track_switch: Option<Instant> = None;
        let liked_next_offset: Option<usize> = None;
        let liked_refreshed_at: i64 = 0;
        let liked_saved_through: usize = 0;
        let liked_more_requested = false;
        let next_liked_page_at: Option<Instant> = None;
        let last_refresh_at: Option<Instant> = None;
        let active_account_id: Option<String> = None;
        let checked_liked_uris: HashSet<String> = HashSet::new();
        let crossfade_orch = CrossfadeOrchestrator::new();
        let pending_cmds: std::collections::VecDeque<LiveCommand> =
            std::collections::VecDeque::new();
        let last_synced_queue_seq: u64 = 0;
        let pending_like_check_uri: Option<String> = None;
        let last_published_pos_ms: u32 = u32::MAX;
        let last_published_playing: bool = false;
        let last_published_duration_ms: u32 = 0;
        let last_published_shuffle: bool = playback_settings.shuffle;
        let shuffle_wanted: bool = playback_settings.shuffle;
        let shuffle_set_at: Option<Instant> = None;
        let last_published_repeat: RepeatMode = playback_settings.repeat_enum();
        let repeat_wanted: RepeatMode = playback_settings.repeat_enum();
        let repeat_set_at: Option<Instant> = None;
        let queue_shuffle_pending: Option<QueueShufflePending> = None;
        let playback_is_liked_context: bool = false;
        let pending_session_restore: Option<PersistedPlaybackSession> = None;
        let last_session_save_at: Instant = Instant::now();
        let last_session_saved_uri: Option<String> = None;
        let last_session_saved_pos_ms: u32 = 0;
        let resolved_track_cache: Arc<Mutex<HashMap<String, LiveTrackItem>>> =
            Arc::new(Mutex::new(HashMap::with_capacity(256)));
        let fetching_metadata_uris: Arc<Mutex<HashSet<String>>> =
            Arc::new(Mutex::new(HashSet::with_capacity(64)));

        Self {
            rt,
            http,
            cache_dir,
            auth,
            snapshot,
            on_change,
            cmd_rx,
            shutdown,
            cover_fail_counts,
            cache_path,
            eq_config_dir,
            playback_settings,
            audio_cache_manager,
            lyrics_cache_dir,
            transport,
            local_engine,
            tracklist_cache,
            context_load_gen,
            loaded_albums,
            loaded_artists,
            last_track_switch,
            liked_next_offset,
            liked_refreshed_at,
            liked_saved_through,
            liked_more_requested,
            next_liked_page_at,
            last_refresh_at,
            active_account_id,
            checked_liked_uris,
            crossfade_orch,
            pending_cmds,
            last_synced_queue_seq,
            pending_like_check_uri,
            last_published_pos_ms,
            last_published_playing,
            last_published_duration_ms,
            last_published_shuffle,
            shuffle_wanted,
            shuffle_set_at,
            last_published_repeat,
            repeat_wanted,
            repeat_set_at,
            queue_shuffle_pending,
            playback_is_liked_context,
            pending_session_restore,
            last_session_save_at,
            last_session_saved_uri,
            last_session_saved_pos_ms,
            resolved_track_cache,
            fetching_metadata_uris,
        }
    }

    fn poll_next_command(&mut self) -> Option<(Option<LiveCommand>, bool)> {
        if self.shutdown.load(Ordering::SeqCst) {
            return None;
        }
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

        let poll_ms = if self.crossfade_orch.capture_state.is_some()
            || self.crossfade_orch.handoff_pending.is_some()
        {
            15
        } else {
            200
        };
        let next_cmd = if let Some(queued) = self.pending_cmds.pop_front() {
            Ok(queued)
        } else {
            self.cmd_rx.recv_timeout(Duration::from_millis(poll_ms))
        };
        let cmd = match next_cmd {
            Ok(cmd) => cmd,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(ref engine) = self.local_engine
                    && engine.has_live_player()
                {
                    let st = engine.state_snapshot();
                    let pos = engine.effective_position_ms(Instant::now());
                    if self.pending_session_restore.is_some() {
                        if st.track_uri.is_some() {
                            self.pending_session_restore = None;
                        } else {
                            return Some((None, false));
                        }
                    }
                    let current_np_uri = self
                        .snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .now_playing
                        .as_ref()
                        .and_then(|np| np.uri.clone());

                    let resolved_new_track = if let Some(ref engine_uri) = st.track_uri
                        && current_np_uri.as_deref() != Some(engine_uri.as_str())
                    {
                        let cached_hit = self
                            .resolved_track_cache
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .get(engine_uri)
                            .cloned();
                        let local_hit = cached_hit.or_else(|| {
                            let g = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                            let is_good = |t: &&LiveTrackItem| {
                                t.uri == *engine_uri && !is_unresolved_track_title(&t.title, &t.uri)
                            };
                            g.queue_tracks
                                .iter()
                                .find(is_good)
                                .or_else(|| g.queue_original_tracks.iter().find(is_good))
                                .or_else(|| g.active_tracks.iter().find(is_good))
                                .or_else(|| g.saved_tracks.iter().find(is_good))
                                .cloned()
                        });
                        if let Some(hit) = local_hit {
                            cache_resolved_track(&self.resolved_track_cache, hit.clone());
                            Some(hit)
                        } else {
                            if let Some(session) = engine.session().cloned() {
                                let should_fetch = self
                                    .fetching_metadata_uris
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(engine_uri.clone());
                                if should_fetch {
                                    let uri_bg = engine_uri.clone();
                                    let snap_bg = Arc::clone(&self.snapshot);
                                    let cb_bg = self.on_change.clone();
                                    let cache_bg = Arc::clone(&self.resolved_track_cache);
                                    let fetching_bg = Arc::clone(&self.fetching_metadata_uris);
                                    self.rt.spawn(async move {
                                        let fetched =
                                            fetch_track_metadata_via_session(&session, &uri_bg)
                                                .await;
                                        fetching_bg
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .remove(&uri_bg);
                                        if let Some(tr) = fetched {
                                            cache_resolved_track(&cache_bg, tr.clone());
                                            update_snapshot(&snap_bg, &cb_bg, |s| {
                                                if s.now_playing
                                                    .as_ref()
                                                    .and_then(|np| np.uri.as_deref())
                                                    == Some(uri_bg.as_str())
                                                    && let Some(ref mut np) = s.now_playing
                                                {
                                                    np.title = tr.title.clone();
                                                    np.artist = tr.artist.clone();
                                                    np.album = tr.album.clone();
                                                    if tr.duration_ms > 0 {
                                                        np.duration_ms =
                                                            np.duration_ms.max(tr.duration_ms);
                                                    }
                                                    if tr.image_url.is_some() {
                                                        np.image_url = tr.image_url.clone();
                                                    }
                                                }
                                                if s.queue_tracks.iter().any(|q| {
                                                    q.uri == uri_bg
                                                        && is_unresolved_track_title(
                                                            &q.title, &q.uri,
                                                        )
                                                }) {
                                                    let q = Arc::make_mut(&mut s.queue_tracks);
                                                    for item in q.iter_mut() {
                                                        if item.uri == uri_bg {
                                                            *item = tr.clone();
                                                        }
                                                    }
                                                }
                                            });
                                        }
                                    });
                                }
                            }
                            let safe_title =
                                if is_unresolved_track_title(&st.track_name, engine_uri) {
                                    TRACK_LOADING_PLACEHOLDER.to_string()
                                } else {
                                    st.track_name.clone()
                                };
                            Some(LiveTrackItem {
                                uri: engine_uri.clone(),
                                title: safe_title,
                                artist: st.artist_names.join(", "),
                                album: st.album_name.clone(),
                                duration_ms: st.duration_ms,
                                image_url: None,
                            })
                        }
                    } else {
                        None
                    };

                    // Never freeze UI snapshot updates during capture (Track A is still playing
                    // live!). Only hold transient position flicker during the brief handoff.
                    let in_crossfade_transition = self.crossfade_orch.handoff_pending.is_some();
                    let crossfade_busy = in_crossfade_transition
                        || crate::platform::webos::audio::is_crossfade_active();
                    let raw_queue_updated = st.queue_sequence != self.last_synced_queue_seq
                        && (st.queue_current_uri.is_some() || !st.queue_next_uris.is_empty());
                    let queue_updated = if raw_queue_updated {
                        let cur_u = st.queue_current_uri.as_deref().or(st.track_uri.as_deref());
                        if let Some(ref pending) = self.queue_shuffle_pending
                            && pending.is_stale_response(cur_u, &st.queue_next_uris)
                        {
                            // Exact original Spotifast rule: skip lagging pre-shuffle queue order.
                            false
                        } else {
                            self.queue_shuffle_pending = None;
                            self.last_synced_queue_seq = st.queue_sequence;
                            true
                        }
                    } else {
                        false
                    };
                    // `st.queue_prev_uris` / `st.queue_next_uris` are kept live in-process
                    // via `spirc.watch_queue_list()` (covering both shuffle=true and false).
                    let apply_set_queue = queue_updated;
                    let new_uri_for_like = resolved_new_track.as_ref().map(|t| t.uri.clone());
                    let eng_repeat = st.repeat_mode();
                    let state_changed = st.playing != self.last_published_playing
                        || (st.duration_ms > 0
                            && st.duration_ms != self.last_published_duration_ms)
                        || st.shuffle != self.last_published_shuffle
                        || eng_repeat != self.last_published_repeat
                        || self.last_published_pos_ms == u32::MAX
                        || (i64::from(pos) - i64::from(self.last_published_pos_ms)).abs() >= 180;
                    let allow_state_update = state_changed
                        && (!in_crossfade_transition
                            || st.playing != self.last_published_playing
                            || self.last_published_pos_ms == u32::MAX
                            || pos >= self.last_published_pos_ms);
                    if resolved_new_track.is_some() || apply_set_queue || allow_state_update {
                        self.last_published_pos_ms = pos;
                        self.last_published_playing = st.playing;
                        if st.duration_ms > 0 {
                            self.last_published_duration_ms = st.duration_ms;
                        }
                        // Authoritative echo guard for shuffle & repeat:
                        // - Ignore stale engine defaults while paused/booting or within the hold window.
                        // - Only adopt an external Spotify Connect change once actively playing after hold.
                        let effective_shuffle = if st.shuffle != self.shuffle_wanted {
                            if !engine.has_live_player()
                                || !st.playing
                                || self
                                    .shuffle_set_at
                                    .is_some_and(|at| at.elapsed() < QUEUE_PLAYBACK_HOLD)
                            {
                                self.shuffle_wanted
                            } else {
                                self.shuffle_wanted = st.shuffle;
                                st.shuffle
                            }
                        } else {
                            self.shuffle_set_at = None;
                            st.shuffle
                        };
                        let effective_repeat = if eng_repeat != self.repeat_wanted {
                            if !engine.has_live_player()
                                || !st.playing
                                || self
                                    .repeat_set_at
                                    .is_some_and(|at| at.elapsed() < QUEUE_PLAYBACK_HOLD)
                            {
                                self.repeat_wanted
                            } else {
                                self.repeat_wanted = eng_repeat;
                                eng_repeat
                            }
                        } else {
                            self.repeat_set_at = None;
                            eng_repeat
                        };
                        self.last_published_shuffle = effective_shuffle;
                        self.last_published_repeat = effective_repeat;
                        let mut prefs_dirty = false;
                        if self.playback_settings.shuffle != effective_shuffle {
                            self.playback_settings.shuffle = effective_shuffle;
                            prefs_dirty = true;
                        }
                        if self.playback_settings.repeat_enum() != effective_repeat {
                            self.playback_settings.set_repeat_enum(effective_repeat);
                            prefs_dirty = true;
                        }
                        if prefs_dirty {
                            let dir_bg = self.eq_config_dir.clone();
                            let prefs_bg = self.playback_settings;
                            self.rt.spawn_blocking(move || {
                                save_persisted_playback_settings(&dir_bg, &prefs_bg);
                            });
                        }
                        let mut missing_queue_uris: Vec<String> = Vec::new();
                        let prebuilt_queue: Option<(Arc<Vec<LiveTrackItem>>, usize)> =
                            if apply_set_queue {
                                let (orig, cur_q, active, saved, np_uri) = {
                                    let g = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    (
                                        Arc::clone(&g.queue_original_tracks),
                                        Arc::clone(&g.queue_tracks),
                                        Arc::clone(&g.active_tracks),
                                        Arc::clone(&g.saved_tracks),
                                        g.now_playing.as_ref().and_then(|np| np.uri.clone()),
                                    )
                                };
                                let cache_snap = self
                                    .resolved_track_cache
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .clone();
                                // Build URI -> &LiveTrackItem map outside `snapshot.lock()` in O(N).
                                // Skip unresolved URI placeholders so real metadata always wins.
                                let total_cap = cache_snap.len()
                                    + orig.len()
                                    + cur_q.len()
                                    + active.len()
                                    + saved.len();
                                let mut by_uri: HashMap<&str, &LiveTrackItem> =
                                    HashMap::with_capacity(total_cap);
                                for list in [
                                    orig.as_slice(),
                                    cur_q.as_slice(),
                                    active.as_slice(),
                                    saved.as_slice(),
                                ] {
                                    for t in list {
                                        if !is_unresolved_track_title(&t.title, &t.uri) {
                                            by_uri.entry(t.uri.as_str()).or_insert(t);
                                        }
                                    }
                                }
                                let mut resolve_uri = |uri: &str| -> LiveTrackItem {
                                    if let Some(t) = cache_snap.get(uri) {
                                        return t.clone();
                                    }
                                    if let Some(t) = by_uri.get(uri) {
                                        return (*t).clone();
                                    }
                                    if uri.starts_with("spotify:track:")
                                        || uri.starts_with("spotify:episode:")
                                    {
                                        missing_queue_uris.push(uri.to_string());
                                    }
                                    LiveTrackItem {
                                        uri: uri.to_string(),
                                        title: TRACK_LOADING_PLACEHOLDER.to_string(),
                                        artist: String::new(),
                                        album: String::new(),
                                        duration_ms: 0,
                                        image_url: None,
                                    }
                                };
                                let mut rebuilt = Vec::with_capacity(
                                    st.queue_prev_uris.len()
                                        + usize::from(st.queue_current_uri.is_some())
                                        + st.queue_next_uris.len(),
                                );
                                for u in &st.queue_prev_uris {
                                    rebuilt.push(resolve_uri(u));
                                }
                                let cur_idx = rebuilt.len();
                                let cur_u_opt = st
                                    .queue_current_uri
                                    .as_deref()
                                    .or(st.track_uri.as_deref())
                                    .or(np_uri.as_deref());
                                if let Some(cur_u) = cur_u_opt {
                                    rebuilt.push(resolve_uri(cur_u));
                                }
                                for u in &st.queue_next_uris {
                                    rebuilt.push(resolve_uri(u));
                                }
                                if rebuilt.is_empty() {
                                    None
                                } else {
                                    let clamped = cur_idx.min(rebuilt.len() - 1);
                                    Some((Arc::new(rebuilt), clamped))
                                }
                            } else {
                                None
                            };
                        if !missing_queue_uris.is_empty()
                            && let Some(session) = engine.session().cloned()
                        {
                            let mut batch: Vec<String> =
                                Vec::with_capacity(MAX_BATCH_METADATA_FETCH);
                            {
                                let mut inflight = self
                                    .fetching_metadata_uris
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner());
                                for u in missing_queue_uris {
                                    if batch.len() >= MAX_BATCH_METADATA_FETCH {
                                        break;
                                    }
                                    if inflight.insert(u.clone()) {
                                        batch.push(u);
                                    }
                                }
                            }
                            if !batch.is_empty() {
                                let snap_bg = Arc::clone(&self.snapshot);
                                let cb_bg = self.on_change.clone();
                                let cache_bg = Arc::clone(&self.resolved_track_cache);
                                let fetching_bg = Arc::clone(&self.fetching_metadata_uris);
                                self.rt.spawn(async move {
                                    let mut resolved: HashMap<String, LiveTrackItem> =
                                        HashMap::with_capacity(batch.len());
                                    for chunk in batch.chunks(6) {
                                        let mut handles = Vec::with_capacity(chunk.len());
                                        for uri in chunk {
                                            let s_c = session.clone();
                                            let u_c = uri.clone();
                                            handles.push(tokio::spawn(async move {
                                                let item =
                                                    fetch_track_metadata_via_session(&s_c, &u_c)
                                                        .await;
                                                (u_c, item)
                                            }));
                                        }
                                        for h in handles {
                                            if let Ok((u, maybe_item)) = h.await {
                                                fetching_bg
                                                    .lock()
                                                    .unwrap_or_else(|e| e.into_inner())
                                                    .remove(&u);
                                                if let Some(item) = maybe_item {
                                                    cache_resolved_track(&cache_bg, item.clone());
                                                    resolved.insert(u, item);
                                                }
                                            }
                                        }
                                    }
                                    if !resolved.is_empty() {
                                        update_snapshot(&snap_bg, &cb_bg, |s| {
                                            if s.queue_tracks.iter().any(|q| {
                                                resolved.contains_key(&q.uri)
                                                    && is_unresolved_track_title(&q.title, &q.uri)
                                            }) {
                                                let q = Arc::make_mut(&mut s.queue_tracks);
                                                for item in q.iter_mut() {
                                                    if let Some(r) = resolved.get(&item.uri) {
                                                        *item = r.clone();
                                                    }
                                                }
                                            }
                                            if let Some(ref mut np) = s.now_playing
                                                && let Some(ref np_u) = np.uri
                                                && is_unresolved_track_title(&np.title, np_u)
                                                && let Some(r) = resolved.get(np_u)
                                            {
                                                np.title = r.title.clone();
                                                np.artist = r.artist.clone();
                                                np.album = r.album.clone();
                                                if r.duration_ms > 0 {
                                                    np.duration_ms =
                                                        np.duration_ms.max(r.duration_ms);
                                                }
                                                if r.image_url.is_some() {
                                                    np.image_url = r.image_url.clone();
                                                }
                                            }
                                        });
                                    }
                                });
                            }
                        }
                        let had_prebuilt_queue = prebuilt_queue.is_some();
                        update_snapshot(&self.snapshot, &self.on_change, |s| {
                            if let Some((rebuilt_arc, cur_idx)) = prebuilt_queue {
                                s.queue_tracks = rebuilt_arc;
                                s.queue_index = cur_idx;
                            }
                            if s.shuffle != effective_shuffle {
                                s.shuffle = effective_shuffle;
                            }
                            if s.repeat_mode != effective_repeat {
                                s.repeat_mode = effective_repeat;
                            }
                            if let Some(tr) = resolved_new_track {
                                // Only search by URI when we did not just install the
                                // authoritative `cur_idx = queue_prev_uris.len()` snapshot,
                                // preventing duplicate-URI playlists from snapping to index 0.
                                if !had_prebuilt_queue
                                    && let Some(q_idx) =
                                        s.queue_tracks.iter().position(|q| q.uri == tr.uri)
                                {
                                    s.queue_index = q_idx;
                                }
                                s.now_playing = Some(LiveNowPlaying {
                                    uri: Some(tr.uri),
                                    title: tr.title,
                                    artist: tr.artist,
                                    album: tr.album,
                                    duration_ms: st.duration_ms.max(tr.duration_ms).max(1000),
                                    position_ms: pos,
                                    is_playing: st.playing,
                                    local_audio_active: true,
                                    status_hint: None,
                                    image_url: tr.image_url,
                                });
                            } else if !in_crossfade_transition
                                && let Some(ref mut np) = s.now_playing
                            {
                                np.position_ms = pos;
                                np.is_playing = st.playing;
                                if st.duration_ms > 0 {
                                    np.duration_ms = st.duration_ms;
                                }
                                np.local_audio_active = true;
                            }
                        });
                    }
                    if let Some(uri) = new_uri_for_like {
                        if crossfade_busy {
                            self.pending_like_check_uri = Some(uri);
                        } else {
                            spawn_check_liked(
                                uri,
                                &mut self.checked_liked_uris,
                                &self.auth.fresh_web_token,
                                &self.http,
                                &self.snapshot,
                                &self.on_change,
                                &self.rt,
                            );
                        }
                    } else if !crossfade_busy && let Some(uri) = self.pending_like_check_uri.take()
                    {
                        spawn_check_liked(
                            uri,
                            &mut self.checked_liked_uris,
                            &self.auth.fresh_web_token,
                            &self.http,
                            &self.snapshot,
                            &self.on_change,
                            &self.rt,
                        );
                    }

                    if let Some(ref engine_uri) = st.track_uri {
                        let uri_changed =
                            self.last_session_saved_uri.as_deref() != Some(engine_uri.as_str());
                        let periodic_due = st.playing
                            && self.last_session_save_at.elapsed() >= SESSION_AUTOSAVE_INTERVAL
                            && pos.abs_diff(self.last_session_saved_pos_ms) >= 5_000;
                        if (uri_changed || periodic_due)
                            && let Some(sess) = build_persisted_session_from_snapshot(
                                &self.snapshot,
                                self.active_account_id.as_deref(),
                                self.playback_is_liked_context,
                                Some(pos),
                            )
                        {
                            self.last_session_save_at = Instant::now();
                            self.last_session_saved_uri = Some(engine_uri.clone());
                            self.last_session_saved_pos_ms = pos;
                            let dir_bg = self.eq_config_dir.clone();
                            self.rt.spawn_blocking(move || {
                                save_persisted_playback_session(&dir_bg, &sess);
                            });
                        }
                    }

                    // Mathematically optimized crossfade orchestration near the end of a track.
                    // Uses PlaybackCommand::CrossfadeNext / CrossfadeRepeatRestart so SinkBridge
                    // preserves the live 1000 ms ring cushion and captured outgoing tail.
                    let cf_ms = crate::platform::webos::audio::crossfade_ms();
                    let effective_repeat = self.repeat_wanted;

                    // Track when the current track URI was first observed so a newly started
                    // track cannot trigger an outgoing crossfade in its opening seconds.
                    if let Some(ref uri) = st.track_uri {
                        if self
                            .crossfade_orch
                            .track_seen_at
                            .as_ref()
                            .is_none_or(|(u, _)| u != uri)
                        {
                            self.crossfade_orch.track_seen_at = Some((uri.clone(), Instant::now()));
                        }
                    } else {
                        self.crossfade_orch.track_seen_at = None;
                    }

                    // Clear leaked capture state immediately if Track A transitioned naturally
                    // to Track B before our 20 ms poll observed tail_ready.
                    if let Some((ref cap_uri, _)) = self.crossfade_orch.capture_state
                        && st.track_uri.as_deref() != Some(cap_uri.as_str())
                    {
                        self.crossfade_orch.capture_state = None;
                    }

                    if let Some((ref old_uri, issued_at)) = self.crossfade_orch.handoff_pending {
                        let switched = st.track_uri.as_deref() != Some(old_uri.as_str());
                        let repeated_restart = effective_repeat == RepeatMode::Track && pos < 2_500;
                        let elapsed = issued_at.elapsed();
                        let handoff_timed_out = elapsed >= Duration::from_millis(5_000);
                        if switched || repeated_restart || handoff_timed_out {
                            let timed_out_msg = if !repeated_restart && !switched {
                                Some(format!(
                                    "[XFADE] Handoff timed out after {}ms (old_uri={}, ring={}ms) — aborting",
                                    elapsed.as_millis(),
                                    old_uri,
                                    crate::platform::webos::audio::current_ring_buffered_ms(),
                                ))
                            } else {
                                None
                            };
                            self.crossfade_orch.handoff_pending = None;
                            // Clear completed URI on Repeat-One restart so subsequent loops
                            // crossfade seamlessly instead of only the first loop.
                            if repeated_restart {
                                self.crossfade_orch.completed_uri = None;
                            } else if let Some(msg) = timed_out_msg {
                                // Handoff stalled (>5s): reopen the write-gate and clear crossfade
                                // state so audio never deadlocks or suppresses Stopped events.
                                crate::platform::webos::log_server::push_log("WARN", &msg);
                                if let Some(ref eng_ref) = self.local_engine {
                                    eng_ref.abort_crossfade_handoff();
                                } else {
                                    crate::platform::webos::audio::cancel_crossfade();
                                }
                            }
                        }
                    } else if cf_ms > 0
                        && st.playing
                        && st.duration_ms
                            > cf_ms
                                + crate::platform::webos::audio::effective_cushion_ms(cf_ms)
                                + 1_000
                    {
                        if let Some(ref uri) = st.track_uri {
                            // Never crossfade podcasts or ads.
                            let crossfade_eligible = !uri.starts_with("spotify:episode:")
                                && !uri.starts_with("spotify:ad:");
                            let rem_ms = st.duration_ms.saturating_sub(pos);
                            if !crossfade_eligible {
                                self.crossfade_orch.capture_state = None;
                            } else if self
                                .crossfade_orch
                                .capture_state
                                .as_ref()
                                .is_some_and(|(u, _)| u == uri)
                            {
                                let started_at = self
                                    .crossfade_orch
                                    .capture_state
                                    .as_ref()
                                    .map(|(_, t)| *t)
                                    .unwrap_or_else(Instant::now);
                                let tail_ready =
                                    crate::platform::webos::audio::is_crossfade_tail_ready();
                                // Scale capture timeout with cf_ms so 10–12 s crossfades never
                                // truncate prematurely on slower Wi-Fi or dual-core Cortex-A9.
                                let timeout_ms = 2_500u64 + (cf_ms as u64 / 3);
                                let timed_out =
                                    started_at.elapsed() >= Duration::from_millis(timeout_ms);
                                let ring_low = crate::platform::webos::audio::current_ring_buffered_ms() <= 450
                                    && crate::platform::webos::audio::has_captured_crossfade_tail();
                                if tail_ready || timed_out || ring_low {
                                    self.crossfade_orch.capture_state = None;
                                    self.crossfade_orch.completed_uri = Some(uri.clone());
                                    if tail_ready || crate::platform::webos::audio::has_captured_crossfade_tail() {
                                        self.crossfade_orch.handoff_pending =
                                            Some((uri.clone(), Instant::now()));
                                        crate::platform::webos::log_server::push_log(
                                            "INFO",
                                            &format!(
                                                "[XFADE] Dispatching {} (tail_ready={}, timed_out={}, elapsed={}ms, ring={}ms)",
                                                if effective_repeat == RepeatMode::Track {
                                                    "CrossfadeRepeatRestart"
                                                } else {
                                                    "CrossfadeNext"
                                                },
                                                tail_ready,
                                                timed_out,
                                                started_at.elapsed().as_millis(),
                                                crate::platform::webos::audio::current_ring_buffered_ms(),
                                            ),
                                        );
                                        if let Some(ref mut eng_mut) = self.local_engine {
                                            let cmd = if effective_repeat == RepeatMode::Track {
                                                PlaybackCommand::CrossfadeRepeatRestart
                                            } else {
                                                PlaybackCommand::CrossfadeNext
                                            };
                                            if eng_mut.execute_command(cmd).is_err() {
                                                self.crossfade_orch.handoff_pending = None;
                                                crate::platform::webos::audio::cancel_crossfade();
                                            }
                                        }
                                    } else {
                                        // No tail decoded (e.g., severe network stall): cancel
                                        // cleanly so the outgoing track is never cut short.
                                        crate::platform::webos::audio::cancel_crossfade();
                                    }
                                }
                            } else if !crate::platform::webos::audio::is_crossfade_active()
                                && pos >= 3_000
                                && self.crossfade_orch.track_seen_at.as_ref().is_some_and(
                                    |(u, t)| {
                                        u == uri && t.elapsed() >= Duration::from_millis(4_000)
                                    },
                                )
                                && rem_ms
                                    <= cf_ms
                                        + crate::platform::webos::audio::effective_cushion_ms(cf_ms)
                                        + 600
                                && self.crossfade_orch.completed_uri.as_deref()
                                    != Some(uri.as_str())
                            {
                                let has_next = {
                                    let g = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    effective_repeat != RepeatMode::Off
                                        || (!g.queue_tracks.is_empty()
                                            && g.queue_index + 1 < g.queue_tracks.len())
                                };
                                if has_next {
                                    crate::platform::webos::log_server::push_log(
                                        "INFO",
                                        &format!(
                                            "[XFADE] Trigger capture: uri={uri}, pos={pos}ms/{}ms (rem={rem_ms}ms), cf={cf_ms}ms, curve={:?}, smart_silence={}, ring={}ms",
                                            st.duration_ms,
                                            crate::platform::webos::audio::crossfade_curve(),
                                            crate::platform::webos::audio::crossfade_smart_silence(
                                            ),
                                            crate::platform::webos::audio::current_ring_buffered_ms(
                                            ),
                                        ),
                                    );
                                    crate::platform::webos::audio::begin_crossfade_capture();
                                    self.crossfade_orch.capture_state =
                                        Some((uri.clone(), Instant::now()));
                                }
                            }
                        }
                    } else if !st.playing || cf_ms == 0 {
                        self.crossfade_orch.capture_state = None;
                        self.crossfade_orch.handoff_pending = None;
                    }
                }

                // Lazy, single-in-flight, paced pagination for Liked Songs (50 tracks per page)
                // triggered when the user scrolls near the end of the loaded list.
                if self.liked_more_requested
                    && !crate::platform::webos::audio::is_crossfade_active()
                    && self.crossfade_orch.capture_state.is_none()
                    && self.crossfade_orch.handoff_pending.is_none()
                    && let Some(offset) = self.liked_next_offset
                    && self
                        .next_liked_page_at
                        .is_none_or(|due| Instant::now() >= due)
                {
                    self.liked_more_requested = false;
                    if let Ok(token) = (self.auth.fresh_web_token)() {
                        let path = format!("/me/tracks?limit=50&offset={offset}");
                        match self.rt.block_on(self.transport.get_json(&token, &path)) {
                            Ok(val) => {
                                let server_total =
                                    val.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
                                let has_next = val.get("next").and_then(Value::as_str).is_some();
                                let page = parse_saved_tracks(&val);
                                let page_len = page.len();
                                let new_len = {
                                    let mut total_after = offset;
                                    update_snapshot(&self.snapshot, &self.on_change, |s| {
                                        let saved = Arc::make_mut(&mut s.saved_tracks);
                                        let liked_set = Arc::make_mut(&mut s.liked_uris);
                                        for tr in page {
                                            if liked_set.insert(tr.uri.clone()) {
                                                saved.push(tr);
                                            }
                                        }
                                        total_after = saved.len();
                                        if server_total > 0 {
                                            s.saved_tracks_total = server_total.max(total_after);
                                        }
                                        s.saved_tracks_syncing = false;
                                        if s.active_context_kind == Some(LiveItemKind::LikedSongs) {
                                            s.active_tracks = Arc::clone(&s.saved_tracks);
                                            s.active_list_subtitle = format!(
                                                "Ваша медиатека • {} треков",
                                                s.saved_tracks_total.max(total_after)
                                            );
                                        }
                                    });
                                    total_after
                                };
                                let next_off = offset + page_len;
                                self.liked_next_offset = if has_next
                                    && page_len > 0
                                    && next_off < server_total.max(next_off + 1)
                                {
                                    Some(next_off)
                                } else {
                                    None
                                };
                                self.next_liked_page_at = Some(Instant::now() + LIKED_PAGE_PACING);
                                let next_off_dbg = self.liked_next_offset;
                                log_server::push_log(
                                    "INFO",
                                    &format!(
                                        "[LIVE] Lazy-loaded Liked Songs page offset={offset} (+{page_len} -> {new_len}/{server_total}, next={next_off_dbg:?})"
                                    ),
                                );
                                // Match upstream Spotifast checkpoint cadence: persist every 500 tracks or on completion.
                                let should_checkpoint = self.liked_next_offset.is_none()
                                    || new_len.saturating_sub(self.liked_saved_through)
                                        >= LIKED_CHECKPOINT_STRIDE;
                                if should_checkpoint && let Some(ref acc) = self.active_account_id {
                                    self.liked_saved_through = new_len;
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
                            Err(e) => {
                                self.next_liked_page_at =
                                    Some(Instant::now() + Duration::from_secs(5));
                                update_snapshot(&self.snapshot, &self.on_change, |s| {
                                    s.saved_tracks_syncing = false;
                                });
                                log_server::push_log(
                                    "WARN",
                                    &format!(
                                        "[LIVE] Liked Songs lazy page failed at offset={offset}: {e}"
                                    ),
                                );
                            }
                        }
                    } else {
                        update_snapshot(&self.snapshot, &self.on_change, |s| {
                            s.saved_tracks_syncing = false;
                        });
                    }
                }
                return Some((None, false));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        };

        if self.shutdown.load(Ordering::SeqCst) {
            return None;
        }

        let is_mutating_cmd = !matches!(
            cmd,
            LiveCommand::RequestCover(_) | LiveCommand::RequestCoverHighRes(_)
        );

        Some((Some(cmd), is_mutating_cmd))
    }

    fn save_session_on_shutdown(&mut self) {
        let final_pos = self
            .local_engine
            .as_ref()
            .filter(|e| e.has_live_player())
            .map(|e| e.effective_position_ms(Instant::now()));
        if let Some(sess) = build_persisted_session_from_snapshot(
            &self.snapshot,
            self.active_account_id.as_deref(),
            self.playback_is_liked_context,
            final_pos,
        ) {
            save_persisted_playback_session(&self.eq_config_dir, &sess);
        }
    }

    fn dispatch_command(&mut self, cmd: LiveCommand) {
        match cmd {
            LiveCommand::ClearSession
            | LiveCommand::RefreshAll { .. }
            | LiveCommand::LoadLibrarySection(_)
            | LiveCommand::OpenLikedSongs
            | LiveCommand::LoadMoreLikedSongs
            | LiveCommand::OpenPlaylist { .. }
            | LiveCommand::OpenAlbum { .. }
            | LiveCommand::OpenArtist { .. } => self.handle_catalog_command(cmd),
            LiveCommand::PlayTracks { .. }
            | LiveCommand::JumpToQueueIndex(_)
            | LiveCommand::Play
            | LiveCommand::Pause
            | LiveCommand::TogglePlayPause
            | LiveCommand::NextTrack
            | LiveCommand::PrevTrack
            | LiveCommand::SeekToMs(_)
            | LiveCommand::SeekRelativeMs(_)
            | LiveCommand::SetShuffle(_)
            | LiveCommand::SetRepeat(_)
            | LiveCommand::SetCrossfadeMs(_)
            | LiveCommand::SetCrossfadeCurve(_)
            | LiveCommand::SetCrossfadeSmartSilence(_) => self.handle_playback_command(cmd),
            _ => self.handle_misc_command(cmd),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_live_worker(
    rt: Arc<tokio::runtime::Runtime>,
    http: reqwest::Client,
    cache_dir: PathBuf,
    auth: AuthTokenFetcher,
    snapshot: Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    cmd_rx: mpsc::Receiver<LiveCommand>,
    shutdown: Arc<AtomicBool>,
    cover_fail_counts: Arc<Mutex<HashMap<String, u8>>>,
) {
    let mut ctx = WorkerCtx::init(
        rt,
        http,
        cache_dir,
        auth,
        snapshot,
        on_change,
        cmd_rx,
        shutdown,
        cover_fail_counts,
    );
    while let Some((maybe_cmd, _is_mutating_cmd)) = ctx.poll_next_command() {
        if let Some(cmd) = maybe_cmd {
            ctx.dispatch_command(cmd);
        }
    }
    ctx.save_session_on_shutdown();
}
