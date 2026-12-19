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
//! - Multi-threaded Tokio runtime so `librespot`'s AP socket reader, `AudioKeyManager`,
//!   and `Player` event loop stay continuously active between UI commands.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use egui::epaint::ColorImage;
use image::imageops::FilterType;
use librespot_core::authentication::Credentials;
use librespot_core::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1::{Digest, Sha1};

use crate::account_cache;
use crate::eq::{self, EqSettings};
use crate::lyrics::{self, Line as LyricLine, Lyrics, Query as LyricsQuery};
use crate::platform::webos::local_files::{self, CachedLocalTrack};
use crate::platform::webos::log_server;
use crate::platform::webos::paths as webos_paths;
use crate::platform::webos::player_engine::{
    EngineConfig, PlaybackCommand, RepeatMode, WebOsPlaybackEngine,
};
use crate::platform::webos::storage_cache::{self, WEBOS_DEFAULT_AUDIO_CACHE_MB};
use librespot_core::{SpotifyUri, spotify_id::SpotifyId};
use librespot_metadata::{
    Album as SessionAlbum, Metadata as _, Track as SessionTrack, artist::Artist as SessionArtist,
};

const SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1";
const RATE_LIMIT_RETRIES: u32 = 3;
const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);
const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(120);
const LIKED_CACHE_FRESH_SECS: i64 = 15 * 60;
const LIKED_CHECKPOINT_STRIDE: usize = 500;
const LIKED_PAGE_PACING: Duration = Duration::from_millis(1400);
const CONNECT_MAX_URIS: usize = 100;
const MAX_PLAYLIST_TRACKS_PAGINATED: usize = 200;
const COVER_MAX_SIDE: u32 = 128;
const COVER_HQ_MAX_SIDE: u32 = 640;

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

/// Live lyrics state for the full-screen player Lyrics panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveLyricsState {
    pub uri: Option<String>,
    pub loading: bool,
    pub source: Option<String>,
    pub synced: bool,
    pub instrumental: bool,
    pub lines: Arc<Vec<LyricLine>>,
    pub error: Option<String>,
}

impl LiveLyricsState {
    #[must_use]
    pub fn active_line(&self, position_ms: u32) -> Option<usize> {
        if !self.synced || self.lines.is_empty() {
            return None;
        }
        let started = self
            .lines
            .partition_point(|line| line.at_ms.is_some_and(|at| at <= position_ms));
        started.checked_sub(1)
    }
}

/// Persisted account-scoped catalog snapshot (stored via `crate::account_cache`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedCatalog {
    display_name: Option<String>,
    home_cards: Vec<LiveCardItem>,
    #[serde(default)]
    home_top_artists: Vec<LiveCardItem>,
    #[serde(default)]
    home_made_for_you: Vec<LiveCardItem>,
    #[serde(default)]
    home_top_mixes: Vec<LiveCardItem>,
    #[serde(default)]
    home_new_releases: Vec<LiveCardItem>,
    #[serde(default)]
    home_recently_played: Vec<LiveCardItem>,
    #[serde(default)]
    home_top_tracks: Vec<LiveTrackItem>,
    playlists: Vec<LiveCardItem>,
    albums: Vec<LiveCardItem>,
    artists: Vec<LiveCardItem>,
    saved_tracks: Vec<LiveTrackItem>,
    #[serde(default)]
    saved_tracks_total: usize,
    #[serde(default)]
    saved_tracks_next_offset: Option<usize>,
    #[serde(default)]
    saved_tracks_refreshed_at: i64,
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
    pub image_url: Option<String>,
}

/// Live Spotify search results matching upstream `src/ui/search.rs` (no podcasts/episodes).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveSearchResults {
    pub query: String,
    pub loading: bool,
    pub error: Option<String>,
    pub tracks: Vec<LiveTrackItem>,
    pub artists: Vec<LiveCardItem>,
    pub albums: Vec<LiveCardItem>,
    pub playlists: Vec<LiveCardItem>,
}

impl LiveSearchResults {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
            && self.artists.is_empty()
            && self.albums.is_empty()
            && self.playlists.is_empty()
    }
}

/// Thread-safe snapshot of real Spotify account data rendered by `tv_ui.rs`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveCatalogSnapshot {
    pub signed_in: bool,
    pub loading: bool,
    pub last_error: Option<String>,
    pub display_name: Option<String>,
    pub home_cards: Arc<Vec<LiveCardItem>>,
    pub home_top_artists: Arc<Vec<LiveCardItem>>,
    pub home_made_for_you: Arc<Vec<LiveCardItem>>,
    pub home_top_mixes: Arc<Vec<LiveCardItem>>,
    pub home_new_releases: Arc<Vec<LiveCardItem>>,
    pub home_recently_played: Arc<Vec<LiveCardItem>>,
    pub home_top_tracks: Arc<Vec<LiveTrackItem>>,
    pub playlists: Arc<Vec<LiveCardItem>>,
    pub albums: Arc<Vec<LiveCardItem>>,
    pub artists: Arc<Vec<LiveCardItem>>,
    pub saved_tracks: Arc<Vec<LiveTrackItem>>,
    pub saved_tracks_total: usize,
    pub saved_tracks_syncing: bool,
    pub active_context_kind: Option<LiveItemKind>,
    pub active_context_id: Option<String>,
    pub active_context_uri: Option<String>,
    pub active_context_image_url: Option<String>,
    pub active_context_saved: bool,
    pub active_list_title: String,
    pub active_list_subtitle: String,
    pub active_tracks: Arc<Vec<LiveTrackItem>>,
    pub active_artist_followers: Option<u64>,
    pub active_artist_genres: Vec<String>,
    pub active_artist_albums: Arc<Vec<LiveCardItem>>,
    pub active_artist_related: Arc<Vec<LiveCardItem>>,
    /// URI of the playlist/album/artist/liked collection whose track is currently playing or last played.
    pub playing_context_uri: Option<String>,
    pub search: Arc<LiveSearchResults>,
    pub queue_original_tracks: Arc<Vec<LiveTrackItem>>,
    pub queue_tracks: Arc<Vec<LiveTrackItem>>,
    pub queue_index: usize,
    pub shuffle: bool,
    pub repeat_mode: RepeatMode,
    pub crossfade_ms: u32,
    pub crossfade_curve: super::audio::CrossfadeCurve,
    pub crossfade_smart_silence: bool,
    pub liked_uris: Arc<HashSet<String>>,
    pub lyrics: LiveLyricsState,
    pub eq: EqSettings,
    pub now_playing: Option<LiveNowPlaying>,
    pub update_status: Option<String>,
    pub audio_cache_bytes: u64,
    pub art_cache_bytes: u64,
    pub ambient_tracks: Vec<super::ambient::AmbientTrackMeta>,
    pub ambient_active_uri: Option<String>,
    pub ambient_volume_pct: u8,
    pub ambient_downloading: Option<String>,
    pub last_applied_command_seq: u64,
}

/// Library category loaded lazily on demand to preserve Spotify API quota.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveLibrarySection {
    Albums,
    Artists,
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
        uri: String,
        title: String,
        subtitle: String,
        image_url: Option<String>,
    },
    OpenAlbum {
        id: String,
        uri: String,
        title: String,
        subtitle: String,
        image_url: Option<String>,
    },
    OpenArtist {
        id: String,
        uri: String,
        name: String,
        image_url: Option<String>,
    },
    OpenTrackRadio {
        track_uri: String,
        track_title: String,
        artist: String,
        image_url: Option<String>,
    },
    AddToQueue {
        track: LiveTrackItem,
    },
    RemoveFromQueue {
        index: usize,
    },
    MoveQueueItem {
        from_index: usize,
        to_index: usize,
    },
    ClearUpcomingQueue,
    AddTrackToPlaylist {
        playlist_id: String,
        playlist_title: String,
        track_uri: String,
    },
    RemoveTrackFromPlaylist {
        playlist_id: Option<String>,
        track_uri: String,
        is_liked: bool,
    },
    OpenTrackAlbum {
        track_uri: String,
        fallback_album: String,
    },
    OpenTrackArtist {
        track_uri: String,
        fallback_artist: String,
    },
    LoadMoreLikedSongs,
    PlayTracks {
        uris: Vec<String>,
        tracks: Arc<Vec<LiveTrackItem>>,
        start_index: usize,
        track: LiveTrackItem,
        is_liked_context: bool,
        /// Optional Spotify context URI (`spotify:playlist:...`, `spotify:album:...`) so
        /// `librespot` / `Spirc` loads and shuffles the ENTIRE playlist/album natively
        /// regardless of how many tracks (>50 / >200) are loaded in the UI.
        context_uri: Option<String>,
        shuffle: bool,
        pick_random_first: bool,
    },
    JumpToQueueIndex(usize),
    Play,
    Pause,
    TogglePlayPause,
    NextTrack,
    PrevTrack,
    SeekRelativeMs(i64),
    SeekToMs(u32),
    SetShuffle(bool),
    SetRepeat(RepeatMode),
    SetCrossfadeMs(u32),
    SetCrossfadeCurve(super::audio::CrossfadeCurve),
    SetCrossfadeSmartSilence(bool),
    ToggleSaveActiveContext,
    ToggleLikeTrack {
        uri: String,
        track: Option<LiveTrackItem>,
    },
    FetchLyrics {
        uri: String,
        title: String,
        artist: String,
        album: String,
        duration_ms: u32,
    },
    Search {
        query: String,
    },
    ClearSearch,
    UpdateEq(EqSettings),
    UpdateSleep(SleepSettings),
    RequestCover(String),
    RequestCoverHighRes(String),
    PauseForBackground,
    ResumeFromForeground,
    ReleaseAudioFocus,
    ClearAudioCache,
    ClearArtworkCache,
    ClearPlayHistory,
    RefreshStorageUsage,
    SetAudioCacheQuotaMb(u64),
    SetLocalFilesFolder(Option<String>),
    RescanLocalFiles,
    PlayOrSaveAmbient {
        uri: String,
        title: String,
        artist: String,
    },
    SelectAmbient {
        uri: Option<String>,
    },
    SetAmbientVolume(u8),
    DeleteAmbient(String),
    ClearSession,
}

/// Callbacks provided by `shell.rs` so the live bridge can obtain fresh
/// tokens, retrieve `librespot` playback credentials, and persist reusable
/// credentials to `Slot::Playback` after a successful connect.
pub struct AuthTokenFetcher {
    pub fresh_web_token: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    pub playback_credentials: Arc<dyn Fn() -> Option<Credentials> + Send + Sync>,
    pub on_playback_connected: Arc<dyn Fn(Credentials) + Send + Sync>,
}

/// Shared Spotify Web API rate-limit coordinator matching `src/api/client.rs`.
#[derive(Clone)]
struct QuotaTransport {
    http: reqwest::Client,
    cooldown_until: Arc<Mutex<Instant>>,
}

impl QuotaTransport {
    fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            cooldown_until: Arc::new(Mutex::new(Instant::now())),
        }
    }

    fn set_cooldown(&self, retry_after: Duration) {
        let until = Instant::now() + retry_after;
        let mut g = self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if until > *g {
            *g = until;
        }
    }

    async fn wait_cooldown(&self) {
        let until = *self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if until > now {
            let wait = (until - now).min(MAX_RETRY_AFTER);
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
                self.set_cooldown(retry_after);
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
            self.set_cooldown(wait);
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }

    async fn delete_empty(&mut self, token: &str, path: &str) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}{path}");
        let resp = self
            .http
            .delete(&url)
            .bearer_auth(token)
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.set_cooldown(wait);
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
            self.set_cooldown(wait);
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
        let (window, offset) = connect_play_window(uris, start_index);
        let body = serde_json::json!({
            "uris": window,
            "offset": { "position": offset }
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
            self.set_cooldown(wait);
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }

    #[allow(dead_code)]
    async fn connect_play_context(
        &mut self,
        token: &str,
        context_uri: &str,
        offset_uri: Option<&str>,
    ) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}/me/player/play");
        let body = if let Some(uri) = offset_uri {
            serde_json::json!({
                "context_uri": context_uri,
                "offset": { "uri": uri }
            })
        } else {
            serde_json::json!({
                "context_uri": context_uri
            })
        };
        let resp = self
            .http
            .put(&url)
            .bearer_auth(token)
            .json(&body)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.set_cooldown(wait);
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }
}

fn connect_play_window(uris: &[String], start_index: usize) -> (&[String], usize) {
    if uris.len() <= CONNECT_MAX_URIS {
        return (uris, start_index.min(uris.len().saturating_sub(1)));
    }
    let start = start_index.min(uris.len().saturating_sub(1));
    let end = (start + CONNECT_MAX_URIS).min(uris.len());
    (&uris[start..end], 0)
}

/// Merges a fresh page-0 prefix of `/me/tracks?limit=50` with previously cached
/// Liked Songs so restarts reuse all 800+ cached tracks with zero extra API calls
/// when unchanged, and cleanly prepend any newly liked songs without losing the tail.
fn merge_liked_tracks_prefix(
    existing: &[LiveTrackItem],
    page0: Vec<LiveTrackItem>,
    server_total: usize,
) -> (Vec<LiveTrackItem>, bool) {
    if existing.is_empty() {
        let complete = server_total > 0 && page0.len() >= server_total;
        return (page0, complete);
    }
    if existing.len() == server_total
        && existing.first().map(|t| t.uri.as_str()) == page0.first().map(|t| t.uri.as_str())
    {
        return (existing.to_vec(), true);
    }
    let mut seen: HashSet<String> = HashSet::with_capacity(page0.len() + existing.len());
    let mut merged = Vec::with_capacity(page0.len() + existing.len());
    for tr in page0 {
        if seen.insert(tr.uri.clone()) {
            merged.push(tr);
        }
    }
    let mut overlapped = false;
    for tr in existing {
        if seen.contains(&tr.uri) {
            overlapped = true;
            continue;
        }
        if seen.insert(tr.uri.clone()) {
            merged.push(tr.clone());
        }
    }
    if server_total > 0 && merged.len() > server_total {
        merged.truncate(server_total);
    }
    let complete = overlapped && server_total > 0 && merged.len() >= server_total;
    (merged, complete)
}

fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn liked_cache_is_fresh(refreshed_at: i64, now_secs: i64) -> bool {
    refreshed_at > 0 && (0..LIKED_CACHE_FRESH_SECS).contains(&now_secs.saturating_sub(refreshed_at))
}

fn liked_collection_uri(account_id: Option<&str>) -> Option<String> {
    account_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| format!("spotify:user:{id}:collection"))
}

async fn fetch_track_metadata_via_session(
    session: &Session,
    uri_str: &str,
) -> Option<LiveTrackItem> {
    let parsed = SpotifyUri::from_uri(uri_str).ok()?;
    let tr = SessionTrack::get(session, &parsed).await.ok()?;
    let artists = tr
        .artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let img = tr
        .album
        .covers
        .first()
        .map(|c| format!("https://i.scdn.co/image/{}", c.id));
    Some(LiveTrackItem {
        uri: uri_str.to_string(),
        title: tr.name,
        artist: artists,
        album: tr.album.name,
        duration_ms: tr.duration.max(0) as u32,
        image_url: img,
    })
}

pub(crate) const TRACK_LOADING_PLACEHOLDER: &str = "Загрузка трека…";
const QUEUE_PLAYBACK_HOLD: Duration = Duration::from_secs(5);
const MAX_RESOLVED_TRACK_CACHE: usize = 2000;
const MAX_BATCH_METADATA_FETCH: usize = 32;

/// Returns `true` when `title` is empty or still holds a raw Spotify URI
/// (`spotify:track:...` / `spotify:episode:...`) instead of a human title.
#[must_use]
pub(crate) fn is_unresolved_track_title(title: &str, uri: &str) -> bool {
    let t = title.trim();
    t.is_empty()
        || (!uri.is_empty() && t == uri)
        || t.starts_with("spotify:track:")
        || t.starts_with("spotify:episode:")
        || t == TRACK_LOADING_PLACEHOLDER
}

/// Mirror of original Spotifast `QueueShufflePending` (`src/app.rs`): remembers
/// the upcoming context URI order right before a shuffle toggle so lagging
/// `watch_queue_list()` snapshots matching the old order are ignored.
#[derive(Clone, Debug)]
struct QueueShufflePending {
    current_uri: Option<String>,
    context_uris: Vec<String>,
    at: Instant,
}

impl QueueShufflePending {
    fn is_stale_response(&self, current_uri: Option<&str>, next_uris: &[String]) -> bool {
        if self.at.elapsed() >= QUEUE_PLAYBACK_HOLD {
            return false;
        }
        if current_uri != self.current_uri.as_deref() {
            return false;
        }
        next_uris.len() == self.context_uris.len()
            && next_uris
                .iter()
                .map(String::as_str)
                .eq(self.context_uris.iter().map(String::as_str))
    }
}

fn cache_resolved_track(cache: &Mutex<HashMap<String, LiveTrackItem>>, item: LiveTrackItem) {
    if item.uri.is_empty() || is_unresolved_track_title(&item.title, &item.uri) {
        return;
    }
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= MAX_RESOLVED_TRACK_CACHE && !g.contains_key(&item.uri) {
        let to_remove: Vec<String> = g.keys().take(256).cloned().collect();
        for k in to_remove {
            g.remove(&k);
        }
    }
    g.insert(item.uri.clone(), item);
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

#[derive(Serialize, Deserialize)]
struct PersistedEq {
    on: bool,
    preamp_db: f32,
    bands_db: [f32; 10],
    #[serde(default)]
    balance: f32,
    #[serde(default)]
    mono: bool,
    #[serde(default)]
    auto_eq: super::auto_eq::AutoEqConfig,
}

/// Persists the user's 10-band equalizer settings to `<config_dir>/webos_eq.json`.
pub fn save_persisted_eq(config_dir: &std::path::Path, settings: &EqSettings) {
    if let Err(e) = std::fs::create_dir_all(config_dir) {
        log_server::push_log("WARN", &format!("[EQ] Failed to create config dir: {e}"));
        return;
    }
    let path = config_dir.join("webos_eq.json");
    let tmp = config_dir.join("webos_eq.json.tmp");
    let payload = PersistedEq {
        on: settings.on,
        preamp_db: settings.preamp_db,
        bands_db: settings.bands_db,
        balance: settings.balance,
        mono: settings.mono,
        auto_eq: super::auto_eq::get_auto_eq_config(),
    };
    match serde_json::to_vec_pretty(&payload) {
        Ok(bytes) => {
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        Err(e) => log_server::push_log("WARN", &format!("[EQ] Failed to serialize EQ: {e}")),
    }
}

/// Loads persisted equalizer settings from `<config_dir>/webos_eq.json`, or returns defaults.
#[must_use]
pub fn load_persisted_eq(config_dir: &std::path::Path) -> EqSettings {
    let path = config_dir.join("webos_eq.json");
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<PersistedEq>(&bytes).ok())
        .map(|p| {
            super::auto_eq::set_auto_eq_config(p.auto_eq.clamped());
            EqSettings {
                on: p.on,
                preamp_db: p.preamp_db,
                bands_db: p.bands_db,
                balance: p.balance,
                mono: p.mono,
            }
            .clamped()
        })
        .unwrap_or_default()
}

/// Persisted Sleep Mode settings for LG webOS 3.5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepSettings {
    /// Sleep timer duration in minutes (`0` = off, `15`, `30`, `45`, `60`, `90`).
    pub timer_minutes: u32,
    /// Turn TV screen off while sleep mode is active.
    pub screen_off: bool,
    /// Power off the TV when the sleep timer expires.
    pub power_off_tv: bool,
    /// Limit peak audio volume while sleep mode is active.
    pub peak_limit_on: bool,
    /// Peak volume ceiling percentage (`10..=100`, default `35`).
    pub peak_limit_pct: u8,
}

impl Default for SleepSettings {
    fn default() -> Self {
        Self {
            timer_minutes: 30,
            screen_off: true,
            power_off_tv: true,
            peak_limit_on: true,
            peak_limit_pct: 35,
        }
    }
}

impl SleepSettings {
    /// Converts `peak_limit_pct` (`10..=100`) to linear amplitude ceiling (`0.05..=1.0`)
    /// using a perceptual curve so low percentages sound gently quiet.
    #[must_use]
    pub fn peak_ceiling_linear(&self) -> f32 {
        let p = (f32::from(self.peak_limit_pct.clamp(10, 100)) / 100.0).clamp(0.1, 1.0);
        (p * p).clamp(0.05, 1.0)
    }
}

fn sleep_settings_path(config_dir: &Path) -> PathBuf {
    config_dir.join("webos_sleep.json")
}

#[must_use]
pub fn load_persisted_sleep(config_dir: &Path) -> SleepSettings {
    let path = sleep_settings_path(config_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return SleepSettings::default();
    };
    serde_json::from_str::<SleepSettings>(&raw).unwrap_or_default()
}

pub fn save_persisted_sleep(config_dir: &Path, settings: &SleepSettings) {
    let _ = std::fs::create_dir_all(config_dir);
    let path = sleep_settings_path(config_dir);
    let tmp = config_dir.join("webos_sleep.json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(settings)
        && std::fs::write(&tmp, json).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Persisted playback preferences (`shuffle`, `repeat_mode`, `crossfade_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackSettings {
    #[serde(default)]
    pub shuffle: bool,
    /// `0` = Off, `1` = Context (playlist), `2` = Track (repeat one).
    #[serde(default)]
    pub repeat_mode: u8,
    #[serde(default = "default_crossfade_ms")]
    pub crossfade_ms: u32,
    #[serde(default)]
    pub crossfade_curve: super::audio::CrossfadeCurve,
    #[serde(default = "default_crossfade_smart_silence")]
    pub crossfade_smart_silence: bool,
    #[serde(default = "default_audio_cache_quota_mb")]
    pub audio_cache_quota_mb: u64,
}

fn default_crossfade_ms() -> u32 {
    super::audio::DEFAULT_CROSSFADE_MS
}

fn default_crossfade_smart_silence() -> bool {
    true
}

fn default_audio_cache_quota_mb() -> u64 {
    WEBOS_DEFAULT_AUDIO_CACHE_MB
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            shuffle: false,
            repeat_mode: 0,
            crossfade_ms: super::audio::DEFAULT_CROSSFADE_MS,
            crossfade_curve: super::audio::CrossfadeCurve::EqualPower,
            crossfade_smart_silence: true,
            audio_cache_quota_mb: WEBOS_DEFAULT_AUDIO_CACHE_MB,
        }
    }
}

impl PlaybackSettings {
    #[must_use]
    pub fn repeat_enum(self) -> RepeatMode {
        match self.repeat_mode {
            1 => RepeatMode::Context,
            2 => RepeatMode::Track,
            _ => RepeatMode::Off,
        }
    }

    pub fn set_repeat_enum(&mut self, mode: RepeatMode) {
        self.repeat_mode = match mode {
            RepeatMode::Off => 0,
            RepeatMode::Context => 1,
            RepeatMode::Track => 2,
        };
    }
}

pub fn load_persisted_playback_settings(config_dir: &std::path::Path) -> PlaybackSettings {
    let path = config_dir.join("webos_playback.json");
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<PlaybackSettings>(&bytes).ok())
        .map(|mut s| {
            s.crossfade_ms = s.crossfade_ms.min(super::audio::MAX_CROSSFADE_MS);
            if s.repeat_mode > 2 {
                s.repeat_mode = 0;
            }
            s.audio_cache_quota_mb = s.audio_cache_quota_mb.clamp(
                storage_cache::MIN_AUDIO_CACHE_MB,
                storage_cache::WEBOS_MAX_AUDIO_CACHE_MB,
            );
            s
        })
        .unwrap_or_default()
}

pub fn save_persisted_playback_settings(config_dir: &std::path::Path, settings: &PlaybackSettings) {
    let _ = std::fs::create_dir_all(config_dir);
    let path = config_dir.join("webos_playback.json");
    let tmp = config_dir.join("webos_playback.json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(settings)
        && std::fs::write(&tmp, json).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Maximum queue tracks persisted to `webos_session.json` to keep TV flash I/O
/// fast and compact while preserving plenty of history and upcoming tracks.
const MAX_PERSISTED_QUEUE_TRACKS: usize = 500;
/// Periodic autosave interval while audio is actively playing so sudden TV
/// power-off loses at most a few seconds of playback position.
const SESSION_AUTOSAVE_INTERVAL: Duration = Duration::from_secs(10);

/// Persisted snapshot of the currently playing track and its exact position.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersistedNowPlaying {
    pub uri: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub position_ms: u32,
    pub image_url: Option<String>,
}

/// Full playback session persisted across app restarts in `<config_dir>/webos_session.json`:
/// last track, playback position, active queue (shuffled + original), queue index,
/// and the source context (playlist/album/artist/liked songs) it was started from.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersistedPlaybackSession {
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub now_playing: Option<PersistedNowPlaying>,
    #[serde(default)]
    pub queue_tracks: Vec<LiveTrackItem>,
    #[serde(default)]
    pub queue_original_tracks: Vec<LiveTrackItem>,
    #[serde(default)]
    pub queue_index: usize,
    #[serde(default)]
    pub is_liked_context: bool,
    #[serde(default)]
    pub source_context_kind: Option<LiveItemKind>,
    #[serde(default)]
    pub source_context_id: Option<String>,
    #[serde(default)]
    pub source_context_uri: Option<String>,
    #[serde(default)]
    pub source_context_image_url: Option<String>,
    #[serde(default)]
    pub source_context_saved: bool,
    #[serde(default)]
    pub source_list_title: String,
    #[serde(default)]
    pub source_list_subtitle: String,
    #[serde(default)]
    pub saved_at_unix: i64,
}

fn slice_queue_window(
    tracks: &[LiveTrackItem],
    index: usize,
    cap: usize,
) -> (Vec<LiveTrackItem>, usize) {
    if tracks.is_empty() || cap == 0 {
        return (Vec::new(), 0);
    }
    let clamped = index.min(tracks.len() - 1);
    if tracks.len() <= cap {
        return (tracks.to_vec(), clamped);
    }
    let keep_before = 50usize.min(cap / 4);
    let start = clamped.saturating_sub(keep_before);
    let end = (start + cap).min(tracks.len());
    let adjusted_start = end.saturating_sub(cap);
    (
        tracks[adjusted_start..end].to_vec(),
        clamped.saturating_sub(adjusted_start),
    )
}

pub fn load_persisted_playback_session(config_dir: &Path) -> Option<PersistedPlaybackSession> {
    let path = config_dir.join("webos_session.json");
    let raw = std::fs::read_to_string(path).ok()?;
    let sess: PersistedPlaybackSession = serde_json::from_str(&raw).ok()?;
    sess.now_playing.as_ref()?;
    Some(sess)
}

pub fn save_persisted_playback_session(config_dir: &Path, session: &PersistedPlaybackSession) {
    let _ = std::fs::create_dir_all(config_dir);
    let path = config_dir.join("webos_session.json");
    let tmp = config_dir.join("webos_session.json.tmp");
    if let Ok(json) = serde_json::to_string(session)
        && std::fs::write(&tmp, json).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub fn clear_persisted_playback_session(config_dir: &Path) {
    let _ = std::fs::remove_file(config_dir.join("webos_session.json"));
    let _ = std::fs::remove_file(config_dir.join("webos_session.json.tmp"));
}

fn build_persisted_session_from_snapshot(
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    account_id: Option<&str>,
    is_liked_context: bool,
    live_pos_override: Option<u32>,
) -> Option<PersistedPlaybackSession> {
    let (
        np,
        q_tracks,
        q_orig,
        q_idx,
        ctx_kind,
        ctx_id,
        ctx_uri,
        ctx_img,
        ctx_saved,
        list_title,
        list_sub,
    ) = {
        let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let np = g.now_playing.clone()?;
        (
            np,
            Arc::clone(&g.queue_tracks),
            Arc::clone(&g.queue_original_tracks),
            g.queue_index,
            g.active_context_kind,
            g.active_context_id.clone(),
            g.active_context_uri.clone(),
            g.active_context_image_url.clone(),
            g.active_context_saved,
            g.active_list_title.clone(),
            g.active_list_subtitle.clone(),
        )
    };
    let pos_ms = live_pos_override
        .unwrap_or(np.position_ms)
        .min(np.duration_ms.max(1));
    let (queue_tracks, queue_index) =
        slice_queue_window(&q_tracks, q_idx, MAX_PERSISTED_QUEUE_TRACKS);
    let orig_anchor = np
        .uri
        .as_deref()
        .and_then(|u| q_orig.iter().position(|t| t.uri == u))
        .unwrap_or(0);
    let (queue_original_tracks, _) =
        slice_queue_window(&q_orig, orig_anchor, MAX_PERSISTED_QUEUE_TRACKS);
    let saved_at_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Some(PersistedPlaybackSession {
        account_id: account_id.map(str::to_string),
        now_playing: Some(PersistedNowPlaying {
            uri: np.uri,
            title: np.title,
            artist: np.artist,
            album: np.album,
            duration_ms: np.duration_ms,
            position_ms: pos_ms,
            image_url: np.image_url,
        }),
        queue_tracks,
        queue_original_tracks,
        queue_index,
        is_liked_context,
        source_context_kind: ctx_kind,
        source_context_id: ctx_id,
        source_context_uri: ctx_uri,
        source_context_image_url: ctx_img,
        source_context_saved: ctx_saved,
        source_list_title: list_title,
        source_list_subtitle: list_sub,
        saved_at_unix,
    })
}

/// Entropy-seeded Fisher-Yates shuffle.
/// When `anchor_index` is `Some(idx)`, that track stays at index `0` and all
/// other tracks are randomly shuffled into `1..N`. When `None`, every track
/// (including index `0`) is randomly placed.
pub fn shuffle_tracks_vec(
    tracks: &[LiveTrackItem],
    anchor_index: Option<usize>,
) -> Vec<LiveTrackItem> {
    if tracks.len() <= 1 {
        return tracks.to_vec();
    }
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut seed = RandomState::new().build_hasher().finish();
    if let Ok(dur) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        seed ^= dur.as_nanos() as u64;
    }
    let mut next_u64 = move || -> u64 {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        seed ^ (seed >> 32)
    };

    let mut out = Vec::with_capacity(tracks.len());
    if let Some(anchor) = anchor_index {
        let clamped = anchor.min(tracks.len() - 1);
        out.push(tracks[clamped].clone());
        let mut rest: Vec<LiveTrackItem> = tracks
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != clamped)
            .map(|(_, t)| t.clone())
            .collect();
        for i in (1..rest.len()).rev() {
            let j = (next_u64() as usize) % (i + 1);
            rest.swap(i, j);
        }
        out.extend(rest);
    } else {
        out.extend_from_slice(tracks);
        for i in (1..out.len()).rev() {
            let j = (next_u64() as usize) % (i + 1);
            out.swap(i, j);
        }
    }
    out
}

fn try_luna_call(uri: &str, payload: &str) -> bool {
    for bin in ["luna-send", "luna-send-pub"] {
        match std::process::Command::new(bin)
            .args(["-n", "1", uri, payload])
            .output()
        {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let ok = out.status.success() && stdout.contains(r#""returnValue":true"#);
                log_server::push_log(
                    "INFO",
                    &format!(
                        "[SLEEP] {bin} {uri} {payload} -> ok={ok} resp={}",
                        stdout.trim()
                    ),
                );
                if ok {
                    return true;
                }
            }
            Err(e) => {
                log_server::push_log("WARN", &format!("[SLEEP] {bin} {uri} failed: {e}"));
            }
        }
    }
    false
}

/// Multi-layer LG webOS 3.5 physical screen backlight control (non-blocking):
/// 1. `luna-send` / `luna-send-pub` -> `com.webos.service.tvpower/power/turnOffScreen`
///    with webOS 3.5 `{"standbyMode":"active"}` (and `{}` fallback).
/// 2. webOS 3.5 `com.webos.service.settings/setSystemSettings` (`energySaving: "screen_off"`,
///    `energySavingModified: "true"`) + webOS 4+ `settingsservice` fallback.
/// 3. Local LG SSAP WebSocket (`ws://127.0.0.1:3000`, works on non-rooted TVs after one-time pairing).
pub fn webos_turn_screen(on: bool) {
    let _ = thread::Builder::new()
        .name("webos-luna-screen".to_string())
        .spawn(move || {
            let primary_uri = if on {
                "luna://com.webos.service.tvpower/power/turnOnScreen"
            } else {
                "luna://com.webos.service.tvpower/power/turnOffScreen"
            };
            if try_luna_call(primary_uri, r#"{"standbyMode":"active"}"#)
                || try_luna_call(primary_uri, "{}")
            {
                return;
            }
            let energy_payload = if on {
                r#"{"category":"picture","settings":{"energySaving":"off","energySavingModified":"true"}}"#
            } else {
                r#"{"category":"picture","settings":{"energySaving":"screen_off","energySavingModified":"true"}}"#
            };
            if try_luna_call(
                "luna://com.webos.service.settings/setSystemSettings",
                energy_payload,
            ) || try_luna_call(
                "luna://com.webos.settingsservice/setSystemSettings",
                energy_payload,
            ) {
                return;
            }
            match super::power::ssap_turn_screen(on) {
                Ok(resp) => log_server::push_log(
                    "INFO",
                    &format!("[SLEEP] SSAP turn_screen(on={on}) -> {resp}"),
                ),
                Err(e) => log_server::push_log(
                    "WARN",
                    &format!("[SLEEP] SSAP turn_screen(on={on}) failed: {e}"),
                ),
            }
        });
}

/// Best-effort LG webOS 3.5 TV power-off via `luna-send` when the sleep timer expires.
/// If private `powerOff` methods are denied on non-rooted TVs, reinforces hardware screen-off
/// (`turnOffScreen` / `energySaving: "screen_off"`) so the panel remains completely dark.
pub fn webos_power_off_tv() {
    let _ = thread::Builder::new()
        .name("webos-luna-poweroff".to_string())
        .spawn(|| {
            let mut powered_off = false;
            for (uri, payload) in [
                (
                    "luna://com.webos.service.tvpower/power/powerOff",
                    r#"{"reason":"sleepTimer"}"#,
                ),
                (
                    "luna://com.webos.service.power2/shutdown",
                    r#"{"reason":"sleepTimer"}"#,
                ),
                (
                    "luna://com.webos.service.systemservice/power/powerOff",
                    r#"{"reason":"sleepTimer"}"#,
                ),
            ] {
                match std::process::Command::new("luna-send")
                    .args(["-n", "1", uri, payload])
                    .output()
                {
                    Ok(out) => {
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        let ok = out.status.success() && stdout.contains(r#""returnValue":true"#);
                        log_server::push_log(
                            "INFO",
                            &format!("[SLEEP] {uri} -> ok={ok} resp={}", stdout.trim()),
                        );
                        if ok {
                            powered_off = true;
                            break;
                        }
                    }
                    Err(e) => {
                        log_server::push_log("WARN", &format!("[SLEEP] {uri} failed: {e}"));
                    }
                }
            }
            if !powered_off {
                match super::power::ssap_power_off_tv() {
                    Ok(resp) => {
                        log_server::push_log("INFO", &format!("[SLEEP] SSAP power_off -> {resp}"));
                        powered_off = true;
                    }
                    Err(e) => {
                        log_server::push_log(
                            "WARN",
                            &format!("[SLEEP] SSAP power_off failed: {e}"),
                        );
                    }
                }
            }
            if !powered_off {
                webos_turn_screen(false);
            }
        });
}

/// Normalizes Spotify image/mosaic URIs into fetchable HTTPS CDN URLs.
fn normalize_spotify_image_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return Some(trimmed.to_string());
    }
    if let Some(id) = trimmed.strip_prefix("spotify:image:") {
        return Some(format!("https://i.scdn.co/image/{id}"));
    }
    if let Some(id) = trimmed.strip_prefix("spotify:mosaic:") {
        let compact: String = id.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        if compact.len() >= 40 {
            return Some(format!("https://mosaic.scdn.co/640/{compact}"));
        }
        return None;
    }
    None
}

type DecodedCoverEntry = (String, ColorImage, [[u8; 3]; 2]);

/// Background worker managing live Spotify API reads and playback on webOS 3.5.
pub struct WebOsLiveBridge {
    snapshot: Arc<Mutex<LiveCatalogSnapshot>>,
    cmd_tx: mpsc::Sender<LiveCommand>,
    cover_tx: Option<mpsc::Sender<(String, bool)>>,
    decoded_covers: Arc<Mutex<Vec<DecodedCoverEntry>>>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    cover_worker: Option<JoinHandle<()>>,
    _runtime: Option<Arc<tokio::runtime::Runtime>>,
}

impl WebOsLiveBridge {
    #[must_use]
    pub fn start(
        http: reqwest::Client,
        cache_dir: PathBuf,
        auth: AuthTokenFetcher,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let mut init_snap = LiveCatalogSnapshot::default();
        let amb_lib = super::ambient::AmbientLibrary::open_default();
        super::ambient::set_volume_pct(amb_lib.volume_pct());
        init_snap.ambient_tracks = amb_lib.tracks().to_vec();
        init_snap.ambient_volume_pct = amb_lib.volume_pct();
        init_snap.ambient_active_uri = super::ambient::active_uri();
        let snapshot = Arc::new(Mutex::new(init_snap));
        let (cmd_tx, cmd_rx) = mpsc::channel::<LiveCommand>();
        let (cover_tx, cover_rx) = mpsc::channel::<(String, bool)>();
        let decoded_covers = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let cover_fail_counts = Arc::new(Mutex::new(HashMap::<String, u8>::new()));

        // Share a single 2-thread Tokio runtime across both the live worker and cover loader.
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        {
            Ok(rt) => Some(Arc::new(rt)),
            Err(e) => {
                log_server::push_log(
                    "ERROR",
                    &format!("[LIVE] Failed to create shared tokio runtime: {e}"),
                );
                None
            }
        };

        let (worker, cover_worker) = if let Some(ref rt) = runtime {
            let snap_worker = Arc::clone(&snapshot);
            let shutdown_worker = Arc::clone(&shutdown);
            let http_worker = http.clone();
            let cache_worker = cache_dir.clone();
            let on_change_worker = on_change.clone();
            let rt_worker = Arc::clone(rt);
            let fail_counts_worker = Arc::clone(&cover_fail_counts);
            let worker = thread::Builder::new()
                .name("webos-live-bridge".to_string())
                .spawn(move || {
                    run_live_worker(
                        rt_worker,
                        http_worker,
                        cache_worker,
                        auth,
                        snap_worker,
                        on_change_worker,
                        cmd_rx,
                        shutdown_worker,
                        fail_counts_worker,
                    );
                })
                .ok();

            let decoded_ref = Arc::clone(&decoded_covers);
            let shutdown_cover = Arc::clone(&shutdown);
            let rt_cover = Arc::clone(rt);
            let cover_worker = thread::Builder::new()
                .name("webos-cover-loader".to_string())
                .spawn(move || {
                    let dirs = webos_paths::discover();
                    let _ = webos_paths::migrate_legacy_covers_cache(&dirs);
                    let art_dir = webos_paths::image_cache_dir_from_cache_root(&cache_dir);
                    run_cover_worker(
                        rt_cover,
                        http,
                        art_dir,
                        cover_rx,
                        decoded_ref,
                        on_change,
                        shutdown_cover,
                        cover_fail_counts,
                    );
                })
                .ok();

            (worker, cover_worker)
        } else {
            (None, None)
        };

        Self {
            snapshot,
            cmd_tx,
            cover_tx: Some(cover_tx),
            decoded_covers,
            shutdown,
            worker,
            cover_worker,
            _runtime: runtime,
        }
    }

    /// Lock-free monotonically increasing snapshot version so the UI loop only
    /// locks and clones `LiveCatalogSnapshot` when data actually changed.
    #[must_use]
    pub fn version(&self) -> u64 {
        SNAPSHOT_VERSION.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn snapshot(&self) -> LiveCatalogSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    #[must_use]
    pub fn command_sender(&self) -> mpsc::Sender<LiveCommand> {
        self.cmd_tx.clone()
    }

    pub fn send(&self, cmd: LiveCommand) {
        match cmd {
            LiveCommand::RequestCover(url) => {
                if let Some(ref tx) = self.cover_tx {
                    let _ = tx.send((url, false));
                }
            }
            LiveCommand::RequestCoverHighRes(url) => {
                if let Some(ref tx) = self.cover_tx {
                    let _ = tx.send((url, true));
                }
            }
            other => {
                let _ = self.cmd_tx.send(other);
            }
        }
    }

    /// Drains decoded album covers along with their pre-extracted gradient palette colors.
    #[must_use]
    pub fn take_decoded_covers_with_colors(&self) -> Vec<DecodedCoverEntry> {
        let mut g = self
            .decoded_covers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    }

    /// Drains decoded album covers without gradient colors (backward-compatible helper).
    #[must_use]
    pub fn take_decoded_covers(&self) -> Vec<(String, ColorImage)> {
        self.take_decoded_covers_with_colors()
            .into_iter()
            .map(|(url, img, _)| (url, img))
            .collect()
    }

    pub fn drain_decoded_covers(&self) -> Vec<(String, ColorImage)> {
        self.take_decoded_covers()
    }
}

impl Drop for WebOsLiveBridge {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.send(LiveCommand::ClearSession);
        // Drop cover_tx so `run_cover_worker`'s blocking `cover_rx.recv()` exits immediately.
        let _ = self.cover_tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.cover_worker.take() {
            let _ = handle.join();
        }
    }
}

static SNAPSHOT_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn update_snapshot(
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
    mutate: impl FnOnce(&mut LiveCatalogSnapshot),
) {
    {
        let mut guard = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        mutate(&mut guard);
        SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
    }
    if let Some(cb) = on_change {
        cb();
    }
}

const MAX_COVER_FAIL_COUNTS: usize = 512;
const MAX_TRACKLIST_CACHE_ENTRIES: usize = 16;

#[derive(Default)]
struct BoundedTracklistCache {
    entries: HashMap<String, Arc<Vec<LiveTrackItem>>>,
    order: VecDeque<String>,
}

impl BoundedTracklistCache {
    fn get(&self, key: &str) -> Option<Arc<Vec<LiveTrackItem>>> {
        self.entries.get(key).cloned()
    }

    fn insert(&mut self, key: String, val: Arc<Vec<LiveTrackItem>>) {
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= MAX_TRACKLIST_CACHE_ENTRIES {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                } else {
                    break;
                }
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, val);
    }

    fn invalidate(&mut self, key: &str) {
        self.entries.remove(key);
        self.order.retain(|k| k != key);
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_cover_worker(
    rt: Arc<tokio::runtime::Runtime>,
    http: reqwest::Client,
    covers_dir: PathBuf,
    cover_rx: mpsc::Receiver<(String, bool)>,
    decoded_covers: Arc<Mutex<Vec<DecodedCoverEntry>>>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    shutdown: Arc<AtomicBool>,
    fail_counts: Arc<Mutex<HashMap<String, u8>>>,
) {
    let _ = std::fs::create_dir_all(&covers_dir);
    let sem = Arc::new(tokio::sync::Semaphore::new(4));
    let in_flight = Arc::new(Mutex::new(HashSet::<(String, bool)>::new()));

    // Block cleanly on `cover_rx.recv()` with zero idle polling; Drop closes `cover_tx`.
    while let Ok((raw_url, high_res)) = cover_rx.recv() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Some(fetch_url) = normalize_spotify_image_url(&raw_url) else {
            continue;
        };
        let key = (raw_url.clone(), high_res);
        {
            let fc = fail_counts.lock().unwrap_or_else(|e| e.into_inner());
            if fc.get(&raw_url).copied().unwrap_or(0) >= 2 {
                continue;
            }
        }
        {
            let mut inf = in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if !inf.insert(key.clone()) {
                continue;
            }
        }

        let http_c = http.clone();
        let dir_c = covers_dir.clone();
        let decoded_c = Arc::clone(&decoded_covers);
        let on_change_c = on_change.clone();
        let sem_c = Arc::clone(&sem);
        let in_flight_c = Arc::clone(&in_flight);
        let fail_c = Arc::clone(&fail_counts);

        rt.spawn(async move {
            let _permit = sem_c.acquire().await;
            let res = load_or_fetch_cover(&http_c, &dir_c, &fetch_url, high_res).await;
            in_flight_c
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
            if let Some((img, colors)) = res {
                {
                    let mut g = decoded_c.lock().unwrap_or_else(|e| e.into_inner());
                    g.push((raw_url, img, colors));
                }
                if let Some(ref cb) = on_change_c {
                    cb();
                }
            } else {
                let mut fc = fail_c.lock().unwrap_or_else(|e| e.into_inner());
                if fc.len() >= MAX_COVER_FAIL_COUNTS && !fc.contains_key(&raw_url) {
                    fc.clear();
                }
                *fc.entry(raw_url).or_insert(0) += 1;
            }
        });
    }
}

fn cover_cache_path(covers_dir: &Path, url: &str, high_res: bool) -> PathBuf {
    let hash = Sha1::digest(url.as_bytes());
    let mut hex = String::with_capacity(40);
    for b in hash {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    if high_res {
        covers_dir.join(format!("{hex}_hq640.rgba"))
    } else {
        covers_dir.join(format!("{hex}.rgba"))
    }
}

async fn load_or_fetch_cover(
    http: &reqwest::Client,
    covers_dir: &Path,
    url: &str,
    high_res: bool,
) -> Option<(ColorImage, [[u8; 3]; 2])> {
    let path = cover_cache_path(covers_dir, url, high_res);
    if let Ok(bytes) = tokio::fs::read(&path).await
        && bytes.len() >= 8
    {
        let w = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let h = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        let expected = 8 + w.saturating_mul(h).saturating_mul(4);
        if w > 0
            && h > 0
            && bytes.len() == expected
            && let Ok(Some(res)) = tokio::task::spawn_blocking(move || {
                let img = ColorImage::from_rgba_unmultiplied([w, h], &bytes[8..]);
                let colors = crate::platform::webos::tv_ui::extract_cover_gradient_colors(&img);
                Some((img, colors))
            })
            .await
        {
            return Some(res);
        }
    }

    // When fetching high-res cover art for the active track, upgrade Spotify 64px/300px CDN
    // hashes (`ab67616d00004851` / `ab67616d00001e02`) to native 640x640 (`ab67616d0000b273`)
    // with seamless fallback to the original URL if the CDN does not carry the 640px variant.
    let upgraded_hq_url = if high_res {
        if url.contains("i.scdn.co/image/ab67616d00001e02") {
            Some(url.replacen("ab67616d00001e02", "ab67616d0000b273", 1))
        } else if url.contains("i.scdn.co/image/ab67616d00004851") {
            Some(url.replacen("ab67616d00004851", "ab67616d0000b273", 1))
        } else {
            None
        }
    } else {
        None
    };

    let mut raw_bytes = None;
    if let Some(ref hq_url) = upgraded_hq_url
        && let Ok(resp) = http
            .get(hq_url)
            .timeout(Duration::from_secs(12))
            .send()
            .await
        && resp.status().is_success()
        && let Ok(bytes) = resp.bytes().await
    {
        raw_bytes = Some(bytes);
    }
    let raw = match raw_bytes {
        Some(b) => b,
        None => {
            let resp = http
                .get(url)
                .timeout(Duration::from_secs(12))
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            resp.bytes().await.ok()?
        }
    };
    let max_side = if high_res {
        COVER_HQ_MAX_SIDE
    } else {
        COVER_MAX_SIDE
    };
    let filter = if high_res {
        FilterType::Lanczos3
    } else {
        FilterType::Triangle
    };
    let tmp_path = path.with_extension("rgba.tmp");
    let final_path = path;
    let (img, colors) =
        tokio::task::spawn_blocking(move || -> Option<(ColorImage, [[u8; 3]; 2])> {
            let dyn_img = image::load_from_memory(&raw).ok()?;
            let resized = if dyn_img.width() > max_side || dyn_img.height() > max_side {
                dyn_img.resize(max_side, max_side, filter)
            } else {
                dyn_img
            };
            let rgba = resized.to_rgba8();
            let (w, h) = rgba.dimensions();
            let pixels = rgba.into_raw();
            // Atomic cover cache write directly from `pixels` without allocating a duplicate
            // 1.64 MB `Vec<u8>` buffer (saves peak RAM on LG LJ615V).
            if let Ok(mut f) = std::fs::File::create(&tmp_path) {
                use std::io::Write;
                if f.write_all(&w.to_le_bytes()).is_ok()
                    && f.write_all(&h.to_le_bytes()).is_ok()
                    && f.write_all(&pixels).is_ok()
                {
                    let _ = std::fs::rename(&tmp_path, &final_path);
                } else {
                    let _ = std::fs::remove_file(&tmp_path);
                }
            }
            let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &pixels);
            let colors = crate::platform::webos::tv_ui::extract_cover_gradient_colors(&img);
            Some((img, colors))
        })
        .await
        .ok()??;

    Some((img, colors))
}

#[allow(clippy::too_many_arguments)]
fn run_live_worker(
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
    let cache_path = cache_dir.join("webos_live_catalog.json");
    let app_dirs_init = webos_paths::discover();
    let eq_config_dir = app_dirs_init.config.clone();
    let persisted_eq = load_persisted_eq(&eq_config_dir);
    let mut playback_settings = load_persisted_playback_settings(&eq_config_dir);
    let audio_cache_manager = Arc::new(Mutex::new(storage_cache::AudioCacheManager::new(
        app_dirs_init,
        storage_cache::CacheQuotaPolicy::with_mb(playback_settings.audio_cache_quota_mb),
    )));
    super::audio::set_crossfade_ms(playback_settings.crossfade_ms);
    super::audio::set_crossfade_curve(playback_settings.crossfade_curve);
    super::audio::set_crossfade_smart_silence(playback_settings.crossfade_smart_silence);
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
                let label =
                    if tag == format!("webos-v{current_ver}") || tag == format!("v{current_ver}") {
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

    let mut transport = QuotaTransport::new(http.clone());
    let mut local_engine: Option<WebOsPlaybackEngine> = None;
    let tracklist_cache: Arc<Mutex<BoundedTracklistCache>> =
        Arc::new(Mutex::new(BoundedTracklistCache::default()));
    let context_load_gen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut loaded_albums = false;
    let mut loaded_artists = false;
    let mut last_track_switch: Option<Instant> = None;
    let mut liked_next_offset: Option<usize> = None;
    let mut liked_refreshed_at: i64 = 0;
    let mut liked_saved_through: usize = 0;
    let mut liked_more_requested = false;
    let mut next_liked_page_at: Option<Instant> = None;
    let mut last_refresh_at: Option<Instant> = None;
    let mut active_account_id: Option<String> = None;
    let mut checked_liked_uris: HashSet<String> = HashSet::new();
    let mut crossfade_capture_state: Option<(String, Instant)> = None;
    let mut crossfade_handoff_pending: Option<(String, Instant)> = None;
    let mut crossfade_completed_uri: Option<String> = None;
    let mut crossfade_track_seen_at: Option<(String, Instant)> = None;
    let mut pending_cmds: std::collections::VecDeque<LiveCommand> =
        std::collections::VecDeque::new();
    let mut last_synced_queue_seq: u64 = 0;
    let mut pending_like_check_uri: Option<String> = None;
    let mut last_published_pos_ms: u32 = u32::MAX;
    let mut last_published_playing: bool = false;
    let mut last_published_duration_ms: u32 = 0;
    let mut last_published_shuffle: bool = playback_settings.shuffle;
    let mut shuffle_wanted: bool = playback_settings.shuffle;
    let mut shuffle_set_at: Option<Instant> = None;
    let mut last_published_repeat: RepeatMode = playback_settings.repeat_enum();
    let mut repeat_wanted: RepeatMode = playback_settings.repeat_enum();
    let mut repeat_set_at: Option<Instant> = None;
    let mut queue_shuffle_pending: Option<QueueShufflePending> = None;
    let mut playback_is_liked_context: bool = false;
    let mut pending_session_restore: Option<PersistedPlaybackSession> = None;
    let mut last_session_save_at: Instant = Instant::now();
    let mut last_session_saved_uri: Option<String> = None;
    let mut last_session_saved_pos_ms: u32 = 0;
    let resolved_track_cache: Arc<Mutex<HashMap<String, LiveTrackItem>>> =
        Arc::new(Mutex::new(HashMap::with_capacity(256)));
    let fetching_metadata_uris: Arc<Mutex<HashSet<String>>> =
        Arc::new(Mutex::new(HashSet::with_capacity(64)));

    let spawn_check_liked = |uri: String,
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

    while !shutdown.load(Ordering::SeqCst) {
        let poll_ms = if crossfade_capture_state.is_some() || crossfade_handoff_pending.is_some() {
            15
        } else {
            200
        };
        let next_cmd = if let Some(queued) = pending_cmds.pop_front() {
            Ok(queued)
        } else {
            cmd_rx.recv_timeout(Duration::from_millis(poll_ms))
        };
        let cmd = match next_cmd {
            Ok(cmd) => cmd,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(ref engine) = local_engine
                    && engine.has_live_player()
                {
                    let st = engine.state_snapshot();
                    let pos = engine.effective_position_ms(Instant::now());
                    if pending_session_restore.is_some() {
                        if st.track_uri.is_some() {
                            pending_session_restore = None;
                        } else {
                            continue;
                        }
                    }
                    let current_np_uri = snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .now_playing
                        .as_ref()
                        .and_then(|np| np.uri.clone());

                    let resolved_new_track = if let Some(ref engine_uri) = st.track_uri
                        && current_np_uri.as_deref() != Some(engine_uri.as_str())
                    {
                        let cached_hit = resolved_track_cache
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .get(engine_uri)
                            .cloned();
                        let local_hit = cached_hit.or_else(|| {
                            let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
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
                            cache_resolved_track(&resolved_track_cache, hit.clone());
                            Some(hit)
                        } else {
                            if let Some(session) = engine.session().cloned() {
                                let should_fetch = fetching_metadata_uris
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .insert(engine_uri.clone());
                                if should_fetch {
                                    let uri_bg = engine_uri.clone();
                                    let snap_bg = Arc::clone(&snapshot);
                                    let cb_bg = on_change.clone();
                                    let cache_bg = Arc::clone(&resolved_track_cache);
                                    let fetching_bg = Arc::clone(&fetching_metadata_uris);
                                    rt.spawn(async move {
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
                    let in_crossfade_transition = crossfade_handoff_pending.is_some();
                    let crossfade_busy =
                        in_crossfade_transition || super::audio::is_crossfade_active();
                    let raw_queue_updated = st.queue_sequence != last_synced_queue_seq
                        && (st.queue_current_uri.is_some() || !st.queue_next_uris.is_empty());
                    let queue_updated = if raw_queue_updated {
                        let cur_u = st.queue_current_uri.as_deref().or(st.track_uri.as_deref());
                        if let Some(ref pending) = queue_shuffle_pending
                            && pending.is_stale_response(cur_u, &st.queue_next_uris)
                        {
                            // Exact original Spotifast rule: skip lagging pre-shuffle queue order.
                            false
                        } else {
                            queue_shuffle_pending = None;
                            last_synced_queue_seq = st.queue_sequence;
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
                    let state_changed = st.playing != last_published_playing
                        || (st.duration_ms > 0 && st.duration_ms != last_published_duration_ms)
                        || st.shuffle != last_published_shuffle
                        || eng_repeat != last_published_repeat
                        || last_published_pos_ms == u32::MAX
                        || (i64::from(pos) - i64::from(last_published_pos_ms)).abs() >= 180;
                    let allow_state_update = state_changed
                        && (!in_crossfade_transition
                            || st.playing != last_published_playing
                            || last_published_pos_ms == u32::MAX
                            || pos >= last_published_pos_ms);
                    if resolved_new_track.is_some() || apply_set_queue || allow_state_update {
                        last_published_pos_ms = pos;
                        last_published_playing = st.playing;
                        if st.duration_ms > 0 {
                            last_published_duration_ms = st.duration_ms;
                        }
                        // Authoritative echo guard for shuffle & repeat:
                        // - Ignore stale engine defaults while paused/booting or within the hold window.
                        // - Only adopt an external Spotify Connect change once actively playing after hold.
                        let effective_shuffle = if st.shuffle != shuffle_wanted {
                            if !engine.has_live_player()
                                || !st.playing
                                || shuffle_set_at
                                    .is_some_and(|at| at.elapsed() < QUEUE_PLAYBACK_HOLD)
                            {
                                shuffle_wanted
                            } else {
                                shuffle_wanted = st.shuffle;
                                st.shuffle
                            }
                        } else {
                            shuffle_set_at = None;
                            st.shuffle
                        };
                        let effective_repeat = if eng_repeat != repeat_wanted {
                            if !engine.has_live_player()
                                || !st.playing
                                || repeat_set_at
                                    .is_some_and(|at| at.elapsed() < QUEUE_PLAYBACK_HOLD)
                            {
                                repeat_wanted
                            } else {
                                repeat_wanted = eng_repeat;
                                eng_repeat
                            }
                        } else {
                            repeat_set_at = None;
                            eng_repeat
                        };
                        last_published_shuffle = effective_shuffle;
                        last_published_repeat = effective_repeat;
                        let mut prefs_dirty = false;
                        if playback_settings.shuffle != effective_shuffle {
                            playback_settings.shuffle = effective_shuffle;
                            prefs_dirty = true;
                        }
                        if playback_settings.repeat_enum() != effective_repeat {
                            playback_settings.set_repeat_enum(effective_repeat);
                            prefs_dirty = true;
                        }
                        if prefs_dirty {
                            let dir_bg = eq_config_dir.clone();
                            let prefs_bg = playback_settings;
                            rt.spawn_blocking(move || {
                                save_persisted_playback_settings(&dir_bg, &prefs_bg);
                            });
                        }
                        let mut missing_queue_uris: Vec<String> = Vec::new();
                        let prebuilt_queue: Option<(Arc<Vec<LiveTrackItem>>, usize)> =
                            if apply_set_queue {
                                let (orig, cur_q, active, saved, np_uri) = {
                                    let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    (
                                        Arc::clone(&g.queue_original_tracks),
                                        Arc::clone(&g.queue_tracks),
                                        Arc::clone(&g.active_tracks),
                                        Arc::clone(&g.saved_tracks),
                                        g.now_playing.as_ref().and_then(|np| np.uri.clone()),
                                    )
                                };
                                let cache_snap = resolved_track_cache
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
                                let mut inflight = fetching_metadata_uris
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
                                let snap_bg = Arc::clone(&snapshot);
                                let cb_bg = on_change.clone();
                                let cache_bg = Arc::clone(&resolved_track_cache);
                                let fetching_bg = Arc::clone(&fetching_metadata_uris);
                                rt.spawn(async move {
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
                        update_snapshot(&snapshot, &on_change, |s| {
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
                            pending_like_check_uri = Some(uri);
                        } else {
                            spawn_check_liked(
                                uri,
                                &mut checked_liked_uris,
                                &auth.fresh_web_token,
                                &http,
                                &snapshot,
                                &on_change,
                                &rt,
                            );
                        }
                    } else if !crossfade_busy && let Some(uri) = pending_like_check_uri.take() {
                        spawn_check_liked(
                            uri,
                            &mut checked_liked_uris,
                            &auth.fresh_web_token,
                            &http,
                            &snapshot,
                            &on_change,
                            &rt,
                        );
                    }

                    if let Some(ref engine_uri) = st.track_uri {
                        let uri_changed =
                            last_session_saved_uri.as_deref() != Some(engine_uri.as_str());
                        let periodic_due = st.playing
                            && last_session_save_at.elapsed() >= SESSION_AUTOSAVE_INTERVAL
                            && pos.abs_diff(last_session_saved_pos_ms) >= 5_000;
                        if (uri_changed || periodic_due)
                            && let Some(sess) = build_persisted_session_from_snapshot(
                                &snapshot,
                                active_account_id.as_deref(),
                                playback_is_liked_context,
                                Some(pos),
                            )
                        {
                            last_session_save_at = Instant::now();
                            last_session_saved_uri = Some(engine_uri.clone());
                            last_session_saved_pos_ms = pos;
                            let dir_bg = eq_config_dir.clone();
                            rt.spawn_blocking(move || {
                                save_persisted_playback_session(&dir_bg, &sess);
                            });
                        }
                    }

                    // Mathematically optimized crossfade orchestration near the end of a track.
                    // Uses PlaybackCommand::CrossfadeNext / CrossfadeRepeatRestart so SinkBridge
                    // preserves the live 1000 ms ring cushion and captured outgoing tail.
                    let cf_ms = super::audio::crossfade_ms();
                    let effective_repeat = repeat_wanted;

                    // Track when the current track URI was first observed so a newly started
                    // track cannot trigger an outgoing crossfade in its opening seconds.
                    if let Some(ref uri) = st.track_uri {
                        if crossfade_track_seen_at
                            .as_ref()
                            .is_none_or(|(u, _)| u != uri)
                        {
                            crossfade_track_seen_at = Some((uri.clone(), Instant::now()));
                        }
                    } else {
                        crossfade_track_seen_at = None;
                    }

                    // Clear leaked capture state immediately if Track A transitioned naturally
                    // to Track B before our 20 ms poll observed tail_ready.
                    if let Some((ref cap_uri, _)) = crossfade_capture_state
                        && st.track_uri.as_deref() != Some(cap_uri.as_str())
                    {
                        crossfade_capture_state = None;
                    }

                    if let Some((ref old_uri, issued_at)) = crossfade_handoff_pending {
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
                                    super::audio::current_ring_buffered_ms(),
                                ))
                            } else {
                                None
                            };
                            crossfade_handoff_pending = None;
                            // Clear completed URI on Repeat-One restart so subsequent loops
                            // crossfade seamlessly instead of only the first loop.
                            if repeated_restart {
                                crossfade_completed_uri = None;
                            } else if let Some(msg) = timed_out_msg {
                                // Handoff stalled (>5s): reopen the write-gate and clear crossfade
                                // state so audio never deadlocks or suppresses Stopped events.
                                super::log_server::push_log("WARN", &msg);
                                if let Some(ref eng_ref) = local_engine {
                                    eng_ref.abort_crossfade_handoff();
                                } else {
                                    super::audio::cancel_crossfade();
                                }
                            }
                        }
                    } else if cf_ms > 0
                        && st.playing
                        && st.duration_ms
                            > cf_ms + super::audio::effective_cushion_ms(cf_ms) + 1_000
                    {
                        if let Some(ref uri) = st.track_uri {
                            // Never crossfade podcasts or ads.
                            let crossfade_eligible = !uri.starts_with("spotify:episode:")
                                && !uri.starts_with("spotify:ad:");
                            let rem_ms = st.duration_ms.saturating_sub(pos);
                            if !crossfade_eligible {
                                crossfade_capture_state = None;
                            } else if crossfade_capture_state
                                .as_ref()
                                .is_some_and(|(u, _)| u == uri)
                            {
                                let started_at = crossfade_capture_state
                                    .as_ref()
                                    .map(|(_, t)| *t)
                                    .unwrap_or_else(Instant::now);
                                let tail_ready = super::audio::is_crossfade_tail_ready();
                                // Scale capture timeout with cf_ms so 10–12 s crossfades never
                                // truncate prematurely on slower Wi-Fi or dual-core Cortex-A9.
                                let timeout_ms = 2_500u64 + (cf_ms as u64 / 3);
                                let timed_out =
                                    started_at.elapsed() >= Duration::from_millis(timeout_ms);
                                let ring_low = super::audio::current_ring_buffered_ms() <= 450
                                    && super::audio::has_captured_crossfade_tail();
                                if tail_ready || timed_out || ring_low {
                                    crossfade_capture_state = None;
                                    crossfade_completed_uri = Some(uri.clone());
                                    if tail_ready || super::audio::has_captured_crossfade_tail() {
                                        crossfade_handoff_pending =
                                            Some((uri.clone(), Instant::now()));
                                        super::log_server::push_log(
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
                                                super::audio::current_ring_buffered_ms(),
                                            ),
                                        );
                                        if let Some(ref mut eng_mut) = local_engine {
                                            let cmd = if effective_repeat == RepeatMode::Track {
                                                PlaybackCommand::CrossfadeRepeatRestart
                                            } else {
                                                PlaybackCommand::CrossfadeNext
                                            };
                                            if eng_mut.execute_command(cmd).is_err() {
                                                crossfade_handoff_pending = None;
                                                super::audio::cancel_crossfade();
                                            }
                                        }
                                    } else {
                                        // No tail decoded (e.g., severe network stall): cancel
                                        // cleanly so the outgoing track is never cut short.
                                        super::audio::cancel_crossfade();
                                    }
                                }
                            } else if !super::audio::is_crossfade_active()
                                && pos >= 3_000
                                && crossfade_track_seen_at.as_ref().is_some_and(|(u, t)| {
                                    u == uri && t.elapsed() >= Duration::from_millis(4_000)
                                })
                                && rem_ms <= cf_ms + super::audio::effective_cushion_ms(cf_ms) + 600
                                && crossfade_completed_uri.as_deref() != Some(uri.as_str())
                            {
                                let has_next = {
                                    let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                                    effective_repeat != RepeatMode::Off
                                        || (!g.queue_tracks.is_empty()
                                            && g.queue_index + 1 < g.queue_tracks.len())
                                };
                                if has_next {
                                    super::log_server::push_log(
                                        "INFO",
                                        &format!(
                                            "[XFADE] Trigger capture: uri={uri}, pos={pos}ms/{}ms (rem={rem_ms}ms), cf={cf_ms}ms, curve={:?}, smart_silence={}, ring={}ms",
                                            st.duration_ms,
                                            super::audio::crossfade_curve(),
                                            super::audio::crossfade_smart_silence(),
                                            super::audio::current_ring_buffered_ms(),
                                        ),
                                    );
                                    super::audio::begin_crossfade_capture();
                                    crossfade_capture_state = Some((uri.clone(), Instant::now()));
                                }
                            }
                        }
                    } else if !st.playing || cf_ms == 0 {
                        crossfade_capture_state = None;
                        crossfade_handoff_pending = None;
                    }
                }

                // Lazy, single-in-flight, paced pagination for Liked Songs (50 tracks per page)
                // triggered when the user scrolls near the end of the loaded list.
                if liked_more_requested
                    && !super::audio::is_crossfade_active()
                    && crossfade_capture_state.is_none()
                    && crossfade_handoff_pending.is_none()
                    && let Some(offset) = liked_next_offset
                    && next_liked_page_at.is_none_or(|due| Instant::now() >= due)
                {
                    liked_more_requested = false;
                    if let Ok(token) = (auth.fresh_web_token)() {
                        let path = format!("/me/tracks?limit=50&offset={offset}");
                        match rt.block_on(transport.get_json(&token, &path)) {
                            Ok(val) => {
                                let server_total =
                                    val.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
                                let has_next = val.get("next").and_then(Value::as_str).is_some();
                                let page = parse_saved_tracks(&val);
                                let page_len = page.len();
                                let new_len = {
                                    let mut total_after = offset;
                                    update_snapshot(&snapshot, &on_change, |s| {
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
                                liked_next_offset = if has_next
                                    && page_len > 0
                                    && next_off < server_total.max(next_off + 1)
                                {
                                    Some(next_off)
                                } else {
                                    None
                                };
                                next_liked_page_at = Some(Instant::now() + LIKED_PAGE_PACING);
                                log_server::push_log(
                                    "INFO",
                                    &format!(
                                        "[LIVE] Lazy-loaded Liked Songs page offset={offset} (+{page_len} -> {new_len}/{server_total}, next={liked_next_offset:?})"
                                    ),
                                );
                                // Match upstream Spotifast checkpoint cadence: persist every 500 tracks or on completion.
                                let should_checkpoint = liked_next_offset.is_none()
                                    || new_len.saturating_sub(liked_saved_through)
                                        >= LIKED_CHECKPOINT_STRIDE;
                                if should_checkpoint && let Some(ref acc) = active_account_id {
                                    liked_saved_through = new_len;
                                    persist_snapshot(
                                        &rt,
                                        &cache_path,
                                        acc,
                                        &snapshot,
                                        liked_next_offset,
                                        liked_refreshed_at,
                                    );
                                }
                            }
                            Err(e) => {
                                next_liked_page_at = Some(Instant::now() + Duration::from_secs(5));
                                update_snapshot(&snapshot, &on_change, |s| {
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
                        update_snapshot(&snapshot, &on_change, |s| {
                            s.saved_tracks_syncing = false;
                        });
                    }
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        let is_mutating_cmd = !matches!(
            cmd,
            LiveCommand::RequestCover(_) | LiveCommand::RequestCoverHighRes(_)
        );
        match cmd {
            LiveCommand::ClearSession => {
                super::ambient::stop_playback();
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                crossfade_completed_uri = None;
                crossfade_track_seen_at = None;
                cover_fail_counts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                local_engine = None;
                context_load_gen.fetch_add(1, Ordering::AcqRel);
                last_published_pos_ms = u32::MAX;
                tracklist_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                loaded_albums = false;
                loaded_artists = false;
                last_track_switch = None;
                queue_shuffle_pending = None;
                shuffle_set_at = None;
                resolved_track_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                fetching_metadata_uris
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                liked_next_offset = None;
                liked_refreshed_at = 0;
                liked_saved_through = 0;
                liked_more_requested = false;
                next_liked_page_at = None;
                last_refresh_at = None;
                active_account_id = None;
                pending_session_restore = None;
                playback_is_liked_context = false;
                last_session_saved_uri = None;
                last_session_saved_pos_ms = 0;
                clear_persisted_playback_session(&eq_config_dir);
                update_snapshot(&snapshot, &on_change, |s| {
                    *s = LiveCatalogSnapshot::default();
                });
            }
            LiveCommand::RefreshAll {
                account_id,
                display_name,
            } => {
                cover_fail_counts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                if let Some(ref acc) = account_id {
                    active_account_id = Some(acc.clone());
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
                        let restored_len = cached.saved_tracks.len();
                        let restored_total = cached.saved_tracks_total.max(restored_len);
                        liked_refreshed_at = cached.saved_tracks_refreshed_at;
                        liked_saved_through = restored_len;
                        liked_next_offset = cached
                            .saved_tracks_next_offset
                            .or_else(|| (restored_len < restored_total).then_some(restored_len));
                        let liked_uri = liked_collection_uri(Some(acc))
                            .unwrap_or_else(|| "spotify:collection:tracks".to_string());
                        let saved_arc = Arc::new(cached.saved_tracks);
                        let liked_set: HashSet<String> =
                            saved_arc.iter().map(|t| t.uri.clone()).collect();
                        update_snapshot(&snapshot, &on_change, |s| {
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

                let needs_session_restore = pending_session_restore.is_none()
                    && snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .now_playing
                        .is_none();
                if needs_session_restore
                    && let Some(sess) = load_persisted_playback_session(&eq_config_dir)
                {
                    let account_matches = sess.account_id.is_none()
                        || active_account_id.is_none()
                        || sess.account_id.as_deref() == active_account_id.as_deref();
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
                        update_snapshot(&snapshot, &on_change, |s| {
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
                                            liked_collection_uri(active_account_id.as_deref())
                                                .unwrap_or_else(|| {
                                                    "spotify:collection:tracks".to_string()
                                                })
                                        })
                                    });
                            }
                        });
                        playback_is_liked_context = sess.is_liked_context;
                        last_session_saved_uri = np.uri.clone();
                        last_session_saved_pos_ms = np.position_ms;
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
                        pending_session_restore = Some(sess);
                    }
                }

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

                let now_secs = now_unix_secs();
                let skip_liked_fetch = liked_cache_is_fresh(liked_refreshed_at, now_secs)
                    && !snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .saved_tracks
                        .is_empty();
                let refreshed_liked_next = rt.block_on(refresh_core_catalog(
                    &transport,
                    &token,
                    &snapshot,
                    &on_change,
                    display_name,
                    active_account_id.as_deref(),
                    skip_liked_fetch,
                ));
                if !skip_liked_fetch {
                    liked_next_offset = refreshed_liked_next;
                    liked_refreshed_at = now_secs;
                    liked_saved_through = snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .saved_tracks
                        .len();
                }
                last_refresh_at = Some(Instant::now());

                if let Some(ref acc) = active_account_id {
                    persist_snapshot(
                        &rt,
                        &cache_path,
                        acc,
                        &snapshot,
                        liked_next_offset,
                        liked_refreshed_at,
                    );
                }

                if local_engine.is_none()
                    && let Some(creds) = (auth.playback_credentials)()
                {
                    let initial_eq = snapshot.lock().unwrap_or_else(|e| e.into_inner()).eq;
                    local_engine = rt.block_on(try_start_local_engine(
                        creds,
                        &cache_dir,
                        initial_eq,
                        playback_settings.audio_cache_quota_mb,
                        Arc::clone(&audio_cache_manager),
                        on_change.clone(),
                        &auth.on_playback_connected,
                    ));
                    if let Some(ref mut eng) = local_engine {
                        let _ = eng.execute_command(PlaybackCommand::SetRepeat(
                            playback_settings.repeat_enum(),
                        ));
                        let _ = eng.execute_command(PlaybackCommand::SetShuffle(
                            playback_settings.shuffle,
                        ));
                    }
                }
                if let Some(session) = local_engine.as_ref().and_then(|e| e.session()) {
                    rt.block_on(sync_playlists_from_session(
                        session,
                        &snapshot,
                        &on_change,
                        active_account_id.as_deref(),
                    ));
                    {
                        let http_c = http.clone();
                        let session_c = session.clone();
                        let token_c = token.clone();
                        let snap_c = Arc::clone(&snapshot);
                        let on_change_c = on_change.clone();
                        let cache_path_c = cache_path.clone();
                        let acc_c = active_account_id.clone();
                        let liked_next_c = liked_next_offset;
                        let liked_at_c = liked_refreshed_at;
                        rt.spawn(async move {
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
                    if let Some(ref acc) = active_account_id {
                        persist_snapshot(
                            &rt,
                            &cache_path,
                            acc,
                            &snapshot,
                            liked_next_offset,
                            liked_refreshed_at,
                        );
                    }
                }
            }
            LiveCommand::LoadLibrarySection(section) => {
                let already = match section {
                    LiveLibrarySection::Albums => loaded_albums,
                    LiveLibrarySection::Artists => loaded_artists,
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
                            rt.block_on(transport.get_json(&token, "/me/albums?limit=30"))
                        {
                            let albums = parse_saved_albums(&val);
                            loaded_albums = true;
                            log_server::push_log(
                                "INFO",
                                &format!("[LIVE] Lazy-loaded {} saved albums", albums.len()),
                            );
                            let albums = Arc::new(albums);
                            update_snapshot(&snapshot, &on_change, |s| s.albums = albums);
                        }
                    }
                    LiveLibrarySection::Artists => {
                        if let Ok(val) = rt.block_on(
                            transport.get_json(&token, "/me/following?type=artist&limit=30"),
                        ) {
                            let artists = parse_followed_artists(&val);
                            loaded_artists = true;
                            log_server::push_log(
                                "INFO",
                                &format!("[LIVE] Lazy-loaded {} followed artists", artists.len()),
                            );
                            let top_fallback = Arc::new(artists.iter().take(6).cloned().collect());
                            let artists = Arc::new(artists);
                            update_snapshot(&snapshot, &on_change, |s| {
                                if s.home_top_artists.is_empty() {
                                    s.home_top_artists = top_fallback;
                                }
                                s.artists = artists;
                            });
                        }
                    }
                }
                if let Some(ref acc) = active_account_id {
                    persist_snapshot(
                        &rt,
                        &cache_path,
                        acc,
                        &snapshot,
                        liked_next_offset,
                        liked_refreshed_at,
                    );
                }
            }
            LiveCommand::OpenLikedSongs => {
                context_load_gen.fetch_add(1, Ordering::AcqRel);
                let (tracks, total) = {
                    let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    (Arc::clone(&g.saved_tracks), g.saved_tracks_total)
                };
                let ctx_uri = liked_collection_uri(active_account_id.as_deref())
                    .unwrap_or_else(|| "spotify:collection:tracks".to_string());
                update_snapshot(&snapshot, &on_change, |s| {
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
                if liked_next_offset.is_some() && !liked_more_requested {
                    liked_more_requested = true;
                    update_snapshot(&snapshot, &on_change, |s| {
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
                let load_gen = context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let cache_key = format!("playlist:{id}");
                let cached = tracklist_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cache_key)
                    .clone();
                if let Some(cached) = cached {
                    let n = cached.len();
                    let resolved_img = image_url
                        .clone()
                        .or_else(|| cached.iter().find_map(|t| t.image_url.clone()));
                    update_snapshot(&snapshot, &on_change, |s| {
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
                    update_snapshot(&snapshot, &on_change, |s| {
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
                    let session_opt = local_engine.as_ref().and_then(|e| e.session()).cloned();
                    let auth_fn = Arc::clone(&auth.fresh_web_token);
                    let http_c = http.clone();
                    let snap_c = Arc::clone(&snapshot);
                    let cb_c = on_change.clone();
                    let cache_c = Arc::clone(&tracklist_cache);
                    let gen_c = Arc::clone(&context_load_gen);
                    rt.spawn(async move {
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
                let load_gen = context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let cache_key = format!("album:{id}");
                let cached = tracklist_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cache_key)
                    .clone();
                if let Some(cached) = cached {
                    let n = cached.len();
                    update_snapshot(&snapshot, &on_change, |s| {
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
                    update_snapshot(&snapshot, &on_change, |s| {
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
                    let auth_fn = Arc::clone(&auth.fresh_web_token);
                    let http_c = http.clone();
                    let snap_c = Arc::clone(&snapshot);
                    let cb_c = on_change.clone();
                    let cache_c = Arc::clone(&tracklist_cache);
                    let gen_c = Arc::clone(&context_load_gen);
                    rt.spawn(async move {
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
                let load_gen = context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let cache_key = format!("artist:{id}");
                let cached_tracks = tracklist_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cache_key)
                    .clone();
                update_snapshot(&snapshot, &on_change, |s| {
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

                let session_opt = local_engine.as_ref().and_then(|e| e.session()).cloned();
                let auth_fn = Arc::clone(&auth.fresh_web_token);
                let http_c = http.clone();
                let snap_c = Arc::clone(&snapshot);
                let cb_c = on_change.clone();
                let cache_c = Arc::clone(&tracklist_cache);
                let gen_c = Arc::clone(&context_load_gen);
                rt.spawn(async move {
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
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                crossfade_completed_uri = None;
                crossfade_track_seen_at = None;
                pending_session_restore = None;
                playback_is_liked_context = is_liked_context;

                if local_engine.is_none()
                    && let Some(creds) = (auth.playback_credentials)()
                {
                    let initial_eq = snapshot.lock().unwrap_or_else(|e| e.into_inner()).eq;
                    local_engine = rt.block_on(try_start_local_engine(
                        creds,
                        &cache_dir,
                        initial_eq,
                        playback_settings.audio_cache_quota_mb,
                        Arc::clone(&audio_cache_manager),
                        on_change.clone(),
                        &auth.on_playback_connected,
                    ));
                    if let Some(ref mut eng) = local_engine {
                        let _ = eng.execute_command(PlaybackCommand::SetRepeat(
                            playback_settings.repeat_enum(),
                        ));
                        let _ = eng.execute_command(PlaybackCommand::SetShuffle(
                            playback_settings.shuffle,
                        ));
                    }
                    if let Some(session) = local_engine.as_ref().and_then(|e| e.session()).cloned()
                    {
                        let snap_c = Arc::clone(&snapshot);
                        let on_change_c = on_change.clone();
                        let acct_c = active_account_id.clone();
                        rt.spawn(async move {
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

                shuffle_wanted = shuffle;
                shuffle_set_at = Some(Instant::now());
                queue_shuffle_pending = None;
                if playback_settings.shuffle != shuffle {
                    playback_settings.shuffle = shuffle;
                    save_persisted_playback_settings(&eq_config_dir, &playback_settings);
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
                    liked_collection_uri(active_account_id.as_deref())
                } else {
                    context_uri.filter(|u| {
                        u.starts_with("spotify:playlist:") || u.starts_with("spotify:album:")
                    })
                };

                if let Some(ref mut engine) = local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::SetRepeat(repeat_wanted));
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

                if !played_locally && let Ok(token) = (auth.fresh_web_token)() {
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
                        rt.block_on(transport.connect_play_uris(&token, &remote_uris, remote_start))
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
                update_snapshot(&snapshot, &on_change, |s| {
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
                        &mut checked_liked_uris,
                        &auth.fresh_web_token,
                        &http,
                        &snapshot,
                        &on_change,
                        &rt,
                    );
                }
                last_published_pos_ms = u32::MAX;
            }
            LiveCommand::JumpToQueueIndex(idx) => {
                pending_session_restore = None;
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                crossfade_completed_uri = None;
                crossfade_track_seen_at = None;
                last_published_pos_ms = u32::MAX;
                let engine_cur_uri = local_engine
                    .as_ref()
                    .and_then(|e| e.state_snapshot().track_uri);
                let (skip_uris, reload_uris, reload_idx, cur_shuffle, chosen) = {
                    let mut snap = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    if idx < snap.queue_tracks.len() {
                        let prev_idx = snap.queue_index.min(snap.queue_tracks.len() - 1);
                        if idx == prev_idx {
                            if let Some(ref mut np) = snap.now_playing {
                                np.position_ms = 0;
                            }
                            if let Some(ref mut engine) = local_engine
                                && engine.has_live_player()
                            {
                                let _ = engine.execute_command(PlaybackCommand::Seek(0));
                            }
                            SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                            if let Some(ref cb) = on_change {
                                cb();
                            }
                            continue;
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
                            queue_shuffle_pending = None;
                            shuffle_wanted = cur_shuffle;
                            shuffle_set_at = Some(Instant::now());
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
                            local_audio_active: local_engine.is_some(),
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
                    if let Some(ref cb) = on_change {
                        cb();
                    }
                    if let Some(ref mut engine) = local_engine {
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
                        &mut checked_liked_uris,
                        &auth.fresh_web_token,
                        &http,
                        &snapshot,
                        &on_change,
                        &rt,
                    );
                }
            }
            LiveCommand::Play => {
                if let Some(restored) = pending_session_restore.take() {
                    if local_engine.is_none()
                        && let Some(creds) = (auth.playback_credentials)()
                    {
                        let initial_eq = snapshot.lock().unwrap_or_else(|e| e.into_inner()).eq;
                        local_engine = rt.block_on(try_start_local_engine(
                            creds,
                            &cache_dir,
                            initial_eq,
                            playback_settings.audio_cache_quota_mb,
                            Arc::clone(&audio_cache_manager),
                            on_change.clone(),
                            &auth.on_playback_connected,
                        ));
                        if let Some(ref mut eng) = local_engine {
                            let _ = eng.execute_command(PlaybackCommand::SetRepeat(
                                playback_settings.repeat_enum(),
                            ));
                            let _ = eng.execute_command(PlaybackCommand::SetShuffle(
                                playback_settings.shuffle,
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
                    if let Some(ref mut engine) = local_engine
                        && engine.has_live_player()
                        && !uris.is_empty()
                    {
                        let collection_ctx = if restored.is_liked_context && engine.has_spirc() {
                            liked_collection_uri(active_account_id.as_deref())
                        } else {
                            None
                        };
                        let cmd = if let Some(ctx_uri) = collection_ctx {
                            PlaybackCommand::LoadContext {
                                context_uri: ctx_uri,
                                offset_uri: start_uri.clone(),
                                start_ms,
                                shuffle: playback_settings.shuffle,
                            }
                        } else {
                            PlaybackCommand::LoadTracks {
                                uris,
                                start_index: start_idx,
                                start_ms,
                                shuffle: playback_settings.shuffle,
                            }
                        };
                        resumed_locally = engine.execute_command(cmd).is_ok();
                        last_published_pos_ms = u32::MAX;
                        log_server::push_log(
                            "INFO",
                            &format!(
                                "[SESSION] Resumed restored session (ok={resumed_locally} pos={start_ms}ms idx={start_idx})"
                            ),
                        );
                    }
                    update_snapshot(&snapshot, &on_change, |s| {
                        if let Some(ref mut np) = s.now_playing {
                            np.is_playing = resumed_locally;
                            np.local_audio_active = resumed_locally;
                        }
                    });
                } else {
                    if let Some(ref mut engine) = local_engine
                        && engine.has_live_player()
                    {
                        let _ = engine.execute_command(PlaybackCommand::Play);
                    } else if let Ok(token) = (auth.fresh_web_token)() {
                        let _ = rt.block_on(transport.put_empty(&token, "/me/player/play"));
                    }
                    update_snapshot(&snapshot, &on_change, |s| {
                        if let Some(ref mut np) = s.now_playing {
                            np.is_playing = true;
                        }
                    });
                }
            }
            LiveCommand::Pause => {
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                if let Some(ref mut engine) = local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::Pause);
                } else if let Ok(token) = (auth.fresh_web_token)() {
                    let _ = rt.block_on(transport.put_empty(&token, "/me/player/pause"));
                }
                let live_pos = local_engine
                    .as_ref()
                    .filter(|e| e.has_live_player())
                    .map(|e| e.effective_position_ms(Instant::now()));
                update_snapshot(&snapshot, &on_change, |s| {
                    if let Some(ref mut np) = s.now_playing {
                        np.is_playing = false;
                        if let Some(p) = live_pos {
                            np.position_ms = p;
                        }
                    }
                });
                if let Some(sess) = build_persisted_session_from_snapshot(
                    &snapshot,
                    active_account_id.as_deref(),
                    playback_is_liked_context,
                    live_pos,
                ) {
                    last_session_save_at = Instant::now();
                    let dir_bg = eq_config_dir.clone();
                    rt.spawn_blocking(move || {
                        save_persisted_playback_session(&dir_bg, &sess);
                    });
                }
            }
            LiveCommand::TogglePlayPause => {
                let currently_playing = snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .now_playing
                    .as_ref()
                    .is_some_and(|np| np.is_playing);
                if !currently_playing && pending_session_restore.is_some() {
                    pending_cmds.push_front(LiveCommand::Play);
                    continue;
                }
                if currently_playing {
                    super::audio::cancel_crossfade();
                    crossfade_capture_state = None;
                    crossfade_handoff_pending = None;
                }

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

                let live_pos = if currently_playing {
                    local_engine
                        .as_ref()
                        .filter(|e| e.has_live_player())
                        .map(|e| e.effective_position_ms(Instant::now()))
                } else {
                    None
                };
                update_snapshot(&snapshot, &on_change, |s| {
                    if let Some(ref mut np) = s.now_playing {
                        np.is_playing = !currently_playing;
                        if let Some(p) = live_pos {
                            np.position_ms = p;
                        }
                    }
                });
                if currently_playing
                    && let Some(sess) = build_persisted_session_from_snapshot(
                        &snapshot,
                        active_account_id.as_deref(),
                        playback_is_liked_context,
                        live_pos,
                    )
                {
                    last_session_save_at = Instant::now();
                    let dir_bg = eq_config_dir.clone();
                    rt.spawn_blocking(move || {
                        save_persisted_playback_session(&dir_bg, &sess);
                    });
                }
            }
            LiveCommand::NextTrack => {
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                crossfade_completed_uri = None;
                crossfade_track_seen_at = None;
                if last_track_switch.is_some_and(|t| t.elapsed() < Duration::from_millis(350)) {
                    continue;
                }
                last_track_switch = Some(Instant::now());
                if let Some(mut restored) = pending_session_restore.take() {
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
                            update_snapshot(&snapshot, &on_change, |s| {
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
                    pending_session_restore = Some(restored);
                    pending_cmds.push_front(LiveCommand::Play);
                    continue;
                }
                let spirc_active = local_engine.as_ref().is_some_and(|e| e.has_spirc());
                if let Some(ref mut engine) = local_engine
                    && engine.has_live_player()
                {
                    let _ = engine.execute_command(PlaybackCommand::Next);
                } else if let Ok(token) = (auth.fresh_web_token)() {
                    let _ = rt.block_on(transport.post_empty(&token, "/me/player/next"));
                }
                if !spirc_active {
                    update_snapshot(&snapshot, &on_change, |s| {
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
                                    local_audio_active: local_engine
                                        .as_ref()
                                        .is_some_and(|e| e.has_live_player()),
                                    status_hint: None,
                                    image_url: tr.image_url,
                                });
                            }
                        }
                    });
                }
                last_published_pos_ms = u32::MAX;
            }
            LiveCommand::PrevTrack => {
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                crossfade_completed_uri = None;
                crossfade_track_seen_at = None;
                if last_track_switch.is_some_and(|t| t.elapsed() < Duration::from_millis(350)) {
                    continue;
                }
                last_track_switch = Some(Instant::now());
                if let Some(mut restored) = pending_session_restore.take() {
                    let cur_pos = restored
                        .now_playing
                        .as_ref()
                        .map(|n| n.position_ms)
                        .unwrap_or(0);
                    if cur_pos > 3_000 {
                        if let Some(ref mut np) = restored.now_playing {
                            np.position_ms = 0;
                        }
                        update_snapshot(&snapshot, &on_change, |s| {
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
                            update_snapshot(&snapshot, &on_change, |s| {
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
                    pending_session_restore = Some(restored);
                    pending_cmds.push_front(LiveCommand::Play);
                    continue;
                }
                // Match upstream Spotifast (`PREVIOUS_RESTART_MS = 3_000`):
                // past 3 seconds, restart the current track; within the first 3 seconds,
                // step back to the previous track.
                const PREVIOUS_RESTART_MS: u32 = 3_000;
                let current_pos_ms = if let Some(ref engine) = local_engine
                    && engine.has_live_player()
                {
                    engine.effective_position_ms(Instant::now())
                } else {
                    snapshot
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .now_playing
                        .as_ref()
                        .map(|np| np.position_ms)
                        .unwrap_or(0)
                };
                if current_pos_ms > PREVIOUS_RESTART_MS {
                    if let Some(ref mut engine) = local_engine
                        && engine.has_live_player()
                    {
                        let _ = engine.execute_command(PlaybackCommand::Seek(0));
                    } else if let Ok(token) = (auth.fresh_web_token)() {
                        let _ = rt
                            .block_on(transport.put_empty(&token, "/me/player/seek?position_ms=0"));
                    }
                    update_snapshot(&snapshot, &on_change, |s| {
                        if let Some(ref mut np) = s.now_playing {
                            np.position_ms = 0;
                        }
                    });
                } else {
                    let spirc_active = local_engine.as_ref().is_some_and(|e| e.has_spirc());
                    if let Some(ref mut engine) = local_engine
                        && engine.has_live_player()
                    {
                        let _ = engine.execute_command(PlaybackCommand::Previous);
                    } else if let Ok(token) = (auth.fresh_web_token)() {
                        let _ = rt.block_on(transport.post_empty(&token, "/me/player/previous"));
                    }
                    if !spirc_active {
                        update_snapshot(&snapshot, &on_change, |s| {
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
                                        local_audio_active: local_engine
                                            .as_ref()
                                            .is_some_and(|e| e.has_live_player()),
                                        status_hint: None,
                                        image_url: tr.image_url,
                                    });
                                }
                            }
                        });
                    }
                    last_published_pos_ms = u32::MAX;
                }
            }
            LiveCommand::SeekToMs(initial_ms) => {
                last_published_pos_ms = u32::MAX;
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                crossfade_completed_uri = None;
                crossfade_track_seen_at = None;
                let (cur_pos, max_dur) = snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .now_playing
                    .as_ref()
                    .map(|np| (np.position_ms as i64, np.duration_ms as i64))
                    .unwrap_or((initial_ms as i64, u32::MAX as i64));
                let mut acc = (initial_ms as i64).clamp(0, max_dur.max(0));
                let _ = cur_pos;
                while let Ok(extra) = cmd_rx.try_recv() {
                    match extra {
                        LiveCommand::SeekToMs(ms) => {
                            acc = (ms as i64).clamp(0, max_dur.max(0));
                        }
                        LiveCommand::SeekRelativeMs(d) => {
                            acc = (acc + d).clamp(0, max_dur.max(0));
                        }
                        other => {
                            pending_cmds.push_back(other);
                            break;
                        }
                    }
                }
                let target_ms = acc as u32;

                if let Some(ref mut restored) = pending_session_restore {
                    if let Some(ref mut np) = restored.now_playing {
                        np.position_ms = target_ms;
                    }
                } else if let Some(ref mut engine) = local_engine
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
                if let Some(sess) = build_persisted_session_from_snapshot(
                    &snapshot,
                    active_account_id.as_deref(),
                    playback_is_liked_context,
                    Some(target_ms),
                ) {
                    last_session_save_at = Instant::now();
                    last_session_saved_pos_ms = target_ms;
                    let dir_bg = eq_config_dir.clone();
                    rt.spawn_blocking(move || {
                        save_persisted_playback_session(&dir_bg, &sess);
                    });
                }
            }
            LiveCommand::SeekRelativeMs(delta) => {
                last_published_pos_ms = u32::MAX;
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                crossfade_completed_uri = None;
                crossfade_track_seen_at = None;
                let (cur_pos, max_dur) = snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .now_playing
                    .as_ref()
                    .map(|np| (np.position_ms as i64, np.duration_ms as i64))
                    .unwrap_or((0, u32::MAX as i64));
                let mut acc = (cur_pos + delta).clamp(0, max_dur.max(0));
                while let Ok(extra) = cmd_rx.try_recv() {
                    match extra {
                        LiveCommand::SeekRelativeMs(d) => {
                            acc = (acc + d).clamp(0, max_dur.max(0));
                        }
                        LiveCommand::SeekToMs(ms) => {
                            acc = (ms as i64).clamp(0, max_dur.max(0));
                        }
                        other => {
                            pending_cmds.push_back(other);
                            break;
                        }
                    }
                }
                let target_ms = acc as u32;

                if let Some(ref mut restored) = pending_session_restore {
                    if let Some(ref mut np) = restored.now_playing {
                        np.position_ms = target_ms;
                    }
                } else if let Some(ref mut engine) = local_engine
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
                if let Some(sess) = build_persisted_session_from_snapshot(
                    &snapshot,
                    active_account_id.as_deref(),
                    playback_is_liked_context,
                    Some(target_ms),
                ) {
                    last_session_save_at = Instant::now();
                    last_session_saved_pos_ms = target_ms;
                    let dir_bg = eq_config_dir.clone();
                    rt.spawn_blocking(move || {
                        save_persisted_playback_session(&dir_bg, &sess);
                    });
                }
            }
            LiveCommand::SetShuffle(enabled) => {
                shuffle_wanted = enabled;
                shuffle_set_at = Some(Instant::now());
                queue_shuffle_pending = {
                    let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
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
                playback_settings.shuffle = enabled;
                last_published_shuffle = enabled;
                if let Some(ref mut engine) = local_engine {
                    let _ = engine.execute_command(PlaybackCommand::SetShuffle(enabled));
                }
                if !local_engine.as_ref().is_some_and(|e| e.has_live_player())
                    && let Ok(token) = (auth.fresh_web_token)()
                {
                    let _ = rt.block_on(
                        transport.put_empty(&token, &format!("/me/player/shuffle?state={enabled}")),
                    );
                }
                update_snapshot(&snapshot, &on_change, |s| {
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
                let dir_bg = eq_config_dir.clone();
                let prefs_bg = playback_settings;
                rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            LiveCommand::SetRepeat(mode) => {
                repeat_wanted = mode;
                repeat_set_at = Some(Instant::now());
                last_published_repeat = mode;
                playback_settings.set_repeat_enum(mode);
                if let Some(ref mut engine) = local_engine {
                    let _ = engine.execute_command(PlaybackCommand::SetRepeat(mode));
                }
                if !local_engine.as_ref().is_some_and(|e| e.has_live_player())
                    && let Ok(token) = (auth.fresh_web_token)()
                {
                    let state_str = match mode {
                        RepeatMode::Off => "off",
                        RepeatMode::Context => "context",
                        RepeatMode::Track => "track",
                    };
                    let _ = rt.block_on(
                        transport
                            .put_empty(&token, &format!("/me/player/repeat?state={state_str}")),
                    );
                }
                update_snapshot(&snapshot, &on_change, |s| {
                    s.repeat_mode = mode;
                });
                let dir_bg = eq_config_dir.clone();
                let prefs_bg = playback_settings;
                rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            LiveCommand::SetCrossfadeMs(ms) => {
                let clamped = ms.min(super::audio::MAX_CROSSFADE_MS);
                playback_settings.crossfade_ms = clamped;
                super::audio::set_crossfade_ms(clamped);
                if clamped == 0 {
                    super::audio::cancel_crossfade();
                    crossfade_capture_state = None;
                    crossfade_handoff_pending = None;
                }
                update_snapshot(&snapshot, &on_change, |s| {
                    s.crossfade_ms = clamped;
                });
                let dir_bg = eq_config_dir.clone();
                let prefs_bg = playback_settings;
                rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            LiveCommand::SetCrossfadeCurve(curve) => {
                playback_settings.crossfade_curve = curve;
                super::audio::set_crossfade_curve(curve);
                update_snapshot(&snapshot, &on_change, |s| {
                    s.crossfade_curve = curve;
                });
                let dir_bg = eq_config_dir.clone();
                let prefs_bg = playback_settings;
                rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            LiveCommand::SetCrossfadeSmartSilence(enabled) => {
                playback_settings.crossfade_smart_silence = enabled;
                super::audio::set_crossfade_smart_silence(enabled);
                update_snapshot(&snapshot, &on_change, |s| {
                    s.crossfade_smart_silence = enabled;
                });
                let dir_bg = eq_config_dir.clone();
                let prefs_bg = playback_settings;
                rt.spawn_blocking(move || {
                    save_persisted_playback_settings(&dir_bg, &prefs_bg);
                });
            }
            LiveCommand::ToggleSaveActiveContext => {
                let (kind, id, uri, was_saved) = {
                    let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        g.active_context_kind,
                        g.active_context_id.clone(),
                        g.active_context_uri.clone(),
                        g.active_context_saved,
                    )
                };
                if let (Some(kind), Some(id), Some(uri)) = (kind, id, uri)
                    && kind != LiveItemKind::LikedSongs
                    && let Ok(token) = (auth.fresh_web_token)()
                {
                    let res = match kind {
                        LiveItemKind::Artist => {
                            let path = format!("/me/following?type=artist&ids={id}");
                            if was_saved {
                                rt.block_on(transport.delete_empty(&token, &path))
                            } else {
                                rt.block_on(transport.put_empty(&token, &path))
                            }
                        }
                        _ => {
                            let path = format!("/me/library?uris={}", urlencoding::encode(&uri));
                            if was_saved {
                                rt.block_on(transport.delete_empty(&token, &path))
                            } else {
                                rt.block_on(transport.put_empty(&token, &path))
                            }
                        }
                    };
                    if res.is_ok() {
                        update_snapshot(&snapshot, &on_change, |s| {
                            s.active_context_saved = !was_saved;
                        });
                    }
                }
            }
            LiveCommand::ToggleLikeTrack { uri, track } => {
                let was_liked = snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .liked_uris
                    .contains(&uri);
                if let Ok(token) = (auth.fresh_web_token)() {
                    let path = format!("/me/library?uris={}", urlencoding::encode(&uri));
                    let res = if was_liked {
                        rt.block_on(transport.delete_empty(&token, &path))
                    } else {
                        rt.block_on(transport.put_empty(&token, &path))
                    };
                    if res.is_ok() {
                        update_snapshot(&snapshot, &on_change, |s| {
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
                let load_gen = context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                let Some(station_uri) = station_uri_for_track(&track_uri) else {
                    update_snapshot(&snapshot, &on_change, |s| {
                        s.active_list_title = format!("Радио: {track_title}");
                        s.active_list_subtitle =
                            "Радио недоступно для локального трека".to_string();
                        s.loading = false;
                    });
                    continue;
                };
                update_snapshot(&snapshot, &on_change, |s| {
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
                if local_engine.is_none()
                    && let Some(creds) = (auth.playback_credentials)()
                {
                    let initial_eq = snapshot.lock().unwrap_or_else(|e| e.into_inner()).eq;
                    local_engine = rt.block_on(try_start_local_engine(
                        creds,
                        &cache_dir,
                        initial_eq,
                        playback_settings.audio_cache_quota_mb,
                        Arc::clone(&audio_cache_manager),
                        on_change.clone(),
                        &auth.on_playback_connected,
                    ));
                    if let Some(ref mut eng) = local_engine {
                        let _ = eng.execute_command(PlaybackCommand::SetRepeat(repeat_wanted));
                        let _ = eng.execute_command(PlaybackCommand::SetShuffle(shuffle_wanted));
                    }
                }
                let session_owned = local_engine.as_ref().and_then(|e| e.session()).cloned();
                let snap_c = Arc::clone(&snapshot);
                let cb_c = on_change.clone();
                let gen_c = Arc::clone(&context_load_gen);
                let title_c = track_title;
                let artist_c = artist;
                let img_c = image_url;
                rt.spawn(async move {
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
                if let Some(ref mut engine) = local_engine
                    && engine.has_live_player()
                    && engine
                        .execute_command(PlaybackCommand::AddToQueue(track.uri.clone()))
                        .is_ok()
                {
                    queued = true;
                }
                if !queued && let Ok(token) = (auth.fresh_web_token)() {
                    let path = format!("/me/player/queue?uri={}", urlencoding::encode(&track.uri));
                    if rt.block_on(transport.post_empty(&token, &path)).is_ok() {
                        queued = true;
                    }
                }
                if queued {
                    update_snapshot(&snapshot, &on_change, |s| {
                        let insert_at = (s.queue_index + 1).min(s.queue_tracks.len());
                        Arc::make_mut(&mut s.queue_tracks).insert(insert_at, track);
                    });
                }
            }
            LiveCommand::RemoveFromQueue { index } => {
                let removed = {
                    let mut snap = snapshot.lock().unwrap_or_else(|e| e.into_inner());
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
                        super::audio::cancel_crossfade();
                        crossfade_capture_state = None;
                        crossfade_handoff_pending = None;
                    }
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    if let Some(ref cb) = on_change {
                        cb();
                    }
                    if let Some(ref mut engine) = local_engine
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
                    let mut snap = snapshot.lock().unwrap_or_else(|e| e.into_inner());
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
                        super::audio::cancel_crossfade();
                        crossfade_capture_state = None;
                        crossfade_handoff_pending = None;
                    }
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    if let Some(ref cb) = on_change {
                        cb();
                    }
                    if let Some(ref mut engine) = local_engine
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
                    let mut snap = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    let keep = (snap.queue_index + 1).min(snap.queue_tracks.len());
                    if keep < snap.queue_tracks.len() {
                        Arc::make_mut(&mut snap.queue_tracks).truncate(keep);
                        true
                    } else {
                        false
                    }
                };
                if cleared {
                    super::audio::cancel_crossfade();
                    crossfade_capture_state = None;
                    crossfade_handoff_pending = None;
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    if let Some(ref cb) = on_change {
                        cb();
                    }
                    if let Some(ref mut engine) = local_engine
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
                if let Ok(token) = (auth.fresh_web_token)() {
                    let url = format!("{SPOTIFY_API_BASE}/playlists/{playlist_id}/tracks");
                    let body = serde_json::json!({ "uris": [track_uri] });
                    let http_c = http.clone();
                    let pl_id_c = playlist_id.clone();
                    let cache_c = Arc::clone(&tracklist_cache);
                    rt.spawn(async move {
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
                    if let Ok(token) = (auth.fresh_web_token)() {
                        let path = format!("/me/library?uris={}", urlencoding::encode(&track_uri));
                        if rt.block_on(transport.delete_empty(&token, &path)).is_ok() {
                            update_snapshot(&snapshot, &on_change, |s| {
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
                    && let Ok(token) = (auth.fresh_web_token)()
                {
                    let url = format!("{SPOTIFY_API_BASE}/playlists/{pl_id}/tracks");
                    let body = serde_json::json!({ "tracks": [{ "uri": track_uri }] });
                    let http_c = http.clone();
                    let snap_c = Arc::clone(&snapshot);
                    let cb_c = on_change.clone();
                    let cache_c = Arc::clone(&tracklist_cache);
                    rt.spawn(async move {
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
                let load_gen = context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                update_snapshot(&snapshot, &on_change, |s| {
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
                let session_owned = local_engine.as_ref().and_then(|e| e.session()).cloned();
                let auth_fn = Arc::clone(&auth.fresh_web_token);
                let http_c = http.clone();
                let snap_c = Arc::clone(&snapshot);
                let cb_c = on_change.clone();
                let cache_c = Arc::clone(&tracklist_cache);
                let gen_c = Arc::clone(&context_load_gen);
                rt.spawn(async move {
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
                let load_gen = context_load_gen.fetch_add(1, Ordering::AcqRel) + 1;
                update_snapshot(&snapshot, &on_change, |s| {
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
                let session_owned = local_engine.as_ref().and_then(|e| e.session()).cloned();
                let auth_fn = Arc::clone(&auth.fresh_web_token);
                let http_c = http.clone();
                let snap_c = Arc::clone(&snapshot);
                let cb_c = on_change.clone();
                let gen_c = Arc::clone(&context_load_gen);
                rt.spawn(async move {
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
                update_snapshot(&snapshot, &on_change, |s| {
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
                let session_owned = local_engine.as_ref().and_then(|e| e.session()).cloned();
                let http_c = http.clone();
                let lyr_dir_c = lyrics_cache_dir.clone();
                let snap_c = Arc::clone(&snapshot);
                let on_change_c = on_change.clone();
                let uri_c = uri.clone();
                rt.spawn(async move {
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
                    update_snapshot(&snapshot, &on_change, |s| {
                        s.search = Arc::new(LiveSearchResults::default());
                    });
                } else {
                    update_snapshot(&snapshot, &on_change, |s| {
                        let search = Arc::make_mut(&mut s.search);
                        search.query = trimmed.clone();
                        search.loading = true;
                        search.error = None;
                    });
                    match (auth.fresh_web_token)() {
                        Ok(token) => {
                            let encoded = percent_encode_query(&trimmed);
                            let path = format!(
                                "/search?q={encoded}&type=track,artist,album,playlist&limit=10"
                            );
                            match rt.block_on(transport.get_json(&token, &path)) {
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
                                    update_snapshot(&snapshot, &on_change, |s| {
                                        s.search = parsed;
                                    });
                                }
                                Err(e) => {
                                    update_snapshot(&snapshot, &on_change, |s| {
                                        let search = Arc::make_mut(&mut s.search);
                                        search.loading = false;
                                        search.error = Some(e);
                                    });
                                }
                            }
                        }
                        Err(e) => {
                            update_snapshot(&snapshot, &on_change, |s| {
                                let search = Arc::make_mut(&mut s.search);
                                search.loading = false;
                                search.error = Some(e);
                            });
                        }
                    }
                }
            }
            LiveCommand::ClearSearch => {
                update_snapshot(&snapshot, &on_change, |s| {
                    s.search = Arc::new(LiveSearchResults::default());
                });
            }
            LiveCommand::UpdateEq(settings) => {
                save_persisted_eq(&eq_config_dir, &settings);
                if let Some(ref engine) = local_engine {
                    let handle = engine.eq_handle();
                    if let Ok(mut g) = handle.lock() {
                        *g = settings;
                    }
                }
                update_snapshot(&snapshot, &on_change, |s| {
                    s.eq = settings;
                });
            }
            LiveCommand::UpdateSleep(settings) => {
                let cfg_dir = eq_config_dir.clone();
                rt.spawn_blocking(move || {
                    save_persisted_sleep(&cfg_dir, &settings);
                });
            }
            LiveCommand::RequestCover(_) | LiveCommand::RequestCoverHighRes(_) => {}
            LiveCommand::PauseForBackground => {
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                let live_pos = local_engine
                    .as_ref()
                    .filter(|e| e.has_live_player())
                    .map(|e| e.effective_position_ms(Instant::now()));
                if let Some(sess) = build_persisted_session_from_snapshot(
                    &snapshot,
                    active_account_id.as_deref(),
                    playback_is_liked_context,
                    live_pos,
                ) {
                    save_persisted_playback_session(&eq_config_dir, &sess);
                }
                if let Some(ref mut engine) = local_engine {
                    let _ = engine.execute_command(PlaybackCommand::PauseForBackground);
                }
            }
            LiveCommand::ResumeFromForeground => {
                if let Some(ref mut engine) = local_engine {
                    let _ = engine.execute_command(PlaybackCommand::ResumeFromForeground);
                }
            }
            LiveCommand::ReleaseAudioFocus => {
                super::audio::cancel_crossfade();
                crossfade_capture_state = None;
                crossfade_handoff_pending = None;
                if let Some(ref mut engine) = local_engine {
                    let _ = engine.execute_command(PlaybackCommand::ReleaseFocus);
                }
            }
            LiveCommand::ClearAudioCache => {
                let live_cache = local_engine.as_ref().and_then(|e| e.session_cache());
                let snap_c = Arc::clone(&snapshot);
                let cb_c = on_change.clone();
                rt.spawn_blocking(move || {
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
                cover_fail_counts
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                let snap_c = Arc::clone(&snapshot);
                let cb_c = on_change.clone();
                rt.spawn_blocking(move || {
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
                rt.spawn_blocking(move || {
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
                let snap_c = Arc::clone(&snapshot);
                let cb_c = on_change.clone();
                rt.spawn_blocking(move || {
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
                playback_settings.audio_cache_quota_mb = clamped;
                save_persisted_playback_settings(&eq_config_dir, &playback_settings);
                {
                    let mut mgr = audio_cache_manager
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    mgr.set_policy(storage_cache::CacheQuotaPolicy::with_mb(clamped));
                }
                let mgr_c = Arc::clone(&audio_cache_manager);
                let live_cache = local_engine.as_ref().and_then(|e| e.session_cache());
                let snap_c = Arc::clone(&snapshot);
                let cb_c = on_change.clone();
                rt.spawn_blocking(move || {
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
                if let Some(ref mut engine) = local_engine {
                    engine.set_local_files_dirs(dirs.clone());
                }
                rt.spawn_blocking(move || {
                    let index = local_files::scan_local_folders(&dirs);
                    log_server::push_log(
                        "INFO",
                        &format!("[LOCAL] Indexed {} local audio tracks", index.len()),
                    );
                });
            }
            LiveCommand::RescanLocalFiles => {
                rt.spawn_blocking(move || {
                    let app_dirs = webos_paths::discover();
                    let dirs = webos_paths::default_local_files_dirs_for(&app_dirs);
                    let index = local_files::scan_local_folders(&dirs);
                    log_server::push_log(
                        "INFO",
                        &format!("[LOCAL] Rescanned {} local audio tracks", index.len()),
                    );
                });
            }
            LiveCommand::PlayOrSaveAmbient { uri, title, artist } => {
                let lib = super::ambient::AmbientLibrary::open_default();
                if let Some(path) = lib.path_for_uri(&uri) {
                    super::ambient::start_playback(uri.clone(), path);
                    let mut g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    g.ambient_tracks = lib.tracks().to_vec();
                    g.ambient_active_uri = Some(uri);
                    g.ambient_downloading = None;
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    if let Some(cb) = on_change.as_ref() {
                        cb();
                    }
                } else if let Some(session) =
                    local_engine.as_ref().and_then(|e| e.session()).cloned()
                {
                    {
                        let mut g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                        g.ambient_downloading = Some(title.clone());
                        SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    }
                    if let Some(cb) = on_change.as_ref() {
                        cb();
                    }
                    let snap_bg = Arc::clone(&snapshot);
                    let on_chg_bg = on_change.clone();
                    rt.spawn(async move {
                        log_server::push_log(
                            "INFO",
                            &format!("[AMBIENT] Capturing track '{title}' ({uri})..."),
                        );
                        match super::ambient::capture_spotify_track_to_ambient(
                            session,
                            uri.clone(),
                            title.clone(),
                            artist,
                        )
                        .await
                        {
                            Ok(meta) => {
                                let lib2 = super::ambient::AmbientLibrary::open_default();
                                if let Some(path) = lib2.path_for_uri(&meta.uri) {
                                    super::ambient::start_playback(meta.uri.clone(), path);
                                }
                                log_server::push_log(
                                    "INFO",
                                    &format!(
                                        "[AMBIENT] Saved '{}' ({} ms, {} KB) and started looping",
                                        meta.title,
                                        meta.duration_ms,
                                        meta.size_bytes / 1024
                                    ),
                                );
                                let mut g = snap_bg.lock().unwrap_or_else(|e| e.into_inner());
                                g.ambient_tracks = lib2.tracks().to_vec();
                                g.ambient_active_uri = Some(meta.uri);
                                g.ambient_downloading = None;
                                SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                            }
                            Err(e) => {
                                log_server::push_log(
                                    "WARN",
                                    &format!("[AMBIENT] Capture failed for '{title}': {e}"),
                                );
                                let mut g = snap_bg.lock().unwrap_or_else(|e| e.into_inner());
                                g.ambient_downloading = None;
                                SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                            }
                        }
                        if let Some(cb) = on_chg_bg.as_ref() {
                            cb();
                        }
                    });
                } else {
                    log_server::push_log(
                        "WARN",
                        "[AMBIENT] Cannot capture track: Spotify playback session is not connected yet",
                    );
                }
            }
            LiveCommand::SelectAmbient { uri } => {
                match uri {
                    Some(u) => {
                        let lib = super::ambient::AmbientLibrary::open_default();
                        if let Some(path) = lib.path_for_uri(&u) {
                            super::ambient::start_playback(u.clone(), path);
                            let mut g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                            g.ambient_tracks = lib.tracks().to_vec();
                            g.ambient_active_uri = Some(u);
                            SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                        }
                    }
                    None => {
                        super::ambient::stop_playback();
                        let mut g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                        g.ambient_active_uri = None;
                        SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                    }
                }
                if let Some(cb) = on_change.as_ref() {
                    cb();
                }
            }
            LiveCommand::SetAmbientVolume(pct) => {
                let clamped = pct.clamp(5, 100);
                let mut lib = super::ambient::AmbientLibrary::open_default();
                lib.set_volume_pct(clamped);
                super::ambient::set_volume_pct(clamped);
                {
                    let mut g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    g.ambient_volume_pct = clamped;
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                }
                if let Some(cb) = on_change.as_ref() {
                    cb();
                }
            }
            LiveCommand::DeleteAmbient(uri) => {
                if super::ambient::active_uri().as_deref() == Some(uri.as_str()) {
                    super::ambient::stop_playback();
                }
                let mut lib = super::ambient::AmbientLibrary::open_default();
                let _ = lib.remove_by_uri(&uri);
                {
                    let mut g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                    g.ambient_tracks = lib.tracks().to_vec();
                    g.ambient_active_uri = super::ambient::active_uri();
                    SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
                }
                if let Some(cb) = on_change.as_ref() {
                    cb();
                }
            }
        }
        if is_mutating_cmd {
            let mut g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
            g.last_applied_command_seq = g.last_applied_command_seq.saturating_add(1);
            SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
        }
    }
    let final_pos = local_engine
        .as_ref()
        .filter(|e| e.has_live_player())
        .map(|e| e.effective_position_ms(Instant::now()));
    if let Some(sess) = build_persisted_session_from_snapshot(
        &snapshot,
        active_account_id.as_deref(),
        playback_is_liked_context,
        final_pos,
    ) {
        save_persisted_playback_session(&eq_config_dir, &sess);
    }
}

fn persist_snapshot(
    rt: &tokio::runtime::Runtime,
    path: &Path,
    account_id: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    saved_tracks_next_offset: Option<usize>,
    saved_tracks_refreshed_at: i64,
) {
    // Sub-microsecond lock hold: clone only Arc handles and small scalars under the mutex.
    let cache = build_persisted_cache(
        account_id,
        snapshot,
        saved_tracks_next_offset,
        saved_tracks_refreshed_at,
    );
    if let Err(e) = rt.block_on(account_cache::write(path, &cache)) {
        log_server::push_log(
            "WARN",
            &format!("[LIVE] Failed to persist account_cache snapshot: {e}"),
        );
    }
}

async fn persist_snapshot_async(
    path: &Path,
    account_id: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    saved_tracks_next_offset: Option<usize>,
    saved_tracks_refreshed_at: i64,
) {
    let cache = build_persisted_cache(
        account_id,
        snapshot,
        saved_tracks_next_offset,
        saved_tracks_refreshed_at,
    );
    if let Err(e) = account_cache::write(path, &cache).await {
        log_server::push_log(
            "WARN",
            &format!("[LIVE] Failed to persist account_cache async: {e}"),
        );
    }
}

fn build_persisted_cache(
    account_id: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    saved_tracks_next_offset: Option<usize>,
    saved_tracks_refreshed_at: i64,
) -> account_cache::Cache<PersistedCatalog> {
    let (
        display_name,
        home_cards,
        home_top_artists,
        home_made_for_you,
        home_top_mixes,
        home_new_releases,
        home_recently_played,
        home_top_tracks,
        playlists,
        albums,
        artists,
        saved_tracks,
        saved_tracks_total,
    ) = {
        let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.display_name.clone(),
            Arc::clone(&g.home_cards),
            Arc::clone(&g.home_top_artists),
            Arc::clone(&g.home_made_for_you),
            Arc::clone(&g.home_top_mixes),
            Arc::clone(&g.home_new_releases),
            Arc::clone(&g.home_recently_played),
            Arc::clone(&g.home_top_tracks),
            Arc::clone(&g.playlists),
            Arc::clone(&g.albums),
            Arc::clone(&g.artists),
            Arc::clone(&g.saved_tracks),
            g.saved_tracks_total,
        )
    };
    let persisted = PersistedCatalog {
        display_name,
        home_cards: (*home_cards).clone(),
        home_top_artists: (*home_top_artists).clone(),
        home_made_for_you: (*home_made_for_you).clone(),
        home_top_mixes: (*home_top_mixes).clone(),
        home_new_releases: (*home_new_releases).clone(),
        home_recently_played: (*home_recently_played).clone(),
        home_top_tracks: (*home_top_tracks).clone(),
        playlists: (*playlists).clone(),
        albums: (*albums).clone(),
        artists: (*artists).clone(),
        saved_tracks: (*saved_tracks).clone(),
        saved_tracks_total,
        saved_tracks_next_offset,
        saved_tracks_refreshed_at,
    };
    account_cache::Cache::new(account_id.to_string(), persisted)
}

async fn try_start_local_engine(
    creds: Credentials,
    cache_dir: &Path,
    initial_eq: EqSettings,
    audio_cache_quota_mb: u64,
    audio_cache_manager: Arc<Mutex<storage_cache::AudioCacheManager>>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    on_playback_connected: &Arc<dyn Fn(Credentials) + Send + Sync>,
) -> Option<WebOsPlaybackEngine> {
    let eq_shared = eq::shared();
    if let Ok(mut g) = eq_shared.lock() {
        *g = initial_eq;
    }
    let app_dirs = webos_paths::discover();
    let audio_cache_dir = app_dirs.audio_cache_dir();
    let volume_dir = cache_dir.join("volume");
    let clamped_mb = audio_cache_quota_mb.clamp(
        storage_cache::MIN_AUDIO_CACHE_MB,
        storage_cache::WEBOS_MAX_AUDIO_CACHE_MB,
    );
    let quota_bytes = clamped_mb * storage_cache::BYTES_PER_MIB;
    let local_dir = webos_paths::default_local_files_dirs_for(&app_dirs)
        .into_iter()
        .next();
    let config = EngineConfig {
        eq: eq_shared,
        audio_cache_dir: Some(audio_cache_dir),
        volume_dir: Some(volume_dir),
        audio_cache_limit: Some(quota_bytes),
        local_files: local_dir,
        ..EngineConfig::default()
    }
    .with_storage_cache(audio_cache_manager);
    let mut engine = WebOsPlaybackEngine::new(config.clone());
    if let Some(ref cb) = on_change {
        let cb = Arc::clone(cb);
        engine.set_notify(Some(Arc::new(move |_| cb())));
    }
    match engine.connect(creds.clone(), None).await {
        Ok(()) => {
            let reusable = engine
                .session_cache()
                .and_then(|c| c.credentials())
                .unwrap_or(creds);
            (on_playback_connected)(reusable);
            log_server::push_log(
                "INFO",
                "[LIVE] Local webOS librespot + Spirc player started (48 kHz SDL2, native context queue)",
            );
            return Some(engine);
        }
        Err(e) => {
            log_server::push_log(
                "WARN",
                &format!("[LIVE] Spirc connect failed ({e}); falling back to direct local player"),
            );
        }
    }

    let session_cfg = config.build_session_config(None);
    let cache = config.open_cache().ok();
    let session = Session::new(session_cfg, cache);
    match session.connect(creds.clone(), true).await {
        Ok(()) => {
            let reusable = config
                .open_cache()
                .ok()
                .and_then(|c| c.credentials())
                .unwrap_or(creds);
            (on_playback_connected)(reusable);
            let mut fallback_engine = WebOsPlaybackEngine::new(config);
            if let Some(cb) = on_change {
                fallback_engine.set_notify(Some(Arc::new(move |_| cb())));
            }
            match fallback_engine.start_local_player(session) {
                Ok(_) => {
                    log_server::push_log(
                        "INFO",
                        "[LIVE] Local webOS librespot audio player started (48 kHz SDL2)",
                    );
                    Some(fallback_engine)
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
    transport: &QuotaTransport,
    token: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
    display_name: Option<String>,
    account_id: Option<&str>,
    skip_liked_fetch: bool,
) -> Option<usize> {
    log_server::push_log(
        "INFO",
        if skip_liked_fetch {
            "[LIVE] Fetching core Spotify catalog (2 requests; Liked Songs fresh in 15m cache)..."
        } else {
            "[LIVE] Fetching core Spotify catalog (3 quota-friendly requests)..."
        },
    );

    let mut t_playlists = transport.clone();
    let mut t_saved = transport.clone();
    let mut t_top = transport.clone();
    let mut t_recent = transport.clone();
    let mut t_top_tracks = transport.clone();
    let mut t_new_rel = transport.clone();
    let (playlists_res, saved_res, top_artists_res, recent_res, top_tracks_res, new_rel_res) = tokio::join!(
        async {
            let mut all_pages: Vec<LiveCardItem> = Vec::new();
            let mut first_err: Option<String> = None;
            let mut next_path = "/me/playlists?limit=50&offset=0".to_string();
            let mut offset = 0usize;
            for page in 0..20usize {
                match t_playlists.get_json(token, &next_path).await {
                    Ok(v) => {
                        let raw_len = v.get("items").and_then(Value::as_array).map_or(0, Vec::len);
                        all_pages.extend(parse_playlists(&v));
                        let next_url = v.get("next").and_then(Value::as_str);
                        if raw_len == 0 || next_url.is_none() {
                            break;
                        }
                        offset += raw_len;
                        next_path = next_url
                            .and_then(next_spotify_api_path)
                            .unwrap_or_else(|| format!("/me/playlists?limit=50&offset={offset}"));
                    }
                    Err(e) => {
                        if page == 0 {
                            first_err = Some(e);
                        }
                        break;
                    }
                }
            }
            if let Some(e) = first_err {
                Err(e)
            } else {
                Ok(all_pages)
            }
        },
        async {
            if skip_liked_fetch {
                None
            } else {
                Some(t_saved.get_json(token, "/me/tracks?limit=50").await)
            }
        },
        t_top.get_json(token, "/me/top/artists?limit=12&time_range=short_term"),
        t_recent.get_json(token, "/me/player/recently-played?limit=20"),
        t_top_tracks.get_json(token, "/me/top/tracks?limit=10&time_range=short_term"),
        t_new_rel.get_json(token, "/browse/new-releases?limit=12"),
    );

    let (existing_saved, existing_total, existing_playlists) = {
        let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        (
            Arc::clone(&g.saved_tracks),
            g.saved_tracks_total,
            Arc::clone(&g.playlists),
        )
    };

    let (merged_saved, saved_total, next_offset) = if let Some(Ok(ref val)) = saved_res {
        let server_total = val.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
        let page0 = parse_saved_tracks(val);
        let (merged, complete) = merge_liked_tracks_prefix(&existing_saved, page0, server_total);
        let eff_total = server_total.max(merged.len());
        let next = if !complete && merged.len() < eff_total {
            Some(merged.len())
        } else {
            None
        };
        (Arc::new(merged), eff_total, next)
    } else {
        let eff_total = existing_total.max(existing_saved.len());
        let next = (existing_saved.len() < eff_total).then_some(existing_saved.len());
        (existing_saved, eff_total, next)
    };

    let liked_uri =
        liked_collection_uri(account_id).unwrap_or_else(|| "spotify:collection:tracks".to_string());
    let mut playlists = Vec::new();
    playlists.push(LiveCardItem {
        id: "liked".to_string(),
        uri: liked_uri.clone(),
        title: "Любимые треки".to_string(),
        subtitle: format!("{} треков", saved_total),
        image_url: None,
        kind: LiveItemKind::LikedSongs,
    });
    let existing_img_by_id: HashMap<&str, &str> = existing_playlists
        .iter()
        .filter_map(|p| {
            p.image_url
                .as_deref()
                .filter(|u| {
                    !u.contains("mosaic.scdn.co")
                        || !u
                            .split("mosaic.scdn.co/")
                            .nth(1)
                            .unwrap_or("")
                            .contains(':')
                })
                .map(|u| (p.id.as_str(), u))
        })
        .collect();
    if let Ok(ref fetched) = playlists_res {
        for mut pl in fetched.iter().cloned() {
            if pl.image_url.is_none()
                && let Some(img) = existing_img_by_id.get(pl.id.as_str())
            {
                pl.image_url = Some((*img).to_string());
            }
            if !playlists.iter().any(|p| p.id == pl.id) {
                playlists.push(pl);
            }
        }
    }
    // Always preserve session-synced playlists (private/collaborative/followed beyond Web API).
    for prev in existing_playlists.iter() {
        if prev.kind != LiveItemKind::LikedSongs && !playlists.iter().any(|p| p.id == prev.id) {
            playlists.push(prev.clone());
        }
    }

    let home_top_artists = top_artists_res
        .as_ref()
        .ok()
        .map(parse_artists_array)
        .unwrap_or_default();
    let home_recently_played = recent_res
        .as_ref()
        .ok()
        .map(parse_recently_played_cards)
        .unwrap_or_default();
    let home_top_tracks = top_tracks_res
        .as_ref()
        .ok()
        .map(parse_tracks_array)
        .unwrap_or_default();
    let home_new_releases_web = new_rel_res
        .as_ref()
        .ok()
        .map(parse_new_releases_web)
        .unwrap_or_default();

    // Quick Access (4x2): mix recently played + user playlists + top artists.
    let mut home_cards: Vec<LiveCardItem> = Vec::with_capacity(8);
    for card in &home_recently_played {
        if home_cards.len() >= 4 {
            break;
        }
        if !home_cards.iter().any(|c| c.uri == card.uri) {
            home_cards.push(card.clone());
        }
    }
    for card in playlists
        .iter()
        .filter(|p| p.kind != LiveItemKind::LikedSongs)
    {
        if home_cards.len() >= 8 {
            break;
        }
        if !home_cards.iter().any(|c| c.uri == card.uri) {
            home_cards.push(card.clone());
        }
    }
    for artist in &home_top_artists {
        if home_cards.len() >= 8 {
            break;
        }
        if !home_cards.iter().any(|c| c.uri == artist.uri) {
            home_cards.push(artist.clone());
        }
    }

    let saved_failed = saved_res.as_ref().is_some_and(Result::is_err);
    let err = if playlists_res.is_err() && saved_failed && top_artists_res.is_err() {
        playlists_res.err()
    } else {
        None
    };

    log_server::push_log(
        "INFO",
        &format!(
            "[LIVE] Core catalog synced: user={:?} playlists={} liked_tracks={}/{} next_offset={:?} home_cards={}",
            display_name,
            playlists.len(),
            merged_saved.len(),
            saved_total,
            next_offset,
            home_cards.len(),
        ),
    );

    let liked_set: HashSet<String> = merged_saved.iter().map(|t| t.uri.clone()).collect();
    update_snapshot(snapshot, on_change, |s| {
        s.signed_in = true;
        s.loading = false;
        s.last_error = err;
        if display_name.is_some() {
            s.display_name = display_name;
        }
        s.home_cards = Arc::new(home_cards);
        if !home_top_artists.is_empty() {
            s.home_top_artists = Arc::new(home_top_artists);
        }
        if !home_recently_played.is_empty() {
            s.home_recently_played = Arc::new(home_recently_played);
        }
        if !home_top_tracks.is_empty() {
            s.home_top_tracks = Arc::new(home_top_tracks);
        }
        if !home_new_releases_web.is_empty() && s.home_new_releases.is_empty() {
            s.home_new_releases = Arc::new(home_new_releases_web);
        }
        s.playlists = Arc::new(playlists);
        s.saved_tracks_total = saved_total;
        s.liked_uris = Arc::new(liked_set);
        if (s.active_tracks.is_empty() || s.active_context_kind == Some(LiveItemKind::LikedSongs))
            && !merged_saved.is_empty()
        {
            s.active_context_kind = Some(LiveItemKind::LikedSongs);
            s.active_context_id = Some("liked".to_string());
            s.active_context_uri = Some(liked_uri);
            s.active_context_saved = true;
            s.active_list_title = "Любимые треки".to_string();
            s.active_list_subtitle = format!("Ваша медиатека • {} треков", saved_total);
            s.active_tracks = Arc::clone(&merged_saved);
        }
        s.saved_tracks = merged_saved;
    });

    next_offset
}

fn next_spotify_api_path(next_url: &str) -> Option<String> {
    if let Some(rest) = next_url.strip_prefix("https://api.spotify.com/v1")
        && rest.starts_with('/')
    {
        return Some(rest.to_string());
    }
    if next_url.starts_with('/') {
        return Some(next_url.to_string());
    }
    None
}

async fn fetch_playlist_tracks(
    transport: &mut QuotaTransport,
    token: &str,
    playlist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    let mut use_legacy_tracks = false;
    while offset < MAX_PLAYLIST_TRACKS_PAGINATED {
        let endpoint = if use_legacy_tracks {
            format!("/playlists/{playlist_id}/tracks?limit=50&offset={offset}")
        } else {
            format!("/playlists/{playlist_id}/items?limit=50&offset={offset}")
        };
        let val = match transport.get_json(token, &endpoint).await {
            Ok(v) => v,
            Err(_) if !use_legacy_tracks && offset == 0 => {
                use_legacy_tracks = true;
                transport
                    .get_json(
                        token,
                        &format!("/playlists/{playlist_id}/tracks?limit=50&offset={offset}"),
                    )
                    .await?
            }
            Err(e) => return Err(e),
        };
        let raw_len = val
            .get("items")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        out.extend(parse_saved_tracks(&val));
        if raw_len == 0 || val.get("next").and_then(Value::as_str).is_none() {
            break;
        }
        offset += raw_len;
    }
    Ok(out)
}

async fn fetch_album_tracks(
    transport: &mut QuotaTransport,
    token: &str,
    album_id: &str,
    album_name: &str,
    album_image_url: Option<&str>,
) -> Result<Vec<LiveTrackItem>, String> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset < MAX_PLAYLIST_TRACKS_PAGINATED {
        let val = transport
            .get_json(
                token,
                &format!("/albums/{album_id}/tracks?limit=50&offset={offset}"),
            )
            .await?;
        let mut count = 0usize;
        if let Some(items) = val.get("items").and_then(Value::as_array) {
            for item in items {
                if let Some(mut track) = parse_track_object(item) {
                    if track.album.is_empty() {
                        track.album = album_name.to_string();
                    }
                    if track.image_url.is_none() {
                        track.image_url = album_image_url.map(ToOwned::to_owned);
                    }
                    out.push(track);
                    count += 1;
                }
            }
        }
        if count < 50 || val.get("next").and_then(Value::as_str).is_none() {
            break;
        }
        offset += count;
    }
    Ok(out)
}

async fn fetch_artist_top_tracks_via_session(
    session: &Session,
    artist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    let id = SpotifyId::from_base62(artist_id).map_err(|e| format!("bad id: {e}"))?;
    let uri = SpotifyUri::Artist { id };
    let artist = SessionArtist::get(session, &uri)
        .await
        .map_err(|e| format!("session artist: {e}"))?;
    let country = session.country();
    let top = artist
        .top_tracks
        .iter()
        .find(|t| t.country == country)
        .or_else(|| artist.top_tracks.iter().find(|t| t.country == "ZZ"))
        .ok_or_else(|| "no top tracks".to_string())?;
    let mut join_set = tokio::task::JoinSet::new();
    for (idx, track_uri) in top.tracks.iter().take(15).cloned().enumerate() {
        let sess = session.clone();
        join_set.spawn(async move {
            let tr = SessionTrack::get(&sess, &track_uri).await.ok()?;
            let artists = tr
                .artists
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let img = tr
                .album
                .covers
                .first()
                .map(|c| format!("https://i.scdn.co/image/{}", c.id));
            Some((
                idx,
                LiveTrackItem {
                    uri: track_uri.to_uri(),
                    title: tr.name,
                    artist: artists,
                    album: tr.album.name,
                    duration_ms: tr.duration.max(0) as u32,
                    image_url: img,
                },
            ))
        });
    }
    let mut indexed: Vec<(usize, LiveTrackItem)> = Vec::new();
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some(item)) = res {
            indexed.push(item);
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, item)| item).collect())
}

async fn fetch_artist_top_tracks_with_fallback(
    transport: &mut QuotaTransport,
    token: &str,
    artist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    // 1. Try /artists/{id}/top-tracks?market=from_token
    if let Ok(val) = transport
        .get_json(
            token,
            &format!("/artists/{artist_id}/top-tracks?market=from_token"),
        )
        .await
    {
        let mut out = Vec::new();
        if let Some(tracks) = val.get("tracks").and_then(Value::as_array) {
            for item in tracks {
                if let Some(track) = parse_track_object(item) {
                    out.push(track);
                }
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }

    // 2. Fallback: fetch artist's albums and load tracks from top releases
    let albums_val = transport
        .get_json(
            token,
            &format!("/artists/{artist_id}/albums?include_groups=album,single&limit=5"),
        )
        .await?;
    let mut tracks = Vec::new();
    if let Some(items) = albums_val.get("items").and_then(Value::as_array) {
        for alb in items.iter().take(2) {
            let Some(alb_id) = alb.get("id").and_then(Value::as_str) else {
                continue;
            };
            let alb_name = alb.get("name").and_then(Value::as_str).unwrap_or("");
            let alb_img = first_image_url(alb);
            if let Ok(alb_tracks) =
                fetch_album_tracks(transport, token, alb_id, alb_name, alb_img.as_deref()).await
            {
                tracks.extend(alb_tracks);
                if tracks.len() >= 15 {
                    break;
                }
            }
        }
    }
    if tracks.is_empty() {
        Err("Треки исполнителя недоступны".to_string())
    } else {
        Ok(tracks)
    }
}

async fn fetch_lyrics_cascade(
    http: &reqwest::Client,
    cache_dir: &Path,
    session: Option<&Session>,
    uri: &str,
    query: &LyricsQuery,
) -> Result<Option<(String, Lyrics)>, String> {
    // 1. Spotify color-lyrics via playback session (if available)
    if let Some(sess) = session
        && let Some(track_id) = uri.strip_prefix("spotify:track:")
        && let Ok(login) = sess.login5().auth_token().await
        && let Ok(client_token) = sess.spclient().client_token().await
    {
        let url = format!(
            "https://spclient.wg.spotify.com/color-lyrics/v2/track/{track_id}?format=json&vocalRemoval=false&market=from_token"
        );
        if let Ok(resp) = http
            .get(&url)
            .bearer_auth(&login.access_token)
            .header("client-token", &client_token)
            .header("app-platform", "WebPlayer")
            .timeout(Duration::from_secs(6))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(json) = resp.json::<Value>().await
            && let Some(lyr) = lyrics::from_spotify(&json)
        {
            return Ok(Some(("Spotify".to_string(), lyr)));
        }
    }

    // 2. LRCLIB (upstream Spotifast primary external lyrics provider, disk cached)
    if let Ok(Some(lyr)) = lyrics::fetch(http, cache_dir, query).await {
        return Ok(Some(("LRCLIB".to_string(), lyr)));
    }

    // 3. Genius (public search + HTML lyrics container scrape)
    if let Some(lyr) = fetch_genius_lyrics(http, &query.artist, &query.title).await {
        return Ok(Some(("Genius".to_string(), lyr)));
    }

    // 4. Musixmatch (best-effort desktop API / fallback gracefully if captcha/rate-limited)
    if let Some(lyr) = fetch_musixmatch_lyrics(http, &query.artist, &query.title).await {
        return Ok(Some(("Musixmatch".to_string(), lyr)));
    }

    // 5. Lyrics.ovh plain-text fallback
    if let Some(lyr) = fetch_lyrics_ovh(http, &query.artist, &query.title).await {
        return Ok(Some(("Lyrics.ovh".to_string(), lyr)));
    }

    Ok(None)
}

async fn fetch_genius_lyrics(http: &reqwest::Client, artist: &str, title: &str) -> Option<Lyrics> {
    let q = format!("{artist} {title}");
    let resp = http
        .get("https://genius.com/api/search/multi")
        .query(&[("q", q.as_str())])
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux armv7l) AppleWebKit/537.36",
        )
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json = resp.json::<Value>().await.ok()?;
    let sections = json.pointer("/response/sections")?.as_array()?;
    let mut song_url: Option<String> = None;
    for sec in sections {
        if sec.get("type").and_then(Value::as_str) == Some("song")
            && let Some(hits) = sec.get("hits").and_then(Value::as_array)
            && let Some(first) = hits.first()
            && let Some(url) = first.pointer("/result/url").and_then(Value::as_str)
        {
            song_url = Some(url.to_string());
            break;
        }
    }
    let page_url = song_url?;
    let html_resp = http
        .get(&page_url)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux armv7l) AppleWebKit/537.36",
        )
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !html_resp.status().is_success() {
        return None;
    }
    let html = html_resp.text().await.ok()?;
    let lines = extract_genius_lines(&html);
    if lines.is_empty() {
        None
    } else {
        Some(Lyrics {
            lines,
            synced: false,
            instrumental: false,
        })
    }
}

fn extract_genius_lines(html: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("data-lyrics-container=\"true\"") {
        let after_attr = &rest[pos..];
        let Some(gt) = after_attr.find('>') else {
            break;
        };
        let content_start = &after_attr[gt + 1..];
        let (cleaned_text, consumed) = extract_balanced_genius_container(content_start);
        for line in cleaned_text.lines() {
            let decoded = decode_basic_entities(line);
            let trimmed = decoded.trim();
            if trimmed.is_empty() || is_genius_noise_line(trimmed) {
                continue;
            }
            out.push(LyricLine {
                at_ms: None,
                text: trimmed.to_string(),
            });
        }
        rest = &content_start[consumed.min(content_start.len())..];
    }
    out
}

/// Walks a `<div data-lyrics-container="true">...</div>` block with balanced `<div>` depth,
/// stripping Genius header/contributor/ad subtrees (`data-exclude-from-selection="true"`,
/// `LyricsHeader`, `RightSidebar`, `<script>`, `<style>`, `<svg>`, `<button>`, `<noscript>`).
fn extract_balanced_genius_container(s: &str) -> (String, usize) {
    let mut out = String::with_capacity(2048);
    let mut i = 0usize;
    let bytes = s.as_bytes();
    let mut div_depth: i32 = 1;
    let mut excluded_div_depth: i32 = 0;
    let mut skip_tag: Option<&'static str> = None;

    while i < bytes.len() && div_depth > 0 {
        if bytes[i] == b'<' {
            let Some(rel_end) = s[i..].find('>') else {
                break;
            };
            let tag_raw = &s[i + 1..i + rel_end];
            let tag_trim = tag_raw.trim();
            let tag_lower = tag_trim.to_ascii_lowercase();
            let next_i = i + rel_end + 1;

            if let Some(closing) = skip_tag {
                if tag_lower.starts_with('/') && tag_lower[1..].trim_start().starts_with(closing) {
                    skip_tag = None;
                }
                i = next_i;
                continue;
            }

            if tag_lower.starts_with("script") {
                skip_tag = Some("script");
            } else if tag_lower.starts_with("style") {
                skip_tag = Some("style");
            } else if tag_lower.starts_with("svg") {
                skip_tag = Some("svg");
            } else if tag_lower.starts_with("button") {
                skip_tag = Some("button");
            } else if tag_lower.starts_with("noscript") {
                skip_tag = Some("noscript");
            } else if tag_lower.starts_with("div")
                && (tag_lower.len() == 3 || tag_lower.as_bytes()[3].is_ascii_whitespace())
            {
                let self_closing = tag_lower.ends_with('/');
                if !self_closing {
                    div_depth += 1;
                    if excluded_div_depth > 0
                        || tag_lower.contains("data-exclude-from-selection=\"true\"")
                        || tag_lower.contains("lyricsheader")
                        || tag_lower.contains("rightsidebar")
                        || tag_lower.contains("inreadad")
                        || tag_lower.contains("adcontainer")
                    {
                        excluded_div_depth += 1;
                    }
                }
            } else if tag_lower.starts_with("/div") {
                if excluded_div_depth > 0 {
                    excluded_div_depth -= 1;
                } else if !out.ends_with('\n') {
                    out.push('\n');
                }
                div_depth -= 1;
            } else if excluded_div_depth == 0
                && (tag_lower == "br"
                    || tag_lower == "br/"
                    || tag_lower.starts_with("br ")
                    || tag_lower.starts_with("/p"))
            {
                out.push('\n');
            }
            i = next_i;
        } else {
            let next_lt = s[i..].find('<').map(|p| i + p).unwrap_or(bytes.len());
            if skip_tag.is_none() && excluded_div_depth == 0 {
                out.push_str(&s[i..next_lt]);
            }
            i = next_lt;
        }
    }
    (out, i)
}

fn is_genius_noise_line(line: &str) -> bool {
    let trimmed = line.trim();
    // Strip Genius section headers such as [Припев], [Куплет 1], [Chorus], [Verse 2], [Bridge], etc.
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "embed"
        || lower == "read more"
        || lower == "share url"
        || lower == "copy"
        || lower == "contributors"
        || lower == "translations"
        || lower == "lyrics"
        || lower.starts_with("you might also like")
        || lower.starts_with("get tickets as low as")
        || lower.starts_with("see upcoming ")
        || lower.ends_with(" lyrics")
        || lower.contains("contributors")
            && lower.chars().next().is_some_and(|c| c.is_ascii_digit())
        || lower.contains("translations") && lower.len() < 40
    {
        return true;
    }
    // Trailing "123Embed" glued by Genius at the end of a song.
    if lower.ends_with("embed") && lower.len() <= 12 {
        return true;
    }
    false
}

fn decode_basic_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&#8217;", "’")
        .replace("&#8216;", "‘")
        .replace("&#8220;", "“")
        .replace("&#8221;", "”")
        .replace("&#8212;", "—")
        .replace("&#8211;", "–")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

fn normalize_match_tokens(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn musixmatch_track_matches(
    req_artist: &str,
    req_title: &str,
    got_artist: &str,
    got_title: &str,
) -> bool {
    let req_t = normalize_match_tokens(req_title);
    let got_t = normalize_match_tokens(got_title);
    if req_t.is_empty() || got_t.is_empty() {
        return false;
    }
    let title_hits = req_t.iter().filter(|w| got_t.contains(w)).count();
    if title_hits == 0 || title_hits * 2 < req_t.len().min(got_t.len()) {
        return false;
    }
    let primary_artist = req_artist.split(',').next().unwrap_or(req_artist).trim();
    let req_a = normalize_match_tokens(primary_artist);
    let got_a = normalize_match_tokens(got_artist);
    if req_a.is_empty() || got_a.is_empty() {
        return true;
    }
    req_a.iter().any(|w| got_a.contains(w))
}

fn parse_musixmatch_response(json: &Value, artist: &str, title: &str) -> Option<Lyrics> {
    let top_status = json
        .pointer("/message/header/status_code")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if top_status != 200 {
        return None;
    }
    // Verify the matched track actually corresponds to the requested song;
    // Musixmatch returns an unrelated placeholder track when a token is invalid/throttled.
    let track = json.pointer("/message/body/macro_calls/matcher.track.get/message/body/track")?;
    let got_title = track
        .get("track_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let got_artist = track
        .get("artist_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !musixmatch_track_matches(artist, title, got_artist, got_title) {
        return None;
    }

    let lyr_status = json
        .pointer("/message/body/macro_calls/track.lyrics.get/message/header/status_code")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if lyr_status != 200 {
        return None;
    }
    let body = json
        .pointer("/message/body/macro_calls/track.lyrics.get/message/body/lyrics/lyrics_body")
        .and_then(Value::as_str)?;
    let lines: Vec<LyricLine> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains("*******") && !l.starts_with("..."))
        .map(|l| LyricLine {
            at_ms: None,
            text: l.to_string(),
        })
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(Lyrics {
            lines,
            synced: false,
            instrumental: false,
        })
    }
}

async fn fetch_musixmatch_lyrics(
    http: &reqwest::Client,
    artist: &str,
    title: &str,
) -> Option<Lyrics> {
    let primary_artist = artist.split(',').next().unwrap_or(artist).trim();
    let tok_resp = http
        .get("https://apic-desktop.musixmatch.com/ws/1.1/token.get")
        .query(&[("app_id", "web-desktop-app-v1.0"), ("format", "json")])
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
        )
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    if !tok_resp.status().is_success() {
        return None;
    }
    let tok_json = tok_resp.json::<Value>().await.ok()?;
    let user_token = tok_json
        .pointer("/message/body/user_token")
        .and_then(Value::as_str)?;
    if user_token.is_empty() || user_token.chars().all(|c| c == '0') {
        return None;
    }

    let resp = http
        .get("https://apic-desktop.musixmatch.com/ws/1.1/macro.subtitles.get")
        .query(&[
            ("format", "json"),
            ("namespace", "lyrics_richsynched"),
            ("subtitle_format", "mxm"),
            ("app_id", "web-desktop-app-v1.0"),
            ("usertoken", user_token),
            ("q_track", title),
            ("q_artist", primary_artist),
        ])
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
        )
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json = resp.json::<Value>().await.ok()?;
    parse_musixmatch_response(&json, primary_artist, title)
}

async fn fetch_lyrics_ovh(http: &reqwest::Client, artist: &str, title: &str) -> Option<Lyrics> {
    let primary_artist = artist.split(',').next().unwrap_or(artist).trim();
    let resp = http
        .get(format!(
            "https://api.lyrics.ovh/v1/{}/{}",
            urlencoding::encode(primary_artist),
            urlencoding::encode(title)
        ))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json = resp.json::<Value>().await.ok()?;
    let raw = json.get("lyrics").and_then(Value::as_str)?;
    let lines: Vec<LyricLine> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| LyricLine {
            at_ms: None,
            text: l.to_string(),
        })
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(Lyrics {
            lines,
            synced: false,
            instrumental: false,
        })
    }
}

fn first_image_url(val: &Value) -> Option<String> {
    val.get("images")
        .and_then(Value::as_array)
        .and_then(|arr| {
            // Prefer the largest available image (typically 640x640) for sharp full-screen artwork.
            arr.iter()
                .max_by_key(|img| img.get("width").and_then(Value::as_u64).unwrap_or(0))
                .or_else(|| arr.first())
                .or_else(|| arr.last())
        })
        .and_then(|img| img.get("url"))
        .and_then(Value::as_str)
        .and_then(normalize_spotify_image_url)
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
    let mut title = track.get("name").and_then(Value::as_str)?.to_string();
    let mut artist = join_artists(track);
    let mut album = track
        .get("album")
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if local_files::is_local_uri(&uri) {
        let mut local = CachedLocalTrack {
            uri: uri.clone(),
            title,
            artist,
            album,
            duration_ms: track
                .get("duration_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            is_local: true,
        };
        local.normalize_labels();
        title = local.title;
        artist = local.artist;
        album = local.album;
    }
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
            if let Some(track_obj) = item.get("track").or_else(|| item.get("item"))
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
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Плейлист");
            let owner = item
                .get("owner")
                .and_then(|o| o.get("display_name").or_else(|| o.get("id")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Плейлист");
            let total = item
                .get("tracks")
                .or_else(|| item.get("items"))
                .and_then(|t| t.get("total"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let uri = item
                .get("uri")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or_else(|| format!("spotify:playlist:{id}"), ToOwned::to_owned);
            let subtitle = if total > 0 {
                format!("{owner} • {total} треков")
            } else {
                owner.to_string()
            };
            out.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle,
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

fn playlist_image_from_attrs(
    attrs: &librespot_metadata::playlist::attribute::PlaylistAttributes,
) -> Option<String> {
    let direct_picture_size = attrs
        .picture_sizes
        .iter()
        .filter_map(|p| normalize_spotify_image_url(&p.url))
        .find(|url| !url.contains("mosaic.scdn.co"));
    let raw_picture = (!attrs.picture.is_empty()).then(|| {
        let mut hex = String::with_capacity(attrs.picture.len() * 2);
        for b in &attrs.picture {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        format!("https://i.scdn.co/image/{hex}")
    });
    let mosaic_picture = attrs
        .picture_sizes
        .iter()
        .filter_map(|p| normalize_spotify_image_url(&p.url))
        .next();
    direct_picture_size.or(raw_picture).or(mosaic_picture)
}

fn format_playlist_owner(owner: &str) -> &str {
    let trimmed = owner.trim();
    if trimmed.is_empty() {
        "Плейлист"
    } else if trimmed == "spotify" {
        "Spotify"
    } else {
        trimmed
    }
}

async fn sync_playlists_from_session(
    session: &Session,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
    account_id: Option<&str>,
) {
    use librespot_metadata::Playlist as SessionPlaylist;
    use librespot_metadata::playlist::attribute::PlaylistAttributes;
    use librespot_protocol::playlist4_external::SelectedListContent;
    use protobuf::Message as _;

    let mut slots: Vec<Option<LiveCardItem>> = Vec::new();
    let mut unresolved: Vec<(usize, String)> = Vec::new();
    let mut seen_rootlist_ids: HashSet<String> = HashSet::new();
    let mut from = 0usize;
    let mut pages = 0usize;
    let mut raw_items = 0usize;
    let mut skipped_gone = 0usize;

    loop {
        let bytes = match session.spclient().get_rootlist(from, Some(500)).await {
            Ok(b) => b,
            Err(e) => {
                log_server::push_log(
                    "WARN",
                    &format!("[LIVE] Session rootlist playlist sync failed: {e}"),
                );
                break;
            }
        };
        let Ok(resp) = SelectedListContent::parse_from_bytes(&bytes) else {
            break;
        };
        let total_len = resp
            .has_length()
            .then(|| usize::try_from(resp.length()).unwrap_or(0));
        let Some(contents) = resp.contents.into_option() else {
            break;
        };
        pages += 1;
        let page_len = contents.items.len();
        raw_items += page_len;
        let more = (contents.truncated() || total_len.is_some_and(|t| from + page_len < t))
            && page_len > 0;
        for (idx, item) in contents.items.iter().enumerate() {
            let Some(id) = item
                .uri()
                .trim()
                .strip_prefix("spotify:playlist:")
                .or_else(|| {
                    item.uri()
                        .trim()
                        .strip_prefix("spotify:user:")
                        .and_then(|rest| rest.split_once(":playlist:"))
                        .map(|(_, pid)| pid)
                })
            else {
                continue;
            };
            let id = id.split('?').next().unwrap_or(id).trim();
            if id.is_empty() || !seen_rootlist_ids.insert(id.to_string()) {
                continue;
            }
            let meta_opt = contents.meta_items.get(idx);
            if let Some(meta) = meta_opt
                && matches!(meta.status_code(), 404 | 410)
            {
                skipped_gone += 1;
                continue;
            }
            let inline_card = meta_opt.and_then(|meta| {
                if !matches!(meta.status_code(), 0 | 200) {
                    return None;
                }
                let attrs = PlaylistAttributes::try_from(&*meta.attributes).ok()?;
                let name = attrs.name.trim();
                if name.is_empty() {
                    return None;
                }
                let owner_label = format_playlist_owner(meta.owner_username());
                let track_count = if meta.has_length() {
                    meta.length().max(0) as u64
                } else {
                    0
                };
                let subtitle = if track_count > 0 {
                    format!("{owner_label} • {track_count} треков")
                } else {
                    owner_label.to_string()
                };
                Some(LiveCardItem {
                    id: id.to_string(),
                    uri: format!("spotify:playlist:{id}"),
                    title: name.to_string(),
                    subtitle,
                    image_url: playlist_image_from_attrs(&attrs),
                    kind: LiveItemKind::Playlist,
                })
            });
            let slot_idx = slots.len();
            if let Some(card) = inline_card {
                slots.push(Some(card));
            } else {
                slots.push(None);
                unresolved.push((slot_idx, id.to_string()));
            }
        }
        if !more {
            break;
        }
        from += page_len;
    }

    // Resolve rootlist playlists whose inline meta_items were missing, empty, or non-200
    // (common for Blend, collaborative, shared/private, and personalized playlists) via
    // zero-quota header-only SessionPlaylist::get_range(0, 0).
    let mut resolved_via_header = 0usize;
    if !unresolved.is_empty() {
        const MAX_CONCURRENT_HEADERS: usize = 8;
        let semaphore = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_HEADERS));
        let mut join_set = tokio::task::JoinSet::new();
        for (slot_idx, pid) in unresolved {
            let sess = session.clone();
            let sem = Arc::clone(&semaphore);
            join_set.spawn(async move {
                let _permit = sem.acquire_owned().await.ok()?;
                let sp_id = SpotifyId::from_base62(&pid).ok()?;
                let uri = SpotifyUri::Playlist {
                    id: sp_id,
                    user: None,
                };
                let pl = SessionPlaylist::get_range(&sess, &uri, 0, 0).await.ok()?;
                let name = pl.attributes.name.trim();
                let title = if name.is_empty() {
                    "Плейлист".to_string()
                } else {
                    name.to_string()
                };
                let owner_raw = match &pl.id {
                    SpotifyUri::Playlist {
                        user: Some(user), ..
                    } => user.as_str(),
                    _ => "",
                };
                let owner_label = format_playlist_owner(owner_raw);
                let track_count = u64::try_from(pl.length).unwrap_or(0);
                let subtitle = if track_count > 0 {
                    format!("{owner_label} • {track_count} треков")
                } else {
                    owner_label.to_string()
                };
                Some((
                    slot_idx,
                    LiveCardItem {
                        id: pid.clone(),
                        uri: format!("spotify:playlist:{pid}"),
                        title,
                        subtitle,
                        image_url: playlist_image_from_attrs(&pl.attributes),
                        kind: LiveItemKind::Playlist,
                    },
                ))
            });
        }
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(res) = join_set.join_next().await {
                if let Ok(Some((slot_idx, card))) = res
                    && let Some(slot) = slots.get_mut(slot_idx)
                {
                    *slot = Some(card);
                    resolved_via_header += 1;
                }
            }
        })
        .await;
    }

    let mut mapped: Vec<LiveCardItem> = slots.into_iter().flatten().collect();
    if mapped.is_empty() {
        log_server::push_log(
            "INFO",
            &format!(
                "[LIVE] Session rootlist returned 0 playlists (pages={pages}, raw_items={raw_items}, skipped_gone={skipped_gone})"
            ),
        );
        return;
    }

    let count = mapped.len();
    let liked_uri =
        liked_collection_uri(account_id).unwrap_or_else(|| "spotify:collection:tracks".to_string());
    // Grab Arc handles briefly under lock and deduplicate in O(P) outside the mutex.
    let (existing_playlists, existing_top_artists, saved_total) = {
        let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        (
            Arc::clone(&g.playlists),
            Arc::clone(&g.home_top_artists),
            g.saved_tracks_total.max(g.saved_tracks.len()),
        )
    };

    let mut existing_images: HashMap<&str, &str> = HashMap::with_capacity(existing_playlists.len());
    for e in existing_playlists.iter() {
        if let Some(ref img) = e.image_url
            && (!img.contains("mosaic.scdn.co")
                || !img
                    .split("mosaic.scdn.co/")
                    .nth(1)
                    .unwrap_or("")
                    .contains(':'))
        {
            existing_images.insert(e.id.as_str(), img.as_str());
        }
    }

    let mut combined = Vec::with_capacity(mapped.len() + existing_playlists.len() + 1);
    let mut seen_ids: HashMap<String, usize> =
        HashMap::with_capacity(mapped.len() + existing_playlists.len() + 1);
    combined.push(LiveCardItem {
        id: "liked".to_string(),
        uri: liked_uri.clone(),
        title: "Любимые треки".to_string(),
        subtitle: format!("{saved_total} треков"),
        image_url: None,
        kind: LiveItemKind::LikedSongs,
    });
    seen_ids.insert("liked".to_string(), 0);

    for mut pl in mapped.drain(..) {
        if pl.image_url.is_none() {
            pl.image_url = existing_images
                .get(pl.id.as_str())
                .map(|url| (*url).to_string());
        }
        if !seen_ids.contains_key(&pl.id) {
            let idx = combined.len();
            seen_ids.insert(pl.id.clone(), idx);
            combined.push(pl);
        }
    }
    for existing in existing_playlists.iter() {
        if existing.kind != LiveItemKind::LikedSongs && !seen_ids.contains_key(&existing.id) {
            let idx = combined.len();
            seen_ids.insert(existing.id.clone(), idx);
            combined.push(existing.clone());
        }
    }

    let mut home_cards: Vec<LiveCardItem> = combined
        .iter()
        .filter(|p| p.kind != LiveItemKind::LikedSongs)
        .take(8)
        .cloned()
        .collect();
    let mut home_uris: HashSet<String> = home_cards.iter().map(|c| c.uri.clone()).collect();
    for artist in existing_top_artists.iter() {
        if home_cards.len() >= 8 {
            break;
        }
        if home_uris.insert(artist.uri.clone()) {
            home_cards.push(artist.clone());
        }
    }

    let combined_arc = Arc::new(combined);
    let home_cards_arc = (!home_cards.is_empty()).then(|| Arc::new(home_cards));
    update_snapshot(snapshot, on_change, |s| {
        s.playlists = combined_arc;
        if let Some(hc) = home_cards_arc {
            s.home_cards = hc;
        }
    });
    log_server::push_log(
        "INFO",
        &format!(
            "[LIVE] Synced {count} playlists via librespot session rootlist (pages={pages}, raw_items={raw_items}, resolved_header={resolved_via_header}, skipped_gone={skipped_gone}, 0 Web API quota)"
        ),
    );
}

async fn sync_home_shelves_from_session(
    http: &reqwest::Client,
    session: &Session,
    web_token: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
) {
    const ENDPOINT: &str = "https://api-partner.spotify.com/pathfinder/v2/query";
    const MADE_FOR_YOU: &str = "spotify:section:0JQ5DAUnp4wcj0bCb3wh3S";
    const TOP_MIXES: &str = "spotify:section:0JQ5DAnM3wGh0gz1MXnu89";
    const HOME_HASH: &str = "eb3fba2d388cf4fc4d696b1757a58584e9538a3b515ea742e9cc9465807340be";
    const WHATS_NEW_HASH: &str = "d889c8c936ab192af8ced595427f5ba2acdf63478fdc0a181c8d477f8322630e";
    const UNSUPPORTED_DJ_URI: &str = "spotify:playlist:37i9dQZF1EYkqdzj48dyYq";

    let Ok(auth_tok) = session.login5().auth_token().await else {
        return;
    };
    let Ok(client_token) = session.spclient().client_token().await else {
        return;
    };
    let country = session.country();
    let tz = jiff::tz::TimeZone::system();
    let timezone = tz.iana_name().unwrap_or("UTC");

    let fetch_home_section = |section_uri: &'static str, fallback_sub: &'static str| {
        let http = http.clone();
        let token = auth_tok.access_token.clone();
        let ctok = client_token.clone();
        let country = country.clone();
        let tz_str = timezone.to_string();
        let sp_t = web_token.to_string();
        async move {
            let body = serde_json::json!({
                "operationName": "homeSection",
                "variables": {
                    "uri": section_uri,
                    "country": country,
                    "timeZone": tz_str,
                    "sp_t": sp_t,
                    "sectionItemsLimit": 20,
                    "sectionItemsOffset": 0
                },
                "extensions": {"persistedQuery": {"version": 1, "sha256Hash": HOME_HASH}}
            });
            let Ok(resp) = http
                .post(ENDPOINT)
                .bearer_auth(&token)
                .header("client-token", &ctok)
                .json(&body)
                .send()
                .await
            else {
                return Vec::new();
            };
            if !resp.status().is_success() {
                return Vec::new();
            }
            let Ok(val) = resp.json::<Value>().await else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            let Some(sections) = val
                .pointer("/data/homeSections/sections")
                .and_then(Value::as_array)
            else {
                return out;
            };
            for sec in sections {
                let Some(items) = sec.pointer("/sectionItems/items").and_then(Value::as_array)
                else {
                    continue;
                };
                for item in items {
                    let Some(data) = item.pointer("/content/data") else {
                        continue;
                    };
                    if data.get("__typename").and_then(Value::as_str) != Some("Playlist") {
                        continue;
                    }
                    let Some(uri) = data.get("uri").and_then(Value::as_str) else {
                        continue;
                    };
                    if uri == UNSUPPORTED_DJ_URI {
                        continue;
                    }
                    let Some(id) = uri.strip_prefix("spotify:playlist:") else {
                        continue;
                    };
                    if !seen.insert(id.to_string()) {
                        continue;
                    }
                    let Some(name) = data.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let desc = data
                        .get("description")
                        .and_then(Value::as_str)
                        .map(strip_html_description)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| fallback_sub.to_string());
                    let img = data
                        .pointer("/images/items/0/sources/0/url")
                        .and_then(Value::as_str)
                        .and_then(normalize_spotify_image_url);
                    out.push(LiveCardItem {
                        id: id.to_string(),
                        uri: uri.to_string(),
                        title: name.to_string(),
                        subtitle: desc,
                        image_url: img,
                        kind: LiveItemKind::Playlist,
                    });
                }
            }
            out
        }
    };

    let fetch_new_releases = {
        let http = http.clone();
        let token = auth_tok.access_token.clone();
        let ctok = client_token.clone();
        async move {
            let body = serde_json::json!({
                "operationName": "queryWhatsNewFeed",
                "variables": {
                    "offset": 0,
                    "limit": 20,
                    "onlyUnPlayedItems": false,
                    "includedContentTypes": ["ALBUM"],
                    "includeEpisodeContentRatingsV2": false
                },
                "extensions": {"persistedQuery": {"version": 1, "sha256Hash": WHATS_NEW_HASH}}
            });
            let Ok(resp) = http
                .post(ENDPOINT)
                .bearer_auth(&token)
                .header("client-token", &ctok)
                .json(&body)
                .send()
                .await
            else {
                return Vec::new();
            };
            if !resp.status().is_success() {
                return Vec::new();
            }
            let Ok(val) = resp.json::<Value>().await else {
                return Vec::new();
            };
            let Some(items) = val
                .pointer("/data/whatsNewFeedItems/items")
                .and_then(Value::as_array)
            else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            for item in items {
                if item.pointer("/content/__typename").and_then(Value::as_str)
                    != Some("AlbumResponseWrapper")
                {
                    continue;
                }
                let Some(data) = item.pointer("/content/data") else {
                    continue;
                };
                let Some(uri) = data.get("uri").and_then(Value::as_str) else {
                    continue;
                };
                let Some(id) = uri.strip_prefix("spotify:album:") else {
                    continue;
                };
                if !seen.insert(id.to_string()) {
                    continue;
                }
                let Some(name) = data.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let artist = data
                    .pointer("/artists/items")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|a| a.pointer("/profile/name").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let img = data
                    .pointer("/coverArt/sources/0/url")
                    .and_then(Value::as_str)
                    .and_then(normalize_spotify_image_url);
                out.push(LiveCardItem {
                    id: id.to_string(),
                    uri: uri.to_string(),
                    title: name.to_string(),
                    subtitle: if artist.is_empty() {
                        "Новый релиз".to_string()
                    } else {
                        artist
                    },
                    image_url: img,
                    kind: LiveItemKind::Album,
                });
                if out.len() >= 16 {
                    break;
                }
            }
            out
        }
    };

    let (made_for_you_cards, top_mixes_cards, new_release_cards) = tokio::join!(
        fetch_home_section(MADE_FOR_YOU, "Spotify"),
        fetch_home_section(TOP_MIXES, "Микс дня"),
        fetch_new_releases,
    );

    if !made_for_you_cards.is_empty()
        || !top_mixes_cards.is_empty()
        || !new_release_cards.is_empty()
    {
        log_server::push_log(
            "INFO",
            &format!(
                "[LIVE] Synced Spotifast Home shelves via session: made_for_you={} top_mixes={} new_releases={}",
                made_for_you_cards.len(),
                top_mixes_cards.len(),
                new_release_cards.len()
            ),
        );
        update_snapshot(snapshot, on_change, |s| {
            if !made_for_you_cards.is_empty() {
                s.home_made_for_you = Arc::new(made_for_you_cards);
            }
            if !top_mixes_cards.is_empty() {
                s.home_top_mixes = Arc::new(top_mixes_cards);
            }
            if !new_release_cards.is_empty() {
                s.home_new_releases = Arc::new(new_release_cards);
            }
        });
    }
}

fn parse_recently_played_cards(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let Some(items) = val.get("items").and_then(Value::as_array) else {
        return out;
    };
    for entry in items {
        let Some(track) = entry.get("track") else {
            continue;
        };
        let Some(album) = track.get("album") else {
            continue;
        };
        let Some(id) = album.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = album.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let uri = album
            .get("uri")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("spotify:album:{id}"));
        let artist = track
            .get("artists")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        out.push(LiveCardItem {
            id: id.to_string(),
            uri,
            title: name.to_string(),
            subtitle: artist,
            image_url: first_image_url(album),
            kind: LiveItemKind::Album,
        });
        if out.len() >= 12 {
            break;
        }
    }
    out
}

fn parse_tracks_array(val: &Value) -> Vec<LiveTrackItem> {
    let Some(items) = val.get("items").and_then(Value::as_array) else {
        return Vec::new();
    };
    items.iter().filter_map(parse_track_object).collect()
}

fn parse_new_releases_web(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    let Some(items) = val
        .get("albums")
        .and_then(|a| a.get("items"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for album in items {
        let Some(id) = album.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = album.get("name").and_then(Value::as_str) else {
            continue;
        };
        let uri = album
            .get("uri")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("spotify:album:{id}"));
        let artist = album
            .get("artists")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let year = album
            .get("release_date")
            .and_then(Value::as_str)
            .map(|d| d.chars().take(4).collect::<String>())
            .unwrap_or_default();
        let subtitle = if !artist.is_empty() && !year.is_empty() {
            format!("{artist} · {year}")
        } else if !artist.is_empty() {
            artist
        } else {
            year
        };
        out.push(LiveCardItem {
            id: id.to_string(),
            uri,
            title: name.to_string(),
            subtitle,
            image_url: first_image_url(album),
            kind: LiveItemKind::Album,
        });
    }
    out
}

/// Strips HTML tags (such as `<a href=spotify:playlist:...>Text</a>`) and decodes
/// common HTML entities in Spotify playlist descriptions, matching desktop `util::strip_html`.
pub(crate) fn strip_html_description(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut inside_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => inside_tag = true,
            '>' => inside_tag = false,
            _ if !inside_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = out
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Converts `spotify:track:<id>` into `spotify:station:track:<id>` (desktop `util::station_for`).
pub(crate) fn station_uri_for_track(track_uri: &str) -> Option<String> {
    let id = track_uri.strip_prefix("spotify:track:")?;
    if id.is_empty() {
        return None;
    }
    Some(format!("spotify:station:track:{id}"))
}

/// Exact copy of desktop `session_reads::seed_first`: places the seed track URI
/// first exactly once, followed by the rest of Spotify's station tracks in order.
pub(crate) fn seed_first_uris(station: &str, uris: Vec<SpotifyUri>) -> Vec<SpotifyUri> {
    let seed = station
        .strip_prefix("spotify:station:track:")
        .filter(|id| !id.is_empty())
        .and_then(|id| SpotifyUri::from_uri(&format!("spotify:track:{id}")).ok());
    let Some(seed) = seed else {
        return uris;
    };
    let seed_uri = seed.to_uri();
    let mut ordered = Vec::with_capacity(uris.len() + 1);
    ordered.push(seed);
    ordered.extend(uris.into_iter().filter(|u| u.to_uri() != seed_uri));
    ordered
}

/// Exact copy of desktop `session_reads::station` using `spclient().get_context(station)`
/// + unique track URI/GID extraction + `seed_first` + concurrent session metadata resolution.
async fn fetch_track_radio_via_session(
    session: &Session,
    station: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    use librespot_core::SpotifyId;
    use librespot_metadata::{Metadata as _, Track};
    use std::collections::BTreeSet;

    let context = session
        .spclient()
        .get_context(station)
        .await
        .map_err(|e| format!("get_context({station}) failed: {e}"))?;

    let mut seen = BTreeSet::new();
    let raw_uris: Vec<SpotifyUri> = context
        .pages
        .iter()
        .flat_map(|page| &page.tracks)
        .filter_map(
            |track| match track.uri.as_deref().filter(|uri| !uri.is_empty()) {
                Some(uri) => SpotifyUri::from_uri(uri).ok(),
                None => SpotifyId::from_raw(track.gid.as_deref()?)
                    .ok()
                    .map(|id| SpotifyUri::Track { id }),
            },
        )
        .filter(|uri| matches!(uri, SpotifyUri::Track { .. }))
        .filter(|uri| seen.insert(uri.to_uri()))
        .collect();

    if raw_uris.is_empty() {
        return Err("Spotify не вернул треки для этого радио".to_string());
    }

    let uris = seed_first_uris(station, raw_uris);
    const MAX_CONCURRENT_TRACK_META: usize = 16;
    let mut indexed: Vec<(usize, LiveTrackItem)> = Vec::new();
    let mut join_set = tokio::task::JoinSet::new();
    for (idx, track_uri) in uris.into_iter().enumerate() {
        while join_set.len() >= MAX_CONCURRENT_TRACK_META {
            if let Some(Ok(Some(item))) = join_set.join_next().await {
                indexed.push(item);
            }
        }
        let sess = session.clone();
        join_set.spawn(async move {
            let tr = Track::get(&sess, &track_uri).await.ok()?;
            let artist = tr
                .artists
                .0
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let image_url = tr
                .album
                .covers
                .0
                .first()
                .map(|c| format!("https://i.scdn.co/image/{}", c.id));
            Some((
                idx,
                LiveTrackItem {
                    uri: tr.id.to_uri(),
                    title: tr.name,
                    artist,
                    album: tr.album.name,
                    duration_ms: tr.duration.max(0) as u32,
                    image_url,
                },
            ))
        });
    }
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some(item)) = res {
            indexed.push(item);
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, item)| item).collect())
}

async fn fetch_playlist_tracks_via_session(
    session: &Session,
    playlist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    use librespot_metadata::{Metadata as _, Playlist, Track};

    let uri = SpotifyUri::from_uri(&format!("spotify:playlist:{playlist_id}"))
        .map_err(|e| format!("invalid playlist uri: {e}"))?;
    let pl = Playlist::get(session, &uri)
        .await
        .map_err(|e| format!("session playlist read failed: {e}"))?;
    const MAX_CONCURRENT_TRACK_META: usize = 16;
    let mut indexed: Vec<(usize, LiveTrackItem)> = Vec::new();
    let mut join_set = tokio::task::JoinSet::new();
    for (idx, track_uri) in pl
        .tracks()
        .take(MAX_PLAYLIST_TRACKS_PAGINATED)
        .cloned()
        .enumerate()
    {
        let uri_str = track_uri.to_uri();
        if local_files::is_local_uri(&uri_str) {
            if let Some(local) = CachedLocalTrack::from_uri(&uri_str) {
                indexed.push((
                    idx,
                    LiveTrackItem {
                        uri: local.uri,
                        title: local.title,
                        artist: local.artist,
                        album: local.album,
                        duration_ms: local.duration_ms,
                        image_url: None,
                    },
                ));
            }
            continue;
        }
        while join_set.len() >= MAX_CONCURRENT_TRACK_META {
            if let Some(Ok(Some(item))) = join_set.join_next().await {
                indexed.push(item);
            }
        }
        let sess = session.clone();
        join_set.spawn(async move {
            let tr = Track::get(&sess, &track_uri).await.ok()?;
            let artist = tr
                .artists
                .0
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let image_url = tr
                .album
                .covers
                .0
                .first()
                .map(|c| format!("https://i.scdn.co/image/{}", c.id));
            Some((
                idx,
                LiveTrackItem {
                    uri: tr.id.to_uri(),
                    title: tr.name,
                    artist,
                    album: tr.album.name,
                    duration_ms: tr.duration.max(0) as u32,
                    image_url,
                },
            ))
        });
    }
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some(item)) = res {
            indexed.push(item);
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, item)| item).collect())
}

async fn fetch_related_artists_via_session(
    http: &reqwest::Client,
    session: &Session,
    artist_id: &str,
) -> Vec<LiveCardItem> {
    let Ok(login) = session.login5().auth_token().await else {
        return Vec::new();
    };
    let Ok(client_token) = session.spclient().client_token().await else {
        return Vec::new();
    };
    let query = serde_json::json!({
        "operationName": "queryArtistRelated",
        "variables": { "uri": format!("spotify:artist:{artist_id}") },
        "extensions": {
            "persistedQuery": {
                "version": 1,
                "sha256Hash": "3d031d6cb22a2aa7c8d203d49b49df731f58b1e2799cc38d9876d58771aa66f3"
            }
        }
    });
    let Ok(resp) = http
        .post("https://api-partner.spotify.com/pathfinder/v1/query")
        .bearer_auth(&login.access_token)
        .header("client-token", client_token)
        .json(&query)
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(body) = resp.json::<Value>().await else {
        return Vec::new();
    };
    let Some(entries) = body
        .pointer("/data/artistUnion/relatedContent/relatedArtists/items")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.iter().take(8) {
        let Some(uri) = entry.get("uri").and_then(Value::as_str) else {
            continue;
        };
        let Some(id) = uri.strip_prefix("spotify:artist:") else {
            continue;
        };
        let Some(name) = entry.pointer("/profile/name").and_then(Value::as_str) else {
            continue;
        };
        let image_url = entry
            .pointer("/visuals/avatarImage/sources")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|s| s.get("url"))
            .and_then(Value::as_str)
            .map(str::to_string);
        out.push(LiveCardItem {
            id: id.to_string(),
            uri: uri.to_string(),
            title: name.to_string(),
            subtitle: "Исполнитель".to_string(),
            image_url,
            kind: LiveItemKind::Artist,
        });
    }
    out
}

fn parse_artists_array(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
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

fn classify_discography_release(group: &str, name: &str, total_tracks: u64) -> &'static str {
    let name_lower = name.to_lowercase();
    let looks_like_ep = name_lower.ends_with(" ep")
        || name_lower.contains("(ep)")
        || name_lower.contains("[ep]")
        || name_lower.contains("- ep")
        || name_lower.contains("mini-album")
        || name_lower.contains("mini album")
        || name_lower.contains("мини-альбом");
    match group {
        "single" => {
            if (2..=6).contains(&total_tracks) || looks_like_ep {
                "Мини-альбом"
            } else {
                "Сингл"
            }
        }
        "compilation" => "Сборник",
        _ => {
            if looks_like_ep {
                "Мини-альбом"
            } else {
                "Альбом"
            }
        }
    }
}

/// Fetches an artist's full discography (albums, singles/EPs, mini-albums, compilations)
/// directly via zero-quota `librespot` session metadata (`spclient`), bypassing the
/// Feb 2026 Spotify Web API Dev Mode `limit=10` cap and 400/429 errors.
async fn fetch_artist_discography_via_session(
    session: &Session,
    artist_id: &str,
) -> Vec<LiveCardItem> {
    let Ok(id) = SpotifyId::from_base62(artist_id) else {
        return Vec::new();
    };
    let uri = SpotifyUri::Artist { id };
    let Ok(artist) = SessionArtist::get(session, &uri).await else {
        return Vec::new();
    };

    let mut targets: Vec<(SpotifyUri, &'static str)> = Vec::new();
    let mut seen_uris: HashSet<String> = HashSet::new();
    for (album_uri, group) in artist
        .albums_current()
        .take(18)
        .map(|u| (u, "album"))
        .chain(artist.singles_current().take(15).map(|u| (u, "single")))
        .chain(
            artist
                .compilations
                .current_releases()
                .take(6)
                .map(|u| (u, "compilation")),
        )
    {
        if targets.len() >= 35 {
            break;
        }
        if seen_uris.insert(album_uri.to_uri()) {
            targets.push((album_uri.clone(), group));
        }
    }
    if targets.is_empty() {
        return Vec::new();
    }

    const MAX_CONCURRENT_ALBUM_META: usize = 12;
    let mut join_set = tokio::task::JoinSet::new();
    let mut resolved: Vec<(i32, usize, LiveCardItem)> = Vec::new();

    for (idx, (album_uri, group)) in targets.into_iter().enumerate() {
        while join_set.len() >= MAX_CONCURRENT_ALBUM_META {
            if let Some(Ok(Some(item))) = join_set.join_next().await {
                resolved.push(item);
            }
        }
        let sess = session.clone();
        join_set.spawn(async move {
            let alb = SessionAlbum::get(&sess, &album_uri).await.ok()?;
            let uri_str = album_uri.to_uri();
            let id_str = uri_str
                .strip_prefix("spotify:album:")
                .unwrap_or(&uri_str)
                .to_string();
            let total_tracks: u64 = alb.discs.iter().map(|d| d.tracks.len() as u64).sum();
            let year_num = alb.date.year();
            let kind_label = classify_discography_release(group, &alb.name, total_tracks);
            let subtitle = if year_num > 0 {
                format!("{year_num} · {kind_label}")
            } else {
                kind_label.to_string()
            };
            let image_url = alb
                .covers
                .iter()
                .chain(alb.cover_group.iter())
                .next()
                .map(|c| format!("https://i.scdn.co/image/{}", c.id));
            Some((
                year_num,
                idx,
                LiveCardItem {
                    id: id_str,
                    uri: uri_str,
                    title: alb.name,
                    subtitle,
                    image_url,
                    kind: LiveItemKind::Album,
                },
            ))
        });
    }
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some(item)) = res {
            resolved.push(item);
        }
    }

    // Sort newest-first by release year, preserving original order within the same year.
    resolved.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(resolved.len());
    for (_, _, item) in resolved {
        if seen_names.insert(item.title.to_lowercase()) {
            out.push(item);
        }
    }
    out
}

/// Paginated Web API fallback strictly respecting the Dev Mode `limit=10` ceiling.
async fn fetch_artist_discography_web_api(
    http: &reqwest::Client,
    token: &str,
    artist_id: &str,
) -> Vec<LiveCardItem> {
    let mut transport = QuotaTransport::new(http.clone());
    let mut all_items: Vec<Value> = Vec::new();
    for page in 0..3 {
        let offset = page * 10;
        let path = format!(
            "/artists/{artist_id}/albums?include_groups=album,single,compilation&limit=10&offset={offset}"
        );
        let Ok(val) = transport.get_json(token, &path).await else {
            break;
        };
        let Some(items) = val.get("items").and_then(Value::as_array) else {
            break;
        };
        let count = items.len();
        all_items.extend(items.iter().cloned());
        if count < 10 {
            break;
        }
    }
    if all_items.is_empty() {
        return Vec::new();
    }
    let combined = serde_json::json!({ "items": all_items });
    parse_artist_discography(&combined)
}

fn parse_artist_discography(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    let Some(items) = val.get("items").and_then(Value::as_array) else {
        return out;
    };
    let mut seen = HashSet::new();
    for album in items {
        let Some(id) = album.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = album.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(name.to_lowercase()) {
            continue;
        }
        let uri = album
            .get("uri")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let year = album
            .get("release_date")
            .and_then(Value::as_str)
            .map(|d| d.chars().take(4).collect::<String>())
            .unwrap_or_default();
        let total_tracks = album
            .get("total_tracks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let name_lower = name.to_lowercase();
        let looks_like_ep = name_lower.ends_with(" ep")
            || name_lower.contains("(ep)")
            || name_lower.contains("[ep]")
            || name_lower.contains("- ep")
            || name_lower.contains("mini-album")
            || name_lower.contains("mini album")
            || name_lower.contains("мини-альбом");
        let kind_label = match album
            .get("album_group")
            .or_else(|| album.get("album_type"))
            .and_then(Value::as_str)
        {
            Some("single") => {
                if (2..=6).contains(&total_tracks) || looks_like_ep {
                    "Мини-альбом"
                } else {
                    "Сингл"
                }
            }
            Some("compilation") => "Сборник",
            _ => {
                if looks_like_ep {
                    "Мини-альбом"
                } else {
                    "Альбом"
                }
            }
        };
        let subtitle = if year.is_empty() {
            kind_label.to_string()
        } else {
            format!("{year} · {kind_label}")
        };
        out.push(LiveCardItem {
            id: id.to_string(),
            uri,
            title: name.to_string(),
            subtitle,
            image_url: first_image_url(album),
            kind: LiveItemKind::Album,
        });
    }
    out
}

fn parse_search_results(query: &str, val: &Value) -> LiveSearchResults {
    let mut tracks = Vec::new();
    if let Some(items) = val
        .get("tracks")
        .and_then(|t| t.get("items"))
        .and_then(Value::as_array)
    {
        for item in items {
            if let Some(tr) = parse_track_object(item) {
                tracks.push(tr);
            }
        }
    }
    let artists = val
        .get("artists")
        .map(parse_artists_array)
        .unwrap_or_default();
    let mut albums = Vec::new();
    if let Some(items) = val
        .get("albums")
        .and_then(|a| a.get("items"))
        .and_then(Value::as_array)
    {
        for album in items {
            let Some(id) = album.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = album.get("name").and_then(Value::as_str) else {
                continue;
            };
            let uri = album
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let artist = join_artists(album);
            let year = album
                .get("release_date")
                .and_then(Value::as_str)
                .map(|d| d.chars().take(4).collect::<String>())
                .unwrap_or_default();
            let subtitle = match (year.is_empty(), artist.is_empty()) {
                (false, false) => format!("{year} · {artist}"),
                (true, false) => artist,
                (false, true) => format!("{year} · Альбом"),
                (true, true) => "Альбом".to_string(),
            };
            albums.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle,
                image_url: first_image_url(album),
                kind: LiveItemKind::Album,
            });
        }
    }
    let playlists = val
        .get("playlists")
        .map(parse_playlists)
        .unwrap_or_default();
    LiveSearchResults {
        query: query.to_string(),
        loading: false,
        error: None,
        tracks,
        artists,
        albums,
        playlists,
    }
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => {
                use std::fmt::Write as _;
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

fn format_ru_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn liked_prefix_merge_preserves_850_cached_tracks_with_zero_extra_pages() {
        let make = |n: usize| LiveTrackItem {
            uri: format!("spotify:track:{n}"),
            title: format!("Song {n}"),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            image_url: None,
        };
        let cached: Vec<LiveTrackItem> = (0..850).map(make).collect();
        let page0: Vec<LiveTrackItem> = (0..50).map(make).collect();
        let (merged, complete) = merge_liked_tracks_prefix(&cached, page0, 850);
        assert!(complete);
        assert_eq!(merged.len(), 850);
        assert_eq!(merged[0].uri, "spotify:track:0");
        assert_eq!(merged[849].uri, "spotify:track:849");
    }

    #[test]
    fn liked_prefix_merge_prepends_new_likes_without_dropping_cached_tail() {
        let make = |n: usize| LiveTrackItem {
            uri: format!("spotify:track:{n}"),
            title: format!("Song {n}"),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            image_url: None,
        };
        let cached: Vec<LiveTrackItem> = (0..850).map(make).collect();
        let mut page0 = vec![make(9001), make(9002)];
        page0.extend((0..48).map(make));
        let (merged, complete) = merge_liked_tracks_prefix(&cached, page0, 852);
        assert!(complete);
        assert_eq!(merged.len(), 852);
        assert_eq!(merged[0].uri, "spotify:track:9001");
        assert_eq!(merged[1].uri, "spotify:track:9002");
        assert_eq!(merged[2].uri, "spotify:track:0");
        assert_eq!(merged[851].uri, "spotify:track:849");
    }

    #[test]
    fn connect_play_window_caps_large_queues_to_100_uris() {
        let uris: Vec<String> = (0..850).map(|i| format!("spotify:track:{i}")).collect();
        let (win, offset) = connect_play_window(&uris, 420);
        assert_eq!(win.len(), 100);
        assert_eq!(offset, 0);
        assert_eq!(win[0], "spotify:track:420");
        assert_eq!(win[99], "spotify:track:519");
    }

    #[test]
    fn liked_cache_freshness_and_collection_uri_match_upstream() {
        assert!(liked_cache_is_fresh(10_000, 10_001));
        assert!(liked_cache_is_fresh(10_000, 10_899));
        assert!(!liked_cache_is_fresh(10_000, 10_900));
        assert!(!liked_cache_is_fresh(0, 10_000));
        assert_eq!(
            liked_collection_uri(Some("alice")).as_deref(),
            Some("spotify:user:alice:collection")
        );
        assert_eq!(liked_collection_uri(Some("   ")), None);
    }

    use super::*;

    #[test]
    fn next_spotify_api_path_strips_host_and_keeps_query() {
        assert_eq!(
            next_spotify_api_path("https://api.spotify.com/v1/me/playlists?offset=50&limit=50")
                .as_deref(),
            Some("/me/playlists?offset=50&limit=50")
        );
        assert_eq!(
            next_spotify_api_path("/me/playlists?offset=100&limit=50").as_deref(),
            Some("/me/playlists?offset=100&limit=50")
        );
        assert_eq!(next_spotify_api_path("https://example.com/other"), None);
    }

    #[test]
    fn parses_playlists_skipping_nulls_and_supporting_items_tracks_schema() {
        let pl_json = serde_json::json!({
            "items": [
                null,
                {
                    "id": "75akzlRwm6rApW7oF9EmvP",
                    "name": "Blend & Private",
                    "owner": { "id": "friend123" },
                    "items": { "total": 18 }
                }
            ]
        });
        let pls = parse_playlists(&pl_json);
        assert_eq!(pls.len(), 1);
        assert_eq!(pls[0].id, "75akzlRwm6rApW7oF9EmvP");
        assert_eq!(pls[0].uri, "spotify:playlist:75akzlRwm6rApW7oF9EmvP");
        assert_eq!(pls[0].subtitle, "friend123 • 18 треков");

        let items_json = serde_json::json!({
            "items": [
                {
                    "item": {
                        "uri": "spotify:track:abc",
                        "name": "New Schema Song",
                        "duration_ms": 180000,
                        "artists": [{ "name": "Artist" }],
                        "album": { "name": "Album" }
                    }
                }
            ]
        });
        let tracks = parse_saved_tracks(&items_json);
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].title, "New Schema Song");
    }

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

    #[test]
    fn extracts_genius_lyrics_blocks_cleanly() {
        let html = r#"<div data-lyrics-container="true">Line one<br/>Line &amp; two</div>"#;
        let lines = extract_genius_lines(html);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Line one");
        assert_eq!(lines[1].text, "Line & two");
    }

    #[test]
    fn genius_parser_strips_headers_ads_and_noise() {
        let html = r#"
            <div data-lyrics-container="true">
                <div data-exclude-from-selection="true" class="LyricsHeader__Container">
                    <span>42 Contributors</span>
                    <span>Translations</span>
                    <h2>Rosewood Lyrics</h2>
                    <button>Read More</button>
                </div>
                <script>window.__AD__ = 1;</script>
                [Verse 1]<br/>
                First real line &amp; melody<br />
                [Припев]<br/>
                <div class="InReadAd__Box">Get tickets as low as $25</div>
                Second real line &#x27;alive&#x27;<br>
                You might also like<br/>
                123Embed
            </div>
        "#;
        let lines = extract_genius_lines(html);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["First real line & melody", "Second real line 'alive'",]
        );
    }

    #[test]
    fn musixmatch_rejects_mismatched_fallback_track() {
        let bogus = serde_json::json!({
            "message": {
                "header": { "status_code": 200 },
                "body": {
                    "macro_calls": {
                        "matcher.track.get": {
                            "message": {
                                "header": { "status_code": 200 },
                                "body": {
                                    "track": {
                                        "track_name": "أغنية عربية",
                                        "artist_name": "Unknown"
                                    }
                                }
                            }
                        },
                        "track.lyrics.get": {
                            "message": {
                                "header": { "status_code": 200 },
                                "body": {
                                    "lyrics": { "lyrics_body": "كلمات عربية" }
                                }
                            }
                        }
                    }
                }
            }
        });
        assert!(parse_musixmatch_response(&bogus, "Queen", "Bohemian Rhapsody").is_none());
    }

    #[test]
    fn search_results_parser_maps_tracks_artists_albums_playlists() {
        let json = serde_json::json!({
            "tracks": {
                "items": [{
                    "uri": "spotify:track:t1",
                    "name": "Rosewood",
                    "duration_ms": 240000,
                    "artists": [{"name": "Bonobo"}],
                    "album": {"name": "Fragments", "images": [{"url": "https://img/1"}]}
                }]
            },
            "artists": {
                "items": [{
                    "id": "a1",
                    "uri": "spotify:artist:a1",
                    "name": "Bonobo",
                    "images": [{"url": "https://img/a1"}]
                }]
            },
            "albums": {
                "items": [{
                    "id": "al1",
                    "uri": "spotify:album:al1",
                    "name": "Fragments",
                    "release_date": "2022-01-14",
                    "artists": [{"name": "Bonobo"}],
                    "images": [{"url": "https://img/al1"}]
                }]
            },
            "playlists": {
                "items": [{
                    "id": "p1",
                    "uri": "spotify:playlist:p1",
                    "name": "Electronic Focus",
                    "owner": {"display_name": "Spotify"},
                    "items": {"total": 45},
                    "images": [{"url": "https://img/p1"}]
                }]
            }
        });
        let res = parse_search_results("bonobo", &json);
        assert_eq!(res.tracks.len(), 1);
        assert_eq!(res.artists.len(), 1);
        assert_eq!(res.albums.len(), 1);
        assert_eq!(res.playlists.len(), 1);
        assert_eq!(res.playlists[0].subtitle, "Spotify • 45 треков");
    }

    #[test]
    fn bounded_tracklist_cache_evicts_oldest_beyond_cap() {
        let mut cache = BoundedTracklistCache::default();
        for i in 0..(MAX_TRACKLIST_CACHE_ENTRIES + 4) {
            cache.insert(format!("pl:{i}"), Arc::new(Vec::new()));
        }
        assert_eq!(cache.entries.len(), MAX_TRACKLIST_CACHE_ENTRIES);
        assert!(cache.get("pl:0").is_none());
        assert!(cache.get("pl:3").is_none());
        assert!(cache.get("pl:4").is_some());
        assert!(
            cache
                .get(&format!("pl:{}", MAX_TRACKLIST_CACHE_ENTRIES + 3))
                .is_some()
        );
    }

    #[test]
    fn live_catalog_snapshot_defaults_zero_copy_fields() {
        let snap = LiveCatalogSnapshot::default();
        assert_eq!(snap.audio_cache_bytes, 0);
        assert_eq!(snap.art_cache_bytes, 0);
        assert_eq!(snap.last_applied_command_seq, 0);
        assert!(snap.home_cards.is_empty());
        assert!(snap.lyrics.lines.is_empty());
        let cloned = snap.clone();
        assert!(Arc::ptr_eq(&snap.home_cards, &cloned.home_cards));
        assert!(Arc::ptr_eq(&snap.playlists, &cloned.playlists));
        assert!(Arc::ptr_eq(&snap.search, &cloned.search));
        assert!(Arc::ptr_eq(&snap.lyrics.lines, &cloned.lyrics.lines));
    }
    #[test]
    fn unresolved_track_title_rejects_raw_spotify_uris_and_placeholders() {
        assert!(is_unresolved_track_title("", "spotify:track:abc"));
        assert!(is_unresolved_track_title(
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT",
            "spotify:track:4cOdK2wGLETKBW3PvgPWqT"
        ));
        assert!(is_unresolved_track_title(
            "spotify:episode:123456",
            "spotify:episode:123456"
        ));
        assert!(is_unresolved_track_title(
            TRACK_LOADING_PLACEHOLDER,
            "spotify:track:abc"
        ));
        assert!(!is_unresolved_track_title("Rosewood", "spotify:track:abc"));
    }

    #[test]
    fn queue_shuffle_pending_ignores_lagging_pre_toggle_order_only() {
        let pending = QueueShufflePending {
            current_uri: Some("spotify:track:0".to_string()),
            context_uris: vec![
                "spotify:track:1".to_string(),
                "spotify:track:2".to_string(),
                "spotify:track:3".to_string(),
            ],
            at: Instant::now(),
        };
        assert!(pending.is_stale_response(
            Some("spotify:track:0"),
            &[
                "spotify:track:1".to_string(),
                "spotify:track:2".to_string(),
                "spotify:track:3".to_string(),
            ]
        ));
        assert!(!pending.is_stale_response(
            Some("spotify:track:0"),
            &[
                "spotify:track:3".to_string(),
                "spotify:track:1".to_string(),
                "spotify:track:2".to_string(),
            ]
        ));
        assert!(!pending.is_stale_response(
            Some("spotify:track:9"),
            &[
                "spotify:track:1".to_string(),
                "spotify:track:2".to_string(),
                "spotify:track:3".to_string(),
            ]
        ));
    }

    #[test]
    fn cache_resolved_track_never_stores_placeholders() {
        let cache = Mutex::new(HashMap::new());
        cache_resolved_track(
            &cache,
            LiveTrackItem {
                uri: "spotify:track:a".to_string(),
                title: "spotify:track:a".to_string(),
                artist: String::new(),
                album: String::new(),
                duration_ms: 0,
                image_url: None,
            },
        );
        assert!(cache.lock().unwrap().is_empty());

        cache_resolved_track(
            &cache,
            LiveTrackItem {
                uri: "spotify:track:a".to_string(),
                title: "Rosewood".to_string(),
                artist: "Bonobo".to_string(),
                album: "Fragments".to_string(),
                duration_ms: 180_000,
                image_url: None,
            },
        );
        assert_eq!(cache.lock().unwrap()["spotify:track:a"].title, "Rosewood");
    }
}
