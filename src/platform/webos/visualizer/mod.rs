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
pub const PRESET_COUNT: usize = 29;

mod analysis;
mod canvas;
mod presets_cosmic;
mod presets_retro;
mod presets_scenic;

#[cfg(test)]
mod tests;

pub use analysis::AudioAnalysis;
use canvas::*;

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
}
