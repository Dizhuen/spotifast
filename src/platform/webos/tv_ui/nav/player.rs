use super::super::*;

impl TvUiState {
    pub(in crate::platform::webos::tv_ui) fn any_player_panel_open(&self) -> bool {
        self.queue_open || self.lyrics_open || self.sleep.open
    }

    pub(in crate::platform::webos::tv_ui) fn return_from_player_panel(&mut self) {
        self.lyrics_focus_follow = false;
        self.lyrics_focus_karaoke = false;
        self.queue_edit_col = None;
        self.queue_focus_clear = false;
        self.focus = if self.queue_open {
            TvFocusId::PlayerQueue
        } else if self.lyrics_open {
            TvFocusId::PlayerLyrics
        } else if self.sleep.open {
            TvFocusId::PlayerSleep
        } else {
            TvFocusId::PlayerPlayPause
        };
    }

    pub fn toggle_karaoke(&mut self) {
        self.karaoke_enabled = !self.karaoke_enabled;
        crate::platform::webos::audio::set_karaoke_enabled(self.karaoke_enabled);
    }

    pub(in crate::platform::webos::tv_ui) fn live_queue_playing_index(&self) -> usize {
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

    pub(in crate::platform::webos::tv_ui) fn queue_has_upcoming(&self) -> bool {
        self.is_live_active()
            && self.live.queue_tracks.len() > self.live_queue_playing_index().saturating_add(1)
    }

    pub(in crate::platform::webos::tv_ui) fn move_queue_item(
        &mut self,
        from_idx: usize,
        to_idx: usize,
    ) {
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

    pub(in crate::platform::webos::tv_ui) fn remove_queue_item(&mut self, idx: usize) {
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

    pub(in crate::platform::webos::tv_ui) fn clear_upcoming_queue(&mut self) {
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

    pub(in crate::platform::webos::tv_ui) fn apply_eq_preset(&mut self, preset_idx: usize) {
        let count = crate::eq::PRESETS.len();
        self.eq_preset_idx = preset_idx % count;
        let preset = crate::eq::PRESETS[self.eq_preset_idx];
        self.eq_settings.bands_db = preset.bands_db;
        self.eq_settings.on = true;
        self.persist_and_sync_eq();
    }

    pub(in crate::platform::webos::tv_ui) fn persist_and_sync_auto_eq(&mut self) {
        self.auto_eq_config = self.auto_eq_config.clamped();
        crate::platform::webos::auto_eq::set_auto_eq_config(self.auto_eq_config);
        self.persist_and_sync_eq();
    }

    pub(in crate::platform::webos::tv_ui) fn adjust_eq_band(&mut self, delta_db: f32) {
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

    pub(in crate::platform::webos::tv_ui) fn handle_player_action(&mut self, action: TvAction) {
        if self.focus == TvFocusId::PlayerPanel {
            if self.sleep.open {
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
                    self.sleep.open = false;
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
                    self.sleep.open = false;
                    self.lyrics_focus_follow = false;
                    if self.queue_open {
                        self.queue_cursor = self.live.queue_index;
                        self.focus = TvFocusId::PlayerPanel;
                    }
                }
                TvFocusId::PlayerLyrics => {
                    self.lyrics_open = !self.lyrics_open;
                    self.queue_open = false;
                    self.sleep.open = false;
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
                    self.sleep.open = false;
                    self.lyrics_focus_follow = false;
                }
                TvFocusId::PlayerSleep => {
                    self.sleep.open = !self.sleep.open;
                    self.queue_open = false;
                    self.lyrics_open = false;
                    self.lyrics_focus_follow = false;
                    if self.sleep.open {
                        self.sleep.focus_idx = 0;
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
