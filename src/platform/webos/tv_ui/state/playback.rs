use super::super::*;

impl TvUiState {
    /// Frees all GPU texture handles held by the TV UI (e.g. on GL context loss or suspend).
    pub fn clear_gpu_textures(&mut self) {
        self.covers.textures.clear();
        self.covers.requested.clear();
        self.covers.requested_hq.clear();
        self.covers.last_used.clear();
        self.visualizer_tex.0 = None;
        self.qr_tex.0 = None;
        self.lyrics_galley_cache = LyricsGalleyCache::default();
    }

    /// Evicts least-recently-used album art textures when `live_covers` exceeds `max_entries`.
    pub fn evict_lru_covers(&mut self, max_entries: usize) {
        self.evict_covers_for_vram_budget(6, max_entries);
    }

    /// Byte-weighted LRU cover eviction for Mali-400 VRAM pressure (`tex_report.over_budget`),
    /// computing actual `[w, h] * 4` RGBA8 texture bytes and evicting oldest covers until
    /// total cover VRAM is under `target_bytes` (preserving at least 2 active covers).
    pub fn evict_covers_until_under_bytes(&mut self, target_bytes: usize) {
        let mut total_bytes: usize = self
            .covers
            .textures
            .values()
            .map(|h| {
                let [w, hh] = h.resolution();
                w.saturating_mul(hh).saturating_mul(4)
            })
            .sum();
        if total_bytes <= target_bytes {
            return;
        }
        let mut entries: Vec<(String, u64, usize)> = self
            .covers
            .textures
            .iter()
            .map(|(k, h)| {
                let [w, hh] = h.resolution();
                let bytes = w.saturating_mul(hh).saturating_mul(4);
                (
                    k.clone(),
                    self.covers.last_used.get(k).copied().unwrap_or(0),
                    bytes,
                )
            })
            .collect();
        entries.sort_unstable_by_key(|(_, tick, _)| *tick);
        for (url, _, bytes) in entries {
            if total_bytes <= target_bytes || self.covers.textures.len() <= 2 {
                break;
            }
            self.covers.textures.remove(&url);
            self.covers.last_used.remove(&url);
            self.covers.requested.remove(&url);
            self.covers.requested_hq.remove(&url);
            total_bytes = total_bytes.saturating_sub(bytes);
        }
    }

    /// Dual-tier VRAM-safe LRU cover eviction for Mali-400 (48 MiB VRAM ceiling):
    /// - Caps high-resolution (`> 256px`, e.g. `640×640` = 1.64 MiB) covers at `max_hq`
    ///   (max ~9.8 MiB VRAM while keeping full 640×640 quality for current/prev/next tracks).
    /// - Caps total cached covers (thumbnails + HQ) at `max_total`.
    pub fn evict_covers_for_vram_budget(&mut self, max_hq: usize, max_total: usize) {
        const HQ_SIDE_THRESHOLD: usize = 256;
        // 1. Cap HQ (>256px) textures separately so 640×640 covers never exhaust Mali-400 VRAM.
        let mut hq_entries: Vec<(String, u64)> = self
            .covers
            .textures
            .iter()
            .filter(|(_, h)| {
                let [w, hh] = h.resolution();
                w.max(hh) > HQ_SIDE_THRESHOLD
            })
            .map(|(k, _)| {
                (
                    k.clone(),
                    self.covers.last_used.get(k).copied().unwrap_or(0),
                )
            })
            .collect();
        if hq_entries.len() > max_hq {
            hq_entries.sort_unstable_by_key(|(_, tick)| *tick);
            let to_remove = hq_entries.len().saturating_sub(max_hq);
            for (url, _) in hq_entries.into_iter().take(to_remove) {
                self.covers.textures.remove(&url);
                self.covers.last_used.remove(&url);
                self.covers.requested.remove(&url);
                self.covers.requested_hq.remove(&url);
            }
        }
        // 2. Cap total cover entries (thumbnails + HQ).
        if self.covers.textures.len() <= max_total {
            return;
        }
        let mut entries: Vec<(String, u64)> = self
            .covers
            .textures
            .keys()
            .map(|k| {
                (
                    k.clone(),
                    self.covers.last_used.get(k).copied().unwrap_or(0),
                )
            })
            .collect();
        entries.sort_unstable_by_key(|(_, tick)| *tick);
        let to_remove = self.covers.textures.len().saturating_sub(max_total);
        for (url, _) in entries.into_iter().take(to_remove) {
            self.covers.textures.remove(&url);
            self.covers.last_used.remove(&url);
            self.covers.requested.remove(&url);
            self.covers.requested_hq.remove(&url);
        }
    }

    pub(in crate::platform::webos::tv_ui) fn sync_sleep_peak_limiter(&self) {
        let active = self.sleep.peak_preview_secs > 0.0
            || (self.sleep.active && self.sleep.settings.peak_limit_on);
        crate::platform::webos::audio::set_sleep_peak_cap(
            active,
            self.sleep.settings.peak_ceiling_linear(),
        );
    }

    pub fn note_user_activity(&mut self) {
        self.idle_secs = 0.0;
    }

    /// Syncs persisted playback preferences (shuffle, repeat mode, crossfade duration)
    /// from the live bridge snapshot once available.
    pub fn sync_playback_prefs_from_live(&mut self) {
        if !self.is_live_active() && self.live.crossfade_ms == 0 {
            return;
        }
        if !self.playback_prefs_synced {
            self.shuffle = self.live.shuffle;
            self.repeat_mode = self.live.repeat_mode;
            self.crossfade_ms = self.live.crossfade_ms;
            self.crossfade_curve = self.live.crossfade_curve;
            self.crossfade_smart_silence = self.live.crossfade_smart_silence;
            self.playback_prefs_synced = true;
            return;
        }
        if let Some(pending) = self.pending_shuffle_sync {
            if self.live.shuffle == pending {
                self.pending_shuffle_sync = None;
            }
        } else {
            self.shuffle = self.live.shuffle;
        }
        if let Some(pending) = self.pending_repeat_sync {
            if self.live.repeat_mode == pending {
                self.pending_repeat_sync = None;
            }
        } else {
            self.repeat_mode = self.live.repeat_mode;
        }
        if let Some(pending) = self.pending_crossfade_ms_sync {
            if self.live.crossfade_ms == pending {
                self.pending_crossfade_ms_sync = None;
            }
        } else {
            self.crossfade_ms = self.live.crossfade_ms;
        }
        if let Some(pending) = self.pending_crossfade_curve_sync {
            if self.live.crossfade_curve == pending {
                self.pending_crossfade_curve_sync = None;
            }
        } else {
            self.crossfade_curve = self.live.crossfade_curve;
        }
        if let Some(pending) = self.pending_crossfade_silence_sync {
            if self.live.crossfade_smart_silence == pending {
                self.pending_crossfade_silence_sync = None;
            }
        } else {
            self.crossfade_smart_silence = self.live.crossfade_smart_silence;
        }
    }

    pub(in crate::platform::webos::tv_ui) fn up_next_live_ref(&self) -> Option<&LiveTrackItem> {
        if self.repeat_mode == RepeatMode::Track || !self.is_live_active() {
            return None;
        }
        let total = self.live.queue_tracks.len();
        if total <= 1 {
            return None;
        }
        let cur_idx = self
            .display_now_playing()
            .and_then(|np| np.uri.as_deref())
            .and_then(|u| self.live.queue_tracks.iter().position(|t| t.uri == u))
            .unwrap_or_else(|| self.live.queue_index.min(total - 1));
        if cur_idx + 1 < total {
            self.live.queue_tracks.get(cur_idx + 1)
        } else if self.repeat_mode == RepeatMode::Context {
            self.live.queue_tracks.first()
        } else {
            None
        }
    }

    /// Returns the track that will play immediately after the current track, respecting
    /// the canonical queue order and 3-state repeat mode.
    #[must_use]
    pub fn up_next_track(&self) -> Option<LiveTrackItem> {
        if self.repeat_mode == RepeatMode::Track {
            return None;
        }
        if self.is_live_active() {
            let total = self.live.queue_tracks.len();
            if total <= 1 {
                return None;
            }
            let hinted_idx = self.live.queue_index.min(total - 1);
            let cur_idx = if let Some(cur_u) = self
                .live
                .now_playing
                .as_ref()
                .and_then(|np| np.uri.as_deref())
            {
                if self
                    .live
                    .queue_tracks
                    .get(hinted_idx)
                    .is_some_and(|t| t.uri == cur_u)
                {
                    hinted_idx
                } else {
                    self.live
                        .queue_tracks
                        .iter()
                        .position(|t| t.uri == cur_u)
                        .unwrap_or(hinted_idx)
                }
            } else {
                hinted_idx
            };
            let next_idx = if cur_idx + 1 < total {
                Some(cur_idx + 1)
            } else if self.repeat_mode == RepeatMode::Context {
                Some(0)
            } else {
                None
            }?;
            self.live.queue_tracks.get(next_idx).cloned()
        } else {
            let total = SAMPLE_TRACKS.len();
            let cur = self.current_track_idx % total;
            let next_idx = if cur + 1 < total {
                Some(cur + 1)
            } else if self.repeat_mode == RepeatMode::Context {
                Some(0)
            } else {
                None
            }?;
            let tr = &SAMPLE_TRACKS[next_idx];
            Some(LiveTrackItem {
                uri: format!("sample:track:{next_idx}"),
                title: tr.title.to_string(),
                artist: tr.artist.to_string(),
                album: tr.album.to_string(),
                duration_ms: tr.duration_secs * 1000,
                image_url: None,
            })
        }
    }

    pub(in crate::platform::webos::tv_ui) fn scrub_seek_by(&mut self, delta_ms: i64) {
        const SEEK_SCRUB_DEBOUNCE_SECS: f32 = 0.26;
        let dur_ms = self
            .live
            .now_playing
            .as_ref()
            .map(|n| n.duration_ms.max(1_000))
            .unwrap_or_else(|| self.current_track().duration_secs.max(1) * 1_000);
        let cur_ms = self.seek_scrub_target_ms.unwrap_or_else(|| {
            if self.is_live_active() {
                self.timeline.pos_ms().max(
                    self.live
                        .now_playing
                        .as_ref()
                        .map(|n| n.position_ms)
                        .unwrap_or(0),
                )
            } else {
                self.progress_secs.saturating_mul(1_000)
            }
        });
        let target_ms = (cur_ms as i64 + delta_ms).clamp(0, dur_ms as i64) as u32;
        let uri = self.live.now_playing.as_ref().and_then(|n| n.uri.clone());
        self.seek_scrub_target_ms = Some(target_ms);
        self.seek_scrub_debounce_secs = SEEK_SCRUB_DEBOUNCE_SECS;
        self.seek_commit_hold_secs = 0.0;
        self.progress_secs = target_ms / 1_000;
        self.timeline.set_scrub_preview(target_ms, dur_ms, uri);
    }

    pub(in crate::platform::webos::tv_ui) fn commit_pending_seek(&mut self) {
        const SEEK_COMMIT_HOLD_SECS: f32 = 1.80;
        if let Some(target_ms) = self.seek_scrub_target_ms {
            let dur_ms = self
                .live
                .now_playing
                .as_ref()
                .map(|n| n.duration_ms.max(1_000))
                .unwrap_or_else(|| self.current_track().duration_secs.max(1) * 1_000);
            let uri = self.live.now_playing.as_ref().and_then(|n| n.uri.clone());
            self.seek_scrub_debounce_secs = 0.0;
            self.seek_commit_hold_secs = SEEK_COMMIT_HOLD_SECS;
            self.progress_secs = target_ms / 1_000;
            self.timeline.set_scrub_preview(target_ms, dur_ms, uri);
            if self.is_live_active() {
                self.pending_live_commands
                    .push(LiveCommand::SeekToMs(target_ms));
            }
        }
    }

    /// Sets timeline position directly for deterministic benchmark/screenshot capture.
    pub fn set_bench_playback_pos_ms(&mut self, pos_ms: u32) {
        let dur_ms = self
            .live
            .now_playing
            .as_ref()
            .map(|n| n.duration_ms.max(1_000))
            .unwrap_or(self.timeline.duration_ms.max(1_000));
        self.timeline.duration_ms = dur_ms;
        self.timeline.in_trim_ms = 0;
        self.timeline.out_trim_ms = 0;
        self.timeline.effective_duration_ms = dur_ms;
        self.timeline.midpoint_hold = None;
        self.timeline.engine_pos_ms = f64::from(pos_ms.min(dur_ms));
        self.timeline.display_pos_ms = self.timeline.engine_pos_ms;
        self.timeline.visual_frac =
            (self.timeline.display_pos_ms as f32 / dur_ms as f32).clamp(0.0, 1.0);
        self.timeline.initialized = true;
    }

    /// Outgoing half-crossfade duration (`cf_ms / 2`) trimmed from the current track's
    /// SeekBar end when crossfade will actually apply to the next track.
    pub(in crate::platform::webos::tv_ui) fn active_crossfade_out_trim_ms(
        &self,
        raw_dur_ms: u32,
        cf_ms: u32,
    ) -> u32 {
        if cf_ms == 0 {
            return 0;
        }
        let uri_opt = self
            .live
            .now_playing
            .as_ref()
            .and_then(|np| np.uri.as_deref());
        if uri_opt
            .is_some_and(|u| u.starts_with("spotify:episode:") || u.starts_with("spotify:ad:"))
        {
            return 0;
        }
        if raw_dur_ms <= cf_ms + crate::platform::webos::audio::effective_cushion_ms(cf_ms) + 1_000
        {
            return 0;
        }
        let has_next = self.repeat_mode != RepeatMode::Off
            || self.up_next_live_ref().is_some()
            || (!self.is_live_active() && self.up_next_track().is_some());
        if has_next { cf_ms / 2 } else { 0 }
    }

    pub(in crate::platform::webos::tv_ui) fn step_timeline(
        &mut self,
        dt: f32,
        cf: crate::platform::webos::audio::CrossfadeTelemetry,
    ) {
        let fallback_dur_ms = self.current_track().duration_secs.max(1) * 1_000;
        let fallback_pos_ms = self
            .progress_secs
            .saturating_mul(1_000)
            .min(fallback_dur_ms);
        let raw_dur_ms = self
            .live
            .now_playing
            .as_ref()
            .map(|n| n.duration_ms.max(1_000))
            .unwrap_or(fallback_dur_ms);
        let cf_for_trim = if cf.duration_ms > 0 {
            cf.duration_ms
        } else {
            cf.configured_ms
        };
        let out_trim_ms = self.active_crossfade_out_trim_ms(raw_dur_ms, cf_for_trim);
        let clear_scrub = self.timeline.step(
            dt,
            self.live.now_playing.as_ref(),
            fallback_pos_ms,
            fallback_dur_ms,
            self.seek_scrub_target_ms,
            self.seek_scrub_debounce_secs,
            cf,
            out_trim_ms,
            self.repeat_mode == RepeatMode::Track,
        );
        if clear_scrub {
            self.seek_scrub_target_ms = None;
            self.seek_scrub_debounce_secs = 0.0;
            self.seek_commit_hold_secs = 0.0;
        }
    }

    /// 60fps smooth millisecond playback position for timeline unit tests.
    #[cfg(test)]
    pub(in crate::platform::webos::tv_ui) fn interpolated_player_pos_ms(
        &mut self,
        now_time: f64,
    ) -> (u32, u32) {
        let dt = match self.timeline.last_eval_time {
            Some(prev) => (now_time - prev).clamp(0.0, 10.0) as f32,
            None => 0.0,
        };
        self.timeline.last_eval_time = Some(now_time);
        let mut cf = crate::platform::webos::audio::crossfade_telemetry();
        cf.configured_ms = 0;
        cf.duration_ms = 0;
        self.step_timeline(dt, cf);
        (self.timeline.pos_ms(), self.timeline.duration_ms)
    }

    pub(in crate::platform::webos::tv_ui) fn apply_output_gain(&self) {
        let gain = if self.muted {
            0.0
        } else {
            self.sleep.fade_gain
        };
        crate::platform::webos::audio::set_sleep_fade_gain(gain);
    }

    pub fn start_sleep_mode(&mut self) {
        if self.visualizer_open {
            self.set_visualizer_open(false);
        }
        self.sleep.active = true;
        self.sleep.remaining_secs = (self.sleep.settings.timer_minutes as f32) * 60.0;
        self.sleep.fade_gain = 1.0;
        self.apply_output_gain();
        self.sync_sleep_peak_limiter();
        if self.sleep.settings.screen_off {
            self.sleep.screen_blanked = true;
            crate::platform::webos::live_bridge::webos_turn_screen(false);
        }
    }

    pub fn stop_sleep_mode(&mut self) {
        let was_blanked = self.sleep.screen_blanked;
        self.sleep.active = false;
        self.sleep.screen_blanked = false;
        self.sleep.remaining_secs = 0.0;
        self.sleep.fade_gain = 1.0;
        self.apply_output_gain();
        self.sync_sleep_peak_limiter();
        if was_blanked {
            crate::platform::webos::live_bridge::webos_turn_screen(true);
        }
    }

    pub(in crate::platform::webos::tv_ui) fn current_playback_pos_ms(&self) -> u32 {
        self.live
            .now_playing
            .as_ref()
            .map(|n| n.position_ms)
            .unwrap_or_else(|| self.progress_secs.saturating_mul(1000))
    }

    pub(in crate::platform::webos::tv_ui) fn current_lyrics_active_line(&self) -> usize {
        let max_idx = self.live.lyrics.lines.len().saturating_sub(1);
        if self.live.lyrics.synced {
            if let Some(Some(shown)) = self.lyrics_line_shown {
                return shown.min(max_idx);
            }
            let pos_ms = self.current_playback_pos_ms();
            return self
                .live
                .lyrics
                .active_line(pos_ms)
                .unwrap_or(self.lyrics_scroll)
                .min(max_idx);
        }
        if let Some(ref np) = self.live.now_playing
            && np.duration_ms > 0
            && !self.live.lyrics.lines.is_empty()
        {
            let frac = (f64::from(self.current_playback_pos_ms()) / f64::from(np.duration_ms))
                .clamp(0.0, 1.0);
            let idx = (frac * self.live.lyrics.lines.len() as f64).floor() as usize;
            return idx.min(max_idx);
        }
        self.lyrics_scroll.min(max_idx)
    }

    #[must_use]
    pub fn is_animating(&self) -> bool {
        let sheet_moving = (self.player_sheet_progress - self.target_progress).abs() > 0.001;
        let idle_target = if self.should_idle_fade() { 1.0 } else { 0.0 };
        let idle_moving = (self.idle_fade - idle_target).abs() > 0.001;
        let track_scroll_moving =
            (self.track_scroll_visual - self.track_scroll_offset as f32).abs() > 0.004;
        let queue_scroll_moving =
            (self.queue_scroll_visual - self.queue_cursor as f32).abs() > 0.004;
        let track_trans_moving = self.track_trans.progress < 0.999;
        let page_scroll_moving = (self.home_scroll_y - self.home_scroll_target_y).abs() > 0.5
            || (self.artist.scroll_y - self.artist.scroll_target_y).abs() > 0.5
            || (self.sidebar_scroll_visual - self.sidebar_scroll as f32).abs() > 0.004
            || (self.library_scroll_visual - self.library_scroll_row as f32).abs() > 0.004;
        let chip_target = match self.library_chip {
            LibraryChip::Playlists => 0.0,
            LibraryChip::Albums => 1.0,
            LibraryChip::Artists => 2.0,
        };
        let fluid_ui_moving = self.page_trans_progress < 0.999
            || (self.artist.chip_visual - f32::from(self.artist.disc_filter)).abs() > 0.004
            || (self.library_chip_visual - chip_target).abs() > 0.004
            || (self.queue_panel_visual - if self.queue_open { 1.0 } else { 0.0 }).abs() > 0.004
            || (self.sleep.panel_visual - if self.sleep.open { 1.0 } else { 0.0 }).abs() > 0.004
            || (self.lyrics_panel_visual - if self.lyrics_open { 1.0 } else { 0.0 }).abs() > 0.004
            || (self.search.kb_visual - if self.search.kb_open { 1.0 } else { 0.0 }).abs() > 0.004
            || fluid_focus_is_animating();
        let cf_phase = crate::platform::webos::audio::crossfade_telemetry().phase;
        let timeline_60fps_active = self.player_open
            && self.is_playing
            && !self.sleep.screen_blanked
            && !self.visualizer_open;
        let droplet_animating = timeline_60fps_active
            || self.droplet.is_animating()
            || self.timeline.is_visual_settling()
            || self.seek_scrub_debounce_secs > 0.0
            || track_trans_moving
            || page_scroll_moving
            || fluid_ui_moving
            || cf_phase != crate::platform::webos::audio::CrossfadeUiPhase::Idle
            || (self.vinyl.open
                && (self.is_playing
                    || self.vinyl.rpm_factor > 0.005
                    || (self.vinyl.tonearm_t > 0.005 && self.vinyl.tonearm_t < 0.995)));
        sheet_moving
            || idle_moving
            || track_scroll_moving
            || queue_scroll_moving
            || droplet_animating
            || self.lyrics_animating
            || self.input_active_tail_secs > 0.0
            || self.visualizer_open
            || self.press_pulse > 0.001
            || self.sleep.peak_preview_secs > 0.0
    }

    #[must_use]
    pub(in crate::platform::webos::tv_ui) fn should_idle_fade(&self) -> bool {
        const IDLE_FADE_DELAY_SECS: f32 = 15.0;
        self.player_open
            && !self.queue_open
            && !self.sleep.open
            && !self.sleep.screen_blanked
            && self.idle_secs >= IDLE_FADE_DELAY_SECS
    }
}
