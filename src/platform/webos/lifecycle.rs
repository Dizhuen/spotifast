//! LG webOS 3.5 application lifecycle, graphics context recovery, POSIX signal
//! handling, and strict VRAM/EGL shutdown ordering.
//!
//! Designed for Mali-400 MP (OpenGL ES 2.0 / EGL 1.4 / Wayland) where:
//! - Backgrounding, HDMI input switching, or opening the webOS launcher must
//!   immediately stop all GPU rendering (0 GL calls, long event-wait timeout).
//! - EGL/GLES context loss (`EGL_CONTEXT_LOST`, `SDL_RENDER_DEVICE_RESET`,
//!   `SDL_RENDER_TARGETS_RESET`, `GL_CONTEXT_LOST`, or `SDL_GL_MakeCurrent`
//!   failure) must tear down `egui_glow::Painter`, `Arc<glow::Context>`, and
//!   the SDL GL context in strict order, invalidate all cached `egui` textures,
//!   and recreate them with an infinite-loop guard.
//! - `SIGTERM` / `SIGINT` must trigger a clean shutdown via an async-signal-safe
//!   `AtomicBool` without touching crash-reporting signals owned by
//!   [`super::log_server`] (`SIGSEGV`, `SIGABRT`, `SIGILL`, `SIGBUS`, `SIGFPE`).

use std::sync::atomic::{AtomicBool, Ordering};

use super::log_server;

/// EGL error code indicating the display/context was lost (`EGL_CONTEXT_LOST`).
pub const EGL_CONTEXT_LOST: u32 = 0x300E;

/// OpenGL ES robustness error code (`GL_CONTEXT_LOST` / `GL_CONTEXT_LOST_KHR`).
pub const GL_CONTEXT_LOST: u32 = 0x0507;

/// SDL2 event: render targets were reset and their contents must be recreated.
pub const SDL_RENDER_TARGETS_RESET: u32 = 0x2000;

/// SDL2 event: render device was reset and all textures/contexts must be recreated.
pub const SDL_RENDER_DEVICE_RESET: u32 = 0x2001;

/// Default maximum number of consecutive context-loss recoveries before
/// triggering a graceful shutdown to avoid an infinite recovery loop.
pub const DEFAULT_MAX_CONTEXT_RECOVERIES: u32 = 5;

/// Recommended `SDL_WaitEventTimeout` interval (ms) while active in foreground.
pub const ACTIVE_WAIT_TIMEOUT_MS: i32 = 16;

/// Recommended `SDL_WaitEventTimeout` interval (ms) while paused in background.
pub const BACKGROUND_WAIT_TIMEOUT_MS: i32 = 2000;

static TERMINATION_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Returns `true` if `SIGTERM`, `SIGINT`, or [`request_termination`] has
/// requested a graceful shutdown.
pub fn is_termination_requested() -> bool {
    TERMINATION_REQUESTED.load(Ordering::Acquire)
}

/// Marks termination as requested (safe to call from tests or external threads).
pub fn request_termination() {
    TERMINATION_REQUESTED.store(true, Ordering::Release);
}

extern "C" fn termination_signal_handler(_sig: libc::c_int) {
    // Async-signal-safe: single atomic store, no allocations, no locks, no stdio.
    TERMINATION_REQUESTED.store(true, Ordering::SeqCst);
}

/// Installs async-signal-safe POSIX handlers for `SIGTERM` and `SIGINT`.
///
/// Signals that are already set to `SIG_IGN` (e.g., under `nohup`) remain
/// ignored. Crash signals (`SIGSEGV`, `SIGABRT`, `SIGILL`, `SIGBUS`, `SIGFPE`)
/// are intentionally left untouched because they are owned by [`super::log_server`].
pub fn install_termination_signal_handlers() {
    unsafe {
        for (sig, name) in [(libc::SIGTERM, "SIGTERM"), (libc::SIGINT, "SIGINT")] {
            let mut current: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, std::ptr::null(), &mut current) == 0
                && current.sa_sigaction == libc::SIG_IGN
            {
                log_server::push_log("INFO", &format!("{name} is SIG_IGN; keeping ignored"));
                continue;
            }

            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = termination_signal_handler as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESTART;
            if libc::sigaction(sig, &sa, std::ptr::null_mut()) != 0 {
                log_server::push_log("WARN", &format!("Failed to install {name} handler"));
            }
        }
    }
}

/// Returns `true` if either an EGL error code or a GL error code indicates
/// a lost graphics context (`EGL_CONTEXT_LOST` or `GL_CONTEXT_LOST`).
pub fn is_context_lost_error(egl_err: u32, gl_err: u32) -> bool {
    egl_err == EGL_CONTEXT_LOST || gl_err == GL_CONTEXT_LOST
}

/// High-level webOS application lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleState {
    /// Application is in the foreground with a visible surface and valid GL context.
    Active,
    /// Application is minimized, HDMI input was switched, or the webOS launcher
    /// is open. Rendering is completely halted (0 GPU calls) with a long wait timer.
    BackgroundPaused,
    /// The EGL/GLES context was lost and must be recreated along with
    /// `egui_glow::Painter` and all cached GPU textures.
    ContextLost,
    /// Shutdown has been requested (`SDL_QUIT`, `SDL_APP_TERMINATING`,
    /// `SDL_WINDOWEVENT_CLOSE`, `SIGTERM`, or `SIGINT`).
    ShuttingDown,
}

/// Normalized lifecycle events fed into [`LifecycleController::handle_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleEvent {
    AppWillEnterBackground,
    AppDidEnterBackground,
    AppWillEnterForeground,
    AppDidEnterForeground,
    WindowHidden,
    WindowMinimized,
    WindowExposed,
    WindowRestored,
    WindowFocusLost,
    WindowFocusGained,
    WindowResized { width: i32, height: i32 },
    WindowCloseRequested,
    AppLowMemory,
    ContextLost { reason: String },
    TerminateRequested,
}

/// Deterministic actions emitted by [`LifecycleController::handle_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleAction {
    PauseRendering,
    ResumeRendering { force_full_repaint: bool },
    PauseAudioForBackground,
    ResumeAudioFromForeground,
    ReleaseAudioFocus,
    TrimMemoryCaches,
    RecreateGraphicsContext,
    InvalidateAllTextures,
    ResizeViewport { width: u32, height: u32 },
    BeginShutdown,
}

/// Telemetry counters for webOS lifecycle events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LifecycleStats {
    pub context_recoveries: u32,
    pub background_transitions: u32,
    pub low_memory_events: u32,
}

/// Deterministic finite-state machine controlling webOS app lifecycle,
/// background pausing, context-loss recovery, and graceful shutdown.
#[derive(Debug)]
pub struct LifecycleController {
    state: LifecycleState,
    viewport: (u32, u32),
    consecutive_context_losses: u32,
    max_context_recoveries: u32,
    stats: LifecycleStats,
}

impl Default for LifecycleController {
    fn default() -> Self {
        Self::new(1280, 720)
    }
}

impl LifecycleController {
    /// Creates a new controller starting in [`LifecycleState::Active`].
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            state: LifecycleState::Active,
            viewport: (width.max(1), height.max(1)),
            consecutive_context_losses: 0,
            max_context_recoveries: DEFAULT_MAX_CONTEXT_RECOVERIES,
            stats: LifecycleStats::default(),
        }
    }

    /// Overrides the maximum consecutive context-loss recoveries allowed
    /// before triggering [`LifecycleAction::BeginShutdown`].
    pub fn with_max_context_recoveries(mut self, max_recoveries: u32) -> Self {
        self.max_context_recoveries = max_recoveries;
        self
    }

    pub fn state(&self) -> LifecycleState {
        self.state
    }

    pub fn viewport(&self) -> (u32, u32) {
        self.viewport
    }

    pub fn stats(&self) -> LifecycleStats {
        self.stats
    }

    pub fn consecutive_context_losses(&self) -> u32 {
        self.consecutive_context_losses
    }

    /// Returns `true` only when the application is [`LifecycleState::Active`].
    pub fn should_render(&self) -> bool {
        self.state == LifecycleState::Active
    }

    /// Returns the recommended `SDL_WaitEventTimeout` duration in milliseconds
    /// for the current lifecycle state.
    pub fn recommended_wait_timeout_ms(&self) -> i32 {
        match self.state {
            LifecycleState::Active => ACTIVE_WAIT_TIMEOUT_MS,
            LifecycleState::BackgroundPaused | LifecycleState::ContextLost => {
                BACKGROUND_WAIT_TIMEOUT_MS
            }
            LifecycleState::ShuttingDown => 0,
        }
    }

    /// Processes a single [`LifecycleEvent`] and returns the ordered list of
    /// [`LifecycleAction`]s the shell must execute.
    pub fn handle_event(&mut self, event: LifecycleEvent) -> Vec<LifecycleAction> {
        if self.state == LifecycleState::ShuttingDown {
            return Vec::new();
        }

        match event {
            LifecycleEvent::TerminateRequested | LifecycleEvent::WindowCloseRequested => {
                self.state = LifecycleState::ShuttingDown;
                log_server::push_log("INFO", "Lifecycle transitioning to ShuttingDown");
                vec![
                    LifecycleAction::ReleaseAudioFocus,
                    LifecycleAction::BeginShutdown,
                ]
            }
            LifecycleEvent::AppLowMemory => {
                self.stats.low_memory_events = self.stats.low_memory_events.saturating_add(1);
                log_server::push_log(
                    "WARN",
                    &format!(
                        "Low memory event #{}; trimming caches",
                        self.stats.low_memory_events
                    ),
                );
                vec![LifecycleAction::TrimMemoryCaches]
            }
            LifecycleEvent::AppWillEnterBackground
            | LifecycleEvent::AppDidEnterBackground
            | LifecycleEvent::WindowHidden
            | LifecycleEvent::WindowMinimized
            | LifecycleEvent::WindowFocusLost => {
                if self.state == LifecycleState::Active {
                    self.state = LifecycleState::BackgroundPaused;
                    self.stats.background_transitions =
                        self.stats.background_transitions.saturating_add(1);
                    log_server::push_log(
                        "INFO",
                        &format!(
                            "Lifecycle entering BackgroundPaused (transition #{})",
                            self.stats.background_transitions
                        ),
                    );
                    vec![
                        LifecycleAction::PauseRendering,
                        LifecycleAction::PauseAudioForBackground,
                        LifecycleAction::TrimMemoryCaches,
                    ]
                } else {
                    Vec::new()
                }
            }
            LifecycleEvent::AppWillEnterForeground
            | LifecycleEvent::AppDidEnterForeground
            | LifecycleEvent::WindowExposed
            | LifecycleEvent::WindowRestored
            | LifecycleEvent::WindowFocusGained => {
                if self.state == LifecycleState::BackgroundPaused {
                    self.state = LifecycleState::Active;
                    log_server::push_log("INFO", "Lifecycle resuming Active from BackgroundPaused");
                    vec![
                        LifecycleAction::ResumeRendering {
                            force_full_repaint: true,
                        },
                        LifecycleAction::ResumeAudioFromForeground,
                    ]
                } else {
                    Vec::new()
                }
            }
            LifecycleEvent::WindowResized { width, height } => {
                let w = width.max(1) as u32;
                let h = height.max(1) as u32;
                self.viewport = (w, h);
                vec![LifecycleAction::ResizeViewport {
                    width: w,
                    height: h,
                }]
            }
            LifecycleEvent::ContextLost { reason } => {
                self.consecutive_context_losses = self.consecutive_context_losses.saturating_add(1);
                if self.consecutive_context_losses > self.max_context_recoveries {
                    self.state = LifecycleState::ShuttingDown;
                    log_server::push_log(
                        "ERROR",
                        &format!(
                            "Context lost {} times (limit {}); forcing graceful shutdown. Last reason: {reason}",
                            self.consecutive_context_losses, self.max_context_recoveries
                        ),
                    );
                    return vec![LifecycleAction::BeginShutdown];
                }

                self.state = LifecycleState::ContextLost;
                log_server::push_log(
                    "WARN",
                    &format!(
                        "Graphics context lost (attempt {}/{}): {reason}",
                        self.consecutive_context_losses, self.max_context_recoveries
                    ),
                );
                vec![
                    LifecycleAction::PauseRendering,
                    LifecycleAction::InvalidateAllTextures,
                    LifecycleAction::RecreateGraphicsContext,
                ]
            }
        }
    }

    /// Marks the graphics context and `egui_glow::Painter` as successfully
    /// recreated, returning [`LifecycleAction::ResumeRendering`] if the
    /// controller was in [`LifecycleState::ContextLost`].
    pub fn mark_context_restored(&mut self) -> Vec<LifecycleAction> {
        if self.state != LifecycleState::ContextLost {
            return Vec::new();
        }
        self.stats.context_recoveries = self.stats.context_recoveries.saturating_add(1);
        self.state = LifecycleState::Active;
        log_server::push_log(
            "INFO",
            &format!(
                "Graphics context restored (total recoveries: {})",
                self.stats.context_recoveries
            ),
        );
        vec![LifecycleAction::ResumeRendering {
            force_full_repaint: true,
        }]
    }

    /// Resets the consecutive context-loss counter after a frame renders and
    /// swaps cleanly without context errors.
    pub fn mark_stable_frame(&mut self) {
        if self.state == LifecycleState::Active {
            self.consecutive_context_losses = 0;
        }
    }
}

/// Ordered steps executed by [`VramShutdownTracker`] to prevent VRAM leaks and
/// EGL/SDL2 use-after-free on context loss or process exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeardownStep {
    DestroyPainter,
    DropGlowContext,
    DeleteSdlGlContext,
    DestroySdlWindow,
    QuitSdl,
}

/// Enforces the strict GPU/SDL2 resource release protocol:
/// 1. `egui_glow::Painter::destroy()` (frees VAO/VBO/EBO/programs/textures)
/// 2. Drop `Arc<glow::Context>`
/// 3. `SDL_GL_DeleteContext`
/// 4. `SDL_DestroyWindow` (shutdown only)
/// 5. `SDL_Quit` (shutdown only)
#[derive(Debug, Default)]
pub struct VramShutdownTracker {
    painter_alive: bool,
    gl_arc_alive: bool,
    sdl_gl_ctx_alive: bool,
    sdl_window_alive: bool,
    sdl_initialized: bool,
    tracked_textures: u32,
    teardown_history: Vec<TeardownStep>,
}

impl VramShutdownTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mark_sdl_initialized(&mut self) {
        self.sdl_initialized = true;
    }

    pub fn mark_window_created(&mut self) {
        self.sdl_window_alive = true;
    }

    pub fn mark_gl_context_created(&mut self) {
        self.sdl_gl_ctx_alive = true;
    }

    pub fn mark_gl_arc_created(&mut self) {
        self.gl_arc_alive = true;
    }

    pub fn mark_painter_created(&mut self) {
        self.painter_alive = true;
    }

    pub fn set_tracked_textures(&mut self, count: u32) {
        self.tracked_textures = count;
    }

    pub fn tracked_textures(&self) -> u32 {
        self.tracked_textures
    }

    pub fn teardown_history(&self) -> &[TeardownStep] {
        &self.teardown_history
    }

    /// Returns `true` if any GPU, GL, or SDL2 resource is still marked alive.
    pub fn has_live_resources(&self) -> bool {
        self.painter_alive
            || self.gl_arc_alive
            || self.sdl_gl_ctx_alive
            || self.sdl_window_alive
            || self.sdl_initialized
    }

    /// Releases `Painter` -> `Arc<glow::Context>` -> `SDL_GL_DeleteContext`
    /// in strict order for context-loss recovery while keeping the SDL window
    /// and SDL subsystem alive.
    pub fn release_for_context_loss<FP, FG, FC>(
        &mut self,
        destroy_painter: FP,
        drop_gl_arc: FG,
        delete_sdl_gl_ctx: FC,
    ) where
        FP: FnOnce(),
        FG: FnOnce(),
        FC: FnOnce(),
    {
        if self.painter_alive {
            destroy_painter();
            self.painter_alive = false;
            self.tracked_textures = 0;
            self.teardown_history.push(TeardownStep::DestroyPainter);
        }
        if self.gl_arc_alive {
            debug_assert!(!self.painter_alive);
            drop_gl_arc();
            self.gl_arc_alive = false;
            self.teardown_history.push(TeardownStep::DropGlowContext);
        }
        if self.sdl_gl_ctx_alive {
            debug_assert!(!self.gl_arc_alive);
            delete_sdl_gl_ctx();
            self.sdl_gl_ctx_alive = false;
            self.teardown_history.push(TeardownStep::DeleteSdlGlContext);
        }
    }

    /// Releases all GPU and SDL2 resources in strict teardown order on exit:
    /// `Painter` -> `Arc<glow::Context>` -> `SDL_GL_DeleteContext` ->
    /// `SDL_DestroyWindow` -> `SDL_Quit`.
    pub fn release_for_shutdown<FP, FG, FC, FW, FQ>(
        &mut self,
        destroy_painter: FP,
        drop_gl_arc: FG,
        delete_sdl_gl_ctx: FC,
        destroy_window: FW,
        quit_sdl: FQ,
    ) where
        FP: FnOnce(),
        FG: FnOnce(),
        FC: FnOnce(),
        FW: FnOnce(),
        FQ: FnOnce(),
    {
        self.release_for_context_loss(destroy_painter, drop_gl_arc, delete_sdl_gl_ctx);

        if self.sdl_window_alive {
            debug_assert!(!self.sdl_gl_ctx_alive);
            destroy_window();
            self.sdl_window_alive = false;
            self.teardown_history.push(TeardownStep::DestroySdlWindow);
        }
        if self.sdl_initialized {
            debug_assert!(!self.sdl_window_alive);
            quit_sdl();
            self.sdl_initialized = false;
            self.teardown_history.push(TeardownStep::QuitSdl);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_to_background_and_back_via_app_events() {
        let mut ctrl = LifecycleController::new(1280, 720);
        assert_eq!(ctrl.state(), LifecycleState::Active);
        assert!(ctrl.should_render());
        assert_eq!(ctrl.recommended_wait_timeout_ms(), ACTIVE_WAIT_TIMEOUT_MS);

        let actions = ctrl.handle_event(LifecycleEvent::AppWillEnterBackground);
        assert_eq!(
            actions,
            vec![
                LifecycleAction::PauseRendering,
                LifecycleAction::PauseAudioForBackground,
                LifecycleAction::TrimMemoryCaches,
            ]
        );
        assert_eq!(ctrl.state(), LifecycleState::BackgroundPaused);
        assert!(!ctrl.should_render());
        assert_eq!(
            ctrl.recommended_wait_timeout_ms(),
            BACKGROUND_WAIT_TIMEOUT_MS
        );
        assert_eq!(ctrl.stats().background_transitions, 1);

        // Duplicate background event is idempotent.
        assert!(
            ctrl.handle_event(LifecycleEvent::AppDidEnterBackground)
                .is_empty()
        );
        assert_eq!(ctrl.stats().background_transitions, 1);

        let resume = ctrl.handle_event(LifecycleEvent::AppDidEnterForeground);
        assert_eq!(
            resume,
            vec![
                LifecycleAction::ResumeRendering {
                    force_full_repaint: true,
                },
                LifecycleAction::ResumeAudioFromForeground,
            ]
        );
        assert_eq!(ctrl.state(), LifecycleState::Active);
        assert!(ctrl.should_render());
    }

    #[test]
    fn hdmi_input_switch_via_window_hidden_focus_lost_and_exposed_restored() {
        let mut ctrl = LifecycleController::new(1280, 720);

        let hide_actions = ctrl.handle_event(LifecycleEvent::WindowHidden);
        assert_eq!(
            hide_actions,
            vec![
                LifecycleAction::PauseRendering,
                LifecycleAction::PauseAudioForBackground,
                LifecycleAction::TrimMemoryCaches,
            ]
        );
        assert_eq!(ctrl.state(), LifecycleState::BackgroundPaused);

        // Focus loss while already paused is a no-op.
        assert!(
            ctrl.handle_event(LifecycleEvent::WindowFocusLost)
                .is_empty()
        );

        let expose_actions = ctrl.handle_event(LifecycleEvent::WindowExposed);
        assert_eq!(
            expose_actions,
            vec![
                LifecycleAction::ResumeRendering {
                    force_full_repaint: true,
                },
                LifecycleAction::ResumeAudioFromForeground,
            ]
        );
        assert_eq!(ctrl.state(), LifecycleState::Active);

        // Focus-lost-only HDMI switch followed by WindowRestored.
        let focus_lost = ctrl.handle_event(LifecycleEvent::WindowFocusLost);
        assert_eq!(
            focus_lost,
            vec![
                LifecycleAction::PauseRendering,
                LifecycleAction::PauseAudioForBackground,
                LifecycleAction::TrimMemoryCaches,
            ]
        );
        assert_eq!(ctrl.state(), LifecycleState::BackgroundPaused);

        let restored = ctrl.handle_event(LifecycleEvent::WindowRestored);
        assert_eq!(
            restored,
            vec![
                LifecycleAction::ResumeRendering {
                    force_full_repaint: true,
                },
                LifecycleAction::ResumeAudioFromForeground,
            ]
        );
        assert_eq!(ctrl.state(), LifecycleState::Active);
        assert_eq!(ctrl.stats().background_transitions, 2);
    }

    #[test]
    fn context_lost_and_successful_recovery() {
        let mut ctrl = LifecycleController::new(1280, 720);

        let actions = ctrl.handle_event(LifecycleEvent::ContextLost {
            reason: "EGL_CONTEXT_LOST (0x300E)".to_string(),
        });
        assert_eq!(
            actions,
            vec![
                LifecycleAction::PauseRendering,
                LifecycleAction::InvalidateAllTextures,
                LifecycleAction::RecreateGraphicsContext,
            ]
        );
        assert_eq!(ctrl.state(), LifecycleState::ContextLost);
        assert!(!ctrl.should_render());
        assert_eq!(ctrl.consecutive_context_losses(), 1);

        // Foreground events must not bypass ContextLost.
        assert!(
            ctrl.handle_event(LifecycleEvent::AppDidEnterForeground)
                .is_empty()
        );
        assert_eq!(ctrl.state(), LifecycleState::ContextLost);

        let restored = ctrl.mark_context_restored();
        assert_eq!(
            restored,
            vec![LifecycleAction::ResumeRendering {
                force_full_repaint: true,
            }]
        );
        assert_eq!(ctrl.state(), LifecycleState::Active);
        assert!(ctrl.should_render());
        assert_eq!(ctrl.stats().context_recoveries, 1);

        // Stable frame resets the consecutive loss counter.
        ctrl.mark_stable_frame();
        assert_eq!(ctrl.consecutive_context_losses(), 0);
    }

    #[test]
    fn context_lost_loop_protection_triggers_shutdown_after_max_attempts() {
        let mut ctrl = LifecycleController::new(1280, 720).with_max_context_recoveries(5);

        for attempt in 1..=5 {
            let actions = ctrl.handle_event(LifecycleEvent::ContextLost {
                reason: format!("attempt {attempt}"),
            });
            assert_eq!(
                actions,
                vec![
                    LifecycleAction::PauseRendering,
                    LifecycleAction::InvalidateAllTextures,
                    LifecycleAction::RecreateGraphicsContext,
                ]
            );
            assert_eq!(ctrl.state(), LifecycleState::ContextLost);
        }

        // 6th consecutive context loss exceeds max=5 and forces BeginShutdown.
        let overflow = ctrl.handle_event(LifecycleEvent::ContextLost {
            reason: "attempt 6".to_string(),
        });
        assert_eq!(overflow, vec![LifecycleAction::BeginShutdown]);
        assert_eq!(ctrl.state(), LifecycleState::ShuttingDown);
    }

    #[test]
    fn low_memory_trims_caches_and_updates_telemetry() {
        let mut ctrl = LifecycleController::new(1280, 720);
        let actions = ctrl.handle_event(LifecycleEvent::AppLowMemory);
        assert_eq!(actions, vec![LifecycleAction::TrimMemoryCaches]);
        assert_eq!(ctrl.stats().low_memory_events, 1);
        assert_eq!(ctrl.state(), LifecycleState::Active);
    }

    #[test]
    fn terminate_requested_takes_priority_over_all_other_states_and_events() {
        for initial_event in [
            None,
            Some(LifecycleEvent::AppWillEnterBackground),
            Some(LifecycleEvent::ContextLost {
                reason: "GL_CONTEXT_LOST".to_string(),
            }),
        ] {
            let mut ctrl = LifecycleController::new(1280, 720);
            if let Some(ev) = initial_event {
                let _ = ctrl.handle_event(ev);
            }

            let term = ctrl.handle_event(LifecycleEvent::TerminateRequested);
            assert_eq!(
                term,
                vec![
                    LifecycleAction::ReleaseAudioFocus,
                    LifecycleAction::BeginShutdown,
                ]
            );
            assert_eq!(ctrl.state(), LifecycleState::ShuttingDown);
            assert_eq!(ctrl.recommended_wait_timeout_ms(), 0);

            // Once ShuttingDown, all subsequent events are ignored.
            assert!(
                ctrl.handle_event(LifecycleEvent::AppDidEnterForeground)
                    .is_empty()
            );
            assert!(
                ctrl.handle_event(LifecycleEvent::ContextLost {
                    reason: "late".to_string(),
                })
                .is_empty()
            );
            assert_eq!(ctrl.state(), LifecycleState::ShuttingDown);
        }
    }

    #[test]
    fn window_resized_clamps_minimum_dimensions() {
        let mut ctrl = LifecycleController::new(1280, 720);
        let actions = ctrl.handle_event(LifecycleEvent::WindowResized {
            width: 0,
            height: -10,
        });
        assert_eq!(
            actions,
            vec![LifecycleAction::ResizeViewport {
                width: 1,
                height: 1,
            }]
        );
        assert_eq!(ctrl.viewport(), (1, 1));
    }

    #[test]
    fn vram_shutdown_tracker_enforces_strict_release_order() {
        let mut tracker = VramShutdownTracker::new();
        tracker.mark_sdl_initialized();
        tracker.mark_window_created();
        tracker.mark_gl_context_created();
        tracker.mark_gl_arc_created();
        tracker.mark_painter_created();
        tracker.set_tracked_textures(12);
        assert!(tracker.has_live_resources());

        let order = std::cell::RefCell::new(Vec::new());
        tracker.release_for_context_loss(
            || order.borrow_mut().push("painter.destroy"),
            || order.borrow_mut().push("drop(gl)"),
            || order.borrow_mut().push("SDL_GL_DeleteContext"),
        );
        assert_eq!(
            *order.borrow(),
            vec!["painter.destroy", "drop(gl)", "SDL_GL_DeleteContext"]
        );
        assert_eq!(tracker.tracked_textures(), 0);
        assert!(tracker.has_live_resources());

        // Recreate GL resources after context recovery, then run full shutdown.
        tracker.mark_gl_context_created();
        tracker.mark_gl_arc_created();
        tracker.mark_painter_created();

        let shutdown_order = std::cell::RefCell::new(Vec::new());
        tracker.release_for_shutdown(
            || shutdown_order.borrow_mut().push("painter.destroy"),
            || shutdown_order.borrow_mut().push("drop(gl)"),
            || shutdown_order.borrow_mut().push("SDL_GL_DeleteContext"),
            || shutdown_order.borrow_mut().push("SDL_DestroyWindow"),
            || shutdown_order.borrow_mut().push("SDL_Quit"),
        );
        assert_eq!(
            *shutdown_order.borrow(),
            vec![
                "painter.destroy",
                "drop(gl)",
                "SDL_GL_DeleteContext",
                "SDL_DestroyWindow",
                "SDL_Quit",
            ]
        );
        assert!(!tracker.has_live_resources());
        assert_eq!(
            tracker.teardown_history(),
            &[
                TeardownStep::DestroyPainter,
                TeardownStep::DropGlowContext,
                TeardownStep::DeleteSdlGlContext,
                TeardownStep::DestroyPainter,
                TeardownStep::DropGlowContext,
                TeardownStep::DeleteSdlGlContext,
                TeardownStep::DestroySdlWindow,
                TeardownStep::QuitSdl,
            ]
        );
    }

    #[test]
    fn context_lost_error_detection_and_signal_flag() {
        assert!(is_context_lost_error(EGL_CONTEXT_LOST, 0));
        assert!(is_context_lost_error(0, GL_CONTEXT_LOST));
        assert!(!is_context_lost_error(0, 0));

        TERMINATION_REQUESTED.store(false, Ordering::SeqCst);
        assert!(!is_termination_requested());
        request_termination();
        assert!(is_termination_requested());
        TERMINATION_REQUESTED.store(false, Ordering::SeqCst);
    }
}
