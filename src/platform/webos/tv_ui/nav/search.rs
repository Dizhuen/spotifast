use super::super::*;

impl TvUiState {
    pub fn handle_text_input(&mut self, text: &str) -> bool {
        if self.page != TvPage::Search || self.player_open {
            return false;
        }
        let filtered: String = text.chars().filter(|c| !c.is_control()).collect();
        if filtered.is_empty() {
            return false;
        }
        self.note_user_activity();
        self.search.query.push_str(&filtered);
        if self.is_live_active() {
            let q = self.search.query.trim().to_string();
            if !q.is_empty() {
                self.pending_live_commands
                    .push(LiveCommand::Search { query: q });
            }
        }
        true
    }

    pub(in crate::platform::webos::tv_ui) fn handle_search_keyboard_action(
        &mut self,
        action: TvAction,
    ) {
        const KB_COLS: usize = 7;
        const KB_TOTAL_ROWS: usize = 5; // 4 rows of 7x4 keys + 1 bottom action row
        match action {
            TvAction::Back => {
                self.search.kb_open = false;
                self.focus = if self.live.search.is_empty() {
                    TvFocusId::TopSearch
                } else {
                    TvFocusId::GridCard(0)
                };
            }
            TvAction::Up => {
                if self.search.kb_row > 0 {
                    self.search.kb_row -= 1;
                    let cols = self.search_kb_row_len(self.search.kb_row);
                    self.search.kb_col = self.search.kb_col.min(cols.saturating_sub(1));
                } else {
                    self.search.kb_open = false;
                    self.focus = TvFocusId::TopSearch;
                }
            }
            TvAction::Down => {
                if self.search.kb_row + 1 < KB_TOTAL_ROWS {
                    self.search.kb_row += 1;
                    let cols = self.search_kb_row_len(self.search.kb_row);
                    self.search.kb_col = self.search.kb_col.min(cols.saturating_sub(1));
                }
            }
            TvAction::Left => {
                let cols = self.search_kb_row_len(self.search.kb_row);
                if self.search.kb_col > 0 {
                    self.search.kb_col -= 1;
                } else {
                    self.search.kb_col = cols.saturating_sub(1);
                }
            }
            TvAction::Right => {
                let cols = self.search_kb_row_len(self.search.kb_row);
                if self.search.kb_col + 1 < cols {
                    self.search.kb_col += 1;
                } else {
                    self.search.kb_col = 0;
                }
            }
            TvAction::Select => {
                if self.search.kb_row < 4 {
                    let key = search_kb_grid(self.search.kb_ru)[self.search.kb_row]
                        [self.search.kb_col.min(KB_COLS - 1)];
                    self.search.query.push_str(&key.to_lowercase());
                } else if self.search.kb_ru {
                    match self.search.kb_col {
                        0 => self.search.query.push('э'),
                        1 => self.search.query.push('ю'),
                        2 => self.search.query.push('я'),
                        3 => {
                            self.search.kb_ru = false;
                            self.search.kb_col = 0;
                        }
                        4 => self.search.query.push(' '),
                        5 => {
                            self.search.query.pop();
                        }
                        _ => {
                            self.submit_search_query();
                        }
                    }
                } else {
                    match self.search.kb_col {
                        0 => {
                            self.search.kb_ru = true;
                            self.search.kb_col = 3;
                        }
                        1 => self.search.query.push(' '),
                        2 => {
                            self.search.query.pop();
                        }
                        3 => {
                            self.search.query.clear();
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

    pub(in crate::platform::webos::tv_ui) fn search_kb_row_len(&self, row: usize) -> usize {
        if row < 4 || self.search.kb_ru { 7 } else { 5 }
    }

    pub(in crate::platform::webos::tv_ui) fn submit_search_query(&mut self) {
        self.search.kb_open = false;
        self.page = TvPage::Search;
        self.search.scroll_offset = 0;
        let q = self.search.query.trim().to_string();
        if !q.is_empty() && self.is_live_active() {
            self.pending_live_commands
                .push(LiveCommand::Search { query: q });
            self.focus = TvFocusId::GridCard(0);
        } else {
            self.focus = TvFocusId::TopSearch;
        }
    }

    pub(in crate::platform::webos::tv_ui) fn search_filtered_cards(&self) -> &[LiveCardItem] {
        match self.search.filter {
            2 => &self.live.search.artists,
            3 => &self.live.search.albums,
            4 => &self.live.search.playlists,
            _ => &[],
        }
    }

    pub(in crate::platform::webos::tv_ui) fn activate_search_result(&mut self, idx: u8) {
        if (SEARCH_CHIP_BASE..SEARCH_CHIP_BASE + SEARCH_CHIP_COUNT).contains(&idx) {
            self.search.filter = idx - SEARCH_CHIP_BASE;
            self.search.scroll_offset = 0;
            return;
        }
        let search = Arc::clone(&self.live.search);
        if search.is_empty() {
            self.search.kb_open = true;
            return;
        }
        if self.search.filter == 1 {
            let t_idx = self.search.scroll_offset.saturating_add(idx as usize);
            if let Some(tr) = search.tracks.get(t_idx).cloned() {
                self.play_search_track(t_idx, &search.tracks, tr);
            }
            return;
        }
        if matches!(self.search.filter, 2..=4) {
            let c_idx = self
                .search
                .scroll_offset
                .saturating_mul(SEARCH_GRID_COLS)
                .saturating_add(idx as usize);
            let list = match self.search.filter {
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

    pub(in crate::platform::webos::tv_ui) fn play_search_track(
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
}
