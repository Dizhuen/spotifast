use super::*;

pub(super) fn log_input_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("SPOTIFAST_WEBOS_LOG_INPUT").as_deref() == Ok("1"))
}

pub(super) fn save_framebuffer_screenshot(gl: &glow::Context, width: i32, height: i32, path: &str) {
    let w = width.max(1) as usize;
    let h = height.max(1) as usize;
    let mut raw = vec![0u8; w * h * 4];
    unsafe {
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
        gl.read_pixels(
            0,
            0,
            width.max(1),
            height.max(1),
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut raw)),
        );
    }
    // OpenGL origin is bottom-left; flip rows vertically for PNG.
    let mut flipped = vec![0u8; w * h * 4];
    let row_bytes = w * 4;
    for y in 0..h {
        let src_off = (h - 1 - y) * row_bytes;
        let dst_off = y * row_bytes;
        flipped[dst_off..dst_off + row_bytes].copy_from_slice(&raw[src_off..src_off + row_bytes]);
    }
    let bg = (flipped[0], flipped[1], flipped[2]);
    let mut non_bg: usize = 0;
    for px in flipped.as_chunks::<4>().0 {
        if (px[0], px[1], px[2]) != bg {
            non_bg += 1;
        }
    }
    if let Some(parent) = std::path::Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    match image::RgbaImage::from_raw(w as u32, h as u32, flipped) {
        Some(img) => match img.save(path) {
            Ok(()) => log_server::push_log(
                "INFO",
                &format!("Screenshot saved to {path} ({w}x{h}, non_bg_pixels={non_bg})"),
            ),
            Err(e) => {
                log_server::push_log("ERROR", &format!("Failed to save screenshot {path}: {e}"))
            }
        },
        None => log_server::push_log("ERROR", "Failed to build RgbaImage for screenshot"),
    }
}

pub(super) fn count_mesh_stats(primitives: &[egui::ClippedPrimitive]) -> (u32, u32, u32) {
    let mut draw_calls: u32 = 0;
    let mut vertices: u32 = 0;
    let mut triangles: u32 = 0;
    for prim in primitives {
        if let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive {
            draw_calls = draw_calls.saturating_add(1);
            vertices = vertices.saturating_add(mesh.vertices.len() as u32);
            triangles = triangles.saturating_add((mesh.indices.len() / 3) as u32);
        }
    }
    (draw_calls, vertices, triangles)
}

/// Audio lifecycle events emitted by [`ShellRuntime`] for integration with the
/// playback bridge (`live_bridge.rs`) and audio focus controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioLifecycleHookEvent {
    PauseForBackground,
    ResumeFromForeground,
    ReleaseFocus,
}

/// Callback invoked when the webOS shell transitions between foreground,
/// background/minimized, or shutdown states affecting audio focus.
pub type AudioLifecycleHook = Arc<dyn Fn(AudioLifecycleHookEvent) + Send + Sync>;

/// Forwards audio-related [`LifecycleAction`]s to an optional [`AudioLifecycleHook`].
/// Per-second frame rate and frame-time accumulator logged as `[FPS]` every second.
pub(super) struct PerSecondFpsLogger {
    pub(super) window_start: Instant,
    pub(super) frames: u32,
    pub(super) idle_skips: u32,
    pub(super) total_ms: f32,
    pub(super) max_ms: f32,
    pub(super) cpu_ms: f32,
    pub(super) gpu_ms: f32,
}

impl PerSecondFpsLogger {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            frames: 0,
            idle_skips: 0,
            total_ms: 0.0,
            max_ms: 0.0,
            cpu_ms: 0.0,
            gpu_ms: 0.0,
        }
    }

    pub(super) fn record_frame(&mut self, total_ms: f32, cpu_ms: f32, gpu_ms: f32) {
        self.frames = self.frames.saturating_add(1);
        self.total_ms += total_ms;
        if total_ms > self.max_ms {
            self.max_ms = total_ms;
        }
        self.cpu_ms += cpu_ms;
        self.gpu_ms += gpu_ms;
    }

    pub(super) fn record_idle_skip(&mut self) {
        self.idle_skips = self.idle_skips.saturating_add(1);
    }

    pub(super) fn maybe_flush(
        &mut self,
        now: Instant,
        page: crate::platform::webos::tv_ui::TvPage,
    ) {
        let elapsed = now.saturating_duration_since(self.window_start);
        if elapsed < Duration::from_secs(1) {
            return;
        }
        let secs = elapsed.as_secs_f32().max(0.001);
        let avg_fps = self.frames as f32 / secs;
        let (avg_ms, avg_cpu, avg_gpu) = if self.frames > 0 {
            let n = self.frames as f32;
            (self.total_ms / n, self.cpu_ms / n, self.gpu_ms / n)
        } else {
            (0.0, 0.0, 0.0)
        };
        let ring_ms = crate::platform::webos::audio::current_ring_buffered_ms();
        let cf_state = crate::platform::webos::audio::crossfade_status_label();
        log_server::push_log(
            "INFO",
            &format!(
                "[FPS] avg={avg_fps:.1} frames={} idle={} frame={avg_ms:.1}ms(max={:.1}ms) cpu={avg_cpu:.1}ms gpu={avg_gpu:.1}ms page={page:?} ring={ring_ms}ms cf={cf_state}",
                self.frames, self.idle_skips, self.max_ms
            ),
        );
        self.window_start = now;
        self.frames = 0;
        self.idle_skips = 0;
        self.total_ms = 0.0;
        self.max_ms = 0.0;
        self.cpu_ms = 0.0;
        self.gpu_ms = 0.0;
    }
}

pub(super) fn summarize_live_command(cmd: &LiveCommand) -> Option<String> {
    let summary = match cmd {
        LiveCommand::RequestCover(_) | LiveCommand::RequestCoverHighRes(_) => return None,
        LiveCommand::RefreshAll { display_name, .. } => {
            format!("RefreshAll(user={:?})", display_name)
        }
        LiveCommand::LoadLibrarySection(sec) => format!("LoadLibrarySection({sec:?})"),
        LiveCommand::OpenLikedSongs => "OpenLikedSongs".to_string(),
        LiveCommand::OpenPlaylist { title, .. } => format!("OpenPlaylist(\"{title}\")"),
        LiveCommand::OpenAlbum { title, .. } => format!("OpenAlbum(\"{title}\")"),
        LiveCommand::OpenArtist { name, .. } => format!("OpenArtist(\"{name}\")"),
        LiveCommand::OpenTrackRadio { track_title, .. } => {
            format!("OpenTrackRadio(\"{track_title}\")")
        }
        LiveCommand::AddToQueue { track } => format!("AddToQueue(\"{}\")", track.title),
        LiveCommand::RemoveFromQueue { index } => format!("RemoveFromQueue(idx={index})"),
        LiveCommand::MoveQueueItem {
            from_index,
            to_index,
        } => format!("MoveQueueItem({from_index}->{to_index})"),
        LiveCommand::ClearUpcomingQueue => "ClearUpcomingQueue".to_string(),
        LiveCommand::AddTrackToPlaylist { playlist_title, .. } => {
            format!("AddTrackToPlaylist(\"{playlist_title}\")")
        }
        LiveCommand::RemoveTrackFromPlaylist {
            track_uri,
            is_liked,
            ..
        } => {
            format!("RemoveTrackFromPlaylist(liked={is_liked}, uri=\"{track_uri}\")")
        }
        LiveCommand::OpenTrackAlbum { fallback_album, .. } => {
            format!("OpenTrackAlbum(\"{fallback_album}\")")
        }
        LiveCommand::OpenTrackArtist {
            fallback_artist, ..
        } => {
            format!("OpenTrackArtist(\"{fallback_artist}\")")
        }
        LiveCommand::LoadMoreLikedSongs => "LoadMoreLikedSongs".to_string(),
        LiveCommand::PlayTracks {
            uris,
            start_index,
            track,
            shuffle,
            pick_random_first,
            ..
        } => format!(
            "PlayTracks(\"{}\" — \"{}\", idx={start_index}/{}, shuffle={shuffle}, rand={pick_random_first})",
            track.title,
            track.artist,
            uris.len()
        ),
        LiveCommand::JumpToQueueIndex(idx) => format!("JumpToQueueIndex({idx})"),
        LiveCommand::Play => "Play".to_string(),
        LiveCommand::Pause => "Pause".to_string(),
        LiveCommand::TogglePlayPause => "TogglePlayPause".to_string(),
        LiveCommand::NextTrack => "NextTrack".to_string(),
        LiveCommand::PrevTrack => "PrevTrack".to_string(),
        LiveCommand::SeekRelativeMs(delta) => format!("SeekRelativeMs({delta}ms)"),
        LiveCommand::SeekToMs(pos) => format!("SeekToMs({pos}ms)"),
        LiveCommand::SetShuffle(on) => format!("SetShuffle({on})"),
        LiveCommand::SetRepeat(mode) => format!("SetRepeat({mode:?})"),
        LiveCommand::SetCrossfadeMs(ms) => format!("SetCrossfadeMs({ms}ms)"),
        LiveCommand::SetCrossfadeCurve(curve) => format!("SetCrossfadeCurve({curve:?})"),
        LiveCommand::SetCrossfadeSmartSilence(on) => format!("SetCrossfadeSmartSilence({on})"),
        LiveCommand::ToggleSaveActiveContext => "ToggleSaveActiveContext".to_string(),
        LiveCommand::ToggleLikeTrack { uri, track } => {
            let name = track
                .as_ref()
                .map(|t| t.title.as_str())
                .unwrap_or(uri.as_str());
            format!("ToggleLikeTrack(\"{name}\")")
        }
        LiveCommand::FetchLyrics { title, artist, .. } => {
            format!("FetchLyrics(\"{title}\" — \"{artist}\")")
        }
        LiveCommand::Search { query } => format!("Search(\"{query}\")"),
        LiveCommand::ClearSearch => "ClearSearch".to_string(),
        LiveCommand::UpdateEq(eq) => format!(
            "UpdateEq(on={}, preamp={:.1}dB, mono={})",
            eq.on, eq.preamp_db, eq.mono
        ),
        LiveCommand::UpdateSleep(s) => format!(
            "UpdateSleep(timer={}m, screen_off={}, power_off={}, peak_limit={})",
            s.timer_minutes, s.screen_off, s.power_off_tv, s.peak_limit_on
        ),
        LiveCommand::PauseForBackground => "PauseForBackground".to_string(),
        LiveCommand::ResumeFromForeground => "ResumeFromForeground".to_string(),
        LiveCommand::ReleaseAudioFocus => "ReleaseAudioFocus".to_string(),
        LiveCommand::ClearAudioCache => "ClearAudioCache".to_string(),
        LiveCommand::ClearArtworkCache => "ClearArtworkCache".to_string(),
        LiveCommand::ClearPlayHistory => "ClearPlayHistory".to_string(),
        LiveCommand::RefreshStorageUsage => "RefreshStorageUsage".to_string(),
        LiveCommand::SetAudioCacheQuotaMb(mb) => format!("SetAudioCacheQuotaMb({mb}MB)"),
        LiveCommand::SetLocalFilesFolder(dir) => format!("SetLocalFilesFolder({dir:?})"),
        LiveCommand::RescanLocalFiles => "RescanLocalFiles".to_string(),
        LiveCommand::ClearSession => "ClearSession".to_string(),
    };
    Some(summary)
}

pub fn forward_audio_lifecycle_actions(
    actions: &[LifecycleAction],
    hook: Option<&AudioLifecycleHook>,
) {
    for action in actions {
        match action {
            LifecycleAction::PauseAudioForBackground => {
                log_server::push_log("INFO", "webOS lifecycle: pausing audio for background");
                if let Some(cb) = hook {
                    cb(AudioLifecycleHookEvent::PauseForBackground);
                }
            }
            LifecycleAction::ResumeAudioFromForeground => {
                log_server::push_log("INFO", "webOS lifecycle: resuming audio from foreground");
                if let Some(cb) = hook {
                    cb(AudioLifecycleHookEvent::ResumeFromForeground);
                }
            }
            LifecycleAction::ReleaseAudioFocus => {
                log_server::push_log("INFO", "webOS lifecycle: releasing audio focus");
                if let Some(cb) = hook {
                    cb(AudioLifecycleHookEvent::ReleaseFocus);
                }
            }
            _ => {}
        }
    }
}

pub(super) struct ActiveGraphics {
    pub(super) gl_ctx: WebOsGlContext,
    pub(super) painter: egui_glow::Painter,
}

pub(super) fn init_graphics(
    window: &WebOsWindow,
    vram_tracker: &mut VramShutdownTracker,
) -> Result<ActiveGraphics, Box<dyn std::error::Error>> {
    log_server::set_checkpoint(6);
    log_server::set_checkpoint(7);
    let gl_ctx =
        create_webos_gl_context(window.negotiated_gles(), window.sdl().gl_get_proc_address)
            .map_err(std::io::Error::other)?;
    vram_tracker.mark_gl_arc_created();

    log_server::set_checkpoint(8);
    let caps = &gl_ctx.capabilities;
    log_server::push_log(
        "INFO",
        &format!(
            "webOS GLES {}.{} initialized: vendor={} renderer={} version={} max_texture_size={}",
            caps.gl_es_version.0,
            caps.gl_es_version.1,
            caps.vendor,
            caps.renderer,
            caps.version_string,
            caps.max_texture_size,
        ),
    );
    log_server::push_log("INFO", &format!("GL_EXTENSIONS: {}", caps.extensions));
    log_server::push_log(
        "INFO",
        &format!(
            "Index mode: {} (GL_OES_element_index_uint={}, has_vao={}, has_npot={})",
            if caps.use_u16_indices {
                "GL_UNSIGNED_SHORT (u16 fallback)"
            } else {
                "GL_UNSIGNED_INT"
            },
            caps.has_uint_indices,
            caps.has_vao,
            caps.has_npot,
        ),
    );

    log_server::set_checkpoint(9);
    let painter = egui_glow::Painter::new(Arc::clone(&gl_ctx.gl), "", None, false)
        .map_err(|e| std::io::Error::other(format!("egui_glow::Painter::new failed: {e}")))?;
    vram_tracker.mark_painter_created();
    log_server::push_log("INFO", "egui_glow::Painter initialized successfully");

    Ok(ActiveGraphics { gl_ctx, painter })
}

pub(super) struct ShellRuntime<'a> {
    pub(super) window: &'a mut WebOsWindow,
    pub(super) graphics: &'a mut Option<ActiveGraphics>,
    pub(super) vram_tracker: &'a mut VramShutdownTracker,
    pub(super) egui_ctx: &'a egui::Context,
    pub(super) palette: &'a mut crate::theme::Palette,
    pub(super) texture_guard: &'a mut WebOsTextureGuard,
    pub(super) tv_ui: &'a mut TvUiState,
    pub(super) power: &'a WebOsPower,
    pub(super) lifecycle: &'a mut LifecycleController,
    pub(super) pacer: &'a mut FramePacer,
    pub(super) audio_hook: Option<&'a AudioLifecycleHook>,
}

pub(super) fn dispatch_lifecycle_event(rt: &mut ShellRuntime<'_>, event: LifecycleEvent) {
    let actions = rt.lifecycle.handle_event(event);
    dispatch_lifecycle_actions(rt, actions);
}

pub(super) fn dispatch_lifecycle_actions(rt: &mut ShellRuntime<'_>, actions: Vec<LifecycleAction>) {
    for action in actions {
        match action {
            LifecycleAction::PauseRendering => {
                log_server::push_log("INFO", "webOS lifecycle: rendering paused");
            }
            LifecycleAction::ResumeRendering { force_full_repaint } => {
                log_server::push_log("INFO", "webOS lifecycle: rendering resumed");
                if force_full_repaint {
                    rt.pacer.mark_dirty();
                }
            }
            LifecycleAction::PauseAudioForBackground => {
                log_server::push_log("INFO", "webOS lifecycle: pausing audio for background");
                if let Some(cb) = rt.audio_hook {
                    cb(AudioLifecycleHookEvent::PauseForBackground);
                }
            }
            LifecycleAction::ResumeAudioFromForeground => {
                log_server::push_log("INFO", "webOS lifecycle: resuming audio from foreground");
                if let Some(cb) = rt.audio_hook {
                    cb(AudioLifecycleHookEvent::ResumeFromForeground);
                }
            }
            LifecycleAction::ReleaseAudioFocus => {
                log_server::push_log("INFO", "webOS lifecycle: releasing audio focus");
                if let Some(cb) = rt.audio_hook {
                    cb(AudioLifecycleHookEvent::ReleaseFocus);
                }
            }
            LifecycleAction::TrimMemoryCaches => {
                rt.power.notify_low_memory();
                log_server::push_log("WARN", "webOS lifecycle: trimming memory caches");
            }
            LifecycleAction::InvalidateAllTextures => {
                rt.tv_ui.clear_gpu_textures();
                rt.egui_ctx.forget_all_images();
                rt.texture_guard.clear();
                rt.vram_tracker.set_tracked_textures(0);
            }
            LifecycleAction::RecreateGraphicsContext => {
                log_server::push_log("WARN", "webOS lifecycle: recreating GLES context...");
                if let Some(old) = rt.graphics.take() {
                    let mut painter = old.painter;
                    let gl_arc = old.gl_ctx.gl;
                    let gles_lib = old.gl_ctx.gles_lib;
                    rt.vram_tracker.release_for_context_loss(
                        || painter.destroy(),
                        || {
                            drop(gl_arc);
                            drop(gles_lib);
                        },
                        || {
                            // Actual SDL_GL_DeleteContext happens inside recreate_gl_context
                        },
                    );
                }
                match rt.window.recreate_gl_context() {
                    Ok(_) => {
                        rt.vram_tracker.mark_gl_context_created();
                        match init_graphics(rt.window, rt.vram_tracker) {
                            Ok(new_gfx) => {
                                let new_max = effective_max_texture_side(Some(
                                    new_gfx.gl_ctx.capabilities.max_texture_size,
                                ));
                                *rt.palette = install_webos_theme_and_fonts(rt.egui_ctx, new_max);
                                *rt.texture_guard =
                                    WebOsTextureGuard::new(new_max, DEFAULT_VRAM_BUDGET_BYTES);
                                *rt.graphics = Some(new_gfx);
                                let restored_actions = rt.lifecycle.mark_context_restored();
                                dispatch_lifecycle_actions(rt, restored_actions);
                            }
                            Err(e) => {
                                log_server::push_log(
                                    "ERROR",
                                    &format!("Graphics re-init failed: {e}"),
                                );
                                let term_actions = rt
                                    .lifecycle
                                    .handle_event(LifecycleEvent::TerminateRequested);
                                dispatch_lifecycle_actions(rt, term_actions);
                            }
                        }
                    }
                    Err(e) => {
                        log_server::push_log(
                            "ERROR",
                            &format!("SDL GL context recreate failed: {e}"),
                        );
                        let term_actions = rt
                            .lifecycle
                            .handle_event(LifecycleEvent::TerminateRequested);
                        dispatch_lifecycle_actions(rt, term_actions);
                    }
                }
            }
            LifecycleAction::ResizeViewport { width, height } => {
                let _ = rt.window.refresh_metrics();
                log_server::push_log(
                    "INFO",
                    &format!("webOS viewport resized to {width}x{height}"),
                );
                rt.pacer.mark_dirty();
            }
            LifecycleAction::BeginShutdown => {
                log_server::push_log("INFO", "webOS lifecycle: begin shutdown");
            }
        }
    }
}

/// Encapsulates SDL pointer coalescing and OK/Blue long-press timer state for `run_webos_inner`.
pub(super) struct ShellInputRouter {
    pub(super) last_accepted_pointer_pos: Option<egui::Pos2>,
    pub(super) blue_key_down_since: Option<Instant>,
    pub(super) blue_long_press_fired: bool,
    pub(super) ok_key_down_since: Option<Instant>,
    pub(super) ok_long_press_fired: bool,
}

impl ShellInputRouter {
    pub(super) fn new() -> Self {
        Self {
            last_accepted_pointer_pos: None,
            blue_key_down_since: None,
            blue_long_press_fired: false,
            ok_key_down_since: None,
            ok_long_press_fired: false,
        }
    }

    pub(super) fn has_pending_long_press(&self) -> bool {
        (self.ok_key_down_since.is_some() && !self.ok_long_press_fired)
            || (self.blue_key_down_since.is_some() && !self.blue_long_press_fired)
    }

    #[allow(dead_code)]
    pub(super) fn accept_coalesced_pointer(&mut self, pos: egui::Pos2, threshold_px: f32) -> bool {
        let moved_enough = match self.last_accepted_pointer_pos {
            Some(prev) => {
                (pos.x - prev.x).abs() >= threshold_px || (pos.y - prev.y).abs() >= threshold_px
            }
            None => true,
        };
        if moved_enough {
            self.last_accepted_pointer_pos = Some(pos);
        }
        moved_enough
    }
}
