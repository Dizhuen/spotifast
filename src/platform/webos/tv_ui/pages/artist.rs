use super::super::*;
use super::render_context_action_pills;

pub(in crate::platform::webos::tv_ui) fn render_page_artist(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    covers: &[TextureHandle],
    rect: Rect,
) {
    let art_img = state.live.active_context_image_url.clone();
    let hero_accent = art_img
        .as_deref()
        .and_then(|u| state.covers.colors.get(u))
        .map(|c| c[0])
        .unwrap_or([0x36, 0x41, 0x52]);

    let vis_tracks = state.artist_visible_track_count();
    let has_more_tracks = state.live.active_tracks.len() > 5;
    let all_albums = Arc::clone(&state.live.active_artist_albums);
    let disc_filter = state.artist.disc_filter;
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
        _ => state.artist.scroll_target_y,
    };
    state.artist.scroll_target_y = target_scroll.clamp(0.0, max_scroll);
    let sy = state.artist.scroll_y;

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
            byline_parts.push(format!(
                "{} подписчиков",
                crate::platform::webos::util::format_ru_count(f)
            ));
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
                if state.artist.show_all_tracks {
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
            let vis_f = state.artist.chip_visual.clamp(0.0, 3.0);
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
                let active_chip = state.artist.disc_filter as usize == c_idx;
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
