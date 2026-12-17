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

pub const SDL_INIT_VIDEO: u32 = 0x0000_0020;

pub const SDL_WINDOW_FULLSCREEN: u32 = 0x0000_0001;
pub const SDL_WINDOW_OPENGL: u32 = 0x0000_0002;
pub const SDL_WINDOW_SHOWN: u32 = 0x0000_0004;
pub const SDL_WINDOW_FULLSCREEN_DESKTOP: u32 = SDL_WINDOW_FULLSCREEN | 0x0000_1000;
pub const SDL_WINDOW_ALLOW_HIGHDPI: u32 = 0x0000_2000;
pub const SDL_WINDOWPOS_UNDEFINED: c_int = 0x1FFF_0000;

pub const SDL_GL_RED_SIZE: c_int = 0;
pub const SDL_GL_GREEN_SIZE: c_int = 1;
pub const SDL_GL_BLUE_SIZE: c_int = 2;
pub const SDL_GL_ALPHA_SIZE: c_int = 3;
pub const SDL_GL_DOUBLEBUFFER: c_int = 5;
pub const SDL_GL_DEPTH_SIZE: c_int = 6;
pub const SDL_GL_STENCIL_SIZE: c_int = 7;
pub const SDL_GL_ACCELERATED_VISUAL: c_int = 15;
pub const SDL_GL_CONTEXT_MAJOR_VERSION: c_int = 17;
pub const SDL_GL_CONTEXT_MINOR_VERSION: c_int = 18;
pub const SDL_GL_CONTEXT_PROFILE_MASK: c_int = 21;
pub const SDL_GL_CONTEXT_PROFILE_ES: c_int = 4;

pub const SDL_QUIT: u32 = 0x100;
pub const SDL_APP_TERMINATING: u32 = 0x101;
pub const SDL_APP_LOWMEMORY: u32 = 0x102;
pub const SDL_APP_WILLENTERBACKGROUND: u32 = 0x103;
pub const SDL_APP_DIDENTERBACKGROUND: u32 = 0x104;
pub const SDL_APP_WILLENTERFOREGROUND: u32 = 0x105;
pub const SDL_APP_DIDENTERFOREGROUND: u32 = 0x106;

pub const SDL_WINDOWEVENT: u32 = 0x200;
pub const SDL_WINDOWEVENT_SHOWN: u8 = 1;
pub const SDL_WINDOWEVENT_HIDDEN: u8 = 2;
pub const SDL_WINDOWEVENT_EXPOSED: u8 = 3;
pub const SDL_WINDOWEVENT_MOVED: u8 = 4;
pub const SDL_WINDOWEVENT_RESIZED: u8 = 5;
pub const SDL_WINDOWEVENT_SIZE_CHANGED: u8 = 6;
pub const SDL_WINDOWEVENT_MINIMIZED: u8 = 7;
pub const SDL_WINDOWEVENT_MAXIMIZED: u8 = 8;
pub const SDL_WINDOWEVENT_RESTORED: u8 = 9;
pub const SDL_WINDOWEVENT_ENTER: u8 = 10;
pub const SDL_WINDOWEVENT_LEAVE: u8 = 11;
pub const SDL_WINDOWEVENT_FOCUS_GAINED: u8 = 12;
pub const SDL_WINDOWEVENT_FOCUS_LOST: u8 = 13;
pub const SDL_WINDOWEVENT_CLOSE: u8 = 14;

pub const SDL_KEYDOWN: u32 = 0x300;
pub const SDL_KEYUP: u32 = 0x301;
pub const SDL_TEXTINPUT: u32 = 0x303;
pub const SDL_MOUSEMOTION: u32 = 0x400;
pub const SDL_MOUSEBUTTONDOWN: u32 = 0x401;
pub const SDL_MOUSEBUTTONUP: u32 = 0x402;
pub const SDL_MOUSEWHEEL: u32 = 0x403;

pub const SDL_RENDER_TARGETS_RESET: u32 = 0x2000;
pub const SDL_RENDER_DEVICE_RESET: u32 = 0x2001;

pub const DEFAULT_WINDOW_WIDTH: i32 = 1280;
pub const DEFAULT_WINDOW_HEIGHT: i32 = 720;
const MIN_SAFE_WIDTH: i32 = 640;
const MIN_SAFE_HEIGHT: i32 = 480;
const MAX_SAFE_WIDTH: i32 = 3840;
const MAX_SAFE_HEIGHT: i32 = 2160;
const MIN_SCALE_OVERRIDE: f32 = 0.5;
const MAX_SCALE_OVERRIDE: f32 = 4.0;
const MAX_OVERSCAN_RATIO: f32 = 0.15;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlDisplayMode {
    pub format: u32,
    pub w: c_int,
    pub h: c_int,
    pub refresh_rate: c_int,
    pub driverdata: *mut c_void,
}

impl Default for SdlDisplayMode {
    fn default() -> Self {
        Self {
            format: 0,
            w: 0,
            h: 0,
            refresh_rate: 0,
            driverdata: std::ptr::null_mut(),
        }
    }
}

/// SDL2 event union padded to 64 bytes (matches SDL2 ABI on 32-bit and 64-bit).
#[repr(C)]
#[derive(Clone, Copy)]
pub union SdlEvent {
    pub r#type: u32,
    pub window: SdlWindowEvent,
    pub key: SdlKeyboardEvent,
    pub text: SdlTextInputEvent,
    pub motion: SdlMouseMotionEvent,
    pub button: SdlMouseButtonEvent,
    pub wheel: SdlMouseWheelEvent,
    pub padding: [u8; 64],
}

impl Default for SdlEvent {
    fn default() -> Self {
        Self { padding: [0u8; 64] }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlWindowEvent {
    pub r#type: u32,
    pub timestamp: u32,
    pub window_id: u32,
    pub event: u8,
    pub padding1: u8,
    pub padding2: u8,
    pub padding3: u8,
    pub data1: i32,
    pub data2: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlTextInputEvent {
    pub r#type: u32,
    pub timestamp: u32,
    pub window_id: u32,
    pub text: [u8; 32],
}

/// Normalized keyboard event decoded from either standard SDL2 ABI or LG webOS 3.5's
/// patched `/usr/lib/libSDL2-2.0.so.0` (which inserts a 4-byte field before `state`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedSdlKey {
    pub scancode: i32,
    pub sym: i32,
    pub r#mod: u16,
    pub state: u8,
    pub repeat: u8,
    pub webos_shifted_abi: bool,
}

const SDL_KEY_ABI_UNKNOWN: u8 = 0;
const SDL_KEY_ABI_STANDARD: u8 = 1;
const SDL_KEY_ABI_WEBOS_SHIFTED: u8 = 2;

static LATCHED_SDL_KEY_ABI: AtomicU8 = AtomicU8::new(SDL_KEY_ABI_UNKNOWN);

/// Explicit ABI hint for stateless decoding via [`DecodedSdlKey::from_sdl_event_with_hint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdlKeyAbiHint {
    Auto,
    Standard,
    WebOsShifted,
}

impl DecodedSdlKey {
    /// Detects whether raw `SDL_KeyboardEvent` bytes decisively match the LG webOS 3.5
    /// +4-byte shifted ABI (`Some(true)`) or standard SDL2 ABI (`Some(false)`).
    fn detect_webos_abi(raw: &[u8; 64]) -> Option<bool> {
        let std_state = raw[12];
        let std_scancode = i32::from_ne_bytes([raw[16], raw[17], raw[18], raw[19]]);
        let wos_scancode = i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]);

        // On LG webOS 3.5 `/usr/lib/libSDL2-2.0.so.0`, bytes 16..20 hold `state` (0/1),
        // `repeat` (0/1), and 2 uninitialized padding bytes (observed on real TV as 0x8080,
        // 0x0000, or 0x00ff -> 0x00ff0001), while `keysym.scancode` starts at byte 20 and
        // `keysym.sym` at byte 24. Standard SDL2 USB-HID scancodes live in 4..=512 (never
        // <= 1, negative, > 512, or 0x0100/0x0101/0x0200 state+repeat with a valid shifted scancode).
        let looks_like_webos_abi = (!(4..=512).contains(&std_scancode)
            || matches!(std_scancode, 0x0100 | 0x0101 | 0x0200))
            && (4..=1024).contains(&wos_scancode);

        if looks_like_webos_abi {
            Some(true)
        } else if (4..=512).contains(&std_scancode) && (std_state == 0 || std_state == 1) {
            Some(false)
        } else {
            None
        }
    }

    /// Statelessly decodes an `SDL_KeyboardEvent` using the provided [`SdlKeyAbiHint`].
    #[must_use]
    pub fn from_sdl_event_with_hint(ev: &SdlEvent, abi_hint: SdlKeyAbiHint) -> Self {
        let raw = unsafe { ev.padding };
        let use_webos = match abi_hint {
            SdlKeyAbiHint::Standard => false,
            SdlKeyAbiHint::WebOsShifted => true,
            SdlKeyAbiHint::Auto => Self::detect_webos_abi(&raw).unwrap_or(false),
        };

        if use_webos {
            Self {
                scancode: i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]),
                sym: i32::from_ne_bytes([raw[24], raw[25], raw[26], raw[27]]),
                r#mod: u16::from_ne_bytes([raw[28], raw[29]]),
                state: raw[16],
                repeat: raw[17],
                webos_shifted_abi: true,
            }
        } else {
            Self {
                scancode: i32::from_ne_bytes([raw[16], raw[17], raw[18], raw[19]]),
                sym: i32::from_ne_bytes([raw[20], raw[21], raw[22], raw[23]]),
                r#mod: u16::from_ne_bytes([raw[24], raw[25]]),
                state: raw[12],
                repeat: raw[13],
                webos_shifted_abi: false,
            }
        }
    }

    /// Decodes an `SDL_KeyboardEvent`, latching the detected ABI once on the first
    /// decisive `SDL_KEYDOWN` event so uninitialized padding bytes on later events
    /// can never flip the ABI classification.
    #[must_use]
    pub fn from_sdl_event(ev: &SdlEvent) -> Self {
        let hint = match LATCHED_SDL_KEY_ABI.load(Ordering::Relaxed) {
            SDL_KEY_ABI_STANDARD => SdlKeyAbiHint::Standard,
            SDL_KEY_ABI_WEBOS_SHIFTED => SdlKeyAbiHint::WebOsShifted,
            _ => {
                let raw = unsafe { ev.padding };
                let ev_type = u32::from_ne_bytes([raw[0], raw[1], raw[2], raw[3]]);
                if let Some(is_webos) = Self::detect_webos_abi(&raw) {
                    if ev_type == SDL_KEYDOWN {
                        let latched = if is_webos {
                            SDL_KEY_ABI_WEBOS_SHIFTED
                        } else {
                            SDL_KEY_ABI_STANDARD
                        };
                        let _ = LATCHED_SDL_KEY_ABI.compare_exchange(
                            SDL_KEY_ABI_UNKNOWN,
                            latched,
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        );
                    }
                    if is_webos {
                        SdlKeyAbiHint::WebOsShifted
                    } else {
                        SdlKeyAbiHint::Standard
                    }
                } else {
                    SdlKeyAbiHint::Auto
                }
            }
        };
        Self::from_sdl_event_with_hint(ev, hint)
    }

    #[cfg(test)]
    fn reset_abi_latch() {
        LATCHED_SDL_KEY_ABI.store(SDL_KEY_ABI_UNKNOWN, Ordering::Relaxed);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdlMouseWheelEvent {
    pub r#type: u32,
    pub timestamp: u32,
    pub window_id: u32,
    pub which: u32,
    pub x: i32,
    pub y: i32,
    pub direction: u32,
}

pub type SdlInitFn = unsafe extern "C" fn(flags: u32) -> c_int;
pub type SdlQuitFn = unsafe extern "C" fn();
pub type SdlSetHintFn = unsafe extern "C" fn(name: *const c_char, value: *const c_char) -> c_int;
pub type SdlGlSetAttributeFn = unsafe extern "C" fn(attr: c_int, value: c_int) -> c_int;
pub type SdlGlResetAttributesFn = unsafe extern "C" fn();
pub type SdlCreateWindowFn = unsafe extern "C" fn(
    title: *const c_char,
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
    flags: u32,
) -> *mut c_void;
pub type SdlDestroyWindowFn = unsafe extern "C" fn(window: *mut c_void);
pub type SdlGlCreateContextFn = unsafe extern "C" fn(window: *mut c_void) -> *mut c_void;
pub type SdlGlDeleteContextFn = unsafe extern "C" fn(context: *mut c_void);
pub type SdlGlMakeCurrentFn =
    unsafe extern "C" fn(window: *mut c_void, context: *mut c_void) -> c_int;
pub type SdlGlSetSwapIntervalFn = unsafe extern "C" fn(interval: c_int) -> c_int;
pub type SdlGlSwapWindowFn = unsafe extern "C" fn(window: *mut c_void);
pub type SdlGlGetProcAddressFn = unsafe extern "C" fn(proc: *const c_char) -> *const c_void;
pub type SdlGetWindowSizeFn =
    unsafe extern "C" fn(window: *mut c_void, w: *mut c_int, h: *mut c_int);
pub type SdlGlGetDrawableSizeFn =
    unsafe extern "C" fn(window: *mut c_void, w: *mut c_int, h: *mut c_int);
pub type SdlGetCurrentDisplayModeFn =
    unsafe extern "C" fn(display_index: c_int, mode: *mut SdlDisplayMode) -> c_int;
pub type SdlGetDesktopDisplayModeFn =
    unsafe extern "C" fn(display_index: c_int, mode: *mut SdlDisplayMode) -> c_int;
pub type SdlPollEventFn = unsafe extern "C" fn(event: *mut SdlEvent) -> c_int;
pub type SdlWaitEventTimeoutFn =
    unsafe extern "C" fn(event: *mut SdlEvent, timeout: c_int) -> c_int;
pub type SdlPushEventFn = unsafe extern "C" fn(event: *mut SdlEvent) -> c_int;
pub type SdlRegisterEventsFn = unsafe extern "C" fn(numevents: c_int) -> u32;
pub type SdlGetErrorFn = unsafe extern "C" fn() -> *const c_char;
pub type SdlStartTextInputFn = unsafe extern "C" fn();
pub type SdlStopTextInputFn = unsafe extern "C" fn();

/// Dynamically loaded SDL2 FFI table.
pub struct Sdl2Api {
    lib: *mut c_void,
    pub init: SdlInitFn,
    pub quit: SdlQuitFn,
    pub set_hint: SdlSetHintFn,
    pub gl_set_attribute: SdlGlSetAttributeFn,
    pub gl_reset_attributes: Option<SdlGlResetAttributesFn>,
    pub create_window: SdlCreateWindowFn,
    pub destroy_window: SdlDestroyWindowFn,
    pub gl_create_context: SdlGlCreateContextFn,
    pub gl_delete_context: SdlGlDeleteContextFn,
    pub gl_make_current: Option<SdlGlMakeCurrentFn>,
    pub gl_set_swap_interval: Option<SdlGlSetSwapIntervalFn>,
    pub gl_swap_window: SdlGlSwapWindowFn,
    pub gl_get_proc_address: Option<SdlGlGetProcAddressFn>,
    pub get_window_size: Option<SdlGetWindowSizeFn>,
    pub gl_get_drawable_size: Option<SdlGlGetDrawableSizeFn>,
    pub get_current_display_mode: Option<SdlGetCurrentDisplayModeFn>,
    pub get_desktop_display_mode: Option<SdlGetDesktopDisplayModeFn>,
    pub poll_event: SdlPollEventFn,
    pub wait_event_timeout: Option<SdlWaitEventTimeoutFn>,
    pub push_event: Option<SdlPushEventFn>,
    pub register_events: Option<SdlRegisterEventsFn>,
    pub get_error: Option<SdlGetErrorFn>,
    pub start_text_input: Option<SdlStartTextInputFn>,
    pub stop_text_input: Option<SdlStopTextInputFn>,
}

impl Drop for Sdl2Api {
    fn drop(&mut self) {
        unsafe {
            if !self.lib.is_null() {
                libc::dlclose(self.lib);
                self.lib = std::ptr::null_mut();
            }
        }
    }
}

fn last_dlerror() -> String {
    unsafe {
        let ptr = libc::dlerror();
        if ptr.is_null() {
            "unknown dlerror".to_string()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

impl Sdl2Api {
    /// Loads SDL2 symbols from a specific shared object path or soname.
    pub fn load_from_path(cand: &str) -> Result<Self, String> {
        let c_cand = CString::new(cand).map_err(|e| format!("invalid path {cand}: {e}"))?;
        unsafe {
            let _ = libc::dlerror();
            let lib = libc::dlopen(c_cand.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if lib.is_null() {
                let err = last_dlerror();
                return Err(format!("dlopen({cand}) failed: {err}"));
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let ptr = libc::dlsym(lib, $name.as_ptr());
                    if ptr.is_null() {
                        let err = last_dlerror();
                        libc::dlclose(lib);
                        return Err(format!("missing SDL2 symbol {:?}: {err}", $name));
                    }
                    std::mem::transmute::<*mut c_void, $ty>(ptr)
                }};
            }
            macro_rules! opt_sym {
                ($name:literal, $ty:ty) => {{
                    let ptr = libc::dlsym(lib, $name.as_ptr());
                    if ptr.is_null() {
                        None
                    } else {
                        Some(std::mem::transmute::<*mut c_void, $ty>(ptr))
                    }
                }};
            }
            Ok(Self {
                lib,
                init: sym!(c"SDL_Init", SdlInitFn),
                quit: sym!(c"SDL_Quit", SdlQuitFn),
                set_hint: sym!(c"SDL_SetHint", SdlSetHintFn),
                gl_set_attribute: sym!(c"SDL_GL_SetAttribute", SdlGlSetAttributeFn),
                gl_reset_attributes: opt_sym!(c"SDL_GL_ResetAttributes", SdlGlResetAttributesFn),
                create_window: sym!(c"SDL_CreateWindow", SdlCreateWindowFn),
                destroy_window: sym!(c"SDL_DestroyWindow", SdlDestroyWindowFn),
                gl_create_context: sym!(c"SDL_GL_CreateContext", SdlGlCreateContextFn),
                gl_delete_context: sym!(c"SDL_GL_DeleteContext", SdlGlDeleteContextFn),
                gl_make_current: opt_sym!(c"SDL_GL_MakeCurrent", SdlGlMakeCurrentFn),
                gl_set_swap_interval: opt_sym!(c"SDL_GL_SetSwapInterval", SdlGlSetSwapIntervalFn),
                gl_swap_window: sym!(c"SDL_GL_SwapWindow", SdlGlSwapWindowFn),
                gl_get_proc_address: opt_sym!(c"SDL_GL_GetProcAddress", SdlGlGetProcAddressFn),
                get_window_size: opt_sym!(c"SDL_GetWindowSize", SdlGetWindowSizeFn),
                gl_get_drawable_size: opt_sym!(c"SDL_GL_GetDrawableSize", SdlGlGetDrawableSizeFn),
                get_current_display_mode: opt_sym!(
                    c"SDL_GetCurrentDisplayMode",
                    SdlGetCurrentDisplayModeFn
                ),
                get_desktop_display_mode: opt_sym!(
                    c"SDL_GetDesktopDisplayMode",
                    SdlGetDesktopDisplayModeFn
                ),
                poll_event: sym!(c"SDL_PollEvent", SdlPollEventFn),
                wait_event_timeout: opt_sym!(c"SDL_WaitEventTimeout", SdlWaitEventTimeoutFn),
                push_event: opt_sym!(c"SDL_PushEvent", SdlPushEventFn),
                register_events: opt_sym!(c"SDL_RegisterEvents", SdlRegisterEventsFn),
                get_error: opt_sym!(c"SDL_GetError", SdlGetErrorFn),
                start_text_input: opt_sym!(c"SDL_StartTextInput", SdlStartTextInputFn),
                stop_text_input: opt_sym!(c"SDL_StopTextInput", SdlStopTextInputFn),
            })
        }
    }

    pub fn last_error(&self) -> String {
        let Some(get_err) = self.get_error else {
            return String::new();
        };
        unsafe {
            let ptr = get_err();
            if ptr.is_null() {
                String::new()
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        }
    }

    pub fn desktop_display_mode(&self, display_index: c_int) -> Option<(i32, i32)> {
        let get_mode = self.get_desktop_display_mode?;
        let mut mode = SdlDisplayMode::default();
        let rc = unsafe { get_mode(display_index, &mut mode) };
        if rc == 0 && mode.w > 0 && mode.h > 0 {
            Some((mode.w, mode.h))
        } else {
            None
        }
    }

    pub fn current_display_mode(&self, display_index: c_int) -> Option<(i32, i32)> {
        let get_mode = self.get_current_display_mode?;
        let mut mode = SdlDisplayMode::default();
        let rc = unsafe { get_mode(display_index, &mut mode) };
        if rc == 0 && mode.w > 0 && mode.h > 0 {
            Some((mode.w, mode.h))
        } else {
            None
        }
    }

    pub fn start_text_input(&self) {
        if let Some(f) = self.start_text_input {
            unsafe { f() };
        }
    }

    pub fn stop_text_input(&self) {
        if let Some(f) = self.stop_text_input {
            unsafe { f() };
        }
    }

    pub fn create_waker(&self) -> SdlWaker {
        let user_event_type = self
            .register_events
            .map(|f| unsafe { f(1) })
            .filter(|&t| t != u32::MAX)
            .unwrap_or(0);
        SdlWaker {
            push_event: self.push_event,
            user_event_type,
        }
    }
}

/// Wakes the SDL2 event loop from background threads.
#[derive(Clone)]
pub struct SdlWaker {
    push_event: Option<SdlPushEventFn>,
    user_event_type: u32,
}

unsafe impl Send for SdlWaker {}
unsafe impl Sync for SdlWaker {}

impl SdlWaker {
    /// Returns the SDL user event type registered for wakeups (`0` if unavailable).
    pub const fn user_event_type(&self) -> u32 {
        self.user_event_type
    }

    pub fn wake(&self) {
        if self.user_event_type == 0 {
            return;
        }
        if let Some(push_fn) = self.push_event {
            let mut ev = SdlEvent { padding: [0u8; 64] };
            ev.r#type = self.user_event_type;
            unsafe {
                let _ = push_fn(&mut ev);
            }
        }
    }
}

/// Sets Wayland/EGL environment defaults with `overwrite = 0` so host E2E tests
/// (e.g. `EGL_PLATFORM=x11`) can override them.
pub fn configure_webos_wayland_env() {
    for (k, v) in [
        (c"EGL_PLATFORM", c"wayland"),
        (c"XDG_RUNTIME_DIR", c"/tmp/xdg"),
        (c"XKB_CONFIG_ROOT", c"/usr/share/X11/xkb"),
        (c"WAYLAND_DISPLAY", c"wayland-0"),
    ] {
        unsafe {
            libc::setenv(k.as_ptr(), v.as_ptr(), 0);
        }
    }
}

/// Hints applied before `SDL_Init` on LG webOS 3.5.
pub fn webos_sdl_hints() -> [(&'static str, &'static str); 3] {
    [
        ("SDL_WEBOS_ACCESS_POLICY_KEYS_BACK", "true"),
        ("SDL_WEBOS_ACCESS_POLICY_KEYS_EXIT", "true"),
        ("SDL_WEBOS_ACCESS_POLICY_RIBBON", "false"),
    ]
}

/// OpenGL ES context versions in fallback order: ES 2.0 first (guaranteed on Mali-400 MP webOS 3.5).
pub fn gles_fallback_order() -> [(u8, u8); 2] {
    [(2, 0), (3, 0)]
}

/// Returns SDL2 `dlopen` candidate paths in priority order (`WEBOS_CONSTRAINTS.md` §2.1).
pub fn sdl2_candidate_paths() -> Vec<String> {
    let override_path = std::env::var("SPOTIFAST_SDL2_PATH").ok();
    let exe_path = std::env::current_exe().ok();
    sdl2_candidate_paths_with(override_path.as_deref(), exe_path.as_deref())
}

fn sdl2_candidate_paths_with(override_path: Option<&str>, exe_path: Option<&Path>) -> Vec<String> {
    let mut candidates = Vec::new();
    if let Some(path) = override_path
        && !path.trim().is_empty()
    {
        candidates.push(path.trim().to_string());
    }
    candidates.extend([
        "/usr/lib/libSDL2-2.0.so.0".to_string(),
        "/usr/lib/libSDL2.so".to_string(),
        "libSDL2-2.0.so.0".to_string(),
        "libSDL2.so".to_string(),
    ]);
    if let Some(exe) = exe_path
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("lib/libSDL2-2.0.so.0").display().to_string());
    }
    candidates
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolutionTier {
    Hd720,
    FullHd1080,
    Uhd4K,
    Custom,
}

impl ResolutionTier {
    pub fn from_dimensions(w: u32, h: u32) -> Self {
        match (w, h) {
            (1280, 720) => Self::Hd720,
            (1920, 1080) => Self::FullHd1080,
            (3840, 2160) => Self::Uhd4K,
            _ => Self::Custom,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayMetrics {
    pub logical_size: (u32, u32),
    pub drawable_size: (u32, u32),
    pub pixels_per_point: f32,
    pub overscan_inset_px: (f32, f32),
    pub resolution_tier: ResolutionTier,
}

/// Computes `DisplayMetrics` for 720p, 1080p, 4K UHD, and Wayland HiDPI surfaces.
///
/// - When `scale_override` (`SPOTIFAST_WEBOS_SCALE`) is `Some`, it is clamped to `[0.5, 4.0]`.
/// - When `drawable_size != window_size` (e.g. 4K `3840x2160` backing a `1920x1080` or
///   `1280x720` logical Wayland window), uses the compositor pixel ratio.
/// - When `drawable_size == window_size`, targets a 10-foot TV UI grid (`1.0x` at 720p,
///   `1.5x` at 1080p, `3.0x` at 4K).
pub fn compute_display_metrics(
    window_size: (i32, i32),
    drawable_size: (i32, i32),
    scale_override: Option<f32>,
    overscan_ratio: f32,
) -> DisplayMetrics {
    let win_w = window_size.0.max(1) as u32;
    let win_h = window_size.1.max(1) as u32;
    let (draw_w, draw_h) = if drawable_size.0 > 0 && drawable_size.1 > 0 {
        (drawable_size.0 as u32, drawable_size.1 as u32)
    } else {
        (win_w, win_h)
    };

    let resolution_tier = ResolutionTier::from_dimensions(draw_w, draw_h);

    let default_ppp = if draw_w != win_w || draw_h != win_h {
        let rx = draw_w as f32 / win_w as f32;
        let ry = draw_h as f32 / win_h as f32;
        ((rx + ry) * 0.5).clamp(MIN_SCALE_OVERRIDE, MAX_SCALE_OVERRIDE)
    } else {
        match resolution_tier {
            ResolutionTier::Hd720 => 1.0,
            ResolutionTier::FullHd1080 => 1.5,
            ResolutionTier::Uhd4K => 3.0,
            ResolutionTier::Custom => {
                if draw_h >= 720 {
                    (draw_h as f32 / 720.0).clamp(1.0, MAX_SCALE_OVERRIDE)
                } else {
                    1.0
                }
            }
        }
    };

    let pixels_per_point = match scale_override {
        Some(s) if s.is_finite() && s > 0.0 => s.clamp(MIN_SCALE_OVERRIDE, MAX_SCALE_OVERRIDE),
        _ => default_ppp,
    };

    let logical_w = ((draw_w as f32 / pixels_per_point).round() as u32).max(1);
    let logical_h = ((draw_h as f32 / pixels_per_point).round() as u32).max(1);

    let safe_overscan = if overscan_ratio.is_finite() && overscan_ratio > 0.0 {
        overscan_ratio.clamp(0.0, MAX_OVERSCAN_RATIO)
    } else {
        0.0
    };
    let overscan_inset_px = (draw_w as f32 * safe_overscan, draw_h as f32 * safe_overscan);

    DisplayMetrics {
        logical_size: (logical_w, logical_h),
        drawable_size: (draw_w, draw_h),
        pixels_per_point,
        overscan_inset_px,
        resolution_tier,
    }
}

/// Maps SDL2 window-space pointer coordinates `(x, y)` into `egui` logical points.
pub fn map_pointer_to_egui(
    x: i32,
    y: i32,
    window_size: (i32, i32),
    metrics: &DisplayMetrics,
) -> egui::Pos2 {
    let win_w = window_size.0.max(1) as f32;
    let win_h = window_size.1.max(1) as f32;
    let logical_w = (metrics.drawable_size.0 as f32 / metrics.pixels_per_point).max(1.0);
    let logical_h = (metrics.drawable_size.1 as f32 / metrics.pixels_per_point).max(1.0);
    let px = ((x as f32 / win_w) * logical_w).clamp(0.0, logical_w);
    let py = ((y as f32 / win_h) * logical_h).clamp(0.0, logical_h);
    egui::pos2(px, py)
}

/// Resolves the requested fullscreen window size from `SPOTIFAST_WEBOS_RESOLUTION`
/// or the Wayland desktop display mode, defaulting to `1280x720` for Mali-400 MP safety.
pub fn resolve_requested_window_size(
    desktop_mode: Option<(i32, i32)>,
    env_override: Option<&str>,
) -> (i32, i32) {
    let clamp_dims = |w: i32, h: i32| -> (i32, i32) {
        (
            w.clamp(MIN_SAFE_WIDTH, MAX_SAFE_WIDTH),
            h.clamp(MIN_SAFE_HEIGHT, MAX_SAFE_HEIGHT),
        )
    };

    if let Some(raw) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw.to_ascii_lowercase();
        match lower.as_str() {
            "720p" | "hd" => return (1280, 720),
            "1080p" | "fhd" | "fullhd" => return (1920, 1080),
            "4k" | "uhd" | "2160p" => return (3840, 2160),
            "auto" | "desktop" => {
                if let Some((w, h)) = desktop_mode
                    && w > 0
                    && h > 0
                {
                    return clamp_dims(w, h);
                }
                return (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
            }
            _ => {
                if let Some((w_str, h_str)) = lower.split_once('x')
                    && let (Ok(w), Ok(h)) =
                        (w_str.trim().parse::<i32>(), h_str.trim().parse::<i32>())
                    && w > 0
                    && h > 0
                {
                    return clamp_dims(w, h);
                }
            }
        }
    }

    // Use native desktop resolution up to 1920x1080 by default so 1080p/4K TVs render
    // crisp text at pixels_per_point = 1.5 instead of upscaling a blurry 720p buffer,
    // while still capping 4K desktops at 1080p for Mali-400 MP fill-rate safety unless
    // SPOTIFAST_WEBOS_RESOLUTION explicitly requests 4k, auto, or WxH.
    if let Some((w, h)) = desktop_mode
        && w > 0
        && h > 0
    {
        let (capped_w, capped_h) = if w > 1920 || h > 1080 {
            (1920, 1080)
        } else {
            (w, h)
        };
        return clamp_dims(capped_w, capped_h);
    }

    (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
}

static CACHED_SCALE_OVERRIDE: OnceLock<Option<f32>> = OnceLock::new();
static CACHED_OVERSCAN_RATIO: OnceLock<f32> = OnceLock::new();

fn read_scale_override_env() -> Option<f32> {
    std::env::var("SPOTIFAST_WEBOS_SCALE")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
}

fn read_overscan_ratio_env() -> f32 {
    std::env::var("SPOTIFAST_WEBOS_OVERSCAN")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|r| r.is_finite() && *r >= 0.0)
        .unwrap_or(0.0)
}

fn cached_scale_override() -> Option<f32> {
    *CACHED_SCALE_OVERRIDE.get_or_init(read_scale_override_env)
}

fn cached_overscan_ratio() -> f32 {
    *CACHED_OVERSCAN_RATIO.get_or_init(read_overscan_ratio_env)
}

fn allow_software_gl_env() -> bool {
    std::env::var("SPOTIFAST_ALLOW_SW_GL")
        .ok()
        .is_some_and(|v| {
            let trimmed = v.trim();
            !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GlesAttrProfile {
    alpha_size: c_int,
    accelerated_visual: Option<c_int>,
}

/// Returns ordered EGL/SDL2 visual attribute fallback profiles:
/// - Prefers `SDL_GL_ALPHA_SIZE = 0` (Wayland opaque scanout fast-path) before `8`.
/// - Requests `SDL_GL_ACCELERATED_VISUAL = 1` first when `allow_sw_gl` is `false`,
///   falling back to unset so Mesa `llvmpipe` CI E2E keeps working seamlessly.
fn gles_attr_profiles(allow_sw_gl: bool) -> Vec<GlesAttrProfile> {
    if allow_sw_gl {
        vec![
            GlesAttrProfile {
                alpha_size: 0,
                accelerated_visual: None,
            },
            GlesAttrProfile {
                alpha_size: 8,
                accelerated_visual: None,
            },
        ]
    } else {
        vec![
            GlesAttrProfile {
                alpha_size: 0,
                accelerated_visual: Some(1),
            },
            GlesAttrProfile {
                alpha_size: 8,
                accelerated_visual: Some(1),
            },
            GlesAttrProfile {
                alpha_size: 0,
                accelerated_visual: None,
            },
            GlesAttrProfile {
                alpha_size: 8,
                accelerated_visual: None,
            },
        ]
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn sdl_event_is_64_bytes() {
        assert_eq!(std::mem::size_of::<SdlEvent>(), 64);
    }

    #[test]
    fn webos_hints_enable_back_and_exit_keys_and_disable_ribbon() {
        assert_eq!(
            webos_sdl_hints(),
            [
                ("SDL_WEBOS_ACCESS_POLICY_KEYS_BACK", "true"),
                ("SDL_WEBOS_ACCESS_POLICY_KEYS_EXIT", "true"),
                ("SDL_WEBOS_ACCESS_POLICY_RIBBON", "false"),
            ]
        );
    }

    #[test]
    fn gles_fallback_prefers_2_0_then_3_0() {
        assert_eq!(gles_fallback_order(), [(2, 0), (3, 0)]);
    }

    #[test]
    fn sdl2_candidate_order_prioritizes_override_then_system_then_bundled() {
        let exe = PathBuf::from(
            "/media/developer/apps/usr/palm/applications/rocks.spotifast.app/spotifast",
        );
        let with_override = sdl2_candidate_paths_with(Some("/custom/libSDL2.so"), Some(&exe));
        assert_eq!(
            with_override,
            vec![
                "/custom/libSDL2.so",
                "/usr/lib/libSDL2-2.0.so.0",
                "/usr/lib/libSDL2.so",
                "libSDL2-2.0.so.0",
                "libSDL2.so",
                "/media/developer/apps/usr/palm/applications/rocks.spotifast.app/lib/libSDL2-2.0.so.0",
            ]
        );

        let without_override = sdl2_candidate_paths_with(Some("   "), Some(&exe));
        assert_eq!(without_override[0], "/usr/lib/libSDL2-2.0.so.0");
    }

    #[test]
    fn compute_metrics_720p_1080p_4k_native() {
        let m720 = compute_display_metrics((1280, 720), (1280, 720), None, 0.0);
        assert_eq!(m720.resolution_tier, ResolutionTier::Hd720);
        assert_eq!(m720.drawable_size, (1280, 720));
        assert_eq!(m720.logical_size, (1280, 720));
        assert!((m720.pixels_per_point - 1.0).abs() < f32::EPSILON);

        let m1080 = compute_display_metrics((1920, 1080), (1920, 1080), None, 0.0);
        assert_eq!(m1080.resolution_tier, ResolutionTier::FullHd1080);
        assert_eq!(m1080.drawable_size, (1920, 1080));
        assert_eq!(m1080.logical_size, (1280, 720));
        assert!((m1080.pixels_per_point - 1.5).abs() < f32::EPSILON);

        let m4k = compute_display_metrics((3840, 2160), (3840, 2160), None, 0.0);
        assert_eq!(m4k.resolution_tier, ResolutionTier::Uhd4K);
        assert_eq!(m4k.drawable_size, (3840, 2160));
        assert_eq!(m4k.logical_size, (1280, 720));
        assert!((m4k.pixels_per_point - 3.0).abs() < f32::EPSILON);
    }

    #[test]
    fn compute_metrics_hidpi_4k_over_1080p_and_scale_override() {
        let hidpi = compute_display_metrics((1920, 1080), (3840, 2160), None, 0.0);
        assert_eq!(hidpi.resolution_tier, ResolutionTier::Uhd4K);
        assert_eq!(hidpi.drawable_size, (3840, 2160));
        assert_eq!(hidpi.logical_size, (1920, 1080));
        assert!((hidpi.pixels_per_point - 2.0).abs() < f32::EPSILON);

        let clamped_low = compute_display_metrics((1280, 720), (1280, 720), Some(0.1), 0.0);
        assert!((clamped_low.pixels_per_point - 0.5).abs() < f32::EPSILON);

        let clamped_high = compute_display_metrics((3840, 2160), (3840, 2160), Some(8.0), 0.0);
        assert!((clamped_high.pixels_per_point - 4.0).abs() < f32::EPSILON);
    }

    #[test]
    fn compute_metrics_overscan_inset_and_clamp() {
        let m = compute_display_metrics((1920, 1080), (1920, 1080), None, 0.025);
        assert!((m.overscan_inset_px.0 - 48.0).abs() < 1e-4);
        assert!((m.overscan_inset_px.1 - 27.0).abs() < 1e-4);

        let clamped = compute_display_metrics((1280, 720), (1280, 720), None, 0.5);
        assert!((clamped.overscan_inset_px.0 - 192.0).abs() < 1e-4);
        assert!((clamped.overscan_inset_px.1 - 108.0).abs() < 1e-4);
    }

    #[test]
    fn pointer_mapping_matches_egui_grid_across_resolutions() {
        let m720 = compute_display_metrics((1280, 720), (1280, 720), None, 0.0);
        assert_eq!(
            map_pointer_to_egui(640, 360, (1280, 720), &m720),
            egui::pos2(640.0, 360.0)
        );

        let m1080 = compute_display_metrics((1920, 1080), (1920, 1080), None, 0.0);
        assert_eq!(
            map_pointer_to_egui(1920, 1080, (1920, 1080), &m1080),
            egui::pos2(1280.0, 720.0)
        );

        let m4k = compute_display_metrics((3840, 2160), (3840, 2160), None, 0.0);
        assert_eq!(
            map_pointer_to_egui(1920, 1080, (3840, 2160), &m4k),
            egui::pos2(640.0, 360.0)
        );

        let hidpi = compute_display_metrics((1920, 1080), (3840, 2160), None, 0.0);
        assert_eq!(
            map_pointer_to_egui(960, 540, (1920, 1080), &hidpi),
            egui::pos2(960.0, 540.0)
        );
    }

    #[test]
    fn gles_attr_profiles_prioritize_opaque_hw_visual_with_sw_fallback() {
        let hw = gles_attr_profiles(false);
        assert_eq!(
            hw,
            vec![
                GlesAttrProfile {
                    alpha_size: 0,
                    accelerated_visual: Some(1),
                },
                GlesAttrProfile {
                    alpha_size: 8,
                    accelerated_visual: Some(1),
                },
                GlesAttrProfile {
                    alpha_size: 0,
                    accelerated_visual: None,
                },
                GlesAttrProfile {
                    alpha_size: 8,
                    accelerated_visual: None,
                },
            ]
        );

        let sw = gles_attr_profiles(true);
        assert_eq!(
            sw,
            vec![
                GlesAttrProfile {
                    alpha_size: 0,
                    accelerated_visual: None,
                },
                GlesAttrProfile {
                    alpha_size: 8,
                    accelerated_visual: None,
                },
            ]
        );
    }

    #[test]
    fn resolve_window_size_handles_defaults_presets_and_clamping() {
        assert_eq!(resolve_requested_window_size(None, None), (1280, 720));
        // Uses native resolution up to 1080p by default for crisp text rendering,
        // capping 4K desktops to 1080p unless SPOTIFAST_WEBOS_RESOLUTION overrides it.
        assert_eq!(
            resolve_requested_window_size(Some((1920, 1080)), None),
            (1920, 1080)
        );
        assert_eq!(
            resolve_requested_window_size(Some((3840, 2160)), None),
            (1920, 1080)
        );
        assert_eq!(
            resolve_requested_window_size(Some((1920, 1080)), Some("720p")),
            (1280, 720)
        );
        assert_eq!(
            resolve_requested_window_size(Some((1280, 720)), Some("4K")),
            (3840, 2160)
        );
        assert_eq!(
            resolve_requested_window_size(None, Some("1080p")),
            (1920, 1080)
        );
        assert_eq!(
            resolve_requested_window_size(None, Some("1920x1080")),
            (1920, 1080)
        );
        assert_eq!(
            resolve_requested_window_size(None, Some("9999x9999")),
            (3840, 2160)
        );
        assert_eq!(
            resolve_requested_window_size(Some((3840, 2160)), Some("auto")),
            (3840, 2160)
        );
        assert_eq!(
            resolve_requested_window_size(Some((1920, 1080)), Some("desktop")),
            (1920, 1080)
        );
    }

    #[test]
    fn decodes_webos_shifted_and_standard_keyboard_events() {
        // Real LG webOS 3.5 KEY_DOWN event for Left (scancode 80) with +4 byte ABI shift:
        // bytes 16..20 = 0x80800001 (state=1, repeat=0, pad=0x8080), bytes 20..24 = 80
        let mut raw = [0u8; 64];
        raw[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
        raw[12..16].copy_from_slice(&1u32.to_ne_bytes());
        raw[16..20].copy_from_slice(&0x8080_0001u32.to_ne_bytes());
        raw[20..24].copy_from_slice(&80i32.to_ne_bytes());
        raw[24..28].copy_from_slice(&0x4000_0050i32.to_ne_bytes());
        let ev = SdlEvent { padding: raw };
        let decoded = DecodedSdlKey::from_sdl_event_with_hint(&ev, SdlKeyAbiHint::Auto);
        assert!(decoded.webos_shifted_abi);
        assert_eq!(decoded.scancode, 80);
        assert_eq!(decoded.sym, 0x4000_0050);
        assert_eq!(decoded.state, 1);
        assert_eq!(decoded.repeat, 0);

        // First press variant from TV log: bytes 16..20 = 0x00000001, bytes 20..24 = 482 (Back)
        let mut raw_first = [0u8; 64];
        raw_first[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
        raw_first[16..20].copy_from_slice(&1u32.to_ne_bytes());
        raw_first[20..24].copy_from_slice(&482i32.to_ne_bytes());
        let decoded_first = DecodedSdlKey::from_sdl_event_with_hint(
            &SdlEvent { padding: raw_first },
            SdlKeyAbiHint::Auto,
        );
        assert!(decoded_first.webos_shifted_abi);
        assert_eq!(decoded_first.scancode, 482);

        // Real TV log variant with 0x00ff padding bytes: bytes 16..20 = 0x00ff0001, bytes 20..24 = 80
        let mut raw_ff = [0u8; 64];
        raw_ff[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
        raw_ff[16..20].copy_from_slice(&0x00ff_0001u32.to_ne_bytes());
        raw_ff[20..24].copy_from_slice(&80i32.to_ne_bytes());
        raw_ff[24..28].copy_from_slice(&0x4000_0050i32.to_ne_bytes());
        let decoded_ff = DecodedSdlKey::from_sdl_event_with_hint(
            &SdlEvent { padding: raw_ff },
            SdlKeyAbiHint::Auto,
        );
        assert!(decoded_ff.webos_shifted_abi);
        assert_eq!(decoded_ff.scancode, 80);

        // Standard Linux SDL2 event (scancode=40 at bytes 16..20, sym=0x0d at bytes 20..24)
        let mut raw_std = [0u8; 64];
        raw_std[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
        raw_std[12] = 1;
        raw_std[16..20].copy_from_slice(&40i32.to_ne_bytes());
        raw_std[20..24].copy_from_slice(&0x0di32.to_ne_bytes());
        let decoded_std = DecodedSdlKey::from_sdl_event_with_hint(
            &SdlEvent { padding: raw_std },
            SdlKeyAbiHint::Auto,
        );
        assert!(!decoded_std.webos_shifted_abi);
        assert_eq!(decoded_std.scancode, 40);
        assert_eq!(decoded_std.sym, 0x0d);
    }

    #[test]
    fn from_sdl_event_latches_webos_abi_on_first_decisive_keydown() {
        DecodedSdlKey::reset_abi_latch();

        // Decisive webOS KEY_DOWN latches webOS +4 ABI.
        let mut raw_wos = [0u8; 64];
        raw_wos[0..4].copy_from_slice(&SDL_KEYDOWN.to_ne_bytes());
        raw_wos[16..20].copy_from_slice(&0x8080_0001u32.to_ne_bytes());
        raw_wos[20..24].copy_from_slice(&79i32.to_ne_bytes());
        let first = DecodedSdlKey::from_sdl_event(&SdlEvent { padding: raw_wos });
        assert!(first.webos_shifted_abi);
        assert_eq!(first.scancode, 79);

        // Subsequent KEY_UP with ambiguous padding bytes (e.g. 0x0000_0028 == 40 at bytes 16..20)
        // stays latched to webOS +4 ABI and reads real scancode 79 at bytes 20..24.
        let mut raw_ambig = [0u8; 64];
        raw_ambig[0..4].copy_from_slice(&SDL_KEYUP.to_ne_bytes());
        raw_ambig[16..20].copy_from_slice(&40i32.to_ne_bytes());
        raw_ambig[20..24].copy_from_slice(&79i32.to_ne_bytes());
        let second = DecodedSdlKey::from_sdl_event(&SdlEvent { padding: raw_ambig });
        assert!(second.webos_shifted_abi);
        assert_eq!(second.scancode, 79);

        DecodedSdlKey::reset_abi_latch();
    }
}
