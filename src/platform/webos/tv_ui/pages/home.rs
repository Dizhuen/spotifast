use super::super::*;

pub(in crate::platform::webos::tv_ui) fn render_page_home(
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

pub(in crate::platform::webos::tv_ui) fn render_context_action_pills(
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
