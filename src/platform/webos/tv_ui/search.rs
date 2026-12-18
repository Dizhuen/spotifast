use super::*;

pub(super) fn search_kb_grid(ru: bool) -> [[&'static str; 7]; 4] {
    if ru {
        [
            ["А", "Б", "В", "Г", "Д", "Е", "Ж"],
            ["З", "И", "Й", "К", "Л", "М", "Н"],
            ["О", "П", "Р", "С", "Т", "У", "Ф"],
            ["Х", "Ц", "Ч", "Ш", "Щ", "Ы", "Ь"],
        ]
    } else {
        [
            ["A", "B", "C", "D", "E", "F", "G"],
            ["H", "I", "J", "K", "L", "M", "N"],
            ["O", "P", "Q", "R", "S", "T", "U"],
            ["V", "W", "X", "Y", "Z", "-", "'"],
        ]
    }
}

pub(super) fn render_search_tracks_tab(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    search: &LiveSearchResults,
    rect: Rect,
    split_top: f32,
) {
    let total = search.tracks.len();
    let header = if total == 0 {
        "Треки".to_string()
    } else {
        let start = state.search_scroll_offset.min(total.saturating_sub(1)) + 1;
        let end = (state.search_scroll_offset + SEARCH_TRACK_ROWS).min(total);
        format!("Треки ({start}–{end} из {total})")
    };
    ui.painter().text(
        Pos2::new(rect.left(), split_top),
        Align2::LEFT_TOP,
        header,
        theme::bold(19.0),
        palette.text,
    );
    if total == 0 {
        ui.painter().text(
            Pos2::new(rect.left(), split_top + 36.0),
            Align2::LEFT_TOP,
            "Треки по этому запросу не найдены.",
            theme::regular(15.0),
            palette.secondary,
        );
        return;
    }
    let row_h = 46.0;
    let row_gap = 6.0;
    for (slot, tr) in search
        .tracks
        .iter()
        .skip(state.search_scroll_offset)
        .take(SEARCH_TRACK_ROWS)
        .enumerate()
    {
        let abs_idx = state.search_scroll_offset + slot;
        let row_rect = Rect::from_min_size(
            Pos2::new(
                rect.left(),
                split_top + 32.0 + slot as f32 * (row_h + row_gap),
            ),
            Vec2::new(rect.width(), row_h),
        );
        let focused = !state.player_open
            && !state.search_kb_open
            && state.focus == TvFocusId::GridCard(slot as u8);
        if focused {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("search-tab-tr", slot),
        );
        ui.painter().text(
            Pos2::new(row_rect.left() + 18.0, row_rect.center().y),
            Align2::CENTER_CENTER,
            format!("{}", abs_idx + 1),
            theme::medium(13.0),
            palette.secondary,
        );
        let art = Rect::from_min_size(
            Pos2::new(row_rect.left() + 36.0, row_rect.center().y - 17.0),
            Vec2::splat(34.0),
        );
        let tex_id = state.resolve_cover(tr.image_url.as_deref(), &covers[abs_idx % covers.len()]);
        paint_tv_cover(ui, art, tex_id, 5.0);
        ui.painter().text(
            Pos2::new(art.right() + 12.0, row_rect.center().y - 8.5),
            Align2::LEFT_CENTER,
            truncate_chars(&tr.title, 44),
            theme::semibold(14.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(art.right() + 12.0, row_rect.center().y + 9.5),
            Align2::LEFT_CENTER,
            truncate_chars(&tr.artist, 40),
            theme::medium(13.0),
            palette.secondary,
        );
        if !tr.album.is_empty() {
            ui.painter().text(
                Pos2::new(row_rect.right() - 104.0, row_rect.center().y),
                Align2::RIGHT_CENTER,
                truncate_chars(&tr.album, 28),
                theme::regular(13.0),
                palette.secondary,
            );
        }
        ui.painter().text(
            Pos2::new(row_rect.right() - 16.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            tr.duration_label(),
            theme::regular(13.0),
            palette.secondary,
        );
    }
}

pub(super) fn render_search_cards_tab(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    search: &LiveSearchResults,
    rect: Rect,
    split_top: f32,
) {
    let (title, empty_msg, items, is_round): (&str, &str, &[LiveCardItem], bool) =
        match state.search_filter {
            2 => (
                "Исполнители",
                "Исполнители по этому запросу не найдены.",
                &search.artists,
                true,
            ),
            3 => (
                "Альбомы",
                "Альбомы по этому запросу не найдены.",
                &search.albums,
                false,
            ),
            _ => (
                "Плейлисты",
                "Плейлисты по этому запросу не найдены.",
                &search.playlists,
                false,
            ),
        };
    let total = items.len();
    let max_vis = SEARCH_GRID_COLS * SEARCH_GRID_ROWS;
    let skip = state.search_scroll_offset * SEARCH_GRID_COLS;
    let header = if total == 0 {
        title.to_string()
    } else {
        let start = skip.min(total.saturating_sub(1)) + 1;
        let end = (skip + max_vis).min(total);
        format!("{title} ({start}–{end} из {total})")
    };
    ui.painter().text(
        Pos2::new(rect.left(), split_top),
        Align2::LEFT_TOP,
        header,
        theme::bold(19.0),
        palette.text,
    );
    if total == 0 {
        ui.painter().text(
            Pos2::new(rect.left(), split_top + 36.0),
            Align2::LEFT_TOP,
            empty_msg,
            theme::regular(15.0),
            palette.secondary,
        );
        return;
    }
    let gap = 16.0;
    let card_w = (rect.width() - gap * (SEARCH_GRID_COLS as f32 - 1.0)) / SEARCH_GRID_COLS as f32;
    let avail_h = (rect.bottom() - split_top - 34.0).max(220.0);
    let card_h = ((avail_h - gap) / SEARCH_GRID_ROWS as f32).clamp(140.0, 220.0);
    for (slot, item) in items.iter().skip(skip).take(max_vis).enumerate() {
        let row = slot / SEARCH_GRID_COLS;
        let col = slot % SEARCH_GRID_COLS;
        let r = Rect::from_min_size(
            Pos2::new(
                rect.left() + col as f32 * (card_w + gap),
                split_top + 32.0 + row as f32 * (card_h + gap),
            ),
            Vec2::new(card_w, card_h),
        );
        let focused = !state.player_open
            && !state.search_kb_open
            && state.focus == TvFocusId::GridCard(slot as u8);
        ui.painter().rect_filled(
            r,
            CornerRadius::same(12),
            if focused {
                palette.surface_hover
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(12),
            focused,
            ("search-tab-card", slot),
        );
        let art_side = (card_h - 68.0).clamp(64.0, 118.0);
        let art_rect = Rect::from_min_size(
            Pos2::new(r.left() + 14.0, r.top() + 12.0),
            Vec2::splat(art_side),
        );
        let tex_id = state.resolve_cover(item.image_url.as_deref(), &covers[slot % covers.len()]);
        paint_tv_cover(
            ui,
            art_rect,
            tex_id,
            if is_round { art_side * 0.5 } else { 8.0 },
        );
        ui.painter().text(
            Pos2::new(r.left() + 14.0, art_rect.bottom() + 10.0),
            Align2::LEFT_TOP,
            truncate_chars(&item.title, 22),
            theme::semibold(14.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(r.left() + 14.0, art_rect.bottom() + 30.0),
            Align2::LEFT_TOP,
            truncate_chars(&item.subtitle, 22),
            theme::medium(12.5),
            palette.secondary,
        );
    }
}

pub(super) fn render_search_keyboard_overlay(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
) {
    // Dim backdrop over content area
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(12),
        Color32::from_rgba_unmultiplied(10, 12, 16, 215),
    );

    let kb_w = rect.width().min(760.0);
    let kb_h = 330.0;
    let kb_rect = Rect::from_min_size(
        Pos2::new(rect.center().x - kb_w * 0.5, rect.bottom() - kb_h - 8.0),
        Vec2::new(kb_w, kb_h),
    );
    ui.painter().rect_filled(
        kb_rect,
        CornerRadius::same(16),
        Color32::from_rgb(0x16, 0x19, 0x20),
    );
    ui.painter().rect_stroke(
        kb_rect,
        CornerRadius::same(16),
        Stroke::new(1.5, palette.outline),
        egui::StrokeKind::Inside,
    );

    // Live query input bar at top of keyboard
    let input_rect = Rect::from_min_size(
        Pos2::new(kb_rect.left() + 18.0, kb_rect.top() + 14.0),
        Vec2::new(kb_w - 36.0, 40.0),
    );
    ui.painter()
        .rect_filled(input_rect, CornerRadius::same(10), palette.surface);
    let display_q = if state.search_query.is_empty() {
        "Введите название трека, исполнителя или альбома…".to_string()
    } else {
        format!("{}|", state.search_query)
    };
    ui.painter().text(
        Pos2::new(input_rect.left() + 14.0, input_rect.center().y),
        Align2::LEFT_CENTER,
        truncate_chars(&display_q, 48),
        theme::semibold(16.0),
        if state.search_query.is_empty() {
            palette.secondary
        } else {
            palette.text
        },
    );
    ui.painter().text(
        Pos2::new(input_rect.right() - 14.0, input_rect.center().y),
        Align2::RIGHT_CENTER,
        if state.search_kb_ru { "RU" } else { "EN" },
        theme::bold(13.0),
        TV_FOCUS_GREEN,
    );

    // 7x4 main letter matrix
    let grid = search_kb_grid(state.search_kb_ru);
    let grid_top = input_rect.bottom() + 14.0;
    let gap = 8.0;
    let cell_w = (kb_w - 36.0 - gap * 6.0) / 7.0;
    let cell_h = 44.0;
    for (r, row_keys) in grid.iter().enumerate() {
        for (c, label) in row_keys.iter().enumerate() {
            let key_rect = Rect::from_min_size(
                Pos2::new(
                    kb_rect.left() + 18.0 + c as f32 * (cell_w + gap),
                    grid_top + r as f32 * (cell_h + gap),
                ),
                Vec2::new(cell_w, cell_h),
            );
            let focused = state.search_kb_row == r && state.search_kb_col == c;
            ui.painter().rect_filled(
                key_rect,
                CornerRadius::same(if focused { 8 } else { 4 }),
                if focused {
                    TV_FOCUS_GREEN
                } else {
                    palette.surface
                },
            );
            paint_focus_ring(
                ui.painter(),
                key_rect,
                CornerRadius::same(8),
                focused,
                ("search-kb", r, c),
            );
            ui.painter().text(
                key_rect.center(),
                Align2::CENTER_CENTER,
                *label,
                theme::bold(17.0),
                if focused {
                    Color32::from_rgb(0x0A, 0x14, 0x0E)
                } else {
                    palette.text
                },
            );
        }
    }

    // Bottom action row (row 4): RU/EN switch, Space, Backspace, Clear/Extra Cyrillic, Search
    let act_top = grid_top + 4.0 * (cell_h + gap) + 4.0;
    let act_h = 44.0;
    const RU_ACTIONS: &[(&str, bool)] = &[
        ("Э", false),
        ("Ю", false),
        ("Я", false),
        ("EN", false),
        ("Пробел", false),
        ("⌫", false),
        ("Найти", true),
    ];
    const EN_ACTIONS: &[(&str, bool)] = &[
        ("RU", false),
        ("Пробел", false),
        ("⌫ Стереть", false),
        ("Очистить", false),
        ("Найти", true),
    ];
    let actions: &[(&str, bool)] = if state.search_kb_ru {
        RU_ACTIONS
    } else {
        EN_ACTIONS
    };
    let n_act = actions.len();
    let act_w = (kb_w - 36.0 - gap * (n_act as f32 - 1.0)) / n_act as f32;
    for (c, (label, is_primary)) in actions.iter().enumerate() {
        let btn_rect = Rect::from_min_size(
            Pos2::new(kb_rect.left() + 18.0 + c as f32 * (act_w + gap), act_top),
            Vec2::new(act_w, act_h),
        );
        let focused = state.search_kb_row == 4 && state.search_kb_col == c;
        let fill = if focused {
            TV_FOCUS_GREEN
        } else if *is_primary {
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 48)
        } else {
            palette.surface_hover
        };
        ui.painter()
            .rect_filled(btn_rect, CornerRadius::same(8), fill);
        paint_focus_ring(
            ui.painter(),
            btn_rect,
            CornerRadius::same(8),
            focused,
            ("search-kb-act", c),
        );
        ui.painter().text(
            btn_rect.center(),
            Align2::CENTER_CENTER,
            *label,
            theme::semibold(14.5),
            if focused {
                Color32::from_rgb(0x0A, 0x14, 0x0E)
            } else if *is_primary {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
    }
}

pub(super) fn render_page_search(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    // Filter chips (exact Spotifast labels, without Podcasts/Episodes).
    let mut cx = rect.left();
    for (idx, (chip, w)) in [
        ("Все", 62.0),
        ("Треки", 78.0),
        ("Исполнители", 114.0),
        ("Альбомы", 92.0),
        ("Плейлисты", 104.0),
    ]
    .iter()
    .enumerate()
    {
        let r = Rect::from_min_size(Pos2::new(cx, rect.top()), Vec2::new(*w, 28.0));
        let selected = idx == state.search_filter as usize;
        let chip_focused = !state.player_open
            && !state.search_kb_open
            && state.focus == TvFocusId::GridCard(SEARCH_CHIP_BASE + idx as u8);
        ui.painter().rect_filled(
            r,
            CornerRadius::same(14),
            if selected {
                palette.text
            } else if chip_focused {
                palette.surface_hover
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(14),
            chip_focused,
            ("search-chip", idx),
        );
        ui.painter().text(
            r.center(),
            Align2::CENTER_CENTER,
            *chip,
            theme::medium(13.0),
            if selected {
                palette.window
            } else {
                palette.text
            },
        );
        cx += *w + 10.0;
    }

    if state.is_live_active() {
        let split_top = rect.top() + 44.0;
        let search = Arc::clone(&state.live.search);
        if search.loading {
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 16.0),
                Align2::LEFT_TOP,
                format!("Поиск «{}» в Spotify…", search.query),
                theme::medium(16.0),
                palette.secondary,
            );
        } else if let Some(ref err) = search.error {
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 16.0),
                Align2::LEFT_TOP,
                format!("Ошибка поиска: {err}"),
                theme::medium(15.0),
                Color32::from_rgb(0xFB, 0xBF, 0x24),
            );
        } else if search.query.is_empty() {
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 20.0),
                Align2::LEFT_TOP,
                "Поиск по Spotify",
                theme::bold(22.0),
                palette.text,
            );
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 54.0),
                Align2::LEFT_TOP,
                "Наведите на строку поиска сверху и нажмите OK, чтобы открыть клавиатуру 7×4 (RU/EN).",
                theme::regular(15.0),
                palette.secondary,
            );
        } else if search.is_empty() {
            ui.painter().text(
                Pos2::new(rect.left(), split_top + 20.0),
                Align2::LEFT_TOP,
                format!("По запросу «{}» ничего не найдено.", search.query),
                theme::semibold(17.0),
                palette.text,
            );
        } else if state.search_filter == 1 {
            render_search_tracks_tab(ui, palette, state, covers, &search, rect, split_top);
        } else if matches!(state.search_filter, 2..=4) {
            render_search_cards_tab(ui, palette, state, covers, &search, rect, split_top);
        } else {
            // Left: Лучший результат (GridCard(0)); Right: Треки (GridCard(1..5))
            let top_w = 340.0;
            ui.painter().text(
                Pos2::new(rect.left(), split_top),
                Align2::LEFT_TOP,
                "Лучший результат",
                theme::bold(19.0),
                palette.text,
            );
            let top_card = Rect::from_min_size(
                Pos2::new(rect.left(), split_top + 30.0),
                Vec2::new(top_w, 200.0),
            );
            let top_focused = !state.player_open
                && !state.search_kb_open
                && state.focus == TvFocusId::GridCard(0);
            ui.painter().rect_filled(
                top_card,
                CornerRadius::same(12),
                if top_focused {
                    palette.surface_hover
                } else {
                    palette.surface
                },
            );
            paint_focus_ring(
                ui.painter(),
                top_card,
                CornerRadius::same(12),
                top_focused,
                "search-top-live",
            );

            let q_lower = search.query.to_lowercase();
            let top_artist = search
                .artists
                .first()
                .filter(|a| a.title.to_lowercase() == q_lower || search.tracks.is_empty());
            let (top_title, top_sub, top_img, top_round) = if let Some(a) = top_artist {
                (
                    a.title.clone(),
                    "Исполнитель".to_string(),
                    a.image_url.clone(),
                    true,
                )
            } else if let Some(tr) = search.tracks.first() {
                (
                    tr.title.clone(),
                    format!("Трек · {}", tr.artist),
                    tr.image_url.clone(),
                    false,
                )
            } else if let Some(alb) = search.albums.first() {
                (
                    alb.title.clone(),
                    format!("Альбом · {}", alb.subtitle),
                    alb.image_url.clone(),
                    false,
                )
            } else if let Some(pl) = search.playlists.first() {
                (
                    pl.title.clone(),
                    format!("Плейлист · {}", pl.subtitle),
                    pl.image_url.clone(),
                    false,
                )
            } else {
                (String::new(), String::new(), None, false)
            };
            let avatar = Rect::from_min_size(
                Pos2::new(top_card.left() + 18.0, top_card.top() + 18.0),
                Vec2::splat(88.0),
            );
            let top_tex = state.resolve_cover(top_img.as_deref(), &covers[0]);
            paint_tv_cover(ui, avatar, top_tex, if top_round { 44.0 } else { 10.0 });
            ui.painter().text(
                Pos2::new(top_card.left() + 18.0, avatar.bottom() + 14.0),
                Align2::LEFT_TOP,
                truncate_chars(&top_title, 20),
                theme::bold(24.0),
                palette.text,
            );
            ui.painter().text(
                Pos2::new(top_card.left() + 18.0, avatar.bottom() + 48.0),
                Align2::LEFT_TOP,
                truncate_chars(&top_sub, 34),
                theme::regular(13.5),
                palette.secondary,
            );

            // Right: Треки
            let songs_x = top_card.right() + 24.0;
            ui.painter().text(
                Pos2::new(songs_x, split_top),
                Align2::LEFT_TOP,
                "Треки",
                theme::bold(19.0),
                palette.text,
            );
            for (idx, tr) in search.tracks.iter().take(4).enumerate() {
                let row_rect = Rect::from_min_size(
                    Pos2::new(songs_x, split_top + 30.0 + idx as f32 * 50.0),
                    Vec2::new(rect.right() - songs_x, 44.0),
                );
                let focused = !state.player_open
                    && !state.search_kb_open
                    && state.focus == TvFocusId::GridCard((idx + 1) as u8);
                if focused {
                    ui.painter()
                        .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
                }
                paint_focus_ring(
                    ui.painter(),
                    row_rect,
                    CornerRadius::same(8),
                    focused,
                    ("search-tr-live", idx),
                );
                let art = Rect::from_min_size(
                    Pos2::new(row_rect.left() + 8.0, row_rect.center().y - 17.0),
                    Vec2::splat(34.0),
                );
                let tex_id =
                    state.resolve_cover(tr.image_url.as_deref(), &covers[idx % covers.len()]);
                paint_tv_cover(ui, art, tex_id, 5.0);
                ui.painter().text(
                    Pos2::new(art.right() + 12.0, row_rect.center().y - 8.0),
                    Align2::LEFT_CENTER,
                    truncate_chars(&tr.title, 34),
                    theme::semibold(14.0),
                    palette.text,
                );
                ui.painter().text(
                    Pos2::new(art.right() + 12.0, row_rect.center().y + 9.5),
                    Align2::LEFT_CENTER,
                    truncate_chars(&tr.artist, 32),
                    theme::medium(13.5),
                    palette.secondary,
                );
                ui.painter().text(
                    Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
                    Align2::RIGHT_CENTER,
                    tr.duration_label(),
                    theme::regular(13.0),
                    palette.secondary,
                );
            }

            // Bottom: Исполнители, альбомы и плейлисты (GridCard(5..9))
            let mut mixed: Vec<LiveCardItem> = Vec::new();
            mixed.extend(search.artists.iter().take(2).cloned());
            mixed.extend(search.albums.iter().take(2).cloned());
            mixed.extend(search.playlists.iter().take(2).cloned());
            if !mixed.is_empty() {
                let browse_top = top_card.bottom() + 24.0;
                ui.painter().text(
                    Pos2::new(rect.left(), browse_top),
                    Align2::LEFT_TOP,
                    "Исполнители и альбомы",
                    theme::bold(19.0),
                    palette.text,
                );
                let card_gap = 16.0;
                let card_w = (rect.width() - card_gap * 3.0) / 4.0;
                let card_h = (rect.bottom() - browse_top - 32.0).max(100.0);
                for (idx, item) in mixed.iter().take(4).enumerate() {
                    let r = Rect::from_min_size(
                        Pos2::new(
                            rect.left() + idx as f32 * (card_w + card_gap),
                            browse_top + 30.0,
                        ),
                        Vec2::new(card_w, card_h),
                    );
                    let focused = !state.player_open
                        && !state.search_kb_open
                        && state.focus == TvFocusId::GridCard((5 + idx) as u8);
                    ui.painter().rect_filled(
                        r,
                        CornerRadius::same(12),
                        if focused {
                            palette.surface_hover
                        } else {
                            palette.surface
                        },
                    );
                    paint_focus_ring(
                        ui.painter(),
                        r,
                        CornerRadius::same(12),
                        focused,
                        ("search-card-live", idx),
                    );
                    let art_side = (card_h - 60.0).clamp(44.0, 68.0);
                    let art_rect = Rect::from_min_size(
                        Pos2::new(r.left() + 12.0, r.top() + 10.0),
                        Vec2::splat(art_side),
                    );
                    let tex_id =
                        state.resolve_cover(item.image_url.as_deref(), &covers[idx % covers.len()]);
                    paint_tv_cover(
                        ui,
                        art_rect,
                        tex_id,
                        if item.kind == LiveItemKind::Artist {
                            art_side * 0.5
                        } else {
                            8.0
                        },
                    );
                    ui.painter().text(
                        Pos2::new(r.left() + 12.0, art_rect.bottom() + 8.0),
                        Align2::LEFT_TOP,
                        truncate_chars(&item.title, 20),
                        theme::semibold(13.5),
                        palette.text,
                    );
                    ui.painter().text(
                        Pos2::new(r.left() + 12.0, art_rect.bottom() + 27.0),
                        Align2::LEFT_TOP,
                        truncate_chars(&item.subtitle, 20),
                        theme::medium(13.0),
                        palette.secondary,
                    );
                }
            }
        }

        if state.search_kb_open {
            flush_deferred_covers(ui.painter());
            render_search_keyboard_overlay(ui, palette, state, rect);
        }
        return;
    }

    // Showcase fallback for CI visual E2E when not signed in.
    if state.search_filter != 0 {
        let split_top = rect.top() + 44.0;
        let label = match state.search_filter {
            1 => "Треки",
            2 => "Исполнители",
            3 => "Альбомы",
            _ => "Плейлисты",
        };
        ui.painter().text(
            Pos2::new(rect.left(), split_top),
            Align2::LEFT_TOP,
            label,
            theme::bold(19.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(rect.left(), split_top + 36.0),
            Align2::LEFT_TOP,
            "Войдите в аккаунт Spotify, чтобы фильтровать живые результаты поиска.",
            theme::regular(15.0),
            palette.secondary,
        );
        return;
    }
    let split_top = rect.top() + 44.0;
    let top_w = 340.0;
    ui.painter().text(
        Pos2::new(rect.left(), split_top),
        Align2::LEFT_TOP,
        "Лучший результат",
        theme::bold(19.0),
        palette.text,
    );
    let top_card = Rect::from_min_size(
        Pos2::new(rect.left(), split_top + 30.0),
        Vec2::new(top_w, 200.0),
    );
    let top_focused = !state.player_open && state.focus == TvFocusId::GridCard(0);
    ui.painter()
        .rect_filled(top_card, CornerRadius::same(12), palette.surface);
    paint_focus_ring(
        ui.painter(),
        top_card,
        CornerRadius::same(12),
        top_focused,
        "search-top-demo",
    );
    let avatar = Rect::from_min_size(
        Pos2::new(top_card.left() + 18.0, top_card.top() + 18.0),
        Vec2::splat(88.0),
    );
    paint_tv_cover(ui, avatar, covers[0].id(), 44.0);
    ui.painter().text(
        Pos2::new(top_card.left() + 18.0, avatar.bottom() + 14.0),
        Align2::LEFT_TOP,
        "Bonobo",
        theme::bold(26.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(top_card.left() + 18.0, avatar.bottom() + 48.0),
        Align2::LEFT_TOP,
        "Исполнитель · 4,8 млн слушателей",
        theme::regular(13.5),
        palette.secondary,
    );

    let songs_x = top_card.right() + 24.0;
    ui.painter().text(
        Pos2::new(songs_x, split_top),
        Align2::LEFT_TOP,
        "Треки",
        theme::bold(19.0),
        palette.text,
    );
    for idx in 0..4 {
        let tr = SAMPLE_TRACKS[idx];
        let row_rect = Rect::from_min_size(
            Pos2::new(songs_x, split_top + 30.0 + idx as f32 * 50.0),
            Vec2::new(rect.right() - songs_x, 44.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard((idx + 1) as u8);
        if focused {
            ui.painter()
                .rect_filled(row_rect, CornerRadius::same(8), palette.surface);
        }
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(8),
            focused,
            ("search-tr-demo", idx),
        );
        let art = Rect::from_min_size(
            Pos2::new(row_rect.left() + 8.0, row_rect.center().y - 17.0),
            Vec2::splat(34.0),
        );
        paint_tv_cover(ui, art, covers[idx].id(), 5.0);
        ui.painter().text(
            Pos2::new(art.right() + 12.0, row_rect.center().y - 8.0),
            Align2::LEFT_CENTER,
            tr.title,
            theme::semibold(14.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(art.right() + 12.0, row_rect.center().y + 9.5),
            Align2::LEFT_CENTER,
            tr.artist,
            theme::medium(13.5),
            palette.secondary,
        );
        ui.painter().text(
            Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            format_mm_ss(tr.duration_secs),
            theme::regular(13.0),
            palette.secondary,
        );
    }

    let browse_top = top_card.bottom() + 26.0;
    ui.painter().text(
        Pos2::new(rect.left(), browse_top),
        Align2::LEFT_TOP,
        "Жанры и альбомы",
        theme::bold(19.0),
        palette.text,
    );
    let card_gap = 16.0;
    let card_w = (rect.width() - card_gap * 3.0) / 4.0;
    let card_h = (rect.bottom() - browse_top - 34.0).max(100.0);
    for (idx, (title, rgb)) in [
        ("Электроника", [0x14, 0xB8, 0xA6]),
        ("Эмбиент и фокус", [0x63, 0x66, 0xF1]),
        ("Даунтемпо", [0xA8, 0x55, 0xF7]),
        ("Живые сессии", [0xF5, 0x9E, 0x0B]),
    ]
    .iter()
    .enumerate()
    {
        let r = Rect::from_min_size(
            Pos2::new(
                rect.left() + idx as f32 * (card_w + card_gap),
                browse_top + 32.0,
            ),
            Vec2::new(card_w, card_h),
        );
        ui.painter().rect_filled(
            r,
            CornerRadius::same(12),
            Color32::from_rgb(rgb[0] / 2, rgb[1] / 2, rgb[2] / 2),
        );
        ui.painter().text(
            Pos2::new(r.left() + 16.0, r.top() + 16.0),
            Align2::LEFT_TOP,
            *title,
            theme::bold(17.0),
            palette.text,
        );
    }
    if state.search_kb_open {
        flush_deferred_covers(ui.painter());
        render_search_keyboard_overlay(ui, palette, state, rect);
    }
}
