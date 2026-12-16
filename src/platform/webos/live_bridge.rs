//! Live Spotify Web API + local `librespot` playback bridge for LG webOS 3.5.
//!
//! Mirrors upstream Spotifast's API quota discipline (`src/api/client.rs` &
//! `src/account_cache.rs`):
//! - Account-scoped on-disk snapshot cache (`account_cache::read`/`write`) so
//!   restarts render the verified account's library instantly with zero API calls.
//! - Shared `429 Too Many Requests` `Retry-After` cooldown (`MAX_RETRY_AFTER = 30s`,
//!   `RATE_LIMIT_RETRIES = 3`) across all requests.
//! - Lazy, on-demand loading for library tabs (Albums, Artists, Podcasts) and
//!   per-ID in-memory tracklist cache — repeated tab/playlist switches make 0 API calls.
//! - Zero background Web API polling loops.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use librespot_core::authentication::Credentials;
use librespot_core::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::account_cache;
use crate::platform::webos::log_server;
use crate::platform::webos::player_engine::{EngineConfig, PlaybackCommand, WebOsPlaybackEngine};

const SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1";
const RATE_LIMIT_RETRIES: u32 = 3;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);
const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(120);

/// Kind of catalog card displayed on Home / Library / Sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LiveItemKind {
    LikedSongs,
    Playlist,
    Album,
    Artist,
    Podcast,
    Track,
}

/// Real Spotify card item for Home, Library, and Sidebar lists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveCardItem {
    pub id: String,
    pub uri: String,
    pub title: String,
    pub subtitle: String,
    pub image_url: Option<String>,
    pub kind: LiveItemKind,
}

/// Real Spotify track row for Playlist, Album, Artist, Liked Songs, and Search views.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTrackItem {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub image_url: Option<String>,
}

impl LiveTrackItem {
    #[must_use]
    pub fn duration_label(&self) -> String {
        let total_secs = self.duration_ms / 1000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins}:{secs:02}")
    }
}

/// Persisted account-scoped catalog snapshot (stored via `crate::account_cache`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedCatalog {
    display_name: Option<String>,
    home_cards: Vec<LiveCardItem>,
    playlists: Vec<LiveCardItem>,
    albums: Vec<LiveCardItem>,
    artists: Vec<LiveCardItem>,
    podcasts: Vec<LiveCardItem>,
    saved_tracks: Vec<LiveTrackItem>,
}

/// Live playback state reflected in the droplet tab and full-screen player sheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveNowPlaying {
    pub uri: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub position_ms: u32,
    pub is_playing: bool,
    pub local_audio_active: bool,
    pub status_hint: Option<String>,
}

/// Thread-safe snapshot of real Spotify account data rendered by `tv_ui.rs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveCatalogSnapshot {
    pub signed_in: bool,
    pub loading: bool,
    pub last_error: Option<String>,
    pub display_name: Option<String>,
    pub home_cards: Vec<LiveCardItem>,
    pub playlists: Vec<LiveCardItem>,
    pub albums: Vec<LiveCardItem>,
    pub artists: Vec<LiveCardItem>,
    pub podcasts: Vec<LiveCardItem>,
    pub saved_tracks: Vec<LiveTrackItem>,
    pub active_list_title: String,
    pub active_list_subtitle: String,
    pub active_tracks: Vec<LiveTrackItem>,
    pub now_playing: Option<LiveNowPlaying>,
}

/// Library category loaded lazily on demand to preserve Spotify API quota.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveLibrarySection {
    Albums,
    Artists,
    Podcasts,
}

/// Commands dispatched from `tv_ui.rs` / `shell.rs` to [`WebOsLiveBridge`].
#[derive(Clone, Debug)]
pub enum LiveCommand {
    RefreshAll {
        account_id: Option<String>,
        display_name: Option<String>,
    },
    LoadLibrarySection(LiveLibrarySection),
    OpenLikedSongs,
    OpenPlaylist {
        id: String,
        title: String,
        subtitle: String,
    },
    OpenAlbum {
        id: String,
        title: String,
        subtitle: String,
    },
    OpenArtist {
        id: String,
        name: String,
    },
    PlayTracks {
        uris: Vec<String>,
        start_index: usize,
        track: LiveTrackItem,
    },
    TogglePlayPause,
    NextTrack,
    PrevTrack,
    SeekRelativeMs(i64),
    ClearSession,
}

/// Callback pair provided by `shell.rs` so the live bridge can obtain fresh
/// tokens and optional `librespot` playback credentials from `TvAuthCompanion`.
pub struct AuthTokenFetcher {
    pub fresh_web_token: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    pub playback_credentials: Arc<dyn Fn() -> Option<Credentials> + Send + Sync>,
}

/// Shared Spotify Web API rate-limit coordinator matching `src/api/client.rs`.
struct QuotaTransport {
    http: reqwest::Client,
    cooldown_until: Instant,
}

impl QuotaTransport {
    fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            cooldown_until: Instant::now(),
        }
    }

    async fn wait_cooldown(&self) {
        let now = Instant::now();
        if self.cooldown_until > now {
            let wait = (self.cooldown_until - now).min(MAX_RETRY_AFTER);
            tokio::time::sleep(wait).await;
        }
    }

    async fn get_json(&mut self, token: &str, path: &str) -> Result<Value, String> {
        let url = format!("{SPOTIFY_API_BASE}{path}");
        for attempt in 0..=RATE_LIMIT_RETRIES {
            self.wait_cooldown().await;
            let resp = self
                .http
                .get(&url)
                .bearer_auth(token)
                .timeout(Duration::from_secs(12))
                .send()
                .await
                .map_err(|e| format!("network error: {e}"))?;
            let status = resp.status();
            if status.as_u16() == 429 {
                let retry_after = parse_retry_after(resp.headers());
                self.cooldown_until = Instant::now() + retry_after;
                log_server::push_log(
                    "WARN",
                    &format!(
                        "[LIVE] Spotify 429 rate limit on {path}; cooling down for {}s (attempt {}/{})",
                        retry_after.as_secs(),
                        attempt + 1,
                        RATE_LIMIT_RETRIES + 1
                    ),
                );
                if attempt < RATE_LIMIT_RETRIES {
                    continue;
                }
                return Err(format!(
                    "Rate limited (429), retry after {}s",
                    retry_after.as_secs()
                ));
            }
            if status.as_u16() == 204 {
                return Ok(Value::Null);
            }
            if !status.is_success() {
                return Err(format!("HTTP {}", status.as_u16()));
            }
            return resp
                .json::<Value>()
                .await
                .map_err(|e| format!("json parse error: {e}"));
        }
        Err("Rate limited (429)".to_string())
    }

    async fn put_empty(&mut self, token: &str, path: &str) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}{path}");
        let resp = self
            .http
            .put(&url)
            .bearer_auth(token)
            .header("Content-Length", "0")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.cooldown_until = Instant::now() + wait;
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }

    async fn post_empty(&mut self, token: &str, path: &str) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}{path}");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header("Content-Length", "0")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.cooldown_until = Instant::now() + wait;
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }

    async fn connect_play_uris(
        &mut self,
        token: &str,
        uris: &[String],
        start_index: usize,
    ) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}/me/player/play");
        let body = serde_json::json!({
            "uris": uris,
            "offset": { "position": start_index.min(uris.len().saturating_sub(1)) }
        });
        let resp = self
            .http
            .put(&url)
            .bearer_auth(token)
            .json(&body)
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.cooldown_until = Instant::now() + wait;
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .map(|d| d.clamp(Duration::from_secs(1), MAX_RETRY_AFTER))
        .unwrap_or(Duration::from_secs(3))
}

/// Background worker managing live Spotify API reads and playback on webOS 3.5.
pub struct WebOsLiveBridge {
    snapshot: Arc<Mutex<LiveCatalogSnapshot>>,
    cmd_tx: mpsc::Sender<LiveCommand>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl WebOsLiveBridge {
    #[must_use]
    pub fn start(
        http: reqwest::Client,
        cache_dir: PathBuf,
        auth: AuthTokenFetcher,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let snapshot = Arc::new(Mutex::new(LiveCatalogSnapshot::default()));
        let (cmd_tx, cmd_rx) = mpsc::channel::<LiveCommand>();
        let shutdown = Arc::new(AtomicBool::new(false));

        let snap_worker = Arc::clone(&snapshot);
        let shutdown_worker = Arc::clone(&shutdown);
        let worker = thread::Builder::new()
            .name("webos-live-bridge".to_string())
            .spawn(move || {
                run_live_worker(
                    http,
                    cache_dir,
                    auth,
                    snap_worker,
                    on_change,
                    cmd_rx,
                    shutdown_worker,
                );
            })
            .ok();

        Self {
            snapshot,
            cmd_tx,
            shutdown,
            worker,
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> LiveCatalogSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn send(&self, cmd: LiveCommand) {
        let _ = self.cmd_tx.send(cmd);
    }
}

impl Drop for WebOsLiveBridge {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.send(LiveCommand::ClearSession);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

fn update_snapshot(
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
    mutate: impl FnOnce(&mut LiveCatalogSnapshot),
) {
    {
        let mut guard = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        mutate(&mut guard);
    }
    if let Some(cb) = on_change {
        cb();
    }
}

fn run_live_worker(
    http: reqwest::Client,
    cache_dir: PathBuf,
    auth: AuthTokenFetcher,
    snapshot: Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    cmd_rx: mpsc::Receiver<LiveCommand>,
    shutdown: Arc<AtomicBool>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            log_server::push_log(
                "ERROR",
                &format!("[LIVE] Failed to create tokio runtime: {e}"),
            );
            return;
        }
    };

    let cache_path = cache_dir.join("webos_live_catalog.json");
    let mut transport = QuotaTransport::new(http);
    let mut local_engine: Option<WebOsPlaybackEngine> = None;
    let mut tracklist_cache: HashMap<String, Vec<LiveTrackItem>> = HashMap::new();
    let mut loaded_albums = false;
    let mut loaded_artists = false;
    let mut loaded_podcasts = false;
    let mut last_refresh_at: Option<Instant> = None;
    let mut active_account_id: Option<String> = None;

    while !shutdown.load(Ordering::SeqCst) {
        let cmd = match cmd_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(cmd) => cmd,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(ref engine) = local_engine
                    && engine.has_live_player()
                {
                    let st = engine.state_snapshot();
                    let pos = engine.effective_position_ms(Instant::now());
                    update_snapshot(&snapshot, &on_change, |s| {
                        if let Some(ref mut np) = s.now_playing {
                            np.position_ms = pos;
                            np.is_playing = st.playing;
                            if st.duration_ms > 0 {
                                np.duration_ms = st.duration_ms;
                            }
                            np.local_audio_active = true;
                        }
                    });
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        match cmd {
            LiveCommand::ClearSession => {
                local_engine = None;
                tracklist_cache.clear();
                loaded_albums = false;
                loaded_artists = false;
                loaded_podcasts = false;
                last_refresh_at = None;
                active_account_id = None;
                update_snapshot(&snapshot, &on_change, |s| {
                    *s = LiveCatalogSnapshot::default();
                });
            }
            LiveCommand::RefreshAll {
                account_id,
                display_name,
            } => {
                if let Some(ref acc) = account_id {
                    active_account_id = Some(acc.clone());
                    // 1. Instant account-scoped disk cache restore (0 API calls), matching upstream `account_cache`.
                    if let Some(cached) =
                        rt.block_on(account_cache::read::<PersistedCatalog>(&cache_path, acc))
                    {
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
                        loaded_albums = !cached.albums.is_empty();
                        loaded_artists = !cached.artists.is_empty();
                        loaded_podcasts = !cached.podcasts.is_empty();
                        update_snapshot(&snapshot, &on_change, |s| {
                            s.signed_in = true;
                            s.display_name = cached.display_name.or_else(|| display_name.clone());
                            s.home_cards = cached.home_cards;
                            s.playlists = cached.playlists;
                            s.albums = cached.albums;
                            s.artists = cached.artists;
                            s.podcasts = cached.podcasts;
                            if s.active_tracks.is_empty() && !cached.saved_tracks.is_empty() {
                                s.active_list_title = "Любимые треки".to_string();
                                s.active_list_subtitle = format!(
                                    "Ваша медиатека • {} треков",
                                    cached.saved_tracks.len()
                                );
                                s.active_tracks = cached.saved_tracks.clone();
                            }
                            s.saved_tracks = cached.saved_tracks;
                        });
                    }
                }

                // Respect minimum refresh interval to avoid burning Spotify Web API quota.
                if let Some(last) = last_refresh_at
                    && last.elapsed() < MIN_REFRESH_INTERVAL
                {
                    continue;
                }

                update_snapshot(&snapshot, &on_change, |s| {
                    s.signed_in = true;
                    s.loading = s.playlists.is_empty();
                    s.last_error = None;
                    if s.display_name.is_none() {
                        s.display_name = display_name.clone();
                    }
                });

                let token = match (auth.fresh_web_token)() {
                    Ok(t) => t,
                    Err(e) => {
                        log_server::push_log(
                            "WARN",
                            &format!("[LIVE] Could not get Spotify web token: {e}"),
                        );
                        update_snapshot(&snapshot, &on_change, |s| {
                            s.loading = false;
                            s.last_error = Some(e);
                        });
                        continue;
                    }
                };

                rt.block_on(refresh_core_catalog(
                    &mut transport,
                    &token,
                    &snapshot,
                    &on_change,
                    display_name,
                ));
                last_refresh_at = Some(Instant::now());

                if let Some(ref acc) = active_account_id {
                    persist_snapshot(&rt, &cache_path, acc, &snapshot);
                }

                if local_engine.is_none()
                    && let Some(creds) = (auth.playback_credentials)()
                {
                    local_engine = rt.block_on(try_start_local_engine(creds, on_change.clone()));
                }
            }
            LiveCommand::LoadLibrarySection(section) => {
                let already = match section {
                    LiveLibrarySection::Albums => loaded_albums,
                    LiveLibrarySection::Artists => loaded_artists,
                    LiveLibrarySection::Podcasts => loaded_podcasts,
                };
                if already {
                    continue;
                }
                let Ok(token) = (auth.fresh_web_token)() else {
                    continue;
                };
                match section {
                    LiveLibrarySection::Albums => {
                        if let Ok(val) =
                            rt.block_on(transport.get_json(&token, "/me/albums?limit=20"))
                        {
                            let albums = parse_saved_albums(&val);
                            loaded_albums = true;
                            log_server::push_log(
                                "INFO",
                                &format!("[LIVE] Lazy-loaded {} saved albums", albums.len()),
                            );
                            update_snapshot(&snapshot, &on_change, |s| s.albums = albums);
                        }
                    }
                    LiveLibrarySection::Artists => {
                        if let Ok(val) = rt.block_on(
                            transport.get_json(&token, "/me/following?type=artist&limit=20"),
                        ) {
                            let artists = parse_followed_artists(&val);
                            loaded_artists = true;
                            log_server::push_log(
                                "INFO",
                                &format!("[LIVE] Lazy-loaded {} followed artists", artists.len()),
                            );
                            update_snapshot(&snapshot, &on_change, |s| s.artists = artists);
                        }
                    }
                    LiveLibrarySection::Podcasts => {
                        if let Ok(val) =
                            rt.block_on(transport.get_json(&token, "/me/shows?limit=20"))
                        {
                            let shows = parse_saved_shows(&val);
                            loaded_podcasts = true;
                            log_server::push_log(
                                "INFO",
                                &format!("[LIVE] Lazy-loaded {} saved podcasts", shows.len()),
                            );
                            update_snapshot(&snapshot, &on_change, |s| s.podcasts = shows);
                        }
                    }
                }
                if let Some(ref acc) = active_account_id {
                    persist_snapshot(&rt, &cache_path, acc, &snapshot);
                }
            }
            LiveCommand::OpenLikedSongs => {
                let tracks = snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .saved_tracks
                    .clone();
                let count = tracks.len();
                update_snapshot(&snapshot, &on_change, |s| {
                    s.active_list_title = "Любимые треки".to_string();
                    s.active_list_subtitle = format!("Ваша медиатека • {count} треков");
                    s.active_tracks = tracks;
                });
            }
            LiveCommand::OpenPlaylist {
                id,
                title,
                subtitle,
            } => {
                let cache_key = format!("playlist:{id}");
                if let Some(cached) = tracklist_cache.get(&cache_key).cloned() {
                    let n = cached.len();
                    update_snapshot(&snapshot, &on_change, |s| {
                        s.active_list_title = title;
                        s.active_list_subtitle = format!("{subtitle} • {n} треков");
                        s.active_tracks = cached;
                    });
                    continue;
                }
                update_snapshot(&snapshot, &on_change, |s| {
                    s.active_list_title = title.clone();
                    s.active_list_subtitle = format!("{subtitle} • Загрузка...");
                    s.active_tracks.clear();
                });
                if let Ok(token) = (auth.fresh_web_token)() {
                    match rt.block_on(fetch_playlist_tracks(&mut transport, &token, &id)) {
                        Ok(list) => {
                            let n = list.len();
                            tracklist_cache.insert(cache_key, list.clone());
                            update_snapshot(&snapshot, &on_change, |s| {
                                s.active_list_title = title;
                                s.active_list_subtitle = format!("{subtitle} • {n} треков");
                                s.active_tracks = list;
                            });
                        }
                        Err(e) => {
                            update_snapshot(&snapshot, &on_change, |s| {
                                s.active_list_subtitle = format!("Ошибка загрузки: {e}");
                            });
                        }
                    }
                }
            }
            LiveCommand::OpenAlbum {
                id,
                title,
                subtitle,
            } => {
                let cache_key = format!("album:{id}");
                if let Some(cached) = tracklist_cache.get(&cache_key).cloned() {
                    let n = cached.len();
                    update_snapshot(&snapshot, &on_change, |s| {
                        s.active_list_title = title;
                        s.active_list_subtitle = format!("{subtitle} • {n} треков");
                        s.active_tracks = cached;
                    });
                    continue;
                }
                update_snapshot(&snapshot, &on_change, |s| {
                    s.active_list_title = title.clone();
                    s.active_list_subtitle = format!("{subtitle} • Загрузка...");
                    s.active_tracks.clear();
                });
                if let Ok(token) = (auth.fresh_web_token)() {
                    match rt.block_on(fetch_album_tracks(&mut transport, &token, &id, &title)) {
                        Ok(list) => {
                            let n = list.len();
                            tracklist_cache.insert(cache_key, list.clone());
                            update_snapshot(&snapshot, &on_change, |s| {
                                s.active_list_title = title;
                                s.active_list_subtitle = format!("{subtitle} • {n} треков");
                                s.active_tracks = list;
                            });
                        }
                        Err(e) => {
                            update_snapshot(&snapshot, &on_change, |s| {
                                s.active_list_subtitle = format!("Ошибка загрузки: {e}");
                            });
                        }
                    }
                }
            }
            LiveCommand::OpenArtist { id, name } => {
                let cache_key = format!("artist:{id}");
                if let Some(cached) = tracklist_cache.get(&cache_key).cloned() {
                    let n = cached.len();
                    update_snapshot(&snapshot, &on_change, |s| {
                        s.active_list_title = name;
                        s.active_list_subtitle = format!("Популярные треки • {n}");
                        s.active_tracks = cached;
                    });
                    continue;
                }
                update_snapshot(&snapshot, &on_change, |s| {
                    s.active_list_title = name.clone();
                    s.active_list_subtitle = "Популярные треки • Загрузка...".to_string();
                    s.active_tracks.clear();
                });
                if let Ok(token) = (auth.fresh_web_token)() {
                    match rt.block_on(fetch_artist_top_tracks(&mut transport, &token, &id)) {
                        Ok(list) => {
                            let n = list.len();
                            tracklist_cache.insert(cache_key, list.clone());
                            update_snapshot(&snapshot, &on_change, |s| {
                                s.active_list_title = name;
                                s.active_list_subtitle = format!("Популярные треки • {n}");
                                s.active_tracks = list;
                            });
                        }
                        Err(e) => {
                            update_snapshot(&snapshot, &on_change, |s| {
                                s.active_list_subtitle = format!("Ошибка загрузки: {e}");
                            });
                        }
                    }
                }
            }
            LiveCommand::PlayTracks {
                uris,
                start_index,
                track,
            } => {
                if local_engine.is_none()
                    && let Some(creds) = (auth.playback_credentials)()
                {
                    local_engine = rt.block_on(try_start_local_engine(creds, on_change.clone()));
                }

                let mut played_locally = false;
                let mut status_hint: Option<String> = None;

                if let Some(ref mut engine) = local_engine
                    && engine.has_live_player()
                {
                    engine.set_queue(uris.clone(), start_index);
                    match engine.execute_command(PlaybackCommand::LoadUri {
                        uri: track.uri.clone(),
                        start_ms: 0,
                    }) {
                        Ok(_) => {
                            played_locally = true;
                            log_server::push_log(
                                "INFO",
                                &format!("[LIVE] Playing locally on TV: {}", track.title),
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

                if !played_locally && let Ok(token) = (auth.fresh_web_token)() {
                    match rt.block_on(transport.connect_play_uris(&token, &uris, start_index)) {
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

                update_snapshot(&snapshot, &on_change, |s| {
                    s.now_playing = Some(LiveNowPlaying {
                        uri: Some(track.uri),
                        title: track.title,
                        artist: track.artist,
                        album: track.album,
                        duration_ms: track.duration_ms.max(1000),
                        position_ms: 0,
                        is_playing: true,
                        local_audio_active: played_locally,
                        status_hint,
                    });
                });
            }
            LiveCommand::TogglePlayPause => {
                let currently_playing = snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .now_playing
                    .as_ref()
                    .is_some_and(|np| np.is_playing);

                if let Some(ref mut engine) = local_engine
                    && engine.has_live_player()
                {
                    let cmd = if currently_playing {
                        PlaybackCommand::Pause
                    } else {
                        PlaybackCommand::Play
                    };
                    let _ = engine.execute_command(cmd);
                } else if let Ok(token) = (auth.fresh_web_token)() {
                    let path = if currently_playing {
                        "/me/player/pause"
                    } else {
                        "/me/player/play"
                    };
                    let _ = rt.block_on(transport.put_empty(&token, path));
                }

                update_snapshot(&snapshot, &on_change, |s| {
                    if let Some(ref mut np) = s.now_playing {
                        np.is_playing = !currently_playing;
                    }
                });
            }
            LiveCommand::NextTrack => {
                if let Some(ref mut engine) = local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::Next);
                } else if let Ok(token) = (auth.fresh_web_token)() {
                    let _ = rt.block_on(transport.post_empty(&token, "/me/player/next"));
                }
            }
            LiveCommand::PrevTrack => {
                if let Some(ref mut engine) = local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::Previous);
                } else if let Ok(token) = (auth.fresh_web_token)() {
                    let _ = rt.block_on(transport.post_empty(&token, "/me/player/previous"));
                }
            }
            LiveCommand::SeekRelativeMs(delta) => {
                let target_ms = snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .now_playing
                    .as_ref()
                    .map(|np| {
                        let cur = np.position_ms as i64;
                        let max = np.duration_ms as i64;
                        (cur + delta).clamp(0, max) as u32
                    })
                    .unwrap_or(0);

                if let Some(ref mut engine) = local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::Seek(target_ms));
                } else if let Ok(token) = (auth.fresh_web_token)() {
                    let _ = rt.block_on(
                        transport
                            .put_empty(&token, &format!("/me/player/seek?position_ms={target_ms}")),
                    );
                }

                update_snapshot(&snapshot, &on_change, |s| {
                    if let Some(ref mut np) = s.now_playing {
                        np.position_ms = target_ms;
                    }
                });
            }
        }
    }
}

fn persist_snapshot(
    rt: &tokio::runtime::Runtime,
    path: &std::path::Path,
    account_id: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
) {
    let persisted = {
        let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        PersistedCatalog {
            display_name: g.display_name.clone(),
            home_cards: g.home_cards.clone(),
            playlists: g.playlists.clone(),
            albums: g.albums.clone(),
            artists: g.artists.clone(),
            podcasts: g.podcasts.clone(),
            saved_tracks: g.saved_tracks.clone(),
        }
    };
    let cache = account_cache::Cache::new(account_id.to_string(), persisted);
    if let Err(e) = rt.block_on(account_cache::write(path, &cache)) {
        log_server::push_log(
            "WARN",
            &format!("[LIVE] Failed to persist account_cache snapshot: {e}"),
        );
    }
}

async fn try_start_local_engine(
    creds: Credentials,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Option<WebOsPlaybackEngine> {
    let config = EngineConfig::default();
    let session_cfg = config.build_session_config(None);
    let cache = config.open_cache().ok();
    let session = Session::new(session_cfg, cache);
    match session.connect(creds, true).await {
        Ok(()) => {
            let mut engine = WebOsPlaybackEngine::new(config);
            if let Some(cb) = on_change {
                engine.set_notify(Some(Arc::new(move |_| cb())));
            }
            match engine.start_local_player(session) {
                Ok(_) => {
                    log_server::push_log(
                        "INFO",
                        "[LIVE] Local webOS librespot audio player started (48 kHz SDL2)",
                    );
                    Some(engine)
                }
                Err(e) => {
                    log_server::push_log(
                        "WARN",
                        &format!("[LIVE] Failed to start local webOS player: {e}"),
                    );
                    None
                }
            }
        }
        Err(e) => {
            log_server::push_log(
                "WARN",
                &format!("[LIVE] librespot session connect failed: {e}"),
            );
            None
        }
    }
}

/// Fetches only the minimal initial catalog (playlists, liked tracks, recently played)
/// to stay well within Spotify Web API rate limits. Albums, artists, and podcasts are
/// lazy-loaded only when the user opens those tabs.
async fn refresh_core_catalog(
    transport: &mut QuotaTransport,
    token: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
    display_name: Option<String>,
) {
    log_server::push_log(
        "INFO",
        "[LIVE] Fetching core Spotify catalog (3 quota-friendly requests)...",
    );

    let playlists_res = transport.get_json(token, "/me/playlists?limit=20").await;
    let saved_res = transport.get_json(token, "/me/tracks?limit=30").await;
    let recent_res = transport
        .get_json(token, "/me/player/recently-played?limit=16")
        .await;

    let saved_tracks = saved_res
        .as_ref()
        .ok()
        .map(parse_saved_tracks)
        .unwrap_or_default();

    let mut playlists = Vec::new();
    playlists.push(LiveCardItem {
        id: "liked".to_string(),
        uri: "spotify:collection:tracks".to_string(),
        title: "Любимые треки".to_string(),
        subtitle: format!("{} треков", saved_tracks.len()),
        image_url: None,
        kind: LiveItemKind::LikedSongs,
    });
    if let Ok(ref v) = playlists_res {
        playlists.extend(parse_playlists(v));
    }

    let recent_cards = recent_res
        .as_ref()
        .ok()
        .map(parse_recent_cards)
        .unwrap_or_default();

    let mut home_cards: Vec<LiveCardItem> = Vec::with_capacity(8);
    for card in playlists.iter().take(4) {
        home_cards.push(card.clone());
    }
    for card in recent_cards {
        if home_cards.len() >= 8 {
            break;
        }
        if !home_cards.iter().any(|c| c.uri == card.uri) {
            home_cards.push(card);
        }
    }
    for card in playlists.iter().skip(4) {
        if home_cards.len() >= 8 {
            break;
        }
        home_cards.push(card.clone());
    }

    let err = if playlists_res.is_err() && saved_res.is_err() && recent_res.is_err() {
        playlists_res.err()
    } else {
        None
    };

    log_server::push_log(
        "INFO",
        &format!(
            "[LIVE] Core catalog synced: user={:?} playlists={} liked_tracks={} home_cards={}",
            display_name,
            playlists.len(),
            saved_tracks.len(),
            home_cards.len(),
        ),
    );

    update_snapshot(snapshot, on_change, |s| {
        s.signed_in = true;
        s.loading = false;
        s.last_error = err;
        if display_name.is_some() {
            s.display_name = display_name;
        }
        s.home_cards = home_cards;
        s.playlists = playlists;
        if s.active_tracks.is_empty() && !saved_tracks.is_empty() {
            s.active_list_title = "Любимые треки".to_string();
            s.active_list_subtitle = format!("Ваша медиатека • {} треков", saved_tracks.len());
            s.active_tracks = saved_tracks.clone();
        }
        s.saved_tracks = saved_tracks;
    });
}

async fn fetch_playlist_tracks(
    transport: &mut QuotaTransport,
    token: &str,
    playlist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    let val = transport
        .get_json(token, &format!("/playlists/{playlist_id}/tracks?limit=30"))
        .await?;
    Ok(parse_saved_tracks(&val))
}

async fn fetch_album_tracks(
    transport: &mut QuotaTransport,
    token: &str,
    album_id: &str,
    album_name: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    let val = transport
        .get_json(token, &format!("/albums/{album_id}/tracks?limit=30"))
        .await?;
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            if let Some(mut track) = parse_track_object(item) {
                if track.album.is_empty() {
                    track.album = album_name.to_string();
                }
                out.push(track);
            }
        }
    }
    Ok(out)
}

async fn fetch_artist_top_tracks(
    transport: &mut QuotaTransport,
    token: &str,
    artist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    let val = transport
        .get_json(token, &format!("/artists/{artist_id}/top-tracks"))
        .await?;
    let mut out = Vec::new();
    if let Some(tracks) = val.get("tracks").and_then(Value::as_array) {
        for item in tracks {
            if let Some(track) = parse_track_object(item) {
                out.push(track);
            }
        }
    }
    Ok(out)
}

fn first_image_url(val: &Value) -> Option<String> {
    val.get("images")
        .and_then(Value::as_array)
        .and_then(|arr| arr.last().or_else(|| arr.first()))
        .and_then(|img| img.get("url"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn join_artists(val: &Value) -> String {
    val.get("artists")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn parse_track_object(track: &Value) -> Option<LiveTrackItem> {
    let uri = track.get("uri").and_then(Value::as_str)?.to_string();
    let title = track.get("name").and_then(Value::as_str)?.to_string();
    let artist = join_artists(track);
    let album = track
        .get("album")
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let duration_ms = track
        .get("duration_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let image_url = track.get("album").and_then(first_image_url);
    Some(LiveTrackItem {
        uri,
        title,
        artist,
        album,
        duration_ms,
        image_url,
    })
}

fn parse_saved_tracks(val: &Value) -> Vec<LiveTrackItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            if let Some(track_obj) = item.get("track")
                && let Some(track) = parse_track_object(track_obj)
            {
                out.push(track);
            }
        }
    }
    out
}

fn parse_playlists(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let owner = item
                .get("owner")
                .and_then(|o| o.get("display_name"))
                .and_then(Value::as_str)
                .unwrap_or("Плейлист");
            let total = item
                .get("tracks")
                .and_then(|t| t.get("total"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let uri = item
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle: format!("{owner} • {total} треков"),
                image_url: first_image_url(item),
                kind: LiveItemKind::Playlist,
            });
        }
    }
    out
}

fn parse_saved_albums(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            let Some(album) = item.get("album") else {
                continue;
            };
            let Some(id) = album.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = album.get("name").and_then(Value::as_str) else {
                continue;
            };
            let artist = join_artists(album);
            let uri = album
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle: if artist.is_empty() {
                    "Альбом".to_string()
                } else {
                    artist
                },
                image_url: first_image_url(album),
                kind: LiveItemKind::Album,
            });
        }
    }
    out
}

fn parse_followed_artists(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val
        .get("artists")
        .and_then(|a| a.get("items"))
        .and_then(Value::as_array)
    {
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let uri = item
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle: "Исполнитель".to_string(),
                image_url: first_image_url(item),
                kind: LiveItemKind::Artist,
            });
        }
    }
    out
}

fn parse_saved_shows(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            let Some(show) = item.get("show") else {
                continue;
            };
            let Some(id) = show.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = show.get("name").and_then(Value::as_str) else {
                continue;
            };
            let publisher = show
                .get("publisher")
                .and_then(Value::as_str)
                .unwrap_or("Подкаст");
            let uri = show
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle: publisher.to_string(),
                image_url: first_image_url(show),
                kind: LiveItemKind::Podcast,
            });
        }
    }
    out
}

fn parse_recent_cards(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            let Some(track_obj) = item.get("track") else {
                continue;
            };
            let Some(track) = parse_track_object(track_obj) else {
                continue;
            };
            let id = track_obj
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or(&track.uri)
                .to_string();
            out.push(LiveCardItem {
                id,
                uri: track.uri,
                title: track.title,
                subtitle: track.artist,
                image_url: track.image_url,
                kind: LiveItemKind::Track,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_playlists_and_tracks_from_spotify_json() {
        let pl_json = serde_json::json!({
            "items": [{
                "id": "pl123",
                "uri": "spotify:playlist:pl123",
                "name": "Мой микс",
                "owner": { "display_name": "Dizhuen" },
                "tracks": { "total": 42 },
                "images": [{ "url": "https://img/1.jpg" }]
            }]
        });
        let pls = parse_playlists(&pl_json);
        assert_eq!(pls.len(), 1);
        assert_eq!(pls[0].title, "Мой микс");
        assert_eq!(pls[0].subtitle, "Dizhuen • 42 треков");

        let tr_json = serde_json::json!({
            "items": [{
                "track": {
                    "uri": "spotify:track:abc",
                    "name": "Test Song",
                    "duration_ms": 215000,
                    "artists": [{ "name": "Artist A" }, { "name": "Artist B" }],
                    "album": { "name": "Test Album" }
                }
            }]
        });
        let tracks = parse_saved_tracks(&tr_json);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].artist, "Artist A, Artist B");
        assert_eq!(tracks[0].duration_label(), "3:35");
    }

    #[test]
    fn clamps_retry_after_header_like_upstream() {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(reqwest::header::RETRY_AFTER, "120".parse().unwrap());
        assert_eq!(parse_retry_after(&h), MAX_RETRY_AFTER);
        h.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
        assert_eq!(parse_retry_after(&h), Duration::from_secs(7));
    }
}
