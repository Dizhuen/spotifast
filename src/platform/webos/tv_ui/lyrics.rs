use super::*;

/// Exact upstream Spotifast fullscreen lyrics constants (`src/ui/lyrics.rs`).
pub(super) const LYRICS_FULLSCREEN_LINE_GAP: f32 = 27.0;
pub(super) const LYRICS_SUNG_LINE_AT: f32 = 0.2;
pub(super) const LYRICS_SUNG_LINE_GROWTH: f32 = 1.15;
pub(super) const LYRICS_UNSYNCED_END_ROOM: f32 = 60.0;
pub(super) const LYRICS_BESIDE_WIDTH: f32 = 640.0;
pub(super) const LYRICS_LIGHT_UP_SECONDS: f32 = 0.3;
pub(super) const LYRICS_SCROLL_SECONDS: f32 = 0.45;

pub(super) fn lyrics_above_sung_line(viewport: f32, line_height: f32) -> f32 {
    (viewport * LYRICS_SUNG_LINE_AT - line_height / 2.0).max(0.0)
}

pub(super) fn lyrics_room_after_sung_line(
    viewport: f32,
    line_height: f32,
    content_below: Option<f32>,
) -> f32 {
    content_below.map_or(0.0, |below| {
        (viewport - lyrics_above_sung_line(viewport, line_height) - line_height / 2.0 - below)
            .max(0.0)
    })
}

pub(super) fn lyrics_content_below_sung_line(
    sung_center: Option<f32>,
    last_bottom: f32,
    trailing_gap: f32,
) -> Option<f32> {
    sung_center.map(|center| (last_bottom - center).max(0.0) + trailing_gap)
}

pub(super) fn lyrics_end_room(
    viewport: f32,
    synced: bool,
    line_height: f32,
    content_below: Option<f32>,
) -> f32 {
    if synced {
        lyrics_room_after_sung_line(viewport, line_height, content_below)
    } else {
        LYRICS_UNSYNCED_END_ROOM
    }
}

pub(super) fn lyrics_blend(from: Color32, to: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    Color32::from(egui::Rgba::from(from) * (1.0 - t) + egui::Rgba::from(to) * t)
}

pub(super) fn lyrics_interpolated_pos_ms(
    state: &mut TvUiState,
    track_key: &str,
    reported_ms: u32,
    duration_ms: u32,
    is_playing: bool,
    now_time: f64,
) -> u32 {
    if state.lyrics_sync_anchor_uri.as_deref() != Some(track_key)
        || state.lyrics_sync_anchor_ms != reported_ms
        || !is_playing
    {
        state.lyrics_sync_anchor_uri = Some(track_key.to_string());
        state.lyrics_sync_anchor_ms = reported_ms;
        state.lyrics_sync_anchor_time = now_time;
        return reported_ms;
    }
    let elapsed_ms =
        ((now_time - state.lyrics_sync_anchor_time).max(0.0) * 1000.0).min(1500.0) as u32;
    let est = reported_ms.saturating_add(elapsed_ms);
    if duration_ms > 0 {
        est.min(duration_ms)
    } else {
        est
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_lyrics_big_cover(
    ui: &mut egui::Ui,
    state: &mut TvUiState,
    fallback_cover: &TextureHandle,
    cover_tex: egui::TextureId,
    title: &str,
    subtitle: &str,
    column: Rect,
    align: egui::Align,
) {
    let side = column.width();
    let cover = Rect::from_min_size(column.min, Vec2::splat(side));
    let cover_center = cover.center();
    let radius = 10.0;
    let trans_t = ease_out_cubic(state.track_trans_progress.clamp(0.0, 1.0));

    if state.track_trans_progress < 0.999 {
        let out_alpha = 1.0 - trans_t;
        let out_scale = 1.0 - 0.06 * trans_t;
        let out_rect = Rect::from_center_size(
            cover_center + Vec2::new(-28.0 * trans_t, 0.0),
            Vec2::splat(side * out_scale),
        );
        let prev_url = state.track_trans_prev_cover_url.clone();
        let prev_tex = state.resolve_cover_hq(prev_url.as_deref(), fallback_cover);
        paint_rounded_cover_alpha(ui.painter(), out_rect, prev_tex, radius, out_alpha);

        let in_scale = 0.94 + 0.06 * trans_t;
        let in_rect = Rect::from_center_size(
            cover_center + Vec2::new(28.0 * (1.0 - trans_t), 0.0),
            Vec2::splat(side * in_scale),
        );
        ui.painter().rect_filled(
            in_rect.translate(Vec2::new(0.0, 16.0)).expand(10.0),
            CornerRadius::same((radius + 8.0) as u8),
            Color32::from_black_alpha((44.0 * trans_t) as u8),
        );
        ui.painter().rect_filled(
            in_rect.translate(Vec2::new(0.0, 10.0)).expand(3.0),
            CornerRadius::same((radius + 2.0) as u8),
            Color32::from_black_alpha((90.0 * trans_t) as u8),
        );
        paint_rounded_cover_alpha(ui.painter(), in_rect, cover_tex, radius, trans_t);
    } else {
        ui.painter().rect_filled(
            cover.translate(Vec2::new(0.0, 16.0)).expand(10.0),
            CornerRadius::same((radius + 8.0) as u8),
            Color32::from_black_alpha(44),
        );
        ui.painter().rect_filled(
            cover.translate(Vec2::new(0.0, 10.0)).expand(3.0),
            CornerRadius::same((radius + 2.0) as u8),
            Color32::from_black_alpha(90),
        );
        paint_tv_cover(ui, cover, cover_tex, radius);
    }

    let words = Rect::from_min_max(Pos2::new(column.left(), cover.bottom() + 18.0), column.max);
    if state.track_trans_progress < 0.999 {
        let out_a = 1.0 - trans_t;
        if !state.track_trans_prev_title.is_empty() && out_a > 0.02 {
            let out_words = words.translate(Vec2::new(-18.0 * trans_t, 0.0));
            let mut out_text = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(out_words)
                    .layout(egui::Layout::top_down(align)),
            );
            out_text.multiply_opacity(out_a);
            out_text.spacing_mut().item_spacing.y = 4.0;
            out_text.add(
                egui::Label::new(
                    egui::RichText::new(&state.track_trans_prev_title)
                        .font(theme::semibold(22.0))
                        .color(Color32::WHITE),
                )
                .truncate(),
            );
            let prev_artist = state
                .track_trans_prev_sub
                .split(" · ")
                .next()
                .unwrap_or(&state.track_trans_prev_sub);
            out_text.add(
                egui::Label::new(
                    egui::RichText::new(prev_artist)
                        .font(theme::regular(14.0))
                        .color(Color32::from_gray(225)),
                )
                .truncate(),
            );
        }
        let in_words = words.translate(Vec2::new(18.0 * (1.0 - trans_t), 0.0));
        let mut text = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(in_words)
                .layout(egui::Layout::top_down(align)),
        );
        text.multiply_opacity(trans_t);
        text.spacing_mut().item_spacing.y = 4.0;
        text.add(
            egui::Label::new(
                egui::RichText::new(title)
                    .font(theme::semibold(22.0))
                    .color(Color32::WHITE),
            )
            .truncate(),
        );
        text.add(
            egui::Label::new(
                egui::RichText::new(subtitle)
                    .font(theme::regular(14.0))
                    .color(Color32::from_gray(225)),
            )
            .truncate(),
        );
    } else {
        let mut text = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(words)
                .layout(egui::Layout::top_down(align)),
        );
        text.spacing_mut().item_spacing.y = 4.0;
        text.add(
            egui::Label::new(
                egui::RichText::new(title)
                    .font(theme::semibold(22.0))
                    .color(Color32::WHITE),
            )
            .truncate(),
        );
        text.add(
            egui::Label::new(
                egui::RichText::new(subtitle)
                    .font(theme::regular(14.0))
                    .color(Color32::from_gray(225)),
            )
            .truncate(),
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_fullscreen_spotifast_lyrics(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    track: TvTrackItem,
    fallback_cover: &TextureHandle,
    cover_tex: egui::TextureId,
    rect: Rect,
    chrome_alpha: f32,
) {
    let (track_key, title, artist, dur_ms, is_playing, reported_ms) =
        if let Some(np) = state.display_now_playing() {
            (
                np.uri
                    .clone()
                    .unwrap_or_else(|| format!("{}:{}", np.artist, np.title)),
                np.title.clone(),
                np.artist.clone(),
                np.duration_ms.max(1),
                np.is_playing,
                np.position_ms,
            )
        } else {
            (
                format!("{}:{}", track.artist, track.title),
                track.title.to_string(),
                track.artist.to_string(),
                track.duration_secs.max(1) * 1000,
                state.is_playing,
                state.progress_secs * 1000,
            )
        };

    // Fullscreen header with D-pad accessible "Отследить" button (Right from lyrics),
    // fading out smoothly after 15 seconds of inactivity.
    if chrome_alpha > 0.01 {
        let mut header = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(
            Pos2::new(rect.left(), rect.top() - 24.0),
            Pos2::new(rect.right(), rect.top() + 12.0),
        )));
        header.multiply_opacity(chrome_alpha);
        header.horizontal_centered(|ui| {
            theme::text(ui, "Текст", theme::bold(18.0), Color32::WHITE);
            let loaded = !state.live.lyrics.loading
                && !state.live.lyrics.instrumental
                && !state.live.lyrics.lines.is_empty();
            if loaded {
                ui.add_space(16.0);
                let follow_focused =
                    state.focus == TvFocusId::PlayerPanel && state.lyrics_focus_follow;
                let pill_w = 128.0;
                let pill_h = 30.0;
                let (pill_rect, pill_resp) =
                    ui.allocate_exact_size(Vec2::new(pill_w, pill_h), egui::Sense::click());
                let fill = if follow_focused {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 52)
                } else if state.lyrics_following {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 26)
                } else {
                    Color32::from_rgba_unmultiplied(255, 255, 255, 16)
                };
                ui.painter()
                    .rect_filled(pill_rect, CornerRadius::same(15), fill);
                paint_focus_ring(
                    ui.painter(),
                    pill_rect,
                    CornerRadius::same(15),
                    follow_focused,
                    "lyrics-follow-pill",
                );
                let fg = if follow_focused || !state.lyrics_following {
                    Color32::WHITE
                } else {
                    Color32::from_gray(205)
                };
                ui.painter().text(
                    pill_rect.center(),
                    Align2::CENTER_CENTER,
                    "Отследить",
                    theme::semibold(13.0),
                    fg,
                );
                if pill_resp.clicked() {
                    state.lyrics_following = true;
                    state.lyrics_focus_follow = false;
                    state.lyrics_focus_karaoke = false;
                    state.lyrics_line_shown = None;
                    state.lyrics_manual_line_shown = None;
                }
            }
            ui.add_space(12.0);
            let karaoke_focused =
                state.focus == TvFocusId::PlayerPanel && state.lyrics_focus_karaoke;
            let k_label = if state.karaoke_enabled {
                "Караоке: ВКЛ"
            } else {
                "Караоке"
            };
            let k_w = if state.karaoke_enabled { 136.0 } else { 104.0 };
            let (k_rect, k_resp) =
                ui.allocate_exact_size(Vec2::new(k_w, 30.0), egui::Sense::click());
            let k_fill = if state.karaoke_enabled {
                if karaoke_focused {
                    Color32::from_rgba_unmultiplied(0x1E, 0xD7, 0x60, 225)
                } else {
                    Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 175)
                }
            } else if karaoke_focused {
                Color32::from_rgba_unmultiplied(255, 255, 255, 52)
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 18)
            };
            ui.painter()
                .rect_filled(k_rect, CornerRadius::same(15), k_fill);
            paint_focus_ring(
                ui.painter(),
                k_rect,
                CornerRadius::same(15),
                karaoke_focused,
                "lyrics-karaoke-pill",
            );
            let k_fg = if state.karaoke_enabled {
                Color32::from_rgb(10, 14, 12)
            } else if karaoke_focused {
                Color32::WHITE
            } else {
                Color32::from_gray(220)
            };
            ui.painter().text(
                k_rect.center(),
                Align2::CENTER_CENTER,
                k_label,
                theme::semibold(13.0),
                k_fg,
            );
            if k_resp.clicked() {
                state.toggle_karaoke();
            }
            if let Some(ref src) = state.live.lyrics.source {
                ui.add_space(12.0);
                theme::text(
                    ui,
                    src.as_str(),
                    theme::regular(13.0),
                    Color32::from_gray(200),
                );
            }
        });
    }

    let below = Rect::from_min_max(Pos2::new(rect.left(), rect.top() + 36.0), rect.max);
    let has_words = !state.live.lyrics.loading
        && !state.live.lyrics.instrumental
        && !state.live.lyrics.lines.is_empty();

    if !has_words {
        // Calm centered cover layout matching upstream `with_cover` non-words branch.
        let side = (below.height() - 140.0)
            .min(below.width() * 0.5)
            .clamp(200.0, 560.0);
        let column = Rect::from_center_size(below.center(), Vec2::new(side, side + 90.0));
        render_lyrics_big_cover(
            ui,
            state,
            fallback_cover,
            cover_tex,
            &title,
            &artist,
            column,
            egui::Align::Center,
        );
        let (heading, detail) = if state.live.lyrics.loading {
            ("Загрузка…".to_string(), String::new())
        } else if state.live.lyrics.instrumental {
            (
                "Инструментальная композиция".to_string(),
                "Для этого трека нет синхронизированного текста.".to_string(),
            )
        } else if let Some(ref error) = state.live.lyrics.error {
            (
                format!("Не удалось загрузить текст: {error}"),
                String::new(),
            )
        } else {
            (
                "Нет текста".to_string(),
                "Текст для этого трека не найден.".to_string(),
            )
        };
        if chrome_alpha > 0.01 {
            let heading_color = Color32::from_gray(200).gamma_multiply(chrome_alpha);
            let detail_color = Color32::from_gray(170).gamma_multiply(chrome_alpha);
            let heading_rect = ui.painter().text(
                Pos2::new(column.center().x, column.bottom() + 8.0),
                Align2::CENTER_TOP,
                heading,
                theme::semibold(13.0),
                heading_color,
            );
            if state.live.lyrics.error.is_some()
                || (!state.live.lyrics.loading && !state.live.lyrics.instrumental)
            {
                let retry = Rect::from_center_size(
                    Pos2::new(column.center().x, heading_rect.bottom() + 24.0),
                    Vec2::new(column.width(), 32.0),
                );
                let mut retry_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(retry)
                        .layout(egui::Layout::top_down(egui::Align::Center)),
                );
                retry_ui.multiply_opacity(chrome_alpha);
                if theme::pill_button(&mut retry_ui, palette, "Повторить", false).clicked()
                {
                    state.last_lyrics_uri = None;
                    state.trigger_lyrics_fetch();
                }
                if !detail.is_empty() {
                    ui.painter().text(
                        Pos2::new(column.center().x, heading_rect.bottom() + 4.0),
                        Align2::CENTER_TOP,
                        detail,
                        theme::regular(13.0),
                        detail_color,
                    );
                }
            } else if !detail.is_empty() {
                ui.painter().text(
                    Pos2::new(column.center().x, heading_rect.bottom() + 4.0),
                    Align2::CENTER_TOP,
                    detail,
                    theme::regular(13.0),
                    detail_color,
                );
            }
        }
        return;
    }

    // Two-column centered group: large cover art on left, scrolling lyrics on right.
    let gap = 64.0;
    let side = (below.width() * 0.38)
        .min(below.height() - 90.0)
        .clamp(200.0, 520.0);
    let lyrics_width = (below.width() - side - gap).min(LYRICS_BESIDE_WIDTH);
    let left = below.center().x - (side + gap + lyrics_width) / 2.0;
    let column = Rect::from_min_size(
        Pos2::new(left, below.center().y - (side + 90.0) / 2.0),
        Vec2::new(side, side + 90.0),
    );
    render_lyrics_big_cover(
        ui,
        state,
        fallback_cover,
        cover_tex,
        &title,
        &artist,
        column,
        egui::Align::Min,
    );

    let lyrics_trans_t = ease_out_cubic(state.track_trans_progress.clamp(0.0, 1.0));
    let lyrics_dx = if state.track_trans_progress < 0.999 {
        18.0 * (1.0 - lyrics_trans_t)
    } else {
        0.0
    };
    let lyrics_rect = Rect::from_min_max(
        Pos2::new(column.right() + gap, below.top()),
        Pos2::new(below.right(), below.bottom()),
    )
    .translate(Vec2::new(lyrics_dx, 0.0));
    let mut content = ui.new_child(egui::UiBuilder::new().max_rect(lyrics_rect));
    if state.track_trans_progress < 0.999 {
        content.multiply_opacity(lyrics_trans_t);
    }

    let now_time = content.ctx().input(|i| i.time);
    let pos_ms =
        lyrics_interpolated_pos_ms(state, &track_key, reported_ms, dur_ms, is_playing, now_time);
    let synced = state.live.lyrics.synced;
    let active = state.live.lyrics.active_line(pos_ms);
    let prev_shown = state.lyrics_line_shown;
    state.lyrics_line_shown = Some(active);

    let viewport = content.available_rect_before_wrap();
    let manual_scroll = content.rect_contains_pointer(viewport)
        && content.input(|input| {
            input.smooth_scroll_delta.y != 0.0
                || (input.pointer.primary_down() && input.pointer.delta().y != 0.0)
        });
    let track_just_changed = state.lyrics_unsynced_track_key.as_deref() != Some(track_key.as_str());
    if track_just_changed {
        state.lyrics_unsynced_track_key = Some(track_key.clone());
        state.lyrics_unsynced_scroll_y = 0.0;
        state.lyrics_unsynced_content_h = 0.0;
    }

    let _ = prev_shown;
    let following = state.lyrics_following && !manual_scroll;
    let size = (content.available_width() * 0.042).clamp(24.0, 34.0);
    let quiet = Color32::WHITE.gamma_multiply(0.42);
    let active_white = Color32::WHITE;
    let lines = Arc::clone(&state.live.lyrics.lines);
    let wrap_base = (content.available_width() - 24.0).max(120.0) / LYRICS_SUNG_LINE_GROWTH;
    let wrap_bucket = wrap_base.round().max(1.0) as u32;
    if state.lyrics_galley_cache.track_key != track_key
        || state.lyrics_galley_cache.lines_len != lines.len()
        || state.lyrics_galley_cache.wrap_width_bucket != wrap_bucket
        || state.lyrics_galley_cache.synced != synced
    {
        let mut entries = Vec::with_capacity(lines.len());
        let mut y_offsets = Vec::with_capacity(lines.len() + 1);
        y_offsets.push(0.0);
        let quiet_font = theme::bold(size);
        let painter = content.painter();
        let mut acc_y = 0.0f32;
        for line in lines.iter() {
            let text = if line.text.is_empty() && synced {
                "\u{266a}"
            } else {
                line.text.as_str()
            };
            let q_galley = crate::bidi::layout(
                painter,
                text,
                quiet_font.clone(),
                Color32::PLACEHOLDER,
                wrap_base,
                usize::MAX,
                None,
            );
            let quiet_h = q_galley.size().y;
            acc_y += quiet_h + LYRICS_FULLSCREEN_LINE_GAP;
            y_offsets.push(acc_y);
            entries.push(LyricsGalleyEntry {
                quiet: q_galley,
                quiet_h,
            });
        }
        state.lyrics_galley_cache = LyricsGalleyCache {
            track_key: track_key.clone(),
            lines_len: lines.len(),
            wrap_width_bucket: wrap_bucket,
            synced,
            entries,
            y_offsets,
        };
    }
    let mut seek_to_ms: Option<u32> = None;

    let cache = &state.lyrics_galley_cache;
    let padding = if synced {
        (viewport.height() * LYRICS_SUNG_LINE_AT - size).max(12.0)
    } else {
        12.0
    };
    let total_lines_h = cache.y_offsets.last().copied().unwrap_or(0.0);
    let active_h_est = active
        .and_then(|idx| cache.entries.get(idx))
        .map(|e| e.quiet_h * LYRICS_SUNG_LINE_GROWTH)
        .unwrap_or(0.0);
    let active_extra_est = active
        .and_then(|idx| cache.entries.get(idx))
        .map(|e| e.quiet_h * (LYRICS_SUNG_LINE_GROWTH - 1.0))
        .unwrap_or(0.0);
    let sung_center_rel = active.and_then(|idx| {
        let top = *cache.y_offsets.get(idx)?;
        let h = cache.entries.get(idx)?.quiet_h * LYRICS_SUNG_LINE_GROWTH;
        Some(padding + top + h * 0.5)
    });
    let last_bottom_rel = padding + total_lines_h + active_extra_est;
    let end_room = lyrics_end_room(
        viewport.height(),
        synced,
        active_h_est,
        lyrics_content_below_sung_line(
            sung_center_rel,
            last_bottom_rel,
            LYRICS_FULLSCREEN_LINE_GAP,
        ),
    );
    let total_content_h = padding + total_lines_h + active_extra_est + end_room;
    let max_scroll = (total_content_h - viewport.height()).max(0.0);

    let manual_target = (!following).then_some(state.lyrics_scroll);
    let dpad_line_focus = chrome_alpha > 0.01
        && state.focus == TvFocusId::PlayerPanel
        && !following
        && !state.lyrics_focus_follow
        && !state.lyrics_focus_karaoke;

    let desired_scroll_y: Option<f32> = if manual_scroll {
        None
    } else if synced && following {
        let raw_y = if let Some(idx) = active
            && let (Some(&y_off), Some(entry)) = (cache.y_offsets.get(idx), cache.entries.get(idx))
        {
            padding + y_off
                - lyrics_above_sung_line(viewport.height(), entry.quiet_h * LYRICS_SUNG_LINE_GROWTH)
        } else {
            0.0
        };
        Some(raw_y.clamp(0.0, max_scroll))
    } else if !synced && following && dur_ms > 0 {
        let body_h = (total_content_h - LYRICS_UNSYNCED_END_ROOM).max(0.0);
        let fraction = (f64::from(pos_ms) / f64::from(dur_ms)).clamp(0.0, 1.0) as f32;
        Some((body_h * fraction - viewport.height() * 0.5).clamp(0.0, max_scroll))
    } else if let Some(idx) = manual_target
        && let (Some(&y_off), Some(entry)) = (cache.y_offsets.get(idx), cache.entries.get(idx))
    {
        Some(
            (padding + y_off - lyrics_above_sung_line(viewport.height(), entry.quiet_h))
                .clamp(0.0, max_scroll),
        )
    } else {
        None
    };

    let mut any_lyrics_anim = false;
    if manual_scroll {
        let scroll_delta = content.ctx().input(|i| {
            let wheel = i.smooth_scroll_delta.y;
            if wheel != 0.0 {
                wheel
            } else if i.pointer.primary_down() {
                i.pointer.delta().y
            } else {
                0.0
            }
        });
        state.lyrics_unsynced_scroll_y =
            (state.lyrics_unsynced_scroll_y - scroll_delta).clamp(0.0, max_scroll);
    } else if let Some(target_y) = desired_scroll_y {
        if track_just_changed {
            state.lyrics_unsynced_scroll_y = target_y;
        } else {
            let dt = content.ctx().input(|i| i.stable_dt).clamp(0.004, 0.05);
            let tau = (LYRICS_SCROLL_SECONDS / 3.2).max(0.08);
            let alpha = 1.0 - (-dt / tau).exp();
            let diff = target_y - state.lyrics_unsynced_scroll_y;
            if diff.abs() <= 0.5 {
                state.lyrics_unsynced_scroll_y = target_y;
            } else {
                state.lyrics_unsynced_scroll_y += diff * alpha;
                any_lyrics_anim = true;
            }
        }
    }

    // Direct clipped painter (zero ScrollArea / per-line ui.interact widget overhead -> 50 FPS on Mali-400).
    let scroll_y = state.lyrics_unsynced_scroll_y;
    let max_line_w = cache
        .entries
        .iter()
        .map(|e| e.quiet.size().x * if synced { LYRICS_SUNG_LINE_GROWTH } else { 1.0 })
        .fold(0.0_f32, f32::max)
        .min((viewport.width() - 16.0).max(0.0));
    let base_x = viewport.left() + ((viewport.width() - max_line_w) * 0.5).max(8.0);
    let lines_origin_y = viewport.top() + padding - scroll_y;
    let vis_top = (viewport.top() - 160.0) - lines_origin_y;
    let vis_bot = (viewport.bottom() + 160.0) - lines_origin_y;
    let first_idx = cache
        .y_offsets
        .partition_point(|&y| y < vis_top)
        .saturating_sub(1)
        .min(lines.len());
    let last_idx = cache
        .y_offsets
        .partition_point(|&y| y <= vis_bot)
        .min(lines.len());

    let click_pos = content.ctx().input(|i| {
        if i.pointer.primary_clicked() {
            i.pointer.interact_pos().filter(|p| viewport.contains(*p))
        } else {
            None
        }
    });

    let clipped_painter = content.painter().with_clip_rect(viewport);
    let anim_secs = crate::motion::seconds(content.ctx(), LYRICS_LIGHT_UP_SECONDS);
    let mut cumulative_extra_h = 0.0f32;
    let avail_w = viewport.width();

    for index in first_idx..last_idx {
        let line = &lines[index];
        let entry = &cache.entries[index];
        let is_active = active == Some(index);
        let is_dpad_selected = dpad_line_focus && manual_target == Some(index);
        let lit = if synced {
            content.ctx().animate_bool_with_time(
                egui::Id::unique("tv-lyric-line").with((&track_key, index)),
                is_active,
                anim_secs,
            )
        } else {
            0.0
        };
        if synced && lit > 0.005 && lit < 0.995 {
            any_lyrics_anim = true;
        }
        // Smooth continuous Spotifast growth (1.00 <-> 1.15) via GPU transform — zero atlas churn!
        let grown = if synced {
            1.0 + (LYRICS_SUNG_LINE_GROWTH - 1.0) * lit
        } else {
            1.0
        };
        let y_top = lines_origin_y + cache.y_offsets[index] + cumulative_extra_h;
        let scaled_size = entry.quiet.size() * grown;
        cumulative_extra_h += entry.quiet_h * (grown - 1.0);

        let base_color = if is_dpad_selected {
            Color32::WHITE
        } else if synced {
            lyrics_blend(quiet, active_white, lit)
        } else {
            Color32::WHITE.gamma_multiply(0.92)
        };
        let center = y_top + scaled_size.y * 0.5;
        let edge = ((center - viewport.top()).min(viewport.bottom() - center) / (size * 2.0))
            .clamp(0.0, 1.0);
        let opacity = if is_dpad_selected {
            1.0
        } else {
            edge * edge * (3.0 - 2.0 * edge)
        };
        if opacity <= 0.01 {
            continue;
        }
        let final_color = base_color.gamma_multiply(opacity);
        let line_rect = Rect::from_min_size(Pos2::new(base_x, y_top), scaled_size);

        if is_dpad_selected {
            let highlight_rect = Rect::from_min_size(
                Pos2::new(base_x - 8.0, y_top - 4.0),
                Vec2::new(
                    (avail_w - 8.0).max(scaled_size.x + 16.0),
                    scaled_size.y + 8.0,
                ),
            );
            clipped_painter.rect_filled(
                highlight_rect,
                CornerRadius::same(10),
                Color32::from_rgba_unmultiplied(255, 255, 255, (28.0 * chrome_alpha) as u8),
            );
            paint_focus_ring(
                &clipped_painter,
                highlight_rect,
                CornerRadius::same(10),
                true,
                ("lyrics-line", index),
            );
        }

        let draw_origin = Pos2::new(base_x, y_top);
        let line_xform = egui::emath::TSTransform::from_translation(draw_origin.to_vec2())
            * egui::emath::TSTransform::from_scaling(grown);
        if synced && lit > 0.04 {
            let glow_strength = (lit * opacity).clamp(0.0, 1.0);
            let outer_glow = Color32::WHITE.gamma_multiply(glow_strength * 0.14);
            let inner_glow = Color32::WHITE.gamma_multiply(glow_strength * 0.22);
            for (dx, dy) in [(-2.2, -2.2), (2.2, -2.2), (-2.2, 2.2), (2.2, 2.2)] {
                let mut gshape =
                    egui::epaint::TextShape::new(Pos2::ZERO, Arc::clone(&entry.quiet), outer_glow);
                gshape.transform(
                    egui::emath::TSTransform::from_translation(
                        (draw_origin + Vec2::new(dx, dy)).to_vec2(),
                    ) * egui::emath::TSTransform::from_scaling(grown),
                );
                clipped_painter.add(egui::Shape::Text(gshape));
            }
            for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                let mut gshape =
                    egui::epaint::TextShape::new(Pos2::ZERO, Arc::clone(&entry.quiet), inner_glow);
                gshape.transform(
                    egui::emath::TSTransform::from_translation(
                        (draw_origin + Vec2::new(dx, dy)).to_vec2(),
                    ) * egui::emath::TSTransform::from_scaling(grown),
                );
                clipped_painter.add(egui::Shape::Text(gshape));
            }
        }
        let mut shape =
            egui::epaint::TextShape::new(Pos2::ZERO, Arc::clone(&entry.quiet), final_color);
        shape.transform(line_xform);
        clipped_painter.add(egui::Shape::Text(shape));

        if synced
            && let (Some(at_ms), Some(cpos)) = (line.at_ms, click_pos)
            && line_rect.contains(cpos)
        {
            seek_to_ms = Some(at_ms);
        }
    }

    state.lyrics_unsynced_content_h = total_content_h;
    state.lyrics_manual_line_shown = manual_target;

    if let Some(at_ms) = seek_to_ms {
        state
            .pending_live_commands
            .push(LiveCommand::SeekToMs(at_ms));
        state.progress_secs = at_ms / 1000;
        state.lyrics_following = true;
        state.lyrics_focus_follow = false;
        state.lyrics_line_shown = None;
        state.lyrics_manual_line_shown = None;
        state.lyrics_sync_anchor_ms = at_ms;
        state.lyrics_sync_anchor_time = now_time;
    }
    if manual_scroll && state.lyrics_following {
        state.lyrics_following = false;
    }
    state.lyrics_animating = any_lyrics_anim || (is_playing && !synced && following);
    if state.lyrics_animating {
        content.ctx().request_repaint();
    } else if is_playing
        && synced
        && let Some(next) = state
            .live
            .lyrics
            .lines
            .iter()
            .filter_map(|line| line.at_ms)
            .find(|at| *at > pos_ms)
    {
        content
            .ctx()
            .request_repaint_after(std::time::Duration::from_millis(u64::from(next - pos_ms)));
    }
}
