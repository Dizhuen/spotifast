//! Stylized pixel-art MilkDrop-inspired audio visualizer for LG webOS 3.5.
//!
//! Renders at crisp `240x135` (exact 16:9, integer 8x upscale to 1080p via `GL_NEAREST`)
//! on the CPU in ~1.5–3 ms per frame with zero Mali-400 GLSL shader compatibility risk,
//! ordered 4x4 Bayer dithering, MilkDrop-style persistence feedback trails, real-time
//! 256-point radix-2 FFT + spectral-flux beat detection, and smooth Bayer-dithered
//! crossfades between 8 hand-crafted artistic presets.

use std::f32::consts::{PI, TAU};
use std::sync::OnceLock;

use egui::Color32;

/// Native pixel-art framebuffer width (exact 16:9, 8x integer divisor of 1920).
pub const VIS_W: usize = 240;
/// Native pixel-art framebuffer height (exact 16:9, 8x integer divisor of 1080).
pub const VIS_H: usize = 135;

/// Total number of hand-crafted pixel-art presets.
pub const PRESET_COUNT: usize = 29;

/// Pre-normalized 4x4 Bayer threshold matrix in `(0, 1)`.
const BAYER4_F32: [[f32; 4]; 4] = [
    [0.5 / 16.0, 8.5 / 16.0, 2.5 / 16.0, 10.5 / 16.0],
    [12.5 / 16.0, 4.5 / 16.0, 14.5 / 16.0, 6.5 / 16.0],
    [3.5 / 16.0, 11.5 / 16.0, 1.5 / 16.0, 9.5 / 16.0],
    [15.5 / 16.0, 7.5 / 16.0, 13.5 / 16.0, 5.5 / 16.0],
];

/// L1-resident 1024-entry sine lookup table (4 KB) for fast per-pixel trig.
const SIN_LUT_SIZE: usize = 1024;
const SIN_LUT_MASK: usize = SIN_LUT_SIZE - 1;
const RAD_TO_LUT: f32 = SIN_LUT_SIZE as f32 / TAU;

static SIN_LUT: OnceLock<[f32; SIN_LUT_SIZE]> = OnceLock::new();
static FIRE_PALETTE: OnceLock<[Color32; 256]> = OnceLock::new();

#[inline(always)]
fn sin_lut() -> &'static [f32; SIN_LUT_SIZE] {
    SIN_LUT.get_or_init(|| {
        let mut table = [0.0_f32; SIN_LUT_SIZE];
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = (i as f32 * (TAU / SIN_LUT_SIZE as f32)).sin();
        }
        table
    })
}

#[inline(always)]
fn fast_sin_lut(lut: &[f32; SIN_LUT_SIZE], x: f32) -> f32 {
    let idx = ((x * RAD_TO_LUT).floor() as i32 as usize) & SIN_LUT_MASK;
    lut[idx]
}

#[inline(always)]
fn fast_cos_lut(lut: &[f32; SIN_LUT_SIZE], x: f32) -> f32 {
    let idx = (((x * RAD_TO_LUT).floor() as i32).wrapping_add((SIN_LUT_SIZE / 4) as i32) as usize)
        & SIN_LUT_MASK;
    lut[idx]
}

#[inline(always)]
fn fast_sin(x: f32) -> f32 {
    fast_sin_lut(sin_lut(), x)
}

#[inline(always)]
fn fast_cos(x: f32) -> f32 {
    fast_cos_lut(sin_lut(), x)
}

#[inline(always)]
fn fire_palette() -> &'static [Color32; 256] {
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
struct PolarEntry {
    r: f32,
    angle: f32,
}

/// Metadata for a pixel-art visualizer preset.
#[derive(Clone, Copy, Debug)]
pub struct PresetInfo {
    pub id: usize,
    pub name: &'static str,
    pub subtitle: &'static str,
}

/// Catalog of all 8 hand-crafted pixel-art MilkDrop presets.
pub const PRESETS: [PresetInfo; PRESET_COUNT] = [
    PresetInfo {
        id: 0,
        name: "Неоновый горизонт",
        subtitle: "Синтвейв-сетка и закатное солнце",
    },
    PresetInfo {
        id: 1,
        name: "Гипертуннель",
        subtitle: "Геометрический коридор со шлейфом",
    },
    PresetInfo {
        id: 2,
        name: "Ночной город",
        subtitle: "Пиксельный мегаполис и эквалайзер",
    },
    PresetInfo {
        id: 3,
        name: "Орбиты",
        subtitle: "Космические кольца и резонанс",
    },
    PresetInfo {
        id: 4,
        name: "Северное сияние",
        subtitle: "Световые завесы над горами",
    },
    PresetInfo {
        id: 5,
        name: "Кристалл",
        subtitle: "Восьмилучевой витражный калейдоскоп",
    },
    PresetInfo {
        id: 6,
        name: "Осциллограф",
        subtitle: "Фосфорный ЭЛТ-анализатор сигнала",
    },
    PresetInfo {
        id: 7,
        name: "Виниловая волна",
        subtitle: "Пластинка в цветах обложки и импульсы",
    },
    PresetInfo {
        id: 8,
        name: "Кибер-дождь",
        subtitle: "Неоновые капли кода и всплески спектра",
    },
    PresetInfo {
        id: 9,
        name: "Лава-лампа",
        subtitle: "Метасферы воска в тёплом свечении",
    },
    PresetInfo {
        id: 10,
        name: "Чёрная дыра",
        subtitle: "Аккреционный диск и гравитационная линза",
    },
    PresetInfo {
        id: 11,
        name: "Плазма-вихрь",
        subtitle: "Закрученный шлейф MilkDrop и спирали",
    },
    PresetInfo {
        id: 12,
        name: "Неоновые тории",
        subtitle: "Японские врата, луна и лепестки сакуры",
    },
    PresetInfo {
        id: 13,
        name: "ДНК-спираль",
        subtitle: "Объёмная двойная цепь со спектром",
    },
    PresetInfo {
        id: 14,
        name: "Грозовой фронт",
        subtitle: "Ветвящиеся молнии над ночным океаном",
    },
    PresetInfo {
        id: 15,
        name: "Фрактал Жулиа",
        subtitle: "Живой комплексный фрактал в ритме",
    },
    PresetInfo {
        id: 16,
        name: "Кассетная дека",
        subtitle: "Ретро-кассета, катушки и VU-индикаторы",
    },
    PresetInfo {
        id: 17,
        name: "Пульсар",
        subtitle: "Нейтронная звезда и лучи маяка",
    },
    PresetInfo {
        id: 18,
        name: "Разлом магмы",
        subtitle: "Раскалённые реки лавы под базальтом",
    },
    PresetInfo {
        id: 19,
        name: "Глубокий океан",
        subtitle: "Биолюминесцентная медуза и пузырьки",
    },
    PresetInfo {
        id: 20,
        name: "Радарный рельеф",
        subtitle: "Трёхмерная векторная горная долина",
    },
    PresetInfo {
        id: 21,
        name: "Соты энергии",
        subtitle: "Гексагональная решётка и ударные волны",
    },
    PresetInfo {
        id: 22,
        name: "Космический варп",
        subtitle: "Гиперпрыжок сквозь звёздный поток",
    },
    PresetInfo {
        id: 23,
        name: "Огненный спектр",
        subtitle: "Демосценовый пиксельный огонь от басов",
    },
    PresetInfo {
        id: 24,
        name: "Лазерная арена",
        subtitle: "Концертные прожекторы и лучи в дымке",
    },
    PresetInfo {
        id: 25,
        name: "Квантовые часы",
        subtitle: "Светящиеся песочные часы времени",
    },
    PresetInfo {
        id: 26,
        name: "Спирограф",
        subtitle: "Математические неоновые розы со шлейфом",
    },
    PresetInfo {
        id: 27,
        name: "Аркадный космос",
        subtitle: "Ретро-армада 8-бит и лазерные залпы",
    },
    PresetInfo {
        id: 28,
        name: "Новогодняя ночь",
        subtitle: "Ёлка, салют, домик в снегу и сияние",
    },
];

/// Real-time audio analysis state derived from live PCM samples.
#[derive(Clone, Debug)]
pub struct AudioAnalysis {
    pub bands: [f32; 16],
    pub peaks: [f32; 16],
    pub wave: [f32; 64],
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub energy: f32,
    pub beat: f32,
    prev_bass_flux: f32,
    beat_cooldown: f32,
    fft_re: [f32; 256],
    fft_im: [f32; 256],
    hann: [f32; 256],
    twiddle_re: [f32; 128],
    twiddle_im: [f32; 128],
}

impl Default for AudioAnalysis {
    fn default() -> Self {
        let mut hann = [0.0_f32; 256];
        for (i, slot) in hann.iter_mut().enumerate() {
            *slot = 0.5 * (1.0 - (TAU * i as f32 / 255.0).cos());
        }
        let mut twiddle_re = [0.0_f32; 128];
        let mut twiddle_im = [0.0_f32; 128];
        for k in 0..128 {
            let angle = -TAU * k as f32 / 256.0;
            let (s, c) = angle.sin_cos();
            twiddle_re[k] = c;
            twiddle_im[k] = s;
        }
        Self {
            bands: [0.0; 16],
            peaks: [0.0; 16],
            wave: [0.0; 64],
            bass: 0.0,
            mid: 0.0,
            treble: 0.0,
            energy: 0.0,
            beat: 0.0,
            prev_bass_flux: 0.0,
            beat_cooldown: 0.0,
            fft_re: [0.0; 256],
            fft_im: [0.0; 256],
            hann,
            twiddle_re,
            twiddle_im,
        }
    }
}

impl AudioAnalysis {
    /// Updates FFT bands, waveform, and beat detector from a mono PCM window.
    pub fn update(&mut self, samples: &[f32], dt: f32, time: f32, is_playing: bool) {
        let dt = dt.clamp(0.001, 0.1);
        self.beat_cooldown = (self.beat_cooldown - dt).max(0.0);

        let mut rms_acc = 0.0_f32;
        if samples.len() >= 256 && is_playing {
            let start = samples.len() - 256;
            let slice = &samples[start..];
            for (i, &raw) in slice.iter().enumerate().take(256) {
                let s = raw.clamp(-1.5, 1.5);
                rms_acc += s * s;
                self.fft_re[i] = s * self.hann[i];
                self.fft_im[i] = 0.0;
            }
            for i in 0..64 {
                let s = slice[i * 4];
                self.wave[i] = self.wave[i] * 0.35 + s * 0.65;
            }
        } else {
            // Gentle ambient idle breath when paused or no signal yet.
            for i in 0..64 {
                let target = if is_playing {
                    0.06 * (time * 3.0 + i as f32 * 0.22).sin()
                } else {
                    0.0
                };
                self.wave[i] = self.wave[i] * 0.85 + target * 0.15;
            }
            self.fft_re.fill(0.0);
            self.fft_im.fill(0.0);
        }

        let rms = (rms_acc / 256.0).sqrt();
        let has_signal = rms > 0.002 && is_playing;

        if has_signal {
            radix2_fft(
                &mut self.fft_re,
                &mut self.fft_im,
                &self.twiddle_re,
                &self.twiddle_im,
            );
        }

        // Map 128 positive FFT bins to 16 logarithmic musical bands.
        const BAND_EDGES: [usize; 17] = [
            1, 2, 3, 4, 6, 8, 11, 15, 20, 27, 36, 48, 62, 78, 96, 112, 128,
        ];
        let attack = 1.0 - (-dt * 26.0).exp();
        let decay = 1.0 - (-dt * 7.5).exp();
        let peak_fall = dt * 0.42;

        for b in 0..16 {
            let target = if has_signal {
                let lo = BAND_EDGES[b];
                let hi = BAND_EDGES[b + 1].max(lo + 1);
                let mut sum = 0.0_f32;
                for k in lo..hi {
                    sum += self.fft_re[k].hypot(self.fft_im[k]);
                }
                let avg = sum / (hi - lo) as f32;
                // Gentle high-frequency tilt so treble is lively without clipping bass.
                let tilt = 1.0 + (b as f32 / 15.0) * 1.35;
                ((avg * 0.095 * tilt).powf(0.72)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let k = if target > self.bands[b] {
                attack
            } else {
                decay
            };
            self.bands[b] += (target - self.bands[b]) * k;
            if self.bands[b] > self.peaks[b] {
                self.peaks[b] = self.bands[b];
            } else {
                self.peaks[b] = (self.peaks[b] - peak_fall).max(self.bands[b]);
            }
        }

        let raw_bass = (self.bands[0] + self.bands[1] + self.bands[2] + self.bands[3]) * 0.25;
        let raw_mid = (self.bands[4]
            + self.bands[5]
            + self.bands[6]
            + self.bands[7]
            + self.bands[8]
            + self.bands[9])
            / 6.0;
        let raw_treble = (self.bands[10]
            + self.bands[11]
            + self.bands[12]
            + self.bands[13]
            + self.bands[14]
            + self.bands[15])
            / 6.0;

        self.bass += (raw_bass - self.bass) * (1.0 - (-dt * 18.0).exp());
        self.mid += (raw_mid - self.mid) * (1.0 - (-dt * 14.0).exp());
        self.treble += (raw_treble - self.treble) * (1.0 - (-dt * 16.0).exp());
        self.energy += ((rms * 2.4).clamp(0.0, 1.0) - self.energy) * (1.0 - (-dt * 10.0).exp());

        // Spectral-flux beat trigger on bass transients.
        let flux = (raw_bass - self.prev_bass_flux).max(0.0);
        self.prev_bass_flux = self.prev_bass_flux * 0.72 + raw_bass * 0.28;
        if flux > 0.11 && raw_bass > 0.26 && self.beat_cooldown <= 0.0 {
            self.beat = (self.beat + (flux * 3.5).clamp(0.45, 1.0)).min(1.0);
            self.beat_cooldown = 0.16;
        } else {
            self.beat *= (-dt * 6.5).exp();
        }
    }
}

/// In-place 256-point radix-2 Cooley-Tukey FFT using precomputed twiddle factors.
fn radix2_fft(
    re: &mut [f32; 256],
    im: &mut [f32; 256],
    twiddle_re: &[f32; 128],
    twiddle_im: &[f32; 128],
) {
    let n = 256usize;
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    let mut step = n >> 1;
    while len <= n {
        let half = len >> 1;
        let mut i = 0usize;
        while i < n {
            let mut tw_idx = 0usize;
            for k in 0..half {
                let w_re = twiddle_re[tw_idx];
                let w_im = twiddle_im[tw_idx];
                tw_idx += step;
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
            }
            i += len;
        }
        len <<= 1;
        step >>= 1;
    }
}

/// Crisp `240x135` pixel-art drawing canvas with ordered Bayer dithering and
/// MilkDrop-style persistence feedback support.
#[derive(Clone, Debug)]
struct PixelCanvas {
    pixels: Vec<Color32>,
}

impl PixelCanvas {
    fn new() -> Self {
        Self {
            pixels: vec![Color32::BLACK; VIS_W * VIS_H],
        }
    }

    #[inline]
    fn clear(&mut self, c: Color32) {
        self.pixels.fill(c);
    }

    #[inline]
    fn put(&mut self, x: i32, y: i32, c: Color32) {
        if x >= 0 && y >= 0 && (x as usize) < VIS_W && (y as usize) < VIS_H {
            self.pixels[y as usize * VIS_W + x as usize] = c;
        }
    }

    #[inline]
    fn add_px(&mut self, x: i32, y: i32, r: u8, g: u8, b: u8) {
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
    fn blend_px(&mut self, x: i32, y: i32, c: Color32, alpha: f32) {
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
    fn decay_and_zoom(&mut self, scratch: &mut Vec<Color32>, decay: f32, zoom: f32) {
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
    fn decay_and_swirl(&mut self, scratch: &mut Vec<Color32>, decay: f32, zoom: f32, rot: f32) {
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
    fn decay_in_place(&mut self, decay: f32) {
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
    fn line(&mut self, mut x0: i32, mut y0: i32, x1: i32, y1: i32, c: Color32, additive: bool) {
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

    fn fill_rect(&mut self, x0: i32, y0: i32, w: i32, h: i32, c: Color32) {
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
fn bayer_pick(x: usize, y: usize, t: f32, a: Color32, b: Color32) -> Color32 {
    if t > BAYER4_F32[y & 3][x & 3] { b } else { a }
}

#[inline]
fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    Color32::from_rgb(
        (f32::from(a.r()) * inv + f32::from(b.r()) * t) as u8,
        (f32::from(a.g()) * inv + f32::from(b.g()) * t) as u8,
        (f32::from(a.b()) * inv + f32::from(b.b()) * t) as u8,
    )
}

#[inline]
fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

#[inline]
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Color32 {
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
fn brighten(rgb: [u8; 3], factor: f32) -> Color32 {
    Color32::from_rgb(
        (f32::from(rgb[0]) * factor).clamp(0.0, 255.0) as u8,
        (f32::from(rgb[1]) * factor).clamp(0.0, 255.0) as u8,
        (f32::from(rgb[2]) * factor).clamp(0.0, 255.0) as u8,
    )
}

/// Complete stateful pixel-art MilkDrop visualizer with 8 presets and smooth transitions.
#[derive(Clone, Debug)]
pub struct PixelMilkdropVisualizer {
    pub preset_index: usize,
    pub auto_cycle: bool,
    prev_preset_index: usize,
    crossfade_t: f32,
    preset_elapsed: f32,
    time: f32,
    tunnel_scroll: f32,
    grid_scroll: f32,
    vinyl_angle: f32,
    pulse_rings: [f32; 4],
    next_pulse_slot: usize,
    last_beat_trigger: f32,
    analysis: AudioAnalysis,
    curr_canvas: PixelCanvas,
    prev_canvas: PixelCanvas,
    out_pixels: Vec<Color32>,
    zoom_scratch: Vec<Color32>,
    fire_heat: Vec<u8>,
    polar_lut: Vec<PolarEntry>,
}

impl Default for PixelMilkdropVisualizer {
    fn default() -> Self {
        Self::new()
    }
}

impl PixelMilkdropVisualizer {
    pub fn new() -> Self {
        let mut polar_lut = Vec::with_capacity(VIS_W * VIS_H);
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        for y in 0..VIS_H {
            let dy = y as f32 - cy;
            for x in 0..VIS_W {
                let dx = x as f32 - cx;
                polar_lut.push(PolarEntry {
                    r: dx.hypot(dy),
                    angle: dy.atan2(dx),
                });
            }
        }
        Self {
            preset_index: 0,
            auto_cycle: true,
            prev_preset_index: 0,
            crossfade_t: 1.0,
            preset_elapsed: 0.0,
            time: 0.0,
            tunnel_scroll: 0.0,
            grid_scroll: 0.0,
            vinyl_angle: 0.0,
            pulse_rings: [-1.0; 4],
            next_pulse_slot: 0,
            last_beat_trigger: 0.0,
            analysis: AudioAnalysis::default(),
            curr_canvas: PixelCanvas::new(),
            prev_canvas: PixelCanvas::new(),
            out_pixels: vec![Color32::BLACK; VIS_W * VIS_H],
            zoom_scratch: vec![Color32::BLACK; VIS_W * VIS_H],
            fire_heat: vec![0u8; VIS_W * VIS_H],
            polar_lut,
        }
    }

    pub fn current_preset(&self) -> PresetInfo {
        PRESETS[self.preset_index % PRESET_COUNT]
    }

    pub fn next_preset(&mut self) {
        self.switch_to((self.preset_index + 1) % PRESET_COUNT);
    }

    pub fn prev_preset(&mut self) {
        self.switch_to((self.preset_index + PRESET_COUNT - 1) % PRESET_COUNT);
    }

    pub fn switch_to(&mut self, next: usize) {
        let next = next % PRESET_COUNT;
        if next == self.preset_index {
            return;
        }
        self.prev_preset_index = self.preset_index;
        self.preset_index = next;
        if self.crossfade_t >= 1.0 {
            std::mem::swap(&mut self.prev_canvas, &mut self.curr_canvas);
        } else if self.crossfade_t > 0.0 {
            self.prev_canvas.pixels.copy_from_slice(&self.out_pixels);
        }
        self.curr_canvas.clear(Color32::BLACK);
        self.crossfade_t = 0.0;
        self.preset_elapsed = 0.0;
    }

    /// Advances simulation and renders a crisp `240x135` pixel-art frame.
    pub fn render_frame(
        &mut self,
        dt: f32,
        pcm_samples: &[f32],
        cover_colors: [[u8; 3]; 2],
        is_playing: bool,
    ) -> &[Color32] {
        let dt = dt.clamp(0.001, 0.08);
        self.time += dt;
        self.preset_elapsed += dt;

        self.analysis.update(pcm_samples, dt, self.time, is_playing);

        if self.auto_cycle && is_playing && self.preset_elapsed >= 25.0 {
            self.next_preset();
        }

        // Advance continuous motion accumulators (beat-modulated speed, zero jumps).
        let speed_boost = 1.0 + self.analysis.bass * 1.4 + self.analysis.beat * 1.2;
        self.grid_scroll = (self.grid_scroll + dt * 1.15 * speed_boost) % 1.0;
        self.tunnel_scroll = (self.tunnel_scroll + dt * 0.95 * speed_boost) % 1.0;
        self.vinyl_angle = (self.vinyl_angle + dt * (1.2 + self.analysis.mid * 0.6)) % TAU;

        // Spawn expanding shockwave rings on strong beats.
        if self.analysis.beat > 0.55 && self.last_beat_trigger <= 0.55 {
            self.pulse_rings[self.next_pulse_slot] = 0.0;
            self.next_pulse_slot = (self.next_pulse_slot + 1) % self.pulse_rings.len();
        }
        self.last_beat_trigger = self.analysis.beat;
        for r in &mut self.pulse_rings {
            if *r >= 0.0 {
                *r += dt * 0.85;
                if *r > 1.25 {
                    *r = -1.0;
                }
            }
        }

        // Render active preset into `curr_canvas`.
        self.render_preset(self.preset_index, cover_colors);

        // Smooth 1.6s ordered-Bayer pixel dissolve between outgoing & incoming preset.
        if self.crossfade_t < 1.0 {
            self.crossfade_t = (self.crossfade_t + dt / 1.6).min(1.0);
            if self.crossfade_t < 1.0 {
                let t = self.crossfade_t;
                for y in 0..VIS_H {
                    let row = y * VIS_W;
                    for x in 0..VIS_W {
                        let idx = row + x;
                        let a = self.prev_canvas.pixels[idx];
                        let b = self.curr_canvas.pixels[idx];
                        self.out_pixels[idx] = bayer_pick(x, y, t, a, b);
                    }
                }
                return &self.out_pixels;
            }
        }

        &self.curr_canvas.pixels
    }

    fn render_preset(&mut self, idx: usize, cover_colors: [[u8; 3]; 2]) {
        match idx % PRESET_COUNT {
            0 => self.draw_synthwave_horizon(),
            1 => self.draw_hyper_tunnel(cover_colors),
            2 => self.draw_pixel_skyline(cover_colors),
            3 => self.draw_orbital_resonance(cover_colors),
            4 => self.draw_aurora_peaks(),
            5 => self.draw_prism_lattice(cover_colors),
            6 => self.draw_crt_oscilloscope(cover_colors),
            7 => self.draw_cover_vinyl(cover_colors),
            8 => self.draw_cyber_rain(cover_colors),
            9 => self.draw_lava_lamp(cover_colors),
            10 => self.draw_black_hole(cover_colors),
            11 => self.draw_plasma_vortex(cover_colors),
            12 => self.draw_neon_torii(cover_colors),
            13 => self.draw_dna_helix(cover_colors),
            14 => self.draw_storm_front(),
            15 => self.draw_julia_fractal(cover_colors),
            16 => self.draw_cassette_deck(cover_colors),
            17 => self.draw_pulsar_star(cover_colors),
            18 => self.draw_magma_rift(),
            19 => self.draw_abyssal_jelly(cover_colors),
            20 => self.draw_wireframe_terrain(cover_colors),
            21 => self.draw_hex_hive(cover_colors),
            22 => self.draw_starfield_warp(cover_colors),
            23 => self.draw_inferno_spectrum(),
            24 => self.draw_laser_arena(cover_colors),
            25 => self.draw_quantum_hourglass(cover_colors),
            26 => self.draw_neon_spirograph(cover_colors),
            27 => self.draw_arcade_invaders(cover_colors),
            _ => self.draw_new_year_pixel_art(),
        }
    }

    /// Preset 0: Synthwave Horizon — Bayer twilight sky, sliced retro sun,
    /// bass-reactive pixel mountain ridge, and true perspective neon grid.
    fn draw_synthwave_horizon(&mut self) {
        let horizon_y = 74usize;
        let sky_top = Color32::from_rgb(10, 6, 28);
        let sky_mid = Color32::from_rgb(48, 14, 72);
        let sky_low = Color32::from_rgb(186, 44, 114);
        let sky_glow = Color32::from_rgb(255, 128, 72);

        // 1. Ordered Bayer-dithered twilight sky.
        for y in 0..horizon_y {
            let f = y as f32 / horizon_y as f32;
            let (c0, c1, sub) = if f < 0.45 {
                (sky_top, sky_mid, f / 0.45)
            } else if f < 0.82 {
                (sky_mid, sky_low, (f - 0.45) / 0.37)
            } else {
                (sky_low, sky_glow, (f - 0.82) / 0.18)
            };
            let row = y * VIS_W;
            for x in 0..VIS_W {
                self.curr_canvas.pixels[row + x] = bayer_pick(x, y, sub, c0, c1);
            }
        }

        // 2. Twinkling crisp 1px stars reacting to treble.
        for i in 0..42u32 {
            let h = hash_u32(i * 97 + 13);
            let sx = (h % VIS_W as u32) as i32;
            let sy = ((h >> 9) % (horizon_y as u32 - 18)) as i32;
            let phase = (h & 255) as f32 * 0.04;
            let twinkle = 0.5 + 0.5 * (self.time * 2.8 + phase).sin();
            if twinkle + self.analysis.treble * 0.6 > 0.72 {
                let bright = (170.0 + 85.0 * (twinkle + self.analysis.treble * 0.4).min(1.0)) as u8;
                self.curr_canvas
                    .put(sx, sy, Color32::from_rgb(bright, bright, 255));
            }
        }

        // 3. Segmented retro sunset sun with animated scanline cutouts.
        let sun_cx = VIS_W as f32 * 0.5;
        let sun_cy = horizon_y as f32 - 14.0;
        let sun_r = 25.0 + self.analysis.bass * 3.5 + self.analysis.beat * 2.0;
        let sun_top = Color32::from_rgb(255, 232, 92);
        let sun_bot = Color32::from_rgb(255, 48, 128);
        let y_min = ((sun_cy - sun_r) as i32).max(0);
        let y_max = ((sun_cy + sun_r) as i32).min(horizon_y as i32 - 1);
        for y in y_min..=y_max {
            let dy = y as f32 - sun_cy;
            let span = (sun_r * sun_r - dy * dy).max(0.0).sqrt();
            let grad = ((dy + sun_r) / (2.0 * sun_r)).clamp(0.0, 1.0);
            // Classic horizontal synthwave cutouts on the lower half of the sun.
            if dy > 2.0 {
                let band_pos = ((dy - 2.0) * 0.34 - self.time * 0.9).rem_euclid(1.0);
                let cut_thickness = 0.14 + (dy / sun_r) * 0.38;
                if band_pos < cut_thickness {
                    continue;
                }
            }
            let x0 = (sun_cx - span).round() as i32;
            let x1 = (sun_cx + span).round() as i32;
            for x in x0..=x1 {
                if x >= 0 && (x as usize) < VIS_W {
                    let c = bayer_pick(x as usize, y as usize, grad, sun_top, sun_bot);
                    self.curr_canvas.put(x, y, c);
                }
            }
        }

        // 4. Twin-layer pixel mountain silhouettes reacting to spectrum bands.
        let far_col = Color32::from_rgb(30, 12, 54);
        let near_col = Color32::from_rgb(14, 7, 30);
        let rim_col = Color32::from_rgb(255, 72, 184);
        for x in 0..VIS_W {
            let fx = x as f32 / VIS_W as f32;
            let band = self.analysis.bands[(fx * 15.9) as usize];
            let center_dip = 1.0 - (1.0 - ((fx - 0.5).abs() * 3.4).min(1.0)) * 0.72;
            let far_h = (6.0
                + (fx * 11.0).sin().abs() * 14.0
                + (fx * 23.0 + 1.3).cos().abs() * 7.0
                + band * 9.0)
                * center_dip;
            let near_h = (4.0
                + (fx * 17.0 + 0.7).sin().abs() * 11.0
                + (fx * 31.0).cos().abs() * 5.0
                + band * 6.0)
                * center_dip;
            let fy = (horizon_y as i32 - far_h as i32).max(18);
            let ny = (horizon_y as i32 - near_h as i32).max(24);
            for y in fy..horizon_y as i32 {
                self.curr_canvas.put(x as i32, y, far_col);
            }
            self.curr_canvas.put(x as i32, ny, rim_col);
            for y in (ny + 1)..horizon_y as i32 {
                self.curr_canvas.put(x as i32, y, near_col);
            }
        }

        // 5. Perspective neon ground grid scrolling forward smoothly.
        let ground_top = Color32::from_rgb(18, 6, 36);
        let ground_bot = Color32::from_rgb(6, 3, 18);
        for y in horizon_y..VIS_H {
            let t = (y - horizon_y) as f32 / (VIS_H - horizon_y) as f32;
            let row = y * VIS_W;
            for x in 0..VIS_W {
                self.curr_canvas.pixels[row + x] = bayer_pick(x, y, t, ground_top, ground_bot);
            }
        }

        // Horizon neon seam.
        let horizon_glow = lerp_color(
            Color32::from_rgb(255, 64, 196),
            Color32::from_rgb(120, 245, 255),
            self.analysis.beat,
        );
        self.curr_canvas
            .fill_rect(0, horizon_y as i32, VIS_W as i32, 1, horizon_glow);

        // Horizontal perspective lines (exponential depth spacing).
        let line_col = Color32::from_rgb(0, 224, 255);
        for i in 0..14 {
            let z = (i as f32 + self.grid_scroll) / 14.0;
            let depth = z * z * z;
            let y = horizon_y as i32 + (depth * (VIS_H - horizon_y - 1) as f32) as i32;
            let c = lerp_color(Color32::from_rgb(160, 32, 140), line_col, z);
            self.curr_canvas.fill_rect(0, y, VIS_W as i32, 1, c);
        }

        // Radial perspective meridian lines.
        let cx = VIS_W as i32 / 2;
        for k in -9..=9 {
            let bottom_x = cx + k * 28;
            let top_x = cx + k * 4;
            let c = if k == 0 {
                Color32::from_rgb(255, 96, 220)
            } else {
                Color32::from_rgb(0, 196, 236)
            };
            self.curr_canvas.line(
                top_x,
                horizon_y as i32 + 1,
                bottom_x,
                VIS_H as i32 - 1,
                c,
                false,
            );
        }
    }

    /// Preset 1: Hyper Tunnel — MilkDrop-style radial zoom persistence trail +
    /// crisp octagonal geometric corridor rings & beat shockwaves.
    fn draw_hyper_tunnel(&mut self, cover_colors: [[u8; 3]; 2]) {
        // MilkDrop-style radial zoom persistence decay!
        self.curr_canvas
            .decay_and_zoom(&mut self.zoom_scratch, 0.80, 1.035);

        let cx = VIS_W as f32 * 0.5 + (self.time * 0.7).sin() * 14.0 * (0.4 + self.analysis.mid);
        let cy = VIS_H as f32 * 0.5 + (self.time * 0.53).cos() * 9.0 * (0.4 + self.analysis.mid);
        let accent_a = brighten(cover_colors[0], 1.55);
        let accent_b = Color32::from_rgb(48, 240, 255);
        let roll = self.time * 0.45 + self.analysis.mid * 0.35;

        let sides = 8usize;
        let ring_count = 11usize;
        let mut outer_pts = [(0i32, 0i32); 8];
        let mut inner_pts = [(0i32, 0i32); 8];

        for r_idx in 0..ring_count {
            let z = (r_idx as f32 + self.tunnel_scroll) / ring_count as f32;
            let rad_x = 6.0 + z * z * 142.0;
            let rad_y = rad_x * 0.72;
            let twist = roll + (1.0 - z) * 0.55;
            let col = lerp_color(accent_a, accent_b, (z + self.analysis.beat * 0.4).min(1.0));
            let dim = (0.35 + 0.65 * z).min(1.0);
            let c = Color32::from_rgb(
                (f32::from(col.r()) * dim) as u8,
                (f32::from(col.g()) * dim) as u8,
                (f32::from(col.b()) * dim) as u8,
            );

            let mut pts = [(0i32, 0i32); 8];
            for (s, slot) in pts.iter_mut().enumerate() {
                let a = twist + s as f32 * (TAU / sides as f32);
                let band_kick = 1.0 + self.analysis.bands[s * 2] * 0.14 * z;
                let px = (cx + a.cos() * rad_x * band_kick).round() as i32;
                let py = (cy + a.sin() * rad_y * band_kick).round() as i32;
                *slot = (px, py);
            }
            for s in 0..sides {
                let (x0, y0) = pts[s];
                let (x1, y1) = pts[(s + 1) % sides];
                self.curr_canvas.line(x0, y0, x1, y1, c, false);
            }
            if r_idx == 0 {
                inner_pts = pts;
            }
            if r_idx == ring_count - 1 {
                outer_pts = pts;
            }
        }

        // Corridor corner rails connecting innermost and outermost rings.
        let rail_col = Color32::from_rgb(90, 60, 145);
        for s in 0..sides {
            self.curr_canvas.line(
                inner_pts[s].0,
                inner_pts[s].1,
                outer_pts[s].0,
                outer_pts[s].1,
                rail_col,
                true,
            );
        }

        // Beat-launched glowing shockwave rings.
        for &pr in &self.pulse_rings {
            if pr >= 0.0 {
                let rad_x = 8.0 + pr * pr * 150.0;
                let rad_y = rad_x * 0.72;
                let fade = (1.0 - pr * 0.8).clamp(0.0, 1.0);
                let c = Color32::from_rgb(
                    (255.0 * fade) as u8,
                    (240.0 * fade) as u8,
                    (255.0 * fade) as u8,
                );
                let mut prev = (0i32, 0i32);
                for s in 0..=sides {
                    let a = roll + (s % sides) as f32 * (TAU / sides as f32);
                    let pt = (
                        (cx + a.cos() * rad_x).round() as i32,
                        (cy + a.sin() * rad_y).round() as i32,
                    );
                    if s > 0 {
                        self.curr_canvas.line(prev.0, prev.1, pt.0, pt.1, c, true);
                    }
                    prev = pt;
                }
            }
        }
    }

    /// Preset 2: Pixel Skyline — Night city silhouettes with blinking rooftop beacons,
    /// lit pixel windows, 16-band spectrum towers behind, and animated water reflection.
    fn draw_pixel_skyline(&mut self, cover_colors: [[u8; 3]; 2]) {
        let water_y = 98usize;
        let sky_top = Color32::from_rgb(7, 10, 26);
        let sky_bot = Color32::from_rgb(
            (u16::from(cover_colors[0][0]) / 3 + 18).min(255) as u8,
            (u16::from(cover_colors[0][1]) / 3 + 22).min(255) as u8,
            (u16::from(cover_colors[0][2]) / 3 + 44).min(255) as u8,
        );

        // 1. Night sky with Bayer dithered horizon glow.
        for y in 0..water_y {
            let f = y as f32 / water_y as f32;
            let row = y * VIS_W;
            for x in 0..VIS_W {
                self.curr_canvas.pixels[row + x] = bayer_pick(x, y, f * f, sky_top, sky_bot);
            }
        }

        // 2. Stars + crisp crescent pixel moon.
        for i in 0..34u32 {
            let h = hash_u32(i * 131 + 7);
            let sx = (h % VIS_W as u32) as i32;
            let sy = ((h >> 8) % 52) as i32;
            let tw = 0.5 + 0.5 * (self.time * 2.2 + i as f32).sin();
            if tw > 0.35 {
                let v = (150.0 + 100.0 * tw) as u8;
                self.curr_canvas.put(sx, sy, Color32::from_rgb(v, v, 255));
            }
        }
        let moon_cx = 198i32;
        let moon_cy = 24i32;
        for dy in -10..=10 {
            for dx in -10..=10 {
                let d1 = dx * dx + dy * dy;
                let d2 = (dx - 4) * (dx - 4) + (dy + 2) * (dy + 2);
                if d1 <= 100 && d2 > 82 {
                    self.curr_canvas.put(
                        moon_cx + dx,
                        moon_cy + dy,
                        Color32::from_rgb(245, 240, 210),
                    );
                }
            }
        }

        // 3. 16 sleek vertical spectrum equalizer towers glowing behind the skyline.
        let bar_accent = brighten(cover_colors[0], 1.6);
        let bar_tip = Color32::from_rgb(130, 255, 235);
        for b in 0..16 {
            let bx = 8 + (b as i32) * 14;
            let bw = 10i32;
            let bh = (self.analysis.bands[b] * 68.0) as i32;
            let peak_h = (self.analysis.peaks[b] * 68.0) as i32;
            for step in (0..bh).step_by(3) {
                let y = water_y as i32 - 2 - step;
                let frac = step as f32 / 68.0;
                let c = lerp_color(bar_accent, bar_tip, frac);
                self.curr_canvas.fill_rect(bx, y, bw, 2, c);
            }
            if peak_h > 2 {
                let py = water_y as i32 - 2 - peak_h;
                self.curr_canvas
                    .fill_rect(bx, py, bw, 1, Color32::from_rgb(240, 255, 255));
            }
        }

        // 4. Foreground handcrafted pixel-art skyscrapers + lit windows + beacons.
        const BUILDINGS: [(i32, i32, i32, bool); 13] = [
            (0, 22, 34, false),
            (20, 18, 52, true),
            (36, 24, 28, false),
            (58, 16, 46, false),
            (72, 22, 62, true),
            (92, 18, 36, false),
            (108, 26, 48, false),
            (132, 16, 58, true),
            (146, 22, 32, false),
            (166, 20, 50, false),
            (184, 18, 42, true),
            (200, 22, 54, false),
            (220, 20, 30, false),
        ];
        let bldg_col = Color32::from_rgb(12, 14, 24);
        let bldg_edge = Color32::from_rgb(28, 34, 54);
        let win_warm = Color32::from_rgb(255, 214, 118);
        let win_cool = Color32::from_rgb(120, 232, 255);

        for (idx, &(bx, bw, bh, has_spire)) in BUILDINGS.iter().enumerate() {
            let top_y = water_y as i32 - bh;
            self.curr_canvas.fill_rect(bx, top_y, bw, bh, bldg_col);
            self.curr_canvas.fill_rect(bx, top_y, bw, 1, bldg_edge);
            if has_spire {
                let sx = bx + bw / 2;
                self.curr_canvas.fill_rect(sx, top_y - 9, 1, 9, bldg_edge);
                let blink =
                    ((self.time * 2.4 + idx as f32).sin() > 0.2) || self.analysis.beat > 0.5;
                if blink {
                    self.curr_canvas
                        .put(sx, top_y - 10, Color32::from_rgb(255, 52, 72));
                }
            }
            // Crisp 2x2 pixel windows twinkling musically.
            let mut wy = top_y + 4;
            let mut row_i = 0u32;
            while wy + 2 < water_y as i32 - 2 {
                let mut wx = bx + 3;
                let mut col_i = 0u32;
                while wx + 2 < bx + bw - 2 {
                    let h = hash_u32(idx as u32 * 997 + row_i * 37 + col_i * 13);
                    let band = self.analysis.bands[(h as usize) & 15];
                    if (h & 7) < 3 || ((h & 7) == 3 && band > 0.45) {
                        let wc = if (h & 16) != 0 { win_warm } else { win_cool };
                        self.curr_canvas.fill_rect(wx, wy, 2, 2, wc);
                    }
                    wx += 4;
                    col_i += 1;
                }
                wy += 5;
                row_i += 1;
            }
        }

        // 5. Shimmering water reflection below `water_y`.
        for y in water_y..VIS_H {
            let dist = (y - water_y) as f32;
            let src_y =
                (water_y as i32 - 1 - (dist * 1.15) as i32).clamp(0, water_y as i32 - 1) as usize;
            let ripple = ((dist * 0.7 - self.time * 4.5).sin() * (1.2 + self.analysis.bass * 2.0))
                .round() as i32;
            let dim = (0.58 - dist / (VIS_H - water_y) as f32 * 0.28).clamp(0.22, 0.65);
            let dst_row = y * VIS_W;
            let src_row = src_y * VIS_W;
            for x in 0..VIS_W {
                let sx = (x as i32 + ripple).clamp(0, VIS_W as i32 - 1) as usize;
                let c = self.curr_canvas.pixels[src_row + sx];
                self.curr_canvas.pixels[dst_row + x] = Color32::from_rgb(
                    (f32::from(c.r()) * dim * 0.85) as u8,
                    (f32::from(c.g()) * dim * 0.95) as u8,
                    (f32::from(c.b()) * dim * 1.15).min(255.0) as u8,
                );
            }
        }
        // Subtle water seam highlight.
        self.curr_canvas.fill_rect(
            0,
            water_y as i32,
            VIS_W as i32,
            1,
            Color32::from_rgb(72, 124, 168),
        );
    }

    /// Preset 3: Orbital Resonance — Deep space parallax stars, bass-pulsing planetary core,
    /// 3 tilted 3D-projected pixel rings with satellites & radial spectrum ticks.
    fn draw_orbital_resonance(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.clear(Color32::from_rgb(6, 7, 18));
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let core_a = brighten(cover_colors[0], 1.65);
        let core_b = Color32::from_rgb(90, 235, 255);

        // 1. Parallax radial starfield streaming smoothly.
        for i in 0..72u32 {
            let h = hash_u32(i * 193 + 29);
            let angle = (h & 1023) as f32 / 1024.0 * TAU;
            let speed = 0.12 + ((h >> 10) & 255) as f32 / 255.0 * 0.35;
            let z = ((h >> 18) as f32 / 16384.0 + self.time * speed * (0.6 + self.analysis.energy))
                .rem_euclid(1.0);
            let r = 8.0 + z * z * 135.0;
            let sx = (cx + angle.cos() * r).round() as i32;
            let sy = (cy + angle.sin() * r * 0.72).round() as i32;
            let b = (90.0 + 165.0 * z) as u8;
            self.curr_canvas.put(sx, sy, Color32::from_rgb(b, b, 255));
        }

        // 2. Radial 16-band spectrum ticks around outer halo.
        let halo_r = 46.0 + self.analysis.bass * 5.0;
        for b in 0..32 {
            let ang = b as f32 * (TAU / 32.0) + self.time * 0.25;
            let mag = self.analysis.bands[b % 16];
            let r0 = halo_r;
            let r1 = halo_r + 3.0 + mag * 19.0;
            let c = lerp_color(core_a, core_b, mag);
            self.curr_canvas.line(
                (cx + ang.cos() * r0).round() as i32,
                (cy + ang.sin() * r0 * 0.78).round() as i32,
                (cx + ang.cos() * r1).round() as i32,
                (cy + ang.sin() * r1 * 0.78).round() as i32,
                c,
                false,
            );
        }

        // 3. Central bass-reactive Bayer-dithered planetary core.
        let core_r = 14.0 + self.analysis.bass * 6.0 + self.analysis.beat * 3.0;
        let ri = core_r.ceil() as i32 + 6;
        for dy in -ri..=ri {
            for dx in -ri..=ri {
                let d = ((dx * dx + dy * dy) as f32).sqrt();
                if d <= core_r {
                    let shade = (d / core_r).clamp(0.0, 1.0);
                    let px = cx as i32 + dx;
                    let py = cy as i32 + dy;
                    if px >= 0 && py >= 0 && (px as usize) < VIS_W && (py as usize) < VIS_H {
                        let c = bayer_pick(px as usize, py as usize, shade, Color32::WHITE, core_a);
                        self.curr_canvas.put(px, py, c);
                    }
                } else if d <= core_r + 6.0 {
                    let halo = 1.0 - (d - core_r) / 6.0;
                    let px = cx as i32 + dx;
                    let py = cy as i32 + dy;
                    if px >= 0 && py >= 0 && (px as usize) < VIS_W && (py as usize) < VIS_H {
                        let c = bayer_pick(
                            px as usize,
                            py as usize,
                            halo * 0.65,
                            Color32::from_rgb(6, 7, 18),
                            core_a,
                        );
                        if c != Color32::from_rgb(6, 7, 18) {
                            self.curr_canvas.put(px, py, c);
                        }
                    }
                }
            }
        }

        // 4. Three tilted 3D-projected orbital rings + glowing orbiting nodes.
        const RINGS: [(f32, f32, f32, f32); 3] = [
            (32.0, 0.34, 0.35, 1.4),
            (48.0, 0.48, -0.45, -1.0),
            (66.0, 0.28, 0.18, 0.72),
        ];
        for (ri, &(rad, tilt_y, rot, speed)) in RINGS.iter().enumerate() {
            let cos_r = (rot + (self.time * 0.25 + ri as f32).sin() * 0.18).cos();
            let sin_r = (rot + (self.time * 0.25 + ri as f32).sin() * 0.18).sin();
            let ring_col = if ri == 1 { core_b } else { core_a };
            for step in 0..96 {
                let a = step as f32 * (TAU / 96.0);
                let lx = a.cos() * rad;
                let ly = a.sin() * rad * tilt_y;
                let rx = lx * cos_r - ly * sin_r;
                let ry = lx * sin_r + ly * cos_r;
                let px = (cx + rx).round() as i32;
                let py = (cy + ry).round() as i32;
                if step % 2 == 0 {
                    self.curr_canvas.blend_px(px, py, ring_col, 0.75);
                }
            }
            // Orbiting satellite + short fading tail.
            let sat_a = self.time * speed + ri as f32 * 2.1;
            for tail in 0..8 {
                let a = sat_a - tail as f32 * 0.08 * speed.signum();
                let lx = a.cos() * rad;
                let ly = a.sin() * rad * tilt_y;
                let rx = lx * cos_r - ly * sin_r;
                let ry = lx * sin_r + ly * cos_r;
                let px = (cx + rx).round() as i32;
                let py = (cy + ry).round() as i32;
                let fade = 1.0 - tail as f32 / 8.0;
                let c = lerp_color(ring_col, Color32::WHITE, fade);
                if tail == 0 {
                    self.curr_canvas
                        .fill_rect(px - 1, py - 1, 3, 3, Color32::WHITE);
                } else {
                    self.curr_canvas.blend_px(px, py, c, fade);
                }
            }
        }
    }

    /// Preset 4: Aurora Peaks — Layered vertical Bayer-dithered aurora curtains
    /// shimmering over snow-rimmed alpine peaks and a mirrored frozen lake.
    fn draw_aurora_peaks(&mut self) {
        let lake_y = 104usize;
        let sky_top = Color32::from_rgb(5, 10, 24);
        let sky_bot = Color32::from_rgb(10, 24, 42);
        for y in 0..lake_y {
            let f = y as f32 / lake_y as f32;
            let row = y * VIS_W;
            for x in 0..VIS_W {
                self.curr_canvas.pixels[row + x] = bayer_pick(x, y, f, sky_top, sky_bot);
            }
        }

        let lut = sin_lut();

        // Crisp arctic starfield.
        for i in 0..48u32 {
            let h = hash_u32(i * 157 + 19);
            let sx = (h % VIS_W as u32) as i32;
            let sy = ((h >> 8) % 68) as i32;
            let tw = 0.5 + 0.5 * fast_sin_lut(lut, self.time * 1.9 + i as f32);
            if tw > 0.3 {
                let v = (140.0 + 115.0 * tw) as u8;
                self.curr_canvas.put(sx, sy, Color32::from_rgb(v, v, 255));
            }
        }

        // Flowing vertical Aurora Borealis curtains (emerald -> teal -> violet tips).
        let aur_low = Color32::from_rgb(38, 245, 146);
        let aur_mid = Color32::from_rgb(28, 198, 224);
        let aur_high = Color32::from_rgb(154, 72, 232);
        let inv_w = 1.0 / VIS_W as f32;
        for x in 0..VIS_W {
            let fx = x as f32 * inv_w;
            let band = self.analysis.bands[(fx * 15.9) as usize];
            let wave1 = fast_sin_lut(lut, fx * 5.2 + self.time * 0.55) * 14.0
                + fast_cos_lut(lut, fx * 11.4 - self.time * 0.35) * 6.0;
            let base_y = (56.0 + wave1 - self.analysis.bass * 6.0).clamp(24.0, 74.0);
            let curtain_h = (22.0
                + fast_sin_lut(lut, fx * 7.8 - self.time * 0.8).abs() * 18.0
                + band * 26.0
                + self.analysis.beat * 10.0)
                .clamp(14.0, 58.0);
            let shimmer =
                0.55 + 0.45 * fast_sin_lut(lut, fx * 28.0 + self.time * 1.9 + wave1 * 0.1).abs();
            let top_y = (base_y - curtain_h).max(2.0) as usize;
            let bot_y = (base_y as usize).min(lake_y - 1);
            let inv_span = 1.0 / (bot_y - top_y).max(1) as f32;
            for y in top_y..=bot_y {
                let h_frac = (bot_y - y) as f32 * inv_span;
                let intensity = (1.0 - (h_frac - 0.22).abs() * 1.25).clamp(0.0, 1.0) * shimmer;
                let col = if h_frac < 0.52 {
                    lerp_color(aur_low, aur_mid, h_frac * (1.0 / 0.52))
                } else {
                    lerp_color(aur_mid, aur_high, (h_frac - 0.52) * (1.0 / 0.48))
                };
                let bg = self.curr_canvas.pixels[y * VIS_W + x];
                self.curr_canvas.pixels[y * VIS_W + x] = bayer_pick(x, y, intensity, bg, col);
            }
        }

        // Crisp snow-rimmed alpine mountain ridge.
        let mtn_dark = Color32::from_rgb(9, 14, 24);
        let mtn_rim = Color32::from_rgb(138, 242, 206);
        for x in 0..VIS_W {
            let fx = x as f32 * inv_w;
            let h = 10.0
                + fast_sin_lut(lut, fx * 8.5 + 0.4).abs() * 19.0
                + fast_cos_lut(lut, fx * 19.0 + 1.1).abs() * 8.0
                + fast_sin_lut(lut, fx * 37.0).abs() * 3.0;
            let top = (lake_y as i32 - h as i32).max(56);
            self.curr_canvas.put(x as i32, top, mtn_rim);
            for y in (top + 1)..lake_y as i32 {
                self.curr_canvas.put(x as i32, y, mtn_dark);
            }
        }

        // Frozen lake reflection below `lake_y`.
        for y in lake_y..VIS_H {
            let d = (y - lake_y) as f32;
            let src_y = (lake_y as i32 - 1 - (d * 1.4) as i32).clamp(0, lake_y as i32 - 1) as usize;
            let shift = (fast_sin_lut(lut, d * 0.9 + self.time * 2.5) * 1.3).round() as i32;
            let row = y * VIS_W;
            let srow = src_y * VIS_W;
            for x in 0..VIS_W {
                let sx = (x as i32 + shift).clamp(0, VIS_W as i32 - 1) as usize;
                let c = self.curr_canvas.pixels[srow + sx];
                self.curr_canvas.pixels[row + x] = Color32::from_rgb(
                    ((u16::from(c.r()) * 115) >> 8) as u8,
                    ((u16::from(c.g()) * 148) >> 8) as u8,
                    ((u16::from(c.b()) * 174) >> 8) as u8,
                );
            }
        }
    }

    /// Preset 5: Prism Lattice — Clean 8-fold symmetrical stained-glass crystal
    /// geometry with quantized cover-harmonized palette and crisp beat-lit facets.
    fn draw_prism_lattice(&mut self, cover_colors: [[u8; 3]; 2]) {
        let rot1 = self.time * 0.28;
        let rot2 = -self.time * 0.19;
        let pulse = 1.0 + self.analysis.bass * 0.22 + self.analysis.beat * 0.16;
        let inv_scale = 1.0 / (68.0 * pulse);
        let sector = PI * 0.25;
        let inv_sector = 4.0 / PI;
        let half_sector = sector * 0.5;
        let t_shift1 = self.time * 0.35;
        let t_shift2 = self.time * 0.22;
        let edge_thresh = 0.032 + self.analysis.beat * 0.02;
        let lut = sin_lut();

        let pal: [Color32; 5] = [
            Color32::from_rgb(10, 10, 22),
            brighten(cover_colors[1], 0.72),
            brighten(cover_colors[0], 1.15),
            brighten(cover_colors[0], 1.65),
            Color32::from_rgb(235, 250, 255),
        ];
        let edge_col = lerp_color(pal[3], pal[4], 0.5 + self.analysis.beat * 0.5);

        for y in 0..VIS_H {
            let row = y * VIS_W;
            for x in 0..VIS_W {
                let polar = self.polar_lut[row + x];
                let r = polar.r * inv_scale;
                let a = polar.angle;

                // Fold into 8-fold kaleidoscopic wedge (PI/4 symmetry).
                let q1 = (a + rot1) * inv_sector;
                let sym1 = ((q1 - q1.floor()) * sector - half_sector).abs();
                let q2 = (a + rot2) * inv_sector;
                let sym2 = ((q2 - q2.floor()) * sector - half_sector).abs();

                // Clean diamond/chevron facet distance functions (zero noisy blobs).
                let u1 = r * fast_cos_lut(lut, sym1);
                let v1 = r * fast_sin_lut(lut, sym1);
                let u2 = r * fast_cos_lut(lut, sym2);
                let v2 = r * fast_sin_lut(lut, sym2);

                let c1u = u1 * 4.5 + t_shift1;
                let c1v = v1 * 4.5;
                let cell1 = (c1u - c1u.floor() - 0.5).abs() + (c1v - c1v.floor() - 0.5).abs();
                let c2u = u2 * 3.0 - t_shift2;
                let c2v = v2 * 3.0;
                let cell2 = (c2u - c2u.floor() - 0.5).abs() + (c2v - c2v.floor() - 0.5).abs();

                let band_idx = ((r * 8.0) as usize).min(15);
                let band_v = self.analysis.bands[band_idx];
                let facet = ((cell1 * 0.65 + cell2 * 0.35) * 1.15 + band_v * 0.38).clamp(0.0, 1.0);

                // Crisp bright stained-glass edge highlight on facet borders.
                let col = if (cell1 - 0.48).abs() < edge_thresh {
                    edge_col
                } else {
                    let scaled = facet * 3.0;
                    let idx = (scaled as usize).min(2);
                    bayer_pick(x, y, scaled - idx as f32, pal[idx], pal[idx + 1])
                };
                self.curr_canvas.pixels[row + x] = col;
            }
        }
    }

    /// Preset 6: CRT Oscilloscope — Vintage phosphor lab monitor with dotted graticule,
    /// persistence decay, glowing real-time waveform + Lissajous trace, and LED meters.
    fn draw_crt_oscilloscope(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.decay_in_place(0.74);

        let phosphor = Color32::from_rgb(52, 255, 168);
        let phosphor_core = Color32::from_rgb(215, 255, 238);
        let accent = brighten(cover_colors[0], 1.5);
        let grid_col = Color32::from_rgb(16, 44, 34);

        // 1. Full-screen CRT graticule grid (dotted divisions edge-to-edge).
        for gx in (0..VIS_W).step_by(20) {
            for gy in (0..VIS_H).step_by(4) {
                self.curr_canvas
                    .blend_px(gx as i32, gy as i32, grid_col, 0.55);
            }
        }
        for gy in (0..VIS_H).step_by(18) {
            for gx in (0..VIS_W).step_by(4) {
                self.curr_canvas
                    .blend_px(gx as i32, gy as i32, grid_col, 0.55);
            }
        }
        // Center crosshair axis.
        let mid_y = 56i32;
        for gx in (0..VIS_W as i32).step_by(2) {
            self.curr_canvas
                .blend_px(gx, mid_y, Color32::from_rgb(26, 74, 56), 0.6);
        }

        // 2. Real-time audio oscilloscope waveform trace spanning 0..VIS_W edge-to-edge.
        let mut prev = (0i32, mid_y);
        for i in 0..64 {
            let x = (i as f32 / 63.0 * (VIS_W as f32 - 1.0)).round() as i32;
            let amp = self.analysis.wave[i].clamp(-1.0, 1.0);
            let y = (mid_y as f32 - amp * 36.0).round() as i32;
            if i > 0 {
                self.curr_canvas.line(
                    prev.0,
                    prev.1 - 1,
                    x,
                    y - 1,
                    Color32::from_rgb(18, 96, 62),
                    true,
                );
                self.curr_canvas.line(
                    prev.0,
                    prev.1 + 1,
                    x,
                    y + 1,
                    Color32::from_rgb(18, 96, 62),
                    true,
                );
                self.curr_canvas.line(prev.0, prev.1, x, y, phosphor, false);
                self.curr_canvas.put(x, y, phosphor_core);
            }
            prev = (x, y);
        }

        // 3. Secondary Lissajous phase ring in the upper-right lab inset.
        let lcx = 204.0_f32;
        let lcy = 30.0_f32;
        let mut lprev = (lcx as i32, lcy as i32);
        for i in 0..48 {
            let s1 = self.analysis.wave[i];
            let s2 = self.analysis.wave[(i + 12) % 64];
            let ang = i as f32 * (TAU / 48.0) + self.time * 1.4;
            let lx =
                (lcx + (s1 * 18.0 + ang.cos() * (6.0 + self.analysis.bass * 7.0))).round() as i32;
            let ly =
                (lcy + (s2 * 18.0 + ang.sin() * (6.0 + self.analysis.mid * 7.0))).round() as i32;
            if i > 0 {
                self.curr_canvas
                    .line(lprev.0, lprev.1, lx, ly, accent, true);
            }
            lprev = (lx, ly);
        }

        // 4. Bottom 16-bar segmented LED spectrum readout with peak-hold pixels.
        let base_y = VIS_H as i32 - 3;
        for b in 0..16 {
            let bx = (b as i32) * 15 + 1;
            let level = (self.analysis.bands[b] * 24.0) as i32;
            let peak = (self.analysis.peaks[b] * 24.0) as i32;
            for seg in (0..level).step_by(2) {
                let c = if seg > 16 {
                    Color32::from_rgb(255, 96, 120)
                } else {
                    phosphor
                };
                self.curr_canvas.fill_rect(bx, base_y - seg, 13, 1, c);
            }
            if peak > 1 {
                self.curr_canvas
                    .fill_rect(bx, base_y - peak, 13, 1, phosphor_core);
            }
        }
    }

    /// Preset 7: Cover Vinyl — Rotating pixel-art 12" vinyl record tinted to the
    /// active track's cover colors, beat shockwave rings, and rising pixel embers.
    fn draw_cover_vinyl(&mut self, cover_colors: [[u8; 3]; 2]) {
        let bg_top = brighten(cover_colors[1], 0.28);
        let bg_bot = Color32::from_rgb(8, 8, 14);
        for y in 0..VIS_H {
            let f = y as f32 / VIS_H as f32;
            let row = y * VIS_W;
            for x in 0..VIS_W {
                self.curr_canvas.pixels[row + x] = bayer_pick(x, y, f, bg_top, bg_bot);
            }
        }

        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let accent = brighten(cover_colors[0], 1.55);
        let accent_hi = brighten(cover_colors[0], 2.0);

        // 1. Expanding beat shockwave rings behind the vinyl disc.
        for &pr in &self.pulse_rings {
            if pr >= 0.0 {
                let rad = 44.0 + pr * 76.0;
                let fade = (1.0 - pr * 0.85).clamp(0.0, 1.0);
                let c = Color32::from_rgb(
                    (f32::from(accent_hi.r()) * fade) as u8,
                    (f32::from(accent_hi.g()) * fade) as u8,
                    (f32::from(accent_hi.b()) * fade) as u8,
                );
                for step in 0..96 {
                    let a = step as f32 * (TAU / 96.0);
                    let px = (cx + a.cos() * rad).round() as i32;
                    let py = (cy + a.sin() * rad).round() as i32;
                    self.curr_canvas.add_px(px, py, c.r(), c.g(), c.b());
                }
            }
        }

        // 2. Floating pixel embers rising gently on treble.
        for i in 0..36u32 {
            let h = hash_u32(i * 211 + 53);
            let x0 = (h % VIS_W as u32) as f32;
            let speed = 10.0 + ((h >> 8) & 63) as f32 * 0.35;
            let y = VIS_H as f32 - ((self.time * speed + (h >> 16) as f32) % VIS_H as f32);
            let x = x0 + (self.time * 1.8 + i as f32).sin() * 4.0;
            let col = if i % 3 == 0 {
                Color32::WHITE
            } else {
                accent_hi
            };
            self.curr_canvas
                .put(x.round() as i32, y.round() as i32, col);
        }

        // 3. Crisp pixel-art rotating vinyl record with grooves, sheen & cover-colored label.
        let lut = sin_lut();
        let disc_r = 44.0 + self.analysis.bass * 2.5;
        let label_r = 16.0;
        let inv_label_r = 1.0 / label_r;
        let gloss_scale = (32.0 + self.analysis.treble * 28.0) * (1.0 / 0.24);
        let ri = disc_r.ceil() as i32;
        let y_min = (cy as i32 - ri).max(0) as usize;
        let y_max = (cy as i32 + ri).min(VIS_H as i32 - 1) as usize;
        let x_min = (cx as i32 - ri).max(0) as usize;
        let x_max = (cx as i32 + ri).min(VIS_W as i32 - 1) as usize;
        for py in y_min..=y_max {
            let row = py * VIS_W;
            for px in x_min..=x_max {
                let polar = self.polar_lut[row + px];
                let d = polar.r;
                if d > disc_r {
                    continue;
                }
                let ang = polar.angle;
                let col = if d < 2.4 {
                    // Center spindle hole.
                    Color32::from_rgb(16, 16, 22)
                } else if d < label_r {
                    // Rotating cover-tinted label with crisp marker stripe.
                    let rot_a = (ang - self.vinyl_angle).rem_euclid(TAU);
                    if rot_a < 0.28 || (rot_a - PI).abs() < 0.14 {
                        Color32::WHITE
                    } else {
                        bayer_pick(px, py, d * inv_label_r, accent_hi, accent)
                    }
                } else if d > disc_r - 1.5 {
                    accent
                } else {
                    // Concentric vinyl grooves + diagonal specular sheen.
                    let groove = ((d * 1.35) as i32 & 1) == 0;
                    let sheen = fast_sin_lut(lut, ang + 0.78).abs();
                    let base = if groove { 22.0 } else { 14.0 };
                    let gloss = if sheen < 0.24 {
                        (0.24 - sheen) * gloss_scale
                    } else {
                        0.0
                    };
                    let v = (base + gloss).min(110.0) as u8;
                    Color32::from_rgb(v, v, v.saturating_add(6))
                };
                self.curr_canvas.pixels[row + px] = col;
            }
        }
    }

    /// Preset 8: Cyber Rain — Neon digital rain columns with FFT-driven drop speed & ripples.
    fn draw_cyber_rain(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.decay_in_place(0.84);
        let accent = brighten(cover_colors[0], 1.25);
        let cols = 48usize;
        for c in 0..cols {
            let h = hash_u32(c as u32 * 313 + 17);
            let band = self.analysis.bands[c % 16];
            let speed = 22.0 + (h % 28) as f32 + band * 52.0 + self.analysis.beat * 20.0;
            let phase = (h >> 8) as f32 * 0.07;
            let head_y = ((self.time * speed + phase) % (VIS_H as f32 + 28.0)) as i32 - 14;
            let x = (c * 5 + 2) as i32;
            let tail_len = (10 + (band * 24.0) as i32).min(36);
            for k in 0..tail_len {
                let py = head_y - k * 2;
                if py < 0 || py >= VIS_H as i32 {
                    continue;
                }
                let fade = 1.0 - k as f32 / tail_len as f32;
                let col = if k == 0 {
                    Color32::from_rgb(230, 255, 240)
                } else {
                    lerp_color(Color32::from_rgb(0, 60, 28), accent, fade)
                };
                // Pixel glyph motif (2x1 or 3x1 changing periodically).
                let glyph = hash_u32((c as u32 * 91) ^ ((py as u32 / 2) * 37) ^ (self.time as u32));
                self.curr_canvas.put(x, py, col);
                if (glyph & 1) == 0 {
                    self.curr_canvas.put(x + 1, py, col);
                }
                if (glyph & 4) == 0 && k < 6 {
                    self.curr_canvas.put(x - 1, py, col);
                }
            }
            // Splash ripple at floor when drop hits bottom.
            if head_y >= VIS_H as i32 - 6 && head_y <= VIS_H as i32 + 6 {
                let rad = (head_y - (VIS_H as i32 - 6)).clamp(1, 8);
                let splash = lerp_color(accent, Color32::WHITE, 0.45);
                self.curr_canvas.put(x - rad, VIS_H as i32 - 3, splash);
                self.curr_canvas.put(x + rad, VIS_H as i32 - 3, splash);
            }
        }
        // Subtle glowing horizon floor bar.
        let floor_h = 3 + (self.analysis.bass * 4.0) as i32;
        for b in 0..16 {
            let bw = VIS_W as i32 / 16;
            let h = (self.analysis.bands[b] * 14.0) as i32 + floor_h;
            let col = lerp_color(
                Color32::from_rgb(0, 120, 70),
                accent,
                self.analysis.bands[b],
            );
            self.curr_canvas
                .fill_rect(b as i32 * bw + 1, VIS_H as i32 - h, bw - 2, h, col);
        }
    }

    /// Preset 9: Lava Lamp — 5 organic Bayer-dithered metaballs rising in warm fluid.
    fn draw_lava_lamp(&mut self, cover_colors: [[u8; 3]; 2]) {
        let t = self.time;
        let bass = self.analysis.bass;
        let beat = self.analysis.beat;
        let c_bg_top = Color32::from_rgb(18, 6, 32);
        let c_bg_bot = Color32::from_rgb(56, 12, 42);
        let c_wax_outer = brighten(cover_colors[0], 1.15);
        let c_wax_inner = Color32::from_rgb(255, 224, 110);

        let mut blobs = [(0.0_f32, 0.0_f32, 0.0_f32); 6];
        for (i, slot) in blobs.iter_mut().enumerate() {
            let fi = i as f32;
            let bx = VIS_W as f32 * (0.20 + 0.12 * fi)
                + (t * (0.55 + fi * 0.13) + fi * 1.9).sin() * 28.0;
            let by = VIS_H as f32 * 0.5 + (t * (0.42 + fi * 0.11) + fi * 2.3).cos() * 44.0;
            let br = 16.0
                + (i % 3) as f32 * 5.0
                + self.analysis.bands[i * 2] * 12.0
                + bass * 8.0
                + beat * 5.0;
            *slot = (bx, by, br * br);
        }

        let inv_h = 1.0 / VIS_H as f32;
        for y in 0..VIS_H {
            let fy = y as f32;
            let y_frac = fy * inv_h;
            let bg = bayer_pick(0, y, y_frac, c_bg_top, c_bg_bot);
            let mut blob_row = [(0.0_f32, 0.0_f32, 0.0_f32); 6];
            for i in 0..6 {
                let (bx, by, r2) = blobs[i];
                let dy = fy - by;
                blob_row[i] = (bx, dy * dy + 18.0, r2);
            }
            let row = y * VIS_W;
            for x in 0..VIS_W {
                let fx = x as f32;
                let mut field = 0.0_f32;
                for &(bx, dy2, r2) in &blob_row {
                    let dx = fx - bx;
                    field += r2 / (dx * dx + dy2);
                }
                let col = if field > 1.55 {
                    bayer_pick(x, y, (field - 1.55) * 0.9, c_wax_outer, c_wax_inner)
                } else if field > 0.95 {
                    bayer_pick(x, y, (field - 0.95) * (1.0 / 0.60), bg, c_wax_outer)
                } else {
                    bayer_pick(x, y, y_frac, c_bg_top, c_bg_bot)
                };
                self.curr_canvas.pixels[row + x] = col;
            }
        }
    }

    /// Preset 10: Black Hole — Relativistic accretion disk, gravitational lensing ring, orbiting stars.
    fn draw_black_hole(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.clear(Color32::from_rgb(5, 4, 12));
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let eh_r = 16.0 + self.analysis.bass * 6.0 + self.analysis.beat * 4.0;
        let hot = Color32::from_rgb(255, 240, 190);
        let mid_c = Color32::from_rgb(255, 118, 36);
        let cool = brighten(cover_colors[0], 1.1);

        let lut = sin_lut();

        // Background lensed stars.
        let star_v = (140.0 + self.analysis.treble * 115.0).min(255.0) as u8;
        let star_col = Color32::from_rgb(star_v, star_v, 255);
        for i in 0..70u32 {
            let h = hash_u32(i * 157 + 9);
            let ang =
                (h & 1023) as f32 * (TAU / 1024.0) + self.time * (0.04 + (h % 5) as f32 * 0.015);
            let rad = 32.0 + ((h >> 10) % 95) as f32;
            let sx = (cx + fast_cos_lut(lut, ang) * rad * 1.35) as i32;
            let sy = (cy + fast_sin_lut(lut, ang) * rad * 0.85) as i32;
            self.curr_canvas.put(sx, sy, star_col);
        }

        // Photon ring + warped vertical halo (gravitational lensing).
        let eh_r2 = eh_r * eh_r;
        let ring_w = 3.5 + self.analysis.beat * 2.0;
        let inv_ring_w = 1.0 / ring_w;
        let ring_outer = eh_r + ring_w;
        let ring_outer2 = ring_outer * ring_outer;
        let disk_min = eh_r * 1.05;
        let disk_min2 = disk_min * disk_min;
        let disk_max = 84.0 + self.analysis.bass * 18.0;
        let disk_max2 = disk_max * disk_max;
        let spin_t = self.time * (2.0 + self.analysis.mid * 2.5);

        for y in 0..VIS_H {
            let dy = y as f32 - cy;
            let dy2 = dy * dy;
            let dy_disk = dy * 3.4;
            let row = y * VIS_W;
            for x in 0..VIS_W {
                let dx = x as f32 - cx;
                let dist2 = dx * dx + dy2;
                if dist2 < eh_r2 {
                    self.curr_canvas.pixels[row + x] = Color32::BLACK;
                    continue;
                }
                if dist2 < ring_outer2 {
                    let dist = self.polar_lut[row + x].r;
                    let diff = (dist - eh_r).abs();
                    if diff < ring_w {
                        let t = 1.0 - diff * inv_ring_w;
                        self.curr_canvas.pixels[row + x] = bayer_pick(x, y, t, mid_c, hot);
                        continue;
                    }
                }
                // Thin tilted equatorial accretion disk (early-out via squared distance).
                let disk_y = dy_disk - dx * 0.35;
                let disk_r2 = dx * dx + disk_y * disk_y;
                if disk_r2 > disk_min2 && disk_r2 < disk_max2 {
                    let dist = self.polar_lut[row + x].r;
                    let disk_r = disk_r2.sqrt();
                    let disk_ang = disk_y.atan2(dx) + spin_t;
                    let doppler = 0.65 + 0.35 * (dx / (dist + 8.0));
                    let swirl = 0.5 + 0.5 * fast_sin_lut(lut, disk_ang * 3.0 - disk_r * 0.16);
                    let band_i = ((disk_r - eh_r) * 0.25) as usize & 15;
                    let energy =
                        ((1.0 - (disk_r - eh_r) * (1.0 / 86.0)) * (0.55 + swirl * 0.45) * doppler
                            + self.analysis.bands[band_i] * 0.35)
                            .clamp(0.0, 1.0);
                    if energy > 0.16 {
                        let c = if energy > 0.68 {
                            bayer_pick(x, y, (energy - 0.68) * (1.0 / 0.32), mid_c, hot)
                        } else {
                            bayer_pick(x, y, energy * (1.0 / 0.68), cool, mid_c)
                        };
                        self.curr_canvas.pixels[row + x] = c;
                    }
                }
            }
        }
        // Beat gravitational shockwave ring.
        for &pr in &self.pulse_rings {
            if pr >= 0.0 {
                let rad = eh_r + pr * 78.0;
                for s in 0..64 {
                    let a = s as f32 * (TAU / 64.0);
                    let px = (cx + fast_cos_lut(lut, a) * rad) as i32;
                    let py = (cy + fast_sin_lut(lut, a) * rad) as i32;
                    self.curr_canvas.add_px(px, py, 90, 50, 110);
                }
            }
        }
    }

    /// Preset 11: Plasma Vortex — True MilkDrop swirl-zoom feedback fed by dual spiral emitters.
    fn draw_plasma_vortex(&mut self, cover_colors: [[u8; 3]; 2]) {
        let zoom = 1.035 + self.analysis.bass * 0.05 + self.analysis.beat * 0.04;
        let rot = 0.045 + self.analysis.mid * 0.06 - self.analysis.treble * 0.025;
        self.curr_canvas
            .decay_and_swirl(&mut self.zoom_scratch, 0.89, zoom, rot);

        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let c1 = brighten(cover_colors[0], 1.35);
        let c2 = hsv_to_rgb((self.time * 0.12) % 1.0, 0.9, 1.0);

        let lut = sin_lut();
        for arm in 0..4 {
            let base_a = self.time * 2.2 + arm as f32 * (TAU / 4.0);
            let col = if arm % 2 == 0 { c1 } else { c2 };
            let mut prev: Option<(i32, i32)> = None;
            for step in 0..24 {
                let f = step as f32 * (1.0 / 24.0);
                let w = self.analysis.wave[(step * 2 + arm * 8) & 63];
                let r = 8.0 + f * (50.0 + self.analysis.bass * 18.0) + w * 14.0;
                let a = base_a + f * 3.4;
                let px = (cx + fast_cos_lut(lut, a) * r) as i32;
                let py = (cy + fast_sin_lut(lut, a) * r * 0.82) as i32;
                if let Some((ox, oy)) = prev {
                    self.curr_canvas.line(ox, oy, px, py, col, true);
                }
                prev = Some((px, py));
            }
        }
    }

    /// Preset 12: Neon Torii — Crimson/cyan Japanese torii gate, giant beat moon, water reflection & sakura.
    fn draw_neon_torii(&mut self, cover_colors: [[u8; 3]; 2]) {
        let water_y = 92usize;
        let sky_top = Color32::from_rgb(10, 8, 26);
        let sky_bot = Color32::from_rgb(54, 14, 48);
        for y in 0..water_y {
            let t = y as f32 / water_y as f32;
            let row = y * VIS_W;
            for x in 0..VIS_W {
                self.curr_canvas.pixels[row + x] = bayer_pick(x, y, t, sky_top, sky_bot);
            }
        }
        // Giant pulsing moon behind torii.
        let mx = 120i32;
        let my = 46i32;
        let mr = 24.0 + self.analysis.bass * 7.0 + self.analysis.beat * 5.0;
        let moon_c = lerp_color(
            Color32::from_rgb(255, 72, 108),
            brighten(cover_colors[0], 1.3),
            0.35,
        );
        for py in (my - 36).max(0)..(my + 36).min(water_y as i32) {
            for px in (mx - 36).max(0)..(mx + 36).min(VIS_W as i32) {
                let d = ((px - mx) as f32).hypot((py - my) as f32);
                if d < mr {
                    let shade = 1.0 - (d / mr).powf(2.0);
                    self.curr_canvas.put(
                        px,
                        py,
                        bayer_pick(
                            px as usize,
                            py as usize,
                            shade,
                            moon_c,
                            Color32::from_rgb(255, 224, 210),
                        ),
                    );
                }
            }
        }
        // Iconic Torii gate silhouette with neon crimson trim.
        let gate = Color32::from_rgb(22, 10, 22);
        let neon = Color32::from_rgb(255, 42, 92);
        let cyan = Color32::from_rgb(48, 240, 255);
        self.curr_canvas.fill_rect(76, 36, 88, 6, gate);
        self.curr_canvas.fill_rect(74, 34, 92, 3, neon);
        self.curr_canvas.fill_rect(84, 48, 72, 4, gate);
        self.curr_canvas.fill_rect(84, 48, 72, 1, cyan);
        self.curr_canvas.fill_rect(92, 40, 8, 52, gate);
        self.curr_canvas.fill_rect(140, 40, 8, 52, gate);
        self.curr_canvas.fill_rect(117, 40, 6, 10, neon);
        // Rippled water reflection below water_y.
        for y in water_y..VIS_H {
            let dy = (y - water_y) as f32;
            let src_y =
                (water_y as i32 - 1 - (dy * 1.1) as i32).clamp(0, water_y as i32 - 1) as usize;
            let ripple =
                ((dy * 0.55 - self.time * 4.2).sin() * (2.0 + self.analysis.bass * 4.0)) as i32;
            let row = y * VIS_W;
            let src_row = src_y * VIS_W;
            for x in 0..VIS_W {
                let sx = (x as i32 + ripple).clamp(0, VIS_W as i32 - 1) as usize;
                let s = self.curr_canvas.pixels[src_row + sx];
                self.curr_canvas.pixels[row + x] =
                    Color32::from_rgb(s.r() / 2, s.g() / 2, (s.b() / 2).saturating_add(16));
            }
        }
        // Falling sakura petals carried by treble breeze.
        for i in 0..32u32 {
            let h = hash_u32(i * 211 + 5);
            let px = ((h % VIS_W as u32) as f32
                + self.time * (18.0 + self.analysis.treble * 24.0)
                + (self.time * 2.0 + i as f32).sin() * 8.0) as i32
                % VIS_W as i32;
            let py = (((h >> 9) % VIS_H as u32) as f32 + self.time * (12.0 + (h % 7) as f32))
                as i32
                % VIS_H as i32;
            let c = if i % 3 == 0 {
                Color32::from_rgb(255, 190, 220)
            } else {
                Color32::from_rgb(255, 120, 175)
            };
            self.curr_canvas.put(px, py, c);
            self.curr_canvas.put(px + 1, py, c);
        }
    }

    /// Preset 13: DNA Helix — Rotating 3D double helix with FFT base-pair rungs.
    fn draw_dna_helix(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.clear(Color32::from_rgb(6, 10, 22));
        let c_a = Color32::from_rgb(56, 232, 255);
        let c_b = brighten(cover_colors[0], 1.3);
        let cy = VIS_H as f32 * 0.5;
        let twist_speed = self.time * (2.2 + self.analysis.mid * 1.8);
        let amp = 32.0 + self.analysis.bass * 16.0 + self.analysis.beat * 8.0;

        let mut prev_a: Option<(i32, i32)> = None;
        let mut prev_b: Option<(i32, i32)> = None;
        for i in 0..37 {
            let x = -4 + i as i32 * 7;
            let ph = i as f32 * 0.34 - twist_speed;
            let s = ph.sin();
            let c = ph.cos();
            let band = self.analysis.bands[i % 16];
            let ya = (cy + s * (amp + band * 12.0)) as i32;
            let yb = (cy - s * (amp + band * 12.0)) as i32;

            // Base-pair rung connecting strand A and strand B.
            let rung_col = lerp_color(
                Color32::from_rgb(40, 70, 120),
                Color32::WHITE,
                (band * 0.7 + self.analysis.beat * 0.5).clamp(0.0, 1.0),
            );
            if c.abs() > 0.15 {
                self.curr_canvas.line(x, ya, x, yb, rung_col, false);
            }
            if let Some((ox, oy)) = prev_a {
                self.curr_canvas.line(ox, oy, x, ya, c_a, true);
            }
            if let Some((ox, oy)) = prev_b {
                self.curr_canvas.line(ox, oy, x, yb, c_b, true);
            }
            // Glowing nucleotide nodes sized by depth (cos).
            let r_a = if c > 0.0 { 2 } else { 1 };
            let r_b = if c < 0.0 { 2 } else { 1 };
            self.curr_canvas
                .fill_rect(x - r_a, ya - r_a, r_a * 2 + 1, r_a * 2 + 1, c_a);
            self.curr_canvas
                .fill_rect(x - r_b, yb - r_b, r_b * 2 + 1, r_b * 2 + 1, c_b);
            prev_a = Some((x, ya));
            prev_b = Some((x, yb));
        }
    }

    /// Preset 14: Storm Front — Jagged lightning bolts, storm clouds, and rain over dark sea.
    fn draw_storm_front(&mut self) {
        let flash = (self.analysis.beat * 0.85 + self.analysis.bass * 0.35).clamp(0.0, 1.0);
        let sky_top = lerp_color(
            Color32::from_rgb(8, 10, 22),
            Color32::from_rgb(90, 110, 175),
            flash * 0.7,
        );
        let sky_bot = lerp_color(
            Color32::from_rgb(20, 26, 46),
            Color32::from_rgb(130, 150, 210),
            flash * 0.5,
        );
        let sea_y = 104usize;
        for y in 0..sea_y {
            let t = y as f32 / sea_y as f32;
            let row = y * VIS_W;
            for x in 0..VIS_W {
                self.curr_canvas.pixels[row + x] = bayer_pick(x, y, t, sky_top, sky_bot);
            }
        }
        // Dark churning storm cloud deck at top.
        for x in 0..VIS_W {
            let cloud_h = 22.0
                + ((x as f32 * 0.06 + self.time * 0.5).sin() * 7.0)
                + ((x as f32 * 0.14 - self.time * 0.8).cos() * 4.0);
            for y in 0..(cloud_h as usize).min(sea_y) {
                self.curr_canvas.pixels[y * VIS_W + x] = Color32::from_rgb(14, 16, 28);
            }
        }
        // Lightning bolt(s) striking from clouds to sea.
        let bolt_count = if self.analysis.beat > 0.35 { 2 } else { 1 };
        let seed_frame = (self.time * 12.0) as u32;
        for b in 0..bolt_count {
            let mut bx = 48 + (hash_u32(seed_frame * 37 + b * 97) % 144) as i32;
            let mut by = 18i32;
            let bolt_c = if b == 0 {
                Color32::from_rgb(225, 242, 255)
            } else {
                Color32::from_rgb(145, 200, 255)
            };
            for seg in 0..10 {
                let jitter = ((hash_u32(seed_frame * 131 + seg * 19 + b * 53) % 21) as i32) - 10;
                let nx = (bx + jitter).clamp(8, VIS_W as i32 - 8);
                let ny = (by + 9).min(sea_y as i32);
                self.curr_canvas.line(bx, by, nx, ny, bolt_c, true);
                if seg == 3 || seg == 6 {
                    self.curr_canvas.line(
                        nx,
                        ny,
                        nx + jitter * 2,
                        (ny + 14).min(sea_y as i32),
                        Color32::from_rgb(110, 165, 240),
                        true,
                    );
                }
                bx = nx;
                by = ny;
            }
        }
        // Slanted pixel rain streaks.
        for i in 0..64u32 {
            let h = hash_u32(i * 73 + 3);
            let rx =
                ((h % VIS_W as u32) as i32 - (self.time * 90.0) as i32).rem_euclid(VIS_W as i32);
            let ry = (((h >> 9) % sea_y as u32) as i32 + (self.time * 180.0) as i32)
                .rem_euclid(sea_y as i32);
            self.curr_canvas.line(
                rx,
                ry,
                rx - 2,
                ry + 5,
                Color32::from_rgb(70, 95, 130),
                false,
            );
        }
        // Dark sea with spectrum waves.
        for x in 0..VIS_W {
            let band = self.analysis.bands[(x * 16) / VIS_W];
            let wy = sea_y as i32
                - (band * 10.0) as i32
                - ((x as f32 * 0.12 + self.time * 4.0).sin() * 2.5) as i32;
            for y in wy.max(0) as usize..VIS_H {
                let c = if y == wy.max(0) as usize {
                    Color32::from_rgb(120, 165, 220)
                } else {
                    Color32::from_rgb(8, 14, 28)
                };
                self.curr_canvas.pixels[y * VIS_W + x] = c;
            }
        }
    }

    /// Preset 15: Julia Fractal — Animated escape-time Julia set dancing to bass & mid.
    fn draw_julia_fractal(&mut self, cover_colors: [[u8; 3]; 2]) {
        let t = self.time * 0.55;
        let cr = -0.74 + 0.16 * fast_cos(t) + self.analysis.bass * 0.08;
        let ci = 0.18 + 0.16 * fast_sin(t * 1.3) + self.analysis.mid * 0.07;
        let zoom = 1.35 + self.analysis.beat * 0.18;
        let accent = brighten(cover_colors[0], 1.2);
        const MAX_ITER: usize = 18;
        let interior = Color32::from_rgb(6, 4, 14);

        // Precompute 20-entry iteration palette once per frame (zero per-pixel hsv_to_rgb).
        let mut pal_c = [interior; 20];
        let mut pal_mix = [interior; 20];
        let mut pal_f = [0.0_f32; 20];
        let hue_base = self.time * 0.08 + self.analysis.treble * 0.15;
        for it in 0..MAX_ITER {
            let f = it as f32 / MAX_ITER as f32;
            let hue = (f * 0.85 + hue_base) % 1.0;
            let c = hsv_to_rgb(hue, 0.88, (0.35 + f * 0.75).min(1.0));
            pal_c[it] = c;
            pal_mix[it] = lerp_color(c, accent, 0.25);
            pal_f[it] = f;
        }

        let scale_x = 3.7 / (VIS_W as f32 * zoom);
        let scale_y = 2.1 / (VIS_H as f32 * zoom);
        let half_w_f = VIS_W as f32 * 0.5;
        let half_h_f = VIS_H as f32 * 0.5;

        // Exploit exact 180-degree central symmetry f(-z) = f(z): compute top half + half middle row.
        let half_h = VIS_H / 2;
        for y in 0..=half_h {
            let zy0 = (y as f32 + 0.5 - half_h_f) * scale_y;
            let my = VIS_H - 1 - y;
            let row = y * VIS_W;
            let mrow = my * VIS_W;
            let x_end = if y == my { VIS_W / 2 } else { VIS_W };
            for x in 0..x_end {
                let zx0 = (x as f32 + 0.5 - half_w_f) * scale_x;
                let mut zx = zx0;
                let mut zy = zy0;
                let mut it = 0usize;
                while it < MAX_ITER {
                    let x2 = zx * zx;
                    let y2 = zy * zy;
                    if x2 + y2 > 4.0 {
                        break;
                    }
                    zy = 2.0 * zx * zy + ci;
                    zx = x2 - y2 + cr;
                    it += 1;
                }
                let mx = VIS_W - 1 - x;
                if it == MAX_ITER {
                    self.curr_canvas.pixels[row + x] = interior;
                    self.curr_canvas.pixels[mrow + mx] = interior;
                } else {
                    let f = pal_f[it];
                    let a = pal_mix[it];
                    let b = pal_c[it];
                    self.curr_canvas.pixels[row + x] = bayer_pick(x, y, f, a, b);
                    self.curr_canvas.pixels[mrow + mx] = bayer_pick(mx, my, f, a, b);
                }
            }
        }
    }

    /// Preset 16: Cassette Deck — Retro pixel audio cassette with spinning reels & dual VU meters.
    fn draw_cassette_deck(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.clear(Color32::from_rgb(14, 12, 20));
        let accent = brighten(cover_colors[0], 1.2);
        // Cassette shell body.
        self.curr_canvas
            .fill_rect(28, 18, 184, 98, Color32::from_rgb(36, 38, 48));
        self.curr_canvas
            .fill_rect(32, 22, 176, 90, Color32::from_rgb(24, 26, 34));
        // Colored label strip.
        self.curr_canvas.fill_rect(38, 26, 164, 18, accent);
        self.curr_canvas
            .fill_rect(38, 44, 164, 4, Color32::from_rgb(240, 235, 220));
        // Tape window.
        self.curr_canvas
            .fill_rect(54, 52, 132, 34, Color32::from_rgb(12, 14, 18));

        // Two spinning tape reels (left & right).
        let reel_ang = self.time * (3.0 + self.analysis.bass * 4.5 + self.analysis.beat * 3.0);
        for &rx in &[84i32, 156i32] {
            let ry = 69i32;
            for py in (ry - 13)..=(ry + 13) {
                for px in (rx - 13)..=(rx + 13) {
                    let d = ((px - rx) as f32).hypot((py - ry) as f32);
                    if d < 12.5 && d > 5.5 {
                        self.curr_canvas.put(px, py, Color32::from_rgb(72, 54, 42));
                    } else if d <= 5.5 && d > 2.2 {
                        self.curr_canvas
                            .put(px, py, Color32::from_rgb(220, 220, 230));
                    }
                }
            }
            for spoke in 0..3 {
                let a = reel_ang + spoke as f32 * (TAU / 3.0);
                self.curr_canvas.line(
                    rx,
                    ry,
                    rx + (a.cos() * 11.0) as i32,
                    ry + (a.sin() * 11.0) as i32,
                    Color32::WHITE,
                    false,
                );
            }
        }
        // Live stereo waveform between the two reels.
        let mut prev: Option<(i32, i32)> = None;
        for i in 0..32 {
            let wx = 100 + (i as i32 * 40) / 31;
            let wy = 69 + (self.analysis.wave[i * 2] * 14.0) as i32;
            if let Some((ox, oy)) = prev {
                self.curr_canvas
                    .line(ox, oy, wx, wy, Color32::from_rgb(90, 255, 165), true);
            }
            prev = Some((wx, wy));
        }
        // Dual LED VU-meter bars at bottom of deck.
        let vu_l =
            ((self.analysis.bass * 0.7 + self.analysis.mid * 0.5) * 16.0).clamp(0.0, 16.0) as i32;
        let vu_r = ((self.analysis.treble * 0.6 + self.analysis.energy * 0.8) * 16.0)
            .clamp(0.0, 16.0) as i32;
        for seg in 0..16 {
            let col = if seg >= 13 {
                Color32::from_rgb(255, 58, 58)
            } else if seg >= 9 {
                Color32::from_rgb(255, 208, 48)
            } else {
                Color32::from_rgb(48, 235, 125)
            };
            let off = Color32::from_rgb(36, 38, 44);
            self.curr_canvas
                .fill_rect(42 + seg * 10, 94, 8, 5, if seg < vu_l { col } else { off });
            self.curr_canvas.fill_rect(
                42 + seg * 10,
                102,
                8,
                5,
                if seg < vu_r { col } else { off },
            );
        }
    }

    /// Preset 17: Pulsar Star — Spinning neutron star with twin lighthouse beams & dipole field arcs.
    fn draw_pulsar_star(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.decay_in_place(0.82);
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let spin = self.time * (2.6 + self.analysis.bass * 2.2);
        let beam_c = lerp_color(
            Color32::from_rgb(80, 220, 255),
            brighten(cover_colors[0], 1.3),
            0.35,
        );

        // Twin relativistic lighthouse beams.
        let spread = 0.14 + self.analysis.beat * 0.16;
        for dir in [-1.0_f32, 1.0_f32] {
            let base = spin + if dir > 0.0 { 0.0 } else { PI };
            for ray in -4..=4 {
                let a = base + ray as f32 * (spread * 0.25);
                let len = 180.0;
                let ex = (cx + a.cos() * len) as i32;
                let ey = (cy + a.sin() * len) as i32;
                let c = if ray == 0 { Color32::WHITE } else { beam_c };
                self.curr_canvas.line(cx as i32, cy as i32, ex, ey, c, true);
            }
        }
        // Magnetic dipole field loops.
        for side in [-1.0_f32, 1.0_f32] {
            for loop_i in 1..=3 {
                let rad = 14.0 * loop_i as f32 + self.analysis.mid * 10.0;
                let mut prev: Option<(i32, i32)> = None;
                for s in 0..24 {
                    let a = s as f32 / 23.0 * TAU;
                    let lx = a.cos() * rad * 0.8 + side * rad * 0.7;
                    let ly = a.sin() * rad;
                    let (sr, cr) = (spin + 0.5).sin_cos();
                    let px = (cx + lx * cr - ly * sr) as i32;
                    let py = (cy + lx * sr + ly * cr) as i32;
                    if let Some((ox, oy)) = prev {
                        self.curr_canvas
                            .line(ox, oy, px, py, Color32::from_rgb(95, 70, 180), true);
                    }
                    prev = Some((px, py));
                }
            }
        }
        // Blazing neutron core.
        let core_r = 7.0 + self.analysis.beat * 5.0;
        for py in (cy as i32 - 14)..=(cy as i32 + 14) {
            for px in (cx as i32 - 14)..=(cx as i32 + 14) {
                let d = ((px as f32 - cx).hypot(py as f32 - cy)) / core_r;
                if d < 1.0 {
                    self.curr_canvas
                        .put(px, py, lerp_color(Color32::WHITE, beam_c, d));
                }
            }
        }
    }

    /// Preset 18: Magma Rift — Cracked obsidian plates over incandescent flowing lava.
    fn draw_magma_rift(&mut self) {
        let t = self.time;
        let heat_boost = self.analysis.bass * 0.55 + self.analysis.beat * 0.45;
        let threshold = 0.28 + heat_boost * 0.26;
        let inv_threshold = 1.0 / threshold;
        let rock = Color32::from_rgb(16, 12, 16);
        let red = Color32::from_rgb(190, 28, 12);
        let orange = Color32::from_rgb(255, 132, 24);
        let gold = Color32::from_rgb(255, 244, 175);
        let lut = sin_lut();

        let t1 = t * 0.35;
        let t2 = t * 0.25;
        let mut cos_fx = [0.0_f32; VIS_W];
        for (x, slot) in cos_fx.iter_mut().enumerate() {
            *slot = fast_cos_lut(lut, x as f32 * (0.045 * 1.3));
        }

        for y in 0..VIS_H {
            let fy = y as f32 * 0.055;
            let base_v1 = t1 + fast_sin_lut(lut, fy * 1.4);
            let base_v2 = fy - t2;
            let row = y * VIS_W;
            for (x, &cos_fx_x) in cos_fx.iter().enumerate() {
                let fx = x as f32 * 0.045;
                let v1 = fast_sin_lut(lut, fx + base_v1);
                let v2 = fast_cos_lut(lut, base_v2 + cos_fx_x);
                let crack = (v1 + v2).abs();
                let col = if crack < threshold {
                    let glow = (1.0 - crack * inv_threshold).clamp(0.0, 1.0);
                    if glow > 0.72 {
                        bayer_pick(x, y, (glow - 0.72) * (1.0 / 0.28), orange, gold)
                    } else if glow > 0.35 {
                        bayer_pick(x, y, (glow - 0.35) * (1.0 / 0.37), red, orange)
                    } else {
                        bayer_pick(x, y, glow * (1.0 / 0.35), rock, red)
                    }
                } else {
                    rock
                };
                self.curr_canvas.pixels[row + x] = col;
            }
        }
        // Rising glowing embers.
        for i in 0..28u32 {
            let h = hash_u32(i * 193 + 11);
            let ex =
                ((h % VIS_W as u32) as f32 + fast_sin_lut(lut, t * 2.5 + i as f32) * 6.0) as i32;
            let ey = (VIS_H as i32 - 1)
                - (((h >> 9) % VIS_H as u32) as i32
                    + (t * (28.0 + self.analysis.treble * 36.0)) as i32)
                    % VIS_H as i32;
            self.curr_canvas.add_px(ex, ey, 255, 180, 60);
        }
    }

    /// Preset 19: Abyssal Jelly — Bioluminescent deep-sea jellyfish pulsing on bass with waveform tentacles.
    fn draw_abyssal_jelly(&mut self, cover_colors: [[u8; 3]; 2]) {
        let top = Color32::from_rgb(3, 8, 24);
        let bot = Color32::from_rgb(6, 26, 52);
        for y in 0..VIS_H {
            let row = y * VIS_W;
            let t = y as f32 / VIS_H as f32;
            for x in 0..VIS_W {
                self.curr_canvas.pixels[row + x] = bayer_pick(x, y, t, top, bot);
            }
        }
        let cx = VIS_W as f32 * 0.5 + (self.time * 0.7).sin() * 24.0;
        let cy = 48.0 + (self.time * 1.3).sin() * 8.0 - self.analysis.beat * 10.0;
        let bell_w = 26.0 + self.analysis.bass * 12.0;
        let bell_h = 18.0 - self.analysis.bass * 4.0 + self.analysis.beat * 4.0;
        let glow_c = lerp_color(
            Color32::from_rgb(64, 240, 255),
            brighten(cover_colors[0], 1.35),
            0.45,
        );
        let core_c = Color32::from_rgb(230, 255, 255);

        // 8 sinuous waveform-modulated tentacles.
        for t_i in 0..8 {
            let tx0 = cx + (t_i as f32 - 3.5) * (bell_w * 0.22);
            let mut prev = (tx0 as i32, (cy + 4.0) as i32);
            for seg in 1..20 {
                let f = seg as f32 / 19.0;
                let w = self.analysis.wave[(seg * 3 + t_i * 5) % 64];
                let nx = tx0
                    + (self.time * 3.2 - f * 4.5 + t_i as f32 * 0.7).sin() * (6.0 + f * 10.0)
                    + w * 8.0;
                let ny = cy + 4.0 + f * 68.0;
                let c = lerp_color(glow_c, Color32::from_rgb(120, 40, 220), f);
                self.curr_canvas
                    .line(prev.0, prev.1, nx as i32, ny as i32, c, true);
                prev = (nx as i32, ny as i32);
            }
        }
        // Translucent glowing bell dome.
        for py in (cy as i32 - 28).max(0)..=(cy as i32 + 6).min(VIS_H as i32 - 1) {
            for px in (cx as i32 - 42).max(0)..=(cx as i32 + 42).min(VIS_W as i32 - 1) {
                let nx = (px as f32 - cx) / bell_w.max(8.0);
                let ny = (py as f32 - cy) / bell_h.max(8.0);
                let d = nx * nx + ny * ny;
                if d < 1.0 && ny <= 0.25 {
                    let shade = (1.0 - d).sqrt();
                    let col = bayer_pick(px as usize, py as usize, shade, glow_c, core_c);
                    self.curr_canvas.blend_px(px, py, col, 0.78);
                }
            }
        }
        // Rising bioluminescent bubbles.
        for i in 0..24u32 {
            let h = hash_u32(i * 107 + 19);
            let bx = (h % VIS_W as u32) as i32;
            let by = (VIS_H as i32 - 1)
                - (((h >> 8) % VIS_H as u32) as i32
                    + (self.time * (16.0 + (h % 14) as f32)) as i32)
                    % VIS_H as i32;
            self.curr_canvas.add_px(bx, by, 60, 175, 220);
        }
    }

    /// Preset 20: Wireframe Terrain — 3D flying radar mountain landscape lifted by the 16-band FFT.
    fn draw_wireframe_terrain(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.clear(Color32::from_rgb(6, 8, 18));
        let line_c = lerp_color(
            Color32::from_rgb(48, 255, 195),
            brighten(cover_colors[0], 1.25),
            0.35,
        );
        let hi_c = Color32::from_rgb(255, 92, 195);
        let rows = 14usize;
        let cols = 16usize;

        for r in (0..rows).rev() {
            let z = (r as f32 + 1.0 - self.grid_scroll).max(0.35);
            let inv_z = 1.0 / (z * 0.42 + 0.55);
            let base_y = 26.0 + inv_z * 96.0;
            let row_col = lerp_color(
                Color32::from_rgb(24, 52, 84),
                line_c,
                (inv_z * 0.9).clamp(0.0, 1.0),
            );
            let mut prev: Option<(i32, i32)> = None;
            for c in 0..cols {
                let nx = (c as f32 / (cols - 1) as f32 - 0.5) * 2.8;
                let sx = (VIS_W as f32 * 0.5 + nx * inv_z * 215.0) as i32;
                let ridge = (nx * 4.0).abs().min(1.0);
                let band = self.analysis.bands[(c + r) % 16];
                let h = (band * 36.0 * (0.4 + ridge * 0.8)
                    + (c as f32 * 0.8 + r as f32 * 0.5 - self.time * 2.0)
                        .sin()
                        .abs()
                        * 8.0)
                    * inv_z;
                let sy = (base_y - h).clamp(6.0, VIS_H as f32 - 2.0) as i32;
                if let Some((ox, oy)) = prev {
                    let seg_c = if band > 0.55 { hi_c } else { row_col };
                    self.curr_canvas.line(ox, oy, sx, sy, seg_c, true);
                }
                prev = Some((sx, sy));
            }
        }
    }

    /// Preset 21: Hex Hive — Crisp pixel honeycomb lighting up with beat shockwaves.
    fn draw_hex_hive(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.clear(Color32::from_rgb(8, 10, 18));
        let accent = brighten(cover_colors[0], 1.3);
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let hex_w = 18i32;
        let hex_h = 15i32;

        for row in 0..11 {
            for col_i in 0..16 {
                let hx = col_i * hex_w + if row % 2 == 1 { hex_w / 2 } else { 0 } - 6;
                let hy = row * hex_h + 6;
                let dist = ((hx as f32 - cx).hypot(hy as f32 - cy)) / 115.0;
                let wave = 0.5 + 0.5 * (dist * 10.0 - self.time * 4.5).sin();
                let band = self.analysis.bands[((dist * 15.0) as usize).min(15)];
                let pulse = (band * 0.85 + wave * 0.3 + self.analysis.beat * (1.0 - dist).max(0.0))
                    .clamp(0.0, 1.0);
                let border = lerp_color(Color32::from_rgb(24, 34, 58), accent, pulse);
                let fill = lerp_color(
                    Color32::from_rgb(10, 14, 24),
                    Color32::from_rgb(240, 250, 255),
                    (pulse - 0.55).max(0.0) * 1.4,
                );
                // Draw crisp pixel hexagon cell.
                self.curr_canvas.fill_rect(hx - 4, hy - 4, 9, 9, fill);
                let pts = [
                    (hx, hy - 7),
                    (hx + 7, hy - 3),
                    (hx + 7, hy + 3),
                    (hx, hy + 7),
                    (hx - 7, hy + 3),
                    (hx - 7, hy - 3),
                ];
                for k in 0..6 {
                    let (x0, y0) = pts[k];
                    let (x1, y1) = pts[(k + 1) % 6];
                    self.curr_canvas.line(x0, y0, x1, y1, border, false);
                }
            }
        }
    }

    /// Preset 22: Starfield Warp — 3D hyperspace starfield stretching into warp lasers on bass.
    fn draw_starfield_warp(&mut self, cover_colors: [[u8; 3]; 2]) {
        let zoom = 1.04 + self.analysis.bass * 0.08 + self.analysis.beat * 0.06;
        self.curr_canvas
            .decay_and_zoom(&mut self.zoom_scratch, 0.84, zoom);
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let accent = brighten(cover_colors[0], 1.35);
        let speed = 0.45 + self.analysis.bass * 1.2 + self.analysis.beat * 0.9;

        for i in 0..96u32 {
            let h = hash_u32(i * 409 + 23);
            let sx = ((h & 511) as f32 / 511.0 - 0.5) * 2.2;
            let sy = (((h >> 9) & 511) as f32 / 511.0 - 0.5) * 1.6;
            let z = 1.0 - ((self.time * speed + ((h >> 18) as f32 / 1024.0)) % 0.98);
            let px = (cx + (sx / z) * 60.0) as i32;
            let py = (cy + (sy / z) * 60.0) as i32;
            let z_prev = (z + 0.08 + self.analysis.bass * 0.08).min(1.0);
            let ox = (cx + (sx / z_prev) * 60.0) as i32;
            let oy = (cy + (sy / z_prev) * 60.0) as i32;
            let col = if i % 4 == 0 {
                accent
            } else if i % 3 == 0 {
                Color32::from_rgb(130, 210, 255)
            } else {
                Color32::WHITE
            };
            self.curr_canvas.line(ox, oy, px, py, col, true);
        }
    }

    /// Preset 23: Inferno Spectrum — Classic demoscene pixel fire driven by 16-band FFT embers.
    fn draw_inferno_spectrum(&mut self) {
        if self.fire_heat.len() != VIS_W * VIS_H {
            self.fire_heat.resize(VIS_W * VIS_H, 0);
        }
        // Seed bottom ember row from 16-band FFT + beat bursts.
        let base_row = (VIS_H - 1) * VIS_W;
        let tick = (self.time * 60.0) as u32;
        for x in 0..VIS_W {
            let band = self.analysis.bands[(x * 16) / VIS_W];
            let jitter = (hash_u32(tick * 97 + x as u32 * 13) & 63) as f32;
            let heat =
                (90.0 + band * 165.0 + self.analysis.beat * 65.0 + jitter).clamp(0.0, 255.0) as u8;
            self.fire_heat[base_row + x] = heat;
        }
        // Propagate fire upward with wind turbulence & cooling.
        let pal = fire_palette();
        for y in 0..(VIS_H - 1) {
            let row = y * VIS_W;
            let below = (y + 1) * VIS_W;
            for x in 0..VIS_W {
                let h = hash_u32(tick.wrapping_mul(31) ^ (y as u32 * 197) ^ (x as u32 * 73));
                let drift = ((h & 3) as i32) - 1;
                let sx = (x as i32 + drift).clamp(0, VIS_W as i32 - 1) as usize;
                let cool = (1 + ((h >> 4) & 3)) as u8;
                let val = self.fire_heat[below + sx].saturating_sub(cool);
                self.fire_heat[row + x] = val;
                self.curr_canvas.pixels[row + x] = pal[val as usize];
            }
        }
    }

    /// Preset 24: Laser Arena — Sweeping concert laser fans, volumetric haze & bouncing crowd.
    fn draw_laser_arena(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.decay_in_place(0.76);
        let rigs = [34i32, 92, 148, 206];
        let colors = [
            Color32::from_rgb(36, 255, 140),
            Color32::from_rgb(48, 210, 255),
            Color32::from_rgb(255, 48, 175),
            brighten(cover_colors[0], 1.35),
        ];
        for (idx, &rx) in rigs.iter().enumerate() {
            let sweep = (self.time * (1.8 + idx as f32 * 0.35) + idx as f32 * 1.4).sin() * 0.72;
            let band = self.analysis.bands[idx * 4];
            let fan = 3 + if self.analysis.beat > 0.35 { 2 } else { 0 };
            for ray in -fan..=fan {
                let ang = PI * 0.5 + sweep + ray as f32 * (0.11 + band * 0.05);
                let ex = rx + (ang.cos() * 155.0) as i32;
                let ey = 6 + (ang.sin() * 155.0) as i32;
                self.curr_canvas.line(rx, 6, ex, ey, colors[idx], true);
            }
            // Rig lamp head.
            self.curr_canvas.fill_rect(rx - 3, 2, 7, 5, Color32::WHITE);
        }
        // Bouncing concert crowd silhouette at bottom.
        let bounce = (self.analysis.beat * 6.0 + self.analysis.bass * 4.0) as i32;
        for x in 0..VIS_W {
            let head = ((x as f32 * 0.38).sin().abs() * 7.0) as i32;
            let y_top =
                (VIS_H as i32 - 14 - head - (if (x / 9) % 2 == 0 { bounce } else { bounce / 2 }))
                    .max(90);
            for y in y_top as usize..VIS_H {
                self.curr_canvas.pixels[y * VIS_W + x] = Color32::from_rgb(8, 6, 14);
            }
        }
    }

    /// Preset 25: Quantum Hourglass — Glowing pixel hourglass with luminous falling sand & time rings.
    fn draw_quantum_hourglass(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.clear(Color32::from_rgb(8, 6, 20));
        let cx = VIS_W as i32 / 2;
        let cy = VIS_H as i32 / 2;
        let frame_c = Color32::from_rgb(190, 210, 255);
        let sand_c = lerp_color(
            Color32::from_rgb(255, 204, 72),
            brighten(cover_colors[0], 1.3),
            0.35,
        );

        // Orbiting quantum time rings around hourglass.
        for r_i in 0..3 {
            let rx = 46.0 + r_i as f32 * 16.0 + self.analysis.bass * 12.0;
            let ry = 16.0 + r_i as f32 * 6.0;
            let tilt =
                self.time * (0.7 + r_i as f32 * 0.25) * if r_i % 2 == 0 { 1.0 } else { -1.0 };
            let (st, ct) = tilt.sin_cos();
            for s in 0..48 {
                let a = s as f32 / 48.0 * TAU;
                let lx = a.cos() * rx;
                let ly = a.sin() * ry;
                let px = cx + (lx * ct - ly * st) as i32;
                let py = cy + (lx * st + ly * ct) as i32;
                self.curr_canvas.add_px(px, py, 60, 120, 190);
            }
        }
        // Hourglass glass outline.
        self.curr_canvas.fill_rect(cx - 32, 16, 65, 4, frame_c);
        self.curr_canvas.fill_rect(cx - 32, 115, 65, 4, frame_c);
        self.curr_canvas
            .line(cx - 28, 20, cx - 3, cy, frame_c, false);
        self.curr_canvas
            .line(cx + 28, 20, cx + 3, cy, frame_c, false);
        self.curr_canvas
            .line(cx - 3, cy, cx - 28, 115, frame_c, false);
        self.curr_canvas
            .line(cx + 3, cy, cx + 28, 115, frame_c, false);

        // Top & bottom sand cones.
        let cycle = (self.time * 0.08) % 1.0;
        let top_h = ((1.0 - cycle) * 32.0) as i32;
        for dy in 0..top_h {
            let y = cy - 4 - dy;
            let w = (dy * 24 / 36).max(1);
            self.curr_canvas.line(cx - w, y, cx + w, y, sand_c, false);
        }
        let bot_h = (cycle * 34.0) as i32 + 6;
        for dy in 0..bot_h {
            let y = 114 - dy;
            let w = ((bot_h - dy) * 24 / 36).max(1);
            self.curr_canvas.line(cx - w, y, cx + w, y, sand_c, false);
        }
        // Falling luminous sand stream pulsing with beat.
        for sy in (cy - 2)..(114 - bot_h).max(cy) {
            if ((sy + (self.time * 40.0) as i32) & 1) == 0 {
                self.curr_canvas.put(cx, sy, Color32::WHITE);
            }
        }
        if self.analysis.beat > 0.3 {
            self.curr_canvas
                .fill_rect(cx - 2, cy - 2, 5, 5, Color32::WHITE);
        }
    }

    /// Preset 26: Neon Spirograph — Mathematical hypotrochoid rose curves over swirl persistence.
    fn draw_neon_spirograph(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas
            .decay_and_swirl(&mut self.zoom_scratch, 0.90, 1.018, 0.015);
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let big_r = 44.0 + self.analysis.bass * 16.0;
        let small_r = 14.0 + (self.time * 0.3).sin() * 6.0 + self.analysis.mid * 6.0;
        let d = 22.0 + self.analysis.treble * 18.0 + self.analysis.beat * 10.0;
        let ratio = (big_r - small_r) / small_r.max(3.0);
        let c1 = hsv_to_rgb((self.time * 0.09) % 1.0, 0.92, 1.0);
        let c2 = brighten(cover_colors[0], 1.3);

        let lut = sin_lut();
        let diff_r = big_r - small_r;
        let mut prev: Option<(i32, i32)> = None;
        for i in 0..160 {
            let th = self.time * 1.4 + i as f32 * 0.12;
            let rth = ratio * th;
            let x = diff_r * fast_cos_lut(lut, th) + d * fast_cos_lut(lut, rth);
            let y = diff_r * fast_sin_lut(lut, th) - d * fast_sin_lut(lut, rth);
            let px = (cx + x) as i32;
            let py = (cy + y * 0.85) as i32;
            if let Some((ox, oy)) = prev {
                let col = lerp_color(c1, c2, i as f32 / 160.0);
                self.curr_canvas.line(ox, oy, px, py, col, true);
            }
            prev = Some((px, py));
        }
    }

    /// Preset 27: Arcade Invaders — 8-bit pixel alien armada dancing to FFT bands & firing beat lasers.
    fn draw_arcade_invaders(&mut self, cover_colors: [[u8; 3]; 2]) {
        self.curr_canvas.clear(Color32::from_rgb(6, 6, 16));
        // Scrolling retro starfield.
        for i in 0..48u32 {
            let h = hash_u32(i * 179 + 7);
            let sx = (h % VIS_W as u32) as i32;
            let sy = (((h >> 9) % VIS_H as u32) as i32
                + (self.time * (18.0 + (h % 20) as f32)) as i32)
                % VIS_H as i32;
            self.curr_canvas
                .put(sx, sy, Color32::from_rgb(120, 130, 175));
        }
        // 3 rows x 8 columns of classic 8-bit alien sprites dancing in unison.
        let sway = ((self.time * 1.6).sin() * 18.0) as i32;
        let step_frame = ((self.time * 3.5) as usize) & 1;
        let row_colors = [
            Color32::from_rgb(255, 64, 148),
            Color32::from_rgb(56, 240, 255),
            brighten(cover_colors[0], 1.35),
        ];
        for (row, &c) in row_colors.iter().enumerate() {
            for col_i in 0..8 {
                let band = self.analysis.bands[(row * 5 + col_i) % 16];
                let ax = 30 + col_i as i32 * 24 + sway;
                let ay = 18 + row as i32 * 20 - (band * 8.0) as i32;
                // Crisp 7x5 pixel invader body.
                self.curr_canvas.fill_rect(ax - 3, ay - 1, 7, 3, c);
                self.curr_canvas.put(ax - 2, ay - 2, c);
                self.curr_canvas.put(ax + 2, ay - 2, c);
                self.curr_canvas.put(ax - 1, ay, Color32::BLACK);
                self.curr_canvas.put(ax + 1, ay, Color32::BLACK);
                if step_frame == 0 {
                    self.curr_canvas.put(ax - 4, ay + 1, c);
                    self.curr_canvas.put(ax + 4, ay + 1, c);
                    self.curr_canvas.put(ax - 2, ay + 2, c);
                    self.curr_canvas.put(ax + 2, ay + 2, c);
                } else {
                    self.curr_canvas.put(ax - 4, ay - 1, c);
                    self.curr_canvas.put(ax + 4, ay - 1, c);
                    self.curr_canvas.put(ax - 3, ay + 2, c);
                    self.curr_canvas.put(ax + 3, ay + 2, c);
                }
            }
        }
        // Player star-cruiser at bottom firing beat-synced laser bolts.
        let ship_x = (VIS_W as f32 * 0.5 + (self.time * 2.1).sin() * 72.0) as i32;
        let ship_y = 118i32;
        let ship_c = Color32::from_rgb(72, 255, 136);
        self.curr_canvas
            .fill_rect(ship_x - 6, ship_y, 13, 4, ship_c);
        self.curr_canvas
            .fill_rect(ship_x - 2, ship_y - 3, 5, 3, ship_c);
        self.curr_canvas.put(ship_x, ship_y - 4, Color32::WHITE);
        // Upward laser bolts.
        for b in 0..3 {
            let ly = 110 - (((self.time * 160.0 + b as f32 * 38.0) as i32) % 98);
            self.curr_canvas
                .fill_rect(ship_x, ly, 2, 7, Color32::from_rgb(255, 240, 90));
        }
        if self.analysis.beat > 0.35 {
            self.curr_canvas.line(
                ship_x,
                ship_y - 5,
                ship_x,
                12,
                Color32::from_rgb(255, 255, 200),
                true,
            );
        }
    }

    /// Preset 28: New Year's Eve Pixel-Art Diorama — Bayer winter sky, aurora ribbons,
    /// crescent moon, audio-reactive fireworks, cozy log cabin with flickering windows & smoke,
    /// richly decorated multi-tier spruce tree with twinkling garlands & gifts, and 3-layer snow.
    fn draw_new_year_pixel_art(&mut self) {
        let t = self.time;
        let bass = self.analysis.bass;
        let mid = self.analysis.mid;
        let treble = self.analysis.treble;
        let beat = self.analysis.beat;
        let lut = sin_lut();

        // 1. Bayer-dithered winter midnight sky (y = 0..108).
        let sky_top = Color32::from_rgb(5, 9, 26);
        let sky_mid = Color32::from_rgb(12, 24, 58);
        let sky_low = Color32::from_rgb(24, 46, 86);
        for y in 0..108usize {
            let f = y as f32 / 108.0;
            let (c0, c1, sub) = if f < 0.55 {
                (sky_top, sky_mid, f / 0.55)
            } else {
                (sky_mid, sky_low, (f - 0.55) / 0.45)
            };
            let row = y * VIS_W;
            for x in 0..VIS_W {
                self.curr_canvas.pixels[row + x] = bayer_pick(x, y, sub, c0, c1);
            }
        }

        // 2. Gentle audio-reactive aurora ribbons across upper sky.
        let aurora_strength = 0.24 + mid * 0.26 + treble * 0.16;
        for x in 0..VIS_W {
            let xf = x as f32;
            let wave1 = 26.0
                + fast_sin_lut(lut, xf * 0.032 + t * 0.45) * 6.5
                + fast_sin_lut(lut, xf * 0.075 - t * 0.30) * 3.0;
            let wave2 = 34.0
                + fast_cos_lut(lut, xf * 0.028 - t * 0.38) * 5.5
                + fast_sin_lut(lut, xf * 0.062 + t * 0.52) * 2.5;
            for dy in -7i32..=7 {
                let y1 = wave1 as i32 + dy;
                if (4..78).contains(&y1) {
                    let falloff = (1.0 - (dy.abs() as f32 / 8.0)).powi(2) * aurora_strength;
                    self.curr_canvas.blend_px(
                        x as i32,
                        y1,
                        Color32::from_rgb(52, 232, 168),
                        falloff * 0.55,
                    );
                }
                let y2 = wave2 as i32 + dy;
                if (6..82).contains(&y2) {
                    let falloff = (1.0 - (dy.abs() as f32 / 8.0)).powi(2) * aurora_strength;
                    self.curr_canvas.blend_px(
                        x as i32,
                        y2,
                        Color32::from_rgb(138, 92, 246),
                        falloff * 0.42,
                    );
                }
            }
        }

        // 3. Twinkling winter stars.
        for i in 0..44u32 {
            let sx = ((i.wrapping_mul(73).wrapping_add(19)) % (VIS_W as u32 - 4) + 2) as i32;
            let sy = ((i.wrapping_mul(41).wrapping_add(7)) % 68 + 3) as i32;
            let tw =
                0.5 + 0.5 * fast_sin_lut(lut, t * (2.2 + (i % 5) as f32 * 0.5) + i as f32 * 1.7);
            let bright = (115.0 + tw * 120.0 + treble * 45.0).min(255.0) as u8;
            let star_col = if i % 6 == 0 {
                Color32::from_rgb(bright, bright, (bright as f32 * 0.78) as u8)
            } else {
                Color32::from_rgb(
                    (bright as f32 * 0.85) as u8,
                    (bright as f32 * 0.92) as u8,
                    bright,
                )
            };
            self.curr_canvas.put(sx, sy, star_col);
            if i % 9 == 0 && tw > 0.75 {
                let dim =
                    Color32::from_rgb(bright / 2, bright / 2, (bright / 2).saturating_add(18));
                self.curr_canvas.blend_px(sx - 1, sy, dim, 0.55);
                self.curr_canvas.blend_px(sx + 1, sy, dim, 0.55);
                self.curr_canvas.blend_px(sx, sy - 1, dim, 0.55);
                self.curr_canvas.blend_px(sx, sy + 1, dim, 0.55);
            }
        }

        // 4. Crisp glowing crescent moon (upper-left).
        let moon_cx = 34i32;
        let moon_cy = 21i32;
        for dy in -12i32..=12 {
            for dx in -12i32..=12 {
                let d2 = dx * dx + dy * dy;
                if d2 <= 144 {
                    let halo = (1.0 - (d2 as f32).sqrt() / 12.0).max(0.0);
                    self.curr_canvas.blend_px(
                        moon_cx + dx,
                        moon_cy + dy,
                        Color32::from_rgb(190, 212, 255),
                        halo * halo * 0.30,
                    );
                }
                let cut_dx = dx - 3;
                let cut_dy = dy + 2;
                if d2 <= 52 && (cut_dx * cut_dx + cut_dy * cut_dy) > 38 {
                    let shade = if d2 < 28 {
                        Color32::from_rgb(255, 248, 218)
                    } else {
                        Color32::from_rgb(236, 224, 178)
                    };
                    self.curr_canvas.put(moon_cx + dx, moon_cy + dy, shade);
                }
            }
        }

        // 5. Audio-reactive pixel fireworks in the night sky.
        const FW_SLOTS: [(f32, f32, f32, Color32, Color32); 4] = [
            (
                84.0,
                28.0,
                0.0,
                Color32::from_rgb(255, 224, 96),
                Color32::from_rgb(255, 118, 52),
            ),
            (
                132.0,
                22.0,
                0.78,
                Color32::from_rgb(255, 96, 152),
                Color32::from_rgb(255, 212, 232),
            ),
            (
                206.0,
                26.0,
                1.55,
                Color32::from_rgb(86, 236, 255),
                Color32::from_rgb(180, 252, 255),
            ),
            (
                108.0,
                38.0,
                2.32,
                Color32::from_rgb(104, 255, 156),
                Color32::from_rgb(248, 244, 140),
            ),
        ];
        let fw_period = 3.1_f32;
        for (fi, &(fx0, fy0, phase, col_a, col_b)) in FW_SLOTS.iter().enumerate() {
            let local = (t + phase) % fw_period;
            let launch_dur = 0.55_f32;
            let burst_dur = 1.65_f32;
            let fx = fx0 + fast_sin_lut(lut, (t / fw_period).floor() * 2.1 + fi as f32) * 14.0;
            let fy = fy0 + fast_cos_lut(lut, (t / fw_period).floor() * 1.7 + fi as f32) * 5.0;
            if local < launch_dur {
                let prog = local / launch_dur;
                let ry = 94.0 + (fy - 94.0) * prog;
                for tail in 0..5 {
                    let ty = ry as i32 + tail;
                    let a = (1.0 - tail as f32 / 5.0) * 0.85;
                    self.curr_canvas
                        .blend_px(fx as i32, ty, Color32::from_rgb(255, 214, 128), a);
                }
            } else if local < launch_dur + burst_dur {
                let p = (local - launch_dur) / burst_dur;
                let fade = (1.0 - p).powf(1.35) * (0.85 + beat * 0.35 + bass * 0.25).min(1.2);
                let max_r = 15.0 + (fi as f32 % 2.0) * 4.0 + bass * 5.0;
                let r = max_r * (1.0 - (1.0 - p).powi(3));
                let droop = p * p * 11.0;
                if p < 0.18 {
                    let c_a = (1.0 - p / 0.18) * 0.9;
                    self.curr_canvas
                        .blend_px(fx as i32, fy as i32, Color32::WHITE, c_a);
                    self.curr_canvas
                        .blend_px(fx as i32 + 1, fy as i32, col_b, c_a * 0.7);
                    self.curr_canvas
                        .blend_px(fx as i32 - 1, fy as i32, col_b, c_a * 0.7);
                }
                for ray in 0..14u32 {
                    let ang = ray as f32 * (TAU / 14.0) + fi as f32 * 0.37;
                    let ca = fast_cos_lut(lut, ang);
                    let sa = fast_sin_lut(lut, ang);
                    let px = (fx + ca * r) as i32;
                    let py = (fy + sa * r + droop) as i32;
                    let spark_col = if (ray + (t * 10.0) as u32).is_multiple_of(2) {
                        col_a
                    } else {
                        col_b
                    };
                    self.curr_canvas.blend_px(px, py, spark_col, fade.min(1.0));
                    let tx = (fx + ca * r * 0.72) as i32;
                    let ty = (fy + sa * r * 0.72 + droop * 0.72) as i32;
                    self.curr_canvas
                        .blend_px(tx, ty, col_a, (fade * 0.45).min(1.0));
                }
            }
        }

        // 6. Distant moonlit snow-capped mountains & valley pine silhouettes.
        for x in 0..VIS_W {
            let xf = x as f32;
            let m_h = 84.0
                - (fast_sin_lut(lut, xf * 0.025 + 0.6) * 10.0).abs()
                - (fast_cos_lut(lut, xf * 0.055 + 1.8) * 6.0).abs();
            let top_y = (m_h as i32).clamp(64, 102);
            for y in top_y..108 {
                let is_cap = y - top_y < 4 + ((x * 7) % 3) as i32;
                let col = if is_cap {
                    Color32::from_rgb(142, 168, 206)
                } else {
                    Color32::from_rgb(24, 38, 68)
                };
                self.curr_canvas.put(x as i32, y, col);
            }
        }
        for i in 0..24i32 {
            let tx = i * 11 + ((i * 7) % 5) - 2;
            let th = 10 + (i * 5) % 9;
            let base_y = 106 - (i % 3);
            for dy in 0..th {
                let half_w = (dy * 4) / th.max(1);
                for dx in -half_w..=half_w {
                    self.curr_canvas
                        .put(tx + dx, base_y - th + dy, Color32::from_rgb(14, 32, 46));
                }
            }
        }

        // 7. Rolling snowdrifts foreground (y = 104..135).
        for x in 0..VIS_W {
            let xf = x as f32;
            let hill = 106.0
                + fast_sin_lut(lut, xf * 0.026 + 0.4) * 3.5
                + fast_cos_lut(lut, xf * 0.062) * 1.5;
            let hy = hill as i32;
            for y in hy..VIS_H as i32 {
                let depth = (y - hy) as f32 / (VIS_H as i32 - hy).max(1) as f32;
                let col = bayer_pick(
                    x,
                    y as usize,
                    depth,
                    Color32::from_rgb(218, 232, 248),
                    Color32::from_rgb(144, 174, 214),
                );
                self.curr_canvas.put(x as i32, y, col);
            }
        }

        // 8. Cozy winter log cabin (left-mid, x = 24..62, base y = 112).
        let cab_x = 24i32;
        let cab_w = 38i32;
        let cab_top = 89i32;
        let cab_bot = 112i32;
        for y in 74..89 {
            for x in 50..56 {
                let brick = if (x + y) % 2 == 0 {
                    Color32::from_rgb(112, 48, 42)
                } else {
                    Color32::from_rgb(86, 36, 34)
                };
                self.curr_canvas.put(x, y, brick);
            }
        }
        for puff in 0..7i32 {
            let age = (t * 0.65 + puff as f32 / 7.0) % 1.0;
            let sx = 53.0 + age * 14.0 + fast_sin_lut(lut, t * 1.8 + puff as f32) * 2.2;
            let sy = 73.0 - age * 22.0;
            let rad = (1.5 + age * 2.4) as i32;
            let alpha = (1.0 - age) * 0.42;
            for dy in -rad..=rad {
                for dx in -rad..=rad {
                    if dx * dx + dy * dy <= rad * rad {
                        self.curr_canvas.blend_px(
                            sx as i32 + dx,
                            sy as i32 + dy,
                            Color32::from_rgb(206, 218, 236),
                            alpha,
                        );
                    }
                }
            }
        }
        for y in cab_top..cab_bot {
            let log_col = if y % 3 == 0 {
                Color32::from_rgb(56, 34, 22)
            } else {
                Color32::from_rgb(88, 54, 34)
            };
            for x in cab_x..(cab_x + cab_w) {
                self.curr_canvas.put(x, y, log_col);
            }
        }
        for row in 0..14i32 {
            let y = cab_top - 13 + row;
            let pad = (13 - row) + 2;
            let lx = (cab_x - 4) + pad;
            let rx = (cab_x + cab_w + 4) - pad;
            for x in lx..=rx {
                let roof_col = if row < 5 || x == lx || x == rx {
                    Color32::from_rgb(232, 242, 255)
                } else {
                    Color32::from_rgb(176, 202, 232)
                };
                self.curr_canvas.put(x, y, roof_col);
            }
        }
        for ix in (cab_x - 2..cab_x + cab_w + 2).step_by(5) {
            let ilen = 2 + (ix.abs() % 3);
            for dy in 0..ilen {
                self.curr_canvas
                    .put(ix, cab_top + 1 + dy, Color32::from_rgb(186, 224, 255));
            }
        }
        for y in (cab_bot - 11)..cab_bot {
            for x in (cab_x + 15)..(cab_x + 23) {
                self.curr_canvas.put(x, y, Color32::from_rgb(64, 36, 20));
            }
        }
        self.curr_canvas
            .put(cab_x + 21, cab_bot - 6, Color32::from_rgb(245, 200, 90));
        let flicker = 0.85 + 0.15 * fast_sin_lut(lut, t * 7.5) + bass * 0.12;
        let win_hot = Color32::from_rgb(
            255,
            (206.0 * flicker).min(255.0) as u8,
            (92.0 * flicker).min(255.0) as u8,
        );
        let win_warm = Color32::from_rgb(255, 162, 54);
        for &wx in &[cab_x + 4, cab_x + 27] {
            for dy in 0..8i32 {
                for dx in 0..7i32 {
                    let is_frame = dx == 3 || dy == 4;
                    let col = if is_frame {
                        Color32::from_rgb(62, 34, 18)
                    } else if dy < 4 {
                        win_hot
                    } else {
                        win_warm
                    };
                    self.curr_canvas.put(wx + dx, cab_top + 6 + dy, col);
                }
            }
            for dy in 0..7i32 {
                for dx in -3i32..=9 {
                    let a = (1.0 - dy as f32 / 7.0) * 0.26 * flicker.min(1.1);
                    self.curr_canvas.blend_px(
                        wx + dx,
                        cab_bot + dy,
                        Color32::from_rgb(255, 186, 82),
                        a,
                    );
                }
            }
        }

        // 9. Hero New Year's Decorated Spruce Tree (right-center, cx = 166, base y = 119).
        let tree_cx = 166i32;
        let tree_base_y = 119i32;
        for y in (tree_base_y - 9)..tree_base_y {
            for x in (tree_cx - 4)..=(tree_cx + 4) {
                self.curr_canvas.put(
                    x,
                    y,
                    if x < tree_cx {
                        Color32::from_rgb(76, 44, 24)
                    } else {
                        Color32::from_rgb(54, 30, 16)
                    },
                );
            }
        }
        for dy in -3i32..=9 {
            for dx in -36i32..=36 {
                let nd = (dx as f32 / 36.0).powi(2) + (dy as f32 / 9.0).powi(2);
                if nd < 1.0 {
                    let a = (1.0 - nd) * (0.22 + beat * 0.14);
                    self.curr_canvas.blend_px(
                        tree_cx + dx,
                        tree_base_y + dy,
                        Color32::from_rgb(255, 212, 116),
                        a,
                    );
                }
            }
        }
        const TIERS: [(i32, i32, i32); 6] = [
            (36, 13, 11),
            (47, 14, 16),
            (58, 15, 22),
            (70, 16, 27),
            (83, 16, 32),
            (96, 16, 37),
        ];
        for &(top_y, h, max_half_w) in &TIERS {
            for dy in 0..h {
                let y = top_y + dy;
                let frac = dy as f32 / (h - 1).max(1) as f32;
                let hw = ((frac * max_half_w as f32).round() as i32).max(1);
                for dx in -hw..=hw {
                    let edge = dx.abs() >= hw - 1;
                    let tip_snow = dy >= h - 3 && (dx.abs() >= hw - 3 || (dx + dy) % 5 == 0);
                    let col = if tip_snow {
                        Color32::from_rgb(222, 238, 252)
                    } else if edge {
                        Color32::from_rgb(24, 98, 56)
                    } else if dx < 0 {
                        Color32::from_rgb(18, 82, 46)
                    } else {
                        Color32::from_rgb(12, 60, 34)
                    };
                    self.curr_canvas.put(tree_cx + dx, y, col);
                }
            }
        }

        // Golden pulsing star on top of the tree (y = 32)
        let star_y = 32i32;
        let star_pulse = (0.72 + beat * 0.45 + bass * 0.25).min(1.25);
        for dy in -8i32..=8 {
            for dx in -8i32..=8 {
                let d = ((dx * dx + dy * dy) as f32).sqrt();
                if d <= 8.0 {
                    let a = (1.0 - d / 8.0).powi(2) * 0.42 * star_pulse;
                    self.curr_canvas.blend_px(
                        tree_cx + dx,
                        star_y + dy,
                        Color32::from_rgb(255, 218, 84),
                        a.min(0.85),
                    );
                }
            }
        }
        const STAR_OFFSETS: [(i32, i32); 13] = [
            (0, -4),
            (0, -3),
            (-1, -2),
            (0, -2),
            (1, -2),
            (-3, -1),
            (-2, -1),
            (-1, -1),
            (0, -1),
            (1, -1),
            (2, -1),
            (3, -1),
            (0, 0),
        ];
        for &(dx, dy) in &STAR_OFFSETS {
            self.curr_canvas
                .put(tree_cx + dx, star_y + dy, Color32::from_rgb(255, 238, 128));
        }
        for &(dx, dy) in &[(-2, 1), (-1, 1), (0, 1), (1, 1), (2, 1), (-2, 2), (2, 2)] {
            self.curr_canvas
                .put(tree_cx + dx, star_y + dy, Color32::from_rgb(255, 206, 68));
        }

        // 22 animated garland bulbs across all tiers, synced to FFT bands
        const BULBS: [(i32, i32, u8); 22] = [
            (-3, 44, 0),
            (4, 46, 1),
            (-7, 55, 2),
            (0, 57, 3),
            (8, 56, 4),
            (-11, 66, 1),
            (-3, 68, 0),
            (6, 69, 2),
            (13, 67, 3),
            (-15, 79, 4),
            (-6, 81, 1),
            (3, 82, 0),
            (12, 80, 2),
            (18, 82, 3),
            (-20, 93, 0),
            (-10, 95, 2),
            (0, 96, 1),
            (10, 94, 4),
            (21, 95, 0),
            (-24, 106, 3),
            (-7, 108, 1),
            (14, 107, 2),
        ];
        const BULB_COLORS: [Color32; 5] = [
            Color32::from_rgb(255, 68, 84),
            Color32::from_rgb(255, 220, 72),
            Color32::from_rgb(76, 232, 255),
            Color32::from_rgb(92, 255, 138),
            Color32::from_rgb(232, 112, 255),
        ];
        for (bi, &(bx, by, ci)) in BULBS.iter().enumerate() {
            let band = self.analysis.bands[(bi * 3) % 16];
            let twinkle = 0.5 + 0.5 * fast_sin_lut(lut, t * 4.2 + bi as f32 * 0.9);
            let intensity = (0.45 + twinkle * 0.45 + band * 0.55 + beat * 0.3).min(1.2);
            let col = BULB_COLORS[ci as usize];
            let px = tree_cx + bx;
            let py = by;
            for &(hx, hy) in &[(-1, 0), (1, 0), (0, -1), (0, 1)] {
                self.curr_canvas
                    .blend_px(px + hx, py + hy, col, (intensity * 0.42).min(0.8));
            }
            self.curr_canvas.put(
                px,
                py,
                if intensity > 0.95 {
                    lerp_color(col, Color32::WHITE, 0.45)
                } else {
                    col
                },
            );
        }

        // 5 wrapped pixel gift boxes nestled beneath the tree
        const GIFTS: [(i32, i32, i32, i32, Color32, Color32); 5] = [
            (
                138,
                114,
                11,
                9,
                Color32::from_rgb(214, 42, 62),
                Color32::from_rgb(255, 214, 76),
            ),
            (
                151,
                116,
                10,
                8,
                Color32::from_rgb(46, 152, 228),
                Color32::from_rgb(240, 248, 255),
            ),
            (
                163,
                115,
                12,
                9,
                Color32::from_rgb(42, 168, 92),
                Color32::from_rgb(255, 212, 74),
            ),
            (
                177,
                116,
                10,
                8,
                Color32::from_rgb(166, 72, 214),
                Color32::from_rgb(255, 168, 224),
            ),
            (
                189,
                117,
                9,
                7,
                Color32::from_rgb(236, 178, 42),
                Color32::from_rgb(212, 42, 58),
            ),
        ];
        for &(gx, gy, gw, gh, box_col, rib_col) in &GIFTS {
            let mid_x = gw / 2;
            let mid_y = gh / 2;
            for dy in 0..gh {
                for dx in 0..gw {
                    let c = if dx == mid_x || dy == mid_y {
                        rib_col
                    } else {
                        box_col
                    };
                    self.curr_canvas.put(gx + dx, gy + dy, c);
                }
            }
            self.curr_canvas.put(gx + mid_x - 1, gy - 1, rib_col);
            self.curr_canvas.put(gx + mid_x + 1, gy - 1, rib_col);
        }

        // 10. 3-layer parallax winter snowfall (64 crisp snowflakes).
        for i in 0..64u32 {
            let layer = i % 3;
            let speed_y = match layer {
                0 => 7.5_f32,
                1 => 13.0_f32,
                _ => 20.0_f32,
            };
            let seed_x = ((i.wrapping_mul(97).wrapping_add(13)) % VIS_W as u32) as f32;
            let seed_y = ((i.wrapping_mul(53).wrapping_add(29)) % VIS_H as u32) as f32;
            let sway = fast_sin_lut(lut, t * (0.9 + layer as f32 * 0.4) + i as f32 * 0.8)
                * (2.5 + layer as f32 * 1.8);
            let fx = (seed_x + t * (2.2 + layer as f32 * 1.4) + sway).rem_euclid(VIS_W as f32);
            let fy = (seed_y + t * speed_y).rem_euclid(VIS_H as f32);
            let (col, alpha) = match layer {
                0 => (Color32::from_rgb(168, 194, 232), 0.50),
                1 => (Color32::from_rgb(218, 234, 252), 0.78),
                _ => (Color32::WHITE, 0.96),
            };
            self.curr_canvas.blend_px(fx as i32, fy as i32, col, alpha);
            if layer == 2 && i % 4 == 0 {
                self.curr_canvas
                    .blend_px(fx as i32 + 1, fy as i32, col, 0.45);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_8_pixel_milkdrop_presets_render_rich_distinct_frames_and_crossfade() {
        let mut vis = PixelMilkdropVisualizer::new();
        let cover = [[0x1D, 0xB9, 0x54], [0x24, 0x3B, 0x6B]];
        // Synthetic bass + treble audio signal.
        let samples: Vec<f32> = (0..512)
            .map(|i| {
                let t = i as f32 / 44_100.0;
                0.65 * (TAU * 90.0 * t).sin() + 0.35 * (TAU * 3_200.0 * t).sin()
            })
            .collect();

        let mut signatures = Vec::new();
        for p in 0..PRESET_COUNT {
            vis.switch_to(p);
            // Advance past the 1.6s Bayer crossfade so we inspect each pure preset.
            for _ in 0..119 {
                let _ = vis.render_frame(1.0 / 60.0, &samples, cover, true);
            }
            let fb = vis.render_frame(1.0 / 60.0, &samples, cover, true);
            assert_eq!(fb.len(), VIS_W * VIS_H);
            let non_black = fb
                .iter()
                .filter(|c| c.r() > 12 || c.g() > 12 || c.b() > 12)
                .count();
            assert!(
                non_black > 2_000,
                "preset {} ({}) rendered mostly black ({non_black} lit px)",
                p,
                PRESETS[p].name
            );
            let checksum: u64 = fb
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    (i as u64 + 1)
                        * (u64::from(c.r()) + u64::from(c.g()) * 3 + u64::from(c.b()) * 7)
                })
                .sum();
            signatures.push(checksum);
        }
        // Every preset must produce a visually distinct framebuffer.
        for i in 0..signatures.len() {
            for j in (i + 1)..signatures.len() {
                assert_ne!(
                    signatures[i], signatures[j],
                    "presets {i} and {j} identical"
                );
            }
        }
    }

    #[test]
    #[ignore]
    fn export_all_8_preset_screenshots() {
        let out_dir = std::path::PathBuf::from(
            "/working_dir/c_8f1ed205efb86d65/artifacts/file_generation/ttl=63d/output",
        );
        std::fs::create_dir_all(&out_dir).unwrap();

        let palettes: [[[u8; 3]; 2]; 8] = [
            [[0xFF, 0x38, 0xA8], [0x2A, 0x10, 0x52]], // 0 Synthwave
            [[0x38, 0xB6, 0xFF], [0x5B, 0x22, 0xA8]], // 1 Hyper Tunnel
            [[0xFF, 0x7A, 0x45], [0x1C, 0x2A, 0x58]], // 2 Pixel Skyline
            [[0x6C, 0x5C, 0xE7], [0x12, 0x24, 0x4E]], // 3 Orbital Resonance
            [[0x26, 0xE8, 0x92], [0x14, 0x36, 0x56]], // 4 Aurora Peaks
            [[0xE8, 0x48, 0x8A], [0x2B, 0x1D, 0x64]], // 5 Prism Lattice
            [[0x34, 0xFF, 0xA8], [0x12, 0x3C, 0x2E]], // 6 CRT Oscilloscope
            [[0x1D, 0xB9, 0x54], [0x18, 0x42, 0x28]], // 7 Cover Vinyl
        ];
        let slugs = [
            "01_synthwave_horizon",
            "02_hyper_tunnel",
            "03_pixel_skyline",
            "04_orbital_resonance",
            "05_aurora_peaks",
            "06_prism_lattice",
            "07_crt_oscilloscope",
            "08_cover_vinyl",
        ];

        let scale = 4usize;
        let sw = (VIS_W * scale) as u32;
        let sh = (VIS_H * scale) as u32;
        let mut sheet = image::RgbaImage::new(sw * 2, sh * 4);

        for p in 0..8 {
            let mut vis = PixelMilkdropVisualizer::new();
            vis.auto_cycle = false;
            vis.preset_index = p;
            vis.crossfade_t = 1.0;

            // Run 150 frames (~2.5s) with dynamic rhythmic kick + chord + hi-hat audio
            // so persistence trails, shockwaves, peaks, and stars are all alive!
            let mut last_fb = Vec::new();
            for f in 0..150 {
                let t0 = f as f32 / 60.0;
                let beat_env = (-(t0 % 0.5) * 14.0).exp();
                let pcm: Vec<f32> = (0..512)
                    .map(|i| {
                        let t = t0 + i as f32 / 44_100.0;
                        let kick = beat_env * (TAU * 68.0 * t).sin() * 0.72;
                        let chord = 0.28 * (TAU * 261.6 * t).sin()
                            + 0.22 * (TAU * 392.0 * t).sin()
                            + 0.18 * (TAU * 659.2 * t).sin();
                        let hat = 0.20 * (TAU * 4800.0 * t).sin() * ((t0 * 8.0).sin().max(0.0));
                        (kick + chord + hat).clamp(-1.0, 1.0)
                    })
                    .collect();
                let fb = vis.render_frame(1.0 / 60.0, &pcm, palettes[p], true);
                if f == 149 {
                    last_fb = fb.to_vec();
                }
            }

            let mut img = image::RgbaImage::new(sw, sh);
            let gx = (p % 2) as u32 * sw;
            let gy = (p / 2) as u32 * sh;
            for y in 0..VIS_H {
                for x in 0..VIS_W {
                    let c = last_fb[y * VIS_W + x];
                    let px = image::Rgba([c.r(), c.g(), c.b(), 255]);
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let ox = (x * scale + sx) as u32;
                            let oy = (y * scale + sy) as u32;
                            img.put_pixel(ox, oy, px);
                            sheet.put_pixel(gx + ox, gy + oy, px);
                        }
                    }
                }
            }
            let path = out_dir.join(format!("milkdrop_preset_{}.png", slugs[p]));
            img.save(&path).unwrap();
            println!("Saved {}", path.display());
        }
        let sheet_path = out_dir.join("milkdrop_all_8_presets_grid.png");
        sheet.save(&sheet_path).unwrap();
        println!("Saved {}", sheet_path.display());
    }
}
