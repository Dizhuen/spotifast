//! Public and internal data transfer types for [`super::WebOsLiveBridge`].

use super::TRACK_LOADING_PLACEHOLDER;
use std::collections::HashSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::persistence::SleepSettings;
use crate::eq::EqSettings;
use crate::lyrics::Line as LyricLine;
use crate::platform::webos::player_engine::RepeatMode;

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
pub(super) struct PersistedCatalog {
    pub(super) display_name: Option<String>,
    pub(super) home_cards: Vec<LiveCardItem>,
    #[serde(default)]
    pub(super) home_top_artists: Vec<LiveCardItem>,
    #[serde(default)]
    pub(super) home_made_for_you: Vec<LiveCardItem>,
    #[serde(default)]
    pub(super) home_top_mixes: Vec<LiveCardItem>,
    #[serde(default)]
    pub(super) home_new_releases: Vec<LiveCardItem>,
    #[serde(default)]
    pub(super) home_recently_played: Vec<LiveCardItem>,
    #[serde(default)]
    pub(super) home_top_tracks: Vec<LiveTrackItem>,
    pub(super) playlists: Vec<LiveCardItem>,
    pub(super) albums: Vec<LiveCardItem>,
    pub(super) artists: Vec<LiveCardItem>,
    pub(super) saved_tracks: Vec<LiveTrackItem>,
    #[serde(default)]
    pub(super) saved_tracks_total: usize,
    #[serde(default)]
    pub(super) saved_tracks_next_offset: Option<usize>,
    #[serde(default)]
    pub(super) saved_tracks_refreshed_at: i64,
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
    pub crossfade_curve: crate::platform::webos::audio::CrossfadeCurve,
    pub crossfade_smart_silence: bool,
    pub liked_uris: Arc<HashSet<String>>,
    pub lyrics: LiveLyricsState,
    pub eq: EqSettings,
    pub now_playing: Option<LiveNowPlaying>,
    pub update_status: Option<String>,
    pub audio_cache_bytes: u64,
    pub art_cache_bytes: u64,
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
    SetCrossfadeCurve(crate::platform::webos::audio::CrossfadeCurve),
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
    ClearSession,
}

// Callbacks provided by `shell.rs` so the live bridge can obtain fresh
// tokens, retrieve `librespot` playback credentials, and persist reusable
// credentials to `Slot::Playback` after a successful connect.

#[must_use]
pub(crate) fn is_unresolved_track_title(title: &str, uri: &str) -> bool {
    let t = title.trim();
    t.is_empty()
        || (!uri.is_empty() && t == uri)
        || t.starts_with("spotify:track:")
        || t.starts_with("spotify:episode:")
        || t == TRACK_LOADING_PLACEHOLDER
}
