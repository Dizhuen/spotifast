use super::super::*;

impl TvUiState {
    pub(in crate::platform::webos::tv_ui) fn handle_timer_panel_action(
        &mut self,
        action: TvAction,
    ) -> bool {
        const ROWS: usize = 5;
        match action {
            TvAction::Up => {
                if self.timer_focus_idx > 0 {
                    self.timer_focus_idx -= 1;
                }
                true
            }
            TvAction::Down => {
                if self.timer_focus_idx + 1 < ROWS {
                    self.timer_focus_idx += 1;
                }
                true
            }
            TvAction::Left => match self.timer_focus_idx {
                2 => {
                    self.scheduled_timer.hour = (self.scheduled_timer.hour + 23) % 24;
                    self.scheduled_timer.last_fired_key = None;
                    self.save_scheduled_timer();
                    true
                }
                3 => {
                    self.scheduled_timer.minute = (self.scheduled_timer.minute + 59) % 60;
                    self.scheduled_timer.last_fired_key = None;
                    self.save_scheduled_timer();
                    true
                }
                _ => false,
            },
            TvAction::Right => match self.timer_focus_idx {
                2 => {
                    self.scheduled_timer.hour = (self.scheduled_timer.hour + 1) % 24;
                    self.scheduled_timer.last_fired_key = None;
                    self.save_scheduled_timer();
                    true
                }
                3 => {
                    self.scheduled_timer.minute = (self.scheduled_timer.minute + 1) % 60;
                    self.scheduled_timer.last_fired_key = None;
                    self.save_scheduled_timer();
                    true
                }
                _ => true,
            },
            TvAction::Select => {
                match self.timer_focus_idx {
                    0 => {
                        if !self.scheduled_timer.has_track() {
                            self.assign_current_track_to_timer();
                        }
                        self.scheduled_timer.enabled = !self.scheduled_timer.enabled;
                        self.scheduled_timer.last_fired_key = None;
                        self.save_scheduled_timer();
                        let state_str = if self.scheduled_timer.enabled {
                            format!("⏰ Таймер включён на {}", self.scheduled_timer.time_label())
                        } else {
                            "Таймер трека выключен".to_string()
                        };
                        self.show_toast(state_str);
                    }
                    1 => {
                        self.assign_current_track_to_timer();
                    }
                    2 => {
                        self.scheduled_timer.hour = 0;
                        self.scheduled_timer.last_fired_key = None;
                        self.save_scheduled_timer();
                    }
                    3 => {
                        self.scheduled_timer.minute = 0;
                        self.scheduled_timer.last_fired_key = None;
                        self.save_scheduled_timer();
                    }
                    4 => {
                        if !self.scheduled_timer.has_track() {
                            self.assign_current_track_to_timer();
                        }
                        self.scheduled_timer.hour = 0;
                        self.scheduled_timer.minute = 0;
                        self.scheduled_timer.enabled = true;
                        self.scheduled_timer.last_fired_key = None;
                        self.save_scheduled_timer();
                        self.show_toast("🎄 Таймер заряжен на 00:00 (Новый год!)");
                    }
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }

    pub(in crate::platform::webos::tv_ui) fn handle_keymap_panel_action(
        &mut self,
        action: TvAction,
    ) -> bool {
        // Row 0 = "Сбросить по умолчанию", rows 1..=ALL_BINDABLE.len() = actions.
        let total_rows = TvAction::ALL_BINDABLE.len() + 1;
        const VISIBLE_ROWS: usize = 8;
        match action {
            TvAction::Up => {
                if self.keymap_ui.focus_idx > 0 {
                    self.keymap_ui.focus_idx -= 1;
                    if self.keymap_ui.focus_idx > 0
                        && self.keymap_ui.focus_idx - 1 < self.keymap_ui.scroll
                    {
                        self.keymap_ui.scroll = self.keymap_ui.focus_idx - 1;
                    } else if self.keymap_ui.focus_idx == 0 {
                        self.keymap_ui.scroll = 0;
                    }
                }
                true
            }
            TvAction::Down => {
                if self.keymap_ui.focus_idx + 1 < total_rows {
                    self.keymap_ui.focus_idx += 1;
                    if self.keymap_ui.focus_idx > 0 {
                        let act_idx = self.keymap_ui.focus_idx - 1;
                        if act_idx >= self.keymap_ui.scroll + VISIBLE_ROWS {
                            self.keymap_ui.scroll = act_idx + 1 - VISIBLE_ROWS;
                        }
                    }
                }
                true
            }
            TvAction::Left => {
                if self.keymap_ui.col > 0 {
                    self.keymap_ui.col = 0;
                    true
                } else {
                    false
                }
            }
            TvAction::Right => {
                if self.keymap_ui.focus_idx > 0 && self.keymap_ui.col == 0 {
                    self.keymap_ui.col = 1;
                }
                true
            }
            TvAction::Select => {
                if self.keymap_ui.focus_idx == 0 {
                    self.keymap.reset_defaults();
                    self.save_keymap();
                    self.show_toast("✓ Управление сброшено по умолчанию");
                } else if let Some(&target_action) =
                    TvAction::ALL_BINDABLE.get(self.keymap_ui.focus_idx - 1)
                {
                    if self.keymap_ui.col == 1 {
                        self.keymap.clear_action(target_action);
                        self.save_keymap();
                        self.show_toast(format!(
                            "Очищены кнопки для «{}»",
                            target_action.label_ru()
                        ));
                    } else {
                        self.keymap_ui.capture_action = Some(target_action);
                    }
                }
                true
            }
            _ => false,
        }
    }

    pub(in crate::platform::webos::tv_ui) fn handle_sleep_panel_action(
        &mut self,
        action: TvAction,
    ) -> bool {
        const TIMER_PRESETS: [u32; 6] = [0, 15, 30, 45, 60, 90];
        match action {
            TvAction::Up => {
                self.sleep.focus_idx = self.sleep.focus_idx.saturating_sub(1);
                true
            }
            TvAction::Down => {
                if self.sleep.focus_idx < 5 {
                    self.sleep.focus_idx += 1;
                    true
                } else {
                    false
                }
            }
            TvAction::Left => match self.sleep.focus_idx {
                1 => {
                    let cur = TIMER_PRESETS
                        .iter()
                        .position(|&m| m == self.sleep.settings.timer_minutes)
                        .unwrap_or(2);
                    self.sleep.settings.timer_minutes =
                        TIMER_PRESETS[(cur + TIMER_PRESETS.len() - 1) % TIMER_PRESETS.len()];
                    if self.sleep.active {
                        self.sleep.remaining_secs =
                            (self.sleep.settings.timer_minutes as f32) * 60.0;
                    }
                    self.persist_and_sync_sleep();
                    true
                }
                4 => {
                    self.sleep.settings.peak_limit_pct =
                        self.sleep.settings.peak_limit_pct.saturating_sub(5).max(10);
                    self.persist_and_sync_sleep();
                    true
                }
                _ => false,
            },
            TvAction::Right => match self.sleep.focus_idx {
                1 => {
                    let cur = TIMER_PRESETS
                        .iter()
                        .position(|&m| m == self.sleep.settings.timer_minutes)
                        .unwrap_or(2);
                    self.sleep.settings.timer_minutes =
                        TIMER_PRESETS[(cur + 1) % TIMER_PRESETS.len()];
                    if self.sleep.active {
                        self.sleep.remaining_secs =
                            (self.sleep.settings.timer_minutes as f32) * 60.0;
                    }
                    self.persist_and_sync_sleep();
                    true
                }
                4 => {
                    self.sleep.settings.peak_limit_pct =
                        (self.sleep.settings.peak_limit_pct + 5).min(100);
                    self.persist_and_sync_sleep();
                    true
                }
                _ => true,
            },
            TvAction::Select => {
                match self.sleep.focus_idx {
                    0 => {
                        if self.sleep.active {
                            self.stop_sleep_mode();
                        } else {
                            self.start_sleep_mode();
                        }
                    }
                    1 => {
                        let cur = TIMER_PRESETS
                            .iter()
                            .position(|&m| m == self.sleep.settings.timer_minutes)
                            .unwrap_or(2);
                        self.sleep.settings.timer_minutes =
                            TIMER_PRESETS[(cur + 1) % TIMER_PRESETS.len()];
                        if self.sleep.active {
                            self.sleep.remaining_secs =
                                (self.sleep.settings.timer_minutes as f32) * 60.0;
                        }
                        self.persist_and_sync_sleep();
                    }
                    2 => {
                        self.sleep.settings.screen_off = !self.sleep.settings.screen_off;
                        self.persist_and_sync_sleep();
                    }
                    3 => {
                        self.sleep.settings.power_off_tv = !self.sleep.settings.power_off_tv;
                        self.persist_and_sync_sleep();
                    }
                    4 => {
                        self.sleep.settings.peak_limit_on = !self.sleep.settings.peak_limit_on;
                        self.persist_and_sync_sleep();
                    }
                    _ => {
                        // Row 5: live 4-second preview of the configured peak ceiling
                        self.sleep.peak_preview_secs = 4.0;
                        self.sync_sleep_peak_limiter();
                    }
                }
                true
            }
            _ => false,
        }
    }

    pub(in crate::platform::webos::tv_ui) fn handle_playback_panel_action(
        &mut self,
        action: TvAction,
    ) -> bool {
        const CROSSFADE_PRESETS_MS: [u32; 9] =
            [0, 1_000, 2_000, 3_000, 4_000, 6_000, 8_000, 10_000, 12_000];
        match action {
            TvAction::Up => {
                self.playback_focus_idx = self.playback_focus_idx.saturating_sub(1);
                true
            }
            TvAction::Down => {
                if self.playback_focus_idx < 4 {
                    self.playback_focus_idx += 1;
                }
                true
            }
            TvAction::Left => match self.playback_focus_idx {
                2 => {
                    let cur = CROSSFADE_PRESETS_MS
                        .iter()
                        .position(|&ms| ms >= self.crossfade_ms)
                        .unwrap_or(CROSSFADE_PRESETS_MS.len() - 1);
                    if cur > 0 {
                        self.crossfade_ms = CROSSFADE_PRESETS_MS[cur - 1];
                        self.pending_crossfade_ms_sync = Some(self.crossfade_ms);
                        crate::platform::webos::audio::set_crossfade_ms(self.crossfade_ms);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeMs(self.crossfade_ms));
                        }
                        return true;
                    }
                    false
                }
                3 => {
                    if self.crossfade_curve != super::audio::CrossfadeCurve::EqualPower {
                        self.crossfade_curve = self.crossfade_curve.prev();
                        self.pending_crossfade_curve_sync = Some(self.crossfade_curve);
                        crate::platform::webos::audio::set_crossfade_curve(self.crossfade_curve);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeCurve(self.crossfade_curve));
                        }
                        return true;
                    }
                    false
                }
                _ => false,
            },
            TvAction::Right | TvAction::Select => {
                match self.playback_focus_idx {
                    0 => {
                        self.shuffle = !self.shuffle;
                        self.pending_shuffle_sync = Some(self.shuffle);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetShuffle(self.shuffle));
                        }
                    }
                    1 => {
                        self.repeat_mode = self.repeat_mode.next();
                        self.pending_repeat_sync = Some(self.repeat_mode);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetRepeat(self.repeat_mode));
                        }
                    }
                    2 => {
                        let cur = CROSSFADE_PRESETS_MS
                            .iter()
                            .position(|&ms| ms >= self.crossfade_ms)
                            .unwrap_or(0);
                        let next = if matches!(action, TvAction::Select) {
                            (cur + 1) % CROSSFADE_PRESETS_MS.len()
                        } else {
                            (cur + 1).min(CROSSFADE_PRESETS_MS.len() - 1)
                        };
                        self.crossfade_ms = CROSSFADE_PRESETS_MS[next];
                        self.pending_crossfade_ms_sync = Some(self.crossfade_ms);
                        crate::platform::webos::audio::set_crossfade_ms(self.crossfade_ms);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeMs(self.crossfade_ms));
                        }
                    }
                    3 => {
                        self.crossfade_curve = self.crossfade_curve.next();
                        self.pending_crossfade_curve_sync = Some(self.crossfade_curve);
                        crate::platform::webos::audio::set_crossfade_curve(self.crossfade_curve);
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeCurve(self.crossfade_curve));
                        }
                    }
                    _ => {
                        self.crossfade_smart_silence = !self.crossfade_smart_silence;
                        self.pending_crossfade_silence_sync = Some(self.crossfade_smart_silence);
                        crate::platform::webos::audio::set_crossfade_smart_silence(
                            self.crossfade_smart_silence,
                        );
                        if self.is_live_active() {
                            self.pending_live_commands
                                .push(LiveCommand::SetCrossfadeSmartSilence(
                                    self.crossfade_smart_silence,
                                ));
                        }
                    }
                }
                true
            }
            _ => true,
        }
    }
}
