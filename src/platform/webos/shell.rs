//! LG webOS 3.5 SDL2 + OpenGL ES shell and `egui_glow` event loop.
//!
//! Dynamically loads LG webOS 3.5's native `/usr/lib/libSDL2-2.0.so.0` and
//! `libGLESv2.so.2` via `dlopen`/`dlsym` (resolving core GLES2 symbols from
//! `libGLESv2.so.2` first because EGL 1.4 `eglGetProcAddress` returns NULL
//! for core GLES2 functions on Mali-450/T820).

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use glow::HasContext as _;

use crate::platform::GraphicsCapabilities;
use crate::platform::webos::input::TvInputAdapter;
use crate::platform::webos::log_server;
use crate::platform::webos::power::WebOsPower;

const SDL_INIT_VIDEO: u32 = 0x0000_0020;

const SDL_WINDOW_FULLSCREEN: u32 = 0x0000_0001;
const SDL_WINDOW_OPENGL: u32 = 0x0000_0002;
const SDL_WINDOW_SHOWN: u32 = 0x0000_0004;
const SDL_WINDOWPOS_UNDEFINED: c_int = 0x1FFF_0000;

const SDL_GL_RED_SIZE: c_int = 0;
const SDL_GL_GREEN_SIZE: c_int = 1;
const SDL_GL_BLUE_SIZE: c_int = 2;
const SDL_GL_ALPHA_SIZE: c_int = 3;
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

/// SDL2 event union padded to 64 bytes (matches SDL2 ABI on 32-bit and 64-bit).
#[repr(C)]
#[derive(Clone, Copy)]
pub union SdlEvent {
    pub r#type: u32,
    pub key: SdlKeyboardEvent,
    pub motion: SdlMouseMotionEvent,
    pub button: SdlMouseButtonEvent,
    pub wheel: SdlMouseWheelEvent,
    pub padding: [u8; 64],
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
pub fn webos_sdl_hints() -> [(&'static str, &'static str); 3] {
    [
        ("SDL_WEBOS_ACCESS_POLICY_KEYS_BACK", "true"),
        ("SDL_WEBOS_ACCESS_POLICY_KEYS_EXIT", "true"),
        ("SDL_WEBOS_ACCESS_POLICY_RIBBON", "false"),
    ]
}

/// OpenGL ES context versions in fallback order: ES 2.0 first (guaranteed on Mali-450/T820 webOS 3.5).
pub fn gles_fallback_order() -> [(u8, u8); 2] {
    [(2, 0), (3, 0)]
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
    gl_set_swap_interval: Option<SdlGlSetSwapIntervalFn>,
    gl_swap_window: SdlGlSwapWindowFn,
    gl_get_proc_address: Option<SdlGlGetProcAddressFn>,
    get_window_size: Option<SdlGetWindowSizeFn>,
    poll_event: SdlPollEventFn,
    wait_event_timeout: Option<SdlWaitEventTimeoutFn>,
    push_event: Option<SdlPushEventFn>,
    register_events: Option<SdlRegisterEventsFn>,
    get_error: Option<SdlGetErrorFn>,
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

static REAL_GL_SHADER_SOURCE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_GL_TEX_IMAGE_2D: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_GL_BUFFER_DATA: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_GL_DRAW_ELEMENTS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static DOWNCAST_U32_INDICES: AtomicBool = AtomicBool::new(false);

type GlShaderSourceFn =
    unsafe extern "C" fn(shader: u32, count: i32, string: *const *const c_char, length: *const i32);
type GlTexImage2DFn = unsafe extern "C" fn(
    target: u32,
    level: i32,
    internalformat: i32,
    width: i32,
    height: i32,
    border: i32,
    format: u32,
    ty: u32,
    pixels: *const c_void,
);

/// Sanitizes GLSL ES 1.00 shader source for ARM Mali-400 MP's preprocessor, which
/// does not short-circuit `#if defined(X) && X == 1` and fails with
/// `P0001: Error parsing constant expression` when `GL_FRAGMENT_PRECISION_HIGH`
/// is undefined.
pub fn sanitize_gles100_shader_for_mali400(src: &str) -> String {
    src.replace(
        "#if defined(GL_FRAGMENT_PRECISION_HIGH) && GL_FRAGMENT_PRECISION_HIGH == 1",
        "#ifdef GL_FRAGMENT_PRECISION_HIGH",
    )
}

unsafe extern "C" fn webos_gl_shader_source(
    shader: u32,
    count: i32,
    string: *const *const c_char,
    length: *const i32,
) {
    let raw = REAL_GL_SHADER_SOURCE.load(Ordering::SeqCst);
    if raw.is_null() {
        return;
    }
    let real_fn: GlShaderSourceFn = unsafe { std::mem::transmute(raw) };
    if count <= 0 || string.is_null() {
        unsafe { real_fn(shader, count, string, length) };
        return;
    }
    let mut combined = String::new();
    for i in 0..(count as usize) {
        let s_ptr = unsafe { *string.add(i) };
        if s_ptr.is_null() {
            continue;
        }
        let len = if length.is_null() {
            -1
        } else {
            unsafe { *length.add(i) }
        };
        let chunk = if len >= 0 {
            let slice = unsafe { std::slice::from_raw_parts(s_ptr.cast::<u8>(), len as usize) };
            String::from_utf8_lossy(slice)
        } else {
            unsafe { CStr::from_ptr(s_ptr) }.to_string_lossy()
        };
        combined.push_str(&chunk);
    }
    let sanitized = sanitize_gles100_shader_for_mali400(&combined);
    if let Ok(c_sanitized) = CString::new(sanitized) {
        let ptr = c_sanitized.as_ptr();
        let c_len = c_sanitized.as_bytes().len() as i32;
        unsafe { real_fn(shader, 1, &ptr, &c_len) };
    } else {
        unsafe { real_fn(shader, count, string, length) };
    }
}

/// Translates ES 3.0 sized internal formats (`GL_RGBA8` / `GL_SRGB8_ALPHA8`) emitted
/// by `egui_glow` into `format` (`GL_RGBA`) as required by OpenGL ES 2.0 spec 3.7.1.
unsafe extern "C" fn webos_gl_tex_image_2d(
    target: u32,
    level: i32,
    internalformat: i32,
    width: i32,
    height: i32,
    border: i32,
    format: u32,
    ty: u32,
    pixels: *const c_void,
) {
    let raw = REAL_GL_TEX_IMAGE_2D.load(Ordering::SeqCst);
    if raw.is_null() {
        return;
    }
    let real_fn: GlTexImage2DFn = unsafe { std::mem::transmute(raw) };
    const GL_RGBA8: i32 = 0x8058;
    const GL_SRGB8_ALPHA8: i32 = 0x8C43;
    let fixed_internal = if internalformat == GL_RGBA8 || internalformat == GL_SRGB8_ALPHA8 {
        format as i32
    } else {
        internalformat
    };
    unsafe {
        real_fn(
            target,
            level,
            fixed_internal,
            width,
            height,
            border,
            format,
            ty,
            pixels,
        )
    };
}

type GlBufferDataFn =
    unsafe extern "C" fn(target: u32, size: isize, data: *const c_void, usage: u32);
type GlDrawElementsFn =
    unsafe extern "C" fn(mode: u32, count: i32, ty: u32, indices: *const c_void);

/// Converts `u32` element-array index buffers to `u16` on OpenGL ES 2.0 GPUs
/// (such as LG webOS 3.5 ARM Mali-400 MP) that lack `GL_OES_element_index_uint`.
unsafe extern "C" fn webos_gl_buffer_data(
    target: u32,
    size: isize,
    data: *const c_void,
    usage: u32,
) {
    let raw = REAL_GL_BUFFER_DATA.load(Ordering::SeqCst);
    if raw.is_null() {
        return;
    }
    let real_fn: GlBufferDataFn = unsafe { std::mem::transmute(raw) };
    const GL_ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    if DOWNCAST_U32_INDICES.load(Ordering::Relaxed)
        && target == GL_ELEMENT_ARRAY_BUFFER
        && !data.is_null()
        && size > 0
        && size % 4 == 0
    {
        let count = (size as usize) / 4;
        let mut u16_buf: Vec<u16> = Vec::with_capacity(count);
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) };
        for chunk in bytes.as_chunks::<4>().0 {
            let idx = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            u16_buf.push(idx.min(u32::from(u16::MAX)) as u16);
        }
        unsafe {
            real_fn(
                target,
                (u16_buf.len() * 2) as isize,
                u16_buf.as_ptr().cast::<c_void>(),
                usage,
            )
        };
        return;
    }
    unsafe { real_fn(target, size, data, usage) };
}

/// Translates `GL_UNSIGNED_INT` draw calls to `GL_UNSIGNED_SHORT` when
/// `GL_OES_element_index_uint` is unavailable on Mali-400 MP.
unsafe extern "C" fn webos_gl_draw_elements(
    mode: u32,
    count: i32,
    ty: u32,
    indices: *const c_void,
) {
    let raw = REAL_GL_DRAW_ELEMENTS.load(Ordering::SeqCst);
    if raw.is_null() {
        return;
    }
    let real_fn: GlDrawElementsFn = unsafe { std::mem::transmute(raw) };
    const GL_UNSIGNED_INT: u32 = 0x1405;
    const GL_UNSIGNED_SHORT: u32 = 0x1403;
    let fixed_ty = if DOWNCAST_U32_INDICES.load(Ordering::Relaxed) && ty == GL_UNSIGNED_INT {
        GL_UNSIGNED_SHORT
    } else {
        ty
    };
    unsafe { real_fn(mode, count, fixed_ty, indices) };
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

struct GlesLib {
    handle: *mut c_void,
}

impl GlesLib {
    fn load() -> Result<Self, String> {
        let mut names: Vec<String> = Vec::new();
        if let Ok(override_path) = std::env::var("SPOTIFAST_GLES_PATH")
            && !override_path.trim().is_empty()
        {
            names.push(override_path);
        }
        names.extend([
            "libGLESv2.so.2".to_string(),
            "libGLESv2.so".to_string(),
            "/usr/lib/libGLESv2.so.2".to_string(),
        ]);
        for name in names {
            let Ok(cname) = CString::new(name.as_str()) else {
                continue;
            };
            unsafe {
                let _ = libc::dlerror();
                let handle = libc::dlopen(cname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if !handle.is_null() {
                    log_server::push_log("INFO", &format!("Loaded GLES library: {name}"));
                    return Ok(Self { handle });
                }
            }
        }
        Err(format!("unable to load libGLESv2.so.2: {}", last_dlerror()))
    }

    fn symbol(&self, cname: &CStr) -> *const c_void {
        unsafe { libc::dlsym(self.handle, cname.as_ptr()).cast_const() }
    }
}

impl Drop for GlesLib {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null() {
                libc::dlclose(self.handle);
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
    fn load_from_path(cand: &str) -> Result<Self, String> {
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
                create_window: sym!(c"SDL_CreateWindow", SdlCreateWindowFn),
                destroy_window: sym!(c"SDL_DestroyWindow", SdlDestroyWindowFn),
                gl_create_context: sym!(c"SDL_GL_CreateContext", SdlGlCreateContextFn),
                gl_delete_context: sym!(c"SDL_GL_DeleteContext", SdlGlDeleteContextFn),
                gl_set_swap_interval: opt_sym!(c"SDL_GL_SetSwapInterval", SdlGlSetSwapIntervalFn),
                gl_swap_window: sym!(c"SDL_GL_SwapWindow", SdlGlSwapWindowFn),
                gl_get_proc_address: opt_sym!(c"SDL_GL_GetProcAddress", SdlGlGetProcAddressFn),
                get_window_size: opt_sym!(c"SDL_GetWindowSize", SdlGetWindowSizeFn),
                poll_event: sym!(c"SDL_PollEvent", SdlPollEventFn),
                wait_event_timeout: opt_sym!(c"SDL_WaitEventTimeout", SdlWaitEventTimeoutFn),
                push_event: opt_sym!(c"SDL_PushEvent", SdlPushEventFn),
                register_events: opt_sym!(c"SDL_RegisterEvents", SdlRegisterEventsFn),
                get_error: opt_sym!(c"SDL_GetError", SdlGetErrorFn),
            })
        }
    }

    fn last_error(&self) -> String {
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
    pub fn wake(&self) {
        if let Some(push_fn) = self.push_event {
            let mut ev = SdlEvent { padding: [0u8; 64] };
            ev.r#type = self.user_event_type;
            unsafe {
                let _ = push_fn(&mut ev);
            }
        }
    }
}

fn configure_webos_wayland_env() {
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

fn sdl2_candidate_paths() -> Vec<String> {
    let mut candidates = Vec::new();
    if let Ok(override_path) = std::env::var("SPOTIFAST_SDL2_PATH")
        && !override_path.trim().is_empty()
    {
        candidates.push(override_path);
    }
    candidates.extend([
        "/usr/lib/libSDL2-2.0.so.0".to_string(),
        "/usr/lib/libSDL2.so".to_string(),
        "libSDL2-2.0.so.0".to_string(),
        "libSDL2.so".to_string(),
    ]);
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join("lib/libSDL2-2.0.so.0").display().to_string());
    }
    candidates
}

/// Entrypoint for the LG webOS 3.5 fullscreen `egui_glow` shell.
pub fn run_webos() -> Result<(), Box<dyn std::error::Error>> {
    configure_webos_wayland_env();
    log_server::start();
    log_server::set_checkpoint(0);
    log_server::set_status("initializing_sdl2");

    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run_webos_inner)) {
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

fn run_webos_inner() -> Result<(), Box<dyn std::error::Error>> {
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
            let ck = CString::new(k)?;
            let cv = CString::new(v)?;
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

    let mut window: *mut c_void = std::ptr::null_mut();
    let mut gl_ctx: *mut c_void = std::ptr::null_mut();
    let mut negotiated = (2_u8, 0_u8);
    let mut attempt_errors: Vec<String> = Vec::new();

    for (major, minor) in gles_fallback_order() {
        log_server::set_checkpoint(4);
        log_server::push_log(
            "INFO",
            &format!("Attempting GLES {major}.{minor} window + context (1280x720)..."),
        );
        unsafe {
            (sdl.gl_set_attribute)(SDL_GL_RED_SIZE, 8);
            (sdl.gl_set_attribute)(SDL_GL_GREEN_SIZE, 8);
            (sdl.gl_set_attribute)(SDL_GL_BLUE_SIZE, 8);
            (sdl.gl_set_attribute)(SDL_GL_ALPHA_SIZE, 8);
            (sdl.gl_set_attribute)(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_ES);
            (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MAJOR_VERSION, c_int::from(major));
            (sdl.gl_set_attribute)(SDL_GL_CONTEXT_MINOR_VERSION, c_int::from(minor));
        }
        let w = unsafe {
            (sdl.create_window)(
                c"Spotifast".as_ptr(),
                SDL_WINDOWPOS_UNDEFINED,
                SDL_WINDOWPOS_UNDEFINED,
                1280,
                720,
                SDL_WINDOW_OPENGL | SDL_WINDOW_SHOWN | SDL_WINDOW_FULLSCREEN,
            )
        };
        if w.is_null() {
            let err = sdl.last_error();
            log_server::push_log(
                "WARN",
                &format!("SDL_CreateWindow (GLES {major}.{minor}) failed: {err}"),
            );
            attempt_errors.push(format!("GLES {major}.{minor} window: {err}"));
            continue;
        }
        log_server::set_checkpoint(5);
        let ctx = unsafe { (sdl.gl_create_context)(w) };
        if !ctx.is_null() {
            window = w;
            gl_ctx = ctx;
            negotiated = (major, minor);
            log_server::push_log(
                "INFO",
                &format!("SDL_GL_CreateContext succeeded for GLES {major}.{minor}"),
            );
            break;
        }
        let err = sdl.last_error();
        log_server::push_log(
            "WARN",
            &format!("SDL_GL_CreateContext (GLES {major}.{minor}) failed: {err}"),
        );
        attempt_errors.push(format!("GLES {major}.{minor} ctx: {err}"));
        unsafe {
            (sdl.destroy_window)(w);
        }
    }

    if window.is_null() || gl_ctx.is_null() {
        unsafe { (sdl.quit)() };
        return Err(format!(
            "failed to create webOS GLES context: {}",
            attempt_errors.join(" | ")
        )
        .into());
    }

    if let Some(set_swap) = sdl.gl_set_swap_interval {
        unsafe {
            let _ = set_swap(1);
        }
    }

    // Resolve core GLES2 symbols directly from libGLESv2.so.2 first!
    // On webOS 3.5 (EGL 1.4), SDL_GL_GetProcAddress / eglGetProcAddress returns NULL
    // for core GLES2 functions like glGetString, which caused an instant SIGSEGV.
    log_server::set_checkpoint(6);
    let gles_lib = GlesLib::load().map_err(std::io::Error::other)?;

    log_server::set_checkpoint(7);
    let is_gles2 = negotiated.0 == 2;
    let gl = Arc::new(unsafe {
        glow::Context::from_loader_function(|name| {
            let Ok(cname) = CString::new(name) else {
                return std::ptr::null();
            };
            let mut ptr = gles_lib.symbol(&cname);
            if ptr.is_null()
                && let Some(get_proc) = sdl.gl_get_proc_address
            {
                ptr = get_proc(cname.as_ptr());
            }
            if !ptr.is_null() && name == "glShaderSource" {
                REAL_GL_SHADER_SOURCE.store(ptr.cast_mut(), Ordering::SeqCst);
                return webos_gl_shader_source as *const () as *const c_void;
            }
            if !ptr.is_null() && is_gles2 && name == "glTexImage2D" {
                REAL_GL_TEX_IMAGE_2D.store(ptr.cast_mut(), Ordering::SeqCst);
                return webos_gl_tex_image_2d as *const () as *const c_void;
            }
            if !ptr.is_null() && is_gles2 && name == "glBufferData" {
                REAL_GL_BUFFER_DATA.store(ptr.cast_mut(), Ordering::SeqCst);
                return webos_gl_buffer_data as *const () as *const c_void;
            }
            if !ptr.is_null() && is_gles2 && name == "glDrawElements" {
                REAL_GL_DRAW_ELEMENTS.store(ptr.cast_mut(), Ordering::SeqCst);
                return webos_gl_draw_elements as *const () as *const c_void;
            }
            ptr
        })
    });

    log_server::set_checkpoint(8);
    let caps = GraphicsCapabilities {
        gl_es_version: negotiated,
        vendor: unsafe { gl.get_parameter_string(glow::VENDOR) },
        renderer: unsafe { gl.get_parameter_string(glow::RENDERER) },
    };
    let gl_version = unsafe { gl.get_parameter_string(glow::VERSION) };
    let gl_exts = unsafe { gl.get_parameter_string(glow::EXTENSIONS) };
    log_server::push_log(
        "INFO",
        &format!(
            "webOS GLES {}.{} initialized: vendor={} renderer={} version={}",
            caps.gl_es_version.0, caps.gl_es_version.1, caps.vendor, caps.renderer, gl_version
        ),
    );
    log_server::push_log("INFO", &format!("GL_EXTENSIONS: {gl_exts}"));
    let force_u16 = std::env::var("SPOTIFAST_FORCE_U16_INDICES")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let has_uint_indices = gl_exts
        .split_whitespace()
        .any(|ext| ext == "GL_OES_element_index_uint");
    let use_u16_indices = is_gles2 && (force_u16 || !has_uint_indices);
    DOWNCAST_U32_INDICES.store(use_u16_indices, Ordering::SeqCst);
    log_server::push_log(
        "INFO",
        &format!(
            "Index mode: {} (GL_OES_element_index_uint={}, forced_u16={})",
            if use_u16_indices {
                "GL_UNSIGNED_SHORT (u16 fallback)"
            } else {
                "GL_UNSIGNED_INT"
            },
            has_uint_indices,
            force_u16
        ),
    );

    log_server::set_checkpoint(9);
    let mut painter = egui_glow::Painter::new(Arc::clone(&gl), "", None, false)
        .map_err(|e| std::io::Error::other(format!("egui_glow::Painter::new failed: {e}")))?;
    log_server::push_log("INFO", "egui_glow::Painter initialized successfully");

    let egui_ctx = egui::Context::default();
    let power = WebOsPower::new();
    let user_event_type = sdl.register_events.map(|f| unsafe { f(1) }).unwrap_or(0);
    let _waker = SdlWaker {
        push_event: sdl.push_event,
        user_event_type,
    };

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
    let mut running = true;
    let mut in_background = false;
    let mut events_buf: Vec<egui::Event> = Vec::new();
    let mut ev = SdlEvent { padding: [0u8; 64] };

    while running {
        let wait_ms = if in_background { 250 } else { 16 };
        let got_event = if let Some(wait_fn) = sdl.wait_event_timeout {
            unsafe { wait_fn(&mut ev, wait_ms) != 0 }
        } else {
            let has = unsafe { (sdl.poll_event)(&mut ev) != 0 };
            if !has {
                std::thread::sleep(Duration::from_millis(wait_ms as u64));
            }
            has
        };

        if got_event {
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

        let mut width = 1280_i32;
        let mut height = 720_i32;
        if let Some(get_size) = sdl.get_window_size {
            unsafe {
                get_size(window, &mut width, &mut height);
            }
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
                    "GLES {}.{} ({} / {})",
                    caps.gl_es_version.0, caps.gl_es_version.1, caps.vendor, caps.renderer
                ));
                ui.label(format!("Live diagnostic logs: {lan_url}"));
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
        frame_idx = frame_idx.saturating_add(1);
        if frame_idx == 1 {
            let gl_err = unsafe { gl.get_error() };
            log_server::push_log(
                "INFO",
                &format!(
                    "First frame rendered ({width}x{height}, glGetError=0x{gl_err:x}, u16_indices={use_u16_indices})"
                ),
            );
        }
        if !screenshot_taken
            && frame_idx >= 3
            && let Some(ref path) = screenshot_path
        {
            save_framebuffer_screenshot(&gl, width, height, path);
            screenshot_taken = true;
        }
        unsafe {
            (sdl.gl_swap_window)(window);
        }
        if let Some(limit) = auto_quit_frames
            && frame_idx >= limit
        {
            log_server::push_log(
                "INFO",
                &format!("Auto-quit reached after {frame_idx} rendered frames"),
            );
            running = false;
        }
    }

    log_server::set_status("shutting_down");
    painter.destroy();
    drop(gl);
    drop(gles_lib);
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
    fn webos_hints_enable_back_and_exit_keys_and_disable_ribbon() {
        let hints = webos_sdl_hints();
        assert_eq!(
            hints,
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
}
