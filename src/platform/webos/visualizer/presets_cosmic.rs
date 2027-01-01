use super::canvas::*;
use super::*;

impl PixelMilkdropVisualizer {
    /// Preset 3: Orbital Resonance — Deep space parallax stars, bass-pulsing planetary core,
    /// 3 tilted 3D-projected pixel rings with satellites & radial spectrum ticks.
    pub(super) fn draw_orbital_resonance(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 5: Prism Lattice — Clean 8-fold symmetrical stained-glass crystal
    /// geometry with quantized cover-harmonized palette and crisp beat-lit facets.
    pub(super) fn draw_prism_lattice(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 10: Black Hole — Relativistic accretion disk, gravitational lensing ring, orbiting stars.
    pub(super) fn draw_black_hole(&mut self, cover_colors: [[u8; 3]; 2]) {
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
    pub(super) fn draw_plasma_vortex(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 13: DNA Helix — Rotating 3D double helix with FFT base-pair rungs.
    pub(super) fn draw_dna_helix(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 15: Julia Fractal — Animated escape-time Julia set dancing to bass & mid.
    pub(super) fn draw_julia_fractal(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 17: Pulsar Star — Spinning neutron star with twin lighthouse beams & dipole field arcs.
    pub(super) fn draw_pulsar_star(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 20: Wireframe Terrain — 3D flying radar mountain landscape lifted by the 16-band FFT.
    pub(super) fn draw_wireframe_terrain(&mut self, cover_colors: [[u8; 3]; 2]) {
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
    pub(super) fn draw_hex_hive(&mut self, cover_colors: [[u8; 3]; 2]) {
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
    pub(super) fn draw_starfield_warp(&mut self, cover_colors: [[u8; 3]; 2]) {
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

    /// Preset 24: Laser Arena — Sweeping concert laser fans, volumetric haze & bouncing crowd.
    pub(super) fn draw_laser_arena(&mut self, cover_colors: [[u8; 3]; 2]) {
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
    pub(super) fn draw_quantum_hourglass(&mut self, cover_colors: [[u8; 3]; 2]) {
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
    pub(super) fn draw_neon_spirograph(&mut self, cover_colors: [[u8; 3]; 2]) {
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
}
