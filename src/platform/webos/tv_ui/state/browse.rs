use super::super::*;

impl TvUiState {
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
    pub(in crate::platform::webos::tv_ui) fn display_now_playing(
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

    pub(in crate::platform::webos::tv_ui) fn live_library_cards_arc(
        &self,
    ) -> Arc<Vec<LiveCardItem>> {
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

    pub(in crate::platform::webos::tv_ui) fn touch_cover_lru(&mut self, url: &str) {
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
        if crate::platform::webos::audio::is_crossfade_active() {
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
    pub(in crate::platform::webos::tv_ui) fn home_shelf_meta(
        &self,
    ) -> Vec<(&'static str, u8, bool)> {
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
    pub(in crate::platform::webos::tv_ui) fn home_shelves(
        &self,
    ) -> Vec<(&'static str, Vec<LiveCardItem>, bool, bool)> {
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
    pub(in crate::platform::webos::tv_ui) fn artist_disc_matches(
        item: &LiveCardItem,
        filter: u8,
    ) -> bool {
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
    pub(in crate::platform::webos::tv_ui) fn filtered_artist_discography_count(&self) -> usize {
        self.live
            .active_artist_albums
            .iter()
            .filter(|item| Self::artist_disc_matches(item, self.artist.disc_filter))
            .take(25)
            .count()
    }

    /// Returns the `idx`-th matching artist discography item without cloning the list.
    pub(in crate::platform::webos::tv_ui) fn filtered_artist_discography_get(
        &self,
        idx: usize,
    ) -> Option<&LiveCardItem> {
        self.live
            .active_artist_albums
            .iter()
            .filter(|item| Self::artist_disc_matches(item, self.artist.disc_filter))
            .take(25)
            .nth(idx)
    }

    pub(in crate::platform::webos::tv_ui) fn artist_visible_track_count(&self) -> usize {
        let total = self.live.active_tracks.len();
        if self.artist.show_all_tracks {
            total.min(10)
        } else {
            total.min(5)
        }
    }

    pub(in crate::platform::webos::tv_ui) fn open_live_card(&mut self, card: &LiveCardItem) {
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

    pub(in crate::platform::webos::tv_ui) fn play_live_track_at(&mut self, idx: usize) {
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

    pub(in crate::platform::webos::tv_ui) fn play_active_shuffled(&mut self) {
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
