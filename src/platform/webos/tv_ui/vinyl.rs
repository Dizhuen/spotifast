use super::*;

/// Full-screen Vinyl Turntable Player: spinning 12-inch record (33 1/3 RPM), concentric
/// micro-grooves, rotating specular light sheen, physically spinning circular album label,
/// articulated brushed-aluminum tonearm tracking playback progress, and clean metadata.
pub(super) fn render_vinyl_player(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    track: &TvTrackItem,
    cover_tex: egui::TextureId,
    sheet_rect: Rect,
) {
    let painter = ui.painter();
    let turntable_cx = sheet_rect.left() + sheet_rect.width() * 0.34;
    let turntable_cy = sheet_rect.center().y;
    let center = Pos2::new(turntable_cx, turntable_cy);
    let disc_r = (sheet_rect.height() * 0.34).clamp(180.0, 245.0);
    let angle = state.vinyl_angle_rad;

    // 1. Soft platter drop shadow + brushed aluminum outer platter rim.
    painter.circle_filled(
        center + Vec2::new(0.0, 12.0),
        disc_r + 12.0,
        Color32::from_black_alpha(120),
    );
    painter.circle_filled(center, disc_r + 8.0, Color32::from_rgb(0x28, 0x2C, 0x34));
    painter.circle_stroke(
        center,
        disc_r + 8.0,
        Stroke::new(2.0, Color32::from_rgba_unmultiplied(255, 255, 255, 48)),
    );

    // 2. Matte-black 12-inch vinyl body.
    painter.circle_filled(center, disc_r, Color32::from_rgb(0x10, 0x11, 0x14));

    // 3. Dual rotating specular light cones across the vinyl grooves.
    for side in 0..2 {
        let base_ang = angle * 0.35
            + if side == 0 {
                -0.65
            } else {
                std::f32::consts::PI - 0.65
            };
        let mut sheen = Mesh::default();
        sheen.vertices.push(Vertex {
            pos: center,
            uv: Pos2::ZERO,
            color: Color32::from_rgba_unmultiplied(255, 255, 255, 0),
        });
        const ARC_STEPS: usize = 10;
        let spread = 0.42_f32;
        for s in 0..=ARC_STEPS {
            let f = s as f32 / ARC_STEPS as f32;
            let a = base_ang - spread * 0.5 + f * spread;
            let peak = (1.0 - (f - 0.5).abs() * 2.0).max(0.0);
            let alpha = (peak * peak * 28.0).round() as u8;
            sheen.vertices.push(Vertex {
                pos: Pos2::new(center.x + a.cos() * disc_r, center.y + a.sin() * disc_r),
                uv: Pos2::ZERO,
                color: Color32::from_rgba_unmultiplied(255, 255, 255, alpha),
            });
            if s > 0 {
                sheen.indices.push(0);
                sheen.indices.push(s as u32);
                sheen.indices.push((s + 1) as u32);
            }
        }
        painter.add(egui::Shape::mesh(sheen));
    }

    // 4. Delicate concentric micro-grooves.
    let label_r = disc_r * 0.39;
    for g in 0..12 {
        let frac = (g as f32 + 0.6) / 12.5;
        let gr = label_r + 12.0 + frac * (disc_r - label_r - 20.0);
        let alpha = if g % 4 == 0 { 30 } else { 15 };
        painter.circle_stroke(
            center,
            gr,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, alpha)),
        );
    }

    // 5. Physically spinning circular album cover label (1 single draw call!).
    painter.circle_filled(center, label_r + 3.0, Color32::from_rgb(0x18, 0x1A, 0x1F));
    paint_rotating_circular_cover(painter, center, label_r, cover_tex, angle);
    painter.circle_stroke(
        center,
        label_r,
        Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 50)),
    );

    // 6. Chrome center spindle.
    painter.circle_filled(center, 9.0, Color32::from_rgb(0x14, 0x16, 0x1A));
    painter.circle_filled(center, 6.0, Color32::from_rgb(0xD4, 0xD8, 0xE0));
    painter.circle_filled(center + Vec2::new(-1.5, -1.5), 2.2, Color32::WHITE);

    // 7. Articulated brushed-aluminum tonearm tracking playback progress across the record.
    let dur_ms = state
        .live
        .now_playing
        .as_ref()
        .map(|n| n.duration_ms)
        .filter(|&d| d > 0)
        .unwrap_or_else(|| track.duration_secs.saturating_mul(1000))
        .max(1);
    let pos_ms = state.current_playback_pos_ms().min(dur_ms);
    let song_prog = (pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0);
    let pivot = Pos2::new(center.x + disc_r + 44.0, center.y - disc_r * 0.66);
    // Rest angle: straight down (+1.50 rad); outer groove: ~1.84 rad; inner groove: ~2.18 rad.
    let arm_t = ease_out_cubic(state.vinyl_tonearm_t.clamp(0.0, 1.0));
    let target_groove_ang = 1.84 + song_prog * 0.34;
    let arm_ang = 1.48 + (target_groove_ang - 1.48) * arm_t;
    let arm_len = disc_r * 1.18;
    let bend_pt = Pos2::new(
        pivot.x + arm_ang.cos() * (arm_len * 0.72),
        pivot.y + arm_ang.sin() * (arm_len * 0.72),
    );
    let head_ang = arm_ang + 0.24;
    let tip_pt = Pos2::new(
        bend_pt.x + head_ang.cos() * (arm_len * 0.28),
        bend_pt.y + head_ang.sin() * (arm_len * 0.28),
    );
    let counter_pt = Pos2::new(
        pivot.x - arm_ang.cos() * 34.0,
        pivot.y - arm_ang.sin() * 34.0,
    );

    // Pivot gimbal base
    painter.circle_filled(
        pivot + Vec2::new(0.0, 4.0),
        28.0,
        Color32::from_black_alpha(110),
    );
    painter.circle_filled(pivot, 26.0, Color32::from_rgb(0x2B, 0x30, 0x3A));
    painter.circle_stroke(
        pivot,
        26.0,
        Stroke::new(1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 55)),
    );
    // Counterweight + shadow + metallic tube
    painter.line_segment(
        [counter_pt, pivot],
        Stroke::new(9.0, Color32::from_rgb(0x46, 0x4C, 0x58)),
    );
    painter.line_segment(
        [pivot + Vec2::new(3.0, 6.0), bend_pt + Vec2::new(3.0, 6.0)],
        Stroke::new(6.0, Color32::from_black_alpha(80)),
    );
    painter.line_segment(
        [pivot, bend_pt],
        Stroke::new(5.5, Color32::from_rgb(0xC8, 0xCE, 0xD8)),
    );
    painter.line_segment(
        [bend_pt, tip_pt],
        Stroke::new(5.0, Color32::from_rgb(0xB4, 0xBA, 0xC6)),
    );
    // Headshell + stylus indicator LED
    let head_back = Pos2::new(
        tip_pt.x - head_ang.cos() * 22.0,
        tip_pt.y - head_ang.sin() * 22.0,
    );
    painter.line_segment(
        [head_back, tip_pt],
        Stroke::new(10.0, Color32::from_rgb(0x1E, 0x22, 0x28)),
    );
    painter.circle_filled(
        tip_pt,
        3.5,
        if state.is_playing {
            TV_FOCUS_GREEN
        } else {
            Color32::from_rgb(0xE8, 0x9A, 0x3C)
        },
    );
    painter.circle_filled(pivot, 11.0, Color32::from_rgb(0x9A, 0xA2, 0xB0));

    // 8. Right-column editorial track metadata & progress bar.
    let right_x = sheet_rect.left() + sheet_rect.width() * 0.61;
    let right_w = (sheet_rect.right() - right_x - 56.0).max(260.0);
    let info_y = sheet_rect.center().y - 118.0;

    let status_pill = Rect::from_min_size(Pos2::new(right_x, info_y), Vec2::new(196.0, 30.0));
    painter.rect_filled(
        status_pill,
        CornerRadius::same(15),
        Color32::from_rgba_unmultiplied(255, 255, 255, 18),
    );
    painter.text(
        status_pill.center(),
        Align2::CENTER_CENTER,
        if state.is_playing {
            "● 33⅓ RPM · ВИНИЛ"
        } else {
            "⏸ 33⅓ RPM · ПАУЗА"
        },
        theme::bold(12.5),
        if state.is_playing {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        },
    );

    let (raw_title, artist_str, album_str) = if let Some(np) = state.display_now_playing() {
        (np.title.as_str(), np.artist.as_str(), np.album.as_str())
    } else {
        (track.title, track.artist, track.album)
    };
    let title = clean_track_title(raw_title);
    painter.text(
        Pos2::new(right_x, info_y + 48.0),
        Align2::LEFT_TOP,
        truncate_chars(title, 26),
        theme::bold(34.0),
        palette.text,
    );
    painter.text(
        Pos2::new(right_x, info_y + 96.0),
        Align2::LEFT_TOP,
        truncate_chars(artist_str, 34),
        theme::semibold(20.0),
        palette.secondary,
    );
    if !album_str.is_empty() {
        painter.text(
            Pos2::new(right_x, info_y + 128.0),
            Align2::LEFT_TOP,
            truncate_chars(album_str, 38),
            theme::regular(15.0),
            Color32::from_rgba_unmultiplied(210, 218, 228, 175),
        );
    }

    // Minimal sleek progress bar
    let bar_y = info_y + 184.0;
    let bar_rect = Rect::from_min_size(Pos2::new(right_x, bar_y), Vec2::new(right_w, 5.0));
    painter.rect_filled(
        bar_rect,
        CornerRadius::same(3),
        Color32::from_rgba_unmultiplied(255, 255, 255, 36),
    );
    let fill_w = (right_w * song_prog).clamp(0.0, right_w);
    if fill_w > 1.0 {
        painter.rect_filled(
            Rect::from_min_size(bar_rect.min, Vec2::new(fill_w, 5.0)),
            CornerRadius::same(3),
            TV_FOCUS_GREEN,
        );
    }
    let pos_s = pos_ms / 1000;
    let dur_s = dur_ms / 1000;
    painter.text(
        Pos2::new(right_x, bar_y + 14.0),
        Align2::LEFT_TOP,
        format!("{:02}:{:02}", pos_s / 60, pos_s % 60),
        theme::medium(13.5),
        palette.secondary,
    );
    painter.text(
        Pos2::new(right_x + right_w, bar_y + 14.0),
        Align2::RIGHT_TOP,
        format!("{:02}:{:02}", dur_s / 60, dur_s % 60),
        theme::medium(13.5),
        palette.secondary,
    );

    // Bottom hint showing the user's currently bound Vinyl button!
    let vinyl_key = state.keymap.keys_label_ru(TvAction::ToggleVinylPlayer);
    painter.text(
        Pos2::new(right_x, sheet_rect.bottom() - 42.0),
        Align2::LEFT_BOTTOM,
        format!("OK — пауза  ·  ←/→ — перемотка  ·  [{vinyl_key}] / Назад — выход"),
        theme::regular(13.5),
        Color32::from_rgba_unmultiplied(210, 218, 228, 160),
    );
}
