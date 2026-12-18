//! Deterministic headless performance benchmark harness for LG webOS 3.5 (Chunk 0).
//!
//! Run via:
//! `CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR=/tmp/cargo-target CARGO_PROFILE_DEV_DEBUG=0 cargo test --no-default-features --features webos --lib platform::webos::perf_bench::baseline_all_scenarios -- --nocapture`

use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use crate::eq::{EqSettings, Processor as EqProcessor, SharedEq};
use crate::limiter::LimiterF32;
use crate::lyrics::Line as LyricLine;
use crate::platform::webos::assets::{
    DEFAULT_VRAM_BUDGET_BYTES, WebOsShowcaseInfo, WebOsTextureGuard, install_webos_theme_and_fonts,
};
use crate::platform::webos::audio::{AudioRingBuffer, RtAudioState};
use crate::platform::webos::gles_renderer::downcast_u32_indices_to_u16;
use crate::platform::webos::input::TvAction;
use crate::platform::webos::live_bridge::{
    LiveCardItem, LiveItemKind, LiveLyricsState, LiveNowPlaying, LiveSearchResults, LiveTrackItem,
};
use crate::platform::webos::tv_ui::{TvFocusId, TvPage, TvUiState, render_tv_ui};
use crate::resample::Resampler;

const WARMUP_FRAMES: usize = 5;
const MEASURE_FRAMES: usize = 40;
const SCREEN_W: f32 = 1280.0;
const SCREEN_H: f32 = 720.0;

#[derive(Debug, Clone)]
struct ScenarioMetrics {
    name: &'static str,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
    fps_p95: f64,
    draw_calls: u32,
    triangles: u32,
    extra_label: Option<(&'static str, f64)>,
}

impl ScenarioMetrics {
    fn from_samples(
        name: &'static str,
        mut times_ms: Vec<f64>,
        draw_calls: u32,
        triangles: u32,
        extra_label: Option<(&'static str, f64)>,
    ) -> Self {
        times_ms.sort_by(f64::total_cmp);
        let p50_ms = percentile(&times_ms, 50.0);
        let p95_ms = percentile(&times_ms, 95.0);
        let p99_ms = percentile(&times_ms, 99.0);
        let max_ms = times_ms.last().copied().unwrap_or(0.0);
        let fps_p95 = if p95_ms > 0.0 { 1000.0 / p95_ms } else { 0.0 };
        Self {
            name,
            p50_ms,
            p95_ms,
            p99_ms,
            max_ms,
            fps_p95,
            draw_calls,
            triangles,
            extra_label,
        }
    }

    fn to_json_entry(&self) -> String {
        let extra = match self.extra_label {
            Some((k, v)) => format!(",\"{k}\":{v:.3}"),
            None => String::new(),
        };
        format!(
            "\"{}\":{{\"p50_ms\":{:.3},\"p95_ms\":{:.3},\"p99_ms\":{:.3},\"max_ms\":{:.3},\"fps_p95\":{:.2},\"draw_calls\":{},\"triangles\":{}{}}}",
            self.name,
            self.p50_ms,
            self.p95_ms,
            self.p99_ms,
            self.max_ms,
            self.fps_p95,
            self.draw_calls,
            self.triangles,
            extra
        )
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * (sorted.len() as f64)).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

fn make_raw_input(frame_idx: usize) -> egui::RawInput {
    let mut raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(SCREEN_W, SCREEN_H),
        )),
        time: Some(frame_idx as f64 / 60.0),
        max_texture_side: Some(2048),
        ..Default::default()
    };
    if let Some(vp) = raw.viewports.get_mut(&egui::ViewportId::ROOT) {
        vp.native_pixels_per_point = Some(1.0);
    }
    raw
}

fn count_primitives(primitives: &[egui::ClippedPrimitive]) -> (u32, u32) {
    let mut draw_calls = 0_u32;
    let mut triangles = 0_u32;
    for prim in primitives {
        if let egui::epaint::Primitive::Mesh(mesh) = &prim.primitive {
            draw_calls = draw_calls.saturating_add(1);
            triangles = triangles.saturating_add((mesh.indices.len() / 3) as u32);
        }
    }
    (draw_calls, triangles)
}

fn make_tracks(count: usize) -> Vec<LiveTrackItem> {
    (0..count)
        .map(|i| LiveTrackItem {
            uri: format!("spotify:track:bench{i:06}"),
            title: format!("Benchmark Track #{i:04} — Midnight Pulse"),
            artist: format!("Artist Group {}", i % 40),
            album: format!("Album Volume {}", i % 25),
            duration_ms: 180_000 + ((i as u32 % 120) * 1_000),
            image_url: None,
        })
        .collect()
}

fn make_cards(count: usize, kind: LiveItemKind, prefix: &str) -> Vec<LiveCardItem> {
    (0..count)
        .map(|i| LiveCardItem {
            id: format!("{prefix}_{i:04}"),
            uri: format!("spotify:{prefix}:bench{i:06}"),
            title: format!("{prefix} #{i:02} — Curated Mix"),
            subtitle: format!("{} tracks", 12 + (i % 60)),
            image_url: None,
            kind,
        })
        .collect()
}

fn make_base_ui_state() -> TvUiState {
    let mut state = TvUiState::default();
    state.live.signed_in = true;
    state.live.display_name = Some("Bench User".to_string());
    state.live.home_cards = Arc::new(make_cards(16, LiveItemKind::Playlist, "playlist"));
    state.live.home_made_for_you = Arc::new(make_cards(8, LiveItemKind::Playlist, "mix"));
    state.live.home_top_mixes = Arc::new(make_cards(8, LiveItemKind::Playlist, "topmix"));
    state.live.home_recently_played = Arc::new(make_cards(8, LiveItemKind::Album, "recent"));
    state.live.home_new_releases = Arc::new(make_cards(8, LiveItemKind::Album, "newrel"));
    state.live.home_top_artists = Arc::new(make_cards(12, LiveItemKind::Artist, "artist"));
    state.live.home_top_tracks = Arc::new(make_tracks(10));
    state.live.playlists = Arc::new(make_cards(200, LiveItemKind::Playlist, "playlist"));
    state.live.albums = Arc::new(make_cards(24, LiveItemKind::Album, "album"));
    state.live.artists = Arc::new(make_cards(24, LiveItemKind::Artist, "artist"));
    let tracks = Arc::new(make_tracks(2000));
    state.live.saved_tracks = Arc::clone(&tracks);
    state.live.saved_tracks_total = 2000;
    state.live.active_tracks = Arc::clone(&tracks);
    state.live.active_context_kind = Some(LiveItemKind::LikedSongs);
    state.live.active_list_title = "Liked Songs".to_string();
    state.live.active_list_subtitle = "2000 tracks".to_string();
    state.live.now_playing = Some(LiveNowPlaying {
        uri: Some("spotify:track:bench000001".to_string()),
        title: "Rosewood (Live at 80 FPS)".to_string(),
        artist: "Bonobo".to_string(),
        album: "Fragments".to_string(),
        duration_ms: 245_000,
        position_ms: 83_000,
        is_playing: true,
        local_audio_active: true,
        status_hint: None,
        image_url: None,
    });
    state.is_playing = true;
    state.progress_secs = 83;
    state
}

fn run_ui_scenario(
    name: &'static str,
    mut state: TvUiState,
    mut per_frame: impl FnMut(usize, &mut TvUiState),
) -> ScenarioMetrics {
    let egui_ctx = egui::Context::default();
    let palette = install_webos_theme_and_fonts(&egui_ctx, 2048);
    let guard = WebOsTextureGuard::new(2048, DEFAULT_VRAM_BUDGET_BYTES);
    let info = WebOsShowcaseInfo {
        gles_version: (2, 0),
        gl_vendor: "ARM",
        gl_renderer: "Mali-400 MP",
        lan_url: "http://127.0.0.1:8787/",
        guard: &guard,
    };

    let mut times_ms = Vec::with_capacity(MEASURE_FRAMES);
    let mut sum_draws = 0_u64;
    let mut sum_tris = 0_u64;

    for frame in 0..(WARMUP_FRAMES + MEASURE_FRAMES) {
        per_frame(frame, &mut state);
        state.tick(1.0 / 60.0);
        let raw_input = make_raw_input(frame);

        let t0 = Instant::now();
        let mut full_output = egui_ctx.run_ui(raw_input, |ui| {
            render_tv_ui(ui, &palette, &info, &mut state);
        });
        let primitives = egui_ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
        full_output.textures_delta.clear();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let (draws, tris) = count_primitives(&primitives);
        black_box((draws, tris));

        if frame >= WARMUP_FRAMES {
            times_ms.push(elapsed_ms);
            sum_draws += u64::from(draws);
            sum_tris += u64::from(tris);
        }
    }

    let avg_draws = (sum_draws / MEASURE_FRAMES as u64) as u32;
    let avg_tris = (sum_tris / MEASURE_FRAMES as u64) as u32;
    ScenarioMetrics::from_samples(name, times_ms, avg_draws, avg_tris, None)
}

fn bench_a_playlist_2000_scroll() -> ScenarioMetrics {
    let mut state = make_base_ui_state();
    state.page = TvPage::Playlist;
    state.focus = TvFocusId::GridCard(0);
    run_ui_scenario("A_playlist_2000_scroll", state, |_frame, st| {
        st.handle_action(TvAction::Down);
    })
}

fn bench_b_fullscreen_player_active() -> ScenarioMetrics {
    let mut state = make_base_ui_state();
    state.player_open = true;
    state.player_sheet_progress = 1.0;
    state.target_progress = 1.0;
    state.focus = TvFocusId::PlayerPlayPause;
    state.track_trans_progress = 0.25;
    state.live.queue_tracks = Arc::new(make_tracks(12));
    state.live.queue_index = 0;
    run_ui_scenario("B_fullscreen_player_active", state, |frame, st| {
        if let Some(ref mut np) = st.live.now_playing {
            np.position_ms = 239_000 + (frame as u32) * 120;
        }
        if frame % 12 == 0 {
            st.track_trans_progress = 0.0;
        }
    })
}

fn bench_c_fullscreen_lyrics_120() -> ScenarioMetrics {
    let mut state = make_base_ui_state();
    state.player_open = true;
    state.player_sheet_progress = 1.0;
    state.target_progress = 1.0;
    state.lyrics_open = true;
    state.lyrics_following = true;
    state.focus = TvFocusId::PlayerPanel;

    let lines: Vec<LyricLine> = (0..120)
        .map(|i| LyricLine {
            at_ms: Some((i as u32) * 2_000),
            text: format!("Line {i:03} — Streaming through the neon midnight horizon"),
        })
        .collect();
    state.live.lyrics = LiveLyricsState {
        uri: Some("spotify:track:bench000001".to_string()),
        loading: false,
        source: Some("bench".to_string()),
        synced: true,
        instrumental: false,
        lines: Arc::new(lines),
        error: None,
    };

    run_ui_scenario("C_fullscreen_lyrics_120", state, |frame, st| {
        let pos_ms = 10_000 + (frame as u32) * 1_500;
        if let Some(ref mut np) = st.live.now_playing {
            np.position_ms = pos_ms;
        }
        st.playback_pos_anchor_ms = pos_ms;
        st.playback_pos_displayed_ms = pos_ms;
        if frame % 4 == 0 {
            st.handle_action(TvAction::Down);
        }
    })
}

fn bench_d_milkdrop_visualizer_heavy() -> ScenarioMetrics {
    // Worst-case CPU presets: PrismLattice(5), BlackHole(10), MagmaRift(18), Julia(15)
    const WORST_PRESETS: [usize; 4] = [5, 10, 18, 15];
    let mut state = make_base_ui_state();
    state.player_open = true;
    state.player_sheet_progress = 1.0;
    state.target_progress = 1.0;
    state.visualizer_open = true;
    state.visualizer.switch_to(WORST_PRESETS[0]);

    run_ui_scenario("D_milkdrop_visualizer_heavy", state, |frame, st| {
        if frame >= WARMUP_FRAMES {
            let measured_idx = frame - WARMUP_FRAMES;
            if measured_idx % 10 == 0 {
                let preset = WORST_PRESETS[(measured_idx / 10) % WORST_PRESETS.len()];
                st.visualizer.switch_to(preset);
            }
        }
    })
}

fn bench_e_screen_switching() -> ScenarioMetrics {
    let mut state = make_base_ui_state();
    state.search_query = "bonobo".to_string();
    state.live.search = Arc::new(LiveSearchResults {
        query: "bonobo".to_string(),
        loading: false,
        error: None,
        tracks: make_tracks(20),
        artists: make_cards(8, LiveItemKind::Artist, "artist"),
        albums: make_cards(6, LiveItemKind::Album, "album"),
        playlists: make_cards(6, LiveItemKind::Playlist, "playlist"),
    });
    state.live.active_artist_followers = Some(2_450_000);
    state.live.active_artist_albums = Arc::new(make_cards(12, LiveItemKind::Album, "album"));
    state.live.active_artist_related = Arc::new(make_cards(8, LiveItemKind::Artist, "artist"));
    state.settings_category = 0; // Playback settings (skip Storage disk scan)

    const PAGES: [TvPage; 5] = [
        TvPage::Home,
        TvPage::Library,
        TvPage::Search,
        TvPage::Artist,
        TvPage::Settings,
    ];

    run_ui_scenario("E_screen_switching", state, |frame, st| {
        st.page = PAGES[frame % PAGES.len()];
        st.focus = TvFocusId::GridCard(0);
    })
}

fn bench_f_audio_dsp_1sec() -> ScenarioMetrics {
    // 1 second of stereo 44.1 kHz -> 48 kHz resample + 10-band EQ + LimiterF32 + AudioRingBuffer drain
    const IN_FRAMES: usize = 44_100;
    const CHANNELS: usize = 2;
    const CHUNK_FRAMES: usize = 1024;
    const RUNS: usize = 5;

    let mut src = Vec::with_capacity(IN_FRAMES * CHANNELS);
    for i in 0..IN_FRAMES {
        let t = i as f32 / 44_100.0;
        let l = (t * 440.0 * std::f32::consts::TAU).sin() * 0.45;
        let r = (t * 660.0 * std::f32::consts::TAU).sin() * 0.45;
        src.push(l);
        src.push(r);
    }

    let eq_settings = EqSettings {
        on: true,
        bands_db: [3.0, 2.0, 1.5, 0.5, -1.0, -0.5, 1.0, 2.0, 2.5, 3.0],
        ..EqSettings::default()
    };
    let shared_eq = SharedEq::new(std::sync::Mutex::new(eq_settings));
    let mut resampler = Resampler::new(44_100, 48_000, CHANNELS).expect("resampler 44.1k->48k");
    let mut eq_proc = EqProcessor::prepared(shared_eq, 48_000);
    let mut limiter = LimiterF32::new(48_000.0);
    let ring = AudioRingBuffer::with_capacity(131_072);
    let rt = RtAudioState::new(48_000);

    let mut resampled = Vec::with_capacity(CHUNK_FRAMES * CHANNELS * 2);
    let mut s16_in = Vec::with_capacity(CHUNK_FRAMES * CHANNELS * 2);
    let mut s16_out = vec![0_i16; 2048 * CHANNELS];
    let mut times_ms = Vec::with_capacity(RUNS);

    for run in 0..(1 + RUNS) {
        resampler.reset();
        eq_proc.reset();
        limiter.reset();
        ring.clear();

        let t0 = Instant::now();
        for chunk in src.chunks(CHUNK_FRAMES * CHANNELS) {
            resampled.clear();
            resampler.process_into(chunk, &mut resampled);
            eq_proc.process_f32(&mut resampled);
            limiter.process_f32(&mut resampled, 1.0);

            s16_in.clear();
            s16_in.extend(
                resampled
                    .iter()
                    .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16),
            );
            let _ = ring.push_s16(&s16_in);
            while ring.len() >= s16_out.len() {
                ring.drain_into_with_rt(&mut s16_out, &rt);
                black_box(&s16_out);
            }
        }
        if !ring.is_empty() {
            ring.drain_into_with_rt(&mut s16_out, &rt);
            black_box(&s16_out);
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if run >= 1 {
            times_ms.push(elapsed_ms);
        }
    }

    let mut sorted = times_ms.clone();
    sorted.sort_by(f64::total_cmp);
    let p95 = percentile(&sorted, 95.0);
    let cpu_core_pct = p95 / 10.0; // ms per 1000 ms of audio -> % of 1 core
    ScenarioMetrics::from_samples(
        "F_audio_dsp_1sec",
        times_ms,
        0,
        0,
        Some(("cpu_core_pct", cpu_core_pct)),
    )
}

fn bench_g_gles_u32_downcast_60_draws() -> ScenarioMetrics {
    const DRAWS_PER_FRAME: usize = 60;
    const INDICES_PER_DRAW: usize = 1_200;

    let mut raw_u32_bytes = Vec::with_capacity(INDICES_PER_DRAW * 4);
    for i in 0..INDICES_PER_DRAW {
        raw_u32_bytes.extend_from_slice(&((i % 4096) as u32).to_ne_bytes());
    }

    let mut times_ms = Vec::with_capacity(MEASURE_FRAMES);
    for frame in 0..(WARMUP_FRAMES + MEASURE_FRAMES) {
        let t0 = Instant::now();
        let mut checksum = 0_u64;
        for _ in 0..DRAWS_PER_FRAME {
            let out = downcast_u32_indices_to_u16(black_box(&raw_u32_bytes));
            checksum = checksum.wrapping_add(out.len() as u64);
            black_box(out);
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        black_box(checksum);
        if frame >= WARMUP_FRAMES {
            times_ms.push(elapsed_ms);
        }
    }

    ScenarioMetrics::from_samples(
        "G_gles_u32_downcast_60_draws",
        times_ms,
        DRAWS_PER_FRAME as u32,
        (DRAWS_PER_FRAME * (INDICES_PER_DRAW / 3)) as u32,
        None,
    )
}

fn bench_home_7_shelves_fluid() -> ScenarioMetrics {
    let mut state = make_base_ui_state();
    state.page = TvPage::Home;
    state.focus = TvFocusId::GridCard(8);
    run_ui_scenario("H1_home_7_shelves_fluid", state, |frame, st| {
        if frame % 3 == 0 {
            st.handle_action(TvAction::Down);
        } else {
            st.handle_action(TvAction::Right);
        }
    })
}

fn bench_library_200_playlists() -> ScenarioMetrics {
    let mut state = make_base_ui_state();
    state.page = TvPage::Library;
    state.focus = TvFocusId::GridCard(0);
    run_ui_scenario("H2_library_200_playlists", state, |frame, st| {
        if frame % 2 == 0 {
            st.handle_action(TvAction::Down);
        } else {
            st.handle_action(TvAction::Right);
        }
    })
}

fn bench_artist_50_discog_4cat() -> ScenarioMetrics {
    let mut state = make_base_ui_state();
    state.page = TvPage::Artist;
    state.focus = TvFocusId::GridCard(11);
    state.live.active_artist_followers = Some(3_850_000);
    state.live.active_artist_genres =
        vec!["electronic".into(), "downtempo".into(), "ambient".into()];
    let mut disc = Vec::with_capacity(50);
    for i in 0..50 {
        let label = match i % 4 {
            0 => "2024 · Альбом",
            1 => "2023 · Сингл",
            2 => "2022 · Мини-альбом",
            _ => "2021 · Сборник",
        };
        disc.push(LiveCardItem {
            id: format!("disc_{i:02}"),
            uri: format!("spotify:album:disc{i:04}"),
            title: format!("Release #{i:02} — Horizon"),
            subtitle: label.to_string(),
            image_url: None,
            kind: LiveItemKind::Album,
        });
    }
    state.live.active_artist_albums = Arc::new(disc);
    state.live.active_artist_related = Arc::new(make_cards(5, LiveItemKind::Artist, "rel"));
    run_ui_scenario("H3_artist_50_discog_4cat", state, |frame, st| {
        st.artist_disc_filter = (frame % 4) as u8;
        st.handle_action(TvAction::Down);
    })
}

fn bench_search_heavy_kb() -> ScenarioMetrics {
    let mut state = make_base_ui_state();
    state.page = TvPage::Search;
    state.search_query = "bonobo".to_string();
    state.search_kb_open = true;
    state.live.search = Arc::new(LiveSearchResults {
        query: "bonobo".to_string(),
        loading: false,
        error: None,
        tracks: make_tracks(20),
        artists: make_cards(8, LiveItemKind::Artist, "artist"),
        albums: make_cards(6, LiveItemKind::Album, "album"),
        playlists: make_cards(6, LiveItemKind::Playlist, "playlist"),
    });
    run_ui_scenario("H4_search_heavy_kb", state, |_frame, st| {
        st.handle_action(TvAction::Right);
    })
}

fn bench_h5_track_switch_and_menu() -> ScenarioMetrics {
    let mut state = make_base_ui_state();
    state.player_open = true;
    state.player_sheet_progress = 1.0;
    state.target_progress = 1.0;
    state.focus = TvFocusId::PlayerPlayPause;
    run_ui_scenario("H5_track_switch_menu", state, |frame, st| {
        if let Some(ref mut np) = st.live.now_playing {
            np.position_ms = ((frame as u32) * 500) % np.duration_ms.max(1);
            if frame % 8 == 0 {
                np.uri = Some(format!("spotify:track:bench{:06}", frame % 20));
                np.title = format!("Switched Track #{frame}");
            }
        }
        if frame == 10 {
            st.handle_action(TvAction::ContextMenu);
        } else if frame > 10 && frame < 18 {
            st.handle_action(TvAction::Down);
        } else if frame == 18 {
            st.handle_action(TvAction::Back);
        }
    })
}

#[test]
fn baseline_all_scenarios() {
    let results = [
        bench_home_7_shelves_fluid(),
        bench_a_playlist_2000_scroll(),
        bench_library_200_playlists(),
        bench_artist_50_discog_4cat(),
        bench_search_heavy_kb(),
        bench_b_fullscreen_player_active(),
        bench_c_fullscreen_lyrics_120(),
        bench_d_milkdrop_visualizer_heavy(),
        bench_e_screen_switching(),
        bench_h5_track_switch_and_menu(),
        bench_f_audio_dsp_1sec(),
        bench_g_gles_u32_downcast_60_draws(),
    ];

    for r in &results {
        println!(
            "{:<30} p50={:7.3}ms  p95={:7.3}ms  p99={:7.3}ms  max={:7.3}ms  fps_p95={:7.2}  draws={:4}  tris={:6}",
            r.name, r.p50_ms, r.p95_ms, r.p99_ms, r.max_ms, r.fps_p95, r.draw_calls, r.triangles
        );
    }

    let entries: Vec<String> = results.iter().map(ScenarioMetrics::to_json_entry).collect();
    println!("PERF_BENCH_JSON:{{{}}}", entries.join(","));
}
