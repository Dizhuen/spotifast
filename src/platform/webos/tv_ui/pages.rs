use super::*;

pub(super) fn render_page_home(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let base_greeting = match jiff::Zoned::now().hour() {
        5..=11 => "Доброе утро",
        12..=17 => "Добрый день",
        18..=22 => "Добрый вечер",
        _ => "Доброй ночи",
    };
    let greeting: Cow<'_, str> = if state.is_live_active() {
        if let Some(ref name) = state
            .live
            .display_name
            .as_ref()
            .or(state.auth_snapshot.display_name.as_ref())
        {
            Cow::Owned(format!("{base_greeting}, {name}"))
        } else {
            Cow::Borrowed(base_greeting)
        }
    } else {
        Cow::Borrowed(base_greeting)
    };
    ui.painter().text(
        rect.min,
        Align2::LEFT_TOP,
        greeting,
        theme::bold(26.0),
        palette.text,
    );
    if state.is_live_active()
        && let Some(ref err) = state.live.last_error
    {
        ui.painter().text(
            Pos2::new(rect.right(), rect.top() + 8.0),
            Align2::RIGHT_TOP,
            truncate_chars(err, 48),
            theme::medium(12.0),
            Color32::from_rgb(0xFB, 0xBF, 0x24),
        );
    }

    let tiles_top = rect.top() + 42.0;
    let tile_gap_x = 14.0;
    let tile_gap_y = 12.0;
    let tile_w = (rect.width() - tile_gap_x * 3.0) / 4.0;
    let tile_h = 62.0;

    if state.is_live_active() {
        if state.live.home_cards.is_empty() {
            let msg = if state.live.loading {
                "Загрузка ваших плейлистов и треков Spotify…"
            } else {
                "Плейлисты не найдены. Нажмите OK в Медиатеке или обновите сессию."
            };
            ui.painter().text(
                Pos2::new(rect.left(), tiles_top + 16.0),
                Align2::LEFT_TOP,
                msg,
                theme::medium(15.0),
                palette.secondary,
            );
        } else {
            let home_cards = Arc::clone(&state.live.home_cards);
            for (idx, entry) in home_cards.iter().take(GRID_COUNT).enumerate() {
                let row = idx / GRID_COLS;
                let col = idx % GRID_COLS;
                let tile_rect = Rect::from_min_size(
                    Pos2::new(
                        rect.left() + col as f32 * (tile_w + tile_gap_x),
                        tiles_top + row as f32 * (tile_h + tile_gap_y),
                    ),
                    Vec2::new(tile_w, tile_h),
                );
                let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
                ui.painter().rect_filled(
                    tile_rect,
                    CornerRadius::same(8),
                    if focused {
                        palette.surface_hover
                    } else {
                        palette.surface
                    },
                );
                paint_focus_ring(
                    ui.painter(),
                    tile_rect,
                    CornerRadius::same(8),
                    focused,
                    ("home-top-live", idx),
                );

                let art_rect = Rect::from_min_size(tile_rect.min, Vec2::splat(tile_h));
                let art_r = CornerRadius {
                    nw: 8,
                    ne: 0,
                    sw: 8,
                    se: 0,
                };
                if entry.kind == LiveItemKind::LikedSongs {
                    paint_liked_songs_tile(ui, art_rect, art_r, 24.0);
                } else {
                    let tex_id = state
                        .resolve_cover(entry.image_url.as_deref(), &covers[idx % covers.len()]);
                    paint_tv_cover(ui, art_rect, tex_id, 6.0);
                }
                ui.painter().text(
                    Pos2::new(art_rect.right() + 12.0, tile_rect.center().y),
                    Align2::LEFT_CENTER,
                    truncate_chars(&entry.title, 18),
                    theme::semibold(14.0),
                    palette.text,
                );
            }
        }

        let shelves_meta = state.home_shelf_meta();
        if !shelves_meta.is_empty() && state.home_shelf_idx >= shelves_meta.len() {
            state.home_shelf_idx = shelves_meta.len() - 1;
        }
        let card_gap = 16.0;
        let card_w = (rect.width() - card_gap * 4.0) / 5.0;
        let card_h = 224.0f32; // Fixed balanced Spotifast card proportions — never stretched!
        let shelf_stride = 34.0 + card_h + 26.0;
        let shelves_start_y = tiles_top + tile_h * 2.0 + tile_gap_y + 24.0;
        let shelves_clip = Rect::from_min_max(
            Pos2::new(rect.left() - 6.0, shelves_start_y - 4.0),
            Pos2::new(rect.right() + 6.0, rect.bottom() + 4.0),
        );

        let focused_on_shelf = matches!(state.focus, TvFocusId::GridCard(i) if i >= 8);
        let max_home_scroll = ((shelves_meta.len() as f32 * shelf_stride)
            - (rect.bottom() - shelves_start_y))
            .max(0.0);
        state.home_scroll_target_y = if focused_on_shelf {
            (state.home_shelf_idx as f32 * shelf_stride).clamp(0.0, max_home_scroll)
        } else {
            0.0
        };

        let scroll_y = state.home_scroll_y;
        let mut shelf_ui = ui.new_child(egui::UiBuilder::new().max_rect(shelves_clip));
        shelf_ui.set_clip_rect(shelves_clip);
        let sp = shelf_ui.painter().clone();

        // Clone only cheap Arc handles (zero LiveCardItem / String cloning per frame!).
        let arc_mfy = Arc::clone(&state.live.home_made_for_you);
        let arc_mixes = Arc::clone(&state.live.home_top_mixes);
        let arc_recent = Arc::clone(&state.live.home_recently_played);
        let arc_new_rel = Arc::clone(&state.live.home_new_releases);
        let arc_top_art = Arc::clone(&state.live.home_top_artists);
        let arc_top_tr = Arc::clone(&state.live.home_top_tracks);
        let arc_pls = Arc::clone(&state.live.playlists);
        let np_uri_opt = state.live.now_playing.as_ref().and_then(|n| n.uri.clone());

        for (s_idx, &(heading, kind_id, circular_art)) in shelves_meta.iter().enumerate() {
            let sec_y = shelves_start_y + s_idx as f32 * shelf_stride - scroll_y;
            if sec_y + shelf_stride < shelves_clip.top() || sec_y > shelves_clip.bottom() {
                continue;
            }
            sp.text(
                Pos2::new(rect.left(), sec_y),
                Align2::LEFT_TOP,
                heading,
                theme::bold(20.0),
                palette.text,
            );
            let cards_top = sec_y + 32.0;

            let mut draw_card = |state: &mut TvUiState,
                                 idx: usize,
                                 title: &str,
                                 subtitle: &str,
                                 image_url: Option<&str>,
                                 is_playing_card: bool| {
                let card_rect = Rect::from_min_size(
                    Pos2::new(rect.left() + idx as f32 * (card_w + card_gap), cards_top),
                    Vec2::new(card_w, card_h),
                );
                let focused = !state.player_open
                    && state.home_shelf_idx == s_idx
                    && state.focus == TvFocusId::GridCard((8 + idx) as u8);
                sp.rect_filled(
                    card_rect,
                    CornerRadius::same(12),
                    if focused {
                        palette.surface_hover
                    } else {
                        palette.panel
                    },
                );
                paint_focus_ring(
                    &sp,
                    card_rect,
                    CornerRadius::same(12),
                    focused,
                    ("home-shelf-card", s_idx * 16 + idx),
                );
                let art_side = (card_w - 24.0).clamp(88.0, 146.0);
                let art_rect = Rect::from_min_size(
                    Pos2::new(
                        card_rect.center().x - art_side * 0.5,
                        card_rect.top() + 12.0,
                    ),
                    Vec2::splat(art_side),
                );
                let tex_id =
                    state.resolve_cover(image_url, &covers[(s_idx * 5 + idx) % covers.len()]);
                let radius = if circular_art { art_side * 0.5 } else { 8.0 };
                paint_tv_cover(&mut shelf_ui, art_rect, tex_id, radius);
                let title_align = if circular_art {
                    Align2::CENTER_TOP
                } else {
                    Align2::LEFT_TOP
                };
                let text_x = if circular_art {
                    card_rect.center().x
                } else {
                    card_rect.left() + 12.0
                };
                sp.text(
                    Pos2::new(text_x, art_rect.bottom() + 12.0),
                    title_align,
                    truncate_chars(title, 18),
                    theme::semibold(14.0),
                    if is_playing_card {
                        TV_FOCUS_GREEN
                    } else {
                        palette.text
                    },
                );
                let sub_text = if circular_art {
                    Cow::Borrowed("Исполнитель")
                } else {
                    truncate_chars(subtitle, 20)
                };
                sp.text(
                    Pos2::new(text_x, art_rect.bottom() + 33.0),
                    title_align,
                    sub_text,
                    theme::regular(12.5),
                    palette.secondary,
                );
            };

            match kind_id {
                0 => {
                    for (idx, item) in arc_mfy.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                1 => {
                    for (idx, item) in arc_mixes.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                2 => {
                    for (idx, item) in arc_recent.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                3 => {
                    for (idx, item) in arc_new_rel.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                4 => {
                    for (idx, item) in arc_top_art.iter().take(5).enumerate() {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                5 => {
                    for (idx, tr) in arc_top_tr.iter().take(5).enumerate() {
                        let playing = np_uri_opt.as_deref().is_some_and(|u| u == tr.uri);
                        draw_card(
                            state,
                            idx,
                            &tr.title,
                            &tr.artist,
                            tr.image_url.as_deref(),
                            playing,
                        );
                    }
                }
                _ => {
                    for (idx, item) in arc_pls
                        .iter()
                        .filter(|p| p.kind != LiveItemKind::LikedSongs)
                        .take(5)
                        .enumerate()
                    {
                        let playing = state.is_card_currently_playing(item);
                        draw_card(
                            state,
                            idx,
                            &item.title,
                            &item.subtitle,
                            item.image_url.as_deref(),
                            playing,
                        );
                    }
                }
            }
        }
        return;
    }

    for (idx, entry) in LIBRARY_ENTRIES.iter().enumerate() {
        let row = idx / GRID_COLS;
        let col = idx % GRID_COLS;
        let tile_rect = Rect::from_min_size(
            Pos2::new(
                rect.left() + col as f32 * (tile_w + tile_gap_x),
                tiles_top + row as f32 * (tile_h + tile_gap_y),
            ),
            Vec2::new(tile_w, tile_h),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        ui.painter().rect_filled(
            tile_rect,
            CornerRadius::same(8),
            if focused {
                palette.surface_hover
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            tile_rect,
            CornerRadius::same(8),
            focused,
            ("home-top-demo", idx),
        );

        let art_rect = Rect::from_min_size(tile_rect.min, Vec2::splat(tile_h));
        let art_r = CornerRadius {
            nw: 8,
            ne: 0,
            sw: 8,
            se: 0,
        };
        if entry.liked_gradient {
            paint_liked_songs_tile(ui, art_rect, art_r, 24.0);
        } else {
            paint_tv_cover(ui, art_rect, covers[idx % covers.len()].id(), 6.0);
        }
        ui.painter().text(
            Pos2::new(art_rect.right() + 14.0, tile_rect.center().y),
            Align2::LEFT_CENTER,
            entry.title,
            theme::semibold(14.5),
            palette.text,
        );
    }

    let made_top = tiles_top + tile_h * 2.0 + tile_gap_y + 28.0;
    ui.painter().text(
        Pos2::new(rect.left(), made_top),
        Align2::LEFT_TOP,
        "Для вас",
        theme::bold(20.0),
        palette.text,
    );

    let cards_top = made_top + 34.0;
    let card_gap = 18.0;
    let card_w = (rect.width() - card_gap * 4.0) / 5.0;
    let card_h = (rect.bottom() - cards_top).max(160.0);
    let made_items = [
        ("Discover Weekly", "Еженедельный микс музыки", 1usize),
        ("Release Radar", "Новые релизы артистов", 5),
        ("Daily Mix 1", "Bonobo, Floating Points и др.", 0),
        ("Daily Mix 2", "Jon Hopkins, Nils Frahm", 3),
        ("Late Night Focus", "Электроника и эмбиент", 2),
    ];
    for (idx, (title, sub, cover_idx)) in made_items.iter().enumerate() {
        let card_rect = Rect::from_min_size(
            Pos2::new(rect.left() + idx as f32 * (card_w + card_gap), cards_top),
            Vec2::new(card_w, card_h),
        );
        ui.painter()
            .rect_filled(card_rect, CornerRadius::same(12), palette.panel);
        let art_side = (card_w - 24.0).min(card_h - 84.0).max(80.0);
        let art_rect = Rect::from_min_size(
            Pos2::new(
                card_rect.center().x - art_side * 0.5,
                card_rect.top() + 12.0,
            ),
            Vec2::splat(art_side),
        );
        paint_tv_cover(ui, art_rect, covers[*cover_idx % covers.len()].id(), 10.0);
        ui.painter().text(
            Pos2::new(card_rect.left() + 12.0, art_rect.bottom() + 12.0),
            Align2::LEFT_TOP,
            *title,
            theme::semibold(14.5),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(card_rect.left() + 12.0, art_rect.bottom() + 34.0),
            Align2::LEFT_TOP,
            *sub,
            theme::medium(13.5),
            palette.secondary,
        );
    }
}

pub(super) fn render_context_action_pills(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    meta_x: f32,
    btn_y: f32,
    show_like: bool,
) {
    let play_rect = Rect::from_min_size(Pos2::new(meta_x, btn_y), Vec2::new(118.0, 36.0));
    let play_focused = !state.player_open && state.focus == TvFocusId::ActionPlay;
    ui.painter()
        .rect_filled(play_rect, CornerRadius::same(18), TV_FOCUS_GREEN);
    paint_focus_ring(
        ui.painter(),
        play_rect,
        CornerRadius::same(18),
        play_focused,
        "action-play",
    );
    ui.painter().text(
        play_rect.center(),
        Align2::CENTER_CENTER,
        "▶  Слушать",
        theme::semibold(14.0),
        Color32::from_rgb(0x0A, 0x14, 0x0E),
    );

    let shuf_rect = Rect::from_min_size(
        Pos2::new(play_rect.right() + 12.0, btn_y),
        Vec2::new(40.0, 36.0),
    );
    let shuf_focused = !state.player_open && state.focus == TvFocusId::ActionShuffle;
    let shuf_t = ui.ctx().animate_bool_with_time(
        egui::Id::unique("action-shuffle-focus"),
        shuf_focused,
        0.14,
    );
    let shuf_draw_rect = shuf_rect.expand(1.5 * shuf_t);
    ui.painter().rect_filled(
        shuf_draw_rect,
        CornerRadius::same(18),
        if shuf_focused {
            palette.surface_active
        } else if state.shuffle {
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 34)
        } else {
            palette.surface
        },
    );
    paint_focus_ring(
        ui.painter(),
        shuf_draw_rect,
        CornerRadius::same(18),
        shuf_focused,
        "action-shuffle",
    );
    theme::paint_icon(
        ui,
        Icon::Shuffle,
        shuf_draw_rect,
        17.0,
        if state.shuffle {
            TV_FOCUS_GREEN
        } else {
            palette.text
        },
    );

    if show_like {
        let like_rect = Rect::from_min_size(
            Pos2::new(shuf_rect.right() + 12.0, btn_y),
            Vec2::new(118.0, 36.0),
        );
        let like_focused = !state.player_open && state.focus == TvFocusId::ActionLike;
        let saved = if state.is_live_active() {
            state.live.active_context_saved
        } else {
            state.liked
        };
        ui.painter().rect_filled(
            like_rect,
            CornerRadius::same(18),
            if like_focused {
                palette.surface_active
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            like_rect,
            CornerRadius::same(18),
            like_focused,
            "action-like",
        );
        ui.painter().text(
            like_rect.center(),
            Align2::CENTER_CENTER,
            if saved {
                "♥  Нравится"
            } else {
                "♡  Нравится"
            },
            theme::medium(13.5),
            if saved { TV_FOCUS_GREEN } else { palette.text },
        );
    }
}

pub(super) fn render_page_playlist(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let header_h = 180.0;
    let header_rect = Rect::from_min_size(rect.min, Vec2::new(rect.width(), header_h));
    paint_vertical_gradient_sheet(ui.painter(), header_rect, [0x1E, 0xD7, 0x60], 12);

    let cover_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 20.0, rect.top() + 16.0),
        Vec2::splat(148.0),
    );
    if state.is_live_active() && state.active_is_liked_songs() {
        paint_liked_songs_tile(ui, cover_rect, CornerRadius::same(12), 48.0);
    } else {
        let ctx_img = state.live.active_context_image_url.clone();
        let tex_id = state.resolve_cover(ctx_img.as_deref(), &covers[2]);
        paint_tv_cover(ui, cover_rect, tex_id, 12.0);
    }

    let meta_x = cover_rect.right() + 24.0;
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 22.0),
        Align2::LEFT_TOP,
        "ПЛЕЙЛИСТ",
        theme::semibold(12.0),
        TV_FOCUS_GREEN,
    );
    let pl_title: Cow<'_, str> =
        if state.is_live_active() && !state.live.active_list_title.is_empty() {
            truncate_chars(&state.live.active_list_title, 34)
        } else if state.is_live_active() {
            Cow::Borrowed("Любимые треки")
        } else {
            Cow::Borrowed("Late night focus")
        };
    let pl_sub: Cow<'_, str> = if state.is_live_active()
        && state.active_is_liked_songs()
        && state.live.saved_tracks_syncing
    {
        Cow::Owned(format!(
            "Ваша медиатека • {} / {} треков (подгрузка…)",
            state.live.saved_tracks.len(),
            state
                .live
                .saved_tracks_total
                .max(state.live.saved_tracks.len())
        ))
    } else if state.is_live_active() && !state.live.active_list_subtitle.is_empty() {
        truncate_chars(&state.live.active_list_subtitle, 48)
    } else if state.is_live_active() {
        let count = if state.active_is_liked_songs() {
            state
                .live
                .active_tracks
                .len()
                .max(state.live.saved_tracks.len())
        } else {
            state.live.active_tracks.len()
        };
        Cow::Owned(format!("{count} треков"))
    } else {
        Cow::Borrowed("8 треков · 33 мин")
    };
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 44.0),
        Align2::LEFT_TOP,
        pl_title,
        theme::bold(32.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 88.0),
        Align2::LEFT_TOP,
        pl_sub,
        theme::regular(14.0),
        palette.secondary,
    );

    // Action pills: Слушать, Перемешать, Нравится (omitted for Liked Songs).
    let btn_y = rect.top() + 122.0;
    let show_like = !state.active_is_liked_songs();
    render_context_action_pills(ui, palette, state, meta_x, btn_y, show_like);

    // Tracklist table header.
    let table_top = header_rect.bottom() + 16.0;
    ui.painter().text(
        Pos2::new(rect.left() + 18.0, table_top),
        Align2::LEFT_TOP,
        "#",
        theme::semibold(13.5),
        palette.secondary,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 56.0, table_top),
        Align2::LEFT_TOP,
        "Название",
        theme::semibold(13.5),
        palette.secondary,
    );
    ui.painter().text(
        Pos2::new(rect.left() + 430.0, table_top),
        Align2::LEFT_TOP,
        "Альбом",
        theme::semibold(13.5),
        palette.secondary,
    );
    ui.painter().text(
        Pos2::new(rect.right() - 24.0, table_top),
        Align2::RIGHT_TOP,
        "Время",
        theme::semibold(13.5),
        palette.secondary,
    );
    ui.painter().line_segment(
        [
            Pos2::new(rect.left(), table_top + 22.0),
            Pos2::new(rect.right(), table_top + 22.0),
        ],
        Stroke::new(1.0, palette.outline),
    );

    let row_h = 48.0;
    if state.is_live_active() {
        let tracks = if !state.live.active_tracks.is_empty() {
            std::sync::Arc::clone(&state.live.active_tracks)
        } else if state.active_is_liked_songs() {
            std::sync::Arc::clone(&state.live.saved_tracks)
        } else {
            std::sync::Arc::new(Vec::new())
        };
        if tracks.is_empty() {
            let is_loading =
                state.live.loading || state.live.active_list_subtitle.contains("Загрузка");
            let msg = if is_loading {
                "Загрузка треков…"
            } else {
                "В этом списке пока нет треков."
            };
            ui.painter().text(
                Pos2::new(rect.left() + 18.0, table_top + 36.0),
                Align2::LEFT_TOP,
                msg,
                theme::medium(14.5),
                palette.secondary,
            );
            return;
        }
        let total_tracks = tracks.len();
        let scroll = state
            .track_scroll_offset
            .min(total_tracks.saturating_sub(1));
        let playing_uri = state.live.now_playing.as_ref().and_then(|n| n.uri.clone());
        if total_tracks > GRID_COUNT {
            let end = (scroll + GRID_COUNT).min(total_tracks);
            ui.painter().text(
                Pos2::new(rect.right() - 100.0, table_top),
                Align2::RIGHT_TOP,
                format!("{}-{end} из {total_tracks}", scroll + 1),
                theme::medium(13.0),
                palette.secondary,
            );
        }
        let list_clip = Rect::from_min_max(
            Pos2::new(rect.left() - 6.0, table_top + 24.0),
            Pos2::new(rect.right() + 6.0, rect.bottom() + 4.0),
        );
        let orig_clip = ui.clip_rect();
        ui.set_clip_rect(list_clip.intersect(orig_clip));
        let start_row = scroll.saturating_sub(1);
        let end_row = (scroll + GRID_COUNT + 1).min(tracks.len());
        for abs_idx in start_row..end_row {
            let tr = &tracks[abs_idx];
            let y = table_top + 28.0 + (abs_idx as f32 - state.track_scroll_visual) * row_h;
            if y + row_h < list_clip.top() || y > list_clip.bottom() {
                continue;
            }
            let idx = abs_idx.saturating_sub(scroll);
            let row_rect = Rect::from_min_size(
                Pos2::new(rect.left(), y),
                Vec2::new(rect.width(), row_h - 4.0),
            );
            let focused = !state.player_open
                && abs_idx >= scroll
                && abs_idx < scroll + GRID_COUNT
                && state.focus == TvFocusId::GridCard((abs_idx - scroll) as u8);
            let playing = playing_uri.as_deref().is_some_and(|u| u == tr.uri);
            let row_t = ui.ctx().animate_bool_with_time(
                egui::Id::unique(("pl-row-focus", abs_idx)),
                focused,
                0.12,
            );
            let draw_row = row_rect.expand(1.2 * row_t);
            if row_t > 0.01 || playing {
                ui.painter().rect_filled(
                    draw_row,
                    CornerRadius::same(8),
                    if row_t > 0.01 {
                        palette.surface_active
                    } else {
                        palette.surface
                    },
                );
            }
            paint_focus_ring(
                ui.painter(),
                draw_row,
                CornerRadius::same(8),
                focused,
                ("pl-row-live", abs_idx),
            );
            ui.painter().text(
                Pos2::new(row_rect.left() + 18.0, row_rect.center().y),
                Align2::LEFT_CENTER,
                if playing {
                    "♫".to_string()
                } else {
                    format!("{}", abs_idx + 1)
                },
                theme::medium(14.0),
                if playing {
                    TV_FOCUS_GREEN
                } else {
                    palette.secondary
                },
            );
            let art_rect = Rect::from_min_size(
                Pos2::new(row_rect.left() + 52.0, row_rect.center().y - 17.0),
                Vec2::splat(34.0),
            );
            let tex_id = state.resolve_cover(tr.image_url.as_deref(), &covers[idx % covers.len()]);
            paint_tv_cover(ui, art_rect, tex_id, 5.0);
            ui.painter().text(
                Pos2::new(art_rect.right() + 12.0, row_rect.center().y - 9.0),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.title, 28),
                theme::semibold(15.5),
                if playing {
                    TV_FOCUS_GREEN
                } else {
                    palette.text
                },
            );
            ui.painter().text(
                Pos2::new(art_rect.right() + 12.0, row_rect.center().y + 9.5),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.artist, 30),
                theme::medium(13.5),
                palette.secondary,
            );
            ui.painter().text(
                Pos2::new(rect.left() + 430.0, row_rect.center().y),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.album, 24),
                theme::medium(14.0),
                palette.secondary,
            );
            ui.painter().text(
                Pos2::new(row_rect.right() - 24.0, row_rect.center().y),
                Align2::RIGHT_CENTER,
                tr.duration_label(),
                theme::medium(14.0),
                palette.secondary,
            );
        }
        ui.set_clip_rect(orig_clip);
        return;
    }
    for (idx, tr) in SAMPLE_TRACKS.iter().enumerate() {
        let y = table_top + 28.0 + idx as f32 * row_h;
        if y + row_h > rect.bottom() {
            break;
        }
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left(), y),
            Vec2::new(rect.width(), row_h - 4.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        let playing = state.current_track_idx == idx;
        if focused || playing {
            ui.painter().rect_filled(
                row_rect,
                CornerRadius::same(8),
                if focused {
                    palette.surface_active
                } else {
                    palette.surface
                },
            );
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("pl-row-demo", idx),
        );

        ui.painter().text(
            Pos2::new(row_rect.left() + 18.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            if playing {
                "♫".to_string()
            } else {
                format!("{}", idx + 1)
            },
            theme::medium(14.0),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );

        let art_rect = Rect::from_min_size(
            Pos2::new(row_rect.left() + 52.0, row_rect.center().y - 17.0),
            Vec2::splat(34.0),
        );
        paint_tv_cover(ui, art_rect, covers[idx].id(), 5.0);

        ui.painter().text(
            Pos2::new(art_rect.right() + 12.0, row_rect.center().y - 9.0),
            Align2::LEFT_CENTER,
            tr.title,
            theme::semibold(15.5),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        ui.painter().text(
            Pos2::new(art_rect.right() + 12.0, row_rect.center().y + 9.5),
            Align2::LEFT_CENTER,
            tr.artist,
            theme::medium(13.5),
            palette.secondary,
        );
        ui.painter().text(
            Pos2::new(rect.left() + 430.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            tr.album,
            theme::medium(14.0),
            palette.secondary,
        );
        ui.painter().text(
            Pos2::new(row_rect.right() - 24.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            format_mm_ss(tr.duration_secs),
            theme::medium(14.0),
            palette.secondary,
        );
    }
}

pub(super) fn render_page_album(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let header_h = 180.0;
    let header_rect = Rect::from_min_size(rect.min, Vec2::new(rect.width(), header_h));
    paint_vertical_gradient_sheet(ui.painter(), header_rect, [0x3B, 0x82, 0xF6], 12);

    let cover_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 20.0, rect.top() + 16.0),
        Vec2::splat(148.0),
    );
    let alb_img = state.live.active_context_image_url.clone();
    let alb_tex = state.resolve_cover(alb_img.as_deref(), &covers[1]);
    paint_tv_cover(ui, cover_rect, alb_tex, 12.0);

    let meta_x = cover_rect.right() + 24.0;
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 22.0),
        Align2::LEFT_TOP,
        "АЛЬБОМ",
        theme::semibold(12.0),
        Color32::from_rgb(0x60, 0xA5, 0xFA),
    );
    let alb_title: Cow<'_, str> =
        if state.is_live_active() && !state.live.active_list_title.is_empty() {
            truncate_chars(&state.live.active_list_title, 34)
        } else {
            Cow::Borrowed("Fragments")
        };
    let alb_sub: Cow<'_, str> =
        if state.is_live_active() && !state.live.active_list_subtitle.is_empty() {
            truncate_chars(&state.live.active_list_subtitle, 48)
        } else {
            Cow::Borrowed("Bonobo · 2022 · 12 треков · 49 мин")
        };
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 44.0),
        Align2::LEFT_TOP,
        alb_title,
        theme::bold(32.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(meta_x, rect.top() + 88.0),
        Align2::LEFT_TOP,
        alb_sub,
        theme::regular(14.5),
        palette.secondary,
    );

    let btn_y = rect.top() + 122.0;
    render_context_action_pills(ui, palette, state, meta_x, btn_y, true);

    let list_top = header_rect.bottom() + 18.0;
    let row_h = 48.0;
    if state.is_live_active() {
        let tracks = std::sync::Arc::clone(&state.live.active_tracks);
        let scroll = state
            .track_scroll_offset
            .min(tracks.len().saturating_sub(1));
        let playing_uri = state
            .live
            .now_playing
            .as_ref()
            .and_then(|n| n.uri.as_deref());
        let list_clip = Rect::from_min_max(
            Pos2::new(rect.left() - 6.0, list_top - 4.0),
            Pos2::new(rect.right() + 6.0, rect.bottom() + 4.0),
        );
        let orig_clip = ui.clip_rect();
        ui.set_clip_rect(list_clip.intersect(orig_clip));
        let start_row = scroll.saturating_sub(1);
        let end_row = (scroll + GRID_COUNT + 1).min(tracks.len());
        for abs_idx in start_row..end_row {
            let tr = &tracks[abs_idx];
            let y = list_top + (abs_idx as f32 - state.track_scroll_visual) * row_h;
            if y + row_h < list_clip.top() || y > list_clip.bottom() {
                continue;
            }
            let row_rect = Rect::from_min_size(
                Pos2::new(rect.left(), y),
                Vec2::new(rect.width(), row_h - 4.0),
            );
            let focused = !state.player_open
                && abs_idx >= scroll
                && abs_idx < scroll + GRID_COUNT
                && state.focus == TvFocusId::GridCard((abs_idx - scroll) as u8);
            let playing = playing_uri.is_some_and(|u| u == tr.uri);
            if focused || playing {
                ui.painter()
                    .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
            }
            paint_focus_ring(
                ui.painter(),
                row_rect,
                CornerRadius::same(8),
                focused,
                ("album-row-live", abs_idx),
            );
            ui.painter().text(
                Pos2::new(row_rect.left() + 20.0, row_rect.center().y),
                Align2::LEFT_CENTER,
                format!("{}", abs_idx + 1),
                theme::medium(14.0),
                if playing {
                    TV_FOCUS_GREEN
                } else {
                    palette.secondary
                },
            );
            ui.painter().text(
                Pos2::new(row_rect.left() + 56.0, row_rect.center().y - 9.0),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.title, 40),
                theme::semibold(15.5),
                if playing {
                    TV_FOCUS_GREEN
                } else {
                    palette.text
                },
            );
            ui.painter().text(
                Pos2::new(row_rect.left() + 56.0, row_rect.center().y + 9.5),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.artist, 40),
                theme::medium(13.5),
                palette.secondary,
            );
            ui.painter().text(
                Pos2::new(row_rect.right() - 24.0, row_rect.center().y),
                Align2::RIGHT_CENTER,
                tr.duration_label(),
                theme::medium(14.0),
                palette.secondary,
            );
        }
        ui.set_clip_rect(orig_clip);
        return;
    }
    for (idx, tr) in SAMPLE_TRACKS.iter().enumerate() {
        let y = list_top + idx as f32 * row_h;
        if y + row_h > rect.bottom() {
            break;
        }
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left(), y),
            Vec2::new(rect.width(), row_h - 4.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        let playing = state.current_track_idx == idx;
        if focused || playing {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("album-row-demo", idx),
        );

        ui.painter().text(
            Pos2::new(row_rect.left() + 20.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            format!("{}", idx + 1),
            theme::medium(14.0),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );
        ui.painter().text(
            Pos2::new(row_rect.left() + 56.0, row_rect.center().y - 9.0),
            Align2::LEFT_CENTER,
            tr.title,
            theme::semibold(15.5),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        let sub_x = row_rect.left() + 56.0;
        if tr.explicit {
            let e_rect = Rect::from_min_size(
                Pos2::new(sub_x, row_rect.center().y + 1.5),
                Vec2::splat(16.0),
            );
            ui.painter()
                .rect_filled(e_rect, CornerRadius::same(3), palette.secondary);
            ui.painter().text(
                e_rect.center(),
                Align2::CENTER_CENTER,
                "E",
                theme::bold(11.0),
                palette.window,
            );
            ui.painter().text(
                Pos2::new(sub_x + 22.0, row_rect.center().y + 9.5),
                Align2::LEFT_CENTER,
                tr.artist,
                theme::medium(13.5),
                palette.secondary,
            );
        } else {
            ui.painter().text(
                Pos2::new(sub_x, row_rect.center().y + 9.5),
                Align2::LEFT_CENTER,
                tr.artist,
                theme::medium(13.5),
                palette.secondary,
            );
        }
        ui.painter().text(
            Pos2::new(row_rect.right() - 24.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            format_mm_ss(tr.duration_secs),
            theme::medium(14.0),
            palette.secondary,
        );
    }
}

pub(super) fn render_page_artist(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let art_img = state.live.active_context_image_url.clone();
    let hero_accent = art_img
        .as_deref()
        .and_then(|u| state.live_cover_colors.get(u))
        .map(|c| c[0])
        .unwrap_or([0x36, 0x41, 0x52]);

    let vis_tracks = state.artist_visible_track_count();
    let has_more_tracks = state.live.active_tracks.len() > 5;
    let all_albums = Arc::clone(&state.live.active_artist_albums);
    let disc_filter = state.artist_disc_filter;
    let disc_count = state.filtered_artist_discography_count();
    let has_disc_section = !all_albums.is_empty();
    let related_items = Arc::clone(&state.live.active_artist_related);
    let has_related = !related_items.is_empty();

    // Compute vertical layout metrics so D-pad focus auto-scrolls smoothly through the full Spotifast artist page.
    let hero_h = 192.0f32;
    let track_row_h = 42.0f32;
    let pop_header_y = hero_h + 20.0;
    let pop_rows_top = pop_header_y + 32.0;
    let pop_rows_h = vis_tracks as f32 * track_row_h;
    let more_btn_y = pop_rows_top + pop_rows_h + 4.0;
    let disc_top = if has_more_tracks {
        more_btn_y + 38.0
    } else {
        pop_rows_top + pop_rows_h + 20.0
    };
    let card_gap = 16.0f32;
    let card_w = (rect.width() - card_gap * 4.0) / 5.0;
    let card_h = 220.0f32;
    let disc_rows = disc_count.div_ceil(5).min(5);
    let disc_cards_top = disc_top + 42.0;
    let disc_block_h = if disc_rows > 0 {
        disc_rows as f32 * (card_h + 16.0)
    } else {
        56.0
    };
    let related_top = if has_disc_section {
        disc_cards_top + disc_block_h + 18.0
    } else {
        disc_top
    };
    let total_h = if has_related {
        related_top + 36.0 + card_h + 24.0
    } else {
        related_top + 24.0
    };
    let max_scroll = (total_h - rect.height()).max(0.0);

    // Auto-scroll target based on current D-pad focus across up to 5 discography rows + Related Artists.
    let target_scroll = match state.focus {
        TvFocusId::ActionPlay | TvFocusId::ActionShuffle | TvFocusId::ActionLike => 0.0,
        TvFocusId::GridCard(idx) if (idx as usize) < vis_tracks => {
            let row_bottom = pop_rows_top + (idx as f32 + 1.0) * track_row_h + 24.0;
            (row_bottom - rect.height()).max(0.0)
        }
        TvFocusId::GridCard(10) => (more_btn_y + 56.0 - rect.height()).max(0.0),
        TvFocusId::GridCard(11..=14) => (disc_top - 24.0).max(0.0),
        TvFocusId::GridCard(idx @ 15..=39) => {
            let row = ((idx - 15) / 5) as f32;
            let row_bottom = disc_cards_top + (row + 1.0) * (card_h + 16.0) + 12.0;
            (row_bottom - rect.height()).max(0.0)
        }
        TvFocusId::GridCard(40..=44) => (related_top - 24.0).max(0.0),
        _ => state.artist_scroll_target_y,
    };
    state.artist_scroll_target_y = target_scroll.clamp(0.0, max_scroll);
    let sy = state.artist_scroll_y;

    let clip_rect = rect.expand2(Vec2::new(6.0, 4.0));
    let mut page_ui = ui.new_child(egui::UiBuilder::new().max_rect(clip_rect));
    page_ui.set_clip_rect(clip_rect);
    let painter = page_ui.painter().clone();

    // 1. Spotifast Hero Banner (dynamic cover-tinted gradient + circular portrait + byline + action pills)
    let hero_rect = Rect::from_min_size(
        Pos2::new(rect.left(), rect.top() - sy),
        Vec2::new(rect.width(), hero_h),
    );
    if hero_rect.bottom() >= clip_rect.top() {
        paint_vertical_gradient_sheet(&painter, hero_rect, hero_accent, 14);

        let avatar_side = 148.0f32;
        let avatar_rect = Rect::from_min_size(
            Pos2::new(hero_rect.left() + 24.0, hero_rect.top() + 22.0),
            Vec2::splat(avatar_side),
        );
        painter.circle_filled(
            avatar_rect.center() + Vec2::new(0.0, 6.0),
            avatar_side * 0.5 + 2.0,
            Color32::from_black_alpha(72),
        );
        let art_tex = state.resolve_cover(art_img.as_deref(), &covers[3 % covers.len()]);
        paint_tv_cover(&mut page_ui, avatar_rect, art_tex, avatar_side * 0.5);

        let meta_x = avatar_rect.right() + 26.0;
        painter.text(
            Pos2::new(meta_x, hero_rect.top() + 22.0),
            Align2::LEFT_TOP,
            "ИСПОЛНИТЕЛЬ",
            theme::semibold(12.0),
            palette.secondary,
        );
        let art_title: Cow<'_, str> =
            if state.is_live_active() && !state.live.active_list_title.is_empty() {
                truncate_chars(&state.live.active_list_title, 28)
            } else {
                Cow::Borrowed("Исполнитель")
            };
        painter.text(
            Pos2::new(meta_x, hero_rect.top() + 42.0),
            Align2::LEFT_TOP,
            art_title,
            theme::bold(40.0),
            palette.text,
        );

        let mut byline_parts: Vec<String> = Vec::new();
        if let Some(f) = state.live.active_artist_followers
            && f > 0
        {
            byline_parts.push(format!("{} подписчиков", format_ru_count_ui(f)));
        }
        if !state.live.active_artist_genres.is_empty() {
            byline_parts.push(state.live.active_artist_genres.join(", "));
        }
        let byline = if !byline_parts.is_empty() {
            Cow::Owned(byline_parts.join("  •  "))
        } else if !state.live.active_list_subtitle.is_empty() {
            truncate_chars(&state.live.active_list_subtitle, 56)
        } else {
            Cow::Borrowed("Популярные треки и дискография")
        };
        painter.text(
            Pos2::new(meta_x, hero_rect.top() + 92.0),
            Align2::LEFT_TOP,
            truncate_chars(&byline, 62),
            theme::regular(14.5),
            palette.secondary,
        );

        render_context_action_pills(
            &mut page_ui,
            palette,
            state,
            meta_x,
            hero_rect.top() + 128.0,
            true,
        );
    }

    // 2. Popular Tracks (Spotifast: 5 by default + "Показать ещё" / "Свернуть" up to 10)
    let pop_y = rect.top() + pop_header_y - sy;
    if pop_y + 30.0 >= clip_rect.top() && pop_y <= clip_rect.bottom() {
        painter.text(
            Pos2::new(rect.left(), pop_y),
            Align2::LEFT_TOP,
            "Популярные треки",
            theme::bold(20.0),
            palette.text,
        );
    }
    let tracks = Arc::clone(&state.live.active_tracks);
    let playing_uri = state.live.now_playing.as_ref().and_then(|n| n.uri.clone());
    for (idx, tr) in tracks.iter().take(vis_tracks).enumerate() {
        let row_y = rect.top() + pop_rows_top + idx as f32 * track_row_h - sy;
        if row_y + track_row_h < clip_rect.top() || row_y > clip_rect.bottom() {
            continue;
        }
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left(), row_y),
            Vec2::new(rect.width(), track_row_h - 4.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        let playing = playing_uri.as_deref().is_some_and(|u| u == tr.uri);
        if focused {
            painter.rect_filled(row_rect, CornerRadius::same(8), palette.surface_hover);
        }
        paint_focus_ring(
            &painter,
            row_rect,
            CornerRadius::same(8),
            focused,
            ("artist-tr-live", idx),
        );
        painter.text(
            Pos2::new(row_rect.left() + 14.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            if playing {
                "▶".to_string()
            } else {
                format!("{}", idx + 1)
            },
            theme::medium(14.0),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );
        let art = Rect::from_min_size(
            Pos2::new(row_rect.left() + 42.0, row_rect.center().y - 15.0),
            Vec2::splat(30.0),
        );
        let tex_id = state.resolve_cover(tr.image_url.as_deref(), &covers[idx % covers.len()]);
        paint_tv_cover(&mut page_ui, art, tex_id, 4.0);
        painter.text(
            Pos2::new(art.right() + 12.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            truncate_chars(&tr.title, 34),
            theme::semibold(15.0),
            if playing {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        if !tr.album.is_empty() {
            painter.text(
                Pos2::new(
                    row_rect.left() + row_rect.width() * 0.56,
                    row_rect.center().y,
                ),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.album, 26),
                theme::regular(13.5),
                palette.secondary,
            );
        }
        painter.text(
            Pos2::new(row_rect.right() - 16.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            tr.duration_label(),
            theme::medium(14.0),
            palette.secondary,
        );
    }

    if has_more_tracks {
        let btn_y = rect.top() + more_btn_y - sy;
        if btn_y + 32.0 >= clip_rect.top() && btn_y <= clip_rect.bottom() {
            let btn_rect =
                Rect::from_min_size(Pos2::new(rect.left(), btn_y), Vec2::new(150.0, 30.0));
            let focused = !state.player_open && state.focus == TvFocusId::GridCard(10);
            if focused {
                painter.rect_filled(btn_rect, CornerRadius::same(15), palette.surface_hover);
            }
            paint_focus_ring(
                &painter,
                btn_rect,
                CornerRadius::same(15),
                focused,
                ("artist-more", 0),
            );
            painter.text(
                btn_rect.center(),
                Align2::CENTER_CENTER,
                if state.artist_show_all_tracks {
                    "Свернуть"
                } else {
                    "Показать ещё"
                },
                theme::semibold(13.5),
                if focused {
                    palette.text
                } else {
                    palette.secondary
                },
            );
        }
    }

    // 3. Discography with 4 Spotifast filter categories (Все / Альбомы / Синглы/EP / Мини-альбомы)
    if has_disc_section {
        let d_y = rect.top() + disc_top - sy;
        if d_y + 38.0 >= clip_rect.top() && d_y <= clip_rect.bottom() {
            painter.text(
                Pos2::new(rect.left(), d_y),
                Align2::LEFT_TOP,
                format!("Дискография ({disc_count})"),
                theme::bold(20.0),
                palette.text,
            );
            let chip_labels = ["Все", "Альбомы", "Синглы/EP", "Мини-альбомы"];
            let chip_widths = [58.0_f32, 96.0, 108.0, 134.0];
            let mut chip_xs = [0.0_f32; 4];
            let mut cx = rect.left() + 196.0;
            for c_idx in 0..4 {
                chip_xs[c_idx] = cx;
                cx += chip_widths[c_idx] + 10.0;
            }
            // Background chips
            for c_idx in 0..4 {
                let chip_rect = Rect::from_min_size(
                    Pos2::new(chip_xs[c_idx], d_y - 2.0),
                    Vec2::new(chip_widths[c_idx], 28.0),
                );
                let focused =
                    !state.player_open && state.focus == TvFocusId::GridCard((11 + c_idx) as u8);
                painter.rect_filled(
                    chip_rect,
                    CornerRadius::same(14),
                    if focused {
                        palette.surface_hover
                    } else {
                        palette.surface
                    },
                );
            }
            // Fluid sliding active category pill
            let vis_f = state.artist_chip_visual.clamp(0.0, 3.0);
            let lo = (vis_f.floor() as usize).min(3);
            let hi = (lo + 1).min(3);
            let frac = vis_f - lo as f32;
            let pill_x = chip_xs[lo] + (chip_xs[hi] - chip_xs[lo]) * frac;
            let pill_w = chip_widths[lo] + (chip_widths[hi] - chip_widths[lo]) * frac;
            let pill_rect =
                Rect::from_min_size(Pos2::new(pill_x, d_y - 2.0), Vec2::new(pill_w, 28.0));
            painter.rect_filled(pill_rect, CornerRadius::same(14), palette.text);

            for (c_idx, label) in chip_labels.iter().enumerate() {
                let chip_rect = Rect::from_min_size(
                    Pos2::new(chip_xs[c_idx], d_y - 2.0),
                    Vec2::new(chip_widths[c_idx], 28.0),
                );
                let active_chip = state.artist_disc_filter as usize == c_idx;
                let focused =
                    !state.player_open && state.focus == TvFocusId::GridCard((11 + c_idx) as u8);
                paint_focus_ring(
                    &painter,
                    chip_rect,
                    CornerRadius::same(14),
                    focused,
                    ("artist-chip", c_idx),
                );
                painter.text(
                    chip_rect.center(),
                    Align2::CENTER_CENTER,
                    *label,
                    theme::semibold(13.0),
                    if active_chip {
                        Color32::BLACK
                    } else {
                        palette.text
                    },
                );
            }
        }

        if disc_count == 0 {
            let empty_y = rect.top() + disc_cards_top + 10.0 - sy;
            if empty_y + 28.0 >= clip_rect.top() && empty_y <= clip_rect.bottom() {
                painter.text(
                    Pos2::new(rect.left(), empty_y),
                    Align2::LEFT_TOP,
                    "В этой категории пока нет релизов",
                    theme::medium(14.5),
                    palette.secondary,
                );
            }
        }

        for (idx, item) in all_albums
            .iter()
            .filter(|it| TvUiState::artist_disc_matches(it, disc_filter))
            .take(25)
            .enumerate()
        {
            let row = idx / 5;
            let col = idx % 5;
            let cy = rect.top() + disc_cards_top + row as f32 * (card_h + 16.0) - sy;
            if cy + card_h < clip_rect.top() || cy > clip_rect.bottom() {
                continue;
            }
            let card_rect = Rect::from_min_size(
                Pos2::new(rect.left() + col as f32 * (card_w + card_gap), cy),
                Vec2::new(card_w, card_h),
            );
            let focused =
                !state.player_open && state.focus == TvFocusId::GridCard((15 + idx) as u8);
            painter.rect_filled(
                card_rect,
                CornerRadius::same(12),
                if focused {
                    palette.surface_hover
                } else {
                    palette.panel
                },
            );
            paint_focus_ring(
                &painter,
                card_rect,
                CornerRadius::same(12),
                focused,
                ("artist-disc", idx),
            );
            let art_side = (card_w - 24.0).clamp(88.0, 142.0);
            let art_rect = Rect::from_min_size(
                Pos2::new(
                    card_rect.center().x - art_side * 0.5,
                    card_rect.top() + 12.0,
                ),
                Vec2::splat(art_side),
            );
            let tex_id =
                state.resolve_cover(item.image_url.as_deref(), &covers[idx % covers.len()]);
            paint_tv_cover(&mut page_ui, art_rect, tex_id, 8.0);
            painter.text(
                Pos2::new(card_rect.left() + 12.0, art_rect.bottom() + 12.0),
                Align2::LEFT_TOP,
                truncate_chars(&item.title, 18),
                theme::semibold(14.0),
                palette.text,
            );
            painter.text(
                Pos2::new(card_rect.left() + 12.0, art_rect.bottom() + 33.0),
                Align2::LEFT_TOP,
                truncate_chars(&item.subtitle, 20),
                theme::regular(12.5),
                palette.secondary,
            );
        }
    }

    if !has_disc_section && state.live.loading {
        let d_y = rect.top() + disc_top - sy;
        if d_y + 28.0 >= clip_rect.top() && d_y <= clip_rect.bottom() {
            painter.text(
                Pos2::new(rect.left(), d_y),
                Align2::LEFT_TOP,
                "Загрузка дискографии…",
                theme::medium(14.5),
                palette.secondary,
            );
        }
    }

    // 4. Fans Also Like (always rendered below Discography when available, matching Spotifast)
    if has_related {
        let r_y = rect.top() + related_top - sy;
        if r_y + 30.0 >= clip_rect.top() && r_y <= clip_rect.bottom() {
            painter.text(
                Pos2::new(rect.left(), r_y),
                Align2::LEFT_TOP,
                "Поклонникам также нравится",
                theme::bold(20.0),
                palette.text,
            );
        }
        let cards_y = r_y + 34.0;
        if cards_y + card_h >= clip_rect.top() && cards_y <= clip_rect.bottom() {
            for (idx, item) in related_items.iter().take(5).enumerate() {
                let card_rect = Rect::from_min_size(
                    Pos2::new(rect.left() + idx as f32 * (card_w + card_gap), cards_y),
                    Vec2::new(card_w, card_h),
                );
                let focused =
                    !state.player_open && state.focus == TvFocusId::GridCard((40 + idx) as u8);
                painter.rect_filled(
                    card_rect,
                    CornerRadius::same(12),
                    if focused {
                        palette.surface_hover
                    } else {
                        palette.panel
                    },
                );
                paint_focus_ring(
                    &painter,
                    card_rect,
                    CornerRadius::same(12),
                    focused,
                    ("artist-rel", idx),
                );
                let art_side = (card_w - 24.0).clamp(88.0, 138.0);
                let art_rect = Rect::from_min_size(
                    Pos2::new(
                        card_rect.center().x - art_side * 0.5,
                        card_rect.top() + 14.0,
                    ),
                    Vec2::splat(art_side),
                );
                let tex_id =
                    state.resolve_cover(item.image_url.as_deref(), &covers[idx % covers.len()]);
                paint_tv_cover(&mut page_ui, art_rect, tex_id, art_side * 0.5);
                painter.text(
                    Pos2::new(card_rect.center().x, art_rect.bottom() + 12.0),
                    Align2::CENTER_TOP,
                    truncate_chars(&item.title, 18),
                    theme::semibold(14.0),
                    palette.text,
                );
                painter.text(
                    Pos2::new(card_rect.center().x, art_rect.bottom() + 33.0),
                    Align2::CENTER_TOP,
                    "Исполнитель",
                    theme::regular(12.5),
                    palette.secondary,
                );
            }
        }
    }
}

pub(super) fn render_page_library(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let lib_label = match state.library_chip {
        LibraryChip::Playlists => "Плейлисты",
        LibraryChip::Albums => "Альбомы",
        LibraryChip::Artists => "Исполнители",
    };
    let live_total = if state.is_live_active() {
        state.live_library_cards_arc().len()
    } else {
        LIBRARY_ENTRIES.len()
    };
    ui.painter().text(
        rect.min,
        Align2::LEFT_TOP,
        format!("Медиатека · {lib_label} ({live_total})"),
        theme::bold(26.0),
        palette.text,
    );

    let grid_top = rect.top() + 44.0;
    let gap_x = 18.0;
    let gap_y = 18.0;
    let card_w = (rect.width() - gap_x * 3.0) / 4.0;
    let card_h = (rect.height() - 44.0 - gap_y) / 2.0;

    if state.is_live_active() {
        let cards = state.live_library_cards_arc();
        if cards.is_empty() {
            let msg = if state.live.loading {
                "Загрузка раздела медиатеки…"
            } else {
                "В этом разделе пока нет элементов."
            };
            ui.painter().text(
                Pos2::new(rect.left(), grid_top + 16.0),
                Align2::LEFT_TOP,
                msg,
                theme::medium(15.0),
                palette.secondary,
            );
            return;
        }
        let total_rows = cards.len().div_ceil(GRID_COLS);
        let max_scroll_row = total_rows.saturating_sub(2);
        if state.library_scroll_row > max_scroll_row {
            state.library_scroll_row = max_scroll_row;
        }
        let start_idx = state.library_scroll_row * GRID_COLS;
        if total_rows > 2 {
            ui.painter().text(
                Pos2::new(rect.right(), rect.top() + 8.0),
                Align2::RIGHT_TOP,
                format!(
                    "Ряд {}/{} · ↑/↓",
                    state.library_scroll_row + 1,
                    max_scroll_row + 1
                ),
                theme::medium(13.0),
                palette.secondary,
            );
        }
        let lib_frac_offset =
            (state.library_scroll_row as f32 - state.library_scroll_visual) * (card_h + gap_y);
        for (idx, entry) in cards.iter().skip(start_idx).take(GRID_COUNT).enumerate() {
            let abs_idx = start_idx + idx;
            let row = idx / GRID_COLS;
            let col = idx % GRID_COLS;
            let card_rect = Rect::from_min_size(
                Pos2::new(
                    rect.left() + col as f32 * (card_w + gap_x),
                    grid_top + row as f32 * (card_h + gap_y) + lib_frac_offset,
                ),
                Vec2::new(card_w, card_h),
            );
            let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
            let is_playing_card = state.is_card_currently_playing(entry);
            ui.painter().rect_filled(
                card_rect,
                CornerRadius::same(12),
                if focused {
                    palette.surface_hover
                } else {
                    palette.surface
                },
            );
            paint_focus_ring(
                ui.painter(),
                card_rect,
                CornerRadius::same(12),
                focused,
                ("lib-card-live", abs_idx),
            );

            let art_side = (card_h - 68.0).min(card_w - 28.0).max(76.0);
            let art_rect = Rect::from_min_size(
                Pos2::new(
                    card_rect.center().x - art_side * 0.5,
                    card_rect.top() + 12.0,
                ),
                Vec2::splat(art_side),
            );
            if entry.kind == LiveItemKind::LikedSongs {
                paint_liked_songs_tile(ui, art_rect, CornerRadius::same(10), 34.0);
            } else {
                let tex_id = state
                    .resolve_cover(entry.image_url.as_deref(), &covers[abs_idx % covers.len()]);
                let radius = if entry.kind == LiveItemKind::Artist {
                    art_side * 0.5
                } else {
                    10.0
                };
                paint_tv_cover(ui, art_rect, tex_id, radius);
            }
            ui.painter().text(
                Pos2::new(card_rect.left() + 14.0, art_rect.bottom() + 10.0),
                Align2::LEFT_TOP,
                truncate_chars(&entry.title, 20),
                theme::semibold(15.0),
                if is_playing_card {
                    TV_FOCUS_GREEN
                } else {
                    palette.text
                },
            );
            ui.painter().text(
                Pos2::new(card_rect.left() + 14.0, art_rect.bottom() + 31.0),
                Align2::LEFT_TOP,
                truncate_chars(&entry.subtitle, 22),
                theme::regular(12.5),
                palette.secondary,
            );
        }
        return;
    }

    for (idx, entry) in LIBRARY_ENTRIES.iter().enumerate() {
        let row = idx / GRID_COLS;
        let col = idx % GRID_COLS;
        let card_rect = Rect::from_min_size(
            Pos2::new(
                rect.left() + col as f32 * (card_w + gap_x),
                grid_top + row as f32 * (card_h + gap_y),
            ),
            Vec2::new(card_w, card_h),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        ui.painter().rect_filled(
            card_rect,
            CornerRadius::same(12),
            if focused {
                palette.surface_hover
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            card_rect,
            CornerRadius::same(12),
            focused,
            ("lib-card-demo", idx),
        );

        let art_side = (card_h - 68.0).min(card_w - 28.0).max(76.0);
        let art_rect = Rect::from_min_size(
            Pos2::new(
                card_rect.center().x - art_side * 0.5,
                card_rect.top() + 12.0,
            ),
            Vec2::splat(art_side),
        );
        if entry.liked_gradient {
            paint_liked_songs_tile(ui, art_rect, CornerRadius::same(10), 34.0);
        } else {
            paint_tv_cover(ui, art_rect, covers[idx % covers.len()].id(), 10.0);
        }
        ui.painter().text(
            Pos2::new(card_rect.left() + 14.0, art_rect.bottom() + 10.0),
            Align2::LEFT_TOP,
            entry.title,
            theme::semibold(15.0),
            if state.active_lib_item == idx {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        ui.painter().text(
            Pos2::new(card_rect.left() + 14.0, art_rect.bottom() + 31.0),
            Align2::LEFT_TOP,
            entry.subtitle,
            theme::regular(12.5),
            palette.secondary,
        );
    }
}
