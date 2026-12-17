//! LG webOS 3.5 typography, Lucide icons, album cover textures, and GPU memory guard.
//!
//! Ensures Spotifast's Inter weights, Lucide SVG icons, rounded surfaces, and
//! album artwork render crisply on OpenGL ES 2.0/3.0 TV GPUs (such as ARM
//! Mali-400 MP with a `2048` texture-side limit) without exceeding GPU limits
//! or leaking VRAM.

use std::collections::HashMap;
use std::sync::Arc;

use egui::epaint::{ColorImage, ImageData, RectShape, TessellationOptions};
use egui::{
    Color32, CornerRadius, Margin, Pos2, Rect, Sense, Stroke, TextureHandle, TextureId,
    TexturesDelta, Vec2,
};

use crate::theme::{self, Icon, Palette};

/// Safe default `GL_MAX_TEXTURE_SIZE` ceiling for ARM Mali-400 MP on LG webOS 3.5.
pub const DEFAULT_MAX_TEXTURE_SIDE: usize = 2048;

/// Default GPU texture memory budget for TV UI rendering (48 MiB).
pub const DEFAULT_VRAM_BUDGET_BYTES: usize = 48 * 1024 * 1024;

/// Default maximum side length (in pixels) for album cover textures on TV UI.
pub const DEFAULT_ALBUM_COVER_MAX_SIDE: u32 = 512;

/// Fast bilinear album cover texture options for ARM Mali-400 MP on LG webOS 3.5.
///
/// Omits mipmaps (`mipmap_mode: None`) to avoid `glGenerateMipmap` upload stalls,
/// double Mali-400 TMU throughput, and cut album cover VRAM by ~33%.
pub const WEBOS_COVER_TEXTURE: egui::TextureOptions = egui::TextureOptions::LINEAR;

/// Metadata for a live GPU texture tracked by [`WebOsTextureGuard`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureRecord {
    pub size: [usize; 2],
    pub bytes: usize,
}

/// Summary returned by [`WebOsTextureGuard::sanitize_textures_delta`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureSanitizeReport {
    pub downscaled_count: usize,
    pub clamped_partials_count: usize,
    pub dropped_partials_count: usize,
    pub allocated_textures: usize,
    pub freed_textures: usize,
    pub live_vram_bytes: usize,
    pub over_budget: bool,
}

/// Information displayed in the webOS showcase/diagnostic frame.
#[derive(Clone, Copy, Debug)]
pub struct WebOsShowcaseInfo<'a> {
    pub gles_version: (u8, u8),
    pub gl_vendor: &'a str,
    pub gl_renderer: &'a str,
    pub lan_url: &'a str,
    pub guard: &'a WebOsTextureGuard,
}

/// Computes the effective `max_texture_side` to pass into `egui::RawInput`.
///
/// Falls back to [`DEFAULT_MAX_TEXTURE_SIDE`] (`2048`) when the GL query is
/// unavailable or invalid (`<= 0`), and clamps to at least `64` pixels.
#[must_use]
pub fn effective_max_texture_side(gl_max_texture_size: Option<i32>) -> usize {
    match gl_max_texture_size {
        Some(v) if v > 0 => (v as usize).clamp(64, DEFAULT_MAX_TEXTURE_SIDE),
        _ => DEFAULT_MAX_TEXTURE_SIDE,
    }
}

/// Installs Spotifast's upstream Inter fonts, Lucide + Spotifast SVG icons,
/// NotoEmoji fallback, dark TV palette, and crisp GLES tessellation options.
///
/// `max_texture_side` should be queried from `GL_MAX_TEXTURE_SIZE` (or
/// [`DEFAULT_MAX_TEXTURE_SIDE`] for Mali-400 MP) and passed in `egui::RawInput`
/// on each frame.
pub fn install_webos_theme_and_fonts(ctx: &egui::Context, max_texture_side: usize) -> Palette {
    let _clamped_side = if max_texture_side == 0 {
        DEFAULT_MAX_TEXTURE_SIDE
    } else {
        max_texture_side
    };

    theme::install(ctx);
    let palette = Palette::dark();
    theme::apply(ctx, &palette);

    ctx.tessellation_options_mut(|opts: &mut TessellationOptions| {
        // Keep anti-alias feathering enabled so droplets, circular covers, focus rings,
        // and play buttons render with smooth edges instead of jagged staircase aliasing.
        opts.feathering = true;
        opts.round_text_to_pixels = true;
        opts.round_line_segments_to_pixels = true;
        opts.coarse_tessellation_culling = true;
    });

    palette
}

/// Guards GPU texture uploads against `GL_MAX_TEXTURE_SIZE` violations and
/// tracks live RGBA VRAM usage across [`egui::TexturesDelta`] frames.
#[derive(Clone, Debug)]
pub struct WebOsTextureGuard {
    max_texture_side: usize,
    vram_budget_bytes: usize,
    textures: HashMap<TextureId, TextureRecord>,
    live_vram_bytes: usize,
}

impl Default for WebOsTextureGuard {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_TEXTURE_SIDE, DEFAULT_VRAM_BUDGET_BYTES)
    }
}

impl WebOsTextureGuard {
    /// Creates a new texture guard with the given GPU side limit and VRAM budget.
    #[must_use]
    pub fn new(max_texture_side: usize, vram_budget_bytes: usize) -> Self {
        let max_texture_side = if max_texture_side == 0 {
            DEFAULT_MAX_TEXTURE_SIDE
        } else {
            max_texture_side
        };
        Self {
            max_texture_side,
            vram_budget_bytes,
            textures: HashMap::new(),
            live_vram_bytes: 0,
        }
    }

    /// Maximum allowed texture dimension (width or height) in texels.
    #[must_use]
    pub const fn max_texture_side(&self) -> usize {
        self.max_texture_side
    }

    /// Configured VRAM budget in bytes.
    #[must_use]
    pub const fn vram_budget_bytes(&self) -> usize {
        self.vram_budget_bytes
    }

    /// Current estimated live RGBA texture memory in bytes.
    #[must_use]
    pub const fn live_vram_bytes(&self) -> usize {
        self.live_vram_bytes
    }

    /// Number of currently live GPU textures tracked by this guard.
    #[must_use]
    pub fn live_texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Returns `true` when `live_vram_bytes` exceeds `vram_budget_bytes`.
    #[must_use]
    pub const fn is_over_budget(&self) -> bool {
        self.live_vram_bytes > self.vram_budget_bytes
    }

    /// Current VRAM usage ratio (`live_vram_bytes / vram_budget_bytes`).
    ///
    /// Returns `0.0` when `vram_budget_bytes == 0` and no VRAM is live, or `1.0`
    /// when `vram_budget_bytes == 0` with live allocations.
    #[must_use]
    pub fn vram_pressure(&self) -> f32 {
        if self.vram_budget_bytes == 0 {
            if self.live_vram_bytes == 0 { 0.0 } else { 1.0 }
        } else {
            self.live_vram_bytes as f32 / self.vram_budget_bytes as f32
        }
    }

    /// Returns `true` when [`Self::vram_pressure`] is at or above `threshold`.
    #[must_use]
    pub fn is_under_vram_pressure(&self, threshold: f32) -> bool {
        self.vram_pressure() >= threshold
    }

    /// Clears all tracked texture records (call on GL context loss/recreation).
    pub fn clear(&mut self) {
        self.textures.clear();
        self.live_vram_bytes = 0;
    }

    /// Sanitizes an [`egui::TexturesDelta`] before handing it to `egui_glow`:
    ///
    /// - Full uploads exceeding `max_texture_side` are proportionally
    ///   downscaled while preserving alpha.
    /// - Partial (`pos = Some(...)`) updates are clamped to the target texture's
    ///   bounds and `max_texture_side` so `glTexSubImage2D` cannot fail with
    ///   `GL_INVALID_VALUE`.
    /// - Tracks exact RGBA allocations (`width * height * 4`) and releases
    ///   them on `delta.free`.
    pub fn sanitize_textures_delta(&mut self, delta: &mut TexturesDelta) -> TextureSanitizeReport {
        let mut report = TextureSanitizeReport::default();

        delta.set.retain(|&id, deltas| {
            let mut idx = 0;
            while idx < deltas.len() {
                let image_delta = &mut deltas[idx];
                if let Some(pos) = image_delta.pos {
                    let target_bounds = self
                        .textures
                        .get(&id)
                        .map(|rec| rec.size)
                        .unwrap_or([self.max_texture_side, self.max_texture_side]);
                    let bound_w = target_bounds[0].min(self.max_texture_side);
                    let bound_h = target_bounds[1].min(self.max_texture_side);

                    if pos[0] >= bound_w || pos[1] >= bound_h {
                        report.dropped_partials_count += 1;
                        let _ = deltas.remove(idx);
                        continue;
                    }

                    let avail_w = bound_w - pos[0];
                    let avail_h = bound_h - pos[1];
                    let [patch_w, patch_h] = image_delta.image.resolution();

                    if patch_w > avail_w || patch_h > avail_h {
                        let clamped_w = patch_w.min(avail_w).max(1);
                        let clamped_h = patch_h.min(avail_h).max(1);
                        image_delta.image =
                            crop_image_data(&image_delta.image, clamped_w, clamped_h);
                        report.clamped_partials_count += 1;
                    }

                    if !self.textures.contains_key(&id) {
                        let [w, h] = image_delta.image.resolution();
                        let total_w = (pos[0] + w).min(self.max_texture_side);
                        let total_h = (pos[1] + h).min(self.max_texture_side);
                        let bytes = rgba_bytes(total_w, total_h);
                        self.textures.insert(
                            id,
                            TextureRecord {
                                size: [total_w, total_h],
                                bytes,
                            },
                        );
                        self.live_vram_bytes = self.live_vram_bytes.saturating_add(bytes);
                        report.allocated_textures += 1;
                    }
                } else {
                    let [w, h] = image_delta.image.resolution();
                    if w > self.max_texture_side || h > self.max_texture_side {
                        image_delta.image =
                            clamp_image_data_to_max_side(&image_delta.image, self.max_texture_side);
                        report.downscaled_count += 1;
                    }

                    let size = image_delta.image.resolution();
                    let bytes = rgba_bytes(size[0], size[1]);

                    if let Some(prev) = self.textures.insert(id, TextureRecord { size, bytes }) {
                        self.live_vram_bytes = self.live_vram_bytes.saturating_sub(prev.bytes);
                    } else {
                        report.allocated_textures += 1;
                    }
                    self.live_vram_bytes = self.live_vram_bytes.saturating_add(bytes);
                }

                idx += 1;
            }

            !deltas.is_empty()
        });

        for id in &delta.free {
            if let Some(prev) = self.textures.remove(id) {
                self.live_vram_bytes = self.live_vram_bytes.saturating_sub(prev.bytes);
                report.freed_textures += 1;
            }
        }

        report.live_vram_bytes = self.live_vram_bytes;
        report.over_budget = self.is_over_budget();
        report
    }
}

#[inline]
const fn rgba_bytes(width: usize, height: usize) -> usize {
    width.saturating_mul(height).saturating_mul(4)
}

/// Proportionally downscales `image` so both width and height are `<= max_side`,
/// preserving aspect ratio and premultiplied alpha.
#[must_use]
pub fn clamp_image_data_to_max_side(image: &ImageData, max_side: usize) -> ImageData {
    let max_side = max_side.max(1);
    match image {
        ImageData::Color(color_img) => {
            let [w, h] = color_img.resolution();
            if w <= max_side && h <= max_side {
                return image.clone();
            }
            let downscaled = downscale_color_image(color_img, max_side);
            ImageData::Color(Arc::new(downscaled))
        }
    }
}

fn crop_image_data(image: &ImageData, width: usize, height: usize) -> ImageData {
    match image {
        ImageData::Color(color_img) => {
            let w = width.min(color_img.width()).max(1);
            let h = height.min(color_img.height()).max(1);
            ImageData::Color(Arc::new(color_img.region_by_pixels([0, 0], [w, h])))
        }
    }
}

fn downscale_color_image(src: &ColorImage, max_side: usize) -> ColorImage {
    let src_w = src.width();
    let src_h = src.height();
    if src_w == 0 || src_h == 0 {
        return ColorImage::filled([1, 1], Color32::TRANSPARENT);
    }
    let max_side = max_side.max(1);
    if src_w <= max_side && src_h <= max_side {
        return src.clone();
    }

    let scale = (max_side as f64 / src_w as f64).min(max_side as f64 / src_h as f64);
    let dst_w = ((src_w as f64 * scale).round() as usize).clamp(1, max_side);
    let dst_h = ((src_h as f64 * scale).round() as usize).clamp(1, max_side);

    let src_pixels = src.pixels();
    let mut dst_pixels = Vec::with_capacity(dst_w * dst_h);

    let use_box_filter = src_w >= dst_w * 2 || src_h >= dst_h * 2;
    if use_box_filter {
        for dy in 0..dst_h {
            let y0 = (dy * src_h) / dst_h;
            let y1 = ((dy + 1) * src_h).div_ceil(dst_h).min(src_h).max(y0 + 1);
            for dx in 0..dst_w {
                let x0 = (dx * src_w) / dst_w;
                let x1 = ((dx + 1) * src_w).div_ceil(dst_w).min(src_w).max(x0 + 1);

                let mut sum_r: u64 = 0;
                let mut sum_g: u64 = 0;
                let mut sum_b: u64 = 0;
                let mut sum_a: u64 = 0;
                let mut count: u64 = 0;

                for sy in y0..y1 {
                    let row_offset = sy * src_w;
                    for sx in x0..x1 {
                        let c = src_pixels[row_offset + sx];
                        sum_r += u64::from(c.r());
                        sum_g += u64::from(c.g());
                        sum_b += u64::from(c.b());
                        sum_a += u64::from(c.a());
                        count += 1;
                    }
                }

                let half = count / 2;
                dst_pixels.push(Color32::from_rgba_premultiplied(
                    ((sum_r + half) / count) as u8,
                    ((sum_g + half) / count) as u8,
                    ((sum_b + half) / count) as u8,
                    ((sum_a + half) / count) as u8,
                ));
            }
        }
    } else {
        let scale_x = src_w as f32 / dst_w as f32;
        let scale_y = src_h as f32 / dst_h as f32;

        for dy in 0..dst_h {
            let fy = ((dy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f32);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(src_h - 1);
            let wy = fy - y0 as f32;

            for dx in 0..dst_w {
                let fx = ((dx as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f32);
                let x0 = fx.floor() as usize;
                let x1 = (x0 + 1).min(src_w - 1);
                let wx = fx - x0 as f32;

                let c00 = src_pixels[y0 * src_w + x0];
                let c10 = src_pixels[y0 * src_w + x1];
                let c01 = src_pixels[y1 * src_w + x0];
                let c11 = src_pixels[y1 * src_w + x1];

                let w00 = (1.0 - wx) * (1.0 - wy);
                let w10 = wx * (1.0 - wy);
                let w01 = (1.0 - wx) * wy;
                let w11 = wx * wy;

                let lerp_ch = |a: u8, b: u8, c: u8, d: u8| -> u8 {
                    let v = f32::from(a) * w00
                        + f32::from(b) * w10
                        + f32::from(c) * w01
                        + f32::from(d) * w11;
                    v.round().clamp(0.0, 255.0) as u8
                };

                dst_pixels.push(Color32::from_rgba_premultiplied(
                    lerp_ch(c00.r(), c10.r(), c01.r(), c11.r()),
                    lerp_ch(c00.g(), c10.g(), c01.g(), c11.g()),
                    lerp_ch(c00.b(), c10.b(), c01.b(), c11.b()),
                    lerp_ch(c00.a(), c10.a(), c01.a(), c11.a()),
                ));
            }
        }
    }

    ColorImage::new([dst_w, dst_h], dst_pixels)
}

/// Prepares an RGBA8 album cover for GPU upload, proportionally downscaling if
/// either dimension exceeds `max_side`.
///
/// Returns a 1x1 transparent image if dimensions are zero or `rgba` is shorter
/// than `width * height * 4`.
#[must_use]
pub fn prepare_album_cover_texture(
    rgba: &[u8],
    width: u32,
    height: u32,
    max_side: u32,
) -> ColorImage {
    let w = width as usize;
    let h = height as usize;
    let expected = w.saturating_mul(h).saturating_mul(4);
    if w == 0 || h == 0 || max_side == 0 || rgba.len() < expected {
        return ColorImage::filled([1, 1], Color32::TRANSPARENT);
    }

    let image = ColorImage::from_rgba_unmultiplied([w, h], &rgba[..expected]);
    if width > max_side || height > max_side {
        downscale_color_image(&image, max_side as usize)
    } else {
        image
    }
}

/// Paints an album cover texture into `rect` with rounded corners (`CornerRadius`)
/// and exact `[0, 1] x [0, 1]` UV coordinates.
pub fn paint_rounded_cover(
    ui: &mut egui::Ui,
    rect: Rect,
    texture_id: TextureId,
    corner_radius: f32,
) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let radius = corner_radius.round().clamp(0.0, 255.0) as u8;
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    ui.painter().add(
        RectShape::filled(rect, CornerRadius::same(radius), Color32::WHITE)
            .with_texture(texture_id, uv),
    );
}

/// Generates a procedural Spotifast-styled gradient album cover for offline/E2E
/// rendering tests so real texture uploads, rounded corners, Inter typography,
/// and Lucide icons can all be verified in a single frame.
#[must_use]
pub fn generate_sample_album_art(size: u32) -> ColorImage {
    let side = size.max(1) as usize;
    let mut rgba = Vec::with_capacity(side * side * 4);
    let denom = (side.saturating_sub(1)).max(1) as f32;

    for y in 0..side {
        let ny = y as f32 / denom;
        for x in 0..side {
            let nx = x as f32 / denom;
            let dx = nx - 0.5;
            let dy = ny - 0.5;
            let dist = (dx * dx + dy * dy).sqrt();

            // Deep emerald-to-midnight-indigo gradient with a Spotifast green disc accent.
            let mut r = 16.0 + 48.0 * nx * (1.0 - ny) + 22.0 * ny;
            let mut g = 24.0 + 135.0 * (1.0 - nx) * (1.0 - 0.35 * ny);
            let mut b = 42.0 + 125.0 * ny + 45.0 * nx;

            // Subtle vinyl-like concentric ring glow.
            if (0.28..=0.31).contains(&dist) {
                r += 24.0;
                g += 110.0;
                b += 55.0;
            }
            if dist < 0.16 {
                // Spotifast accent core (#1ed760)
                let blend = (1.0 - dist / 0.16).clamp(0.0, 1.0);
                r = r * (1.0 - blend) + 30.0 * blend;
                g = g * (1.0 - blend) + 215.0 * blend;
                b = b * (1.0 - blend) + 96.0 * blend;
            }

            rgba.push(r.round().clamp(0.0, 255.0) as u8);
            rgba.push(g.round().clamp(0.0, 255.0) as u8);
            rgba.push(b.round().clamp(0.0, 255.0) as u8);
            rgba.push(255);
        }
    }

    ColorImage::from_rgba_unmultiplied([side, side], &rgba)
}

fn sample_cover_texture(ctx: &egui::Context) -> TextureHandle {
    let id = egui::Id::unique("webos_sample_album_art");
    ctx.data(|d| d.get_temp::<TextureHandle>(id))
        .unwrap_or_else(|| {
            let image = generate_sample_album_art(256);
            let handle = ctx.load_texture("webos-sample-album-art", image, WEBOS_COVER_TEXTURE);
            ctx.data_mut(|d| d.insert_temp(id, handle.clone()));
            handle
        })
}

/// Renders a faithful Spotifast UI showcase frame for LG webOS 3.5 (1280x720)
/// exercising Inter weights, Lucide + Spotifast SVG icons, rounded surfaces,
/// album cover textures, alpha blending, and compact GLES diagnostics.
pub fn render_webos_showcase_frame(
    ui: &mut egui::Ui,
    palette: &Palette,
    info: &WebOsShowcaseInfo<'_>,
) {
    let cover_tex = sample_cover_texture(ui.ctx());
    let vram_mib = info.guard.live_vram_bytes() as f64 / (1024.0 * 1024.0);

    // Bottom player bar (Spotifast PLAYER_BAR_HEIGHT = 88 px).
    egui::Panel::bottom("webos_player_bar")
        .exact_size(theme::PLAYER_BAR_HEIGHT)
        .frame(
            egui::Frame::NONE
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.outline))
                .inner_margin(Margin::symmetric(20, 12)),
        )
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                // Left: mini rounded album art + track metadata.
                let (thumb_rect, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                paint_rounded_cover(
                    ui,
                    thumb_rect,
                    cover_tex.id(),
                    f32::from(theme::RADIUS_SMALL),
                );
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.add_space(8.0);
                    ui.label(
                        egui::RichText::new("Midnight Signal")
                            .font(theme::semibold(15.0))
                            .color(palette.text),
                    );
                    ui.label(
                        egui::RichText::new("Spotifast TV Edition")
                            .font(theme::regular(13.0))
                            .color(palette.secondary),
                    );
                });

                ui.add_space(48.0);

                // Center: transport controls + progress bar.
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.add_space(80.0);
                        let _ = theme::icon(ui, Icon::Shuffle, 18.0, palette.secondary);
                        ui.add_space(14.0);
                        let _ = theme::icon(ui, Icon::SkipBackFilled, 20.0, palette.text);
                        ui.add_space(14.0);
                        let _ = theme::circle_button(
                            ui,
                            Icon::PlayFilled,
                            38.0,
                            palette.text,
                            palette.text_hover(),
                            palette.window,
                            "Play",
                        );
                        ui.add_space(14.0);
                        let _ = theme::icon(ui, Icon::SkipForwardFilled, 20.0, palette.text);
                        ui.add_space(14.0);
                        let _ = theme::icon(ui, Icon::Repeat, 18.0, palette.secondary);
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("1:24")
                                .font(theme::regular(11.5))
                                .color(palette.dim),
                        );
                        let (bar_rect, _) =
                            ui.allocate_exact_size(Vec2::new(340.0, 6.0), Sense::hover());
                        ui.painter().rect_filled(bar_rect, 3.0, palette.surface);
                        let fill_rect = Rect::from_min_size(
                            bar_rect.min,
                            Vec2::new(bar_rect.width() * 0.42, bar_rect.height()),
                        );
                        ui.painter().rect_filled(fill_rect, 3.0, palette.accent);
                        ui.label(
                            egui::RichText::new("3:20")
                                .font(theme::regular(11.5))
                                .color(palette.dim),
                        );
                    });
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (vol_rect, _) =
                        ui.allocate_exact_size(Vec2::new(96.0, 5.0), Sense::hover());
                    ui.painter().rect_filled(vol_rect, 2.5, palette.surface);
                    let vol_fill = Rect::from_min_size(
                        vol_rect.min,
                        Vec2::new(vol_rect.width() * 0.72, vol_rect.height()),
                    );
                    ui.painter().rect_filled(vol_fill, 2.5, palette.text);
                    ui.add_space(8.0);
                    let _ = theme::icon(ui, Icon::Volume2, 18.0, palette.secondary);
                    ui.add_space(14.0);
                    let _ = theme::icon(ui, Icon::Tv, 18.0, palette.accent);
                });
            });
        });

    // Left navigation sidebar.
    egui::Panel::left("webos_sidebar")
        .exact_size(240.0)
        .frame(
            egui::Frame::NONE
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.outline))
                .inner_margin(Margin::symmetric(16, 20)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let (logo_rect, _) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::hover());
                theme::logo(ui, logo_rect.center(), 26.0);
                ui.add_space(8.0);
                ui.label(
                    egui::RichText::new("Spotifast")
                        .font(theme::bold(20.0))
                        .color(palette.text),
                );
            });

            ui.add_space(24.0);
            let nav_items = [
                (Icon::House, "Home", true),
                (Icon::Search, "Search", false),
                (Icon::Library, "Your Library", false),
                (Icon::HeartFilled, "Liked Songs", false),
                (Icon::Disc, "Albums", false),
                (Icon::Settings, "Settings", false),
            ];
            for (nav_icon, label, active) in nav_items {
                let (row_rect, _) =
                    ui.allocate_exact_size(Vec2::new(ui.available_width(), 42.0), Sense::hover());
                if active {
                    ui.painter().rect_filled(
                        row_rect,
                        CornerRadius::same(theme::RADIUS),
                        palette.surface,
                    );
                }
                let icon_rect = Rect::from_center_size(
                    Pos2::new(row_rect.left() + 22.0, row_rect.center().y),
                    Vec2::splat(20.0),
                );
                let fg = if active {
                    palette.text
                } else {
                    palette.secondary
                };
                theme::paint_icon(ui, nav_icon, icon_rect, 18.0, fg);
                let text_font = if active {
                    theme::semibold(15.0)
                } else {
                    theme::medium(15.0)
                };
                ui.painter().text(
                    Pos2::new(row_rect.left() + 44.0, row_rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    label,
                    text_font,
                    fg,
                );
                ui.add_space(4.0);
            }
        });

    // Central showcase panel.
    #[allow(deprecated)]
    egui::CentralPanel::default()
        .frame(
            egui::Frame::NONE
                .fill(palette.window)
                .inner_margin(Margin::symmetric(28, 24)),
        )
        .show_inside(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("Now Playing on LG webOS 3.5")
                        .font(theme::bold(24.0))
                        .color(palette.text),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let _ = theme::soft_button(ui, palette, Some(Icon::Tv), "TV Output", true);
                    ui.add_space(8.0);
                    let _ = theme::pill_button(ui, palette, "Play Mix", true);
                });
            });

            ui.add_space(20.0);

            // Featured album card with rounded surface + rounded cover art.
            egui::Frame::NONE
                .fill(palette.surface)
                .stroke(Stroke::new(1.0, palette.outline))
                .corner_radius(CornerRadius::same(theme::RADIUS + 4))
                .inner_margin(Margin::same(20))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (cover_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(220.0), Sense::hover());
                        paint_rounded_cover(ui, cover_rect, cover_tex.id(), 12.0);

                        ui.add_space(24.0);
                        ui.vertical(|ui| {
                            ui.label(
                                egui::RichText::new("FEATURED ALBUM")
                                    .font(theme::semibold(12.0))
                                    .color(palette.accent),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new("Midnight Signal (Deluxe)")
                                    .font(theme::bold(28.0))
                                    .color(palette.text),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                egui::RichText::new(
                                    "Inter Variable · Lucide Icons · Rounded GLES2 Surfaces",
                                )
                                .font(theme::regular(15.0))
                                .color(palette.secondary),
                            );
                            ui.add_space(18.0);
                            ui.horizontal(|ui| {
                                let _ = theme::pill_button(ui, palette, "Resume", true);
                                ui.add_space(10.0);
                                let _ = theme::soft_button(
                                    ui,
                                    palette,
                                    Some(Icon::Shuffle),
                                    "Shuffle",
                                    false,
                                );
                            });
                        });
                    });
                });

            ui.add_space(20.0);

            // Compact diagnostic status strip.
            egui::Frame::NONE
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.outline))
                .corner_radius(CornerRadius::same(theme::RADIUS))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let _ = theme::icon(ui, Icon::Info, 16.0, palette.accent);
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "GLES {}.{} ({} / {}) · Textures: {} ({:.2} MiB) · Logs: {}",
                                info.gles_version.0,
                                info.gles_version.1,
                                info.gl_vendor,
                                info.gl_renderer,
                                info.guard.live_texture_count(),
                                vram_mib,
                                info.lan_url,
                            ))
                            .font(theme::regular(12.5))
                            .color(palette.secondary),
                        );
                    });
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::ImageDelta;
    use egui::{FontFamily, TextureOptions};

    #[test]
    fn clamp_image_data_to_max_side_downscales_4096x2048_to_2048x1024() {
        let mut rgba = vec![0u8; 4096 * 2048 * 4];
        // Set non-trivial alpha and color on first pixel to verify preservation.
        rgba[0] = 200;
        rgba[1] = 100;
        rgba[2] = 50;
        rgba[3] = 128;

        let src = ImageData::Color(Arc::new(ColorImage::from_rgba_unmultiplied(
            [4096, 2048],
            &rgba,
        )));
        let clamped = clamp_image_data_to_max_side(&src, 2048);
        assert_eq!(clamped.resolution(), [2048, 1024]);

        let ImageData::Color(img) = clamped;
        assert!(img.pixels()[0].a() > 0);
    }

    #[test]
    fn texture_guard_tracks_allocations_updates_and_frees_to_zero() {
        let mut guard = WebOsTextureGuard::new(2048, 48 * 1024 * 1024);
        let id1 = TextureId::Managed(1);
        let id2 = TextureId::Managed(2);

        let large_img = ColorImage::filled(
            [4096, 2048],
            Color32::from_rgba_unmultiplied(10, 20, 30, 255),
        );
        let small_img = ColorImage::filled([256, 256], Color32::WHITE);

        let mut delta = TexturesDelta::default();
        delta.set.insert(
            id1,
            [ImageDelta::full(large_img, TextureOptions::LINEAR)]
                .into_iter()
                .collect(),
        );
        delta.set.insert(
            id2,
            [ImageDelta::full(small_img, TextureOptions::LINEAR)]
                .into_iter()
                .collect(),
        );

        let report1 = guard.sanitize_textures_delta(&mut delta);
        assert_eq!(report1.downscaled_count, 1);
        assert_eq!(report1.allocated_textures, 2);
        assert_eq!(delta.set[&id1][0].image.resolution(), [2048, 1024]);
        let expected_vram = (2048 * 1024 * 4) + (256 * 256 * 4);
        assert_eq!(guard.live_vram_bytes(), expected_vram);
        assert_eq!(guard.live_texture_count(), 2);
        assert!(!guard.is_over_budget());
        let expected_pressure = expected_vram as f32 / (48 * 1024 * 1024) as f32;
        assert!((guard.vram_pressure() - expected_pressure).abs() < 1e-5);
        assert!(guard.is_under_vram_pressure(0.15));
        assert!(!guard.is_under_vram_pressure(0.50));

        // Replace id2 with a 512x512 texture and check updated VRAM.
        let replacement = ColorImage::filled([512, 512], Color32::BLACK);
        let mut update_delta = TexturesDelta::default();
        update_delta.set.insert(
            id2,
            [ImageDelta::full(replacement, TextureOptions::LINEAR)]
                .into_iter()
                .collect(),
        );
        let report2 = guard.sanitize_textures_delta(&mut update_delta);
        assert_eq!(report2.allocated_textures, 0);
        let expected_after_update = (2048 * 1024 * 4) + (512 * 512 * 4);
        assert_eq!(guard.live_vram_bytes(), expected_after_update);

        // Free both textures and verify live_vram_bytes returns to exactly 0.
        let mut free_delta = TexturesDelta::default();
        free_delta.free.insert(id1);
        free_delta.free.insert(id2);
        let report3 = guard.sanitize_textures_delta(&mut free_delta);
        assert_eq!(report3.freed_textures, 2);
        assert_eq!(guard.live_vram_bytes(), 0);
        assert_eq!(guard.live_texture_count(), 0);

        delta.clear();
        update_delta.clear();
        free_delta.clear();
    }

    #[test]
    fn install_webos_theme_and_fonts_loads_inter_and_sets_tessellation() {
        let ctx = egui::Context::default();
        let palette = install_webos_theme_and_fonts(&ctx, DEFAULT_MAX_TEXTURE_SIDE);
        assert!(palette.dark);

        let defs = ctx.fonts(|f| f.definitions().clone());
        assert!(
            defs.font_data.contains_key(fastframe_fonts::INTER_REGULAR),
            "Inter regular font data must be loaded"
        );
        assert!(
            defs.families.contains_key(&FontFamily::Proportional),
            "Proportional family must exist"
        );
        assert!(
            defs.families
                .contains_key(&fastframe_fonts::Weight::SemiBold.family()),
            "Inter SemiBold family must be registered"
        );

        let tess = ctx.tessellation_options(|opts| *opts);
        assert!(tess.feathering);
        assert!(tess.round_text_to_pixels);
        assert!(tess.round_line_segments_to_pixels);
        assert!(tess.coarse_tessellation_culling);
    }

    #[test]
    fn prepare_album_cover_texture_preserves_aspect_ratio_and_limits() {
        let width = 1024_u32;
        let height = 512_u32;
        let rgba = vec![180_u8; (width * height * 4) as usize];

        let prepared = prepare_album_cover_texture(&rgba, width, height, 512);
        assert_eq!(prepared.resolution(), [512, 256]);

        let small = prepare_album_cover_texture(&rgba[..64 * 64 * 4], 64, 64, 512);
        assert_eq!(small.resolution(), [64, 64]);

        let invalid = prepare_album_cover_texture(&[0u8; 4], 64, 64, 512);
        assert_eq!(invalid.resolution(), [1, 1]);
    }

    #[test]
    fn webos_cover_texture_uses_linear_without_mipmaps() {
        assert_eq!(WEBOS_COVER_TEXTURE, TextureOptions::LINEAR);
        assert!(WEBOS_COVER_TEXTURE.mipmap_mode.is_none());
    }
}
