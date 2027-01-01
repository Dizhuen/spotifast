use super::super::*;

impl TvUiState {
    pub(in crate::platform::webos::tv_ui) fn handle_browse_action(&mut self, action: TvAction) {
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
        if self.page == TvPage::Settings && self.keymap_ui.focused {
            if matches!(action, TvAction::Back) || !self.handle_keymap_panel_action(action) {
                self.keymap_ui.focused = false;
                self.keymap_ui.capture_action = None;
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
                            self.focus = TvFocusId::GridCard(11 + self.artist.disc_filter.min(3));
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
                                    TvFocusId::GridCard(11 + self.artist.disc_filter.min(3));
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
                            TvFocusId::GridCard(SEARCH_CHIP_BASE + self.search.filter.min(4));
                        if (SEARCH_CHIP_BASE..SEARCH_CHIP_BASE + SEARCH_CHIP_COUNT).contains(&idx) {
                            self.focus = TvFocusId::TopSearch;
                        } else if self.search.filter == 0 {
                            if idx <= 1 {
                                self.focus = active_chip;
                            } else if idx <= 4 {
                                self.focus = TvFocusId::GridCard(idx - 1);
                            } else {
                                self.focus = TvFocusId::GridCard(0);
                            }
                        } else if self.search.filter == 1 {
                            if idx == 0 {
                                if self.search.scroll_offset > 0 {
                                    self.search.scroll_offset -= 1;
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
                            } else if self.search.scroll_offset > 0 {
                                self.search.scroll_offset -= 1;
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
                            TvFocusId::GridCard(SEARCH_CHIP_BASE + self.search.filter.min(4))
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
                        TvFocusId::GridCard(SEARCH_CHIP_BASE + self.search.filter.min(4))
                    } else {
                        TvFocusId::GridCard(2)
                    };
                }
                TvFocusId::TopPlayerDroplet => {
                    self.focus =
                        if matches!(self.page, TvPage::Playlist | TvPage::Album | TvPage::Artist) {
                            TvFocusId::ActionPlay
                        } else if self.page == TvPage::Search {
                            TvFocusId::GridCard(SEARCH_CHIP_BASE + self.search.filter.min(4))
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
                                    TvFocusId::GridCard(11 + self.artist.disc_filter.min(3));
                            } else if has_rel {
                                self.focus = TvFocusId::GridCard(40);
                            }
                        } else if idx == 10 {
                            if has_disc {
                                self.focus =
                                    TvFocusId::GridCard(11 + self.artist.disc_filter.min(3));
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
                        } else if self.search.filter == 0 {
                            if idx == 0 {
                                self.focus = TvFocusId::GridCard(5);
                            } else if (1..4).contains(&idx) {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else if idx == 4 {
                                self.focus = TvFocusId::GridCard(5);
                            }
                        } else if self.search.filter == 1 {
                            let total = self.live.search.tracks.len();
                            let vis = total
                                .saturating_sub(self.search.scroll_offset)
                                .min(SEARCH_TRACK_ROWS);
                            if (idx as usize) + 1 < vis {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else if self.search.scroll_offset + SEARCH_TRACK_ROWS < total {
                                self.search.scroll_offset += 1;
                            }
                        } else {
                            let total = self.search_filtered_cards().len();
                            let cols = SEARCH_GRID_COLS;
                            let row = (idx as usize) / cols;
                            let col = (idx as usize) % cols;
                            if row == 0 {
                                let next_abs = (self.search.scroll_offset + 1) * cols + col;
                                if next_abs < total {
                                    self.focus = TvFocusId::GridCard(idx + cols as u8);
                                } else if (self.search.scroll_offset + 1) * cols < total {
                                    let last_col =
                                        total - (self.search.scroll_offset + 1) * cols - 1;
                                    self.focus = TvFocusId::GridCard(cols as u8 + last_col as u8);
                                }
                            } else if (self.search.scroll_offset + SEARCH_GRID_ROWS) * cols < total
                            {
                                self.search.scroll_offset += 1;
                                let cur_abs = (self.search.scroll_offset + 1) * cols + col;
                                if cur_abs >= total {
                                    let last_col =
                                        total - (self.search.scroll_offset + 1) * cols - 1;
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
                        } else if self.search.filter == 0 {
                            if idx == 0 {
                                self.focus = TvFocusId::RailHome;
                            } else if idx <= 4 {
                                self.focus = TvFocusId::GridCard(0);
                            } else if idx == 5 {
                                self.focus = TvFocusId::RailLibItem(0);
                            } else {
                                self.focus = TvFocusId::GridCard(idx - 1);
                            }
                        } else if self.search.filter == 1 {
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
                            self.keymap_ui.focused = true;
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
                        } else if self.search.filter == 0 {
                            if idx == 0 {
                                self.focus = TvFocusId::GridCard(1);
                            } else if (5..8).contains(&idx) {
                                self.focus = TvFocusId::GridCard(idx + 1);
                            } else {
                                self.focus = TvFocusId::TopPlayerDroplet;
                            }
                        } else if self.search.filter == 1 {
                            self.focus = TvFocusId::TopPlayerDroplet;
                        } else {
                            let col = idx % SEARCH_GRID_COLS as u8;
                            let next_abs =
                                self.search.scroll_offset * SEARCH_GRID_COLS + (idx as usize) + 1;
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
                    self.search.kb_open = true;
                    self.search.kb_row = 0;
                    self.search.kb_col = 0;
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
                                self.keymap_ui.focused = true;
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
                        self.search.filter = idx - SEARCH_CHIP_BASE;
                        self.search.scroll_offset = 0;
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
                                    self.artist.show_all_tracks = !self.artist.show_all_tracks;
                                } else if (11..15).contains(&idx) {
                                    self.artist.disc_filter = idx - 11;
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
}
