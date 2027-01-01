use super::*;

pub(super) fn render_original_sidebar(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    ui.painter().rect_filled(rect, 0.0, SIDEBAR_BG);
    ui.painter().line_segment(
        [rect.right_top(), rect.right_bottom()],
        Stroke::new(1.0, palette.outline),
    );

    let pad_x = 14.0;
    let inner_w = rect.width() - pad_x * 2.0;

    // Top block: Home & Search (NO Spotifast logo).
    for (idx, (id, icon, label, target_page)) in [
        (TvFocusId::RailHome, Icon::House, "Главная", TvPage::Home),
        (TvFocusId::RailSearch, Icon::Search, "Поиск", TvPage::Search),
    ]
    .iter()
    .enumerate()
    {
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left() + pad_x, rect.top() + 14.0 + idx as f32 * 38.0),
            Vec2::new(inner_w, 34.0),
        );
        let focused = !state.player_open && state.focus == *id;
        let active = state.page == *target_page;
        if focused {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface_active);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("sidebar-nav", *id),
        );
        let fg = if focused || active {
            palette.text
        } else {
            palette.secondary
        };
        let icon_rect = Rect::from_center_size(
            Pos2::new(row_rect.left() + 16.0, row_rect.center().y),
            Vec2::splat(19.0),
        );
        theme::paint_icon(ui, *icon, icon_rect, 18.0, fg);
        ui.painter().text(
            Pos2::new(row_rect.left() + 40.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            *label,
            theme::semibold(14.5),
            fg,
        );
    }

    // Thin divider.
    let div_y = rect.top() + 94.0;
    ui.painter().line_segment(
        [
            Pos2::new(rect.left() + pad_x, div_y),
            Pos2::new(rect.right() - pad_x, div_y),
        ],
        Stroke::new(1.0, palette.outline),
    );

    // Library header + compact action icons (Search, Plus, Grid, PanelLeft).
    let lib_y = div_y + 18.0;
    let lib_icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + pad_x + 14.0, lib_y),
        Vec2::splat(18.0),
    );
    theme::paint_icon(ui, Icon::Library, lib_icon_rect, 18.0, palette.text);
    ui.painter().text(
        Pos2::new(rect.left() + pad_x + 34.0, lib_y),
        Align2::LEFT_CENTER,
        "Медиатека",
        theme::semibold(14.5),
        palette.text,
    );

    // Filter chips in 2x2 rows so Cyrillic labels never clip or overlap.
    let chip_row1_y = lib_y + 22.0;
    let chips_r1 = [
        (
            TvFocusId::RailChipPlaylists,
            LibraryChip::Playlists,
            "Плейлисты",
            88.0,
        ),
        (
            TvFocusId::RailChipAlbums,
            LibraryChip::Albums,
            "Альбомы",
            76.0,
        ),
    ];
    let mut cx = rect.left() + pad_x;
    for (id, chip, label, w) in chips_r1 {
        let chip_rect = Rect::from_min_size(Pos2::new(cx, chip_row1_y), Vec2::new(w, 24.0));
        let focused = !state.player_open && state.focus == id;
        let selected = state.library_chip == chip;
        let fill = if selected {
            palette.text
        } else if focused {
            palette.surface_hover
        } else {
            palette.surface
        };
        ui.painter()
            .rect_filled(chip_rect, CornerRadius::same(12), fill);
        paint_focus_ring(
            ui.painter(),
            chip_rect,
            CornerRadius::same(12),
            focused,
            ("sidebar-chip-a", id),
        );
        ui.painter().text(
            chip_rect.center(),
            Align2::CENTER_CENTER,
            label,
            theme::medium(12.0),
            if selected {
                palette.window
            } else {
                palette.text
            },
        );
        cx += w + 8.0;
    }

    let chip_row2_y = chip_row1_y + 30.0;
    let chips_r2 = [(
        TvFocusId::RailChipArtists,
        LibraryChip::Artists,
        "Исполнители",
        106.0,
    )];
    let mut cx2 = rect.left() + pad_x;
    for (id, chip, label, w) in chips_r2 {
        let chip_rect = Rect::from_min_size(Pos2::new(cx2, chip_row2_y), Vec2::new(w, 24.0));
        let focused = !state.player_open && state.focus == id;
        let selected = state.library_chip == chip;
        let fill = if selected {
            palette.text
        } else if focused {
            palette.surface_hover
        } else {
            palette.surface
        };
        ui.painter()
            .rect_filled(chip_rect, CornerRadius::same(12), fill);
        paint_focus_ring(
            ui.painter(),
            chip_rect,
            CornerRadius::same(12),
            focused,
            ("sidebar-chip-b", id),
        );
        ui.painter().text(
            chip_rect.center(),
            Align2::CENTER_CENTER,
            label,
            theme::medium(12.0),
            if selected {
                palette.window
            } else {
                palette.text
            },
        );
        cx2 += w + 8.0;
    }

    // Library list down to the bottom of the screen.
    let list_top = chip_row2_y + 36.0;
    let row_h = 54.0;
    if state.is_live_active() {
        let cards = state.live_library_cards_arc();
        if cards.is_empty() {
            let status_txt = if state.live.loading {
                "Загрузка медиатеки…"
            } else {
                "Список пуст"
            };
            ui.painter().text(
                Pos2::new(rect.left() + 14.0, list_top + 14.0),
                Align2::LEFT_TOP,
                status_txt,
                theme::regular(12.5),
                palette.secondary,
            );
            return;
        }
        let max_scroll = cards.len().saturating_sub(LIB_ITEM_COUNT);
        if state.sidebar_scroll > max_scroll {
            state.sidebar_scroll = max_scroll;
        }
        let scroll_off = state.sidebar_scroll;
        let sb_frac_offset = (scroll_off as f32 - state.sidebar_scroll_visual) * row_h;
        for (idx, entry) in cards
            .iter()
            .skip(scroll_off)
            .take(LIB_ITEM_COUNT)
            .enumerate()
        {
            let abs_idx = scroll_off + idx;
            let y = list_top + idx as f32 * row_h + sb_frac_offset;
            if y + 36.0 > rect.bottom() {
                break;
            }
            let row_rect = Rect::from_min_size(
                Pos2::new(rect.left() + 8.0, y),
                Vec2::new(rect.width() - 16.0, row_h - 4.0),
            );
            let focused = !state.player_open && state.focus == TvFocusId::RailLibItem(idx as u8);
            let is_active_row = state.is_card_currently_playing(entry);
            let _ = abs_idx;
            if focused {
                ui.painter()
                    .rect_filled(row_rect, CornerRadius::same(8), palette.surface_active);
            }
            paint_focus_ring(
                ui.painter(),
                row_rect,
                CornerRadius::same(8),
                focused,
                ("sidebar-lib-live", idx),
            );

            let cover_rect = Rect::from_min_size(
                Pos2::new(row_rect.left() + 6.0, row_rect.center().y - 18.0),
                Vec2::splat(36.0),
            );
            if entry.kind == LiveItemKind::LikedSongs {
                paint_liked_songs_tile(ui, cover_rect, CornerRadius::same(5), 16.0);
            } else {
                let tex_id =
                    state.resolve_cover(entry.image_url.as_deref(), &covers[idx % covers.len()]);
                paint_tv_cover(ui, cover_rect, tex_id, 5.0);
            }

            let text_x = cover_rect.right() + 10.0;
            ui.painter().text(
                Pos2::new(text_x, row_rect.center().y - 8.5),
                Align2::LEFT_CENTER,
                truncate_chars(&entry.title, 19),
                theme::semibold(14.0),
                if is_active_row {
                    TV_FOCUS_GREEN
                } else {
                    palette.text
                },
            );
            ui.painter().text(
                Pos2::new(text_x, row_rect.center().y + 9.0),
                Align2::LEFT_CENTER,
                truncate_chars(&entry.subtitle, 20),
                theme::medium(12.5),
                palette.secondary,
            );
        }
        return;
    }
    for (idx, entry) in LIBRARY_ENTRIES.iter().enumerate() {
        let y = list_top + idx as f32 * row_h;
        if y + 36.0 > rect.bottom() {
            break;
        }
        let row_rect = Rect::from_min_size(
            Pos2::new(rect.left() + 8.0, y),
            Vec2::new(rect.width() - 16.0, row_h - 4.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::RailLibItem(idx as u8);
        let is_playing_row = state.active_lib_item == idx;
        if focused {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface_active);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("sidebar-lib-demo", idx),
        );

        let cover_rect = Rect::from_min_size(
            Pos2::new(row_rect.left() + 6.0, row_rect.center().y - 18.0),
            Vec2::splat(36.0),
        );
        if entry.liked_gradient {
            paint_liked_songs_tile(ui, cover_rect, CornerRadius::same(5), 16.0);
        } else {
            paint_tv_cover(ui, cover_rect, covers[idx % covers.len()].id(), 5.0);
        }

        let text_x = cover_rect.right() + 10.0;
        ui.painter().text(
            Pos2::new(text_x, row_rect.center().y - 8.5),
            Align2::LEFT_CENTER,
            entry.title,
            theme::semibold(14.0),
            if is_playing_row {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        ui.painter().text(
            Pos2::new(text_x, row_rect.center().y + 9.0),
            Align2::LEFT_CENTER,
            entry.subtitle,
            theme::medium(12.5),
            palette.secondary,
        );

        if entry.pinned {
            let pin_rect = Rect::from_center_size(
                Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
                Vec2::splat(14.0),
            );
            theme::paint_icon(ui, Icon::Pin, pin_rect, 13.0, palette.dim);
        } else if is_playing_row {
            let spk_rect = Rect::from_center_size(
                Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
                Vec2::splat(15.0),
            );
            theme::paint_icon(ui, Icon::Volume2, spk_rect, 14.0, TV_FOCUS_GREEN);
        }
    }
}

pub(super) fn render_top_bar(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    current_cover: &TextureHandle,
    main_rect: Rect,
) {
    let center_y = main_rect.top() + 26.0;

    // Back / Forward circle buttons.
    for (idx, (id, icon)) in [
        (TvFocusId::TopBack, Icon::ChevronLeft),
        (TvFocusId::TopForward, Icon::ChevronRight),
    ]
    .iter()
    .enumerate()
    {
        let center = Pos2::new(main_rect.left() + 18.0 + idx as f32 * 40.0, center_y);
        let btn_rect = Rect::from_center_size(center, Vec2::splat(32.0));
        let focused = !state.player_open && state.focus == *id;
        ui.painter().circle_filled(
            center,
            16.0,
            if focused {
                palette.surface_active
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            btn_rect,
            CornerRadius::same(16),
            focused,
            ("topbar-nav", *id),
        );
        theme::paint_icon(ui, *icon, btn_rect, 17.0, palette.text);
    }

    // Search bar pill.
    let droplet_w = TvLayoutMetrics::from_rect(main_rect).droplet_w;
    let settings_center = Pos2::new(main_rect.right() - droplet_w - 28.0, center_y);
    let search_left = main_rect.left() + 90.0;
    let search_w = (settings_center.x - 28.0 - search_left).clamp(180.0, 340.0);
    let search_rect = Rect::from_min_size(
        Pos2::new(search_left, center_y - 18.0),
        Vec2::new(search_w, 36.0),
    );
    let search_focused = !state.player_open && state.focus == TvFocusId::TopSearch;
    ui.painter().rect_filled(
        search_rect,
        CornerRadius::same(18),
        if search_focused {
            palette.surface_hover
        } else {
            palette.surface
        },
    );
    paint_focus_ring(
        ui.painter(),
        search_rect,
        CornerRadius::same(18),
        search_focused,
        "topbar-search",
    );
    let s_icon = Rect::from_center_size(
        Pos2::new(search_rect.left() + 18.0, search_rect.center().y),
        Vec2::splat(16.0),
    );
    theme::paint_icon(ui, Icon::Search, s_icon, 15.0, palette.secondary);
    ui.painter().text(
        Pos2::new(search_rect.left() + 36.0, search_rect.center().y),
        Align2::LEFT_CENTER,
        if !state.search.query.is_empty() {
            state.search.query.as_str()
        } else if !state.is_live_active() && state.page == TvPage::Search {
            "Bonobo"
        } else {
            "Поиск в Spotifast..."
        },
        theme::regular(13.5),
        if state.page == TvPage::Search || search_focused {
            palette.text
        } else {
            palette.secondary
        },
    );

    // Settings gear button.
    let settings_rect = Rect::from_center_size(settings_center, Vec2::splat(34.0));
    let settings_focused = !state.player_open && state.focus == TvFocusId::TopSettings;
    let settings_active = state.page == TvPage::Settings;
    ui.painter().circle_filled(
        settings_center,
        17.0,
        if settings_focused || settings_active {
            palette.surface_active
        } else {
            palette.surface
        },
    );
    paint_focus_ring(
        ui.painter(),
        settings_rect,
        CornerRadius::same(17),
        settings_focused,
        "topbar-settings",
    );
    theme::paint_icon(
        ui,
        Icon::Settings,
        settings_rect,
        17.0,
        if settings_active {
            TV_FOCUS_GREEN
        } else {
            palette.text
        },
    );

    // Top-right Player Droplet Tab ("капля-вкладка плеера").
    let droplet_rect = Rect::from_min_size(
        Pos2::new(main_rect.right() - droplet_w, main_rect.top()),
        Vec2::new(droplet_w, 54.0),
    );
    render_player_droplet_tab(ui, palette, state, current_cover, droplet_rect);
}

pub(super) fn render_player_droplet_tab(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    cover: &TextureHandle,
    rect: Rect,
) {
    let focused = !state.player_open && state.focus == TvFocusId::TopPlayerDroplet;
    let track = state.current_track();
    let droplet_radius = CornerRadius {
        nw: 27,
        ne: 10,
        sw: 27,
        se: 16,
    };

    let bg = if focused {
        Color32::from_rgb(0x16, 0x38, 0x26)
    } else {
        Color32::from_rgb(0x17, 0x22, 0x1D)
    };
    ui.painter().rect_filled(rect, droplet_radius, bg);
    ui.painter().rect_stroke(
        rect,
        droplet_radius,
        Stroke::new(
            1.2,
            if focused {
                TV_FOCUS_GREEN
            } else {
                Color32::from_rgb(0x28, 0x4A, 0x37)
            },
        ),
        egui::StrokeKind::Inside,
    );
    paint_focus_ring(ui.painter(), rect, droplet_radius, focused, "droplet-tab");

    let cover_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 8.0, rect.center().y - 19.0),
        Vec2::splat(38.0),
    );
    let np_img = state
        .live
        .now_playing
        .as_ref()
        .and_then(|n| n.image_url.clone());
    let droplet_tex = state.resolve_cover(np_img.as_deref(), cover);
    paint_tv_cover(ui, cover_rect, droplet_tex, 12.0);

    let (title_text, artist_text): (Cow<'_, str>, Cow<'_, str>) =
        if let Some(ref np) = state.live.now_playing {
            (
                truncate_chars(clean_track_title(&np.title), 22),
                truncate_chars(&np.artist, 24),
            )
        } else if state.is_live_active() {
            (
                Cow::Borrowed("Выберите трек"),
                Cow::Borrowed(if state.live.loading {
                    "Загрузка Spotify…"
                } else {
                    "Готово к воспроизведению"
                }),
            )
        } else {
            (Cow::Borrowed(track.title), Cow::Borrowed(track.artist))
        };
    let text_x = cover_rect.right() + 12.0;
    ui.painter().text(
        Pos2::new(text_x, rect.center().y - 9.5),
        Align2::LEFT_CENTER,
        title_text,
        theme::semibold(15.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(text_x, rect.center().y + 9.5),
        Align2::LEFT_CENTER,
        artist_text,
        theme::medium(13.5),
        palette.secondary,
    );
}
