use super::sink_bridge::EngineAudioSink;
use super::watchdog::{EventContext, ReloadState, Watch, process_player_event};
use super::*;
use librespot_metadata::artist::{ArtistWithRole, ArtistsWithRole};

fn sample_uri(suffix: &str) -> SpotifyUri {
    SpotifyUri::from_uri(&format!("spotify:track:{suffix}")).expect("valid sample track uri")
}

fn sample_audio_item(uri_str: &str, name: &str, duration_ms: u32, local: bool) -> AudioItem {
    let track_id = SpotifyUri::from_uri(uri_str).expect("valid uri");
    let unique_fields = if local {
        UniqueFields::Local {
            artists: Some("Local Artist".into()),
            album: Some("Local Album".into()),
            album_artists: None,
            number: Some(1),
            disc_number: Some(1),
            path: PathBuf::from("/media/usb0/local.mp3"),
        }
    } else {
        UniqueFields::Track {
            artists: ArtistsWithRole(vec![ArtistWithRole {
                id: SpotifyUri::from_uri("spotify:artist:0000000000000000000001").unwrap(),
                name: "Test Artist".into(),
                role: Default::default(),
            }]),
            album: "Test Album".into(),
            album_artists: vec![],
            popularity: 50,
            number: 1,
            disc_number: 1,
        }
    };

    AudioItem {
        track_id,
        uri: uri_str.to_string(),
        files: Default::default(),
        name: name.to_string(),
        covers: vec![],
        language: vec![],
        duration_ms,
        is_explicit: false,
        availability: Ok(()),
        alternatives: None,
        unique_fields,
    }
}

#[test]
fn bitrate_mapping_and_player_config_match_upstream() {
    assert_eq!(map_bitrate(96), Bitrate::Bitrate96);
    assert_eq!(map_bitrate(160), Bitrate::Bitrate160);
    assert_eq!(map_bitrate(320), Bitrate::Bitrate320);
    assert_eq!(map_bitrate(0), Bitrate::Bitrate320);
    assert_eq!(map_bitrate(999), Bitrate::Bitrate320);

    let cfg = EngineConfig {
        device_name: "Living Room LG".into(),
        bitrate_kbps: 160,
        normalisation: true,
        autoplay: false,
        gapless: true,
        local_files: Some(PathBuf::from("/media/usb1/Music")),
        initial_volume: 42_000,
        ..EngineConfig::default()
    };

    let pcfg = cfg.build_player_config(None);
    let defaults = PlayerConfig::default();
    assert_eq!(pcfg.bitrate, Bitrate::Bitrate160);
    assert!(pcfg.gapless);
    assert!(pcfg.normalisation);
    assert_eq!(pcfg.normalisation_type, NormalisationType::Auto);
    assert_eq!(pcfg.normalisation_method, NormalisationMethod::Dynamic);
    assert!(!pcfg.passthrough);
    assert_eq!(
        pcfg.normalisation_pregain_db,
        defaults.normalisation_pregain_db
    );
    assert_eq!(
        pcfg.normalisation_threshold_dbfs,
        defaults.normalisation_threshold_dbfs
    );
    assert_eq!(pcfg.normalisation_knee_db, defaults.normalisation_knee_db);
    assert_eq!(
        pcfg.normalisation_attack_cf,
        defaults.normalisation_attack_cf
    );
    assert_eq!(
        pcfg.normalisation_release_cf,
        defaults.normalisation_release_cf
    );
    assert_eq!(
        pcfg.local_file_directories,
        vec![PathBuf::from("/media/usb1/Music")]
    );

    let ccfg = cfg.build_connect_config();
    assert_eq!(ccfg.device_type, DeviceType::Tv);
    assert_eq!(ccfg.initial_volume, 42_000);
    assert!(!ccfg.disable_volume);
    assert_eq!(ccfg.volume_steps, 64);

    let scfg = cfg.build_session_config(None);
    assert_eq!(scfg.device_id, cfg.device_id());
    assert_eq!(scfg.autoplay, Some(false));
}

#[test]
fn stale_play_request_id_and_session_disconnected_match_upstream() {
    let mut state = LocalState::default();
    let u1 = sample_uri("1111111111111111111111");
    let u2 = sample_uri("2222222222222222222222");
    let t0 = Instant::now();

    state.apply_player_event(
        &PlayerEvent::SessionConnected {
            connection_id: "c1".into(),
            user_name: "tv_user".into(),
        },
        t0,
    );
    state.apply_player_event(
        &PlayerEvent::PlayRequestIdChanged { play_request_id: 2 },
        t0,
    );
    state.apply_player_event(
        &PlayerEvent::Playing {
            play_request_id: 2,
            track_id: u2.clone(),
            position_ms: 5_000,
        },
        t0,
    );

    // Delayed Stopped / EndOfTrack / Unavailable from play_request_id 1 MUST be ignored.
    assert!(!state.apply_player_event(
        &PlayerEvent::Stopped {
            play_request_id: 1,
            track_id: u1.clone(),
        },
        t0
    ));
    assert!(!state.apply_player_event(
        &PlayerEvent::Unavailable {
            play_request_id: 1,
            track_id: u1,
        },
        t0
    ));
    assert!(state.playing);
    assert_eq!(state.playback, Playback::Playing);
    assert_eq!(state.track_uri.as_deref(), Some(u2.to_uri().as_str()));
    assert_eq!(state.last_error, None);

    // SessionDisconnected means Connect device became inactive, NOT session death.
    state.apply_player_event(
        &PlayerEvent::SessionClientChanged {
            client_id: "cid".into(),
            client_name: "Phone".into(),
            client_brand_name: "Phone".into(),
            client_model_name: "Model".into(),
        },
        t0,
    );
    assert!(state.apply_player_event(
        &PlayerEvent::SessionDisconnected {
            connection_id: "c1".into(),
            user_name: "tv_user".into(),
        },
        t0
    ));
    assert!(
        state.session_connected,
        "SessionDisconnected must not clear session_connected"
    );
    assert!(state.active_client.is_empty());
    assert!(!state.playing);
}

#[test]
fn gapless_end_of_track_followed_by_track_changed_is_natural() {
    let mut ctrl = GaplessQueueController::new(true);
    let u1 = "spotify:track:1111111111111111111111".to_string();
    let u2 = "spotify:track:2222222222222222222222".to_string();
    let u3 = "spotify:track:3333333333333333333333".to_string();
    ctrl.set_queue(vec![u1.clone(), u2.clone(), u3.clone()], 0);

    assert_eq!(
        ctrl.on_time_to_preload(),
        Some(GaplessAction::Preload(u2.clone()))
    );
    assert_eq!(
        ctrl.on_end_of_track(),
        GaplessAction::AdvanceGapless {
            uri: u2.clone(),
            was_preloaded: true,
        }
    );
    // Subsequent TrackChanged for u2 MUST be classified as GaplessNatural and not double-counted.
    assert_eq!(ctrl.on_track_changed(&u2), TransitionKind::GaplessNatural);
    assert_eq!(ctrl.gapless_transitions(), 1);
    assert_eq!(ctrl.sink_resets(), 0);

    // Previous when current is unavailable returns QueueExhausted.
    ctrl.set_queue(vec![u1.clone()], 0);
    ctrl.mark_unavailable(&u1);
    assert_eq!(ctrl.manual_previous(), GaplessAction::QueueExhausted);
}

#[test]
fn volume_scaling_round_trips_cleanly() {
    assert_eq!(volume_u16_to_percent(0), 0);
    assert_eq!(volume_u16_to_percent(u16::MAX), 100);
    assert_eq!(percent_to_volume_u16(0), 0);
    assert_eq!(percent_to_volume_u16(100), u16::MAX);
    assert_eq!(percent_to_volume_u16(150), u16::MAX);
    for pct in 0..=100_u8 {
        let raw = percent_to_volume_u16(pct);
        assert_eq!(volume_u16_to_percent(raw), pct);
    }
}

#[test]
fn soloist_failure_matches_upstream_exact_variants_and_retries() {
    assert!(!SoloistEngine::supported());
    let mut engine = SoloistEngine::new();
    assert_eq!(engine.start(None), Err(SoloistFailure::Unsupported));
    assert_eq!(
        engine.status(),
        &SoloistStatus::Failed(SoloistFailure::Unsupported)
    );

    // Non-retriable failures matching upstream/src/soloist/mod.rs:68-73 verbatim.
    for fatal in [
        SoloistFailure::Unsupported,
        SoloistFailure::InvalidKey,
        SoloistFailure::KeyStore,
        SoloistFailure::Expired,
        SoloistFailure::BadBuild,
    ] {
        assert!(!fatal.retries(), "{fatal:?} must not auto-retry");
    }
    // Transient failures that may retry (including NotSignedIn).
    for transient in [
        SoloistFailure::NotSignedIn,
        SoloistFailure::Download,
        SoloistFailure::NotReady,
        SoloistFailure::SlowStart,
        SoloistFailure::Stopped,
        SoloistFailure::Unstable,
        SoloistFailure::AudioLost,
        SoloistFailure::Other("transient".into()),
    ] {
        assert!(transient.retries(), "{transient:?} should be retriable");
    }

    let item = sample_audio_item("spotify:local:a:b:c:10", "Local", 10_000, true);
    let mut state = LocalState::default();
    state.apply_player_event(
        &PlayerEvent::TrackChanged {
            audio_item: Box::new(item),
        },
        Instant::now(),
    );
    assert!(state.is_local_track);
}

#[tokio::test]
async fn live_player_event_loop_consumes_librespot_player_events() {
    let engine = WebOsPlaybackEngine::with_headless_player(EngineConfig::default())
        .expect("headless player");
    assert!(engine.has_event_loop());
    let player = engine.live_player().expect("live player");

    // Trigger a real event directly from librespot::Player's event channel.
    player.emit_volume_changed_event(54_321);
    player.emit_shuffle_changed_event(true);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let s = engine.state_snapshot();
        if s.volume == 54_321 && s.shuffle {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let final_state = engine.state_snapshot();
    assert_eq!(final_state.volume, 54_321);
    assert!(final_state.shuffle);
}

#[test]
fn loading_next_track_during_crossfade_does_not_clobber_outgoing_position() {
    let mut state = LocalState::default();
    let t0 = Instant::now();
    let track_a = SpotifyUri::from_uri("spotify:track:4cOdK2wGLETKBW3PvgPWqT").unwrap();
    let track_b = SpotifyUri::from_uri("spotify:track:0VjIjW4GlUZAMYd2vXMi3b").unwrap();

    state.apply_player_event(
        &PlayerEvent::Playing {
            play_request_id: 1,
            track_id: track_a,
            position_ms: 195_000,
        },
        t0,
    );
    assert_eq!(state.position_ms, 195_000);
    assert!(state.position_updated_at.is_some());

    // Incoming Track B emits Loading(0) before TrackChanged: outgoing Track A's
    // position_ms and clock must remain intact so the seekbar never snaps to 00:00.
    state.apply_player_event(
        &PlayerEvent::Loading {
            play_request_id: 2,
            track_id: track_b,
            position_ms: 0,
        },
        t0,
    );
    assert_eq!(state.position_ms, 195_000);
    assert!(state.position_updated_at.is_some());
}

#[test]
fn crossfade_survives_librespot_stop_event_and_duplicate_start_calls() {
    use crate::platform::webos::audio::*;
    use crate::platform::webos::crossfade::*;
    use librespot_playback::audio_backend::Sink;
    use librespot_playback::convert::Converter;
    use librespot_playback::decoder::AudioPacket;

    let bus = crate::platform::webos::audio::AudioRuntimeBus::new();

    cancel_crossfade_on(&bus);
    set_crossfade_ms_on(&bus, 600);

    let eq = crate::eq::SharedEq::new(std::sync::Mutex::new(crate::eq::EqSettings::default()));
    let bridge = SinkBridge::with_bus(Arc::clone(&bus));
    bridge.set_volume(u16::MAX);
    let inner =
        WebOsAudioSink::with_output(WebOsAudioOutput::headless_with_bus(Arc::clone(&bus)), eq);
    let ring = inner.output().ring().clone();
    bridge.bind_ring(ring.clone());
    let mut sink = EngineAudioSink::new(inner, bridge.clone());
    let mut conv = Converter::new(None);
    sink.start().unwrap();

    let rate = 44_100u32;
    let make_tone = |freq: f64, start: usize, frames: usize| -> AudioPacket {
        let mut s = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let v = (2.0 * std::f64::consts::PI * freq * ((start + i) as f64) / rate as f64).sin()
                * 0.55;
            s.push(v);
            s.push(v);
        }
        AudioPacket::Samples(s)
    };

    // 1. Capture 1000ms cushion + 600ms tail of Track A (440 Hz).
    begin_crossfade_capture_on(&bus);
    let mut a_frame = 0usize;
    while !is_crossfade_tail_ready_on(&bus) {
        sink.write(make_tone(440.0, a_frame, 2048), &mut conv)
            .unwrap();
        a_frame += 2048;
    }
    // Drain cushion (must be >= 900 ms in ring).
    let n_cushion = ring.len();
    assert!(
        n_cushion >= 44_100 * 2 * 9 / 10,
        "cushion too short: {n_cushion}"
    );
    let mut cushion = vec![0i16; n_cushion & !1];
    ring.drain_into(&mut cushion);

    // 2. Simulate real librespot `spirc.next()` sequence:
    //    begin_crossfade_handoff_on(&bus, ) -> sink.stop() -> PlayerEvent::Stopped (bridge.stopped())
    //    -> sink.start() -> duplicate sink.start() -> PlayerEvent::TrackChanged (bridge.track_changed())!
    bridge.begin_crossfade_handoff();
    sink.stop().unwrap();
    bridge.stopped();
    sink.start().unwrap();
    sink.start().unwrap();
    bridge.track_changed();

    // 3. Feed 1.0s of Track B (880 Hz) and verify Track A (440 Hz) is STILL mixed in!
    let mut mixed = Vec::<f32>::new();
    let mut b_frame = 0usize;
    let mut saw_active = false;
    let mut tmp = vec![0i16; 8192];
    for _ in 0..44 {
        sink.write(make_tone(880.0, b_frame, 1024), &mut conv)
            .unwrap();
        b_frame += 1024;
        if is_crossfade_active_on(&bus) {
            saw_active = true;
        }
        loop {
            let even = ring.len().min(tmp.len()) & !1;
            if even == 0 {
                break;
            }
            ring.drain_into(&mut tmp[..even]);
            for ch in tmp[..even].as_chunks::<2>().0 {
                mixed.push(f32::from(ch[0]) / 32768.0);
            }
        }
    }
    assert!(
        saw_active,
        "crossfade was wiped by stop/Stopped/duplicate start!"
    );

    // Measure 440 Hz & 880 Hz amplitudes at the midpoint of the 600ms crossfade (~300ms = 14_400 frames @ 48kHz).
    let dft = |slice: &[f32], freq: f64, sr: f64| -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, &x) in slice.iter().enumerate() {
            let ph = 2.0 * std::f64::consts::PI * freq * (i as f64) / sr;
            re += f64::from(x) * ph.cos();
            im -= f64::from(x) * ph.sin();
        }
        2.0 * (re * re + im * im).sqrt() / slice.len() as f64
    };
    let mid = &mixed[12_000..16_000];
    let a440 = dft(mid, 440.0, 48_000.0);
    let a880 = dft(mid, 880.0, 48_000.0);
    assert!(
        a440 > 0.25 && a880 > 0.25,
        "expected both Track A and Track B audible at crossfade midpoint, got a440={a440:.3}, a880={a880:.3}"
    );
    cancel_crossfade_on(&bus);
}

#[test]
fn synthetic_dual_stream_crossfade_end_to_end_is_gapless_click_free_and_equal_power() {
    use crate::platform::webos::audio::*;
    use crate::platform::webos::crossfade::*;
    use librespot_playback::audio_backend::Sink;
    use librespot_playback::convert::Converter;
    use librespot_playback::decoder::AudioPacket;

    let bus = crate::platform::webos::audio::AudioRuntimeBus::new();

    // Helper: Goertzel DFT magnitude at target frequency on mono f32 slice.
    fn goertzel_mag(samples: &[f32], sample_rate: f64, target_hz: f64) -> f64 {
        let n = samples.len() as f64;
        let omega = 2.0 * std::f64::consts::PI * target_hz / sample_rate;
        let (mut re, mut im) = (0.0_f64, 0.0_f64);
        for (i, &s) in samples.iter().enumerate() {
            let ang = omega * i as f64;
            re += f64::from(s) * ang.cos();
            im -= f64::from(s) * ang.sin();
        }
        (re.hypot(im) * 2.0) / n
    }

    fn make_sine_packet(
        freq_hz: f64,
        amp: f64,
        start_frame: usize,
        frames: usize,
        rate: f64,
    ) -> AudioPacket {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = (start_frame + i) as f64 / rate;
            let s = (2.0 * std::f64::consts::PI * freq_hz * t).sin() * amp;
            out.push(s);
            out.push(s);
        }
        AudioPacket::Samples(out)
    }

    let rate = 44_100.0_f64;
    let eq = crate::eq::SharedEq::new(std::sync::Mutex::new(crate::eq::EqSettings::default()));
    let bridge = SinkBridge::with_bus(Arc::clone(&bus));
    bridge.set_volume(u16::MAX);
    let inner =
        WebOsAudioSink::with_output(WebOsAudioOutput::headless_with_bus(Arc::clone(&bus)), eq);
    let out_rate = f64::from(inner.output().output_sample_rate());
    let ring = inner.output().ring().clone();
    bridge.bind_ring(ring.clone());
    let mut sink = EngineAudioSink::new(inner, bridge.clone());
    let mut conv = Converter::new(None);

    cancel_crossfade_on(&bus);
    set_crossfade_ms_on(&bus, 600);
    sink.start().unwrap();

    // Drain helper collecting mono f32 samples from SpscRing.
    let mut collected: Vec<f32> = Vec::new();
    let drain_ring = |ring: &AudioRingBuffer, dst: &mut Vec<f32>| {
        let mut tmp = vec![0i16; 8192];
        loop {
            let avail = ring.len().min(tmp.len());
            let even = avail & !1;
            if even == 0 {
                break;
            }
            ring.drain_into(&mut tmp[..even]);
            for pair in tmp[..even].as_chunks::<2>().0 {
                dst.push(f32::from(pair[0]) / 32768.0);
            }
        }
    };

    // 1. Play 1.0s of Track A (440 Hz) normally so initial fade-in finishes completely.
    let mut a_frame = 0usize;
    for _ in 0..40 {
        let pkt = make_sine_packet(440.0, 0.55, a_frame, 1102, rate);
        a_frame += 1102;
        sink.write(pkt, &mut conv).unwrap();
        drain_ring(&ring, &mut collected);
    }
    collected.clear();

    // 2. Begin crossfade capture (500ms live cushion + 600ms tail).
    begin_crossfade_capture_on(&bus);
    while !is_crossfade_tail_ready_on(&bus) {
        let pkt = make_sine_packet(440.0, 0.55, a_frame, 2048, rate);
        a_frame += 2048;
        sink.write(pkt, &mut conv).unwrap();
    }
    // Cushion MUST be sitting in the live ring right now (>= 450 ms of Track A)!
    assert!(
        ring.len() >= 44_100 * 2 * 45 / 100,
        "expected >=450ms cushion in ring, got {} samples",
        ring.len()
    );

    // 3. Simulate PlaybackCommand::CrossfadeNext -> begin_crossfade_handoff_on(&bus, )
    //    Feed 5 leftover Track A packets while waiting_for_track is true;
    //    they MUST be discarded WITHOUT flushing the ring or wiping crossfade_tail!
    bridge.begin_crossfade_handoff();
    for _ in 0..5 {
        let pkt = make_sine_packet(440.0, 0.55, a_frame, 512, rate);
        a_frame += 512;
        sink.write(pkt, &mut conv).unwrap();
    }
    assert!(
        ring.len() >= 44_100 * 2 * 45 / 100,
        "ring was flushed during crossfade handoff!"
    );
    // Drain the cushion now into `collected` (simulating speaker playback while Track B loads).
    drain_ring(&ring, &mut collected);
    let cushion_frames = collected.len();
    assert!(
        cushion_frames >= 20_000,
        "cushion too short: {cushion_frames}"
    );

    // 4. Simulate PlayerEvent::TrackChanged -> bridge.track_changed(), then feed 1.2s of Track B (880 Hz).
    bridge.track_changed();
    let mut b_frame = 0usize;
    let mut saw_active = false;
    let mut max_progress = 0.0_f32;
    for _ in 0..48 {
        let pkt = make_sine_packet(880.0, 0.55, b_frame, 1102, rate);
        b_frame += 1102;
        sink.write(pkt, &mut conv).unwrap();
        if is_crossfade_active_on(&bus) {
            saw_active = true;
        }
        max_progress = max_progress.max(crossfade_progress_on(&bus));
        drain_ring(&ring, &mut collected);
    }
    assert!(saw_active, "crossfade never activated!");
    assert!(
        (max_progress - 1.0).abs() < 0.05,
        "crossfade progress did not reach completion: {max_progress}"
    );
    assert!(
        !is_crossfade_active_on(&bus),
        "crossfade should finish after 600ms"
    );

    // 5. Verify ZERO silence holes across the entire cushion + crossfade + Track B stream.
    let win_10ms = 441usize;
    for (idx, chunk) in collected.chunks_exact(win_10ms).enumerate() {
        let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt();
        assert!(
            rms > 0.25,
            "silence/dip detected at window {idx} (frame {}): rms={rms:.4}",
            idx * win_10ms
        );
    }

    // 6. Verify ZERO click/discontinuity at cushion -> crossfade boundary.
    let max_jump_around_boundary = collected
        [cushion_frames.saturating_sub(16)..(cushion_frames + 16).min(collected.len())]
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_jump_around_boundary < 0.12,
        "click discontinuity at cushion->crossfade boundary: {max_jump_around_boundary:.4}"
    );

    // 7. Spectral verification at 5 points: cushion, 25%, 50%, 75%, post-crossfade.
    let cf_frames = (out_rate * 0.600) as usize;
    let probe = 2048usize;
    let w_pre = &collected[cushion_frames / 2..cushion_frames / 2 + probe];
    let w_25 = &collected[cushion_frames + cf_frames / 4..cushion_frames + cf_frames / 4 + probe];
    let w_50 = &collected[cushion_frames + cf_frames / 2..cushion_frames + cf_frames / 2 + probe];
    let w_75 = &collected
        [cushion_frames + (cf_frames * 3) / 4..cushion_frames + (cf_frames * 3) / 4 + probe];
    let post_start = cushion_frames + cf_frames + 2048;
    let w_post = &collected[post_start..post_start + probe];

    let (a_pre, b_pre) = (
        goertzel_mag(w_pre, out_rate, 440.0),
        goertzel_mag(w_pre, out_rate, 880.0),
    );
    let (a_25, b_25) = (
        goertzel_mag(w_25, out_rate, 440.0),
        goertzel_mag(w_25, out_rate, 880.0),
    );
    let (a_50, b_50) = (
        goertzel_mag(w_50, out_rate, 440.0),
        goertzel_mag(w_50, out_rate, 880.0),
    );
    let (a_75, b_75) = (
        goertzel_mag(w_75, out_rate, 440.0),
        goertzel_mag(w_75, out_rate, 880.0),
    );
    let (a_post, b_post) = (
        goertzel_mag(w_post, out_rate, 440.0),
        goertzel_mag(w_post, out_rate, 880.0),
    );
    println!(
        "CROSSFADE SPECTRAL CHECK (out_rate={out_rate}): pre=({a_pre:.3},{b_pre:.3}) 25%=({a_25:.3},{b_25:.3}) 50%=({a_50:.3},{b_50:.3}) 75%=({a_75:.3},{b_75:.3}) post=({a_post:.3},{b_post:.3})"
    );

    assert!(
        a_pre > 0.45 && b_pre < 0.02,
        "pre: 440={a_pre:.3}, 880={b_pre:.3}"
    );
    assert!(
        a_25 > 0.35 && b_25 > 0.15 && a_25 > b_25,
        "25%: 440={a_25:.3}, 880={b_25:.3}"
    );
    assert!(
        a_50 > 0.30 && b_50 > 0.30 && (a_50 - b_50).abs() < 0.08,
        "50% equal-power: 440={a_50:.3}, 880={b_50:.3}"
    );
    assert!(
        b_75 > 0.35 && a_75 > 0.15 && b_75 > a_75,
        "75%: 440={a_75:.3}, 880={b_75:.3}"
    );
    assert!(
        b_post > 0.45 && a_post < 0.02,
        "post: 440={a_post:.3}, 880={b_post:.3}"
    );

    // Restore default crossfade setting.
    cancel_crossfade_on(&bus);
    set_crossfade_ms_on(&bus, DEFAULT_CROSSFADE_MS);
}

#[test]
#[ignore]
fn export_musical_crossfade_wav() {
    use crate::platform::webos::audio::*;
    use crate::platform::webos::crossfade::*;
    use librespot_playback::audio_backend::Sink;
    use librespot_playback::convert::Converter;
    use librespot_playback::decoder::AudioPacket;

    let bus = crate::platform::webos::audio::AudioRuntimeBus::new();
    use std::f64::consts::TAU;

    // Track A: Warm lush analog synthwave chords (Cm -> Ab -> Eb -> Bb) + sub-bass + 120 BPM pulse
    fn synth_track_a(start_frame: usize, frames: usize, rate: f64) -> AudioPacket {
        const CHORDS: [[f64; 3]; 4] = [
            [130.81, 155.56, 196.00], // Cm
            [103.83, 130.81, 155.56], // Ab
            [155.56, 196.00, 233.08], // Eb
            [116.54, 146.83, 174.61], // Bb
        ];
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = (start_frame + i) as f64 / rate;
            let bar = ((t / 2.0) as usize) % CHORDS.len();
            let ch = CHORDS[bar];
            let beat_t = t % 0.5;
            let kick = (-beat_t * 22.0).exp()
                * (TAU * (52.0 + 75.0 * (-beat_t * 32.0).exp()) * beat_t).sin()
                * 0.42;
            let sidechain = 0.55 + 0.45 * (1.0 - (-beat_t * 10.0).exp());
            let mut pad_l = 0.0;
            let mut pad_r = 0.0;
            for &f in &ch {
                // Warm detuned stereo pad (fundamental + gentle 2nd/3rd harmonics)
                pad_l +=
                    (TAU * (f * 2.003) * t).sin() * 0.14 + (TAU * (f * 4.006) * t).sin() * 0.05;
                pad_r +=
                    (TAU * (f * 1.997) * t).sin() * 0.14 + (TAU * (f * 3.994) * t).sin() * 0.05;
            }
            let bass = (TAU * (ch[0] * 0.5) * t).sin() * 0.24 * sidechain;
            let l = (kick + bass + pad_l * sidechain).clamp(-0.92, 0.92);
            let r = (kick + bass + pad_r * sidechain).clamp(-0.92, 0.92);
            out.push(l);
            out.push(r);
        }
        AudioPacket::Samples(out)
    }

    // Track B: Bright uplifting stereo electric-piano / synth arpeggio in G major + warm bass
    fn synth_track_b(start_frame: usize, frames: usize, rate: f64) -> AudioPacket {
        const ARP: [f64; 8] = [
            392.00, 493.88, 587.33, 739.99, 783.99, 739.99, 587.33, 493.88,
        ];
        const BASS: [f64; 4] = [98.00, 123.47, 130.81, 146.83]; // G, B, C, D
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = (start_frame + i) as f64 / rate;
            let step = ((t / 0.125) as usize) % ARP.len();
            let step_t = t % 0.125;
            let note = ARP[step];
            let pluck = (-step_t * 16.0).exp();
            let arp_sig =
                ((TAU * note * t).sin() * 0.28 + (TAU * note * 2.0 * t).sin() * 0.10) * pluck;
            let pan = 0.5 + 0.35 * (t * 1.4).sin();
            let bar = ((t / 2.0) as usize) % BASS.len();
            let b_freq = BASS[bar];
            let bass = ((TAU * b_freq * t).sin() * 0.26 + (TAU * b_freq * 2.0 * t).sin() * 0.06)
                * (0.7 + 0.3 * (TAU * 2.0 * t).cos());
            let beat_t = t % 0.5;
            let kick = (-beat_t * 24.0).exp()
                * (TAU * (58.0 + 60.0 * (-beat_t * 36.0).exp()) * beat_t).sin()
                * 0.34;
            let shimmer = (TAU * 587.33 * t).sin() * 0.08 + (TAU * 783.99 * t).sin() * 0.07;
            let l = (kick + bass + shimmer + arp_sig * (1.0 - pan * 0.5)).clamp(-0.92, 0.92);
            let r = (kick + bass + shimmer + arp_sig * (0.5 + pan * 0.5)).clamp(-0.92, 0.92);
            out.push(l);
            out.push(r);
        }
        AudioPacket::Samples(out)
    }

    let src_rate = 44_100.0_f64;
    let eq = crate::eq::SharedEq::new(std::sync::Mutex::new(crate::eq::EqSettings::default()));
    let bridge = SinkBridge::with_bus(Arc::clone(&bus));
    bridge.set_volume(u16::MAX);
    let inner =
        WebOsAudioSink::with_output(WebOsAudioOutput::headless_with_bus(Arc::clone(&bus)), eq);
    let out_rate = inner.output().output_sample_rate();
    let ring = inner.output().ring().clone();
    bridge.bind_ring(ring.clone());
    let mut sink = EngineAudioSink::new(inner, bridge.clone());
    let mut conv = Converter::new(None);

    cancel_crossfade_on(&bus);
    set_crossfade_ms_on(&bus, 4_000); // 4-second studio equal-power crossfade!
    sink.start().unwrap();

    let mut wav_pcm: Vec<i16> = Vec::new();
    let drain_into_wav = |ring: &AudioRingBuffer, dst: &mut Vec<i16>| {
        let mut tmp = vec![0i16; 8192];
        loop {
            let avail = ring.len().min(tmp.len()) & !1;
            if avail == 0 {
                break;
            }
            ring.drain_into(&mut tmp[..avail]);
            dst.extend_from_slice(&tmp[..avail]);
        }
    };

    // 1. Play 5.5 seconds of Track A
    let mut a_frame = 0usize;
    let chunk = 1102usize;
    for _ in 0..220 {
        sink.write(synth_track_a(a_frame, chunk, src_rate), &mut conv)
            .unwrap();
        a_frame += chunk;
        drain_into_wav(&ring, &mut wav_pcm);
    }

    // 2. Trigger crossfade capture (500ms cushion + 4000ms Track A tail)
    begin_crossfade_capture_on(&bus);
    while !is_crossfade_tail_ready_on(&bus) {
        sink.write(synth_track_a(a_frame, 2048, src_rate), &mut conv)
            .unwrap();
        a_frame += 2048;
    }

    // 3. Crossfade handoff (no flush!), discard 4 leftover Track A packets, drain cushion
    bridge.begin_crossfade_handoff();
    for _ in 0..4 {
        sink.write(synth_track_a(a_frame, 512, src_rate), &mut conv)
            .unwrap();
        a_frame += 512;
    }
    drain_into_wav(&ring, &mut wav_pcm);

    // 4. Track B starts -> equal-power 4s crossfade -> 5s pure Track B
    bridge.track_changed();
    let mut b_frame = 0usize;
    for _ in 0..360 {
        sink.write(synth_track_b(b_frame, chunk, src_rate), &mut conv)
            .unwrap();
        b_frame += chunk;
        drain_into_wav(&ring, &mut wav_pcm);
    }

    // Write standard 48 kHz 16-bit Stereo PCM WAV file
    let out_path =
        std::path::PathBuf::from(std::env::temp_dir().join("spotifast_webos_crossfade_demo.wav"));
    let data_bytes = (wav_pcm.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // Stereo
    wav.extend_from_slice(&out_rate.to_le_bytes());
    wav.extend_from_slice(&(out_rate * 4).to_le_bytes()); // byte rate
    wav.extend_from_slice(&4u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for s in wav_pcm {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(&out_path, wav).unwrap();
    println!(
        "Saved {} ({:.2}s @ {} Hz stereo)",
        out_path.display(),
        data_bytes as f64 / (f64::from(out_rate) * 4.0),
        out_rate
    );

    cancel_crossfade_on(&bus);
    set_crossfade_ms_on(&bus, DEFAULT_CROSSFADE_MS);
}

#[test]
fn default_volume_is_100_percent_and_set_queue_syncs_local_state() {
    let cfg = EngineConfig::default();
    assert_eq!(cfg.initial_volume, u16::MAX);
    let ccfg = cfg.build_connect_config();
    assert_eq!(ccfg.initial_volume, u16::MAX);
    assert!(ccfg.emit_set_queue_events);

    let mut state = LocalState::from_config(&cfg);
    assert_eq!(state.volume, u16::MAX);
    assert_eq!(state.volume_percent(), 100);

    let ev = PlayerEvent::SetQueue {
        context_uri: "spotify:playlist:abc".into(),
        current_track: Some(librespot_playback::player::QueueTrack {
            uri: "spotify:track:2".into(),
            provider: "context".into(),
        }),
        next_tracks: vec![
            librespot_playback::player::QueueTrack {
                uri: "spotify:track:3".into(),
                provider: "context".into(),
            },
            librespot_playback::player::QueueTrack {
                uri: "spotify:track:4".into(),
                provider: "context".into(),
            },
        ],
        prev_tracks: vec![librespot_playback::player::QueueTrack {
            uri: "spotify:track:1".into(),
            provider: "context".into(),
        }],
    };
    assert!(state.apply_player_event(&ev, Instant::now()));
    assert_eq!(state.queue_sequence, 1);
    assert_eq!(state.queue_current_uri.as_deref(), Some("spotify:track:2"));
    assert_eq!(state.queue_prev_uris, vec!["spotify:track:1"]);
    assert_eq!(
        state.queue_next_uris,
        vec!["spotify:track:3", "spotify:track:4"]
    );
}
#[test]
fn fisher_yates_shuffle_anchors_current_visits_all_and_varies_by_seed() {
    let uris: Vec<String> = (0..12).map(|i| format!("spotify:track:{i:02}")).collect();
    let mut q = GaplessQueueController::default();
    q.set_queue(uris.clone(), 4);
    q.set_shuffle(true);

    q.rebuild_shuffle_order_with_seed(1111);
    let o1 = q.order();
    assert_eq!(o1[0], 4, "current track must stay anchored at slot 0");
    let mut s1 = o1.clone();
    s1.sort_unstable();
    assert_eq!(
        s1,
        (0..12).collect::<Vec<_>>(),
        "must visit every track once"
    );

    q.rebuild_shuffle_order_with_seed(2222);
    let o2 = q.order();
    assert_eq!(o2[0], 4);
    assert_ne!(
        o1, o2,
        "different seeds must produce distinct Fisher-Yates orders"
    );
}

#[test]
fn track_changed_resets_stale_position_from_previous_track() {
    let mut state = LocalState {
        track_uri: Some("spotify:track:1111111111111111111111".into()),
        duration_ms: 210_000,
        position_ms: 204_500,
        position_updated_at: Some(Instant::now()),
        playing: true,
        ..Default::default()
    };
    let item = sample_audio_item(
        "spotify:track:2222222222222222222222",
        "Track Two",
        195_000,
        false,
    );
    state.apply_audio_item(&item);
    assert_eq!(
        state.track_uri.as_deref(),
        Some("spotify:track:2222222222222222222222")
    );
    assert_eq!(state.duration_ms, 195_000);
    assert_eq!(
        state.position_ms, 0,
        "switching to a new track URI must reset stale position_ms"
    );
    assert!(
        state.position_updated_at.is_none(),
        "switching to a new track URI must clear stale position_updated_at"
    );
}
