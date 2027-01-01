//! LG webOS 3.5 SDL2 + OpenGL ES shell and `egui_glow` event loop.
//!
//! Orchestrates the modular webOS graphics stack:
//! - [`crate::platform::webos::display`]: SDL2/Wayland/EGL windowing and 720p/1080p/4K scaling
//! - [`crate::platform::webos::gles_renderer`]: GLSL ES 1.00/3.00 shaders, GLES loader & u16 mesh splitting
//! - [`crate::platform::webos::lifecycle`]: webOS app lifecycle, context loss/recovery & leak-free teardown
//! - [`crate::platform::webos::assets`]: Inter fonts, Lucide icons, album art, rounded surfaces & GPU texture guard
//! - [`crate::platform::webos::pacing`]: event-driven frame pacing & idle/active CPU+GPU telemetry

use std::cell::Cell;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use glow::HasContext as _;

pub use crate::platform::webos::display::{
    SdlEvent, SdlWaker, gles_fallback_order, webos_sdl_hints,
};
pub use crate::platform::webos::gles_renderer::sanitize_gles100_shader_for_mali400;

use crate::platform::webos::assets::{
    DEFAULT_VRAM_BUDGET_BYTES, WEBOS_COVER_TEXTURE, WebOsShowcaseInfo, WebOsTextureGuard,
    effective_max_texture_side, install_webos_theme_and_fonts,
};
use crate::platform::webos::display::{
    DecodedSdlKey, SDL_APP_DIDENTERBACKGROUND, SDL_APP_DIDENTERFOREGROUND, SDL_APP_LOWMEMORY,
    SDL_APP_TERMINATING, SDL_APP_WILLENTERBACKGROUND, SDL_APP_WILLENTERFOREGROUND, SDL_KEYDOWN,
    SDL_KEYUP, SDL_MOUSEBUTTONDOWN, SDL_MOUSEBUTTONUP, SDL_MOUSEMOTION, SDL_MOUSEWHEEL, SDL_QUIT,
    SDL_RENDER_DEVICE_RESET, SDL_RENDER_TARGETS_RESET, SDL_TEXTINPUT, SDL_WINDOWEVENT,
    SDL_WINDOWEVENT_CLOSE, SDL_WINDOWEVENT_EXPOSED, SDL_WINDOWEVENT_FOCUS_GAINED,
    SDL_WINDOWEVENT_FOCUS_LOST, SDL_WINDOWEVENT_HIDDEN, SDL_WINDOWEVENT_MINIMIZED,
    SDL_WINDOWEVENT_RESIZED, SDL_WINDOWEVENT_RESTORED, SDL_WINDOWEVENT_SIZE_CHANGED, WebOsWindow,
    configure_webos_wayland_env, map_pointer_to_egui,
};
use crate::platform::webos::gles_renderer::{
    WebOsGlContext, check_gl_errors, create_webos_gl_context, split_primitives_for_u16_indices,
    take_frame_gpu_counters,
};
use crate::platform::webos::input::{
    RemoteKey, SDL_SCANCODE_KP_ENTER, SDL_SCANCODE_RETURN, SDL_SCANCODE_WEBOS_BLUE,
    SDL_SCANCODE_WEBOS_BLUE_HW, TvInputAdapter,
};
use crate::platform::webos::lifecycle::{
    LifecycleAction, LifecycleController, LifecycleEvent, LifecycleState, VramShutdownTracker,
    install_termination_signal_handlers, is_context_lost_error, is_termination_requested,
};
use crate::platform::webos::live_bridge::{AuthTokenFetcher, LiveCommand, WebOsLiveBridge};
use crate::platform::webos::log_server;
use crate::platform::webos::pacing::{FramePacer, FramePhaseSample, FrameSample, RuntimeTelemetry};
use crate::platform::webos::power::WebOsPower;
use crate::platform::webos::tv_auth::{QrMatrix, TvAuthCommand, TvAuthCompanion};
use crate::platform::webos::tv_ui::{TvFocusId, TvPage, TvUiState, render_tv_ui};

thread_local! {
    static IN_UI_RUN: Cell<bool> = const { Cell::new(false) };
}

fn log_input_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("SPOTIFAST_WEBOS_LOG_INPUT").as_deref() == Ok("1"))
}

fn save_framebuffer_screenshot(gl: &glow::Context, width: i32, height: i32, path: &str) {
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

fn count_mesh_stats(primitives: &[egui::ClippedPrimitive]) -> (u32, u32, u32) {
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
struct PerSecondFpsLogger {
    window_start: Instant,
    frames: u32,
    idle_skips: u32,
    total_ms: f32,
    max_ms: f32,
    cpu_ms: f32,
    gpu_ms: f32,
}

impl PerSecondFpsLogger {
    fn new(now: Instant) -> Self {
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

    fn record_frame(&mut self, total_ms: f32, cpu_ms: f32, gpu_ms: f32) {
        self.frames = self.frames.saturating_add(1);
        self.total_ms += total_ms;
        if total_ms > self.max_ms {
            self.max_ms = total_ms;
        }
        self.cpu_ms += cpu_ms;
        self.gpu_ms += gpu_ms;
    }

    fn record_idle_skip(&mut self) {
        self.idle_skips = self.idle_skips.saturating_add(1);
    }

    fn maybe_flush(&mut self, now: Instant, page: crate::platform::webos::tv_ui::TvPage) {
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

fn summarize_live_command(cmd: &LiveCommand) -> Option<String> {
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

/// Entrypoint for the LG webOS 3.5 fullscreen `egui_glow` shell.
pub fn run_webos() -> Result<(), Box<dyn std::error::Error>> {
    run_webos_with_audio_hook(None)
}

/// Entrypoint for the LG webOS 3.5 fullscreen `egui_glow` shell with an
/// audio lifecycle / audio-focus hook for background pause & foreground resume.
pub fn run_webos_with_audio_hook(
    audio_hook: Option<AudioLifecycleHook>,
) -> Result<(), Box<dyn std::error::Error>> {
    configure_webos_wayland_env();
    log_server::start();
    install_termination_signal_handlers();
    log_server::set_checkpoint(0);
    log_server::set_status("initializing_sdl2");

    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        run_webos_inner(audio_hook)
    })) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => {
            log_server::set_fatal_error(err.to_string());
            log_server::hold_on_fatal_error(Duration::from_secs(600));
            Err(err)
        }
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".to_string()
            };
            log_server::set_fatal_error(format!("Unwound panic in run_webos_inner: {msg}"));
            log_server::hold_on_fatal_error(Duration::from_secs(600));
            Err(format!("panic: {msg}").into())
        }
    }
}

struct ActiveGraphics {
    gl_ctx: WebOsGlContext,
    painter: egui_glow::Painter,
}

fn init_graphics(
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

struct ShellRuntime<'a> {
    window: &'a mut WebOsWindow,
    graphics: &'a mut Option<ActiveGraphics>,
    vram_tracker: &'a mut VramShutdownTracker,
    egui_ctx: &'a egui::Context,
    palette: &'a mut crate::theme::Palette,
    texture_guard: &'a mut WebOsTextureGuard,
    tv_ui: &'a mut TvUiState,
    power: &'a WebOsPower,
    lifecycle: &'a mut LifecycleController,
    pacer: &'a mut FramePacer,
    audio_hook: Option<&'a AudioLifecycleHook>,
}

fn dispatch_lifecycle_event(rt: &mut ShellRuntime<'_>, event: LifecycleEvent) {
    let actions = rt.lifecycle.handle_event(event);
    dispatch_lifecycle_actions(rt, actions);
}

fn dispatch_lifecycle_actions(rt: &mut ShellRuntime<'_>, actions: Vec<LifecycleAction>) {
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
struct ShellInputRouter {
    last_accepted_pointer_pos: Option<egui::Pos2>,
    blue_key_down_since: Option<Instant>,
    blue_long_press_fired: bool,
    ok_key_down_since: Option<Instant>,
    ok_long_press_fired: bool,
}

impl ShellInputRouter {
    fn new() -> Self {
        Self {
            last_accepted_pointer_pos: None,
            blue_key_down_since: None,
            blue_long_press_fired: false,
            ok_key_down_since: None,
            ok_long_press_fired: false,
        }
    }

    fn has_pending_long_press(&self) -> bool {
        (self.ok_key_down_since.is_some() && !self.ok_long_press_fired)
            || (self.blue_key_down_since.is_some() && !self.blue_long_press_fired)
    }

    #[allow(dead_code)]
    fn accept_coalesced_pointer(&mut self, pos: egui::Pos2, threshold_px: f32) -> bool {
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

fn run_webos_inner(
    mut audio_hook: Option<AudioLifecycleHook>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut window = WebOsWindow::open().map_err(std::io::Error::other)?;
    let mut vram_tracker = VramShutdownTracker::new();
    vram_tracker.mark_sdl_initialized();
    vram_tracker.mark_window_created();
    vram_tracker.mark_gl_context_created();

    let vsync_enabled = match std::env::var("SPOTIFAST_WEBOS_VSYNC").as_deref() {
        Ok("0") => {
            let _ = window.set_swap_interval(0);
            false
        }
        Ok("adaptive") => window
            .set_swap_interval(-1)
            .or_else(|_| window.set_swap_interval(1))
            .is_ok(),
        _ => window.set_swap_interval(1).is_ok(),
    };
    let mut graphics = Some(init_graphics(&window, &mut vram_tracker)?);

    let initial_metrics = window.query_metrics();
    log_server::push_log(
        "INFO",
        &format!(
            "Display metrics: logical={}x{} drawable={}x{} ppp={:.2} tier={:?}",
            initial_metrics.logical_size.0,
            initial_metrics.logical_size.1,
            initial_metrics.drawable_size.0,
            initial_metrics.drawable_size.1,
            initial_metrics.pixels_per_point,
            initial_metrics.resolution_tier,
        ),
    );

    let max_tex_side = effective_max_texture_side(
        graphics
            .as_ref()
            .map(|g| g.gl_ctx.capabilities.max_texture_size),
    );
    let egui_ctx = egui::Context::default();
    let mut palette = install_webos_theme_and_fonts(&egui_ctx, max_tex_side);
    let mut texture_guard = WebOsTextureGuard::new(max_tex_side, DEFAULT_VRAM_BUDGET_BYTES);

    let power = WebOsPower::new();
    let waker = window.waker();
    let wake_event_type = waker.user_event_type();
    let ui_thread_id = std::thread::current().id();
    egui_ctx.set_request_repaint_callback(move |info| {
        if std::thread::current().id() != ui_thread_id
            || (info.delay.is_zero() && !IN_UI_RUN.with(Cell::get))
        {
            waker.wake();
        }
    });

    let mut lifecycle = LifecycleController::new(
        initial_metrics.drawable_size.0,
        initial_metrics.drawable_size.1,
    );
    let mut pacer = FramePacer::from_env(vsync_enabled);
    let mut telemetry = RuntimeTelemetry::new(pacer.target_fps(), vsync_enabled);

    let lan_url = format!(
        "http://{}:{}/",
        log_server::detect_lan_ip(),
        log_server::LOG_SERVER_PORT
    );
    log_server::set_checkpoint(10);
    log_server::set_status("running");

    let screenshot_path = std::env::var("SPOTIFAST_SCREENSHOT_PATH")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let auto_quit_frames: Option<u32> = std::env::var("SPOTIFAST_AUTO_QUIT_FRAMES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&n| n > 0);
    let mut frame_idx: u32 = 0;
    let mut screenshot_taken = false;

    let start = Instant::now();
    let mut events_buf: Vec<egui::Event> = Vec::new();
    let mut ev = SdlEvent { padding: [0u8; 64] };
    let mut last_telemetry_publish = Instant::now();
    let mut fps_logger = PerSecondFpsLogger::new(last_telemetry_publish);
    let mut tv_ui = TvUiState::from_env();
    let mut last_logged_page = tv_ui.page;
    tv_ui.load_saved_eq();
    tv_ui.load_saved_sleep();
    let gl_debug = std::env::var("SPOTIFAST_GL_DEBUG").as_deref() == Ok("1");
    let cpu_telemetry_enabled =
        std::env::var("SPOTIFAST_WEBOS_CPU_TELEMETRY").as_deref() == Ok("1");
    let ui_state_explicit = std::env::var("SPOTIFAST_WEBOS_UI_STATE")
        .ok()
        .is_some_and(|s| !s.trim().is_empty());
    let mut cover_tex_seq: u64 = 0;
    let mut pending_cover_uploads: std::collections::VecDeque<(
        String,
        egui::ColorImage,
        [[u8; 3]; 2],
    )> = std::collections::VecDeque::new();
    let mut last_live_version: u64 = 0;
    let mut last_auth_version: u64 = 0;
    let mut initial_auth_routed = false;
    let mut input_router = ShellInputRouter::new();
    let mut ok_deferred_for_menu = false;
    let (auth_companion, live_bridge) = if std::env::var("SPOTIFAST_DISABLE_AUTH_SERVER").as_deref()
        == Ok("1")
    {
        (None, None)
    } else {
        let dirs = crate::platform::webos::paths::discover();
        let cache_dir = dirs.cache.clone();
        let store = Arc::new(crate::credentials::Store::new(dirs));
        let http = crate::http::webos_http_client().unwrap_or_else(|e| {
            log_server::push_log("WARN", &format!("webos_http_client fallback: {e}"));
            reqwest::Client::new()
        });
        let http_live = http.clone();
        let auth_waker = window.waker();
        let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            auth_waker.wake();
        });
        match TvAuthCompanion::start(store, http, Some(Arc::clone(&on_change))) {
            Ok(companion) => {
                let companion = Arc::new(companion);
                let url = companion.companion_url().to_string();
                tv_ui.auth_qr = QrMatrix::from_url(&url).ok();
                tv_ui.auth_companion_url = Some(url);
                last_auth_version = companion.version();
                tv_ui.auth_snapshot = companion.snapshot();
                if !tv_ui.auth_snapshot.initializing {
                    initial_auth_routed = true;
                    if !ui_state_explicit && !tv_ui.auth_snapshot.can_sign_out() {
                        tv_ui.page = TvPage::Settings;
                        tv_ui.settings_category = 3;
                        tv_ui.focus = TvFocusId::GridCard(3);
                        log_server::push_log(
                            "INFO",
                            "No saved Spotify session: opening initial TV Sign-In (QR/LAN) screen",
                        );
                    }
                }
                let token_auth = Arc::clone(&companion);
                let creds_auth = Arc::clone(&companion);
                let persist_auth = Arc::clone(&companion);
                let fetcher = AuthTokenFetcher {
                    fresh_web_token: Arc::new(move || token_auth.fresh_web_token()),
                    playback_credentials: Arc::new(move || creds_auth.playback_credentials()),
                    on_playback_connected: Arc::new(move |creds| {
                        persist_auth.persist_playback_credentials(creds);
                    }),
                };
                let bridge = WebOsLiveBridge::start(http_live, cache_dir, fetcher, Some(on_change));
                if audio_hook.is_none() {
                    let tx = bridge.command_sender();
                    audio_hook = Some(Arc::new(move |ev| {
                        let cmd = match ev {
                            AudioLifecycleHookEvent::PauseForBackground => {
                                LiveCommand::PauseForBackground
                            }
                            AudioLifecycleHookEvent::ResumeFromForeground => {
                                LiveCommand::ResumeFromForeground
                            }
                            AudioLifecycleHookEvent::ReleaseFocus => LiveCommand::ReleaseAudioFocus,
                        };
                        let _ = tx.send(cmd);
                    }));
                }
                if tv_ui.auth_snapshot.can_sign_out() {
                    bridge.send(LiveCommand::RefreshAll {
                        account_id: tv_ui.auth_snapshot.account_id.clone(),
                        display_name: tv_ui.auth_snapshot.display_name.clone(),
                    });
                }
                (Some(companion), Some(bridge))
            }
            Err(e) => {
                log_server::push_log("WARN", &format!("Failed to start LAN Auth Companion: {e}"));
                (None, None)
            }
        }
    };
    let mut last_tv_tick = Instant::now();

    while lifecycle.state() != LifecycleState::ShuttingDown {
        if is_termination_requested() {
            let mut rt = ShellRuntime {
                window: &mut window,
                graphics: &mut graphics,
                vram_tracker: &mut vram_tracker,
                egui_ctx: &egui_ctx,
                palette: &mut palette,
                texture_guard: &mut texture_guard,
                tv_ui: &mut tv_ui,
                power: &power,
                lifecycle: &mut lifecycle,
                pacer: &mut pacer,
                audio_hook: audio_hook.as_ref(),
            };
            dispatch_lifecycle_event(&mut rt, LifecycleEvent::TerminateRequested);
            break;
        }

        let now = Instant::now();
        let in_background = lifecycle.state() == LifecycleState::BackgroundPaused;
        let mut wait_ms = pacer.compute_wait_timeout_ms(now, in_background);
        if input_router.has_pending_long_press() {
            wait_ms = wait_ms.min(40);
        }

        let got_event = if let Some(wait_fn) = window.sdl().wait_event_timeout {
            unsafe { wait_fn(&mut ev, wait_ms) != 0 }
        } else {
            let has = unsafe { (window.sdl().poll_event)(&mut ev) != 0 };
            if !has && wait_ms > 0 {
                std::thread::sleep(Duration::from_millis((wait_ms as u64).min(16)));
            }
            has
        };

        let mut got_input_or_wake = false;
        let mut pending_lifecycle_events: Vec<LifecycleEvent> = Vec::new();
        let input_start = Instant::now();

        if got_event {
            let current_metrics = window.query_metrics();
            let current_win_size = window.window_size();
            let mut latest_pointer_pos: Option<egui::Pos2> = None;
            loop {
                match unsafe { ev.r#type } {
                    SDL_QUIT | SDL_APP_TERMINATING => {
                        pending_lifecycle_events.push(LifecycleEvent::TerminateRequested);
                    }
                    SDL_APP_WILLENTERBACKGROUND => {
                        pending_lifecycle_events.push(LifecycleEvent::AppWillEnterBackground);
                    }
                    SDL_APP_DIDENTERBACKGROUND => {
                        pending_lifecycle_events.push(LifecycleEvent::AppDidEnterBackground);
                    }
                    SDL_APP_WILLENTERFOREGROUND => {
                        pending_lifecycle_events.push(LifecycleEvent::AppWillEnterForeground);
                    }
                    SDL_APP_DIDENTERFOREGROUND => {
                        pending_lifecycle_events.push(LifecycleEvent::AppDidEnterForeground);
                    }
                    SDL_APP_LOWMEMORY => {
                        pending_lifecycle_events.push(LifecycleEvent::AppLowMemory);
                    }
                    SDL_RENDER_TARGETS_RESET => {
                        pending_lifecycle_events.push(LifecycleEvent::ContextLost {
                            reason: "SDL_RENDER_TARGETS_RESET".to_string(),
                        });
                    }
                    SDL_RENDER_DEVICE_RESET => {
                        pending_lifecycle_events.push(LifecycleEvent::ContextLost {
                            reason: "SDL_RENDER_DEVICE_RESET".to_string(),
                        });
                    }
                    SDL_WINDOWEVENT => {
                        let we = unsafe { ev.window };
                        match we.event {
                            SDL_WINDOWEVENT_HIDDEN => {
                                pending_lifecycle_events.push(LifecycleEvent::WindowHidden);
                            }
                            SDL_WINDOWEVENT_MINIMIZED => {
                                pending_lifecycle_events.push(LifecycleEvent::WindowMinimized);
                            }
                            SDL_WINDOWEVENT_EXPOSED => {
                                pending_lifecycle_events.push(LifecycleEvent::WindowExposed);
                            }
                            SDL_WINDOWEVENT_RESTORED => {
                                pending_lifecycle_events.push(LifecycleEvent::WindowRestored);
                            }
                            SDL_WINDOWEVENT_FOCUS_LOST => {
                                pending_lifecycle_events.push(LifecycleEvent::WindowFocusLost);
                            }
                            SDL_WINDOWEVENT_FOCUS_GAINED => {
                                pending_lifecycle_events.push(LifecycleEvent::WindowFocusGained);
                            }
                            SDL_WINDOWEVENT_RESIZED | SDL_WINDOWEVENT_SIZE_CHANGED => {
                                pending_lifecycle_events.push(LifecycleEvent::WindowResized {
                                    width: we.data1,
                                    height: we.data2,
                                });
                            }
                            SDL_WINDOWEVENT_CLOSE => {
                                pending_lifecycle_events.push(LifecycleEvent::WindowCloseRequested);
                            }
                            _ => {}
                        }
                    }
                    SDL_KEYDOWN | SDL_KEYUP => {
                        let key = DecodedSdlKey::from_sdl_event(&ev);
                        let pressed = unsafe { ev.r#type } == SDL_KEYDOWN;
                        let is_blue = key.scancode == SDL_SCANCODE_WEBOS_BLUE
                            || key.scancode == SDL_SCANCODE_WEBOS_BLUE_HW;
                        let is_ok = key.scancode == SDL_SCANCODE_RETURN
                            || key.scancode == SDL_SCANCODE_KP_ENTER;
                        let mut long_press = false;
                        let mut blue_dispatch = false;
                        let mut ok_dispatch = false;
                        let mut ok_handled_deferred = false;
                        if is_blue {
                            if pressed {
                                if key.repeat == 0 {
                                    input_router.blue_key_down_since = Some(Instant::now());
                                    input_router.blue_long_press_fired = false;
                                } else if !input_router.blue_long_press_fired
                                    && input_router
                                        .blue_key_down_since
                                        .is_some_and(|t| t.elapsed() >= Duration::from_millis(500))
                                {
                                    input_router.blue_long_press_fired = true;
                                    long_press = true;
                                    blue_dispatch = true;
                                }
                            } else {
                                let held_long = input_router
                                    .blue_key_down_since
                                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(500));
                                if !input_router.blue_long_press_fired {
                                    long_press = held_long;
                                    blue_dispatch = true;
                                }
                                input_router.blue_key_down_since = None;
                                input_router.blue_long_press_fired = false;
                            }
                        } else if is_ok {
                            if pressed {
                                if key.repeat == 0 {
                                    if tv_ui.is_capturing_keymap()
                                        || tv_ui.can_open_track_context_menu()
                                    {
                                        input_router.ok_key_down_since = Some(Instant::now());
                                        input_router.ok_long_press_fired = false;
                                        ok_deferred_for_menu = true;
                                        ok_handled_deferred = true;
                                    } else {
                                        ok_deferred_for_menu = false;
                                    }
                                } else if ok_deferred_for_menu {
                                    ok_handled_deferred = true;
                                    if !input_router.ok_long_press_fired
                                        && input_router.ok_key_down_since.is_some_and(|t| {
                                            t.elapsed() >= Duration::from_millis(450)
                                        })
                                    {
                                        input_router.ok_long_press_fired = true;
                                        long_press = true;
                                        ok_dispatch = true;
                                    }
                                }
                            } else if ok_deferred_for_menu {
                                ok_handled_deferred = true;
                                let held_long = input_router
                                    .ok_key_down_since
                                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(450));
                                if !input_router.ok_long_press_fired {
                                    long_press = held_long;
                                    ok_dispatch = true;
                                }
                                input_router.ok_key_down_since = None;
                                input_router.ok_long_press_fired = false;
                                ok_deferred_for_menu = false;
                            }
                        }
                        let remote_key = RemoteKey::from_sdl(key.scancode, key.sym, long_press);
                        let mapped = remote_key.and_then(|rk| tv_ui.resolve_remote_key(rk));
                        let egui_key = mapped.and_then(TvInputAdapter::to_egui_key);
                        if log_input_enabled() {
                            let kind = if pressed { "KEY_DOWN" } else { "KEY_UP" };
                            let abi = if key.webos_shifted_abi {
                                "webos+4"
                            } else {
                                "std"
                            };
                            log_server::push_log(
                                "REMOTE",
                                &format!(
                                    "{kind} abi={abi} scancode={} (0x{:x}) sym={} (0x{:x}) mod=0x{:x} state={} repeat={} long_press={long_press} key={remote_key:?} mapped={mapped:?} egui={egui_key:?}",
                                    key.scancode,
                                    key.scancode as u32,
                                    key.sym,
                                    key.sym as u32,
                                    key.r#mod,
                                    key.state,
                                    key.repeat,
                                ),
                            );
                        }
                        if tv_ui.is_capturing_keymap() {
                            let should_capture = if is_blue {
                                blue_dispatch
                            } else if ok_handled_deferred {
                                ok_dispatch
                            } else {
                                pressed && key.repeat == 0
                            };
                            if should_capture && let Some(rk) = remote_key {
                                log_server::push_log(
                                    "INFO",
                                    &format!("[KEYMAP] Captured physical button {rk:?}"),
                                );
                                tv_ui.capture_keymap_button(rk);
                                got_input_or_wake = true;
                            }
                        } else if let Some(action) = mapped {
                            if is_blue {
                                if blue_dispatch {
                                    log_server::push_log(
                                        "INFO",
                                        &format!("[INPUT] {action:?} (page={:?})", tv_ui.page),
                                    );
                                    tv_ui.handle_action_with_repeat(action, false);
                                    got_input_or_wake = true;
                                }
                            } else if ok_handled_deferred {
                                if ok_dispatch {
                                    log_server::push_log(
                                        "INFO",
                                        &format!("[INPUT] {action:?} (page={:?})", tv_ui.page),
                                    );
                                    tv_ui.handle_action_with_repeat(action, false);
                                    got_input_or_wake = true;
                                }
                            } else if pressed {
                                if key.repeat == 0 {
                                    log_server::push_log(
                                        "INFO",
                                        &format!("[INPUT] {action:?} (page={:?})", tv_ui.page),
                                    );
                                }
                                tv_ui.handle_action_with_repeat(action, key.repeat != 0);
                                got_input_or_wake = true;
                            }
                            if egui_ctx.egui_wants_keyboard_input()
                                && let Some(egui_key) = egui_key
                            {
                                events_buf.push(egui::Event::Key {
                                    key: egui_key,
                                    physical_key: Some(egui_key),
                                    pressed,
                                    repeat: key.repeat != 0,
                                    modifiers: egui::Modifiers::NONE,
                                });
                                got_input_or_wake = true;
                            }
                        }
                    }
                    SDL_TEXTINPUT => {
                        let txt = unsafe { ev.text };
                        let nul = txt
                            .text
                            .iter()
                            .position(|&b| b == 0)
                            .unwrap_or(txt.text.len());
                        if log_input_enabled() {
                            let s = String::from_utf8_lossy(&txt.text[..nul]);
                            log_server::push_log(
                                "REMOTE",
                                &format!("TEXT_INPUT text={s:?} bytes={:02x?}", &txt.text[..nul]),
                            );
                        }
                        if let Ok(s) = std::str::from_utf8(&txt.text[..nul])
                            && !s.is_empty()
                        {
                            if tv_ui.handle_text_input(s) {
                                got_input_or_wake = true;
                            } else if egui_ctx.egui_wants_keyboard_input() {
                                events_buf.push(egui::Event::Text(s.to_string()));
                                got_input_or_wake = true;
                            }
                        }
                    }
                    SDL_MOUSEMOTION => {
                        let m = unsafe { ev.motion };
                        latest_pointer_pos = Some(map_pointer_to_egui(
                            m.x,
                            m.y,
                            current_win_size,
                            &current_metrics,
                        ));
                    }
                    SDL_MOUSEBUTTONDOWN | SDL_MOUSEBUTTONUP => {
                        let b = unsafe { ev.button };
                        let pressed = unsafe { ev.r#type } == SDL_MOUSEBUTTONDOWN;
                        if log_input_enabled() {
                            let kind = if pressed { "MOUSE_DOWN" } else { "MOUSE_UP" };
                            log_server::push_log(
                                "REMOTE",
                                &format!(
                                    "{kind} button={} clicks={} pos=({}, {})",
                                    b.button, b.clicks, b.x, b.y
                                ),
                            );
                        }
                        if b.button == 1 {
                            let pos =
                                map_pointer_to_egui(b.x, b.y, current_win_size, &current_metrics);
                            events_buf.push(egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            });
                            tv_ui.note_user_activity();
                            got_input_or_wake = true;
                        }
                    }
                    SDL_MOUSEWHEEL => {
                        let w = unsafe { ev.wheel };
                        if log_input_enabled() {
                            log_server::push_log(
                                "REMOTE",
                                &format!(
                                    "MOUSE_WHEEL x={} y={} direction={}",
                                    w.x, w.y, w.direction
                                ),
                            );
                        }
                        events_buf.push(egui::Event::MouseWheel {
                            unit: egui::MouseWheelUnit::Line,
                            delta: egui::vec2(w.x as f32, w.y as f32),
                            phase: egui::TouchPhase::Move,
                            source: egui::MouseWheelSource::Unknown,
                            modifiers: egui::Modifiers::NONE,
                        });
                        tv_ui.note_user_activity();
                        got_input_or_wake = true;
                    }
                    ev_type
                        if (wake_event_type != 0 && ev_type == wake_event_type)
                            || ev_type == 0x8001 =>
                    {
                        got_input_or_wake = true;
                        pacer.mark_dirty();
                    }
                    other => {
                        if log_input_enabled() {
                            let raw = unsafe { ev.padding };
                            let w0 = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
                            let w1 = u32::from_ne_bytes([raw[4], raw[5], raw[6], raw[7]]);
                            let w2 = u32::from_ne_bytes([raw[8], raw[9], raw[10], raw[11]]);
                            let w3 = u32::from_ne_bytes([raw[12], raw[13], raw[14], raw[15]]);
                            let w4 = u32::from_ne_bytes([raw[16], raw[17], raw[18], raw[19]]);
                            log_server::push_log(
                                "REMOTE",
                                &format!(
                                    "SDL_EVENT type=0x{other:x} ({other}) words=[0x{w0:08x}, 0x{w1:08x}, 0x{w2:08x}, 0x{w3:08x}, 0x{w4:08x}]"
                                ),
                            );
                        }
                    }
                }
                if unsafe { (window.sdl().poll_event)(&mut ev) } == 0 {
                    break;
                }
            }
            if let Some(pos) = latest_pointer_pos {
                let moved_enough = match input_router.last_accepted_pointer_pos {
                    Some(prev) => {
                        let dx = pos.x - prev.x;
                        let dy = pos.y - prev.y;
                        dx * dx + dy * dy >= 9.0
                    }
                    None => true,
                };
                if moved_enough {
                    input_router.last_accepted_pointer_pos = Some(pos);
                    events_buf.push(egui::Event::PointerMoved(pos));
                    tv_ui.note_user_activity();
                    if egui_ctx.egui_wants_pointer_input()
                        || tv_ui.page == TvPage::Settings
                        || tv_ui.lyrics_open
                    {
                        got_input_or_wake = true;
                    }
                }
            }
        }

        // Timer-driven OK long-press firing (handles LG webOS remotes that do not emit key-repeat).
        if ok_deferred_for_menu
            && !input_router.ok_long_press_fired
            && input_router
                .ok_key_down_since
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(450))
        {
            input_router.ok_long_press_fired = true;
            let ok_long_key = RemoteKey::ScancodeLong(SDL_SCANCODE_RETURN);
            if tv_ui.is_capturing_keymap() {
                tv_ui.capture_keymap_button(ok_long_key);
                got_input_or_wake = true;
            } else if let Some(action) = tv_ui.resolve_remote_key(ok_long_key) {
                log_server::push_log(
                    "INFO",
                    &format!("[INPUT] {action:?} (ok_long_timer, page={:?})", tv_ui.page),
                );
                tv_ui.handle_action_with_repeat(action, false);
                got_input_or_wake = true;
            }
        }

        let input_us = if got_event {
            input_start.elapsed().as_micros().min(u128::from(u32::MAX)) as u32
        } else {
            0
        };

        if tv_ui.exit_requested {
            pending_lifecycle_events.push(LifecycleEvent::TerminateRequested);
        }

        // Process lifecycle transitions deterministically
        if !pending_lifecycle_events.is_empty() {
            let mut rt = ShellRuntime {
                window: &mut window,
                graphics: &mut graphics,
                vram_tracker: &mut vram_tracker,
                egui_ctx: &egui_ctx,
                palette: &mut palette,
                texture_guard: &mut texture_guard,
                tv_ui: &mut tv_ui,
                power: &power,
                lifecycle: &mut lifecycle,
                pacer: &mut pacer,
                audio_hook: audio_hook.as_ref(),
            };
            for l_ev in pending_lifecycle_events {
                dispatch_lifecycle_event(&mut rt, l_ev);
            }
        }

        if lifecycle.state() == LifecycleState::ShuttingDown {
            break;
        }

        let in_bg = !lifecycle.should_render();
        let render_now = Instant::now();
        if auto_quit_frames.is_some() {
            pacer.mark_dirty();
        }
        if !pacer.should_render_now(render_now, in_bg, got_input_or_wake) {
            telemetry.record_idle_wakeup_skipped();
            fps_logger.record_idle_skip();
            fps_logger.maybe_flush(render_now, tv_ui.page);
            if last_telemetry_publish.elapsed() >= Duration::from_secs(1) {
                if cpu_telemetry_enabled {
                    telemetry.sample_process_cpu(render_now);
                }
                let snap = telemetry.snapshot(render_now);
                log_server::set_telemetry_json(snap.to_json_fragment());
                last_telemetry_publish = render_now;
            }
            continue;
        }

        let Some(ref mut gfx) = graphics else {
            continue;
        };

        let frame_start = Instant::now();
        let metrics = window.query_metrics();
        let drawable_w = metrics.drawable_size.0.max(1);
        let drawable_h = metrics.drawable_size.1.max(1);
        let ppp = metrics.pixels_per_point;
        let logical_w = (drawable_w as f32 / ppp).max(1.0);
        let logical_h = (drawable_h as f32 / ppp).max(1.0);

        let mut raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(logical_w, logical_h),
            )),
            time: Some(start.elapsed().as_secs_f64()),
            max_texture_side: Some(texture_guard.max_texture_side()),
            events: std::mem::take(&mut events_buf),
            ..Default::default()
        };
        if let Some(vp) = raw_input.viewports.get_mut(&egui::ViewportId::ROOT) {
            vp.native_pixels_per_point = Some(ppp);
        }

        let caps = &gfx.gl_ctx.capabilities;
        let showcase_info = WebOsShowcaseInfo {
            gles_version: caps.gl_es_version,
            gl_vendor: &caps.vendor,
            gl_renderer: &caps.renderer,
            lan_url: &lan_url,
            guard: &texture_guard,
        };

        let bridge_sync_start = Instant::now();
        if let Some(ref auth) = auth_companion {
            let auth_ver = auth.version();
            if auth_ver != last_auth_version {
                last_auth_version = auth_ver;
                let was_signed_in = tv_ui.auth_snapshot.can_sign_out();
                tv_ui.auth_snapshot = auth.snapshot();
                let now_signed_in = tv_ui.auth_snapshot.can_sign_out();
                if !initial_auth_routed && !tv_ui.auth_snapshot.initializing {
                    initial_auth_routed = true;
                    if !ui_state_explicit && !now_signed_in {
                        tv_ui.page = TvPage::Settings;
                        tv_ui.settings_category = 3;
                        tv_ui.focus = TvFocusId::GridCard(3);
                        log_server::push_log(
                            "INFO",
                            "No saved Spotify session: opening initial TV Sign-In (QR/LAN) screen",
                        );
                    }
                }
                if !was_signed_in && now_signed_in {
                    log_server::push_log("INFO", "Spotify sign-in succeeded; switching to Home");
                    tv_ui.page = TvPage::Home;
                    tv_ui.focus = TvFocusId::GridCard(0);
                    if let Some(ref bridge) = live_bridge {
                        bridge.send(LiveCommand::RefreshAll {
                            account_id: tv_ui.auth_snapshot.account_id.clone(),
                            display_name: tv_ui.auth_snapshot.display_name.clone(),
                        });
                    }
                } else if was_signed_in
                    && !now_signed_in
                    && let Some(ref bridge) = live_bridge
                {
                    bridge.send(LiveCommand::ClearSession);
                }
            }
        }
        if let Some(ref bridge) = live_bridge {
            for item in bridge.take_decoded_covers_with_colors() {
                pending_cover_uploads.push_back(item);
            }
            // Budget GL texture uploads to 1 per frame so cover batches never stall 60fps.
            const MAX_COVER_UPLOADS_PER_FRAME: usize = 1;
            for _ in 0..MAX_COVER_UPLOADS_PER_FRAME {
                let Some((url, img, colors)) = pending_cover_uploads.pop_front() else {
                    break;
                };
                let is_hq_upload = img.resolution()[0].max(img.resolution()[1]) > 256;
                if is_hq_upload {
                    tv_ui.evict_covers_for_vram_budget(5, 47);
                } else if tv_ui.covers.textures.len() >= 48
                    && !tv_ui.covers.textures.contains_key(&url)
                {
                    tv_ui.evict_covers_for_vram_budget(6, 47);
                }
                cover_tex_seq = cover_tex_seq.wrapping_add(1);
                let handle = egui_ctx.load_texture(
                    format!("webos-live-cover-{cover_tex_seq}"),
                    img,
                    WEBOS_COVER_TEXTURE,
                );
                tv_ui.covers.colors.insert(url.clone(), colors);
                tv_ui.covers.textures.insert(url, handle);
            }
            let ver = bridge.version();
            if ver != last_live_version {
                last_live_version = ver;
                tv_ui.live = bridge.snapshot();
                tv_ui.sync_playback_prefs_from_live();
                if let Some(ref np) = tv_ui.live.now_playing {
                    tv_ui.is_playing = np.is_playing;
                    tv_ui.progress_secs = np.position_ms / 1000;
                }
            }
            if tv_ui.lyrics_open {
                tv_ui.trigger_lyrics_fetch();
            }
        }
        let dt = last_tv_tick.elapsed().as_secs_f32();
        last_tv_tick = Instant::now();
        tv_ui.tick(dt);
        let bridge_sync_us = bridge_sync_start
            .elapsed()
            .as_micros()
            .min(u128::from(u32::MAX)) as u32;

        let ui_build_start = Instant::now();
        IN_UI_RUN.with(|flag| flag.set(true));
        let mut full_output = egui_ctx.run_ui(raw_input, |ui| {
            render_tv_ui(ui, &palette, &showcase_info, &mut tv_ui);
        });
        IN_UI_RUN.with(|flag| flag.set(false));
        if tv_ui.page != last_logged_page {
            log_server::push_log(
                "INFO",
                &format!("[UI] Page: {:?} -> {:?}", last_logged_page, tv_ui.page),
            );
            last_logged_page = tv_ui.page;
        }
        if let Some(ref bridge) = live_bridge {
            for cmd in tv_ui.pending_live_commands.drain(..) {
                if let Some(summary) = summarize_live_command(&cmd) {
                    log_server::push_log("INFO", &format!("[ACTION] {summary}"));
                }
                bridge.send(cmd);
            }
        } else {
            tv_ui.pending_live_commands.clear();
        }
        if let Some(cmd) = tv_ui.auth_action_pending.take()
            && let Some(ref auth) = auth_companion
        {
            match cmd {
                TvAuthCommand::SignOut => {
                    log_server::push_log("INFO", "[ACTION] Auth::SignOut");
                    auth.sign_out();
                    if let Some(ref bridge) = live_bridge {
                        bridge.send(LiveCommand::ClearSession);
                    }
                }
                TvAuthCommand::CancelSignIn => {
                    log_server::push_log("INFO", "[ACTION] Auth::CancelSignIn");
                    auth.cancel_sign_in();
                }
            }
        }
        let repaint_delay = full_output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|vp| vp.repaint_delay)
            .unwrap_or(Duration::MAX);
        let effective_delay = if tv_ui.is_animating() || !pending_cover_uploads.is_empty() {
            Duration::ZERO
        } else {
            repaint_delay
        };

        let tex_report = texture_guard.sanitize_textures_delta(&mut full_output.textures_delta);
        if tex_report.over_budget {
            tv_ui.evict_covers_until_under_bytes(12 * 1024 * 1024);
        }
        let delta_tex_uploads = full_output.textures_delta.set.len() as u32;
        vram_tracker.set_tracked_textures(texture_guard.live_texture_count() as u32);
        let ui_build_us = ui_build_start
            .elapsed()
            .as_micros()
            .min(u128::from(u32::MAX)) as u32;

        let tess_start = Instant::now();
        let mut clipped_primitives =
            egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        if gfx.gl_ctx.capabilities.use_u16_indices {
            clipped_primitives = split_primitives_for_u16_indices(clipped_primitives);
        }
        let (draw_calls, vertices, triangles) = count_mesh_stats(&clipped_primitives);
        let tessellate_us = tess_start.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
        let egui_cpu_ms = frame_start.elapsed().as_secs_f32() * 1000.0;

        let _ = take_frame_gpu_counters();
        let gpu_start = Instant::now();
        unsafe {
            gfx.gl_ctx
                .gl
                .viewport(0, 0, drawable_w as i32, drawable_h as i32);
            let bg = palette.window;
            gfx.gl_ctx.gl.clear_color(
                f32::from(bg.r()) / 255.0,
                f32::from(bg.g()) / 255.0,
                f32::from(bg.b()) / 255.0,
                1.0,
            );
            gfx.gl_ctx.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        gfx.painter.paint_and_update_textures(
            [drawable_w, drawable_h],
            full_output.pixels_per_point,
            &clipped_primitives,
            &mut full_output.textures_delta,
        );
        let gpu_draw_us = gpu_start.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
        let gpu_counters = take_frame_gpu_counters();

        frame_idx = frame_idx.saturating_add(1);
        // Calling glGetError() forces a full CPU-GPU pipeline stall on Mali-400.
        // Only sample it during startup verification (frames 1..=3) or when SPOTIFAST_GL_DEBUG=1.
        let gl_errs = if frame_idx <= 3 || gl_debug {
            check_gl_errors(&gfx.gl_ctx.gl)
        } else {
            Vec::new()
        };
        let first_gl_err = gl_errs.first().copied().unwrap_or(0);
        if frame_idx == 1 {
            log_server::push_log(
                "INFO",
                &format!(
                    "First frame rendered ({drawable_w}x{drawable_h}, ppp={ppp:.2}, glGetError=0x{first_gl_err:x}, u16_indices={}, vram_bytes={})",
                    gfx.gl_ctx.capabilities.use_u16_indices,
                    texture_guard.live_vram_bytes(),
                ),
            );
        }
        let lost_context = gl_errs.iter().any(|&e| is_context_lost_error(0, e));
        if lost_context {
            let mut rt = ShellRuntime {
                window: &mut window,
                graphics: &mut graphics,
                vram_tracker: &mut vram_tracker,
                egui_ctx: &egui_ctx,
                palette: &mut palette,
                texture_guard: &mut texture_guard,
                tv_ui: &mut tv_ui,
                power: &power,
                lifecycle: &mut lifecycle,
                pacer: &mut pacer,
                audio_hook: audio_hook.as_ref(),
            };
            dispatch_lifecycle_event(
                &mut rt,
                LifecycleEvent::ContextLost {
                    reason: format!("GL_CONTEXT_LOST (0x{first_gl_err:x})"),
                },
            );
            continue;
        }

        if !screenshot_taken
            && frame_idx >= 3
            && let Some(ref path) = screenshot_path
        {
            save_framebuffer_screenshot(&gfx.gl_ctx.gl, drawable_w as i32, drawable_h as i32, path);
            screenshot_taken = true;
        }

        let swap_start = Instant::now();
        window.swap_buffers();
        let swap_us = swap_start.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;
        let gpu_swap_ms = gpu_start.elapsed().as_secs_f32() * 1000.0;
        let frame_total_ms = frame_start.elapsed().as_secs_f32() * 1000.0;
        let total_us = frame_start.elapsed().as_micros().min(u128::from(u32::MAX)) as u32;

        let frame_end = Instant::now();
        lifecycle.mark_stable_frame();
        pacer.record_repaint_delay(frame_end, effective_delay);
        telemetry.record_repaint_delay(frame_end, effective_delay);
        telemetry.update_vram_stats(
            texture_guard.live_texture_count() as u32,
            texture_guard.live_vram_bytes() as u64,
        );
        let effective_draw_calls = if gpu_counters.draw_calls > 0 {
            gpu_counters.draw_calls
        } else {
            draw_calls
        };
        let effective_triangles = if gpu_counters.triangles > 0 {
            gpu_counters.triangles
        } else {
            triangles
        };
        let effective_tex_uploads = gpu_counters.texture_uploads.max(delta_tex_uploads);
        telemetry.record_phase_sample(FramePhaseSample {
            input_us,
            bridge_sync_us,
            ui_build_us,
            tessellate_us,
            gpu_upload_us: 0,
            gpu_draw_us,
            swap_us,
            total_us,
            draw_calls: effective_draw_calls,
            triangles: effective_triangles,
            u32_to_u16_downcasts: gpu_counters.u32_to_u16_downcasts,
            texture_uploads: effective_tex_uploads,
        });
        telemetry.record_frame(FrameSample {
            frame_total_ms,
            egui_cpu_ms,
            gpu_submit_and_swap_ms: gpu_swap_ms,
            draw_calls: effective_draw_calls,
            vertices,
            triangles: effective_triangles,
        });
        fps_logger.record_frame(frame_total_ms, egui_cpu_ms, gpu_swap_ms);
        fps_logger.maybe_flush(frame_end, tv_ui.page);
        if frame_idx <= 5 || last_telemetry_publish.elapsed() >= Duration::from_secs(1) {
            if cpu_telemetry_enabled || frame_idx <= 3 {
                telemetry.sample_process_cpu(frame_end);
            }
            let snap = telemetry.snapshot(frame_end);
            log_server::set_telemetry_json(snap.to_json_fragment());
            last_telemetry_publish = frame_end;
        }

        if let Some(limit) = auto_quit_frames
            && frame_idx >= limit
        {
            let snap = telemetry.snapshot(frame_end);
            log_server::push_log(
                "INFO",
                &format!(
                    "Auto-quit reached after {frame_idx} rendered frames (avg_frame_ms={:.2}, vram_bytes={}, draw_calls={})",
                    snap.avg_frame_ms, snap.live_vram_bytes, snap.last_draw_calls
                ),
            );
            std::thread::sleep(Duration::from_millis(600));
            let mut rt = ShellRuntime {
                window: &mut window,
                graphics: &mut graphics,
                vram_tracker: &mut vram_tracker,
                egui_ctx: &egui_ctx,
                palette: &mut palette,
                texture_guard: &mut texture_guard,
                tv_ui: &mut tv_ui,
                power: &power,
                lifecycle: &mut lifecycle,
                pacer: &mut pacer,
                audio_hook: audio_hook.as_ref(),
            };
            dispatch_lifecycle_event(&mut rt, LifecycleEvent::TerminateRequested);
        }
    }

    log_server::set_status("shutting_down");
    if let Some(old) = graphics.take() {
        let mut painter = old.painter;
        let gl_arc = old.gl_ctx.gl;
        let gles_lib = old.gl_ctx.gles_lib;
        vram_tracker.release_for_shutdown(
            || painter.destroy(),
            || {
                drop(gl_arc);
                drop(gles_lib);
            },
            || {},
            || {},
            || window.shutdown(),
        );
    } else {
        window.shutdown();
    }
    drop(live_bridge);
    drop(auth_companion);
    Ok(())
}
