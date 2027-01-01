use super::canvas::*;
use super::*;

impl PixelMilkdropVisualizer {
    /// Preset 0: Synthwave Horizon — Bayer twilight sky, sliced retro sun,
    /// bass-reactive pixel mountain ridge, and true perspective neon grid.
    pub(super) fn draw_synthwave_horizon(&mut self) {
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
    pub(super) fn draw_hyper_tunnel(&mut self, cover_colors: [[u8; 3]; 2]) {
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
    pub(super) fn draw_pixel_skyline(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 6: CRT Oscilloscope — Vintage phosphor lab monitor with dotted graticule,
    /// persistence decay, glowing real-time waveform + Lissajous trace, and LED meters.
    pub(super) fn draw_crt_oscilloscope(&mut self, cover_colors: [[u8; 3]; 2]) {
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
    pub(super) fn draw_cover_vinyl(&mut self, cover_colors: [[u8; 3]; 2]) {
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
    pub(super) fn draw_cyber_rain(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 16: Cassette Deck — Retro pixel audio cassette with spinning reels & dual VU meters.
    pub(super) fn draw_cassette_deck(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 23: Inferno Spectrum — Classic demoscene pixel fire driven by 16-band FFT embers.
    pub(super) fn draw_inferno_spectrum(&mut self) {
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

    /// Preset 27: Arcade Invaders — 8-bit pixel alien armada dancing to FFT bands & firing beat lasers.
    pub(super) fn draw_arcade_invaders(&mut self, cover_colors: [[u8; 3]; 2]) {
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
}
