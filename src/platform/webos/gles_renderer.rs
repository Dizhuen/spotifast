//! Pure OpenGL ES 2.0/3.0 renderer support and GLSL ES 1.00/3.00 shaders for LG webOS 3.5.
//!
//! Designed for ARM Mali-400 MP (OpenGL ES 2.0, GLSL ES 1.00, EGL 1.4, Wayland)
//! without any desktop OpenGL extensions or desktop-only GL calls.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

use glow::HasContext as _;

use crate::platform::webos::log_server;

/// Maximum vertex count per draw call when `GL_OES_element_index_uint` is absent (`u16` indices).
pub const MAX_U16_VERTICES: usize = u16::MAX as usize;

/// Canonical `egui` vertex shader adapted for GLSL ES 1.00 (`#version 100`).
///
/// Preserves upstream `egui_glow` math (`gl_Position`, `a_srgba / 255.0`, `v_tc`)
/// while avoiding Mali-400 MP's `P0001` preprocessor bug by using `#ifdef GL_FRAGMENT_PRECISION_HIGH`.
pub const EGUI_VERTEX_SHADER_ES100: &str = "\
#version 100
#ifdef GL_FRAGMENT_PRECISION_HIGH
    precision highp float;
#else
    precision mediump float;
#endif

uniform vec2 u_screen_size;
attribute vec2 a_pos;
attribute vec4 a_srgba;
attribute vec2 a_tc;
varying vec4 v_rgba_in_gamma;
varying vec2 v_tc;

void main() {
    gl_Position = vec4(
        2.0 * a_pos.x / u_screen_size.x - 1.0,
        1.0 - 2.0 * a_pos.y / u_screen_size.y,
        0.0,
        1.0
    );
    v_rgba_in_gamma = a_srgba / 255.0;
    v_tc = a_tc;
}
";

/// Canonical `egui` fragment shader adapted for GLSL ES 1.00 (`#version 100`).
///
/// Preserves upstream `egui_glow` gamma-space multiplication (`v_rgba_in_gamma * texture2D(u_sampler, v_tc)`)
/// and `interleaved_gradient_noise` dithering without desktop extensions or `P0001` preprocessor bugs.
pub const EGUI_FRAGMENT_SHADER_ES100: &str = "\
#version 100
#ifdef GL_FRAGMENT_PRECISION_HIGH
    precision highp float;
#else
    precision mediump float;
#endif

uniform sampler2D u_sampler;
varying vec4 v_rgba_in_gamma;
varying vec2 v_tc;

float interleaved_gradient_noise(vec2 n) {
    float f = 0.06711056 * n.x + 0.00583715 * n.y;
    return fract(52.9829189 * fract(f));
}

vec3 dither_interleaved(vec3 rgb, float levels) {
    float noise = interleaved_gradient_noise(gl_FragCoord.xy);
    noise = (noise - 0.5) * 0.95;
    return rgb + noise / (levels - 1.0);
}

void main() {
    vec4 texture_in_gamma = texture2D(u_sampler, v_tc);
    vec4 frag_color_gamma = v_rgba_in_gamma * texture_in_gamma;
    frag_color_gamma.rgb = dither_interleaved(frag_color_gamma.rgb, 256.0);
    gl_FragColor = frag_color_gamma;
}
";

/// Canonical `egui` vertex shader adapted for GLSL ES 3.00 (`#version 300 es`).
pub const EGUI_VERTEX_SHADER_ES300: &str = "\
#version 300 es
#ifdef GL_FRAGMENT_PRECISION_HIGH
    precision highp float;
#else
    precision mediump float;
#endif

uniform vec2 u_screen_size;
in vec2 a_pos;
in vec4 a_srgba;
in vec2 a_tc;
out vec4 v_rgba_in_gamma;
out vec2 v_tc;

void main() {
    gl_Position = vec4(
        2.0 * a_pos.x / u_screen_size.x - 1.0,
        1.0 - 2.0 * a_pos.y / u_screen_size.y,
        0.0,
        1.0
    );
    v_rgba_in_gamma = a_srgba / 255.0;
    v_tc = a_tc;
}
";

/// Canonical `egui` fragment shader adapted for GLSL ES 3.00 (`#version 300 es`).
pub const EGUI_FRAGMENT_SHADER_ES300: &str = "\
#version 300 es
#ifdef GL_FRAGMENT_PRECISION_HIGH
    precision highp float;
#else
    precision mediump float;
#endif

uniform sampler2D u_sampler;
in vec4 v_rgba_in_gamma;
in vec2 v_tc;
out vec4 f_color;

float interleaved_gradient_noise(vec2 n) {
    float f = 0.06711056 * n.x + 0.00583715 * n.y;
    return fract(52.9829189 * fract(f));
}

vec3 dither_interleaved(vec3 rgb, float levels) {
    float noise = interleaved_gradient_noise(gl_FragCoord.xy);
    noise = (noise - 0.5) * 0.95;
    return rgb + noise / (levels - 1.0);
}

void main() {
    vec4 texture_in_gamma = texture(u_sampler, v_tc);
    vec4 frag_color_gamma = v_rgba_in_gamma * texture_in_gamma;
    frag_color_gamma.rgb = dither_interleaved(frag_color_gamma.rgb, 256.0);
    f_color = frag_color_gamma;
}
";

fn is_mali400_precision_high_guard(trimmed: &str) -> bool {
    if !trimmed.starts_with('#') {
        return false;
    }
    let compact: String = trimmed
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t'))
        .collect();
    matches!(
        compact.as_str(),
        "#ifdefined(GL_FRAGMENT_PRECISION_HIGH)&&GL_FRAGMENT_PRECISION_HIGH==1"
            | "#ifdefinedGL_FRAGMENT_PRECISION_HIGH&&GL_FRAGMENT_PRECISION_HIGH==1"
            | "#ifdefined(GL_FRAGMENT_PRECISION_HIGH)&&(GL_FRAGMENT_PRECISION_HIGH==1)"
            | "#ifdefined(GL_FRAGMENT_PRECISION_HIGH)&&1==GL_FRAGMENT_PRECISION_HIGH"
            | "#ifdefined(GL_FRAGMENT_PRECISION_HIGH)&&(1==GL_FRAGMENT_PRECISION_HIGH)"
            | "#ifGL_FRAGMENT_PRECISION_HIGH==1&&defined(GL_FRAGMENT_PRECISION_HIGH)"
            | "#if(GL_FRAGMENT_PRECISION_HIGH==1)&&defined(GL_FRAGMENT_PRECISION_HIGH)"
    )
}

/// Sanitizes GLSL ES 1.00 shader source for ARM Mali-400 MP's preprocessor, which
/// does not short-circuit `#if defined(X) && X == 1` and fails with
/// `P0001: Error parsing constant expression` when `GL_FRAGMENT_PRECISION_HIGH`
/// is undefined.
///
/// Rewrites all whitespace variants of that `#if` guard to `#ifdef GL_FRAGMENT_PRECISION_HIGH`
/// and never injects `#define GL_FRAGMENT_PRECISION_HIGH 0`.
pub fn sanitize_gles100_shader_for_mali400(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for segment in src.split_inclusive('\n') {
        let (line, ending) = if let Some(stripped) = segment.strip_suffix("\r\n") {
            (stripped, "\r\n")
        } else if let Some(stripped) = segment.strip_suffix('\n') {
            (stripped, "\n")
        } else {
            (segment, "")
        };
        let indent_len = line.len() - line.trim_start_matches([' ', '\t']).len();
        let indent = &line[..indent_len];
        let trimmed = line[indent_len..].trim_end_matches([' ', '\t']);
        if is_mali400_precision_high_guard(trimmed) {
            out.push_str(indent);
            out.push_str("#ifdef GL_FRAGMENT_PRECISION_HIGH");
            out.push_str(ending);
        } else {
            out.push_str(segment);
        }
    }
    out
}

/// Extended GPU and OpenGL ES capability diagnostics for LG webOS 3.5.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlesCapabilities {
    pub gl_es_version: (u8, u8),
    pub vendor: String,
    pub renderer: String,
    pub version_string: String,
    pub extensions: String,
    pub max_texture_size: i32,
    pub has_uint_indices: bool,
    pub has_vao: bool,
    pub has_npot: bool,
    pub use_u16_indices: bool,
    pub is_software_renderer: bool,
}

/// Returns `true` when `GL_RENDERER` matches a known software rasterizer
/// (`llvmpipe`, `softpipe`, `swrast`, or `swiftshader`, case-insensitive).
#[must_use]
pub fn is_software_gl_renderer(renderer: &str) -> bool {
    let lower = renderer.to_ascii_lowercase();
    lower.contains("llvmpipe")
        || lower.contains("softpipe")
        || lower.contains("swrast")
        || lower.contains("swiftshader")
}

/// Probes OpenGL ES capabilities from an active `glow::Context`.
pub fn probe_gles_capabilities(gl: &glow::Context, negotiated: (u8, u8)) -> GlesCapabilities {
    let (vendor, renderer, version_string, extensions, raw_max_tex) = unsafe {
        (
            gl.get_parameter_string(glow::VENDOR),
            gl.get_parameter_string(glow::RENDERER),
            gl.get_parameter_string(glow::VERSION),
            gl.get_parameter_string(glow::EXTENSIONS),
            gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE),
        )
    };
    let max_texture_size = if raw_max_tex <= 0 { 2048 } else { raw_max_tex };

    let has_ext = |needle: &str| extensions.split_whitespace().any(|ext| ext == needle);
    let is_gles2 = negotiated.0 == 2;
    let has_uint_indices = negotiated.0 >= 3 || has_ext("GL_OES_element_index_uint");
    let has_vao = negotiated.0 >= 3 || has_ext("GL_OES_vertex_array_object");
    let has_npot = negotiated.0 >= 3 || has_ext("GL_OES_texture_npot");

    let force_u16 = std::env::var("SPOTIFAST_FORCE_U16_INDICES")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let use_u16_indices = is_gles2 && (force_u16 || !has_uint_indices);
    let is_software_renderer = is_software_gl_renderer(&renderer);

    GlesCapabilities {
        gl_es_version: negotiated,
        vendor,
        renderer,
        version_string,
        extensions,
        max_texture_size,
        has_uint_indices,
        has_vao,
        has_npot,
        use_u16_indices,
        is_software_renderer,
    }
}

/// Drains and returns all pending OpenGL ES error codes (capped at 64 iterations).
pub fn check_gl_errors(gl: &glow::Context) -> Vec<u32> {
    let mut errors = Vec::new();
    for _ in 0..64 {
        let err = unsafe { gl.get_error() };
        if err == glow::NO_ERROR {
            break;
        }
        errors.push(err);
    }
    errors
}

/// Splits any `egui::ClippedPrimitive` mesh exceeding [`MAX_U16_VERTICES`] (65,535) vertices
/// into triangle-preserving sub-meshes so `u16` index buffers on Mali-400 MP never truncate indices.
///
/// Meshes with `<= 65535` vertices take a zero-copy fast path.
pub fn split_primitives_for_u16_indices(
    primitives: Vec<egui::ClippedPrimitive>,
) -> Vec<egui::ClippedPrimitive> {
    let needs_split = primitives.iter().any(|clipped| {
        matches!(
            &clipped.primitive,
            egui::epaint::Primitive::Mesh(mesh) if mesh.vertices.len() > MAX_U16_VERTICES
        )
    });
    if !needs_split {
        return primitives;
    }

    let mut out = Vec::with_capacity(primitives.len());
    for clipped in primitives {
        match clipped.primitive {
            egui::epaint::Primitive::Mesh(mesh) if mesh.vertices.len() > MAX_U16_VERTICES => {
                split_large_mesh(clipped.clip_rect, mesh, &mut out);
            }
            other => {
                out.push(egui::ClippedPrimitive {
                    clip_rect: clipped.clip_rect,
                    primitive: other,
                });
            }
        }
    }
    out
}

fn split_large_mesh(
    clip_rect: egui::Rect,
    mesh: egui::epaint::Mesh,
    out: &mut Vec<egui::ClippedPrimitive>,
) {
    let vertex_count = mesh.vertices.len();
    let mut remap = vec![u32::MAX; vertex_count];
    let mut touched: Vec<u32> = Vec::new();
    let mut cur_vertices: Vec<egui::epaint::Vertex> = Vec::new();
    let mut cur_indices: Vec<u32> = Vec::new();

    for tri in mesh.indices.as_chunks::<3>().0 {
        let [i0, i1, i2] = *tri;
        if (i0 as usize) >= vertex_count
            || (i1 as usize) >= vertex_count
            || (i2 as usize) >= vertex_count
        {
            continue;
        }

        let mut needed = 0usize;
        if remap[i0 as usize] == u32::MAX {
            needed += 1;
        }
        if i1 != i0 && remap[i1 as usize] == u32::MAX {
            needed += 1;
        }
        if i2 != i0 && i2 != i1 && remap[i2 as usize] == u32::MAX {
            needed += 1;
        }

        if cur_vertices.len() + needed > MAX_U16_VERTICES && !cur_indices.is_empty() {
            out.push(egui::ClippedPrimitive {
                clip_rect,
                primitive: egui::epaint::Primitive::Mesh(egui::epaint::Mesh {
                    texture_id: mesh.texture_id,
                    vertices: std::mem::take(&mut cur_vertices),
                    indices: std::mem::take(&mut cur_indices),
                }),
            });
            for idx in touched.drain(..) {
                remap[idx as usize] = u32::MAX;
            }
        }

        for idx in [i0, i1, i2] {
            let slot = &mut remap[idx as usize];
            if *slot == u32::MAX {
                let new_idx = cur_vertices.len() as u32;
                cur_vertices.push(mesh.vertices[idx as usize]);
                *slot = new_idx;
                touched.push(idx);
            }
            cur_indices.push(*slot);
        }
    }

    if !cur_indices.is_empty() {
        out.push(egui::ClippedPrimitive {
            clip_rect,
            primitive: egui::epaint::Primitive::Mesh(egui::epaint::Mesh {
                texture_id: mesh.texture_id,
                vertices: cur_vertices,
                indices: cur_indices,
            }),
        });
    }
}

/// Function pointer signature for `SDL_GL_GetProcAddress`.
pub type GlGetProcAddressFn = unsafe extern "C" fn(proc: *const c_char) -> *const c_void;

/// Grouped global dispatch table for Mali-400 MP GLES 2.0 shims.
/// Reset atomically via [`reset_gles_shims`] in `Drop for WebOsGlContext`
/// before `gles_lib` (`libGLESv2.so.2`) is unloaded.
struct GlesShimTable {
    shader_source: AtomicPtr<c_void>,
    tex_image_2d: AtomicPtr<c_void>,
    buffer_data: AtomicPtr<c_void>,
    draw_elements: AtomicPtr<c_void>,
    downcast_u32_indices: AtomicBool,
}

impl GlesShimTable {
    const fn new() -> Self {
        Self {
            shader_source: AtomicPtr::new(std::ptr::null_mut()),
            tex_image_2d: AtomicPtr::new(std::ptr::null_mut()),
            buffer_data: AtomicPtr::new(std::ptr::null_mut()),
            draw_elements: AtomicPtr::new(std::ptr::null_mut()),
            downcast_u32_indices: AtomicBool::new(false),
        }
    }

    fn reset(&self) {
        self.shader_source
            .store(std::ptr::null_mut(), Ordering::SeqCst);
        self.tex_image_2d
            .store(std::ptr::null_mut(), Ordering::SeqCst);
        self.buffer_data
            .store(std::ptr::null_mut(), Ordering::SeqCst);
        self.draw_elements
            .store(std::ptr::null_mut(), Ordering::SeqCst);
        self.downcast_u32_indices.store(false, Ordering::SeqCst);
    }
}

static GLES_SHIMS: GlesShimTable = GlesShimTable::new();

/// Clears all installed GLES 2.0 shim function pointers before unloading `libGLESv2.so.2`.
pub fn reset_gles_shims() {
    GLES_SHIMS.reset();
}
static FRAME_DRAW_CALLS: AtomicU32 = AtomicU32::new(0);
static FRAME_TRIANGLES: AtomicU32 = AtomicU32::new(0);
static FRAME_U32_DOWNCASTS: AtomicU32 = AtomicU32::new(0);
static FRAME_TEXTURE_UPLOADS: AtomicU32 = AtomicU32::new(0);

/// Lightweight per-frame GPU submission counters collected with `Ordering::Relaxed`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameGpuCounters {
    pub draw_calls: u32,
    pub triangles: u32,
    pub u32_to_u16_downcasts: u32,
    pub texture_uploads: u32,
}

/// Records one GPU draw call and its triangle count (zero-allocation, `Ordering::Relaxed`).
#[inline]
pub fn record_draw_call(triangles: u32) {
    FRAME_DRAW_CALLS.fetch_add(1, Ordering::Relaxed);
    FRAME_TRIANGLES.fetch_add(triangles, Ordering::Relaxed);
}

/// Records one `u32 -> u16` element-index buffer downcast (zero-allocation, `Ordering::Relaxed`).
#[inline]
pub fn record_u32_downcast() {
    FRAME_U32_DOWNCASTS.fetch_add(1, Ordering::Relaxed);
}

/// Records one `glTexImage2D` texture upload (zero-allocation, `Ordering::Relaxed`).
#[inline]
pub fn record_texture_upload() {
    FRAME_TEXTURE_UPLOADS.fetch_add(1, Ordering::Relaxed);
}

/// Atomically drains and returns the current frame's GPU counters (`Ordering::Relaxed`).
#[inline]
#[must_use]
pub fn take_frame_gpu_counters() -> FrameGpuCounters {
    FrameGpuCounters {
        draw_calls: FRAME_DRAW_CALLS.swap(0, Ordering::Relaxed),
        triangles: FRAME_TRIANGLES.swap(0, Ordering::Relaxed),
        u32_to_u16_downcasts: FRAME_U32_DOWNCASTS.swap(0, Ordering::Relaxed),
        texture_uploads: FRAME_TEXTURE_UPLOADS.swap(0, Ordering::Relaxed),
    }
}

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
type GlBufferDataFn =
    unsafe extern "C" fn(target: u32, size: isize, data: *const c_void, usage: u32);
type GlDrawElementsFn =
    unsafe extern "C" fn(mode: u32, count: i32, ty: u32, indices: *const c_void);

/// Translates ES 3.0 sized internal formats (`GL_RGBA8`, `GL_SRGB8_ALPHA8`) to `format`
/// (`GL_RGBA`) as required by OpenGL ES 2.0 spec §3.7.1.
pub fn translate_es2_internal_format(internalformat: i32, format: u32) -> i32 {
    const GL_RGBA8: i32 = 0x8058;
    const GL_SRGB8_ALPHA8: i32 = 0x8C43;
    if internalformat == GL_RGBA8 || internalformat == GL_SRGB8_ALPHA8 {
        format as i32
    } else {
        internalformat
    }
}

thread_local! {
    static U16_SCRATCH: RefCell<Vec<u16>> = RefCell::new(Vec::with_capacity(4096));
}

/// Downcasts native-endian `u32` element indices into a reusable `Vec<u16>` scratch buffer.
///
/// Uses an aligned `&[u32]` fast path for LLVM auto-vectorization (ARMv7 NEON `vqmovn.u32`)
/// and falls back to `as_chunks::<4>()` for unaligned slices.
pub fn downcast_u32_indices_into_u16(bytes: &[u8], out: &mut Vec<u16>) {
    let count = bytes.len() / 4;
    out.clear();
    out.reserve(count);

    let (prefix, aligned, suffix) = unsafe { bytes.align_to::<u32>() };
    if prefix.is_empty() && suffix.len() < 4 {
        out.extend(
            aligned
                .iter()
                .map(|&idx| idx.min(u32::from(u16::MAX)) as u16),
        );
    } else {
        let (chunks, _) = bytes.as_chunks::<4>();
        out.extend(
            chunks
                .iter()
                .map(|&chunk| u32::from_ne_bytes(chunk).min(u32::from(u16::MAX)) as u16),
        );
    }
}

/// Zero-allocation helper that downcasts `u32` element indices into the thread-local
/// `U16_SCRATCH` buffer and passes the resulting `&[u16]` slice to `f`.
pub fn with_downcast_u32_indices_scratch<R>(bytes: &[u8], f: impl FnOnce(&[u16]) -> R) -> R {
    U16_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut buf) => {
            downcast_u32_indices_into_u16(bytes, &mut buf);
            f(&buf)
        }
        Err(_) => {
            let mut fallback = Vec::with_capacity(bytes.len() / 4);
            downcast_u32_indices_into_u16(bytes, &mut fallback);
            f(&fallback)
        }
    })
}

/// Downcasts native-endian `u32` element indices to a newly allocated `Vec<u16>`.
pub fn downcast_u32_indices_to_u16(bytes: &[u8]) -> Vec<u16> {
    let mut u16_buf = Vec::with_capacity(bytes.len() / 4);
    downcast_u32_indices_into_u16(bytes, &mut u16_buf);
    u16_buf
}

/// Translates `GL_UNSIGNED_INT` draw calls to `GL_UNSIGNED_SHORT` when `downcast_u32` is active.
pub fn translate_draw_elements_type(ty: u32, downcast_u32: bool) -> u32 {
    const GL_UNSIGNED_INT: u32 = 0x1405;
    const GL_UNSIGNED_SHORT: u32 = 0x1403;
    if downcast_u32 && ty == GL_UNSIGNED_INT {
        GL_UNSIGNED_SHORT
    } else {
        ty
    }
}

/// Adjusts the element buffer byte-offset pointer when downcasting `GL_UNSIGNED_INT` (4 bytes)
/// to `GL_UNSIGNED_SHORT` (2 bytes) by halving the byte offset.
#[inline]
pub fn translate_draw_elements_offset(
    ty: u32,
    indices: *const c_void,
    downcast_u32: bool,
) -> *const c_void {
    const GL_UNSIGNED_INT: u32 = 0x1405;
    if downcast_u32 && ty == GL_UNSIGNED_INT {
        ((indices as usize) / 2) as *const c_void
    } else {
        indices
    }
}

unsafe extern "C" fn webos_gl_shader_source(
    shader: u32,
    count: i32,
    string: *const *const c_char,
    length: *const i32,
) {
    let raw = GLES_SHIMS.shader_source.load(Ordering::Acquire);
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
    let raw = GLES_SHIMS.tex_image_2d.load(Ordering::Acquire);
    if raw.is_null() {
        return;
    }
    let real_fn: GlTexImage2DFn = unsafe { std::mem::transmute(raw) };
    record_texture_upload();
    let fixed_internal = translate_es2_internal_format(internalformat, format);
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

unsafe extern "C" fn webos_gl_buffer_data(
    target: u32,
    size: isize,
    data: *const c_void,
    usage: u32,
) {
    let raw = GLES_SHIMS.buffer_data.load(Ordering::Acquire);
    if raw.is_null() {
        return;
    }
    let real_fn: GlBufferDataFn = unsafe { std::mem::transmute(raw) };
    const GL_ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    if GLES_SHIMS.downcast_u32_indices.load(Ordering::Relaxed)
        && target == GL_ELEMENT_ARRAY_BUFFER
        && !data.is_null()
        && size > 0
        && size % 4 == 0
    {
        record_u32_downcast();
        let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) };
        with_downcast_u32_indices_scratch(bytes, |u16_buf| unsafe {
            real_fn(
                target,
                (u16_buf.len() * 2) as isize,
                u16_buf.as_ptr().cast::<c_void>(),
                usage,
            )
        });
        return;
    }
    unsafe { real_fn(target, size, data, usage) };
}

unsafe extern "C" fn webos_gl_draw_elements(
    mode: u32,
    count: i32,
    ty: u32,
    indices: *const c_void,
) {
    let raw = GLES_SHIMS.draw_elements.load(Ordering::Acquire);
    if raw.is_null() {
        return;
    }
    let real_fn: GlDrawElementsFn = unsafe { std::mem::transmute(raw) };
    record_draw_call(count.max(0) as u32 / 3);
    let downcast = GLES_SHIMS.downcast_u32_indices.load(Ordering::Relaxed);
    let fixed_ty = translate_draw_elements_type(ty, downcast);
    let fixed_indices = translate_draw_elements_offset(ty, indices, downcast);
    unsafe { real_fn(mode, count, fixed_ty, fixed_indices) };
}

/// Dynamically loaded `libGLESv2.so.2` handle.
pub struct GlesLib {
    handle: *mut c_void,
}

impl GlesLib {
    /// Loads `libGLESv2.so.2` via `dlopen` (respecting `SPOTIFAST_GLES_PATH` override).
    pub fn load() -> Result<Self, String> {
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

    /// Resolves a GLES symbol directly from `libGLESv2.so.2` via `dlsym`.
    pub fn symbol(&self, cname: &CStr) -> *const c_void {
        unsafe { libc::dlsym(self.handle, cname.as_ptr()).cast_const() }
    }
}

impl Drop for GlesLib {
    fn drop(&mut self) {
        // Clear GLES 2.0 shim function pointers before dlclose() unloads libGLESv2.so.2.
        reset_gles_shims();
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

/// Initialized OpenGL ES context, probed GPU capabilities, and owning `libGLESv2.so.2` handle.
///
/// Field order ensures `gl` is dropped before `gles_lib` (`dlclose`).
pub struct WebOsGlContext {
    pub gl: Arc<glow::Context>,
    pub capabilities: GlesCapabilities,
    pub gles_lib: GlesLib,
}

/// Creates a pure OpenGL ES `glow::Context` for LG webOS 3.5.
///
/// Resolves symbols via `dlsym` on `libGLESv2.so.2` FIRST, using `SDL_GL_GetProcAddress`
/// only as a fallback (EGL 1.4 returns `NULL` for core GLES2 symbols). Installs safe
/// GLES 2.0 shims for Mali-400 MP (`glShaderSource`, `glTexImage2D`, `glBufferData`,
/// `glDrawElements`) and probes [`GlesCapabilities`].
pub fn create_webos_gl_context(
    negotiated: (u8, u8),
    sdl_get_proc_address: Option<GlGetProcAddressFn>,
) -> Result<WebOsGlContext, String> {
    let gles_lib = GlesLib::load()?;
    let is_gles2 = negotiated.0 == 2;
    let gl = Arc::new(unsafe {
        glow::Context::from_loader_function(|name| {
            let Ok(cname) = CString::new(name) else {
                return std::ptr::null();
            };
            let mut ptr = gles_lib.symbol(&cname);
            if ptr.is_null()
                && let Some(get_proc) = sdl_get_proc_address
            {
                ptr = get_proc(cname.as_ptr());
            }
            if !ptr.is_null() && name == "glShaderSource" {
                GLES_SHIMS
                    .shader_source
                    .store(ptr.cast_mut(), Ordering::SeqCst);
                return webos_gl_shader_source as *const () as *const c_void;
            }
            if !ptr.is_null() && is_gles2 && name == "glTexImage2D" {
                GLES_SHIMS
                    .tex_image_2d
                    .store(ptr.cast_mut(), Ordering::SeqCst);
                return webos_gl_tex_image_2d as *const () as *const c_void;
            }
            if !ptr.is_null() && is_gles2 && name == "glBufferData" {
                GLES_SHIMS
                    .buffer_data
                    .store(ptr.cast_mut(), Ordering::SeqCst);
                return webos_gl_buffer_data as *const () as *const c_void;
            }
            if !ptr.is_null() && is_gles2 && name == "glDrawElements" {
                GLES_SHIMS
                    .draw_elements
                    .store(ptr.cast_mut(), Ordering::SeqCst);
                return webos_gl_draw_elements as *const () as *const c_void;
            }
            ptr
        })
    });

    let capabilities = probe_gles_capabilities(&gl, negotiated);
    GLES_SHIMS
        .downcast_u32_indices
        .store(capabilities.use_u16_indices, Ordering::SeqCst);

    Ok(WebOsGlContext {
        gl,
        capabilities,
        gles_lib,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{Mesh, Primitive, Vertex};

    #[test]
    fn sanitize_rewrites_mali400_precision_high_variants() {
        let cases = [
            "#if defined(GL_FRAGMENT_PRECISION_HIGH) && GL_FRAGMENT_PRECISION_HIGH == 1\n",
            "    #if defined ( GL_FRAGMENT_PRECISION_HIGH ) && GL_FRAGMENT_PRECISION_HIGH == 1\r\n",
            "\t#if defined GL_FRAGMENT_PRECISION_HIGH && GL_FRAGMENT_PRECISION_HIGH == 1\n",
            "#if defined(GL_FRAGMENT_PRECISION_HIGH) && (GL_FRAGMENT_PRECISION_HIGH == 1)",
            "#if GL_FRAGMENT_PRECISION_HIGH == 1 && defined(GL_FRAGMENT_PRECISION_HIGH)\n",
            "#if defined(GL_FRAGMENT_PRECISION_HIGH) && 1 == GL_FRAGMENT_PRECISION_HIGH\n",
        ];
        for src in cases {
            let out = sanitize_gles100_shader_for_mali400(src);
            assert!(
                out.contains("#ifdef GL_FRAGMENT_PRECISION_HIGH"),
                "failed to rewrite: {src:?} -> {out:?}"
            );
            assert!(
                !out.contains("GL_FRAGMENT_PRECISION_HIGH == 1"),
                "left P0001 expression: {out:?}"
            );
            assert!(
                !out.contains("#define GL_FRAGMENT_PRECISION_HIGH"),
                "must never define reserved GL_* macro: {out:?}"
            );
        }

        let untouched = "#version 100\n#if 1\nprecision mediump float;\n#endif\n";
        assert_eq!(sanitize_gles100_shader_for_mali400(untouched), untouched);
    }

    #[test]
    fn shaders_have_no_desktop_directives_or_mali400_p0001_bug() {
        let all_shaders = [
            ("ES100 vert", EGUI_VERTEX_SHADER_ES100, "#version 100"),
            ("ES100 frag", EGUI_FRAGMENT_SHADER_ES100, "#version 100"),
            ("ES300 vert", EGUI_VERTEX_SHADER_ES300, "#version 300 es"),
            ("ES300 frag", EGUI_FRAGMENT_SHADER_ES300, "#version 300 es"),
        ];

        for (label, src, expected_version) in all_shaders {
            assert!(
                src.starts_with(expected_version),
                "{label} must start with {expected_version}"
            );
            assert!(
                src.contains("#ifdef GL_FRAGMENT_PRECISION_HIGH"),
                "{label} must use #ifdef GL_FRAGMENT_PRECISION_HIGH"
            );
            assert!(
                src.contains("precision highp float;") && src.contains("precision mediump float;"),
                "{label} must include highp/mediump precision qualifiers"
            );
            for forbidden in [
                "GL_FRAGMENT_PRECISION_HIGH == 1",
                "defined(GL_FRAGMENT_PRECISION_HIGH) &&",
                "#define GL_FRAGMENT_PRECISION_HIGH",
                "#version 120",
                "#version 140",
                "#version 330",
                "glPolygonMode",
                "GL_FRAMEBUFFER_SRGB",
                "ARB_framebuffer_sRGB",
                "GL_ARB_",
            ] {
                assert!(
                    !src.contains(forbidden),
                    "{label} must not contain forbidden desktop/buggy directive {forbidden:?}"
                );
            }
        }

        for vert in [EGUI_VERTEX_SHADER_ES100, EGUI_VERTEX_SHADER_ES300] {
            assert!(vert.contains("u_screen_size"));
            assert!(vert.contains("a_pos"));
            assert!(vert.contains("a_srgba"));
            assert!(vert.contains("a_tc"));
            assert!(vert.contains("a_srgba / 255.0"));
        }

        for frag in [EGUI_FRAGMENT_SHADER_ES100, EGUI_FRAGMENT_SHADER_ES300] {
            assert!(frag.contains("u_sampler"));
            assert!(frag.contains("interleaved_gradient_noise"));
            assert!(frag.contains("dither_interleaved"));
            assert!(frag.contains("v_rgba_in_gamma * texture_in_gamma"));
        }
    }

    fn make_vertex(i: usize) -> Vertex {
        Vertex {
            pos: egui::pos2(i as f32, (i * 2) as f32),
            uv: egui::pos2((i % 256) as f32 / 256.0, ((i / 256) % 256) as f32 / 256.0),
            color: egui::Color32::from_rgba_unmultiplied(
                (i & 0xFF) as u8,
                ((i >> 8) & 0xFF) as u8,
                ((i >> 16) & 0xFF) as u8,
                255,
            ),
        }
    }

    #[test]
    fn split_primitives_fast_path_for_small_mesh() {
        let mut mesh = Mesh::with_texture(egui::TextureId::Managed(1));
        mesh.vertices = (0..100).map(make_vertex).collect();
        mesh.indices = vec![0, 1, 2, 2, 3, 0];
        let clip_rect = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(100.0, 100.0));
        let input = vec![egui::ClippedPrimitive {
            clip_rect,
            primitive: Primitive::Mesh(mesh.clone()),
        }];

        let output = split_primitives_for_u16_indices(input);
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].clip_rect, clip_rect);
        match &output[0].primitive {
            Primitive::Mesh(out_mesh) => {
                assert_eq!(out_mesh.texture_id, mesh.texture_id);
                assert_eq!(out_mesh.vertices, mesh.vertices);
                assert_eq!(out_mesh.indices, mesh.indices);
            }
            _ => panic!("expected Mesh primitive"),
        }
    }

    #[test]
    fn split_primitives_splits_large_mesh_preserving_all_triangles_and_vertices() {
        let total_verts = 70_000usize;
        let mut mesh = Mesh::with_texture(egui::TextureId::Managed(42));
        mesh.vertices = (0..total_verts).map(make_vertex).collect();
        // Build overlapping triangles across the entire 70,000-vertex buffer.
        for i in 0..(total_verts - 2) {
            mesh.indices.push(i as u32);
            mesh.indices.push((i + 1) as u32);
            mesh.indices.push((i + 2) as u32);
        }

        let original_tris: Vec<[Vertex; 3]> = mesh
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[a, b, c]| {
                [
                    mesh.vertices[a as usize],
                    mesh.vertices[b as usize],
                    mesh.vertices[c as usize],
                ]
            })
            .collect();

        let clip_rect = egui::Rect::from_min_max(egui::pos2(10.0, 20.0), egui::pos2(800.0, 600.0));
        let clear_rect = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(50.0, 50.0));
        let input = vec![
            egui::ClippedPrimitive {
                clip_rect,
                primitive: Primitive::Mesh(mesh),
            },
            egui::ClippedPrimitive {
                clip_rect,
                primitive: Primitive::Clear(clear_rect),
            },
        ];

        let output = split_primitives_for_u16_indices(input);
        assert!(output.len() >= 3, "expected split meshes + clear primitive");
        assert!(matches!(
            output.last().map(|p| &p.primitive),
            Some(Primitive::Clear(r)) if *r == clear_rect
        ));

        let mut reconstructed_tris: Vec<[Vertex; 3]> = Vec::with_capacity(original_tris.len());
        for clipped in &output[..output.len() - 1] {
            assert_eq!(clipped.clip_rect, clip_rect);
            let Primitive::Mesh(sub) = &clipped.primitive else {
                panic!("expected Mesh sub-primitive");
            };
            assert_eq!(sub.texture_id, egui::TextureId::Managed(42));
            assert!(
                sub.vertices.len() <= MAX_U16_VERTICES,
                "sub-mesh exceeded 65535 vertices: {}",
                sub.vertices.len()
            );
            assert_eq!(sub.indices.len() % 3, 0);
            for &idx in &sub.indices {
                assert!((idx as usize) < sub.vertices.len());
                assert!(idx < u32::from(u16::MAX));
            }
            for &[a, b, c] in sub.indices.as_chunks::<3>().0 {
                reconstructed_tris.push([
                    sub.vertices[a as usize],
                    sub.vertices[b as usize],
                    sub.vertices[c as usize],
                ]);
            }
        }

        assert_eq!(reconstructed_tris.len(), original_tris.len());
        assert_eq!(reconstructed_tris, original_tris);
    }

    #[test]
    fn es2_shim_helpers_translate_formats_and_indices() {
        assert_eq!(translate_es2_internal_format(0x8058, 0x1908), 0x1908);
        assert_eq!(translate_es2_internal_format(0x8C43, 0x1908), 0x1908);
        assert_eq!(translate_es2_internal_format(0x1907, 0x1907), 0x1907);

        let mut raw = Vec::new();
        for v in [0_u32, 1, 65535, 70000] {
            raw.extend_from_slice(&v.to_ne_bytes());
        }
        assert_eq!(downcast_u32_indices_to_u16(&raw), vec![0, 1, 65535, 65535]);

        assert_eq!(translate_draw_elements_type(0x1405, true), 0x1403);
        assert_eq!(translate_draw_elements_type(0x1405, false), 0x1405);
        assert_eq!(translate_draw_elements_type(0x1403, true), 0x1403);

        // Byte-offset halving when downcasting GL_UNSIGNED_INT (4B) -> GL_UNSIGNED_SHORT (2B).
        assert_eq!(
            translate_draw_elements_offset(0x1405, std::ptr::null(), true),
            std::ptr::null()
        );
        assert_eq!(
            translate_draw_elements_offset(0x1405, 24_usize as *const c_void, true) as usize,
            12
        );
        assert_eq!(
            translate_draw_elements_offset(0x1405, 24_usize as *const c_void, false) as usize,
            24
        );
        assert_eq!(
            translate_draw_elements_offset(0x1403, 24_usize as *const c_void, true) as usize,
            24
        );

        // Zero-alloc reusable scratch path + unaligned slice fallback.
        let mut scratch = Vec::with_capacity(16);
        downcast_u32_indices_into_u16(&raw, &mut scratch);
        assert_eq!(scratch, vec![0, 1, 65535, 65535]);
        let cap_before = scratch.capacity();
        downcast_u32_indices_into_u16(&raw, &mut scratch);
        assert_eq!(scratch.capacity(), cap_before);

        let mut unaligned = vec![0xAA_u8];
        unaligned.extend_from_slice(&raw);
        let scratch_res = with_downcast_u32_indices_scratch(&unaligned[1..], |outer| {
            let inner = with_downcast_u32_indices_scratch(&raw, |s| s.to_vec());
            assert_eq!(inner, vec![0, 1, 65535, 65535]);
            outer.to_vec()
        });
        assert_eq!(scratch_res, vec![0, 1, 65535, 65535]);
    }

    #[test]
    fn detects_software_gl_renderers_case_insensitively() {
        assert!(is_software_gl_renderer("llvmpipe (LLVM 18.1.3, 256 bits)"));
        assert!(is_software_gl_renderer("Mesa Softpipe"));
        assert!(is_software_gl_renderer("SWRAST"));
        assert!(is_software_gl_renderer("Google SwiftShader"));
        assert!(!is_software_gl_renderer("Mali-400 MP"));
        assert!(!is_software_gl_renderer("Mali-T860"));
    }

    #[test]
    fn gpu_frame_counters_accumulate_and_reset() {
        let _ = take_frame_gpu_counters();
        record_draw_call(120);
        record_draw_call(80);
        record_u32_downcast();
        record_texture_upload();
        let snap = take_frame_gpu_counters();
        assert_eq!(snap.draw_calls, 2);
        assert_eq!(snap.triangles, 200);
        assert_eq!(snap.u32_to_u16_downcasts, 1);
        assert_eq!(snap.texture_uploads, 1);
        assert_eq!(take_frame_gpu_counters(), FrameGpuCounters::default());
    }
}
