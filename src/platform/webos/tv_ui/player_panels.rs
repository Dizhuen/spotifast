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
    let status_text = if state.sleep.active {
        if state.sleep.settings.timer_minutes > 0 {
            let mins = (state.sleep.remaining_secs / 60.0).ceil() as u32;
            format!("Активен · осталось ~{mins} мин")
        } else {
            "Активен · без таймера".to_string()
        }
    } else {
        "↑↓ выбор · ←→ значение · OK применить".to_string()
    };
    ui.painter().text(
        Pos2::new(inner.right(), inner.top() + 4.0),
        Align2::RIGHT_TOP,
        status_text,
        theme::regular(12.5),
        if state.sleep.active {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        },
    );

    let timer_label = if state.sleep.settings.timer_minutes == 0 {
        "Выкл".to_string()
    } else {
        format!("{} мин", state.sleep.settings.timer_minutes)
    };
    let screen_label = if state.sleep.settings.screen_off {
        "Вкл"
    } else {
        "Выкл"
    };
    let power_label = if state.sleep.settings.power_off_tv {
        "Вкл"
    } else {
        "Выкл"
    };
    let peak_label = if state.sleep.settings.peak_limit_on {
        format!("Вкл ({}%)", state.sleep.settings.peak_limit_pct)
    } else {
        format!("Выкл ({}%)", state.sleep.settings.peak_limit_pct)
    };
    let preview_label = if state.sleep.peak_preview_secs > 0.0 {
        format!(
            "Прослушивание… ({:.0} с)",
            state.sleep.peak_preview_secs.ceil()
        )
    } else {
        "Нажмите OK (4 сек)".to_string()
    };
    let primary_title = if state.sleep.active {
        "Остановить режим сна"
    } else {
        "Включить режим сна"
    };
    let primary_val = if state.sleep.active {
        "Активен"
    } else {
        "Старт"
    };

    let rows: [(&str, String); 6] = [
        (primary_title, primary_val.to_string()),
        ("Таймер сна", timer_label),
        (
            "Выключать экран при воспроизведении",
            screen_label.to_string(),
        ),
        ("Выключить телевизор по таймеру", power_label.to_string()),
        ("Ограничение пиковой громкости", peak_label),
        ("Прослушать пиковую громкость", preview_label),
    ];

    let row_h = ((inner.height() - 46.0) / 6.0).clamp(38.0, 52.0);
    let top_y = inner.top() + 38.0;
    for (idx, (label, val)) in rows.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(inner.left(), top_y + idx as f32 * (row_h + 6.0)),
            Vec2::new(inner.width(), row_h),
        );
        let is_sel = focused_panel && state.sleep.focus_idx == idx;
        let bg = if idx == 0 {
            if state.sleep.active {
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

        let fg = if idx == 0 && is_sel && !state.sleep.active {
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
        let val_color = if idx == 0 && is_sel && !state.sleep.active {
            Color32::from_rgb(0x0A, 0x14, 0x0E)
        } else if (idx == 5 && state.sleep.peak_preview_secs > 0.0) || is_sel {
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
