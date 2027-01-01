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

    pub(super) fn persist_and_sync_eq(&mut self) {
        if self.is_live_active() {
            self.pending_live_commands
                .push(LiveCommand::UpdateEq(self.eq_settings));
        }
    }

    pub(super) fn persist_and_sync_sleep(&mut self) {
        self.pending_live_commands
            .push(LiveCommand::UpdateSleep(self.sleep.settings));
        self.sync_sleep_peak_limiter();
    }

    pub(super) fn set_visualizer_open(&mut self, open: bool) {
        self.visualizer_open = open;
        crate::platform::webos::audio::set_visualizer_active(open);
        if !open {
            self.visualizer_tex.0 = None;
        }
    }

    pub(super) fn navigate_to_page(&mut self, target: TvPage) {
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
        self.covers.textures.clear();
        self.covers.requested.clear();
        self.covers.requested_hq.clear();
        self.covers.last_used.clear();
        self.visualizer_tex.0 = None;
        self.qr_tex.0 = None;
        self.lyrics_galley_cache = LyricsGalleyCache::default();
    }

    /// Evicts least-recently-used album art textures when `live_covers` exceeds `max_entries`.
    pub fn evict_lru_covers(&mut self, max_entries: usize) {
        self.evict_covers_for_vram_budget(6, max_entries);
    }

    /// Byte-weighted LRU cover eviction for Mali-400 VRAM pressure (`tex_report.over_budget`),
    /// computing actual `[w, h] * 4` RGBA8 texture bytes and evicting oldest covers until
    /// total cover VRAM is under `target_bytes` (preserving at least 2 active covers).
    pub fn evict_covers_until_under_bytes(&mut self, target_bytes: usize) {
        let mut total_bytes: usize = self
            .covers
            .textures
            .values()
            .map(|h| {
                let [w, hh] = h.resolution();
                w.saturating_mul(hh).saturating_mul(4)
            })
            .sum();
        if total_bytes <= target_bytes {
            return;
        }
        let mut entries: Vec<(String, u64, usize)> = self
            .covers
            .textures
            .iter()
            .map(|(k, h)| {
                let [w, hh] = h.resolution();
                let bytes = w.saturating_mul(hh).saturating_mul(4);
                (
                    k.clone(),
                    self.covers.last_used.get(k).copied().unwrap_or(0),
                    bytes,
                )
            })
            .collect();
        entries.sort_unstable_by_key(|(_, tick, _)| *tick);
        for (url, _, bytes) in entries {
            if total_bytes <= target_bytes || self.covers.textures.len() <= 2 {
                break;
            }
            self.covers.textures.remove(&url);
            self.covers.last_used.remove(&url);
            self.covers.requested.remove(&url);
            self.covers.requested_hq.remove(&url);
            total_bytes = total_bytes.saturating_sub(bytes);
        }
    }

    /// Dual-tier VRAM-safe LRU cover eviction for Mali-400 (48 MiB VRAM ceiling):
    /// - Caps high-resolution (`> 256px`, e.g. `640×640` = 1.64 MiB) covers at `max_hq`
    ///   (max ~9.8 MiB VRAM while keeping full 640×640 quality for current/prev/next tracks).
    /// - Caps total cached covers (thumbnails + HQ) at `max_total`.
    pub fn evict_covers_for_vram_budget(&mut self, max_hq: usize, max_total: usize) {
        const HQ_SIDE_THRESHOLD: usize = 256;
        // 1. Cap HQ (>256px) textures separately so 640×640 covers never exhaust Mali-400 VRAM.
        let mut hq_entries: Vec<(String, u64)> = self
            .covers
            .textures
            .iter()
            .filter(|(_, h)| {
                let [w, hh] = h.resolution();
                w.max(hh) > HQ_SIDE_THRESHOLD
            })
            .map(|(k, _)| {
                (
                    k.clone(),
                    self.covers.last_used.get(k).copied().unwrap_or(0),
                )
            })
            .collect();
        if hq_entries.len() > max_hq {
            hq_entries.sort_unstable_by_key(|(_, tick)| *tick);
            let to_remove = hq_entries.len().saturating_sub(max_hq);
            for (url, _) in hq_entries.into_iter().take(to_remove) {
                self.covers.textures.remove(&url);
                self.covers.last_used.remove(&url);
                self.covers.requested.remove(&url);
                self.covers.requested_hq.remove(&url);
            }
        }
        // 2. Cap total cover entries (thumbnails + HQ).
        if self.covers.textures.len() <= max_total {
            return;
        }
        let mut entries: Vec<(String, u64)> = self
            .covers
            .textures
            .keys()
            .map(|k| {
                (
                    k.clone(),
                    self.covers.last_used.get(k).copied().unwrap_or(0),
                )
            })
            .collect();
        entries.sort_unstable_by_key(|(_, tick)| *tick);
        let to_remove = self.covers.textures.len().saturating_sub(max_total);
        for (url, _) in entries.into_iter().take(to_remove) {
            self.covers.textures.remove(&url);
            self.covers.last_used.remove(&url);
            self.covers.requested.remove(&url);
            self.covers.requested_hq.remove(&url);
        }
    }

    pub(super) fn sync_sleep_peak_limiter(&self) {
        let active = self.sleep.peak_preview_secs > 0.0
            || (self.sleep.active && self.sleep.settings.peak_limit_on);
        crate::platform::webos::audio::set_sleep_peak_cap(
            active,
            self.sleep.settings.peak_ceiling_linear(),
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

    pub(super) fn up_next_live_ref(&self) -> Option<&LiveTrackItem> {
        if self.repeat_mode == RepeatMode::Track || !self.is_live_active() {
            return None;
        }
        let total = self.live.queue_tracks.len();
        if total <= 1 {
            return None;
        }
        let cur_idx = self
            .display_now_playing()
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

    pub(super) fn scrub_seek_by(&mut self, delta_ms: i64) {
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

    pub(super) fn commit_pending_seek(&mut self) {
        const SEEK_COMMIT_HOLD_SECS: f32 = 1.80;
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
    pub(super) fn active_crossfade_out_trim_ms(&self, raw_dur_ms: u32, cf_ms: u32) -> u32 {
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

    pub(super) fn step_timeline(&mut self, dt: f32, cf: super::audio::CrossfadeTelemetry) {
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
        let cf_for_trim = if cf.duration_ms > 0 {
            cf.duration_ms
        } else {
            cf.configured_ms
        };
        let out_trim_ms = self.active_crossfade_out_trim_ms(raw_dur_ms, cf_for_trim);
        let clear_scrub = self.timeline.step(
            dt,
            self.live.now_playing.as_ref(),
            fallback_pos_ms,
            fallback_dur_ms,
            self.seek_scrub_target_ms,
            self.seek_scrub_debounce_secs,
            cf,
            out_trim_ms,
            self.repeat_mode == RepeatMode::Track,
        );
        if clear_scrub {
            self.seek_scrub_target_ms = None;
            self.seek_scrub_debounce_secs = 0.0;
            self.seek_commit_hold_secs = 0.0;
        }
    }

    /// 60fps smooth millisecond playback position for timeline unit tests.
    #[cfg(test)]
    pub(super) fn interpolated_player_pos_ms(&mut self, now_time: f64) -> (u32, u32) {
        let dt = match self.timeline.last_eval_time {
            Some(prev) => (now_time - prev).clamp(0.0, 10.0) as f32,
            None => 0.0,
        };
        self.timeline.last_eval_time = Some(now_time);
        let mut cf = super::audio::crossfade_telemetry();
        cf.configured_ms = 0;
        cf.duration_ms = 0;
        self.step_timeline(dt, cf);
        (self.timeline.pos_ms(), self.timeline.duration_ms)
    }

    pub(super) fn apply_output_gain(&self) {
        let gain = if self.muted {
            0.0
        } else {
            self.sleep.fade_gain
        };
        crate::platform::webos::audio::set_sleep_fade_gain(gain);
    }

    pub fn start_sleep_mode(&mut self) {
        if self.visualizer_open {
            self.set_visualizer_open(false);
        }
        self.sleep.active = true;
        self.sleep.remaining_secs = (self.sleep.settings.timer_minutes as f32) * 60.0;
        self.sleep.fade_gain = 1.0;
        self.apply_output_gain();
        self.sync_sleep_peak_limiter();
        if self.sleep.settings.screen_off {
            self.sleep.screen_blanked = true;
            crate::platform::webos::live_bridge::webos_turn_screen(false);
        }
    }

    pub fn stop_sleep_mode(&mut self) {
        let was_blanked = self.sleep.screen_blanked;
        self.sleep.active = false;
        self.sleep.screen_blanked = false;
        self.sleep.remaining_secs = 0.0;
        self.sleep.fade_gain = 1.0;
        self.apply_output_gain();
        self.sync_sleep_peak_limiter();
        if was_blanked {
            crate::platform::webos::live_bridge::webos_turn_screen(true);
        }
    }

    pub(super) fn current_playback_pos_ms(&self) -> u32 {
        self.live
            .now_playing
            .as_ref()
            .map(|n| n.position_ms)
            .unwrap_or_else(|| self.progress_secs.saturating_mul(1000))
    }

    pub(super) fn current_lyrics_active_line(&self) -> usize {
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
        let track_trans_moving = self.track_trans.progress < 0.999;
        let page_scroll_moving = (self.home_scroll_y - self.home_scroll_target_y).abs() > 0.5
            || (self.artist.scroll_y - self.artist.scroll_target_y).abs() > 0.5
            || (self.sidebar_scroll_visual - self.sidebar_scroll as f32).abs() > 0.004
            || (self.library_scroll_visual - self.library_scroll_row as f32).abs() > 0.004;
        let chip_target = match self.library_chip {
            LibraryChip::Playlists => 0.0,
            LibraryChip::Albums => 1.0,
            LibraryChip::Artists => 2.0,
        };
        let fluid_ui_moving = self.page_trans_progress < 0.999
            || (self.artist.chip_visual - f32::from(self.artist.disc_filter)).abs() > 0.004
            || (self.library_chip_visual - chip_target).abs() > 0.004
            || (self.queue_panel_visual - if self.queue_open { 1.0 } else { 0.0 }).abs() > 0.004
            || (self.sleep.panel_visual - if self.sleep.open { 1.0 } else { 0.0 }).abs() > 0.004
            || (self.lyrics_panel_visual - if self.lyrics_open { 1.0 } else { 0.0 }).abs() > 0.004
            || (self.search.kb_visual - if self.search.kb_open { 1.0 } else { 0.0 }).abs() > 0.004
            || fluid_focus_is_animating();
        let cf_phase = super::audio::crossfade_telemetry().phase;
        let timeline_60fps_active = self.player_open
            && self.is_playing
            && !self.sleep.screen_blanked
            && !self.visualizer_open;
        let droplet_animating = timeline_60fps_active
            || self.droplet.is_animating()
            || self.timeline.is_visual_settling()
            || self.seek_scrub_debounce_secs > 0.0
            || track_trans_moving
            || page_scroll_moving
            || fluid_ui_moving
            || cf_phase != super::audio::CrossfadeUiPhase::Idle
            || (self.vinyl.open
                && (self.is_playing
                    || self.vinyl.rpm_factor > 0.005
                    || (self.vinyl.tonearm_t > 0.005 && self.vinyl.tonearm_t < 0.995)));
        sheet_moving
            || idle_moving
            || track_scroll_moving
            || queue_scroll_moving
            || droplet_animating
            || self.lyrics_animating
            || self.input_active_tail_secs > 0.0
            || self.visualizer_open
            || self.press_pulse > 0.001
            || self.sleep.peak_preview_secs > 0.0
    }

    #[must_use]
    pub(super) fn should_idle_fade(&self) -> bool {
        const IDLE_FADE_DELAY_SECS: f32 = 15.0;
        self.player_open
            && !self.queue_open
            && !self.sleep.open
            && !self.sleep.screen_blanked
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
        if self.vinyl.open {
            let target_rpm = if self.is_playing { 1.0_f32 } else { 0.0_f32 };
            let rpm_rate = if self.is_playing { 3.2 } else { 2.2 };
            self.vinyl.rpm_factor +=
                (target_rpm - self.vinyl.rpm_factor) * (1.0 - (-dt * rpm_rate).exp());
            if (target_rpm - self.vinyl.rpm_factor).abs() < 0.002 {
                self.vinyl.rpm_factor = target_rpm;
            }
            const RAD_PER_SEC_33_RPM: f32 = std::f32::consts::TAU * (33.333_332 / 60.0);
            self.vinyl.angle_rad = (self.vinyl.angle_rad
                + dt * RAD_PER_SEC_33_RPM * self.vinyl.rpm_factor)
                .rem_euclid(std::f32::consts::TAU);
            let target_arm = if self.is_playing { 1.0_f32 } else { 0.0_f32 };
            self.vinyl.tonearm_t += (target_arm - self.vinyl.tonearm_t) * (1.0 - (-dt * 5.0).exp());
            if (target_arm - self.vinyl.tonearm_t).abs() < 0.002 {
                self.vinyl.tonearm_t = target_arm;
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
                    if self.sleep.screen_blanked {
                        self.sleep.screen_blanked = false;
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
        let artist_diff = self.artist.scroll_target_y - self.artist.scroll_y;
        if artist_diff.abs() <= 0.5 {
            self.artist.scroll_y = self.artist.scroll_target_y;
        } else {
            self.artist.scroll_y += artist_diff * page_scroll_alpha;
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
            &mut self.artist.chip_visual,
            f32::from(self.artist.disc_filter),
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
            &mut self.sleep.panel_visual,
            if self.sleep.open { 1.0 } else { 0.0 },
            16.0,
        );
        damp_val(
            &mut self.lyrics_panel_visual,
            if self.lyrics_open { 1.0 } else { 0.0 },
            16.0,
        );
        damp_val(
            &mut self.search.kb_visual,
            if self.search.kb_open { 1.0 } else { 0.0 },
            18.0,
        );
        if self.page_trans_progress < 1.0 {
            self.page_trans_progress = (self.page_trans_progress + dt / 0.22).min(1.0);
        }
        tick_fluid_focus(dt);

        // Single-source-of-truth 60 FPS speaker-locked timeline + Up-Next droplet & outline update.
        let playing_now = self
            .live
            .now_playing
            .as_ref()
            .map(|np| np.is_playing)
            .unwrap_or(self.is_playing);
        let mut cf = self.speaker_clock.sample(dt, playing_now);
        if self.is_live_active() {
            cf.configured_ms = self.live.crossfade_ms;
            if !cf.speaker_locked {
                cf.duration_ms = self.live.crossfade_ms;
            }
        }
        self.step_timeline(dt, cf);

        // Track-to-track transition animation trigger & progress (0.0 -> 1.0 over 0.42s),
        // driven by `display_now_playing()` so player & lyrics animate at the exact 50/50 midpoint.
        if let Some(np) = self.display_now_playing().cloned() {
            let cur_uri = np.uri.as_deref();
            if cur_uri.is_some() && cur_uri != self.track_trans.last_uri.as_deref() {
                if self.track_trans.last_uri.is_some() {
                    self.track_trans.prev_title = self.track_trans.last_title.clone();
                    self.track_trans.prev_sub = self.track_trans.last_sub.clone();
                    self.track_trans.prev_cover_url = self.track_trans.last_cover_url.clone();
                    self.track_trans.progress = 0.0;
                }
                self.track_trans.last_uri = np.uri.clone();
                self.track_trans.last_title = np.title.clone();
                self.track_trans.last_sub = if np.album.is_empty() {
                    np.artist.clone()
                } else {
                    format!("{} · {}", np.artist, np.album)
                };
                self.track_trans.last_cover_url = np.image_url.clone();
            }
        }
        if self.track_trans.progress < 1.0 {
            self.track_trans.progress = (self.track_trans.progress + dt / 0.42).min(1.0);
        }
        let active_uri_owned = self.display_now_playing().and_then(|np| np.uri.clone());
        let up_next_candidate = if self.is_live_active() {
            self.up_next_live_ref().cloned()
        } else {
            self.up_next_track()
        };
        self.droplet.step(
            dt,
            active_uri_owned.as_deref(),
            up_next_candidate,
            playing_now,
            self.timeline.pos_ms(),
            self.timeline.duration_ms,
            cf,
        );

        // Smooth idle UI fade-out after 15 seconds of inactivity in the player / lyrics view.
        if self.player_open
            && !self.queue_open
            && !self.sleep.open
            && !self.visualizer_open
            && !self.sleep.screen_blanked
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
        if self.sleep.peak_preview_secs > 0.0 {
            self.sleep.peak_preview_secs = (self.sleep.peak_preview_secs - dt).max(0.0);
            if self.sleep.peak_preview_secs <= 0.0 {
                self.sync_sleep_peak_limiter();
            }
        }

        // Active sleep timer countdown: smooth 30-second audio fade-out, then pause
        // cleanly while KEEPING the screen completely dark (never waking the panel!).
        if self.sleep.active && self.sleep.settings.timer_minutes > 0 {
            const SLEEP_FADE_WINDOW_SECS: f32 = 30.0;
            self.sleep.remaining_secs = (self.sleep.remaining_secs - dt).max(0.0);
            if self.sleep.remaining_secs <= SLEEP_FADE_WINDOW_SECS {
                let t = (self.sleep.remaining_secs / SLEEP_FADE_WINDOW_SECS).clamp(0.0, 1.0);
                let fade = 0.5 - 0.5 * (t * std::f32::consts::PI).cos();
                self.sleep.fade_gain = fade;
                self.apply_output_gain();
            } else {
                self.sleep.fade_gain = 1.0;
                self.apply_output_gain();
            }
            if self.sleep.remaining_secs <= 0.0 {
                self.is_playing = false;
                if self.is_live_active() {
                    self.pending_live_commands.push(LiveCommand::Pause);
                }
                self.sleep.active = false;
                self.sleep.remaining_secs = 0.0;
                self.sync_sleep_peak_limiter();
                // Keep the display pitch black (or hardware-blanked) until the user wakes it.
                let was_blanked = self.sleep.screen_blanked;
                self.sleep.screen_blanked = true;
                if self.sleep.settings.power_off_tv {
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

    /// Returns the track metadata currently displayed on the player screen.
    /// During the first half of a crossfade (`midpoint_hold`), holds the outgoing Track 1
    /// so cover/title/backdrop switch at the exact 50/50 transition midpoint.
    #[must_use]
    pub(super) fn display_now_playing(
        &self,
    ) -> Option<&crate::platform::webos::live_bridge::LiveNowPlaying> {
        if let Some(ref hold) = self.timeline.midpoint_hold
            && let Some(ref out_np) = hold.outgoing_np
        {
            return Some(out_np);
        }
        self.live.now_playing.as_ref()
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

    pub(super) fn live_library_cards_arc(&self) -> Arc<Vec<LiveCardItem>> {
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

    pub(super) fn touch_cover_lru(&mut self, url: &str) {
        self.covers.lru_tick = self.covers.lru_tick.wrapping_add(1);
        let tick = self.covers.lru_tick;
        if let Some(slot) = self.covers.last_used.get_mut(url) {
            *slot = tick;
        } else {
            self.covers.last_used.insert(url.to_string(), tick);
        }
    }

    pub fn resolve_cover(
        &mut self,
        url: Option<&str>,
        fallback: &TextureHandle,
    ) -> egui::TextureId {
        if let Some(u) = url.filter(|s| !s.trim().is_empty()) {
            if let Some(handle) = self.covers.textures.get(u) {
                let id = handle.id();
                self.touch_cover_lru(u);
                return id;
            }
            if self.covers.requested.insert(u.to_string()) {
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
            if self.covers.requested_hq.insert(u.to_string()) {
                self.pending_live_commands
                    .push(LiveCommand::RequestCoverHighRes(u.to_string()));
            }
            if let Some(handle) = self.covers.textures.get(u) {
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
    pub(super) fn home_shelf_meta(&self) -> Vec<(&'static str, u8, bool)> {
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
    pub(super) fn home_shelves(&self) -> Vec<(&'static str, Vec<LiveCardItem>, bool, bool)> {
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
    pub(super) fn artist_disc_matches(item: &LiveCardItem, filter: u8) -> bool {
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
    pub(super) fn filtered_artist_discography_count(&self) -> usize {
        self.live
            .active_artist_albums
            .iter()
            .filter(|item| Self::artist_disc_matches(item, self.artist.disc_filter))
            .take(25)
            .count()
    }

    /// Returns the `idx`-th matching artist discography item without cloning the list.
    pub(super) fn filtered_artist_discography_get(&self, idx: usize) -> Option<&LiveCardItem> {
        self.live
            .active_artist_albums
            .iter()
            .filter(|item| Self::artist_disc_matches(item, self.artist.disc_filter))
            .take(25)
            .nth(idx)
    }

    pub(super) fn artist_visible_track_count(&self) -> usize {
        let total = self.live.active_tracks.len();
        if self.artist.show_all_tracks {
            total.min(10)
        } else {
            total.min(5)
        }
    }

    pub(super) fn open_live_card(&mut self, card: &LiveCardItem) {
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
                self.artist.disc_filter = 0;
                self.artist.show_all_tracks = false;
                self.artist.scroll_y = 0.0;
                self.artist.scroll_target_y = 0.0;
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

    pub(super) fn play_live_track_at(&mut self, idx: usize) {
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

    pub(super) fn play_active_shuffled(&mut self) {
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
        self.keymap_ui.capture_action.is_some()
    }

    /// Binds a captured physical [`RemoteKey`] to the currently selected action and persists it.
    pub fn capture_keymap_button(&mut self, key: RemoteKey) {
        let Some(action) = self.keymap_ui.capture_action.take() else {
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
        if self.vinyl.open {
            self.vinyl.open = false;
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
            self.sleep.open = false;
            self.vinyl.open = true;
            self.vinyl.tonearm_t = if self.is_playing { 0.15 } else { 0.0 };
        }
    }
}
