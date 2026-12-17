//! Stylized pixel-art MilkDrop-inspired audio visualizer for LG webOS 3.5.
//!
//! Renders at crisp `240x135` (exact 16:9, integer 8x upscale to 1080p via `GL_NEAREST`)
//! on the CPU in ~1.5–3 ms per frame with zero Mali-400 GLSL shader compatibility risk,
//! ordered 4x4 Bayer dithering, MilkDrop-style persistence feedback trails, real-time
//! 256-point radix-2 FFT + spectral-flux beat detection, and smooth Bayer-dithered
//! crossfades between 8 hand-crafted artistic presets.

use std::f32::consts::{PI, TAU};

use egui::Color32;

/// Native pixel-art framebuffer width (exact 16:9, 8x integer divisor of 1920).
pub const VIS_W: usize = 240;
/// Native pixel-art framebuffer height (exact 16:9, 8x integer divisor of 1080).
pub const VIS_H: usize = 135;

/// Total number of hand-crafted pixel-art presets.
pub const PRESET_COUNT: usize = 8;

/// Ordered 4x4 Bayer threshold matrix normalized to `0..16`.
const BAYER4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];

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
}

impl Default for AudioAnalysis {
    fn default() -> Self {
        let mut hann = [0.0_f32; 256];
        for (i, slot) in hann.iter_mut().enumerate() {
            *slot = 0.5 * (1.0 - (TAU * i as f32 / 255.0).cos());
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
            radix2_fft(&mut self.fft_re, &mut self.fft_im);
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

/// In-place 256-point radix-2 Cooley-Tukey FFT.
fn radix2_fft(re: &mut [f32; 256], im: &mut [f32; 256]) {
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
    while len <= n {
        let half = len >> 1;
        let angle_step = -TAU / len as f32;
        let wlen_re = angle_step.cos();
        let wlen_im = angle_step.sin();
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0_f32;
            let mut w_im = 0.0_f32;
            for k in 0..half {
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                let next_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
                w_im = next_im;
            }
            i += len;
        }
        len <<= 1;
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
        scratch.clear();
        scratch.extend_from_slice(&self.pixels);
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let inv_zoom = 1.0 / zoom.max(0.5);
        for y in 0..VIS_H {
            let sy = ((y as f32 - cy) * inv_zoom + cy).round() as i32;
            for x in 0..VIS_W {
                let sx = ((x as f32 - cx) * inv_zoom + cx).round() as i32;
                let dst = y * VIS_W + x;
                if sx >= 0 && sy >= 0 && (sx as usize) < VIS_W && (sy as usize) < VIS_H {
                    let src = scratch[sy as usize * VIS_W + sx as usize];
                    self.pixels[dst] = Color32::from_rgb(
                        (f32::from(src.r()) * decay) as u8,
                        (f32::from(src.g()) * decay) as u8,
                        (f32::from(src.b()) * decay) as u8,
                    );
                } else {
                    self.pixels[dst] = Color32::BLACK;
                }
            }
        }
    }

    /// Decay persistence buffer in place without zooming.
    fn decay_in_place(&mut self, decay: f32) {
        for p in &mut self.pixels {
            *p = Color32::from_rgb(
                (f32::from(p.r()) * decay) as u8,
                (f32::from(p.g()) * decay) as u8,
                (f32::from(p.b()) * decay) as u8,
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
        let xs = x0.max(0) as usize;
        let ys = y0.max(0) as usize;
        let xe = (x0 + w).clamp(0, VIS_W as i32) as usize;
        let ye = (y0 + h).clamp(0, VIS_H as i32) as usize;
        for y in ys..ye {
            let row = y * VIS_W;
            self.pixels[row + xs..row + xe].fill(c);
        }
    }
}

#[inline]
fn bayer_pick(x: usize, y: usize, t: f32, a: Color32, b: Color32) -> Color32 {
    let thresh = (f32::from(BAYER4[y & 3][x & 3]) + 0.5) / 16.0;
    if t.clamp(0.0, 1.0) > thresh { b } else { a }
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
}

impl Default for PixelMilkdropVisualizer {
    fn default() -> Self {
        Self::new()
    }
}

impl PixelMilkdropVisualizer {
    pub fn new() -> Self {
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
            zoom_scratch: Vec::with_capacity(VIS_W * VIS_H),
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
        self.prev_canvas.pixels.copy_from_slice(&self.out_pixels);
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
        } else {
            self.out_pixels.copy_from_slice(&self.curr_canvas.pixels);
        }

        &self.out_pixels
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
            _ => self.draw_cover_vinyl(cover_colors),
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

        // Crisp arctic starfield.
        for i in 0..48u32 {
            let h = hash_u32(i * 157 + 19);
            let sx = (h % VIS_W as u32) as i32;
            let sy = ((h >> 8) % 68) as i32;
            let tw = 0.5 + 0.5 * (self.time * 1.9 + i as f32).sin();
            if tw > 0.3 {
                let v = (140.0 + 115.0 * tw) as u8;
                self.curr_canvas.put(sx, sy, Color32::from_rgb(v, v, 255));
            }
        }

        // Flowing vertical Aurora Borealis curtains (emerald -> teal -> violet tips).
        let aur_low = Color32::from_rgb(38, 245, 146);
        let aur_mid = Color32::from_rgb(28, 198, 224);
        let aur_high = Color32::from_rgb(154, 72, 232);
        for x in 0..VIS_W {
            let fx = x as f32 / VIS_W as f32;
            let band = self.analysis.bands[(fx * 15.9) as usize];
            let wave1 = (fx * 5.2 + self.time * 0.55).sin() * 14.0
                + (fx * 11.4 - self.time * 0.35).cos() * 6.0;
            let base_y = (56.0 + wave1 - self.analysis.bass * 6.0).clamp(24.0, 74.0);
            let curtain_h = (22.0
                + (fx * 7.8 - self.time * 0.8).sin().abs() * 18.0
                + band * 26.0
                + self.analysis.beat * 10.0)
                .clamp(14.0, 58.0);
            let shimmer = 0.55 + 0.45 * (fx * 28.0 + self.time * 1.9 + wave1 * 0.1).sin().abs();
            let top_y = (base_y - curtain_h).max(2.0) as usize;
            let bot_y = (base_y as usize).min(lake_y - 1);
            for y in top_y..=bot_y {
                let h_frac = (bot_y - y) as f32 / (bot_y - top_y).max(1) as f32;
                let intensity = (1.0 - (h_frac - 0.22).abs() * 1.25).clamp(0.0, 1.0) * shimmer;
                let col = if h_frac < 0.52 {
                    lerp_color(aur_low, aur_mid, h_frac / 0.52)
                } else {
                    lerp_color(aur_mid, aur_high, (h_frac - 0.52) / 0.48)
                };
                let bg = self.curr_canvas.pixels[y * VIS_W + x];
                self.curr_canvas.pixels[y * VIS_W + x] = bayer_pick(x, y, intensity, bg, col);
            }
        }

        // Crisp snow-rimmed alpine mountain ridge.
        let mtn_dark = Color32::from_rgb(9, 14, 24);
        let mtn_rim = Color32::from_rgb(138, 242, 206);
        for x in 0..VIS_W {
            let fx = x as f32 / VIS_W as f32;
            let h = 10.0
                + (fx * 8.5 + 0.4).sin().abs() * 19.0
                + (fx * 19.0 + 1.1).cos().abs() * 8.0
                + (fx * 37.0).sin().abs() * 3.0;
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
            let shift = ((d * 0.9 + self.time * 2.5).sin() * 1.3).round() as i32;
            let row = y * VIS_W;
            let srow = src_y * VIS_W;
            for x in 0..VIS_W {
                let sx = (x as i32 + shift).clamp(0, VIS_W as i32 - 1) as usize;
                let c = self.curr_canvas.pixels[srow + sx];
                self.curr_canvas.pixels[row + x] = Color32::from_rgb(
                    (f32::from(c.r()) * 0.45) as u8,
                    (f32::from(c.g()) * 0.58) as u8,
                    (f32::from(c.b()) * 0.68) as u8,
                );
            }
        }
    }

    /// Preset 5: Prism Lattice — Clean 8-fold symmetrical stained-glass crystal
    /// geometry with quantized cover-harmonized palette and crisp beat-lit facets.
    fn draw_prism_lattice(&mut self, cover_colors: [[u8; 3]; 2]) {
        let cx = VIS_W as f32 * 0.5;
        let cy = VIS_H as f32 * 0.5;
        let rot1 = self.time * 0.28;
        let rot2 = -self.time * 0.19;
        let pulse = 1.0 + self.analysis.bass * 0.22 + self.analysis.beat * 0.16;

        let pal: [Color32; 5] = [
            Color32::from_rgb(10, 10, 22),
            brighten(cover_colors[1], 0.72),
            brighten(cover_colors[0], 1.15),
            brighten(cover_colors[0], 1.65),
            Color32::from_rgb(235, 250, 255),
        ];

        for y in 0..VIS_H {
            let dy = (y as f32 - cy) / 68.0;
            let row = y * VIS_W;
            for x in 0..VIS_W {
                let dx = (x as f32 - cx) / 68.0;
                let r = dx.hypot(dy) / pulse;
                let a = dy.atan2(dx);

                // Fold into 8-fold kaleidoscopic wedge (PI/4 symmetry).
                let sector = PI / 4.0;
                let a1 = (a + rot1).rem_euclid(sector);
                let sym1 = (a1 - sector * 0.5).abs();
                let a2 = (a + rot2).rem_euclid(sector);
                let sym2 = (a2 - sector * 0.5).abs();

                // Clean diamond/chevron facet distance functions (zero noisy blobs).
                let u1 = r * sym1.cos();
                let v1 = r * sym1.sin();
                let u2 = r * sym2.cos();
                let v2 = r * sym2.sin();

                let cell1 = ((u1 * 4.5 + self.time * 0.35).rem_euclid(1.0) - 0.5).abs()
                    + ((v1 * 4.5).rem_euclid(1.0) - 0.5).abs();
                let cell2 = ((u2 * 3.0 - self.time * 0.22).rem_euclid(1.0) - 0.5).abs()
                    + ((v2 * 3.0).rem_euclid(1.0) - 0.5).abs();

                let band_idx = ((r * 8.0) as usize).min(15);
                let band_v = self.analysis.bands[band_idx];
                let facet = ((cell1 * 0.65 + cell2 * 0.35) * 1.15 + band_v * 0.38).clamp(0.0, 1.0);

                // Crisp bright stained-glass edge highlight on facet borders.
                let is_edge = (cell1 - 0.48).abs() < 0.032 + self.analysis.beat * 0.02;
                let col = if is_edge {
                    lerp_color(pal[3], pal[4], 0.5 + self.analysis.beat * 0.5)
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

        // 1. Subtle CRT graticule grid (dotted divisions).
        for gx in (20..VIS_W).step_by(20) {
            for gy in (4..VIS_H - 24).step_by(4) {
                self.curr_canvas
                    .blend_px(gx as i32, gy as i32, grid_col, 0.55);
            }
        }
        for gy in (18..VIS_H - 24).step_by(18) {
            for gx in (4..VIS_W).step_by(4) {
                self.curr_canvas
                    .blend_px(gx as i32, gy as i32, grid_col, 0.55);
            }
        }
        // Center crosshair axis.
        let mid_y = 54i32;
        for gx in (0..VIS_W as i32).step_by(2) {
            self.curr_canvas
                .blend_px(gx, mid_y, Color32::from_rgb(26, 74, 56), 0.6);
        }

        // 2. Real-time audio oscilloscope waveform trace with phosphor halo.
        let mut prev = (0i32, mid_y);
        for i in 0..64 {
            let x = (i as f32 / 63.0 * (VIS_W as f32 - 16.0) + 8.0).round() as i32;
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
        let base_y = VIS_H as i32 - 6;
        for b in 0..16 {
            let bx = 8 + (b as i32) * 14;
            let level = (self.analysis.bands[b] * 22.0) as i32;
            let peak = (self.analysis.peaks[b] * 22.0) as i32;
            for seg in (0..level).step_by(2) {
                let c = if seg > 15 {
                    Color32::from_rgb(255, 96, 120)
                } else {
                    phosphor
                };
                self.curr_canvas.fill_rect(bx, base_y - seg, 10, 1, c);
            }
            if peak > 1 {
                self.curr_canvas
                    .fill_rect(bx, base_y - peak, 10, 1, phosphor_core);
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
        let disc_r = 44.0 + self.analysis.bass * 2.5;
        let label_r = 16.0;
        let ri = disc_r.ceil() as i32;
        for dy in -ri..=ri {
            for dx in -ri..=ri {
                let d = ((dx * dx + dy * dy) as f32).sqrt();
                if d > disc_r {
                    continue;
                }
                let px = cx as i32 + dx;
                let py = cy as i32 + dy;
                if px < 0 || py < 0 || (px as usize) >= VIS_W || (py as usize) >= VIS_H {
                    continue;
                }
                let ang = (dy as f32).atan2(dx as f32);
                let col = if d < 2.4 {
                    // Center spindle hole.
                    Color32::from_rgb(16, 16, 22)
                } else if d < label_r {
                    // Rotating cover-tinted label with crisp marker stripe.
                    let rot_a = (ang - self.vinyl_angle).rem_euclid(TAU);
                    if rot_a < 0.28 || (rot_a - PI).abs() < 0.14 {
                        Color32::WHITE
                    } else {
                        bayer_pick(px as usize, py as usize, d / label_r, accent_hi, accent)
                    }
                } else if d > disc_r - 1.5 {
                    accent
                } else {
                    // Concentric vinyl grooves + diagonal specular sheen.
                    let groove = ((d * 1.35) as i32 & 1) == 0;
                    let sheen = ((ang + 0.78).sin()).abs();
                    let base = if groove { 22.0 } else { 14.0 };
                    let gloss = if sheen < 0.24 {
                        (1.0 - sheen / 0.24) * (32.0 + self.analysis.treble * 28.0)
                    } else {
                        0.0
                    };
                    let v = (base + gloss).min(110.0) as u8;
                    Color32::from_rgb(v, v, v.saturating_add(6))
                };
                self.curr_canvas.put(px, py, col);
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
            let mut last_len = 0;
            for _ in 0..120 {
                let fb = vis.render_frame(1.0 / 60.0, &samples, cover, true);
                last_len = fb.len();
            }
            assert_eq!(last_len, VIS_W * VIS_H);
            let non_black = vis
                .out_pixels
                .iter()
                .filter(|c| c.r() > 12 || c.g() > 12 || c.b() > 12)
                .count();
            assert!(
                non_black > 2_000,
                "preset {} ({}) rendered mostly black ({non_black} lit px)",
                p,
                PRESETS[p].name
            );
            let checksum: u64 = vis
                .out_pixels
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

        let palettes: [[[u8; 3]; 2]; PRESET_COUNT] = [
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

        for p in 0..PRESET_COUNT {
            let mut vis = PixelMilkdropVisualizer::new();
            vis.auto_cycle = false;
            vis.preset_index = p;
            vis.crossfade_t = 1.0;

            // Run 150 frames (~2.5s) with dynamic rhythmic kick + chord + hi-hat audio
            // so persistence trails, shockwaves, peaks, and stars are all alive!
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
                let _ = vis.render_frame(1.0 / 60.0, &pcm, palettes[p], true);
            }

            let mut img = image::RgbaImage::new(sw, sh);
            let gx = (p % 2) as u32 * sw;
            let gy = (p / 2) as u32 * sh;
            for y in 0..VIS_H {
                for x in 0..VIS_W {
                    let c = vis.out_pixels[y * VIS_W + x];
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
