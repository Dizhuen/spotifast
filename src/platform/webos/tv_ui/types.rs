use super::*;

/// Spotifast TV focus ring & active accent (`#1DB954`).
pub const TV_FOCUS_GREEN: Color32 = Color32::from_rgb(0x1D, 0xB9, 0x54);

/// Original Spotifast sidebar background (`#121417`).
pub(super) const SIDEBAR_BG: Color32 = Color32::from_rgb(0x12, 0x14, 0x17);

/// Number of library rows in the left sidebar.
pub const LIB_ITEM_COUNT: usize = 8;

/// Number of content cards in the 2x4 grid.
pub const GRID_COUNT: usize = 8;
pub const GRID_COLS: usize = 4;
pub(super) const SEARCH_TRACK_ROWS: usize = 8;
pub(super) const SEARCH_GRID_COLS: usize = 4;
pub(super) const SEARCH_GRID_ROWS: usize = 2;
pub(super) const SEARCH_CHIP_BASE: u8 = 11;
pub(super) const SEARCH_CHIP_COUNT: u8 = 5;

/// Total focusable elements: 27 Browse (14 sidebar + 5 topbar + 8 grid) + 11 Player = 38.
pub const TOTAL_FOCUS_ELEMENTS: usize = 38;

/// Application pages supported in the webOS 10-foot UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TvPage {
    #[default]
    Home,
    Search,
    Library,
    Playlist,
    Album,
    Artist,
    Settings,
}

/// Library filter chips in the left sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LibraryChip {
    #[default]
    Playlists,
    Albums,
    Artists,
}

/// All focusable interactive elements across the 10-foot TV UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TvFocusId {
    // Zone 1: Left sidebar (14)
    RailHome,
    RailSearch,
    RailChipPlaylists,
    RailChipAlbums,
    RailChipArtists,
    RailLibItem(u8), // 0..8

    // Zone 2: Top bar (5)
    TopBack,
    TopForward,
    TopSearch,
    TopSettings,
    TopPlayerDroplet,

    // Zone 3: Main content 2x4 grid / items (8) + page action pills
    ActionPlay,
    ActionShuffle,
    ActionLike,
    GridCard(u8), // 0..8

    // Zone 4: Full-screen slide-up player (11 + interactive panel)
    PlayerPanel,
    PlayerSeekBar,
    PlayerShuffle,
    PlayerPrev,
    PlayerPlayPause,
    PlayerNext,
    PlayerRepeat,
    PlayerLike,
    PlayerQueue,
    PlayerLyrics,
    PlayerVisualizer,
    PlayerSleep,
    PlayerClose,
}

impl TvFocusId {
    pub const BROWSE_ALL: [Self; 26] = [
        Self::RailHome,
        Self::RailSearch,
        Self::RailChipPlaylists,
        Self::RailChipAlbums,
        Self::RailChipArtists,
        Self::RailLibItem(0),
        Self::RailLibItem(1),
        Self::RailLibItem(2),
        Self::RailLibItem(3),
        Self::RailLibItem(4),
        Self::RailLibItem(5),
        Self::RailLibItem(6),
        Self::RailLibItem(7),
        Self::TopBack,
        Self::TopForward,
        Self::TopSearch,
        Self::TopSettings,
        Self::TopPlayerDroplet,
        Self::GridCard(0),
        Self::GridCard(1),
        Self::GridCard(2),
        Self::GridCard(3),
        Self::GridCard(4),
        Self::GridCard(5),
        Self::GridCard(6),
        Self::GridCard(7),
    ];

    pub const PLAYER_ALL: [Self; 12] = [
        Self::PlayerSeekBar,
        Self::PlayerShuffle,
        Self::PlayerPrev,
        Self::PlayerPlayPause,
        Self::PlayerNext,
        Self::PlayerRepeat,
        Self::PlayerLike,
        Self::PlayerQueue,
        Self::PlayerLyrics,
        Self::PlayerVisualizer,
        Self::PlayerSleep,
        Self::PlayerClose,
    ];

    pub(super) const PLAYER_ROW1: [Self; 5] = [
        Self::PlayerShuffle,
        Self::PlayerPrev,
        Self::PlayerPlayPause,
        Self::PlayerNext,
        Self::PlayerRepeat,
    ];

    pub(super) const PLAYER_ROW2: [Self; 6] = [
        Self::PlayerLike,
        Self::PlayerQueue,
        Self::PlayerLyrics,
        Self::PlayerVisualizer,
        Self::PlayerSleep,
        Self::PlayerClose,
    ];

    #[must_use]
    pub const fn is_sidebar(self) -> bool {
        matches!(
            self,
            Self::RailHome
                | Self::RailSearch
                | Self::RailChipPlaylists
                | Self::RailChipAlbums
                | Self::RailChipArtists
                | Self::RailLibItem(_)
        )
    }

    #[must_use]
    pub const fn is_player(self) -> bool {
        matches!(
            self,
            Self::PlayerPanel
                | Self::PlayerSeekBar
                | Self::PlayerShuffle
                | Self::PlayerPrev
                | Self::PlayerPlayPause
                | Self::PlayerNext
                | Self::PlayerRepeat
                | Self::PlayerLike
                | Self::PlayerQueue
                | Self::PlayerLyrics
                | Self::PlayerVisualizer
                | Self::PlayerSleep
                | Self::PlayerClose
        )
    }

    pub(super) const fn player_row1_index(self) -> Option<usize> {
        match self {
            Self::PlayerShuffle => Some(0),
            Self::PlayerPrev => Some(1),
            Self::PlayerPlayPause => Some(2),
            Self::PlayerNext => Some(3),
            Self::PlayerRepeat => Some(4),
            _ => None,
        }
    }

    pub(super) const fn player_row2_index(self) -> Option<usize> {
        match self {
            Self::PlayerLike => Some(0),
            Self::PlayerQueue => Some(1),
            Self::PlayerLyrics => Some(2),
            Self::PlayerVisualizer => Some(3),
            Self::PlayerSleep => Some(4),
            Self::PlayerClose => Some(5),
            _ => None,
        }
    }
}

/// Library entry matching the upstream Spotifast sidebar.
#[derive(Clone, Copy, Debug)]
pub struct LibraryEntry {
    pub title: &'static str,
    pub subtitle: &'static str,
    pub liked_gradient: bool,
    pub pinned: bool,
    pub accent_rgb: [u8; 3],
}

pub const LIBRARY_ENTRIES: [LibraryEntry; LIB_ITEM_COUNT] = [
    LibraryEntry {
        title: "Любимые треки",
        subtitle: "Плейлист • 14 треков",
        liked_gradient: true,
        pinned: true,
        accent_rgb: [0x6D, 0x4A, 0xFF],
    },
    LibraryEntry {
        title: "Discover Weekly",
        subtitle: "Плейлист • Spotify",
        liked_gradient: false,
        pinned: false,
        accent_rgb: [0x94, 0xA3, 0xB8],
    },
    LibraryEntry {
        title: "Late night focus",
        subtitle: "Плейлист • Carmine",
        liked_gradient: false,
        pinned: false,
        accent_rgb: [0x1E, 0xD7, 0x60],
    },
    LibraryEntry {
        title: "Sunday morning",
        subtitle: "Плейлист • Carmine",
        liked_gradient: false,
        pinned: false,
        accent_rgb: [0xF9, 0x73, 0x16],
    },
    LibraryEntry {
        title: "Running 2026",
        subtitle: "Плейлист • Carmine",
        liked_gradient: false,
        pinned: false,
        accent_rgb: [0x38, 0xBD, 0xF8],
    },
    LibraryEntry {
        title: "Release Radar",
        subtitle: "Плейлист • Spotify",
        liked_gradient: false,
        pinned: false,
        accent_rgb: [0x14, 0xB8, 0xA6],
    },
    LibraryEntry {
        title: "Berlin nights",
        subtitle: "Плейлист • Carmine",
        liked_gradient: false,
        pinned: false,
        accent_rgb: [0x22, 0xC5, 0x5E],
    },
    LibraryEntry {
        title: "Dinner party",
        subtitle: "Плейлист • Carmine",
        liked_gradient: false,
        pinned: false,
        accent_rgb: [0x3B, 0x82, 0xF6],
    },
];

/// Track metadata used across Home, Playlist, Album, Artist, Search, Droplet, and Player.
#[derive(Clone, Copy, Debug)]
pub struct TvTrackItem {
    pub title: &'static str,
    pub artist: &'static str,
    pub album: &'static str,
    pub duration_secs: u32,
    pub plays: &'static str,
    pub explicit: bool,
    pub accent_rgb: [u8; 3],
}

pub const SAMPLE_TRACKS: [TvTrackItem; GRID_COUNT] = [
    TvTrackItem {
        title: "Rosewood",
        artist: "Bonobo",
        album: "Fragments",
        duration_secs: 180,
        plays: "38 412 900",
        explicit: false,
        accent_rgb: [0x1E, 0xD7, 0x60],
    },
    TvTrackItem {
        title: "Otomo",
        artist: "Bonobo, O'Flynn",
        album: "Fragments",
        duration_secs: 217,
        plays: "24 108 330",
        explicit: false,
        accent_rgb: [0x3B, 0x82, 0xF6],
    },
    TvTrackItem {
        title: "Tides",
        artist: "Bonobo, Jamila Woods",
        album: "Fragments",
        duration_secs: 291,
        plays: "19 554 120",
        explicit: true,
        accent_rgb: [0xA8, 0x55, 0xF7],
    },
    TvTrackItem {
        title: "Shadows",
        artist: "Bonobo, Jordan Rakei",
        album: "Fragments",
        duration_secs: 254,
        plays: "16 890 410",
        explicit: false,
        accent_rgb: [0x14, 0xB8, 0xA6],
    },
    TvTrackItem {
        title: "Elysian",
        artist: "Floating Points",
        album: "Cascade",
        duration_secs: 328,
        plays: "14 205 700",
        explicit: false,
        accent_rgb: [0xF5, 0x9E, 0x0B],
    },
    TvTrackItem {
        title: "Closer",
        artist: "Jon Hopkins",
        album: "Singularity",
        duration_secs: 365,
        plays: "21 740 050",
        explicit: false,
        accent_rgb: [0xEC, 0x48, 0x99],
    },
    TvTrackItem {
        title: "Sapien",
        artist: "Four Tet",
        album: "Three",
        duration_secs: 199,
        plays: "11 330 220",
        explicit: false,
        accent_rgb: [0x10, 0xB9, 0x81],
    },
    TvTrackItem {
        title: "From You",
        artist: "Bonobo, Joji",
        album: "Fragments",
        duration_secs: 236,
        plays: "42 910 880",
        explicit: true,
        accent_rgb: [0x63, 0x66, 0xF1],
    },
];

/// Texture handle cache for dynamically loaded Spotify cover art.
#[derive(Clone, Default)]
pub struct CoverTextureMap(pub HashMap<String, TextureHandle>);

impl std::fmt::Debug for CoverTextureMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoverTextureMap")
            .field("len", &self.0.len())
            .finish()
    }
}

impl std::ops::Deref for CoverTextureMap {
    type Target = HashMap<String, TextureHandle>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for CoverTextureMap {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[derive(Clone, Default)]
pub(super) struct QrTexSlot(pub(super) Option<(String, TextureHandle)>);

impl std::fmt::Debug for QrTexSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("QrTexSlot")
            .field(&self.0.as_ref().map(|(s, _)| s))
            .finish()
    }
}

#[derive(Clone, Default)]
pub(super) struct VisualizerTexSlot(pub(super) Option<TextureHandle>);

impl std::fmt::Debug for VisualizerTexSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Some(TextureHandle)"
        } else {
            "None"
        })
    }
}

#[derive(Clone, Debug)]
pub(super) struct LyricsGalleyEntry {
    pub(super) quiet: Arc<egui::Galley>,
    pub(super) quiet_h: f32,
}

#[derive(Clone, Debug, Default)]
pub(super) struct LyricsGalleyCache {
    pub(super) track_key: String,
    pub(super) lines_len: usize,
    pub(super) wrap_width_bucket: u32,
    pub(super) synced: bool,
    pub(super) entries: Vec<LyricsGalleyEntry>,
    pub(super) y_offsets: Vec<f32>,
}

/// Persisted scheduled track alarm ("Трек по таймеру" — e.g. launch a chosen song at 00:00).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScheduledTrackTimer {
    pub enabled: bool,
    pub hour: u8,
    pub minute: u8,
    pub track_uri: String,
    pub track_title: String,
    pub track_artist: String,
    pub image_url: Option<String>,
    #[serde(skip)]
    pub last_fired_key: Option<(i32, u32, u32, u8, u8)>,
}

impl ScheduledTrackTimer {
    pub fn has_track(&self) -> bool {
        !self.track_uri.trim().is_empty()
    }

    pub fn time_label(&self) -> String {
        format!("{:02}:{:02}", self.hour % 24, self.minute % 60)
    }

    pub fn countdown_label(&self) -> String {
        let (_, _, _, nh, nm, ns) = local_wall_clock();
        let now_s = i32::from(nh) * 3600 + i32::from(nm) * 60 + i32::from(ns);
        let tgt_s = i32::from(self.hour % 24) * 3600 + i32::from(self.minute % 60) * 60;
        let mut diff = tgt_s - now_s;
        if diff <= 0 {
            diff += 24 * 3600;
        }
        let dh = diff / 3600;
        let dm = (diff % 3600) / 60;
        let ds = diff % 60;
        format!("{dh:02}:{dm:02}:{ds:02}")
    }

    pub fn load_or_default(path: &std::path::Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &std::path::Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, &json).is_ok() {
                let _ = std::fs::rename(&tmp, path);
            } else {
                let _ = std::fs::write(path, json);
            }
        }
    }
}

/// Returns current local wall-clock `(year, month, day, hour, minute, second)`.
pub(super) fn local_wall_clock() -> (i32, u32, u32, u8, u8, u8) {
    #[cfg(unix)]
    {
        unsafe {
            let mut raw: libc::time_t = 0;
            libc::time(&mut raw);
            let mut tm: libc::tm = std::mem::zeroed();
            if !libc::localtime_r(&raw, &mut tm).is_null() {
                return (
                    tm.tm_year + 1900,
                    (tm.tm_mon + 1).max(1) as u32,
                    tm.tm_mday.max(1) as u32,
                    tm.tm_hour.clamp(0, 23) as u8,
                    tm.tm_min.clamp(0, 59) as u8,
                    tm.tm_sec.clamp(0, 59) as u8,
                );
            }
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let day_secs = secs % 86_400;
    let h = (day_secs / 3600) as u8;
    let m = ((day_secs % 3600) / 60) as u8;
    let s = (day_secs % 60) as u8;
    (2026, 12, 31, h, m, s)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackMenuAction {
    Share,
    AddToPlaylist,
    RemoveFromPlaylist,
    AddToQueue,
    OpenQueue,
    GoToAlbum,
    GoToArtist,
    PlayAsAmbient,
    SleepTimer,
    TrackRadio,
    TrackInfo,
    SpotifyCode,
}

impl TrackMenuAction {
    pub fn label_ru(self) -> &'static str {
        match self {
            Self::Share => "Поделиться",
            Self::AddToPlaylist => "Добавить в плейлист",
            Self::RemoveFromPlaylist => "Удалить из этого плейлиста",
            Self::AddToQueue => "Добавить в очередь",
            Self::OpenQueue => "Очередь",
            Self::GoToAlbum => "Перейти к альбому",
            Self::GoToArtist => "Перейти к исполнителю",
            Self::PlayAsAmbient => "Играть фоном",
            Self::SleepTimer => "Таймер сна",
            Self::TrackRadio => "Перейти к радио по треку",
            Self::TrackInfo => "Посмотреть сведения о треке",
            Self::SpotifyCode => "Показать код Spotify",
        }
    }

    pub fn icon(self) -> theme::Icon {
        match self {
            Self::Share => theme::Icon::ExternalLink,
            Self::AddToPlaylist => theme::Icon::CirclePlus,
            Self::RemoveFromPlaylist => theme::Icon::CircleX,
            Self::AddToQueue => theme::Icon::ListPlus,
            Self::OpenQueue => theme::Icon::ListMusic,
            Self::GoToAlbum => theme::Icon::Disc,
            Self::GoToArtist => theme::Icon::Music,
            Self::PlayAsAmbient => theme::Icon::AudioLines,
            Self::SleepTimer => theme::Icon::Moon,
            Self::TrackRadio => theme::Icon::Compass,
            Self::TrackInfo => theme::Icon::Info,
            Self::SpotifyCode => theme::Icon::AudioLines,
        }
    }
}

#[derive(Clone, Debug)]
pub enum TrackMenuSubmodal {
    None,
    ShareQr {
        url: String,
        qr: Option<QrMatrix>,
    },
    SpotifyCode {
        uri: String,
        url: String,
        qr: Option<QrMatrix>,
    },
    PlaylistPicker {
        cursor: usize,
        scroll: usize,
    },
    TrackInfo,
}

#[derive(Clone, Debug)]
pub struct TrackMenuState {
    pub track: LiveTrackItem,
    pub source_playlist_id: Option<String>,
    pub is_liked_context: bool,
    pub items: Vec<TrackMenuAction>,
    pub selected: usize,
    pub submodal: TrackMenuSubmodal,
}
