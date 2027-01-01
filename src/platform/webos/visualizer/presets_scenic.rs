use super::canvas::*;
use super::*;

impl PixelMilkdropVisualizer {
    /// Preset 4: Aurora Peaks — Layered vertical Bayer-dithered aurora curtains
    /// shimmering over snow-rimmed alpine peaks and a mirrored frozen lake.
    pub(super) fn draw_aurora_peaks(&mut self) {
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

    /// Preset 9: Lava Lamp — 5 organic Bayer-dithered metaballs rising in warm fluid.
    pub(super) fn draw_lava_lamp(&mut self, cover_colors: [[u8; 3]; 2]) {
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
                + fast_sin(t * (0.55 + fi * 0.13) + fi * 1.9) * 28.0;
            let by = VIS_H as f32 * 0.5 + fast_cos(t * (0.42 + fi * 0.11) + fi * 2.3) * 44.0;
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

    /// Preset 12: Neon Torii — Crimson/cyan Japanese torii gate, giant beat moon, water reflection & sakura.
    pub(super) fn draw_neon_torii(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 14: Storm Front — Jagged lightning bolts, storm clouds, and rain over dark sea.
    pub(super) fn draw_storm_front(&mut self) {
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

    /// Preset 18: Magma Rift — Cracked obsidian plates over incandescent flowing lava.
    pub(super) fn draw_magma_rift(&mut self) {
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
    pub(super) fn draw_abyssal_jelly(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 28: New Year's Eve Pixel-Art Diorama — Bayer winter sky, aurora ribbons,
    /// crescent moon, audio-reactive fireworks, cozy log cabin with flickering windows & smoke,
    /// richly decorated multi-tier spruce tree with twinkling garlands & gifts, and 3-layer snow.
    pub(super) fn draw_new_year_pixel_art(&mut self) {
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
