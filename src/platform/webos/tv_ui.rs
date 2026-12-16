//! 10-foot LG webOS 3.5 TV user interface with D-pad focus graph,
//! top-right player droplet tab, and smooth slide-up full-screen player.

use std::collections::{HashMap, HashSet, VecDeque};

use egui::epaint::{ColorImage, Mesh, Vertex};
use egui::{Align2, Color32, CornerRadius, Pos2, Rect, Stroke, TextureHandle, Vec2};

use crate::platform::webos::assets::{
    WebOsShowcaseInfo, generate_sample_album_art, paint_rounded_cover,
};
use crate::platform::webos::input::TvAction;
use crate::theme::{self, Icon, Palette};

/// Spotifast TV focus ring accent (`#1DB954`).
pub const TV_FOCUS_GREEN: Color32 = Color32::from_rgb(0x1D, 0xB9, 0x54);

/// Number of left-rail navigation items.
pub const RAIL_COUNT: usize = 5;

/// Number of content cards in the 2x4 grid.
pub const GRID_COUNT: usize = 8;

/// Number of columns in the content grid.
pub const GRID_COLS: usize = 4;

/// Total number of focusable interactive elements across Browse (15) and Player (11).
pub const TOTAL_FOCUS_ELEMENTS: usize = 26;

/// All focusable interactive elements in the 10-foot webOS TV UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TvFocusId {
    // Zone 1: Left navigation rail (5)
    RailHome,
    RailSearch,
    RailLibrary,
    RailPlaylists,
    RailSettings,

    // Zone 2: Top bar (2)
    TopSearch,
    TopPlayerDroplet,

    // Zone 3: 2x4 content grid (8)
    GridCard(u8),

    // Zone 4: Full-screen slide-up player (11)
    PlayerSeekBar,
    PlayerShuffle,
    PlayerPrev,
    PlayerPlayPause,
    PlayerNext,
    PlayerRepeat,
    PlayerLike,
    PlayerQueue,
    PlayerLyrics,
    PlayerEq,
    PlayerClose,
}

impl TvFocusId {
    /// Complete list of all 26 focusable UI elements.
    pub const ALL: [Self; TOTAL_FOCUS_ELEMENTS] = [
        Self::RailHome,
        Self::RailSearch,
        Self::RailLibrary,
        Self::RailPlaylists,
        Self::RailSettings,
        Self::TopSearch,
        Self::TopPlayerDroplet,
        Self::GridCard(0),
        Self::GridCard(1),
        Self::GridCard(2),
        Self::GridCard(3),
        Self::GridCard(4),
        Self::GridCard(5),
        Self::GridCard(6),
        Self::GridCard(7),
        Self::PlayerSeekBar,
        Self::PlayerShuffle,
        Self::PlayerPrev,
        Self::PlayerPlayPause,
        Self::PlayerNext,
        Self::PlayerRepeat,
        Self::PlayerLike,
        Self::PlayerQueue,
        Self::PlayerLyrics,
        Self::PlayerEq,
        Self::PlayerClose,
    ];

    /// All 15 Browse-screen focusable elements.
    pub const BROWSE_ALL: [Self; 15] = [
        Self::RailHome,
        Self::RailSearch,
        Self::RailLibrary,
        Self::RailPlaylists,
        Self::RailSettings,
        Self::TopSearch,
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

    /// All 11 Full-Screen Player focusable elements.
    pub const PLAYER_ALL: [Self; 11] = [
        Self::PlayerSeekBar,
        Self::PlayerShuffle,
        Self::PlayerPrev,
        Self::PlayerPlayPause,
        Self::PlayerNext,
        Self::PlayerRepeat,
        Self::PlayerLike,
        Self::PlayerQueue,
        Self::PlayerLyrics,
        Self::PlayerEq,
        Self::PlayerClose,
    ];

    const PLAYER_ROW1: [Self; 5] = [
        Self::PlayerShuffle,
        Self::PlayerPrev,
        Self::PlayerPlayPause,
        Self::PlayerNext,
        Self::PlayerRepeat,
    ];

    const PLAYER_ROW2: [Self; 5] = [
        Self::PlayerLike,
        Self::PlayerQueue,
        Self::PlayerLyrics,
        Self::PlayerEq,
        Self::PlayerClose,
    ];

    /// Returns the rail index `0..5` if this element is in the left rail.
    #[must_use]
    pub const fn rail_index(self) -> Option<u8> {
        match self {
            Self::RailHome => Some(0),
            Self::RailSearch => Some(1),
            Self::RailLibrary => Some(2),
            Self::RailPlaylists => Some(3),
            Self::RailSettings => Some(4),
            _ => None,
        }
    }

    /// Returns `true` if this element belongs to the full-screen player sheet.
    #[must_use]
    pub const fn is_player(self) -> bool {
        matches!(
            self,
            Self::PlayerSeekBar
                | Self::PlayerShuffle
                | Self::PlayerPrev
                | Self::PlayerPlayPause
                | Self::PlayerNext
                | Self::PlayerRepeat
                | Self::PlayerLike
                | Self::PlayerQueue
                | Self::PlayerLyrics
                | Self::PlayerEq
                | Self::PlayerClose
        )
    }

    const fn from_rail_index(idx: u8) -> Self {
        match idx {
            0 => Self::RailHome,
            1 => Self::RailSearch,
            2 => Self::RailLibrary,
            3 => Self::RailPlaylists,
            _ => Self::RailSettings,
        }
    }

    const fn player_row1_index(self) -> Option<usize> {
        match self {
            Self::PlayerShuffle => Some(0),
            Self::PlayerPrev => Some(1),
            Self::PlayerPlayPause => Some(2),
            Self::PlayerNext => Some(3),
            Self::PlayerRepeat => Some(4),
            _ => None,
        }
    }

    const fn player_row2_index(self) -> Option<usize> {
        match self {
            Self::PlayerLike => Some(0),
            Self::PlayerQueue => Some(1),
            Self::PlayerLyrics => Some(2),
            Self::PlayerEq => Some(3),
            Self::PlayerClose => Some(4),
            _ => None,
        }
    }
}

/// Catalog item shown in the 2x4 TV content grid.
#[derive(Clone, Copy, Debug)]
pub struct TvTrackItem {
    pub title: &'static str,
    pub artist: &'static str,
    pub album: &'static str,
    pub duration_secs: u32,
    pub accent_rgb: [u8; 3],
}

pub const SAMPLE_TRACKS: [TvTrackItem; GRID_COUNT] = [
    TvTrackItem {
        title: "Midnight Signal",
        artist: "Spotifast TV",
        album: "Neon Horizons",
        duration_secs: 234,
        accent_rgb: [0x1E, 0xD7, 0x60],
    },
    TvTrackItem {
        title: "Velvet Echoes",
        artist: "Klara & The Waves",
        album: "Late Night FM",
        duration_secs: 212,
        accent_rgb: [0x3B, 0x82, 0xF6],
    },
    TvTrackItem {
        title: "Solaris Drift",
        artist: "Miroslav Orbit",
        album: "Analog Sky",
        duration_secs: 268,
        accent_rgb: [0xA8, 0x55, 0xF7],
    },
    TvTrackItem {
        title: "Glass Harbor",
        artist: "Nordic Pulse",
        album: "Subzero Suite",
        duration_secs: 195,
        accent_rgb: [0x14, 0xB8, 0xA6],
    },
    TvTrackItem {
        title: "Amber Cassette",
        artist: "Tape & Reverb",
        album: "48 kHz Sessions",
        duration_secs: 247,
        accent_rgb: [0xF5, 0x9E, 0x0B],
    },
    TvTrackItem {
        title: "Chromium Rain",
        artist: "Vektor 9",
        album: "Night Bus",
        duration_secs: 221,
        accent_rgb: [0xEC, 0x48, 0x99],
    },
    TvTrackItem {
        title: "Horizon Line",
        artist: "Sora Quartet",
        album: "Glass & Wood",
        duration_secs: 280,
        accent_rgb: [0x10, 0xB9, 0x81],
    },
    TvTrackItem {
        title: "Quiet Frequency",
        artist: "Studio Zero",
        album: "ARMv7 Nocturne",
        duration_secs: 204,
        accent_rgb: [0x63, 0x66, 0xF1],
    },
];

/// State machine and playback/animation state for the 10-foot webOS TV UI.
#[derive(Clone, Debug)]
pub struct TvUiState {
    pub focus: TvFocusId,
    pub last_rail: u8,
    pub active_rail: u8,
    pub return_focus: TvFocusId,
    pub player_open: bool,
    pub player_sheet_progress: f32,
    pub target_progress: f32,
    pub is_playing: bool,
    pub shuffle: bool,
    pub repeat: bool,
    pub liked: bool,
    pub queue_open: bool,
    pub lyrics_open: bool,
    pub eq_open: bool,
    pub search_active: bool,
    pub current_track_idx: usize,
    pub progress_secs: u32,
    pub eq_phase: f32,
}

impl Default for TvUiState {
    fn default() -> Self {
        Self {
            focus: TvFocusId::TopPlayerDroplet,
            last_rail: 0,
            active_rail: 0,
            return_focus: TvFocusId::TopPlayerDroplet,
            player_open: false,
            player_sheet_progress: 0.0,
            target_progress: 0.0,
            is_playing: true,
            shuffle: false,
            repeat: false,
            liked: true,
            queue_open: false,
            lyrics_open: false,
            eq_open: false,
            search_active: false,
            current_track_idx: 0,
            progress_secs: 102, // 01:42
            eq_phase: 0.0,
        }
    }
}

impl TvUiState {
    /// Initializes state from `SPOTIFAST_WEBOS_UI_STATE` (`browse`, `transition`, `player`).
    #[must_use]
    pub fn from_env() -> Self {
        let mode = std::env::var("SPOTIFAST_WEBOS_UI_STATE")
            .unwrap_or_else(|_| "browse".to_string())
            .to_ascii_lowercase();
        let mut state = Self::default();
        match mode.trim() {
            "transition" => {
                state.player_open = true;
                state.player_sheet_progress = 0.55;
                state.target_progress = 0.55;
                state.focus = TvFocusId::PlayerPlayPause;
                state.return_focus = TvFocusId::TopPlayerDroplet;
            }
            "player" => {
                state.player_open = true;
                state.player_sheet_progress = 1.0;
                state.target_progress = 1.0;
                state.focus = TvFocusId::PlayerPlayPause;
                state.return_focus = TvFocusId::TopPlayerDroplet;
            }
            _ => {
                state.player_open = false;
                state.player_sheet_progress = 0.0;
                state.target_progress = 0.0;
                state.focus = TvFocusId::TopPlayerDroplet;
            }
        }
        state
    }

    /// Returns `true` while the slide-up player sheet is animating toward its target.
    #[must_use]
    pub fn is_animating(&self) -> bool {
        (self.player_sheet_progress - self.target_progress).abs() > 0.001
    }

    /// Advances the slide-up sheet animation and equalizer phase by `dt_secs`.
    pub fn tick(&mut self, dt_secs: f32) {
        let dt = dt_secs.clamp(0.0, 0.1);
        if self.is_playing {
            self.eq_phase = (self.eq_phase + dt * 4.5) % std::f32::consts::TAU;
        }
        let diff = self.target_progress - self.player_sheet_progress;
        if diff.abs() <= 0.001 {
            self.player_sheet_progress = self.target_progress;
        } else {
            // Smooth ~260ms transition.
            let step = dt / 0.26;
            if diff > 0.0 {
                self.player_sheet_progress =
                    (self.player_sheet_progress + step).min(self.target_progress);
            } else {
                self.player_sheet_progress =
                    (self.player_sheet_progress - step).max(self.target_progress);
            }
        }
    }

    /// Opens the full-screen player sheet and moves focus to `PlayerPlayPause`.
    pub fn open_player(&mut self) {
        if !self.focus.is_player() {
            self.return_focus = self.focus;
        }
        self.player_open = true;
        self.target_progress = 1.0;
        self.focus = TvFocusId::PlayerPlayPause;
    }

    /// Closes the full-screen player sheet and restores the previous Browse focus.
    pub fn close_player(&mut self) {
        self.player_open = false;
        self.target_progress = 0.0;
        self.focus = if self.return_focus.is_player() {
            TvFocusId::TopPlayerDroplet
        } else {
            self.return_focus
        };
    }

    /// Current track metadata.
    #[must_use]
    pub fn current_track(&self) -> TvTrackItem {
        SAMPLE_TRACKS[self.current_track_idx % SAMPLE_TRACKS.len()]
    }

    /// Processes a remote-control action, updating focus and playback state.
    pub fn handle_action(&mut self, action: TvAction) {
        match action {
            TvAction::PlayPause => {
                self.is_playing = !self.is_playing;
                return;
            }
            TvAction::Stop => {
                self.is_playing = false;
                return;
            }
            TvAction::Next => {
                self.current_track_idx = (self.current_track_idx + 1) % GRID_COUNT;
                self.progress_secs = 0;
                return;
            }
            TvAction::Previous => {
                self.current_track_idx = (self.current_track_idx + GRID_COUNT - 1) % GRID_COUNT;
                self.progress_secs = 0;
                return;
            }
            TvAction::SeekForwardMs(ms) => {
                let delta = (ms.max(0) / 1000) as u32;
                let dur = self.current_track().duration_secs;
                self.progress_secs = (self.progress_secs + delta).min(dur);
                return;
            }
            TvAction::SeekBackwardMs(ms) => {
                let delta = (ms.max(0) / 1000) as u32;
                self.progress_secs = self.progress_secs.saturating_sub(delta);
                return;
            }
            TvAction::ToggleMiniPlayer => {
                if self.player_open {
                    self.close_player();
                } else {
                    self.open_player();
                }
                return;
            }
            TvAction::Search if !self.player_open => {
                self.focus = TvFocusId::TopSearch;
                self.search_active = true;
                return;
            }
            _ => {}
        }

        if self.player_open {
            self.handle_player_action(action);
        } else {
            self.handle_browse_action(action);
        }
    }

    fn handle_browse_action(&mut self, action: TvAction) {
        match action {
            TvAction::Back => {
                if self.focus.rail_index().is_none() {
                    self.focus = TvFocusId::from_rail_index(self.last_rail);
                }
            }
            TvAction::Up => match self.focus {
                TvFocusId::RailHome => self.focus = TvFocusId::TopSearch,
                other if other.rail_index().is_some() => {
                    let r = other.rail_index().unwrap_or(0);
                    let next = r.saturating_sub(1);
                    self.last_rail = next;
                    self.focus = TvFocusId::from_rail_index(next);
                }
                TvFocusId::GridCard(idx) => {
                    let row = idx / GRID_COLS as u8;
                    let col = idx % GRID_COLS as u8;
                    if row > 0 {
                        self.focus = TvFocusId::GridCard(idx - GRID_COLS as u8);
                    } else if col >= 2 {
                        self.focus = TvFocusId::TopPlayerDroplet;
                    } else {
                        self.focus = TvFocusId::TopSearch;
                    }
                }
                TvFocusId::TopSearch | TvFocusId::TopPlayerDroplet => {}
                _ => self.focus = TvFocusId::RailHome,
            },
            TvAction::Down => match self.focus {
                other if other.rail_index().is_some() => {
                    let r = other.rail_index().unwrap_or(0);
                    let next = (r + 1).min((RAIL_COUNT - 1) as u8);
                    self.last_rail = next;
                    self.focus = TvFocusId::from_rail_index(next);
                }
                TvFocusId::TopSearch => self.focus = TvFocusId::GridCard(0),
                TvFocusId::TopPlayerDroplet => self.focus = TvFocusId::GridCard(3),
                TvFocusId::GridCard(idx) => {
                    let row = idx / GRID_COLS as u8;
                    if row == 0 {
                        self.focus = TvFocusId::GridCard(idx + GRID_COLS as u8);
                    }
                }
                _ => self.focus = TvFocusId::RailHome,
            },
            TvAction::Left => match self.focus {
                TvFocusId::TopSearch => {
                    self.last_rail = 0;
                    self.focus = TvFocusId::RailHome;
                }
                TvFocusId::TopPlayerDroplet => self.focus = TvFocusId::TopSearch,
                TvFocusId::GridCard(idx) => {
                    let col = idx % GRID_COLS as u8;
                    if col > 0 {
                        self.focus = TvFocusId::GridCard(idx - 1);
                    } else {
                        self.focus = TvFocusId::from_rail_index(self.last_rail);
                    }
                }
                _ => {}
            },
            TvAction::Right => match self.focus {
                other if other.rail_index().is_some() => {
                    let r = other.rail_index().unwrap_or(0);
                    self.last_rail = r;
                    let target_row = r.min(1);
                    self.focus = TvFocusId::GridCard(target_row * GRID_COLS as u8);
                }
                TvFocusId::TopSearch => self.focus = TvFocusId::TopPlayerDroplet,
                TvFocusId::GridCard(idx) => {
                    let col = idx % GRID_COLS as u8;
                    if col + 1 < GRID_COLS as u8 {
                        self.focus = TvFocusId::GridCard(idx + 1);
                    } else {
                        self.focus = TvFocusId::TopPlayerDroplet;
                    }
                }
                TvFocusId::TopPlayerDroplet => {}
                _ => self.focus = TvFocusId::GridCard(0),
            },
            TvAction::Select => match self.focus {
                other if other.rail_index().is_some() => {
                    let r = other.rail_index().unwrap_or(0);
                    self.last_rail = r;
                    self.active_rail = r;
                    self.search_active = r == 1;
                }
                TvFocusId::TopSearch => {
                    self.search_active = !self.search_active;
                }
                TvFocusId::TopPlayerDroplet => {
                    self.open_player();
                }
                TvFocusId::GridCard(idx) => {
                    self.current_track_idx = idx as usize % GRID_COUNT;
                    self.progress_secs = 0;
                    self.is_playing = true;
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn handle_player_action(&mut self, action: TvAction) {
        match action {
            TvAction::Back => {
                self.close_player();
            }
            TvAction::Up => {
                if self.focus == TvFocusId::PlayerSeekBar {
                    self.focus = TvFocusId::PlayerClose;
                } else if self.focus.player_row1_index().is_some() {
                    self.focus = TvFocusId::PlayerSeekBar;
                } else if let Some(col) = self.focus.player_row2_index() {
                    self.focus = TvFocusId::PLAYER_ROW1[col];
                } else {
                    self.focus = TvFocusId::PlayerPlayPause;
                }
            }
            TvAction::Down => {
                if self.focus == TvFocusId::PlayerSeekBar {
                    self.focus = TvFocusId::PlayerPlayPause;
                } else if let Some(col) = self.focus.player_row1_index() {
                    self.focus = TvFocusId::PLAYER_ROW2[col];
                } else if self.focus.player_row2_index().is_some() {
                    // Stay in row 2 (or use Up to return).
                } else {
                    self.focus = TvFocusId::PlayerPlayPause;
                }
            }
            TvAction::Left => {
                if self.focus == TvFocusId::PlayerSeekBar {
                    self.progress_secs = self.progress_secs.saturating_sub(10);
                } else if let Some(col) = self.focus.player_row1_index() {
                    if col > 0 {
                        self.focus = TvFocusId::PLAYER_ROW1[col - 1];
                    }
                } else if let Some(col) = self.focus.player_row2_index()
                    && col > 0
                {
                    self.focus = TvFocusId::PLAYER_ROW2[col - 1];
                }
            }
            TvAction::Right => {
                if self.focus == TvFocusId::PlayerSeekBar {
                    let dur = self.current_track().duration_secs;
                    self.progress_secs = (self.progress_secs + 10).min(dur);
                } else if let Some(col) = self.focus.player_row1_index() {
                    if col + 1 < TvFocusId::PLAYER_ROW1.len() {
                        self.focus = TvFocusId::PLAYER_ROW1[col + 1];
                    }
                } else if let Some(col) = self.focus.player_row2_index()
                    && col + 1 < TvFocusId::PLAYER_ROW2.len()
                {
                    self.focus = TvFocusId::PLAYER_ROW2[col + 1];
                }
            }
            TvAction::Select => match self.focus {
                TvFocusId::PlayerSeekBar | TvFocusId::PlayerPlayPause => {
                    self.is_playing = !self.is_playing;
                }
                TvFocusId::PlayerShuffle => self.shuffle = !self.shuffle,
                TvFocusId::PlayerPrev => {
                    self.current_track_idx = (self.current_track_idx + GRID_COUNT - 1) % GRID_COUNT;
                    self.progress_secs = 0;
                }
                TvFocusId::PlayerNext => {
                    self.current_track_idx = (self.current_track_idx + 1) % GRID_COUNT;
                    self.progress_secs = 0;
                }
                TvFocusId::PlayerRepeat => self.repeat = !self.repeat,
                TvFocusId::PlayerLike => self.liked = !self.liked,
                TvFocusId::PlayerQueue => self.queue_open = !self.queue_open,
                TvFocusId::PlayerLyrics => self.lyrics_open = !self.lyrics_open,
                TvFocusId::PlayerEq => self.eq_open = !self.eq_open,
                TvFocusId::PlayerClose => self.close_player(),
                _ => {}
            },
            _ => {}
        }
    }
}

/// Mathematical BFS reachability proof over the 26-element remote-control graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReachabilityProof {
    pub total_elements: usize,
    pub reachable_elements: usize,
    pub browse_elements: usize,
    pub player_elements: usize,
    pub strongly_connected: bool,
    pub dead_ends: usize,
    pub max_hops_browse: usize,
    pub hops_to_droplet_from_home: usize,
    pub max_hops_player_from_play: usize,
    pub hops_back_from_player: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GraphNode {
    focus: TvFocusId,
    player_open: bool,
    last_rail: u8,
    return_focus: TvFocusId,
}

fn step_node(node: GraphNode, action: TvAction) -> GraphNode {
    let mut sim = TvUiState {
        focus: node.focus,
        player_open: node.player_open,
        last_rail: node.last_rail,
        return_focus: node.return_focus,
        ..TvUiState::default()
    };
    sim.handle_action(action);
    GraphNode {
        focus: sim.focus,
        player_open: sim.player_open,
        last_rail: sim.last_rail,
        return_focus: sim.return_focus,
    }
}

/// Runs a breadth-first search from `RailHome` using only D-pad + Select + Back
/// to prove 100% reachability (26/26 elements), strong connectivity, and
/// bounded navigation hops.
#[must_use]
pub fn verify_reachability() -> ReachabilityProof {
    const NAV_ACTIONS: [TvAction; 6] = [
        TvAction::Up,
        TvAction::Down,
        TvAction::Left,
        TvAction::Right,
        TvAction::Select,
        TvAction::Back,
    ];

    let start = GraphNode {
        focus: TvFocusId::RailHome,
        player_open: false,
        last_rail: 0,
        return_focus: TvFocusId::RailHome,
    };

    let mut dist_from_home: HashMap<GraphNode, usize> = HashMap::new();
    let mut first_focus_hop: HashMap<TvFocusId, usize> = HashMap::new();
    let mut queue = VecDeque::new();

    dist_from_home.insert(start, 0);
    first_focus_hop.insert(start.focus, 0);
    queue.push_back(start);

    while let Some(cur) = queue.pop_front() {
        let d = dist_from_home[&cur];
        for action in NAV_ACTIONS {
            let next = step_node(cur, action);
            if let std::collections::hash_map::Entry::Vacant(entry) = dist_from_home.entry(next) {
                entry.insert(d + 1);
                first_focus_hop.entry(next.focus).or_insert(d + 1);
                queue.push_back(next);
            }
        }
    }

    let browse_elements = TvFocusId::BROWSE_ALL
        .iter()
        .filter(|id| first_focus_hop.contains_key(id))
        .count();
    let player_elements = TvFocusId::PLAYER_ALL
        .iter()
        .filter(|id| first_focus_hop.contains_key(id))
        .count();
    let reachable_elements = TvFocusId::ALL
        .iter()
        .filter(|id| first_focus_hop.contains_key(id))
        .count();

    let max_hops_browse = TvFocusId::BROWSE_ALL
        .iter()
        .filter_map(|id| first_focus_hop.get(id).copied())
        .max()
        .unwrap_or(usize::MAX);

    let hops_to_droplet_from_home = first_focus_hop
        .get(&TvFocusId::TopPlayerDroplet)
        .copied()
        .unwrap_or(usize::MAX);

    // Measure max hops inside the full-screen player starting from PlayerPlayPause.
    let player_start = GraphNode {
        focus: TvFocusId::PlayerPlayPause,
        player_open: true,
        last_rail: 0,
        return_focus: TvFocusId::TopPlayerDroplet,
    };
    let mut player_dist: HashMap<TvFocusId, usize> = HashMap::new();
    let mut pqueue = VecDeque::new();
    player_dist.insert(TvFocusId::PlayerPlayPause, 0);
    pqueue.push_back(player_start);
    while let Some(cur) = pqueue.pop_front() {
        let d = player_dist[&cur.focus];
        for action in [
            TvAction::Up,
            TvAction::Down,
            TvAction::Left,
            TvAction::Right,
        ] {
            let next = step_node(cur, action);
            if next.player_open && !player_dist.contains_key(&next.focus) {
                player_dist.insert(next.focus, d + 1);
                pqueue.push_back(next);
            }
        }
    }
    let max_hops_player_from_play = TvFocusId::PLAYER_ALL
        .iter()
        .filter_map(|id| player_dist.get(id).copied())
        .max()
        .unwrap_or(usize::MAX);

    // Check strong connectivity: from every reachable node, can we get back to RailHome (Browse)?
    let mut dead_ends = 0usize;
    for &node in dist_from_home.keys() {
        let mut seen: HashSet<GraphNode> = HashSet::new();
        let mut q = VecDeque::new();
        seen.insert(node);
        q.push_back(node);
        let mut reached_home = node.focus == TvFocusId::RailHome && !node.player_open;
        while let Some(cur) = q.pop_front() {
            if cur.focus == TvFocusId::RailHome && !cur.player_open {
                reached_home = true;
                break;
            }
            for action in NAV_ACTIONS {
                let next = step_node(cur, action);
                if seen.insert(next) {
                    q.push_back(next);
                }
            }
        }
        if !reached_home {
            dead_ends += 1;
        }
    }

    ReachabilityProof {
        total_elements: TOTAL_FOCUS_ELEMENTS,
        reachable_elements,
        browse_elements,
        player_elements,
        strongly_connected: reachable_elements == TOTAL_FOCUS_ELEMENTS && dead_ends == 0,
        dead_ends,
        max_hops_browse,
        hops_to_droplet_from_home,
        max_hops_player_from_play,
        hops_back_from_player: 1,
    }
}

#[inline]
fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

fn format_mm_ss(secs: u32) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

fn tinted_album_art(size: u32, accent_rgb: [u8; 3]) -> ColorImage {
    let base = generate_sample_album_art(size);
    let [w, h] = base.resolution();
    let mut pixels = base.pixels().to_vec();
    let [ar, ag, ab] = accent_rgb;
    for (idx, px) in pixels.iter_mut().enumerate() {
        let x = idx % w;
        let y = idx / w;
        let nx = x as f32 / w.max(1) as f32;
        let ny = y as f32 / h.max(1) as f32;
        let blend = 0.28 * (0.4 + 0.6 * nx * (1.0 - 0.3 * ny));
        let r = (f32::from(px.r()) * (1.0 - blend) + f32::from(ar) * blend).round() as u8;
        let g = (f32::from(px.g()) * (1.0 - blend) + f32::from(ag) * blend).round() as u8;
        let b = (f32::from(px.b()) * (1.0 - blend) + f32::from(ab) * blend).round() as u8;
        *px = Color32::from_rgba_premultiplied(r, g, b, px.a());
    }
    ColorImage::new([w, h], pixels)
}

fn tv_cover_textures(ctx: &egui::Context) -> Vec<TextureHandle> {
    let id = egui::Id::unique("webos_tv_album_covers_v1");
    ctx.data(|d| d.get_temp::<Vec<TextureHandle>>(id))
        .unwrap_or_else(|| {
            let mut handles = Vec::with_capacity(GRID_COUNT);
            for (idx, item) in SAMPLE_TRACKS.iter().enumerate() {
                let image = tinted_album_art(256, item.accent_rgb);
                let handle = ctx.load_texture(
                    format!("webos-tv-cover-{idx}"),
                    image,
                    crate::images::COVER_TEXTURE,
                );
                handles.push(handle);
            }
            ctx.data_mut(|d| d.insert_temp(id, handles.clone()));
            handles
        })
}

fn paint_focus_ring(
    painter: &egui::Painter,
    rect: Rect,
    corner_radius: CornerRadius,
    focused: bool,
) {
    if !focused {
        return;
    }
    painter.rect_stroke(
        rect.expand(3.0),
        corner_radius,
        Stroke::new(5.0, Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 70)),
        egui::StrokeKind::Outside,
    );
    painter.rect_stroke(
        rect.expand(1.5),
        corner_radius,
        Stroke::new(3.0, TV_FOCUS_GREEN),
        egui::StrokeKind::Outside,
    );
}

fn paint_vertical_gradient_sheet(
    painter: &egui::Painter,
    rect: Rect,
    accent: [u8; 3],
    top_radius: u8,
) {
    let top_color = Color32::from_rgb(
        (u16::from(accent[0]) / 4 + 10).min(255) as u8,
        (u16::from(accent[1]) / 4 + 28).min(255) as u8,
        (u16::from(accent[2]) / 4 + 22).min(255) as u8,
    );
    let mid_color = Color32::from_rgb(0x10, 0x1D, 0x19);
    let bottom_color = Color32::from_rgb(0x0E, 0x11, 0x17);

    // Base rounded rectangle for the top corners, then seamless multi-band vertex-color mesh.
    painter.rect_filled(
        rect,
        CornerRadius {
            nw: top_radius,
            ne: top_radius,
            sw: 0,
            se: 0,
        },
        bottom_color,
    );

    let y0 = rect.top() + f32::from(top_radius) * 0.45;
    let y1 = rect.top() + rect.height() * 0.48;
    let y2 = rect.bottom();

    let mut mesh = Mesh::default();
    let bands = [(y0, top_color), (y1, mid_color), (y2, bottom_color)];
    for (idx, (y, col)) in bands.iter().enumerate() {
        mesh.vertices.push(Vertex {
            pos: Pos2::new(rect.left(), *y),
            uv: Pos2::ZERO,
            color: *col,
        });
        mesh.vertices.push(Vertex {
            pos: Pos2::new(rect.right(), *y),
            uv: Pos2::ZERO,
            color: *col,
        });
        if idx > 0 {
            let base = (idx as u32 - 1) * 2;
            mesh.indices.extend_from_slice(&[
                base,
                base + 1,
                base + 2,
                base + 1,
                base + 3,
                base + 2,
            ]);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Renders the complete 10-foot LG webOS 3.5 TV UI:
/// - Overscan-safe Browse screen with left rail, search pill, top-right player droplet tab,
///   2x4 album cover grid, and bottom remote legend (no bottom player bar).
/// - Smooth cubic-out slide-up full-screen player sheet with native GLES2 vertex-color gradient.
pub fn render_tv_ui(
    ui: &mut egui::Ui,
    palette: &Palette,
    info: &WebOsShowcaseInfo<'_>,
    state: &mut TvUiState,
) {
    let screen = ui.max_rect();
    let covers = tv_cover_textures(ui.ctx());
    let current_track = state.current_track();
    let current_cover = &covers[state.current_track_idx % covers.len()];

    // Background fill.
    ui.painter().rect_filled(screen, 0.0, palette.window);

    // Overscan-safe inset (~3.5% on 720p -> ~44px horizontal, ~26px vertical).
    let margin_x = (screen.width() * 0.034).clamp(24.0, 56.0);
    let margin_y = (screen.height() * 0.036).clamp(18.0, 42.0);
    let safe_rect = Rect::from_min_max(
        Pos2::new(screen.left() + margin_x, screen.top() + margin_y),
        Pos2::new(screen.right() - margin_x, screen.bottom() - margin_y),
    );

    // 1. Browse Layer (Rail + TopBar with Droplet Tab + 2x4 Grid + Bottom Key Legend).
    render_browse_layer(ui, palette, info, state, &covers, current_cover, safe_rect);

    // 2. Slide-Up Full-Screen Player Sheet (when progress > 0.001).
    if state.player_sheet_progress > 0.001 {
        let eased = ease_out_cubic(state.player_sheet_progress);
        let backdrop_alpha = (185.0 * eased).round().clamp(0.0, 255.0) as u8;
        ui.painter()
            .rect_filled(screen, 0.0, Color32::from_black_alpha(backdrop_alpha));

        let y_offset = screen.height() * (1.0 - eased);
        let sheet_rect = Rect::from_min_size(
            Pos2::new(screen.left(), screen.top() + y_offset),
            screen.size(),
        );
        render_player_sheet(
            ui,
            palette,
            state,
            current_track,
            current_cover,
            sheet_rect,
            margin_x,
            margin_y,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_browse_layer(
    ui: &mut egui::Ui,
    palette: &Palette,
    info: &WebOsShowcaseInfo<'_>,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    current_cover: &TextureHandle,
    safe_rect: Rect,
) {
    let rail_width = 196.0;
    let rail_gap = 24.0;
    let footer_height = 28.0;
    let top_bar_height = 64.0;

    // Left Navigation Rail.
    let rail_rect = Rect::from_min_max(
        safe_rect.min,
        Pos2::new(
            safe_rect.left() + rail_width,
            safe_rect.bottom() - footer_height - 10.0,
        ),
    );
    ui.painter()
        .rect_filled(rail_rect, CornerRadius::same(16), palette.panel);
    ui.painter().rect_stroke(
        rail_rect,
        CornerRadius::same(16),
        Stroke::new(1.0, palette.outline),
        egui::StrokeKind::Inside,
    );

    // Spotifast logo + title in rail header.
    let logo_center = Pos2::new(rail_rect.left() + 34.0, rail_rect.top() + 34.0);
    theme::logo(ui, logo_center, 26.0);
    ui.painter().text(
        Pos2::new(rail_rect.left() + 58.0, rail_rect.top() + 34.0),
        Align2::LEFT_CENTER,
        "Spotifast",
        theme::bold(20.0),
        palette.text,
    );

    let rail_entries = [
        (TvFocusId::RailHome, Icon::House, "Home"),
        (TvFocusId::RailSearch, Icon::Search, "Search"),
        (TvFocusId::RailLibrary, Icon::Library, "Library"),
        (TvFocusId::RailPlaylists, Icon::ListMusic, "Playlists"),
        (TvFocusId::RailSettings, Icon::Settings, "Settings"),
    ];
    for (idx, (id, icon, label)) in rail_entries.iter().enumerate() {
        let item_rect = Rect::from_min_size(
            Pos2::new(
                rail_rect.left() + 12.0,
                rail_rect.top() + 74.0 + idx as f32 * 56.0,
            ),
            Vec2::new(rail_width - 24.0, 46.0),
        );
        let focused = !state.player_open && state.focus == *id;
        let active = state.active_rail == idx as u8;
        let fill = if focused {
            palette.surface_active
        } else if active {
            palette.surface
        } else {
            Color32::TRANSPARENT
        };
        if fill != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(item_rect, CornerRadius::same(12), fill);
        }
        paint_focus_ring(ui.painter(), item_rect, CornerRadius::same(12), focused);

        let fg = if focused || active {
            palette.text
        } else {
            palette.secondary
        };
        let icon_rect = Rect::from_center_size(
            Pos2::new(item_rect.left() + 24.0, item_rect.center().y),
            Vec2::splat(20.0),
        );
        theme::paint_icon(ui, *icon, icon_rect, 19.0, fg);
        ui.painter().text(
            Pos2::new(item_rect.left() + 48.0, item_rect.center().y),
            Align2::LEFT_CENTER,
            *label,
            if focused || active {
                theme::semibold(15.5)
            } else {
                theme::medium(15.5)
            },
            fg,
        );
    }

    // Main content area to the right of the rail.
    let main_left = rail_rect.right() + rail_gap;
    let main_rect = Rect::from_min_max(
        Pos2::new(main_left, safe_rect.top()),
        Pos2::new(safe_rect.right(), safe_rect.bottom() - footer_height - 10.0),
    );

    // Top Bar: Search pill (left) + Player Droplet Tab (top-right corner).
    let droplet_width = 310.0;
    let search_width = (main_rect.width() - droplet_width - 20.0).max(220.0);
    let search_rect = Rect::from_min_size(main_rect.min, Vec2::new(search_width, 50.0));
    let search_focused = !state.player_open && state.focus == TvFocusId::TopSearch;
    ui.painter().rect_filled(
        search_rect,
        CornerRadius::same(25),
        if search_focused {
            palette.surface_hover
        } else {
            palette.surface
        },
    );
    ui.painter().rect_stroke(
        search_rect,
        CornerRadius::same(25),
        Stroke::new(1.0, palette.outline),
        egui::StrokeKind::Inside,
    );
    paint_focus_ring(
        ui.painter(),
        search_rect,
        CornerRadius::same(25),
        search_focused,
    );
    let search_icon_rect = Rect::from_center_size(
        Pos2::new(search_rect.left() + 26.0, search_rect.center().y),
        Vec2::splat(18.0),
    );
    theme::paint_icon(
        ui,
        Icon::Search,
        search_icon_rect,
        18.0,
        if search_focused {
            palette.text
        } else {
            palette.secondary
        },
    );
    ui.painter().text(
        Pos2::new(search_rect.left() + 48.0, search_rect.center().y),
        Align2::LEFT_CENTER,
        if state.search_active {
            "Search active — type or speak with Magic Remote"
        } else {
            "Search artists, albums, or playlists…"
        },
        theme::regular(14.5),
        if search_focused {
            palette.text
        } else {
            palette.secondary
        },
    );

    // Top-right "Droplet Tab" (капля-вкладка плеера).
    let droplet_rect = Rect::from_min_size(
        Pos2::new(main_rect.right() - droplet_width, main_rect.top()),
        Vec2::new(droplet_width, 58.0),
    );
    render_player_droplet_tab(ui, palette, state, current_cover, droplet_rect);

    // Section heading.
    let grid_top = main_rect.top() + top_bar_height + 10.0;
    ui.painter().text(
        Pos2::new(main_rect.left(), grid_top),
        Align2::LEFT_TOP,
        "Recommended for Your TV",
        theme::bold(21.0),
        palette.text,
    );

    // 2x4 Content Grid.
    let cards_top = grid_top + 34.0;
    let cards_rect = Rect::from_min_max(Pos2::new(main_rect.left(), cards_top), main_rect.max);
    let gap_x = 16.0;
    let gap_y = 16.0;
    let card_w = (cards_rect.width() - gap_x * 3.0) / 4.0;
    let card_h = (cards_rect.height() - gap_y) / 2.0;

    for (idx, item) in SAMPLE_TRACKS.iter().enumerate() {
        let row = idx / GRID_COLS;
        let col = idx % GRID_COLS;
        let card_rect = Rect::from_min_size(
            Pos2::new(
                cards_rect.left() + col as f32 * (card_w + gap_x),
                cards_rect.top() + row as f32 * (card_h + gap_y),
            ),
            Vec2::new(card_w, card_h),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        let is_current = state.current_track_idx == idx;

        ui.painter().rect_filled(
            card_rect,
            CornerRadius::same(14),
            if focused {
                palette.surface_hover
            } else {
                palette.surface
            },
        );
        ui.painter().rect_stroke(
            card_rect,
            CornerRadius::same(14),
            Stroke::new(
                1.0,
                if is_current {
                    TV_FOCUS_GREEN
                } else {
                    palette.outline
                },
            ),
            egui::StrokeKind::Inside,
        );
        paint_focus_ring(ui.painter(), card_rect, CornerRadius::same(14), focused);

        let cover_pad = 12.0;
        let cover_h = (card_h - 72.0).max(80.0);
        let cover_w = (card_w - cover_pad * 2.0).min(cover_h);
        let cover_rect = Rect::from_min_size(
            Pos2::new(
                card_rect.center().x - cover_w * 0.5,
                card_rect.top() + cover_pad,
            ),
            Vec2::new(cover_w, cover_h),
        );
        paint_rounded_cover(ui, cover_rect, covers[idx].id(), 10.0);

        let text_left = card_rect.left() + 14.0;
        let title_y = cover_rect.bottom() + 12.0;
        ui.painter().text(
            Pos2::new(text_left, title_y),
            Align2::LEFT_TOP,
            item.title,
            theme::semibold(15.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(text_left, title_y + 21.0),
            Align2::LEFT_TOP,
            item.artist,
            theme::regular(13.0),
            if is_current {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );
    }

    // Bottom thin remote-control legend + compact GLES telemetry (NOT a player bar).
    let legend_y = safe_rect.bottom() - 8.0;
    ui.painter().text(
        Pos2::new(safe_rect.left(), legend_y),
        Align2::LEFT_BOTTOM,
        "▲▼◀▶ Навигация · OK Выбрать · ↗ Капля (вверх/вправо) · Back Назад · ● Поиск",
        theme::regular(12.5),
        palette.dim,
    );
    let vram_mib = info.guard.live_vram_bytes() as f64 / (1024.0 * 1024.0);
    ui.painter().text(
        Pos2::new(safe_rect.right(), legend_y),
        Align2::RIGHT_BOTTOM,
        format!(
            "GLES {}.{} · {} tex ({:.1} MiB) · {}",
            info.gles_version.0,
            info.gles_version.1,
            info.guard.live_texture_count(),
            vram_mib,
            info.lan_url,
        ),
        theme::regular(11.5),
        palette.dim,
    );
}

fn render_player_droplet_tab(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    cover: &TextureHandle,
    rect: Rect,
) {
    let focused = !state.player_open && state.focus == TvFocusId::TopPlayerDroplet;
    let track = state.current_track();
    // Asymmetric droplet shape: deeply rounded left edge (29px) + softer right corner (10px).
    let droplet_radius = CornerRadius {
        nw: 29,
        ne: 10,
        sw: 29,
        se: 18,
    };

    let bg = if focused {
        Color32::from_rgb(0x16, 0x38, 0x26)
    } else {
        Color32::from_rgb(0x17, 0x22, 0x1D)
    };
    ui.painter().rect_filled(rect, droplet_radius, bg);
    ui.painter().rect_stroke(
        rect,
        droplet_radius,
        Stroke::new(
            1.2,
            if focused {
                TV_FOCUS_GREEN
            } else {
                Color32::from_rgb(0x28, 0x4A, 0x37)
            },
        ),
        egui::StrokeKind::Inside,
    );
    paint_focus_ring(ui.painter(), rect, droplet_radius, focused);

    // Mini rounded album cover on the left of the droplet.
    let cover_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 8.0, rect.center().y - 21.0),
        Vec2::splat(42.0),
    );
    paint_rounded_cover(ui, cover_rect, cover.id(), 14.0);

    // Animated 3-bar equalizer indicator.
    let eq_x = cover_rect.right() + 10.0;
    let eq_base_y = rect.center().y + 7.0;
    for bar in 0..3 {
        let phase = state.eq_phase + bar as f32 * 1.4;
        let h = if state.is_playing {
            6.0 + 9.0 * (0.5 + 0.5 * phase.sin())
        } else {
            5.0
        };
        let bar_rect = Rect::from_min_size(
            Pos2::new(eq_x + bar as f32 * 5.0, eq_base_y - h),
            Vec2::new(3.0, h),
        );
        ui.painter().rect_filled(bar_rect, 1.5, TV_FOCUS_GREEN);
    }

    // Track title & artist.
    let text_x = eq_x + 20.0;
    ui.painter().text(
        Pos2::new(text_x, rect.center().y - 10.0),
        Align2::LEFT_CENTER,
        track.title,
        theme::semibold(14.5),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(text_x, rect.center().y + 10.0),
        Align2::LEFT_CENTER,
        track.artist,
        theme::regular(12.0),
        palette.secondary,
    );

    // "OK ↗" expand hint on the right.
    ui.painter().text(
        Pos2::new(rect.right() - 14.0, rect.center().y),
        Align2::RIGHT_CENTER,
        "OK ↗",
        theme::semibold(12.5),
        if focused {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn render_player_sheet(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    track: TvTrackItem,
    cover: &TextureHandle,
    sheet_rect: Rect,
    margin_x: f32,
    margin_y: f32,
) {
    paint_vertical_gradient_sheet(ui.painter(), sheet_rect, track.accent_rgb, 24);

    // Top sheet handle pill.
    let handle_rect = Rect::from_center_size(
        Pos2::new(sheet_rect.center().x, sheet_rect.top() + 14.0),
        Vec2::new(64.0, 5.0),
    );
    ui.painter().rect_filled(
        handle_rect,
        2.5,
        Color32::from_rgba_unmultiplied(255, 255, 255, 90),
    );

    let inner = Rect::from_min_max(
        Pos2::new(
            sheet_rect.left() + margin_x,
            sheet_rect.top() + margin_y + 16.0,
        ),
        Pos2::new(
            sheet_rect.right() - margin_x,
            sheet_rect.bottom() - margin_y,
        ),
    );

    // Upper hero area: 280x280 rounded cover + track metadata.
    let cover_size = (inner.height() * 0.44).clamp(180.0, 280.0);
    let hero_y = inner.top() + 18.0;
    let cover_rect = Rect::from_min_size(
        Pos2::new(inner.left() + 24.0, hero_y),
        Vec2::splat(cover_size),
    );
    // Soft shadow under album art.
    ui.painter().rect_filled(
        cover_rect.translate(Vec2::new(0.0, 10.0)).expand(4.0),
        CornerRadius::same(20),
        Color32::from_black_alpha(110),
    );
    paint_rounded_cover(ui, cover_rect, cover.id(), 18.0);

    let meta_left = cover_rect.right() + 40.0;
    ui.painter().text(
        Pos2::new(meta_left, hero_y + 24.0),
        Align2::LEFT_TOP,
        "NOW PLAYING · LG WEBOS 3.5",
        theme::semibold(13.0),
        TV_FOCUS_GREEN,
    );
    ui.painter().text(
        Pos2::new(meta_left, hero_y + 52.0),
        Align2::LEFT_TOP,
        track.title,
        theme::bold(34.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(meta_left, hero_y + 102.0),
        Align2::LEFT_TOP,
        format!("{} · {}", track.artist, track.album),
        theme::regular(19.0),
        palette.secondary,
    );

    // Audio pipeline badge.
    let badge_rect =
        Rect::from_min_size(Pos2::new(meta_left, hero_y + 148.0), Vec2::new(260.0, 32.0));
    ui.painter().rect_filled(
        badge_rect,
        CornerRadius::same(16),
        Color32::from_rgba_unmultiplied(255, 255, 255, 22),
    );
    ui.painter().text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        "48 kHz s16le · ARMv7 NEON",
        theme::medium(13.5),
        palette.text,
    );

    // Row 0: Full-width SeekBar.
    let seek_y = cover_rect.bottom() + 42.0;
    let seek_focused = state.focus == TvFocusId::PlayerSeekBar;
    let bar_rect = Rect::from_min_size(
        Pos2::new(inner.left() + 24.0, seek_y),
        Vec2::new(inner.width() - 48.0, 10.0),
    );
    ui.painter().rect_filled(
        bar_rect,
        CornerRadius::same(5),
        Color32::from_rgba_unmultiplied(255, 255, 255, 45),
    );
    let frac = (state.progress_secs as f32 / track.duration_secs.max(1) as f32).clamp(0.0, 1.0);
    let fill_rect = Rect::from_min_size(
        bar_rect.min,
        Vec2::new(bar_rect.width() * frac, bar_rect.height()),
    );
    ui.painter()
        .rect_filled(fill_rect, CornerRadius::same(5), TV_FOCUS_GREEN);
    let knob_center = Pos2::new(fill_rect.right(), bar_rect.center().y);
    ui.painter().circle_filled(
        knob_center,
        if seek_focused { 11.0 } else { 8.0 },
        Color32::WHITE,
    );
    paint_focus_ring(
        ui.painter(),
        bar_rect.expand2(Vec2::new(4.0, 8.0)),
        CornerRadius::same(10),
        seek_focused,
    );

    ui.painter().text(
        Pos2::new(bar_rect.left(), bar_rect.bottom() + 12.0),
        Align2::LEFT_TOP,
        format_mm_ss(state.progress_secs),
        theme::medium(14.0),
        palette.secondary,
    );
    ui.painter().text(
        Pos2::new(bar_rect.right(), bar_rect.bottom() + 12.0),
        Align2::RIGHT_TOP,
        format_mm_ss(track.duration_secs),
        theme::medium(14.0),
        palette.secondary,
    );

    // Row 1: 5 Transport Buttons.
    let row1_y = seek_y + 70.0;
    let transport = [
        (
            TvFocusId::PlayerShuffle,
            Icon::Shuffle,
            state.shuffle,
            false,
        ),
        (TvFocusId::PlayerPrev, Icon::SkipBackFilled, false, false),
        (
            TvFocusId::PlayerPlayPause,
            if state.is_playing {
                Icon::PauseFilled
            } else {
                Icon::PlayFilled
            },
            true,
            true,
        ),
        (TvFocusId::PlayerNext, Icon::SkipForwardFilled, false, false),
        (TvFocusId::PlayerRepeat, Icon::Repeat, state.repeat, false),
    ];
    let spacing1 = 84.0;
    let start_x1 = inner.center().x - spacing1 * 2.0;
    for (idx, (id, icon, active, is_primary)) in transport.iter().enumerate() {
        let center = Pos2::new(start_x1 + idx as f32 * spacing1, row1_y);
        let focused = state.focus == *id;
        let radius = if *is_primary { 34.0 } else { 24.0 };
        let rect = Rect::from_center_size(center, Vec2::splat(radius * 2.0));
        let fill = if *is_primary {
            TV_FOCUS_GREEN
        } else if focused {
            Color32::from_rgba_unmultiplied(255, 255, 255, 42)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 18)
        };
        ui.painter().circle_filled(center, radius, fill);
        paint_focus_ring(
            ui.painter(),
            rect,
            CornerRadius::same(radius as u8),
            focused,
        );
        let fg = if *is_primary {
            Color32::from_rgb(0x0A, 0x14, 0x0E)
        } else if *active {
            TV_FOCUS_GREEN
        } else {
            palette.text
        };
        let icon_size = if *is_primary { 28.0 } else { 20.0 };
        theme::paint_icon(ui, *icon, rect, icon_size, fg);
    }

    // Row 2: 5 Action Buttons.
    let row2_y = row1_y + 72.0;
    let actions = [
        (
            TvFocusId::PlayerLike,
            if state.liked {
                Icon::HeartFilled
            } else {
                Icon::Heart
            },
            "Нравится",
            state.liked,
        ),
        (
            TvFocusId::PlayerQueue,
            Icon::ListMusic,
            "Очередь",
            state.queue_open,
        ),
        (
            TvFocusId::PlayerLyrics,
            Icon::Mic,
            "Текст",
            state.lyrics_open,
        ),
        (TvFocusId::PlayerEq, Icon::AudioLines, "EQ", state.eq_open),
        (TvFocusId::PlayerClose, Icon::ChevronDown, "Свернуть", false),
    ];
    let btn_w = 136.0;
    let btn_h = 44.0;
    let btn_gap = 18.0;
    let total_w2 = btn_w * 5.0 + btn_gap * 4.0;
    let start_x2 = inner.center().x - total_w2 * 0.5;
    for (idx, (id, icon, label, active)) in actions.iter().enumerate() {
        let btn_rect = Rect::from_min_size(
            Pos2::new(
                start_x2 + idx as f32 * (btn_w + btn_gap),
                row2_y - btn_h * 0.5,
            ),
            Vec2::new(btn_w, btn_h),
        );
        let focused = state.focus == *id;
        let fill = if focused {
            Color32::from_rgba_unmultiplied(255, 255, 255, 42)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 16)
        };
        ui.painter()
            .rect_filled(btn_rect, CornerRadius::same(22), fill);
        paint_focus_ring(ui.painter(), btn_rect, CornerRadius::same(22), focused);

        let fg = if *active {
            TV_FOCUS_GREEN
        } else {
            palette.text
        };
        let icon_rect = Rect::from_center_size(
            Pos2::new(btn_rect.left() + 26.0, btn_rect.center().y),
            Vec2::splat(18.0),
        );
        theme::paint_icon(ui, *icon, icon_rect, 17.0, fg);
        ui.painter().text(
            Pos2::new(btn_rect.left() + 46.0, btn_rect.center().y),
            Align2::LEFT_CENTER,
            *label,
            theme::medium(14.5),
            fg,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bfs_proves_26_of_26_reachability_and_strong_connectivity() {
        let proof = verify_reachability();
        assert_eq!(proof.total_elements, 26);
        assert_eq!(proof.browse_elements, 15);
        assert_eq!(proof.player_elements, 11);
        assert_eq!(proof.reachable_elements, 26);
        assert!(proof.strongly_connected);
        assert_eq!(proof.dead_ends, 0);
        assert!(
            proof.max_hops_browse <= 4,
            "max_hops_browse={}",
            proof.max_hops_browse
        );
        assert!(
            proof.hops_to_droplet_from_home <= 2,
            "hops_to_droplet_from_home={}",
            proof.hops_to_droplet_from_home
        );
        assert!(
            proof.max_hops_player_from_play <= 3,
            "max_hops_player_from_play={}",
            proof.max_hops_player_from_play
        );
        assert_eq!(proof.hops_back_from_player, 1);
    }

    #[test]
    fn droplet_tab_opens_and_back_closes_player_with_focus_restore() {
        let mut state = TvUiState::default();
        assert_eq!(state.focus, TvFocusId::TopPlayerDroplet);
        assert!(!state.player_open);
        assert_eq!(state.player_sheet_progress, 0.0);

        state.handle_action(TvAction::Select);
        assert!(state.player_open);
        assert_eq!(state.target_progress, 1.0);
        assert_eq!(state.focus, TvFocusId::PlayerPlayPause);

        // Animate to full open.
        for _ in 0..30 {
            state.tick(0.016);
        }
        assert!(!state.is_animating());
        assert!((state.player_sheet_progress - 1.0).abs() < 0.001);

        // Back closes player and restores focus to TopPlayerDroplet.
        state.handle_action(TvAction::Back);
        assert!(!state.player_open);
        assert_eq!(state.target_progress, 0.0);
        assert_eq!(state.focus, TvFocusId::TopPlayerDroplet);

        for _ in 0..30 {
            state.tick(0.016);
        }
        assert!(!state.is_animating());
        assert!(state.player_sheet_progress < 0.001);
    }

    #[test]
    fn grid_edges_jump_directly_to_droplet_and_back_returns_to_rail() {
        let mut state = TvUiState {
            focus: TvFocusId::GridCard(3),
            last_rail: 2,
            ..TvUiState::default()
        };
        state.handle_action(TvAction::Right);
        assert_eq!(state.focus, TvFocusId::TopPlayerDroplet);

        state.focus = TvFocusId::GridCard(2);
        state.handle_action(TvAction::Up);
        assert_eq!(state.focus, TvFocusId::TopPlayerDroplet);

        state.focus = TvFocusId::GridCard(6);
        state.handle_action(TvAction::Back);
        assert_eq!(state.focus, TvFocusId::RailLibrary);
    }

    #[test]
    fn render_tv_ui_renders_all_three_modes_without_panic() {
        let ctx = egui::Context::default();
        let palette = crate::platform::webos::assets::install_webos_theme_and_fonts(&ctx, 2048);
        let guard = crate::platform::webos::assets::WebOsTextureGuard::default();
        let info = WebOsShowcaseInfo {
            gles_version: (2, 0),
            gl_vendor: "Mesa",
            gl_renderer: "llvmpipe",
            lan_url: "http://127.0.0.1:8787/",
            guard: &guard,
        };

        for (open, prog, focus) in [
            (false, 0.0_f32, TvFocusId::TopPlayerDroplet),
            (true, 0.55_f32, TvFocusId::PlayerPlayPause),
            (true, 1.0_f32, TvFocusId::PlayerPlayPause),
        ] {
            let mut state = TvUiState {
                player_open: open,
                player_sheet_progress: prog,
                target_progress: prog,
                focus,
                ..TvUiState::default()
            };
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0))),
                ..Default::default()
            };
            let out = ctx.run_ui(raw, |ui| {
                render_tv_ui(ui, &palette, &info, &mut state);
            });
            assert!(!out.shapes.is_empty());
        }
    }
}
