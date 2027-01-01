mod browse;
mod context_menu;
mod player;
mod search;
mod settings;

use super::*;

impl TvUiState {
    pub fn handle_action(&mut self, action: TvAction) {
        self.handle_action_with_repeat(action, false);
    }

    /// Returns `true` when long-pressing OK on the current focus target should open
    /// the Track Context Menu (track rows, queue rows, fullscreen player, mini-player droplet).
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
        if self.sleep.screen_blanked {
            self.note_user_activity();
            self.sleep.screen_blanked = false;
            if !self.sleep.active {
                self.sleep.fade_gain = 1.0;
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
                self.search.kb_open = true;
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
                    self.sleep.open = false;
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
                    self.sleep.open = false;
                    self.lyrics_open = true;
                    self.lyrics_following = true;
                    self.lyrics_focus_follow = false;
                    self.focus = TvFocusId::PlayerPanel;
                    self.trigger_lyrics_fetch();
                } else if self.lyrics_open {
                    self.lyrics_open = false;
                    self.queue_open = false;
                    self.sleep.open = false;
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
                        self.sleep.open = false;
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
                self.vinyl.open = false;
                self.lyrics_open = !self.lyrics_open;
                if self.lyrics_open {
                    self.queue_open = false;
                    self.sleep.open = false;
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
                self.vinyl.open = false;
                let next = !self.visualizer_open;
                self.set_visualizer_open(next);
                if next {
                    self.queue_open = false;
                    self.lyrics_open = false;
                    self.sleep.open = false;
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
                    self.vinyl.open = false;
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
                self.sleep.screen_blanked = !self.sleep.screen_blanked;
                crate::platform::webos::live_bridge::webos_turn_screen(!self.sleep.screen_blanked);
                return;
            }
            _ => {}
        }

        if self.vinyl.open {
            match action {
                TvAction::Back => {
                    self.vinyl.open = false;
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
        } else if self.search.kb_open {
            self.handle_search_keyboard_action(action);
        } else {
            self.handle_browse_action(action);
        }
    }
}
