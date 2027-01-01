use super::*;

pub(super) fn render_page_settings(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    rect: Rect,
) {
    ui.painter().text(
        rect.min,
        Align2::LEFT_TOP,
        "Настройки",
        theme::bold(26.0),
        palette.text,
    );

    let body_top = rect.top() + 46.0;
    let cat_w = 240.0;
    let categories = [
        "Воспроизведение",
        "Аудио",
        "Экран",
        "Аккаунт",
        "Хранилище",
        "О приложении",
        "Эквалайзер",
        "Режим сна",
        "Таймер трека",
        "Управление",
    ];
    for (idx, cat) in categories.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(rect.left(), body_top + idx as f32 * 44.0),
            Vec2::new(cat_w, 38.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(idx as u8);
        let active = state.settings_category == idx;
        ui.painter().rect_filled(
            r,
            CornerRadius::same(10),
            if focused {
                palette.surface_active
            } else if active {
                palette.surface
            } else {
                Color32::TRANSPARENT
            },
        );
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(10),
            focused,
            ("settings-cat", idx),
        );
        ui.painter().text(
            Pos2::new(r.left() + 16.0, r.center().y),
            Align2::LEFT_CENTER,
            *cat,
            theme::semibold(15.0),
            if active || focused {
                palette.text
            } else {
                palette.secondary
            },
        );
    }

    ui.painter().text(
        Pos2::new(rect.left() + 16.0, rect.bottom() - 16.0),
        Align2::LEFT_BOTTOM,
        concat!(
            "Сборка v",
            env!("SPOTIFAST_WEBOS_VERSION"),
            " (",
            env!("SPOTIFAST_WEBOS_GIT_SHA"),
            ")"
        ),
        theme::medium(13.0),
        palette.secondary,
    );

    let detail_rect = Rect::from_min_max(Pos2::new(rect.left() + cat_w + 24.0, body_top), rect.max);
    ui.painter()
        .rect_filled(detail_rect, CornerRadius::same(14), palette.surface);

    if state.settings_category == 0 {
        render_settings_playback_panel(
            ui,
            palette,
            state,
            detail_rect,
            !state.player_open && state.settings_playback_focused,
        );
        return;
    }
    if state.settings_category == 3 {
        render_account_auth_panel(ui, palette, state, detail_rect);
        return;
    }
    if state.settings_category == 6 {
        render_settings_eq_panel(ui, palette, state, detail_rect);
        return;
    }
    if state.settings_category == 7 {
        render_sleep_mode_panel(
            ui,
            palette,
            state,
            detail_rect,
            !state.player_open && state.settings_sleep_focused,
        );
        return;
    }
    if state.settings_category == 8 {
        render_scheduled_timer_panel(
            ui,
            palette,
            state,
            detail_rect,
            !state.player_open && state.settings_timer_focused,
        );
        return;
    }
    if state.settings_category == 9 {
        render_keymap_settings_panel(
            ui,
            palette,
            state,
            detail_rect,
            !state.player_open && state.keymap_ui.focused,
        );
        return;
    }

    let rows: Vec<(&str, Cow<'_, str>)> = match state.settings_category {
        1 => vec![
            ("Формат вывода", Cow::Borrowed("48 кГц, 16-бит стерео")),
            ("Ресемплинг", Cow::Borrowed("Polyphase + Kaiser sinc")),
            ("Gapless", Cow::Borrowed("Включён (librespot preload)")),
        ],
        2 => {
            let ppp = ui.ctx().pixels_per_point();
            let sz = ui.ctx().content_rect().size() * ppp;
            vec![
                (
                    "Разрешение",
                    Cow::Owned(format!("{} × {}", sz.x.round() as u32, sz.y.round() as u32)),
                ),
                ("Тема", Cow::Borrowed("Тёмная")),
            ]
        }
        4 => {
            let dirs = crate::platform::webos::paths::discover();
            let audio_sz =
                crate::platform::webos::storage_cache::format_bytes(state.live.audio_cache_bytes);
            let art_sz =
                crate::platform::webos::storage_cache::format_bytes(state.live.art_cache_bytes);
            let quota_str = format!(
                "{} МБ",
                crate::platform::webos::storage_cache::WEBOS_DEFAULT_AUDIO_CACHE_MB
            );
            vec![
                ("Аудиокэш (занято / лимит)", Cow::Owned(audio_sz)),
                ("Лимит аудиокэша", Cow::Owned(quota_str)),
                (
                    "Путь аудиокэша",
                    Cow::Owned(dirs.audio_cache_dir().display().to_string()),
                ),
                ("Кэш обложек", Cow::Owned(art_sz)),
                (
                    "Путь обложек",
                    Cow::Owned(dirs.art_cache_dir().display().to_string()),
                ),
            ]
        }
        5 => vec![
            (
                "Приложение",
                Cow::Borrowed(concat!("Spotifast ", env!("CARGO_PKG_VERSION"))),
            ),
            (
                "Версия сборки",
                Cow::Borrowed(concat!(
                    "v",
                    env!("SPOTIFAST_WEBOS_VERSION"),
                    " (",
                    env!("SPOTIFAST_WEBOS_GIT_SHA"),
                    ")"
                )),
            ),
            ("Платформа", Cow::Borrowed("LG webOS 3.5")),
            (
                "Релиз на GitHub",
                Cow::Borrowed(
                    state
                        .live
                        .update_status
                        .as_deref()
                        .unwrap_or("Проверка обновлений…"),
                ),
            ),
        ],
        _ => vec![(
            "Статус",
            Cow::Borrowed(if state.is_playing {
                "Воспроизведение"
            } else {
                "Пауза"
            }),
        )],
    };

    for (idx, (k, v)) in rows.iter().enumerate() {
        let row_rect = Rect::from_min_size(
            Pos2::new(
                detail_rect.left() + 20.0,
                detail_rect.top() + 20.0 + idx as f32 * 68.0,
            ),
            Vec2::new(detail_rect.width() - 40.0, 56.0),
        );
        ui.painter()
            .rect_filled(row_rect, CornerRadius::same(10), palette.panel);
        ui.painter().text(
            Pos2::new(row_rect.left() + 18.0, row_rect.center().y),
            Align2::LEFT_CENTER,
            *k,
            theme::semibold(15.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(row_rect.right() - 18.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            v.as_ref(),
            theme::medium(14.5),
            palette.secondary,
        );
    }
}

pub(super) fn render_scheduled_timer_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
    panel_focused: bool,
) {
    let inner = rect.shrink2(Vec2::new(26.0, 22.0));
    let (_, _, _, nh, nm, ns) = local_wall_clock();
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Трек по таймеру",
        theme::bold(21.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(inner.right(), inner.top() + 4.0),
        Align2::RIGHT_TOP,
        format!("Сейчас: {nh:02}:{nm:02}:{ns:02}"),
        theme::semibold(14.5),
        palette.secondary,
    );
    ui.painter().text(
        Pos2::new(inner.left(), inner.top() + 30.0),
        Align2::LEFT_TOP,
        "Выбранная песня автоматически запустится в заданное время (например, ровно в 00:00).",
        theme::regular(13.5),
        palette.secondary,
    );

    let track_desc = if state.scheduled_timer.has_track() {
        format!(
            "{} — {}",
            truncate_chars(&state.scheduled_timer.track_title, 26),
            truncate_chars(&state.scheduled_timer.track_artist, 20),
        )
    } else {
        "Не выбран (OK — взять текущий трек)".to_string()
    };

    let status_val = if state.scheduled_timer.enabled {
        format!(
            "Включён · через {}",
            state.scheduled_timer.countdown_label()
        )
    } else {
        "Выключен".to_string()
    };

    let rows: [(&str, String, &str); 5] = [
        ("Статус таймера", status_val, "OK — вкл/выкл"),
        ("Выбранный трек", track_desc, "OK — текущий трек"),
        (
            "Час запуска",
            format!("◄  {:02}  ►", state.scheduled_timer.hour % 24),
            "←/→ изменить · OK = 00",
        ),
        (
            "Минута запуска",
            format!("◄  {:02}  ►", state.scheduled_timer.minute % 60),
            "←/→ изменить · OK = 00",
        ),
        (
            "Быстрый пресет",
            "Новый год — ровно в 00:00".to_string(),
            "OK — зарядить на 00:00",
        ),
    ];

    let list_top = inner.top() + 64.0;
    for (idx, (label, val, hint)) in rows.iter().enumerate() {
        let row_rect = Rect::from_min_size(
            Pos2::new(inner.left(), list_top + idx as f32 * 64.0),
            Vec2::new(inner.width(), 54.0),
        );
        let focused = panel_focused && state.timer_focus_idx == idx;
        ui.painter().rect_filled(
            row_rect,
            CornerRadius::same(11),
            if focused {
                palette.surface_active
            } else {
                palette.panel
            },
        );
        paint_focus_ring(
            ui.painter(),
            row_rect,
            CornerRadius::same(11),
            focused,
            ("settings-timer-row", idx),
        );
        ui.painter().text(
            Pos2::new(row_rect.left() + 16.0, row_rect.top() + 15.0),
            Align2::LEFT_CENTER,
            *label,
            theme::semibold(15.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(row_rect.left() + 16.0, row_rect.bottom() - 14.0),
            Align2::LEFT_CENTER,
            *hint,
            theme::regular(12.0),
            palette.secondary,
        );
        ui.painter().text(
            Pos2::new(row_rect.right() - 16.0, row_rect.center().y),
            Align2::RIGHT_CENTER,
            val.as_str(),
            theme::bold(15.0),
            if idx == 0 && state.scheduled_timer.enabled {
                TV_FOCUS_GREEN
            } else if idx == 4 {
                Color32::from_rgb(0xFF, 0xD2, 0x5A)
            } else {
                palette.text
            },
        );
    }
}

pub(super) fn render_keymap_settings_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
    panel_focused: bool,
) {
    let inner = rect.shrink2(Vec2::new(24.0, 18.0));
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Настраиваемое управление пультом",
        theme::bold(20.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(inner.left(), inner.top() + 28.0),
        Align2::LEFT_TOP,
        "OK — добавить кнопку (можно несколько на одно действие) · → «Очистить» — сбросить действие",
        theme::regular(13.0),
        palette.secondary,
    );

    // Row 0: Reset all bindings to default preset.
    let reset_rect = Rect::from_min_size(
        Pos2::new(inner.left(), inner.top() + 54.0),
        Vec2::new(320.0, 38.0),
    );
    let reset_focused = panel_focused && state.keymap_ui.focus_idx == 0;
    ui.painter().rect_filled(
        reset_rect,
        CornerRadius::same(10),
        if reset_focused {
            palette.surface_active
        } else {
            palette.panel
        },
    );
    paint_focus_ring(
        ui.painter(),
        reset_rect,
        CornerRadius::same(10),
        reset_focused,
        "keymap-reset-btn",
    );
    ui.painter().text(
        reset_rect.center(),
        Align2::CENTER_CENTER,
        "Сбросить все кнопки по умолчанию",
        theme::semibold(14.0),
        palette.text,
    );

    // Scrollable list of all 34 bindable actions.
    let list_top = reset_rect.bottom() + 12.0;
    const VISIBLE_ROWS: usize = 8;
    let row_h = 42.0_f32;
    let row_gap = 6.0_f32;
    let clear_w = 96.0_f32;
    let total_actions = TvAction::ALL_BINDABLE.len();
    let start = state.keymap_ui.scroll.min(total_actions.saturating_sub(1));

    for vis_i in 0..VISIBLE_ROWS {
        let act_idx = start + vis_i;
        let Some(&action) = TvAction::ALL_BINDABLE.get(act_idx) else {
            break;
        };
        let y = list_top + vis_i as f32 * (row_h + row_gap);
        if y + row_h > inner.bottom() + 2.0 {
            break;
        }
        let main_rect = Rect::from_min_size(
            Pos2::new(inner.left(), y),
            Vec2::new(inner.width() - clear_w - 10.0, row_h),
        );
        let clear_rect = Rect::from_min_size(
            Pos2::new(main_rect.right() + 10.0, y),
            Vec2::new(clear_w, row_h),
        );
        let row_selected = panel_focused && state.keymap_ui.focus_idx == act_idx + 1;
        let main_focused = row_selected && state.keymap_ui.col == 0;
        let clear_focused = row_selected && state.keymap_ui.col == 1;

        ui.painter().rect_filled(
            main_rect,
            CornerRadius::same(9),
            if main_focused {
                palette.surface_active
            } else {
                palette.panel
            },
        );
        paint_focus_ring(
            ui.painter(),
            main_rect,
            CornerRadius::same(9),
            main_focused,
            ("keymap-row", act_idx),
        );
        ui.painter().text(
            Pos2::new(main_rect.left() + 14.0, main_rect.center().y),
            Align2::LEFT_CENTER,
            action.label_ru(),
            theme::semibold(14.0),
            if action == TvAction::ToggleVinylPlayer || action == TvAction::ScheduleCurrentTrack {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
        let keys_str = state.keymap.keys_label_ru(action);
        let has_keys = !state.keymap.keys_for(action).is_empty();
        ui.painter().text(
            Pos2::new(main_rect.right() - 14.0, main_rect.center().y),
            Align2::RIGHT_CENTER,
            truncate_chars(&keys_str, 26),
            theme::medium(13.5),
            if has_keys {
                palette.text
            } else {
                palette.secondary
            },
        );

        ui.painter().rect_filled(
            clear_rect,
            CornerRadius::same(9),
            if clear_focused {
                Color32::from_rgb(0x7A, 0x26, 0x2A)
            } else {
                palette.panel
            },
        );
        paint_focus_ring(
            ui.painter(),
            clear_rect,
            CornerRadius::same(9),
            clear_focused,
            ("keymap-clear", act_idx),
        );
        ui.painter().text(
            clear_rect.center(),
            Align2::CENTER_CENTER,
            "Очистить",
            theme::medium(13.0),
            if clear_focused {
                Color32::WHITE
            } else {
                palette.secondary
            },
        );
    }

    // Subtle scroll counter at bottom-right.
    ui.painter().text(
        Pos2::new(inner.right(), inner.bottom()),
        Align2::RIGHT_BOTTOM,
        format!(
            "{} / {}",
            state.keymap_ui.focus_idx.min(total_actions),
            total_actions
        ),
        theme::regular(12.5),
        palette.secondary,
    );
}

pub(super) fn render_account_auth_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &mut TvUiState,
    detail_rect: Rect,
) {
    let inner = detail_rect.shrink(20.0);
    let gap = 20.0;
    let qr_card_w = (inner.width() * 0.42).clamp(250.0, 320.0);
    let left_rect = Rect::from_min_max(
        inner.min,
        Pos2::new(
            (inner.right() - qr_card_w - gap).max(inner.left() + 200.0),
            inner.bottom(),
        ),
    );
    let right_rect = Rect::from_min_max(Pos2::new(left_rect.right() + gap, inner.top()), inner.max);

    // Left card: Live Web API & Playback status, plan badge, and D-pad Sign Out / Cancel button.
    ui.painter()
        .rect_filled(left_rect, CornerRadius::same(12), palette.panel);
    let lp = left_rect.shrink(18.0);

    ui.painter().text(
        lp.min,
        Align2::LEFT_TOP,
        "Аккаунт Spotify",
        theme::bold(20.0),
        palette.text,
    );

    if let Some(plan_label) = state.auth_snapshot.plan_badge_ru() {
        let is_premium = plan_label == "Premium";
        let badge_bg = if is_premium {
            Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 42)
        } else {
            Color32::from_rgba_unmultiplied(0xF5, 0x9E, 0x0B, 42)
        };
        let badge_fg = if is_premium {
            TV_FOCUS_GREEN
        } else {
            Color32::from_rgb(0xFB, 0xBF, 0x24)
        };
        let badge_rect = Rect::from_min_size(
            Pos2::new(lp.right() - 88.0, lp.top() - 2.0),
            Vec2::new(88.0, 26.0),
        );
        ui.painter()
            .rect_filled(badge_rect, CornerRadius::same(13), badge_bg);
        ui.painter().text(
            badge_rect.center(),
            Align2::CENTER_CENTER,
            plan_label,
            theme::semibold(12.5),
            badge_fg,
        );
    }

    let account_line = match (
        state.auth_snapshot.display_name.as_deref(),
        state.auth_snapshot.account_id.as_deref(),
    ) {
        (Some(name), Some(id)) if !name.is_empty() && name != id => format!("{name} ({id})"),
        (_, Some(id)) => id.to_string(),
        _ => "Не подключён".to_string(),
    };
    ui.painter().text(
        Pos2::new(lp.left(), lp.top() + 34.0),
        Align2::LEFT_TOP,
        account_line,
        theme::regular(14.0),
        palette.secondary,
    );

    let status_rows = [
        (
            "Сессия библиотеки (Web API)",
            state.auth_snapshot.web_status_ru(),
            state.auth_snapshot.is_signed_in(),
        ),
        (
            "Локальное воспроизведение (Spotify Connect)",
            state.auth_snapshot.playback_status_ru(),
            matches!(
                state.auth_snapshot.playback_status.as_str(),
                "ready_to_connect" | "connected"
            ),
        ),
    ];

    for (idx, (title, status_text, ok)) in status_rows.iter().enumerate() {
        let row_rect = Rect::from_min_size(
            Pos2::new(lp.left(), lp.top() + 72.0 + idx as f32 * 76.0),
            Vec2::new(lp.width(), 64.0),
        );
        ui.painter()
            .rect_filled(row_rect, CornerRadius::same(10), palette.surface);
        ui.painter().text(
            Pos2::new(row_rect.left() + 14.0, row_rect.top() + 12.0),
            Align2::LEFT_TOP,
            *title,
            theme::semibold(13.5),
            palette.text,
        );
        let status_color = if *ok {
            TV_FOCUS_GREEN
        } else if *status_text == "Нужен Spotify Premium" {
            Color32::from_rgb(0xFB, 0xBF, 0x24)
        } else {
            palette.secondary
        };
        ui.painter().text(
            Pos2::new(row_rect.left() + 14.0, row_rect.top() + 36.0),
            Align2::LEFT_TOP,
            *status_text,
            theme::regular(13.0),
            status_color,
        );
    }

    if let Some(ref err) = state.auth_snapshot.error_message {
        let err_rect = Rect::from_min_size(
            Pos2::new(lp.left(), lp.top() + 228.0),
            Vec2::new(lp.width(), 54.0),
        );
        ui.painter().rect_filled(
            err_rect,
            CornerRadius::same(10),
            Color32::from_rgba_unmultiplied(0xEF, 0x44, 0x44, 28),
        );
        ui.painter().text(
            Pos2::new(err_rect.left() + 14.0, err_rect.center().y),
            Align2::LEFT_CENTER,
            err,
            theme::regular(12.5),
            Color32::from_rgb(0xFC, 0xA5, 0xA5),
        );
    }

    let action_label = if state.auth_snapshot.can_sign_out() {
        Some(("Выйти из аккаунта", TvAuthCommand::SignOut))
    } else if state.auth_snapshot.is_waiting_oauth() {
        Some(("Отменить вход", TvAuthCommand::CancelSignIn))
    } else {
        None
    };

    if let Some((label, cmd)) = action_label {
        let btn_rect = Rect::from_min_size(
            Pos2::new(lp.left(), lp.bottom() - 44.0),
            Vec2::new(220.0, 44.0),
        );
        let focused = !state.player_open && state.focus == TvFocusId::GridCard(10);
        ui.painter().rect_filled(
            btn_rect,
            CornerRadius::same(10),
            if focused {
                palette.surface_active
            } else {
                Color32::from_rgb(0x3A, 0x16, 0x19)
            },
        );
        paint_focus_ring(
            ui.painter(),
            btn_rect,
            CornerRadius::same(10),
            focused,
            "account-auth-btn",
        );
        ui.painter().text(
            btn_rect.center(),
            Align2::CENTER_CENTER,
            label,
            theme::semibold(14.0),
            Color32::from_rgb(0xFC, 0xA5, 0xA5),
        );
        let resp = ui.interact(
            btn_rect,
            ui.scope_id().with("tv_auth_action"),
            egui::Sense::click(),
        );
        if resp.clicked() {
            state.auth_action_pending = Some(cmd);
        }
    }

    // Right card: QR Code + LAN Companion URL + 3 simple Russian steps.
    ui.painter()
        .rect_filled(right_rect, CornerRadius::same(12), palette.panel);
    let rp = right_rect.shrink(16.0);

    let qr_side = (rp.width() - 16.0).clamp(136.0, 176.0);
    let qr_rect = Rect::from_center_size(
        Pos2::new(rp.center().x, rp.top() + qr_side * 0.5 + 4.0),
        Vec2::splat(qr_side),
    );
    if let Some(ref qr) = state.auth_qr {
        let key = state
            .auth_companion_url
            .as_deref()
            .unwrap_or("webos-auth-qr-default");
        let tex_id = match state.qr_tex.0.as_ref() {
            Some((cached_key, handle)) if cached_key == key => handle.id(),
            _ => {
                let quiet = 4usize;
                let dim = qr.width + quiet * 2;
                let mut pixels = vec![Color32::WHITE; dim * dim];
                for y in 0..qr.width {
                    for x in 0..qr.width {
                        if qr.modules[y * qr.width + x] {
                            pixels[(y + quiet) * dim + (x + quiet)] = Color32::BLACK;
                        }
                    }
                }
                let img = ColorImage::new([dim, dim], pixels);
                let handle =
                    ui.ctx()
                        .load_texture("webos-auth-qr", img, egui::TextureOptions::NEAREST);
                let id = handle.id();
                state.qr_tex.0 = Some((key.to_string(), handle));
                id
            }
        };
        ui.painter().image(
            tex_id,
            qr_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        ui.painter()
            .rect_filled(qr_rect, CornerRadius::same(8), palette.surface);
        ui.painter().text(
            qr_rect.center(),
            Align2::CENTER_CENTER,
            "QR недоступен",
            theme::regular(13.0),
            palette.secondary,
        );
    }

    let url_y = qr_rect.bottom() + 12.0;
    let short_url = state
        .auth_companion_url
        .as_deref()
        .unwrap_or("http://<TV-IP>:8788/");
    ui.painter().text(
        Pos2::new(rp.center().x, url_y),
        Align2::CENTER_TOP,
        short_url,
        theme::regular(11.0),
        TV_FOCUS_GREEN,
    );

    let steps = [
        "1. Отсканируйте QR-код телефоном",
        "2. Введите Client ID и войдите в Spotify",
        "3. Вставьте ссылку возврата — токены сохранятся на ТВ",
    ];
    for (idx, step) in steps.iter().enumerate() {
        ui.painter().text(
            Pos2::new(rp.left(), url_y + 26.0 + idx as f32 * 22.0),
            Align2::LEFT_TOP,
            *step,
            theme::regular(12.0),
            palette.secondary,
        );
    }
}

pub(super) fn render_settings_playback_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
    panel_focused: bool,
) {
    let inner = rect.shrink(24.0);
    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "Воспроизведение",
        theme::bold(22.0),
        palette.text,
    );
    ui.painter().text(
        Pos2::new(inner.left(), inner.top() + 30.0),
        Align2::LEFT_TOP,
        "Перемешивание, режим повтора и длительность кроссфейда между треками",
        theme::regular(13.5),
        palette.secondary,
    );

    let repeat_label = match state.repeat_mode {
        RepeatMode::Off => "Выкл",
        RepeatMode::Context => "Плейлист",
        RepeatMode::Track => "Один трек (1)",
    };
    let crossfade_label = if state.crossfade_ms == 0 {
        "Выкл".to_string()
    } else {
        format!("{} с", state.crossfade_ms / 1000)
    };
    let rows: [(&str, &str, String, bool); 5] = [
        (
            "Перемешивание",
            "Случайный порядок треков в очереди",
            if state.shuffle { "Вкл" } else { "Выкл" }.to_string(),
            state.shuffle,
        ),
        (
            "Повтор",
            "Выкл · Плейлист · Один трек",
            repeat_label.to_string(),
            state.repeat_mode != RepeatMode::Off,
        ),
        (
            "Плавный переход (кроссфейд)",
            "← / → или OK: Выкл, 1, 2, 3, 4, 6, 8, 10, 12 с",
            crossfade_label,
            state.crossfade_ms > 0,
        ),
        (
            "Кривая перехода",
            state.crossfade_curve.short_hint_ru(),
            state.crossfade_curve.label_ru().to_string(),
            state.crossfade_ms > 0,
        ),
        (
            "Умный пропуск тишины",
            "Убирает пустую тишину в конце и начале треков для бесшовного микса",
            if state.crossfade_smart_silence {
                "Вкл"
            } else {
                "Выкл"
            }
            .to_string(),
            state.crossfade_ms > 0 && state.crossfade_smart_silence,
        ),
    ];

    let row_top = inner.top() + 64.0;
    let row_h = 56.0;
    let row_gap = 9.0;
    for (idx, (title, sub, val, active)) in rows.iter().enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(inner.left(), row_top + idx as f32 * (row_h + row_gap)),
            Vec2::new(inner.width(), row_h),
        );
        let focused = panel_focused && state.playback_focus_idx == idx;
        ui.painter().rect_filled(
            r,
            CornerRadius::same(12),
            if focused {
                palette.surface_active
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 10)
            },
        );
        paint_focus_ring(
            ui.painter(),
            r,
            CornerRadius::same(12),
            focused,
            ("playback-row", idx),
        );
        ui.painter().text(
            Pos2::new(r.left() + 18.0, r.center().y - 9.0),
            Align2::LEFT_CENTER,
            *title,
            theme::semibold(15.0),
            palette.text,
        );
        ui.painter().text(
            Pos2::new(r.left() + 18.0, r.center().y + 10.0),
            Align2::LEFT_CENTER,
            *sub,
            theme::regular(11.5),
            palette.secondary,
        );
        let pill_w = 168.0;
        let pill_rect = Rect::from_min_size(
            Pos2::new(r.right() - pill_w - 16.0, r.center().y - 15.0),
            Vec2::new(pill_w, 30.0),
        );
        ui.painter().rect_filled(
            pill_rect,
            CornerRadius::same(16),
            if *active {
                Color32::from_rgba_unmultiplied(0x1D, 0xB9, 0x54, 42)
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 16)
            },
        );
        ui.painter().text(
            pill_rect.center(),
            Align2::CENTER_CENTER,
            val,
            theme::semibold(13.5),
            if *active {
                TV_FOCUS_GREEN
            } else {
                palette.text
            },
        );
    }

    ui.painter().text(
        Pos2::new(inner.left(), inner.bottom() - 4.0),
        Align2::LEFT_BOTTOM,
        if panel_focused {
            "↑↓ выбор · ←/→ или OK изменить · Назад к категориям"
        } else {
            "Нажмите OK или → для настройки воспроизведения"
        },
        theme::regular(12.5),
        palette.secondary,
    );
}

pub(super) fn render_settings_eq_panel(
    ui: &mut egui::Ui,
    palette: &Palette,
    state: &TvUiState,
    rect: Rect,
) {
    let focused_panel = !state.player_open && state.settings_eq_focused;
    ui.painter().rect_filled(
        rect,
        CornerRadius::same(16),
        Color32::from_rgba_unmultiplied(18, 22, 28, 210),
    );
    paint_focus_ring(
        ui.painter(),
        rect,
        CornerRadius::same(16),
        focused_panel,
        "eq-panel",
    );

    let inner = rect.shrink(20.0);
    let preset_name = crate::eq::PRESETS[state.eq_preset_idx % crate::eq::PRESETS.len()].name;
    let auto_cfg = state.auto_eq_config;
    let auto_on = auto_cfg.mode.is_enabled();
    let auto_tel = if auto_on {
        crate::platform::webos::auto_eq::get_auto_eq_telemetry()
    } else {
        crate::platform::webos::auto_eq::AutoEqTelemetry::default()
    };
    let auto_cyan = Color32::from_rgb(0x38, 0xD9, 0xA9);

    ui.painter().text(
        inner.min,
        Align2::LEFT_TOP,
        "10-полосный эквалайзер",
        theme::bold(20.0),
        palette.text,
    );
    let status_text = if auto_on {
        format!(
            "Авто-EQ: {} ({}%) · ←→ выбор · ↑↓ изменить",
            auto_tel.phase.label_ru(),
            auto_tel.progress_pct
        )
    } else if state.eq_settings.on {
        "Вкл · ←→ полоса · ↑↓ дБ".to_owned()
    } else {
        "Выкл · OK включить".to_owned()
    };
    ui.painter().text(
        Pos2::new(inner.right(), inner.top() + 4.0),
        Align2::RIGHT_TOP,
        status_text,
        theme::regular(12.0),
        if auto_on {
            auto_cyan
        } else if state.eq_settings.on {
            TV_FOCUS_GREEN
        } else {
            palette.secondary
        },
    );

    // Top control pills: Preset + Auto-EQ Mode + Target Curve + Strength
    let gap = 8.0;
    let avail_w = (inner.width() - gap * 3.0).max(400.0);
    let pill_widths = [
        avail_w * 0.27,
        avail_w * 0.27,
        avail_w * 0.29,
        avail_w * 0.17,
    ];
    let pill_labels = [
        format!("Пресет: {preset_name}"),
        format!("Авто-EQ: {}", auto_cfg.mode.label_ru()),
        format!("Профиль: {}", auto_cfg.target.label_ru()),
        format!("Сила: {}%", auto_cfg.strength_pct),
    ];
    let mut px = inner.left();
    for i in 0..4 {
        let p_rect = Rect::from_min_size(
            Pos2::new(px, inner.top() + 34.0),
            Vec2::new(pill_widths[i], 32.0),
        );
        px += pill_widths[i] + gap;
        let p_focused = focused_panel && state.eq_focus_idx == i;
        ui.painter().rect_filled(
            p_rect,
            CornerRadius::same(16),
            if p_focused {
                palette.surface_active
            } else {
                palette.surface
            },
        );
        paint_focus_ring(
            ui.painter(),
            p_rect,
            CornerRadius::same(16),
            p_focused,
            ("eq-ctrl", i),
        );
        let text_col = if i == 0 {
            TV_FOCUS_GREEN
        } else if auto_on {
            auto_cyan
        } else if p_focused {
            palette.text
        } else {
            palette.secondary
        };
        ui.painter().text(
            p_rect.center(),
            Align2::CENTER_CENTER,
            truncate_chars(&pill_labels[i], 24),
            theme::semibold(12.5),
            text_col,
        );
    }

    // 11 vertical sliders: Preamp + 10 frequency bands
    let bands_top = inner.top() + 82.0;
    let bands_bottom = inner.bottom() - 26.0;
    let track_h = (bands_bottom - bands_top).max(100.0);
    let col_w = inner.width() / 11.0;

    let labels = [
        "Pre", "60", "170", "310", "600", "1k", "3k", "6k", "12k", "14k", "16k",
    ];
    for (col, label) in labels.iter().enumerate() {
        let db = if col == 0 {
            state.eq_settings.preamp_db
        } else {
            state.eq_settings.bands_db[col - 1]
        };
        let auto_delta = if auto_on {
            if col == 0 {
                auto_tel.preamp_db
            } else {
                auto_tel.bands_db[col - 1]
            }
        } else {
            0.0
        };
        let eff_db = if auto_on {
            let base = if state.eq_settings.on { db } else { 0.0 };
            (base + auto_delta).clamp(-crate::eq::RANGE_DB, crate::eq::RANGE_DB)
        } else {
            db
        };
        let cx = inner.left() + col_w * (col as f32 + 0.5);
        let col_rect = Rect::from_min_size(
            Pos2::new(cx - col_w * 0.42, bands_top - 4.0),
            Vec2::new(col_w * 0.84, track_h + 28.0),
        );
        let is_sel = focused_panel && state.eq_focus_idx == col + 4;
        if is_sel {
            ui.painter().rect_filled(
                col_rect,
                CornerRadius::same(8),
                Color32::from_rgba_unmultiplied(255, 255, 255, 16),
            );
        }
        paint_focus_ring(
            ui.painter(),
            col_rect,
            CornerRadius::same(8),
            is_sel,
            ("eq-band", col),
        );

        let bar_rect = Rect::from_min_size(
            Pos2::new(cx - 4.0, bands_top + 16.0),
            Vec2::new(8.0, track_h - 24.0),
        );
        ui.painter().rect_filled(
            bar_rect,
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(255, 255, 255, 28),
        );

        let norm = ((db + crate::eq::RANGE_DB) / (2.0 * crate::eq::RANGE_DB)).clamp(0.0, 1.0);
        let knob_y = bar_rect.bottom() - bar_rect.height() * norm;
        let mid_y = bar_rect.center().y;
        let fill_top = knob_y.min(mid_y);
        let fill_bot = knob_y.max(mid_y);
        ui.painter().rect_filled(
            Rect::from_min_max(
                Pos2::new(bar_rect.left(), fill_top),
                Pos2::new(bar_rect.right(), fill_bot),
            ),
            CornerRadius::same(4),
            if state.eq_settings.on {
                TV_FOCUS_GREEN
            } else {
                palette.dim
            },
        );
        if auto_on && auto_delta.abs() > 0.05 {
            let eff_norm =
                ((eff_db + crate::eq::RANGE_DB) / (2.0 * crate::eq::RANGE_DB)).clamp(0.0, 1.0);
            let eff_y = bar_rect.bottom() - bar_rect.height() * eff_norm;
            let base_y = if state.eq_settings.on { knob_y } else { mid_y };
            ui.painter().rect_filled(
                Rect::from_min_max(
                    Pos2::new(bar_rect.left() - 1.5, eff_y.min(base_y)),
                    Pos2::new(bar_rect.right() + 1.5, eff_y.max(base_y)),
                ),
                CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(0x38, 0xD9, 0xA9, 175),
            );
            ui.painter()
                .circle_filled(Pos2::new(cx, eff_y), 4.5, auto_cyan);
        }
        ui.painter().circle_filled(
            Pos2::new(cx, knob_y),
            if is_sel { 8.0 } else { 6.0 },
            Color32::WHITE,
        );

        let disp_db = if auto_on { eff_db } else { db };
        ui.painter().text(
            Pos2::new(cx, bands_top + 2.0),
            Align2::CENTER_CENTER,
            format!("{disp_db:+.1}"),
            theme::regular(10.5),
            if is_sel {
                TV_FOCUS_GREEN
            } else {
                palette.secondary
            },
        );
        ui.painter().text(
            Pos2::new(cx, bands_bottom + 8.0),
            Align2::CENTER_CENTER,
            *label,
            theme::medium(11.0),
            if is_sel {
                palette.text
            } else {
                palette.secondary
            },
        );
    }
}
