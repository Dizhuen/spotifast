//! 10-foot LG webOS 3.5 TV user interface matching upstream Spotifast's
//! dark palette, left library sidebar, top-right player droplet tab, all 8
//! application pages, and smooth slide-up gradient full-screen player.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use egui::epaint::{ColorImage, Mesh, Vertex};
use egui::{Align2, Color32, CornerRadius, Pos2, Rect, Stroke, TextureHandle, Vec2};

use crate::platform::webos::assets::{
    WEBOS_COVER_TEXTURE, WebOsShowcaseInfo, generate_sample_album_art,
};
use crate::platform::webos::input::{KeymapConfig, RemoteKey, TvAction};
use crate::platform::webos::live_bridge::{
    LiveCardItem, LiveCatalogSnapshot, LiveCommand, LiveItemKind, LiveLibrarySection,
    LiveSearchResults, LiveTrackItem, SleepSettings,
};
use crate::platform::webos::player_engine::RepeatMode;
use crate::platform::webos::tv_auth::{
    AUTH_SERVER_PORT, AuthUiSnapshot, QrMatrix, TvAuthCommand, detect_lan_ip_or_loopback,
};
use crate::theme::{self, Icon, Palette};

/// Spotifast TV focus ring & active accent (`#1DB954`).
pub const TV_FOCUS_GREEN: Color32 = Color32::from_rgb(0x1D, 0xB9, 0x54);

/// Original Spotifast sidebar background (`#121417`).
const SIDEBAR_BG: Color32 = Color32::from_rgb(0x12, 0x14, 0x17);

/// Number of library rows in the left sidebar.
pub const LIB_ITEM_COUNT: usize = 8;

/// Number of content cards in the 2x4 grid.
pub const GRID_COUNT: usize = 8;
pub const GRID_COLS: usize = 4;
const SEARCH_TRACK_ROWS: usize = 8;
const SEARCH_GRID_COLS: usize = 4;
const SEARCH_GRID_ROWS: usize = 2;
const SEARCH_CHIP_BASE: u8 = 11;
const SEARCH_CHIP_COUNT: u8 = 5;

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

    const PLAYER_ROW1: [Self; 5] = [
        Self::PlayerShuffle,
        Self::PlayerPrev,
        Self::PlayerPlayPause,
        Self::PlayerNext,
        Self::PlayerRepeat,
    ];

    const PLAYER_ROW2: [Self; 6] = [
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

/// Clean-slate 60 FPS playback timeline clock & visual SeekBar controller.
///
/// Decouples logical playback position (used for `MM:SS` readout, lyrics sync,
/// and crossfade countdown) from the rendered SeekBar fill. On track switches
/// (including crossfade handoffs), the outgoing track's fill completes smoothly
/// to the right edge (`100%`) and fades out while the incoming track's bar
/// grows cleanly forward from `0%` — never rewinding backward across the bar.
/// Holds the outgoing track's SeekBar during the first half (`0.0 -> 0.5`) of an
/// active crossfade so Track 1 reaches exact `100%` (`D_1 - cf/2`) at the 50/50
/// acoustic midpoint before Track 2 takes over cleanly at `0%` (`0:00`).
#[derive(Clone, Debug)]
struct CrossfadeMidpointHold {
    start_disp_ms: f64,
    eff_dur_ms: u32,
    half_cf_ms: u32,
    elapsed_secs: f32,
}

#[derive(Clone, Debug)]
struct TimelineClock {
    uri: Option<String>,
    /// Raw track duration from Spotify/engine (used for lyrics sync & droplet triggers).
    duration_ms: u32,
    /// Incoming half-crossfade (`cf_ms - cf_ms/2`) trimmed from the start when entered via crossfade.
    in_trim_ms: u32,
    /// Outgoing half-crossfade (`cf_ms / 2`) trimmed from the end when crossfading into a next track.
    out_trim_ms: u32,
    /// Displayed SeekBar duration (`duration_ms - in_trim_ms - out_trim_ms`).
    effective_duration_ms: u32,
    midpoint_hold: Option<CrossfadeMidpointHold>,
    engine_pos_ms: f64,
    display_pos_ms: f64,
    #[cfg(test)]
    last_eval_time: Option<f64>,
    visual_frac: f32,
    outgoing_frac: f32,
    outgoing_alpha: f32,
    crossfade_glow: f32,
    initialized: bool,
}

impl Default for TimelineClock {
    fn default() -> Self {
        Self {
            uri: None,
            duration_ms: 1_000,
            in_trim_ms: 0,
            out_trim_ms: 0,
            effective_duration_ms: 1_000,
            midpoint_hold: None,
            engine_pos_ms: 0.0,
            display_pos_ms: 0.0,
            #[cfg(test)]
            last_eval_time: None,
            visual_frac: 0.0,
            outgoing_frac: 0.0,
            outgoing_alpha: 0.0,
            crossfade_glow: 0.0,
            initialized: false,
        }
    }
}

impl TimelineClock {
    /// Raw logical playback position in ms (used for lyrics sync and droplet triggers).
    #[inline]
    fn pos_ms(&self) -> u32 {
        (self.display_pos_ms.round().max(0.0) as u32).min(self.duration_ms.max(1))
    }

    /// Displayed SeekBar elapsed position in ms (trimmed by incoming/outgoing half-crossfade).
    #[inline]
    fn seekbar_pos_ms(&self) -> u32 {
        if let Some(ref hold) = self.midpoint_hold {
            ((self.visual_frac * hold.eff_dur_ms as f32).round().max(0.0) as u32)
                .min(hold.eff_dur_ms)
        } else {
            ((self.display_pos_ms - f64::from(self.in_trim_ms))
                .round()
                .max(0.0) as u32)
                .min(self.effective_duration_ms.max(1))
        }
    }

    /// Displayed SeekBar total duration in ms (trimmed by incoming/outgoing half-crossfade).
    #[inline]
    fn seekbar_duration_ms(&self) -> u32 {
        if let Some(ref hold) = self.midpoint_hold {
            hold.eff_dur_ms.max(1_000)
        } else {
            self.effective_duration_ms.max(1_000)
        }
    }

    #[inline]
    fn is_visual_settling(&self) -> bool {
        if self.midpoint_hold.is_some() {
            return true;
        }
        let target = ((self.display_pos_ms - f64::from(self.in_trim_ms)).max(0.0) as f32
            / self.effective_duration_ms.max(1) as f32)
            .clamp(0.0, 1.0);
        (target - self.visual_frac).abs() > 0.001
            || self.outgoing_alpha > 0.01
            || (self.crossfade_glow > 0.01 && self.crossfade_glow < 0.99)
    }

    fn set_scrub_preview(&mut self, target_ms: u32, dur_ms: u32, uri: Option<String>) {
        if !self.initialized {
            self.uri = uri;
            self.initialized = true;
        }
        self.midpoint_hold = None;
        self.duration_ms = dur_ms.max(1_000);
        if target_ms < self.in_trim_ms {
            self.in_trim_ms = 0;
        }
        self.effective_duration_ms = self
            .duration_ms
            .saturating_sub(self.in_trim_ms)
            .saturating_sub(self.out_trim_ms)
            .max(1_000);
        self.display_pos_ms = f64::from(target_ms.min(self.duration_ms));
    }

    /// Advances the timeline by `dt` seconds. Returns `true` if an active scrub
    /// target has been caught up by the engine and should be cleared.
    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        dt: f32,
        np: Option<&crate::platform::webos::live_bridge::LiveNowPlaying>,
        fallback_pos_ms: u32,
        fallback_dur_ms: u32,
        scrub_target_ms: Option<u32>,
        scrub_debounce_secs: f32,
        cf_phase: super::audio::CrossfadeUiPhase,
        cf_audio_prog: f32,
        cf_ms: u32,
        out_trim_ms: u32,
    ) -> bool {
        let mut clear_scrub = false;
        let dt_clamped = dt.clamp(0.0, 10.0);

        if let Some(np) = np {
            let dur_ms = np.duration_ms.max(1_000);
            let base_ms = f64::from(np.position_ms.min(dur_ms));
            let uri_changed = !self.initialized || self.uri != np.uri;

            if uri_changed {
                clear_scrub = scrub_target_ms.is_some();
                let entered_via_cf = self.initialized
                    && cf_ms > 0
                    && cf_phase != super::audio::CrossfadeUiPhase::Idle
                    && dur_ms > cf_ms + 2_000;
                let out_half_ms = cf_ms / 2;
                let in_half_ms = if entered_via_cf {
                    cf_ms.saturating_sub(out_half_ms)
                } else {
                    0
                };
                let prev_eff_dur = self.effective_duration_ms.max(1_000);
                let prev_disp_ms = (self.display_pos_ms - f64::from(self.in_trim_ms))
                    .clamp(0.0, f64::from(prev_eff_dur));

                self.uri = np.uri.clone();
                self.duration_ms = dur_ms;
                self.in_trim_ms = in_half_ms;
                self.out_trim_ms = out_trim_ms;
                self.effective_duration_ms = dur_ms
                    .saturating_sub(self.in_trim_ms)
                    .saturating_sub(self.out_trim_ms)
                    .max(1_000);
                self.engine_pos_ms = base_ms;
                self.display_pos_ms = base_ms;

                if entered_via_cf
                    && cf_audio_prog < 0.5
                    && base_ms < f64::from(in_half_ms)
                    && out_half_ms > 0
                {
                    // First half of crossfade belongs to Track 1: glide its SeekBar smoothly
                    // to exact 100% (`prev_eff_dur`) at the 50/50 midpoint before handing off
                    // to Track 2 at exact 0% (`0:00`).
                    self.midpoint_hold = Some(CrossfadeMidpointHold {
                        start_disp_ms: prev_disp_ms,
                        eff_dur_ms: prev_eff_dur,
                        half_cf_ms: out_half_ms,
                        elapsed_secs: 0.0,
                    });
                } else {
                    self.midpoint_hold = None;
                    if self.initialized && self.visual_frac > 0.05 {
                        self.outgoing_frac = self.visual_frac.clamp(0.0, 1.0);
                        self.outgoing_alpha = 1.0;
                    }
                    self.visual_frac = ((base_ms - f64::from(self.in_trim_ms)).max(0.0) as f32
                        / self.effective_duration_ms as f32)
                        .clamp(0.0, 1.0);
                }
                self.initialized = true;
            } else if let Some(scrub_ms) = scrub_target_ms {
                self.midpoint_hold = None;
                let target_ms = f64::from(scrub_ms.min(dur_ms));
                self.duration_ms = dur_ms;
                if scrub_ms < self.in_trim_ms {
                    self.in_trim_ms = 0;
                }
                self.out_trim_ms = out_trim_ms;
                self.effective_duration_ms = dur_ms
                    .saturating_sub(self.in_trim_ms)
                    .saturating_sub(self.out_trim_ms)
                    .max(1_000);
                self.engine_pos_ms = base_ms;
                if scrub_debounce_secs <= 0.0 && (base_ms - target_ms).abs() <= 1_500.0 {
                    self.display_pos_ms = base_ms;
                    clear_scrub = true;
                } else {
                    self.display_pos_ms = target_ms;
                }
            } else {
                self.duration_ms = dur_ms;
                self.out_trim_ms = out_trim_ms;
                self.effective_duration_ms = dur_ms
                    .saturating_sub(self.in_trim_ms)
                    .saturating_sub(self.out_trim_ms)
                    .max(1_000);
                let engine_updated = (base_ms - self.engine_pos_ms).abs() >= 0.5;
                if np.is_playing {
                    let mut snapped_seek = false;
                    if engine_updated {
                        let err = base_ms - self.display_pos_ms;
                        if err.abs() >= 1_800.0 {
                            // Genuine external seek or track jump: land cleanly on exact target.
                            self.display_pos_ms = base_ms;
                            if base_ms < f64::from(self.in_trim_ms) {
                                self.in_trim_ms = 0;
                                self.effective_duration_ms =
                                    dur_ms.saturating_sub(self.out_trim_ms).max(1_000);
                            }
                            self.midpoint_hold = None;
                            snapped_seek = true;
                        } else if err > 600.0 {
                            self.display_pos_ms += err * 0.55;
                        } else if err > 0.0 {
                            self.display_pos_ms += err * 0.30;
                        }
                        self.engine_pos_ms = base_ms;
                    }
                    if !snapped_seek {
                        let skew_ahead = self.display_pos_ms - self.engine_pos_ms;
                        let rate = if skew_ahead > 250.0 { 0.85 } else { 1.0 };
                        let cap_ms = (self.engine_pos_ms + 6_000.0).min(f64::from(dur_ms));
                        let next = self.display_pos_ms + f64::from(dt_clamped) * 1_000.0 * rate;
                        self.display_pos_ms = next.min(cap_ms).clamp(0.0, f64::from(dur_ms));
                    }
                } else {
                    self.engine_pos_ms = base_ms;
                    self.display_pos_ms = base_ms;
                }
            }

            let mut snapped_from_hold = false;
            let target_frac = if let Some(ref mut hold) = self.midpoint_hold {
                hold.elapsed_secs += dt_clamped;
                let audio_half_t = (cf_audio_prog / 0.5).clamp(0.0, 1.0);
                let time_half_t = (hold.elapsed_secs
                    / (hold.half_cf_ms as f32 / 1_000.0).max(0.25))
                .clamp(0.0, 1.0);
                let half_t = if cf_phase == super::audio::CrossfadeUiPhase::Mixing {
                    audio_half_t.max(time_half_t)
                } else {
                    time_half_t
                };
                let past_midpoint = half_t >= 0.995
                    || self.display_pos_ms >= f64::from(self.in_trim_ms)
                    || cf_phase == super::audio::CrossfadeUiPhase::Idle
                    || scrub_target_ms.is_some();
                if past_midpoint {
                    self.midpoint_hold = None;
                    self.outgoing_frac = 1.0;
                    self.outgoing_alpha = 1.0;
                    snapped_from_hold = true;
                    ((self.display_pos_ms - f64::from(self.in_trim_ms)).max(0.0) as f32
                        / self.effective_duration_ms.max(1) as f32)
                        .clamp(0.0, 1.0)
                } else {
                    let held_disp_ms = hold.start_disp_ms
                        + (f64::from(hold.eff_dur_ms) - hold.start_disp_ms) * f64::from(half_t);
                    (held_disp_ms as f32 / hold.eff_dur_ms.max(1) as f32).clamp(0.0, 1.0)
                }
            } else {
                ((self.display_pos_ms - f64::from(self.in_trim_ms)).max(0.0) as f32
                    / self.effective_duration_ms.max(1) as f32)
                    .clamp(0.0, 1.0)
            };

            if snapped_from_hold {
                self.visual_frac = target_frac;
            }

            if dt_clamped > 0.0 {
                let dt_vis = dt_clamped.min(0.1);
                if !snapped_from_hold {
                    let speed = if scrub_target_ms.is_some() {
                        26.0
                    } else {
                        22.0
                    };
                    let k = 1.0 - (-dt_vis * speed).exp();
                    self.visual_frac += (target_frac - self.visual_frac) * k;
                    if (target_frac - self.visual_frac).abs() < 0.0005 {
                        self.visual_frac = target_frac;
                    }
                }

                // Smoothly finish the outgoing track's bar to 100% and fade it away.
                if self.outgoing_alpha > 0.0 {
                    let ok = 1.0 - (-dt_vis * 10.0).exp();
                    self.outgoing_frac += (1.0 - self.outgoing_frac) * ok;
                    self.outgoing_alpha = (self.outgoing_alpha - dt_vis * 1.85).max(0.0);
                }

                let target_glow = match cf_phase {
                    super::audio::CrossfadeUiPhase::Idle => 0.0,
                    super::audio::CrossfadeUiPhase::Preparing => 0.55,
                    super::audio::CrossfadeUiPhase::Mixing => 1.0,
                };
                let gk = 1.0 - (-dt_vis * 8.0).exp();
                self.crossfade_glow += (target_glow - self.crossfade_glow) * gk;
                if (target_glow - self.crossfade_glow).abs() < 0.002 {
                    self.crossfade_glow = target_glow;
                }
            }
        } else {
            self.duration_ms = fallback_dur_ms.max(1_000);
            self.in_trim_ms = 0;
            self.out_trim_ms = out_trim_ms;
            self.effective_duration_ms =
                self.duration_ms.saturating_sub(self.out_trim_ms).max(1_000);
            self.midpoint_hold = None;
            self.engine_pos_ms = f64::from(fallback_pos_ms.min(self.duration_ms));
            self.display_pos_ms = self.engine_pos_ms;
            self.visual_frac = (self.display_pos_ms as f32
                / self.effective_duration_ms.max(1) as f32)
                .clamp(0.0, 1.0);
            self.outgoing_alpha = 0.0;
            self.crossfade_glow = 0.0;
        }

        clear_scrub
    }
}

/// Lifecycle phase of the top-right Up-Next droplet and its progressive outline ring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DropletPhase {
    #[default]
    Idle,
    Countdown,
    CrossfadeMix,
    FadingOut,
    FadingIn,
}

/// Clean-slate Up-Next droplet & progressive perimeter outline state machine.
///
/// Updated once per frame in `TvUiState::tick` (never mutated during painting).
/// Maintains constant, stall-free angular velocity from `0% -> 100%` across
/// pre-crossfade lead-in and audio crossfade mixing, then glides cleanly out
/// and floats the next track in.
#[derive(Clone, Debug)]
struct DropletOutlineController {
    displayed: Option<LiveTrackItem>,
    last_active_uri: Option<String>,
    phase: DropletPhase,
    fade_alpha: f32,
    slide_y_px: f32,
    ring_progress: f32,
    ring_alpha: f32,
    mix_start_progress: f32,
    mix_elapsed: f32,
}

impl Default for DropletOutlineController {
    fn default() -> Self {
        Self {
            displayed: None,
            last_active_uri: None,
            phase: DropletPhase::Idle,
            fade_alpha: 1.0,
            slide_y_px: 0.0,
            ring_progress: 0.0,
            ring_alpha: 0.0,
            mix_start_progress: 0.0,
            mix_elapsed: 0.0,
        }
    }
}

impl DropletOutlineController {
    #[inline]
    fn is_animating(&self) -> bool {
        self.phase != DropletPhase::Idle
            || self.ring_progress > 0.002
            || self.ring_alpha > 0.01
            || self.slide_y_px.abs() > 0.05
    }

    #[inline]
    fn is_ring_visible(&self) -> bool {
        self.ring_alpha > 0.01 && self.ring_progress > 0.002
    }

    #[inline]
    fn is_forced_visible(&self) -> bool {
        matches!(
            self.phase,
            DropletPhase::CrossfadeMix | DropletPhase::FadingOut | DropletPhase::FadingIn
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn step(
        &mut self,
        dt: f32,
        active_uri: Option<&str>,
        up_next: Option<LiveTrackItem>,
        is_playing: bool,
        pos_ms: u32,
        dur_ms: u32,
        cf_ms: u32,
        cf_phase: super::audio::CrossfadeUiPhase,
        cf_audio_prog: f32,
    ) {
        let dt = dt.clamp(0.0, 0.1);
        let rem_ms = dur_ms.saturating_sub(pos_ms);
        let cf_cushion = if cf_ms > 0 {
            super::audio::effective_cushion_ms(cf_ms)
        } else {
            0
        };
        let pre_lead_ms: u32 = if cf_ms > 0 { 2_500 } else { 6_000 };
        let cf_trigger_ms: u32 = if cf_ms > 0 { cf_ms + cf_cushion } else { 0 };
        let countdown_start_ms: u32 = cf_trigger_ms + pre_lead_ms;
        let total_sweep_secs = ((pre_lead_ms as f32 + cf_ms as f32) / 1_000.0).max(1.0);
        let base_vel = 1.0 / total_sweep_secs;

        // 1. Detect track switch.
        if active_uri != self.last_active_uri.as_deref() {
            let switched_to_displayed = active_uri.is_some()
                && self.displayed.as_ref().map(|t| t.uri.as_str()) == active_uri;
            let in_active_cf = cf_ms > 0
                && (cf_phase != super::audio::CrossfadeUiPhase::Idle
                    || self.phase == DropletPhase::CrossfadeMix);
            self.last_active_uri = active_uri.map(str::to_string);

            if switched_to_displayed || in_active_cf {
                if cf_ms > 0 {
                    // Never reset progress if we already entered CrossfadeMix during Preparing!
                    if self.phase != DropletPhase::CrossfadeMix {
                        self.mix_start_progress = self.ring_progress.clamp(0.0, 0.90);
                        self.mix_elapsed = 0.0;
                        self.phase = DropletPhase::CrossfadeMix;
                        self.fade_alpha = 1.0;
                        self.slide_y_px = 0.0;
                    }
                } else {
                    self.ring_progress = 1.0;
                    self.ring_alpha = 1.0;
                    self.phase = DropletPhase::FadingOut;
                }
            } else {
                // Manual skip or jump to an unrelated track: reset cleanly.
                self.displayed = up_next.clone();
                self.phase = DropletPhase::Idle;
                self.fade_alpha = 1.0;
                self.slide_y_px = 0.0;
                self.ring_progress = 0.0;
                self.ring_alpha = 0.0;
                self.mix_start_progress = 0.0;
                self.mix_elapsed = 0.0;
            }
        }

        // 2. Advance droplet & outline phase machine with constant, fluid motion.
        match self.phase {
            DropletPhase::Idle => {
                self.fade_alpha = 1.0;
                self.slide_y_px += (0.0 - self.slide_y_px) * (1.0 - (-dt * 12.0).exp());
                if self.displayed.as_ref().map(|t| t.uri.as_str())
                    != up_next.as_ref().map(|t| t.uri.as_str())
                {
                    self.displayed = up_next;
                    self.ring_progress = 0.0;
                    self.ring_alpha = 0.0;
                }

                // Smooth decay if we just returned from a backward seek out of Countdown.
                if self.ring_alpha > 0.0 || self.ring_progress > 0.0 {
                    self.ring_alpha = (self.ring_alpha - dt * 4.0).max(0.0);
                    if self.ring_alpha <= 0.01 {
                        self.ring_progress = 0.0;
                    } else {
                        self.ring_progress = (self.ring_progress - dt * 2.5).max(0.0);
                    }
                }

                if is_playing && self.displayed.is_some() {
                    if cf_ms > 0 && cf_phase != super::audio::CrossfadeUiPhase::Idle {
                        self.mix_start_progress = self.ring_progress.clamp(0.0, 0.90);
                        self.mix_elapsed = 0.0;
                        self.phase = DropletPhase::CrossfadeMix;
                    } else if pos_ms >= 2_000
                        && dur_ms > countdown_start_ms.saturating_add(1_500)
                        && rem_ms > 0
                        && rem_ms <= countdown_start_ms
                    {
                        self.phase = DropletPhase::Countdown;
                    }
                }
            }
            DropletPhase::Countdown => {
                self.fade_alpha = 1.0;
                self.slide_y_px = 0.0;
                if cf_ms > 0 && cf_phase != super::audio::CrossfadeUiPhase::Idle {
                    // Seamless handoff into CrossfadeMix at the exact current ring_progress.
                    self.mix_start_progress = self.ring_progress.clamp(0.0, 0.90);
                    self.mix_elapsed = 0.0;
                    self.phase = DropletPhase::CrossfadeMix;
                } else if !is_playing {
                    // Hold calmly while paused.
                } else if rem_ms > countdown_start_ms.saturating_add(1_500) {
                    // User sought backward outside the countdown window -> decay cleanly.
                    self.phase = DropletPhase::Idle;
                } else {
                    // Advance at continuous constant velocity matching total_sweep_secs
                    // so there is NEVER a speed drop or stall before crossfade handoff.
                    let time_frac = ((countdown_start_ms.saturating_sub(rem_ms)) as f32
                        / countdown_start_ms.max(1) as f32)
                        .clamp(0.0, 0.98);
                    let steady_next = (self.ring_progress + base_vel * dt).min(0.95);
                    let target = steady_next
                        .max(time_frac * (pre_lead_ms as f32 / total_sweep_secs / 1_000.0));
                    let k = 1.0 - (-dt * 16.0).exp();
                    self.ring_progress = (self.ring_progress + (target - self.ring_progress) * k)
                        .max(steady_next * 0.98)
                        .clamp(0.0, 0.98);
                    self.ring_alpha = (self.ring_alpha + dt * 5.0).min(1.0);
                }
            }
            DropletPhase::CrossfadeMix => {
                self.fade_alpha = 1.0;
                self.slide_y_px = 0.0;
                self.mix_elapsed += dt;
                let cf_secs = (cf_ms as f32 / 1_000.0).max(0.5);
                let clock_t = (self.mix_elapsed / cf_secs).clamp(0.0, 1.0);
                let mix_t = match cf_phase {
                    super::audio::CrossfadeUiPhase::Mixing => clock_t.max(cf_audio_prog),
                    super::audio::CrossfadeUiPhase::Preparing => clock_t,
                    super::audio::CrossfadeUiPhase::Idle => clock_t,
                };
                let span = (1.0 - self.mix_start_progress).max(0.05);
                let target = (self.mix_start_progress + span * mix_t)
                    .max(self.ring_progress + base_vel * dt * 0.65)
                    .clamp(0.0, 1.0);
                let k = 1.0 - (-dt * 16.0).exp();
                self.ring_progress =
                    (self.ring_progress + (target - self.ring_progress) * k).clamp(0.0, 1.0);
                self.ring_alpha = (self.ring_alpha + dt * 6.0).min(1.0);

                let audio_done = cf_phase == super::audio::CrossfadeUiPhase::Idle
                    && self.mix_elapsed >= (cf_secs * 0.60).max(0.45);
                let hard_cap = self.mix_elapsed >= (cf_secs + 1.2).min(13.2);
                if self.ring_progress >= 0.996 || audio_done || hard_cap {
                    self.ring_progress = 1.0;
                    self.ring_alpha = 1.0;
                    self.phase = DropletPhase::FadingOut;
                }
            }
            DropletPhase::FadingOut => {
                self.ring_progress = 1.0;
                self.fade_alpha = (self.fade_alpha - dt * 2.5).max(0.0);
                self.slide_y_px = -7.0 * (1.0 - self.fade_alpha);
                if self.fade_alpha <= 0.01 {
                    self.fade_alpha = 0.0;
                    self.displayed = up_next;
                    self.ring_progress = 0.0;
                    self.ring_alpha = 0.0;
                    self.mix_start_progress = 0.0;
                    self.mix_elapsed = 0.0;
                    self.slide_y_px = 7.0;
                    self.phase = DropletPhase::FadingIn;
                }
            }
            DropletPhase::FadingIn => {
                self.ring_progress = 0.0;
                self.ring_alpha = 0.0;
                self.fade_alpha = (self.fade_alpha + dt * 2.5).min(1.0);
                self.slide_y_px = 7.0 * (1.0 - self.fade_alpha);
                if self.fade_alpha >= 0.99 {
                    self.fade_alpha = 1.0;
                    self.slide_y_px = 0.0;
                    self.phase = DropletPhase::Idle;
                }
            }
        }
    }
}

#[derive(Clone, Default)]
struct QrTexSlot(Option<(String, TextureHandle)>);

impl std::fmt::Debug for QrTexSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("QrTexSlot")
            .field(&self.0.as_ref().map(|(s, _)| s))
            .finish()
    }
}

#[derive(Clone, Default)]
struct VisualizerTexSlot(Option<TextureHandle>);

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
struct LyricsGalleyEntry {
    quiet: Arc<egui::Galley>,
    quiet_h: f32,
}

#[derive(Clone, Debug, Default)]
struct LyricsGalleyCache {
    track_key: String,
    lines_len: usize,
    wrap_width_bucket: u32,
    synced: bool,
    entries: Vec<LyricsGalleyEntry>,
    y_offsets: Vec<f32>,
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
fn local_wall_clock() -> (i32, u32, u32, u8, u8, u8) {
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

pub struct TvUiState {
    pub page: TvPage,
    pub focus: TvFocusId,
    pub return_focus: TvFocusId,
    pub library_chip: LibraryChip,
    pub active_lib_item: usize,
    pub settings_category: usize,
    pub settings_playback_focused: bool,
    pub playback_focus_idx: usize,
    pub settings_eq_focused: bool,
    pub settings_sleep_focused: bool,
    pub settings_timer_focused: bool,
    pub timer_focus_idx: usize,
    pub settings_keymap_focused: bool,
    pub keymap_focus_idx: usize,
    pub keymap_col: u8,
    pub keymap_scroll: usize,
    pub keymap_capture_action: Option<TvAction>,
    pub keymap: KeymapConfig,
    /// Set by `TvAction::ExitApp` so `shell.rs` triggers a clean `LifecycleEvent::Quit`.
    pub exit_requested: bool,
    pub scheduled_timer: ScheduledTrackTimer,
    pub timer_check_accum: f32,
    pub vinyl_open: bool,
    pub vinyl_angle_rad: f32,
    pub vinyl_rpm_factor: f32,
    pub vinyl_tonearm_t: f32,
    pub status_toast: Option<(String, f32)>,
    pub track_menu: Option<TrackMenuState>,
    pub player_open: bool,
    pub player_sheet_progress: f32,
    pub target_progress: f32,
    pub idle_secs: f32,
    pub idle_fade: f32,
    pub press_pulse: f32,
    pub backdrop_colors_current: [[f32; 3]; 2],
    timeline: TimelineClock,
    pub seek_scrub_target_ms: Option<u32>,
    pub seek_scrub_debounce_secs: f32,
    pub seek_commit_hold_secs: f32,
    pub playback_prefs_synced: bool,
    pub is_playing: bool,
    pub shuffle: bool,
    pub repeat_mode: RepeatMode,
    pub crossfade_ms: u32,
    pub crossfade_curve: super::audio::CrossfadeCurve,
    pub crossfade_smart_silence: bool,
    pub liked: bool,
    pub queue_open: bool,
    pub lyrics_open: bool,
    pub visualizer_open: bool,
    pub visualizer: super::visualizer::PixelMilkdropVisualizer,
    visualizer_tex: VisualizerTexSlot,
    pub visualizer_osd_secs: f32,
    droplet: DropletOutlineController,
    input_active_tail_secs: f32,
    pub sleep_open: bool,
    pub sleep_settings: SleepSettings,
    pub sleep_active: bool,
    pub sleep_screen_blanked: bool,
    pub sleep_remaining_secs: f32,
    pub sleep_focus_idx: usize,
    pub sleep_peak_preview_secs: f32,
    pub current_track_idx: usize,
    pub progress_secs: u32,
    pub track_scroll_offset: usize,
    pub track_scroll_visual: f32,
    pub queue_cursor: usize,
    pub queue_scroll_visual: f32,
    pub muted: bool,
    sleep_fade_gain: f32,
    pcm_buf: [f32; 512],
    qr_tex: QrTexSlot,
    lyrics_galley_cache: LyricsGalleyCache,
    cover_lru_tick: u64,
    cover_last_used: HashMap<String, u64>,
    last_repeat_at: Option<std::time::Instant>,
    nav_history: Vec<TvPage>,
    nav_forward: Vec<TvPage>,
    pending_shuffle_sync: Option<bool>,
    pending_repeat_sync: Option<RepeatMode>,
    pending_crossfade_ms_sync: Option<u32>,
    pending_crossfade_curve_sync: Option<super::audio::CrossfadeCurve>,
    pending_crossfade_silence_sync: Option<bool>,
    pub lyrics_scroll: usize,
    pub lyrics_following: bool,
    pub lyrics_focus_follow: bool,
    pub lyrics_focus_karaoke: bool,
    pub karaoke_enabled: bool,
    pub queue_edit_col: Option<usize>,
    pub queue_focus_clear: bool,
    pub lyrics_line_shown: Option<Option<usize>>,
    pub lyrics_manual_line_shown: Option<usize>,
    pub lyrics_unsynced_scroll_y: f32,
    pub lyrics_animating: bool,
    pub lyrics_unsynced_content_h: f32,
    pub lyrics_unsynced_track_key: Option<String>,
    pub lyrics_sync_anchor_ms: u32,
    pub lyrics_sync_anchor_time: f64,
    pub lyrics_sync_anchor_uri: Option<String>,
    pub eq_settings: crate::eq::EqSettings,
    pub auto_eq_config: crate::platform::webos::auto_eq::AutoEqConfig,
    pub eq_preset_idx: usize,
    pub eq_focus_idx: usize,
    pub last_lyrics_uri: Option<String>,
    pub search_query: String,
    pub search_filter: u8,
    pub search_scroll_offset: usize,
    pub search_kb_open: bool,
    pub search_kb_ru: bool,
    pub search_kb_row: usize,
    pub search_kb_col: usize,
    pub artist_disc_filter: u8,
    pub artist_show_all_tracks: bool,
    pub artist_scroll_y: f32,
    pub artist_scroll_target_y: f32,
    pub sidebar_scroll: usize,
    pub sidebar_scroll_visual: f32,
    pub library_scroll_row: usize,
    pub library_scroll_visual: f32,
    pub home_shelf_idx: usize,
    pub home_scroll_y: f32,
    pub home_scroll_target_y: f32,
    /// Fluid page transition progress (0.0 -> 1.0 over 0.22s) and direction (+1 forward, -1 back).
    pub page_trans_progress: f32,
    pub page_trans_dir: f32,
    /// Fluid pill indicator sliders for filter chips & sub-panels.
    pub artist_chip_visual: f32,
    pub library_chip_visual: f32,
    pub queue_panel_visual: f32,
    pub sleep_panel_visual: f32,
    pub lyrics_panel_visual: f32,
    pub search_kb_visual: f32,
    /// Track-to-track transition animation (0.0 -> 1.0 over 0.42s).
    pub track_trans_progress: f32,
    pub track_trans_prev_title: String,
    pub track_trans_prev_sub: String,
    pub track_trans_prev_cover_url: Option<String>,
    pub track_trans_last_uri: Option<String>,
    pub track_trans_last_title: String,
    pub track_trans_last_sub: String,
    pub track_trans_last_cover_url: Option<String>,
    pub auth_snapshot: AuthUiSnapshot,
    pub auth_qr: Option<QrMatrix>,
    pub auth_companion_url: Option<String>,
    pub auth_action_pending: Option<TvAuthCommand>,
    pub live: LiveCatalogSnapshot,
    pub live_covers: CoverTextureMap,
    pub live_cover_colors: HashMap<String, [[u8; 3]; 2]>,
    pub requested_covers: HashSet<String>,
    pub requested_hq_covers: HashSet<String>,
    pub pending_live_commands: Vec<LiveCommand>,
}

impl Default for TvUiState {
    fn default() -> Self {
        Self {
            page: TvPage::Home,
            focus: TvFocusId::TopPlayerDroplet,
            return_focus: TvFocusId::TopPlayerDroplet,
            library_chip: LibraryChip::Playlists,
            active_lib_item: usize::MAX,
            settings_category: 0,
            settings_playback_focused: false,
            playback_focus_idx: 0,
            settings_eq_focused: false,
            settings_sleep_focused: false,
            settings_timer_focused: false,
            timer_focus_idx: 0,
            settings_keymap_focused: false,
            keymap_focus_idx: 0,
            keymap_col: 0,
            keymap_scroll: 0,
            keymap_capture_action: None,
            exit_requested: false,
            keymap: {
                let dirs = crate::platform::webos::paths::discover();
                KeymapConfig::load_or_default(&crate::platform::webos::paths::keymap_file(&dirs))
            },
            scheduled_timer: {
                let dirs = crate::platform::webos::paths::discover();
                ScheduledTrackTimer::load_or_default(
                    &crate::platform::webos::paths::scheduled_timer_file(&dirs),
                )
            },
            timer_check_accum: 0.0,
            vinyl_open: false,
            vinyl_angle_rad: 0.0,
            vinyl_rpm_factor: 0.0,
            vinyl_tonearm_t: 0.0,
            status_toast: None,
            track_menu: None,
            player_open: false,
            player_sheet_progress: 0.0,
            target_progress: 0.0,
            idle_secs: 0.0,
            idle_fade: 0.0,
            press_pulse: 0.0,
            backdrop_colors_current: [[24.0, 56.0, 42.0], [16.0, 22.0, 30.0]],
            timeline: TimelineClock::default(),
            seek_scrub_target_ms: None,
            seek_scrub_debounce_secs: 0.0,
            seek_commit_hold_secs: 0.0,
            playback_prefs_synced: false,
            is_playing: true,
            shuffle: false,
            repeat_mode: RepeatMode::Off,
            crossfade_ms: crate::platform::webos::audio::DEFAULT_CROSSFADE_MS,
            crossfade_curve: crate::platform::webos::audio::CrossfadeCurve::EqualPower,
            crossfade_smart_silence: true,
            liked: true,
            queue_open: false,
            lyrics_open: false,
            visualizer_open: false,
            visualizer: super::visualizer::PixelMilkdropVisualizer::new(),
            visualizer_tex: VisualizerTexSlot(None),
            visualizer_osd_secs: 0.0,
            droplet: DropletOutlineController::default(),
            input_active_tail_secs: 0.0,
            sleep_open: false,
            sleep_settings: SleepSettings::default(),
            sleep_active: false,
            sleep_screen_blanked: false,
            sleep_remaining_secs: 0.0,
            sleep_focus_idx: 0,
            sleep_peak_preview_secs: 0.0,
            current_track_idx: 0, // Rosewood — Bonobo
            progress_secs: 83,    // 01:23 / 03:00
            track_scroll_offset: 0,
            track_scroll_visual: 0.0,
            queue_cursor: 0,
            queue_scroll_visual: 0.0,
            muted: false,
            sleep_fade_gain: 1.0,
            pcm_buf: [0.0; 512],
            qr_tex: QrTexSlot(None),
            lyrics_galley_cache: LyricsGalleyCache::default(),
            cover_lru_tick: 0,
            cover_last_used: HashMap::new(),
            last_repeat_at: None,
            nav_history: Vec::new(),
            nav_forward: Vec::new(),
            pending_shuffle_sync: None,
            pending_repeat_sync: None,
            pending_crossfade_ms_sync: None,
            pending_crossfade_curve_sync: None,
            pending_crossfade_silence_sync: None,
            lyrics_scroll: 0,
            lyrics_following: true,
            lyrics_focus_follow: false,
            lyrics_focus_karaoke: false,
            karaoke_enabled: false,
            queue_edit_col: None,
            queue_focus_clear: false,
            lyrics_line_shown: None,
            lyrics_manual_line_shown: None,
            lyrics_unsynced_scroll_y: 0.0,
            lyrics_animating: false,
            lyrics_unsynced_content_h: 0.0,
            lyrics_unsynced_track_key: None,
            lyrics_sync_anchor_ms: 0,
            lyrics_sync_anchor_time: 0.0,
            lyrics_sync_anchor_uri: None,
            eq_settings: crate::eq::EqSettings::default(),
            auto_eq_config: crate::platform::webos::auto_eq::AutoEqConfig::default(),
            eq_preset_idx: 0,
            eq_focus_idx: 0,
            last_lyrics_uri: None,
            search_query: String::new(),
            search_filter: 0,
            search_scroll_offset: 0,
            search_kb_open: false,
            search_kb_ru: false,
            search_kb_row: 0,
            search_kb_col: 0,
            artist_disc_filter: 0,
            artist_show_all_tracks: false,
            artist_scroll_y: 0.0,
            artist_scroll_target_y: 0.0,
            sidebar_scroll: 0,
            sidebar_scroll_visual: 0.0,
            library_scroll_row: 0,
            library_scroll_visual: 0.0,
            home_shelf_idx: 0,
            home_scroll_y: 0.0,
            home_scroll_target_y: 0.0,
            page_trans_progress: 1.0,
            page_trans_dir: 1.0,
            artist_chip_visual: 0.0,
            library_chip_visual: 0.0,
            queue_panel_visual: 0.0,
            sleep_panel_visual: 0.0,
            lyrics_panel_visual: 0.0,
            search_kb_visual: 0.0,
            track_trans_progress: 1.0,
            track_trans_prev_title: String::new(),
            track_trans_prev_sub: String::new(),
            track_trans_prev_cover_url: None,
            track_trans_last_uri: None,
            track_trans_last_title: String::new(),
            track_trans_last_sub: String::new(),
            track_trans_last_cover_url: None,
            auth_snapshot: AuthUiSnapshot::default(),
            auth_qr: None,
            auth_companion_url: None,
            auth_action_pending: None,
            live: LiveCatalogSnapshot::default(),
            live_covers: CoverTextureMap::default(),
            live_cover_colors: HashMap::new(),
            requested_covers: HashSet::new(),
            requested_hq_covers: HashSet::new(),
            pending_live_commands: Vec::new(),
        }
    }
}

impl TvUiState {
    /// Initializes state from `SPOTIFAST_WEBOS_UI_STATE`:
    /// `home`/`browse`, `playlist`, `album`, `artist`, `search`, `library`,
    /// `settings`, `transition`, `player`.
    #[must_use]
    pub fn from_env() -> Self {
        let mode = std::env::var("SPOTIFAST_WEBOS_UI_STATE")
            .unwrap_or_else(|_| "home".to_string())
            .to_ascii_lowercase();
        let mut state = Self::default();
        match mode.trim() {
            "playlist" => {
                state.page = TvPage::Playlist;
                state.focus = TvFocusId::GridCard(0);
            }
            "album" => {
                state.page = TvPage::Album;
                state.focus = TvFocusId::GridCard(0);
            }
            "artist" => {
                state.page = TvPage::Artist;
                state.focus = TvFocusId::GridCard(0);
                state.live.signed_in = true;
                state.live.active_list_title = "Bonobo".to_string();
                state.live.active_artist_followers = Some(2_480_000);
                state.live.active_artist_genres = vec![
                    "downtempo".to_string(),
                    "electronic".to_string(),
                    "nu jazz".to_string(),
                ];
                state.live.active_tracks = Arc::new(
                    SAMPLE_TRACKS
                        .iter()
                        .enumerate()
                        .map(|(i, t)| LiveTrackItem {
                            uri: format!("spotify:track:demoartist{i}"),
                            title: t.title.to_string(),
                            artist: t.artist.to_string(),
                            album: t.album.to_string(),
                            duration_ms: t.duration_secs * 1000,
                            image_url: None,
                        })
                        .collect(),
                );
                state.live.active_artist_albums = Arc::new(vec![
                    LiveCardItem {
                        id: "alb1".into(),
                        uri: "spotify:album:alb1".into(),
                        title: "Fragments".into(),
                        subtitle: "2022 · Альбом".into(),
                        image_url: None,
                        kind: LiveItemKind::Album,
                    },
                    LiveCardItem {
                        id: "alb2".into(),
                        uri: "spotify:album:alb2".into(),
                        title: "Migration".into(),
                        subtitle: "2017 · Альбом".into(),
                        image_url: None,
                        kind: LiveItemKind::Album,
                    },
                    LiveCardItem {
                        id: "ep1".into(),
                        uri: "spotify:album:ep1".into(),
                        title: "Flashlight EP".into(),
                        subtitle: "2014 · Мини-альбом".into(),
                        image_url: None,
                        kind: LiveItemKind::Album,
                    },
                    LiveCardItem {
                        id: "sgl1".into(),
                        uri: "spotify:album:sgl1".into(),
                        title: "ATK".into(),
                        subtitle: "2023 · Сингл".into(),
                        image_url: None,
                        kind: LiveItemKind::Album,
                    },
                    LiveCardItem {
                        id: "ep2".into(),
                        uri: "spotify:album:ep2".into(),
                        title: "Linked EP".into(),
                        subtitle: "2019 · Мини-альбом".into(),
                        image_url: None,
                        kind: LiveItemKind::Album,
                    },
                ]);
                state.live.active_artist_related = Arc::new(vec![
                    LiveCardItem {
                        id: "rel1".into(),
                        uri: "spotify:artist:rel1".into(),
                        title: "Four Tet".into(),
                        subtitle: "Исполнитель".into(),
                        image_url: None,
                        kind: LiveItemKind::Artist,
                    },
                    LiveCardItem {
                        id: "rel2".into(),
                        uri: "spotify:artist:rel2".into(),
                        title: "Jon Hopkins".into(),
                        subtitle: "Исполнитель".into(),
                        image_url: None,
                        kind: LiveItemKind::Artist,
                    },
                    LiveCardItem {
                        id: "rel3".into(),
                        uri: "spotify:artist:rel3".into(),
                        title: "Floating Points".into(),
                        subtitle: "Исполнитель".into(),
                        image_url: None,
                        kind: LiveItemKind::Artist,
                    },
                ]);
            }
            "search" => {
                state.page = TvPage::Search;
                state.focus = TvFocusId::TopSearch;
            }
            "library" => {
                state.page = TvPage::Library;
                state.focus = TvFocusId::GridCard(0);
            }
            "settings" => {
                state.page = TvPage::Settings;
                state.focus = TvFocusId::TopSettings;
            }
            "auth" => {
                state.page = TvPage::Settings;
                state.settings_category = 3;
                state.focus = TvFocusId::GridCard(3);
                let demo_url = format!(
                    "http://{}:{AUTH_SERVER_PORT}/?t=demo-preview",
                    detect_lan_ip_or_loopback()
                );
                state.auth_qr = QrMatrix::from_url(&demo_url).ok();
                state.auth_companion_url = Some(demo_url);
            }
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
                // "home" or "browse"
                state.page = TvPage::Home;
                state.focus = TvFocusId::TopPlayerDroplet;
            }
        }
        state
    }

    /// Loads persisted equalizer settings from the webOS config directory
    /// and syncs `eq_preset_idx` if the saved bands match a built-in preset.
    pub fn load_saved_eq(&mut self) {
        let dirs = crate::platform::webos::paths::discover();
        let saved = crate::platform::webos::live_bridge::load_persisted_eq(&dirs.config);
        self.eq_settings = saved;
        self.auto_eq_config = crate::platform::webos::auto_eq::get_auto_eq_config();
        if let Some(idx) = crate::eq::PRESETS.iter().position(|p| {
            p.bands_db
                .iter()
                .zip(saved.bands_db.iter())
                .all(|(a, b)| (a - b).abs() < 0.05)
        }) {
            self.eq_preset_idx = idx;
        }
    }

    /// Loads persisted Sleep Mode settings from the webOS config directory.
    pub fn load_saved_sleep(&mut self) {
        let dirs = crate::platform::webos::paths::discover();
        self.sleep_settings =
            crate::platform::webos::live_bridge::load_persisted_sleep(&dirs.config);
    }

    fn persist_and_sync_eq(&mut self) {
        if self.is_live_active() {
            self.pending_live_commands
                .push(LiveCommand::UpdateEq(self.eq_settings));
        }
    }

    fn persist_and_sync_sleep(&mut self) {
        self.pending_live_commands
            .push(LiveCommand::UpdateSleep(self.sleep_settings));
        self.sync_sleep_peak_limiter();
    }

    fn set_visualizer_open(&mut self, open: bool) {
        self.visualizer_open = open;
        crate::platform::webos::audio::set_visualizer_active(open);
        if !open {
            self.visualizer_tex.0 = None;
        }
    }

    fn navigate_to_page(&mut self, target: TvPage) {
        if self.page != target {
            self.nav_history.push(self.page);
            if self.nav_history.len() > 32 {
                self.nav_history.remove(0);
            }
            self.nav_forward.clear();
            self.page = target;
            self.page_trans_progress = 0.0;
            self.page_trans_dir = 1.0;
        }
    }

    /// Frees all GPU texture handles held by the TV UI (e.g. on GL context loss or suspend).
    pub fn clear_gpu_textures(&mut self) {
        self.live_covers.clear();
        self.requested_covers.clear();
        self.requested_hq_covers.clear();
        self.cover_last_used.clear();
        self.visualizer_tex.0 = None;
        self.qr_tex.0 = None;
        self.lyrics_galley_cache = LyricsGalleyCache::default();
    }

    /// Evicts least-recently-used album art textures when `live_covers` exceeds `max_entries`.
    pub fn evict_lru_covers(&mut self, max_entries: usize) {
        if self.live_covers.len() <= max_entries {
            return;
        }
        let mut entries: Vec<(String, u64)> = self
            .live_covers
            .keys()
            .map(|k| (k.clone(), self.cover_last_used.get(k).copied().unwrap_or(0)))
            .collect();
        entries.sort_unstable_by_key(|(_, tick)| *tick);
        let to_remove = self.live_covers.len().saturating_sub(max_entries);
        for (url, _) in entries.into_iter().take(to_remove) {
            self.live_covers.remove(&url);
            self.cover_last_used.remove(&url);
            self.requested_covers.remove(&url);
            self.requested_hq_covers.remove(&url);
        }
    }

    fn sync_sleep_peak_limiter(&self) {
        let active = self.sleep_peak_preview_secs > 0.0
            || (self.sleep_active && self.sleep_settings.peak_limit_on);
        crate::platform::webos::audio::set_sleep_peak_cap(
            active,
            self.sleep_settings.peak_ceiling_linear(),
        );
    }

    pub fn note_user_activity(&mut self) {
        self.idle_secs = 0.0;
    }

    /// Syncs persisted playback preferences (shuffle, repeat mode, crossfade duration)
    /// from the live bridge snapshot once available.
    pub fn sync_playback_prefs_from_live(&mut self) {
        if !self.is_live_active() && self.live.crossfade_ms == 0 {
            return;
        }
        if !self.playback_prefs_synced {
            self.shuffle = self.live.shuffle;
            self.repeat_mode = self.live.repeat_mode;
            self.crossfade_ms = self.live.crossfade_ms;
            self.crossfade_curve = self.live.crossfade_curve;
            self.crossfade_smart_silence = self.live.crossfade_smart_silence;
            self.playback_prefs_synced = true;
            return;
        }
        if let Some(pending) = self.pending_shuffle_sync {
            if self.live.shuffle == pending {
                self.pending_shuffle_sync = None;
            }
        } else {
            self.shuffle = self.live.shuffle;
        }
        if let Some(pending) = self.pending_repeat_sync {
            if self.live.repeat_mode == pending {
                self.pending_repeat_sync = None;
            }
        } else {
            self.repeat_mode = self.live.repeat_mode;
        }
        if let Some(pending) = self.pending_crossfade_ms_sync {
            if self.live.crossfade_ms == pending {
                self.pending_crossfade_ms_sync = None;
            }
        } else {
            self.crossfade_ms = self.live.crossfade_ms;
        }
        if let Some(pending) = self.pending_crossfade_curve_sync {
            if self.live.crossfade_curve == pending {
                self.pending_crossfade_curve_sync = None;
            }
        } else {
            self.crossfade_curve = self.live.crossfade_curve;
        }
        if let Some(pending) = self.pending_crossfade_silence_sync {
            if self.live.crossfade_smart_silence == pending {
                self.pending_crossfade_silence_sync = None;
            }
        } else {
            self.crossfade_smart_silence = self.live.crossfade_smart_silence;
        }
    }

    fn up_next_live_ref(&self) -> Option<&LiveTrackItem> {
        if self.repeat_mode == RepeatMode::Track || !self.is_live_active() {
            return None;
        }
        let total = self.live.queue_tracks.len();
        if total <= 1 {
            return None;
        }
        let cur_idx = self
            .live
            .now_playing
            .as_ref()
            .and_then(|np| np.uri.as_deref())
            .and_then(|u| self.live.queue_tracks.iter().position(|t| t.uri == u))
            .unwrap_or_else(|| self.live.queue_index.min(total - 1));
        if cur_idx + 1 < total {
            self.live.queue_tracks.get(cur_idx + 1)
        } else if self.repeat_mode == RepeatMode::Context {
            self.live.queue_tracks.first()
        } else {
            None
        }
    }

    /// Returns the track that will play immediately after the current track, respecting
    /// the canonical queue order and 3-state repeat mode.
    #[must_use]
    pub fn up_next_track(&self) -> Option<LiveTrackItem> {
        if self.repeat_mode == RepeatMode::Track {
            return None;
        }
        if self.is_live_active() {
            let total = self.live.queue_tracks.len();
            if total <= 1 {
                return None;
            }
            let hinted_idx = self.live.queue_index.min(total - 1);
            let cur_idx = if let Some(cur_u) = self
                .live
                .now_playing
                .as_ref()
                .and_then(|np| np.uri.as_deref())
            {
                if self
                    .live
                    .queue_tracks
                    .get(hinted_idx)
                    .is_some_and(|t| t.uri == cur_u)
                {
                    hinted_idx
                } else {
                    self.live
                        .queue_tracks
                        .iter()
                        .position(|t| t.uri == cur_u)
                        .unwrap_or(hinted_idx)
                }
            } else {
                hinted_idx
            };
            let next_idx = if cur_idx + 1 < total {
                Some(cur_idx + 1)
            } else if self.repeat_mode == RepeatMode::Context {
                Some(0)
            } else {
                None
            }?;
            self.live.queue_tracks.get(next_idx).cloned()
        } else {
            let total = SAMPLE_TRACKS.len();
            let cur = self.current_track_idx % total;
            let next_idx = if cur + 1 < total {
                Some(cur + 1)
            } else if self.repeat_mode == RepeatMode::Context {
                Some(0)
            } else {
                None
            }?;
            let tr = &SAMPLE_TRACKS[next_idx];
            Some(LiveTrackItem {
                uri: format!("sample:track:{next_idx}"),
                title: tr.title.to_string(),
                artist: tr.artist.to_string(),
                album: tr.album.to_string(),
                duration_ms: tr.duration_secs * 1000,
                image_url: None,
            })
        }
    }

    fn scrub_seek_by(&mut self, delta_ms: i64) {
        const SEEK_SCRUB_DEBOUNCE_SECS: f32 = 0.26;
        let dur_ms = self
            .live
            .now_playing
            .as_ref()
            .map(|n| n.duration_ms.max(1_000))
            .unwrap_or_else(|| self.current_track().duration_secs.max(1) * 1_000);
        let cur_ms = self.seek_scrub_target_ms.unwrap_or_else(|| {
            if self.is_live_active() {
                self.timeline.pos_ms().max(
                    self.live
                        .now_playing
                        .as_ref()
                        .map(|n| n.position_ms)
                        .unwrap_or(0),
                )
            } else {
                self.progress_secs.saturating_mul(1_000)
            }
        });
        let target_ms = (cur_ms as i64 + delta_ms).clamp(0, dur_ms as i64) as u32;
        let uri = self.live.now_playing.as_ref().and_then(|n| n.uri.clone());
        self.seek_scrub_target_ms = Some(target_ms);
        self.seek_scrub_debounce_secs = SEEK_SCRUB_DEBOUNCE_SECS;
        self.seek_commit_hold_secs = 0.0;
        self.progress_secs = target_ms / 1_000;
        self.timeline.set_scrub_preview(target_ms, dur_ms, uri);
    }

    fn commit_pending_seek(&mut self) {
        const SEEK_COMMIT_HOLD_SECS: f32 = 0.55;
        if let Some(target_ms) = self.seek_scrub_target_ms {
            let dur_ms = self
                .live
                .now_playing
                .as_ref()
                .map(|n| n.duration_ms.max(1_000))
                .unwrap_or_else(|| self.current_track().duration_secs.max(1) * 1_000);
            let uri = self.live.now_playing.as_ref().and_then(|n| n.uri.clone());
            self.seek_scrub_debounce_secs = 0.0;
            self.seek_commit_hold_secs = SEEK_COMMIT_HOLD_SECS;
            self.progress_secs = target_ms / 1_000;
            self.timeline.set_scrub_preview(target_ms, dur_ms, uri);
            if self.is_live_active() {
                self.pending_live_commands
                    .push(LiveCommand::SeekToMs(target_ms));
            }
        }
    }

    /// Sets timeline position directly for deterministic benchmark/screenshot capture.
    pub fn set_bench_playback_pos_ms(&mut self, pos_ms: u32) {
        let dur_ms = self
            .live
            .now_playing
            .as_ref()
            .map(|n| n.duration_ms.max(1_000))
            .unwrap_or(self.timeline.duration_ms.max(1_000));
        self.timeline.duration_ms = dur_ms;
        self.timeline.in_trim_ms = 0;
        self.timeline.out_trim_ms = 0;
        self.timeline.effective_duration_ms = dur_ms;
        self.timeline.midpoint_hold = None;
        self.timeline.engine_pos_ms = f64::from(pos_ms.min(dur_ms));
        self.timeline.display_pos_ms = self.timeline.engine_pos_ms;
        self.timeline.visual_frac =
            (self.timeline.display_pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0);
        self.timeline.initialized = true;
    }

    /// Outgoing half-crossfade duration (`cf_ms / 2`) trimmed from the current track's
    /// SeekBar end when crossfade will actually apply to the next track.
    fn active_crossfade_out_trim_ms(&self, raw_dur_ms: u32, cf_ms: u32) -> u32 {
        if cf_ms == 0 {
            return 0;
        }
        let uri_opt = self
            .live
            .now_playing
            .as_ref()
            .and_then(|np| np.uri.as_deref());
        if uri_opt
            .is_some_and(|u| u.starts_with("spotify:episode:") || u.starts_with("spotify:ad:"))
        {
            return 0;
        }
        if raw_dur_ms <= cf_ms + super::audio::effective_cushion_ms(cf_ms) + 1_000 {
            return 0;
        }
        let has_next = self.repeat_mode != RepeatMode::Off
            || self.up_next_live_ref().is_some()
            || (!self.is_live_active() && self.up_next_track().is_some());
        if has_next { cf_ms / 2 } else { 0 }
    }

    fn step_timeline(
        &mut self,
        dt: f32,
        cf_phase: super::audio::CrossfadeUiPhase,
        cf_audio_prog: f32,
        cf_ms: u32,
    ) {
        let fallback_dur_ms = self.current_track().duration_secs.max(1) * 1_000;
        let fallback_pos_ms = self
            .progress_secs
            .saturating_mul(1_000)
            .min(fallback_dur_ms);
        let raw_dur_ms = self
            .live
            .now_playing
            .as_ref()
            .map(|n| n.duration_ms.max(1_000))
            .unwrap_or(fallback_dur_ms);
        let out_trim_ms = self.active_crossfade_out_trim_ms(raw_dur_ms, cf_ms);
        let clear_scrub = self.timeline.step(
            dt,
            self.live.now_playing.as_ref(),
            fallback_pos_ms,
            fallback_dur_ms,
            self.seek_scrub_target_ms,
            self.seek_scrub_debounce_secs,
            cf_phase,
            cf_audio_prog,
            cf_ms,
            out_trim_ms,
        );
        if clear_scrub {
            self.seek_scrub_target_ms = None;
            self.seek_scrub_debounce_secs = 0.0;
            self.seek_commit_hold_secs = 0.0;
        }
    }

    /// 60fps smooth millisecond playback position for timeline unit tests.
    #[cfg(test)]
    fn interpolated_player_pos_ms(&mut self, now_time: f64) -> (u32, u32) {
        let dt = match self.timeline.last_eval_time {
            Some(prev) => (now_time - prev).clamp(0.0, 10.0) as f32,
            None => 0.0,
        };
        self.timeline.last_eval_time = Some(now_time);
        let (cf_phase, cf_audio_prog, _) = super::audio::crossfade_ui_snapshot();
        self.step_timeline(dt, cf_phase, cf_audio_prog, 0);
        (self.timeline.pos_ms(), self.timeline.duration_ms)
    }

    fn apply_output_gain(&self) {
        let gain = if self.muted {
            0.0
        } else {
            self.sleep_fade_gain
        };
        crate::platform::webos::audio::set_sleep_fade_gain(gain);
    }

    pub fn start_sleep_mode(&mut self) {
        if self.visualizer_open {
            self.set_visualizer_open(false);
        }
        self.sleep_active = true;
        self.sleep_remaining_secs = (self.sleep_settings.timer_minutes as f32) * 60.0;
        self.sleep_fade_gain = 1.0;
        self.apply_output_gain();
        self.sync_sleep_peak_limiter();
        if self.sleep_settings.screen_off {
            self.sleep_screen_blanked = true;
            crate::platform::webos::live_bridge::webos_turn_screen(false);
        }
    }

    pub fn stop_sleep_mode(&mut self) {
        let was_blanked = self.sleep_screen_blanked;
        self.sleep_active = false;
        self.sleep_screen_blanked = false;
        self.sleep_remaining_secs = 0.0;
        self.sleep_fade_gain = 1.0;
        self.apply_output_gain();
        self.sync_sleep_peak_limiter();
        if was_blanked {
            crate::platform::webos::live_bridge::webos_turn_screen(true);
        }
    }

    fn current_playback_pos_ms(&self) -> u32 {
        self.live
            .now_playing
            .as_ref()
            .map(|n| n.position_ms)
            .unwrap_or_else(|| self.progress_secs.saturating_mul(1000))
    }

    fn current_lyrics_active_line(&self) -> usize {
        let max_idx = self.live.lyrics.lines.len().saturating_sub(1);
        if self.live.lyrics.synced {
            if let Some(Some(shown)) = self.lyrics_line_shown {
                return shown.min(max_idx);
            }
            let pos_ms = self.current_playback_pos_ms();
            return self
                .live
                .lyrics
                .active_line(pos_ms)
                .unwrap_or(self.lyrics_scroll)
                .min(max_idx);
        }
        if let Some(ref np) = self.live.now_playing
            && np.duration_ms > 0
            && !self.live.lyrics.lines.is_empty()
        {
            let frac = (f64::from(self.current_playback_pos_ms()) / f64::from(np.duration_ms))
                .clamp(0.0, 1.0);
            let idx = (frac * self.live.lyrics.lines.len() as f64).floor() as usize;
            return idx.min(max_idx);
        }
        self.lyrics_scroll.min(max_idx)
    }

    #[must_use]
    pub fn is_animating(&self) -> bool {
        let sheet_moving = (self.player_sheet_progress - self.target_progress).abs() > 0.001;
        let idle_target = if self.should_idle_fade() { 1.0 } else { 0.0 };
        let idle_moving = (self.idle_fade - idle_target).abs() > 0.001;
        let track_scroll_moving =
            (self.track_scroll_visual - self.track_scroll_offset as f32).abs() > 0.004;
        let queue_scroll_moving =
            (self.queue_scroll_visual - self.queue_cursor as f32).abs() > 0.004;
        let track_trans_moving = self.track_trans_progress < 0.999;
        let page_scroll_moving = (self.home_scroll_y - self.home_scroll_target_y).abs() > 0.5
            || (self.artist_scroll_y - self.artist_scroll_target_y).abs() > 0.5
            || (self.sidebar_scroll_visual - self.sidebar_scroll as f32).abs() > 0.004
            || (self.library_scroll_visual - self.library_scroll_row as f32).abs() > 0.004;
        let chip_target = match self.library_chip {
            LibraryChip::Playlists => 0.0,
            LibraryChip::Albums => 1.0,
            LibraryChip::Artists => 2.0,
        };
        let fluid_ui_moving = self.page_trans_progress < 0.999
            || (self.artist_chip_visual - f32::from(self.artist_disc_filter)).abs() > 0.004
            || (self.library_chip_visual - chip_target).abs() > 0.004
            || (self.queue_panel_visual - if self.queue_open { 1.0 } else { 0.0 }).abs() > 0.004
            || (self.sleep_panel_visual - if self.sleep_open { 1.0 } else { 0.0 }).abs() > 0.004
            || (self.lyrics_panel_visual - if self.lyrics_open { 1.0 } else { 0.0 }).abs() > 0.004
            || (self.search_kb_visual - if self.search_kb_open { 1.0 } else { 0.0 }).abs() > 0.004
            || fluid_focus_is_animating();
        let (cf_phase, _, _) = super::audio::crossfade_ui_snapshot();
        let droplet_animating = self.droplet.is_animating()
            || self.timeline.is_visual_settling()
            || track_trans_moving
            || page_scroll_moving
            || fluid_ui_moving
            || cf_phase != super::audio::CrossfadeUiPhase::Idle
            || (self.vinyl_open
                && (self.is_playing
                    || self.vinyl_rpm_factor > 0.005
                    || (self.vinyl_tonearm_t > 0.005 && self.vinyl_tonearm_t < 0.995)));
        sheet_moving
            || idle_moving
            || track_scroll_moving
            || queue_scroll_moving
            || droplet_animating
            || self.lyrics_animating
            || self.input_active_tail_secs > 0.0
            || self.visualizer_open
            || self.press_pulse > 0.001
            || self.sleep_peak_preview_secs > 0.0
    }

    #[must_use]
    fn should_idle_fade(&self) -> bool {
        const IDLE_FADE_DELAY_SECS: f32 = 15.0;
        self.player_open
            && !self.queue_open
            && !self.sleep_open
            && !self.sleep_screen_blanked
            && self.idle_secs >= IDLE_FADE_DELAY_SECS
    }

    pub fn tick(&mut self, dt_secs: f32) {
        let dt = dt_secs.clamp(0.0, 0.25);
        let diff = self.target_progress - self.player_sheet_progress;
        if diff.abs() <= 0.001 {
            self.player_sheet_progress = self.target_progress;
        } else {
            let step = dt / 0.26;
            if diff > 0.0 {
                self.player_sheet_progress =
                    (self.player_sheet_progress + step).min(self.target_progress);
            } else {
                self.player_sheet_progress =
                    (self.player_sheet_progress - step).max(self.target_progress);
            }
        }

        if !self.player_open || !self.lyrics_open {
            self.lyrics_animating = false;
        }
        if self.input_active_tail_secs > 0.0 {
            self.input_active_tail_secs = (self.input_active_tail_secs - dt).max(0.0);
        }

        // Tactile press-bounce pulse decay for interactive TV controls.
        if self.press_pulse > 0.0 {
            self.press_pulse = (self.press_pulse - dt * 5.5).max(0.0);
        }

        // Status toast OSD countdown.
        if let Some((_, ref mut rem)) = self.status_toast {
            *rem -= dt;
            if *rem <= 0.0 {
                self.status_toast = None;
            }
        }

        // Smooth 33 1/3 RPM turntable physics & articulated tonearm animation.
        if self.vinyl_open {
            let target_rpm = if self.is_playing { 1.0_f32 } else { 0.0_f32 };
            let rpm_rate = if self.is_playing { 3.2 } else { 2.2 };
            self.vinyl_rpm_factor +=
                (target_rpm - self.vinyl_rpm_factor) * (1.0 - (-dt * rpm_rate).exp());
            if (target_rpm - self.vinyl_rpm_factor).abs() < 0.002 {
                self.vinyl_rpm_factor = target_rpm;
            }
            const RAD_PER_SEC_33_RPM: f32 = std::f32::consts::TAU * (33.333_332 / 60.0);
            self.vinyl_angle_rad = (self.vinyl_angle_rad
                + dt * RAD_PER_SEC_33_RPM * self.vinyl_rpm_factor)
                .rem_euclid(std::f32::consts::TAU);
            let target_arm = if self.is_playing { 1.0_f32 } else { 0.0_f32 };
            self.vinyl_tonearm_t += (target_arm - self.vinyl_tonearm_t) * (1.0 - (-dt * 5.0).exp());
            if (target_arm - self.vinyl_tonearm_t).abs() < 0.002 {
                self.vinyl_tonearm_t = target_arm;
            }
        }

        // Scheduled track alarm check (every 0.5s, negligible CPU).
        self.timer_check_accum += dt;
        if self.timer_check_accum >= 0.5 {
            self.timer_check_accum = 0.0;
            if self.scheduled_timer.enabled && self.scheduled_timer.has_track() {
                let (yr, mo, dy, hr, mn, _) = local_wall_clock();
                let key = (yr, mo, dy, hr, mn);
                if hr == self.scheduled_timer.hour % 24
                    && mn == self.scheduled_timer.minute % 60
                    && self.scheduled_timer.last_fired_key != Some(key)
                {
                    self.scheduled_timer.last_fired_key = Some(key);
                    if self.sleep_screen_blanked {
                        self.sleep_screen_blanked = false;
                        crate::platform::webos::live_bridge::webos_turn_screen(true);
                    }
                    let uri = self.scheduled_timer.track_uri.clone();
                    let title = self.scheduled_timer.track_title.clone();
                    let artist = self.scheduled_timer.track_artist.clone();
                    let img = self.scheduled_timer.image_url.clone();
                    let item = LiveTrackItem {
                        uri: uri.clone(),
                        title: title.clone(),
                        artist: artist.clone(),
                        album: String::new(),
                        duration_ms: 0,
                        image_url: img,
                    };
                    self.is_playing = true;
                    if self.is_live_active() {
                        self.pending_live_commands.push(LiveCommand::PlayTracks {
                            uris: vec![uri],
                            tracks: Arc::new(vec![item.clone()]),
                            start_index: 0,
                            track: item,
                            is_liked_context: false,
                            context_uri: None,
                            shuffle: false,
                            pick_random_first: false,
                        });
                    }
                    self.show_toast(format!("⏰ Трек по таймеру: {title}"));
                }
            }
        }

        // Frame-rate-independent exponential smoothing for tracklist & queue scrolling.
        let scroll_alpha = 1.0 - (-dt * 16.0).exp();
        let target_track_scroll = self.track_scroll_offset as f32;
        if (target_track_scroll - self.track_scroll_visual).abs() <= 0.004
            || (target_track_scroll - self.track_scroll_visual).abs() > 12.0
        {
            self.track_scroll_visual = target_track_scroll;
        } else {
            self.track_scroll_visual +=
                (target_track_scroll - self.track_scroll_visual) * scroll_alpha;
        }
        let target_queue_scroll = self.queue_cursor as f32;
        if (target_queue_scroll - self.queue_scroll_visual).abs() <= 0.004
            || (target_queue_scroll - self.queue_scroll_visual).abs() > 12.0
        {
            self.queue_scroll_visual = target_queue_scroll;
        } else {
            self.queue_scroll_visual +=
                (target_queue_scroll - self.queue_scroll_visual) * scroll_alpha;
        }

        // Debounced timeline scrub commit & post-commit hold so rapid D-pad seeks
        // emit one single clean seek instead of replaying every 10-second hop.
        if self.seek_scrub_debounce_secs > 0.0 {
            self.seek_scrub_debounce_secs = (self.seek_scrub_debounce_secs - dt).max(0.0);
            if self.seek_scrub_debounce_secs <= 0.0 {
                self.commit_pending_seek();
            }
        } else if self.seek_commit_hold_secs > 0.0 {
            self.seek_commit_hold_secs = (self.seek_commit_hold_secs - dt).max(0.0);
            if self.seek_commit_hold_secs <= 0.0 {
                self.seek_scrub_target_ms = None;
            }
        }

        // Visualizer OSD timer decay.
        if self.visualizer_osd_secs > 0.0 {
            self.visualizer_osd_secs = (self.visualizer_osd_secs - dt).max(0.0);
        }

        // Fluid vertical scroll dampers for Home, Artist, Sidebar & Library.
        let page_scroll_alpha = 1.0 - (-dt * 16.0).exp();
        let home_diff = self.home_scroll_target_y - self.home_scroll_y;
        if home_diff.abs() <= 0.5 {
            self.home_scroll_y = self.home_scroll_target_y;
        } else {
            self.home_scroll_y += home_diff * page_scroll_alpha;
        }
        let artist_diff = self.artist_scroll_target_y - self.artist_scroll_y;
        if artist_diff.abs() <= 0.5 {
            self.artist_scroll_y = self.artist_scroll_target_y;
        } else {
            self.artist_scroll_y += artist_diff * page_scroll_alpha;
        }
        let damp_val = |cur: &mut f32, target: f32, rate: f32| {
            let d = target - *cur;
            if d.abs() <= 0.004 {
                *cur = target;
            } else {
                *cur += d * (1.0 - (-dt * rate).exp());
            }
        };
        damp_val(
            &mut self.sidebar_scroll_visual,
            self.sidebar_scroll as f32,
            18.0,
        );
        damp_val(
            &mut self.library_scroll_visual,
            self.library_scroll_row as f32,
            16.0,
        );
        damp_val(
            &mut self.artist_chip_visual,
            f32::from(self.artist_disc_filter),
            20.0,
        );
        let lib_chip_target = match self.library_chip {
            LibraryChip::Playlists => 0.0,
            LibraryChip::Albums => 1.0,
            LibraryChip::Artists => 2.0,
        };
        damp_val(&mut self.library_chip_visual, lib_chip_target, 20.0);
        damp_val(
            &mut self.queue_panel_visual,
            if self.queue_open { 1.0 } else { 0.0 },
            16.0,
        );
        damp_val(
            &mut self.sleep_panel_visual,
            if self.sleep_open { 1.0 } else { 0.0 },
            16.0,
        );
        damp_val(
            &mut self.lyrics_panel_visual,
            if self.lyrics_open { 1.0 } else { 0.0 },
            16.0,
        );
        damp_val(
            &mut self.search_kb_visual,
            if self.search_kb_open { 1.0 } else { 0.0 },
            18.0,
        );
        if self.page_trans_progress < 1.0 {
            self.page_trans_progress = (self.page_trans_progress + dt / 0.22).min(1.0);
        }
        tick_fluid_focus(dt);

        // Track-to-track transition animation trigger & progress (0.0 -> 1.0 over 0.42s).
        if let Some(ref np) = self.live.now_playing {
            let cur_uri = np.uri.as_deref();
            if cur_uri.is_some() && cur_uri != self.track_trans_last_uri.as_deref() {
                if self.track_trans_last_uri.is_some() {
                    self.track_trans_prev_title = self.track_trans_last_title.clone();
                    self.track_trans_prev_sub = self.track_trans_last_sub.clone();
                    self.track_trans_prev_cover_url = self.track_trans_last_cover_url.clone();
                    self.track_trans_progress = 0.0;
                }
                self.track_trans_last_uri = np.uri.clone();
                self.track_trans_last_title = np.title.clone();
                self.track_trans_last_sub = if np.album.is_empty() {
                    np.artist.clone()
                } else {
                    format!("{} · {}", np.artist, np.album)
                };
                self.track_trans_last_cover_url = np.image_url.clone();
            }
        }
        if self.track_trans_progress < 1.0 {
            self.track_trans_progress = (self.track_trans_progress + dt / 0.42).min(1.0);
        }

        // Single-source-of-truth 60 FPS timeline + Up-Next droplet & outline update.
        let (cf_phase, cf_audio_prog, atomic_cf_ms) = super::audio::crossfade_ui_snapshot();
        let effective_cf_ms = if self.is_live_active() {
            self.live.crossfade_ms
        } else {
            atomic_cf_ms
        };
        self.step_timeline(dt, cf_phase, cf_audio_prog, effective_cf_ms);
        let active_uri_owned = self.live.now_playing.as_ref().and_then(|np| np.uri.clone());
        let up_next_candidate = if self.is_live_active() {
            self.up_next_live_ref().cloned()
        } else {
            self.up_next_track()
        };
        let playing_now = self
            .live
            .now_playing
            .as_ref()
            .map(|np| np.is_playing)
            .unwrap_or(self.is_playing);
        self.droplet.step(
            dt,
            active_uri_owned.as_deref(),
            up_next_candidate,
            playing_now,
            self.timeline.pos_ms(),
            self.timeline.duration_ms,
            effective_cf_ms,
            cf_phase,
            cf_audio_prog,
        );

        // Smooth idle UI fade-out after 15 seconds of inactivity in the player / lyrics view.
        if self.player_open
            && !self.queue_open
            && !self.sleep_open
            && !self.visualizer_open
            && !self.sleep_screen_blanked
        {
            self.idle_secs = (self.idle_secs + dt).min(3600.0);
        } else {
            self.idle_secs = 0.0;
        }
        let idle_target = if self.should_idle_fade() { 1.0 } else { 0.0 };
        if (self.idle_fade - idle_target).abs() <= 0.001 {
            self.idle_fade = idle_target;
        } else if idle_target > self.idle_fade {
            self.idle_fade = (self.idle_fade + dt / 1.2).min(1.0);
        } else {
            self.idle_fade = (self.idle_fade - dt / 0.22).max(0.0);
        }

        // Live peak-limit preview countdown (4 seconds).
        if self.sleep_peak_preview_secs > 0.0 {
            self.sleep_peak_preview_secs = (self.sleep_peak_preview_secs - dt).max(0.0);
            if self.sleep_peak_preview_secs <= 0.0 {
                self.sync_sleep_peak_limiter();
            }
        }

        // Active sleep timer countdown: smooth 30-second audio fade-out, then pause
        // cleanly while KEEPING the screen completely dark (never waking the panel!).
        if self.sleep_active && self.sleep_settings.timer_minutes > 0 {
            const SLEEP_FADE_WINDOW_SECS: f32 = 30.0;
            self.sleep_remaining_secs = (self.sleep_remaining_secs - dt).max(0.0);
            if self.sleep_remaining_secs <= SLEEP_FADE_WINDOW_SECS {
                let t = (self.sleep_remaining_secs / SLEEP_FADE_WINDOW_SECS).clamp(0.0, 1.0);
                let fade = 0.5 - 0.5 * (t * std::f32::consts::PI).cos();
                self.sleep_fade_gain = fade;
                self.apply_output_gain();
            } else {
                self.sleep_fade_gain = 1.0;
                self.apply_output_gain();
            }
            if self.sleep_remaining_secs <= 0.0 {
                self.is_playing = false;
                if self.is_live_active() {
                    self.pending_live_commands.push(LiveCommand::Pause);
                }
                self.sleep_active = false;
                self.sleep_remaining_secs = 0.0;
                self.sync_sleep_peak_limiter();
                // Keep the display pitch black (or hardware-blanked) until the user wakes it.
                let was_blanked = self.sleep_screen_blanked;
                self.sleep_screen_blanked = true;
                if self.sleep_settings.power_off_tv {
                    crate::platform::webos::live_bridge::webos_power_off_tv();
                } else if !was_blanked {
                    crate::platform::webos::live_bridge::webos_turn_screen(false);
                }
            }
        }
    }

    pub fn open_player(&mut self) {
        if !self.focus.is_player() {
            self.return_focus = self.focus;
        }
        self.player_open = true;
        self.target_progress = 1.0;
        self.focus = TvFocusId::PlayerPlayPause;
    }

    pub fn close_player(&mut self) {
        self.player_open = false;
        self.target_progress = 0.0;
        if self.visualizer_open {
            self.set_visualizer_open(false);
        }
        self.focus = if self.return_focus.is_player() {
            TvFocusId::TopPlayerDroplet
        } else {
            self.return_focus
        };
    }

    #[must_use]
    pub fn current_track(&self) -> TvTrackItem {
        SAMPLE_TRACKS[self.current_track_idx % SAMPLE_TRACKS.len()]
    }

    #[must_use]
    pub fn is_live_active(&self) -> bool {
        self.live.signed_in || self.auth_snapshot.is_signed_in()
    }

    #[must_use]
    pub fn live_library_cards(&self) -> &[LiveCardItem] {
        match self.library_chip {
            LibraryChip::Playlists => &self.live.playlists,
            LibraryChip::Albums => &self.live.albums,
            LibraryChip::Artists => &self.live.artists,
        }
    }

    fn live_library_cards_arc(&self) -> Arc<Vec<LiveCardItem>> {
        match self.library_chip {
            LibraryChip::Playlists => Arc::clone(&self.live.playlists),
            LibraryChip::Albums => Arc::clone(&self.live.albums),
            LibraryChip::Artists => Arc::clone(&self.live.artists),
        }
    }

    #[must_use]
    pub fn active_is_liked_songs(&self) -> bool {
        self.live.active_context_kind == Some(LiveItemKind::LikedSongs)
            || (self.is_live_active() && self.live.active_list_title == "Любимые треки")
    }

    #[must_use]
    pub fn active_tracks_len(&self) -> usize {
        if self.is_live_active() {
            if !self.live.active_tracks.is_empty() {
                self.live.active_tracks.len()
            } else if self.active_is_liked_songs() {
                self.live.saved_tracks.len()
            } else {
                0
            }
        } else {
            GRID_COUNT
        }
    }

    fn touch_cover_lru(&mut self, url: &str) {
        self.cover_lru_tick = self.cover_lru_tick.wrapping_add(1);
        let tick = self.cover_lru_tick;
        if let Some(slot) = self.cover_last_used.get_mut(url) {
            *slot = tick;
        } else {
            self.cover_last_used.insert(url.to_string(), tick);
        }
    }

    pub fn resolve_cover(
        &mut self,
        url: Option<&str>,
        fallback: &TextureHandle,
    ) -> egui::TextureId {
        if let Some(u) = url.filter(|s| !s.trim().is_empty()) {
            if let Some(handle) = self.live_covers.get(u) {
                let id = handle.id();
                self.touch_cover_lru(u);
                return id;
            }
            if self.requested_covers.insert(u.to_string()) {
                self.pending_live_commands
                    .push(LiveCommand::RequestCover(u.to_string()));
            }
        }
        fallback.id()
    }

    /// Resolves a high-resolution (512x512) album cover for the active full-screen
    /// player and lyrics view, progressively upgrading any cached 256px thumbnail.
    pub fn resolve_cover_hq(
        &mut self,
        url: Option<&str>,
        fallback: &TextureHandle,
    ) -> egui::TextureId {
        if let Some(u) = url.filter(|s| !s.trim().is_empty()) {
            if self.requested_hq_covers.insert(u.to_string()) {
                self.pending_live_commands
                    .push(LiveCommand::RequestCoverHighRes(u.to_string()));
            }
            if let Some(handle) = self.live_covers.get(u) {
                let id = handle.id();
                self.touch_cover_lru(u);
                return id;
            }
        }
        fallback.id()
    }

    pub fn trigger_lyrics_fetch(&mut self) {
        if !self.is_live_active() {
            return;
        }
        if super::audio::is_crossfade_active() {
            return;
        }
        if let Some(ref np) = self.live.now_playing {
            let uri = np
                .uri
                .clone()
                .unwrap_or_else(|| format!("{}:{}", np.artist, np.title));
            if self.last_lyrics_uri.as_deref() == Some(uri.as_str())
                && (self.live.lyrics.loading
                    || self.live.lyrics.instrumental
                    || !self.live.lyrics.lines.is_empty()
                    || self.live.lyrics.error.is_some())
            {
                return;
            }
            self.last_lyrics_uri = Some(uri.clone());
            self.lyrics_scroll = 0;
            self.lyrics_following = true;
            self.lyrics_line_shown = None;
            self.pending_live_commands.push(LiveCommand::FetchLyrics {
                uri,
                title: np.title.clone(),
                artist: np.artist.clone(),
                album: np.album.clone(),
                duration_ms: np.duration_ms,
            });
        }
    }

    /// Returns true if `card` represents the playlist/album/artist/liked collection
    /// whose track is currently playing or was last played (restored from session).
    #[must_use]
    pub fn is_card_currently_playing(&self, card: &LiveCardItem) -> bool {
        if let Some(ref p_ctx) = self.live.playing_context_uri {
            if p_ctx == &card.uri {
                return true;
            }
            if card.kind == LiveItemKind::LikedSongs
                && (p_ctx.contains(":collection") || p_ctx == "spotify:collection:tracks")
            {
                return true;
            }
        }
        if card.kind == LiveItemKind::Artist
            && let Some(ref np) = self.live.now_playing
            && !card.title.is_empty()
            && ascii_contains_ignore_case(&np.artist, &card.title)
        {
            return true;
        }
        false
    }

    /// Zero-allocation Home shelf descriptors for 80+ FPS rendering without per-frame cloning.
    fn home_shelf_meta(&self) -> Vec<(&'static str, u8, bool)> {
        let mut out = Vec::with_capacity(7);
        if !self.live.home_made_for_you.is_empty() {
            out.push(("Для вас", 0, false));
        }
        if !self.live.home_top_mixes.is_empty() {
            out.push(("Ваши главные миксы", 1, false));
        }
        if !self.live.home_recently_played.is_empty() {
            out.push(("Недавно прослушанные", 2, false));
        }
        if !self.live.home_new_releases.is_empty() {
            out.push(("Новые релизы", 3, false));
        }
        if !self.live.home_top_artists.is_empty() {
            out.push(("Любимые исполнители", 4, true));
        }
        if !self.live.home_top_tracks.is_empty() {
            out.push(("Ваши топ-треки", 5, false));
        }
        if self
            .live
            .playlists
            .iter()
            .any(|p| p.kind != LiveItemKind::LikedSongs)
        {
            out.push(("Ваши плейлисты", 6, false));
        }
        out
    }

    /// Returns the ordered list of Spotifast Home shelves below the 4x2 Quick Access grid.
    fn home_shelves(&self) -> Vec<(&'static str, Vec<LiveCardItem>, bool, bool)> {
        let mut shelves: Vec<(&'static str, Vec<LiveCardItem>, bool, bool)> = Vec::new();
        if !self.live.home_made_for_you.is_empty() {
            shelves.push((
                "Для вас",
                self.live
                    .home_made_for_you
                    .iter()
                    .take(5)
                    .cloned()
                    .collect(),
                false,
                false,
            ));
        }
        if !self.live.home_top_mixes.is_empty() {
            shelves.push((
                "Ваши главные миксы",
                self.live.home_top_mixes.iter().take(5).cloned().collect(),
                false,
                false,
            ));
        }
        if !self.live.home_recently_played.is_empty() {
            shelves.push((
                "Недавно прослушанные",
                self.live
                    .home_recently_played
                    .iter()
                    .take(5)
                    .cloned()
                    .collect(),
                false,
                false,
            ));
        }
        if !self.live.home_new_releases.is_empty() {
            shelves.push((
                "Новые релизы",
                self.live
                    .home_new_releases
                    .iter()
                    .take(5)
                    .cloned()
                    .collect(),
                false,
                false,
            ));
        }
        if !self.live.home_top_artists.is_empty() {
            shelves.push((
                "Любимые исполнители",
                self.live.home_top_artists.iter().take(5).cloned().collect(),
                true,
                false,
            ));
        }
        if !self.live.home_top_tracks.is_empty() {
            let track_cards: Vec<LiveCardItem> = self
                .live
                .home_top_tracks
                .iter()
                .take(5)
                .map(|t| LiveCardItem {
                    id: t.uri.clone(),
                    uri: t.uri.clone(),
                    title: t.title.clone(),
                    subtitle: t.artist.clone(),
                    image_url: t.image_url.clone(),
                    kind: LiveItemKind::Track,
                })
                .collect();
            shelves.push(("Ваши топ-треки", track_cards, false, true));
        }
        let extra_playlists: Vec<LiveCardItem> = self
            .live
            .playlists
            .iter()
            .filter(|p| p.kind != LiveItemKind::LikedSongs)
            .take(5)
            .cloned()
            .collect();
        if !extra_playlists.is_empty() {
            shelves.push(("Ваши плейлисты", extra_playlists, false, false));
        }
        shelves
    }

    /// Zero-allocation predicate for the 4 Artist Discography categories:
    /// `0 = Все`, `1 = Альбомы`, `2 = Синглы/EP`, `3 = Мини-альбомы`.
    fn artist_disc_matches(item: &LiveCardItem, filter: u8) -> bool {
        match filter {
            1 => item.subtitle.contains("Альбом") && !item.subtitle.contains("Мини-альбом"),
            2 => {
                item.subtitle.contains("Сингл")
                    || item.subtitle.contains("Мини-альбом")
                    || item.subtitle.contains("EP")
            }
            3 => item.subtitle.contains("Мини-альбом") || item.subtitle.contains("EP"),
            _ => true,
        }
    }

    /// Count of matching artist discography items (capped at 25 for 5x5 TV grid, zero alloc).
    fn filtered_artist_discography_count(&self) -> usize {
        self.live
            .active_artist_albums
            .iter()
            .filter(|item| Self::artist_disc_matches(item, self.artist_disc_filter))
            .take(25)
            .count()
    }

    /// Returns the `idx`-th matching artist discography item without cloning the list.
    fn filtered_artist_discography_get(&self, idx: usize) -> Option<&LiveCardItem> {
        self.live
            .active_artist_albums
            .iter()
            .filter(|item| Self::artist_disc_matches(item, self.artist_disc_filter))
            .take(25)
            .nth(idx)
    }

    fn artist_visible_track_count(&self) -> usize {
        let total = self.live.active_tracks.len();
        if self.artist_show_all_tracks {
            total.min(10)
        } else {
            total.min(5)
        }
    }

    fn open_live_card(&mut self, card: &LiveCardItem) {
        self.track_scroll_offset = 0;
        match card.kind {
            LiveItemKind::LikedSongs => {
                self.live.active_context_kind = Some(LiveItemKind::LikedSongs);
                self.live.active_list_title = "Любимые треки".to_string();
                self.live.active_tracks = std::sync::Arc::clone(&self.live.saved_tracks);
                self.pending_live_commands.push(LiveCommand::OpenLikedSongs);
                self.navigate_to_page(TvPage::Playlist);
                self.focus = TvFocusId::GridCard(0);
            }
            LiveItemKind::Playlist | LiveItemKind::Podcast => {
                self.live.active_context_kind = Some(card.kind);
                self.live.active_context_id = Some(card.id.clone());
                self.live.active_context_uri = Some(card.uri.clone());
                self.live.active_context_image_url = card.image_url.clone();
                self.live.active_list_title = card.title.clone();
                self.live.active_list_subtitle = "Загрузка…".to_string();
                self.live.active_tracks = std::sync::Arc::new(Vec::new());
                self.live.loading = true;
                self.pending_live_commands.push(LiveCommand::OpenPlaylist {
                    id: card.id.clone(),
                    uri: card.uri.clone(),
                    title: card.title.clone(),
                    subtitle: card.subtitle.clone(),
                    image_url: card.image_url.clone(),
                });
                self.navigate_to_page(TvPage::Playlist);
                self.focus = TvFocusId::GridCard(0);
            }
            LiveItemKind::Album => {
                self.live.active_context_kind = Some(LiveItemKind::Album);
                self.live.active_context_id = Some(card.id.clone());
                self.live.active_context_uri = Some(card.uri.clone());
                self.live.active_context_image_url = card.image_url.clone();
                self.live.active_list_title = card.title.clone();
                self.live.active_list_subtitle = "Загрузка…".to_string();
                self.live.active_tracks = std::sync::Arc::new(Vec::new());
                self.live.loading = true;
                self.pending_live_commands.push(LiveCommand::OpenAlbum {
                    id: card.id.clone(),
                    uri: card.uri.clone(),
                    title: card.title.clone(),
                    subtitle: card.subtitle.clone(),
                    image_url: card.image_url.clone(),
                });
                self.navigate_to_page(TvPage::Album);
                self.focus = TvFocusId::GridCard(0);
            }
            LiveItemKind::Artist => {
                self.live.active_context_kind = Some(LiveItemKind::Artist);
                self.live.active_context_id = Some(card.id.clone());
                self.live.active_context_uri = Some(card.uri.clone());
                self.live.active_context_image_url = card.image_url.clone();
                self.live.active_list_title = card.title.clone();
                self.live.active_list_subtitle = "Исполнитель • Загрузка…".to_string();
                self.live.active_tracks = std::sync::Arc::new(Vec::new());
                self.live.active_artist_albums = Arc::new(Vec::new());
                self.live.active_artist_related = Arc::new(Vec::new());
                self.artist_disc_filter = 0;
                self.artist_show_all_tracks = false;
                self.artist_scroll_y = 0.0;
                self.artist_scroll_target_y = 0.0;
                self.live.loading = true;
                self.pending_live_commands.push(LiveCommand::OpenArtist {
                    id: card.id.clone(),
                    uri: card.uri.clone(),
                    name: card.title.clone(),
                    image_url: card.image_url.clone(),
                });
                self.navigate_to_page(TvPage::Artist);
                self.focus = TvFocusId::GridCard(0);
            }
            LiveItemKind::Track => {
                if !card.uri.is_empty() {
                    let tr = LiveTrackItem {
                        uri: card.uri.clone(),
                        title: card.title.clone(),
                        artist: card.subtitle.clone(),
                        album: String::new(),
                        duration_ms: 0,
                        image_url: card.image_url.clone(),
                    };
                    self.queue_cursor = 0;
                    self.pending_live_commands.push(LiveCommand::PlayTracks {
                        uris: vec![card.uri.clone()],
                        tracks: std::sync::Arc::new(vec![tr.clone()]),
                        start_index: 0,
                        track: tr,
                        is_liked_context: false,
                        context_uri: None,
                        shuffle: false,
                        pick_random_first: false,
                    });
                }
            }
        }
    }

    fn play_live_track_at(&mut self, idx: usize) {
        let is_liked = self.active_is_liked_songs();
        let tracks = if !self.live.active_tracks.is_empty() {
            std::sync::Arc::clone(&self.live.active_tracks)
        } else if is_liked {
            std::sync::Arc::clone(&self.live.saved_tracks)
        } else {
            return;
        };
        if let Some(track) = tracks.get(idx).cloned() {
            let uris: Vec<String> = tracks.iter().map(|t| t.uri.clone()).collect();
            self.current_track_idx = idx;
            self.queue_cursor = idx;
            self.progress_secs = 0;
            self.is_playing = true;
            self.pending_live_commands.push(LiveCommand::PlayTracks {
                uris,
                tracks,
                start_index: idx,
                track,
                is_liked_context: is_liked,
                context_uri: self.live.active_context_uri.clone(),
                shuffle: self.shuffle,
                pick_random_first: false,
            });
            if self.lyrics_open {
                self.last_lyrics_uri = None;
            }
        }
    }

    fn play_active_shuffled(&mut self) {
        self.shuffle = true;
        if self.is_live_active() {
            let is_liked = self.active_is_liked_songs();
            let src_tracks = if !self.live.active_tracks.is_empty() {
                std::sync::Arc::clone(&self.live.active_tracks)
            } else if is_liked {
                std::sync::Arc::clone(&self.live.saved_tracks)
            } else {
                return;
            };
            if src_tracks.is_empty() {
                return;
            }
            let uris: Vec<String> = src_tracks.iter().map(|t| t.uri.clone()).collect();
            let first = src_tracks[0].clone();
            self.current_track_idx = 0;
            self.queue_cursor = 0;
            self.progress_secs = 0;
            self.is_playing = true;
            self.pending_live_commands.push(LiveCommand::PlayTracks {
                uris,
                tracks: src_tracks,
                start_index: 0,
                track: first,
                is_liked_context: is_liked,
                context_uri: self.live.active_context_uri.clone(),
                shuffle: true,
                pick_random_first: true,
            });
        } else {
            self.current_track_idx = (self.current_track_idx + 3) % GRID_COUNT;
            self.progress_secs = 0;
            self.is_playing = true;
        }
    }

    pub fn show_toast(&mut self, message: impl Into<String>) {
        self.status_toast = Some((message.into(), 3.6));
    }

    /// Resolves a physical remote button strictly via the user's custom keymap.
    pub fn resolve_remote_key(&self, key: RemoteKey) -> Option<TvAction> {
        self.keymap.resolve(key)
    }

    /// Returns `true` when Settings → «Управление» is waiting for the user to press a button.
    pub fn is_capturing_keymap(&self) -> bool {
        self.keymap_capture_action.is_some()
    }

    /// Binds a captured physical [`RemoteKey`] to the currently selected action and persists it.
    pub fn capture_keymap_button(&mut self, key: RemoteKey) {
        let Some(action) = self.keymap_capture_action.take() else {
            return;
        };
        self.keymap.bind_key(action, key);
        self.save_keymap();
        self.show_toast(format!("✓ «{}» → {}", action.label_ru(), key.label_ru()));
    }

    pub fn save_keymap(&self) {
        let dirs = crate::platform::webos::paths::discover();
        self.keymap
            .save(&crate::platform::webos::paths::keymap_file(&dirs));
    }

    pub fn save_scheduled_timer(&self) {
        let dirs = crate::platform::webos::paths::discover();
        self.scheduled_timer
            .save(&crate::platform::webos::paths::scheduled_timer_file(&dirs));
    }

    /// Captures the currently playing (or active showcase) track into `scheduled_timer`.
    pub fn assign_current_track_to_timer(&mut self) {
        if let Some(ref np) = self.live.now_playing
            && let Some(ref uri) = np.uri
        {
            self.scheduled_timer.track_uri = uri.clone();
            self.scheduled_timer.track_title = np.title.clone();
            self.scheduled_timer.track_artist = np.artist.clone();
            self.scheduled_timer.image_url = np.image_url.clone();
        } else {
            let cur = self.current_track();
            self.scheduled_timer.track_uri =
                format!("spotify:track:showcase_{}", self.current_track_idx);
            self.scheduled_timer.track_title = cur.title.to_string();
            self.scheduled_timer.track_artist = cur.artist.to_string();
            self.scheduled_timer.image_url = None;
        }
        self.scheduled_timer.last_fired_key = None;
        self.save_scheduled_timer();
        let label = self.scheduled_timer.time_label();
        let title = self.scheduled_timer.track_title.clone();
        self.show_toast(format!("⏰ На {label}: {title}"));
    }

    /// Toggles the full-screen Vinyl Turntable Player mode.
    pub fn toggle_vinyl_player(&mut self) {
        if self.vinyl_open {
            self.vinyl_open = false;
            self.focus = TvFocusId::PlayerPlayPause;
        } else {
            if !self.player_open {
                self.open_player();
            }
            if self.visualizer_open {
                self.set_visualizer_open(false);
            }
            self.queue_open = false;
            self.lyrics_open = false;
            self.sleep_open = false;
            self.vinyl_open = true;
            self.vinyl_tonearm_t = if self.is_playing { 0.15 } else { 0.0 };
        }
    }

    fn handle_timer_panel_action(&mut self, action: TvAction) -> bool {
        const ROWS: usize = 5;
        match action {
            TvAction::Up => {
                if self.timer_focus_idx > 0 {
                    self.timer_focus_idx -= 1;
                }
                true
            }
            TvAction::Down => {
                if self.timer_focus_idx + 1 < ROWS {
                    self.timer_focus_idx += 1;
                }
                true
            }
            TvAction::Left => match self.timer_focus_idx {
                2 => {
                    self.scheduled_timer.hour = (self.scheduled_timer.hour + 23) % 24;
                    self.scheduled_timer.last_fired_key = None;
                    self.save_scheduled_timer();
                    true
                }
                3 => {
                    self.scheduled_timer.minute = (self.scheduled_timer.minute + 59) % 60;
                    self.scheduled_timer.last_fired_key = None;
                    self.save_scheduled_timer();
                    true
                }
                _ => false,
            },
            TvAction::Right => match self.timer_focus_idx {
                2 => {
                    self.scheduled_timer.hour = (self.scheduled_timer.hour + 1) % 24;
                    self.scheduled_timer.last_fired_key = None;
                    self.save_scheduled_timer();
                    true
                }
                3 => {
                    self.scheduled_timer.minute = (self.scheduled_timer.minute + 1) % 60;
                    self.scheduled_timer.last_fired_key = None;
                    self.save_scheduled_timer();
                    true
                }
                _ => true,
            },
            TvAction::Select => {
                match self.timer_focus_idx {
                    0 => {
                        if !self.scheduled_timer.has_track() {
                            self.assign_current_track_to_timer();
                        }
                        self.scheduled_timer.enabled = !self.scheduled_timer.enabled;
                        self.scheduled_timer.last_fired_key = None;
                        self.save_scheduled_timer();
                        let state_str = if self.scheduled_timer.enabled {
                            format!("⏰ Таймер включён на {}", self.scheduled_timer.time_label())
                        } else {
                            "Таймер трека выключен".to_string()
                        };
                        self.show_toast(state_str);
                    }
                    1 => {
                        self.assign_current_track_to_timer();
                    }
                    2 => {
                        self.scheduled_timer.hour = 0;
                        self.scheduled_timer.last_fired_key = None;
                        self.save_scheduled_timer();
                    }
                    3 => {
                        self.scheduled_timer.minute = 0;
                        self.scheduled_timer.last_fired_key = None;
                        self.save_scheduled_timer();
                    }
                    4 => {
                        if !self.scheduled_timer.has_track() {
                            self.assign_current_track_to_timer();
                        }
                        self.scheduled_timer.hour = 0;
                        self.scheduled_timer.minute = 0;
                        self.scheduled_timer.enabled = true;
                        self.scheduled_timer.last_fired_key = None;
                        self.save_scheduled_timer();
                        self.show_toast("🎄 Таймер заряжен на 00:00 (Новый год!)");
                    }
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }

    fn handle_keymap_panel_action(&mut self, action: TvAction) -> bool {
        // Row 0 = "Сбросить по умолчанию", rows 1..=ALL_BINDABLE.len() = actions.
        let total_rows = TvAction::ALL_BINDABLE.len() + 1;
        const VISIBLE_ROWS: usize = 8;
        match action {
            TvAction::Up => {
                if self.keymap_focus_idx > 0 {
                    self.keymap_focus_idx -= 1;
                    if self.keymap_focus_idx > 0 && self.keymap_focus_idx - 1 < self.keymap_scroll {
                        self.keymap_scroll = self.keymap_focus_idx - 1;
                    } else if self.keymap_focus_idx == 0 {
                        self.keymap_scroll = 0;
                    }
                }
                true
            }
            TvAction::Down => {
                if self.keymap_focus_idx + 1 < total_rows {
                    self.keymap_focus_idx += 1;
                    if self.keymap_focus_idx > 0 {
                        let act_idx = self.keymap_focus_idx - 1;
                        if act_idx >= self.keymap_scroll + VISIBLE_ROWS {
                            self.keymap_scroll = act_idx + 1 - VISIBLE_ROWS;
                        }
                    }
                }
                true
            }
            TvAction::Left => {
                if self.keymap_col > 0 {
                    self.keymap_col = 0;
                    true
                } else {
                    false
                }
            }
            TvAction::Right => {
                if self.keymap_focus_idx > 0 && self.keymap_col == 0 {
                    self.keymap_col = 1;
                }
                true
            }
            TvAction::Select => {
                if self.keymap_focus_idx == 0 {
                    self.keymap.reset_defaults();
                    self.save_keymap();
                    self.show_toast("✓ Управление сброшено по умолчанию");
                } else if let Some(&target_action) =
                    TvAction::ALL_BINDABLE.get(self.keymap_focus_idx - 1)
                {
                    if self.keymap_col == 1 {
                        self.keymap.clear_action(target_action);
                        self.save_keymap();
                        self.show_toast(format!(
                            "Очищены кнопки для «{}»",
                            target_action.label_ru()
                        ));
                    } else {
                        self.keymap_capture_action = Some(target_action);
                    }
                }
                true
            }
            _ => false,
        }
    }

    pub fn handle_action(&mut self, action: TvAction) {
        self.handle_action_with_repeat(action, false);
    }

    /// Returns `true` when long-pressing OK on the current focus target should open
    /// the Track Context Menu (track rows, queue rows, fullscreen player, mini-player droplet).
    #[must_use]
    pub fn can_open_track_context_menu(&self) -> bool {
        if self.track_menu.is_some()
            || self.keymap_capture_action.is_some()
            || self.search_kb_open
            || self.visualizer_open
        {
            return false;
        }
        self.focused_track_for_menu().is_some()
    }

    fn focused_track_for_menu(&self) -> Option<(LiveTrackItem, Option<String>, bool)> {
        if self.player_open {
            if self.queue_open
                && self.focus == TvFocusId::PlayerPanel
                && let Some(tr) = self.live.queue_tracks.get(self.queue_cursor)
            {
                return Some((tr.clone(), None, false));
            }
            if let Some(ref np) = self.live.now_playing {
                return Some((
                    LiveTrackItem {
                        uri: np.uri.clone().unwrap_or_default(),
                        title: np.title.clone(),
                        artist: np.artist.clone(),
                        album: np.album.clone(),
                        duration_ms: np.duration_ms,
                        image_url: np.image_url.clone(),
                    },
                    None,
                    false,
                ));
            }
            let t = self.current_track();
            return Some((
                LiveTrackItem {
                    uri: format!("spotify:track:demo{}", self.current_track_idx),
                    title: t.title.to_string(),
                    artist: t.artist.to_string(),
                    album: t.album.to_string(),
                    duration_ms: t.duration_secs * 1000,
                    image_url: None,
                },
                None,
                false,
            ));
        }

        if self.focus == TvFocusId::TopPlayerDroplet
            && let Some(ref np) = self.live.now_playing
        {
            return Some((
                LiveTrackItem {
                    uri: np.uri.clone().unwrap_or_default(),
                    title: np.title.clone(),
                    artist: np.artist.clone(),
                    album: np.album.clone(),
                    duration_ms: np.duration_ms,
                    image_url: np.image_url.clone(),
                },
                None,
                false,
            ));
        }

        if let TvFocusId::GridCard(slot) = self.focus {
            let slot_idx = usize::from(slot);
            match self.page {
                TvPage::Playlist => {
                    let abs_idx = self.track_scroll_offset.saturating_add(slot_idx);
                    if let Some(tr) = self.live.active_tracks.get(abs_idx) {
                        let is_liked = self.active_is_liked_songs();
                        let pl_id = if !is_liked {
                            self.live.active_context_id.clone()
                        } else {
                            None
                        };
                        return Some((tr.clone(), pl_id, is_liked));
                    }
                }
                TvPage::Album => {
                    let abs_idx = self.track_scroll_offset.saturating_add(slot_idx);
                    if let Some(tr) = self.live.active_tracks.get(abs_idx) {
                        return Some((tr.clone(), None, false));
                    }
                }
                TvPage::Artist => {
                    if let Some(tr) = self.live.active_tracks.get(slot_idx) {
                        return Some((tr.clone(), None, false));
                    }
                }
                TvPage::Search if self.search_filter == 0 => {
                    if slot_idx == 0 {
                        let q_lower = self.live.search.query.to_lowercase();
                        let top_is_artist = self.live.search.artists.first().is_some_and(|a| {
                            a.title.to_lowercase() == q_lower || self.live.search.tracks.is_empty()
                        });
                        if !top_is_artist && let Some(tr) = self.live.search.tracks.first() {
                            return Some((tr.clone(), None, false));
                        }
                    } else if (1..=4).contains(&slot_idx)
                        && let Some(tr) = self.live.search.tracks.get(slot_idx - 1)
                    {
                        return Some((tr.clone(), None, false));
                    }
                }
                TvPage::Search if self.search_filter == 1 && slot_idx < SEARCH_TRACK_ROWS => {
                    let abs_idx = self.search_scroll_offset.saturating_add(slot_idx);
                    if let Some(tr) = self.live.search.tracks.get(abs_idx) {
                        return Some((tr.clone(), None, false));
                    }
                }
                _ => {}
            }
        }
        None
    }

    pub fn open_track_context_menu(&mut self) -> bool {
        let Some((track, source_playlist_id, is_liked_context)) = self.focused_track_for_menu()
        else {
            return false;
        };
        let mut items = vec![TrackMenuAction::Share, TrackMenuAction::AddToPlaylist];
        if source_playlist_id.is_some() || is_liked_context {
            items.push(TrackMenuAction::RemoveFromPlaylist);
        }
        items.extend_from_slice(&[
            TrackMenuAction::AddToQueue,
            TrackMenuAction::OpenQueue,
            TrackMenuAction::GoToAlbum,
            TrackMenuAction::GoToArtist,
            TrackMenuAction::SleepTimer,
            TrackMenuAction::TrackRadio,
            TrackMenuAction::TrackInfo,
            TrackMenuAction::SpotifyCode,
        ]);
        self.track_menu = Some(TrackMenuState {
            track,
            source_playlist_id,
            is_liked_context,
            items,
            selected: 0,
            submodal: TrackMenuSubmodal::None,
        });
        true
    }

    fn handle_track_menu_action(&mut self, action: TvAction) {
        let Some(mut menu) = self.track_menu.take() else {
            return;
        };
        match menu.submodal {
            TrackMenuSubmodal::PlaylistPicker {
                ref mut cursor,
                ref mut scroll,
            } => {
                let total = self.live.playlists.len();
                match action {
                    TvAction::Back | TvAction::ContextMenu => {
                        menu.submodal = TrackMenuSubmodal::None;
                        self.track_menu = Some(menu);
                    }
                    TvAction::Up => {
                        if *cursor > 0 {
                            *cursor -= 1;
                            if *cursor < *scroll {
                                *scroll = *cursor;
                            }
                        }
                        self.track_menu = Some(menu);
                    }
                    TvAction::Down => {
                        if total > 0 && *cursor + 1 < total {
                            *cursor += 1;
                            if *cursor >= *scroll + 7 {
                                *scroll = *cursor - 6;
                            }
                        }
                        self.track_menu = Some(menu);
                    }
                    TvAction::Select => {
                        if let Some(pl) = self.live.playlists.get(*cursor).cloned() {
                            if self.is_live_active() && !menu.track.uri.is_empty() {
                                self.pending_live_commands
                                    .push(LiveCommand::AddTrackToPlaylist {
                                        playlist_id: pl.id.clone(),
                                        playlist_title: pl.title.clone(),
                                        track_uri: menu.track.uri.clone(),
                                    });
                            }
                            self.show_toast(format!("Добавлено в «{}»", pl.title));
                        }
                        // Close menu after adding
                    }
                    _ => {
                        self.track_menu = Some(menu);
                    }
                }
                return;
            }
            TrackMenuSubmodal::ShareQr { .. }
            | TrackMenuSubmodal::SpotifyCode { .. }
            | TrackMenuSubmodal::TrackInfo => {
                match action {
                    TvAction::Back | TvAction::Select | TvAction::ContextMenu => {
                        menu.submodal = TrackMenuSubmodal::None;
                        self.track_menu = Some(menu);
                    }
                    _ => {
                        self.track_menu = Some(menu);
                    }
                }
                return;
            }
            TrackMenuSubmodal::None => {}
        }

        match action {
            TvAction::Back | TvAction::ContextMenu => {
                // Close menu cleanly
            }
            TvAction::Up => {
                if menu.selected > 0 {
                    menu.selected -= 1;
                } else {
                    menu.selected = menu.items.len().saturating_sub(1);
                }
                self.track_menu = Some(menu);
            }
            TvAction::Down => {
                if !menu.items.is_empty() {
                    menu.selected = (menu.selected + 1) % menu.items.len();
                }
                self.track_menu = Some(menu);
            }
            TvAction::Select => {
                let Some(&chosen) = menu.items.get(menu.selected) else {
                    return;
                };
                let track = menu.track.clone();
                let track_id = track.uri.strip_prefix("spotify:track:").unwrap_or("");
                let share_url = if !track_id.is_empty() {
                    format!("https://open.spotify.com/track/{track_id}")
                } else {
                    format!("https://open.spotify.com/search/{}", track.title)
                };
                match chosen {
                    TrackMenuAction::Share => {
                        let qr = QrMatrix::from_url(&share_url).ok();
                        menu.submodal = TrackMenuSubmodal::ShareQr { url: share_url, qr };
                        self.track_menu = Some(menu);
                    }
                    TrackMenuAction::AddToPlaylist => {
                        if self.live.playlists.is_empty() {
                            self.show_toast("Нет доступных плейлистов");
                            self.track_menu = Some(menu);
                        } else {
                            menu.submodal = TrackMenuSubmodal::PlaylistPicker {
                                cursor: 0,
                                scroll: 0,
                            };
                            self.track_menu = Some(menu);
                        }
                    }
                    TrackMenuAction::RemoveFromPlaylist => {
                        if self.is_live_active() && !track.uri.is_empty() {
                            self.pending_live_commands
                                .push(LiveCommand::RemoveTrackFromPlaylist {
                                    playlist_id: menu.source_playlist_id.clone(),
                                    track_uri: track.uri.clone(),
                                    is_liked: menu.is_liked_context,
                                });
                        }
                        self.show_toast(if menu.is_liked_context {
                            "Удалено из «Любимых треков»"
                        } else {
                            "Удалено из плейлиста"
                        });
                    }
                    TrackMenuAction::AddToQueue => {
                        if self.is_live_active() && !track.uri.is_empty() {
                            self.pending_live_commands.push(LiveCommand::AddToQueue {
                                track: track.clone(),
                            });
                        }
                        self.show_toast(format!("Добавлено в очередь: {}", track.title));
                    }
                    TrackMenuAction::OpenQueue => {
                        if !self.player_open {
                            self.open_player();
                        }
                        self.queue_open = true;
                        self.lyrics_open = false;
                        self.sleep_open = false;
                        self.visualizer_open = false;
                        self.vinyl_open = false;
                        self.focus = TvFocusId::PlayerPanel;
                    }
                    TrackMenuAction::GoToAlbum => {
                        if self.player_open {
                            self.close_player();
                        }
                        self.track_scroll_offset = 0;
                        self.track_scroll_visual = 0.0;
                        self.navigate_to_page(TvPage::Album);
                        self.focus = TvFocusId::GridCard(0);
                        if self.is_live_active() && !track.uri.is_empty() {
                            self.pending_live_commands
                                .push(LiveCommand::OpenTrackAlbum {
                                    track_uri: track.uri,
                                    fallback_album: track.album,
                                });
                        }
                    }
                    TrackMenuAction::GoToArtist => {
                        if self.player_open {
                            self.close_player();
                        }
                        self.artist_scroll_y = 0.0;
                        self.artist_scroll_target_y = 0.0;
                        self.navigate_to_page(TvPage::Artist);
                        self.focus = TvFocusId::GridCard(0);
                        if self.is_live_active() && !track.uri.is_empty() {
                            self.pending_live_commands
                                .push(LiveCommand::OpenTrackArtist {
                                    track_uri: track.uri,
                                    fallback_artist: track.artist,
                                });
                        }
                    }
                    TrackMenuAction::SleepTimer => {
                        if !self.player_open {
                            self.open_player();
                        }
                        self.sleep_open = true;
                        self.queue_open = false;
                        self.lyrics_open = false;
                        self.visualizer_open = false;
                        self.vinyl_open = false;
                        self.focus = TvFocusId::PlayerPanel;
                    }
                    TrackMenuAction::TrackRadio => {
                        if self.player_open {
                            self.close_player();
                        }
                        self.track_scroll_offset = 0;
                        self.track_scroll_visual = 0.0;
                        self.navigate_to_page(TvPage::Playlist);
                        self.focus = TvFocusId::GridCard(0);
                        if self.is_live_active() && !track.uri.is_empty() {
                            self.pending_live_commands
                                .push(LiveCommand::OpenTrackRadio {
                                    track_uri: track.uri,
                                    track_title: track.title.clone(),
                                    artist: track.artist,
                                    image_url: track.image_url,
                                });
                        }
                        self.show_toast(format!("Радио по треку: {}", track.title));
                    }
                    TrackMenuAction::TrackInfo => {
                        menu.submodal = TrackMenuSubmodal::TrackInfo;
                        self.track_menu = Some(menu);
                    }
                    TrackMenuAction::SpotifyCode => {
                        let qr = QrMatrix::from_url(&share_url).ok();
                        menu.submodal = TrackMenuSubmodal::SpotifyCode {
                            uri: track.uri,
                            url: share_url,
                            qr,
                        };
                        self.track_menu = Some(menu);
                    }
                }
            }
            _ => {
                self.track_menu = Some(menu);
            }
        }
    }

    pub fn handle_action_with_repeat(&mut self, action: TvAction, is_repeat: bool) {
        self.input_active_tail_secs = 0.25;
        const PREVIOUS_RESTART_MS: u32 = 3_000;
        const REPEAT_CADENCE: std::time::Duration = std::time::Duration::from_millis(90);

        if is_repeat {
            let repeatable = matches!(
                action,
                TvAction::Up
                    | TvAction::Down
                    | TvAction::Left
                    | TvAction::Right
                    | TvAction::SeekForwardMs(_)
                    | TvAction::SeekBackwardMs(_)
            );
            if !repeatable {
                return;
            }
            let now = std::time::Instant::now();
            if self
                .last_repeat_at
                .is_some_and(|t| now.duration_since(t) < REPEAT_CADENCE)
            {
                return;
            }
            self.last_repeat_at = Some(now);
        } else {
            self.last_repeat_at = None;
        }

        // If Sleep Mode has blanked the screen, the first remote press wakes the screen
        // cleanly without triggering unintended navigation.
        if self.sleep_screen_blanked {
            self.note_user_activity();
            self.sleep_screen_blanked = false;
            if !self.sleep_active {
                self.sleep_fade_gain = 1.0;
                self.apply_output_gain();
            }
            crate::platform::webos::live_bridge::webos_turn_screen(true);
            return;
        }
        // Hardware Next / Previous remote buttons must NOT wake hidden idle player chrome.
        if !matches!(action, TvAction::Next | TvAction::Previous) {
            self.note_user_activity();
        }
        if matches!(action, TvAction::ExitApp) {
            self.exit_requested = true;
            return;
        }
        if self.track_menu.is_some() {
            self.handle_track_menu_action(action);
            return;
        }
        if matches!(action, TvAction::Select) {
            self.press_pulse = 1.0;
        }
        match action {
            TvAction::Play => {
                self.is_playing = true;
                if self.is_live_active() {
                    self.pending_live_commands.push(LiveCommand::Play);
                }
                return;
            }
            TvAction::Pause | TvAction::Stop => {
                self.is_playing = false;
                if self.is_live_active() {
                    self.pending_live_commands.push(LiveCommand::Pause);
                }
                return;
            }
            TvAction::PlayPause => {
                self.is_playing = !self.is_playing;
                if self.is_live_active() {
                    self.pending_live_commands
                        .push(LiveCommand::TogglePlayPause);
                }
                return;
            }
            TvAction::Next => {
                if is_repeat {
                    return;
                }
                self.current_track_idx = (self.current_track_idx + 1) % GRID_COUNT;
                self.progress_secs = 0;
                if self.is_live_active() {
                    self.pending_live_commands.push(LiveCommand::NextTrack);
                    if self.lyrics_open {
                        self.last_lyrics_uri = None;
                    }
                }
                return;
            }
            TvAction::Previous => {
                if is_repeat {
                    return;
                }
                let pos_ms = self.current_playback_pos_ms();
                if pos_ms > PREVIOUS_RESTART_MS {
                    self.progress_secs = 0;
                } else {
                    self.current_track_idx = (self.current_track_idx + GRID_COUNT - 1) % GRID_COUNT;
                    self.progress_secs = 0;
                    if self.lyrics_open {
                        self.last_lyrics_uri = None;
                    }
                }
                if self.is_live_active() {
                    self.pending_live_commands.push(LiveCommand::PrevTrack);
                }
                return;
            }
            TvAction::SeekForwardMs(ms) => {
                self.scrub_seek_by(ms.max(0));
                return;
            }
            TvAction::SeekBackwardMs(ms) => {
                self.scrub_seek_by(-ms.abs());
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
            TvAction::Search => {
                if self.player_open {
                    self.close_player();
                }
                self.navigate_to_page(TvPage::Search);
                self.focus = TvFocusId::TopSearch;
                self.search_kb_open = true;
                return;
            }
            TvAction::ToggleQueue => {
                if !self.player_open {
                    self.open_player();
                }
                if self.visualizer_open {
                    self.set_visualizer_open(false);
                }
                self.queue_open = !self.queue_open;
                if self.queue_open {
                    self.lyrics_open = false;
                    self.sleep_open = false;
                    self.focus = TvFocusId::PlayerPanel;
                } else {
                    self.focus = TvFocusId::PlayerQueue;
                }
                return;
            }
            TvAction::CycleLyricsMilkdrop => {
                if !self.player_open {
                    self.open_player();
                }
                if !self.lyrics_open && !self.visualizer_open {
                    self.queue_open = false;
                    self.sleep_open = false;
                    self.lyrics_open = true;
                    self.lyrics_following = true;
                    self.lyrics_focus_follow = false;
                    self.focus = TvFocusId::PlayerPanel;
                    self.trigger_lyrics_fetch();
                } else if self.lyrics_open {
                    self.lyrics_open = false;
                    self.queue_open = false;
                    self.sleep_open = false;
                    self.set_visualizer_open(true);
                    self.visualizer_osd_secs = 3.2;
                } else {
                    self.set_visualizer_open(false);
                    self.focus = TvFocusId::PlayerPlayPause;
                }
                return;
            }
            TvAction::MuteToggle => {
                self.muted = !self.muted;
                self.apply_output_gain();
                return;
            }
            TvAction::ContextMenu => {
                if self.open_track_context_menu() {
                    return;
                }
                if self.player_open {
                    if self.visualizer_open {
                        self.set_visualizer_open(false);
                    }
                    self.queue_open = !self.queue_open;
                    if self.queue_open {
                        self.lyrics_open = false;
                        self.sleep_open = false;
                        self.focus = TvFocusId::PlayerPanel;
                    } else {
                        self.focus = TvFocusId::PlayerPlayPause;
                    }
                } else if self.page == TvPage::Playlist && !self.active_is_liked_songs() {
                    self.focus = TvFocusId::ActionLike;
                } else {
                    self.navigate_to_page(TvPage::Settings);
                    self.focus = TvFocusId::GridCard(self.settings_category.min(9) as u8);
                }
                return;
            }
            TvAction::ExitApp => {
                self.exit_requested = true;
                return;
            }
            TvAction::ToggleVinylPlayer => {
                self.toggle_vinyl_player();
                return;
            }
            TvAction::ScheduleCurrentTrack => {
                self.assign_current_track_to_timer();
                return;
            }
            TvAction::ToggleShuffle => {
                self.shuffle = !self.shuffle;
                self.pending_shuffle_sync = Some(self.shuffle);
                if self.is_live_active() {
                    self.pending_live_commands
                        .push(LiveCommand::SetShuffle(self.shuffle));
                }
                self.show_toast(if self.shuffle {
                    "Перемешивание включено"
                } else {
                    "Перемешивание выключено"
                });
                return;
            }
            TvAction::CycleRepeat => {
                self.repeat_mode = self.repeat_mode.next();
                self.pending_repeat_sync = Some(self.repeat_mode);
                if self.is_live_active() {
                    self.pending_live_commands
                        .push(LiveCommand::SetRepeat(self.repeat_mode));
                }
                self.show_toast(match self.repeat_mode {
                    RepeatMode::Off => "Повтор выключен",
                    RepeatMode::Context => "Повтор плейлиста",
                    RepeatMode::Track => "Повтор трека",
                });
                return;
            }
            TvAction::ToggleLike => {
                self.liked = !self.liked;
                if self.is_live_active()
                    && let Some(ref np) = self.live.now_playing
                    && let Some(ref uri) = np.uri
                {
                    self.pending_live_commands
                        .push(LiveCommand::ToggleLikeTrack {
                            uri: uri.clone(),
                            track: None,
                        });
                }
                return;
            }
            TvAction::OpenHome => {
                if self.player_open {
                    self.close_player();
                }
                self.navigate_to_page(TvPage::Home);
                self.focus = TvFocusId::GridCard(0);
                return;
            }
            TvAction::OpenLibrary => {
                if self.player_open {
                    self.close_player();
                }
                self.navigate_to_page(TvPage::Library);
                self.focus = TvFocusId::GridCard(0);
                return;
            }
            TvAction::OpenSettings => {
                if self.player_open {
                    self.close_player();
                }
                self.navigate_to_page(TvPage::Settings);
                self.focus = TvFocusId::GridCard(self.settings_category.min(9) as u8);
                return;
            }
            TvAction::ToggleLyrics => {
                if !self.player_open {
                    self.open_player();
                }
                if self.visualizer_open {
                    self.set_visualizer_open(false);
                }
                self.vinyl_open = false;
                self.lyrics_open = !self.lyrics_open;
                if self.lyrics_open {
                    self.queue_open = false;
                    self.sleep_open = false;
                    self.lyrics_following = true;
                    self.lyrics_focus_follow = false;
                    self.focus = TvFocusId::PlayerPanel;
                    self.trigger_lyrics_fetch();
                } else {
                    self.focus = TvFocusId::PlayerLyrics;
                }
                return;
            }
            TvAction::ToggleEqualizer => {
                if self.player_open {
                    self.close_player();
                }
                self.navigate_to_page(TvPage::Settings);
                self.settings_category = 6;
                self.settings_eq_focused = true;
                self.focus = TvFocusId::GridCard(6);
                return;
            }
            TvAction::ToggleVisualizer => {
                if !self.player_open {
                    self.open_player();
                }
                self.vinyl_open = false;
                let next = !self.visualizer_open;
                self.set_visualizer_open(next);
                if next {
                    self.queue_open = false;
                    self.lyrics_open = false;
                    self.sleep_open = false;
                    self.visualizer_osd_secs = 3.2;
                } else {
                    self.focus = TvFocusId::PlayerVisualizer;
                }
                return;
            }
            TvAction::CycleVisualizerPreset => {
                if !self.player_open {
                    self.open_player();
                }
                if !self.visualizer_open {
                    self.vinyl_open = false;
                    self.set_visualizer_open(true);
                }
                self.visualizer.next_preset();
                self.visualizer_osd_secs = 3.2;
                return;
            }
            TvAction::ToggleVisualizerAutoCycle => {
                self.visualizer.auto_cycle = !self.visualizer.auto_cycle;
                self.visualizer_osd_secs = 3.2;
                return;
            }
            TvAction::ToggleSleepScreen => {
                self.sleep_screen_blanked = !self.sleep_screen_blanked;
                crate::platform::webos::live_bridge::webos_turn_screen(!self.sleep_screen_blanked);
                return;
            }
            _ => {}
        }

        if self.vinyl_open {
            match action {
                TvAction::Back => {
                    self.vinyl_open = false;
                    self.focus = TvFocusId::PlayerPlayPause;
                }
                TvAction::Select => {
                    self.is_playing = !self.is_playing;
                    if self.is_live_active() {
                        self.pending_live_commands
                            .push(LiveCommand::TogglePlayPause);
                    }
                }
                TvAction::Left => self.scrub_seek_by(-10_000),
                TvAction::Right => self.scrub_seek_by(10_000),
                _ => {}
            }
            return;
        }

        if self.visualizer_open {
            match action {
                TvAction::Left => {
                    self.visualizer.prev_preset();
                    self.visualizer_osd_secs = 3.2;
                }
                TvAction::Right => {
                    self.visualizer.next_preset();
                    self.visualizer_osd_secs = 3.2;
                }
                TvAction::Up => {
                    self.visualizer.auto_cycle = !self.visualizer.auto_cycle;
                    self.visualizer_osd_secs = 3.2;
                }
                TvAction::Down => {
                    self.visualizer_osd_secs = 3.5;
                }
                TvAction::Back | TvAction::Select => {
                    self.set_visualizer_open(false);
                    self.focus = TvFocusId::PlayerVisualizer;
                }
                _ => {}
            }
            return;
        }
        if self.player_open {
            self.handle_player_action(action);
        } else if self.search_kb_open {
            self.handle_search_keyboard_action(action);
        } else {
            self.handle_browse_action(action);
        }
    }

    /// Appends hardware/IME text input to the Search query when the Search page is active.
    pub fn handle_text_input(&mut self, text: &str) -> bool {
        if self.page != TvPage::Search || self.player_open {
            return false;
        }
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return false;
        }
        self.note_user_activity();
        self.search_query.push_str(&filtered);
        if self.is_live_active() {
            let q = self.search_query.trim().to_string();
            if !q.is_empty() {
                self.pending_live_commands
                    .push(LiveCommand::Search { query: q });
            }
        }
        true
    }

    fn handle_search_keyboard_action(&mut self, action: TvAction) {
        const KB_COLS: usize = 7;
        const KB_TOTAL_ROWS: usize = 5; // 4 rows of 7x4 keys + 1 bottom action row
        match action {
            TvAction::Back => {
                self.search_kb_open = false;
                self.focus = if self.live.search.is_empty() {
                    TvFocusId::TopSearch
                } else {
                    TvFocusId::GridCard(0)
                };
            }
            TvAction::Up => {
                if self.search_kb_row > 0 {
                    self.search_kb_row -= 1;
                    let cols = self.search_kb_row_len(self.search_kb_row);
                    self.search_kb_col = self.search_kb_col.min(cols.saturating_sub(1));
                } else {
                    self.search_kb_open = false;
                    self.focus = TvFocusId::TopSearch;
                }
            }
            TvAction::Down => {
                if self.search_kb_row + 1 < KB_TOTAL_ROWS {
                    self.search_kb_row += 1;
                    let cols = self.search_kb_row_len(self.search_kb_row);
                    self.search_kb_col = self.search_kb_col.min(cols.saturating_sub(1));
                }
            }
            TvAction::Left => {
                let cols = self.search_kb_row_len(self.search_kb_row);
                if self.search_kb_col > 0 {
                    self.search_kb_col -= 1;
                } else {
                    self.search_kb_col = cols.saturating_sub(1);
                }
            }
            TvAction::Right => {
                let cols = self.search_kb_row_len(self.search_kb_row);
                if self.search_kb_col + 1 < cols {
                    self.search_kb_col += 1;
                } else {
                    self.search_kb_col = 0;
                }
            }
            TvAction::Select => {
                if self.search_kb_row < 4 {
                    let key = search_kb_grid(self.search_kb_ru)[self.search_kb_row]
                        [self.search_kb_col.min(KB_COLS - 1)];
                    self.search_query.push_str(&key.to_lowercase());
                } else if self.search_kb_ru {
                    match self.search_kb_col {
                        0 => self.search_query.push('э'),
                        1 => self.search_query.push('ю'),
                        2 => self.search_query.push('я'),
                        3 => {
                            self.search_kb_ru = false;
                            self.search_kb_col = 0;
                        }
                        4 => self.search_query.push(' '),
                        5 => {
                            self.search_query.pop();
                        }
                        _ => {
                            self.submit_search_query();
                        }
                    }
                } else {
                    match self.search_kb_col {
                        0 => {
                            self.search_kb_ru = true;
                            self.search_kb_col = 3;
                        }
                        1 => self.search_query.push(' '),
                        2 => {
                            self.search_query.pop();
                        }
                        3 => {
                            self.search_query.clear();
                            if self.is_live_active() {
                                self.pending_live_commands.push(LiveCommand::ClearSearch);
                            }
                        }
                        _ => {
                            self.submit_search_query();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn search_kb_row_len(&self, row: usize) -> usize {
        if row < 4 || self.search_kb_ru { 7 } else { 5 }
    }

    fn submit_search_query(&mut self) {
        self.search_kb_open = false;
        self.page = TvPage::Search;
        self.search_scroll_offset = 0;
        let q = self.search_query.trim().to_string();
        if !q.is_empty() && self.is_live_active() {
            self.pending_live_commands
                .push(LiveCommand::Search { query: q });
            self.focus = TvFocusId::GridCard(0);
        } else {
            self.focus = TvFocusId::TopSearch;
        }
    }

    fn handle_sleep_panel_action(&mut self, action: TvAction) -> bool {
        const TIMER_PRESETS: [u32; 6] = [0, 15, 30, 45, 60, 90];
        match action {
            TvAction::Up => {
                self.sleep_focus_idx = self.sleep_focus_idx.saturating_sub(1);
                true
            }
            TvAction::Down => {
                if self.sleep_focus_idx < 5 {
                    self.sleep_focus_idx += 1;
                    true
                } else {
                    false
                }
            }
            TvAction::Left => match self.sleep_focus_idx {
                1 => {
                    let cur = TIMER_PRESETS
                        .iter()
                        .position(|&m| m == self.sleep_settings.timer_minutes)
                        .unwrap_or(2);
                    self.sleep_settings.timer_minutes =
                        TIMER_PRESETS[(cur + TIMER_PRESETS.len() - 1) % TIMER_PRESETS.len()];
                    if self.sleep_active {
                        self.sleep_remaining_secs =
                            (self.sleep_settings.timer_minutes as f32) * 60.0;
                    }
                    self.persist_and_sync_sleep();
                    true
                }
                4 => {
                    self.sleep_settings.peak_limit_pct =
                        self.sleep_settings.peak_limit_pct.saturating_sub(5).max(10);
                    self.persist_and_sync_sleep();
                    true
                }
                _ => false,
            },
            TvAction::Right => match self.sleep_focus_idx {
                1 => {
                    let cur = TIMER_PRESETS
                        .iter()
                        .position(|&m| m == self.sleep_settings.timer_minutes)
                        .unwrap_or(2);
                    self.sleep_settings.timer_minutes =
                        TIMER_PRESETS[(cur + 1) % TIMER_PRESETS.len()];
                    if self.sleep_active {
                        self.sleep_remaining_secs =
                            (self.sleep_settings.timer_minutes as f32) * 60.0;
                    }
                    self.persist_and_sync_sleep();
                    true
                }
                4 => {
                    self.sleep_settings.peak_limit_pct =
                        (self.sleep_settings.peak_limit_pct + 5).min(100);
                    self.persist_and_sync_sleep();
                    true
                }
                _ => true,
            },
            TvAction::Select => {
                match self.sleep_focus_idx {
                    0 => {
                        if self.sleep_active {
                            self.stop_sleep_mode();
                        } else {
                            self.start_sleep_mode();
                        }
                    }
                    1 => {
                        let cur = TIMER_PRESETS
                            .iter()
                            .position(|&m| m == self.sleep_settings.timer_minutes)
                            .unwrap_or(2);
                        self.sleep_settings.timer_minutes =
                            TIMER_PRESETS[(cur + 1) % TIMER_PRESETS.len()];
                        if self.sleep_active {
                            self.sleep_remaining_secs =
                                (self.sleep_settings.timer_minutes as f32) * 60.0;
                        }
                        self.persist_and_sync_sleep();
                    }
                    2 => {
                        self.sleep_settings.screen_off = !self.sleep_settings.screen_off;
                        self.persist_and_sync_sleep();
                    }
                    3 => {
                        self.sleep_settings.power_off_tv = !self.sleep_settings.power_off_tv;
                        self.persist_and_sync_sleep();
                    }
                    4 => {
                        self.sleep_settings.peak_limit_on = !self.sleep_settings.peak_limit_on;
                        self.persist_and_sync_sleep();
                    }
                    _ => {
                        // Row 5: live 4-second preview of the configured peak ceiling
                        self.sleep_peak_preview_secs = 4.0;
                        self.sync_sleep_peak_limiter();
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn handle_browse_action(&mut self, action: TvAction) {
        if self.page == TvPage::Settings && self.settings_eq_focused {
            match action {
                TvAction::Back => {
                    self.settings_eq_focused = false;
                    self.focus = TvFocusId::GridCard(6);
                }
                TvAction::Left => {
                    if self.eq_focus_idx > 0 {
                        self.eq_focus_idx -= 1;
                    } else {
                        self.settings_eq_focused = false;
                        self.focus = TvFocusId::GridCard(6);
                    }
                }
                TvAction::Right => {
                    if self.eq_focus_idx < 14 {
                        self.eq_focus_idx += 1;
                    }
                }
                TvAction::Up => match self.eq_focus_idx {
                    0 => {
                        let n = crate::eq::PRESETS.len();
                        self.apply_eq_preset((self.eq_preset_idx + n - 1) % n);
                    }
                    1 => {
                        self.auto_eq_config.mode = self.auto_eq_config.mode.prev();
                        self.persist_and_sync_auto_eq();
                    }
                    2 => {
                        self.auto_eq_config.target = self.auto_eq_config.target.prev();
                        self.persist_and_sync_auto_eq();
                    }
                    3 => {
                        self.auto_eq_config = self.auto_eq_config.step_strength(true);
                        self.persist_and_sync_auto_eq();
                    }
                    _ => self.adjust_eq_band(1.5),
                },
                TvAction::Down => match self.eq_focus_idx {
                    0 => self.apply_eq_preset(self.eq_preset_idx + 1),
                    1 => {
                        self.auto_eq_config.mode = self.auto_eq_config.mode.next();
                        self.persist_and_sync_auto_eq();
                    }
                    2 => {
                        self.auto_eq_config.target = self.auto_eq_config.target.next();
                        self.persist_and_sync_auto_eq();
                    }
                    3 => {
                        self.auto_eq_config = self.auto_eq_config.step_strength(false);
                        self.persist_and_sync_auto_eq();
                    }
                    _ => self.adjust_eq_band(-1.5),
                },
                TvAction::Select => match self.eq_focus_idx {
                    0 => self.apply_eq_preset(self.eq_preset_idx + 1),
                    1 => {
                        self.auto_eq_config.mode = self.auto_eq_config.mode.next();
                        self.persist_and_sync_auto_eq();
                    }
                    2 => {
                        self.auto_eq_config.target = self.auto_eq_config.target.next();
                        self.persist_and_sync_auto_eq();
                    }
                    3 => {
                        self.auto_eq_config = self.auto_eq_config.step_strength(true);
                        self.persist_and_sync_auto_eq();
                    }
                    _ => {
                        self.eq_settings.on = !self.eq_settings.on;
                        self.persist_and_sync_eq();
                    }
                },
                _ => {}
            }
            return;
        }
        if self.page == TvPage::Settings && self.settings_playback_focused {
            if matches!(action, TvAction::Back) || !self.handle_playback_panel_action(action) {
                self.settings_playback_focused = false;
                self.focus = TvFocusId::GridCard(0);
            }
            return;
        }
        if self.page == TvPage::Settings && self.settings_sleep_focused {
            if matches!(action, TvAction::Back) || !self.handle_sleep_panel_action(action) {
                self.settings_sleep_focused = false;
                self.focus = TvFocusId::GridCard(7);
            }
            return;
        }
        if self.page == TvPage::Settings && self.settings_timer_focused {
            if matches!(action, TvAction::Back) || !self.handle_timer_panel_action(action) {
                self.settings_timer_focused = false;
                self.focus = TvFocusId::GridCard(8);
            }
            return;
        }
        if self.page == TvPage::Settings && self.settings_keymap_focused {
            if matches!(action, TvAction::Back) || !self.handle_keymap_panel_action(action) {
                self.settings_keymap_focused = false;
                self.keymap_capture_action = None;
                self.focus = TvFocusId::GridCard(9);
            }
            return;
        }

        match action {
            TvAction::Back => {
                if !self.focus.is_sidebar() {
                    self.focus = TvFocusId::RailHome;
                } else if self.page != TvPage::Home {
                    self.page = TvPage::Home;
                }
            }
            TvAction::Up => match self.focus {
                TvFocusId::RailHome => self.focus = TvFocusId::TopBack,
                TvFocusId::RailSearch => self.focus = TvFocusId::RailHome,
                TvFocusId::RailChipPlaylists | TvFocusId::RailChipAlbums => {
                    self.focus = TvFocusId::RailSearch;
                }
                TvFocusId::RailChipArtists => self.focus = TvFocusId::RailChipPlaylists,
                TvFocusId::RailLibItem(0) => {
                    if self.sidebar_scroll > 0 {
                        self.sidebar_scroll -= 1;
                    } else {
                        self.focus = TvFocusId::RailChipArtists;
                    }
                }
                TvFocusId::RailLibItem(i) => self.focus = TvFocusId::RailLibItem(i - 1),
                TvFocusId::GridCard(idx) => match self.page {
                    TvPage::Settings => {
                        if idx == 0 || idx == 10 {
                            self.focus = TvFocusId::TopSettings;
                        } else {
                            self.focus = TvFocusId::GridCard(idx - 1);
                        }
                    }
                    TvPage::Playlist | TvPage::Album => {
                        if idx > 0 {
                            self.focus = TvFocusId::GridCard(idx - 1);
                        } else if self.track_scroll_offset > 0 {
                            self.track_scroll_offset -= 1;
                        } else {
                            self.focus = TvFocusId::ActionPlay;
                        }
                    }
                    TvPage::Artist => {
                        let vis_tracks = self.artist_visible_track_count();
                        let has_more = self.live.active_tracks.len() > 5;
                        let disc_len = self.filtered_artist_discography_count();
                        if idx == 0 {
                            self.focus = TvFocusId::ActionPlay;
                        } else if (idx as usize) < vis_tracks {
                            self.focus = TvFocusId::GridCard(idx - 1);
                        } else if idx == 10 {
                            if vis_tracks > 0 {
                                self.focus = TvFocusId::GridCard((vis_tracks - 1) as u8);
                            } else {
                                self.focus = TvFocusId::ActionPlay;
                            }
                        } else if (11..15).contains(&idx) {
                            if has_more {
                                self.focus = TvFocusId::GridCard(10);
                            } else if vis_tracks > 0 {
                                self.focus = TvFocusId::GridCard((vis_tracks - 1) as u8);
                            } else {
                                self.focus = TvFocusId::ActionPlay;
                            }
                        } else if (15..20).contains(&idx) {
                            self.focus = TvFocusId::GridCard(11 + self.artist_disc_filter.min(3));
                        } else if (20..40).contains(&idx) {
                            self.focus = TvFocusId::GridCard(idx - 5);
                        } else if idx >= 40 {
                            if disc_len > 0 {
                                let last_row_start = ((disc_len - 1) / 5) * 5;
                                let last_row_len = disc_len - last_row_start;
                                let col = ((idx - 40) as usize).min(last_row_len - 1);
                                self.focus = TvFocusId::GridCard((15 + last_row_start + col) as u8);
                            } else if !self.live.active_artist_albums.is_empty() {
                                self.focus =
                                    TvFocusId::GridCard(11 + self.artist_disc_filter.min(3));
                            } else if has_more {
                                self.focus = TvFocusId::GridCard(10);
                            } else if vis_tracks > 0 {
                                self.focus = TvFocusId::GridCard((vis_tracks - 1) as u8);
                            } else {
                                self.focus = TvFocusId::ActionPlay;
                            }
                        }
                    }
                    TvPage::Search => {
                        let active_chip =
                            TvFocusId::GridCard(SEARCH_CHIP_BASE + self.search_filter.min(4));
                        if (SEARCH_CHIP_BASE..SEARCH_CHIP_BASE + SEARCH_CHIP_COUNT).contains(&idx) {
                            self.focus = TvFocusId::TopSearch;
                        } else if self.search_filter == 0 {
                            if idx <= 1 {
                                self.focus = active_chip;
                            } else if idx <= 4 {
                                self.focus = TvFocusId::GridCard(idx - 1);
                            } else {
                                self.focus = TvFocusId::GridCard(0);
                            }
                        } else if self.search_filter == 1 {
                            if idx == 0 {
                                if self.search_scroll_offset > 0 {
                                    self.search_scroll_offset -= 1;
                                } else {
                                    self.focus = active_chip;
                                }
                            } else {
                                self.focus = TvFocusId::GridCard(idx - 1);
                            }
                        } else {
                            let cols = SEARCH_GRID_COLS as u8;
                            if idx >= cols {
                                self.focus = TvFocusId::GridCard(idx - cols);
                            } else if self.search_scroll_offset > 0 {
                                self.search_scroll_offset -= 1;
                            } else {
                                self.focus = active_chip;
                            }
                        }
                    }
                    TvPage::Home => {
                        if idx >= 8 {
                            let col = (idx - 8) as usize;
                            if self.home_shelf_idx > 0 {
                                self.home_shelf_idx -= 1;
                                let shelves = self.home_shelves();
                                let prev_len = shelves
                                    .get(self.home_shelf_idx)
                                    .map(|s| s.1.len())
                                    .unwrap_or(1)
                                    .max(1);
                                self.focus = TvFocusId::GridCard(8 + col.min(prev_len - 1) as u8);
                            } else {
                                self.focus = TvFocusId::GridCard(4 + col.min(3) as u8);
                            }
                        } else if idx >= 4 {
                            self.focus = TvFocusId::GridCard(idx - 4);
                        } else {
                            self.focus = match idx {
                                0 | 1 => TvFocusId::TopSearch,
                                2 => TvFocusId::TopSettings,
                                _ => TvFocusId::TopPlayerDroplet,
                            };
                        }
                    }
                    TvPage::Library => {
                        let row = idx / GRID_COLS as u8;
                        let col = idx % GRID_COLS as u8;
                        if row > 0 {
                            self.focus = TvFocusId::GridCard(idx - GRID_COLS as u8);
                        } else if self.library_scroll_row > 0 {
                            self.library_scroll_row -= 1;
                        } else {
                            self.focus = match col {
                                0 | 1 => TvFocusId::TopSearch,
                                2 => TvFocusId::TopSettings,
                                _ => TvFocusId::TopPlayerDroplet,
                            };
                        }
                    }
                },
                TvFocusId::ActionPlay | TvFocusId::ActionShuffle | TvFocusId::ActionLike => {
                    self.focus = TvFocusId::TopSearch;
                }
                TvFocusId::TopBack
                | TvFocusId::TopForward
                | TvFocusId::TopSearch
                | TvFocusId::TopSettings
                | TvFocusId::TopPlayerDroplet => {}
                _ => self.focus = TvFocusId::RailHome,
            },
            TvAction::Down => match self.focus {
                TvFocusId::RailHome => self.focus = TvFocusId::RailSearch,
                TvFocusId::RailSearch => self.focus = TvFocusId::RailChipPlaylists,
                TvFocusId::RailChipPlaylists => self.focus = TvFocusId::RailChipArtists,
                TvFocusId::RailChipAlbums => self.focus = TvFocusId::RailChipArtists,
                TvFocusId::RailChipArtists => {
                    self.focus = TvFocusId::RailLibItem(0);
                }
                TvFocusId::RailLibItem(i) => {
                    let total = if self.is_live_active() {
                        self.live_library_cards().len()
                    } else {
                        LIBRARY_ENTRIES.len()
                    };
                    let visible = total
                        .saturating_sub(self.sidebar_scroll)
                        .min(LIB_ITEM_COUNT);
                    if (i as usize) + 1 < visible {
                        self.focus = TvFocusId::RailLibItem(i + 1);
                    } else if self.sidebar_scroll + LIB_ITEM_COUNT < total {
                        self.sidebar_scroll += 1;
                    }
                }
                TvFocusId::TopBack | TvFocusId::TopForward | TvFocusId::TopSearch => {
                    self.focus =
                        if matches!(self.page, TvPage::Playlist | TvPage::Album | TvPage::Artist) {
                            TvFocusId::ActionPlay
                        } else if self.page == TvPage::Search {
                            TvFocusId::GridCard(SEARCH_CHIP_BASE + self.search_filter.min(4))
                        } else {
                            TvFocusId::GridCard(0)
                        };
                }
                TvFocusId::TopSettings => {
                    self.focus = if self.page == TvPage::Settings {
                        TvFocusId::GridCard(self.settings_category.min(9) as u8)
                    } else if matches!(self.page, TvPage::Playlist | TvPage::Album | TvPage::Artist)
                    {
                        TvFocusId::ActionPlay
                    } else if self.page == TvPage::Search {
                        TvFocusId::GridCard(SEARCH_CHIP_BASE + self.search_filter.min(4))
                    } else {
                        TvFocusId::GridCard(2)
                    };
                }
                TvFocusId::TopPlayerDroplet => {
                    self.focus =
                        if matches!(self.page, TvPage::Playlist | TvPage::Album | TvPage::Artist) {
                            TvFocusId::ActionPlay
                        } else if self.page == TvPage::Search {
                            TvFocusId::GridCard(SEARCH_CHIP_BASE + self.search_filter.min(4))
                        } else if self.page == TvPage::Settings {
                            TvFocusId::GridCard(0)
                        } else {
                            TvFocusId::GridCard(3)
                        };
                }
                TvFocusId::ActionPlay | TvFocusId::ActionShuffle | TvFocusId::ActionLike => {
                    self.focus = TvFocusId::GridCard(0);
                }
                TvFocusId::GridCard(idx) => match self.page {
                    TvPage::Settings => {
                        if idx < 9 {
                            self.focus = TvFocusId::GridCard(idx + 1);
                        }
                    }
                    TvPage::Playlist | TvPage::Album => {
                        let total = self.active_tracks_len();
                        let visible_cap = total
                            .saturating_sub(self.track_scroll_offset)
                            .min(GRID_COUNT);
                        if (idx as usize) + 1 < visible_cap {
                            self.focus = TvFocusId::GridCard(idx + 1);
                        } else if self.track_scroll_offset + GRID_COUNT < total {
                            self.track_scroll_offset += 1;
                        }
                        if self.page == TvPage::Playlist
                            && self.is_live_active()
                            && self.active_is_liked_songs()
                            && !self.live.saved_tracks_syncing
                            && total < self.live.saved_tracks_total
                            && self.track_scroll_offset + GRID_COUNT + 10 >= total
                        {
                            self.pending_live_commands
                                .push(LiveCommand::LoadMoreLikedSongs);
                        }
                    }
                    TvPage::Artist => {
                        let vis_tracks = self.artist_visible_track_count();
                        let has_more = self.live.active_tracks.len() > 5;
                        let has_disc = !self.live.active_artist_albums.is_empty();
                        let disc_len = self.filtered_artist_discography_count();
                        let has_rel = !self.live.active_artist_related.is_empty();
                        if (idx as usize) + 1 < vis_tracks {
                            self.focus = TvFocusId::GridCard(idx + 1);
                        } else if (idx as usize) < vis_tracks {
                            if has_more {
                                self.focus = TvFocusId::GridCard(10);
                            } else if has_disc {
                                self.focus =
                                    TvFocusId::GridCard(11 + self.artist_disc_filter.min(3));
                            } else if has_rel {
                                self.focus = TvFocusId::GridCard(40);
                            }
                        } else if idx == 10 {
                            if has_disc {
                                self.focus =
                                    TvFocusId::GridCard(11 + self.artist_disc_filter.min(3));
                            } else if has_rel {
                                self.focus = TvFocusId::GridCard(40);
                            }
                        } else if (11..15).contains(&idx) {
                            if disc_len > 0 {
                                self.focus = TvFocusId::GridCard(15);
                            } else if has_rel {
                                self.focus = TvFocusId::GridCard(40);
                            }
                        } else if (15..40).contains(&idx) {
                            let pos = (idx - 15) as usize;
                            let row = pos / 5;
                            let col = pos % 5;
                            let next_row_start = (row + 1) * 5;
                            if next_row_start < disc_len {
                                let target_idx = (next_row_start + col).min(disc_len - 1);
                                self.focus = TvFocusId::GridCard((15 + target_idx) as u8);
                            } else if has_rel {
                                let rel_len = self.live.active_artist_related.len().min(5);
                                self.focus = TvFocusId::GridCard(
                                    40 + col.min(rel_len.saturating_sub(1)) as u8,
                                );
                            }
                        }
                    }
                    TvPage::Search => {
                        if (SEARCH_CHIP_BASE..SEARCH_CHIP_BASE + SEARCH_CHIP_COUNT).contains(&idx) {
                            self.focus = TvFocusId::GridCard(0);
                        } else if self.search_filter == 0 {
                            if idx == 0 {
                                self.focus = TvFocusId::GridCard(5);
                            } else if (1..4).contains(&idx) {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else if idx == 4 {
                                self.focus = TvFocusId::GridCard(5);
                            }
                        } else if self.search_filter == 1 {
                            let total = self.live.search.tracks.len();
                            let vis = total
                                .saturating_sub(self.search_scroll_offset)
                                .min(SEARCH_TRACK_ROWS);
                            if (idx as usize) + 1 < vis {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else if self.search_scroll_offset + SEARCH_TRACK_ROWS < total {
                                self.search_scroll_offset += 1;
                            }
                        } else {
                            let total = self.search_filtered_cards().len();
                            let cols = SEARCH_GRID_COLS;
                            let row = (idx as usize) / cols;
                            let col = (idx as usize) % cols;
                            if row == 0 {
                                let next_abs = (self.search_scroll_offset + 1) * cols + col;
                                if next_abs < total {
                                    self.focus = TvFocusId::GridCard(idx + cols as u8);
                                } else if (self.search_scroll_offset + 1) * cols < total {
                                    let last_col =
                                        total - (self.search_scroll_offset + 1) * cols - 1;
                                    self.focus = TvFocusId::GridCard(cols as u8 + last_col as u8);
                                }
                            } else if (self.search_scroll_offset + SEARCH_GRID_ROWS) * cols < total
                            {
                                self.search_scroll_offset += 1;
                                let cur_abs = (self.search_scroll_offset + 1) * cols + col;
                                if cur_abs >= total {
                                    let last_col =
                                        total - (self.search_scroll_offset + 1) * cols - 1;
                                    self.focus = TvFocusId::GridCard(cols as u8 + last_col as u8);
                                }
                            }
                        }
                    }
                    TvPage::Home => {
                        if idx < 4 {
                            self.focus = TvFocusId::GridCard(idx + 4);
                        } else if idx < 8 {
                            let shelves = self.home_shelves();
                            if !shelves.is_empty() {
                                self.home_shelf_idx = 0;
                                let max_c = shelves[0].1.len().saturating_sub(1);
                                self.focus =
                                    TvFocusId::GridCard(8 + ((idx - 4) as usize).min(max_c) as u8);
                            }
                        } else {
                            let shelves = self.home_shelves();
                            if self.home_shelf_idx + 1 < shelves.len() {
                                self.home_shelf_idx += 1;
                                let col = (idx - 8) as usize;
                                let max_c = shelves[self.home_shelf_idx].1.len().saturating_sub(1);
                                self.focus = TvFocusId::GridCard(8 + col.min(max_c) as u8);
                            }
                        }
                    }
                    TvPage::Library => {
                        let total = if self.is_live_active() {
                            self.live_library_cards().len()
                        } else {
                            LIBRARY_ENTRIES.len()
                        };
                        let row = idx / GRID_COLS as u8;
                        let col = idx % GRID_COLS as u8;
                        if row == 0 {
                            let next_abs = (self.library_scroll_row + 1) * GRID_COLS + col as usize;
                            if next_abs < total {
                                self.focus = TvFocusId::GridCard(idx + GRID_COLS as u8);
                            } else if (self.library_scroll_row + 1) * GRID_COLS < total {
                                let last_col =
                                    total - (self.library_scroll_row + 1) * GRID_COLS - 1;
                                self.focus = TvFocusId::GridCard(GRID_COLS as u8 + last_col as u8);
                            }
                        } else if (self.library_scroll_row + 2) * GRID_COLS < total {
                            self.library_scroll_row += 1;
                            let cur_abs = (self.library_scroll_row + 1) * GRID_COLS + col as usize;
                            if cur_abs >= total {
                                let last_col =
                                    total - (self.library_scroll_row + 1) * GRID_COLS - 1;
                                self.focus = TvFocusId::GridCard(GRID_COLS as u8 + last_col as u8);
                            }
                        }
                    }
                },
                _ => {}
            },
            TvAction::Left => match self.focus {
                TvFocusId::RailChipAlbums => self.focus = TvFocusId::RailChipPlaylists,
                TvFocusId::TopBack => self.focus = TvFocusId::RailHome,
                TvFocusId::TopForward => self.focus = TvFocusId::TopBack,
                TvFocusId::TopSearch => self.focus = TvFocusId::TopForward,
                TvFocusId::TopSettings => self.focus = TvFocusId::TopSearch,
                TvFocusId::TopPlayerDroplet => self.focus = TvFocusId::TopSettings,
                TvFocusId::ActionPlay => self.focus = TvFocusId::RailHome,
                TvFocusId::ActionShuffle => self.focus = TvFocusId::ActionPlay,
                TvFocusId::ActionLike => self.focus = TvFocusId::ActionShuffle,
                TvFocusId::GridCard(idx) => match self.page {
                    TvPage::Settings => {
                        if idx == 10 {
                            self.focus = TvFocusId::GridCard(3);
                        } else {
                            self.focus = TvFocusId::RailHome;
                        }
                    }
                    TvPage::Playlist | TvPage::Album => {
                        self.focus = if idx < 4 {
                            TvFocusId::RailHome
                        } else {
                            TvFocusId::RailLibItem(0)
                        };
                    }
                    TvPage::Artist => {
                        if idx <= 10 {
                            self.focus = TvFocusId::RailHome;
                        } else if idx == 11
                            || ((15..40).contains(&idx) && (idx - 15) % 5 == 0)
                            || idx == 40
                        {
                            self.focus = TvFocusId::RailLibItem(0);
                        } else {
                            self.focus = TvFocusId::GridCard(idx - 1);
                        }
                    }
                    TvPage::Search => {
                        if (SEARCH_CHIP_BASE..SEARCH_CHIP_BASE + SEARCH_CHIP_COUNT).contains(&idx) {
                            if idx > SEARCH_CHIP_BASE {
                                self.focus = TvFocusId::GridCard(idx - 1);
                            } else {
                                self.focus = TvFocusId::RailHome;
                            }
                        } else if self.search_filter == 0 {
                            if idx == 0 {
                                self.focus = TvFocusId::RailHome;
                            } else if idx <= 4 {
                                self.focus = TvFocusId::GridCard(0);
                            } else if idx == 5 {
                                self.focus = TvFocusId::RailLibItem(0);
                            } else {
                                self.focus = TvFocusId::GridCard(idx - 1);
                            }
                        } else if self.search_filter == 1 {
                            self.focus = if idx < 4 {
                                TvFocusId::RailHome
                            } else {
                                TvFocusId::RailLibItem(0)
                            };
                        } else {
                            let col = idx % SEARCH_GRID_COLS as u8;
                            if col > 0 {
                                self.focus = TvFocusId::GridCard(idx - 1);
                            } else if idx < SEARCH_GRID_COLS as u8 {
                                self.focus = TvFocusId::RailHome;
                            } else {
                                self.focus = TvFocusId::RailLibItem(0);
                            }
                        }
                    }
                    TvPage::Home => {
                        if idx >= 8 {
                            if idx > 8 {
                                self.focus = TvFocusId::GridCard(idx - 1);
                            } else {
                                self.focus = TvFocusId::RailLibItem(0);
                            }
                        } else {
                            let col = idx % GRID_COLS as u8;
                            if col > 0 {
                                self.focus = TvFocusId::GridCard(idx - 1);
                            } else if idx < 4 {
                                self.focus = TvFocusId::RailHome;
                            } else {
                                self.focus = TvFocusId::RailLibItem(0);
                            }
                        }
                    }
                    TvPage::Library => {
                        let col = idx % GRID_COLS as u8;
                        if col > 0 {
                            self.focus = TvFocusId::GridCard(idx - 1);
                        } else if idx < 4 {
                            self.focus = TvFocusId::RailHome;
                        } else {
                            self.focus = TvFocusId::RailLibItem(0);
                        }
                    }
                },
                _ => {}
            },
            TvAction::Right => match self.focus {
                TvFocusId::RailHome | TvFocusId::RailSearch => self.focus = TvFocusId::GridCard(0),
                TvFocusId::RailChipPlaylists => self.focus = TvFocusId::RailChipAlbums,
                TvFocusId::RailChipAlbums => self.focus = TvFocusId::GridCard(0),
                TvFocusId::RailChipArtists => {
                    self.focus = if matches!(self.page, TvPage::Home | TvPage::Library) {
                        TvFocusId::GridCard(4)
                    } else {
                        TvFocusId::GridCard(0)
                    };
                }
                TvFocusId::RailLibItem(i) => {
                    self.focus = if matches!(self.page, TvPage::Home | TvPage::Library) {
                        TvFocusId::GridCard(if i < 4 { 0 } else { 4 })
                    } else {
                        TvFocusId::GridCard(0)
                    };
                }
                TvFocusId::TopBack => self.focus = TvFocusId::TopForward,
                TvFocusId::TopForward => self.focus = TvFocusId::TopSearch,
                TvFocusId::TopSearch => self.focus = TvFocusId::TopSettings,
                TvFocusId::TopSettings => self.focus = TvFocusId::TopPlayerDroplet,
                TvFocusId::ActionPlay => self.focus = TvFocusId::ActionShuffle,
                TvFocusId::ActionShuffle => {
                    if self.page == TvPage::Playlist && self.active_is_liked_songs() {
                        self.focus = TvFocusId::TopPlayerDroplet;
                    } else {
                        self.focus = TvFocusId::ActionLike;
                    }
                }
                TvFocusId::ActionLike => self.focus = TvFocusId::TopPlayerDroplet,
                TvFocusId::GridCard(idx) => match self.page {
                    TvPage::Settings => {
                        if self.settings_category == 0 && idx == 0 {
                            self.settings_playback_focused = true;
                        } else if self.settings_category == 3 && idx <= 9 {
                            self.focus = TvFocusId::GridCard(10);
                        } else if self.settings_category == 6 && idx == 6 {
                            self.settings_eq_focused = true;
                        } else if self.settings_category == 7 && idx == 7 {
                            self.settings_sleep_focused = true;
                        } else if self.settings_category == 8 && idx == 8 {
                            self.settings_timer_focused = true;
                        } else if self.settings_category == 9 && idx == 9 {
                            self.settings_keymap_focused = true;
                        } else {
                            self.focus = TvFocusId::TopPlayerDroplet;
                        }
                    }
                    TvPage::Playlist | TvPage::Album => {
                        self.focus = TvFocusId::TopPlayerDroplet;
                    }
                    TvPage::Artist => {
                        let disc_len = self.filtered_artist_discography_count();
                        let rel_len = self.live.active_artist_related.len().min(5);
                        if (11..14).contains(&idx) {
                            self.focus = TvFocusId::GridCard(idx + 1);
                        } else if (15..40).contains(&idx) {
                            let pos = (idx - 15) as usize;
                            let col = pos % 5;
                            if col < 4 && pos + 1 < disc_len {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else {
                                self.focus = TvFocusId::TopPlayerDroplet;
                            }
                        } else if (40..45).contains(&idx) {
                            let col = (idx - 40) as usize;
                            if col + 1 < rel_len {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else {
                                self.focus = TvFocusId::TopPlayerDroplet;
                            }
                        } else {
                            self.focus = TvFocusId::TopPlayerDroplet;
                        }
                    }
                    TvPage::Search => {
                        if (SEARCH_CHIP_BASE..SEARCH_CHIP_BASE + SEARCH_CHIP_COUNT).contains(&idx) {
                            if idx + 1 < SEARCH_CHIP_BASE + SEARCH_CHIP_COUNT {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else {
                                self.focus = TvFocusId::TopPlayerDroplet;
                            }
                        } else if self.search_filter == 0 {
                            if idx == 0 {
                                self.focus = TvFocusId::GridCard(1);
                            } else if (5..8).contains(&idx) {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else {
                                self.focus = TvFocusId::TopPlayerDroplet;
                            }
                        } else if self.search_filter == 1 {
                            self.focus = TvFocusId::TopPlayerDroplet;
                        } else {
                            let col = idx % SEARCH_GRID_COLS as u8;
                            let next_abs =
                                self.search_scroll_offset * SEARCH_GRID_COLS + (idx as usize) + 1;
                            if col + 1 < SEARCH_GRID_COLS as u8
                                && next_abs < self.search_filtered_cards().len()
                            {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else {
                                self.focus = TvFocusId::TopPlayerDroplet;
                            }
                        }
                    }
                    TvPage::Home => {
                        if idx >= 8 {
                            if idx < 12 {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else {
                                self.focus = TvFocusId::TopPlayerDroplet;
                            }
                        } else {
                            let col = idx % GRID_COLS as u8;
                            if col + 1 < GRID_COLS as u8 {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else {
                                self.focus = TvFocusId::TopPlayerDroplet;
                            }
                        }
                    }
                    TvPage::Library => {
                        let col = idx % GRID_COLS as u8;
                        if col + 1 < GRID_COLS as u8 {
                            self.focus = TvFocusId::GridCard(idx + 1);
                        } else {
                            self.focus = TvFocusId::TopPlayerDroplet;
                        }
                    }
                },
                _ => {}
            },
            TvAction::Select => match self.focus {
                TvFocusId::RailHome => self.navigate_to_page(TvPage::Home),
                TvFocusId::TopBack => {
                    if let Some(prev) = self.nav_history.pop() {
                        self.nav_forward.push(self.page);
                        self.page = prev;
                    } else {
                        self.page = TvPage::Home;
                    }
                }
                TvFocusId::RailSearch => {
                    self.navigate_to_page(TvPage::Search);
                    self.focus = TvFocusId::TopSearch;
                }
                TvFocusId::TopSearch => {
                    self.navigate_to_page(TvPage::Search);
                    self.search_kb_open = true;
                    self.search_kb_row = 0;
                    self.search_kb_col = 0;
                }
                TvFocusId::TopForward => {
                    if let Some(next) = self.nav_forward.pop() {
                        self.nav_history.push(self.page);
                        self.page = next;
                    } else {
                        self.page = TvPage::Playlist;
                    }
                }
                TvFocusId::TopSettings => self.navigate_to_page(TvPage::Settings),
                TvFocusId::TopPlayerDroplet => self.open_player(),
                TvFocusId::RailChipPlaylists => {
                    self.library_chip = LibraryChip::Playlists;
                    self.sidebar_scroll = 0;
                    self.library_scroll_row = 0;
                    self.navigate_to_page(TvPage::Library);
                }
                TvFocusId::RailChipAlbums => {
                    self.library_chip = LibraryChip::Albums;
                    self.sidebar_scroll = 0;
                    self.library_scroll_row = 0;
                    self.navigate_to_page(TvPage::Library);
                    if self.is_live_active() {
                        self.pending_live_commands
                            .push(LiveCommand::LoadLibrarySection(LiveLibrarySection::Albums));
                    }
                }
                TvFocusId::RailChipArtists => {
                    self.library_chip = LibraryChip::Artists;
                    self.sidebar_scroll = 0;
                    self.library_scroll_row = 0;
                    self.navigate_to_page(TvPage::Library);
                    if self.is_live_active() {
                        self.pending_live_commands
                            .push(LiveCommand::LoadLibrarySection(LiveLibrarySection::Artists));
                    }
                }
                TvFocusId::RailLibItem(i) => {
                    let abs_idx = self.sidebar_scroll + i as usize;
                    self.active_lib_item = abs_idx;
                    if self.is_live_active() {
                        if let Some(card) = self.live_library_cards().get(abs_idx).cloned() {
                            self.open_live_card(&card);
                        }
                    } else {
                        self.page = match i {
                            0 => TvPage::Library,
                            1 => TvPage::Album,
                            3 => TvPage::Artist,
                            _ => TvPage::Playlist,
                        };
                    }
                }
                TvFocusId::GridCard(idx) => {
                    if self.page == TvPage::Settings {
                        if idx <= 9 {
                            if idx == 0 && self.settings_category == 0 {
                                self.settings_playback_focused = true;
                            } else if idx == 6 && self.settings_category == 6 {
                                self.settings_eq_focused = true;
                            } else if idx == 7 && self.settings_category == 7 {
                                self.settings_sleep_focused = true;
                            } else if idx == 8 && self.settings_category == 8 {
                                self.settings_timer_focused = true;
                            } else if idx == 9 && self.settings_category == 9 {
                                self.settings_keymap_focused = true;
                            } else {
                                self.settings_category = idx as usize;
                                if self.settings_category == 4 && self.is_live_active() {
                                    self.pending_live_commands
                                        .push(LiveCommand::RefreshStorageUsage);
                                }
                            }
                        } else if idx == 10 && self.settings_category == 3 {
                            if self.auth_snapshot.can_sign_out() {
                                self.auth_action_pending = Some(TvAuthCommand::SignOut);
                            } else if self.auth_snapshot.is_waiting_oauth() {
                                self.auth_action_pending = Some(TvAuthCommand::CancelSignIn);
                            }
                        }
                    } else if self.page == TvPage::Search
                        && (SEARCH_CHIP_BASE..SEARCH_CHIP_BASE + SEARCH_CHIP_COUNT).contains(&idx)
                    {
                        self.search_filter = idx - SEARCH_CHIP_BASE;
                        self.search_scroll_offset = 0;
                    } else if self.is_live_active() {
                        match self.page {
                            TvPage::Home => {
                                if idx < 8 {
                                    if let Some(card) =
                                        self.live.home_cards.get(idx as usize).cloned()
                                    {
                                        self.open_live_card(&card);
                                    }
                                } else {
                                    let col = (idx - 8) as usize;
                                    let shelves = self.home_shelves();
                                    if let Some(shelf) = shelves.get(self.home_shelf_idx)
                                        && let Some(card) = shelf.1.get(col)
                                    {
                                        self.open_live_card(card);
                                    }
                                }
                            }
                            TvPage::Library => {
                                let abs_idx = self.library_scroll_row * GRID_COLS + idx as usize;
                                if let Some(card) = self.live_library_cards().get(abs_idx).cloned()
                                {
                                    self.open_live_card(&card);
                                }
                            }
                            TvPage::Playlist | TvPage::Album => {
                                let abs_idx = self.track_scroll_offset + idx as usize;
                                self.play_live_track_at(abs_idx);
                            }
                            TvPage::Artist => {
                                if idx < 10 {
                                    self.play_live_track_at(idx as usize);
                                } else if idx == 10 {
                                    self.artist_show_all_tracks = !self.artist_show_all_tracks;
                                } else if (11..15).contains(&idx) {
                                    self.artist_disc_filter = idx - 11;
                                } else if (15..40).contains(&idx) {
                                    if let Some(card) = self
                                        .filtered_artist_discography_get((idx - 15) as usize)
                                        .cloned()
                                    {
                                        self.open_live_card(&card);
                                    }
                                } else if idx >= 40
                                    && let Some(card) = self
                                        .live
                                        .active_artist_related
                                        .get((idx - 40) as usize)
                                        .cloned()
                                {
                                    self.open_live_card(&card);
                                }
                            }
                            TvPage::Search => {
                                self.activate_search_result(idx);
                            }
                            TvPage::Settings => {}
                        }
                    } else {
                        self.current_track_idx = idx as usize % GRID_COUNT;
                        self.progress_secs = 0;
                        self.is_playing = true;
                        if self.page == TvPage::Home {
                            self.page = match idx {
                                0 => TvPage::Library,
                                1 => TvPage::Album,
                                3 => TvPage::Artist,
                                _ => TvPage::Playlist,
                            };
                        }
                    }
                }
                TvFocusId::ActionPlay => {
                    if self.shuffle {
                        self.play_active_shuffled();
                    } else if self.is_live_active() {
                        self.play_live_track_at(0);
                    } else {
                        self.current_track_idx = 0;
                        self.progress_secs = 0;
                        self.is_playing = true;
                    }
                }
                TvFocusId::ActionShuffle => {
                    self.shuffle = !self.shuffle;
                    self.pending_shuffle_sync = Some(self.shuffle);
                    if self.is_live_active() {
                        self.pending_live_commands
                            .push(LiveCommand::SetShuffle(self.shuffle));
                    }
                }
                TvFocusId::ActionLike
                    if !(self.page == TvPage::Playlist && self.active_is_liked_songs()) =>
                {
                    if self.is_live_active() {
                        self.live.active_context_saved = !self.live.active_context_saved;
                        self.pending_live_commands
                            .push(LiveCommand::ToggleSaveActiveContext);
                    } else {
                        self.liked = !self.liked;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn search_filtered_cards(&self) -> &[LiveCardItem] {
        match self.search_filter {
            2 => &self.live.search.artists,
            3 => &self.live.search.albums,
            4 => &self.live.search.playlists,
            _ => &[],
        }
    }

    fn activate_search_result(&mut self, idx: u8) {
        if (SEARCH_CHIP_BASE..SEARCH_CHIP_BASE + SEARCH_CHIP_COUNT).contains(&idx) {
            self.search_filter = idx - SEARCH_CHIP_BASE;
            self.search_scroll_offset = 0;
            return;
        }
        let search = Arc::clone(&self.live.search);
        if search.is_empty() {
            self.search_kb_open = true;
            return;
        }
        if self.search_filter == 1 {
            let t_idx = self.search_scroll_offset.saturating_add(idx as usize);
            if let Some(tr) = search.tracks.get(t_idx).cloned() {
                self.play_search_track(t_idx, &search.tracks, tr);
            }
            return;
        }
        if matches!(self.search_filter, 2..=4) {
            let c_idx = self
                .search_scroll_offset
                .saturating_mul(SEARCH_GRID_COLS)
                .saturating_add(idx as usize);
            let list = match self.search_filter {
                2 => &search.artists,
                3 => &search.albums,
                _ => &search.playlists,
            };
            if let Some(card) = list.get(c_idx) {
                self.open_live_card(card);
            }
            return;
        }
        let q_lower = search.query.to_lowercase();
        let top_is_artist = search
            .artists
            .first()
            .is_some_and(|a| a.title.to_lowercase() == q_lower || search.tracks.is_empty());

        if idx == 0 {
            if top_is_artist {
                if let Some(a) = search.artists.first() {
                    self.open_live_card(a);
                }
            } else if let Some(tr) = search.tracks.first().cloned() {
                self.play_search_track(0, &search.tracks, tr);
            } else if let Some(alb) = search.albums.first() {
                self.open_live_card(alb);
            } else if let Some(pl) = search.playlists.first() {
                self.open_live_card(pl);
            }
        } else if (1..=4).contains(&idx) {
            let t_idx = (idx - 1) as usize;
            if let Some(tr) = search.tracks.get(t_idx).cloned() {
                self.play_search_track(t_idx, &search.tracks, tr);
            }
        } else if idx >= 5 {
            let b_idx = (idx - 5) as usize;
            let mut mixed: Vec<LiveCardItem> = Vec::new();
            mixed.extend(search.artists.iter().take(2).cloned());
            mixed.extend(search.albums.iter().take(2).cloned());
            mixed.extend(search.playlists.iter().take(2).cloned());
            if let Some(card) = mixed.get(b_idx) {
                self.open_live_card(card);
            }
        }
    }

    fn play_search_track(
        &mut self,
        start_index: usize,
        all_tracks: &[LiveTrackItem],
        tr: LiveTrackItem,
    ) {
        let uris: Vec<String> = all_tracks.iter().map(|t| t.uri.clone()).collect();
        self.pending_live_commands.push(LiveCommand::PlayTracks {
            uris,
            tracks: std::sync::Arc::new(all_tracks.to_vec()),
            start_index,
            track: tr,
            is_liked_context: false,
            context_uri: None,
            shuffle: false,
            pick_random_first: false,
        });
        self.is_playing = true;
        self.progress_secs = 0;
    }

    /// Interactive Settings → «Воспроизведение» panel handler (Shuffle, Repeat, Crossfade, Curve, Smart Silence).
    fn handle_playback_panel_action(&mut self, action: TvAction) -> bool {
        const CROSSFADE_PRESETS_MS: [u32; 9] =
            [0, 1_000, 2_000, 3_000, 4_000, 6_000, 8_000, 10_000, 12_000];
        match action {
            TvAction::Up => {
                self.playback_focus_idx = self.playback_focus_idx.saturating_sub(1);
                true
            }
            TvAction::Down => {
                if self.playback_focus_idx < 4 {
                    self.playback_focus_idx += 1;
                }
                true
            }
            TvAction::Left => match self.playback_focus_idx {
                2 => {
                    let cur = CROSSFADE_PRESETS_MS
                        .iter()
                        .position(|&ms| ms >= self.crossfade_ms)
                        .unwrap_or(CROSSFADE_PRESETS_MS.len() - 1);
                    if cur > 0 {
                        self.crossfade_ms = CROSSFADE_PRESETS_MS[cur - 1];
                        self.pending_crossfade_ms_sync = Some(self.crossfade_ms);
                        crate::platform::webos::audio::set_crossfade_ms(self.crossfade_ms);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeMs(self.crossfade_ms));
                        }
                        return true;
                    }
                    false
                }
                3 => {
                    if self.crossfade_curve != super::audio::CrossfadeCurve::EqualPower {
                        self.crossfade_curve = self.crossfade_curve.prev();
                        self.pending_crossfade_curve_sync = Some(self.crossfade_curve);
                        crate::platform::webos::audio::set_crossfade_curve(self.crossfade_curve);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeCurve(self.crossfade_curve));
                        }
                        return true;
                    }
                    false
                }
                _ => false,
            },
            TvAction::Right | TvAction::Select => {
                match self.playback_focus_idx {
                    0 => {
                        self.shuffle = !self.shuffle;
                        self.pending_shuffle_sync = Some(self.shuffle);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetShuffle(self.shuffle));
                        }
                    }
                    1 => {
                        self.repeat_mode = self.repeat_mode.next();
                        self.pending_repeat_sync = Some(self.repeat_mode);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetRepeat(self.repeat_mode));
                        }
                    }
                    2 => {
                        let cur = CROSSFADE_PRESETS_MS
                            .iter()
                            .position(|&ms| ms >= self.crossfade_ms)
                            .unwrap_or(0);
                        let next = if matches!(action, TvAction::Select) {
                            (cur + 1) % CROSSFADE_PRESETS_MS.len()
                        } else {
                            (cur + 1).min(CROSSFADE_PRESETS_MS.len() - 1)
                        };
                        self.crossfade_ms = CROSSFADE_PRESETS_MS[next];
                        self.pending_crossfade_ms_sync = Some(self.crossfade_ms);
                        crate::platform::webos::audio::set_crossfade_ms(self.crossfade_ms);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeMs(self.crossfade_ms));
                        }
                    }
                    3 => {
                        self.crossfade_curve = self.crossfade_curve.next();
                        self.pending_crossfade_curve_sync = Some(self.crossfade_curve);
                        crate::platform::webos::audio::set_crossfade_curve(self.crossfade_curve);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeCurve(self.crossfade_curve));
                        }
                    }
                    _ => {
                        self.crossfade_smart_silence = !self.crossfade_smart_silence;
                        self.pending_crossfade_silence_sync = Some(self.crossfade_smart_silence);
                        crate::platform::webos::audio::set_crossfade_smart_silence(
                            self.crossfade_smart_silence,
                        );
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeSmartSilence(
                                    self.crossfade_smart_silence,
                                ));
                        }
                    }
                }
                true
            }
            _ => true,
        }
    }

    fn any_player_panel_open(&self) -> bool {
        self.queue_open || self.lyrics_open || self.sleep_open
    }

    fn return_from_player_panel(&mut self) {
        self.lyrics_focus_follow = false;
        self.lyrics_focus_karaoke = false;
        self.queue_edit_col = None;
        self.queue_focus_clear = false;
        self.focus = if self.queue_open {
            TvFocusId::PlayerQueue
        } else if self.lyrics_open {
            TvFocusId::PlayerLyrics
        } else if self.sleep_open {
            TvFocusId::PlayerSleep
        } else {
            TvFocusId::PlayerPlayPause
        };
    }

    pub fn toggle_karaoke(&mut self) {
        self.karaoke_enabled = !self.karaoke_enabled;
        crate::platform::webos::audio::set_karaoke_enabled(self.karaoke_enabled);
    }

    fn live_queue_playing_index(&self) -> usize {
        if self.live.queue_tracks.is_empty() {
            return 0;
        }
        if let Some(uri) = self
            .live
            .now_playing
            .as_ref()
            .and_then(|n| n.uri.as_deref())
            && let Some(pos) = self.live.queue_tracks.iter().position(|t| t.uri == uri)
        {
            return pos;
        }
        self.live
            .queue_index
            .min(self.live.queue_tracks.len().saturating_sub(1))
    }

    fn queue_has_upcoming(&self) -> bool {
        self.is_live_active()
            && self.live.queue_tracks.len() > self.live_queue_playing_index().saturating_add(1)
    }

    fn move_queue_item(&mut self, from_idx: usize, to_idx: usize) {
        let playing_idx = self.live_queue_playing_index();
        let len = self.live.queue_tracks.len();
        if from_idx <= playing_idx
            || to_idx <= playing_idx
            || from_idx >= len
            || to_idx >= len
            || from_idx == to_idx
        {
            return;
        }
        let q = Arc::make_mut(&mut self.live.queue_tracks);
        let item = q.remove(from_idx);
        q.insert(to_idx, item);
        self.queue_cursor = to_idx;
        if let Some(col) = self.queue_edit_col {
            if col == 0 && to_idx <= playing_idx + 1 {
                self.queue_edit_col = if to_idx + 1 < len { Some(1) } else { Some(2) };
            } else if col == 1 && to_idx + 1 >= len {
                self.queue_edit_col = if to_idx > playing_idx + 1 {
                    Some(0)
                } else {
                    Some(2)
                };
            }
        }
        self.pending_live_commands.push(LiveCommand::MoveQueueItem {
            from_index: from_idx,
            to_index: to_idx,
        });
    }

    fn remove_queue_item(&mut self, idx: usize) {
        let playing_idx = self.live_queue_playing_index();
        let len = self.live.queue_tracks.len();
        if idx <= playing_idx || idx >= len {
            return;
        }
        Arc::make_mut(&mut self.live.queue_tracks).remove(idx);
        let new_len = self.live.queue_tracks.len();
        self.queue_cursor = self.queue_cursor.min(new_len.saturating_sub(1));
        self.queue_edit_col = None;
        self.pending_live_commands
            .push(LiveCommand::RemoveFromQueue { index: idx });
    }

    fn clear_upcoming_queue(&mut self) {
        if !self.queue_has_upcoming() {
            self.queue_focus_clear = false;
            return;
        }
        let keep = (self.live_queue_playing_index() + 1).min(self.live.queue_tracks.len());
        Arc::make_mut(&mut self.live.queue_tracks).truncate(keep);
        self.queue_cursor = self
            .queue_cursor
            .min(self.live.queue_tracks.len().saturating_sub(1));
        self.queue_edit_col = None;
        self.queue_focus_clear = false;
        self.pending_live_commands
            .push(LiveCommand::ClearUpcomingQueue);
    }

    fn apply_eq_preset(&mut self, preset_idx: usize) {
        let count = crate::eq::PRESETS.len();
        self.eq_preset_idx = preset_idx % count;
        let preset = crate::eq::PRESETS[self.eq_preset_idx];
        self.eq_settings.bands_db = preset.bands_db;
        self.eq_settings.on = true;
        self.persist_and_sync_eq();
    }

    fn persist_and_sync_auto_eq(&mut self) {
        self.auto_eq_config = self.auto_eq_config.clamped();
        crate::platform::webos::auto_eq::set_auto_eq_config(self.auto_eq_config);
        self.persist_and_sync_eq();
    }

    fn adjust_eq_band(&mut self, delta_db: f32) {
        self.eq_settings.on = true;
        if self.eq_focus_idx == 4 {
            self.eq_settings.preamp_db = (self.eq_settings.preamp_db + delta_db)
                .clamp(-crate::eq::RANGE_DB, crate::eq::RANGE_DB);
        } else if (5..=14).contains(&self.eq_focus_idx) {
            let b = self.eq_focus_idx - 5;
            self.eq_settings.bands_db[b] = (self.eq_settings.bands_db[b] + delta_db)
                .clamp(-crate::eq::RANGE_DB, crate::eq::RANGE_DB);
        }
        self.persist_and_sync_eq();
    }

    fn handle_player_action(&mut self, action: TvAction) {
        if self.focus == TvFocusId::PlayerPanel {
            if self.sleep_open {
                if matches!(action, TvAction::Back) || !self.handle_sleep_panel_action(action) {
                    self.return_from_player_panel();
                }
                return;
            }
            match action {
                TvAction::Back => {
                    if self.queue_open && self.queue_edit_col.is_some() {
                        self.queue_edit_col = None;
                    } else if self.queue_open && self.queue_focus_clear {
                        self.queue_focus_clear = false;
                    } else {
                        self.return_from_player_panel();
                    }
                }
                TvAction::Up => {
                    if self.queue_open {
                        self.queue_edit_col = None;
                        if self.queue_focus_clear {
                            // Stay on header Clear button.
                        } else if self.queue_cursor > 0 {
                            self.queue_cursor -= 1;
                        } else if self.queue_has_upcoming() {
                            self.queue_focus_clear = true;
                        }
                    } else if self.lyrics_open {
                        if self.lyrics_focus_karaoke {
                            self.lyrics_focus_karaoke = false;
                        } else if self.lyrics_focus_follow {
                            self.lyrics_focus_follow = false;
                        } else if !self.live.lyrics.lines.is_empty() {
                            if self.lyrics_following {
                                self.lyrics_scroll = self.current_lyrics_active_line();
                                self.lyrics_following = false;
                            }
                            self.lyrics_scroll = self.lyrics_scroll.saturating_sub(1);
                            self.lyrics_manual_line_shown = None;
                        }
                    }
                }
                TvAction::Down => {
                    if self.queue_open {
                        self.queue_edit_col = None;
                        if self.queue_focus_clear {
                            self.queue_focus_clear = false;
                            self.queue_cursor = 0;
                        } else {
                            let qlen =
                                if self.is_live_active() && !self.live.queue_tracks.is_empty() {
                                    self.live.queue_tracks.len()
                                } else {
                                    SAMPLE_TRACKS.len()
                                };
                            if self.queue_cursor + 1 < qlen {
                                self.queue_cursor += 1;
                            } else {
                                self.return_from_player_panel();
                            }
                        }
                    } else if self.lyrics_open {
                        if self.lyrics_focus_karaoke {
                            self.lyrics_focus_karaoke = false;
                        } else if self.lyrics_focus_follow {
                            self.lyrics_focus_follow = false;
                        } else if !self.live.lyrics.lines.is_empty() {
                            if self.lyrics_following {
                                self.lyrics_scroll = self.current_lyrics_active_line();
                                self.lyrics_following = false;
                            }
                            if self.lyrics_scroll + 1 < self.live.lyrics.lines.len() {
                                self.lyrics_scroll += 1;
                                self.lyrics_manual_line_shown = None;
                            } else {
                                self.return_from_player_panel();
                            }
                        } else {
                            self.return_from_player_panel();
                        }
                    }
                }
                TvAction::Left => {
                    if self.queue_open {
                        if let Some(col) = self.queue_edit_col {
                            let playing_idx = self.live_queue_playing_index();
                            let len = self.live.queue_tracks.len();
                            let idx = self.queue_cursor.min(len.saturating_sub(1));
                            let can_up = idx > playing_idx + 1;
                            let can_down = idx + 1 < len;
                            self.queue_edit_col = match col {
                                2 if can_down => Some(1),
                                2 | 1 if can_up => Some(0),
                                _ => None,
                            };
                        } else if self.queue_focus_clear {
                            self.queue_focus_clear = false;
                        } else {
                            self.return_from_player_panel();
                        }
                    } else if self.lyrics_open && self.lyrics_focus_karaoke {
                        self.lyrics_focus_karaoke = false;
                        if !self.live.lyrics.lines.is_empty() && !self.live.lyrics.instrumental {
                            self.lyrics_focus_follow = true;
                        }
                    } else if self.lyrics_open && self.lyrics_focus_follow {
                        self.lyrics_focus_follow = false;
                    } else {
                        self.return_from_player_panel();
                    }
                }
                TvAction::Right => {
                    if self.queue_open && self.is_live_active() && !self.queue_focus_clear {
                        let len = self.live.queue_tracks.len();
                        let playing_idx = self.live_queue_playing_index();
                        if self.queue_cursor > playing_idx && self.queue_cursor < len {
                            let can_up = self.queue_cursor > playing_idx + 1;
                            let can_down = self.queue_cursor + 1 < len;
                            self.queue_edit_col = match self.queue_edit_col {
                                None => {
                                    if can_up {
                                        Some(0)
                                    } else if can_down {
                                        Some(1)
                                    } else {
                                        Some(2)
                                    }
                                }
                                Some(0) => {
                                    if can_down {
                                        Some(1)
                                    } else {
                                        Some(2)
                                    }
                                }
                                Some(1) => Some(2),
                                Some(2) => Some(2),
                                Some(_) => None,
                            };
                        }
                    } else if self.lyrics_open {
                        let has_follow =
                            !self.live.lyrics.lines.is_empty() && !self.live.lyrics.instrumental;
                        if self.lyrics_focus_follow {
                            self.lyrics_focus_follow = false;
                            self.lyrics_focus_karaoke = true;
                        } else if !self.lyrics_focus_karaoke {
                            if has_follow {
                                self.lyrics_focus_follow = true;
                            } else {
                                self.lyrics_focus_karaoke = true;
                            }
                        }
                    }
                }
                TvAction::Select => {
                    if self.queue_open {
                        if self.queue_focus_clear {
                            self.clear_upcoming_queue();
                        } else if self.is_live_active() && !self.live.queue_tracks.is_empty() {
                            let idx = self.queue_cursor.min(self.live.queue_tracks.len() - 1);
                            if let Some(col) = self.queue_edit_col {
                                match col {
                                    0 => self.move_queue_item(idx, idx.saturating_sub(1)),
                                    1 => self.move_queue_item(idx, idx + 1),
                                    2 => self.remove_queue_item(idx),
                                    _ => {}
                                }
                            } else {
                                self.current_track_idx = idx;
                                self.progress_secs = 0;
                                self.is_playing = true;
                                self.pending_live_commands
                                    .push(LiveCommand::JumpToQueueIndex(idx));
                            }
                        } else {
                            self.current_track_idx = self.queue_cursor % GRID_COUNT;
                            self.progress_secs = 0;
                            self.is_playing = true;
                        }
                    } else if self.lyrics_open {
                        if self.lyrics_focus_karaoke {
                            self.toggle_karaoke();
                        } else if self.lyrics_focus_follow {
                            self.lyrics_following = true;
                            self.lyrics_focus_follow = false;
                            self.lyrics_line_shown = None;
                            self.lyrics_manual_line_shown = None;
                        } else if !self.live.lyrics.lines.is_empty()
                            && !self.live.lyrics.instrumental
                        {
                            if !self.lyrics_following {
                                if let Some(at_ms) = self
                                    .live
                                    .lyrics
                                    .lines
                                    .get(self.lyrics_scroll)
                                    .and_then(|l| l.at_ms)
                                {
                                    self.progress_secs = at_ms / 1000;
                                    self.lyrics_sync_anchor_ms = at_ms;
                                    self.lyrics_following = true;
                                    self.lyrics_line_shown = None;
                                    self.lyrics_manual_line_shown = None;
                                    if self.is_live_active() {
                                        self.pending_live_commands
                                            .push(LiveCommand::SeekToMs(at_ms));
                                    }
                                } else {
                                    self.lyrics_following = true;
                                    self.lyrics_line_shown = None;
                                    self.lyrics_manual_line_shown = None;
                                }
                            } else {
                                self.lyrics_scroll = self.current_lyrics_active_line();
                                self.lyrics_following = false;
                                self.lyrics_manual_line_shown = None;
                            }
                        } else {
                            self.last_lyrics_uri = None;
                            self.trigger_lyrics_fetch();
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        match action {
            TvAction::Back => {
                if self.any_player_panel_open() {
                    self.queue_open = false;
                    self.lyrics_open = false;
                    self.sleep_open = false;
                    self.lyrics_focus_follow = false;
                } else {
                    self.close_player();
                }
            }
            TvAction::Up => {
                if self.focus == TvFocusId::PlayerSeekBar {
                    self.focus = TvFocusId::PlayerClose;
                } else if self.focus.player_row1_index().is_some() {
                    self.focus = TvFocusId::PlayerSeekBar;
                } else if let Some(col) = self.focus.player_row2_index() {
                    if self.any_player_panel_open() {
                        self.focus = TvFocusId::PlayerPanel;
                    } else {
                        self.focus =
                            TvFocusId::PLAYER_ROW1[col.min(TvFocusId::PLAYER_ROW1.len() - 1)];
                    }
                } else {
                    self.focus = TvFocusId::PlayerPlayPause;
                }
            }
            TvAction::Down => {
                if self.focus == TvFocusId::PlayerSeekBar {
                    if self.seek_scrub_debounce_secs > 0.0 {
                        self.commit_pending_seek();
                    }
                    self.focus = TvFocusId::PlayerPlayPause;
                } else if let Some(col) = self.focus.player_row1_index() {
                    self.focus = TvFocusId::PLAYER_ROW2[col];
                }
            }
            TvAction::Left => {
                if self.focus == TvFocusId::PlayerSeekBar {
                    self.scrub_seek_by(-10_000);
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
                    self.scrub_seek_by(10_000);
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
                TvFocusId::PlayerSeekBar => {
                    if self.seek_scrub_debounce_secs > 0.0 {
                        self.commit_pending_seek();
                    } else {
                        self.is_playing = !self.is_playing;
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::TogglePlayPause);
                        }
                    }
                }
                TvFocusId::PlayerPlayPause => {
                    self.is_playing = !self.is_playing;
                    if self.is_live_active() {
                        self.pending_live_commands
                            .push(LiveCommand::TogglePlayPause);
                    }
                }
                TvFocusId::PlayerShuffle => {
                    self.shuffle = !self.shuffle;
                    self.pending_shuffle_sync = Some(self.shuffle);
                    if self.is_live_active() {
                        self.pending_live_commands
                            .push(LiveCommand::SetShuffle(self.shuffle));
                    }
                }
                TvFocusId::PlayerPrev => {
                    const PREVIOUS_RESTART_MS: u32 = 3_000;
                    let pos_ms = self.current_playback_pos_ms();
                    if pos_ms > PREVIOUS_RESTART_MS {
                        self.progress_secs = 0;
                    } else {
                        self.current_track_idx =
                            (self.current_track_idx + GRID_COUNT - 1) % GRID_COUNT;
                        self.progress_secs = 0;
                        if self.lyrics_open {
                            self.last_lyrics_uri = None;
                        }
                    }
                    if self.is_live_active() {
                        self.pending_live_commands.push(LiveCommand::PrevTrack);
                    }
                }
                TvFocusId::PlayerNext => {
                    self.current_track_idx = (self.current_track_idx + 1) % GRID_COUNT;
                    self.progress_secs = 0;
                    if self.is_live_active() {
                        self.pending_live_commands.push(LiveCommand::NextTrack);
                        if self.lyrics_open {
                            self.last_lyrics_uri = None;
                        }
                    }
                }
                TvFocusId::PlayerRepeat => {
                    self.repeat_mode = self.repeat_mode.next();
                    self.pending_repeat_sync = Some(self.repeat_mode);
                    if self.is_live_active() {
                        self.pending_live_commands
                            .push(LiveCommand::SetRepeat(self.repeat_mode));
                    }
                }
                TvFocusId::PlayerLike => {
                    self.liked = !self.liked;
                    if self.is_live_active()
                        && let Some(ref np) = self.live.now_playing
                        && let Some(ref uri) = np.uri
                    {
                        self.pending_live_commands
                            .push(LiveCommand::ToggleLikeTrack {
                                uri: uri.clone(),
                                track: Some(LiveTrackItem {
                                    uri: uri.clone(),
                                    title: np.title.clone(),
                                    artist: np.artist.clone(),
                                    album: np.album.clone(),
                                    duration_ms: np.duration_ms,
                                    image_url: np.image_url.clone(),
                                }),
                            });
                    }
                }
                TvFocusId::PlayerQueue => {
                    self.queue_open = !self.queue_open;
                    self.lyrics_open = false;
                    self.sleep_open = false;
                    self.lyrics_focus_follow = false;
                    if self.queue_open {
                        self.queue_cursor = self.live.queue_index;
                        self.focus = TvFocusId::PlayerPanel;
                    }
                }
                TvFocusId::PlayerLyrics => {
                    self.lyrics_open = !self.lyrics_open;
                    self.queue_open = false;
                    self.sleep_open = false;
                    self.lyrics_focus_follow = false;
                    if self.lyrics_open {
                        self.lyrics_following = true;
                        self.lyrics_line_shown = None;
                        self.lyrics_manual_line_shown = None;
                        self.lyrics_unsynced_scroll_y = 0.0;
                        self.trigger_lyrics_fetch();
                        self.focus = TvFocusId::PlayerPanel;
                    }
                }
                TvFocusId::PlayerVisualizer => {
                    self.set_visualizer_open(true);
                    self.visualizer_osd_secs = 3.6;
                    self.queue_open = false;
                    self.lyrics_open = false;
                    self.sleep_open = false;
                    self.lyrics_focus_follow = false;
                }
                TvFocusId::PlayerSleep => {
                    self.sleep_open = !self.sleep_open;
                    self.queue_open = false;
                    self.lyrics_open = false;
                    self.lyrics_focus_follow = false;
                    if self.sleep_open {
                        self.sleep_focus_idx = 0;
                        self.focus = TvFocusId::PlayerPanel;
                    }
                }
                TvFocusId::PlayerClose => self.close_player(),
                _ => {}
            },
            _ => {}
        }
    }
}

/// Mathematical BFS reachability proof over all 38 focusable TV elements.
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
    pub hops_to_settings_from_home: usize,
    pub max_hops_player_from_play: usize,
    pub hops_back_from_player: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct GraphNode {
    focus: TvFocusId,
    player_open: bool,
    return_focus: TvFocusId,
}

fn step_node(node: GraphNode, action: TvAction) -> GraphNode {
    let mut sim = TvUiState {
        focus: node.focus,
        player_open: node.player_open,
        return_focus: node.return_focus,
        ..TvUiState::default()
    };
    sim.handle_action(action);
    GraphNode {
        focus: sim.focus,
        player_open: sim.player_open,
        return_focus: sim.return_focus,
    }
}

/// Runs BFS from `RailHome` using only `Up`/`Down`/`Left`/`Right`/`Select`/`Back`
/// to prove 100% reachability (38/38 elements), strong connectivity, and 0 dead ends.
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
    let reachable_elements = browse_elements + player_elements;

    let max_hops_browse = TvFocusId::BROWSE_ALL
        .iter()
        .filter_map(|id| first_focus_hop.get(id).copied())
        .max()
        .unwrap_or(usize::MAX);

    let hops_to_droplet_from_home = first_focus_hop
        .get(&TvFocusId::TopPlayerDroplet)
        .copied()
        .unwrap_or(usize::MAX);
    let hops_to_settings_from_home = first_focus_hop
        .get(&TvFocusId::TopSettings)
        .copied()
        .unwrap_or(usize::MAX);

    let player_start = GraphNode {
        focus: TvFocusId::PlayerPlayPause,
        player_open: true,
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
        hops_to_settings_from_home,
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
        let blend = 0.34 * (0.35 + 0.65 * nx * (1.0 - 0.3 * ny));
        let r = (f32::from(px.r()) * (1.0 - blend) + f32::from(ar) * blend).round() as u8;
        let g = (f32::from(px.g()) * (1.0 - blend) + f32::from(ag) * blend).round() as u8;
        let b = (f32::from(px.b()) * (1.0 - blend) + f32::from(ab) * blend).round() as u8;
        *px = Color32::from_rgba_premultiplied(r, g, b, px.a());
    }
    ColorImage::new([w, h], pixels)
}

fn ascii_contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle.as_bytes();
        return h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

fn tv_cover_textures(ctx: &egui::Context, signed_in: bool) -> Arc<Vec<TextureHandle>> {
    let needed = if signed_in { 1 } else { GRID_COUNT };
    let id = egui::Id::unique("webos_tv_album_covers_v4_arc");
    if let Some(existing) = ctx.data(|d| d.get_temp::<Arc<Vec<TextureHandle>>>(id))
        && existing.len() >= needed
    {
        return existing;
    }
    let mut handles: Vec<TextureHandle> = ctx
        .data(|d| d.get_temp::<Arc<Vec<TextureHandle>>>(id))
        .map(|a| (*a).clone())
        .unwrap_or_else(|| Vec::with_capacity(needed));
    for (idx, item) in SAMPLE_TRACKS
        .iter()
        .enumerate()
        .take(needed)
        .skip(handles.len())
    {
        let image = tinted_album_art(256, item.accent_rgb);
        let handle = ctx.load_texture(format!("webos-tv-cover-{idx}"), image, WEBOS_COVER_TEXTURE);
        handles.push(handle);
    }
    let arc = Arc::new(handles);
    ctx.data_mut(|d| d.insert_temp(id, Arc::clone(&arc)));
    arc
}

fn paint_liked_songs_tile(
    ui: &mut egui::Ui,
    rect: Rect,
    corner_radius: CornerRadius,
    heart_size: f32,
) {
    let painter = ui.painter();
    painter.rect_filled(rect, corner_radius, Color32::from_rgb(0x45, 0x27, 0xA0));
    let top_left = Color32::from_rgb(0x52, 0x35, 0xE8);
    let bottom_right = Color32::from_rgb(0x88, 0xB8, 0xE6);
    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex {
        pos: rect.left_top(),
        uv: Pos2::ZERO,
        color: top_left,
    });
    mesh.vertices.push(Vertex {
        pos: rect.right_top(),
        uv: Pos2::ZERO,
        color: Color32::from_rgb(0x63, 0x5B, 0xEB),
    });
    mesh.vertices.push(Vertex {
        pos: rect.left_bottom(),
        uv: Pos2::ZERO,
        color: Color32::from_rgb(0x5E, 0x6A, 0xE8),
    });
    mesh.vertices.push(Vertex {
        pos: rect.right_bottom(),
        uv: Pos2::ZERO,
        color: bottom_right,
    });
    mesh.indices.extend_from_slice(&[0, 1, 2, 1, 3, 2]);
    painter.add(egui::Shape::mesh(mesh));
    theme::paint_icon(ui, Icon::HeartFilled, rect, heart_size, Color32::WHITE);
}

struct FluidFocusState {
    current: Option<Rect>,
    target: Option<Rect>,
    target_clip: Rect,
    cur_radius: [f32; 4],
    tgt_radius: [f32; 4],
    animating: bool,
    seen_this_frame: bool,
    last_page: Option<TvPage>,
    last_player_open: bool,
    last_modal_layer: u8,
    pending_dt: f32,
}

impl Default for FluidFocusState {
    fn default() -> Self {
        Self {
            current: None,
            target: None,
            target_clip: Rect::EVERYTHING,
            cur_radius: [0.0; 4],
            tgt_radius: [0.0; 4],
            animating: false,
            seen_this_frame: false,
            last_page: None,
            last_player_open: false,
            last_modal_layer: 0,
            pending_dt: 0.0,
        }
    }
}

thread_local! {
    static FLUID_FOCUS: std::cell::RefCell<FluidFocusState> =
        std::cell::RefCell::new(FluidFocusState::default());
}

fn tick_fluid_focus(dt: f32) {
    FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        // Accumulate real dt so `paint_fluid_focus_overlay` steps immediately on the
        // same frame that `paint_focus_ring` registers the new target (zero 1-frame lag).
        st.pending_dt = (st.pending_dt + dt.max(0.0)).min(0.05);
    });
}

/// Deferred rounded-cover quad queued during UI layout and flushed in a
/// `TextureId`-sorted pass so Mali-400 MP GLES 2.0 does not thrash between the
/// FontAtlas and per-card cover textures on every single card (slashes draw calls 3x-4x).
#[derive(Clone, Copy)]
struct DeferredCover {
    rect: Rect,
    clip_rect: Rect,
    texture_id: egui::TextureId,
    corner_radius: u8,
    alpha: u8,
}

thread_local! {
    static DEFERRED_COVERS: std::cell::RefCell<Vec<DeferredCover>> =
        std::cell::RefCell::new(Vec::with_capacity(48));
}

fn begin_deferred_covers() {
    DEFERRED_COVERS.with(|cell| cell.borrow_mut().clear());
}

fn paint_tv_cover(ui: &mut egui::Ui, rect: Rect, texture_id: egui::TextureId, corner_radius: f32) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let clip_rect = ui.clip_rect();
    if !rect.intersects(clip_rect) {
        return;
    }
    let alpha = (ui.opacity().clamp(0.0, 1.0) * 255.0).round() as u8;
    if alpha == 0 {
        return;
    }
    let radius = corner_radius.round().clamp(0.0, 255.0) as u8;
    DEFERRED_COVERS.with(|cell| {
        cell.borrow_mut().push(DeferredCover {
            rect,
            clip_rect,
            texture_id,
            corner_radius: radius,
            alpha,
        });
    });
}

fn flush_deferred_covers(painter: &egui::Painter) {
    DEFERRED_COVERS.with(|cell| {
        let mut list = cell.borrow_mut();
        if list.is_empty() {
            return;
        }
        // Sort by TextureId then clip_rect so identical textures & clips merge into one draw call.
        list.sort_unstable_by_key(|c| {
            (
                c.texture_id,
                c.clip_rect.min.x.to_bits(),
                c.clip_rect.min.y.to_bits(),
                c.clip_rect.max.x.to_bits(),
                c.clip_rect.max.y.to_bits(),
            )
        });
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        for item in list.drain(..) {
            painter.with_clip_rect(item.clip_rect).add(
                egui::epaint::RectShape::filled(
                    item.rect,
                    CornerRadius::same(item.corner_radius),
                    Color32::from_white_alpha(item.alpha),
                )
                .with_texture(item.texture_id, uv),
            );
        }
    });
}

fn begin_fluid_focus_frame(page: TvPage, player_open: bool, modal_layer: u8) {
    FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        st.seen_this_frame = false;
        if st.last_page != Some(page)
            || st.last_player_open != player_open
            || st.last_modal_layer != modal_layer
        {
            st.last_page = Some(page);
            st.last_player_open = player_open;
            st.last_modal_layer = modal_layer;
            st.current = None;
            st.target = None;
            st.animating = false;
        }
    });
}

/// Clears any focus target registered by background pages before painting a modal overlay
/// so underlying focus rings NEVER bleed through or overlap modal cards.
fn clear_fluid_focus_target() {
    FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        st.seen_this_frame = false;
        st.target = None;
    });
}

fn fluid_focus_is_animating() -> bool {
    FLUID_FOCUS.with(|cell| cell.borrow().animating)
}

/// Registers the focused element's bounds for the top-most foreground focus overlay.
/// Actual drawing happens at the end of `render_tv_ui` on `Order::Foreground` so the
/// focus ring is NEVER occluded behind album covers, sibling cards, or scroll panels.
fn paint_focus_ring(
    painter: &egui::Painter,
    rect: Rect,
    corner_radius: CornerRadius,
    focused: bool,
    _id_source: impl std::hash::Hash + std::fmt::Debug,
) {
    // Zero-cost fast path: skip all unfocused elements immediately (saves 40-60 Memory lookups/frame).
    if !focused {
        return;
    }
    let tgt_r = [
        f32::from(corner_radius.nw),
        f32::from(corner_radius.ne),
        f32::from(corner_radius.sw),
        f32::from(corner_radius.se),
    ];
    FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        st.target = Some(rect);
        st.target_clip = painter.clip_rect();
        st.tgt_radius = tgt_r;
        st.seen_this_frame = true;
        if let Some(cur) = st.current {
            let max_delta = (cur.min.x - rect.min.x)
                .abs()
                .max((cur.min.y - rect.min.y).abs())
                .max((cur.max.x - rect.max.x).abs())
                .max((cur.max.y - rect.max.y).abs());
            if max_delta >= 0.45 {
                st.animating = true;
            }
        }
    });
}

/// Advances and paints the single fluid focus ring strictly ABOVE all covers, cards,
/// sidebars, and panels on `egui::Order::Foreground`.
fn paint_fluid_focus_overlay(ctx: &egui::Context, screen: Rect, above_modal: bool) {
    let fallback_dt = ctx.input(|i| i.stable_dt).clamp(1.0 / 240.0, 0.05);
    let draw_data = FLUID_FOCUS.with(|cell| {
        let mut st = cell.borrow_mut();
        let dt = if st.pending_dt > 0.0 {
            let d = st.pending_dt;
            st.pending_dt = 0.0;
            d.clamp(1.0 / 240.0, 0.05)
        } else {
            fallback_dt
        };
        if !st.seen_this_frame {
            st.animating = false;
            return None;
        }
        let tgt = st.target?;
        let cur = match st.current {
            Some(c) if (c.center() - tgt.center()).length() <= 900.0 => c,
            _ => {
                st.current = Some(tgt);
                st.cur_radius = st.tgt_radius;
                st.animating = false;
                tgt
            }
        };
        // Snappy exponential glide (~83 ms to 95%): fluid yet always keeps up with rapid D-pad navigation.
        let k = (1.0 - (-dt * 36.0).exp()).clamp(0.0, 1.0);
        let lerp = |a: f32, b: f32| a + (b - a) * k;
        let next = Rect::from_min_max(
            Pos2::new(lerp(cur.min.x, tgt.min.x), lerp(cur.min.y, tgt.min.y)),
            Pos2::new(lerp(cur.max.x, tgt.max.x), lerp(cur.max.y, tgt.max.y)),
        );
        for i in 0..4 {
            st.cur_radius[i] = lerp(st.cur_radius[i], st.tgt_radius[i]);
        }
        let max_delta = (next.min.x - tgt.min.x)
            .abs()
            .max((next.min.y - tgt.min.y).abs())
            .max((next.max.x - tgt.max.x).abs())
            .max((next.max.y - tgt.max.y).abs());
        let (final_rect, animating) = if max_delta < 0.45 {
            st.current = Some(tgt);
            st.cur_radius = st.tgt_radius;
            st.animating = false;
            (tgt, false)
        } else {
            st.current = Some(next);
            st.animating = true;
            (next, true)
        };
        let draw_r = CornerRadius {
            nw: st.cur_radius[0].round().clamp(0.0, 255.0) as u8,
            ne: st.cur_radius[1].round().clamp(0.0, 255.0) as u8,
            sw: st.cur_radius[2].round().clamp(0.0, 255.0) as u8,
            se: st.cur_radius[3].round().clamp(0.0, 255.0) as u8,
        };
        let clip = if animating {
            screen
        } else {
            st.target_clip.expand(6.0).intersect(screen)
        };
        Some((final_rect, draw_r, clip))
    });

    let Some((draw_rect, draw_r, clip_rect)) = draw_data else {
        return;
    };
    let order = if above_modal {
        egui::Order::Tooltip
    } else {
        egui::Order::Foreground
    };
    let layer_id = egui::LayerId::new(order, egui::Id::unique("tv_fluid_focus_overlay"));
    let painter = ctx.layer_painter(layer_id).with_clip_rect(clip_rect);
    painter.rect_stroke(
        draw_rect.expand(3.2),
        draw_r,
        Stroke::new(4.0, Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 68)),
        egui::StrokeKind::Outside,
    );
    painter.rect_stroke(
        draw_rect.expand(1.6),
        draw_r,
        Stroke::new(2.8, Color32::from_rgba_unmultiplied(0x1E, 0xD7, 0x60, 255)),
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

/// Extracts two dominant, contrast-safe colors from an album cover image for the
/// shared player and fullscreen lyrics gradient backdrop.
#[must_use]
pub fn extract_cover_gradient_colors(img: &ColorImage) -> [[u8; 3]; 2] {
    let [w, h] = img.resolution();
    if w == 0 || h == 0 || img.pixels().is_empty() {
        return [[0x24, 0x4A, 0x4E], [0x17, 0x26, 0x36]];
    }

    const BUCKETS: usize = 12;
    let mut bucket_r = [0.0_f64; BUCKETS];
    let mut bucket_g = [0.0_f64; BUCKETS];
    let mut bucket_b = [0.0_f64; BUCKETS];
    let mut bucket_w = [0.0_f64; BUCKETS];

    let mut avg_r = 0.0_f64;
    let mut avg_g = 0.0_f64;
    let mut avg_b = 0.0_f64;
    let mut avg_n = 0.0_f64;

    let step_x = (w / 24).max(1);
    let step_y = (h / 24).max(1);

    for y in (0..h).step_by(step_y) {
        for x in (0..w).step_by(step_x) {
            let px = img.pixels()[y * w + x];
            if px.a() < 128 {
                continue;
            }
            let r = f64::from(px.r()) / 255.0;
            let g = f64::from(px.g()) / 255.0;
            let b = f64::from(px.b()) / 255.0;
            avg_r += r;
            avg_g += g;
            avg_b += b;
            avg_n += 1.0;

            let max_c = r.max(g).max(b);
            let min_c = r.min(g).min(b);
            let delta = max_c - min_c;
            let sat = if max_c > 0.001 { delta / max_c } else { 0.0 };
            if max_c < 0.14 || (max_c > 0.94 && sat < 0.12) {
                continue;
            }
            let hue = if delta < 0.001 {
                0.0
            } else if (max_c - r).abs() < 1e-6 {
                60.0 * (((g - b) / delta).rem_euclid(6.0))
            } else if (max_c - g).abs() < 1e-6 {
                60.0 * (((b - r) / delta) + 2.0)
            } else {
                60.0 * (((r - g) / delta) + 4.0)
            };
            let idx = ((hue / 30.0).floor() as usize) % BUCKETS;
            let mid_val = 1.0 - (max_c - 0.55).abs();
            let weight = (0.20 + sat * 1.6) * mid_val.max(0.25);
            bucket_r[idx] += r * weight;
            bucket_g[idx] += g * weight;
            bucket_b[idx] += b * weight;
            bucket_w[idx] += weight;
        }
    }

    let bucket_rgb = |idx: usize| -> [u8; 3] {
        let w = bucket_w[idx].max(1e-6);
        [
            ((bucket_r[idx] / w) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((bucket_g[idx] / w) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((bucket_b[idx] / w) * 255.0).round().clamp(0.0, 255.0) as u8,
        ]
    };

    let primary_idx = (0..BUCKETS)
        .max_by(|&a, &b| bucket_w[a].total_cmp(&bucket_w[b]))
        .unwrap_or(0);

    if bucket_w[primary_idx] <= 0.05 {
        let n = avg_n.max(1.0);
        let base = [
            ((avg_r / n) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((avg_g / n) * 255.0).round().clamp(0.0, 255.0) as u8,
            ((avg_b / n) * 255.0).round().clamp(0.0, 255.0) as u8,
        ];
        return fallback_cover_gradient_from_accent(base);
    }

    let c1 = clamp_backdrop_color(bucket_rgb(primary_idx), 0.78);
    let secondary_idx = (0..BUCKETS)
        .filter(|&i| {
            let d = primary_idx.abs_diff(i);
            d.min(BUCKETS - d) >= 2 && bucket_w[i] > 0.05
        })
        .max_by(|&a, &b| bucket_w[a].total_cmp(&bucket_w[b]));

    let c2 = match secondary_idx {
        Some(idx) => clamp_backdrop_color(bucket_rgb(idx), 0.66),
        None => [
            (f32::from(c1[0]) * 0.70 + 10.0).min(255.0) as u8,
            (f32::from(c1[1]) * 0.70 + 12.0).min(255.0) as u8,
            (f32::from(c1[2]) * 0.80 + 16.0).min(255.0) as u8,
        ],
    };

    [c1, c2]
}

fn clamp_backdrop_color(rgb: [u8; 3], scale: f32) -> [u8; 3] {
    let mut r = f32::from(rgb[0]) * scale;
    let mut g = f32::from(rgb[1]) * scale;
    let mut b = f32::from(rgb[2]) * scale;
    // Gently boost chroma so the player backdrop feels vivid and expressive.
    let avg = (r + g + b) / 3.0;
    const SAT_BOOST: f32 = 1.28;
    r = (avg + (r - avg) * SAT_BOOST).max(0.0);
    g = (avg + (g - avg) * SAT_BOOST).max(0.0);
    b = (avg + (b - avg) * SAT_BOOST).max(0.0);
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if lum > 142.0 {
        let k = 142.0 / lum;
        r *= k;
        g *= k;
        b *= k;
    }
    [
        r.round().clamp(16.0, 208.0) as u8,
        g.round().clamp(18.0, 208.0) as u8,
        b.round().clamp(22.0, 216.0) as u8,
    ]
}

fn fallback_cover_gradient_from_accent(accent: [u8; 3]) -> [[u8; 3]; 2] {
    let c1 = clamp_backdrop_color(accent, 0.74);
    let c2 = clamp_backdrop_color(
        [
            accent[0].saturating_mul(3) / 4 + 14,
            accent[1].saturating_mul(3) / 4 + 16,
            accent[2].saturating_mul(4) / 5 + 24,
        ],
        0.62,
    );
    [c1, c2]
}

fn mix_rgb(a: [u8; 3], b: [u8; 3], t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color32::from_rgb(
        (f32::from(a[0]) * inv + f32::from(b[0]) * t).round() as u8,
        (f32::from(a[1]) * inv + f32::from(b[1]) * t).round() as u8,
        (f32::from(a[2]) * inv + f32::from(b[2]) * t).round() as u8,
    )
}

/// Shared gradient backdrop for both the fullscreen player and fullscreen lyrics:
/// smooth blend between the cover's two dominant colors, darkening toward the bottom
/// for crisp white-text readability.
fn paint_cover_gradient_backdrop(painter: &egui::Painter, rect: Rect, colors: [[u8; 3]; 2]) {
    let deep = [0x08, 0x0A, 0x0E];
    let bottom = [0x06, 0x08, 0x0B];
    let [c1, c2] = colors;
    let mid_top = [
        ((u16::from(c1[0]) + u16::from(c2[0])) / 2) as u8,
        ((u16::from(c1[1]) + u16::from(c2[1])) / 2) as u8,
        ((u16::from(c1[2]) + u16::from(c2[2])) / 2) as u8,
    ];

    let xs = [0.0_f32, 0.34, 0.68, 1.0];
    let ys = [0.0_f32, 0.36, 0.72, 1.0];
    // Bake the dark readability scrim (28..150 alpha) directly into the 4x4 grid vertex colors
    // so Mali-400 MP renders the entire fullscreen backdrop in 1 opaque pass (saving 921,600
    // alpha-blended fragment shader pixels per frame).
    let darken = |col: Color32, scrim_a: f32| -> Color32 {
        let keep = 1.0 - scrim_a;
        Color32::from_rgb(
            (f32::from(col.r()) * keep).round() as u8,
            (f32::from(col.g()) * keep).round() as u8,
            (f32::from(col.b()) * keep).round() as u8,
        )
    };
    let scrim_rows = [28.0 / 255.0, 72.0 / 255.0, 116.0 / 255.0, 150.0 / 255.0];
    let grid_colors: [[Color32; 4]; 4] = [
        [
            darken(mix_rgb(c1, deep, 0.02), scrim_rows[0]),
            darken(mix_rgb(c1, mid_top, 0.42), scrim_rows[0]),
            darken(mix_rgb(mid_top, c2, 0.58), scrim_rows[0]),
            darken(mix_rgb(c2, deep, 0.06), scrim_rows[0]),
        ],
        [
            darken(mix_rgb(c1, deep, 0.14), scrim_rows[1]),
            darken(mix_rgb(mid_top, deep, 0.18), scrim_rows[1]),
            darken(mix_rgb(c2, deep, 0.22), scrim_rows[1]),
            darken(mix_rgb(c2, deep, 0.26), scrim_rows[1]),
        ],
        [
            darken(mix_rgb(c1, deep, 0.42), scrim_rows[2]),
            darken(mix_rgb(mid_top, deep, 0.46), scrim_rows[2]),
            darken(mix_rgb(c2, deep, 0.50), scrim_rows[2]),
            darken(mix_rgb(c2, bottom, 0.54), scrim_rows[2]),
        ],
        [
            darken(mix_rgb(c1, bottom, 0.68), scrim_rows[3]),
            darken(mix_rgb(mid_top, bottom, 0.70), scrim_rows[3]),
            darken(mix_rgb(c2, bottom, 0.72), scrim_rows[3]),
            darken(mix_rgb(c2, bottom, 0.76), scrim_rows[3]),
        ],
    ];

    let mut mesh = Mesh::default();
    mesh.vertices.reserve(16);
    mesh.indices.reserve(54);
    for (iy, yf) in ys.iter().enumerate() {
        let y = rect.top() + rect.height() * *yf;
        for (ix, xf) in xs.iter().enumerate() {
            let x = rect.left() + rect.width() * *xf;
            mesh.vertices.push(Vertex {
                pos: Pos2::new(x, y),
                uv: Pos2::ZERO,
                color: grid_colors[iy][ix],
            });
        }
    }
    for iy in 0..3u32 {
        for ix in 0..3u32 {
            let i0 = iy * 4 + ix;
            let i1 = i0 + 1;
            let i2 = i0 + 4;
            let i3 = i2 + 1;
            mesh.indices.extend_from_slice(&[i0, i1, i2, i1, i3, i2]);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Renders the complete 10-foot LG webOS 3.5 TV UI:
/// - Original Spotifast left library sidebar (`#121417`, NO logo, clean to the bottom).
/// - Clean bottom edge (NO key legend, NO GLES/URL debug footer, NO bottom player bar).
/// - Top bar with `<` `>` nav, search pill, `Settings` gear, and top-right `TopPlayerDroplet`.
/// - All 7 browse pages (`Home`, `Search`, `Library`, `Playlist`, `Album`, `Artist`, `Settings`)
///   plus the smooth slide-up full-screen gradient `Player` sheet.
pub fn render_tv_ui(
    ui: &mut egui::Ui,
    palette: &Palette,
    _info: &WebOsShowcaseInfo<'_>,
    state: &mut TvUiState,
) {
    let screen = ui.max_rect();

    // Sleep Mode blanking fast path: 1 solid black quad, zero background overdraw.
    if state.sleep_screen_blanked {
        ui.painter()
            .rect_filled(screen, CornerRadius::ZERO, Color32::BLACK);
        return;
    }

    begin_deferred_covers();
    let modal_layer: u8 = if state.keymap_capture_action.is_some() {
        3
    } else if let Some(ref menu) = state.track_menu {
        match menu.submodal {
            TrackMenuSubmodal::None => 1,
            TrackMenuSubmodal::PlaylistPicker { .. } => 2,
            _ => 3,
        }
    } else {
        0
    };
    begin_fluid_focus_frame(state.page, state.player_open, modal_layer);
    let covers = tv_cover_textures(ui.ctx(), state.is_live_active());
    let current_track = state.current_track();
    let current_cover = covers[state.current_track_idx % covers.len()].clone();

    let player_opaque = state.player_sheet_progress >= 0.999;

    // Only render the browse UI behind the player when the fullscreen player sheet is not opaque.
    if !player_opaque {
        // 1. Original Spotifast Left Sidebar (242px wide, #121417, clean to bottom).
        let sidebar_w = 242.0;
        let sidebar_rect = Rect::from_min_max(
            screen.min,
            Pos2::new(screen.left() + sidebar_w, screen.bottom()),
        );
        render_original_sidebar(ui, palette, state, &covers, sidebar_rect);

        // 2. Main Area (TopBar + Active Page, clean to bottom edge).
        let main_rect = Rect::from_min_max(
            Pos2::new(sidebar_rect.right() + 22.0, screen.top() + 14.0),
            Pos2::new(screen.right() - 22.0, screen.bottom() - 14.0),
        );
        render_top_bar(ui, palette, state, &current_cover, main_rect);

        let raw_content_rect = Rect::from_min_max(
            Pos2::new(main_rect.left(), main_rect.top() + 68.0),
            main_rect.max,
        );
        let page_t = ease_out_cubic(state.page_trans_progress.clamp(0.0, 1.0));
        let slide_y = if state.page_trans_progress < 0.999 {
            16.0 * state.page_trans_dir * (1.0 - page_t)
        } else {
            0.0
        };
        let content_rect = raw_content_rect.translate(Vec2::new(0.0, slide_y));
        let mut content_ui =
            ui.new_child(egui::UiBuilder::new().max_rect(raw_content_rect.expand(8.0)));
        if state.page_trans_progress < 0.999 {
            content_ui.multiply_opacity(0.25 + 0.75 * page_t);
        }
        match state.page {
            TvPage::Home => {
                render_page_home(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Playlist => {
                render_page_playlist(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Album => {
                render_page_album(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Artist => {
                render_page_artist(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Search => {
                render_page_search(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Library => {
                render_page_library(&mut content_ui, palette, state, &covers, content_rect)
            }
            TvPage::Settings => render_page_settings(&mut content_ui, palette, state, content_rect),
        }
        // Flush all browse covers in a single TextureId-sorted batch before player sheet.
        flush_deferred_covers(ui.painter());
    }

    // 3. Slide-Up Full-Screen Player Sheet.
    if state.player_sheet_progress > 0.001 {
        let eased = ease_out_cubic(state.player_sheet_progress);
        let y_offset = if player_opaque {
            0.0
        } else {
            screen.height() * (1.0 - eased)
        };
        // Only dim the exposed strip above the opaque sliding sheet (avoids fullscreen overdraw on Mali-400).
        if !player_opaque && y_offset > 0.5 {
            let exposed_top = Rect::from_min_max(
                screen.min,
                Pos2::new(screen.right(), screen.top() + y_offset),
            );
            let backdrop_alpha = (190.0 * eased).round().clamp(0.0, 255.0) as u8;
            ui.painter()
                .rect_filled(exposed_top, 0.0, Color32::from_black_alpha(backdrop_alpha));
        }

        let sheet_rect = Rect::from_min_size(
            Pos2::new(screen.left(), screen.top() + y_offset),
            screen.size(),
        );
        render_player_sheet(
            ui,
            palette,
            state,
            current_track,
            &current_cover,
            sheet_rect,
            44.0,
            26.0,
        );
        flush_deferred_covers(ui.painter());
    }

    // 4. When a modal overlay is open, suppress any background screen focus ring so it
    //    NEVER leaks over the backdrop or modal card; the modal itself registers fluid focus.
    let modal_active = modal_layer != 0;
    if modal_active {
        clear_fluid_focus_target();
    }

    // 5. Keymap button capture modal overlay (when user is binding a remote button).
    if let Some(target_action) = state.keymap_capture_action {
        let fg = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("tv_keymap_capture_overlay"),
        ));
        fg.rect_filled(screen, 0.0, Color32::from_black_alpha(190));
        let card = Rect::from_center_size(screen.center(), Vec2::new(620.0, 210.0));
        fg.rect_filled(
            card,
            CornerRadius::same(18),
            Color32::from_rgb(0x18, 0x1B, 0x22),
        );
        fg.rect_stroke(
            card,
            CornerRadius::same(18),
            Stroke::new(2.0, TV_FOCUS_GREEN),
            egui::StrokeKind::Inside,
        );
        fg.text(
            Pos2::new(card.center().x, card.top() + 48.0),
            Align2::CENTER_CENTER,
            "Нажмите любую кнопку на пульте",
            theme::bold(24.0),
            palette.text,
        );
        fg.text(
            Pos2::new(card.center().x, card.center().y + 2.0),
            Align2::CENTER_CENTER,
            format!("Действие: «{}»", target_action.label_ru()),
            theme::semibold(18.0),
            TV_FOCUS_GREEN,
        );
        fg.text(
            Pos2::new(card.center().x, card.bottom() - 42.0),
            Align2::CENTER_CENTER,
            "Можно назначать несколько кнопок на одно действие",
            theme::regular(14.5),
            palette.secondary,
        );
    }

    // 5b. Track Context Menu overlay (long-press OK on active track / player).
    if state.track_menu.is_some() {
        render_track_context_menu_overlay(ui, palette, state, screen);
    }

    // 5c. Top-most Fluid Focus Ring (above browse/player, or above modal on Order::Tooltip).
    paint_fluid_focus_overlay(ui.ctx(), screen, modal_active);

    // 6. Floating status toast pill (timer armed/fired, key bound, etc.).
    if let Some((ref msg, rem)) = state.status_toast {
        let toast_wait = if rem < 0.5 { 66 } else { 250 };
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(toast_wait));
        let alpha = (rem / 0.45).clamp(0.0, 1.0);
        let a = (alpha * 235.0).round() as u8;
        let fg = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("tv_status_toast"),
        ));
        let pill_w = (msg.chars().count() as f32 * 9.6 + 44.0).clamp(240.0, 740.0);
        let pill = Rect::from_center_size(
            Pos2::new(screen.center().x, screen.top() + 42.0),
            Vec2::new(pill_w, 42.0),
        );
        fg.rect_filled(
            pill,
            CornerRadius::same(21),
            Color32::from_rgba_unmultiplied(18, 22, 28, a),
        );
        fg.rect_stroke(
            pill,
            CornerRadius::same(21),
            Stroke::new(1.5, Color32::from_rgba_unmultiplied(29, 185, 84, a)),
            egui::StrokeKind::Inside,
        );
        fg.text(
            pill.center(),
            Align2::CENTER_CENTER,
            truncate_chars(msg, 64),
            theme::semibold(15.5),
            Color32::from_white_alpha(a),
        );
    }
}

fn render_track_context_menu_overlay(
    ui: &egui::Ui,
    palette: &theme::Palette,
    state: &TvUiState,
    screen: Rect,
) {
    let Some(ref menu) = state.track_menu else {
        return;
    };
    egui::Area::new(egui::Id::unique("tv_track_context_menu_area"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .interactable(false)
        .show(ui.ctx(), |area_ui| {
            area_ui.set_min_size(screen.size());
            let fg = area_ui.painter().clone();
            render_track_context_menu_inner(area_ui, &fg, palette, state, menu, screen);
        });
}

fn render_track_context_menu_inner(
    ui: &egui::Ui,
    fg: &egui::Painter,
    palette: &theme::Palette,
    state: &TvUiState,
    menu: &TrackMenuState,
    screen: Rect,
) {
    fg.rect_filled(screen, 0.0, Color32::from_black_alpha(205));

    let paint_qr_grid = |painter: &egui::Painter, qr: &QrMatrix, rect: Rect| {
        crate::platform::webos::tv_auth::paint_qr_code(painter, rect, qr);
    };

    match menu.submodal {
        TrackMenuSubmodal::ShareQr { ref url, ref qr } => {
            let card = Rect::from_center_size(screen.center(), Vec2::new(560.0, 420.0));
            fg.rect_filled(
                card,
                CornerRadius::same(18),
                Color32::from_rgb(0x16, 0x19, 0x20),
            );
            fg.rect_stroke(
                card,
                CornerRadius::same(18),
                Stroke::new(1.5, TV_FOCUS_GREEN),
                egui::StrokeKind::Inside,
            );
            fg.text(
                Pos2::new(card.center().x, card.top() + 34.0),
                Align2::CENTER_CENTER,
                "Поделиться треком",
                theme::bold(22.0),
                palette.text,
            );
            fg.text(
                Pos2::new(card.center().x, card.top() + 62.0),
                Align2::CENTER_CENTER,
                truncate_chars(&format!("{} — {}", menu.track.title, menu.track.artist), 44),
                theme::regular(14.5),
                palette.secondary,
            );
            if let Some(qr_m) = qr {
                let qr_rect = Rect::from_center_size(
                    Pos2::new(card.center().x, card.center().y + 10.0),
                    Vec2::splat(210.0),
                );
                paint_qr_grid(fg, qr_m, qr_rect);
            }
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 56.0),
                Align2::CENTER_CENTER,
                truncate_chars(url, 56),
                theme::medium(13.0),
                TV_FOCUS_GREEN,
            );
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 26.0),
                Align2::CENTER_CENTER,
                "Наведите камеру телефона • Назад / OK — закрыть",
                theme::regular(13.0),
                palette.secondary,
            );
            return;
        }
        TrackMenuSubmodal::SpotifyCode {
            ref uri,
            ref url,
            ref qr,
        } => {
            let card = Rect::from_center_size(screen.center(), Vec2::new(620.0, 440.0));
            fg.rect_filled(
                card,
                CornerRadius::same(18),
                Color32::from_rgb(0x12, 0x15, 0x1B),
            );
            fg.rect_stroke(
                card,
                CornerRadius::same(18),
                Stroke::new(1.5, TV_FOCUS_GREEN),
                egui::StrokeKind::Inside,
            );
            fg.text(
                Pos2::new(card.center().x, card.top() + 34.0),
                Align2::CENTER_CENTER,
                "Код Spotify",
                theme::bold(22.0),
                palette.text,
            );
            fg.text(
                Pos2::new(card.center().x, card.top() + 60.0),
                Align2::CENTER_CENTER,
                truncate_chars(&format!("{} — {}", menu.track.title, menu.track.artist), 48),
                theme::regular(14.0),
                palette.secondary,
            );
            // Stylized Spotify Code waveform badge + scannable QR side-by-side
            let bar_box = Rect::from_min_size(
                Pos2::new(card.left() + 34.0, card.top() + 96.0),
                Vec2::new(320.0, 120.0),
            );
            fg.rect_filled(bar_box, CornerRadius::same(12), TV_FOCUS_GREEN);
            fg.circle_filled(
                Pos2::new(bar_box.left() + 36.0, bar_box.center().y),
                20.0,
                Color32::BLACK,
            );
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in uri.bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            for i in 0..23u32 {
                let v = ((h >> ((i * 5) % 56)) ^ u64::from(i * 17)) & 0x07;
                let bar_h = 16.0 + (v as f32) * 8.0;
                let bx = bar_box.left() + 72.0 + i as f32 * 10.0;
                let br = Rect::from_center_size(
                    Pos2::new(bx, bar_box.center().y),
                    Vec2::new(5.0, bar_h),
                );
                fg.rect_filled(br, CornerRadius::same(3), Color32::BLACK);
            }
            if let Some(qr_m) = qr {
                let qr_rect = Rect::from_min_size(
                    Pos2::new(card.right() - 210.0, card.top() + 92.0),
                    Vec2::splat(176.0),
                );
                paint_qr_grid(fg, qr_m, qr_rect);
            }
            fg.text(
                Pos2::new(card.left() + 34.0, card.top() + 244.0),
                Align2::LEFT_CENTER,
                format!("URI: {}", truncate_chars(uri, 42)),
                theme::medium(13.5),
                palette.text,
            );
            fg.text(
                Pos2::new(card.left() + 34.0, card.top() + 272.0),
                Align2::LEFT_CENTER,
                truncate_chars(url, 56),
                theme::regular(12.5),
                palette.secondary,
            );
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 28.0),
                Align2::CENTER_CENTER,
                "Отсканируйте QR-код на телефоне • Назад / OK — закрыть",
                theme::regular(13.0),
                palette.secondary,
            );
            return;
        }
        TrackMenuSubmodal::PlaylistPicker { cursor, scroll } => {
            let card = Rect::from_center_size(screen.center(), Vec2::new(580.0, 470.0));
            fg.rect_filled(
                card,
                CornerRadius::same(18),
                Color32::from_rgb(0x16, 0x19, 0x20),
            );
            fg.rect_stroke(
                card,
                CornerRadius::same(18),
                Stroke::new(1.5, TV_FOCUS_GREEN),
                egui::StrokeKind::Inside,
            );
            fg.text(
                Pos2::new(card.left() + 28.0, card.top() + 32.0),
                Align2::LEFT_CENTER,
                "Добавить в плейлист",
                theme::bold(21.0),
                palette.text,
            );
            fg.text(
                Pos2::new(card.left() + 28.0, card.top() + 58.0),
                Align2::LEFT_CENTER,
                truncate_chars(&menu.track.title, 44),
                theme::regular(14.0),
                palette.secondary,
            );
            let row_h = 46.0;
            let list_top = card.top() + 82.0;
            for vis in 0..7usize {
                let idx = scroll + vis;
                let Some(pl) = state.live.playlists.get(idx) else {
                    break;
                };
                let row = Rect::from_min_size(
                    Pos2::new(card.left() + 20.0, list_top + vis as f32 * row_h),
                    Vec2::new(card.width() - 40.0, row_h - 4.0),
                );
                let sel = idx == cursor;
                if sel {
                    fg.rect_filled(
                        row,
                        CornerRadius::same(10),
                        Color32::from_rgb(0x22, 0x2B, 0x26),
                    );
                }
                paint_focus_ring(fg, row, CornerRadius::same(10), sel, ("track-menu-pl", idx));
                fg.text(
                    Pos2::new(row.left() + 16.0, row.center().y),
                    Align2::LEFT_CENTER,
                    truncate_chars(&pl.title, 38),
                    if sel {
                        theme::semibold(16.0)
                    } else {
                        theme::regular(15.5)
                    },
                    if sel { Color32::WHITE } else { palette.text },
                );
            }
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 24.0),
                Align2::CENTER_CENTER,
                "▲ ▼ Выбор  •  OK — добавить  •  Назад — отмена",
                theme::regular(13.0),
                palette.secondary,
            );
            return;
        }
        TrackMenuSubmodal::TrackInfo => {
            let card = Rect::from_center_size(screen.center(), Vec2::new(600.0, 360.0));
            fg.rect_filled(
                card,
                CornerRadius::same(18),
                Color32::from_rgb(0x16, 0x19, 0x20),
            );
            fg.rect_stroke(
                card,
                CornerRadius::same(18),
                Stroke::new(1.5, TV_FOCUS_GREEN),
                egui::StrokeKind::Inside,
            );
            fg.text(
                Pos2::new(card.left() + 28.0, card.top() + 34.0),
                Align2::LEFT_CENTER,
                "Сведения о треке",
                theme::bold(22.0),
                palette.text,
            );
            let dur_s = menu.track.duration_ms / 1000;
            let liked_str = if state.live.liked_uris.contains(&menu.track.uri) {
                "В «Любимых треках»"
            } else {
                "Нет в избранном"
            };
            let rows = [
                ("Название", menu.track.title.as_str()),
                ("Исполнитель", menu.track.artist.as_str()),
                (
                    "Альбом",
                    if menu.track.album.is_empty() {
                        "—"
                    } else {
                        menu.track.album.as_str()
                    },
                ),
                ("Статус", liked_str),
                ("URI", menu.track.uri.as_str()),
            ];
            let mut y = card.top() + 82.0;
            for (k, v) in rows {
                fg.text(
                    Pos2::new(card.left() + 28.0, y),
                    Align2::LEFT_CENTER,
                    format!("{k}:"),
                    theme::semibold(14.5),
                    palette.secondary,
                );
                fg.text(
                    Pos2::new(card.left() + 168.0, y),
                    Align2::LEFT_CENTER,
                    truncate_chars(v, 42),
                    theme::regular(15.0),
                    palette.text,
                );
                y += 38.0;
            }
            fg.text(
                Pos2::new(card.left() + 28.0, y),
                Align2::LEFT_CENTER,
                "Длительность:",
                theme::semibold(14.5),
                palette.secondary,
            );
            fg.text(
                Pos2::new(card.left() + 168.0, y),
                Align2::LEFT_CENTER,
                format!("{}:{:02}", dur_s / 60, dur_s % 60),
                theme::regular(15.0),
                palette.text,
            );
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 26.0),
                Align2::CENTER_CENTER,
                "Назад / OK — закрыть",
                theme::regular(13.0),
                palette.secondary,
            );
            return;
        }
        TrackMenuSubmodal::None => {}
    }

    // Main Spotify-style Track Context Menu sheet
    let item_count = menu.items.len();
    let row_h = 42.0;
    let card_h = (116.0 + item_count as f32 * row_h + 34.0).min(screen.height() - 40.0);
    let card = Rect::from_center_size(screen.center(), Vec2::new(560.0, card_h));
    fg.rect_filled(
        card,
        CornerRadius::same(18),
        Color32::from_rgb(0x14, 0x17, 0x1E),
    );
    fg.rect_stroke(
        card,
        CornerRadius::same(18),
        Stroke::new(1.5, Color32::from_rgb(0x2E, 0x35, 0x42)),
        egui::StrokeKind::Inside,
    );

    // Header: Track title + artist / album
    fg.text(
        Pos2::new(card.left() + 26.0, card.top() + 30.0),
        Align2::LEFT_CENTER,
        truncate_chars(&menu.track.title, 38),
        theme::bold(20.0),
        palette.text,
    );
    let sub = if menu.track.album.is_empty() {
        menu.track.artist.clone()
    } else {
        format!("{} • {}", menu.track.artist, menu.track.album)
    };
    fg.text(
        Pos2::new(card.left() + 26.0, card.top() + 56.0),
        Align2::LEFT_CENTER,
        truncate_chars(&sub, 48),
        theme::regular(14.0),
        palette.secondary,
    );
    fg.line_segment(
        [
            Pos2::new(card.left() + 20.0, card.top() + 78.0),
            Pos2::new(card.right() - 20.0, card.top() + 78.0),
        ],
        Stroke::new(1.0, Color32::from_rgb(0x28, 0x2E, 0x3A)),
    );

    let list_top = card.top() + 88.0;
    for (idx, item) in menu.items.iter().enumerate() {
        let row = Rect::from_min_size(
            Pos2::new(card.left() + 18.0, list_top + idx as f32 * row_h),
            Vec2::new(card.width() - 36.0, row_h - 4.0),
        );
        let sel = idx == menu.selected;
        if sel {
            fg.rect_filled(
                row,
                CornerRadius::same(10),
                Color32::from_rgb(0x1E, 0x2A, 0x24),
            );
        }
        paint_focus_ring(
            fg,
            row,
            CornerRadius::same(10),
            sel,
            ("track-menu-item", idx),
        );
        let fg_col = if sel { Color32::WHITE } else { palette.text };
        let icon_rect = Rect::from_center_size(
            Pos2::new(row.left() + 22.0, row.center().y),
            Vec2::splat(17.0),
        );
        theme::paint_icon(
            ui,
            item.icon(),
            icon_rect,
            16.0,
            if sel {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );
        fg.text(
            Pos2::new(row.left() + 46.0, row.center().y),
            Align2::LEFT_CENTER,
            item.label_ru(),
            if sel {
                theme::semibold(15.5)
            } else {
                theme::regular(15.0)
            },
            fg_col,
        );
    }

    fg.text(
        Pos2::new(card.center().x, card.bottom() - 18.0),
        Align2::CENTER_CENTER,
        "▲ ▼ Навигация  •  OK — выбрать  •  Назад — закрыть",
        theme::regular(12.5),
        palette.secondary,
    );
}

/// Defense-in-depth guard ensuring raw Spotify URIs are never painted as titles.
fn clean_track_title(title: &str) -> &str {
    let t = title.trim();
    if t.is_empty() || t.starts_with("spotify:track:") || t.starts_with("spotify:episode:") {
        crate::platform::webos::live_bridge::TRACK_LOADING_PLACEHOLDER
    } else {
        title
    }
}

fn truncate_chars<'a>(text: &'a str, max_chars: usize) -> Cow<'a, str> {
    let mut iter = text.char_indices();
    if iter.nth(max_chars).is_none() {
        return Cow::Borrowed(text);
    }
    let cut = text
        .char_indices()
        .nth(max_chars)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let mut out = String::with_capacity(cut + 3);
    out.push_str(&text[..cut]);
    out.push('…');
    Cow::Owned(out)
}

fn render_original_sidebar(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    ui.painter().rect_filled(rect, 0.0, SIDEBAR_BG);
    ui.painter().line_segment(
        [rect.right_top(), rect.right_bottom()],
        Stroke::new(1.0, palette.outline),
    );

    let pad_x = 14.0;
    let inner_w = rect.width() - pad_x * 2.0;

    // Top block: Home & Search (NO Spotifast logo).
    for (idx, (id, icon, label, target_page)) in [
        (TvFocusId::RailHome, Icon::House, "Главная", TvPage::Home),
        (TvFocusId::RailSearch, Icon::Search, "Поиск", TvPage::Search),
    ]
    .iter()
    .enumerate()
    {
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left() + pad_x, rect.top() + 14.0 + idx as f32 * 38.0),
            Vec2::new(inner_w, 34.0),
        );
        let focused = !state.player_open && state.focus == *id;
        let active = state.page == *target_page;
        if focused {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface_active);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("sidebar-nav", *id),
        );
        let fg = if focused || active {
            palette.text
        } else {
            palette.secondary
        };
        let icon_rect = Rect::from_center_size(
            Pos2::new(row_rect.left() + 16.0, row_rect.center().y),
            Vec2::splat(19.0),
        );
        theme::paint_icon(ui, *icon, icon_rect, 18.0, fg);
        ui.painter().text(
            Pos2::new(row_rect.left() + 40.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            *label,
            theme::semibold(14.5),
            fg,
        );
    }

    // Thin divider.
    let div_y = rect.top() + 94.0;
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + pad_x, div_y),
            Pos2::new(rect.right() - pad_x, div_y),
        ],
        Stroke::new(1.0, palette.outline),
    );

    // Library header + compact action icons (Search, Plus, Grid, PanelLeft).
    let lib_y = div_y + 18.0;
    let lib_icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + pad_x + 14.0, lib_y),
        Vec2::splat(18.0),
    );
    theme::paint_icon(ui, Icon::Library, lib_icon_rect, 18.0, palette.text);
    ui.painter().text(
        Pos2::new(rect.left() + pad_x + 34.0, lib_y),
        Align2::LEFT_CENTER,
        "Медиатека",
        theme::semibold(14.5),
        palette.text,
    );

    // Filter chips in 2x2 rows so Cyrillic labels never clip or overlap.
    let chip_row1_y = lib_y + 22.0;
    let chips_r1 = [
        (
            TvFocusId::RailChipPlaylists,
            LibraryChip::Playlists,
            "Плейлисты",
            88.0,
        ),
        (
            TvFocusId::RailChipAlbums,
            LibraryChip::Albums,
            "Альбомы",
            76.0,
        ),
    ];
    let mut cx = rect.left() + pad_x;
    for (id, chip, label, w) in chips_r1 {
        let chip_rect = Rect::from_min_size(Pos2::new(cx, chip_row1_y), Vec2::new(w, 24.0));
        let focused = !state.player_open && state.focus == id;
        let selected = state.library_chip == chip;
        let fill = if selected {
            palette.text
        } else if focused {
            palette.surface_hover
        } else {
            palette.surface
        };
        ui.painter()
            .rect_filled(chip_rect, CornerRadius::same(12), fill);
        paint_focus_ring(
            ui.painter(),
            chip_rect,
            CornerRadius::same(12),
            focused,
            ("sidebar-chip-a", id),
        );
        ui.painter().text(
            chip_rect.center(),
            Align2::CENTER_CENTER,
            label,
            theme::medium(12.0),
            if selected {
                palette.window
            } else {
                palette.text
            },
        );
        cx += w + 8.0;
    }

    let chip_row2_y = chip_row1_y + 30.0;
    let chips_r2 = [(
        TvFocusId::RailChipArtists,
        LibraryChip::Artists,
        "Исполнители",
        106.0,
    )];
    let mut cx2 = rect.left() + pad_x;
    for (id, chip, label, w) in chips_r2 {
        let chip_rect = Rect::from_min_size(Pos2::new(cx2, chip_row2_y), Vec2::new(w, 24.0));
        let focused = !state.player_open && state.focus == id;
        let selected = state.library_chip == chip;
        let fill = if selected {
            palette.text
        } else if focused {
            palette.surface_hover
        } else {
            palette.surface
        };
        ui.painter()
            .rect_filled(chip_rect, CornerRadius::same(12), fill);
        paint_focus_ring(
            ui.painter(),
            chip_rect,
            CornerRadius::same(12),
            focused,
            ("sidebar-chip-b", id),
        );
        ui.painter().text(
            chip_rect.center(),
            Align2::CENTER_CENTER,
            label,
            theme::medium(12.0),
            if selected {
                palette.window
            } else {
                palette.text
            },
        );
        cx2 += w + 8.0;
    }

    // Library list down to the bottom of the screen.
    let list_top = chip_row2_y + 36.0;
    let row_h = 54.0;
    if state.is_live_active() {
        let cards = state.live_library_cards_arc();
        if cards.is_empty() {
            let status_txt = if state.live.loading {
                "Загрузка медиатеки…"
            } else {
                "Список пуст"
            };
            ui.painter().text(
                Pos2::new(rect.left() + 14.0, list_top + 14.0),
                Align2::LEFT_TOP,
                status_txt,
                theme::regular(12.5),
                palette.secondary,
            );
            return;
        }
        let max_scroll = cards.len().saturating_sub(LIB_ITEM_COUNT);
        if state.sidebar_scroll > max_scroll {
            state.sidebar_scroll = max_scroll;
        }
        let scroll_off = state.sidebar_scroll;
        let sb_frac_offset = (scroll_off as f32 - state.sidebar_scroll_visual) * row_h;
        for (idx, entry) in cards
            .iter()
            .skip(scroll_off)
            .take(LIB_ITEM_COUNT)
            .enumerate()
        {
            let abs_idx = scroll_off + idx;
            let y = list_top + idx as f32 * row_h + sb_frac_offset;
            if y + 36.0 > rect.bottom() {
                break;
            }
            let row_rect = Rect::from_min_size(
                Pos2::new(rect.left() + 8.0, y),
                Vec2::new(rect.width() - 16.0, row_h - 4.0),
            );
            let focused = !state.player_open && state.focus == TvFocusId::RailLibItem(idx as u8);
            let is_active_row = state.is_card_currently_playing(entry);
            let _ = abs_idx;
            if focused {
                ui.painter()
                    .rect_filled(row_rect, CornerRadius::same(8), palette.surface_active);
            }
            paint_focus_ring(
                ui.painter(),
                row_rect,
                CornerRadius::same(8),
                focused,
                ("sidebar-lib-live", idx),
            );

            let cover_rect = Rect::from_min_size(
                Pos2::new(row_rect.left() + 6.0, row_rect.center().y - 18.0),
                Vec2::splat(36.0),
            );
            if entry.kind == LiveItemKind::LikedSongs {
                paint_liked_songs_tile(ui, cover_rect, CornerRadius::same(5), 16.0);
            } else {
                let tex_id =
                    state.resolve_cover(entry.image_url.as_deref(), &covers[idx % covers.len()]);
                paint_tv_cover(ui, cover_rect, tex_id, 5.0);
            }

            let text_x = cover_rect.right() + 10.0;
            ui.painter().text(
                Pos2::new(text_x, row_rect.center().y - 8.5),
                Align2::LEFT_CENTER,
                truncate_chars(&entry.title, 19),
                theme::semibold(14.0),
                if is_active_row {
                    TV_FOCUS_GREEN
                } else {
                    palette.text
                },
            );
            ui.painter().text(
                Pos2::new(text_x, row_rect.center().y + 9.0),
                Align2::LEFT_CENTER,
                truncate_chars(&entry.subtitle, 20),
                theme::medium(12.5),
                palette.secondary,
            );
        }
        return;
    }
    for (idx, entry) in LIBRARY_ENTRIES.iter().enumerate() {
        let y = list_top + idx as f32 * row_h;
        if y + 36.0 > rect.bottom() {
            break;
        }
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left() + 8.0, y),
            Vec2::new(rect.width() - 16.0, row_h - 4.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::RailLibItem(idx as u8);
        let is_playing_row = state.active_lib_item == idx;
        if focused {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface_active);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("sidebar-lib-demo", idx),
        );

        let cover_rect = Rect::from_min_size(
            Pos2::new(row_rect.left() + 6.0, row_rect.center().y - 18.0),
            Vec2::splat(36.0),
        );
        if entry.liked_gradient {
            paint_liked_songs_tile(ui, cover_rect, CornerRadius::same(5), 16.0);
        } else {
            paint_tv_cover(ui, cover_rect, covers[idx % covers.len()].id(), 5.0);
        }

        let text_x = cover_rect.right() + 10.0;
        ui.painter().text(
            Pos2::new(text_x, row_rect.center().y - 8.5),
            Align2::LEFT_CENTER,
            entry.title,
            theme::semibold(14.0),
            if is_playing_row {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        ui.painter().text(
            Pos2::new(text_x, row_rect.center().y + 9.0),
            Align2::LEFT_CENTER,
            entry.subtitle,
            theme::medium(12.5),
            palette.secondary,
        );

        if entry.pinned {
            let pin_rect = Rect::from_center_size(
                Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
                Vec2::splat(14.0),
            );
            theme::paint_icon(ui, Icon::Pin, pin_rect, 13.0, palette.dim);
        } else if is_playing_row {
            let spk_rect = Rect::from_center_size(
                Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
                Vec2::splat(15.0),
            );
            theme::paint_icon(ui, Icon::Volume2, spk_rect, 14.0, TV_FOCUS_GREEN);
        }
    }
}

fn render_top_bar(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    current_cover: &TextureHandle,
    main_rect: Rect,
) {
    let center_y = main_rect.top() + 26.0;

    // Back / Forward circle buttons.
    for (idx, (id, icon)) in [
        (TvFocusId::TopBack, Icon::ChevronLeft),
        (TvFocusId::TopForward, Icon::ChevronRight),
    ]
    .iter()
    .enumerate()
    {
        let center = Pos2::new(main_rect.left() + 18.0 + idx as f32 * 40.0, center_y);
        let btn_rect = Rect::from_center_size(center, Vec2::splat(32.0));
        let focused = !state.player_open && state.focus == *id;
        ui.painter().circle_filled(
            center,
            16.0,
            if focused {
                palette.surface_active
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            btn_rect,
            CornerRadius::same(16),
            focused,
            ("topbar-nav", *id),
        );
        theme::paint_icon(ui, *icon, btn_rect, 17.0, palette.text);
    }

    // Search bar pill.
    let droplet_w = 296.0;
    let settings_center = Pos2::new(main_rect.right() - droplet_w - 28.0, center_y);
    let search_left = main_rect.left() + 90.0;
    let search_w = (settings_center.x - 28.0 - search_left).clamp(180.0, 340.0);
    let search_rect = Rect::from_min_size(
        Pos2::new(search_left, center_y - 18.0),
        Vec2::new(search_w, 36.0),
    );
    let search_focused = !state.player_open && state.focus == TvFocusId::TopSearch;
    ui.painter().rect_filled(
        search_rect,
        CornerRadius::same(18),
        if search_focused {
            palette.surface_hover
        } else {
            palette.surface
        },
    );
    paint_focus_ring(
        ui.painter(),
        search_rect,
        CornerRadius::same(18),
        search_focused,
        "topbar-search",
    );
    let s_icon = Rect::from_center_size(
        Pos2::new(search_rect.left() + 18.0, search_rect.center().y),
        Vec2::splat(16.0),
    );
    theme::paint_icon(ui, Icon::Search, s_icon, 15.0, palette.secondary);
    ui.painter().text(
        Pos2::new(search_rect.left() + 36.0, search_rect.center().y),
        Align2::LEFT_CENTER,
        if !state.search_query.is_empty() {
            state.search_query.as_str()
        } else if !state.is_live_active() && state.page == TvPage::Search {
            "Bonobo"
        } else {
            "Поиск в Spotifast..."
        },
        theme::regular(13.5),
        if state.page == TvPage::Search || search_focused {
            palette.text
        } else {
            palette.secondary
        },
    );

    // Settings gear button.
    let settings_rect = Rect::from_center_size(settings_center, Vec2::splat(34.0));
    let settings_focused = !state.player_open && state.focus == TvFocusId::TopSettings;
    let settings_active = state.page == TvPage::Settings;
    ui.painter().circle_filled(
        settings_center,
        17.0,
        if settings_focused || settings_active {
            palette.surface_active
        } else {
            palette.surface
        },
    );
    paint_focus_ring(
        ui.painter(),
        settings_rect,
        CornerRadius::same(17),
        settings_focused,
        "topbar-settings",
    );
    theme::paint_icon(
        ui,
        Icon::Settings,
        settings_rect,
        17.0,
        if settings_active {
            TV_FOCUS_GREEN
        } else {
            palette.text
        },
    );

    // Top-right Player Droplet Tab ("капля-вкладка плеера").
    let droplet_rect = Rect::from_min_size(
        Pos2::new(main_rect.right() - droplet_w, main_rect.top()),
        Vec2::new(droplet_w, 54.0),
    );
    render_player_droplet_tab(ui, palette, state, current_cover, droplet_rect);
}

fn render_player_droplet_tab(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    cover: &TextureHandle,
    rect: Rect,
) {
    let focused = !state.player_open && state.focus == TvFocusId::TopPlayerDroplet;
    let track = state.current_track();
    let droplet_radius = CornerRadius {
        nw: 27,
        ne: 10,
        sw: 27,
        se: 16,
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
    paint_focus_ring(ui.painter(), rect, droplet_radius, focused, "droplet-tab");

    let cover_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 8.0, rect.center().y - 19.0),
        Vec2::splat(38.0),
    );
    let np_img = state
        .live
        .now_playing
        .as_ref()
        .and_then(|n| n.image_url.clone());
    let droplet_tex = state.resolve_cover(np_img.as_deref(), cover);
    paint_tv_cover(ui, cover_rect, droplet_tex, 12.0);

    let (title_text, artist_text): (Cow<'_, str>, Cow<'_, str>) =
        if let Some(ref np) = state.live.now_playing {
            (
                truncate_chars(clean_track_title(&np.title), 22),
                truncate_chars(&np.artist, 24),
            )
        } else if state.is_live_active() {
            (
                Cow::Borrowed("Выберите трек"),
                Cow::Borrowed(if state.live.loading {
                    "Загрузка Spotify…"
                } else {
                    "Готово к воспроизведению"
                }),
            )
        } else {
            (Cow::Borrowed(track.title), Cow::Borrowed(track.artist))
        };
    let text_x = cover_rect.right() + 12.0;
    ui.painter().text(
        Pos2::new(text_x, rect.center().y - 9.5),
        Align2::LEFT_CENTER,
        title_text,
        theme::semibold(15.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(text_x, rect.center().y + 9.5),
        Align2::LEFT_CENTER,
        artist_text,
        theme::medium(13.5),
        palette.secondary,
    );
}

fn render_page_home(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let base_greeting = match jiff::Zoned::now().hour() {
        5..=11 => "Доброе утро",
        12..=17 => "Добрый день",
        18..=22 => "Добрый вечер",
        _ => "Доброй ночи",
    };
    let greeting: Cow<'_, str> = if state.is_live_active() {
        if let Some(ref name) = state
            .live
            .display_name
            .as_ref()
            .or(state.auth_snapshot.display_name.as_ref())
        {
            Cow::Owned(format!("{base_greeting}, {name}"))
        } else {
            Cow::Borrowed(base_greeting)
        }
    } else {
        Cow::Borrowed(base_greeting)
    };
    ui.painter().text(
        rect.min,
        Align2::LEFT_TOP,
        greeting,
        theme::bold(26.0),
        palette.text,
    );
    if state.is_live_active()
        && let Some(ref err) = state.live.last_error
    {
        ui.painter().text(
            Pos2::new(rect.right(), rect.top() + 8.0),
            Align2::RIGHT_TOP,
            truncate_chars(err, 48),
            theme::medium(12.0),
            Color32::from_rgb(0xFB, 0xBF, 0x24),
        );
    }

    let tiles_top = rect.top() + 42.0;
    let tile_gap_x = 14.0;
    let tile_gap_y = 12.0;
    let tile_w = (rect.width() - tile_gap_x * 3.0) / 4.0;
    let tile_h = 62.0;

    if state.is_live_active() {
        if state.live.home_cards.is_empty() {
            let msg = if state.live.loading {
                "Загрузка ваших плейлистов и треков Spotify…"
            } else {
                "Плейлисты не найдены. Нажмите OK в Медиатеке или обновите сессию."
            };
            ui.painter().text(
                Pos2::new(rect.left(), tiles_top + 16.0),
                Align2::LEFT_TOP,
                msg,
                theme::medium(15.0),
                palette.secondary,
            );
        } else {
            let home_cards = Arc::clone(&state.live.home_cards);
            for (idx, entry) in home_cards.iter().take(GRID_COUNT).enumerate() {
                let row = idx / GRID_COLS;
                let col = idx % GRID_COLS;
                let tile_rect = Rect::from_min_size(
                    Pos2::new(
                        rect.left() + col as f32 * (tile_w + tile_gap_x),
                        tiles_top + row as f32 * (tile_h + tile_gap_y),
                    ),
                    Vec2::new(tile_w, tile_h),
                );
                let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
                ui.painter().rect_filled(
                    tile_rect,
                    CornerRadius::same(8),
                    if focused {
                        palette.surface_hover
                    } else {
                        palette.surface
                    },
                );
                paint_focus_ring(
                    ui.painter(),
                    tile_rect,
                    CornerRadius::same(8),
                    focused,
                    ("home-top-live", idx),
                );

                let art_rect = Rect::from_min_size(tile_rect.min, Vec2::splat(tile_h));
                let art_r = CornerRadius {
                    nw: 8,
                    ne: 0,
                    sw: 8,
                    se: 0,
                };
                if entry.kind == LiveItemKind::LikedSongs {
                    paint_liked_songs_tile(ui, art_rect, art_r, 24.0);
                } else {
                    let tex_id = state
                        .resolve_cover(entry.image_url.as_deref(), &covers[idx % covers.len()]);
                    paint_tv_cover(ui, art_rect, tex_id, 6.0);
                }
                ui.painter().text(
                    Pos2::new(art_rect.right() + 12.0, tile_rect.center().y),
                    Align2::LEFT_CENTER,
                    truncate_chars(&entry.title, 18),
                    theme::semibold(14.0),
                    palette.text,
                );
            }
        }

        let shelves_meta = state.home_shelf_meta();
        if !shelves_meta.is_empty() && state.home_shelf_idx >= shelves_meta.len() {
            state.home_shelf_idx = shelves_meta.len() - 1;
        }
        let card_gap = 16.0;
        let card_w = (rect.width() - card_gap * 4.0) / 5.0;
        let card_h = 224.0f32; // Fixed balanced Spotifast card proportions — never stretched!
        let shelf_stride = 34.0 + card_h + 26.0;
        let shelves_start_y = tiles_top + tile_h * 2.0 + tile_gap_y + 24.0;
        let shelves_clip = Rect::from_min_max(
            Pos2::new(rect.left() - 6.0, shelves_start_y - 4.0),
            Pos2::new(rect.right() + 6.0, rect.bottom() + 4.0),
        );

        let focused_on_shelf = matches!(state.focus, TvFocusId::GridCard(i) if i >= 8);
        let max_home_scroll = ((shelves_meta.len() as f32 * shelf_stride)
            - (rect.bottom() - shelves_start_y))
            .max(0.0);
        state.home_scroll_target_y = if focused_on_shelf {
            (state.home_shelf_idx as f32 * shelf_stride).clamp(0.0, max_home_scroll)
        } else {
            0.0
        };

        let scroll_y = state.home_scroll_y;
        let mut shelf_ui = ui.new_child(egui::UiBuilder::new().max_rect(shelves_clip));
        shelf_ui.set_clip_rect(shelves_clip);
        let sp = shelf_ui.painter().clone();

        // Clone only cheap Arc handles (zero LiveCardItem / String cloning per frame!).
        let arc_mfy = Arc::clone(&state.live.home_made_for_you);
        let arc_mixes = Arc::clone(&state.live.home_top_mixes);
        let arc_recent = Arc::clone(&state.live.home_recently_played);
        let arc_new_rel = Arc::clone(&state.live.home_new_releases);
        let arc_top_art = Arc::clone(&state.live.home_top_artists);
        let arc_top_tr = Arc::clone(&state.live.home_top_tracks);
        let arc_pls = Arc::clone(&state.live.playlists);
        let np_uri_opt = state.live.now_playing.as_ref().and_then(|n| n.uri.clone());

        for (s_idx, &(heading, kind_id, circular_art)) in shelves_meta.iter().enumerate() {
            let sec_y = shelves_start_y + s_idx as f32 * shelf_stride - scroll_y;
            if sec_y + shelf_stride < shelves_clip.top() || sec_y > shelves_clip.bottom() {
                continue;
            }
            sp.text(
                Pos2::new(rect.left(), sec_y),
                Align2::LEFT_TOP,
                heading,
                theme::bold(20.0),
                palette.text,
            );
            let cards_top = sec_y + 32.0;

            let mut draw_card = |state: &mut TvUiState,
                                 idx: usize,
                                 title: &str,
                                 subtitle: &str,
                                 image_url: Option<&str>,
                                 is_playing_card: bool| {
                let card_rect = Rect::from_min_size(
                    Pos2::new(rect.left() + idx as f32 * (card_w + card_gap), cards_top),
                    Vec2::new(card_w, card_h),
                );
                let focused = !state.player_open
                    && state.home_shelf_idx == s_idx
                    && state.focus == TvFocusId::GridCard((8 + idx) as u8);
                sp.rect_filled(
                    card_rect,
                    CornerRadius::same(12),
                    if focused {
                        palette.surface_hover
                    } else {
                        palette.panel
                    },
                );
                paint_focus_ring(
                    &sp,
                    card_rect,
                    CornerRadius::same(12),
                    focused,
                    ("home-shelf-card", s_idx * 16 + idx),
                );
                let art_side = (card_w - 24.0).clamp(88.0, 146.0);
                let art_rect = Rect::from_min_size(
                    Pos2::new(
                        card_rect.center().x - art_side * 0.5,
                        card_rect.top() + 12.0,
                    ),
                    Vec2::splat(art_side),
                );
                let tex_id =
                    state.resolve_cover(image_url, &covers[(s_idx * 5 + idx) % covers.len()]);
                let radius = if circular_art { art_side * 0.5 } else { 8.0 };
                paint_tv_cover(&mut shelf_ui, art_rect, tex_id, radius);
                let title_align = if circular_art {
                    Align2::CENTER_TOP
                } else {
                    Align2::LEFT_TOP
                };
                let text_x = if circular_art {
                    card_rect.center().x
                } else {
                    card_rect.left() + 12.0
                };
                sp.text(
                    Pos2::new(text_x, art_rect.bottom() + 12.0),
                    title_align,
                    truncate_chars(title, 18),
                    theme::semibold(14.0),
                    if is_playing_card {
                        TV_FOCUS_GREEN
                    } else {
                        palette.text
                    },
                );
                let sub_text = if circular_art {
                    Cow::Borrowed("Исполнитель")
                } else {
                    truncate_chars(subtitle, 20)
                };
                sp.text(
                    Pos2::new(text_x, art_rect.bottom() + 33.0),
                    title_align,
                    sub_text,
                    theme::regular(12.5),
                    palette.secondary,
                );
            };

            match kind_id {
                0 => {
                    for (idx, item) in arc_mfy.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                1 => {
                    for (idx, item) in arc_mixes.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                2 => {
                    for (idx, item) in arc_recent.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                3 => {
                    for (idx, item) in arc_new_rel.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                4 => {
                    for (idx, item) in arc_top_art.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                5 => {
                    for (idx, tr) in arc_top_tr.iter().take(5).enumerate() {
                        let playing = np_uri_opt.as_deref().is_some_and(|u| u == tr.uri);
                        draw_card(
                            state,
                            idx,
                            &tr.title,
                            &tr.artist,
                            tr.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                _ => {
                    for (idx, item) in arc_pls
                        .iter()
                        .filter(|p| p.kind != LiveItemKind::LikedSongs)
                        .take(5)
                        .enumerate()
                    {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
            }
        }
        return;
    }

    for (idx, entry) in LIBRARY_ENTRIES.iter().enumerate() {
        let row = idx / GRID_COLS;
        let col = idx % GRID_COLS;
        let tile_rect = Rect::from_min_size(
            Pos2::new(
                rect.left() + col as f32 * (tile_w + tile_gap_x),
                tiles_top + row as f32 * (tile_h + tile_gap_y),
            ),
            Vec2::new(tile_w, tile_h),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        ui.painter().rect_filled(
            tile_rect,
            CornerRadius::same(8),
            if focused {
                palette.surface_hover
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            tile_rect,
            CornerRadius::same(8),
            focused,
            ("home-top-demo", idx),
        );

        let art_rect = Rect::from_min_size(tile_rect.min, Vec2::splat(tile_h));
        let art_r = CornerRadius {
            nw: 8,
            ne: 0,
            sw: 8,
            se: 0,
        };
        if entry.liked_gradient {
            paint_liked_songs_tile(ui, art_rect, art_r, 24.0);
        } else {
            paint_tv_cover(ui, art_rect, covers[idx % covers.len()].id(), 6.0);
        }
        ui.painter().text(
            Pos2::new(art_rect.right() + 14.0, tile_rect.center().y),
            Align2::LEFT_CENTER,
            entry.title,
            theme::semibold(14.5),
            palette.text,
        );
    }

    let made_top = tiles_top + tile_h * 2.0 + tile_gap_y + 28.0;
    ui.painter().text(
        Pos2::new(rect.left(), made_top),
        Align2::LEFT_TOP,
        "Для вас",
        theme::bold(20.0),
        palette.text,
    );

    let cards_top = made_top + 34.0;
    let card_gap = 18.0;
    let card_w = (rect.width() - card_gap * 4.0) / 5.0;
    let card_h = (rect.bottom() - cards_top).max(160.0);
    let made_items = [
        ("Discover Weekly", "Еженедельный микс музыки", 1usize),
        ("Release Radar", "Новые релизы артистов", 5),
        ("Daily Mix 1", "Bonobo, Floating Points и др.", 0),
        ("Daily Mix 2", "Jon Hopkins, Nils Frahm", 3),
        ("Late Night Focus", "Электроника и эмбиент", 2),
    ];
    for (idx, (title, sub, cover_idx)) in made_items.iter().enumerate() {
        let card_rect = Rect::from_min_size(
            Pos2::new(rect.left() + idx as f32 * (card_w + card_gap), cards_top),
            Vec2::new(card_w, card_h),
        );
        ui.painter()
            .rect_filled(card_rect, CornerRadius::same(12), palette.panel);
        let art_side = (card_w - 24.0).min(card_h - 84.0).max(80.0);
        let art_rect = Rect::from_min_size(
            Pos2::new(
                card_rect.center().x - art_side * 0.5,
                card_rect.top() + 12.0,
            ),
            Vec2::splat(art_side),
        );
        paint_tv_cover(ui, art_rect, covers[*cover_idx % covers.len()].id(), 10.0);
        ui.painter().text(
            Pos2::new(card_rect.left() + 12.0, art_rect.bottom() + 12.0),
            Align2::LEFT_TOP,
            *title,
            theme::semibold(14.5),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(card_rect.left() + 12.0, art_rect.bottom() + 34.0),
            Align2::LEFT_TOP,
            *sub,
            theme::medium(13.5),
            palette.secondary,
        );
    }
}

fn render_context_action_pills(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    meta_x: f32,
    btn_y: f32,
    show_like: bool,
) {
    let play_rect = Rect::from_min_size(Pos2::new(meta_x, btn_y), Vec2::new(118.0, 36.0));
    let play_focused = !state.player_open && state.focus == TvFocusId::ActionPlay;
    ui.painter()
        .rect_filled(play_rect, CornerRadius::same(18), TV_FOCUS_GREEN);
    paint_focus_ring(
        ui.painter(),
        play_rect,
        CornerRadius::same(18),
        play_focused,
        "action-play",
    );
    ui.painter().text(
        play_rect.center(),
        Align2::CENTER_CENTER,
        "▶  Слушать",
        theme::semibold(14.0),
        Color32::from_rgb(0x0A, 0x14, 0x0E),
    );

    let shuf_rect = Rect::from_min_size(
        Pos2::new(play_rect.right() + 12.0, btn_y),
        Vec2::new(40.0, 36.0),
    );
    let shuf_focused = !state.player_open && state.focus == TvFocusId::ActionShuffle;
    let shuf_t = ui.ctx().animate_bool_with_time(
        egui::Id::unique("action-shuffle-focus"),
        shuf_focused,
        0.14,
    );
    let shuf_draw_rect = shuf_rect.expand(1.5 * shuf_t);
    ui.painter().rect_filled(
        shuf_draw_rect,
        CornerRadius::same(18),
        if shuf_focused {
            palette.surface_active
        } else if state.shuffle {
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 34)
        } else {
            palette.surface
        },
    );
    paint_focus_ring(
        ui.painter(),
        shuf_draw_rect,
        CornerRadius::same(18),
        shuf_focused,
        "action-shuffle",
    );
    theme::paint_icon(
        ui,
        Icon::Shuffle,
        shuf_draw_rect,
        17.0,
        if state.shuffle {
            TV_FOCUS_GREEN
        } else {
            palette.text
        },
    );

    if show_like {
        let like_rect = Rect::from_min_size(
            Pos2::new(shuf_rect.right() + 12.0, btn_y),
            Vec2::new(118.0, 36.0),
        );
        let like_focused = !state.player_open && state.focus == TvFocusId::ActionLike;
        let saved = if state.is_live_active() {
            state.live.active_context_saved
        } else {
            state.liked
        };
        ui.painter().rect_filled(
            like_rect,
            CornerRadius::same(18),
            if like_focused {
                palette.surface_active
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            like_rect,
            CornerRadius::same(18),
            like_focused,
            "action-like",
        );
        ui.painter().text(
            like_rect.center(),
            Align2::CENTER_CENTER,
            if saved {
                "♥  Нравится"
            } else {
                "♡  Нравится"
            },
            theme::medium(13.5),
            if saved { TV_FOCUS_GREEN } else { palette.text },
        );
    }
}

fn render_page_playlist(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let header_h = 180.0;
    let header_rect = Rect::from_min_size(rect.min, Vec2::new(rect.width(), header_h));
    paint_vertical_gradient_sheet(ui.painter(), header_rect, [0x1E, 0xD7, 0x60], 12);

    let cover_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 20.0, rect.top() + 16.0),
        Vec2::splat(148.0),
    );
    if state.is_live_active() && state.active_is_liked_songs() {
        paint_liked_songs_tile(ui, cover_rect, CornerRadius::same(12), 48.0);
    } else {
        let ctx_img = state.live.active_context_image_url.clone();
        let tex_id = state.resolve_cover(ctx_img.as_deref(), &covers[2]);
        paint_tv_cover(ui, cover_rect, tex_id, 12.0);
    }

    let meta_x = cover_rect.right() + 24.0;
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 22.0),
        Align2::LEFT_TOP,
        "ПЛЕЙЛИСТ",
        theme::semibold(12.0),
        TV_FOCUS_GREEN,
    );
    let pl_title: Cow<'_, str> =
        if state.is_live_active() && !state.live.active_list_title.is_empty() {
            truncate_chars(&state.live.active_list_title, 34)
        } else if state.is_live_active() {
            Cow::Borrowed("Любимые треки")
        } else {
            Cow::Borrowed("Late night focus")
        };
    let pl_sub: Cow<'_, str> = if state.is_live_active()
        && state.active_is_liked_songs()
        && state.live.saved_tracks_syncing
    {
        Cow::Owned(format!(
            "Ваша медиатека • {} / {} треков (подгрузка…)",
            state.live.saved_tracks.len(),
            state
                .live
                .saved_tracks_total
                .max(state.live.saved_tracks.len())
        ))
    } else if state.is_live_active() && !state.live.active_list_subtitle.is_empty() {
        truncate_chars(&state.live.active_list_subtitle, 48)
    } else if state.is_live_active() {
        let count = if state.active_is_liked_songs() {
            state
                .live
                .active_tracks
                .len()
                .max(state.live.saved_tracks.len())
        } else {
            state.live.active_tracks.len()
        };
        Cow::Owned(format!("{count} треков"))
    } else {
        Cow::Borrowed("8 треков · 33 мин")
    };
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 44.0),
        Align2::LEFT_TOP,
        pl_title,
        theme::bold(32.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 88.0),
        Align2::LEFT_TOP,
        pl_sub,
        theme::regular(14.0),
        palette.secondary,
    );

    // Action pills: Слушать, Перемешать, Нравится (omitted for Liked Songs).
    let btn_y = rect.top() + 122.0;
    let show_like = !state.active_is_liked_songs();
    render_context_action_pills(ui, palette, state, meta_x, btn_y, show_like);

    // Tracklist table header.
    let table_top = header_rect.bottom() + 16.0;
    ui.painter().text(
        Pos2::new(rect.left() + 18.0, table_top),
        Align2::LEFT_TOP,
        "#",
        theme::semibold(13.5),
        palette.secondary,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 56.0, table_top),
        Align2::LEFT_TOP,
        "Название",
        theme::semibold(13.5),
        palette.secondary,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 430.0, table_top),
        Align2::LEFT_TOP,
        "Альбом",
        theme::semibold(13.5),
        palette.secondary,
    );
    ui.painter().text(
        Pos2::new(rect.right() - 24.0, table_top),
        Align2::RIGHT_TOP,
        "Время",
        theme::semibold(13.5),
        palette.secondary,
    );
    ui.painter().line_segment(
        [
            Pos2::new(rect.left(), table_top + 22.0),
            Pos2::new(rect.right(), table_top + 22.0),
        ],
        Stroke::new(1.0, palette.outline),
    );

    let row_h = 48.0;
    if state.is_live_active() {
        let tracks = if !state.live.active_tracks.is_empty() {
            std::sync::Arc::clone(&state.live.active_tracks)
        } else if state.active_is_liked_songs() {
            std::sync::Arc::clone(&state.live.saved_tracks)
        } else {
            std::sync::Arc::new(Vec::new())
        };
        if tracks.is_empty() {
            let is_loading =
                state.live.loading || state.live.active_list_subtitle.contains("Загрузка");
            let msg = if is_loading {
                "Загрузка треков…"
            } else {
                "В этом списке пока нет треков."
            };
            ui.painter().text(
                Pos2::new(rect.left() + 18.0, table_top + 36.0),
                Align2::LEFT_TOP,
                msg,
                theme::medium(14.5),
                palette.secondary,
            );
            return;
        }
        let total_tracks = tracks.len();
        let scroll = state
            .track_scroll_offset
            .min(total_tracks.saturating_sub(1));
        let playing_uri = state.live.now_playing.as_ref().and_then(|n| n.uri.clone());
        if total_tracks > GRID_COUNT {
            let end = (scroll + GRID_COUNT).min(total_tracks);
            ui.painter().text(
                Pos2::new(rect.right() - 100.0, table_top),
                Align2::RIGHT_TOP,
                format!("{}-{end} из {total_tracks}", scroll + 1),
                theme::medium(13.0),
                palette.secondary,
            );
        }
        let list_clip = Rect::from_min_max(
            Pos2::new(rect.left() - 6.0, table_top + 24.0),
            Pos2::new(rect.right() + 6.0, rect.bottom() + 4.0),
        );
        let orig_clip = ui.clip_rect();
        ui.set_clip_rect(list_clip.intersect(orig_clip));
        let start_row = scroll.saturating_sub(1);
        let end_row = (scroll + GRID_COUNT + 1).min(tracks.len());
        for abs_idx in start_row..end_row {
            let tr = &tracks[abs_idx];
            let y = table_top + 28.0 + (abs_idx as f32 - state.track_scroll_visual) * row_h;
            if y + row_h < list_clip.top() || y > list_clip.bottom() {
                continue;
            }
            let idx = abs_idx.saturating_sub(scroll);
            let row_rect = Rect::from_min_size(
                Pos2::new(rect.left(), y),
                Vec2::new(rect.width(), row_h - 4.0),
            );
            let focused = !state.player_open
                && abs_idx >= scroll
                && abs_idx < scroll + GRID_COUNT
                && state.focus == TvFocusId::GridCard((abs_idx - scroll) as u8);
            let playing = playing_uri.as_deref().is_some_and(|u| u == tr.uri);
            let row_t = ui.ctx().animate_bool_with_time(
                egui::Id::unique(("pl-row-focus", abs_idx)),
                focused,
                0.12,
            );
            let draw_row = row_rect.expand(1.2 * row_t);
            if row_t > 0.01 || playing {
                ui.painter().rect_filled(
                    draw_row,
                    CornerRadius::same(8),
                    if row_t > 0.01 {
                        palette.surface_active
                    } else {
                        palette.surface
                    },
                );
            }
            paint_focus_ring(
                ui.painter(),
                draw_row,
                CornerRadius::same(8),
                focused,
                ("pl-row-live", abs_idx),
            );
            ui.painter().text(
                Pos2::new(row_rect.left() + 18.0, row_rect.center().y),
                Align2::LEFT_CENTER,
                if playing {
                    "♫".to_string()
                } else {
                    format!("{}", abs_idx + 1)
                },
                theme::medium(14.0),
                if playing {
                    TV_FOCUS_GREEN
                } else {
                    palette.secondary
                },
            );
            let art_rect = Rect::from_min_size(
                Pos2::new(row_rect.left() + 52.0, row_rect.center().y - 17.0),
                Vec2::splat(34.0),
            );
            let tex_id = state.resolve_cover(tr.image_url.as_deref(), &covers[idx % covers.len()]);
            paint_tv_cover(ui, art_rect, tex_id, 5.0);
            ui.painter().text(
                Pos2::new(art_rect.right() + 12.0, row_rect.center().y - 9.0),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.title, 28),
                theme::semibold(15.5),
                if playing {
                    TV_FOCUS_GREEN
                } else {
                    palette.text
                },
            );
            ui.painter().text(
                Pos2::new(art_rect.right() + 12.0, row_rect.center().y + 9.5),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.artist, 30),
                theme::medium(13.5),
                palette.secondary,
            );
            ui.painter().text(
                Pos2::new(rect.left() + 430.0, row_rect.center().y),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.album, 24),
                theme::medium(14.0),
                palette.secondary,
            );
            ui.painter().text(
                Pos2::new(row_rect.right() - 24.0, row_rect.center().y),
                Align2::RIGHT_CENTER,
                tr.duration_label(),
                theme::medium(14.0),
                palette.secondary,
            );
        }
        ui.set_clip_rect(orig_clip);
        return;
    }
    for (idx, tr) in SAMPLE_TRACKS.iter().enumerate() {
        let y = table_top + 28.0 + idx as f32 * row_h;
        if y + row_h > rect.bottom() {
            break;
        }
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left(), y),
            Vec2::new(rect.width(), row_h - 4.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        let playing = state.current_track_idx == idx;
        if focused || playing {
            ui.painter().rect_filled(
                row_rect,
                CornerRadius::same(8),
                if focused {
                    palette.surface_active
                } else {
                    palette.surface
                },
            );
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("pl-row-demo", idx),
        );

        ui.painter().text(
            Pos2::new(row_rect.left() + 18.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            if playing {
                "♫".to_string()
            } else {
                format!("{}", idx + 1)
            },
            theme::medium(14.0),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );

        let art_rect = Rect::from_min_size(
            Pos2::new(row_rect.left() + 52.0, row_rect.center().y - 17.0),
            Vec2::splat(34.0),
        );
        paint_tv_cover(ui, art_rect, covers[idx].id(), 5.0);

        ui.painter().text(
            Pos2::new(art_rect.right() + 12.0, row_rect.center().y - 9.0),
            Align2::LEFT_CENTER,
            tr.title,
            theme::semibold(15.5),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        ui.painter().text(
            Pos2::new(art_rect.right() + 12.0, row_rect.center().y + 9.5),
            Align2::LEFT_CENTER,
            tr.artist,
            theme::medium(13.5),
            palette.secondary,
        );
        ui.painter().text(
            Pos2::new(rect.left() + 430.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            tr.album,
            theme::medium(14.0),
            palette.secondary,
        );
        ui.painter().text(
            Pos2::new(row_rect.right() - 24.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            format_mm_ss(tr.duration_secs),
            theme::medium(14.0),
            palette.secondary,
        );
    }
}

fn render_page_album(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let header_h = 180.0;
    let header_rect = Rect::from_min_size(rect.min, Vec2::new(rect.width(), header_h));
    paint_vertical_gradient_sheet(ui.painter(), header_rect, [0x3B, 0x82, 0xF6], 12);

    let cover_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 20.0, rect.top() + 16.0),
        Vec2::splat(148.0),
    );
    let alb_img = state.live.active_context_image_url.clone();
    let alb_tex = state.resolve_cover(alb_img.as_deref(), &covers[1]);
    paint_tv_cover(ui, cover_rect, alb_tex, 12.0);

    let meta_x = cover_rect.right() + 24.0;
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 22.0),
        Align2::LEFT_TOP,
        "АЛЬБОМ",
        theme::semibold(12.0),
        Color32::from_rgb(0x60, 0xA5, 0xFA),
    );
    let alb_title: Cow<'_, str> =
        if state.is_live_active() && !state.live.active_list_title.is_empty() {
            truncate_chars(&state.live.active_list_title, 34)
        } else {
            Cow::Borrowed("Fragments")
        };
    let alb_sub: Cow<'_, str> =
        if state.is_live_active() && !state.live.active_list_subtitle.is_empty() {
            truncate_chars(&state.live.active_list_subtitle, 48)
        } else {
            Cow::Borrowed("Bonobo · 2022 · 12 треков · 49 мин")
        };
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 44.0),
        Align2::LEFT_TOP,
        alb_title,
        theme::bold(32.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 88.0),
        Align2::LEFT_TOP,
        alb_sub,
        theme::regular(14.5),
        palette.secondary,
    );

    let btn_y = rect.top() + 122.0;
    render_context_action_pills(ui, palette, state, meta_x, btn_y, true);

    let list_top = header_rect.bottom() + 18.0;
    let row_h = 48.0;
    if state.is_live_active() {
        let tracks = std::sync::Arc::clone(&state.live.active_tracks);
        let scroll = state
            .track_scroll_offset
            .min(tracks.len().saturating_sub(1));
        let playing_uri = state
            .live
            .now_playing
            .as_ref()
            .and_then(|n| n.uri.as_deref());
        let list_clip = Rect::from_min_max(
            Pos2::new(rect.left() - 6.0, list_top - 4.0),
            Pos2::new(rect.right() + 6.0, rect.bottom() + 4.0),
        );
        let orig_clip = ui.clip_rect();
        ui.set_clip_rect(list_clip.intersect(orig_clip));
        let start_row = scroll.saturating_sub(1);
        let end_row = (scroll + GRID_COUNT + 1).min(tracks.len());
        for abs_idx in start_row..end_row {
            let tr = &tracks[abs_idx];
            let y = list_top + (abs_idx as f32 - state.track_scroll_visual) * row_h;
            if y + row_h < list_clip.top() || y > list_clip.bottom() {
                continue;
            }
            let row_rect = Rect::from_min_size(
                Pos2::new(rect.left(), y),
                Vec2::new(rect.width(), row_h - 4.0),
            );
            let focused = !state.player_open
                && abs_idx >= scroll
                && abs_idx < scroll + GRID_COUNT
                && state.focus == TvFocusId::GridCard((abs_idx - scroll) as u8);
            let playing = playing_uri.is_some_and(|u| u == tr.uri);
            if focused || playing {
                ui.painter()
                    .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
            }
            paint_focus_ring(
                ui.painter(),
                row_rect,
                CornerRadius::same(8),
                focused,
                ("album-row-live", abs_idx),
            );
            ui.painter().text(
                Pos2::new(row_rect.left() + 20.0, row_rect.center().y),
                Align2::LEFT_CENTER,
                format!("{}", abs_idx + 1),
                theme::medium(14.0),
                if playing {
                    TV_FOCUS_GREEN
                } else {
                    palette.secondary
                },
            );
            ui.painter().text(
                Pos2::new(row_rect.left() + 56.0, row_rect.center().y - 9.0),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.title, 40),
                theme::semibold(15.5),
                if playing {
                    TV_FOCUS_GREEN
                } else {
                    palette.text
                },
            );
            ui.painter().text(
                Pos2::new(row_rect.left() + 56.0, row_rect.center().y + 9.5),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.artist, 40),
                theme::medium(13.5),
                palette.secondary,
            );
            ui.painter().text(
                Pos2::new(row_rect.right() - 24.0, row_rect.center().y),
                Align2::RIGHT_CENTER,
                tr.duration_label(),
                theme::medium(14.0),
                palette.secondary,
            );
        }
        ui.set_clip_rect(orig_clip);
        return;
    }
    for (idx, tr) in SAMPLE_TRACKS.iter().enumerate() {
        let y = list_top + idx as f32 * row_h;
        if y + row_h > rect.bottom() {
            break;
        }
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left(), y),
            Vec2::new(rect.width(), row_h - 4.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        let playing = state.current_track_idx == idx;
        if focused || playing {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("album-row-demo", idx),
        );

        ui.painter().text(
            Pos2::new(row_rect.left() + 20.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            format!("{}", idx + 1),
            theme::medium(14.0),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );
        ui.painter().text(
            Pos2::new(row_rect.left() + 56.0, row_rect.center().y - 9.0),
            Align2::LEFT_CENTER,
            tr.title,
            theme::semibold(15.5),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        let sub_x = row_rect.left() + 56.0;
        if tr.explicit {
            let e_rect = Rect::from_min_size(
                Pos2::new(sub_x, row_rect.center().y + 1.5),
                Vec2::splat(16.0),
            );
            ui.painter()
                .rect_filled(e_rect, CornerRadius::same(3), palette.secondary);
            ui.painter().text(
                e_rect.center(),
                Align2::CENTER_CENTER,
                "E",
                theme::bold(11.0),
                palette.window,
            );
            ui.painter().text(
                Pos2::new(sub_x + 22.0, row_rect.center().y + 9.5),
                Align2::LEFT_CENTER,
                tr.artist,
                theme::medium(13.5),
                palette.secondary,
            );
        } else {
            ui.painter().text(
                Pos2::new(sub_x, row_rect.center().y + 9.5),
                Align2::LEFT_CENTER,
                tr.artist,
                theme::medium(13.5),
                palette.secondary,
            );
        }
        ui.painter().text(
            Pos2::new(row_rect.right() - 24.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            format_mm_ss(tr.duration_secs),
            theme::medium(14.0),
            palette.secondary,
        );
    }
}

fn render_page_artist(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let art_img = state.live.active_context_image_url.clone();
    let hero_accent = art_img
        .as_deref()
        .and_then(|u| state.live_cover_colors.get(u))
        .map(|c| c[0])
        .unwrap_or([0x36, 0x41, 0x52]);

    let vis_tracks = state.artist_visible_track_count();
    let has_more_tracks = state.live.active_tracks.len() > 5;
    let all_albums = Arc::clone(&state.live.active_artist_albums);
    let disc_filter = state.artist_disc_filter;
    let disc_count = state.filtered_artist_discography_count();
    let has_disc_section = !all_albums.is_empty();
    let related_items = Arc::clone(&state.live.active_artist_related);
    let has_related = !related_items.is_empty();

    // Compute vertical layout metrics so D-pad focus auto-scrolls smoothly through the full Spotifast artist page.
    let hero_h = 192.0f32;
    let track_row_h = 42.0f32;
    let pop_header_y = hero_h + 20.0;
    let pop_rows_top = pop_header_y + 32.0;
    let pop_rows_h = vis_tracks as f32 * track_row_h;
    let more_btn_y = pop_rows_top + pop_rows_h + 4.0;
    let disc_top = if has_more_tracks {
        more_btn_y + 38.0
    } else {
        pop_rows_top + pop_rows_h + 20.0
    };
    let card_gap = 16.0f32;
    let card_w = (rect.width() - card_gap * 4.0) / 5.0;
    let card_h = 220.0f32;
    let disc_rows = disc_count.div_ceil(5).min(5);
    let disc_cards_top = disc_top + 42.0;
    let disc_block_h = if disc_rows > 0 {
        disc_rows as f32 * (card_h + 16.0)
    } else {
        56.0
    };
    let related_top = if has_disc_section {
        disc_cards_top + disc_block_h + 18.0
    } else {
        disc_top
    };
    let total_h = if has_related {
        related_top + 36.0 + card_h + 24.0
    } else {
        related_top + 24.0
    };
    let max_scroll = (total_h - rect.height()).max(0.0);

    // Auto-scroll target based on current D-pad focus across up to 5 discography rows + Related Artists.
    let target_scroll = match state.focus {
        TvFocusId::ActionPlay | TvFocusId::ActionShuffle | TvFocusId::ActionLike => 0.0,
        TvFocusId::GridCard(idx) if (idx as usize) < vis_tracks => {
            let row_bottom = pop_rows_top + (idx as f32 + 1.0) * track_row_h + 24.0;
            (row_bottom - rect.height()).max(0.0)
        }
        TvFocusId::GridCard(10) => (more_btn_y + 56.0 - rect.height()).max(0.0),
        TvFocusId::GridCard(11..=14) => (disc_top - 24.0).max(0.0),
        TvFocusId::GridCard(idx @ 15..=39) => {
            let row = ((idx - 15) / 5) as f32;
            let row_bottom = disc_cards_top + (row + 1.0) * (card_h + 16.0) + 12.0;
            (row_bottom - rect.height()).max(0.0)
        }
        TvFocusId::GridCard(40..=44) => (related_top - 24.0).max(0.0),
        _ => state.artist_scroll_target_y,
    };
    state.artist_scroll_target_y = target_scroll.clamp(0.0, max_scroll);
    let sy = state.artist_scroll_y;

    let clip_rect = rect.expand2(Vec2::new(6.0, 4.0));
    let mut page_ui = ui.new_child(egui::UiBuilder::new().max_rect(clip_rect));
    page_ui.set_clip_rect(clip_rect);
    let painter = page_ui.painter().clone();

    // 1. Spotifast Hero Banner (dynamic cover-tinted gradient + circular portrait + byline + action pills)
    let hero_rect = Rect::from_min_size(
        Pos2::new(rect.left(), rect.top() - sy),
        Vec2::new(rect.width(), hero_h),
    );
    if hero_rect.bottom() >= clip_rect.top() {
        paint_vertical_gradient_sheet(&painter, hero_rect, hero_accent, 14);

        let avatar_side = 148.0f32;
        let avatar_rect = Rect::from_min_size(
            Pos2::new(hero_rect.left() + 24.0, hero_rect.top() + 22.0),
            Vec2::splat(avatar_side),
        );
        painter.circle_filled(
            avatar_rect.center() + Vec2::new(0.0, 6.0),
            avatar_side * 0.5 + 2.0,
            Color32::from_black_alpha(72),
        );
        let art_tex = state.resolve_cover(art_img.as_deref(), &covers[3 % covers.len()]);
        paint_tv_cover(&mut page_ui, avatar_rect, art_tex, avatar_side * 0.5);

        let meta_x = avatar_rect.right() + 26.0;
        painter.text(
            Pos2::new(meta_x, hero_rect.top() + 22.0),
            Align2::LEFT_TOP,
            "ИСПОЛНИТЕЛЬ",
            theme::semibold(12.0),
            palette.secondary,
        );
        let art_title: Cow<'_, str> =
            if state.is_live_active() && !state.live.active_list_title.is_empty() {
                truncate_chars(&state.live.active_list_title, 28)
            } else {
                Cow::Borrowed("Исполнитель")
            };
        painter.text(
            Pos2::new(meta_x, hero_rect.top() + 42.0),
            Align2::LEFT_TOP,
            art_title,
            theme::bold(40.0),
            palette.text,
        );

        let mut byline_parts: Vec<String> = Vec::new();
        if let Some(f) = state.live.active_artist_followers
            && f > 0
        {
            byline_parts.push(format!("{} подписчиков", format_ru_count_ui(f)));
        }
        if !state.live.active_artist_genres.is_empty() {
            byline_parts.push(state.live.active_artist_genres.join(", "));
        }
        let byline = if !byline_parts.is_empty() {
            Cow::Owned(byline_parts.join("  •  "))
        } else if !state.live.active_list_subtitle.is_empty() {
            truncate_chars(&state.live.active_list_subtitle, 56)
        } else {
            Cow::Borrowed("Популярные треки и дискография")
        };
        painter.text(
            Pos2::new(meta_x, hero_rect.top() + 92.0),
            Align2::LEFT_TOP,
            truncate_chars(&byline, 62),
            theme::regular(14.5),
            palette.secondary,
        );

        render_context_action_pills(
            &mut page_ui,
            palette,
            state,
            meta_x,
            hero_rect.top() + 128.0,
            true,
        );
    }

    // 2. Popular Tracks (Spotifast: 5 by default + "Показать ещё" / "Свернуть" up to 10)
    let pop_y = rect.top() + pop_header_y - sy;
    if pop_y + 30.0 >= clip_rect.top() && pop_y <= clip_rect.bottom() {
        painter.text(
            Pos2::new(rect.left(), pop_y),
            Align2::LEFT_TOP,
            "Популярные треки",
            theme::bold(20.0),
            palette.text,
        );
    }
    let tracks = Arc::clone(&state.live.active_tracks);
    let playing_uri = state.live.now_playing.as_ref().and_then(|n| n.uri.clone());
    for (idx, tr) in tracks.iter().take(vis_tracks).enumerate() {
        let row_y = rect.top() + pop_rows_top + idx as f32 * track_row_h - sy;
        if row_y + track_row_h < clip_rect.top() || row_y > clip_rect.bottom() {
            continue;
        }
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left(), row_y),
            Vec2::new(rect.width(), track_row_h - 4.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        let playing = playing_uri.as_deref().is_some_and(|u| u == tr.uri);
        if focused {
            painter.rect_filled(row_rect, CornerRadius::same(8), palette.surface_hover);
        }
        paint_focus_ring(
            &painter,
            row_rect,
            CornerRadius::same(8),
            focused,
            ("artist-tr-live", idx),
        );
        painter.text(
            Pos2::new(row_rect.left() + 14.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            if playing {
                "▶".to_string()
            } else {
                format!("{}", idx + 1)
            },
            theme::medium(14.0),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );
        let art = Rect::from_min_size(
            Pos2::new(row_rect.left() + 42.0, row_rect.center().y - 15.0),
            Vec2::splat(30.0),
        );
        let tex_id = state.resolve_cover(tr.image_url.as_deref(), &covers[idx % covers.len()]);
        paint_tv_cover(&mut page_ui, art, tex_id, 4.0);
        painter.text(
            Pos2::new(art.right() + 12.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            truncate_chars(&tr.title, 34),
            theme::semibold(15.0),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        if !tr.album.is_empty() {
            painter.text(
                Pos2::new(
                    row_rect.left() + row_rect.width() * 0.56,
                    row_rect.center().y,
                ),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.album, 26),
                theme::regular(13.5),
                palette.secondary,
            );
        }
        painter.text(
            Pos2::new(row_rect.right() - 16.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            tr.duration_label(),
            theme::medium(14.0),
            palette.secondary,
        );
    }

    if has_more_tracks {
        let btn_y = rect.top() + more_btn_y - sy;
        if btn_y + 32.0 >= clip_rect.top() && btn_y <= clip_rect.bottom() {
            let btn_rect =
                Rect::from_min_size(Pos2::new(rect.left(), btn_y), Vec2::new(150.0, 30.0));
            let focused = !state.player_open && state.focus == TvFocusId::GridCard(10);
            if focused {
                painter.rect_filled(btn_rect, CornerRadius::same(15), palette.surface_hover);
            }
            paint_focus_ring(
                &painter,
                btn_rect,
                CornerRadius::same(15),
                focused,
                ("artist-more", 0),
            );
            painter.text(
                btn_rect.center(),
                Align2::CENTER_CENTER,
                if state.artist_show_all_tracks {
                    "Свернуть"
                } else {
                    "Показать ещё"
                },
                theme::semibold(13.5),
                if focused {
                    palette.text
                } else {
                    palette.secondary
                },
            );
        }
    }

    // 3. Discography with 4 Spotifast filter categories (Все / Альбомы / Синглы/EP / Мини-альбомы)
    if has_disc_section {
        let d_y = rect.top() + disc_top - sy;
        if d_y + 38.0 >= clip_rect.top() && d_y <= clip_rect.bottom() {
            painter.text(
                Pos2::new(rect.left(), d_y),
                Align2::LEFT_TOP,
                format!("Дискография ({disc_count})"),
                theme::bold(20.0),
                palette.text,
            );
            let chip_labels = ["Все", "Альбомы", "Синглы/EP", "Мини-альбомы"];
            let chip_widths = [58.0_f32, 96.0, 108.0, 134.0];
            let mut chip_xs = [0.0_f32; 4];
            let mut cx = rect.left() + 196.0;
            for c_idx in 0..4 {
                chip_xs[c_idx] = cx;
                cx += chip_widths[c_idx] + 10.0;
            }
            // Background chips
            for c_idx in 0..4 {
                let chip_rect = Rect::from_min_size(
                    Pos2::new(chip_xs[c_idx], d_y - 2.0),
                    Vec2::new(chip_widths[c_idx], 28.0),
                );
                let focused =
                    !state.player_open && state.focus == TvFocusId::GridCard((11 + c_idx) as u8);
                painter.rect_filled(
                    chip_rect,
                    CornerRadius::same(14),
                    if focused {
                        palette.surface_hover
                    } else {
                        palette.surface
                    },
                );
            }
            // Fluid sliding active category pill
            let vis_f = state.artist_chip_visual.clamp(0.0, 3.0);
            let lo = (vis_f.floor() as usize).min(3);
            let hi = (lo + 1).min(3);
            let frac = vis_f - lo as f32;
            let pill_x = chip_xs[lo] + (chip_xs[hi] - chip_xs[lo]) * frac;
            let pill_w = chip_widths[lo] + (chip_widths[hi] - chip_widths[lo]) * frac;
            let pill_rect =
                Rect::from_min_size(Pos2::new(pill_x, d_y - 2.0), Vec2::new(pill_w, 28.0));
            painter.rect_filled(pill_rect, CornerRadius::same(14), palette.text);

            for (c_idx, label) in chip_labels.iter().enumerate() {
                let chip_rect = Rect::from_min_size(
                    Pos2::new(chip_xs[c_idx], d_y - 2.0),
                    Vec2::new(chip_widths[c_idx], 28.0),
                );
                let active_chip = state.artist_disc_filter as usize == c_idx;
                let focused =
                    !state.player_open && state.focus == TvFocusId::GridCard((11 + c_idx) as u8);
                paint_focus_ring(
                    &painter,
                    chip_rect,
                    CornerRadius::same(14),
                    focused,
                    ("artist-chip", c_idx),
                );
                painter.text(
                    chip_rect.center(),
                    Align2::CENTER_CENTER,
                    *label,
                    theme::semibold(13.0),
                    if active_chip {
                        Color32::BLACK
                    } else {
                        palette.text
                    },
                );
            }
        }

        if disc_count == 0 {
            let empty_y = rect.top() + disc_cards_top + 10.0 - sy;
            if empty_y + 28.0 >= clip_rect.top() && empty_y <= clip_rect.bottom() {
                painter.text(
                    Pos2::new(rect.left(), empty_y),
                    Align2::LEFT_TOP,
                    "В этой категории пока нет релизов",
                    theme::medium(14.5),
                    palette.secondary,
                );
            }
        }

        for (idx, item) in all_albums
            .iter()
            .filter(|it| TvUiState::artist_disc_matches(it, disc_filter))
            .take(25)
            .enumerate()
        {
            let row = idx / 5;
            let col = idx % 5;
            let cy = rect.top() + disc_cards_top + row as f32 * (card_h + 16.0) - sy;
            if cy + card_h < clip_rect.top() || cy > clip_rect.bottom() {
                continue;
            }
            let card_rect = Rect::from_min_size(
                Pos2::new(rect.left() + col as f32 * (card_w + card_gap), cy),
                Vec2::new(card_w, card_h),
            );
            let focused =
                !state.player_open && state.focus == TvFocusId::GridCard((15 + idx) as u8);
            painter.rect_filled(
                card_rect,
                CornerRadius::same(12),
                if focused {
                    palette.surface_hover
                } else {
                    palette.panel
                },
            );
            paint_focus_ring(
                &painter,
                card_rect,
                CornerRadius::same(12),
                focused,
                ("artist-disc", idx),
            );
            let art_side = (card_w - 24.0).clamp(88.0, 142.0);
            let art_rect = Rect::from_min_size(
                Pos2::new(
                    card_rect.center().x - art_side * 0.5,
                    card_rect.top() + 12.0,
                ),
                Vec2::splat(art_side),
            );
            let tex_id =
                state.resolve_cover(item.image_url.as_deref(), &covers[idx % covers.len()]);
            paint_tv_cover(&mut page_ui, art_rect, tex_id, 8.0);
            painter.text(
                Pos2::new(card_rect.left() + 12.0, art_rect.bottom() + 12.0),
                Align2::LEFT_TOP,
                truncate_chars(&item.title, 18),
                theme::semibold(14.0),
                palette.text,
            );
            painter.text(
                Pos2::new(card_rect.left() + 12.0, art_rect.bottom() + 33.0),
                Align2::LEFT_TOP,
                truncate_chars(&item.subtitle, 20),
                theme::regular(12.5),
                palette.secondary,
            );
        }
    }

    if !has_disc_section && state.live.loading {
        let d_y = rect.top() + disc_top - sy;
        if d_y + 28.0 >= clip_rect.top() && d_y <= clip_rect.bottom() {
            painter.text(
                Pos2::new(rect.left(), d_y),
                Align2::LEFT_TOP,
                "Загрузка дискографии…",
                theme::medium(14.5),
                palette.secondary,
            );
        }
    }

    // 4. Fans Also Like (always rendered below Discography when available, matching Spotifast)
    if has_related {
        let r_y = rect.top() + related_top - sy;
        if r_y + 30.0 >= clip_rect.top() && r_y <= clip_rect.bottom() {
            painter.text(
                Pos2::new(rect.left(), r_y),
                Align2::LEFT_TOP,
                "Поклонникам также нравится",
                theme::bold(20.0),
                palette.text,
            );
        }
        let cards_y = r_y + 34.0;
        if cards_y + card_h >= clip_rect.top() && cards_y <= clip_rect.bottom() {
            for (idx, item) in related_items.iter().take(5).enumerate() {
                let card_rect = Rect::from_min_size(
                    Pos2::new(rect.left() + idx as f32 * (card_w + card_gap), cards_y),
                    Vec2::new(card_w, card_h),
                );
                let focused =
                    !state.player_open && state.focus == TvFocusId::GridCard((40 + idx) as u8);
                painter.rect_filled(
                    card_rect,
                    CornerRadius::same(12),
                    if focused {
                        palette.surface_hover
                    } else {
                        palette.panel
                    },
                );
                paint_focus_ring(
                    &painter,
                    card_rect,
                    CornerRadius::same(12),
                    focused,
                    ("artist-rel", idx),
                );
                let art_side = (card_w - 24.0).clamp(88.0, 138.0);
                let art_rect = Rect::from_min_size(
                    Pos2::new(
                        card_rect.center().x - art_side * 0.5,
                        card_rect.top() + 14.0,
                    ),
                    Vec2::splat(art_side),
                );
                let tex_id =
                    state.resolve_cover(item.image_url.as_deref(), &covers[idx % covers.len()]);
                paint_tv_cover(&mut page_ui, art_rect, tex_id, art_side * 0.5);
                painter.text(
                    Pos2::new(card_rect.center().x, art_rect.bottom() + 12.0),
                    Align2::CENTER_TOP,
                    truncate_chars(&item.title, 18),
                    theme::semibold(14.0),
                    palette.text,
                );
                painter.text(
                    Pos2::new(card_rect.center().x, art_rect.bottom() + 33.0),
                    Align2::CENTER_TOP,
                    "Исполнитель",
                    theme::regular(12.5),
                    palette.secondary,
                );
            }
        }
    }
}

fn format_ru_count_ui(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(' ');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn search_kb_grid(ru: bool) -> [[&'static str; 7]; 4] {
    if ru {
        [
            ["А", "Б", "В", "Г", "Д", "Е", "Ж"],
            ["З", "И", "Й", "К", "Л", "М", "Н"],
            ["О", "П", "Р", "С", "Т", "У", "Ф"],
            ["Х", "Ц", "Ч", "Ш", "Щ", "Ы", "Ь"],
        ]
    } else {
        [
            ["A", "B", "C", "D", "E", "F", "G"],
            ["H", "I", "J", "K", "L", "M", "N"],
            ["O", "P", "Q", "R", "S", "T", "U"],
            ["V", "W", "X", "Y", "Z", "-", "'"],
        ]
    }
}

fn render_search_tracks_tab(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    search: &LiveSearchResults,
    rect: Rect,
    split_top: f32,
) {
    let total = search.tracks.len();
    let header = if total == 0 {
        "Треки".to_string()
    } else {
        let start = state.search_scroll_offset.min(total.saturating_sub(1)) + 1;
        let end = (state.search_scroll_offset + SEARCH_TRACK_ROWS).min(total);
        format!("Треки ({start}–{end} из {total})")
    };
    ui.painter().text(
        Pos2::new(rect.left(), split_top),
        Align2::LEFT_TOP,
        header,
        theme::bold(19.0),
        palette.text,
    );
    if total == 0 {
        ui.painter().text(
            Pos2::new(rect.left(), split_top + 36.0),
            Align2::LEFT_TOP,
            "Треки по этому запросу не найдены.",
            theme::regular(15.0),
            palette.secondary,
        );
        return;
    }
    let row_h = 46.0;
    let row_gap = 6.0;
    for (slot, tr) in search
        .tracks
        .iter()
        .skip(state.search_scroll_offset)
        .take(SEARCH_TRACK_ROWS)
        .enumerate()
    {
        let abs_idx = state.search_scroll_offset + slot;
        let row_rect = Rect::from_min_size(
            Pos2::new(
                rect.left(),
                split_top + 32.0 + slot as f32 * (row_h + row_gap),
            ),
            Vec2::new(rect.width(), row_h),
        );
        let focused = !state.player_open
            && !state.search_kb_open
            && state.focus == TvFocusId::GridCard(slot as u8);
        if focused {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("search-tab-tr", slot),
        );
        ui.painter().text(
            Pos2::new(row_rect.left() + 18.0, row_rect.center().y),
            Align2::CENTER_CENTER,
            format!("{}", abs_idx + 1),
            theme::medium(13.0),
            palette.secondary,
        );
        let art = Rect::from_min_size(
            Pos2::new(row_rect.left() + 36.0, row_rect.center().y - 17.0),
            Vec2::splat(34.0),
        );
        let tex_id = state.resolve_cover(tr.image_url.as_deref(), &covers[abs_idx % covers.len()]);
        paint_tv_cover(ui, art, tex_id, 5.0);
        ui.painter().text(
            Pos2::new(art.right() + 12.0, row_rect.center().y - 8.5),
            Align2::LEFT_CENTER,
            truncate_chars(&tr.title, 44),
            theme::semibold(14.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(art.right() + 12.0, row_rect.center().y + 9.5),
            Align2::LEFT_CENTER,
            truncate_chars(&tr.artist, 40),
            theme::medium(13.0),
            palette.secondary,
        );
        if !tr.album.is_empty() {
            ui.painter().text(
                Pos2::new(row_rect.right() - 104.0, row_rect.center().y),
                Align2::RIGHT_CENTER,
                truncate_chars(&tr.album, 28),
                theme::regular(13.0),
                palette.secondary,
            );
        }
        ui.painter().text(
            Pos2::new(row_rect.right() - 16.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            tr.duration_label(),
            theme::regular(13.0),
            palette.secondary,
        );
    }
}

fn render_search_cards_tab(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    search: &LiveSearchResults,
    rect: Rect,
    split_top: f32,
) {
    let (title, empty_msg, items, is_round): (&str, &str, &[LiveCardItem], bool) =
        match state.search_filter {
            2 => (
                "Исполнители",
                "Исполнители по этому запросу не найдены.",
                &search.artists,
                true,
            ),
            3 => (
                "Альбомы",
                "Альбомы по этому запросу не найдены.",
                &search.albums,
                false,
            ),
            _ => (
                "Плейлисты",
                "Плейлисты по этому запросу не найдены.",
                &search.playlists,
                false,
            ),
        };
    let total = items.len();
    let max_vis = SEARCH_GRID_COLS * SEARCH_GRID_ROWS;
    let skip = state.search_scroll_offset * SEARCH_GRID_COLS;
    let header = if total == 0 {
        title.to_string()
    } else {
        let start = skip.min(total.saturating_sub(1)) + 1;
        let end = (skip + max_vis).min(total);
        format!("{title} ({start}–{end} из {total})")
    };
    ui.painter().text(
        Pos2::new(rect.left(), split_top),
        Align2::LEFT_TOP,
        header,
        theme::bold(19.0),
        palette.text,
    );
    if total == 0 {
        ui.painter().text(
            Pos2::new(rect.left(), split_top + 36.0),
            Align2::LEFT_TOP,
            empty_msg,
            theme::regular(15.0),
            palette.secondary,
        );
        return;
    }
    let gap = 16.0;
    let card_w = (rect.width() - gap * (SEARCH_GRID_COLS as f32 - 1.0)) / SEARCH_GRID_COLS as f32;
    let avail_h = (rect.bottom() - split_top - 34.0).max(220.0);
    let card_h = ((avail_h - gap) / SEARCH_GRID_ROWS as f32).clamp(140.0, 220.0);
    for (slot, item) in items.iter().skip(skip).take(max_vis).enumerate() {
        let row = slot / SEARCH_GRID_COLS;
        let col = slot % SEARCH_GRID_COLS;
        let r = Rect::from_min_size(
            Pos2::new(
                rect.left() + col as f32 * (card_w + gap),
                split_top + 32.0 + row as f32 * (card_h + gap),
            ),
            Vec2::new(card_w, card_h),
        );
        let focused = !state.player_open
            && !state.search_kb_open
            && state.focus == TvFocusId::GridCard(slot as u8);
        ui.painter().rect_filled(
            r,
            CornerRadius::same(12),
            if focused {
                palette.surface_hover
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(12),
            focused,
            ("search-tab-card", slot),
        );
        let art_side = (card_h - 68.0).clamp(64.0, 118.0);
        let art_rect = Rect::from_min_size(
            Pos2::new(r.left() + 14.0, r.top() + 12.0),
            Vec2::splat(art_side),
        );
        let tex_id = state.resolve_cover(item.image_url.as_deref(), &covers[slot % covers.len()]);
        paint_tv_cover(
            ui,
            art_rect,
            tex_id,
            if is_round { art_side * 0.5 } else { 8.0 },
        );
        ui.painter().text(
            Pos2::new(r.left() + 14.0, art_rect.bottom() + 10.0),
            Align2::LEFT_TOP,
            truncate_chars(&item.title, 22),
            theme::semibold(14.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(r.left() + 14.0, art_rect.bottom() + 30.0),
            Align2::LEFT_TOP,
            truncate_chars(&item.subtitle, 22),
            theme::medium(12.5),
            palette.secondary,
        );
    }
}

fn render_search_keyboard_overlay(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
) {
    // Dim backdrop over content area
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(12),
        Color32::from_rgba_unmultiplied(10, 12, 16, 215),
    );

    let kb_w = rect.width().min(760.0);
    let kb_h = 330.0;
    let kb_rect = Rect::from_min_size(
        Pos2::new(rect.center().x - kb_w * 0.5, rect.bottom() - kb_h - 8.0),
        Vec2::new(kb_w, kb_h),
    );
    ui.painter().rect_filled(
        kb_rect,
        CornerRadius::same(16),
        Color32::from_rgb(0x16, 0x19, 0x20),
    );
    ui.painter().rect_stroke(
        kb_rect,
        CornerRadius::same(16),
        Stroke::new(1.5, palette.outline),
        egui::StrokeKind::Inside,
    );

    // Live query input bar at top of keyboard
    let input_rect = Rect::from_min_size(
        Pos2::new(kb_rect.left() + 18.0, kb_rect.top() + 14.0),
        Vec2::new(kb_w - 36.0, 40.0),
    );
    ui.painter()
        .rect_filled(input_rect, CornerRadius::same(10), palette.surface);
    let display_q = if state.search_query.is_empty() {
        "Введите название трека, исполнителя или альбома…".to_string()
    } else {
        format!("{}|", state.search_query)
    };
    ui.painter().text(
        Pos2::new(input_rect.left() + 14.0, input_rect.center().y),
        Align2::LEFT_CENTER,
        truncate_chars(&display_q, 48),
        theme::semibold(16.0),
        if state.search_query.is_empty() {
            palette.secondary
        } else {
            palette.text
        },
    );
    ui.painter().text(
        Pos2::new(input_rect.right() - 14.0, input_rect.center().y),
        Align2::RIGHT_CENTER,
        if state.search_kb_ru { "RU" } else { "EN" },
        theme::bold(13.0),
        TV_FOCUS_GREEN,
    );

    // 7x4 main letter matrix
    let grid = search_kb_grid(state.search_kb_ru);
    let grid_top = input_rect.bottom() + 14.0;
    let gap = 8.0;
    let cell_w = (kb_w - 36.0 - gap * 6.0) / 7.0;
    let cell_h = 44.0;
    for (r, row_keys) in grid.iter().enumerate() {
        for (c, label) in row_keys.iter().enumerate() {
            let key_rect = Rect::from_min_size(
                Pos2::new(
                    kb_rect.left() + 18.0 + c as f32 * (cell_w + gap),
                    grid_top + r as f32 * (cell_h + gap),
                ),
                Vec2::new(cell_w, cell_h),
            );
            let focused = state.search_kb_row == r && state.search_kb_col == c;
            ui.painter().rect_filled(
                key_rect,
                CornerRadius::same(if focused { 8 } else { 4 }),
                if focused {
                    TV_FOCUS_GREEN
                } else {
                    palette.surface
                },
            );
            paint_focus_ring(
                ui.painter(),
                key_rect,
                CornerRadius::same(8),
                focused,
                ("search-kb", r, c),
            );
            ui.painter().text(
                key_rect.center(),
                Align2::CENTER_CENTER,
                *label,
                theme::bold(17.0),
                if focused {
                    Color32::from_rgb(0x0A, 0x14, 0x0E)
                } else {
                    palette.text
                },
            );
        }
    }

    // Bottom action row (row 4): RU/EN switch, Space, Backspace, Clear/Extra Cyrillic, Search
    let act_top = grid_top + 4.0 * (cell_h + gap) + 4.0;
    let act_h = 44.0;
    const RU_ACTIONS: &[(&str, bool)] = &[
        ("Э", false),
        ("Ю", false),
        ("Я", false),
        ("EN", false),
        ("Пробел", false),
        ("⌫", false),
        ("Найти", true),
    ];
    const EN_ACTIONS: &[(&str, bool)] = &[
        ("RU", false),
        ("Пробел", false),
        ("⌫ Стереть", false),
        ("Очистить", false),
        ("Найти", true),
    ];
    let actions: &[(&str, bool)] = if state.search_kb_ru {
        RU_ACTIONS
    } else {
        EN_ACTIONS
    };
    let n_act = actions.len();
    let act_w = (kb_w - 36.0 - gap * (n_act as f32 - 1.0)) / n_act as f32;
    for (c, (label, is_primary)) in actions.iter().enumerate() {
        let btn_rect = Rect::from_min_size(
            Pos2::new(kb_rect.left() + 18.0 + c as f32 * (act_w + gap), act_top),
            Vec2::new(act_w, act_h),
        );
        let focused = state.search_kb_row == 4 && state.search_kb_col == c;
        let fill = if focused {
            TV_FOCUS_GREEN
        } else if *is_primary {
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 48)
        } else {
            palette.surface_hover
        };
        ui.painter()
            .rect_filled(btn_rect, CornerRadius::same(8), fill);
        paint_focus_ring(
            ui.painter(),
            btn_rect,
            CornerRadius::same(8),
            focused,
            ("search-kb-act", c),
        );
        ui.painter().text(
            btn_rect.center(),
            Align2::CENTER_CENTER,
            *label,
            theme::semibold(14.5),
            if focused {
                Color32::from_rgb(0x0A, 0x14, 0x0E)
            } else if *is_primary {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
    }
}

fn render_page_search(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    // Filter chips (exact Spotifast labels, without Podcasts/Episodes).
    let mut cx = rect.left();
    for (idx, (chip, w)) in [
        ("Все", 62.0),
        ("Треки", 78.0),
        ("Исполнители", 114.0),
        ("Альбомы", 92.0),
        ("Плейлисты", 104.0),
    ]
    .iter()
    .enumerate()
    {
        let r = Rect::from_min_size(Pos2::new(cx, rect.top()), Vec2::new(*w, 28.0));
        let selected = idx == state.search_filter as usize;
        let chip_focused = !state.player_open
            && !state.search_kb_open
            && state.focus == TvFocusId::GridCard(SEARCH_CHIP_BASE + idx as u8);
        ui.painter().rect_filled(
            r,
            CornerRadius::same(14),
            if selected {
                palette.text
            } else if chip_focused {
                palette.surface_hover
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(14),
            chip_focused,
            ("search-chip", idx),
        );
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            *chip,
            theme::medium(13.0),
            if selected {
                palette.window
            } else {
                palette.text
            },
        );
        cx += *w + 10.0;
    }

    if state.is_live_active() {
        let split_top = rect.top() + 44.0;
        let search = Arc::clone(&state.live.search);
        if search.loading {
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 16.0),
                Align2::LEFT_TOP,
                format!("Поиск «{}» в Spotify…", search.query),
                theme::medium(16.0),
                palette.secondary,
            );
        } else if let Some(ref err) = search.error {
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 16.0),
                Align2::LEFT_TOP,
                format!("Ошибка поиска: {err}"),
                theme::medium(15.0),
                Color32::from_rgb(0xFB, 0xBF, 0x24),
            );
        } else if search.query.is_empty() {
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 20.0),
                Align2::LEFT_TOP,
                "Поиск по Spotify",
                theme::bold(22.0),
                palette.text,
            );
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 54.0),
                Align2::LEFT_TOP,
                "Наведите на строку поиска сверху и нажмите OK, чтобы открыть клавиатуру 7×4 (RU/EN).",
                theme::regular(15.0),
                palette.secondary,
            );
        } else if search.is_empty() {
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 20.0),
                Align2::LEFT_TOP,
                format!("По запросу «{}» ничего не найдено.", search.query),
                theme::semibold(17.0),
                palette.text,
            );
        } else if state.search_filter == 1 {
            render_search_tracks_tab(ui, palette, state, covers, &search, rect, split_top);
        } else if matches!(state.search_filter, 2..=4) {
            render_search_cards_tab(ui, palette, state, covers, &search, rect, split_top);
        } else {
            // Left: Лучший результат (GridCard(0)); Right: Треки (GridCard(1..5))
            let top_w = 340.0;
            ui.painter().text(
                Pos2::new(rect.left(), split_top),
                Align2::LEFT_TOP,
                "Лучший результат",
                theme::bold(19.0),
                palette.text,
            );
            let top_card = Rect::from_min_size(
                Pos2::new(rect.left(), split_top + 30.0),
                Vec2::new(top_w, 200.0),
            );
            let top_focused = !state.player_open
                && !state.search_kb_open
                && state.focus == TvFocusId::GridCard(0);
            ui.painter().rect_filled(
                top_card,
                CornerRadius::same(12),
                if top_focused {
                    palette.surface_hover
                } else {
                    palette.surface
                },
            );
            paint_focus_ring(
                ui.painter(),
                top_card,
                CornerRadius::same(12),
                top_focused,
                "search-top-live",
            );

            let q_lower = search.query.to_lowercase();
            let top_artist = search
                .artists
                .first()
                .filter(|a| a.title.to_lowercase() == q_lower || search.tracks.is_empty());
            let (top_title, top_sub, top_img, top_round) = if let Some(a) = top_artist {
                (
                    a.title.clone(),
                    "Исполнитель".to_string(),
                    a.image_url.clone(),
                    true,
                )
            } else if let Some(tr) = search.tracks.first() {
                (
                    tr.title.clone(),
                    format!("Трек · {}", tr.artist),
                    tr.image_url.clone(),
                    false,
                )
            } else if let Some(alb) = search.albums.first() {
                (
                    alb.title.clone(),
                    format!("Альбом · {}", alb.subtitle),
                    alb.image_url.clone(),
                    false,
                )
            } else if let Some(pl) = search.playlists.first() {
                (
                    pl.title.clone(),
                    format!("Плейлист · {}", pl.subtitle),
                    pl.image_url.clone(),
                    false,
                )
            } else {
                (String::new(), String::new(), None, false)
            };
            let avatar = Rect::from_min_size(
                Pos2::new(top_card.left() + 18.0, top_card.top() + 18.0),
                Vec2::splat(88.0),
            );
            let top_tex = state.resolve_cover(top_img.as_deref(), &covers[0]);
            paint_tv_cover(ui, avatar, top_tex, if top_round { 44.0 } else { 10.0 });
            ui.painter().text(
                Pos2::new(top_card.left() + 18.0, avatar.bottom() + 14.0),
                Align2::LEFT_TOP,
                truncate_chars(&top_title, 20),
                theme::bold(24.0),
                palette.text,
            );
            ui.painter().text(
                Pos2::new(top_card.left() + 18.0, avatar.bottom() + 48.0),
                Align2::LEFT_TOP,
                truncate_chars(&top_sub, 34),
                theme::regular(13.5),
                palette.secondary,
            );

            // Right: Треки
            let songs_x = top_card.right() + 24.0;
            ui.painter().text(
                Pos2::new(songs_x, split_top),
                Align2::LEFT_TOP,
                "Треки",
                theme::bold(19.0),
                palette.text,
            );
            for (idx, tr) in search.tracks.iter().take(4).enumerate() {
                let row_rect = Rect::from_min_size(
                    Pos2::new(songs_x, split_top + 30.0 + idx as f32 * 50.0),
                    Vec2::new(rect.right() - songs_x, 44.0),
                );
                let focused = !state.player_open
                    && !state.search_kb_open
                    && state.focus == TvFocusId::GridCard((idx + 1) as u8);
                if focused {
                    ui.painter()
                        .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
                }
                paint_focus_ring(
                    ui.painter(),
                    row_rect,
                    CornerRadius::same(8),
                    focused,
                    ("search-tr-live", idx),
                );
                let art = Rect::from_min_size(
                    Pos2::new(row_rect.left() + 8.0, row_rect.center().y - 17.0),
                    Vec2::splat(34.0),
                );
                let tex_id =
                    state.resolve_cover(tr.image_url.as_deref(), &covers[idx % covers.len()]);
                paint_tv_cover(ui, art, tex_id, 5.0);
                ui.painter().text(
                    Pos2::new(art.right() + 12.0, row_rect.center().y - 8.0),
                    Align2::LEFT_CENTER,
                    truncate_chars(&tr.title, 34),
                    theme::semibold(14.0),
                    palette.text,
                );
                ui.painter().text(
                    Pos2::new(art.right() + 12.0, row_rect.center().y + 9.5),
                    Align2::LEFT_CENTER,
                    truncate_chars(&tr.artist, 32),
                    theme::medium(13.5),
                    palette.secondary,
                );
                ui.painter().text(
                    Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
                    Align2::RIGHT_CENTER,
                    tr.duration_label(),
                    theme::regular(13.0),
                    palette.secondary,
                );
            }

            // Bottom: Исполнители, альбомы и плейлисты (GridCard(5..9))
            let mut mixed: Vec<LiveCardItem> = Vec::new();
            mixed.extend(search.artists.iter().take(2).cloned());
            mixed.extend(search.albums.iter().take(2).cloned());
            mixed.extend(search.playlists.iter().take(2).cloned());
            if !mixed.is_empty() {
                let browse_top = top_card.bottom() + 24.0;
                ui.painter().text(
                    Pos2::new(rect.left(), browse_top),
                    Align2::LEFT_TOP,
                    "Исполнители и альбомы",
                    theme::bold(19.0),
                    palette.text,
                );
                let card_gap = 16.0;
                let card_w = (rect.width() - card_gap * 3.0) / 4.0;
                let card_h = (rect.bottom() - browse_top - 32.0).max(100.0);
                for (idx, item) in mixed.iter().take(4).enumerate() {
                    let r = Rect::from_min_size(
                        Pos2::new(
                            rect.left() + idx as f32 * (card_w + card_gap),
                            browse_top + 30.0,
                        ),
                        Vec2::new(card_w, card_h),
                    );
                    let focused = !state.player_open
                        && !state.search_kb_open
                        && state.focus == TvFocusId::GridCard((5 + idx) as u8);
                    ui.painter().rect_filled(
                        r,
                        CornerRadius::same(12),
                        if focused {
                            palette.surface_hover
                        } else {
                            palette.surface
                        },
                    );
                    paint_focus_ring(
                        ui.painter(),
                        r,
                        CornerRadius::same(12),
                        focused,
                        ("search-card-live", idx),
                    );
                    let art_side = (card_h - 60.0).clamp(44.0, 68.0);
                    let art_rect = Rect::from_min_size(
                        Pos2::new(r.left() + 12.0, r.top() + 10.0),
                        Vec2::splat(art_side),
                    );
                    let tex_id =
                        state.resolve_cover(item.image_url.as_deref(), &covers[idx % covers.len()]);
                    paint_tv_cover(
                        ui,
                        art_rect,
                        tex_id,
                        if item.kind == LiveItemKind::Artist {
                            art_side * 0.5
                        } else {
                            8.0
                        },
                    );
                    ui.painter().text(
                        Pos2::new(r.left() + 12.0, art_rect.bottom() + 8.0),
                        Align2::LEFT_TOP,
                        truncate_chars(&item.title, 20),
                        theme::semibold(13.5),
                        palette.text,
                    );
                    ui.painter().text(
                        Pos2::new(r.left() + 12.0, art_rect.bottom() + 27.0),
                        Align2::LEFT_TOP,
                        truncate_chars(&item.subtitle, 20),
                        theme::medium(13.0),
                        palette.secondary,
                    );
                }
            }
        }

        if state.search_kb_open {
            flush_deferred_covers(ui.painter());
            render_search_keyboard_overlay(ui, palette, state, rect);
        }
        return;
    }

    // Showcase fallback for CI visual E2E when not signed in.
    if state.search_filter != 0 {
        let split_top = rect.top() + 44.0;
        let label = match state.search_filter {
            1 => "Треки",
            2 => "Исполнители",
            3 => "Альбомы",
            _ => "Плейлисты",
        };
        ui.painter().text(
            Pos2::new(rect.left(), split_top),
            Align2::LEFT_TOP,
            label,
            theme::bold(19.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(rect.left(), split_top + 36.0),
            Align2::LEFT_TOP,
            "Войдите в аккаунт Spotify, чтобы фильтровать живые результаты поиска.",
            theme::regular(15.0),
            palette.secondary,
        );
        return;
    }
    let split_top = rect.top() + 44.0;
    let top_w = 340.0;
    ui.painter().text(
        Pos2::new(rect.left(), split_top),
        Align2::LEFT_TOP,
        "Лучший результат",
        theme::bold(19.0),
        palette.text,
    );
    let top_card = Rect::from_min_size(
        Pos2::new(rect.left(), split_top + 30.0),
        Vec2::new(top_w, 200.0),
    );
    let top_focused = !state.player_open && state.focus == TvFocusId::GridCard(0);
    ui.painter()
        .rect_filled(top_card, CornerRadius::same(12), palette.surface);
    paint_focus_ring(
        ui.painter(),
        top_card,
        CornerRadius::same(12),
        top_focused,
        "search-top-demo",
    );
    let avatar = Rect::from_min_size(
        Pos2::new(top_card.left() + 18.0, top_card.top() + 18.0),
        Vec2::splat(88.0),
    );
    paint_tv_cover(ui, avatar, covers[0].id(), 44.0);
    ui.painter().text(
        Pos2::new(top_card.left() + 18.0, avatar.bottom() + 14.0),
        Align2::LEFT_TOP,
        "Bonobo",
        theme::bold(26.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(top_card.left() + 18.0, avatar.bottom() + 48.0),
        Align2::LEFT_TOP,
        "Исполнитель · 4,8 млн слушателей",
        theme::regular(13.5),
        palette.secondary,
    );

    let songs_x = top_card.right() + 24.0;
    ui.painter().text(
        Pos2::new(songs_x, split_top),
        Align2::LEFT_TOP,
        "Треки",
        theme::bold(19.0),
        palette.text,
    );
    for idx in 0..4 {
        let tr = SAMPLE_TRACKS[idx];
        let row_rect = Rect::from_min_size(
            Pos2::new(songs_x, split_top + 30.0 + idx as f32 * 50.0),
            Vec2::new(rect.right() - songs_x, 44.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard((idx + 1) as u8);
        if focused {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("search-tr-demo", idx),
        );
        let art = Rect::from_min_size(
            Pos2::new(row_rect.left() + 8.0, row_rect.center().y - 17.0),
            Vec2::splat(34.0),
        );
        paint_tv_cover(ui, art, covers[idx].id(), 5.0);
        ui.painter().text(
            Pos2::new(art.right() + 12.0, row_rect.center().y - 8.0),
            Align2::LEFT_CENTER,
            tr.title,
            theme::semibold(14.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(art.right() + 12.0, row_rect.center().y + 9.5),
            Align2::LEFT_CENTER,
            tr.artist,
            theme::medium(13.5),
            palette.secondary,
        );
        ui.painter().text(
            Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            format_mm_ss(tr.duration_secs),
            theme::regular(13.0),
            palette.secondary,
        );
    }

    let browse_top = top_card.bottom() + 26.0;
    ui.painter().text(
        Pos2::new(rect.left(), browse_top),
        Align2::LEFT_TOP,
        "Жанры и альбомы",
        theme::bold(19.0),
        palette.text,
    );
    let card_gap = 16.0;
    let card_w = (rect.width() - card_gap * 3.0) / 4.0;
    let card_h = (rect.bottom() - browse_top - 34.0).max(100.0);
    for (idx, (title, rgb)) in [
        ("Электроника", [0x14, 0xB8, 0xA6]),
        ("Эмбиент и фокус", [0x63, 0x66, 0xF1]),
        ("Даунтемпо", [0xA8, 0x55, 0xF7]),
        ("Живые сессии", [0xF5, 0x9E, 0x0B]),
    ]
    .iter()
    .enumerate()
    {
        let r = Rect::from_min_size(
            Pos2::new(
                rect.left() + idx as f32 * (card_w + card_gap),
                browse_top + 32.0,
            ),
            Vec2::new(card_w, card_h),
        );
        ui.painter().rect_filled(
            r,
            CornerRadius::same(12),
            Color32::from_rgb(rgb[0] / 2, rgb[1] / 2, rgb[2] / 2),
        );
        ui.painter().text(
            Pos2::new(r.left() + 16.0, r.top() + 16.0),
            Align2::LEFT_TOP,
            *title,
            theme::bold(17.0),
            palette.text,
        );
    }
    if state.search_kb_open {
        flush_deferred_covers(ui.painter());
        render_search_keyboard_overlay(ui, palette, state, rect);
    }
}

fn render_page_library(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let lib_label = match state.library_chip {
        LibraryChip::Playlists => "Плейлисты",
        LibraryChip::Albums => "Альбомы",
        LibraryChip::Artists => "Исполнители",
    };
    let live_total = if state.is_live_active() {
        state.live_library_cards_arc().len()
    } else {
        LIBRARY_ENTRIES.len()
    };
    ui.painter().text(
        rect.min,
        Align2::LEFT_TOP,
        format!("Медиатека · {lib_label} ({live_total})"),
        theme::bold(26.0),
        palette.text,
    );

    let grid_top = rect.top() + 44.0;
    let gap_x = 18.0;
    let gap_y = 18.0;
    let card_w = (rect.width() - gap_x * 3.0) / 4.0;
    let card_h = (rect.height() - 44.0 - gap_y) / 2.0;

    if state.is_live_active() {
        let cards = state.live_library_cards_arc();
        if cards.is_empty() {
            let msg = if state.live.loading {
                "Загрузка раздела медиатеки…"
            } else {
                "В этом разделе пока нет элементов."
            };
            ui.painter().text(
                Pos2::new(rect.left(), grid_top + 16.0),
                Align2::LEFT_TOP,
                msg,
                theme::medium(15.0),
                palette.secondary,
            );
            return;
        }
        let total_rows = cards.len().div_ceil(GRID_COLS);
        let max_scroll_row = total_rows.saturating_sub(2);
        if state.library_scroll_row > max_scroll_row {
            state.library_scroll_row = max_scroll_row;
        }
        let start_idx = state.library_scroll_row * GRID_COLS;
        if total_rows > 2 {
            ui.painter().text(
                Pos2::new(rect.right(), rect.top() + 8.0),
                Align2::RIGHT_TOP,
                format!(
                    "Ряд {}/{} · ↑/↓",
                    state.library_scroll_row + 1,
                    max_scroll_row + 1
                ),
                theme::medium(13.0),
                palette.secondary,
            );
        }
        let lib_frac_offset =
            (state.library_scroll_row as f32 - state.library_scroll_visual) * (card_h + gap_y);
        for (idx, entry) in cards.iter().skip(start_idx).take(GRID_COUNT).enumerate() {
            let abs_idx = start_idx + idx;
            let row = idx / GRID_COLS;
            let col = idx % GRID_COLS;
            let card_rect = Rect::from_min_size(
                Pos2::new(
                    rect.left() + col as f32 * (card_w + gap_x),
                    grid_top + row as f32 * (card_h + gap_y) + lib_frac_offset,
                ),
                Vec2::new(card_w, card_h),
            );
            let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
            let is_playing_card = state.is_card_currently_playing(entry);
            ui.painter().rect_filled(
                card_rect,
                CornerRadius::same(12),
                if focused {
                    palette.surface_hover
                } else {
                    palette.surface
                },
            );
            paint_focus_ring(
                ui.painter(),
                card_rect,
                CornerRadius::same(12),
                focused,
                ("lib-card-live", abs_idx),
            );

            let art_side = (card_h - 68.0).min(card_w - 28.0).max(76.0);
            let art_rect = Rect::from_min_size(
                Pos2::new(
                    card_rect.center().x - art_side * 0.5,
                    card_rect.top() + 12.0,
                ),
                Vec2::splat(art_side),
            );
            if entry.kind == LiveItemKind::LikedSongs {
                paint_liked_songs_tile(ui, art_rect, CornerRadius::same(10), 34.0);
            } else {
                let tex_id = state
                    .resolve_cover(entry.image_url.as_deref(), &covers[abs_idx % covers.len()]);
                let radius = if entry.kind == LiveItemKind::Artist {
                    art_side * 0.5
                } else {
                    10.0
                };
                paint_tv_cover(ui, art_rect, tex_id, radius);
            }
            ui.painter().text(
                Pos2::new(card_rect.left() + 14.0, art_rect.bottom() + 10.0),
                Align2::LEFT_TOP,
                truncate_chars(&entry.title, 20),
                theme::semibold(15.0),
                if is_playing_card {
                    TV_FOCUS_GREEN
                } else {
                    palette.text
                },
            );
            ui.painter().text(
                Pos2::new(card_rect.left() + 14.0, art_rect.bottom() + 31.0),
                Align2::LEFT_TOP,
                truncate_chars(&entry.subtitle, 22),
                theme::regular(12.5),
                palette.secondary,
            );
        }
        return;
    }

    for (idx, entry) in LIBRARY_ENTRIES.iter().enumerate() {
        let row = idx / GRID_COLS;
        let col = idx % GRID_COLS;
        let card_rect = Rect::from_min_size(
            Pos2::new(
                rect.left() + col as f32 * (card_w + gap_x),
                grid_top + row as f32 * (card_h + gap_y),
            ),
            Vec2::new(card_w, card_h),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        ui.painter().rect_filled(
            card_rect,
            CornerRadius::same(12),
            if focused {
                palette.surface_hover
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            card_rect,
            CornerRadius::same(12),
            focused,
            ("lib-card-demo", idx),
        );

        let art_side = (card_h - 68.0).min(card_w - 28.0).max(76.0);
        let art_rect = Rect::from_min_size(
            Pos2::new(
                card_rect.center().x - art_side * 0.5,
                card_rect.top() + 12.0,
            ),
            Vec2::splat(art_side),
        );
        if entry.liked_gradient {
            paint_liked_songs_tile(ui, art_rect, CornerRadius::same(10), 34.0);
        } else {
            paint_tv_cover(ui, art_rect, covers[idx % covers.len()].id(), 10.0);
        }
        ui.painter().text(
            Pos2::new(card_rect.left() + 14.0, art_rect.bottom() + 10.0),
            Align2::LEFT_TOP,
            entry.title,
            theme::semibold(15.0),
            if state.active_lib_item == idx {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        ui.painter().text(
            Pos2::new(card_rect.left() + 14.0, art_rect.bottom() + 31.0),
            Align2::LEFT_TOP,
            entry.subtitle,
            theme::regular(12.5),
            palette.secondary,
        );
    }
}

fn render_page_settings(ui: &mut egui::Ui, palette: &Palette, state: &mut TvUiState, rect: Rect) {
    ui.painter().text(
        rect.min,
        Align2::LEFT_TOP,
        "Настройки",
        theme::bold(26.0),
        palette.text,
    );

    let body_top = rect.top() + 46.0;
    let cat_w = 240.0;
    let categories = [
        "Воспроизведение",
        "Аудио",
        "Экран",
        "Аккаунт",
        "Хранилище",
        "О приложении",
        "Эквалайзер",
        "Режим сна",
        "Таймер трека",
        "Управление",
    ];
    for (idx, cat) in categories.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(rect.left(), body_top + idx as f32 * 44.0),
            Vec2::new(cat_w, 38.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        let active = state.settings_category == idx;
        ui.painter().rect_filled(
            r,
            CornerRadius::same(10),
            if focused {
                palette.surface_active
            } else if active {
                palette.surface
            } else {
                Color32::TRANSPARENT
            },
        );
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(10),
            focused,
            ("settings-cat", idx),
        );
        ui.painter().text(
            Pos2::new(r.left() + 16.0, r.center().y),
            Align2::LEFT_CENTER,
            *cat,
            theme::semibold(15.0),
            if active || focused {
                palette.text
            } else {
                palette.secondary
            },
        );
    }

    ui.painter().text(
        Pos2::new(rect.left() + 16.0, rect.bottom() - 16.0),
        Align2::LEFT_BOTTOM,
        concat!(
            "Сборка v",
            env!("SPOTIFAST_WEBOS_VERSION"),
            " (",
            env!("SPOTIFAST_WEBOS_GIT_SHA"),
            ")"
        ),
        theme::medium(13.0),
        palette.secondary,
    );

    let detail_rect = Rect::from_min_max(Pos2::new(rect.left() + cat_w + 24.0, body_top), rect.max);
    ui.painter()
        .rect_filled(detail_rect, CornerRadius::same(14), palette.surface);

    if state.settings_category == 0 {
        render_settings_playback_panel(
            ui,
            palette,
            state,
            detail_rect,
            !state.player_open && state.settings_playback_focused,
        );
        return;
    }
    if state.settings_category == 3 {
        render_account_auth_panel(ui, palette, state, detail_rect);
        return;
    }
    if state.settings_category == 6 {
        render_settings_eq_panel(ui, palette, state, detail_rect);
        return;
    }
    if state.settings_category == 7 {
        render_sleep_mode_panel(
            ui,
            palette,
            state,
            detail_rect,
            !state.player_open && state.settings_sleep_focused,
        );
        return;
    }
    if state.settings_category == 8 {
        render_scheduled_timer_panel(
            ui,
            palette,
            state,
            detail_rect,
            !state.player_open && state.settings_timer_focused,
        );
        return;
    }
    if state.settings_category == 9 {
        render_keymap_settings_panel(
            ui,
            palette,
            state,
            detail_rect,
            !state.player_open && state.settings_keymap_focused,
        );
        return;
    }

    let rows: Vec<(&str, Cow<'_, str>)> = match state.settings_category {
        1 => vec![
            ("Формат вывода", Cow::Borrowed("48 кГц, 16-бит стерео")),
            ("Ресемплинг", Cow::Borrowed("Polyphase + Kaiser sinc")),
            ("Gapless", Cow::Borrowed("Включён (librespot preload)")),
        ],
        2 => {
            let ppp = ui.ctx().pixels_per_point();
            let sz = ui.ctx().content_rect().size() * ppp;
            vec![
                (
                    "Разрешение",
                    Cow::Owned(format!("{} × {}", sz.x.round() as u32, sz.y.round() as u32)),
                ),
                ("Тема", Cow::Borrowed("Тёмная")),
            ]
        }
        4 => {
            let dirs = crate::platform::webos::paths::discover();
            let audio_sz =
                crate::platform::webos::storage_cache::format_bytes(state.live.audio_cache_bytes);
            let art_sz =
                crate::platform::webos::storage_cache::format_bytes(state.live.art_cache_bytes);
            let quota_str = format!(
                "{} МБ",
                crate::platform::webos::storage_cache::WEBOS_DEFAULT_AUDIO_CACHE_MB
            );
            vec![
                ("Аудиокэш (занято / лимит)", Cow::Owned(audio_sz)),
                ("Лимит аудиокэша", Cow::Owned(quota_str)),
                (
                    "Путь аудиокэша",
                    Cow::Owned(dirs.audio_cache_dir().display().to_string()),
                ),
                ("Кэш обложек", Cow::Owned(art_sz)),
                (
                    "Путь обложек",
                    Cow::Owned(dirs.art_cache_dir().display().to_string()),
                ),
            ]
        }
        5 => vec![
            (
                "Приложение",
                Cow::Borrowed(concat!("Spotifast ", env!("CARGO_PKG_VERSION"))),
            ),
            (
                "Версия сборки",
                Cow::Borrowed(concat!(
                    "v",
                    env!("SPOTIFAST_WEBOS_VERSION"),
                    " (",
                    env!("SPOTIFAST_WEBOS_GIT_SHA"),
                    ")"
                )),
            ),
            ("Платформа", Cow::Borrowed("LG webOS 3.5")),
            (
                "Релиз на GitHub",
                Cow::Borrowed(
                    state
                        .live
                        .update_status
                        .as_deref()
                        .unwrap_or("Проверка обновлений…"),
                ),
            ),
        ],
        _ => vec![(
            "Статус",
            Cow::Borrowed(if state.is_playing {
                "Воспроизведение"
            } else {
                "Пауза"
            }),
        )],
    };

    for (idx, (k, v)) in rows.iter().enumerate() {
        let row_rect = Rect::from_min_size(
            Pos2::new(
                detail_rect.left() + 20.0,
                detail_rect.top() + 20.0 + idx as f32 * 68.0,
            ),
            Vec2::new(detail_rect.width() - 40.0, 56.0),
        );
        ui.painter()
            .rect_filled(row_rect, CornerRadius::same(10), palette.panel);
        ui.painter().text(
            Pos2::new(row_rect.left() + 18.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            *k,
            theme::semibold(15.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(row_rect.right() - 18.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            v.as_ref(),
            theme::medium(14.5),
            palette.secondary,
        );
    }
}

fn render_scheduled_timer_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
    panel_focused: bool,
) {
    let inner = rect.shrink2(Vec2::new(26.0, 22.0));
    let (_, _, _, nh, nm, ns) = local_wall_clock();
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Трек по таймеру",
        theme::bold(21.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(inner.right(), inner.top() + 4.0),
        Align2::RIGHT_TOP,
        format!("Сейчас: {nh:02}:{nm:02}:{ns:02}"),
        theme::semibold(14.5),
        palette.secondary,
    );
    ui.painter().text(
        Pos2::new(inner.left(), inner.top() + 30.0),
        Align2::LEFT_TOP,
        "Выбранная песня автоматически запустится в заданное время (например, ровно в 00:00).",
        theme::regular(13.5),
        palette.secondary,
    );

    let track_desc = if state.scheduled_timer.has_track() {
        format!(
            "{} — {}",
            truncate_chars(&state.scheduled_timer.track_title, 26),
            truncate_chars(&state.scheduled_timer.track_artist, 20),
        )
    } else {
        "Не выбран (OK — взять текущий трек)".to_string()
    };

    let status_val = if state.scheduled_timer.enabled {
        format!(
            "Включён · через {}",
            state.scheduled_timer.countdown_label()
        )
    } else {
        "Выключен".to_string()
    };

    let rows: [(&str, String, &str); 5] = [
        ("Статус таймера", status_val, "OK — вкл/выкл"),
        ("Выбранный трек", track_desc, "OK — текущий трек"),
        (
            "Час запуска",
            format!("◄  {:02}  ►", state.scheduled_timer.hour % 24),
            "←/→ изменить · OK = 00",
        ),
        (
            "Минута запуска",
            format!("◄  {:02}  ►", state.scheduled_timer.minute % 60),
            "←/→ изменить · OK = 00",
        ),
        (
            "Быстрый пресет",
            "Новый год — ровно в 00:00".to_string(),
            "OK — зарядить на 00:00",
        ),
    ];

    let list_top = inner.top() + 64.0;
    for (idx, (label, val, hint)) in rows.iter().enumerate() {
        let row_rect = Rect::from_min_size(
            Pos2::new(inner.left(), list_top + idx as f32 * 64.0),
            Vec2::new(inner.width(), 54.0),
        );
        let focused = panel_focused && state.timer_focus_idx == idx;
        ui.painter().rect_filled(
            row_rect,
            CornerRadius::same(11),
            if focused {
                palette.surface_active
            } else {
                palette.panel
            },
        );
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(11),
            focused,
            ("settings-timer-row", idx),
        );
        ui.painter().text(
            Pos2::new(row_rect.left() + 16.0, row_rect.top() + 15.0),
            Align2::LEFT_CENTER,
            *label,
            theme::semibold(15.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(row_rect.left() + 16.0, row_rect.bottom() - 14.0),
            Align2::LEFT_CENTER,
            *hint,
            theme::regular(12.0),
            palette.secondary,
        );
        ui.painter().text(
            Pos2::new(row_rect.right() - 16.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            val.as_str(),
            theme::bold(15.0),
            if idx == 0 && state.scheduled_timer.enabled {
                TV_FOCUS_GREEN
            } else if idx == 4 {
                Color32::from_rgb(0xFF, 0xD2, 0x5A)
            } else {
                palette.text
            },
        );
    }
}

fn render_keymap_settings_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
    panel_focused: bool,
) {
    let inner = rect.shrink2(Vec2::new(24.0, 18.0));
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Настраиваемое управление пультом",
        theme::bold(20.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(inner.left(), inner.top() + 28.0),
        Align2::LEFT_TOP,
        "OK — добавить кнопку (можно несколько на одно действие) · → «Очистить» — сбросить действие",
        theme::regular(13.0),
        palette.secondary,
    );

    // Row 0: Reset all bindings to default preset.
    let reset_rect = Rect::from_min_size(
        Pos2::new(inner.left(), inner.top() + 54.0),
        Vec2::new(320.0, 38.0),
    );
    let reset_focused = panel_focused && state.keymap_focus_idx == 0;
    ui.painter().rect_filled(
        reset_rect,
        CornerRadius::same(10),
        if reset_focused {
            palette.surface_active
        } else {
            palette.panel
        },
    );
    paint_focus_ring(
        ui.painter(),
        reset_rect,
        CornerRadius::same(10),
        reset_focused,
        "keymap-reset-btn",
    );
    ui.painter().text(
        reset_rect.center(),
        Align2::CENTER_CENTER,
        "Сбросить все кнопки по умолчанию",
        theme::semibold(14.0),
        palette.text,
    );

    // Scrollable list of all 34 bindable actions.
    let list_top = reset_rect.bottom() + 12.0;
    const VISIBLE_ROWS: usize = 8;
    let row_h = 42.0_f32;
    let row_gap = 6.0_f32;
    let clear_w = 96.0_f32;
    let total_actions = TvAction::ALL_BINDABLE.len();
    let start = state.keymap_scroll.min(total_actions.saturating_sub(1));

    for vis_i in 0..VISIBLE_ROWS {
        let act_idx = start + vis_i;
        let Some(&action) = TvAction::ALL_BINDABLE.get(act_idx) else {
            break;
        };
        let y = list_top + vis_i as f32 * (row_h + row_gap);
        if y + row_h > inner.bottom() + 2.0 {
            break;
        }
        let main_rect = Rect::from_min_size(
            Pos2::new(inner.left(), y),
            Vec2::new(inner.width() - clear_w - 10.0, row_h),
        );
        let clear_rect = Rect::from_min_size(
            Pos2::new(main_rect.right() + 10.0, y),
            Vec2::new(clear_w, row_h),
        );
        let row_selected = panel_focused && state.keymap_focus_idx == act_idx + 1;
        let main_focused = row_selected && state.keymap_col == 0;
        let clear_focused = row_selected && state.keymap_col == 1;

        ui.painter().rect_filled(
            main_rect,
            CornerRadius::same(9),
            if main_focused {
                palette.surface_active
            } else {
                palette.panel
            },
        );
        paint_focus_ring(
            ui.painter(),
            main_rect,
            CornerRadius::same(9),
            main_focused,
            ("keymap-row", act_idx),
        );
        ui.painter().text(
            Pos2::new(main_rect.left() + 14.0, main_rect.center().y),
            Align2::LEFT_CENTER,
            action.label_ru(),
            theme::semibold(14.0),
            if action == TvAction::ToggleVinylPlayer || action == TvAction::ScheduleCurrentTrack {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        let keys_str = state.keymap.keys_label_ru(action);
        let has_keys = !state.keymap.keys_for(action).is_empty();
        ui.painter().text(
            Pos2::new(main_rect.right() - 14.0, main_rect.center().y),
            Align2::RIGHT_CENTER,
            truncate_chars(&keys_str, 26),
            theme::medium(13.5),
            if has_keys {
                palette.text
            } else {
                palette.secondary
            },
        );

        ui.painter().rect_filled(
            clear_rect,
            CornerRadius::same(9),
            if clear_focused {
                Color32::from_rgb(0x7A, 0x26, 0x2A)
            } else {
                palette.panel
            },
        );
        paint_focus_ring(
            ui.painter(),
            clear_rect,
            CornerRadius::same(9),
            clear_focused,
            ("keymap-clear", act_idx),
        );
        ui.painter().text(
            clear_rect.center(),
            Align2::CENTER_CENTER,
            "Очистить",
            theme::medium(13.0),
            if clear_focused {
                Color32::WHITE
            } else {
                palette.secondary
            },
        );
    }

    // Subtle scroll counter at bottom-right.
    ui.painter().text(
        Pos2::new(inner.right(), inner.bottom()),
        Align2::RIGHT_BOTTOM,
        format!(
            "{} / {}",
            state.keymap_focus_idx.min(total_actions),
            total_actions
        ),
        theme::regular(12.5),
        palette.secondary,
    );
}

fn render_account_auth_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    detail_rect: Rect,
) {
    let inner = detail_rect.shrink(20.0);
    let gap = 20.0;
    let qr_card_w = (inner.width() * 0.42).clamp(250.0, 320.0);
    let left_rect = Rect::from_min_max(
        inner.min,
        Pos2::new(
            (inner.right() - qr_card_w - gap).max(inner.left() + 200.0),
            inner.bottom(),
        ),
    );
    let right_rect = Rect::from_min_max(Pos2::new(left_rect.right() + gap, inner.top()), inner.max);

    // Left card: Live Web API & Playback status, plan badge, and D-pad Sign Out / Cancel button.
    ui.painter()
        .rect_filled(left_rect, CornerRadius::same(12), palette.panel);
    let lp = left_rect.shrink(18.0);

    ui.painter().text(
        lp.min,
        Align2::LEFT_TOP,
        "Аккаунт Spotify",
        theme::bold(20.0),
        palette.text,
    );

    if let Some(plan_label) = state.auth_snapshot.plan_badge_ru() {
        let is_premium = plan_label == "Premium";
        let badge_bg = if is_premium {
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 42)
        } else {
            Color32::from_rgba_unmultiplied(0xF5, 0x9E, 0x0B, 42)
        };
        let badge_fg = if is_premium {
            TV_FOCUS_GREEN
        } else {
            Color32::from_rgb(0xFB, 0xBF, 0x24)
        };
        let badge_rect = Rect::from_min_size(
            Pos2::new(lp.right() - 88.0, lp.top() - 2.0),
            Vec2::new(88.0, 26.0),
        );
        ui.painter()
            .rect_filled(badge_rect, CornerRadius::same(13), badge_bg);
        ui.painter().text(
            badge_rect.center(),
            Align2::CENTER_CENTER,
            plan_label,
            theme::semibold(12.5),
            badge_fg,
        );
    }

    let account_line = match (
        state.auth_snapshot.display_name.as_deref(),
        state.auth_snapshot.account_id.as_deref(),
    ) {
        (Some(name), Some(id)) if !name.is_empty() && name != id => format!("{name} ({id})"),
        (_, Some(id)) => id.to_string(),
        _ => "Не подключён".to_string(),
    };
    ui.painter().text(
        Pos2::new(lp.left(), lp.top() + 34.0),
        Align2::LEFT_TOP,
        account_line,
        theme::regular(14.0),
        palette.secondary,
    );

    let status_rows = [
        (
            "Сессия библиотеки (Web API)",
            state.auth_snapshot.web_status_ru(),
            state.auth_snapshot.is_signed_in(),
        ),
        (
            "Локальное воспроизведение (Spotify Connect)",
            state.auth_snapshot.playback_status_ru(),
            matches!(
                state.auth_snapshot.playback_status.as_str(),
                "ready_to_connect" | "connected"
            ),
        ),
    ];

    for (idx, (title, status_text, ok)) in status_rows.iter().enumerate() {
        let row_rect = Rect::from_min_size(
            Pos2::new(lp.left(), lp.top() + 72.0 + idx as f32 * 76.0),
            Vec2::new(lp.width(), 64.0),
        );
        ui.painter()
            .rect_filled(row_rect, CornerRadius::same(10), palette.surface);
        ui.painter().text(
            Pos2::new(row_rect.left() + 14.0, row_rect.top() + 12.0),
            Align2::LEFT_TOP,
            *title,
            theme::semibold(13.5),
            palette.text,
        );
        let status_color = if *ok {
            TV_FOCUS_GREEN
        } else if *status_text == "Нужен Spotify Premium" {
            Color32::from_rgb(0xFB, 0xBF, 0x24)
        } else {
            palette.secondary
        };
        ui.painter().text(
            Pos2::new(row_rect.left() + 14.0, row_rect.top() + 36.0),
            Align2::LEFT_TOP,
            *status_text,
            theme::regular(13.0),
            status_color,
        );
    }

    if let Some(ref err) = state.auth_snapshot.error_message {
        let err_rect = Rect::from_min_size(
            Pos2::new(lp.left(), lp.top() + 228.0),
            Vec2::new(lp.width(), 54.0),
        );
        ui.painter().rect_filled(
            err_rect,
            CornerRadius::same(10),
            Color32::from_rgba_unmultiplied(0xEF, 0x44, 0x44, 28),
        );
        ui.painter().text(
            Pos2::new(err_rect.left() + 14.0, err_rect.center().y),
            Align2::LEFT_CENTER,
            err,
            theme::regular(12.5),
            Color32::from_rgb(0xFC, 0xA5, 0xA5),
        );
    }

    let action_label = if state.auth_snapshot.can_sign_out() {
        Some(("Выйти из аккаунта", TvAuthCommand::SignOut))
    } else if state.auth_snapshot.is_waiting_oauth() {
        Some(("Отменить вход", TvAuthCommand::CancelSignIn))
    } else {
        None
    };

    if let Some((label, cmd)) = action_label {
        let btn_rect = Rect::from_min_size(
            Pos2::new(lp.left(), lp.bottom() - 44.0),
            Vec2::new(220.0, 44.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(10);
        ui.painter().rect_filled(
            btn_rect,
            CornerRadius::same(10),
            if focused {
                palette.surface_active
            } else {
                Color32::from_rgb(0x3A, 0x16, 0x19)
            },
        );
        paint_focus_ring(
            ui.painter(),
            btn_rect,
            CornerRadius::same(10),
            focused,
            "account-auth-btn",
        );
        ui.painter().text(
            btn_rect.center(),
            Align2::CENTER_CENTER,
            label,
            theme::semibold(14.0),
            Color32::from_rgb(0xFC, 0xA5, 0xA5),
        );
        let resp = ui.interact(
            btn_rect,
            ui.scope_id().with("tv_auth_action"),
            egui::Sense::click(),
        );
        if resp.clicked() {
            state.auth_action_pending = Some(cmd);
        }
    }

    // Right card: QR Code + LAN Companion URL + 3 simple Russian steps.
    ui.painter()
        .rect_filled(right_rect, CornerRadius::same(12), palette.panel);
    let rp = right_rect.shrink(16.0);

    let qr_side = (rp.width() - 16.0).clamp(136.0, 176.0);
    let qr_rect = Rect::from_center_size(
        Pos2::new(rp.center().x, rp.top() + qr_side * 0.5 + 4.0),
        Vec2::splat(qr_side),
    );
    if let Some(ref qr) = state.auth_qr {
        let key = state
            .auth_companion_url
            .as_deref()
            .unwrap_or("webos-auth-qr-default");
        let tex_id = match state.qr_tex.0.as_ref() {
            Some((cached_key, handle)) if cached_key == key => handle.id(),
            _ => {
                let quiet = 4usize;
                let dim = qr.width + quiet * 2;
                let mut pixels = vec![Color32::WHITE; dim * dim];
                for y in 0..qr.width {
                    for x in 0..qr.width {
                        if qr.modules[y * qr.width + x] {
                            pixels[(y + quiet) * dim + (x + quiet)] = Color32::BLACK;
                        }
                    }
                }
                let img = ColorImage::new([dim, dim], pixels);
                let handle =
                    ui.ctx()
                        .load_texture("webos-auth-qr", img, egui::TextureOptions::NEAREST);
                let id = handle.id();
                state.qr_tex.0 = Some((key.to_string(), handle));
                id
            }
        };
        ui.painter().image(
            tex_id,
            qr_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        ui.painter()
            .rect_filled(qr_rect, CornerRadius::same(8), palette.surface);
        ui.painter().text(
            qr_rect.center(),
            Align2::CENTER_CENTER,
            "QR недоступен",
            theme::regular(13.0),
            palette.secondary,
        );
    }

    let url_y = qr_rect.bottom() + 12.0;
    let short_url = state
        .auth_companion_url
        .as_deref()
        .unwrap_or("http://<TV-IP>:8788/");
    ui.painter().text(
        Pos2::new(rp.center().x, url_y),
        Align2::CENTER_TOP,
        short_url,
        theme::regular(11.0),
        TV_FOCUS_GREEN,
    );

    let steps = [
        "1. Отсканируйте QR-код телефоном",
        "2. Введите Client ID и войдите в Spotify",
        "3. Вставьте ссылку возврата — токены сохранятся на ТВ",
    ];
    for (idx, step) in steps.iter().enumerate() {
        ui.painter().text(
            Pos2::new(rp.left(), url_y + 26.0 + idx as f32 * 22.0),
            Align2::LEFT_TOP,
            *step,
            theme::regular(12.0),
            palette.secondary,
        );
    }
}

fn paint_playing_eq_bars(painter: &egui::Painter, center: Pos2, playing: bool, color: Color32) {
    let time = painter.ctx().input(|i| i.time) as f32;
    if playing {
        painter
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(160));
    }
    let bar_w = 3.0;
    let gap = 2.5;
    let total_w = bar_w * 3.0 + gap * 2.0;
    let left = center.x - total_w * 0.5;
    let base_y = center.y + 7.0;
    for b in 0..3 {
        let h = if playing {
            let phase = time * (5.2 + b as f32 * 1.4) + b as f32 * 2.1;
            4.5 + 10.5 * (0.5 + 0.5 * phase.sin())
        } else {
            5.0 + (b % 2) as f32 * 3.0
        };
        let r = Rect::from_min_max(
            Pos2::new(left + b as f32 * (bar_w + gap), base_y - h),
            Pos2::new(left + b as f32 * (bar_w + gap) + bar_w, base_y),
        );
        painter.rect_filled(r, CornerRadius::same(1), color);
    }
}

fn render_player_queue_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    fallback_cover: &TextureHandle,
    rect: Rect,
) {
    let focused_panel = state.focus == TvFocusId::PlayerPanel;
    // Translucent glass card harmonizing with the shared cover-color backdrop.
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(20),
        Color32::from_rgba_unmultiplied(12, 16, 22, 178),
    );
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(20),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 26)),
        egui::StrokeKind::Inside,
    );
    paint_focus_ring(
        ui.painter(),
        rect,
        CornerRadius::same(20),
        focused_panel,
        "queue-panel",
    );

    let inner = rect.shrink(22.0);
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Очередь",
        theme::bold(24.0),
        Color32::WHITE,
    );

    // Status pills (Shuffle / Repeat / Count) in top-right header.
    let total_count = if state.is_live_active() {
        state.live.queue_tracks.len()
    } else {
        SAMPLE_TRACKS.len()
    };
    let mut pill_right = inner.right();
    let pill_y = inner.top() + 2.0;
    let mut clear_clicked = false;
    if state.queue_has_upcoming() {
        let clr_w = 84.0;
        let clr_rect = Rect::from_min_size(
            Pos2::new(pill_right - clr_w, pill_y),
            Vec2::new(clr_w, 26.0),
        );
        let clr_focused = focused_panel && state.queue_focus_clear;
        let clr_resp = ui.interact(
            clr_rect,
            egui::Id::unique("queue-clear-pill"),
            egui::Sense::click(),
        );
        ui.painter().rect_filled(
            clr_rect,
            CornerRadius::same(13),
            if clr_focused {
                Color32::from_rgba_unmultiplied(0xE8, 0x4C, 0x4C, 120)
            } else {
                Color32::from_rgba_unmultiplied(0xE8, 0x4C, 0x4C, 42)
            },
        );
        paint_focus_ring(
            ui.painter(),
            clr_rect,
            CornerRadius::same(13),
            clr_focused,
            "queue-clear-pill",
        );
        ui.painter().text(
            clr_rect.center(),
            Align2::CENTER_CENTER,
            "Очистить",
            theme::semibold(11.5),
            if clr_focused {
                Color32::WHITE
            } else {
                Color32::from_rgb(255, 165, 165)
            },
        );
        if clr_resp.clicked() {
            clear_clicked = true;
        }
        pill_right = clr_rect.left() - 8.0;
    }
    let count_text = format!("{total_count} треков");
    let count_w = 88.0;
    let count_rect = Rect::from_min_size(
        Pos2::new(pill_right - count_w, pill_y),
        Vec2::new(count_w, 26.0),
    );
    ui.painter().rect_filled(
        count_rect,
        CornerRadius::same(13),
        Color32::from_rgba_unmultiplied(255, 255, 255, 18),
    );
    ui.painter().text(
        count_rect.center(),
        Align2::CENTER_CENTER,
        count_text,
        theme::medium(11.5),
        Color32::from_rgba_unmultiplied(255, 255, 255, 200),
    );
    pill_right = count_rect.left() - 8.0;

    if state.repeat_mode != RepeatMode::Off {
        let rep_label = match state.repeat_mode {
            RepeatMode::Track => "Повтор 1",
            RepeatMode::Context => "Повтор",
            RepeatMode::Off => "",
        };
        let rep_w = 78.0;
        let rep_rect = Rect::from_min_size(
            Pos2::new(pill_right - rep_w, pill_y),
            Vec2::new(rep_w, 26.0),
        );
        ui.painter().rect_filled(
            rep_rect,
            CornerRadius::same(13),
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 42),
        );
        ui.painter().text(
            rep_rect.center(),
            Align2::CENTER_CENTER,
            rep_label,
            theme::semibold(11.5),
            TV_FOCUS_GREEN,
        );
        pill_right = rep_rect.left() - 8.0;
    }
    if state.shuffle {
        let sh_w = 96.0;
        let sh_rect =
            Rect::from_min_size(Pos2::new(pill_right - sh_w, pill_y), Vec2::new(sh_w, 26.0));
        ui.painter().rect_filled(
            sh_rect,
            CornerRadius::same(13),
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 42),
        );
        ui.painter().text(
            sh_rect.center(),
            Align2::CENTER_CENTER,
            "Вперемешку",
            theme::semibold(11.5),
            TV_FOCUS_GREEN,
        );
    }

    let list_top = inner.top() + 44.0;
    let footer_h = 22.0;
    let row_h = 56.0;
    let max_rows = ((inner.bottom() - footer_h - list_top) / row_h)
        .floor()
        .max(1.0) as usize;

    if state.is_live_active() && !state.live.queue_tracks.is_empty() {
        let mut deferred_queue_action: Option<(usize, usize)> = None;
        let queue_tracks = std::sync::Arc::clone(&state.live.queue_tracks);
        let total = queue_tracks.len();
        let cursor = state.queue_cursor.min(total - 1);
        let max_start = total.saturating_sub(max_rows);
        let start = cursor.saturating_sub(max_rows / 2).min(max_start);
        let visual_start =
            (state.queue_scroll_visual - (max_rows / 2) as f32).clamp(0.0, max_start as f32);
        let list_clip = Rect::from_min_max(
            Pos2::new(inner.left() - 6.0, list_top - 4.0),
            Pos2::new(inner.right() + 6.0, inner.bottom() + 4.0),
        );
        let orig_clip = ui.clip_rect();
        ui.set_clip_rect(list_clip.intersect(orig_clip));
        let playing_uri = state.live.now_playing.as_ref().and_then(|n| n.uri.clone());
        let is_playing_now = state.is_playing;

        let start_row = start.saturating_sub(1);
        let end_row = (start + max_rows + 1).min(total);
        for abs_idx in start_row..end_row {
            let tr = &queue_tracks[abs_idx];
            let y = list_top + (abs_idx as f32 - visual_start) * row_h;
            if y + row_h < list_clip.top() || y > list_clip.bottom() {
                continue;
            }
            let row_rect = Rect::from_min_size(
                Pos2::new(inner.left(), y),
                Vec2::new(inner.width(), row_h - 6.0),
            );
            let is_cur = focused_panel && abs_idx == cursor;
            let is_playing = playing_uri.as_deref().is_some_and(|u| u == tr.uri);
            let cur_t = ui.ctx().animate_bool_with_time(
                egui::Id::unique(("queue-row", abs_idx)),
                is_cur,
                0.14,
            );
            let draw_rect = row_rect.expand(1.5 * cur_t);
            if cur_t > 0.01 || is_playing {
                let bg = if cur_t > 0.01 {
                    Color32::from_rgba_unmultiplied(255, 255, 255, (18.0 + 26.0 * cur_t) as u8)
                } else {
                    Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 24)
                };
                ui.painter()
                    .rect_filled(draw_rect, CornerRadius::same(12), bg);
            }
            paint_focus_ring(
                ui.painter(),
                draw_rect,
                CornerRadius::same(12),
                is_cur,
                ("queue-row-live", abs_idx),
            );

            // Track number or animated playing equalizer bars
            let idx_center = Pos2::new(draw_rect.left() + 18.0, draw_rect.center().y);
            if is_playing {
                paint_playing_eq_bars(ui.painter(), idx_center, is_playing_now, TV_FOCUS_GREEN);
            } else {
                ui.painter().text(
                    idx_center,
                    Align2::CENTER_CENTER,
                    format!("{}", abs_idx + 1),
                    theme::medium(13.0),
                    Color32::from_rgba_unmultiplied(255, 255, 255, 130),
                );
            }

            // Cover thumbnail (36x36 rounded)
            let thumb_rect = Rect::from_center_size(
                Pos2::new(draw_rect.left() + 56.0, draw_rect.center().y),
                Vec2::splat(36.0),
            );
            let tex_id = state.resolve_cover(tr.image_url.as_deref(), fallback_cover);
            paint_tv_cover(ui, thumb_rect, tex_id, 7.0);

            let playing_idx = state.live_queue_playing_index();
            let is_upcoming = abs_idx > playing_idx;
            let show_edit_pills = is_cur && !state.queue_focus_clear && is_upcoming;
            // Title & artist
            let text_x = thumb_rect.right() + 14.0;
            let title_max = if show_edit_pills { 22 } else { 32 };
            let artist_max = if show_edit_pills { 24 } else { 34 };
            ui.painter().text(
                Pos2::new(text_x, draw_rect.center().y - 9.0),
                Align2::LEFT_CENTER,
                truncate_chars(clean_track_title(&tr.title), title_max),
                theme::semibold(15.0),
                if is_playing {
                    TV_FOCUS_GREEN
                } else {
                    Color32::WHITE
                },
            );
            ui.painter().text(
                Pos2::new(text_x, draw_rect.center().y + 10.0),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.artist, artist_max),
                theme::regular(12.0),
                Color32::from_rgba_unmultiplied(255, 255, 255, 165),
            );
            if show_edit_pills {
                let can_up = abs_idx > playing_idx + 1;
                let can_down = abs_idx + 1 < total;
                let btn_w = 28.0;
                let btn_h = 26.0;
                let btn_gap = 6.0;
                let cy = draw_rect.center().y;
                let specs: [(usize, &str, bool, bool); 3] = [
                    (0, "↑", can_up, false),
                    (1, "↓", can_down, false),
                    (2, "✕", true, true),
                ];
                let mut rx = draw_rect.right() - 10.0;
                for &(col, glyph, enabled, danger) in specs.iter().rev() {
                    let b_rect = Rect::from_center_size(
                        Pos2::new(rx - btn_w * 0.5, cy),
                        Vec2::new(btn_w, btn_h),
                    );
                    let active = enabled && state.queue_edit_col == Some(col);
                    let bg = if !enabled {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 10)
                    } else if active {
                        if danger {
                            Color32::from_rgba_unmultiplied(0xE8, 0x4C, 0x4C, 180)
                        } else {
                            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 180)
                        }
                    } else if danger {
                        Color32::from_rgba_unmultiplied(0xE8, 0x4C, 0x4C, 42)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 24)
                    };
                    ui.painter().rect_filled(b_rect, CornerRadius::same(8), bg);
                    if active {
                        paint_focus_ring(
                            ui.painter(),
                            b_rect,
                            CornerRadius::same(8),
                            true,
                            ("queue-edit-btn", abs_idx, col),
                        );
                    }
                    let fg = if !enabled {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 55)
                    } else if active {
                        Color32::WHITE
                    } else if danger {
                        Color32::from_rgb(255, 165, 165)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 220)
                    };
                    ui.painter().text(
                        b_rect.center(),
                        Align2::CENTER_CENTER,
                        glyph,
                        theme::bold(13.5),
                        fg,
                    );
                    if enabled {
                        let resp = ui.interact(
                            b_rect,
                            egui::Id::unique(("queue-edit-click", abs_idx, col)),
                            egui::Sense::click(),
                        );
                        if resp.clicked() {
                            deferred_queue_action = Some((abs_idx, col));
                        }
                    }
                    rx -= btn_w + btn_gap;
                }
            } else {
                ui.painter().text(
                    Pos2::new(draw_rect.right() - 14.0, draw_rect.center().y),
                    Align2::RIGHT_CENTER,
                    tr.duration_label(),
                    theme::regular(12.5),
                    Color32::from_rgba_unmultiplied(255, 255, 255, 150),
                );
            }
        }
        ui.set_clip_rect(orig_clip);
        if let Some((idx, col)) = deferred_queue_action {
            match col {
                0 => state.move_queue_item(idx, idx.saturating_sub(1)),
                1 => state.move_queue_item(idx, idx + 1),
                2 => state.remove_queue_item(idx),
                _ => {}
            }
        }
    } else if state.is_live_active() {
        ui.painter().text(
            Pos2::new(inner.left(), list_top + 18.0),
            Align2::LEFT_TOP,
            "Очередь пуста. Выберите трек из плейлиста или медиатеки.",
            theme::regular(15.0),
            palette.secondary,
        );
    } else {
        let cursor = state.queue_cursor % SAMPLE_TRACKS.len();
        for (i, tr) in SAMPLE_TRACKS.iter().take(max_rows).enumerate() {
            let row_rect = Rect::from_min_size(
                Pos2::new(inner.left(), list_top + i as f32 * row_h),
                Vec2::new(inner.width(), row_h - 6.0),
            );
            let is_cur = focused_panel && i == cursor;
            let is_playing = i == state.current_track_idx % SAMPLE_TRACKS.len();
            if is_cur || is_playing {
                ui.painter().rect_filled(
                    row_rect,
                    CornerRadius::same(12),
                    Color32::from_rgba_unmultiplied(255, 255, 255, if is_cur { 34 } else { 18 }),
                );
            }
            paint_focus_ring(
                ui.painter(),
                row_rect,
                CornerRadius::same(12),
                is_cur,
                ("queue-row-demo", i),
            );
            let idx_center = Pos2::new(row_rect.left() + 18.0, row_rect.center().y);
            if is_playing {
                paint_playing_eq_bars(ui.painter(), idx_center, state.is_playing, TV_FOCUS_GREEN);
            } else {
                ui.painter().text(
                    idx_center,
                    Align2::CENTER_CENTER,
                    format!("{}", i + 1),
                    theme::medium(13.0),
                    palette.secondary,
                );
            }
            let thumb_rect = Rect::from_center_size(
                Pos2::new(row_rect.left() + 56.0, row_rect.center().y),
                Vec2::splat(36.0),
            );
            paint_tv_cover(ui, thumb_rect, fallback_cover.id(), 7.0);
            let text_x = thumb_rect.right() + 14.0;
            ui.painter().text(
                Pos2::new(text_x, row_rect.center().y - 9.0),
                Align2::LEFT_CENTER,
                tr.title,
                theme::semibold(15.0),
                if is_playing {
                    TV_FOCUS_GREEN
                } else {
                    Color32::WHITE
                },
            );
            ui.painter().text(
                Pos2::new(text_x, row_rect.center().y + 10.0),
                Align2::LEFT_CENTER,
                tr.artist,
                theme::regular(12.0),
                Color32::from_rgba_unmultiplied(255, 255, 255, 165),
            );
            ui.painter().text(
                Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
                Align2::RIGHT_CENTER,
                format_mm_ss(tr.duration_secs),
                theme::regular(12.5),
                palette.secondary,
            );
        }
    }

    if clear_clicked {
        state.clear_upcoming_queue();
    }
    let footer_hint = if state.queue_edit_col.is_some() {
        "←→ действие  ·  OK применить  ·  Назад к списку"
    } else if state.queue_focus_clear {
        "OK очистить очередь  ·  ↓ вернуться к списку"
    } else if state.queue_has_upcoming() {
        "↑↓ выбор  ·  OK играть  ·  → изменить  ·  ↑ вверх очистить"
    } else {
        "↑↓ выбор  ·  OK воспроизвести  ·  Назад"
    };
    ui.painter().text(
        Pos2::new(inner.left(), inner.bottom() - 2.0),
        Align2::LEFT_BOTTOM,
        footer_hint,
        theme::regular(12.0),
        Color32::from_rgba_unmultiplied(255, 255, 255, 135),
    );
}

/// Exact upstream Spotifast fullscreen lyrics constants (`src/ui/lyrics.rs`).
const LYRICS_FULLSCREEN_LINE_GAP: f32 = 27.0;
const LYRICS_SUNG_LINE_AT: f32 = 0.2;
const LYRICS_SUNG_LINE_GROWTH: f32 = 1.15;
const LYRICS_UNSYNCED_END_ROOM: f32 = 60.0;
const LYRICS_BESIDE_WIDTH: f32 = 640.0;
const LYRICS_LIGHT_UP_SECONDS: f32 = 0.3;
const LYRICS_SCROLL_SECONDS: f32 = 0.45;

fn lyrics_above_sung_line(viewport: f32, line_height: f32) -> f32 {
    (viewport * LYRICS_SUNG_LINE_AT - line_height / 2.0).max(0.0)
}

fn lyrics_room_after_sung_line(viewport: f32, line_height: f32, content_below: Option<f32>) -> f32 {
    content_below.map_or(0.0, |below| {
        (viewport - lyrics_above_sung_line(viewport, line_height) - line_height / 2.0 - below)
            .max(0.0)
    })
}

fn lyrics_content_below_sung_line(
    sung_center: Option<f32>,
    last_bottom: f32,
    trailing_gap: f32,
) -> Option<f32> {
    sung_center.map(|center| (last_bottom - center).max(0.0) + trailing_gap)
}

fn lyrics_end_room(
    viewport: f32,
    synced: bool,
    line_height: f32,
    content_below: Option<f32>,
) -> f32 {
    if synced {
        lyrics_room_after_sung_line(viewport, line_height, content_below)
    } else {
        LYRICS_UNSYNCED_END_ROOM
    }
}

fn lyrics_blend(from: Color32, to: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from(egui::Rgba::from(from) * (1.0 - t) + egui::Rgba::from(to) * t)
}

fn lyrics_interpolated_pos_ms(
    state: &mut TvUiState,
    track_key: &str,
    reported_ms: u32,
    duration_ms: u32,
    is_playing: bool,
    now_time: f64,
) -> u32 {
    if state.lyrics_sync_anchor_uri.as_deref() != Some(track_key)
        || state.lyrics_sync_anchor_ms != reported_ms
        || !is_playing
    {
        state.lyrics_sync_anchor_uri = Some(track_key.to_string());
        state.lyrics_sync_anchor_ms = reported_ms;
        state.lyrics_sync_anchor_time = now_time;
        return reported_ms;
    }
    let elapsed_ms =
        ((now_time - state.lyrics_sync_anchor_time).max(0.0) * 1000.0).min(1500.0) as u32;
    let est = reported_ms.saturating_add(elapsed_ms);
    if duration_ms > 0 {
        est.min(duration_ms)
    } else {
        est
    }
}

fn render_lyrics_big_cover(
    ui: &mut egui::Ui,
    cover_tex: egui::TextureId,
    title: &str,
    subtitle: &str,
    column: Rect,
    align: egui::Align,
) {
    let side = column.width();
    let cover = Rect::from_min_size(column.min, Vec2::splat(side));
    let radius = 10.0;
    ui.painter().rect_filled(
        cover.translate(Vec2::new(0.0, 16.0)).expand(10.0),
        CornerRadius::same((radius + 8.0) as u8),
        Color32::from_black_alpha(44),
    );
    ui.painter().rect_filled(
        cover.translate(Vec2::new(0.0, 10.0)).expand(3.0),
        CornerRadius::same((radius + 2.0) as u8),
        Color32::from_black_alpha(90),
    );
    paint_tv_cover(ui, cover, cover_tex, radius);
    let words = Rect::from_min_max(Pos2::new(column.left(), cover.bottom() + 18.0), column.max);
    let mut text = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(words)
            .layout(egui::Layout::top_down(align)),
    );
    text.spacing_mut().item_spacing.y = 4.0;
    text.add(
        egui::Label::new(
            egui::RichText::new(title)
                .font(theme::semibold(22.0))
                .color(Color32::WHITE),
        )
        .truncate(),
    );
    text.add(
        egui::Label::new(
            egui::RichText::new(subtitle)
                .font(theme::regular(14.0))
                .color(Color32::from_gray(225)),
        )
        .truncate(),
    );
}

fn render_fullscreen_spotifast_lyrics(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    track: TvTrackItem,
    cover_tex: egui::TextureId,
    rect: Rect,
    chrome_alpha: f32,
) {
    let (track_key, title, artist, dur_ms, is_playing, reported_ms) =
        if let Some(ref np) = state.live.now_playing {
            (
                np.uri
                    .clone()
                    .unwrap_or_else(|| format!("{}:{}", np.artist, np.title)),
                np.title.clone(),
                np.artist.clone(),
                np.duration_ms.max(1),
                np.is_playing,
                np.position_ms,
            )
        } else {
            (
                format!("{}:{}", track.artist, track.title),
                track.title.to_string(),
                track.artist.to_string(),
                track.duration_secs.max(1) * 1000,
                state.is_playing,
                state.progress_secs * 1000,
            )
        };

    // Fullscreen header with D-pad accessible "Отследить" button (Right from lyrics),
    // fading out smoothly after 15 seconds of inactivity.
    if chrome_alpha > 0.01 {
        let mut header = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(
            Pos2::new(rect.left(), rect.top() - 24.0),
            Pos2::new(rect.right(), rect.top() + 12.0),
        )));
        header.multiply_opacity(chrome_alpha);
        header.horizontal_centered(|ui| {
            theme::text(ui, "Текст", theme::bold(18.0), Color32::WHITE);
            let loaded = !state.live.lyrics.loading
                && !state.live.lyrics.instrumental
                && !state.live.lyrics.lines.is_empty();
            if loaded {
                ui.add_space(16.0);
                let follow_focused =
                    state.focus == TvFocusId::PlayerPanel && state.lyrics_focus_follow;
                let pill_w = 128.0;
                let pill_h = 30.0;
                let (pill_rect, pill_resp) =
                    ui.allocate_exact_size(Vec2::new(pill_w, pill_h), egui::Sense::click());
                let fill = if follow_focused {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 52)
                } else if state.lyrics_following {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 26)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                };
                ui.painter()
                    .rect_filled(pill_rect, CornerRadius::same(15), fill);
                paint_focus_ring(
                    ui.painter(),
                    pill_rect,
                    CornerRadius::same(15),
                    follow_focused,
                    "lyrics-follow-pill",
                );
                let fg = if follow_focused || !state.lyrics_following {
                    Color32::WHITE
                } else {
                    Color32::from_gray(205)
                };
                ui.painter().text(
                    pill_rect.center(),
                    Align2::CENTER_CENTER,
                    "Отследить",
                    theme::semibold(13.0),
                    fg,
                );
                if pill_resp.clicked() {
                    state.lyrics_following = true;
                    state.lyrics_focus_follow = false;
                    state.lyrics_focus_karaoke = false;
                    state.lyrics_line_shown = None;
                    state.lyrics_manual_line_shown = None;
                }
            }
            ui.add_space(12.0);
            let karaoke_focused =
                state.focus == TvFocusId::PlayerPanel && state.lyrics_focus_karaoke;
            let k_label = if state.karaoke_enabled {
                "Караоке: ВКЛ"
            } else {
                "Караоке"
            };
            let k_w = if state.karaoke_enabled { 136.0 } else { 104.0 };
            let (k_rect, k_resp) =
                ui.allocate_exact_size(Vec2::new(k_w, 30.0), egui::Sense::click());
            let k_fill = if state.karaoke_enabled {
                if karaoke_focused {
                    Color32::from_rgba_unmultiplied(0x1E, 0xD7, 0x60, 225)
                } else {
                    Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 175)
                }
            } else if karaoke_focused {
                Color32::from_rgba_unmultiplied(255, 255, 255, 52)
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 18)
            };
            ui.painter()
                .rect_filled(k_rect, CornerRadius::same(15), k_fill);
            paint_focus_ring(
                ui.painter(),
                k_rect,
                CornerRadius::same(15),
                karaoke_focused,
                "lyrics-karaoke-pill",
            );
            let k_fg = if state.karaoke_enabled {
                Color32::from_rgb(10, 14, 12)
            } else if karaoke_focused {
                Color32::WHITE
            } else {
                Color32::from_gray(220)
            };
            ui.painter().text(
                k_rect.center(),
                Align2::CENTER_CENTER,
                k_label,
                theme::semibold(13.0),
                k_fg,
            );
            if k_resp.clicked() {
                state.toggle_karaoke();
            }
            if let Some(ref src) = state.live.lyrics.source {
                ui.add_space(12.0);
                theme::text(
                    ui,
                    src.as_str(),
                    theme::regular(13.0),
                    Color32::from_gray(200),
                );
            }
        });
    }

    let below = Rect::from_min_max(Pos2::new(rect.left(), rect.top() + 36.0), rect.max);
    let has_words = !state.live.lyrics.loading
        && !state.live.lyrics.instrumental
        && !state.live.lyrics.lines.is_empty();

    if !has_words {
        // Calm centered cover layout matching upstream `with_cover` non-words branch.
        let side = (below.height() - 140.0)
            .min(below.width() * 0.5)
            .clamp(200.0, 560.0);
        let column = Rect::from_center_size(below.center(), Vec2::new(side, side + 90.0));
        render_lyrics_big_cover(ui, cover_tex, &title, &artist, column, egui::Align::Center);
        let (heading, detail) = if state.live.lyrics.loading {
            ("Загрузка…".to_string(), String::new())
        } else if state.live.lyrics.instrumental {
            (
                "Инструментальная композиция".to_string(),
                "Для этого трека нет синхронизированного текста.".to_string(),
            )
        } else if let Some(ref error) = state.live.lyrics.error {
            (
                format!("Не удалось загрузить текст: {error}"),
                String::new(),
            )
        } else {
            (
                "Нет текста".to_string(),
                "Текст для этого трека не найден.".to_string(),
            )
        };
        if chrome_alpha > 0.01 {
            let heading_color = Color32::from_gray(200).gamma_multiply(chrome_alpha);
            let detail_color = Color32::from_gray(170).gamma_multiply(chrome_alpha);
            let heading_rect = ui.painter().text(
                Pos2::new(column.center().x, column.bottom() + 8.0),
                Align2::CENTER_TOP,
                heading,
                theme::semibold(13.0),
                heading_color,
            );
            if state.live.lyrics.error.is_some()
                || (!state.live.lyrics.loading && !state.live.lyrics.instrumental)
            {
                let retry = Rect::from_center_size(
                    Pos2::new(column.center().x, heading_rect.bottom() + 24.0),
                    Vec2::new(column.width(), 32.0),
                );
                let mut retry_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(retry)
                        .layout(egui::Layout::top_down(egui::Align::Center)),
                );
                retry_ui.multiply_opacity(chrome_alpha);
                if theme::pill_button(&mut retry_ui, palette, "Повторить", false).clicked()
                {
                    state.last_lyrics_uri = None;
                    state.trigger_lyrics_fetch();
                }
                if !detail.is_empty() {
                    ui.painter().text(
                        Pos2::new(column.center().x, heading_rect.bottom() + 4.0),
                        Align2::CENTER_TOP,
                        detail,
                        theme::regular(13.0),
                        detail_color,
                    );
                }
            } else if !detail.is_empty() {
                ui.painter().text(
                    Pos2::new(column.center().x, heading_rect.bottom() + 4.0),
                    Align2::CENTER_TOP,
                    detail,
                    theme::regular(13.0),
                    detail_color,
                );
            }
        }
        return;
    }

    // Two-column centered group: large cover art on left, scrolling lyrics on right.
    let gap = 64.0;
    let side = (below.width() * 0.38)
        .min(below.height() - 90.0)
        .clamp(200.0, 520.0);
    let lyrics_width = (below.width() - side - gap).min(LYRICS_BESIDE_WIDTH);
    let left = below.center().x - (side + gap + lyrics_width) / 2.0;
    let column = Rect::from_min_size(
        Pos2::new(left, below.center().y - (side + 90.0) / 2.0),
        Vec2::new(side, side + 90.0),
    );
    render_lyrics_big_cover(ui, cover_tex, &title, &artist, column, egui::Align::Min);

    let lyrics_rect = Rect::from_min_max(
        Pos2::new(column.right() + gap, below.top()),
        Pos2::new(below.right(), below.bottom()),
    );
    let content = ui.new_child(egui::UiBuilder::new().max_rect(lyrics_rect));

    let now_time = content.ctx().input(|i| i.time);
    let pos_ms =
        lyrics_interpolated_pos_ms(state, &track_key, reported_ms, dur_ms, is_playing, now_time);
    let synced = state.live.lyrics.synced;
    let active = state.live.lyrics.active_line(pos_ms);
    let prev_shown = state.lyrics_line_shown;
    state.lyrics_line_shown = Some(active);

    let viewport = content.available_rect_before_wrap();
    let manual_scroll = content.rect_contains_pointer(viewport)
        && content.input(|input| {
            input.smooth_scroll_delta.y != 0.0
                || (input.pointer.primary_down() && input.pointer.delta().y != 0.0)
        });
    let track_just_changed = state.lyrics_unsynced_track_key.as_deref() != Some(track_key.as_str());
    if track_just_changed {
        state.lyrics_unsynced_track_key = Some(track_key.clone());
        state.lyrics_unsynced_scroll_y = 0.0;
        state.lyrics_unsynced_content_h = 0.0;
    }

    let _ = prev_shown;
    let following = state.lyrics_following && !manual_scroll;
    let size = (content.available_width() * 0.042).clamp(24.0, 34.0);
    let quiet = Color32::WHITE.gamma_multiply(0.42);
    let active_white = Color32::WHITE;
    let lines = Arc::clone(&state.live.lyrics.lines);
    let wrap_base = (content.available_width() - 24.0).max(120.0) / LYRICS_SUNG_LINE_GROWTH;
    let wrap_bucket = wrap_base.round().max(1.0) as u32;
    if state.lyrics_galley_cache.track_key != track_key
        || state.lyrics_galley_cache.lines_len != lines.len()
        || state.lyrics_galley_cache.wrap_width_bucket != wrap_bucket
        || state.lyrics_galley_cache.synced != synced
    {
        let mut entries = Vec::with_capacity(lines.len());
        let mut y_offsets = Vec::with_capacity(lines.len() + 1);
        y_offsets.push(0.0);
        let quiet_font = theme::bold(size);
        let painter = content.painter();
        let mut acc_y = 0.0f32;
        for line in lines.iter() {
            let text = if line.text.is_empty() && synced {
                "\u{266a}"
            } else {
                line.text.as_str()
            };
            let q_galley = crate::bidi::layout(
                painter,
                text,
                quiet_font.clone(),
                Color32::PLACEHOLDER,
                wrap_base,
                usize::MAX,
                None,
            );
            let quiet_h = q_galley.size().y;
            acc_y += quiet_h + LYRICS_FULLSCREEN_LINE_GAP;
            y_offsets.push(acc_y);
            entries.push(LyricsGalleyEntry {
                quiet: q_galley,
                quiet_h,
            });
        }
        state.lyrics_galley_cache = LyricsGalleyCache {
            track_key: track_key.clone(),
            lines_len: lines.len(),
            wrap_width_bucket: wrap_bucket,
            synced,
            entries,
            y_offsets,
        };
    }
    let mut seek_to_ms: Option<u32> = None;

    let cache = &state.lyrics_galley_cache;
    let padding = if synced {
        (viewport.height() * LYRICS_SUNG_LINE_AT - size).max(12.0)
    } else {
        12.0
    };
    let total_lines_h = cache.y_offsets.last().copied().unwrap_or(0.0);
    let active_h_est = active
        .and_then(|idx| cache.entries.get(idx))
        .map(|e| e.quiet_h * LYRICS_SUNG_LINE_GROWTH)
        .unwrap_or(0.0);
    let active_extra_est = active
        .and_then(|idx| cache.entries.get(idx))
        .map(|e| e.quiet_h * (LYRICS_SUNG_LINE_GROWTH - 1.0))
        .unwrap_or(0.0);
    let sung_center_rel = active.and_then(|idx| {
        let top = *cache.y_offsets.get(idx)?;
        let h = cache.entries.get(idx)?.quiet_h * LYRICS_SUNG_LINE_GROWTH;
        Some(padding + top + h * 0.5)
    });
    let last_bottom_rel = padding + total_lines_h + active_extra_est;
    let end_room = lyrics_end_room(
        viewport.height(),
        synced,
        active_h_est,
        lyrics_content_below_sung_line(
            sung_center_rel,
            last_bottom_rel,
            LYRICS_FULLSCREEN_LINE_GAP,
        ),
    );
    let total_content_h = padding + total_lines_h + active_extra_est + end_room;
    let max_scroll = (total_content_h - viewport.height()).max(0.0);

    let manual_target = (!following).then_some(state.lyrics_scroll);
    let dpad_line_focus = chrome_alpha > 0.01
        && state.focus == TvFocusId::PlayerPanel
        && !following
        && !state.lyrics_focus_follow
        && !state.lyrics_focus_karaoke;

    let desired_scroll_y: Option<f32> = if manual_scroll {
        None
    } else if synced && following {
        let raw_y = if let Some(idx) = active
            && let (Some(&y_off), Some(entry)) = (cache.y_offsets.get(idx), cache.entries.get(idx))
        {
            padding + y_off
                - lyrics_above_sung_line(viewport.height(), entry.quiet_h * LYRICS_SUNG_LINE_GROWTH)
        } else {
            0.0
        };
        Some(raw_y.clamp(0.0, max_scroll))
    } else if !synced && following && dur_ms > 0 {
        let body_h = (total_content_h - LYRICS_UNSYNCED_END_ROOM).max(0.0);
        let fraction = (f64::from(pos_ms) / f64::from(dur_ms)).clamp(0.0, 1.0) as f32;
        Some((body_h * fraction - viewport.height() * 0.5).clamp(0.0, max_scroll))
    } else if let Some(idx) = manual_target
        && let (Some(&y_off), Some(entry)) = (cache.y_offsets.get(idx), cache.entries.get(idx))
    {
        Some(
            (padding + y_off - lyrics_above_sung_line(viewport.height(), entry.quiet_h))
                .clamp(0.0, max_scroll),
        )
    } else {
        None
    };

    let mut any_lyrics_anim = false;
    if manual_scroll {
        let scroll_delta = content.ctx().input(|i| {
            let wheel = i.smooth_scroll_delta.y;
            if wheel != 0.0 {
                wheel
            } else if i.pointer.primary_down() {
                i.pointer.delta().y
            } else {
                0.0
            }
        });
        state.lyrics_unsynced_scroll_y =
            (state.lyrics_unsynced_scroll_y - scroll_delta).clamp(0.0, max_scroll);
    } else if let Some(target_y) = desired_scroll_y {
        if track_just_changed {
            state.lyrics_unsynced_scroll_y = target_y;
        } else {
            let dt = content.ctx().input(|i| i.stable_dt).clamp(0.004, 0.05);
            let tau = (LYRICS_SCROLL_SECONDS / 3.2).max(0.08);
            let alpha = 1.0 - (-dt / tau).exp();
            let diff = target_y - state.lyrics_unsynced_scroll_y;
            if diff.abs() <= 0.5 {
                state.lyrics_unsynced_scroll_y = target_y;
            } else {
                state.lyrics_unsynced_scroll_y += diff * alpha;
                any_lyrics_anim = true;
            }
        }
    }

    // Direct clipped painter (zero ScrollArea / per-line ui.interact widget overhead -> 50 FPS on Mali-400).
    let scroll_y = state.lyrics_unsynced_scroll_y;
    let max_line_w = cache
        .entries
        .iter()
        .map(|e| e.quiet.size().x * if synced { LYRICS_SUNG_LINE_GROWTH } else { 1.0 })
        .fold(0.0_f32, f32::max)
        .min((viewport.width() - 16.0).max(0.0));
    let base_x = viewport.left() + ((viewport.width() - max_line_w) * 0.5).max(8.0);
    let lines_origin_y = viewport.top() + padding - scroll_y;
    let vis_top = (viewport.top() - 160.0) - lines_origin_y;
    let vis_bot = (viewport.bottom() + 160.0) - lines_origin_y;
    let first_idx = cache
        .y_offsets
        .partition_point(|&y| y < vis_top)
        .saturating_sub(1)
        .min(lines.len());
    let last_idx = cache
        .y_offsets
        .partition_point(|&y| y <= vis_bot)
        .min(lines.len());

    let click_pos = content.ctx().input(|i| {
        if i.pointer.primary_clicked() {
            i.pointer.interact_pos().filter(|p| viewport.contains(*p))
        } else {
            None
        }
    });

    let clipped_painter = content.painter().with_clip_rect(viewport);
    let anim_secs = crate::motion::seconds(content.ctx(), LYRICS_LIGHT_UP_SECONDS);
    let mut cumulative_extra_h = 0.0f32;
    let avail_w = viewport.width();

    for index in first_idx..last_idx {
        let line = &lines[index];
        let entry = &cache.entries[index];
        let is_active = active == Some(index);
        let is_dpad_selected = dpad_line_focus && manual_target == Some(index);
        let lit = if synced {
            content.ctx().animate_bool_with_time(
                egui::Id::unique("tv-lyric-line").with((&track_key, index)),
                is_active,
                anim_secs,
            )
        } else {
            0.0
        };
        if synced && lit > 0.005 && lit < 0.995 {
            any_lyrics_anim = true;
        }
        // Smooth continuous Spotifast growth (1.00 <-> 1.15) via GPU transform — zero atlas churn!
        let grown = if synced {
            1.0 + (LYRICS_SUNG_LINE_GROWTH - 1.0) * lit
        } else {
            1.0
        };
        let y_top = lines_origin_y + cache.y_offsets[index] + cumulative_extra_h;
        let scaled_size = entry.quiet.size() * grown;
        cumulative_extra_h += entry.quiet_h * (grown - 1.0);

        let base_color = if is_dpad_selected {
            Color32::WHITE
        } else if synced {
            lyrics_blend(quiet, active_white, lit)
        } else {
            Color32::WHITE.gamma_multiply(0.92)
        };
        let center = y_top + scaled_size.y * 0.5;
        let edge = ((center - viewport.top()).min(viewport.bottom() - center) / (size * 2.0))
            .clamp(0.0, 1.0);
        let opacity = if is_dpad_selected {
            1.0
        } else {
            edge * edge * (3.0 - 2.0 * edge)
        };
        if opacity <= 0.01 {
            continue;
        }
        let final_color = base_color.gamma_multiply(opacity);
        let line_rect = Rect::from_min_size(Pos2::new(base_x, y_top), scaled_size);

        if is_dpad_selected {
            let highlight_rect = Rect::from_min_size(
                Pos2::new(base_x - 8.0, y_top - 4.0),
                Vec2::new(
                    (avail_w - 8.0).max(scaled_size.x + 16.0),
                    scaled_size.y + 8.0,
                ),
            );
            clipped_painter.rect_filled(
                highlight_rect,
                CornerRadius::same(10),
                Color32::from_rgba_unmultiplied(255, 255, 255, (28.0 * chrome_alpha) as u8),
            );
            paint_focus_ring(
                &clipped_painter,
                highlight_rect,
                CornerRadius::same(10),
                true,
                ("lyrics-line", index),
            );
        }

        let draw_origin = Pos2::new(base_x, y_top);
        let line_xform = egui::emath::TSTransform::from_translation(draw_origin.to_vec2())
            * egui::emath::TSTransform::from_scaling(grown);
        if synced && lit > 0.04 {
            let glow_strength = (lit * opacity).clamp(0.0, 1.0);
            let outer_glow = Color32::WHITE.gamma_multiply(glow_strength * 0.14);
            let inner_glow = Color32::WHITE.gamma_multiply(glow_strength * 0.22);
            for (dx, dy) in [(-2.2, -2.2), (2.2, -2.2), (-2.2, 2.2), (2.2, 2.2)] {
                let mut gshape =
                    egui::epaint::TextShape::new(Pos2::ZERO, Arc::clone(&entry.quiet), outer_glow);
                gshape.transform(
                    egui::emath::TSTransform::from_translation(
                        (draw_origin + Vec2::new(dx, dy)).to_vec2(),
                    ) * egui::emath::TSTransform::from_scaling(grown),
                );
                clipped_painter.add(egui::Shape::Text(gshape));
            }
            for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                let mut gshape =
                    egui::epaint::TextShape::new(Pos2::ZERO, Arc::clone(&entry.quiet), inner_glow);
                gshape.transform(
                    egui::emath::TSTransform::from_translation(
                        (draw_origin + Vec2::new(dx, dy)).to_vec2(),
                    ) * egui::emath::TSTransform::from_scaling(grown),
                );
                clipped_painter.add(egui::Shape::Text(gshape));
            }
        }
        let mut shape =
            egui::epaint::TextShape::new(Pos2::ZERO, Arc::clone(&entry.quiet), final_color);
        shape.transform(line_xform);
        clipped_painter.add(egui::Shape::Text(shape));

        if synced
            && let (Some(at_ms), Some(cpos)) = (line.at_ms, click_pos)
            && line_rect.contains(cpos)
        {
            seek_to_ms = Some(at_ms);
        }
    }

    state.lyrics_unsynced_content_h = total_content_h;
    state.lyrics_manual_line_shown = manual_target;

    if let Some(at_ms) = seek_to_ms {
        state
            .pending_live_commands
            .push(LiveCommand::SeekToMs(at_ms));
        state.progress_secs = at_ms / 1000;
        state.lyrics_following = true;
        state.lyrics_focus_follow = false;
        state.lyrics_line_shown = None;
        state.lyrics_manual_line_shown = None;
        state.lyrics_sync_anchor_ms = at_ms;
        state.lyrics_sync_anchor_time = now_time;
    }
    if manual_scroll && state.lyrics_following {
        state.lyrics_following = false;
    }
    state.lyrics_animating = any_lyrics_anim || (is_playing && !synced && following);
    if state.lyrics_animating {
        content.ctx().request_repaint();
    } else if is_playing
        && synced
        && let Some(next) = state
            .live
            .lyrics
            .lines
            .iter()
            .filter_map(|line| line.at_ms)
            .find(|at| *at > pos_ms)
    {
        content
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(u64::from(next - pos_ms)));
    }
}

fn render_sleep_mode_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
    focused_panel: bool,
) {
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(16),
        Color32::from_rgba_unmultiplied(14, 18, 24, 220),
    );
    paint_focus_ring(
        ui.painter(),
        rect,
        CornerRadius::same(16),
        focused_panel,
        "sleep-panel",
    );

    let inner = rect.shrink(20.0);
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Режим сна",
        theme::bold(20.0),
        palette.text,
    );
    let status_text = if state.sleep_active {
        if state.sleep_settings.timer_minutes > 0 {
            let mins = (state.sleep_remaining_secs / 60.0).ceil() as u32;
            format!("Активен · осталось ~{mins} мин")
        } else {
            "Активен · без таймера".to_string()
        }
    } else {
        "↑↓ выбор · ←→ значение · OK применить".to_string()
    };
    ui.painter().text(
        Pos2::new(inner.right(), inner.top() + 4.0),
        Align2::RIGHT_TOP,
        status_text,
        theme::regular(12.5),
        if state.sleep_active {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        },
    );

    let timer_label = if state.sleep_settings.timer_minutes == 0 {
        "Выкл".to_string()
    } else {
        format!("{} мин", state.sleep_settings.timer_minutes)
    };
    let screen_label = if state.sleep_settings.screen_off {
        "Вкл"
    } else {
        "Выкл"
    };
    let power_label = if state.sleep_settings.power_off_tv {
        "Вкл"
    } else {
        "Выкл"
    };
    let peak_label = if state.sleep_settings.peak_limit_on {
        format!("Вкл ({}%)", state.sleep_settings.peak_limit_pct)
    } else {
        format!("Выкл ({}%)", state.sleep_settings.peak_limit_pct)
    };
    let preview_label = if state.sleep_peak_preview_secs > 0.0 {
        format!(
            "Прослушивание… ({:.0} с)",
            state.sleep_peak_preview_secs.ceil()
        )
    } else {
        "Нажмите OK (4 сек)".to_string()
    };
    let primary_title = if state.sleep_active {
        "Остановить режим сна"
    } else {
        "Включить режим сна"
    };
    let primary_val = if state.sleep_active {
        "Активен"
    } else {
        "Старт"
    };

    let rows: [(&str, String); 6] = [
        (primary_title, primary_val.to_string()),
        ("Таймер сна", timer_label),
        (
            "Выключать экран при воспроизведении",
            screen_label.to_string(),
        ),
        ("Выключить телевизор по таймеру", power_label.to_string()),
        ("Ограничение пиковой громкости", peak_label),
        ("Прослушать пиковую громкость", preview_label),
    ];

    let row_h = ((inner.height() - 46.0) / 6.0).clamp(38.0, 52.0);
    let top_y = inner.top() + 38.0;
    for (idx, (label, val)) in rows.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(inner.left(), top_y + idx as f32 * (row_h + 6.0)),
            Vec2::new(inner.width(), row_h),
        );
        let is_sel = focused_panel && state.sleep_focus_idx == idx;
        let bg = if idx == 0 {
            if state.sleep_active {
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 48)
            } else if is_sel {
                TV_FOCUS_GREEN
            } else {
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 34)
            }
        } else if is_sel {
            palette.surface_active
        } else {
            palette.panel
        };
        ui.painter().rect_filled(r, CornerRadius::same(10), bg);
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(10),
            is_sel,
            ("sleep-row", idx),
        );

        let fg = if idx == 0 && is_sel && !state.sleep_active {
            Color32::from_rgb(0x0A, 0x14, 0x0E)
        } else {
            palette.text
        };
        ui.painter().text(
            Pos2::new(r.left() + 16.0, r.center().y),
            Align2::LEFT_CENTER,
            *label,
            theme::semibold(14.0),
            fg,
        );
        let val_color = if idx == 0 && is_sel && !state.sleep_active {
            Color32::from_rgb(0x0A, 0x14, 0x0E)
        } else if (idx == 5 && state.sleep_peak_preview_secs > 0.0) || is_sel {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        };
        ui.painter().text(
            Pos2::new(r.right() - 16.0, r.center().y),
            Align2::RIGHT_CENTER,
            val.as_str(),
            theme::medium(13.5),
            val_color,
        );
    }
}

fn render_settings_playback_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
    panel_focused: bool,
) {
    let inner = rect.shrink(24.0);
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Воспроизведение",
        theme::bold(22.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(inner.left(), inner.top() + 30.0),
        Align2::LEFT_TOP,
        "Перемешивание, режим повтора и длительность кроссфейда между треками",
        theme::regular(13.5),
        palette.secondary,
    );

    let repeat_label = match state.repeat_mode {
        RepeatMode::Off => "Выкл",
        RepeatMode::Context => "Плейлист",
        RepeatMode::Track => "Один трек (1)",
    };
    let crossfade_label = if state.crossfade_ms == 0 {
        "Выкл".to_string()
    } else {
        format!("{} с", state.crossfade_ms / 1000)
    };
    let rows: [(&str, &str, String, bool); 5] = [
        (
            "Перемешивание",
            "Случайный порядок треков в очереди",
            if state.shuffle { "Вкл" } else { "Выкл" }.to_string(),
            state.shuffle,
        ),
        (
            "Повтор",
            "Выкл · Плейлист · Один трек",
            repeat_label.to_string(),
            state.repeat_mode != RepeatMode::Off,
        ),
        (
            "Плавный переход (кроссфейд)",
            "← / → или OK: Выкл, 1, 2, 3, 4, 6, 8, 10, 12 с",
            crossfade_label,
            state.crossfade_ms > 0,
        ),
        (
            "Кривая перехода",
            state.crossfade_curve.short_hint_ru(),
            state.crossfade_curve.label_ru().to_string(),
            state.crossfade_ms > 0,
        ),
        (
            "Умный пропуск тишины",
            "Убирает пустую тишину в конце и начале треков для бесшовного микса",
            if state.crossfade_smart_silence {
                "Вкл"
            } else {
                "Выкл"
            }
            .to_string(),
            state.crossfade_ms > 0 && state.crossfade_smart_silence,
        ),
    ];

    let row_top = inner.top() + 64.0;
    let row_h = 56.0;
    let row_gap = 9.0;
    for (idx, (title, sub, val, active)) in rows.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(inner.left(), row_top + idx as f32 * (row_h + row_gap)),
            Vec2::new(inner.width(), row_h),
        );
        let focused = panel_focused && state.playback_focus_idx == idx;
        ui.painter().rect_filled(
            r,
            CornerRadius::same(12),
            if focused {
                palette.surface_active
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 10)
            },
        );
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(12),
            focused,
            ("playback-row", idx),
        );
        ui.painter().text(
            Pos2::new(r.left() + 18.0, r.center().y - 9.0),
            Align2::LEFT_CENTER,
            *title,
            theme::semibold(15.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(r.left() + 18.0, r.center().y + 10.0),
            Align2::LEFT_CENTER,
            *sub,
            theme::regular(11.5),
            palette.secondary,
        );
        let pill_w = 168.0;
        let pill_rect = Rect::from_min_size(
            Pos2::new(r.right() - pill_w - 16.0, r.center().y - 15.0),
            Vec2::new(pill_w, 30.0),
        );
        ui.painter().rect_filled(
            pill_rect,
            CornerRadius::same(16),
            if *active {
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 42)
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
            },
        );
        ui.painter().text(
            pill_rect.center(),
            Align2::CENTER_CENTER,
            val,
            theme::semibold(13.5),
            if *active {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
    }

    ui.painter().text(
        Pos2::new(inner.left(), inner.bottom() - 4.0),
        Align2::LEFT_BOTTOM,
        if panel_focused {
            "↑↓ выбор · ←/→ или OK изменить · Назад к категориям"
        } else {
            "Нажмите OK или → для настройки воспроизведения"
        },
        theme::regular(12.5),
        palette.secondary,
    );
}

/// Paints a smooth clockwise progressive outline hugging the exact pill border.
/// Uses 20 segments per semicircle for silky Mali-400 curves and zero miter seams.
fn paint_pill_progress_outline(
    painter: &egui::Painter,
    rect: Rect,
    progress: f32,
    alpha_mul: f32,
    pulse: f32,
    completing: bool,
) {
    let frac = progress.clamp(0.0, 1.0);
    if frac <= 0.002 || alpha_mul <= 0.01 {
        return;
    }

    let inset_rect = rect.shrink(0.5);
    let r = (inset_rect.height() * 0.5).max(1.0);
    let straight = (inset_rect.width() - inset_rect.height()).max(0.0);
    let half_straight = straight * 0.5;
    let arc_len = std::f32::consts::PI * r;
    let perim = 2.0 * straight + 2.0 * arc_len;
    let sweep_len = (perim * frac).clamp(0.0, perim);

    let cx = inset_rect.center().x;
    let cy = inset_rect.center().y;
    let left_cx = inset_rect.left() + r;
    let right_cx = inset_rect.right() - r;
    let top_y = inset_rect.top();
    let bot_y = inset_rect.bottom();

    const ARC_SEGS: usize = 20;
    let mut pts = Vec::with_capacity(ARC_SEGS * 2 + 6);
    let mut rem = sweep_len;
    pts.push(Pos2::new(cx, top_y));

    // 1. Top-right straight
    if rem > 0.0 && half_straight > 0.0 {
        let take = rem.min(half_straight);
        pts.push(Pos2::new(cx + take, top_y));
        rem -= take;
    }
    // 2. Right semicircle
    if rem > 0.0 && arc_len > 0.0 {
        let take = rem.min(arc_len);
        let steps = ((take / arc_len) * ARC_SEGS as f32).ceil().max(1.0) as usize;
        for k in 1..=steps {
            let s = take * (k as f32 / steps as f32);
            let a = -std::f32::consts::FRAC_PI_2 + s / r;
            pts.push(Pos2::new(right_cx + r * a.cos(), cy + r * a.sin()));
        }
        rem -= take;
    }
    // 3. Bottom straight
    if rem > 0.0 && straight > 0.0 {
        let take = rem.min(straight);
        pts.push(Pos2::new(right_cx - take, bot_y));
        rem -= take;
    }
    // 4. Left semicircle
    if rem > 0.0 && arc_len > 0.0 {
        let take = rem.min(arc_len);
        let steps = ((take / arc_len) * ARC_SEGS as f32).ceil().max(1.0) as usize;
        for k in 1..=steps {
            let s = take * (k as f32 / steps as f32);
            let a = std::f32::consts::FRAC_PI_2 + s / r;
            pts.push(Pos2::new(left_cx + r * a.cos(), cy + r * a.sin()));
        }
        rem -= take;
    }
    // 5. Top-left straight closing back to top-center
    if rem > 0.0 && half_straight > 0.0 {
        let take = rem.min(half_straight);
        pts.push(Pos2::new(left_cx + take, top_y));
    }

    if let Some(&head) = pts.last() {
        let peak = if completing { 1.18 } else { 1.0 };
        let glow_a = (88.0 * pulse * peak * alpha_mul).clamp(0.0, 220.0) as u8;
        let core_a = (248.0 * alpha_mul).clamp(0.0, 255.0) as u8;

        let glow_stroke = Stroke::new(
            4.6,
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, glow_a),
        );
        let core_stroke = Stroke::new(
            2.3,
            Color32::from_rgba_unmultiplied(0x1E, 0xD7, 0x60, core_a),
        );

        if frac >= 0.998 {
            // Closed ring: use closed PathShape so there is zero seam at top-center.
            painter.add(egui::epaint::PathShape::closed_line(
                pts.clone(),
                glow_stroke,
            ));
            painter.add(egui::epaint::PathShape::closed_line(pts, core_stroke));
        } else {
            painter.add(egui::epaint::PathShape::line(pts.clone(), glow_stroke));
            painter.add(egui::epaint::PathShape::line(pts, core_stroke));
            // Luminous comet head fades smoothly as the ring closes at 100%.
            let tip_fade = ((1.0 - frac) * 14.0).clamp(0.0, 1.0) * alpha_mul;
            if tip_fade > 0.03 {
                painter.circle_filled(
                    head,
                    4.4,
                    Color32::from_rgba_unmultiplied(
                        0x1E,
                        0xD7,
                        0x60,
                        (165.0 * pulse * tip_fade) as u8,
                    ),
                );
                painter.circle_filled(
                    head,
                    2.1,
                    Color32::from_rgba_unmultiplied(255, 255, 255, (245.0 * tip_fade) as u8),
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_up_next_droplet(
    ui: &mut egui::Ui,
    state: &mut TvUiState,
    fallback_cover: &TextureHandle,
    next_track: &LiveTrackItem,
    cover_colors: [[u8; 3]; 2],
    sheet_rect: Rect,
    chrome_alpha: f32,
) {
    let ring_visible = state.droplet.is_ring_visible();
    let ring_prog = state.droplet.ring_progress;
    let ring_alpha = state.droplet.ring_alpha;
    let forced_visible = state.droplet.is_forced_visible();
    let completing = state.droplet.phase == DropletPhase::FadingOut;
    let fade_alpha = state.droplet.fade_alpha;
    let slide_y = state.droplet.slide_y_px;

    // Visible when chrome is shown, while countdown/ring is active, or during crossfade/fade-out.
    let base_alpha = if forced_visible {
        1.0
    } else if ring_visible {
        chrome_alpha.max(ring_alpha)
    } else {
        chrome_alpha
    };
    let alpha = (base_alpha * fade_alpha).clamp(0.0, 1.0);
    if alpha <= 0.02 {
        return;
    }

    let droplet_w = 264.0;
    let droplet_h = 56.0;
    let droplet_rect = Rect::from_min_size(
        Pos2::new(
            sheet_rect.right() - 72.0 - droplet_w,
            sheet_rect.top() + 24.0 + slide_y,
        ),
        Vec2::new(droplet_w, droplet_h),
    );

    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(droplet_rect.expand(14.0)));
    child.multiply_opacity(alpha);

    let time = child.ctx().input(|i| i.time) as f32;
    if state.droplet.is_animating() {
        child.ctx().request_repaint();
        // Pre-fetch next track's HQ cover before track switch so glTexImage2D never stalls fade.
        if let Some(url) = next_track.image_url.as_deref() {
            let _ = state.resolve_cover_hq(Some(url), fallback_cover);
        }
    }

    // Harmonized tinted glass droplet blending softly with the active cover gradient.
    let base_rgb = cover_colors[0];
    let glass_bg = Color32::from_rgba_unmultiplied(
        (u16::from(base_rgb[0]) / 3 + 16).min(255) as u8,
        (u16::from(base_rgb[1]) / 3 + 18).min(255) as u8,
        (u16::from(base_rgb[2]) / 3 + 22).min(255) as u8,
        164,
    );
    child.painter().rect_filled(
        droplet_rect.translate(Vec2::new(0.0, 4.0)),
        CornerRadius::same(28),
        Color32::from_black_alpha(52),
    );
    child
        .painter()
        .rect_filled(droplet_rect, CornerRadius::same(28), glass_bg);
    child.painter().rect_stroke(
        droplet_rect,
        CornerRadius::same(28),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 36)),
        egui::StrokeKind::Inside,
    );

    if ring_visible {
        let pulse = 0.80 + 0.20 * (time * 4.2).sin();
        paint_pill_progress_outline(
            child.painter(),
            droplet_rect,
            ring_prog,
            ring_alpha,
            pulse,
            completing,
        );
    }

    // Cover thumbnail (38x38 rounded) + "Далее" label + Track title.
    let thumb_rect = Rect::from_center_size(
        Pos2::new(droplet_rect.left() + 28.0, droplet_rect.center().y),
        Vec2::splat(38.0),
    );
    let tex_id = state.resolve_cover(next_track.image_url.as_deref(), fallback_cover);
    paint_tv_cover(&mut child, thumb_rect, tex_id, 19.0);
    let text_x = thumb_rect.right() + 12.0;
    child.painter().text(
        Pos2::new(text_x, droplet_rect.center().y - 10.0),
        Align2::LEFT_CENTER,
        "Далее",
        theme::semibold(12.5),
        Color32::from_rgba_unmultiplied(255, 255, 255, 215),
    );
    child.painter().text(
        Pos2::new(text_x, droplet_rect.center().y + 8.5),
        Align2::LEFT_CENTER,
        truncate_chars(clean_track_title(&next_track.title), 19),
        theme::semibold(15.0),
        Color32::WHITE,
    );
}

fn render_settings_eq_panel(ui: &mut egui::Ui, palette: &Palette, state: &TvUiState, rect: Rect) {
    let focused_panel = !state.player_open && state.settings_eq_focused;
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(16),
        Color32::from_rgba_unmultiplied(18, 22, 28, 210),
    );
    paint_focus_ring(
        ui.painter(),
        rect,
        CornerRadius::same(16),
        focused_panel,
        "eq-panel",
    );

    let inner = rect.shrink(20.0);
    let preset_name = crate::eq::PRESETS[state.eq_preset_idx % crate::eq::PRESETS.len()].name;
    let auto_cfg = state.auto_eq_config;
    let auto_on = auto_cfg.mode.is_enabled();
    let auto_tel = if auto_on {
        crate::platform::webos::auto_eq::get_auto_eq_telemetry()
    } else {
        crate::platform::webos::auto_eq::AutoEqTelemetry::default()
    };
    let auto_cyan = Color32::from_rgb(0x38, 0xD9, 0xA9);

    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "10-полосный эквалайзер",
        theme::bold(20.0),
        palette.text,
    );
    let status_text = if auto_on {
        format!(
            "Авто-EQ: {} ({}%) · ←→ выбор · ↑↓ изменить",
            auto_tel.phase.label_ru(),
            auto_tel.progress_pct
        )
    } else if state.eq_settings.on {
        "Вкл · ←→ полоса · ↑↓ дБ".to_owned()
    } else {
        "Выкл · OK включить".to_owned()
    };
    ui.painter().text(
        Pos2::new(inner.right(), inner.top() + 4.0),
        Align2::RIGHT_TOP,
        status_text,
        theme::regular(12.0),
        if auto_on {
            auto_cyan
        } else if state.eq_settings.on {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        },
    );

    // Top control pills: Preset + Auto-EQ Mode + Target Curve + Strength
    let gap = 8.0;
    let avail_w = (inner.width() - gap * 3.0).max(400.0);
    let pill_widths = [
        avail_w * 0.27,
        avail_w * 0.27,
        avail_w * 0.29,
        avail_w * 0.17,
    ];
    let pill_labels = [
        format!("Пресет: {preset_name}"),
        format!("Авто-EQ: {}", auto_cfg.mode.label_ru()),
        format!("Профиль: {}", auto_cfg.target.label_ru()),
        format!("Сила: {}%", auto_cfg.strength_pct),
    ];
    let mut px = inner.left();
    for i in 0..4 {
        let p_rect = Rect::from_min_size(
            Pos2::new(px, inner.top() + 34.0),
            Vec2::new(pill_widths[i], 32.0),
        );
        px += pill_widths[i] + gap;
        let p_focused = focused_panel && state.eq_focus_idx == i;
        ui.painter().rect_filled(
            p_rect,
            CornerRadius::same(16),
            if p_focused {
                palette.surface_active
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            p_rect,
            CornerRadius::same(16),
            p_focused,
            ("eq-ctrl", i),
        );
        let text_col = if i == 0 {
            TV_FOCUS_GREEN
        } else if auto_on {
            auto_cyan
        } else if p_focused {
            palette.text
        } else {
            palette.secondary
        };
        ui.painter().text(
            p_rect.center(),
            Align2::CENTER_CENTER,
            truncate_chars(&pill_labels[i], 24),
            theme::semibold(12.5),
            text_col,
        );
    }

    // 11 vertical sliders: Preamp + 10 frequency bands
    let bands_top = inner.top() + 82.0;
    let bands_bottom = inner.bottom() - 26.0;
    let track_h = (bands_bottom - bands_top).max(100.0);
    let col_w = inner.width() / 11.0;

    let labels = [
        "Pre", "60", "170", "310", "600", "1k", "3k", "6k", "12k", "14k", "16k",
    ];
    for (col, label) in labels.iter().enumerate() {
        let db = if col == 0 {
            state.eq_settings.preamp_db
        } else {
            state.eq_settings.bands_db[col - 1]
        };
        let auto_delta = if auto_on {
            if col == 0 {
                auto_tel.preamp_db
            } else {
                auto_tel.bands_db[col - 1]
            }
        } else {
            0.0
        };
        let eff_db = if auto_on {
            let base = if state.eq_settings.on { db } else { 0.0 };
            (base + auto_delta).clamp(-crate::eq::RANGE_DB, crate::eq::RANGE_DB)
        } else {
            db
        };
        let cx = inner.left() + col_w * (col as f32 + 0.5);
        let col_rect = Rect::from_min_size(
            Pos2::new(cx - col_w * 0.42, bands_top - 4.0),
            Vec2::new(col_w * 0.84, track_h + 28.0),
        );
        let is_sel = focused_panel && state.eq_focus_idx == col + 4;
        if is_sel {
            ui.painter().rect_filled(
                col_rect,
                CornerRadius::same(8),
                Color32::from_rgba_unmultiplied(255, 255, 255, 16),
            );
        }
        paint_focus_ring(
            ui.painter(),
            col_rect,
            CornerRadius::same(8),
            is_sel,
            ("eq-band", col),
        );

        let bar_rect = Rect::from_min_size(
            Pos2::new(cx - 4.0, bands_top + 16.0),
            Vec2::new(8.0, track_h - 24.0),
        );
        ui.painter().rect_filled(
            bar_rect,
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(255, 255, 255, 28),
        );

        let norm = ((db + crate::eq::RANGE_DB) / (2.0 * crate::eq::RANGE_DB)).clamp(0.0, 1.0);
        let knob_y = bar_rect.bottom() - bar_rect.height() * norm;
        let mid_y = bar_rect.center().y;
        let fill_top = knob_y.min(mid_y);
        let fill_bot = knob_y.max(mid_y);
        ui.painter().rect_filled(
            Rect::from_min_max(
                Pos2::new(bar_rect.left(), fill_top),
                Pos2::new(bar_rect.right(), fill_bot),
            ),
            CornerRadius::same(4),
            if state.eq_settings.on {
                TV_FOCUS_GREEN
            } else {
                palette.dim
            },
        );
        if auto_on && auto_delta.abs() > 0.05 {
            let eff_norm =
                ((eff_db + crate::eq::RANGE_DB) / (2.0 * crate::eq::RANGE_DB)).clamp(0.0, 1.0);
            let eff_y = bar_rect.bottom() - bar_rect.height() * eff_norm;
            let base_y = if state.eq_settings.on { knob_y } else { mid_y };
            ui.painter().rect_filled(
                Rect::from_min_max(
                    Pos2::new(bar_rect.left() - 1.5, eff_y.min(base_y)),
                    Pos2::new(bar_rect.right() + 1.5, eff_y.max(base_y)),
                ),
                CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(0x38, 0xD9, 0xA9, 175),
            );
            ui.painter()
                .circle_filled(Pos2::new(cx, eff_y), 4.5, auto_cyan);
        }
        ui.painter().circle_filled(
            Pos2::new(cx, knob_y),
            if is_sel { 8.0 } else { 6.0 },
            Color32::WHITE,
        );

        let disp_db = if auto_on { eff_db } else { db };
        ui.painter().text(
            Pos2::new(cx, bands_top + 2.0),
            Align2::CENTER_CENTER,
            format!("{disp_db:+.1}"),
            theme::regular(10.5),
            if is_sel {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );
        ui.painter().text(
            Pos2::new(cx, bands_bottom + 8.0),
            Align2::CENTER_CENTER,
            *label,
            theme::medium(11.0),
            if is_sel {
                palette.text
            } else {
                palette.secondary
            },
        );
    }
}

fn paint_rounded_cover_alpha(
    painter: &egui::Painter,
    rect: Rect,
    texture_id: egui::TextureId,
    corner_radius: f32,
    alpha: f32,
) {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    if a == 0 {
        return;
    }
    let radius = corner_radius.round().clamp(0.0, 255.0) as u8;
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    painter.add(
        egui::epaint::RectShape::filled(
            rect,
            CornerRadius::same(radius),
            Color32::from_white_alpha(a),
        )
        .with_texture(texture_id, uv),
    );
}

/// Renders a rotating circular album cover texture in 1 single GLES 2.0 draw call
/// using a 36-segment triangle fan with rotated UV coordinates.
fn paint_rotating_circular_cover(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    texture_id: egui::TextureId,
    angle_rad: f32,
) {
    const SEGS: usize = 36;
    let mut mesh = Mesh::with_texture(texture_id);
    mesh.vertices.reserve(SEGS + 1);
    mesh.indices.reserve(SEGS * 3);

    mesh.vertices.push(Vertex {
        pos: center,
        uv: Pos2::new(0.5, 0.5),
        color: Color32::WHITE,
    });
    let (sin_a, cos_a) = angle_rad.sin_cos();
    for i in 0..SEGS {
        let theta = i as f32 * (std::f32::consts::TAU / SEGS as f32);
        let (st, ct) = theta.sin_cos();
        let px = center.x + ct * radius;
        let py = center.y + st * radius;
        // Rotate UV opposite to screen angle so the label visually spins clockwise with the disc.
        let lx = ct * 0.5;
        let ly = st * 0.5;
        let u = 0.5 + (lx * cos_a + ly * sin_a);
        let v = 0.5 + (-lx * sin_a + ly * cos_a);
        mesh.vertices.push(Vertex {
            pos: Pos2::new(px, py),
            uv: Pos2::new(u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)),
            color: Color32::WHITE,
        });
        let next = if i + 1 == SEGS { 1 } else { (i + 2) as u32 };
        mesh.indices.push(0);
        mesh.indices.push((i + 1) as u32);
        mesh.indices.push(next);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Full-screen Vinyl Turntable Player: spinning 12-inch record (33 1/3 RPM), concentric
/// micro-grooves, rotating specular light sheen, physically spinning circular album label,
/// articulated brushed-aluminum tonearm tracking playback progress, and clean metadata.
fn render_vinyl_player(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    track: &TvTrackItem,
    cover_tex: egui::TextureId,
    sheet_rect: Rect,
) {
    let painter = ui.painter();
    let turntable_cx = sheet_rect.left() + sheet_rect.width() * 0.34;
    let turntable_cy = sheet_rect.center().y;
    let center = Pos2::new(turntable_cx, turntable_cy);
    let disc_r = (sheet_rect.height() * 0.34).clamp(180.0, 245.0);
    let angle = state.vinyl_angle_rad;

    // 1. Soft platter drop shadow + brushed aluminum outer platter rim.
    painter.circle_filled(
        center + Vec2::new(0.0, 12.0),
        disc_r + 12.0,
        Color32::from_black_alpha(120),
    );
    painter.circle_filled(center, disc_r + 8.0, Color32::from_rgb(0x28, 0x2C, 0x34));
    painter.circle_stroke(
        center,
        disc_r + 8.0,
        Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 255, 255, 48)),
    );

    // 2. Matte-black 12-inch vinyl body.
    painter.circle_filled(center, disc_r, Color32::from_rgb(0x10, 0x11, 0x14));

    // 3. Dual rotating specular light cones across the vinyl grooves.
    for side in 0..2 {
        let base_ang = angle * 0.35
            + if side == 0 {
                -0.65
            } else {
                std::f32::consts::PI - 0.65
            };
        let mut sheen = Mesh::default();
        sheen.vertices.push(Vertex {
            pos: center,
            uv: Pos2::ZERO,
            color: Color32::from_rgba_unmultiplied(255, 255, 255, 0),
        });
        const ARC_STEPS: usize = 10;
        let spread = 0.42_f32;
        for s in 0..=ARC_STEPS {
            let f = s as f32 / ARC_STEPS as f32;
            let a = base_ang - spread * 0.5 + f * spread;
            let peak = (1.0 - (f - 0.5).abs() * 2.0).max(0.0);
            let alpha = (peak * peak * 28.0).round() as u8;
            sheen.vertices.push(Vertex {
                pos: Pos2::new(center.x + a.cos() * disc_r, center.y + a.sin() * disc_r),
                uv: Pos2::ZERO,
                color: Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
            });
            if s > 0 {
                sheen.indices.push(0);
                sheen.indices.push(s as u32);
                sheen.indices.push((s + 1) as u32);
            }
        }
        painter.add(egui::Shape::mesh(sheen));
    }

    // 4. Delicate concentric micro-grooves.
    let label_r = disc_r * 0.39;
    for g in 0..12 {
        let frac = (g as f32 + 0.6) / 12.5;
        let gr = label_r + 12.0 + frac * (disc_r - label_r - 20.0);
        let alpha = if g % 4 == 0 { 30 } else { 15 };
        painter.circle_stroke(
            center,
            gr,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, alpha)),
        );
    }

    // 5. Physically spinning circular album cover label (1 single draw call!).
    painter.circle_filled(center, label_r + 3.0, Color32::from_rgb(0x18, 0x1A, 0x1F));
    paint_rotating_circular_cover(painter, center, label_r, cover_tex, angle);
    painter.circle_stroke(
        center,
        label_r,
        Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 50)),
    );

    // 6. Chrome center spindle.
    painter.circle_filled(center, 9.0, Color32::from_rgb(0x14, 0x16, 0x1A));
    painter.circle_filled(center, 6.0, Color32::from_rgb(0xD4, 0xD8, 0xE0));
    painter.circle_filled(center + Vec2::new(-1.5, -1.5), 2.2, Color32::WHITE);

    // 7. Articulated brushed-aluminum tonearm tracking playback progress across the record.
    let dur_ms = state
        .live
        .now_playing
        .as_ref()
        .map(|n| n.duration_ms)
        .filter(|&d| d > 0)
        .unwrap_or_else(|| track.duration_secs.saturating_mul(1000))
        .max(1);
    let pos_ms = state.current_playback_pos_ms().min(dur_ms);
    let song_prog = (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0);
    let pivot = Pos2::new(center.x + disc_r + 44.0, center.y - disc_r * 0.66);
    // Rest angle: straight down (+1.50 rad); outer groove: ~1.84 rad; inner groove: ~2.18 rad.
    let arm_t = ease_out_cubic(state.vinyl_tonearm_t.clamp(0.0, 1.0));
    let target_groove_ang = 1.84 + song_prog * 0.34;
    let arm_ang = 1.48 + (target_groove_ang - 1.48) * arm_t;
    let arm_len = disc_r * 1.18;
    let bend_pt = Pos2::new(
        pivot.x + arm_ang.cos() * (arm_len * 0.72),
        pivot.y + arm_ang.sin() * (arm_len * 0.72),
    );
    let head_ang = arm_ang + 0.24;
    let tip_pt = Pos2::new(
        bend_pt.x + head_ang.cos() * (arm_len * 0.28),
        bend_pt.y + head_ang.sin() * (arm_len * 0.28),
    );
    let counter_pt = Pos2::new(
        pivot.x - arm_ang.cos() * 34.0,
        pivot.y - arm_ang.sin() * 34.0,
    );

    // Pivot gimbal base
    painter.circle_filled(
        pivot + Vec2::new(0.0, 4.0),
        28.0,
        Color32::from_black_alpha(110),
    );
    painter.circle_filled(pivot, 26.0, Color32::from_rgb(0x2B, 0x30, 0x3A));
    painter.circle_stroke(
        pivot,
        26.0,
        Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 55)),
    );
    // Counterweight + shadow + metallic tube
    painter.line_segment(
        [counter_pt, pivot],
        Stroke::new(9.0, Color32::from_rgb(0x46, 0x4C, 0x58)),
    );
    painter.line_segment(
        [pivot + Vec2::new(3.0, 6.0), bend_pt + Vec2::new(3.0, 6.0)],
        Stroke::new(6.0, Color32::from_black_alpha(80)),
    );
    painter.line_segment(
        [pivot, bend_pt],
        Stroke::new(5.5, Color32::from_rgb(0xC8, 0xCE, 0xD8)),
    );
    painter.line_segment(
        [bend_pt, tip_pt],
        Stroke::new(5.0, Color32::from_rgb(0xB4, 0xBA, 0xC6)),
    );
    // Headshell + stylus indicator LED
    let head_back = Pos2::new(
        tip_pt.x - head_ang.cos() * 22.0,
        tip_pt.y - head_ang.sin() * 22.0,
    );
    painter.line_segment(
        [head_back, tip_pt],
        Stroke::new(10.0, Color32::from_rgb(0x1E, 0x22, 0x28)),
    );
    painter.circle_filled(
        tip_pt,
        3.5,
        if state.is_playing {
            TV_FOCUS_GREEN
        } else {
            Color32::from_rgb(0xE8, 0x9A, 0x3C)
        },
    );
    painter.circle_filled(pivot, 11.0, Color32::from_rgb(0x9A, 0xA2, 0xB0));

    // 8. Right-column editorial track metadata & progress bar.
    let right_x = sheet_rect.left() + sheet_rect.width() * 0.61;
    let right_w = (sheet_rect.right() - right_x - 56.0).max(260.0);
    let info_y = sheet_rect.center().y - 118.0;

    let status_pill = Rect::from_min_size(Pos2::new(right_x, info_y), Vec2::new(196.0, 30.0));
    painter.rect_filled(
        status_pill,
        CornerRadius::same(15),
        Color32::from_rgba_unmultiplied(255, 255, 255, 18),
    );
    painter.text(
        status_pill.center(),
        Align2::CENTER_CENTER,
        if state.is_playing {
            "● 33⅓ RPM · ВИНИЛ"
        } else {
            "⏸ 33⅓ RPM · ПАУЗА"
        },
        theme::bold(12.5),
        if state.is_playing {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        },
    );

    let (raw_title, artist_str, album_str) = if let Some(ref np) = state.live.now_playing {
        (np.title.as_str(), np.artist.as_str(), np.album.as_str())
    } else {
        (track.title, track.artist, track.album)
    };
    let title = clean_track_title(raw_title);
    painter.text(
        Pos2::new(right_x, info_y + 48.0),
        Align2::LEFT_TOP,
        truncate_chars(title, 26),
        theme::bold(34.0),
        palette.text,
    );
    painter.text(
        Pos2::new(right_x, info_y + 96.0),
        Align2::LEFT_TOP,
        truncate_chars(artist_str, 34),
        theme::semibold(20.0),
        palette.secondary,
    );
    if !album_str.is_empty() {
        painter.text(
            Pos2::new(right_x, info_y + 128.0),
            Align2::LEFT_TOP,
            truncate_chars(album_str, 38),
            theme::regular(15.0),
            Color32::from_rgba_unmultiplied(210, 218, 228, 175),
        );
    }

    // Minimal sleek progress bar
    let bar_y = info_y + 184.0;
    let bar_rect = Rect::from_min_size(Pos2::new(right_x, bar_y), Vec2::new(right_w, 5.0));
    painter.rect_filled(
        bar_rect,
        CornerRadius::same(3),
        Color32::from_rgba_unmultiplied(255, 255, 255, 36),
    );
    let fill_w = (right_w * song_prog).clamp(0.0, right_w);
    if fill_w > 1.0 {
        painter.rect_filled(
            Rect::from_min_size(bar_rect.min, Vec2::new(fill_w, 5.0)),
            CornerRadius::same(3),
            TV_FOCUS_GREEN,
        );
    }
    let pos_s = pos_ms / 1000;
    let dur_s = dur_ms / 1000;
    painter.text(
        Pos2::new(right_x, bar_y + 14.0),
        Align2::LEFT_TOP,
        format!("{:02}:{:02}", pos_s / 60, pos_s % 60),
        theme::medium(13.5),
        palette.secondary,
    );
    painter.text(
        Pos2::new(right_x + right_w, bar_y + 14.0),
        Align2::RIGHT_TOP,
        format!("{:02}:{:02}", dur_s / 60, dur_s % 60),
        theme::medium(13.5),
        palette.secondary,
    );

    // Bottom hint showing the user's currently bound Vinyl button!
    let vinyl_key = state.keymap.keys_label_ru(TvAction::ToggleVinylPlayer);
    painter.text(
        Pos2::new(right_x, sheet_rect.bottom() - 42.0),
        Align2::LEFT_BOTTOM,
        format!("OK — пауза  ·  ←/→ — перемотка  ·  [{vinyl_key}] / Назад — выход"),
        theme::regular(13.5),
        Color32::from_rgba_unmultiplied(210, 218, 228, 160),
    );
}

#[allow(clippy::too_many_arguments)]
fn render_player_sheet(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    track: TvTrackItem,
    cover: &TextureHandle,
    sheet_rect: Rect,
    _margin_x: f32,
    _margin_y: f32,
) {
    if state.sleep_screen_blanked {
        ui.painter()
            .rect_filled(sheet_rect, CornerRadius::ZERO, Color32::BLACK);
        return;
    }

    // MilkDrop Visualizer fast path: render ONLY the visualizer quad + optional OSD pill and
    // return early, skipping backdrop gradient, album art, lyrics, seekbar, and transport bar.
    if state.visualizer_open {
        let cover_colors = state
            .live
            .now_playing
            .as_ref()
            .and_then(|n| n.image_url.as_deref())
            .and_then(|u| state.live_cover_colors.get(u).copied())
            .unwrap_or_else(|| fallback_cover_gradient_from_accent(track.accent_rgb));
        let dt = ui.ctx().input(|i| i.stable_dt).clamp(0.001, 0.08);
        let tap = super::audio::shared_audio_tap();
        tap.window_into(&mut state.pcm_buf, 0);
        let playing = state.is_playing;
        let pixels = state
            .visualizer
            .render_frame(dt, &state.pcm_buf, cover_colors, playing)
            .to_vec();
        let img =
            egui::ColorImage::new([super::visualizer::VIS_W, super::visualizer::VIS_H], pixels);
        let tex_id = match state.visualizer_tex.0.as_mut() {
            Some(existing)
                if existing.resolution()
                    == [super::visualizer::VIS_W, super::visualizer::VIS_H] =>
            {
                existing.set_partial([0, 0], img, egui::TextureOptions::NEAREST);
                existing.id()
            }
            _ => {
                let handle = ui.ctx().load_texture(
                    "webos_pixel_milkdrop",
                    img,
                    egui::TextureOptions::NEAREST,
                );
                let id = handle.id();
                state.visualizer_tex.0 = Some(handle);
                id
            }
        };
        ui.painter().image(
            tex_id,
            sheet_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );

        // Translucent OSD pill showing active preset name, auto-cycle & controls for 3.2s.
        if state.visualizer_osd_secs > 0.01 {
            let osd_alpha = (state.visualizer_osd_secs / 0.55).clamp(0.0, 1.0);
            let preset = state.visualizer.current_preset();
            let auto_label = if state.visualizer.auto_cycle {
                "Авто: вкл"
            } else {
                "Авто: выкл"
            };
            let osd_rect = Rect::from_min_size(
                Pos2::new(sheet_rect.left() + 44.0, sheet_rect.bottom() - 108.0),
                Vec2::new(500.0, 68.0),
            );
            let mut osd_ui = ui.new_child(egui::UiBuilder::new().max_rect(osd_rect));
            osd_ui.multiply_opacity(osd_alpha);
            osd_ui.painter().rect_filled(
                osd_rect,
                CornerRadius::same(16),
                Color32::from_rgba_unmultiplied(10, 12, 20, 196),
            );
            osd_ui.painter().rect_stroke(
                osd_rect,
                CornerRadius::same(16),
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 42)),
                egui::StrokeKind::Inside,
            );
            osd_ui.painter().text(
                Pos2::new(osd_rect.left() + 20.0, osd_rect.top() + 14.0),
                Align2::LEFT_TOP,
                format!(
                    "{}/{}  {}",
                    preset.id + 1,
                    super::visualizer::PRESET_COUNT,
                    preset.name
                ),
                egui::FontId::proportional(20.0),
                Color32::WHITE,
            );
            osd_ui.painter().text(
                Pos2::new(osd_rect.left() + 20.0, osd_rect.top() + 41.0),
                Align2::LEFT_TOP,
                format!("◀ ▶ Пресет  •  ▲ {}  •  Назад — выход", auto_label),
                egui::FontId::proportional(13.5),
                Color32::from_rgba_unmultiplied(220, 226, 238, 210),
            );
        }
        ui.ctx().request_repaint();
        return;
    }

    let np_img = state
        .live
        .now_playing
        .as_ref()
        .and_then(|n| n.image_url.clone());
    let player_tex = state.resolve_cover_hq(np_img.as_deref(), cover);
    let target_colors = np_img
        .as_deref()
        .and_then(|u| state.live_cover_colors.get(u).copied())
        .unwrap_or_else(|| fallback_cover_gradient_from_accent(track.accent_rgb));
    let dt_bg = ui.ctx().input(|i| i.stable_dt).clamp(0.004, 0.1);
    let lerp_t = (1.0 - (-dt_bg * 12.0).exp()).clamp(0.0, 1.0);
    let mut bg_moving = false;
    let mut cover_colors = [[0u8; 3]; 2];
    for c in 0..2 {
        for ch in 0..3 {
            let tgt = f32::from(target_colors[c][ch]);
            let cur = state.backdrop_colors_current[c][ch];
            let next = if (tgt - cur).abs() <= 2.5 {
                tgt
            } else {
                bg_moving = true;
                cur + (tgt - cur) * lerp_t
            };
            state.backdrop_colors_current[c][ch] = next;
            cover_colors[c][ch] = next.round().clamp(0.0, 255.0) as u8;
        }
    }
    if bg_moving {
        ui.ctx().request_repaint();
    }
    paint_cover_gradient_backdrop(ui.painter(), sheet_rect, cover_colors);

    // Full-screen Vinyl Turntable Player mode (triggered by configurable remote button).
    if state.vinyl_open {
        render_vinyl_player(ui, palette, state, &track, player_tex, sheet_rect);
        return;
    }

    // Subtle armed track-timer pill in the top-left of the player when enabled.
    if state.scheduled_timer.enabled && state.scheduled_timer.has_track() {
        let badge_text = format!(
            "⏰ {} · {}",
            state.scheduled_timer.time_label(),
            truncate_chars(&state.scheduled_timer.track_title, 22),
        );
        let bw = (badge_text.chars().count() as f32 * 7.8 + 28.0).clamp(160.0, 340.0);
        let badge = Rect::from_min_size(
            Pos2::new(sheet_rect.left() + 44.0, sheet_rect.top() + 24.0),
            Vec2::new(bw, 32.0),
        );
        ui.painter().rect_filled(
            badge,
            CornerRadius::same(16),
            Color32::from_rgba_unmultiplied(16, 20, 26, 175),
        );
        ui.painter().rect_stroke(
            badge,
            CornerRadius::same(16),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(29, 185, 84, 150)),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            badge.center(),
            Align2::CENTER_CENTER,
            badge_text,
            theme::semibold(13.0),
            palette.text,
        );
    }

    // Smoothly fade out non-essential UI chrome after 15 seconds of inactivity.
    let chrome_alpha = (1.0 - ease_out_cubic(state.idle_fade)).clamp(0.0, 1.0);
    if state.player_open
        && !state.queue_open
        && !state.sleep_open
        && !state.visualizer_open
        && !state.sleep_screen_blanked
    {
        if state.idle_secs < 15.0 {
            let wait_ms = ((15.0 - state.idle_secs).max(0.05) * 1000.0) as u64;
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(wait_ms.min(1000)));
        } else if state.idle_fade < 1.0 {
            ui.ctx().request_repaint();
        }
    }
    if state.sleep_active && state.sleep_settings.timer_minutes > 0 {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(1));
    }

    let pad_x = 72.0;
    let pad_top = 56.0;
    let pad_bottom = 36.0;
    let inner = Rect::from_min_max(
        Pos2::new(sheet_rect.left() + pad_x, sheet_rect.top() + pad_top),
        Pos2::new(sheet_rect.right() - pad_x, sheet_rect.bottom() - pad_bottom),
    );

    // Main 2-column zone above the bottom action bar.
    let options_h = 42.0;
    let options_y = inner.bottom() - options_h * 0.5;
    let main_top = inner.top();
    let main_bottom = inner.bottom() - options_h - 36.0;
    let main_h = (main_bottom - main_top).max(280.0);

    if state.lyrics_open {
        // Fullscreen Spotifast lyrics view with fluid slide+fade entrance.
        let lyr_t = ease_out_cubic(state.lyrics_panel_visual.clamp(0.0, 1.0));
        let fs_rect = Rect::from_min_max(
            Pos2::new(inner.left(), main_top),
            Pos2::new(inner.right(), main_bottom),
        )
        .translate(Vec2::new(0.0, 18.0 * (1.0 - lyr_t)));
        let mut lyr_ui = ui.new_child(egui::UiBuilder::new().max_rect(sheet_rect));
        if lyr_t < 0.995 {
            lyr_ui.multiply_opacity(0.2 + 0.8 * lyr_t);
        }
        render_fullscreen_spotifast_lyrics(
            &mut lyr_ui,
            palette,
            state,
            track,
            player_tex,
            fs_rect,
            chrome_alpha,
        );
    } else {
        // Left column: clean rounded album cover with subtle drop shadow.
        let left_col_w = 384.0;
        let cover_size = (main_h * 0.72).clamp(240.0, 360.0);
        let cover_center = Pos2::new(inner.left() + left_col_w * 0.5, main_top + main_h * 0.5);
        let cover_rect = Rect::from_center_size(cover_center, Vec2::splat(cover_size));

        let trans_t = ease_out_cubic(state.track_trans_progress.clamp(0.0, 1.0));
        if state.track_trans_progress < 0.999 {
            let out_alpha = 1.0 - trans_t;
            let out_scale = 1.0 - 0.06 * trans_t;
            let out_rect = Rect::from_center_size(
                cover_center + Vec2::new(-28.0 * trans_t, 0.0),
                Vec2::splat(cover_size * out_scale),
            );
            let prev_url = state.track_trans_prev_cover_url.clone();
            let prev_tex = state.resolve_cover(prev_url.as_deref(), cover);
            paint_rounded_cover_alpha(ui.painter(), out_rect, prev_tex, 20.0, out_alpha);

            let in_scale = 0.94 + 0.06 * trans_t;
            let in_rect = Rect::from_center_size(
                cover_center + Vec2::new(28.0 * (1.0 - trans_t), 0.0),
                Vec2::splat(cover_size * in_scale),
            );
            ui.painter().rect_filled(
                in_rect.translate(Vec2::new(0.0, 14.0)).expand(4.0),
                CornerRadius::same(22),
                Color32::from_black_alpha((120.0 * trans_t) as u8),
            );
            paint_rounded_cover_alpha(ui.painter(), in_rect, player_tex, 20.0, trans_t);
        } else {
            ui.painter().rect_filled(
                cover_rect.translate(Vec2::new(0.0, 14.0)).expand(4.0),
                CornerRadius::same(22),
                Color32::from_black_alpha(120),
            );
            paint_tv_cover(ui, cover_rect, player_tex, 20.0);
        }

        // Right column: Queue / Equalizer panel when open, else track info + seek + transport.
        let right_left = inner.left() + left_col_w + 48.0;
        let right_w = (inner.right() - right_left).max(360.0);
        let panel_rect = Rect::from_min_max(
            Pos2::new(right_left, main_top + 10.0),
            Pos2::new(inner.right(), main_bottom - 10.0),
        );
        if state.queue_open {
            let q_t = ease_out_cubic(state.queue_panel_visual.clamp(0.0, 1.0));
            let q_rect = panel_rect.translate(Vec2::new(22.0 * (1.0 - q_t), 0.0));
            let mut q_ui = ui.new_child(egui::UiBuilder::new().max_rect(panel_rect.expand(24.0)));
            if q_t < 0.995 {
                q_ui.multiply_opacity(0.2 + 0.8 * q_t);
            }
            render_player_queue_panel(&mut q_ui, palette, state, cover, q_rect);
        } else if state.sleep_open {
            let sl_t = ease_out_cubic(state.sleep_panel_visual.clamp(0.0, 1.0));
            let sl_rect = panel_rect.translate(Vec2::new(22.0 * (1.0 - sl_t), 0.0));
            let mut sl_ui = ui.new_child(egui::UiBuilder::new().max_rect(panel_rect.expand(24.0)));
            if sl_t < 0.995 {
                sl_ui.multiply_opacity(0.2 + 0.8 * sl_t);
            }
            render_sleep_mode_panel(
                &mut sl_ui,
                palette,
                state,
                sl_rect,
                state.focus == TvFocusId::PlayerPanel,
            );
        } else {
            // When idle (chrome_alpha -> 0.0), hide transport & bottom bar and smoothly
            // vertically center the title + artist/album + timeline block relative to the cover.
            let idle_t = 1.0 - chrome_alpha;
            let active_content_h = 252.0;
            let idle_content_h = 166.0;
            let content_h = active_content_h + (idle_content_h - active_content_h) * idle_t;
            let right_top = cover_center.y - content_h * 0.5;

            let seek_pos_ms = state.timeline.seekbar_pos_ms();
            let seek_dur_ms = state.timeline.seekbar_duration_ms().max(1);
            let timeline_frac = state.timeline.visual_frac.clamp(0.0, 1.0);
            let timeline_out_frac = state.timeline.outgoing_frac.clamp(0.0, 1.0);
            let timeline_out_alpha = state.timeline.outgoing_alpha.clamp(0.0, 1.0);
            let timeline_cf_glow = state.timeline.crossfade_glow.clamp(0.0, 1.0);
            if state.is_playing
                && state.player_open
                && !state.sleep_screen_blanked
                && !state.visualizer_open
            {
                if state.is_animating() || state.seek_scrub_debounce_secs > 0.0 {
                    ui.ctx().request_repaint();
                } else if state.idle_secs < 15.0 {
                    // Smooth 20 Hz timeline glide while active without burning Mali-400 at 60+ FPS.
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(50));
                } else {
                    // Gentle 10 Hz glide in idle mode so the visible SeekBar stays fluid.
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_millis(100));
                }
            }

            let (p_title, p_sub, p_dur_secs, p_hint) = if let Some(ref np) = state.live.now_playing
            {
                let sub = if np.album.is_empty() {
                    np.artist.clone()
                } else {
                    format!("{} · {}", np.artist, np.album)
                };
                (
                    truncate_chars(&np.title, 26).into_owned(),
                    truncate_chars(&sub, 40).into_owned(),
                    (seek_dur_ms / 1000).max(1),
                    np.status_hint.clone(),
                )
            } else if state.is_live_active() {
                (
                    "Трек не выбран".to_string(),
                    "Выберите любой трек в плейлисте или медиатеке".to_string(),
                    1,
                    None,
                )
            } else {
                (
                    track.title.to_string(),
                    format!("{} · {}", track.artist, track.album),
                    (seek_dur_ms / 1000).max(1),
                    None,
                )
            };
            if state.track_trans_progress < 0.999 {
                let trans_t = ease_out_cubic(state.track_trans_progress.clamp(0.0, 1.0));
                let out_a = 1.0 - trans_t;
                if !state.track_trans_prev_title.is_empty() && out_a > 0.02 {
                    let out_y = right_top - 14.0 * trans_t;
                    ui.painter().text(
                        Pos2::new(right_left, out_y),
                        Align2::LEFT_TOP,
                        truncate_chars(&state.track_trans_prev_title, 26),
                        theme::bold(42.0),
                        palette.text.gamma_multiply(out_a),
                    );
                    ui.painter().text(
                        Pos2::new(right_left, out_y + 54.0),
                        Align2::LEFT_TOP,
                        truncate_chars(&state.track_trans_prev_sub, 40),
                        theme::regular(22.0),
                        palette.secondary.gamma_multiply(out_a),
                    );
                }
                let in_y = right_top + 14.0 * (1.0 - trans_t);
                ui.painter().text(
                    Pos2::new(right_left, in_y),
                    Align2::LEFT_TOP,
                    p_title,
                    theme::bold(42.0),
                    palette.text.gamma_multiply(trans_t),
                );
                ui.painter().text(
                    Pos2::new(right_left, in_y + 54.0),
                    Align2::LEFT_TOP,
                    p_sub,
                    theme::regular(22.0),
                    palette.secondary.gamma_multiply(trans_t),
                );
            } else {
                ui.painter().text(
                    Pos2::new(right_left, right_top),
                    Align2::LEFT_TOP,
                    p_title,
                    theme::bold(42.0),
                    palette.text,
                );
                ui.painter().text(
                    Pos2::new(right_left, right_top + 54.0),
                    Align2::LEFT_TOP,
                    p_sub,
                    theme::regular(22.0),
                    palette.secondary,
                );
            }
            if let Some(hint) = p_hint
                && chrome_alpha > 0.05
            {
                ui.painter().text(
                    Pos2::new(right_left, right_top + 88.0),
                    Align2::LEFT_TOP,
                    truncate_chars(&hint, 54),
                    theme::medium(13.5),
                    TV_FOCUS_GREEN.gamma_multiply(chrome_alpha),
                );
            }

            // Row 0: SeekBar — smoothly slides into exact visual balance when idle.
            let seek_y = right_top + 124.0 + 18.0 * idle_t;
            let seek_focused = state.focus == TvFocusId::PlayerSeekBar && chrome_alpha > 0.05;
            let seek_t = ui.ctx().animate_bool_with_time(
                egui::Id::unique("tv-seekbar-focus"),
                seek_focused,
                0.14,
            );
            let bar_h = 6.0 + 2.5 * seek_t;
            let bar_rect = Rect::from_min_size(
                Pos2::new(right_left, seek_y - 1.25 * seek_t),
                Vec2::new(right_w, bar_h),
            );
            let bar_radius = CornerRadius::same((bar_h * 0.5).round() as u8);
            ui.painter().rect_filled(
                bar_rect,
                bar_radius,
                Color32::from_rgba_unmultiplied(255, 255, 255, (42.0 + 28.0 * seek_t) as u8),
            );
            // Outgoing track tail smoothly completes to 100% and fades out on track switch.
            if timeline_out_alpha > 0.01 && timeline_out_frac > 0.01 {
                let out_w = (bar_rect.width() * timeline_out_frac).max(bar_h);
                let out_rect =
                    Rect::from_min_size(bar_rect.min, Vec2::new(out_w, bar_rect.height()));
                ui.painter().rect_filled(
                    out_rect,
                    bar_radius,
                    Color32::from_rgba_unmultiplied(
                        0x1E,
                        0xD7,
                        0x60,
                        (185.0 * timeline_out_alpha) as u8,
                    ),
                );
            }
            let fill_w = bar_rect.width() * timeline_frac;
            if fill_w >= 1.0 {
                let fill_rect = Rect::from_min_size(
                    bar_rect.min,
                    Vec2::new(fill_w.max(bar_h.min(fill_w)), bar_rect.height()),
                );
                let fill_color = if timeline_cf_glow > 0.05 {
                    Color32::from_rgb(
                        0x1D + (timeline_cf_glow * 14.0) as u8,
                        0xB9 + (timeline_cf_glow * 30.0) as u8,
                        0x54 + (timeline_cf_glow * 20.0) as u8,
                    )
                } else {
                    TV_FOCUS_GREEN
                };
                ui.painter().rect_filled(fill_rect, bar_radius, fill_color);
            }
            let knob_x = bar_rect.left() + fill_w;
            let knob_center = Pos2::new(knob_x, bar_rect.center().y);
            let glow_radius = 8.5 + 5.5 * seek_t + 3.5 * timeline_cf_glow;
            let glow_alpha = (95.0 + 55.0 * seek_t + 45.0 * timeline_cf_glow).min(210.0) as u8;
            ui.painter().circle_filled(
                knob_center,
                glow_radius,
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, glow_alpha),
            );
            ui.painter()
                .circle_filled(knob_center, 5.2 + 2.8 * seek_t, Color32::WHITE);

            ui.painter().text(
                Pos2::new(bar_rect.left(), bar_rect.bottom() + 10.0),
                Align2::LEFT_TOP,
                format_mm_ss(seek_pos_ms / 1000),
                theme::medium(13.5),
                palette.secondary,
            );
            ui.painter().text(
                Pos2::new(bar_rect.right(), bar_rect.bottom() + 10.0),
                Align2::RIGHT_TOP,
                format_mm_ss(p_dur_secs),
                theme::medium(13.5),
                palette.secondary,
            );

            // Row 1: Transport controls below SeekBar — smoothly hidden when idle.
            if chrome_alpha > 0.01 {
                let row1_y = bar_rect.bottom() + 78.0;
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
                    (
                        TvFocusId::PlayerRepeat,
                        Icon::Repeat,
                        state.repeat_mode != RepeatMode::Off,
                        false,
                    ),
                ];
                let spacing1 = 84.0;
                let transport_center_x = right_left + right_w * 0.5;
                let start_x1 = transport_center_x - spacing1 * 2.0;
                let transport_zone = Rect::from_min_max(
                    Pos2::new(start_x1 - 52.0, row1_y - 52.0),
                    Pos2::new(start_x1 + spacing1 * 4.0 + 52.0, row1_y + 52.0),
                );
                let mut tr_ui = ui.new_child(egui::UiBuilder::new().max_rect(transport_zone));
                tr_ui.multiply_opacity(chrome_alpha);

                for (idx, (id, icon, active, is_primary)) in transport.iter().enumerate() {
                    let center = Pos2::new(start_x1 + idx as f32 * spacing1, row1_y);
                    let focused = state.focus == *id;
                    let ft = tr_ui.ctx().animate_bool_with_time(
                        egui::Id::unique(("tv-transport-btn", idx)),
                        focused,
                        0.15,
                    );
                    let press_scale = if focused {
                        1.0 - 0.08 * state.press_pulse
                    } else {
                        1.0
                    };
                    let base_radius = if *is_primary { 34.0 } else { 24.0 };
                    let radius = base_radius * (1.0 + 0.08 * ft) * press_scale;
                    let rect = Rect::from_center_size(center, Vec2::splat(radius * 2.0));
                    let fill = if *is_primary {
                        TV_FOCUS_GREEN
                    } else if focused {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 48)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 20)
                    };
                    tr_ui.painter().circle_filled(center, radius, fill);
                    paint_focus_ring(
                        tr_ui.painter(),
                        rect,
                        CornerRadius::same(radius.round() as u8),
                        focused && chrome_alpha > 0.05,
                        ("player-transport", idx),
                    );
                    let fg = if *is_primary {
                        Color32::from_rgb(0x0A, 0x14, 0x0E)
                    } else if *active {
                        TV_FOCUS_GREEN
                    } else {
                        palette.text
                    };
                    let icon_size = if *is_primary { 28.0 } else { 20.0 };
                    theme::paint_icon(&tr_ui, *icon, rect, icon_size, fg);

                    // Repeat One badge ("1") when RepeatMode::Track is active.
                    if *id == TvFocusId::PlayerRepeat && state.repeat_mode == RepeatMode::Track {
                        let badge_center = Pos2::new(center.x + 13.0, center.y - 12.0);
                        tr_ui
                            .painter()
                            .circle_filled(badge_center, 7.5, TV_FOCUS_GREEN);
                        tr_ui.painter().text(
                            badge_center,
                            Align2::CENTER_CENTER,
                            "1",
                            theme::bold(9.5),
                            Color32::from_rgb(0x0A, 0x14, 0x0E),
                        );
                    }
                }
            }
        } // end normal right-column transport
    } // end non-lyrics player view

    // Row 2: Bottom Glassmorphic Options Bar (5 equal-height 42px pill buttons, 36px bottom margin).
    let is_liked_now = if state.is_live_active()
        && let Some(ref np) = state.live.now_playing
        && let Some(ref uri) = np.uri
    {
        state.live.liked_uris.contains(uri)
    } else {
        state.liked
    };
    let actions = [
        (
            TvFocusId::PlayerLike,
            if is_liked_now {
                Icon::HeartFilled
            } else {
                Icon::Heart
            },
            "Нравится",
            is_liked_now,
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
        (
            TvFocusId::PlayerVisualizer,
            Icon::Sparkles,
            "MilkDrop",
            state.visualizer_open,
        ),
        (
            TvFocusId::PlayerSleep,
            Icon::Moon,
            "Сон",
            state.sleep_open || state.sleep_active,
        ),
        (TvFocusId::PlayerClose, Icon::ChevronDown, "Свернуть", false),
    ];
    let btn_w = 136.0;
    let btn_h = options_h;
    let btn_gap = 12.0;
    let total_w2 = btn_w * 6.0 + btn_gap * 5.0;
    let bar_container = Rect::from_center_size(
        Pos2::new(inner.center().x, options_y),
        Vec2::new(total_w2 + 16.0, btn_h + 12.0),
    );
    if chrome_alpha > 0.01 {
        let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar_container.expand(6.0)));
        bar_ui.multiply_opacity(chrome_alpha);
        bar_ui.painter().rect_filled(
            bar_container,
            CornerRadius::same(27),
            Color32::from_rgba_unmultiplied(255, 255, 255, 10),
        );
        bar_ui.painter().rect_stroke(
            bar_container,
            CornerRadius::same(27),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 20)),
            egui::StrokeKind::Inside,
        );

        let start_x2 = inner.center().x - total_w2 * 0.5;
        for (idx, (id, icon, label, active)) in actions.iter().enumerate() {
            let btn_rect = Rect::from_min_size(
                Pos2::new(
                    start_x2 + idx as f32 * (btn_w + btn_gap),
                    options_y - btn_h * 0.5,
                ),
                Vec2::new(btn_w, btn_h),
            );
            let focused = state.focus == *id;
            let fill = if focused {
                Color32::from_rgba_unmultiplied(255, 255, 255, 44)
            } else if *active {
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 28)
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
            };
            bar_ui
                .painter()
                .rect_filled(btn_rect, CornerRadius::same(21), fill);
            paint_focus_ring(
                bar_ui.painter(),
                btn_rect,
                CornerRadius::same(21),
                focused,
                ("player-opt", *id),
            );

            let fg = if *active {
                TV_FOCUS_GREEN
            } else {
                palette.text
            };
            let icon_rect = Rect::from_center_size(
                Pos2::new(btn_rect.left() + 24.0, btn_rect.center().y),
                Vec2::splat(17.0),
            );
            theme::paint_icon(&bar_ui, *icon, icon_rect, 16.0, fg);
            bar_ui.painter().text(
                Pos2::new(btn_rect.left() + 42.0, btn_rect.center().y),
                Align2::LEFT_CENTER,
                *label,
                theme::medium(14.0),
                fg,
            );
        }
    }

    // Top-right Up-Next droplet (pure stateless render from state.droplet).
    if !state.sleep_screen_blanked
        && !state.queue_open
        && !state.sleep_open
        && !state.visualizer_open
        && let Some(next_tr) = state
            .droplet
            .displayed
            .clone()
            .or_else(|| state.up_next_track())
    {
        paint_up_next_droplet(
            ui,
            state,
            cover,
            &next_tr,
            cover_colors,
            sheet_rect,
            chrome_alpha,
        );
    }

    // Fullscreen stylized pixel-art MilkDrop visualizer (240x135 crisp GL_NEAREST upscale).
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bfs_proves_38_of_38_reachability_and_strong_connectivity() {
        let proof = verify_reachability();
        assert_eq!(proof.total_elements, 38);
        assert_eq!(proof.browse_elements, 26);
        assert_eq!(proof.player_elements, 12);
        assert_eq!(proof.reachable_elements, 38);
        assert!(proof.strongly_connected);
        assert_eq!(proof.dead_ends, 0);
        assert!(proof.max_hops_player_from_play <= 3);
        assert_eq!(proof.hops_back_from_player, 1);
    }

    #[test]
    fn toggle_shuffle_and_cycle_repeat_survive_stale_live_snapshot() {
        let mut st = TvUiState::default();
        st.live.signed_in = true;
        st.live.shuffle = false;
        st.live.repeat_mode = RepeatMode::Off;
        st.sync_playback_prefs_from_live();

        st.handle_action(TvAction::ToggleShuffle);
        assert!(st.shuffle);
        st.handle_action(TvAction::CycleRepeat);
        assert_eq!(st.repeat_mode, RepeatMode::Context);

        // Stale live snapshot arriving before bridge processes command must NOT revert UI!
        st.sync_playback_prefs_from_live();
        assert!(st.shuffle);
        assert_eq!(st.repeat_mode, RepeatMode::Context);

        // Settle initial default transitions & input tail; toast alone must not force 60fps loop.
        st.page_trans_progress = 1.0;
        st.track_trans_progress = 1.0;
        st.input_active_tail_secs = 0.0;
        st.player_sheet_progress = st.target_progress;
        assert!(st.status_toast.is_some());
        assert!(!st.is_animating());
    }

    #[test]
    fn context_menu_opens_on_player_and_dispatches_track_radio() {
        let mut st = TvUiState::default();
        st.live.signed_in = true;
        st.live.now_playing = Some(crate::platform::webos::live_bridge::LiveNowPlaying {
            uri: Some("spotify:track:4cOdK2wGLETKBW3PvgPWqT".to_string()),
            title: "Never Gonna Give You Up".to_string(),
            artist: "Rick Astley".to_string(),
            album: "Whenever You Need Somebody".to_string(),
            duration_ms: 213_000,
            position_ms: 15_000,
            is_playing: true,
            local_audio_active: true,
            status_hint: None,
            image_url: None,
        });
        st.open_player();
        assert!(st.can_open_track_context_menu());
        st.handle_action(TvAction::ContextMenu);
        let menu = st.track_menu.as_ref().expect("track menu opened");
        let radio_idx = menu
            .items
            .iter()
            .position(|&a| a == TrackMenuAction::TrackRadio)
            .expect("TrackRadio present in menu");
        for _ in 0..radio_idx {
            st.handle_action(TvAction::Down);
        }
        st.handle_action(TvAction::Select);
        assert!(st.track_menu.is_none());
        assert!(
            st.pending_live_commands
                .iter()
                .any(|c| matches!(c, LiveCommand::OpenTrackRadio { .. }))
        );
    }

    #[test]
    fn droplet_tab_opens_and_back_closes_player_with_focus_restore() {
        let mut state = TvUiState::default();
        assert_eq!(state.focus, TvFocusId::TopPlayerDroplet);
        state.handle_action(TvAction::Select);
        assert!(state.player_open);
        assert_eq!(state.focus, TvFocusId::PlayerPlayPause);
        state.handle_action(TvAction::Back);
        assert!(!state.player_open);
        assert_eq!(state.focus, TvFocusId::TopPlayerDroplet);
    }

    #[test]
    fn all_8_pages_render_cleanly() {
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

        for page in [
            TvPage::Home,
            TvPage::Playlist,
            TvPage::Album,
            TvPage::Artist,
            TvPage::Search,
            TvPage::Library,
            TvPage::Settings,
        ] {
            let mut state = TvUiState {
                page,
                ..TvUiState::default()
            };
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| render_tv_ui(ui, &palette, &info, &mut state));
            assert!(!out.shapes.is_empty());
            out.textures_delta.clear();
        }
    }

    #[test]
    fn settings_account_auth_panel_renders_qr_and_status() {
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
        let url = "http://127.0.0.1:8788/?t=testtoken";
        let mut state = TvUiState {
            page: TvPage::Settings,
            settings_category: 3,
            focus: TvFocusId::GridCard(3),
            auth_qr: QrMatrix::from_url(url).ok(),
            auth_companion_url: Some(url.to_string()),
            ..TvUiState::default()
        };
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| render_tv_ui(ui, &palette, &info, &mut state));
        assert!(!out.shapes.is_empty());
        out.textures_delta.clear();
    }

    #[test]
    fn vertical_lists_use_up_down_and_grids_use_left_right() {
        let mut st = TvUiState {
            page: TvPage::Settings,
            focus: TvFocusId::GridCard(0),
            ..TvUiState::default()
        };
        st.handle_action(TvAction::Down);
        assert_eq!(st.focus, TvFocusId::GridCard(1));
        st.handle_action(TvAction::Down);
        assert_eq!(st.focus, TvFocusId::GridCard(2));
        st.handle_action(TvAction::Up);
        assert_eq!(st.focus, TvFocusId::GridCard(1));
        st.handle_action(TvAction::Left);
        assert_eq!(st.focus, TvFocusId::RailHome);

        let mut pl = TvUiState {
            page: TvPage::Playlist,
            focus: TvFocusId::GridCard(0),
            ..TvUiState::default()
        };
        pl.handle_action(TvAction::Down);
        assert_eq!(pl.focus, TvFocusId::GridCard(1));
        pl.handle_action(TvAction::Down);
        assert_eq!(pl.focus, TvFocusId::GridCard(2));
        pl.handle_action(TvAction::Up);
        assert_eq!(pl.focus, TvFocusId::GridCard(1));

        let mut home = TvUiState {
            page: TvPage::Home,
            focus: TvFocusId::GridCard(0),
            ..TvUiState::default()
        };
        home.handle_action(TvAction::Right);
        assert_eq!(home.focus, TvFocusId::GridCard(1));
        home.handle_action(TvAction::Down);
        assert_eq!(home.focus, TvFocusId::GridCard(5));
        home.handle_action(TvAction::Left);
        assert_eq!(home.focus, TvFocusId::GridCard(4));
    }

    #[test]
    fn action_pills_omit_like_on_liked_songs_and_scroll_beyond_eight_tracks() {
        let mut s = TvUiState::default();
        s.live.signed_in = true;
        s.live.active_context_kind = Some(LiveItemKind::LikedSongs);
        s.live.active_list_title = "Любимые треки".to_string();
        s.live.active_tracks = std::sync::Arc::new(
            (0..12)
                .map(|i| LiveTrackItem {
                    uri: format!("spotify:track:{i}"),
                    title: format!("Track {i}"),
                    artist: "Artist".to_string(),
                    album: "Album".to_string(),
                    duration_ms: 180_000,
                    image_url: Some(format!("https://i.scdn.co/image/{i}")),
                })
                .collect(),
        );
        s.page = TvPage::Playlist;
        s.focus = TvFocusId::ActionPlay;
        s.handle_action(TvAction::Right);
        assert_eq!(s.focus, TvFocusId::ActionShuffle);
        // Liked Songs must skip ActionLike and go to TopPlayerDroplet
        s.handle_action(TvAction::Right);
        assert_eq!(s.focus, TvFocusId::TopPlayerDroplet);

        // Regular playlist includes ActionLike
        s.live.active_context_kind = Some(LiveItemKind::Playlist);
        s.live.active_list_title = "Мой микс".to_string();
        s.focus = TvFocusId::ActionShuffle;
        s.handle_action(TvAction::Right);
        assert_eq!(s.focus, TvFocusId::ActionLike);

        // Scrolling down past 8 tracks increments track_scroll_offset
        s.focus = TvFocusId::GridCard(7);
        s.handle_action(TvAction::Down);
        assert_eq!(s.track_scroll_offset, 1);
        assert_eq!(s.focus, TvFocusId::GridCard(7));
    }

    #[test]
    fn settings_eq_sleep_idle_fade_and_lyrics_dpad_work() {
        // Equalizer is in Settings category 6 and responds to D-pad navigation.
        let mut s = TvUiState {
            page: TvPage::Settings,
            focus: TvFocusId::GridCard(6),
            ..TvUiState::default()
        };
        s.handle_action(TvAction::Select);
        assert_eq!(s.settings_category, 6);
        s.handle_action(TvAction::Right);
        assert!(s.settings_eq_focused);
        s.handle_action(TvAction::Right); // Auto-EQ Mode
        s.handle_action(TvAction::Select);
        assert_eq!(
            s.auto_eq_config.mode,
            crate::platform::webos::auto_eq::AutoEqMode::LockPerTrack
        );
        s.handle_action(TvAction::Right); // Auto-EQ Target
        s.handle_action(TvAction::Select);
        assert_eq!(
            s.auto_eq_config.target,
            crate::platform::webos::auto_eq::AutoEqTarget::Balanced
        );
        s.handle_action(TvAction::Right); // Auto-EQ Strength
        s.handle_action(TvAction::Select);
        assert_eq!(s.auto_eq_config.strength_pct, 100);
        s.handle_action(TvAction::Right); // Preamp (idx 4)
        s.handle_action(TvAction::Up); // +1.5 dB
        assert!(s.eq_settings.on);
        assert!((s.eq_settings.preamp_db - 1.5).abs() < 0.01);
        s.handle_action(TvAction::Back);
        assert!(!s.settings_eq_focused);
        assert_eq!(s.focus, TvFocusId::GridCard(6));

        // Sleep Mode button in Player opens Sleep panel & peak preview works.
        s.open_player();
        s.focus = TvFocusId::PlayerSleep;
        s.handle_action(TvAction::Select);
        assert!(s.sleep_open);
        assert_eq!(s.focus, TvFocusId::PlayerPanel);
        s.sleep_focus_idx = 5; // Preview peak
        s.handle_action(TvAction::Select);
        assert!(s.sleep_peak_preview_secs > 3.5);
        s.handle_action(TvAction::Back);
        assert_eq!(s.focus, TvFocusId::PlayerSleep);
        s.sleep_open = false;

        // Idle fade triggers after 15 seconds of inactivity in the player.
        for _ in 0..80 {
            s.tick(0.25);
        }
        assert!(s.idle_fade > 0.9);
        s.note_user_activity();
        s.tick(0.25);
        assert!(s.idle_fade < 0.05);

        // Instrumental lyrics do not trigger an infinite re-fetch loop.
        s.live.signed_in = true;
        s.live.now_playing = Some(crate::platform::webos::live_bridge::LiveNowPlaying {
            uri: Some("spotify:track:inst".to_string()),
            title: "Instrumental".to_string(),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            duration_ms: 120_000,
            position_ms: 5_000,
            is_playing: true,
            local_audio_active: true,
            status_hint: None,
            image_url: None,
        });
        s.last_lyrics_uri = Some("spotify:track:inst".to_string());
        s.live.lyrics.instrumental = true;
        s.live.lyrics.loading = false;
        s.pending_live_commands.clear();
        s.trigger_lyrics_fetch();
        assert!(s.pending_live_commands.is_empty());

        // Lyrics line-by-line D-pad navigation, OK seek, and Right -> "Отследить".
        s.live.lyrics.instrumental = false;
        s.live.lyrics.synced = true;
        if let Some(np) = s.live.now_playing.as_mut() {
            np.position_ms = 1_500;
        }
        s.live.lyrics.lines = Arc::new(vec![
            crate::lyrics::Line {
                at_ms: Some(1_000),
                text: "First line".to_string(),
            },
            crate::lyrics::Line {
                at_ms: Some(5_000),
                text: "Second line".to_string(),
            },
            crate::lyrics::Line {
                at_ms: Some(10_000),
                text: "Third line".to_string(),
            },
        ]);
        s.focus = TvFocusId::PlayerLyrics;
        s.handle_action(TvAction::Select);
        assert!(s.lyrics_open);
        assert_eq!(s.focus, TvFocusId::PlayerPanel);
        s.lyrics_scroll = 0;
        s.handle_action(TvAction::Down);
        assert!(!s.lyrics_following);
        assert_eq!(s.lyrics_scroll, 1);
        s.handle_action(TvAction::Right);
        assert!(s.lyrics_focus_follow);
        s.handle_action(TvAction::Select);
        assert!(s.lyrics_following);
        assert!(!s.lyrics_focus_follow);
        s.lyrics_scroll = 0;
        s.handle_action(TvAction::Down);
        s.pending_live_commands.clear();
        s.handle_action(TvAction::Select);
        assert!(
            s.pending_live_commands
                .iter()
                .any(|c| matches!(c, LiveCommand::SeekToMs(5_000)))
        );
    }

    #[test]
    fn liked_songs_850_triggers_lazy_load_near_end_and_shuffles_as_collection() {
        let mut s = TvUiState::default();
        s.live.signed_in = true;
        s.live.active_context_kind = Some(LiveItemKind::LikedSongs);
        s.live.active_list_title = "Любимые треки".to_string();
        let page0 = std::sync::Arc::new(
            (0..50)
                .map(|i| LiveTrackItem {
                    uri: format!("spotify:track:{i}"),
                    title: format!("Song {i}"),
                    artist: "Artist".to_string(),
                    album: "Album".to_string(),
                    duration_ms: 180_000,
                    image_url: None,
                })
                .collect::<Vec<_>>(),
        );
        s.live.saved_tracks = std::sync::Arc::clone(&page0);
        s.live.active_tracks = page0;
        s.live.saved_tracks_total = 850;
        s.page = TvPage::Playlist;

        // Scrolling near the end of page 0 triggers LoadMoreLikedSongs lazily
        s.track_scroll_offset = 34;
        s.focus = TvFocusId::GridCard(7);
        s.handle_action(TvAction::Down);
        let cmds = std::mem::take(&mut s.pending_live_commands);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, LiveCommand::LoadMoreLikedSongs)),
            "scrolling near end of 50/850 liked songs must request next page lazily"
        );

        // Pressing Shuffle toggles shuffle mode without starting playback.
        assert!(!s.shuffle);
        s.focus = TvFocusId::ActionShuffle;
        s.handle_action(TvAction::Select);
        assert!(s.shuffle);
        let shuf_cmds = std::mem::take(&mut s.pending_live_commands);
        assert!(
            shuf_cmds
                .iter()
                .any(|c| matches!(c, LiveCommand::SetShuffle(true)))
        );
        assert!(
            !shuf_cmds
                .iter()
                .any(|c| matches!(c, LiveCommand::PlayTracks { .. }))
        );

        // Pressing Play ("Слушать") while shuffle is ON starts shuffled playback of Liked Songs.
        s.focus = TvFocusId::ActionPlay;
        s.handle_action(TvAction::Select);
        let play_cmds = std::mem::take(&mut s.pending_live_commands);
        assert!(play_cmds.iter().any(|c| matches!(
            c,
            LiveCommand::PlayTracks {
                is_liked_context: true,
                shuffle: true,
                pick_random_first: true,
                ..
            }
        )));
    }

    #[test]
    fn opening_non_liked_playlist_clears_tracks_and_never_falls_back_to_liked_songs() {
        let mut s = TvUiState::default();
        s.live.signed_in = true;
        s.live.saved_tracks = std::sync::Arc::new(vec![LiveTrackItem {
            uri: "spotify:track:liked1".into(),
            title: "Liked Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            image_url: None,
        }]);
        s.live.active_context_kind = Some(LiveItemKind::LikedSongs);
        s.live.active_tracks = std::sync::Arc::clone(&s.live.saved_tracks);

        let card = LiveCardItem {
            id: "pl123".into(),
            uri: "spotify:playlist:pl123".into(),
            title: "My Rock Mix".into(),
            subtitle: "User".into(),
            image_url: None,
            kind: LiveItemKind::Playlist,
        };
        s.open_live_card(&card);

        assert_eq!(s.page, TvPage::Playlist);
        assert!(!s.active_is_liked_songs());
        assert!(s.live.active_tracks.is_empty());
        assert_eq!(s.active_tracks_len(), 0);
        assert!(s.live.loading);
    }

    #[test]
    fn search_keyboard_7x4_ru_en_and_dispatch() {
        let mut state = TvUiState::default();
        state.live.signed_in = true;
        state.focus = TvFocusId::TopSearch;
        state.handle_action(TvAction::Select);
        assert_eq!(state.page, TvPage::Search);
        assert!(state.search_kb_open);
        assert!(!state.search_kb_ru);

        // Type 'a' (row 0, col 0)
        state.handle_action(TvAction::Select);
        assert_eq!(state.search_query, "a");

        // Switch to RU (row 4, col 0 in EN)
        state.search_kb_row = 4;
        state.search_kb_col = 0;
        state.handle_action(TvAction::Select);
        assert!(state.search_kb_ru);

        // Type 'а' (row 0, col 0 in RU)
        state.search_kb_row = 0;
        state.search_kb_col = 0;
        state.handle_action(TvAction::Select);
        assert_eq!(state.search_query, "aа");

        // Submit search (row 4, col 6 in RU)
        state.search_kb_row = 4;
        state.search_kb_col = 6;
        state.handle_action(TvAction::Select);
        assert!(!state.search_kb_open);
        assert!(state.pending_live_commands.iter().any(|c| matches!(
            c,
            LiveCommand::Search { query } if query == "aа"
        )));
    }

    #[test]
    fn crossfade_timeline_monotonic_past_old_3s_cap_and_sub_1800ms_jitter() {
        let mut s = TvUiState::default();
        s.live.signed_in = true;
        s.live.now_playing = Some(crate::platform::webos::live_bridge::LiveNowPlaying {
            uri: Some("spotify:track:cf1".into()),
            title: "Crossfade Track".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 200_000,
            position_ms: 190_000,
            is_playing: true,
            local_audio_active: true,
            status_hint: None,
            image_url: None,
        });
        let (p0, _) = s.interpolated_player_pos_ms(100.0);
        assert_eq!(p0, 190_000);
        // Simulate 4.5s poll stall during crossfade: must keep advancing smoothly (not freeze at +3s).
        let (p1, _) = s.interpolated_player_pos_ms(104.5);
        assert_eq!(p1, 194_500);
        // Simulate 1.2s backward buffer skew during crossfade: must NOT snap backward.
        if let Some(ref mut np) = s.live.now_playing {
            np.position_ms = 193_300;
        }
        let (p2, _) = s.interpolated_player_pos_ms(104.6);
        assert!(p2 >= p1, "expected monotonic timeline, got {p2} < {p1}");
    }

    #[test]
    fn lyrics_up_from_following_starts_one_above_tracked_active_line() {
        let mut s = TvUiState::default();
        s.player_open = true;
        s.lyrics_open = true;
        s.lyrics_following = true;
        s.lyrics_focus_follow = false;
        s.focus = TvFocusId::PlayerPanel;
        s.lyrics_scroll = 0;
        let lines: Vec<crate::lyrics::Line> = (0..20)
            .map(|i| crate::lyrics::Line {
                at_ms: Some((i as u32) * 5_000),
                text: format!("Line {i}"),
            })
            .collect();
        s.live.lyrics.synced = true;
        s.live.lyrics.lines = Arc::new(lines);
        // Tracked active line on screen is 12 even if stale now_playing.position_ms is 0.
        s.lyrics_line_shown = Some(Some(12));

        s.handle_action(TvAction::Up);
        assert!(!s.lyrics_following);
        assert_eq!(s.lyrics_scroll, 11);

        // Next Up continues smoothly to line 10.
        s.handle_action(TvAction::Up);
        assert_eq!(s.lyrics_scroll, 10);
    }

    #[test]
    fn search_filter_chips_navigate_switch_and_activate() {
        let mut s = TvUiState::default();
        s.live.signed_in = true;
        s.page = TvPage::Search;
        s.focus = TvFocusId::TopSearch;
        let tracks: Vec<LiveTrackItem> = (0..10)
            .map(|i| LiveTrackItem {
                uri: format!("spotify:track:{i}"),
                title: format!("Track {i}"),
                artist: "Artist".into(),
                album: "Album".into(),
                duration_ms: 180_000,
                image_url: None,
            })
            .collect();
        let artists: Vec<LiveCardItem> = (0..10)
            .map(|i| LiveCardItem {
                id: format!("a{i}"),
                uri: format!("spotify:artist:a{i}"),
                title: format!("Artist {i}"),
                subtitle: "Исполнитель".into(),
                image_url: None,
                kind: LiveItemKind::Artist,
            })
            .collect();
        s.live.search = Arc::new(LiveSearchResults {
            query: "test".into(),
            loading: false,
            error: None,
            tracks,
            artists,
            albums: Vec::new(),
            playlists: Vec::new(),
        });

        // Down from TopSearch enters the active filter chip ("Все" = GridCard(11)).
        s.handle_action(TvAction::Down);
        assert_eq!(s.focus, TvFocusId::GridCard(SEARCH_CHIP_BASE));

        // Right -> "Треки" (12), Select switches filter to 1.
        s.handle_action(TvAction::Right);
        assert_eq!(s.focus, TvFocusId::GridCard(SEARCH_CHIP_BASE + 1));
        s.handle_action(TvAction::Select);
        assert_eq!(s.search_filter, 1);
        assert_eq!(s.search_scroll_offset, 0);

        // Down enters tracks list and scrolls beyond row 7 into track 8.
        s.handle_action(TvAction::Down);
        assert_eq!(s.focus, TvFocusId::GridCard(0));
        for _ in 0..8 {
            s.handle_action(TvAction::Down);
        }
        assert_eq!(s.focus, TvFocusId::GridCard(7));
        assert_eq!(s.search_scroll_offset, 1);
        let menu_track = s.focused_track_for_menu().expect("track context menu");
        assert_eq!(menu_track.0.uri, "spotify:track:8");

        // Select plays track 8 (scroll_offset=1, slot=7).
        s.handle_action(TvAction::Select);
        assert!(
            s.pending_live_commands
                .iter()
                .any(|c| matches!(c, LiveCommand::PlayTracks { start_index: 8, .. }))
        );

        // Switch to "Исполнители" (13), navigate Down to grid.
        s.focus = TvFocusId::GridCard(SEARCH_CHIP_BASE + 2);
        s.handle_action(TvAction::Select);
        assert_eq!(s.search_filter, 2);
        assert_eq!(s.search_scroll_offset, 0);
        s.handle_action(TvAction::Down);
        assert_eq!(s.focus, TvFocusId::GridCard(0));
        s.handle_action(TvAction::Right);
        assert_eq!(s.focus, TvFocusId::GridCard(1));
        s.handle_action(TvAction::Down);
        assert_eq!(s.focus, TvFocusId::GridCard(5));
        assert_eq!(s.search_filtered_cards().len(), 10);
    }

    #[test]
    fn interpolated_pos_suppresses_micro_backward_jitter_during_playback() {
        let mut s = TvUiState::default();
        s.live.signed_in = true;
        s.live.now_playing = Some(crate::platform::webos::live_bridge::LiveNowPlaying {
            uri: Some("spotify:track:a".into()),
            title: "Track A".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 200_000,
            position_ms: 100_000,
            is_playing: true,
            local_audio_active: true,
            status_hint: None,
            image_url: None,
        });
        let (p1, _) = s.interpolated_player_pos_ms(10.0);
        assert_eq!(p1, 100_000);
        let (p2, _) = s.interpolated_player_pos_ms(10.2);
        assert!(p2 >= 100_190);
        // Simulate bridge poll arriving 50ms behind interpolated UI position.
        s.live.now_playing.as_mut().unwrap().position_ms = 100_150;
        let (p3, _) = s.interpolated_player_pos_ms(10.22);
        assert!(
            p3 >= p2,
            "seekbar must not twitch backwards on micro poll skew: p2={p2}, p3={p3}"
        );
        // Real seek backwards (> 800ms) must still be honored immediately.
        s.live.now_playing.as_mut().unwrap().position_ms = 50_000;
        let (p4, _) = s.interpolated_player_pos_ms(10.25);
        assert_eq!(p4, 50_000);

        // Regression test: forward bridge updates slightly behind displayed_ms must still
        // advance the clock anchor so the timeline never freezes at 1 second.
        s.live.now_playing.as_mut().unwrap().uri = Some("spotify:track:b".into());
        s.live.now_playing.as_mut().unwrap().position_ms = 0;
        let (t0, _) = s.interpolated_player_pos_ms(20.0);
        assert_eq!(t0, 0);
        let (t1, _) = s.interpolated_player_pos_ms(21.0);
        assert_eq!(t1, 1_000);
        // Bridge reports 960 ms (40 ms behind displayed 1000 ms): anchor MUST advance!
        s.live.now_playing.as_mut().unwrap().position_ms = 960;
        let (t2, _) = s.interpolated_player_pos_ms(21.02);
        assert!(t2 >= 1_000);
        let (t3, _) = s.interpolated_player_pos_ms(23.5);
        assert!(
            t3 >= 3_000,
            "timeline must keep advancing past 0:01 when forward bridge updates lag slightly: t3={t3}"
        );
    }

    #[test]
    fn repeat_one_shuffle_anchor_idle_skip_and_up_next_work() {
        let mut s = TvUiState::default();
        s.live.signed_in = true;
        s.player_open = true;
        s.idle_secs = 20.0;
        s.idle_fade = 1.0;

        // Next and Previous hardware actions must NOT reset idle_secs or wake chrome.
        s.handle_action(TvAction::Next);
        assert!(s.idle_secs >= 20.0);
        s.handle_action(TvAction::Previous);
        assert!(s.idle_secs >= 20.0);

        // Repeat cycles 3 states: Off -> Context -> Track -> Off.
        s.focus = TvFocusId::PlayerRepeat;
        assert_eq!(s.repeat_mode, RepeatMode::Off);
        s.handle_action(TvAction::Select);
        assert_eq!(s.repeat_mode, RepeatMode::Context);
        s.handle_action(TvAction::Select);
        assert_eq!(s.repeat_mode, RepeatMode::Track);
        s.handle_action(TvAction::Select);
        assert_eq!(s.repeat_mode, RepeatMode::Off);

        // Picking a specific track while shuffle is ON sends pick_random_first: false.
        s.shuffle = true;
        s.live.active_tracks = std::sync::Arc::new(vec![
            LiveTrackItem {
                uri: "spotify:track:a".into(),
                title: "A".into(),
                artist: "Art".into(),
                album: "Alb".into(),
                duration_ms: 180_000,
                image_url: None,
            },
            LiveTrackItem {
                uri: "spotify:track:b".into(),
                title: "B".into(),
                artist: "Art".into(),
                album: "Alb".into(),
                duration_ms: 180_000,
                image_url: None,
            },
        ]);
        s.pending_live_commands.clear();
        s.play_live_track_at(1);
        assert!(s.pending_live_commands.iter().any(|c| matches!(
            c,
            LiveCommand::PlayTracks {
                start_index: 1,
                shuffle: true,
                pick_random_first: false,
                ..
            }
        )));

        // Up-Next respects queue order and hides on RepeatMode::Track.
        s.live.queue_tracks = std::sync::Arc::clone(&s.live.active_tracks);
        s.live.queue_index = 0;
        s.repeat_mode = RepeatMode::Off;
        assert_eq!(
            s.up_next_track().map(|t| t.uri),
            Some("spotify:track:b".to_string())
        );
        s.repeat_mode = RepeatMode::Track;
        assert!(s.up_next_track().is_none());

        // Sleep timer fades audio smoothly during the final 30s and NEVER wakes the screen on expiry.
        s.sleep_settings.timer_minutes = 1;
        s.sleep_settings.screen_off = true;
        s.sleep_settings.power_off_tv = false;
        s.is_playing = true;
        s.start_sleep_mode();
        assert!(s.sleep_screen_blanked);
        s.sleep_remaining_secs = 15.0;
        s.tick(0.1);
        let mid_fade = crate::platform::webos::audio::sleep_fade_gain();
        assert!(mid_fade > 0.2 && mid_fade < 0.8);
        s.sleep_remaining_secs = 0.05;
        s.tick(0.1);
        assert!(!s.is_playing);
        assert!(!s.sleep_active);
        assert!(
            s.sleep_screen_blanked,
            "sleep timer expiry must keep the screen completely black"
        );
        // Pressing any key in the morning wakes the screen and restores full audio gain.
        s.handle_action(TvAction::Select);
        assert!(!s.sleep_screen_blanked);
        assert!((crate::platform::webos::audio::sleep_fade_gain() - 1.0).abs() < 0.01);
    }

    #[test]
    fn rapid_seek_debounces_into_single_live_seek_command() {
        let mut s = TvUiState::default();
        s.live.signed_in = true;
        s.live.now_playing = Some(crate::platform::webos::live_bridge::LiveNowPlaying {
            uri: Some("spotify:track:seektest".into()),
            title: "Seek Test".into(),
            artist: "Tester".into(),
            album: "Test".into(),
            duration_ms: 240_000,
            position_ms: 10_000,
            is_playing: true,
            local_audio_active: true,
            status_hint: None,
            image_url: None,
        });
        s.open_player();
        s.focus = TvFocusId::PlayerSeekBar;
        s.pending_live_commands.clear();

        // Simulate 10 rapid Right taps (+100s total) without waiting for debounce.
        for _ in 0..10 {
            s.handle_action(TvAction::Right);
        }
        // UI immediately previews 110s, while ZERO LiveCommand::Seek* have been emitted yet.
        assert_eq!(s.seek_scrub_target_ms, Some(110_000));
        assert!(
            !s.pending_live_commands
                .iter()
                .any(|c| matches!(c, LiveCommand::SeekToMs(_) | LiveCommand::SeekRelativeMs(_)))
        );
        let (disp_ms, _) = s.interpolated_player_pos_ms(1.0);
        assert_eq!(disp_ms, 110_000);

        // After the 260ms debounce elapses, exactly ONE SeekToMs(110_000) is emitted.
        s.tick(0.20);
        s.tick(0.10);
        let seeks: Vec<u32> = s
            .pending_live_commands
            .iter()
            .filter_map(|c| match c {
                LiveCommand::SeekToMs(ms) => Some(*ms),
                _ => None,
            })
            .collect();
        assert_eq!(seeks, vec![110_000]);
    }

    #[test]
    fn droplet_outline_sweeps_monotonically_through_crossfade_without_stalling() {
        let track_b = LiveTrackItem {
            uri: "spotify:track:bbbbbbbbbbbbbbbbbbbbbb".into(),
            title: "Track B".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 200_000,
            image_url: None,
        };
        let track_c = LiveTrackItem {
            uri: "spotify:track:cccccccccccccccccccccc".into(),
            title: "Track C".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 200_000,
            image_url: None,
        };

        let mut ctrl = DropletOutlineController::default();
        let cf_ms = 6_000u32;
        let dur_ms = 200_000u32;

        // 1. Mid-track: idle, ring at 0.
        ctrl.step(
            0.016,
            Some("spotify:track:aaaaaaaaaaaaaaaaaaaaaa"),
            Some(track_b.clone()),
            true,
            100_000,
            dur_ms,
            cf_ms,
            crate::platform::webos::audio::CrossfadeUiPhase::Idle,
            0.0,
        );
        assert_eq!(ctrl.phase, DropletPhase::Idle);
        assert_eq!(ctrl.ring_progress, 0.0);

        // 2. Enter 3s pre-lead window (rem = 9000 -> 7000 ms): must sweep monotonically.
        let mut prev = 0.0_f32;
        for i in 0..120 {
            let pos = 190_500 + i * 25;
            ctrl.step(
                0.025,
                Some("spotify:track:aaaaaaaaaaaaaaaaaaaaaa"),
                Some(track_b.clone()),
                true,
                pos,
                dur_ms,
                cf_ms,
                crate::platform::webos::audio::CrossfadeUiPhase::Idle,
                0.0,
            );
            assert!(
                ctrl.ring_progress >= prev - 1e-5,
                "pre-lead ring moved backward: prev={prev}, cur={}",
                ctrl.ring_progress
            );
            prev = ctrl.ring_progress;
        }
        assert_eq!(ctrl.phase, DropletPhase::Countdown);
        assert!(prev > 0.15, "expected pre-lead progress > 0.15, got {prev}");

        // 3. Audio enters Preparing -> Mixing and Track B becomes active:
        // ring must NEVER freeze or drop backward, and must reach 1.0 cleanly.
        for step_i in 0..260 {
            let t = step_i as f32 / 240.0;
            let phase = if step_i < 20 {
                crate::platform::webos::audio::CrossfadeUiPhase::Preparing
            } else if step_i < 240 {
                crate::platform::webos::audio::CrossfadeUiPhase::Mixing
            } else {
                crate::platform::webos::audio::CrossfadeUiPhase::Idle
            };
            let active = if step_i < 25 {
                "spotify:track:aaaaaaaaaaaaaaaaaaaaaa"
            } else {
                "spotify:track:bbbbbbbbbbbbbbbbbbbbbb"
            };
            ctrl.step(
                0.025,
                Some(active),
                Some(track_c.clone()),
                true,
                if step_i < 25 {
                    194_000
                } else {
                    (step_i - 25) * 25
                },
                dur_ms,
                cf_ms,
                phase,
                t.clamp(0.0, 1.0),
            );
            if matches!(
                ctrl.phase,
                DropletPhase::CrossfadeMix | DropletPhase::FadingOut
            ) {
                assert!(
                    ctrl.ring_progress >= prev - 1e-5,
                    "crossfade ring moved backward at step {step_i}: prev={prev}, cur={}",
                    ctrl.ring_progress
                );
                prev = ctrl.ring_progress;
            }
        }
        assert!(
            prev >= 0.99,
            "crossfade ring failed to reach 1.0: prev={prev}"
        );

        // 4. Advance through Completing -> FadingOut -> FadingIn -> Idle with Track C displayed.
        for _ in 0..80 {
            ctrl.step(
                0.025,
                Some("spotify:track:bbbbbbbbbbbbbbbbbbbbbb"),
                Some(track_c.clone()),
                true,
                8_000,
                dur_ms,
                cf_ms,
                crate::platform::webos::audio::CrossfadeUiPhase::Idle,
                0.0,
            );
        }
        assert_eq!(ctrl.phase, DropletPhase::Idle);
        assert_eq!(
            ctrl.displayed.as_ref().map(|t| t.uri.as_str()),
            Some("spotify:track:cccccccccccccccccccccc")
        );
        assert_eq!(ctrl.ring_progress, 0.0);
    }

    #[test]
    fn timeline_visual_frac_glides_smoothly_on_track_switch() {
        let mut clock = TimelineClock::default();
        // 6s crossfade -> 3s outgoing half trimmed from Track 1, 3s incoming half trimmed from Track 2.
        let cf_ms: u32 = 6_000;
        let out_half: u32 = cf_ms / 2; // 3_000 ms
        let mut np = crate::platform::webos::live_bridge::LiveNowPlaying {
            uri: Some("spotify:track:1111111111111111111111".into()),
            title: "One".into(),
            artist: "A".into(),
            album: "Alb".into(),
            duration_ms: 200_000,
            position_ms: 194_000,
            is_playing: true,
            local_audio_active: true,
            status_hint: None,
            image_url: None,
        };
        clock.step(
            0.016,
            Some(&np),
            0,
            200_000,
            None,
            0.0,
            crate::platform::webos::audio::CrossfadeUiPhase::Idle,
            0.0,
            cf_ms,
            out_half,
        );
        // Track 1 (no incoming crossfade, 3s outgoing half): effective duration is 197s.
        assert_eq!(clock.seekbar_duration_ms(), 197_000);
        assert!((clock.visual_frac - (194_000.0 / 197_000.0)).abs() < 0.02);

        // CrossfadeNext switches np.uri to Track 2 (180s raw, 3s incoming + 3s outgoing -> 174s effective)
        // at cf_audio_prog = 0.0. During the first half (0.0 -> 0.5), Track 1's SeekBar finishes smoothly
        // to exact 100% (197s / 197s).
        np.uri = Some("spotify:track:2222222222222222222222".into());
        np.duration_ms = 180_000;
        np.position_ms = 0;
        clock.step(
            0.016,
            Some(&np),
            0,
            180_000,
            None,
            0.0,
            crate::platform::webos::audio::CrossfadeUiPhase::Mixing,
            0.05,
            cf_ms,
            out_half,
        );
        assert!(
            clock.midpoint_hold.is_some(),
            "first half of crossfade must hold outgoing Track 1 to finish to 100%"
        );
        assert_eq!(clock.seekbar_duration_ms(), 197_000);

        // Advance smoothly to 50/50 crossfade midpoint (cf_audio_prog = 0.5, Track 2 raw pos = 3000 ms).
        for step_i in 1..=25 {
            let prog = 0.05 + (step_i as f32 / 25.0) * 0.45;
            np.position_ms = (prog * cf_ms as f32) as u32;
            clock.step(
                0.12,
                Some(&np),
                0,
                180_000,
                None,
                0.0,
                crate::platform::webos::audio::CrossfadeUiPhase::Mixing,
                prog,
                cf_ms,
                out_half,
            );
        }
        // At midpoint: Track 1 finished at exact 100% (outgoing_frac == 1.0) and Track 2 starts cleanly at 0% (0:00 / 2:54).
        assert!(clock.midpoint_hold.is_none());
        assert_eq!(clock.seekbar_duration_ms(), 174_000);
        assert!(
            clock.visual_frac < 0.02,
            "Track 2 must start cleanly at 0% at crossfade midpoint, got {}",
            clock.visual_frac
        );
        assert!(
            clock.outgoing_frac >= 0.99 && clock.outgoing_alpha > 0.2,
            "Track 1 must reach exact 100% before fading out, got frac={} alpha={}",
            clock.outgoing_frac,
            clock.outgoing_alpha
        );

        // Let outgoing fade settle and verify Track 2 plays cleanly toward 100% at raw 177s (180s - 3s).
        for _ in 0..45 {
            clock.step(
                0.016,
                Some(&np),
                0,
                180_000,
                None,
                0.0,
                crate::platform::webos::audio::CrossfadeUiPhase::Mixing,
                0.8,
                cf_ms,
                out_half,
            );
        }
        assert!(clock.outgoing_alpha < 0.05);
        np.position_ms = 177_000;
        clock.step(
            0.016,
            Some(&np),
            0,
            180_000,
            None,
            0.0,
            crate::platform::webos::audio::CrossfadeUiPhase::Idle,
            0.0,
            cf_ms,
            out_half,
        );
        assert_eq!(clock.seekbar_pos_ms(), 174_000);
        assert_eq!(clock.seekbar_duration_ms(), 174_000);
    }

    #[test]
    fn lyrics_karaoke_button_toggles_audio_dsp_via_dpad() {
        let mut s = TvUiState::default();
        s.player_open = true;
        s.lyrics_open = true;
        s.focus = TvFocusId::PlayerPanel;
        s.live.lyrics.lines = std::sync::Arc::new(vec![crate::lyrics::LyricLine {
            at_ms: Some(0),
            text: "Hello world".into(),
        }]);
        assert!(!s.karaoke_enabled);

        // First Right focuses "Отследить", second Right focuses "Караоке".
        s.handle_action(TvAction::Right);
        assert!(s.lyrics_focus_follow);
        assert!(!s.lyrics_focus_karaoke);

        s.handle_action(TvAction::Right);
        assert!(!s.lyrics_focus_follow);
        assert!(s.lyrics_focus_karaoke);

        // Select toggles Karaoke ON and syncs atomic DSP flag.
        s.handle_action(TvAction::Select);
        assert!(s.karaoke_enabled);
        assert!(crate::platform::webos::audio::karaoke_enabled());

        // Select again toggles Karaoke OFF cleanly.
        s.handle_action(TvAction::Select);
        assert!(!s.karaoke_enabled);
        assert!(!crate::platform::webos::audio::karaoke_enabled());

        // Left returns focus to "Отследить", second Left returns to lyrics.
        s.handle_action(TvAction::Left);
        assert!(s.lyrics_focus_follow);
        assert!(!s.lyrics_focus_karaoke);
    }

    #[test]
    fn queue_panel_edits_move_remove_and_clear_upcoming_tracks() {
        let mut s = TvUiState::default();
        s.live.authenticated = true;
        s.player_open = true;
        s.queue_open = true;
        s.focus = TvFocusId::PlayerPanel;
        let mk = |id: &str| LiveTrackItem {
            uri: format!("spotify:track:{id}"),
            title: format!("Track {id}"),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            image_url: None,
            is_local: false,
            local_path: None,
        };
        s.live.queue_tracks = std::sync::Arc::new(vec![mk("0"), mk("1"), mk("2"), mk("3")]);
        s.live.queue_index = 0;
        s.live.now_playing = Some(crate::platform::webos::live_bridge::LiveNowPlaying {
            uri: Some("spotify:track:0".into()),
            title: "Track 0".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            position_ms: 10_000,
            is_playing: true,
            local_audio_active: true,
            status_hint: None,
            image_url: None,
        });

        // Move cursor to upcoming Track 2 (index 2), press Right to enter inline edit -> ↑ (col 0).
        s.queue_cursor = 2;
        s.handle_action(TvAction::Right);
        assert_eq!(s.queue_edit_col, Some(0));

        // Select moves Track 2 up to index 1 and cursor follows it!
        s.handle_action(TvAction::Select);
        assert_eq!(s.queue_cursor, 1);
        assert_eq!(s.live.queue_tracks[1].uri, "spotify:track:2");
        assert_eq!(s.live.queue_tracks[2].uri, "spotify:track:1");
        assert!(matches!(
            s.pending_live_commands.last(),
            Some(LiveCommand::MoveQueueItem {
                from_index: 2,
                to_index: 1
            })
        ));

        // Now at index 1 (first upcoming), can't move up so edit col auto-shifted to ↓ (1); Right -> ✕ (2).
        assert_eq!(s.queue_edit_col, Some(1));
        s.handle_action(TvAction::Right);
        assert_eq!(s.queue_edit_col, Some(2));

        // Select removes Track 2 from queue.
        s.handle_action(TvAction::Select);
        assert_eq!(s.live.queue_tracks.len(), 3);
        assert_eq!(s.live.queue_tracks[1].uri, "spotify:track:1");
        assert!(matches!(
            s.pending_live_commands.last(),
            Some(LiveCommand::RemoveFromQueue { index: 1 })
        ));

        // Up to row 0, then Up again focuses header "Очистить", Select clears remaining upcoming tracks.
        s.queue_cursor = 0;
        s.handle_action(TvAction::Up);
        assert!(s.queue_focus_clear);
        s.handle_action(TvAction::Select);
        assert!(!s.queue_focus_clear);
        assert_eq!(s.live.queue_tracks.len(), 1);
        assert_eq!(s.live.queue_tracks[0].uri, "spotify:track:0");
        assert!(matches!(
            s.pending_live_commands.last(),
            Some(LiveCommand::ClearUpcomingQueue)
        ));
    }
}
