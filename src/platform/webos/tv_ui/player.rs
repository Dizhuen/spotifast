use super::*;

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
    if state.sleep.screen_blanked {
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
            .and_then(|u| state.covers.colors.get(u).copied())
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
        .and_then(|u| state.covers.colors.get(u).copied())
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
    if state.vinyl.open {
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
        && !state.sleep.open
        && !state.visualizer_open
        && !state.sleep.screen_blanked
    {
        if state.idle_secs < 15.0 {
            let wait_ms = ((15.0 - state.idle_secs).max(0.05) * 1000.0) as u64;
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(wait_ms.min(1000)));
        } else if state.idle_fade < 1.0 {
            ui.ctx().request_repaint();
        }
    }
    if state.sleep.active && state.sleep.settings.timer_minutes > 0 {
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

        let trans_t = ease_out_cubic(state.track_trans.progress.clamp(0.0, 1.0));
        if state.track_trans.progress < 0.999 {
            let out_alpha = 1.0 - trans_t;
            let out_scale = 1.0 - 0.06 * trans_t;
            let out_rect = Rect::from_center_size(
                cover_center + Vec2::new(-28.0 * trans_t, 0.0),
                Vec2::splat(cover_size * out_scale),
            );
            let prev_url = state.track_trans.prev_cover_url.clone();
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
        } else if state.sleep.open {
            let sl_t = ease_out_cubic(state.sleep.panel_visual.clamp(0.0, 1.0));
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
                && !state.sleep.screen_blanked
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
            if state.track_trans.progress < 0.999 {
                let trans_t = ease_out_cubic(state.track_trans.progress.clamp(0.0, 1.0));
                let out_a = 1.0 - trans_t;
                if !state.track_trans.prev_title.is_empty() && out_a > 0.02 {
                    let out_y = right_top - 14.0 * trans_t;
                    ui.painter().text(
                        Pos2::new(right_left, out_y),
                        Align2::LEFT_TOP,
                        truncate_chars(&state.track_trans.prev_title, 26),
                        theme::bold(42.0),
                        palette.text.gamma_multiply(out_a),
                    );
                    ui.painter().text(
                        Pos2::new(right_left, out_y + 54.0),
                        Align2::LEFT_TOP,
                        truncate_chars(&state.track_trans.prev_sub, 40),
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
            state.sleep.open || state.sleep.active,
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
    if !state.sleep.screen_blanked
        && !state.queue_open
        && !state.sleep.open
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
