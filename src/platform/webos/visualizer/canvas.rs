use super::*;
use std::sync::OnceLock;

/// Pre-normalized 4x4 Bayer threshold matrix in `(0, 1)`.
pub(super) const BAYER4_F32: [[f32; 4]; 4] = [
    [0.5 / 16.0, 8.5 / 16.0, 2.5 / 16.0, 10.5 / 16.0],
    [12.5 / 16.0, 4.5 / 16.0, 14.5 / 16.0, 6.5 / 16.0],
    [3.5 / 16.0, 11.5 / 16.0, 1.5 / 16.0, 9.5 / 16.0],
    [15.5 / 16.0, 7.5 / 16.0, 13.5 / 16.0, 5.5 / 16.0],
];

/// L1-resident 1024-entry sine lookup table (4 KB) for fast per-pixel trig.
pub(super) const SIN_LUT_SIZE: usize = 1024;
pub(super) const SIN_LUT_MASK: usize = SIN_LUT_SIZE - 1;
pub(super) const RAD_TO_LUT: f32 = SIN_LUT_SIZE as f32 / TAU;

static SIN_LUT: OnceLock<[f32; SIN_LUT_SIZE]> = OnceLock::new();
static FIRE_PALETTE: OnceLock<[Color32; 256]> = OnceLock::new();

#[inline(always)]
pub(super) fn sin_lut() -> &'static [f32; SIN_LUT_SIZE] {
    SIN_LUT.get_or_init(|| {
        let mut table = [0.0_f32; SIN_LUT_SIZE];
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = (i as f32 * (TAU / SIN_LUT_SIZE as f32)).sin();
        }
        table
    })
}

#[inline(always)]
pub(super) fn fast_sin_lut(lut: &[f32; SIN_LUT_SIZE], x: f32) -> f32 {
    let idx = ((x * RAD_TO_LUT).floor() as i32 as usize) & SIN_LUT_MASK;
    lut[idx]
}

#[inline(always)]
pub(super) fn fast_cos_lut(lut: &[f32; SIN_LUT_SIZE], x: f32) -> f32 {
    let idx = (((x * RAD_TO_LUT).floor() as i32).wrapping_add((SIN_LUT_SIZE / 4) as i32) as usize)
        & SIN_LUT_MASK;
    lut[idx]
}

#[inline(always)]
pub(super) fn fast_sin(x: f32) -> f32 {
    fast_sin_lut(sin_lut(), x)
}

#[inline(always)]
pub(super) fn fast_cos(x: f32) -> f32 {
    fast_cos_lut(sin_lut(), x)
}

#[inline(always)]
pub(super) fn fire_palette() -> &'static [Color32; 256] {
    FIRE_PALETTE.get_or_init(|| {
        let mut pal = [Color32::BLACK; 256];
        for (v, slot) in pal.iter_mut().enumerate() {
            let val = v as u8;
            *slot = if val < 42 {
                Color32::from_rgb(val * 2, 0, 0)
            } else if val < 120 {
                let f = (val - 42) as f32 / 78.0;
                lerp_color(
                    Color32::from_rgb(84, 0, 0),
                    Color32::from_rgb(235, 72, 10),
                    f,
                )
            } else if val < 200 {
                let f = (val - 120) as f32 / 80.0;
                lerp_color(
                    Color32::from_rgb(235, 72, 10),
                    Color32::from_rgb(255, 224, 60),
                    f,
                )
            } else {
                let f = (val - 200) as f32 / 55.0;
                lerp_color(Color32::from_rgb(255, 224, 60), Color32::WHITE, f)
            };
        }
        pal
    })
}

/// Precomputed polar coordinates relative to the framebuffer center.
#[derive(Clone, Copy, Debug)]
pub(super) struct PolarEntry {
    pub(super) r: f32,
    pub(super) angle: f32,
}

/// Crisp `240x135` pixel-art drawing canvas with ordered Bayer dithering and
/// MilkDrop-style persistence feedback support.
#[derive(Clone, Debug)]
pub(super) struct PixelCanvas {
    pub(super) pixels: Vec<Color32>,
}

impl PixelCanvas {
    pub(super) fn new() -> Self {
        Self {
            pixels: vec![Color32::BLACK; VIS_W * VIS_H],
        }
    }

    #[inline]
    pub(super) fn clear(&mut self, c: Color32) {
        self.pixels.fill(c);
    }

    #[inline]
    pub(super) fn put(&mut self, x: i32, y: i32, c: Color32) {
        if x >= 0 && y >= 0 && (x as usize) < VIS_W && (y as usize) < VIS_H {
            self.pixels[y as usize * VIS_W + x as usize] = c;
        }
    }

    #[inline]
    pub(super) fn add_px(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8) {
        if x >= 0 && y >= 0 && (x as usize) < VIS_W && (y as usize) < VIS_H {
            let idx = y as usize * VIS_W + x as usize;
            let cur = self.pixels[idx];
            self.pixels[idx] = Color32::from_rgb(
                cur.r().saturating_add(r),
                cur.g().saturating_add(g),
                cur.b().saturating_add(b),
            );
        }
    }

    #[inline]
    pub(super) fn blend_px(&mut self, x: i32, y: i32, c: Color32, alpha: f32) {
        if x >= 0 && y >= 0 && (x as usize) < VIS_W && (y as usize) < VIS_H {
            let idx = y as usize * VIS_W + x as usize;
            let cur = self.pixels[idx];
            let a = alpha.clamp(0.0, 1.0);
            let inv = 1.0 - a;
            self.pixels[idx] = Color32::from_rgb(
                (f32::from(cur.r()) * inv + f32::from(c.r()) * a) as u8,
                (f32::from(cur.g()) * inv + f32::from(c.g()) * a) as u8,
                (f32::from(cur.b()) * inv + f32::from(c.b()) * a) as u8,
            );
        }
    }

    /// MilkDrop-style radial zoom + persistence decay (used by Hyper Tunnel & CRT Lab).
    pub(super) fn decay_and_zoom(&mut self, scratch: &mut Vec<Color32>, decay: f32, zoom: f32) {
        if scratch.len() != self.pixels.len() {
            scratch.resize(self.pixels.len(), Color32::BLACK);
        }
        scratch.copy_from_slice(&self.pixels);
        let d = (decay.clamp(0.0, 1.0) * 256.0) as u16;
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let inv_zoom = 1.0 / zoom.max(0.5);
        const FP_ONE: f32 = 65536.0;
        const FP_HALF: i32 = 1 << 15;
        let step_fp = (inv_zoom * FP_ONE) as i32;
        let x0_fp = (((-cx) * inv_zoom + cx) * FP_ONE) as i32 + FP_HALF;
        let mut sy_fp = (((-cy) * inv_zoom + cy) * FP_ONE) as i32 + FP_HALF;
        for y in 0..VIS_H {
            let sy = sy_fp >> 16;
            sy_fp += step_fp;
            let dst_row = y * VIS_W;
            if sy < 0 || (sy as usize) >= VIS_H {
                self.pixels[dst_row..dst_row + VIS_W].fill(Color32::BLACK);
                continue;
            }
            let src_row = sy as usize * VIS_W;
            let mut sx_fp = x0_fp;
            for x in 0..VIS_W {
                let sx = sx_fp >> 16;
                sx_fp += step_fp;
                if sx >= 0 && (sx as usize) < VIS_W {
                    let src = scratch[src_row + sx as usize];
                    self.pixels[dst_row + x] = Color32::from_rgb(
                        ((u16::from(src.r()) * d) >> 8) as u8,
                        ((u16::from(src.g()) * d) >> 8) as u8,
                        ((u16::from(src.b()) * d) >> 8) as u8,
                    );
                } else {
                    self.pixels[dst_row + x] = Color32::BLACK;
                }
            }
        }
    }

    /// MilkDrop-style swirl + radial zoom persistence feedback.
    pub(super) fn decay_and_swirl(
        &mut self,
        scratch: &mut Vec<Color32>,
        decay: f32,
        zoom: f32,
        rot: f32,
    ) {
        if scratch.len() != self.pixels.len() {
            scratch.resize(self.pixels.len(), Color32::BLACK);
        }
        scratch.copy_from_slice(&self.pixels);
        let d = (decay.clamp(0.0, 1.0) * 256.0) as u16;
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let inv_zoom = 1.0 / zoom.max(0.5);
        let (sr, cr) = rot.sin_cos();
        const FP_ONE: f32 = 65536.0;
        const FP_HALF: i32 = 1 << 15;
        let du_dx = (inv_zoom * cr * FP_ONE) as i32;
        let dv_dx = (inv_zoom * sr * FP_ONE) as i32;
        let du_dy = (-inv_zoom * sr * FP_ONE) as i32;
        let dv_dy = (inv_zoom * cr * FP_ONE) as i32;
        let mut row_u =
            (((-cx) * (inv_zoom * cr) - (-cy) * (inv_zoom * sr) + cx) * FP_ONE) as i32 + FP_HALF;
        let mut row_v =
            (((-cx) * (inv_zoom * sr) + (-cy) * (inv_zoom * cr) + cy) * FP_ONE) as i32 + FP_HALF;
        for y in 0..VIS_H {
            let mut u = row_u;
            let mut v = row_v;
            row_u += du_dy;
            row_v += dv_dy;
            let dst_row = y * VIS_W;
            for x in 0..VIS_W {
                let sx = u >> 16;
                let sy = v >> 16;
                u += du_dx;
                v += dv_dx;
                if sx >= 0 && sy >= 0 && (sx as usize) < VIS_W && (sy as usize) < VIS_H {
                    let src = scratch[sy as usize * VIS_W + sx as usize];
                    self.pixels[dst_row + x] = Color32::from_rgb(
                        ((u16::from(src.r()) * d) >> 8) as u8,
                        ((u16::from(src.g()) * d) >> 8) as u8,
                        ((u16::from(src.b()) * d) >> 8) as u8,
                    );
                } else {
                    self.pixels[dst_row + x] = Color32::BLACK;
                }
            }
        }
    }

    /// Decay persistence buffer in place without zooming.
    pub(super) fn decay_in_place(&mut self, decay: f32) {
        let d = (decay.clamp(0.0, 1.0) * 256.0) as u16;
        for p in &mut self.pixels {
            *p = Color32::from_rgb(
                ((u16::from(p.r()) * d) >> 8) as u8,
                ((u16::from(p.g()) * d) >> 8) as u8,
                ((u16::from(p.b()) * d) >> 8) as u8,
            );
        }
    }

    /// Crisp 1px Bresenham line with optional additive glow.
    pub(super) fn line(
        &mut self,
        mut x0: i32,
        mut y0: i32,
        x1: i32,
        y1: i32,
        c: Color32,
        additive: bool,
    ) {
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            if additive {
                self.add_px(x0, y0, c.r(), c.g(), c.b());
            } else {
                self.put(x0, y0, c);
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                if x0 == x1 {
                    break;
                }
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                if y0 == y1 {
                    break;
                }
                err += dx;
                y0 += sy;
            }
        }
    }

    pub(super) fn fill_rect(&mut self, x0: i32, y0: i32, w: i32, h: i32, c: Color32) {
        let xs = x0.clamp(0, VIS_W as i32) as usize;
        let ys = y0.clamp(0, VIS_H as i32) as usize;
        let xe = (x0 + w).clamp(0, VIS_W as i32) as usize;
        let ye = (y0 + h).clamp(0, VIS_H as i32) as usize;
        if xs >= xe || ys >= ye {
            return;
        }
        for y in ys..ye {
            let row = y * VIS_W;
            self.pixels[row + xs..row + xe].fill(c);
        }
    }
}

#[inline(always)]
pub(super) fn bayer_pick(x: usize, y: usize, t: f32, a: Color32, b: Color32) -> Color32 {
    if t > BAYER4_F32[y & 3][x & 3] { b } else { a }
}

#[inline]
pub(super) fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color32::from_rgb(
        (f32::from(a.r()) * inv + f32::from(b.r()) * t) as u8,
        (f32::from(a.g()) * inv + f32::from(b.g()) * t) as u8,
        (f32::from(a.b()) * inv + f32::from(b.b()) * t) as u8,
    )
}

#[inline]
pub(super) fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

#[inline]
pub(super) fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Color32 {
    let h = h.rem_euclid(1.0) * 6.0;
    let c = v.clamp(0.0, 1.0) * s.clamp(0.0, 1.0);
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let m = v.clamp(0.0, 1.0) - c;
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Color32::from_rgb(
        ((r + m) * 255.0).clamp(0.0, 255.0) as u8,
        ((g + m) * 255.0).clamp(0.0, 255.0) as u8,
        ((b + m) * 255.0).clamp(0.0, 255.0) as u8,
    )
}

#[inline]
pub(super) fn brighten(rgb: [u8; 3], factor: f32) -> Color32 {
    Color32::from_rgb(
        (f32::from(rgb[0]) * factor).clamp(0.0, 255.0) as u8,
        (f32::from(rgb[1]) * factor).clamp(0.0, 255.0) as u8,
        (f32::from(rgb[2]) * factor).clamp(0.0, 255.0) as u8,
    )
}
