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
fn droplet_12s_crossfade_exact_half_at_6s_and_complete_at_12s() {
    use crate::platform::webos::audio::{CrossfadeTelemetry, CrossfadeUiPhase};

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
    let mut clock = TimelineClock::default();
    let cf_ms: u32 = 12_000;
    let out_half: u32 = cf_ms / 2; // 6_000 ms
    let dur_a: u32 = 200_000;
    let dur_b: u32 = 180_000;

    let mut np = crate::platform::webos::live_bridge::LiveNowPlaying {
        uri: Some("spotify:track:aaaaaaaaaaaaaaaaaaaaaa".into()),
        title: "Track A".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        duration_ms: dur_a,
        position_ms: 184_000,
        is_playing: true,
        local_audio_active: true,
        status_hint: None,
        image_url: None,
    };

    let cf_idle = CrossfadeTelemetry {
        phase: CrossfadeUiPhase::Idle,
        progress: 0.0,
        duration_ms: cf_ms,
        configured_ms: cf_ms,
        speaker_locked: true,
        cushion_remaining_ms: 0,
        mix_generation: 0,
    };
    clock.step(
        1.0 / 60.0,
        Some(&np),
        0,
        dur_a,
        None,
        0.0,
        cf_idle,
        out_half,
        false,
    );
    ctrl.step(
        1.0 / 60.0,
        np.uri.as_deref(),
        Some(track_b.clone()),
        true,
        clock.pos_ms(),
        dur_a,
        cf_idle,
    );
    assert_eq!(ctrl.phase, DropletPhase::Idle);
    assert_eq!(ctrl.ring_progress, 0.0);
    assert_eq!(clock.seekbar_duration_ms(), 194_000); // 200s - 6s out_trim

    // 1. Preparing phase (Track A cushion draining for 2.0s before audible crossfade starts):
    //    Droplet wakes smoothly into Arming, ring MUST stay at exact 0.0 (no premature sweep!).
    np.uri = Some("spotify:track:bbbbbbbbbbbbbbbbbbbbbb".into());
    np.duration_ms = dur_b;
    np.position_ms = 0;
    for i in 0..120 {
        let cf_prep = CrossfadeTelemetry {
            phase: CrossfadeUiPhase::Preparing,
            progress: 0.0,
            duration_ms: cf_ms,
            configured_ms: cf_ms,
            speaker_locked: true,
            cushion_remaining_ms: 2_000_u32.saturating_sub(i * 16),
            mix_generation: 1,
        };
        clock.step(
            1.0 / 60.0,
            Some(&np),
            0,
            dur_b,
            None,
            0.0,
            cf_prep,
            out_half,
            false,
        );
        ctrl.step(
            1.0 / 60.0,
            np.uri.as_deref(),
            Some(track_c.clone()),
            true,
            clock.pos_ms(),
            dur_b,
            cf_prep,
        );
        assert_eq!(
            ctrl.ring_progress, 0.0,
            "ring must remain 0.0 during Preparing cushion drain"
        );
        assert!(
            clock.midpoint_hold.is_some(),
            "timeline must hold Track A during Preparing cushion drain"
        );
    }
    assert_eq!(ctrl.phase, DropletPhase::Arming);
    assert_eq!(
        ctrl.hold_alpha, 0.0,
        "droplet must stay hidden during Preparing and only appear at exact crossfade start"
    );
    assert_eq!(
        ctrl.displayed.as_ref().map(|t| t.uri.as_str()),
        Some("spotify:track:bbbbbbbbbbbbbbbbbbbbbb"),
        "droplet must stay locked to Track B during Preparing even after active_uri switches"
    );
    assert_eq!(
        clock
            .midpoint_hold
            .as_ref()
            .and_then(|h| h.outgoing_np.as_ref())
            .and_then(|n| n.uri.as_deref()),
        Some("spotify:track:aaaaaaaaaaaaaaaaaaaaaa"),
        "player must keep displaying Track A until exact 50/50 crossfade midpoint"
    );

    // 2. Audible 12s crossfade at 60 FPS (720 frames):
    //    - At t = 6.0s (frame 360): ring_progress == 0.500 (exact half!), Track A hits 100%, Track B starts at 0:00!
    //    - At t = 12.0s (frame 720): ring_progress == 1.000 (exact completion!) -> CompletingOut!
    let mut prev_ring = 0.0_f32;
    let mut checked_midpoint = false;
    for frame in 0..=720 {
        let prog = (frame as f32 / 720.0).clamp(0.0, 1.0);
        np.position_ms = (prog * cf_ms as f32).round() as u32;
        let cf_mix = CrossfadeTelemetry {
            phase: CrossfadeUiPhase::Mixing,
            progress: prog,
            duration_ms: cf_ms,
            configured_ms: cf_ms,
            speaker_locked: true,
            cushion_remaining_ms: 0,
            mix_generation: 1,
        };
        clock.step(
            1.0 / 60.0,
            Some(&np),
            0,
            dur_b,
            None,
            0.0,
            cf_mix,
            out_half,
            false,
        );
        ctrl.step(
            1.0 / 60.0,
            np.uri.as_deref(),
            Some(track_c.clone()),
            true,
            clock.pos_ms(),
            dur_b,
            cf_mix,
        );
        if matches!(
            ctrl.phase,
            DropletPhase::CrossfadeSweep | DropletPhase::CompletingOut
        ) {
            assert!(
                ctrl.ring_progress >= prev_ring - 1e-5,
                "ring moved backward at frame {frame}: prev={prev_ring}, cur={}",
                ctrl.ring_progress
            );
            prev_ring = ctrl.ring_progress;
        }
        if frame == 360 {
            checked_midpoint = true;
            assert!(
                ctrl.hold_alpha >= 0.99,
                "droplet must be fully visible during active crossfade"
            );
            assert_eq!(
                ctrl.displayed.as_ref().map(|t| t.uri.as_str()),
                Some("spotify:track:bbbbbbbbbbbbbbbbbbbbbb"),
                "droplet must still show Track B through the midpoint"
            );
            assert!(
                (ctrl.ring_progress - 0.5).abs() < 0.002,
                "at 6s midpoint of 12s crossfade, ring must be exact 0.500, got {}",
                ctrl.ring_progress
            );
            assert!(
                clock.midpoint_hold.is_none(),
                "at 6s midpoint, Track A hold must hand off to Track B"
            );
            assert!(
                clock.outgoing_frac >= 0.99 && clock.outgoing_alpha > 0.5,
                "Track A must complete to exact 100% at midpoint"
            );
            assert_eq!(clock.seekbar_duration_ms(), 168_000); // 180s - 6s in - 6s out
            assert!(
                clock.visual_frac < 0.01,
                "Track B must start cleanly at 0:00 at midpoint, got {}",
                clock.visual_frac
            );
        }
    }
    assert!(checked_midpoint);
    assert!(
        (prev_ring - 1.0).abs() < 0.004,
        "at 12s end of crossfade, ring must be exact 1.000, got {prev_ring}"
    );
    assert_eq!(ctrl.phase, DropletPhase::CompletingOut);

    // 3. Even if audio lingers in Mixing with same generation, Track C glides in with ZERO outline.
    for i in 0..80 {
        let cf_post = CrossfadeTelemetry {
            phase: if i < 25 {
                CrossfadeUiPhase::Mixing
            } else {
                CrossfadeUiPhase::Idle
            },
            progress: if i < 25 { 1.0 } else { 0.0 },
            duration_ms: cf_ms,
            configured_ms: cf_ms,
            speaker_locked: true,
            cushion_remaining_ms: 0,
            mix_generation: 1,
        };
        ctrl.step(
            1.0 / 60.0,
            np.uri.as_deref(),
            Some(track_c.clone()),
            true,
            12_000 + i * 16,
            dur_b,
            cf_post,
        );
        if matches!(
            ctrl.phase,
            DropletPhase::RevealingIn | DropletPhase::PostRevealHold
        ) {
            assert_eq!(
                ctrl.ring_progress, 0.0,
                "post-crossfade reveal must have zero outline"
            );
            assert_eq!(ctrl.ring_alpha, 0.0);
        }
    }
    assert_eq!(ctrl.phase, DropletPhase::PostRevealHold);
    assert!(ctrl.hold_alpha > 0.9);
    assert_eq!(
        ctrl.displayed.as_ref().map(|t| t.uri.as_str()),
        Some("spotify:track:cccccccccccccccccccccc")
    );

    // 4. Calm hold expires smoothly to Idle with zero outline.
    for i in 0..220 {
        ctrl.step(
            1.0 / 60.0,
            np.uri.as_deref(),
            Some(track_c.clone()),
            true,
            14_000 + i * 16,
            dur_b,
            cf_idle,
        );
        assert_eq!(ctrl.ring_progress, 0.0);
    }
    assert_eq!(ctrl.phase, DropletPhase::Idle);
    assert_eq!(ctrl.hold_alpha, 0.0);
}

#[test]
fn droplet_crossfade_pauses_and_cancels_cleanly_mid_mix() {
    use crate::platform::webos::audio::{CrossfadeTelemetry, CrossfadeUiPhase};

    let track_b = LiveTrackItem {
        uri: "spotify:track:bbbbbbbbbbbbbbbbbbbbbb".into(),
        title: "Track B".into(),
        artist: "Artist".into(),
        album: "Album".into(),
        duration_ms: 200_000,
        image_url: None,
    };
    let mut ctrl = DropletOutlineController::default();
    let cf_mid = CrossfadeTelemetry {
        phase: CrossfadeUiPhase::Mixing,
        progress: 0.40,
        duration_ms: 12_000,
        configured_ms: 12_000,
        speaker_locked: true,
        cushion_remaining_ms: 0,
        mix_generation: 2,
    };
    ctrl.step(
        1.0 / 60.0,
        Some("spotify:track:a"),
        Some(track_b.clone()),
        true,
        190_000,
        200_000,
        cf_mid,
    );
    assert_eq!(ctrl.phase, DropletPhase::CrossfadeSweep);
    assert!((ctrl.ring_progress - 0.40).abs() < 1e-4);

    // Pausing for 2 seconds keeps ring frozen at 0.40 without falsely completing.
    for _ in 0..120 {
        ctrl.step(
            1.0 / 60.0,
            Some("spotify:track:a"),
            Some(track_b.clone()),
            false,
            190_000,
            200_000,
            cf_mid,
        );
    }
    assert_eq!(ctrl.phase, DropletPhase::CrossfadeSweep);
    assert!((ctrl.ring_progress - 0.40).abs() < 1e-4);

    // Mid-mix cancel (e.g. user seeks backward): phase drops to Idle -> cleanly aborts to Idle.
    let cf_cancelled = CrossfadeTelemetry {
        phase: CrossfadeUiPhase::Idle,
        progress: 0.0,
        duration_ms: 12_000,
        configured_ms: 12_000,
        speaker_locked: false,
        cushion_remaining_ms: 0,
        mix_generation: 2,
    };
    ctrl.step(
        1.0 / 60.0,
        Some("spotify:track:a"),
        Some(track_b),
        true,
        40_000,
        200_000,
        cf_cancelled,
    );
    assert_eq!(ctrl.phase, DropletPhase::Idle);
}

#[test]
fn timeline_pause_never_jerks_backward_and_repeat_one_crossfade_holds_midpoint() {
    use crate::platform::webos::audio::{CrossfadeTelemetry, CrossfadeUiPhase};

    let mut clock = TimelineClock::default();
    let cf_ms: u32 = 8_000;
    let out_half: u32 = cf_ms / 2;
    let mut np = crate::platform::webos::live_bridge::LiveNowPlaying {
        uri: Some("spotify:track:repeat1".into()),
        title: "Loop Track".into(),
        artist: "A".into(),
        album: "Alb".into(),
        duration_ms: 200_000,
        position_ms: 50_000,
        is_playing: true,
        local_audio_active: true,
        status_hint: None,
        image_url: None,
    };
    let cf_idle = CrossfadeTelemetry {
        phase: CrossfadeUiPhase::Idle,
        progress: 0.0,
        duration_ms: cf_ms,
        configured_ms: cf_ms,
        speaker_locked: true,
        cushion_remaining_ms: 0,
        mix_generation: 0,
    };
    // Play at 60 FPS for 0.5s without bridge update -> advances smoothly to ~50_500 ms.
    for _ in 0..30 {
        clock.step(
            1.0 / 60.0,
            Some(&np),
            0,
            200_000,
            None,
            0.0,
            cf_idle,
            out_half,
            true,
        );
    }
    let pos_before_pause = clock.pos_ms();
    assert!(pos_before_pause >= 50_450);

    // Pause while bridge still reports 50_000 ms: MUST freeze cleanly without snapping backward.
    np.is_playing = false;
    clock.step(
        1.0 / 60.0,
        Some(&np),
        0,
        200_000,
        None,
        0.0,
        cf_idle,
        out_half,
        true,
    );
    assert_eq!(clock.pos_ms(), pos_before_pause);

    // Resume near end of track and settle SeekBar glide before triggering Repeat-One crossfade.
    np.is_playing = true;
    np.position_ms = 192_000;
    for _ in 0..20 {
        clock.step(
            1.0 / 60.0,
            Some(&np),
            0,
            200_000,
            None,
            0.0,
            cf_idle,
            out_half,
            true,
        );
    }
    assert!(clock.visual_frac > 0.95);

    np.position_ms = 0;
    let cf_mix_start = CrossfadeTelemetry {
        phase: CrossfadeUiPhase::Mixing,
        progress: 0.1,
        duration_ms: cf_ms,
        configured_ms: cf_ms,
        speaker_locked: true,
        cushion_remaining_ms: 0,
        mix_generation: 7,
    };
    clock.step(
        1.0 / 60.0,
        Some(&np),
        0,
        200_000,
        None,
        0.0,
        cf_mix_start,
        out_half,
        true,
    );
    assert!(
        clock.midpoint_hold.is_some(),
        "Repeat-One crossfade must enter midpoint hold instead of rewinding backward"
    );
    assert!(clock.visual_frac > 0.95);
}

#[test]
fn speaker_crossfade_telemetry_aligns_exactly_with_ring_frames() {
    use crate::platform::webos::audio::{
        CrossfadeUiPhase, cancel_crossfade, crossfade_telemetry_at_frame, set_crossfade_ms,
    };
    use crate::platform::webos::crossfade::record_speaker_mix_window;

    set_crossfade_ms(12_000);
    let sr = 48_000u32;
    let total_frames = 12 * u64::from(sr); // 576_000 frames (exact 12s)
    let start_frame = 200_000u64; // e.g. 2s of cushion ahead in ring
    record_speaker_mix_window(start_frame, total_frames, sr);

    // Cushion still playing -> Preparing, progress == 0.0
    let t_prep = crossfade_telemetry_at_frame(start_frame - 48_000);
    assert_eq!(t_prep.phase, CrossfadeUiPhase::Preparing);
    assert_eq!(t_prep.progress, 0.0);
    assert_eq!(t_prep.cushion_remaining_ms, 1_000);

    // Exact start (t = 0s) -> Mixing, progress == 0.0
    let t0 = crossfade_telemetry_at_frame(start_frame);
    assert_eq!(t0.phase, CrossfadeUiPhase::Mixing);
    assert!((t0.progress - 0.0).abs() < 1e-6);

    // Exact midpoint (t = 6s) -> Mixing, progress == 0.500
    let t6 = crossfade_telemetry_at_frame(start_frame + total_frames / 2);
    assert_eq!(t6.phase, CrossfadeUiPhase::Mixing);
    assert!((t6.progress - 0.5).abs() < 1e-6);

    // Exact end (t = 12s) -> Idle
    let t12 = crossfade_telemetry_at_frame(start_frame + total_frames);
    assert_eq!(t12.phase, CrossfadeUiPhase::Idle);

    cancel_crossfade();
}

#[test]
fn lyrics_karaoke_button_toggles_audio_dsp_via_dpad() {
    let mut s = TvUiState::default();
    s.player_open = true;
    s.lyrics_open = true;
    s.focus = TvFocusId::PlayerPanel;
    s.live.lyrics.lines = std::sync::Arc::new(vec![crate::lyrics::Line {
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
    s.live.signed_in = true;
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

#[test]
fn ambient_context_menu_and_sleep_panel_controls_work() {
    let mut st = TvUiState::default();
    st.live.signed_in = true;
    st.live.now_playing = Some(crate::platform::webos::live_bridge::LiveNowPlaying {
        uri: Some("spotify:track:rain_tent_01".to_string()),
        title: "Rain on a Tent".to_string(),
        artist: "Nature Sounds".to_string(),
        album: "Sleep Rain".to_string(),
        duration_ms: 180_000,
        position_ms: 5_000,
        is_playing: true,
        local_audio_active: true,
        status_hint: None,
        image_url: None,
    });
    st.open_player();
    st.handle_action(TvAction::ContextMenu);
    let menu = st.track_menu.as_ref().expect("track menu opened");
    let amb_idx = menu
        .items
        .iter()
        .position(|&a| a == TrackMenuAction::PlayAsAmbient)
        .expect("PlayAsAmbient present in menu");
    for _ in 0..amb_idx {
        st.handle_action(TvAction::Down);
    }
    st.handle_action(TvAction::Select);
    assert!(st.track_menu.is_none());
    assert!(st.pending_live_commands.iter().any(|c| matches!(
        c,
        LiveCommand::PlayOrSaveAmbient { uri, .. } if uri == "spotify:track:rain_tent_01"
    )));

    // Simulate two saved ambient tracks in persistent library and test Sleep panel rows 6..=8.
    st.pending_live_commands.clear();
    st.live.ambient_downloading = None;
    st.live.ambient_active_uri = None;
    st.live.ambient_volume_pct = 45;
    st.live.ambient_tracks = vec![
        crate::platform::webos::ambient::AmbientTrackMeta {
            id: "rain_tent_01".to_string(),
            uri: "spotify:track:rain_tent_01".to_string(),
            title: "Rain on a Tent".to_string(),
            artist: "Nature Sounds".to_string(),
            duration_ms: 180_000,
            file_name: "rain_tent_01.amb".to_string(),
            size_bytes: 5_000_000,
        },
        crate::platform::webos::ambient::AmbientTrackMeta {
            id: "rain_car_02".to_string(),
            uri: "spotify:track:rain_car_02".to_string(),
            title: "Rain on Car Roof".to_string(),
            artist: "Nature Sounds".to_string(),
            duration_ms: 150_000,
            file_name: "rain_car_02.amb".to_string(),
            size_bytes: 4_200_000,
        },
    ];
    st.sleep_open = true;
    st.focus = TvFocusId::PlayerPanel;
    st.sleep_focus_idx = 6;
    st.handle_action(TvAction::Right);
    assert_eq!(
        st.live.ambient_active_uri.as_deref(),
        Some("spotify:track:rain_tent_01")
    );
    st.handle_action(TvAction::Right);
    assert_eq!(
        st.live.ambient_active_uri.as_deref(),
        Some("spotify:track:rain_car_02")
    );
    // Row 7: volume adjustment
    st.handle_action(TvAction::Down);
    assert_eq!(st.sleep_focus_idx, 7);
    st.handle_action(TvAction::Right);
    assert_eq!(st.live.ambient_volume_pct, 50);
    assert!(
        st.pending_live_commands
            .iter()
            .any(|c| matches!(c, LiveCommand::SetAmbientVolume(50)))
    );
    // Row 8: delete active ambient track
    st.handle_action(TvAction::Down);
    assert_eq!(st.sleep_focus_idx, 8);
    st.handle_action(TvAction::Select);
    assert!(st.live.ambient_active_uri.is_none());
    assert_eq!(st.live.ambient_tracks.len(), 1);
    assert!(
        st.pending_live_commands.iter().any(
            |c| matches!(c, LiveCommand::DeleteAmbient(u) if u == "spotify:track:rain_car_02")
        )
    );
}

#[test]
fn unlimited_sleep_mode_keeps_screen_blanked_and_never_fades_or_stops() {
    let mut st = TvUiState::default();
    st.is_playing = true;
    st.sleep_settings.timer_minutes = 0; // Unlimited (∞)
    st.sleep_settings.screen_off = true;
    st.start_sleep_mode();
    assert!(st.sleep_active);
    assert!(st.sleep_screen_blanked);
    assert_eq!(st.sleep_fade_gain, 1.0);

    // Simulate 3 hours of playback in unlimited sleep mode — must never pause or fade!
    for _ in 0..360 {
        st.tick(30.0);
    }
    assert!(st.sleep_active);
    assert!(st.is_playing);
    assert!(st.sleep_screen_blanked);
    assert!((st.sleep_fade_gain - 1.0).abs() < 1e-4);

    // First remote press wakes screen cleanly while keeping playback alive.
    st.handle_action(TvAction::Select);
    assert!(!st.sleep_screen_blanked);
    assert!(st.is_playing);
}
