use super::*;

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

pub(super) fn sdl2_candidate_paths_with(
    override_path: Option<&str>,
    exe_path: Option<&Path>,
) -> Vec<String> {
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

pub(super) static CACHED_SCALE_OVERRIDE: OnceLock<Option<f32>> = OnceLock::new();
pub(super) static CACHED_OVERSCAN_RATIO: OnceLock<f32> = OnceLock::new();

pub(super) fn read_scale_override_env() -> Option<f32> {
    std::env::var("SPOTIFAST_WEBOS_SCALE")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
}

pub(super) fn read_overscan_ratio_env() -> f32 {
    std::env::var("SPOTIFAST_WEBOS_OVERSCAN")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|r| r.is_finite() && *r >= 0.0)
        .unwrap_or(0.0)
}

pub(super) fn cached_scale_override() -> Option<f32> {
    *CACHED_SCALE_OVERRIDE.get_or_init(read_scale_override_env)
}

pub(super) fn cached_overscan_ratio() -> f32 {
    *CACHED_OVERSCAN_RATIO.get_or_init(read_overscan_ratio_env)
}

pub(super) fn allow_software_gl_env() -> bool {
    std::env::var("SPOTIFAST_ALLOW_SW_GL")
        .ok()
        .is_some_and(|v| {
            let trimmed = v.trim();
            !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GlesAttrProfile {
    pub(super) alpha_size: c_int,
    pub(super) accelerated_visual: Option<c_int>,
}

/// Returns ordered EGL/SDL2 visual attribute fallback profiles:
/// - Prefers `SDL_GL_ALPHA_SIZE = 0` (Wayland opaque scanout fast-path) before `8`.
/// - Requests `SDL_GL_ACCELERATED_VISUAL = 1` first when `allow_sw_gl` is `false`,
///   falling back to unset so Mesa `llvmpipe` CI E2E keeps working seamlessly.
pub(super) fn gles_attr_profiles(allow_sw_gl: bool) -> Vec<GlesAttrProfile> {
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
