//! End-to-End Audio Pipeline Stress & Soak Test Suite for LG webOS 3.5.
//!
//! Exercises all 4 webOS audio subsystems together under sustained multi-threaded
//! load:
//! 1. `platform::webos::audio` (`WebOsAudioSink`, `AudioRingBuffer`, `AudioTap`,
//!    `RtAudioState`, `AudioFocusController`, `EqProcessor`, `LimiterF32`)
//! 2. `platform::webos::player_engine` (`WebOsPlaybackEngine`, `GaplessQueueController`,
//!    `SoloistEngine`, `StateNotify`)
//! 3. `platform::webos::local_files` (`LocalFileDecoder`, `UniversalResampler`,
//!    `scan_local_folder`, diacritic UTF-8 paths)
//! 4. `platform::webos::storage_cache` (`AudioCacheManager`, `StorageUsageTracker`,
//!    `CacheQuotaPolicy`, live `librespot_core::cache::Cache` coherence)
#![cfg(feature = "webos")]

use std::collections::HashSet;
use std::f32::consts::TAU;
use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::time::{Duration, Instant, SystemTime};

use librespot_core::file_id::FileId;
use librespot_core::spotify_uri::SpotifyUri;
use librespot_playback::audio_backend::Sink;
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use librespot_playback::player::PlayerEvent;

use spotifast::eq::{self, Processor as EqProcessor, SharedEq};
use spotifast::limiter::LimiterF32;
use spotifast::paths::AppDirs;
use spotifast::platform::webos::audio::{
    AudioRingBuffer, AudioRuntimeBus, AudioTap, DEFAULT_BUFFER_SAMPLES, QUEUE_AHEAD_SAMPLES,
    RtAudioState, SOURCE_SAMPLE_RATE, WEBOS_CHANNELS, WEBOS_SAMPLE_RATE, WebOsAudioOutput,
    WebOsAudioSink, f32_to_s16,
};
use spotifast::platform::webos::local_files::{
    LocalFileDecoder, TV_TARGET_SAMPLE_RATE, UniversalResampler, scan_local_folder,
};
use spotifast::platform::webos::player_engine::{
    EngineConfig, LocalState, Playback, PlaybackBackend, PlaybackCommand, RepeatMode,
    SoloistEngine, WebOsPlaybackEngine,
};
use spotifast::platform::webos::storage_cache::{
    AudioCacheManager, CacheQuotaPolicy, ClearCacheError, StorageSize, StorageSnapshot,
    StorageUsageTracker, measure_path,
};

struct TempSandbox {
    root: PathBuf,
}

impl TempSandbox {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "spotifast-webos-stress-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn dirs(&self) -> AppDirs {
        let data = self.root.join("data");
        AppDirs {
            config: data.clone(),
            state: data,
            cache: self.root.join("cache"),
        }
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Writes a valid 16-bit stereo PCM WAV file containing a sine wave at `sample_rate`.
fn write_stereo_wav(path: &Path, sample_rate: u32, duration_ms: u32, freq_hz: f32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let num_channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let frames = ((u64::from(sample_rate) * u64::from(duration_ms)) / 1_000).max(64) as usize;
    let byte_rate = sample_rate * u32::from(num_channels) * u32::from(bits_per_sample / 8);
    let block_align = num_channels * (bits_per_sample / 8);
    let data_bytes = (frames * usize::from(block_align)) as u32;
    let riff_size = 36 + data_bytes;

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1_u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&num_channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());

    let amp = 0.45_f32;
    for i in 0..frames {
        let phase = TAU * freq_hz * (i as f32) / (sample_rate as f32);
        let sample = (phase.sin() * amp * 32_767.0) as i16;
        let bytes = sample.to_le_bytes();
        out.extend_from_slice(&bytes);
        out.extend_from_slice(&bytes);
    }
    fs::write(path, out).unwrap();
}

fn test_eq_enabled() -> SharedEq {
    let shared = eq::shared();
    if let Ok(mut guard) = shared.lock() {
        guard.on = true;
        guard.preamp_db = 1.5;
        guard.bands_db[0] = 2.0;
        guard.bands_db[4] = -1.5;
        guard.bands_db[8] = 1.0;
    }
    shared
}

fn spotify_track_uri(index: usize) -> SpotifyUri {
    let base62 = format!("{index:022}");
    SpotifyUri::from_uri(&format!("spotify:track:{base62}")).expect("valid track uri")
}

// ===========================================================================
// 1. Continuous Playback & Gapless Soak (Multi-threaded)
// ===========================================================================

#[test]
fn stress_continuous_playback_and_gapless_soak() {
    // --- Part A: Full `WebOsAudioSink` soak with EQ + Limiter + Resampler + AudioTap ---
    let eq = test_eq_enabled();
    let tap = AudioTap::new();
    let mut sink = WebOsAudioSink::with_output(
        WebOsAudioOutput::headless_with_bus(AudioRuntimeBus::new()),
        eq,
    )
    .with_tap(Arc::clone(&tap));
    sink.start().expect("sink start");

    let stop_tap_reader = Arc::new(AtomicBool::new(false));
    let tap_reads = Arc::new(AtomicUsize::new(0));
    let tap_non_finite = Arc::new(AtomicUsize::new(0));

    let tap_reader_handle = {
        let tap = Arc::clone(&tap);
        let stop = Arc::clone(&stop_tap_reader);
        let reads = Arc::clone(&tap_reads);
        let non_finite = Arc::clone(&tap_non_finite);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let win = tap.window(512, 0);
                if win.iter().any(|s| !s.is_finite()) {
                    non_finite.fetch_add(1, Ordering::Relaxed);
                }
                reads.fetch_add(1, Ordering::Relaxed);
                std::thread::yield_now();
            }
        })
    };

    let mut converter = Converter::new(None);
    let quantum_frames = usize::from(DEFAULT_BUFFER_SAMPLES);
    let quantum_samples = quantum_frames * WEBOS_CHANNELS;
    let mut quantum = vec![0_i16; quantum_samples];

    let freq_hz = 440.0_f64;
    let packet_frames = 1_024_usize;
    let tracks = 5_usize;
    let packets_per_track = 25_usize; // ~2.9s of continuous 44.1 kHz audio across 5 tracks

    let mut sample_index: u64 = 0;
    let mut total_drained_frames: u64 = 0;
    let mut prev_left: Option<i16> = None;
    let mut max_delta_after_fade: i32 = 0;
    let mut boundary_max_delta: i32 = 0;
    let mut prefilled = false;
    let mut settled_frames: u64 = 0;

    for track in 0..tracks {
        if track > 0 {
            let before_boundary_left = prev_left;
            sink.mark_track_boundary();
            // Drain one quantum right across the boundary and measure discontinuity.
            if sink.output().ring().len() >= quantum_samples {
                sink.output().drain_rt_callback(&mut quantum);
                total_drained_frames += quantum_frames as u64;
                if let Some(prev) = before_boundary_left {
                    let delta = (i32::from(quantum[0]) - i32::from(prev)).abs();
                    boundary_max_delta = boundary_max_delta.max(delta);
                }
                prev_left = Some(quantum[quantum_samples - 2]);
            }
        }

        for _ in 0..packets_per_track {
            let mut interleaved = Vec::with_capacity(packet_frames * WEBOS_CHANNELS);
            for _ in 0..packet_frames {
                let phase = std::f64::consts::TAU * freq_hz * (sample_index as f64)
                    / f64::from(SOURCE_SAMPLE_RATE);
                let val = 0.4 * phase.sin();
                interleaved.push(val);
                interleaved.push(val);
                sample_index += 1;
            }

            sink.write(AudioPacket::Samples(interleaved), &mut converter)
                .expect("sink write");

            if !prefilled && sink.output().ring().len() >= QUEUE_AHEAD_SAMPLES {
                prefilled = true;
            }
            while prefilled && sink.output().ring().len() >= QUEUE_AHEAD_SAMPLES {
                sink.output().drain_rt_callback(&mut quantum);
                total_drained_frames += quantum_frames as u64;
                // Skip the initial 15ms fade-in ramp when checking steady-state smoothness.
                if settled_frames > 1_024 {
                    for frame in quantum.as_chunks::<2>().0 {
                        if let Some(prev) = prev_left {
                            let delta = (i32::from(frame[0]) - i32::from(prev)).abs();
                            max_delta_after_fade = max_delta_after_fade.max(delta);
                        }
                        prev_left = Some(frame[0]);
                    }
                } else {
                    prev_left = Some(quantum[quantum_samples - 2]);
                }
                settled_frames += quantum_frames as u64;
            }
        }
    }

    // Drain remaining whole quanta without underflowing.
    while sink.output().ring().len() >= quantum_samples {
        sink.output().drain_rt_callback(&mut quantum);
        total_drained_frames += quantum_frames as u64;
    }

    stop_tap_reader.store(true, Ordering::Release);
    tap_reader_handle.join().expect("tap reader thread");

    let telem = sink.telemetry();
    assert_eq!(telem.underrun_callbacks, 0, "zero underruns after prefill");
    assert_eq!(telem.dropped_samples, 0, "zero dropped samples");
    assert_eq!(telem.track_boundaries, (tracks - 1) as u64);
    assert_eq!(
        telem.played_frames, total_drained_frames,
        "exact played_frames continuity"
    );
    assert!(telem.played_frames > 100_000, "sustained playback occurred");
    assert_eq!(
        tap_non_finite.load(Ordering::Relaxed),
        0,
        "AudioTap must never yield NaN or Inf"
    );
    assert!(
        tap_reads.load(Ordering::Relaxed) > 0,
        "concurrent AudioTap reader stayed lock-free and active"
    );
    // 440 Hz @ 48 kHz with ~0.4–0.6 amplitude has max theoretical step ~1200–2500;
    // any click/discontinuity would jump >10_000.
    assert!(
        boundary_max_delta < 4_500,
        "gapless track boundary must be click-free (delta={boundary_max_delta})"
    );
    assert!(
        max_delta_after_fade < 4_500,
        "continuous signal must have bounded sample-to-sample delta (delta={max_delta_after_fade})"
    );

    // --- Part B: True 2-thread SPSC ring-buffer producer/consumer soak ---
    let ring = Arc::new(AudioRingBuffer::with_capacity(131_072));
    let rt = Arc::new(RtAudioState::new(WEBOS_SAMPLE_RATE));
    let tap_mt = AudioTap::new();
    let prefill_ready = Arc::new(Barrier::new(2));
    let producer_done = Arc::new(AtomicBool::new(false));

    let total_quanta = 80_usize; // ~1.7s at 48 kHz
    let producer_ring = Arc::clone(&ring);
    let producer_tap = Arc::clone(&tap_mt);
    let producer_barrier = Arc::clone(&prefill_ready);
    let producer_done_tx = Arc::clone(&producer_done);

    let producer = std::thread::spawn(move || {
        let mut eq_proc = EqProcessor::at_rate(test_eq_enabled(), SOURCE_SAMPLE_RATE);
        let mut limiter = LimiterF32::new(SOURCE_SAMPLE_RATE as f32);
        let mut resampler =
            UniversalResampler::new(SOURCE_SAMPLE_RATE, WEBOS_SAMPLE_RATE, WEBOS_CHANNELS)
                .expect("resampler");
        let mut resampled = Vec::with_capacity(4096);
        let mut s16_buf = Vec::with_capacity(4096);

        let total_source_frames = ((total_quanta * quantum_frames) as u64
            * u64::from(SOURCE_SAMPLE_RATE))
            / u64::from(WEBOS_SAMPLE_RATE)
            + 4_096;
        let mut frame_idx = 0_u64;
        let mut signaled = false;

        while frame_idx < total_source_frames {
            let chunk = 512_usize;
            let mut pcm = Vec::with_capacity(chunk * WEBOS_CHANNELS);
            for _ in 0..chunk {
                let phase = TAU * 440.0 * (frame_idx as f32) / (SOURCE_SAMPLE_RATE as f32);
                let s = 0.4 * phase.sin();
                pcm.push(s);
                pcm.push(s);
                frame_idx += 1;
            }
            eq_proc.process_f32(&mut pcm);
            limiter.process_f32(&mut pcm, 1.0);
            producer_tap.push_stereo_f32(&pcm, 1.0);

            resampled.clear();
            resampler.process_into(&pcm, &mut resampled);
            assert!(
                resampled.iter().all(|s| s.is_finite()),
                "resampler output must be finite"
            );
            s16_buf.clear();
            s16_buf.extend(resampled.iter().copied().map(f32_to_s16));

            let mut offset = 0;
            while offset < s16_buf.len() {
                let pushed = producer_ring.push_s16(&s16_buf[offset..]);
                offset += pushed;
                if !signaled && producer_ring.len() >= QUEUE_AHEAD_SAMPLES {
                    signaled = true;
                    producer_barrier.wait();
                }
                if offset < s16_buf.len() {
                    std::thread::yield_now();
                }
            }
        }
        if !signaled {
            producer_barrier.wait();
        }
        producer_done_tx.store(true, Ordering::Release);
    });

    let consumer_ring = Arc::clone(&ring);
    let consumer_rt = Arc::clone(&rt);
    let consumer_barrier = Arc::clone(&prefill_ready);
    let consumer_done_rx = Arc::clone(&producer_done);

    let consumer = std::thread::spawn(move || {
        consumer_barrier.wait();
        let mut out = vec![0_i16; quantum_samples];
        let mut drained = 0_usize;
        while drained < total_quanta {
            if consumer_ring.len() >= quantum_samples {
                consumer_ring.drain_into_with_rt(&mut out, &consumer_rt);
                drained += 1;
            } else if consumer_done_rx.load(Ordering::Acquire) {
                break;
            } else {
                std::thread::yield_now();
            }
        }
        drained
    });

    producer.join().expect("producer thread");
    let drained_quanta = consumer.join().expect("consumer thread");

    assert_eq!(drained_quanta, total_quanta);
    assert_eq!(ring.underrun_callbacks(), 0);
    assert_eq!(ring.dropped_samples(), 0);
    assert_eq!(
        ring.played_frames(),
        (drained_quanta * quantum_frames) as u64
    );
}

// ===========================================================================
// 2. Rapid Track Switching, Seeks, Lifecycle Storms & Sample-Rate Hops
// ===========================================================================

#[test]
fn stress_rapid_track_switching_seeks_and_sample_rate_hops() {
    // --- Part A: 120+ rapid track switches, seeks, lifecycle & user_pause storms ---
    let mut engine = WebOsPlaybackEngine::new(EngineConfig::default());
    let queue: Vec<String> = (0..16).map(|i| format!("spotify:track:{i:022}")).collect();
    engine.set_queue(queue, 0);

    let mut sink = WebOsAudioSink::with_output(
        WebOsAudioOutput::headless_with_bus(AudioRuntimeBus::new()),
        eq::shared(),
    );
    sink.start().expect("sink start");
    let mut converter = Converter::new(None);
    let mut quantum = vec![0_i16; usize::from(DEFAULT_BUFFER_SAMPLES) * WEBOS_CHANNELS];

    let base_time = Instant::now();
    // Seed an active track with a 180s duration.
    let initial_id = spotify_track_uri(0);
    engine.handle_player_event(
        &PlayerEvent::PlayRequestIdChanged { play_request_id: 1 },
        base_time,
    );
    engine.handle_player_event(
        &PlayerEvent::Playing {
            play_request_id: 1,
            track_id: initial_id,
            position_ms: 10_000,
        },
        base_time,
    );

    for step in 0..120_u32 {
        let cmd = match step % 6 {
            0 => PlaybackCommand::Next,
            1 => PlaybackCommand::Previous,
            2 => PlaybackCommand::LoadUri {
                uri: format!("spotify:track:{:022}", step % 16),
                start_ms: (step * 1_234) % 180_000,
            },
            3 => PlaybackCommand::Seek((step * 4_567) % 180_000),
            4 => PlaybackCommand::TogglePlayPause,
            _ => PlaybackCommand::SetRepeat(match step % 3 {
                0 => RepeatMode::Off,
                1 => RepeatMode::Context,
                _ => RepeatMode::Track,
            }),
        };
        let _outcome = engine.execute_command(cmd).expect("command succeeds");

        // Interleave seek flushes, ducking, and background/foreground transitions.
        if step % 4 == 0 {
            let flush_gen = sink.flush_for_seek();
            sink.output().drain_rt_callback(&mut quantum);
            assert_eq!(
                sink.output().ring().consumed_flush_generation(),
                flush_gen,
                "stale audio must be flushed immediately on seek/switch"
            );
            assert!(
                quantum.iter().all(|&s| s == 0),
                "post-flush quantum must contain silence, never stale audio"
            );
        }

        if step % 5 == 0 {
            sink.set_ducking((step / 5).is_multiple_of(2));
        }

        // Verify `user_pause()` is NEVER cancelled by rapid background/foreground/write storms.
        if step % 15 == 0 {
            sink.user_pause();
            assert!(sink.output().is_user_paused());
            sink.on_lifecycle_background();
            sink.on_lifecycle_foreground();
            assert!(
                sink.output().is_user_paused(),
                "lifecycle foreground MUST NOT cancel user_pause()"
            );
            assert!(
                sink.output().is_paused(),
                "output must remain paused while user_pause is active"
            );

            // Feed a tiny packet during user pause: must keep user_pause intact!
            sink.write(AudioPacket::Samples(vec![0.25_f64; 32]), &mut converter)
                .expect("paused write");
            assert!(
                sink.output().is_user_paused(),
                "write storm MUST NOT cancel user_pause()"
            );
            sink.user_resume();
            assert!(!sink.output().is_user_paused());
        } else {
            let snap = engine.state_snapshot();
            if snap.duration_ms > 0 {
                assert!(
                    snap.position_ms <= snap.duration_ms,
                    "position_ms ({}) must be <= duration_ms ({})",
                    snap.position_ms,
                    snap.duration_ms
                );
            }
        }
    }

    // --- Part B: LocalFileDecoder sample-rate hops & diacritic UTF-8 filenames ---
    let sb = TempSandbox::new("sr-hops");
    let music_dir = sb.root.join("music");
    let cases: &[(u32, &str)] = &[
        (8_000, "Café - 8kHz.wav"),
        (44_100, "Björk - 44.1kHz.wav"),
        (48_000, "Кино - 48kHz.wav"),
        (96_000, "한국어 - 96kHz.wav"),
        (192_000, "Café - 192kHz.wav"),
        (44_056, "Björk - 44056Hz.wav"),
        (44_101, "Кино - 44101Hz.wav"),
        (44_100, "한국어 - 44100Hz.wav"),
    ];

    let mut paths = Vec::with_capacity(cases.len());
    for &(sr, filename) in cases {
        let p = music_dir.join(filename);
        write_stereo_wav(&p, sr, 120, 440.0);
        paths.push((sr, p));
    }

    let index = scan_local_folder(&music_dir);
    assert_eq!(
        index.len(),
        cases.len(),
        "all UTF-8 diacritic local files must be indexed"
    );

    let mut decode_buf = Vec::with_capacity(8_192);
    for (sr, path) in &paths {
        let mut decoder =
            LocalFileDecoder::open(path, TV_TARGET_SAMPLE_RATE).expect("open local WAV");
        assert_eq!(decoder.source_sample_rate(), *sr);
        assert_eq!(decoder.target_sample_rate(), TV_TARGET_SAMPLE_RATE);

        let duration_ms = decoder.duration_ms();
        assert!(duration_ms >= 100, "decoded duration valid for {sr} Hz");

        // Decode first chunk and verify finite stereo output.
        decode_buf.clear();
        let n = decoder
            .next_chunk_f32(&mut decode_buf)
            .expect("decode chunk");
        assert!(n > 0, "must decode non-empty PCM for {sr} Hz");
        assert!(
            decode_buf.iter().all(|s| s.is_finite()),
            "decoded/resampled PCM must be finite for {sr} Hz"
        );
        assert!(decoder.position_ms() <= duration_ms + 50);

        // Seek mid-track and verify bounded position + continued decoding.
        let seek_target = duration_ms / 2;
        decoder.seek_ms(seek_target).expect("seek local file");
        assert!(
            decoder.position_ms() <= duration_ms,
            "post-seek position_ms ({}) <= duration_ms ({}) for {sr} Hz",
            decoder.position_ms(),
            duration_ms
        );

        // Feed the sink across the sample-rate hop and drain cleanly.
        sink.flush_for_seek();
        sink.set_source_sample_rate(TV_TARGET_SAMPLE_RATE);
        let f64_samples: Vec<f64> = decode_buf
            .iter()
            .take(2_048)
            .map(|&s| f64::from(s))
            .collect();
        sink.write(AudioPacket::Samples(f64_samples), &mut converter)
            .expect("sink write after sample-rate hop");
        sink.output().drain_rt_callback(&mut quantum);
    }
}

// ===========================================================================
// 3. Network Drops, Reconnects & Stale `play_request_id` Event Storms
// ===========================================================================

#[tokio::test]
async fn stress_network_drops_reconnects_and_stale_event_storms() {
    let mut engine = WebOsPlaybackEngine::new(EngineConfig::default());

    // Attach StateNotify callback to verify high-frequency notifications never deadlock.
    let notify_count = Arc::new(AtomicUsize::new(0));
    let last_notified_playing = Arc::new(AtomicBool::new(false));
    {
        let count = Arc::clone(&notify_count);
        let playing_flag = Arc::clone(&last_notified_playing);
        engine.set_notify(Some(Arc::new(move |state: LocalState| {
            count.fetch_add(1, Ordering::Relaxed);
            playing_flag.store(state.playing, Ordering::Relaxed);
        })));
    }

    // Verify Soloist fallback contract on webOS 3.5.
    assert!(
        !SoloistEngine::supported(),
        "SoloistEngine::supported() must be false on webOS 3.5"
    );
    let (active_backend, soloist_err) = engine.request_backend(PlaybackBackend::Soloist, None);
    assert_eq!(active_backend, PlaybackBackend::Librespot);
    assert!(soloist_err.is_some());

    let queue: Vec<String> = (0..20).map(|i| format!("spotify:track:{i:022}")).collect();
    engine.set_queue(queue.clone(), 0);

    let now = Instant::now();
    let live_track_uri = spotify_track_uri(5);
    let stale_track_uri = spotify_track_uri(1);
    let unavailable_track_uri = spotify_track_uri(2);

    for cycle in 1..=60_u64 {
        let live_req = cycle * 10;
        let stale_req = live_req - 1;

        // Establish live playback for this cycle.
        engine.handle_player_event(
            &PlayerEvent::PlayRequestIdChanged {
                play_request_id: live_req,
            },
            now,
        );
        engine.handle_player_event(
            &PlayerEvent::Playing {
                play_request_id: live_req,
                track_id: live_track_uri.clone(),
                position_ms: (cycle as u32) * 1_000,
            },
            now,
        );

        let before_stale = engine.state_snapshot();
        assert!(before_stale.playing);
        assert_eq!(before_stale.play_request_id, Some(live_req));

        // Bombard engine with out-of-order stale events from superseded play_request_id!
        let stale_events = [
            PlayerEvent::Stopped {
                play_request_id: stale_req,
                track_id: stale_track_uri.clone(),
            },
            PlayerEvent::Paused {
                play_request_id: stale_req,
                track_id: stale_track_uri.clone(),
                position_ms: 0,
            },
            PlayerEvent::EndOfTrack {
                play_request_id: stale_req,
                track_id: stale_track_uri.clone(),
            },
            PlayerEvent::Unavailable {
                play_request_id: stale_req,
                track_id: unavailable_track_uri.clone(),
            },
        ];

        for stale in &stale_events {
            let action = engine.handle_player_event(stale, now);
            assert!(
                action.is_none(),
                "stale event MUST NOT trigger a gapless queue advance"
            );
        }

        // Active track & playing state MUST be completely uncorrupted by stale events!
        let after_stale = engine.state_snapshot();
        assert!(after_stale.playing, "stale events must not stop playback");
        assert_eq!(after_stale.playback, Playback::Playing);
        assert_eq!(after_stale.track_uri, before_stale.track_uri);
        assert_eq!(after_stale.play_request_id, Some(live_req));

        // Live TimeToPreloadNextTrack should resolve cleanly from the intact queue.
        let _preload_action = engine.handle_player_event(
            &PlayerEvent::TimeToPreloadNextTrack {
                play_request_id: live_req,
                track_id: live_track_uri.clone(),
            },
            now,
        );

        // Simulate abrupt network drop + Disconnect + Reconnect request.
        engine.handle_player_event(
            &PlayerEvent::SessionDisconnected {
                connection_id: format!("conn-{cycle}"),
                user_name: "webos_tv".into(),
            },
            now,
        );
        let _ = engine
            .execute_command(PlaybackCommand::Disconnect)
            .expect("disconnect command");
        let saved = engine
            .interrupted_snapshot()
            .expect("interrupted playback snapshot must be preserved on disconnect");
        assert!(saved.track_uri.is_some());

        let reconnect_outcome = engine
            .execute_command(PlaybackCommand::Reconnect)
            .expect("reconnect command");
        assert!(reconnect_outcome.reconnect_required);

        // Verify queue survived every single drop/reconnect cycle intact!
        assert_eq!(engine.queue_snapshot(), queue);

        tokio::task::yield_now().await;
    }

    assert!(
        notify_count.load(Ordering::Relaxed) >= 60,
        "StateNotify must fire reliably across all cycles without deadlock"
    );
    assert_eq!(
        engine.request_backend(PlaybackBackend::Soloist, None).0,
        PlaybackBackend::Librespot
    );
}

// ===========================================================================
// 4. Audio Cache Overflow, ENOSPC Emergency Eviction & Concurrent Clears
// ===========================================================================

#[test]
fn stress_audio_cache_overflow_enospc_and_concurrent_clears() {
    let sb = TempSandbox::new("cache-overflow");
    let dirs = sb.dirs();

    // Seed persistent credentials & settings that MUST NEVER be touched.
    fs::create_dir_all(dirs.credentials_dir()).unwrap();
    fs::write(dirs.credentials_dir().join("oauth.sealed"), b"sealed-oauth").unwrap();
    fs::write(
        dirs.config.join("settings.json"),
        b"{\"audio_cache_mb\":128}",
    )
    .unwrap();

    // Open live librespot Cache with 256 KB ceiling so all 160 flood files +
    // protected track land on disk, then tighten AudioCacheManager to 64 KB
    // to force aggressive LRU eviction through our quota manager.
    let quota_bytes = 64 * 1024_u64;
    let mut mgr_init =
        AudioCacheManager::new(dirs.clone(), CacheQuotaPolicy::with_exact_bytes(256 * 1024));
    let live_cache = Arc::new(
        mgr_init
            .make_librespot_cache()
            .unwrap()
            .expect("live librespot cache"),
    );
    mgr_init.set_policy(CacheQuotaPolicy::with_exact_bytes(quota_bytes));
    let mgr = Arc::new(mgr_init);

    // Flood the live cache with 160 files (~160 KB > 64 KB quota) with staggered mtimes.
    for i in 2_u16..162 {
        let mut raw = [0_u8; 20];
        raw[0] = (i >> 8) as u8;
        raw[1] = (i & 0xFF) as u8;
        raw[19] = 0x5A;
        let id = FileId::from_raw(&raw);
        let payload = vec![(i & 0xFF) as u8; 1_024];
        live_cache
            .save_file(id, &mut Cursor::new(payload))
            .expect("flood save_file");
        if let Some(p) = live_cache.file_path(id)
            && let Ok(f) = fs::File::options().write(true).open(&p)
        {
            let _ =
                f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(10_000 + u64::from(i)));
        }
    }

    // Save the actively playing protected track file (~2 KB) and give it the
    // OLDEST mtime so LRU would evict it first if `protected_files` were ignored!
    let protected_id = FileId::from_raw(&[0x01; 20]);
    live_cache
        .save_file(protected_id, &mut Cursor::new(vec![0xAB; 2_048]))
        .unwrap();
    let protected_path = live_cache
        .file_path(protected_id)
        .expect("protected file path");
    fs::File::options()
        .write(true)
        .open(&protected_path)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000))
        .unwrap();
    let mut protected_set = HashSet::new();
    protected_set.insert(protected_path.clone());
    let protected_set = Arc::new(protected_set);

    // Spawn concurrent stress threads: LRU enforcer, ENOSPC emergency evictor,
    // concurrent clear_audio_cache racers, safe cache writer, and StorageUsageTracker.
    let start_barrier = Arc::new(Barrier::new(5));

    let t_lru = {
        let mgr = Arc::clone(&mgr);
        let cache = Arc::clone(&live_cache);
        let prot = Arc::clone(&protected_set);
        let barrier = Arc::clone(&start_barrier);
        std::thread::spawn(move || {
            barrier.wait();
            for _ in 0..10 {
                let report = mgr
                    .enforce_quota_with_protected(Some(&cache), &prot)
                    .expect("enforce_quota");
                assert!(report.quota_satisfied);
            }
        })
    };

    let t_enospc = {
        let mgr = Arc::clone(&mgr);
        let cache = Arc::clone(&live_cache);
        let prot = Arc::clone(&protected_set);
        let barrier = Arc::clone(&start_barrier);
        std::thread::spawn(move || {
            barrier.wait();
            let err = io::Error::new(io::ErrorKind::StorageFull, "simulated ENOSPC");
            for _ in 0..8 {
                let report = mgr
                    .handle_write_error(&err, Some(&cache), &prot)
                    .expect("ENOSPC handled")
                    .expect("emergency_evict");
                assert!(report.emergency);
            }
        })
    };

    let t_clear = {
        let mgr = Arc::clone(&mgr);
        let cache = Arc::clone(&live_cache);
        let prot = Arc::clone(&protected_set);
        let barrier = Arc::clone(&start_barrier);
        std::thread::spawn(move || {
            barrier.wait();
            for _ in 0..8 {
                match mgr.clear_audio_cache(Some(&cache), &prot, None) {
                    Ok(_) | Err(ClearCacheError::AlreadyInProgress) => {}
                    Err(other) => panic!("unexpected clear error: {other}"),
                }
            }
        })
    };

    let t_writer = {
        let mgr = Arc::clone(&mgr);
        let cache = Arc::clone(&live_cache);
        let prot = Arc::clone(&protected_set);
        let barrier = Arc::clone(&start_barrier);
        std::thread::spawn(move || {
            barrier.wait();
            for i in 0..12 {
                let rel = PathBuf::from(format!("scratch/file_{i}.tmp"));
                mgr.write_cache_file_with_enospc_recovery(&rel, &[0x42; 512], Some(&cache), &prot)
                    .expect("safe write inside cache");
            }
        })
    };

    let t_tracker = {
        let dirs = dirs.clone();
        let barrier = Arc::clone(&start_barrier);
        std::thread::spawn(move || {
            barrier.wait();
            let mut tracker = StorageUsageTracker::new();
            for _ in 0..10 {
                // Inject a stale pre-clear scan and immediately invalidate() it.
                let (tx, rx) = mpsc::channel();
                tracker.attach_pending_scan(rx);
                tracker.invalidate();
                let _ = tx.send(StorageSnapshot {
                    audio_cache: StorageSize::Bytes(999_999_999),
                    image_cache: StorageSize::Bytes(888_888),
                    app_data: StorageSize::Bytes(777_777),
                });
                assert!(
                    !tracker.poll(),
                    "stale pre-clear scan MUST NEVER overwrite invalidated state"
                );
                assert_eq!(tracker.snapshot(), StorageSnapshot::checking());
                tracker.refresh_blocking(&dirs);
            }
        })
    };

    t_lru.join().expect("lru thread");
    t_enospc.join().expect("enospc thread");
    t_clear.join().expect("clear thread");
    t_writer.join().expect("writer thread");
    t_tracker.join().expect("tracker thread");

    // Final quota check: evictable files strictly <= quota_bytes.
    let final_evict = mgr
        .enforce_quota_with_protected(Some(&live_cache), &protected_set)
        .expect("final quota pass");
    assert!(final_evict.quota_satisfied);
    assert!(final_evict.bytes_after <= quota_bytes);

    // Active protected track MUST have survived every single concurrent pass intact!
    assert!(
        protected_path.exists(),
        "protected actively playing track must survive overflow & clears"
    );
    let mut handle = live_cache
        .file(protected_id)
        .expect("protected track readable from live Cache");
    let mut data = Vec::new();
    handle.read_to_end(&mut data).unwrap();
    assert_eq!(data, vec![0xAB; 2_048]);

    // Live librespot Cache accounting MUST remain coherent for subsequent saves!
    let post_id = FileId::from_raw(&[0xEE; 20]);
    live_cache
        .save_file(post_id, &mut Cursor::new(vec![0x77; 4_096]))
        .expect("subsequent save_file must succeed with zero NotFound corruption");
    assert!(live_cache.file_path(post_id).unwrap().exists());
    assert!(measure_path(&dirs.audio_cache_dir(), true).unwrap() >= 6_144);

    // Persistent credentials & settings MUST be completely untouched!
    assert_eq!(
        fs::read_to_string(dirs.credentials_dir().join("oauth.sealed")).unwrap(),
        "sealed-oauth"
    );
    assert_eq!(
        fs::read_to_string(dirs.config.join("settings.json")).unwrap(),
        "{\"audio_cache_mb\":128}"
    );
}
