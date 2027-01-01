use super::*;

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
pub(super) const MIN_SAFE_WIDTH: i32 = 640;
pub(super) const MIN_SAFE_HEIGHT: i32 = 480;
pub(super) const MAX_SAFE_WIDTH: i32 = 3840;
pub(super) const MAX_SAFE_HEIGHT: i32 = 2160;
pub(super) const MIN_SCALE_OVERRIDE: f32 = 0.5;
pub(super) const MAX_SCALE_OVERRIDE: f32 = 4.0;
pub(super) const MAX_OVERSCAN_RATIO: f32 = 0.15;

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

pub(super) const SDL_KEY_ABI_UNKNOWN: u8 = 0;
pub(super) const SDL_KEY_ABI_STANDARD: u8 = 1;
pub(super) const SDL_KEY_ABI_WEBOS_SHIFTED: u8 = 2;

pub(super) static LATCHED_SDL_KEY_ABI: AtomicU8 = AtomicU8::new(SDL_KEY_ABI_UNKNOWN);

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
    pub(super) fn reset_abi_latch() {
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
    pub(super) lib: *mut c_void,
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

pub(super) fn last_dlerror() -> String {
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
