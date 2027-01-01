//! LG webOS 3.5 window initialization, Wayland/EGL environment setup,
//! dynamic SDL2 FFI, and 720p/1080p/4K HiDPI display metrics.
//!
//! Loads LG's native `/usr/lib/libSDL2-2.0.so.0` before any bundled fallback
//! (`WEBOS_CONSTRAINTS.md` §2.1) and negotiates OpenGL ES 2.0 before 3.0.

use std::cell::Cell;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::platform::webos::log_server;

mod ffi;
mod metrics;
#[cfg(test)]
mod tests;

pub use ffi::*;
pub use metrics::*;

/// Owns the SDL2 lifecycle, fullscreen Wayland/EGL window, and OpenGL ES context.
pub struct WebOsWindow {
    sdl: Sdl2Api,
    window: *mut c_void,
    gl_ctx: *mut c_void,
    negotiated_gles: (u8, u8),
    active_profile: GlesAttrProfile,
    last_swap_interval: Cell<c_int>,
    requested_size: (i32, i32),
    cached_window_size: (i32, i32),
    cached_metrics: DisplayMetrics,
}

impl WebOsWindow {
    /// Initializes Wayland/EGL environment, loads SDL2, creates a fullscreen GLES window,
    /// and attaches an OpenGL ES context (`2.0` first, `3.0` fallback).
    pub fn open() -> Result<Self, String> {
        configure_webos_wayland_env();

        let mut sdl_opt: Option<Sdl2Api> = None;
        let mut init_errors: Vec<String> = Vec::new();

        for cand in sdl2_candidate_paths() {
            log_server::set_checkpoint(1);
            let api = match Sdl2Api::load_from_path(&cand) {
                Ok(a) => {
                    log_server::push_log("INFO", &format!("Loaded SDL2 from: {cand}"));
                    a
                }
                Err(e) => {
                    log_server::push_log("WARN", &e);
                    init_errors.push(e);
                    continue;
                }
            };

            log_server::set_checkpoint(2);
            for (k, v) in webos_sdl_hints() {
                let ck = CString::new(k).map_err(|e| e.to_string())?;
                let cv = CString::new(v).map_err(|e| e.to_string())?;
                unsafe {
                    (api.set_hint)(ck.as_ptr(), cv.as_ptr());
                }
            }

            log_server::set_checkpoint(3);
            log_server::push_log(
                "INFO",
                &format!("Calling SDL_Init(SDL_INIT_VIDEO) on {cand}..."),
            );
            if unsafe { (api.init)(SDL_INIT_VIDEO) } == 0 {
                log_server::push_log(
                    "INFO",
                    &format!("SDL_Init(SDL_INIT_VIDEO) succeeded via {cand}"),
                );
                sdl_opt = Some(api);
                break;
            }
            let err = api.last_error();
            log_server::push_log("WARN", &format!("SDL_Init failed on {cand}: {err}"));
            init_errors.push(format!("{cand}: SDL_Init failed: {err}"));
        }

        let sdl = sdl_opt.ok_or_else(|| {
            format!(
                "SDL_Init(SDL_INIT_VIDEO) failed on all candidates: {}",
                init_errors.join(" | ")
            )
        })?;

        let desktop_mode = sdl.desktop_display_mode(0);
        let env_res = std::env::var("SPOTIFAST_WEBOS_RESOLUTION").ok();
        let requested_size = resolve_requested_window_size(desktop_mode, env_res.as_deref());

        let mut window: *mut c_void = std::ptr::null_mut();
        let mut gl_ctx: *mut c_void = std::ptr::null_mut();
        let mut negotiated_gles = (2_u8, 0_u8);
        let mut active_profile = GlesAttrProfile {
            alpha_size: 0,
            accelerated_visual: None,
        };
        let mut attempt_errors: Vec<String> = Vec::new();
        let profiles = gles_attr_profiles(allow_software_gl_env());

        'gles_versions: for (major, minor) in gles_fallback_order() {
            for profile in &profiles {
                log_server::set_checkpoint(4);
                log_server::push_log(
                    "INFO",
                    &format!(
                        "Attempting GLES {major}.{minor} window + context ({}x{}, alpha={}, accel={:?})...",
                        requested_size.0,
                        requested_size.1,
                        profile.alpha_size,
                        profile.accelerated_visual,
                    ),
                );
                Self::set_gles_attributes(&sdl, major, minor, *profile);

                let w = unsafe {
                    (sdl.create_window)(
                        c"Spotifast".as_ptr(),
                        SDL_WINDOWPOS_UNDEFINED,
                        SDL_WINDOWPOS_UNDEFINED,
                        requested_size.0,
                        requested_size.1,
                        SDL_WINDOW_OPENGL
                            | SDL_WINDOW_SHOWN
                            | SDL_WINDOW_FULLSCREEN
                            | SDL_WINDOW_ALLOW_HIGHDPI,
                    )
                };
                if w.is_null() {
                    let err = sdl.last_error();
                    log_server::push_log(
                        "WARN",
                        &format!(
                            "SDL_CreateWindow (GLES {major}.{minor}, alpha={}, accel={:?}) failed: {err}",
                            profile.alpha_size, profile.accelerated_visual
                        ),
                    );
                    attempt_errors.push(format!(
                        "GLES {major}.{minor} window (alpha={}, accel={:?}): {err}",
                        profile.alpha_size, profile.accelerated_visual
                    ));
                    continue;
                }

                log_server::set_checkpoint(5);
                let ctx = unsafe { (sdl.gl_create_context)(w) };
                if !ctx.is_null() {
                    window = w;
                    gl_ctx = ctx;
                    negotiated_gles = (major, minor);
                    active_profile = *profile;
                    log_server::push_log(
                        "INFO",
                        &format!(
                            "SDL_GL_CreateContext succeeded for GLES {major}.{minor} (alpha={}, depth=0, stencil=0, accel={:?})",
                            profile.alpha_size, profile.accelerated_visual
                        ),
                    );
                    break 'gles_versions;
                }

                let err = sdl.last_error();
                log_server::push_log(
                    "WARN",
                    &format!(
                        "SDL_GL_CreateContext (GLES {major}.{minor}, alpha={}, accel={:?}) failed: {err}",
                        profile.alpha_size, profile.accelerated_visual
                    ),
                );
                attempt_errors.push(format!(
                    "GLES {major}.{minor} ctx (alpha={}, accel={:?}): {err}",
                    profile.alpha_size, profile.accelerated_visual
                ));
                unsafe {
                    (sdl.destroy_window)(w);
                }
            }
        }

        if window.is_null() || gl_ctx.is_null() {
            unsafe { (sdl.quit)() };
            return Err(format!(
                "failed to create webOS GLES context: {}",
                attempt_errors.join(" | ")
            ));
        }

        let (cached_window_size, cached_metrics) =
            Self::compute_live_metrics(&sdl, window, requested_size);

        Ok(Self {
            sdl,
            window,
            gl_ctx,
            negotiated_gles,
            active_profile,
            last_swap_interval: Cell::new(1),
            requested_size,
            cached_window_size,
            cached_metrics,
        })
    }

    fn set_gles_attributes(sdl: &Sdl2Api, major: u8, minor: u8, profile: GlesAttrProfile) {
        unsafe {
            if let Some(reset) = sdl.gl_reset_attributes {
                reset();
            } else {
                // SDL2 default "don't care" value when SDL_GL_ResetAttributes is absent.
                (sdl.gl_set_attribute)(SDL_GL_ACCELERATED_VISUAL, -1);
            }
            (sdl.gl_set_attribute)(SDL_GL_RED_SIZE, 8);
            (sdl.gl_set_attribute)(SDL_GL_GREEN_SIZE, 8);
            (sdl.gl_set_attribute)(SDL_GL_BLUE_SIZE, 8);
            (sdl.gl_set_attribute)(SDL_GL_ALPHA_SIZE, profile.alpha_size);
            (sdl.gl_set_attribute)(SDL_GL_DOUBLEBUFFER, 1);
            (sdl.gl_set_attribute)(SDL_GL_DEPTH_SIZE, 0);
            (sdl.gl_set_attribute)(SDL_GL_STENCIL_SIZE, 0);
            if let Some(accel) = profile.accelerated_visual {
                (sdl.gl_set_attribute)(SDL_GL_ACCELERATED_VISUAL, accel);
            }
            (sdl.gl_set_attribute)(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_ES);
            (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MAJOR_VERSION, c_int::from(major));
            (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MINOR_VERSION, c_int::from(minor));
        }
    }

    /// Recreates the OpenGL ES context on the existing window (e.g. after `SDL_RENDER_DEVICE_RESET`).
    pub fn recreate_gl_context(&mut self) -> Result<(u8, u8), String> {
        if !self.gl_ctx.is_null() {
            unsafe {
                (self.sdl.gl_delete_context)(self.gl_ctx);
            }
            self.gl_ctx = std::ptr::null_mut();
        }

        let mut errors = Vec::new();
        let mut profiles = Vec::with_capacity(5);
        profiles.push(self.active_profile);
        for candidate in gles_attr_profiles(allow_software_gl_env()) {
            if candidate != self.active_profile {
                profiles.push(candidate);
            }
        }
        let swap_interval = self.last_swap_interval.get();
        for (major, minor) in gles_fallback_order() {
            for profile in &profiles {
                Self::set_gles_attributes(&self.sdl, major, minor, *profile);
                let ctx = unsafe { (self.sdl.gl_create_context)(self.window) };
                if !ctx.is_null() {
                    self.gl_ctx = ctx;
                    self.negotiated_gles = (major, minor);
                    self.active_profile = *profile;
                    self.make_current()?;
                    let _ = self.set_swap_interval(swap_interval);
                    let _ = self.refresh_metrics();
                    log_server::push_log(
                        "INFO",
                        &format!(
                            "Recreated GLES {major}.{minor} context after device reset (alpha={}, accel={:?})",
                            profile.alpha_size, profile.accelerated_visual
                        ),
                    );
                    return Ok((major, minor));
                }
                let err = self.sdl.last_error();
                errors.push(format!(
                    "GLES {major}.{minor} (alpha={}, accel={:?}): {err}",
                    profile.alpha_size, profile.accelerated_visual
                ));
            }
        }

        Err(format!(
            "failed to recreate GLES context: {}",
            errors.join(" | ")
        ))
    }

    fn compute_live_metrics(
        sdl: &Sdl2Api,
        window: *mut c_void,
        requested_size: (i32, i32),
    ) -> ((i32, i32), DisplayMetrics) {
        let mut w = requested_size.0;
        let mut h = requested_size.1;
        if let Some(get_size) = sdl.get_window_size {
            unsafe {
                get_size(window, &mut w, &mut h);
            }
        }
        let win_size = (w.max(1), h.max(1));

        let mut draw_w = win_size.0;
        let mut draw_h = win_size.1;
        if let Some(get_drawable) = sdl.gl_get_drawable_size {
            unsafe {
                get_drawable(window, &mut draw_w, &mut draw_h);
            }
        }
        let metrics = compute_display_metrics(
            win_size,
            (draw_w, draw_h),
            cached_scale_override(),
            cached_overscan_ratio(),
        );
        (win_size, metrics)
    }

    /// Re-queries SDL window/drawable sizes and updates the cached `DisplayMetrics`.
    ///
    /// Call on resize or context recreation so per-frame [`Self::query_metrics`] stays
    /// zero-FFI and zero-`std::env::var`.
    pub fn refresh_metrics(&mut self) -> DisplayMetrics {
        let (win_size, metrics) =
            Self::compute_live_metrics(&self.sdl, self.window, self.requested_size);
        self.cached_window_size = win_size;
        self.cached_metrics = metrics;
        metrics
    }

    /// Updates the cached window size from a resize event and recomputes cached `DisplayMetrics`.
    pub fn update_cached_window_size(&mut self, w: u32, h: u32) -> DisplayMetrics {
        let win_size = (w.max(1) as i32, h.max(1) as i32);
        let mut draw_w = win_size.0;
        let mut draw_h = win_size.1;
        if let Some(get_drawable) = self.sdl.gl_get_drawable_size {
            unsafe {
                get_drawable(self.window, &mut draw_w, &mut draw_h);
            }
        }
        let metrics = compute_display_metrics(
            win_size,
            (draw_w, draw_h),
            cached_scale_override(),
            cached_overscan_ratio(),
        );
        self.cached_window_size = win_size;
        self.cached_metrics = metrics;
        metrics
    }

    /// Returns the cached `DisplayMetrics` without per-frame `std::env::var` or SDL FFI.
    pub const fn query_metrics(&self) -> DisplayMetrics {
        self.cached_metrics
    }

    /// Returns the cached SDL window size in window coordinates.
    pub const fn window_size(&self) -> (i32, i32) {
        self.cached_window_size
    }

    pub fn swap_buffers(&self) {
        unsafe {
            (self.sdl.gl_swap_window)(self.window);
        }
    }

    pub fn set_swap_interval(&self, interval: c_int) -> Result<(), String> {
        let Some(set_swap) = self.sdl.gl_set_swap_interval else {
            return Err("SDL_GL_SetSwapInterval not available".to_string());
        };
        let rc = unsafe { set_swap(interval) };
        if rc == 0 {
            self.last_swap_interval.set(interval);
            Ok(())
        } else {
            Err(format!(
                "SDL_GL_SetSwapInterval({interval}) failed: {}",
                self.sdl.last_error()
            ))
        }
    }

    pub fn make_current(&self) -> Result<(), String> {
        let Some(make_curr) = self.sdl.gl_make_current else {
            return Err("SDL_GL_MakeCurrent not available".to_string());
        };
        let rc = unsafe { make_curr(self.window, self.gl_ctx) };
        if rc == 0 {
            Ok(())
        } else {
            Err(format!(
                "SDL_GL_MakeCurrent failed: {}",
                self.sdl.last_error()
            ))
        }
    }

    pub fn sdl(&self) -> &Sdl2Api {
        &self.sdl
    }

    pub fn window_ptr(&self) -> *mut c_void {
        self.window
    }

    pub fn negotiated_gles(&self) -> (u8, u8) {
        self.negotiated_gles
    }

    pub fn waker(&self) -> SdlWaker {
        self.sdl.create_waker()
    }

    fn teardown_handles(&mut self) {
        unsafe {
            if !self.gl_ctx.is_null() {
                (self.sdl.gl_delete_context)(self.gl_ctx);
                self.gl_ctx = std::ptr::null_mut();
            }
            if !self.window.is_null() {
                (self.sdl.destroy_window)(self.window);
                self.window = std::ptr::null_mut();
                (self.sdl.quit)();
            }
        }
    }

    /// Shuts down GL context, SDL window, and SDL2 subsystem in strict reverse order.
    pub fn shutdown(mut self) {
        self.teardown_handles();
    }
}

impl Drop for WebOsWindow {
    fn drop(&mut self) {
        self.teardown_handles();
    }
}
