use super::*;

impl TvUiState {
    pub(super) fn handle_timer_panel_action(&mut self, action: TvAction) -> bool {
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

    pub(super) fn handle_keymap_panel_action(&mut self, action: TvAction) -> bool {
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

    pub(super) fn focused_track_for_menu(&self) -> Option<(LiveTrackItem, Option<String>, bool)> {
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
            TrackMenuAction::PlayAsAmbient,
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

    pub(super) fn handle_track_menu_action(&mut self, action: TvAction) {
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
                    TrackMenuAction::PlayAsAmbient => {
                        if !track.uri.is_empty() {
                            let already_saved =
                                self.live.ambient_tracks.iter().any(|t| t.uri == track.uri);
                            self.pending_live_commands
                                .push(LiveCommand::PlayOrSaveAmbient {
                                    uri: track.uri.clone(),
                                    title: track.title.clone(),
                                    artist: track.artist.clone(),
                                });
                            if already_saved {
                                self.live.ambient_active_uri = Some(track.uri);
                                self.show_toast(format!("Фоновый звук: {}", track.title));
                            } else {
                                self.live.ambient_downloading = Some(track.title.clone());
                                self.show_toast(format!("Сохраняю фон: {}…", track.title));
                            }
                        } else {
                            self.show_toast("Этот трек нельзя поставить фоном");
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
                self.timeline.midpoint_hold = None;
                self.timeline.in_crossfade_track_b = false;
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
                self.timeline.midpoint_hold = None;
                self.timeline.in_crossfade_track_b = false;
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

    pub(super) fn handle_search_keyboard_action(&mut self, action: TvAction) {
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

    pub(super) fn search_kb_row_len(&self, row: usize) -> usize {
        if row < 4 || self.search_kb_ru { 7 } else { 5 }
    }

    pub(super) fn submit_search_query(&mut self) {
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

    fn cycle_ambient_selection(&mut self, forward: bool) {
        let n = self.live.ambient_tracks.len();
        if n == 0 {
            self.show_toast("Откройте меню любого трека → «Играть фоном»");
            return;
        }
        // Index 0 = Off (None), indices 1..=n = saved ambient tracks.
        let total_slots = n + 1;
        let cur_slot = self
            .live
            .ambient_active_uri
            .as_deref()
            .and_then(|u| self.live.ambient_tracks.iter().position(|t| t.uri == u))
            .map_or(0, |i| i + 1);
        let next_slot = if forward {
            (cur_slot + 1) % total_slots
        } else {
            (cur_slot + total_slots - 1) % total_slots
        };
        let next_uri = if next_slot == 0 {
            None
        } else {
            self.live
                .ambient_tracks
                .get(next_slot - 1)
                .map(|t| t.uri.clone())
        };
        self.live.ambient_active_uri = next_uri.clone();
        self.pending_live_commands
            .push(LiveCommand::SelectAmbient { uri: next_uri });
    }

    pub(super) fn handle_sleep_panel_action(&mut self, action: TvAction) -> bool {
        const TIMER_PRESETS: [u32; 6] = [0, 15, 30, 45, 60, 90];
        let max_row = if self.live.ambient_active_uri.is_some() {
            8
        } else {
            7
        };
        if self.sleep_focus_idx > max_row {
            self.sleep_focus_idx = max_row;
        }
        match action {
            TvAction::Up => {
                self.sleep_focus_idx = self.sleep_focus_idx.saturating_sub(1);
                true
            }
            TvAction::Down => {
                if self.sleep_focus_idx < max_row {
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
                6 => {
                    self.cycle_ambient_selection(false);
                    true
                }
                7 => {
                    let cur = if self.live.ambient_volume_pct == 0 {
                        crate::platform::webos::ambient::DEFAULT_AMBIENT_VOLUME_PCT
                    } else {
                        self.live.ambient_volume_pct
                    };
                    let next = cur.saturating_sub(5).max(5);
                    self.live.ambient_volume_pct = next;
                    self.pending_live_commands
                        .push(LiveCommand::SetAmbientVolume(next));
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
                6 => {
                    self.cycle_ambient_selection(true);
                    true
                }
                7 => {
                    let cur = if self.live.ambient_volume_pct == 0 {
                        crate::platform::webos::ambient::DEFAULT_AMBIENT_VOLUME_PCT
                    } else {
                        self.live.ambient_volume_pct
                    };
                    let next = (cur + 5).min(100);
                    self.live.ambient_volume_pct = next;
                    self.pending_live_commands
                        .push(LiveCommand::SetAmbientVolume(next));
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
                    5 => {
                        // Row 5: live 4-second preview of the configured peak ceiling
                        self.sleep_peak_preview_secs = 4.0;
                        self.sync_sleep_peak_limiter();
                    }
                    6 => {
                        if self.live.ambient_active_uri.is_some() {
                            self.live.ambient_active_uri = None;
                            self.pending_live_commands
                                .push(LiveCommand::SelectAmbient { uri: None });
                        } else if let Some(first) = self.live.ambient_tracks.first() {
                            let uri = first.uri.clone();
                            self.live.ambient_active_uri = Some(uri.clone());
                            self.pending_live_commands
                                .push(LiveCommand::SelectAmbient { uri: Some(uri) });
                        } else {
                            self.show_toast("Откройте меню любого трека → «Играть фоном»");
                        }
                    }
                    7 => {
                        let cur = if self.live.ambient_volume_pct == 0 {
                            crate::platform::webos::ambient::DEFAULT_AMBIENT_VOLUME_PCT
                        } else {
                            self.live.ambient_volume_pct
                        };
                        let next = match cur {
                            0..=30 => 45,
                            31..=55 => 65,
                            56..=75 => 85,
                            _ => 25,
                        };
                        self.live.ambient_volume_pct = next;
                        self.pending_live_commands
                            .push(LiveCommand::SetAmbientVolume(next));
                    }
                    _ => {
                        if let Some(uri) = self.live.ambient_active_uri.take() {
                            self.live.ambient_tracks.retain(|t| t.uri != uri);
                            self.pending_live_commands
                                .push(LiveCommand::DeleteAmbient(uri));
                            self.sleep_focus_idx = 6;
                            self.show_toast("Фоновый трек удалён");
                        }
                    }
                }
                true
            }
            _ => false,
        }
    }

    pub(super) fn handle_browse_action(&mut self, action: TvAction) {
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

    pub(super) fn search_filtered_cards(&self) -> &[LiveCardItem] {
        match self.search_filter {
            2 => &self.live.search.artists,
            3 => &self.live.search.albums,
            4 => &self.live.search.playlists,
            _ => &[],
        }
    }

    pub(super) fn activate_search_result(&mut self, idx: u8) {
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

    pub(super) fn play_search_track(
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
    pub(super) fn handle_playback_panel_action(&mut self, action: TvAction) -> bool {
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

    pub(super) fn any_player_panel_open(&self) -> bool {
        self.queue_open || self.lyrics_open || self.sleep_open
    }

    pub(super) fn return_from_player_panel(&mut self) {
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

    pub(super) fn live_queue_playing_index(&self) -> usize {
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

    pub(super) fn queue_has_upcoming(&self) -> bool {
        self.is_live_active()
            && self.live.queue_tracks.len() > self.live_queue_playing_index().saturating_add(1)
    }

    pub(super) fn move_queue_item(&mut self, from_idx: usize, to_idx: usize) {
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

    pub(super) fn remove_queue_item(&mut self, idx: usize) {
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

    pub(super) fn clear_upcoming_queue(&mut self) {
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

    pub(super) fn apply_eq_preset(&mut self, preset_idx: usize) {
        let count = crate::eq::PRESETS.len();
        self.eq_preset_idx = preset_idx % count;
        let preset = crate::eq::PRESETS[self.eq_preset_idx];
        self.eq_settings.bands_db = preset.bands_db;
        self.eq_settings.on = true;
        self.persist_and_sync_eq();
    }

    pub(super) fn persist_and_sync_auto_eq(&mut self) {
        self.auto_eq_config = self.auto_eq_config.clamped();
        crate::platform::webos::auto_eq::set_auto_eq_config(self.auto_eq_config);
        self.persist_and_sync_eq();
    }

    pub(super) fn adjust_eq_band(&mut self, delta_db: f32) {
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

    pub(super) fn handle_player_action(&mut self, action: TvAction) {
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
