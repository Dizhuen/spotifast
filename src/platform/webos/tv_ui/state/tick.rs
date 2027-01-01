use super::super::*;

impl TvUiState {
    pub fn tick(&mut self, dt_secs: f32) {
        let dt = dt_secs.clamp(0.0, 0.25);
        let diff = self.target_progress - self.player_sheet_progress;
        if diff.abs() <= 0.001 {
            self.player_sheet_progress = self.target_progress;
        } else {
            let step = dt / 0.26;
            if diff > 0.0 {
                self.player_sheet_progress =
                    (self.player_sheet_progress + step).min(self.target_progress);
            } else {
                self.player_sheet_progress =
                    (self.player_sheet_progress - step).max(self.target_progress);
            }
        }

        if !self.player_open || !self.lyrics_open {
            self.lyrics_animating = false;
        }
        if self.input_active_tail_secs > 0.0 {
            self.input_active_tail_secs = (self.input_active_tail_secs - dt).max(0.0);
        }

        // Tactile press-bounce pulse decay for interactive TV controls.
        if self.press_pulse > 0.0 {
            self.press_pulse = (self.press_pulse - dt * 5.5).max(0.0);
        }

        // Status toast OSD countdown.
        if let Some((_, ref mut rem)) = self.status_toast {
            *rem -= dt;
            if *rem <= 0.0 {
                self.status_toast = None;
            }
        }

        // Smooth 33 1/3 RPM turntable physics & articulated tonearm animation.
        if self.vinyl.open {
            let target_rpm = if self.is_playing { 1.0_f32 } else { 0.0_f32 };
            let rpm_rate = if self.is_playing { 3.2 } else { 2.2 };
            self.vinyl.rpm_factor +=
                (target_rpm - self.vinyl.rpm_factor) * (1.0 - (-dt * rpm_rate).exp());
            if (target_rpm - self.vinyl.rpm_factor).abs() < 0.002 {
                self.vinyl.rpm_factor = target_rpm;
            }
            const RAD_PER_SEC_33_RPM: f32 = std::f32::consts::TAU * (33.333_332 / 60.0);
            self.vinyl.angle_rad = (self.vinyl.angle_rad
                + dt * RAD_PER_SEC_33_RPM * self.vinyl.rpm_factor)
                .rem_euclid(std::f32::consts::TAU);
            let target_arm = if self.is_playing { 1.0_f32 } else { 0.0_f32 };
            self.vinyl.tonearm_t += (target_arm - self.vinyl.tonearm_t) * (1.0 - (-dt * 5.0).exp());
            if (target_arm - self.vinyl.tonearm_t).abs() < 0.002 {
                self.vinyl.tonearm_t = target_arm;
            }
        }

        // Scheduled track alarm check (every 0.5s, negligible CPU).
        self.timer_check_accum += dt;
        if self.timer_check_accum >= 0.5 {
            self.timer_check_accum = 0.0;
            if self.scheduled_timer.enabled && self.scheduled_timer.has_track() {
                let (yr, mo, dy, hr, mn, _) = local_wall_clock();
                let key = (yr, mo, dy, hr, mn);
                if hr == self.scheduled_timer.hour % 24
                    && mn == self.scheduled_timer.minute % 60
                    && self.scheduled_timer.last_fired_key != Some(key)
                {
                    self.scheduled_timer.last_fired_key = Some(key);
                    if self.sleep.screen_blanked {
                        self.sleep.screen_blanked = false;
                        crate::platform::webos::live_bridge::webos_turn_screen(true);
                    }
                    let uri = self.scheduled_timer.track_uri.clone();
                    let title = self.scheduled_timer.track_title.clone();
                    let artist = self.scheduled_timer.track_artist.clone();
                    let img = self.scheduled_timer.image_url.clone();
                    let item = LiveTrackItem {
                        uri: uri.clone(),
                        title: title.clone(),
                        artist: artist.clone(),
                        album: String::new(),
                        duration_ms: 0,
                        image_url: img,
                    };
                    self.is_playing = true;
                    if self.is_live_active() {
                        self.pending_live_commands.push(LiveCommand::PlayTracks {
                            uris: vec![uri],
                            tracks: Arc::new(vec![item.clone()]),
                            start_index: 0,
                            track: item,
                            is_liked_context: false,
                            context_uri: None,
                            shuffle: false,
                            pick_random_first: false,
                        });
                    }
                    self.show_toast(format!("⏰ Трек по таймеру: {title}"));
                }
            }
        }

        // Frame-rate-independent exponential smoothing for tracklist & queue scrolling.
        let scroll_alpha = 1.0 - (-dt * 16.0).exp();
        let target_track_scroll = self.track_scroll_offset as f32;
        if (target_track_scroll - self.track_scroll_visual).abs() <= 0.004
            || (target_track_scroll - self.track_scroll_visual).abs() > 12.0
        {
            self.track_scroll_visual = target_track_scroll;
        } else {
            self.track_scroll_visual +=
                (target_track_scroll - self.track_scroll_visual) * scroll_alpha;
        }
        let target_queue_scroll = self.queue_cursor as f32;
        if (target_queue_scroll - self.queue_scroll_visual).abs() <= 0.004
            || (target_queue_scroll - self.queue_scroll_visual).abs() > 12.0
        {
            self.queue_scroll_visual = target_queue_scroll;
        } else {
            self.queue_scroll_visual +=
                (target_queue_scroll - self.queue_scroll_visual) * scroll_alpha;
        }

        // Debounced timeline scrub commit & post-commit hold so rapid D-pad seeks
        // emit one single clean seek instead of replaying every 10-second hop.
        if self.seek_scrub_debounce_secs > 0.0 {
            self.seek_scrub_debounce_secs = (self.seek_scrub_debounce_secs - dt).max(0.0);
            if self.seek_scrub_debounce_secs <= 0.0 {
                self.commit_pending_seek();
            }
        } else if self.seek_commit_hold_secs > 0.0 {
            self.seek_commit_hold_secs = (self.seek_commit_hold_secs - dt).max(0.0);
            if self.seek_commit_hold_secs <= 0.0 {
                self.seek_scrub_target_ms = None;
            }
        }

        // Visualizer OSD timer decay.
        if self.visualizer_osd_secs > 0.0 {
            self.visualizer_osd_secs = (self.visualizer_osd_secs - dt).max(0.0);
        }

        // Fluid vertical scroll dampers for Home, Artist, Sidebar & Library.
        let page_scroll_alpha = 1.0 - (-dt * 16.0).exp();
        let home_diff = self.home_scroll_target_y - self.home_scroll_y;
        if home_diff.abs() <= 0.5 {
            self.home_scroll_y = self.home_scroll_target_y;
        } else {
            self.home_scroll_y += home_diff * page_scroll_alpha;
        }
        let artist_diff = self.artist.scroll_target_y - self.artist.scroll_y;
        if artist_diff.abs() <= 0.5 {
            self.artist.scroll_y = self.artist.scroll_target_y;
        } else {
            self.artist.scroll_y += artist_diff * page_scroll_alpha;
        }
        let damp_val = |cur: &mut f32, target: f32, rate: f32| {
            let d = target - *cur;
            if d.abs() <= 0.004 {
                *cur = target;
            } else {
                *cur += d * (1.0 - (-dt * rate).exp());
            }
        };
        damp_val(
            &mut self.sidebar_scroll_visual,
            self.sidebar_scroll as f32,
            18.0,
        );
        damp_val(
            &mut self.library_scroll_visual,
            self.library_scroll_row as f32,
            16.0,
        );
        damp_val(
            &mut self.artist.chip_visual,
            f32::from(self.artist.disc_filter),
            20.0,
        );
        let lib_chip_target = match self.library_chip {
            LibraryChip::Playlists => 0.0,
            LibraryChip::Albums => 1.0,
            LibraryChip::Artists => 2.0,
        };
        damp_val(&mut self.library_chip_visual, lib_chip_target, 20.0);
        damp_val(
            &mut self.queue_panel_visual,
            if self.queue_open { 1.0 } else { 0.0 },
            16.0,
        );
        damp_val(
            &mut self.sleep.panel_visual,
            if self.sleep.open { 1.0 } else { 0.0 },
            16.0,
        );
        damp_val(
            &mut self.lyrics_panel_visual,
            if self.lyrics_open { 1.0 } else { 0.0 },
            16.0,
        );
        damp_val(
            &mut self.search.kb_visual,
            if self.search.kb_open { 1.0 } else { 0.0 },
            18.0,
        );
        if self.page_trans_progress < 1.0 {
            self.page_trans_progress = (self.page_trans_progress + dt / 0.22).min(1.0);
        }
        tick_fluid_focus(dt);

        // Single-source-of-truth 60 FPS speaker-locked timeline + Up-Next droplet & outline update.
        let playing_now = self
            .live
            .now_playing
            .as_ref()
            .map(|np| np.is_playing)
            .unwrap_or(self.is_playing);
        let mut cf = self.speaker_clock.sample(dt, playing_now);
        if self.is_live_active() {
            cf.configured_ms = self.live.crossfade_ms;
            if !cf.speaker_locked {
                cf.duration_ms = self.live.crossfade_ms;
            }
        }
        self.step_timeline(dt, cf);

        // Track-to-track transition animation trigger & progress (0.0 -> 1.0 over 0.42s),
        // driven by `display_now_playing()` so player & lyrics animate at the exact 50/50 midpoint.
        if let Some(np) = self.display_now_playing().cloned() {
            let cur_uri = np.uri.as_deref();
            if cur_uri.is_some() && cur_uri != self.track_trans.last_uri.as_deref() {
                if self.track_trans.last_uri.is_some() {
                    self.track_trans.prev_title = self.track_trans.last_title.clone();
                    self.track_trans.prev_sub = self.track_trans.last_sub.clone();
                    self.track_trans.prev_cover_url = self.track_trans.last_cover_url.clone();
                    self.track_trans.progress = 0.0;
                }
                self.track_trans.last_uri = np.uri.clone();
                self.track_trans.last_title = np.title.clone();
                self.track_trans.last_sub = if np.album.is_empty() {
                    np.artist.clone()
                } else {
                    format!("{} · {}", np.artist, np.album)
                };
                self.track_trans.last_cover_url = np.image_url.clone();
            }
        }
        if self.track_trans.progress < 1.0 {
            self.track_trans.progress = (self.track_trans.progress + dt / 0.42).min(1.0);
        }
        let active_uri_owned = self.display_now_playing().and_then(|np| np.uri.clone());
        let up_next_candidate = if self.is_live_active() {
            self.up_next_live_ref().cloned()
        } else {
            self.up_next_track()
        };
        self.droplet.step(
            dt,
            active_uri_owned.as_deref(),
            up_next_candidate,
            playing_now,
            self.timeline.pos_ms(),
            self.timeline.duration_ms,
            cf,
        );

        // Smooth idle UI fade-out after 15 seconds of inactivity in the player / lyrics view.
        if self.player_open
            && !self.queue_open
            && !self.sleep.open
            && !self.visualizer_open
            && !self.sleep.screen_blanked
        {
            self.idle_secs = (self.idle_secs + dt).min(3600.0);
        } else {
            self.idle_secs = 0.0;
        }
        let idle_target = if self.should_idle_fade() { 1.0 } else { 0.0 };
        if (self.idle_fade - idle_target).abs() <= 0.001 {
            self.idle_fade = idle_target;
        } else if idle_target > self.idle_fade {
            self.idle_fade = (self.idle_fade + dt / 1.2).min(1.0);
        } else {
            self.idle_fade = (self.idle_fade - dt / 0.22).max(0.0);
        }

        // Live peak-limit preview countdown (4 seconds).
        if self.sleep.peak_preview_secs > 0.0 {
            self.sleep.peak_preview_secs = (self.sleep.peak_preview_secs - dt).max(0.0);
            if self.sleep.peak_preview_secs <= 0.0 {
                self.sync_sleep_peak_limiter();
            }
        }

        // Active sleep timer countdown: smooth 30-second audio fade-out, then pause
        // cleanly while KEEPING the screen completely dark (never waking the panel!).
        if self.sleep.active && self.sleep.settings.timer_minutes > 0 {
            const SLEEP_FADE_WINDOW_SECS: f32 = 30.0;
            self.sleep.remaining_secs = (self.sleep.remaining_secs - dt).max(0.0);
            if self.sleep.remaining_secs <= SLEEP_FADE_WINDOW_SECS {
                let t = (self.sleep.remaining_secs / SLEEP_FADE_WINDOW_SECS).clamp(0.0, 1.0);
                let fade = 0.5 - 0.5 * (t * std::f32::consts::PI).cos();
                self.sleep.fade_gain = fade;
                self.apply_output_gain();
            } else {
                self.sleep.fade_gain = 1.0;
                self.apply_output_gain();
            }
            if self.sleep.remaining_secs <= 0.0 {
                self.is_playing = false;
                if self.is_live_active() {
                    self.pending_live_commands.push(LiveCommand::Pause);
                }
                self.sleep.active = false;
                self.sleep.remaining_secs = 0.0;
                self.sync_sleep_peak_limiter();
                // Keep the display pitch black (or hardware-blanked) until the user wakes it.
                let was_blanked = self.sleep.screen_blanked;
                self.sleep.screen_blanked = true;
                if self.sleep.settings.power_off_tv {
                    crate::platform::webos::live_bridge::webos_power_off_tv();
                } else if !was_blanked {
                    crate::platform::webos::live_bridge::webos_turn_screen(false);
                }
            }
        }
    }
}
