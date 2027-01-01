mod browse;
mod playback;
mod tick;

use super::*;

#[derive(Default)]
pub struct SearchUiState {
    pub query: String,
    pub filter: u8,
    pub scroll_offset: usize,
    pub kb_open: bool,
    pub kb_ru: bool,
    pub kb_row: usize,
    pub kb_col: usize,
    pub kb_visual: f32,
}

#[derive(Default)]
pub struct ArtistUiState {
    pub disc_filter: u8,
    pub show_all_tracks: bool,
    pub scroll_y: f32,
    pub scroll_target_y: f32,
    pub chip_visual: f32,
}

#[derive(Default)]
pub struct VinylUiState {
    pub open: bool,
    pub angle_rad: f32,
    pub rpm_factor: f32,
    pub tonearm_t: f32,
}

pub struct SleepUiState {
    pub open: bool,
    pub settings: SleepSettings,
    pub active: bool,
    pub screen_blanked: bool,
    pub remaining_secs: f32,
    pub focus_idx: usize,
    pub peak_preview_secs: f32,
    pub(super) fade_gain: f32,
    pub panel_visual: f32,
}

impl Default for SleepUiState {
    fn default() -> Self {
        Self {
            open: false,
            settings: SleepSettings::default(),
            active: false,
            screen_blanked: false,
            remaining_secs: 0.0,
            focus_idx: 0,
            peak_preview_secs: 0.0,
            fade_gain: 1.0,
            panel_visual: 0.0,
        }
    }
}

#[derive(Default)]
pub struct KeymapUiState {
    pub focused: bool,
    pub focus_idx: usize,
    pub col: u8,
    pub scroll: usize,
    pub capture_action: Option<TvAction>,
}

#[derive(Default)]
pub struct CoverCacheState {
    pub textures: CoverTextureMap,
    pub colors: HashMap<String, [[u8; 3]; 2]>,
    pub requested: HashSet<String>,
    pub requested_hq: HashSet<String>,
    pub(super) lru_tick: u64,
    pub(super) last_used: HashMap<String, u64>,
}

pub struct TrackTransState {
    pub progress: f32,
    pub prev_title: String,
    pub prev_sub: String,
    pub prev_cover_url: Option<String>,
    pub last_uri: Option<String>,
    pub last_title: String,
    pub last_sub: String,
    pub last_cover_url: Option<String>,
}

impl Default for TrackTransState {
    fn default() -> Self {
        Self {
            progress: 1.0,
            prev_title: String::new(),
            prev_sub: String::new(),
            prev_cover_url: None,
            last_uri: None,
            last_title: String::new(),
            last_sub: String::new(),
            last_cover_url: None,
        }
    }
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
    pub keymap: KeymapConfig,
    /// Set by `TvAction::ExitApp` so `shell.rs` triggers a clean `LifecycleEvent::Quit`.
    pub exit_requested: bool,
    pub scheduled_timer: ScheduledTrackTimer,
    pub timer_check_accum: f32,
    pub status_toast: Option<(String, f32)>,
    pub track_menu: Option<TrackMenuState>,
    pub player_open: bool,
    pub player_sheet_progress: f32,
    pub target_progress: f32,
    pub idle_secs: f32,
    pub idle_fade: f32,
    pub press_pulse: f32,
    pub backdrop_colors_current: [[f32; 3]; 2],
    pub(super) timeline: TimelineClock,
    pub(super) speaker_clock: SpeakerClockSmoother,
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
    pub(super) visualizer_tex: VisualizerTexSlot,
    pub(super) visualizer_frame_accum: f32,
    pub visualizer_osd_secs: f32,
    pub(super) droplet: DropletOutlineController,
    pub(super) input_active_tail_secs: f32,
    pub current_track_idx: usize,
    pub progress_secs: u32,
    pub track_scroll_offset: usize,
    pub track_scroll_visual: f32,
    pub queue_cursor: usize,
    pub queue_scroll_visual: f32,
    pub muted: bool,
    pub(super) pcm_buf: [f32; 512],
    pub(super) qr_tex: QrTexSlot,
    pub(super) lyrics_galley_cache: LyricsGalleyCache,
    pub(super) last_repeat_at: Option<std::time::Instant>,
    pub(super) nav_history: Vec<TvPage>,
    pub(super) nav_forward: Vec<TvPage>,
    pub(super) pending_shuffle_sync: Option<bool>,
    pub(super) pending_repeat_sync: Option<RepeatMode>,
    pub(super) pending_crossfade_ms_sync: Option<u32>,
    pub(super) pending_crossfade_curve_sync: Option<super::audio::CrossfadeCurve>,
    pub(super) pending_crossfade_silence_sync: Option<bool>,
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
    pub library_chip_visual: f32,
    pub queue_panel_visual: f32,
    pub lyrics_panel_visual: f32,
    /// Track-to-track transition animation (0.0 -> 1.0 over 0.42s).
    pub auth_snapshot: AuthUiSnapshot,
    pub auth_qr: Option<QrMatrix>,
    pub auth_companion_url: Option<String>,
    pub auth_action_pending: Option<TvAuthCommand>,
    pub live: LiveCatalogSnapshot,
    pub pending_live_commands: Vec<LiveCommand>,
    pub search: SearchUiState,
    pub artist: ArtistUiState,
    pub vinyl: VinylUiState,
    pub sleep: SleepUiState,
    pub keymap_ui: KeymapUiState,
    pub covers: CoverCacheState,
    pub track_trans: TrackTransState,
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
            speaker_clock: SpeakerClockSmoother::default(),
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
            visualizer_frame_accum: 1.0,
            visualizer_osd_secs: 0.0,
            droplet: DropletOutlineController::default(),
            input_active_tail_secs: 0.0,
            current_track_idx: 0, // Rosewood — Bonobo
            progress_secs: 83,    // 01:23 / 03:00
            track_scroll_offset: 0,
            track_scroll_visual: 0.0,
            queue_cursor: 0,
            queue_scroll_visual: 0.0,
            muted: false,
            pcm_buf: [0.0; 512],
            qr_tex: QrTexSlot(None),
            lyrics_galley_cache: LyricsGalleyCache::default(),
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
            sidebar_scroll: 0,
            sidebar_scroll_visual: 0.0,
            library_scroll_row: 0,
            library_scroll_visual: 0.0,
            home_shelf_idx: 0,
            home_scroll_y: 0.0,
            home_scroll_target_y: 0.0,
            page_trans_progress: 1.0,
            page_trans_dir: 1.0,
            library_chip_visual: 0.0,
            queue_panel_visual: 0.0,
            lyrics_panel_visual: 0.0,
            auth_snapshot: AuthUiSnapshot::default(),
            auth_qr: None,
            auth_companion_url: None,
            auth_action_pending: None,
            live: LiveCatalogSnapshot::default(),
            pending_live_commands: Vec::new(),
            search: SearchUiState::default(),
            artist: ArtistUiState::default(),
            vinyl: VinylUiState::default(),
            sleep: SleepUiState::default(),
            keymap_ui: KeymapUiState::default(),
            covers: CoverCacheState::default(),
            track_trans: TrackTransState::default(),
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
        self.sleep.settings =
            crate::platform::webos::live_bridge::load_persisted_sleep(&dirs.config);
    }

    pub(in crate::platform::webos::tv_ui) fn persist_and_sync_eq(&mut self) {
        if self.is_live_active() {
            self.pending_live_commands
                .push(LiveCommand::UpdateEq(self.eq_settings));
        }
    }

    pub(in crate::platform::webos::tv_ui) fn persist_and_sync_sleep(&mut self) {
        self.pending_live_commands
            .push(LiveCommand::UpdateSleep(self.sleep.settings));
        self.sync_sleep_peak_limiter();
    }

    pub(in crate::platform::webos::tv_ui) fn set_visualizer_open(&mut self, open: bool) {
        self.visualizer_open = open;
        crate::platform::webos::audio::set_visualizer_active(open);
        if !open {
            self.visualizer_tex.0 = None;
        }
    }

    pub(in crate::platform::webos::tv_ui) fn navigate_to_page(&mut self, target: TvPage) {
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
}
