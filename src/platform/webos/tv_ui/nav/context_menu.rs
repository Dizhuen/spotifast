use super::super::*;

impl TvUiState {
    pub fn can_open_track_context_menu(&self) -> bool {
        if self.track_menu.is_some()
            || self.keymap_ui.capture_action.is_some()
            || self.search.kb_open
            || self.visualizer_open
        {
            return false;
        }
        self.focused_track_for_menu().is_some()
    }

    pub(in crate::platform::webos::tv_ui) fn focused_track_for_menu(
        &self,
    ) -> Option<(LiveTrackItem, Option<String>, bool)> {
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
                TvPage::Search if self.search.filter == 0 => {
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
                TvPage::Search if self.search.filter == 1 && slot_idx < SEARCH_TRACK_ROWS => {
                    let abs_idx = self.search.scroll_offset.saturating_add(slot_idx);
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

    pub(in crate::platform::webos::tv_ui) fn handle_track_menu_action(&mut self, action: TvAction) {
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
                        self.sleep.open = false;
                        self.visualizer_open = false;
                        self.vinyl.open = false;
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
                        self.artist.scroll_y = 0.0;
                        self.artist.scroll_target_y = 0.0;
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
                        self.sleep.open = true;
                        self.queue_open = false;
                        self.lyrics_open = false;
                        self.visualizer_open = false;
                        self.vinyl.open = false;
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
}
