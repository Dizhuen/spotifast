use super::super::*;
use super::render_context_action_pills;

pub(in crate::platform::webos::tv_ui) fn render_page_playlist(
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
