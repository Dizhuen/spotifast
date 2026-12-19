use super::*;

pub(super) fn render_player_queue_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    fallback_cover: &TextureHandle,
    rect: Rect,
) {
    let focused_panel = state.focus == TvFocusId::PlayerPanel;
    // Translucent glass card harmonizing with the shared cover-color backdrop.
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(20),
        Color32::from_rgba_unmultiplied(12, 16, 22, 178),
    );
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(20),
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 26)),
        egui::StrokeKind::Inside,
    );
    paint_focus_ring(
        ui.painter(),
        rect,
        CornerRadius::same(20),
        focused_panel,
        "queue-panel",
    );

    let inner = rect.shrink(22.0);
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Очередь",
        theme::bold(24.0),
        Color32::WHITE,
    );

    // Status pills (Shuffle / Repeat / Count) in top-right header.
    let total_count = if state.is_live_active() {
        state.live.queue_tracks.len()
    } else {
        SAMPLE_TRACKS.len()
    };
    let mut pill_right = inner.right();
    let pill_y = inner.top() + 2.0;
    let mut clear_clicked = false;
    if state.queue_has_upcoming() {
        let clr_w = 84.0;
        let clr_rect = Rect::from_min_size(
            Pos2::new(pill_right - clr_w, pill_y),
            Vec2::new(clr_w, 26.0),
        );
        let clr_focused = focused_panel && state.queue_focus_clear;
        let clr_resp = ui.interact(
            clr_rect,
            egui::Id::unique("queue-clear-pill"),
            egui::Sense::click(),
        );
        ui.painter().rect_filled(
            clr_rect,
            CornerRadius::same(13),
            if clr_focused {
                Color32::from_rgba_unmultiplied(0xE8, 0x4C, 0x4C, 120)
            } else {
                Color32::from_rgba_unmultiplied(0xE8, 0x4C, 0x4C, 42)
            },
        );
        paint_focus_ring(
            ui.painter(),
            clr_rect,
            CornerRadius::same(13),
            clr_focused,
            "queue-clear-pill",
        );
        ui.painter().text(
            clr_rect.center(),
            Align2::CENTER_CENTER,
            "Очистить",
            theme::semibold(11.5),
            if clr_focused {
                Color32::WHITE
            } else {
                Color32::from_rgb(255, 165, 165)
            },
        );
        if clr_resp.clicked() {
            clear_clicked = true;
        }
        pill_right = clr_rect.left() - 8.0;
    }
    let count_text = format!("{total_count} треков");
    let count_w = 88.0;
    let count_rect = Rect::from_min_size(
        Pos2::new(pill_right - count_w, pill_y),
        Vec2::new(count_w, 26.0),
    );
    ui.painter().rect_filled(
        count_rect,
        CornerRadius::same(13),
        Color32::from_rgba_unmultiplied(255, 255, 255, 18),
    );
    ui.painter().text(
        count_rect.center(),
        Align2::CENTER_CENTER,
        count_text,
        theme::medium(11.5),
        Color32::from_rgba_unmultiplied(255, 255, 255, 200),
    );
    pill_right = count_rect.left() - 8.0;

    if state.repeat_mode != RepeatMode::Off {
        let rep_label = match state.repeat_mode {
            RepeatMode::Track => "Повтор 1",
            RepeatMode::Context => "Повтор",
            RepeatMode::Off => "",
        };
        let rep_w = 78.0;
        let rep_rect = Rect::from_min_size(
            Pos2::new(pill_right - rep_w, pill_y),
            Vec2::new(rep_w, 26.0),
        );
        ui.painter().rect_filled(
            rep_rect,
            CornerRadius::same(13),
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 42),
        );
        ui.painter().text(
            rep_rect.center(),
            Align2::CENTER_CENTER,
            rep_label,
            theme::semibold(11.5),
            TV_FOCUS_GREEN,
        );
        pill_right = rep_rect.left() - 8.0;
    }
    if state.shuffle {
        let sh_w = 96.0;
        let sh_rect =
            Rect::from_min_size(Pos2::new(pill_right - sh_w, pill_y), Vec2::new(sh_w, 26.0));
        ui.painter().rect_filled(
            sh_rect,
            CornerRadius::same(13),
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 42),
        );
        ui.painter().text(
            sh_rect.center(),
            Align2::CENTER_CENTER,
            "Вперемешку",
            theme::semibold(11.5),
            TV_FOCUS_GREEN,
        );
    }

    let list_top = inner.top() + 44.0;
    let footer_h = 22.0;
    let row_h = 56.0;
    let max_rows = ((inner.bottom() - footer_h - list_top) / row_h)
        .floor()
        .max(1.0) as usize;

    if state.is_live_active() && !state.live.queue_tracks.is_empty() {
        let mut deferred_queue_action: Option<(usize, usize)> = None;
        let queue_tracks = std::sync::Arc::clone(&state.live.queue_tracks);
        let total = queue_tracks.len();
        let cursor = state.queue_cursor.min(total - 1);
        let max_start = total.saturating_sub(max_rows);
        let start = cursor.saturating_sub(max_rows / 2).min(max_start);
        let visual_start =
            (state.queue_scroll_visual - (max_rows / 2) as f32).clamp(0.0, max_start as f32);
        let list_clip = Rect::from_min_max(
            Pos2::new(inner.left() - 6.0, list_top - 4.0),
            Pos2::new(inner.right() + 6.0, inner.bottom() + 4.0),
        );
        let orig_clip = ui.clip_rect();
        ui.set_clip_rect(list_clip.intersect(orig_clip));
        let playing_uri = state.live.now_playing.as_ref().and_then(|n| n.uri.clone());
        let is_playing_now = state.is_playing;

        let start_row = start.saturating_sub(1);
        let end_row = (start + max_rows + 1).min(total);
        for abs_idx in start_row..end_row {
            let tr = &queue_tracks[abs_idx];
            let y = list_top + (abs_idx as f32 - visual_start) * row_h;
            if y + row_h < list_clip.top() || y > list_clip.bottom() {
                continue;
            }
            let row_rect = Rect::from_min_size(
                Pos2::new(inner.left(), y),
                Vec2::new(inner.width(), row_h - 6.0),
            );
            let is_cur = focused_panel && abs_idx == cursor;
            let is_playing = playing_uri.as_deref().is_some_and(|u| u == tr.uri);
            let cur_t = ui.ctx().animate_bool_with_time(
                egui::Id::unique(("queue-row", abs_idx)),
                is_cur,
                0.14,
            );
            let draw_rect = row_rect.expand(1.5 * cur_t);
            if cur_t > 0.01 || is_playing {
                let bg = if cur_t > 0.01 {
                    Color32::from_rgba_unmultiplied(255, 255, 255, (18.0 + 26.0 * cur_t) as u8)
                } else {
                    Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 24)
                };
                ui.painter()
                    .rect_filled(draw_rect, CornerRadius::same(12), bg);
            }
            paint_focus_ring(
                ui.painter(),
                draw_rect,
                CornerRadius::same(12),
                is_cur,
                ("queue-row-live", abs_idx),
            );

            // Track number or animated playing equalizer bars
            let idx_center = Pos2::new(draw_rect.left() + 18.0, draw_rect.center().y);
            if is_playing {
                paint_playing_eq_bars(ui.painter(), idx_center, is_playing_now, TV_FOCUS_GREEN);
            } else {
                ui.painter().text(
                    idx_center,
                    Align2::CENTER_CENTER,
                    format!("{}", abs_idx + 1),
                    theme::medium(13.0),
                    Color32::from_rgba_unmultiplied(255, 255, 255, 130),
                );
            }

            // Cover thumbnail (36x36 rounded)
            let thumb_rect = Rect::from_center_size(
                Pos2::new(draw_rect.left() + 56.0, draw_rect.center().y),
                Vec2::splat(36.0),
            );
            let tex_id = state.resolve_cover(tr.image_url.as_deref(), fallback_cover);
            paint_tv_cover(ui, thumb_rect, tex_id, 7.0);

            let playing_idx = state.live_queue_playing_index();
            let is_upcoming = abs_idx > playing_idx;
            let show_edit_pills = is_cur && !state.queue_focus_clear && is_upcoming;
            // Title & artist
            let text_x = thumb_rect.right() + 14.0;
            let title_max = if show_edit_pills { 22 } else { 32 };
            let artist_max = if show_edit_pills { 24 } else { 34 };
            ui.painter().text(
                Pos2::new(text_x, draw_rect.center().y - 9.0),
                Align2::LEFT_CENTER,
                truncate_chars(clean_track_title(&tr.title), title_max),
                theme::semibold(15.0),
                if is_playing {
                    TV_FOCUS_GREEN
                } else {
                    Color32::WHITE
                },
            );
            ui.painter().text(
                Pos2::new(text_x, draw_rect.center().y + 10.0),
                Align2::LEFT_CENTER,
                truncate_chars(&tr.artist, artist_max),
                theme::regular(12.0),
                Color32::from_rgba_unmultiplied(255, 255, 255, 165),
            );
            if show_edit_pills {
                let can_up = abs_idx > playing_idx + 1;
                let can_down = abs_idx + 1 < total;
                let btn_w = 28.0;
                let btn_h = 26.0;
                let btn_gap = 6.0;
                let cy = draw_rect.center().y;
                let specs: [(usize, &str, bool, bool); 3] = [
                    (0, "↑", can_up, false),
                    (1, "↓", can_down, false),
                    (2, "✕", true, true),
                ];
                let mut rx = draw_rect.right() - 10.0;
                for &(col, glyph, enabled, danger) in specs.iter().rev() {
                    let b_rect = Rect::from_center_size(
                        Pos2::new(rx - btn_w * 0.5, cy),
                        Vec2::new(btn_w, btn_h),
                    );
                    let active = enabled && state.queue_edit_col == Some(col);
                    let bg = if !enabled {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 10)
                    } else if active {
                        if danger {
                            Color32::from_rgba_unmultiplied(0xE8, 0x4C, 0x4C, 180)
                        } else {
                            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 180)
                        }
                    } else if danger {
                        Color32::from_rgba_unmultiplied(0xE8, 0x4C, 0x4C, 42)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 24)
                    };
                    ui.painter().rect_filled(b_rect, CornerRadius::same(8), bg);
                    if active {
                        paint_focus_ring(
                            ui.painter(),
                            b_rect,
                            CornerRadius::same(8),
                            true,
                            ("queue-edit-btn", abs_idx, col),
                        );
                    }
                    let fg = if !enabled {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 55)
                    } else if active {
                        Color32::WHITE
                    } else if danger {
                        Color32::from_rgb(255, 165, 165)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 220)
                    };
                    ui.painter().text(
                        b_rect.center(),
                        Align2::CENTER_CENTER,
                        glyph,
                        theme::bold(13.5),
                        fg,
                    );
                    if enabled {
                        let resp = ui.interact(
                            b_rect,
                            egui::Id::unique(("queue-edit-click", abs_idx, col)),
                            egui::Sense::click(),
                        );
                        if resp.clicked() {
                            deferred_queue_action = Some((abs_idx, col));
                        }
                    }
                    rx -= btn_w + btn_gap;
                }
            } else {
                ui.painter().text(
                    Pos2::new(draw_rect.right() - 14.0, draw_rect.center().y),
                    Align2::RIGHT_CENTER,
                    tr.duration_label(),
                    theme::regular(12.5),
                    Color32::from_rgba_unmultiplied(255, 255, 255, 150),
                );
            }
        }
        ui.set_clip_rect(orig_clip);
        if let Some((idx, col)) = deferred_queue_action {
            match col {
                0 => state.move_queue_item(idx, idx.saturating_sub(1)),
                1 => state.move_queue_item(idx, idx + 1),
                2 => state.remove_queue_item(idx),
                _ => {}
            }
        }
    } else if state.is_live_active() {
        ui.painter().text(
            Pos2::new(inner.left(), list_top + 18.0),
            Align2::LEFT_TOP,
            "Очередь пуста. Выберите трек из плейлиста или медиатеки.",
            theme::regular(15.0),
            palette.secondary,
        );
    } else {
        let cursor = state.queue_cursor % SAMPLE_TRACKS.len();
        for (i, tr) in SAMPLE_TRACKS.iter().take(max_rows).enumerate() {
            let row_rect = Rect::from_min_size(
                Pos2::new(inner.left(), list_top + i as f32 * row_h),
                Vec2::new(inner.width(), row_h - 6.0),
            );
            let is_cur = focused_panel && i == cursor;
            let is_playing = i == state.current_track_idx % SAMPLE_TRACKS.len();
            if is_cur || is_playing {
                ui.painter().rect_filled(
                    row_rect,
                    CornerRadius::same(12),
                    Color32::from_rgba_unmultiplied(255, 255, 255, if is_cur { 34 } else { 18 }),
                );
            }
            paint_focus_ring(
                ui.painter(),
                row_rect,
                CornerRadius::same(12),
                is_cur,
                ("queue-row-demo", i),
            );
            let idx_center = Pos2::new(row_rect.left() + 18.0, row_rect.center().y);
            if is_playing {
                paint_playing_eq_bars(ui.painter(), idx_center, state.is_playing, TV_FOCUS_GREEN);
            } else {
                ui.painter().text(
                    idx_center,
                    Align2::CENTER_CENTER,
                    format!("{}", i + 1),
                    theme::medium(13.0),
                    palette.secondary,
                );
            }
            let thumb_rect = Rect::from_center_size(
                Pos2::new(row_rect.left() + 56.0, row_rect.center().y),
                Vec2::splat(36.0),
            );
            paint_tv_cover(ui, thumb_rect, fallback_cover.id(), 7.0);
            let text_x = thumb_rect.right() + 14.0;
            ui.painter().text(
                Pos2::new(text_x, row_rect.center().y - 9.0),
                Align2::LEFT_CENTER,
                tr.title,
                theme::semibold(15.0),
                if is_playing {
                    TV_FOCUS_GREEN
                } else {
                    Color32::WHITE
                },
            );
            ui.painter().text(
                Pos2::new(text_x, row_rect.center().y + 10.0),
                Align2::LEFT_CENTER,
                tr.artist,
                theme::regular(12.0),
                Color32::from_rgba_unmultiplied(255, 255, 255, 165),
            );
            ui.painter().text(
                Pos2::new(row_rect.right() - 14.0, row_rect.center().y),
                Align2::RIGHT_CENTER,
                format_mm_ss(tr.duration_secs),
                theme::regular(12.5),
                palette.secondary,
            );
        }
    }

    if clear_clicked {
        state.clear_upcoming_queue();
    }
    let footer_hint = if state.queue_edit_col.is_some() {
        "←→ действие  ·  OK применить  ·  Назад к списку"
    } else if state.queue_focus_clear {
        "OK очистить очередь  ·  ↓ вернуться к списку"
    } else if state.queue_has_upcoming() {
        "↑↓ выбор  ·  OK играть  ·  → изменить  ·  ↑ вверх очистить"
    } else {
        "↑↓ выбор  ·  OK воспроизвести  ·  Назад"
    };
    ui.painter().text(
        Pos2::new(inner.left(), inner.bottom() - 2.0),
        Align2::LEFT_BOTTOM,
        footer_hint,
        theme::regular(12.0),
        Color32::from_rgba_unmultiplied(255, 255, 255, 135),
    );
}

pub(super) fn render_sleep_mode_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
    focused_panel: bool,
) {
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(16),
        Color32::from_rgba_unmultiplied(14, 18, 24, 220),
    );
    paint_focus_ring(
        ui.painter(),
        rect,
        CornerRadius::same(16),
        focused_panel,
        "sleep-panel",
    );

    let inner = rect.shrink(20.0);
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Режим сна",
        theme::bold(20.0),
        palette.text,
    );
    let status_text = if state.sleep_active {
        if state.sleep_settings.timer_minutes > 0 {
            let mins = (state.sleep_remaining_secs / 60.0).ceil() as u32;
            format!("Активен · осталось ~{mins} мин")
        } else {
            "Активен · без ограничения (∞)".to_string()
        }
    } else {
        "↑↓ выбор · ←→ значение · OK применить".to_string()
    };
    ui.painter().text(
        Pos2::new(inner.right(), inner.top() + 4.0),
        Align2::RIGHT_TOP,
        status_text,
        theme::regular(12.5),
        if state.sleep_active {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        },
    );

    let timer_label = if state.sleep_settings.timer_minutes == 0 {
        "Без таймера (∞)".to_string()
    } else {
        format!("{} мин", state.sleep_settings.timer_minutes)
    };
    let screen_label = if state.sleep_settings.screen_off {
        "Вкл"
    } else {
        "Выкл"
    };
    let power_label = if state.sleep_settings.timer_minutes == 0 {
        "Неприменимо (∞)"
    } else if state.sleep_settings.power_off_tv {
        "Вкл"
    } else {
        "Выкл"
    };
    let peak_label = if state.sleep_settings.peak_limit_on {
        format!("Вкл ({}%)", state.sleep_settings.peak_limit_pct)
    } else {
        format!("Выкл ({}%)", state.sleep_settings.peak_limit_pct)
    };
    let preview_label = if state.sleep_peak_preview_secs > 0.0 {
        format!(
            "Прослушивание… ({:.0} с)",
            state.sleep_peak_preview_secs.ceil()
        )
    } else {
        "Нажмите OK (4 сек)".to_string()
    };
    let primary_title = if state.sleep_active {
        "Остановить режим сна"
    } else if state.sleep_settings.timer_minutes == 0 {
        "Включить режим сна (∞)"
    } else {
        "Включить режим сна"
    };
    let primary_val = if state.sleep_active {
        if state.sleep_settings.timer_minutes == 0 {
            "Активен (∞)"
        } else {
            "Активен"
        }
    } else {
        "Старт"
    };

    let ambient_val = if let Some(ref dl) = state.live.ambient_downloading {
        format!("Загрузка: {}…", truncate_chars(dl, 20))
    } else if let Some(ref active_uri) = state.live.ambient_active_uri {
        if let Some((idx, tr)) = state
            .live
            .ambient_tracks
            .iter()
            .enumerate()
            .find(|(_, t)| &t.uri == active_uri)
        {
            format!(
                "{} ({}/{})",
                truncate_chars(&tr.title, 22),
                idx + 1,
                state.live.ambient_tracks.len()
            )
        } else {
            "Активен".to_string()
        }
    } else if state.live.ambient_tracks.is_empty() {
        "Меню трека → Играть фоном".to_string()
    } else {
        format!("Выкл (сохранено: {})", state.live.ambient_tracks.len())
    };
    let amb_vol = if state.live.ambient_volume_pct == 0 {
        crate::platform::webos::ambient::DEFAULT_AMBIENT_VOLUME_PCT
    } else {
        state.live.ambient_volume_pct
    };

    let mut rows: Vec<(&str, String)> = vec![
        (primary_title, primary_val.to_string()),
        ("Таймер сна", timer_label),
        (
            "Выключать экран при воспроизведении",
            screen_label.to_string(),
        ),
        ("Выключить телевизор по таймеру", power_label.to_string()),
        ("Ограничение пиковой громкости", peak_label),
        ("Прослушать пиковую громкость", preview_label),
        ("Фоновый звук", ambient_val),
        ("Громкость фона", format!("{amb_vol}%")),
    ];
    if state.live.ambient_active_uri.is_some() {
        rows.push(("Удалить текущий фоновый трек", "Нажмите OK".to_string()));
    }

    let row_gap = 5.0;
    let count_f = rows.len() as f32;
    let avail_h = (inner.height() - 38.0 - row_gap * (count_f - 1.0)).max(180.0);
    let row_h = (avail_h / count_f).clamp(32.0, 44.0);
    let top_y = inner.top() + 36.0;
    for (idx, (label, val)) in rows.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(inner.left(), top_y + idx as f32 * (row_h + row_gap)),
            Vec2::new(inner.width(), row_h),
        );
        let is_sel = focused_panel && state.sleep_focus_idx == idx;
        let bg = if idx == 0 {
            if state.sleep_active {
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 48)
            } else if is_sel {
                TV_FOCUS_GREEN
            } else {
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 34)
            }
        } else if is_sel {
            palette.surface_active
        } else {
            palette.panel
        };
        ui.painter().rect_filled(r, CornerRadius::same(10), bg);
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(10),
            is_sel,
            ("sleep-row", idx),
        );

        let fg = if idx == 0 && is_sel && !state.sleep_active {
            Color32::from_rgb(0x0A, 0x14, 0x0E)
        } else {
            palette.text
        };
        ui.painter().text(
            Pos2::new(r.left() + 16.0, r.center().y),
            Align2::LEFT_CENTER,
            *label,
            theme::semibold(14.0),
            fg,
        );
        let val_color = if idx == 0 && is_sel && !state.sleep_active {
            Color32::from_rgb(0x0A, 0x14, 0x0E)
        } else if (idx == 5 && state.sleep_peak_preview_secs > 0.0)
            || (idx == 6 && state.live.ambient_active_uri.is_some())
            || is_sel
        {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        };
        ui.painter().text(
            Pos2::new(r.right() - 16.0, r.center().y),
            Align2::RIGHT_CENTER,
            val.as_str(),
            theme::medium(13.5),
            val_color,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_player_sheet(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    track: TvTrackItem,
    cover: &TextureHandle,
    sheet_rect: Rect,
    _margin_x: f32,
    _margin_y: f32,
) {
    if state.sleep_screen_blanked {
        ui.painter()
            .rect_filled(sheet_rect, CornerRadius::ZERO, Color32::BLACK);
        return;
    }

    // MilkDrop Visualizer fast path: render ONLY the visualizer quad + optional OSD pill and
    // return early, skipping backdrop gradient, album art, lyrics, seekbar, and transport bar.
    if state.visualizer_open {
        let cover_colors = state
            .display_now_playing()
            .and_then(|n| n.image_url.as_deref())
            .and_then(|u| state.live_cover_colors.get(u).copied())
            .unwrap_or_else(|| fallback_cover_gradient_from_accent(track.accent_rgb));
        const VIS_FRAME_INTERVAL: f32 = 1.0 / 30.0;
        let dt = ui.ctx().input(|i| i.stable_dt).clamp(0.001, 0.08);
        let playing = state.is_playing;
        let has_valid_tex = state.visualizer_tex.0.as_ref().is_some_and(|existing| {
            existing.resolution() == [super::visualizer::VIS_W, super::visualizer::VIS_H]
        });
        state.visualizer_frame_accum = (state.visualizer_frame_accum + dt).min(0.12);
        let should_upload =
            !has_valid_tex || (playing && state.visualizer_frame_accum >= VIS_FRAME_INTERVAL);
        let tex_id = if should_upload {
            let step_dt = state.visualizer_frame_accum.clamp(0.001, 0.08);
            state.visualizer_frame_accum = 0.0;
            let tap = super::audio::shared_audio_tap();
            tap.window_into(&mut state.pcm_buf, 0);
            let pixels = state
                .visualizer
                .render_frame(step_dt, &state.pcm_buf, cover_colors, playing)
                .to_vec();
            let img =
                egui::ColorImage::new([super::visualizer::VIS_W, super::visualizer::VIS_H], pixels);
            match state.visualizer_tex.0.as_mut() {
                Some(existing)
                    if existing.resolution()
                        == [super::visualizer::VIS_W, super::visualizer::VIS_H] =>
                {
                    existing.set_partial([0, 0], img, egui::TextureOptions::NEAREST);
                    existing.id()
                }
                _ => {
                    let handle = ui.ctx().load_texture(
                        "webos_pixel_milkdrop",
                        img,
                        egui::TextureOptions::NEAREST,
                    );
                    let id = handle.id();
                    state.visualizer_tex.0 = Some(handle);
                    id
                }
            }
        } else {
            state
                .visualizer_tex
                .0
                .as_ref()
                .map(|h| h.id())
                .unwrap_or_else(|| cover.id())
        };
        ui.painter().image(
            tex_id,
            sheet_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );

        // Translucent OSD pill showing active preset name, auto-cycle & controls for 3.2s.
        if state.visualizer_osd_secs > 0.01 {
            let osd_alpha = (state.visualizer_osd_secs / 0.55).clamp(0.0, 1.0);
            let preset = state.visualizer.current_preset();
            let auto_label = if state.visualizer.auto_cycle {
                "Авто: вкл"
            } else {
                "Авто: выкл"
            };
            let osd_rect = Rect::from_min_size(
                Pos2::new(sheet_rect.left() + 44.0, sheet_rect.bottom() - 108.0),
                Vec2::new(500.0, 68.0),
            );
            let mut osd_ui = ui.new_child(egui::UiBuilder::new().max_rect(osd_rect));
            osd_ui.multiply_opacity(osd_alpha);
            osd_ui.painter().rect_filled(
                osd_rect,
                CornerRadius::same(16),
                Color32::from_rgba_unmultiplied(10, 12, 20, 196),
            );
            osd_ui.painter().rect_stroke(
                osd_rect,
                CornerRadius::same(16),
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 42)),
                egui::StrokeKind::Inside,
            );
            osd_ui.painter().text(
                Pos2::new(osd_rect.left() + 20.0, osd_rect.top() + 14.0),
                Align2::LEFT_TOP,
                format!(
                    "{}/{}  {}",
                    preset.id + 1,
                    super::visualizer::PRESET_COUNT,
                    preset.name
                ),
                egui::FontId::proportional(20.0),
                Color32::WHITE,
            );
            osd_ui.painter().text(
                Pos2::new(osd_rect.left() + 20.0, osd_rect.top() + 41.0),
                Align2::LEFT_TOP,
                format!("◀ ▶ Пресет  •  ▲ {}  •  Назад — выход", auto_label),
                egui::FontId::proportional(13.5),
                Color32::from_rgba_unmultiplied(220, 226, 238, 210),
            );
        }
        ui.ctx().request_repaint();
        return;
    }

    let np_img = state
        .display_now_playing()
        .and_then(|n| n.image_url.clone());
    let player_tex = state.resolve_cover_hq(np_img.as_deref(), cover);
    let target_colors = np_img
        .as_deref()
        .and_then(|u| state.live_cover_colors.get(u).copied())
        .unwrap_or_else(|| fallback_cover_gradient_from_accent(track.accent_rgb));
    let dt_bg = ui.ctx().input(|i| i.stable_dt).clamp(0.004, 0.1);
    let lerp_t = (1.0 - (-dt_bg * 12.0).exp()).clamp(0.0, 1.0);
    let mut bg_moving = false;
    let mut cover_colors = [[0u8; 3]; 2];
    for c in 0..2 {
        for ch in 0..3 {
            let tgt = f32::from(target_colors[c][ch]);
            let cur = state.backdrop_colors_current[c][ch];
            let next = if (tgt - cur).abs() <= 2.5 {
                tgt
            } else {
                bg_moving = true;
                cur + (tgt - cur) * lerp_t
            };
            state.backdrop_colors_current[c][ch] = next;
            cover_colors[c][ch] = next.round().clamp(0.0, 255.0) as u8;
        }
    }
    if bg_moving {
        ui.ctx().request_repaint();
    }
    paint_cover_gradient_backdrop(ui.painter(), sheet_rect, cover_colors);

    // Full-screen Vinyl Turntable Player mode (triggered by configurable remote button).
    if state.vinyl_open {
        render_vinyl_player(ui, palette, state, &track, player_tex, sheet_rect);
        return;
    }

    // Subtle armed track-timer pill in the top-left of the player when enabled.
    if state.scheduled_timer.enabled && state.scheduled_timer.has_track() {
        let badge_text = format!(
            "⏰ {} · {}",
            state.scheduled_timer.time_label(),
            truncate_chars(&state.scheduled_timer.track_title, 22),
        );
        let bw = (badge_text.chars().count() as f32 * 7.8 + 28.0).clamp(160.0, 340.0);
        let badge = Rect::from_min_size(
            Pos2::new(sheet_rect.left() + 44.0, sheet_rect.top() + 24.0),
            Vec2::new(bw, 32.0),
        );
        ui.painter().rect_filled(
            badge,
            CornerRadius::same(16),
            Color32::from_rgba_unmultiplied(16, 20, 26, 175),
        );
        ui.painter().rect_stroke(
            badge,
            CornerRadius::same(16),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(29, 185, 84, 150)),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            badge.center(),
            Align2::CENTER_CENTER,
            badge_text,
            theme::semibold(13.0),
            palette.text,
        );
    }

    // Smoothly fade out non-essential UI chrome after 15 seconds of inactivity.
    let chrome_alpha = (1.0 - ease_out_cubic(state.idle_fade)).clamp(0.0, 1.0);
    if state.player_open
        && !state.queue_open
        && !state.sleep_open
        && !state.visualizer_open
        && !state.sleep_screen_blanked
    {
        if state.idle_secs < 15.0 {
            let wait_ms = ((15.0 - state.idle_secs).max(0.05) * 1000.0) as u64;
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(wait_ms.min(1000)));
        } else if state.idle_fade < 1.0 {
            ui.ctx().request_repaint();
        }
    }
    if state.sleep_active && state.sleep_settings.timer_minutes > 0 {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(1));
    }

    let pad_x = 72.0;
    let pad_top = 56.0;
    let pad_bottom = 36.0;
    let inner = Rect::from_min_max(
        Pos2::new(sheet_rect.left() + pad_x, sheet_rect.top() + pad_top),
        Pos2::new(sheet_rect.right() - pad_x, sheet_rect.bottom() - pad_bottom),
    );

    // Main 2-column zone above the bottom action bar.
    let options_h = 42.0;
    let options_y = inner.bottom() - options_h * 0.5;
    let main_top = inner.top();
    let main_bottom = inner.bottom() - options_h - 36.0;
    let main_h = (main_bottom - main_top).max(280.0);

    if state.lyrics_open {
        // Fullscreen Spotifast lyrics view with fluid slide+fade entrance.
        let lyr_t = ease_out_cubic(state.lyrics_panel_visual.clamp(0.0, 1.0));
        let fs_rect = Rect::from_min_max(
            Pos2::new(inner.left(), main_top),
            Pos2::new(inner.right(), main_bottom),
        )
        .translate(Vec2::new(0.0, 18.0 * (1.0 - lyr_t)));
        let mut lyr_ui = ui.new_child(egui::UiBuilder::new().max_rect(sheet_rect));
        if lyr_t < 0.995 {
            lyr_ui.multiply_opacity(0.2 + 0.8 * lyr_t);
        }
        render_fullscreen_spotifast_lyrics(
            &mut lyr_ui,
            palette,
            state,
            track,
            cover,
            player_tex,
            fs_rect,
            chrome_alpha,
        );
    } else {
        // Left column: clean rounded album cover with subtle drop shadow.
        let left_col_w = 384.0;
        let cover_size = (main_h * 0.72).clamp(240.0, 360.0);
        let cover_center = Pos2::new(inner.left() + left_col_w * 0.5, main_top + main_h * 0.5);
        let cover_rect = Rect::from_center_size(cover_center, Vec2::splat(cover_size));

        let trans_t = ease_out_cubic(state.track_trans_progress.clamp(0.0, 1.0));
        if state.track_trans_progress < 0.999 {
            let out_alpha = 1.0 - trans_t;
            let out_scale = 1.0 - 0.06 * trans_t;
            let out_rect = Rect::from_center_size(
                cover_center + Vec2::new(-28.0 * trans_t, 0.0),
                Vec2::splat(cover_size * out_scale),
            );
            let prev_url = state.track_trans_prev_cover_url.clone();
            let prev_tex = state.resolve_cover_hq(prev_url.as_deref(), cover);
            paint_rounded_cover_alpha(ui.painter(), out_rect, prev_tex, 20.0, out_alpha);

            let in_scale = 0.94 + 0.06 * trans_t;
            let in_rect = Rect::from_center_size(
                cover_center + Vec2::new(28.0 * (1.0 - trans_t), 0.0),
                Vec2::splat(cover_size * in_scale),
            );
            ui.painter().rect_filled(
                in_rect.translate(Vec2::new(0.0, 14.0)).expand(4.0),
                CornerRadius::same(22),
                Color32::from_black_alpha((120.0 * trans_t) as u8),
            );
            paint_rounded_cover_alpha(ui.painter(), in_rect, player_tex, 20.0, trans_t);
        } else {
            ui.painter().rect_filled(
                cover_rect.translate(Vec2::new(0.0, 14.0)).expand(4.0),
                CornerRadius::same(22),
                Color32::from_black_alpha(120),
            );
            paint_tv_cover(ui, cover_rect, player_tex, 20.0);
        }

        // Right column: Queue / Equalizer panel when open, else track info + seek + transport.
        let right_left = inner.left() + left_col_w + 48.0;
        let right_w = (inner.right() - right_left).max(360.0);
        let panel_rect = Rect::from_min_max(
            Pos2::new(right_left, main_top + 10.0),
            Pos2::new(inner.right(), main_bottom - 10.0),
        );
        if state.queue_open {
            let q_t = ease_out_cubic(state.queue_panel_visual.clamp(0.0, 1.0));
            let q_rect = panel_rect.translate(Vec2::new(22.0 * (1.0 - q_t), 0.0));
            let mut q_ui = ui.new_child(egui::UiBuilder::new().max_rect(panel_rect.expand(24.0)));
            if q_t < 0.995 {
                q_ui.multiply_opacity(0.2 + 0.8 * q_t);
            }
            render_player_queue_panel(&mut q_ui, palette, state, cover, q_rect);
        } else if state.sleep_open {
            let sl_t = ease_out_cubic(state.sleep_panel_visual.clamp(0.0, 1.0));
            let sl_rect = panel_rect.translate(Vec2::new(22.0 * (1.0 - sl_t), 0.0));
            let mut sl_ui = ui.new_child(egui::UiBuilder::new().max_rect(panel_rect.expand(24.0)));
            if sl_t < 0.995 {
                sl_ui.multiply_opacity(0.2 + 0.8 * sl_t);
            }
            render_sleep_mode_panel(
                &mut sl_ui,
                palette,
                state,
                sl_rect,
                state.focus == TvFocusId::PlayerPanel,
            );
        } else {
            // When idle (chrome_alpha -> 0.0), hide transport & bottom bar and smoothly
            // vertically center the title + artist/album + timeline block relative to the cover.
            let idle_t = 1.0 - chrome_alpha;
            let active_content_h = 252.0;
            let idle_content_h = 166.0;
            let content_h = active_content_h + (idle_content_h - active_content_h) * idle_t;
            let right_top = cover_center.y - content_h * 0.5;

            let seek_pos_ms = state.timeline.seekbar_pos_ms();
            let seek_dur_ms = state.timeline.seekbar_duration_ms().max(1);
            let timeline_frac = state.timeline.visual_frac.clamp(0.0, 1.0);
            let timeline_out_frac = state.timeline.outgoing_frac.clamp(0.0, 1.0);
            let timeline_out_alpha = state.timeline.outgoing_alpha.clamp(0.0, 1.0);
            let timeline_cf_glow = state.timeline.crossfade_glow.clamp(0.0, 1.0);
            if state.is_playing
                && state.player_open
                && !state.sleep_screen_blanked
                && !state.visualizer_open
            {
                // Locked 60 FPS timeline & droplet progression while the player is visible and playing.
                ui.ctx().request_repaint();
            }

            let (p_title, p_sub, p_dur_secs, p_hint) = if let Some(np) = state.display_now_playing()
            {
                let sub = if np.album.is_empty() {
                    np.artist.clone()
                } else {
                    format!("{} · {}", np.artist, np.album)
                };
                (
                    truncate_chars(&np.title, 26).into_owned(),
                    truncate_chars(&sub, 40).into_owned(),
                    (seek_dur_ms / 1000).max(1),
                    np.status_hint.clone(),
                )
            } else if state.is_live_active() {
                (
                    "Трек не выбран".to_string(),
                    "Выберите любой трек в плейлисте или медиатеке".to_string(),
                    1,
                    None,
                )
            } else {
                (
                    track.title.to_string(),
                    format!("{} · {}", track.artist, track.album),
                    (seek_dur_ms / 1000).max(1),
                    None,
                )
            };
            if state.track_trans_progress < 0.999 {
                let trans_t = ease_out_cubic(state.track_trans_progress.clamp(0.0, 1.0));
                let out_a = 1.0 - trans_t;
                if !state.track_trans_prev_title.is_empty() && out_a > 0.02 {
                    let out_y = right_top - 14.0 * trans_t;
                    ui.painter().text(
                        Pos2::new(right_left, out_y),
                        Align2::LEFT_TOP,
                        truncate_chars(&state.track_trans_prev_title, 26),
                        theme::bold(42.0),
                        palette.text.gamma_multiply(out_a),
                    );
                    ui.painter().text(
                        Pos2::new(right_left, out_y + 54.0),
                        Align2::LEFT_TOP,
                        truncate_chars(&state.track_trans_prev_sub, 40),
                        theme::regular(22.0),
                        palette.secondary.gamma_multiply(out_a),
                    );
                }
                let in_y = right_top + 14.0 * (1.0 - trans_t);
                ui.painter().text(
                    Pos2::new(right_left, in_y),
                    Align2::LEFT_TOP,
                    p_title,
                    theme::bold(42.0),
                    palette.text.gamma_multiply(trans_t),
                );
                ui.painter().text(
                    Pos2::new(right_left, in_y + 54.0),
                    Align2::LEFT_TOP,
                    p_sub,
                    theme::regular(22.0),
                    palette.secondary.gamma_multiply(trans_t),
                );
            } else {
                ui.painter().text(
                    Pos2::new(right_left, right_top),
                    Align2::LEFT_TOP,
                    p_title,
                    theme::bold(42.0),
                    palette.text,
                );
                ui.painter().text(
                    Pos2::new(right_left, right_top + 54.0),
                    Align2::LEFT_TOP,
                    p_sub,
                    theme::regular(22.0),
                    palette.secondary,
                );
            }
            if let Some(hint) = p_hint
                && chrome_alpha > 0.05
            {
                ui.painter().text(
                    Pos2::new(right_left, right_top + 88.0),
                    Align2::LEFT_TOP,
                    truncate_chars(&hint, 54),
                    theme::medium(13.5),
                    TV_FOCUS_GREEN.gamma_multiply(chrome_alpha),
                );
            }

            // Row 0: SeekBar — smoothly slides into exact visual balance when idle.
            let seek_y = right_top + 124.0 + 18.0 * idle_t;
            let seek_focused = state.focus == TvFocusId::PlayerSeekBar && chrome_alpha > 0.05;
            let seek_t = ui.ctx().animate_bool_with_time(
                egui::Id::unique("tv-seekbar-focus"),
                seek_focused,
                0.14,
            );
            let bar_h = 6.0 + 2.5 * seek_t;
            let bar_rect = Rect::from_min_size(
                Pos2::new(right_left, seek_y - 1.25 * seek_t),
                Vec2::new(right_w, bar_h),
            );
            let bar_radius = CornerRadius::same((bar_h * 0.5).round() as u8);
            ui.painter().rect_filled(
                bar_rect,
                bar_radius,
                Color32::from_rgba_unmultiplied(255, 255, 255, (42.0 + 28.0 * seek_t) as u8),
            );
            // Outgoing track tail smoothly completes to 100% and fades out on track switch.
            if timeline_out_alpha > 0.01 && timeline_out_frac > 0.01 {
                let out_w = (bar_rect.width() * timeline_out_frac).max(bar_h);
                let out_rect =
                    Rect::from_min_size(bar_rect.min, Vec2::new(out_w, bar_rect.height()));
                ui.painter().rect_filled(
                    out_rect,
                    bar_radius,
                    Color32::from_rgba_unmultiplied(
                        0x1E,
                        0xD7,
                        0x60,
                        (185.0 * timeline_out_alpha) as u8,
                    ),
                );
            }
            let fill_w = bar_rect.width() * timeline_frac;
            if fill_w >= 1.0 {
                let fill_rect = Rect::from_min_size(
                    bar_rect.min,
                    Vec2::new(fill_w.max(bar_h.min(fill_w)), bar_rect.height()),
                );
                let fill_color = if timeline_cf_glow > 0.05 {
                    Color32::from_rgb(
                        0x1D + (timeline_cf_glow * 14.0) as u8,
                        0xB9 + (timeline_cf_glow * 30.0) as u8,
                        0x54 + (timeline_cf_glow * 20.0) as u8,
                    )
                } else {
                    TV_FOCUS_GREEN
                };
                ui.painter().rect_filled(fill_rect, bar_radius, fill_color);
            }
            let knob_x = bar_rect.left() + fill_w;
            let knob_center = Pos2::new(knob_x, bar_rect.center().y);
            let glow_radius = 8.5 + 5.5 * seek_t + 3.5 * timeline_cf_glow;
            let glow_alpha = (95.0 + 55.0 * seek_t + 45.0 * timeline_cf_glow).min(210.0) as u8;
            ui.painter().circle_filled(
                knob_center,
                glow_radius,
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, glow_alpha),
            );
            ui.painter()
                .circle_filled(knob_center, 5.2 + 2.8 * seek_t, Color32::WHITE);

            ui.painter().text(
                Pos2::new(bar_rect.left(), bar_rect.bottom() + 10.0),
                Align2::LEFT_TOP,
                format_mm_ss(seek_pos_ms / 1000),
                theme::medium(13.5),
                palette.secondary,
            );
            ui.painter().text(
                Pos2::new(bar_rect.right(), bar_rect.bottom() + 10.0),
                Align2::RIGHT_TOP,
                format_mm_ss(p_dur_secs),
                theme::medium(13.5),
                palette.secondary,
            );

            // Row 1: Transport controls below SeekBar — smoothly hidden when idle.
            if chrome_alpha > 0.01 {
                let row1_y = bar_rect.bottom() + 78.0;
                let transport = [
                    (
                        TvFocusId::PlayerShuffle,
                        Icon::Shuffle,
                        state.shuffle,
                        false,
                    ),
                    (TvFocusId::PlayerPrev, Icon::SkipBackFilled, false, false),
                    (
                        TvFocusId::PlayerPlayPause,
                        if state.is_playing {
                            Icon::PauseFilled
                        } else {
                            Icon::PlayFilled
                        },
                        true,
                        true,
                    ),
                    (TvFocusId::PlayerNext, Icon::SkipForwardFilled, false, false),
                    (
                        TvFocusId::PlayerRepeat,
                        Icon::Repeat,
                        state.repeat_mode != RepeatMode::Off,
                        false,
                    ),
                ];
                let spacing1 = 84.0;
                let transport_center_x = right_left + right_w * 0.5;
                let start_x1 = transport_center_x - spacing1 * 2.0;
                let transport_zone = Rect::from_min_max(
                    Pos2::new(start_x1 - 52.0, row1_y - 52.0),
                    Pos2::new(start_x1 + spacing1 * 4.0 + 52.0, row1_y + 52.0),
                );
                let mut tr_ui = ui.new_child(egui::UiBuilder::new().max_rect(transport_zone));
                tr_ui.multiply_opacity(chrome_alpha);

                for (idx, (id, icon, active, is_primary)) in transport.iter().enumerate() {
                    let center = Pos2::new(start_x1 + idx as f32 * spacing1, row1_y);
                    let focused = state.focus == *id;
                    let ft = tr_ui.ctx().animate_bool_with_time(
                        egui::Id::unique(("tv-transport-btn", idx)),
                        focused,
                        0.15,
                    );
                    let press_scale = if focused {
                        1.0 - 0.08 * state.press_pulse
                    } else {
                        1.0
                    };
                    let base_radius = if *is_primary { 34.0 } else { 24.0 };
                    let radius = base_radius * (1.0 + 0.08 * ft) * press_scale;
                    let rect = Rect::from_center_size(center, Vec2::splat(radius * 2.0));
                    let fill = if *is_primary {
                        TV_FOCUS_GREEN
                    } else if focused {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 48)
                    } else {
                        Color32::from_rgba_unmultiplied(255, 255, 255, 20)
                    };
                    tr_ui.painter().circle_filled(center, radius, fill);
                    paint_focus_ring(
                        tr_ui.painter(),
                        rect,
                        CornerRadius::same(radius.round() as u8),
                        focused && chrome_alpha > 0.05,
                        ("player-transport", idx),
                    );
                    let fg = if *is_primary {
                        Color32::from_rgb(0x0A, 0x14, 0x0E)
                    } else if *active {
                        TV_FOCUS_GREEN
                    } else {
                        palette.text
                    };
                    let icon_size = if *is_primary { 28.0 } else { 20.0 };
                    theme::paint_icon(&tr_ui, *icon, rect, icon_size, fg);

                    // Repeat One badge ("1") when RepeatMode::Track is active.
                    if *id == TvFocusId::PlayerRepeat && state.repeat_mode == RepeatMode::Track {
                        let badge_center = Pos2::new(center.x + 13.0, center.y - 12.0);
                        tr_ui
                            .painter()
                            .circle_filled(badge_center, 7.5, TV_FOCUS_GREEN);
                        tr_ui.painter().text(
                            badge_center,
                            Align2::CENTER_CENTER,
                            "1",
                            theme::bold(9.5),
                            Color32::from_rgb(0x0A, 0x14, 0x0E),
                        );
                    }
                }
            }
        } // end normal right-column transport
    } // end non-lyrics player view

    // Row 2: Bottom Glassmorphic Options Bar (5 equal-height 42px pill buttons, 36px bottom margin).
    let is_liked_now = if state.is_live_active()
        && let Some(np) = state.display_now_playing()
        && let Some(ref uri) = np.uri
    {
        state.live.liked_uris.contains(uri)
    } else {
        state.liked
    };
    let actions = [
        (
            TvFocusId::PlayerLike,
            if is_liked_now {
                Icon::HeartFilled
            } else {
                Icon::Heart
            },
            "Нравится",
            is_liked_now,
        ),
        (
            TvFocusId::PlayerQueue,
            Icon::ListMusic,
            "Очередь",
            state.queue_open,
        ),
        (
            TvFocusId::PlayerLyrics,
            Icon::Mic,
            "Текст",
            state.lyrics_open,
        ),
        (
            TvFocusId::PlayerVisualizer,
            Icon::Sparkles,
            "MilkDrop",
            state.visualizer_open,
        ),
        (
            TvFocusId::PlayerSleep,
            Icon::Moon,
            "Сон",
            state.sleep_open || state.sleep_active || state.live.ambient_active_uri.is_some(),
        ),
        (TvFocusId::PlayerClose, Icon::ChevronDown, "Свернуть", false),
    ];
    let btn_w = 136.0;
    let btn_h = options_h;
    let btn_gap = 12.0;
    let total_w2 = btn_w * 6.0 + btn_gap * 5.0;
    let bar_container = Rect::from_center_size(
        Pos2::new(inner.center().x, options_y),
        Vec2::new(total_w2 + 16.0, btn_h + 12.0),
    );
    if chrome_alpha > 0.01 {
        let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar_container.expand(6.0)));
        bar_ui.multiply_opacity(chrome_alpha);
        bar_ui.painter().rect_filled(
            bar_container,
            CornerRadius::same(27),
            Color32::from_rgba_unmultiplied(255, 255, 255, 10),
        );
        bar_ui.painter().rect_stroke(
            bar_container,
            CornerRadius::same(27),
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 20)),
            egui::StrokeKind::Inside,
        );

        let start_x2 = inner.center().x - total_w2 * 0.5;
        for (idx, (id, icon, label, active)) in actions.iter().enumerate() {
            let btn_rect = Rect::from_min_size(
                Pos2::new(
                    start_x2 + idx as f32 * (btn_w + btn_gap),
                    options_y - btn_h * 0.5,
                ),
                Vec2::new(btn_w, btn_h),
            );
            let focused = state.focus == *id;
            let fill = if focused {
                Color32::from_rgba_unmultiplied(255, 255, 255, 44)
            } else if *active {
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 28)
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
            };
            bar_ui
                .painter()
                .rect_filled(btn_rect, CornerRadius::same(21), fill);
            paint_focus_ring(
                bar_ui.painter(),
                btn_rect,
                CornerRadius::same(21),
                focused,
                ("player-opt", *id),
            );

            let fg = if *active {
                TV_FOCUS_GREEN
            } else {
                palette.text
            };
            let icon_rect = Rect::from_center_size(
                Pos2::new(btn_rect.left() + 24.0, btn_rect.center().y),
                Vec2::splat(17.0),
            );
            theme::paint_icon(&bar_ui, *icon, icon_rect, 16.0, fg);
            bar_ui.painter().text(
                Pos2::new(btn_rect.left() + 42.0, btn_rect.center().y),
                Align2::LEFT_CENTER,
                *label,
                theme::medium(14.0),
                fg,
            );
        }
    }

    // Top-right Up-Next droplet (pure stateless render from state.droplet).
    if !state.sleep_screen_blanked
        && !state.queue_open
        && !state.sleep_open
        && !state.visualizer_open
        && let Some(next_tr) = state.droplet.visible_track(state.up_next_track())
    {
        paint_up_next_droplet(
            ui,
            state,
            cover,
            &next_tr,
            cover_colors,
            sheet_rect,
            chrome_alpha,
        );
    }

    // Fullscreen stylized pixel-art MilkDrop visualizer (240x135 crisp GL_NEAREST upscale).
}
