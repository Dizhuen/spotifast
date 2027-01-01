use super::super::*;

pub(in crate::platform::webos::tv_ui) fn render_page_library(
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
