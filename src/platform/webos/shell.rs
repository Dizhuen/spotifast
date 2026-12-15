//! LG webOS 3.5 SDL2 + OpenGL ES shell and `egui_glow` event loop.
//!
//! Dynamically loads `libSDL2-2.0.so.0` via `dlopen`/`dlsym` so host `--all-features`
//! builds and tests do not require SDL2 at link time, while on webOS 3.5 the
//! bundled `lib/libSDL2-2.0.so.0` is loaded at runtime.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::Arc;
use std::time::Instant;

use glow::HasContext as _;

use crate::platform::GraphicsCapabilities;
use crate::platform::webos::input::TvInputAdapter;
use crate::platform::webos::power::WebOsPower;

const SDL2_LIB: &CStr = c"libSDL2-2.0.so.0";

const SDL_INIT_VIDEO: u32 = 0x0000_0020;
const SDL_INIT_AUDIO: u32 = 0x0000_0010;
const SDL_INIT_EVENTS: u32 = 0x0000_4000;

const SDL_WINDOW_OPENGL: u32 = 0x0000_0002;
const SDL_WINDOW_FULLSCREEN_DESKTOP: u32 = 0x0000_1001;
const SDL_WINDOWPOS_CENTERED: c_int = 0x2FFF_0000;

const SDL_GL_CONTEXT_MAJOR_VERSION: c_int = 17;
const SDL_GL_CONTEXT_MINOR_VERSION: c_int = 18;
const SDL_GL_CONTEXT_PROFILE_MASK: c_int = 21;
const SDL_GL_CONTEXT_PROFILE_ES: c_int = 4;

const SDL_QUIT: u32 = 0x100;
const SDL_APP_TERMINATING: u32 = 0x101;
const SDL_APP_LOWMEMORY: u32 = 0x102;
const SDL_APP_WILLENTERBACKGROUND: u32 = 0x103;
const SDL_APP_DIDENTERFOREGROUND: u32 = 0x106;
const SDL_KEYDOWN: u32 = 0x300;
const SDL_MOUSEMOTION: u32 = 0x400;
const SDL_MOUSEBUTTONDOWN: u32 = 0x401;
const SDL_MOUSEBUTTONUP: u32 = 0x402;
const SDL_MOUSEWHEEL: u32 = 0x403;

/// SDL2 event union padded to 56 bytes (matches SDL2 ABI on 32-bit and 64-bit).
#[repr(C)]
#[derive(Clone, Copy)]
pub union SdlEvent {
    pub r#type: u32,
    pub key: SdlKeyboardEvent,
    pub motion: SdlMouseMotionEvent,
    pub button: SdlMouseButtonEvent,
    pub wheel: SdlMouseWheelEvent,
    pub padding: [u8; 56],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SdlKeyboardEvent {
    pub r#type: u32,
    pub timestamp: u32,
    pub window_id: u32,
    pub state: u8,
    pub repeat: u8,
    pub padding2: u8,
    pub padding3: u8,
    pub scancode: i32,
    pub sym: i32,
    pub r#mod: u16,
    pub unused: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SdlMouseMotionEvent {
    pub r#type: u32,
    pub timestamp: u32,
    pub window_id: u32,
    pub which: u32,
    pub state: u32,
    pub x: i32,
    pub y: i32,
    pub xrel: i32,
    pub yrel: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SdlMouseButtonEvent {
    pub r#type: u32,
    pub timestamp: u32,
    pub window_id: u32,
    pub which: u32,
    pub button: u8,
    pub state: u8,
    pub clicks: u8,
    pub padding1: u8,
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SdlMouseWheelEvent {
    pub r#type: u32,
    pub timestamp: u32,
    pub window_id: u32,
    pub which: u32,
    pub x: i32,
    pub y: i32,
    pub direction: u32,
}

/// Hints applied before `SDL_Init` on LG webOS 3.5.
pub fn webos_sdl_hints() -> [(&'static str, &'static str); 2] {
    [
        ("SDL_WEBOS_ACCESS_POLICY_KEYS_BACK", "true"),
        ("SDL_WEBOS_ACCESS_POLICY_RIBBON", "false"),
    ]
}

/// Preferred OpenGL ES context versions in fallback order: ES 3.0 then ES 2.0.
pub fn gles_fallback_order() -> [(u8, u8); 2] {
    [(3, 0), (2, 0)]
}

type SdlInitFn = unsafe extern "C" fn(flags: u32) -> c_int;
type SdlQuitFn = unsafe extern "C" fn();
type SdlSetHintFn = unsafe extern "C" fn(name: *const c_char, value: *const c_char) -> c_int;
type SdlGlSetAttributeFn = unsafe extern "C" fn(attr: c_int, value: c_int) -> c_int;
type SdlCreateWindowFn = unsafe extern "C" fn(
    title: *const c_char,
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
    flags: u32,
) -> *mut c_void;
type SdlDestroyWindowFn = unsafe extern "C" fn(window: *mut c_void);
type SdlGlCreateContextFn = unsafe extern "C" fn(window: *mut c_void) -> *mut c_void;
type SdlGlDeleteContextFn = unsafe extern "C" fn(context: *mut c_void);
type SdlGlSetSwapIntervalFn = unsafe extern "C" fn(interval: c_int) -> c_int;
type SdlGlSwapWindowFn = unsafe extern "C" fn(window: *mut c_void);
type SdlGlGetProcAddressFn = unsafe extern "C" fn(proc: *const c_char) -> *const c_void;
type SdlGetWindowSizeFn = unsafe extern "C" fn(window: *mut c_void, w: *mut c_int, h: *mut c_int);
type SdlPollEventFn = unsafe extern "C" fn(event: *mut SdlEvent) -> c_int;
type SdlWaitEventTimeoutFn = unsafe extern "C" fn(event: *mut SdlEvent, timeout: c_int) -> c_int;
type SdlPushEventFn = unsafe extern "C" fn(event: *mut SdlEvent) -> c_int;
type SdlRegisterEventsFn = unsafe extern "C" fn(numevents: c_int) -> u32;
type SdlGetErrorFn = unsafe extern "C" fn() -> *const c_char;

struct Sdl2Api {
    lib: *mut c_void,
    init: SdlInitFn,
    quit: SdlQuitFn,
    set_hint: SdlSetHintFn,
    gl_set_attribute: SdlGlSetAttributeFn,
    create_window: SdlCreateWindowFn,
    destroy_window: SdlDestroyWindowFn,
    gl_create_context: SdlGlCreateContextFn,
    gl_delete_context: SdlGlDeleteContextFn,
    gl_set_swap_interval: SdlGlSetSwapIntervalFn,
    gl_swap_window: SdlGlSwapWindowFn,
    gl_get_proc_address: SdlGlGetProcAddressFn,
    get_window_size: SdlGetWindowSizeFn,
    poll_event: SdlPollEventFn,
    wait_event_timeout: SdlWaitEventTimeoutFn,
    push_event: SdlPushEventFn,
    register_events: SdlRegisterEventsFn,
    get_error: SdlGetErrorFn,
}

impl Drop for Sdl2Api {
    fn drop(&mut self) {
        unsafe {
            if !self.lib.is_null() {
                libc::dlclose(self.lib);
            }
        }
    }
}

impl Sdl2Api {
    fn load() -> Result<Self, String> {
        unsafe {
            let lib = libc::dlopen(SDL2_LIB.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return Err("unable to load libSDL2-2.0.so.0".into());
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let ptr = libc::dlsym(lib, $name.as_ptr());
                    if ptr.is_null() {
                        libc::dlclose(lib);
                        return Err(format!("missing SDL2 symbol: {:?}", $name));
                    }
                    std::mem::transmute::<*mut c_void, $ty>(ptr)
                }};
            }
            Ok(Self {
                lib,
                init: sym!(c"SDL_Init", SdlInitFn),
                quit: sym!(c"SDL_Quit", SdlQuitFn),
                set_hint: sym!(c"SDL_SetHint", SdlSetHintFn),
                gl_set_attribute: sym!(c"SDL_GL_SetAttribute", SdlGlSetAttributeFn),
                create_window: sym!(c"SDL_CreateWindow", SdlCreateWindowFn),
                destroy_window: sym!(c"SDL_DestroyWindow", SdlDestroyWindowFn),
                gl_create_context: sym!(c"SDL_GL_CreateContext", SdlGlCreateContextFn),
                gl_delete_context: sym!(c"SDL_GL_DeleteContext", SdlGlDeleteContextFn),
                gl_set_swap_interval: sym!(c"SDL_GL_SetSwapInterval", SdlGlSetSwapIntervalFn),
                gl_swap_window: sym!(c"SDL_GL_SwapWindow", SdlGlSwapWindowFn),
                gl_get_proc_address: sym!(c"SDL_GL_GetProcAddress", SdlGlGetProcAddressFn),
                get_window_size: sym!(c"SDL_GetWindowSize", SdlGetWindowSizeFn),
                poll_event: sym!(c"SDL_PollEvent", SdlPollEventFn),
                wait_event_timeout: sym!(c"SDL_WaitEventTimeout", SdlWaitEventTimeoutFn),
                push_event: sym!(c"SDL_PushEvent", SdlPushEventFn),
                register_events: sym!(c"SDL_RegisterEvents", SdlRegisterEventsFn),
                get_error: sym!(c"SDL_GetError", SdlGetErrorFn),
            })
        }
    }

    fn last_error(&self) -> String {
        unsafe {
            let ptr = (self.get_error)();
            if ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        }
    }
}

/// Wakes the SDL2 event loop from background threads.
#[derive(Clone)]
pub struct SdlWaker {
    push_event: SdlPushEventFn,
    user_event_type: u32,
}

unsafe impl Send for SdlWaker {}
unsafe impl Sync for SdlWaker {}

impl SdlWaker {
    pub fn wake(&self) {
        let mut ev = SdlEvent { padding: [0u8; 56] };
        ev.r#type = self.user_event_type;
        unsafe {
            let _ = (self.push_event)(&mut ev);
        }
    }
}

/// Entrypoint for the LG webOS 3.5 fullscreen `egui_glow` shell.
pub fn run_webos() -> Result<(), Box<dyn std::error::Error>> {
    let sdl = Sdl2Api::load().map_err(std::io::Error::other)?;
    for (k, v) in webos_sdl_hints() {
        let ck = CString::new(k)?;
        let cv = CString::new(v)?;
        unsafe {
            (sdl.set_hint)(ck.as_ptr(), cv.as_ptr());
        }
    }

    if unsafe { (sdl.init)(SDL_INIT_VIDEO | SDL_INIT_AUDIO | SDL_INIT_EVENTS) } != 0 {
        return Err(format!("SDL_Init failed: {}", sdl.last_error()).into());
    }

    let mut window: *mut c_void = std::ptr::null_mut();
    let mut gl_ctx: *mut c_void = std::ptr::null_mut();
    let mut negotiated = (2_u8, 0_u8);

    for (major, minor) in gles_fallback_order() {
        unsafe {
            (sdl.gl_set_attribute)(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_ES);
            (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MAJOR_VERSION, c_int::from(major));
            (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MINOR_VERSION, c_int::from(minor));
        }
        let w = unsafe {
            (sdl.create_window)(
                c"Spotifast".as_ptr(),
                SDL_WINDOWPOS_CENTERED,
                SDL_WINDOWPOS_CENTERED,
                1920,
                1080,
                SDL_WINDOW_OPENGL | SDL_WINDOW_FULLSCREEN_DESKTOP,
            )
        };
        if w.is_null() {
            continue;
        }
        let ctx = unsafe { (sdl.gl_create_context)(w) };
        if !ctx.is_null() {
            window = w;
            gl_ctx = ctx;
            negotiated = (major, minor);
            break;
        }
        unsafe {
            (sdl.destroy_window)(w);
        }
    }

    if window.is_null() || gl_ctx.is_null() {
        let err = sdl.last_error();
        unsafe { (sdl.quit)() };
        return Err(format!("failed to create webOS GLES context: {err}").into());
    }

    unsafe {
        (sdl.gl_set_swap_interval)(1);
    }

    let gl = Arc::new(unsafe {
        glow::Context::from_loader_function(|name| {
            let Ok(cname) = CString::new(name) else {
                return std::ptr::null();
            };
            (sdl.gl_get_proc_address)(cname.as_ptr())
        })
    });

    let caps = GraphicsCapabilities {
        gl_es_version: negotiated,
        vendor: unsafe { gl.get_parameter_string(glow::VENDOR) },
        renderer: unsafe { gl.get_parameter_string(glow::RENDERER) },
    };
    log::info!(
        "webOS GLES {}.{} initialized: {} / {}",
        caps.gl_es_version.0,
        caps.gl_es_version.1,
        caps.vendor,
        caps.renderer
    );

    let mut painter = egui_glow::Painter::new(Arc::clone(&gl), "", None, false)
        .map_err(|e| std::io::Error::other(format!("egui_glow::Painter::new failed: {e}")))?;

    let egui_ctx = egui::Context::default();
    let power = WebOsPower::new();
    let user_event_type = unsafe { (sdl.register_events)(1) };
    let _waker = SdlWaker {
        push_event: sdl.push_event,
        user_event_type,
    };

    let start = Instant::now();
    let mut running = true;
    let mut in_background = false;
    let mut events_buf: Vec<egui::Event> = Vec::new();
    let mut ev = SdlEvent { padding: [0u8; 56] };

    while running {
        let wait_ms = if in_background { 250 } else { 16 };
        if unsafe { (sdl.wait_event_timeout)(&mut ev, wait_ms) } != 0 {
            loop {
                match unsafe { ev.r#type } {
                    SDL_QUIT | SDL_APP_TERMINATING => running = false,
                    SDL_APP_WILLENTERBACKGROUND => in_background = true,
                    SDL_APP_DIDENTERFOREGROUND => in_background = false,
                    SDL_APP_LOWMEMORY => power.notify_low_memory(),
                    SDL_KEYDOWN => {
                        let key = unsafe { ev.key };
                        if let Some(action) = TvInputAdapter::map_scancode(key.scancode, false)
                            && let Some(egui_key) = TvInputAdapter::to_egui_key(action)
                        {
                            events_buf.push(egui::Event::Key {
                                key: egui_key,
                                physical_key: Some(egui_key),
                                pressed: true,
                                repeat: key.repeat != 0,
                                modifiers: egui::Modifiers::NONE,
                            });
                        }
                    }
                    SDL_MOUSEMOTION => {
                        let m = unsafe { ev.motion };
                        events_buf.push(egui::Event::PointerMoved(egui::pos2(
                            m.x as f32, m.y as f32,
                        )));
                    }
                    SDL_MOUSEBUTTONDOWN | SDL_MOUSEBUTTONUP => {
                        let b = unsafe { ev.button };
                        let pressed = unsafe { ev.r#type } == SDL_MOUSEBUTTONDOWN;
                        if b.button == 1 {
                            events_buf.push(egui::Event::PointerButton {
                                pos: egui::pos2(b.x as f32, b.y as f32),
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            });
                        }
                    }
                    SDL_MOUSEWHEEL => {
                        let w = unsafe { ev.wheel };
                        events_buf.push(egui::Event::MouseWheel {
                            unit: egui::MouseWheelUnit::Line,
                            delta: egui::vec2(w.x as f32, w.y as f32),
                            phase: egui::TouchPhase::Move,
                            source: egui::MouseWheelSource::Unknown,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                    _ => {}
                }
                if unsafe { (sdl.poll_event)(&mut ev) } == 0 {
                    break;
                }
            }
        }

        if !running || in_background {
            continue;
        }

        let mut width = 1920_i32;
        let mut height = 1080_i32;
        unsafe {
            (sdl.get_window_size)(window, &mut width, &mut height);
        }
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width.max(1) as f32, height.max(1) as f32),
            )),
            time: Some(start.elapsed().as_secs_f64()),
            events: std::mem::take(&mut events_buf),
            ..Default::default()
        };

        let mut full_output = egui_ctx.run_ui(raw_input, |ui| {
            #[allow(deprecated)]
            egui::CentralPanel::default().show_inside(ui, |ui| {
                ui.heading("Spotifast for LG webOS 3.5");
                ui.label(format!(
                    "GLES {}.{} ({})",
                    caps.gl_es_version.0, caps.gl_es_version.1, caps.renderer
                ));
            });
        });

        let clipped_primitives =
            egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        unsafe {
            gl.viewport(0, 0, width.max(1), height.max(1));
            gl.clear_color(0.06, 0.06, 0.07, 1.0);
            gl.clear(glow::COLOR_BUFFER_BIT);
        }
        painter.paint_and_update_textures(
            [width.max(1) as u32, height.max(1) as u32],
            full_output.pixels_per_point,
            &clipped_primitives,
            &mut full_output.textures_delta,
        );
        unsafe {
            (sdl.gl_swap_window)(window);
        }
    }

    painter.destroy();
    unsafe {
        (sdl.gl_delete_context)(gl_ctx);
        (sdl.destroy_window)(window);
        (sdl.quit)();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webos_hints_enable_back_key_and_disable_ribbon() {
        let hints = webos_sdl_hints();
        assert_eq!(
            hints,
            [
                ("SDL_WEBOS_ACCESS_POLICY_KEYS_BACK", "true"),
                ("SDL_WEBOS_ACCESS_POLICY_RIBBON", "false"),
            ]
        );
    }

    #[test]
    fn gles_fallback_prefers_3_0_then_2_0() {
        assert_eq!(gles_fallback_order(), [(3, 0), (2, 0)]);
    }
}
