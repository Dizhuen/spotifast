use super::*;

pub(super) fn render_track_context_menu_overlay(
    ui: &egui::Ui,
    palette: &theme::Palette,
    state: &TvUiState,
    screen: Rect,
) {
    let Some(ref menu) = state.track_menu else {
        return;
    };
    egui::Area::new(egui::Id::unique("tv_track_context_menu_area"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen.min)
        .interactable(false)
        .show(ui.ctx(), |area_ui| {
            area_ui.set_min_size(screen.size());
            let fg = area_ui.painter().clone();
            render_track_context_menu_inner(area_ui, &fg, palette, state, menu, screen);
        });
}

pub(super) fn render_track_context_menu_inner(
    ui: &egui::Ui,
    fg: &egui::Painter,
    palette: &theme::Palette,
    state: &TvUiState,
    menu: &TrackMenuState,
    screen: Rect,
) {
    fg.rect_filled(screen, 0.0, Color32::from_black_alpha(205));

    let paint_qr_grid = |painter: &egui::Painter, qr: &QrMatrix, rect: Rect| {
        crate::platform::webos::tv_auth::paint_qr_code(painter, rect, qr);
    };

    match menu.submodal {
        TrackMenuSubmodal::ShareQr { ref url, ref qr } => {
            let card = Rect::from_center_size(screen.center(), Vec2::new(560.0, 420.0));
            fg.rect_filled(
                card,
                CornerRadius::same(18),
                Color32::from_rgb(0x16, 0x19, 0x20),
            );
            fg.rect_stroke(
                card,
                CornerRadius::same(18),
                Stroke::new(1.5, TV_FOCUS_GREEN),
                egui::StrokeKind::Inside,
            );
            fg.text(
                Pos2::new(card.center().x, card.top() + 34.0),
                Align2::CENTER_CENTER,
                "Поделиться треком",
                theme::bold(22.0),
                palette.text,
            );
            fg.text(
                Pos2::new(card.center().x, card.top() + 62.0),
                Align2::CENTER_CENTER,
                truncate_chars(&format!("{} — {}", menu.track.title, menu.track.artist), 44),
                theme::regular(14.5),
                palette.secondary,
            );
            if let Some(qr_m) = qr {
                let qr_rect = Rect::from_center_size(
                    Pos2::new(card.center().x, card.center().y + 10.0),
                    Vec2::splat(210.0),
                );
                paint_qr_grid(fg, qr_m, qr_rect);
            }
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 56.0),
                Align2::CENTER_CENTER,
                truncate_chars(url, 56),
                theme::medium(13.0),
                TV_FOCUS_GREEN,
            );
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 26.0),
                Align2::CENTER_CENTER,
                "Наведите камеру телефона • Назад / OK — закрыть",
                theme::regular(13.0),
                palette.secondary,
            );
            return;
        }
        TrackMenuSubmodal::SpotifyCode {
            ref uri,
            ref url,
            ref qr,
        } => {
            let card = Rect::from_center_size(screen.center(), Vec2::new(620.0, 440.0));
            fg.rect_filled(
                card,
                CornerRadius::same(18),
                Color32::from_rgb(0x12, 0x15, 0x1B),
            );
            fg.rect_stroke(
                card,
                CornerRadius::same(18),
                Stroke::new(1.5, TV_FOCUS_GREEN),
                egui::StrokeKind::Inside,
            );
            fg.text(
                Pos2::new(card.center().x, card.top() + 34.0),
                Align2::CENTER_CENTER,
                "Код Spotify",
                theme::bold(22.0),
                palette.text,
            );
            fg.text(
                Pos2::new(card.center().x, card.top() + 60.0),
                Align2::CENTER_CENTER,
                truncate_chars(&format!("{} — {}", menu.track.title, menu.track.artist), 48),
                theme::regular(14.0),
                palette.secondary,
            );
            // Stylized Spotify Code waveform badge + scannable QR side-by-side
            let bar_box = Rect::from_min_size(
                Pos2::new(card.left() + 34.0, card.top() + 96.0),
                Vec2::new(320.0, 120.0),
            );
            fg.rect_filled(bar_box, CornerRadius::same(12), TV_FOCUS_GREEN);
            fg.circle_filled(
                Pos2::new(bar_box.left() + 36.0, bar_box.center().y),
                20.0,
                Color32::BLACK,
            );
            let mut h: u64 = 0xcbf2_9ce4_8422_2325;
            for b in uri.bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0000_0100_0000_01b3);
            }
            for i in 0..23u32 {
                let v = ((h >> ((i * 5) % 56)) ^ u64::from(i * 17)) & 0x07;
                let bar_h = 16.0 + (v as f32) * 8.0;
                let bx = bar_box.left() + 72.0 + i as f32 * 10.0;
                let br = Rect::from_center_size(
                    Pos2::new(bx, bar_box.center().y),
                    Vec2::new(5.0, bar_h),
                );
                fg.rect_filled(br, CornerRadius::same(3), Color32::BLACK);
            }
            if let Some(qr_m) = qr {
                let qr_rect = Rect::from_min_size(
                    Pos2::new(card.right() - 210.0, card.top() + 92.0),
                    Vec2::splat(176.0),
                );
                paint_qr_grid(fg, qr_m, qr_rect);
            }
            fg.text(
                Pos2::new(card.left() + 34.0, card.top() + 244.0),
                Align2::LEFT_CENTER,
                format!("URI: {}", truncate_chars(uri, 42)),
                theme::medium(13.5),
                palette.text,
            );
            fg.text(
                Pos2::new(card.left() + 34.0, card.top() + 272.0),
                Align2::LEFT_CENTER,
                truncate_chars(url, 56),
                theme::regular(12.5),
                palette.secondary,
            );
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 28.0),
                Align2::CENTER_CENTER,
                "Отсканируйте QR-код на телефоне • Назад / OK — закрыть",
                theme::regular(13.0),
                palette.secondary,
            );
            return;
        }
        TrackMenuSubmodal::PlaylistPicker { cursor, scroll } => {
            let card = Rect::from_center_size(screen.center(), Vec2::new(580.0, 470.0));
            fg.rect_filled(
                card,
                CornerRadius::same(18),
                Color32::from_rgb(0x16, 0x19, 0x20),
            );
            fg.rect_stroke(
                card,
                CornerRadius::same(18),
                Stroke::new(1.5, TV_FOCUS_GREEN),
                egui::StrokeKind::Inside,
            );
            fg.text(
                Pos2::new(card.left() + 28.0, card.top() + 32.0),
                Align2::LEFT_CENTER,
                "Добавить в плейлист",
                theme::bold(21.0),
                palette.text,
            );
            fg.text(
                Pos2::new(card.left() + 28.0, card.top() + 58.0),
                Align2::LEFT_CENTER,
                truncate_chars(&menu.track.title, 44),
                theme::regular(14.0),
                palette.secondary,
            );
            let row_h = 46.0;
            let list_top = card.top() + 82.0;
            for vis in 0..7usize {
                let idx = scroll + vis;
                let Some(pl) = state.live.playlists.get(idx) else {
                    break;
                };
                let row = Rect::from_min_size(
                    Pos2::new(card.left() + 20.0, list_top + vis as f32 * row_h),
                    Vec2::new(card.width() - 40.0, row_h - 4.0),
                );
                let sel = idx == cursor;
                if sel {
                    fg.rect_filled(
                        row,
                        CornerRadius::same(10),
                        Color32::from_rgb(0x22, 0x2B, 0x26),
                    );
                }
                paint_focus_ring(fg, row, CornerRadius::same(10), sel, ("track-menu-pl", idx));
                fg.text(
                    Pos2::new(row.left() + 16.0, row.center().y),
                    Align2::LEFT_CENTER,
                    truncate_chars(&pl.title, 38),
                    if sel {
                        theme::semibold(16.0)
                    } else {
                        theme::regular(15.5)
                    },
                    if sel { Color32::WHITE } else { palette.text },
                );
            }
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 24.0),
                Align2::CENTER_CENTER,
                "▲ ▼ Выбор  •  OK — добавить  •  Назад — отмена",
                theme::regular(13.0),
                palette.secondary,
            );
            return;
        }
        TrackMenuSubmodal::TrackInfo => {
            let card = Rect::from_center_size(screen.center(), Vec2::new(600.0, 360.0));
            fg.rect_filled(
                card,
                CornerRadius::same(18),
                Color32::from_rgb(0x16, 0x19, 0x20),
            );
            fg.rect_stroke(
                card,
                CornerRadius::same(18),
                Stroke::new(1.5, TV_FOCUS_GREEN),
                egui::StrokeKind::Inside,
            );
            fg.text(
                Pos2::new(card.left() + 28.0, card.top() + 34.0),
                Align2::LEFT_CENTER,
                "Сведения о треке",
                theme::bold(22.0),
                palette.text,
            );
            let dur_s = menu.track.duration_ms / 1000;
            let liked_str = if state.live.liked_uris.contains(&menu.track.uri) {
                "В «Любимых треках»"
            } else {
                "Нет в избранном"
            };
            let rows = [
                ("Название", menu.track.title.as_str()),
                ("Исполнитель", menu.track.artist.as_str()),
                (
                    "Альбом",
                    if menu.track.album.is_empty() {
                        "—"
                    } else {
                        menu.track.album.as_str()
                    },
                ),
                ("Статус", liked_str),
                ("URI", menu.track.uri.as_str()),
            ];
            let mut y = card.top() + 82.0;
            for (k, v) in rows {
                fg.text(
                    Pos2::new(card.left() + 28.0, y),
                    Align2::LEFT_CENTER,
                    format!("{k}:"),
                    theme::semibold(14.5),
                    palette.secondary,
                );
                fg.text(
                    Pos2::new(card.left() + 168.0, y),
                    Align2::LEFT_CENTER,
                    truncate_chars(v, 42),
                    theme::regular(15.0),
                    palette.text,
                );
                y += 38.0;
            }
            fg.text(
                Pos2::new(card.left() + 28.0, y),
                Align2::LEFT_CENTER,
                "Длительность:",
                theme::semibold(14.5),
                palette.secondary,
            );
            fg.text(
                Pos2::new(card.left() + 168.0, y),
                Align2::LEFT_CENTER,
                format!("{}:{:02}", dur_s / 60, dur_s % 60),
                theme::regular(15.0),
                palette.text,
            );
            fg.text(
                Pos2::new(card.center().x, card.bottom() - 26.0),
                Align2::CENTER_CENTER,
                "Назад / OK — закрыть",
                theme::regular(13.0),
                palette.secondary,
            );
            return;
        }
        TrackMenuSubmodal::None => {}
    }

    // Main Spotify-style Track Context Menu sheet
    let item_count = menu.items.len();
    let row_h = 42.0;
    let card_h = (116.0 + item_count as f32 * row_h + 34.0).min(screen.height() - 40.0);
    let card = Rect::from_center_size(screen.center(), Vec2::new(560.0, card_h));
    fg.rect_filled(
        card,
        CornerRadius::same(18),
        Color32::from_rgb(0x14, 0x17, 0x1E),
    );
    fg.rect_stroke(
        card,
        CornerRadius::same(18),
        Stroke::new(1.5, Color32::from_rgb(0x2E, 0x35, 0x42)),
        egui::StrokeKind::Inside,
    );

    // Header: Track title + artist / album
    fg.text(
        Pos2::new(card.left() + 26.0, card.top() + 30.0),
        Align2::LEFT_CENTER,
        truncate_chars(&menu.track.title, 38),
        theme::bold(20.0),
        palette.text,
    );
    let sub = if menu.track.album.is_empty() {
        menu.track.artist.clone()
    } else {
        format!("{} • {}", menu.track.artist, menu.track.album)
    };
    fg.text(
        Pos2::new(card.left() + 26.0, card.top() + 56.0),
        Align2::LEFT_CENTER,
        truncate_chars(&sub, 48),
        theme::regular(14.0),
        palette.secondary,
    );
    fg.line_segment(
        [
            Pos2::new(card.left() + 20.0, card.top() + 78.0),
            Pos2::new(card.right() - 20.0, card.top() + 78.0),
        ],
        Stroke::new(1.0, Color32::from_rgb(0x28, 0x2E, 0x3A)),
    );

    let list_top = card.top() + 88.0;
    for (idx, item) in menu.items.iter().enumerate() {
        let row = Rect::from_min_size(
            Pos2::new(card.left() + 18.0, list_top + idx as f32 * row_h),
            Vec2::new(card.width() - 36.0, row_h - 4.0),
        );
        let sel = idx == menu.selected;
        if sel {
            fg.rect_filled(
                row,
                CornerRadius::same(10),
                Color32::from_rgb(0x1E, 0x2A, 0x24),
            );
        }
        paint_focus_ring(
            fg,
            row,
            CornerRadius::same(10),
            sel,
            ("track-menu-item", idx),
        );
        let fg_col = if sel { Color32::WHITE } else { palette.text };
        let icon_rect = Rect::from_center_size(
            Pos2::new(row.left() + 22.0, row.center().y),
            Vec2::splat(17.0),
        );
        theme::paint_icon(
            ui,
            item.icon(),
            icon_rect,
            16.0,
            if sel {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );
        fg.text(
            Pos2::new(row.left() + 46.0, row.center().y),
            Align2::LEFT_CENTER,
            item.label_ru(),
            if sel {
                theme::semibold(15.5)
            } else {
                theme::regular(15.0)
            },
            fg_col,
        );
    }

    fg.text(
        Pos2::new(card.center().x, card.bottom() - 18.0),
        Align2::CENTER_CENTER,
        "▲ ▼ Навигация  •  OK — выбрать  •  Назад — закрыть",
        theme::regular(12.5),
        palette.secondary,
    );
}
