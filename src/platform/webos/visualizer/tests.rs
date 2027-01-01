use super::*;

#[test]
fn all_29_pixel_milkdrop_presets_render_rich_distinct_frames_and_crossfade() {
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
                (i as u64 + 1) * (u64::from(c.r()) + u64::from(c.g()) * 3 + u64::from(c.b()) * 7)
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
    let out_dir =
        std::path::PathBuf::from(std::env::temp_dir().join("spotifast_webos_visualizer_frames"));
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
