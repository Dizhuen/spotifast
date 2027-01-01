use super::super::*;
use super::render_context_action_pills;

pub(in crate::platform::webos::tv_ui) fn render_page_album(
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
