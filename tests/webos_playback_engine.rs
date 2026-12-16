#![cfg(feature = "webos")]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use librespot_core::SpotifyUri;
use librespot_core::config::DeviceType;
use librespot_metadata::artist::{ArtistWithRole, ArtistsWithRole};
use librespot_metadata::audio::{AudioItem, UniqueFields};
use librespot_playback::config::{Bitrate, NormalisationMethod, NormalisationType, PlayerConfig};
use librespot_playback::player::PlayerEvent;
use tokio::sync::mpsc;

use spotifast::platform::webos::player_engine::{
    AUDIO_KEY_REFUSED, AudioQuality, EngineConfig, GaplessAction, Playback, PlaybackBackend,
    PlaybackCommand, RepeatMode, SoloistEngine, SoloistFailure, SoloistKey, SoloistQualityPrefs,
    SoloistStatus, TransitionKind, WebOsPlaybackEngine, canonical_bitrate_kbps, map_bitrate,
    percent_to_volume_u16, volume_u16_to_percent,
};

fn track_uri(id: &str) -> SpotifyUri {
    SpotifyUri::from_uri(&format!("spotify:track:{id}")).expect("valid track URI")
}

fn make_audio_item(uri_str: &str, name: &str, duration_ms: u32, is_local: bool) -> AudioItem {
    let track_id = SpotifyUri::from_uri(uri_str).expect("valid URI");
    let unique_fields = if is_local {
        UniqueFields::Local {
            artists: Some("Local Artist".into()),
            album: Some("USB Drive".into()),
            album_artists: None,
            number: Some(1),
            disc_number: Some(1),
            path: PathBuf::from("/media/usb0/local.mp3"),
        }
    } else {
        UniqueFields::Track {
            artists: ArtistsWithRole(vec![
                ArtistWithRole {
                    id: SpotifyUri::from_uri("spotify:artist:0000000000000000000001").unwrap(),
                    name: "Primary Artist".into(),
                    role: Default::default(),
                },
                ArtistWithRole {
                    id: SpotifyUri::from_uri("spotify:artist:0000000000000000000002").unwrap(),
                    name: "Featured Artist".into(),
                    role: Default::default(),
                },
            ]),
            album: "Integration Album".into(),
            album_artists: vec![],
            popularity: 77,
            number: 2,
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
fn bitrate_mapping_and_player_config_normalization_match_upstream() {
    assert_eq!(map_bitrate(96), Bitrate::Bitrate96);
    assert_eq!(map_bitrate(160), Bitrate::Bitrate160);
    assert_eq!(map_bitrate(320), Bitrate::Bitrate320);
    assert_eq!(map_bitrate(128), Bitrate::Bitrate320);
    assert_eq!(map_bitrate(64), Bitrate::Bitrate320);
    assert_eq!(canonical_bitrate_kbps(96), 96);
    assert_eq!(canonical_bitrate_kbps(160), 160);
    assert_eq!(canonical_bitrate_kbps(320), 320);
    assert_eq!(canonical_bitrate_kbps(42), 320);

    let cfg = EngineConfig {
        device_name: "LG OLED B7".into(),
        bitrate_kbps: 96,
        normalisation: true,
        autoplay: true,
        gapless: true,
        audio_cache_dir: None,
        audio_cache_limit: Some(128 * 1024 * 1024),
        local_files: Some(PathBuf::from("/media/usb0/FLAC")),
        initial_volume: 32_768,
        ..EngineConfig::default()
    };

    let defaults = PlayerConfig::default();
    let player_cfg = cfg.build_player_config(None);
    assert_eq!(player_cfg.bitrate, Bitrate::Bitrate96);
    assert!(player_cfg.gapless);
    assert!(player_cfg.normalisation);
    assert_eq!(player_cfg.normalisation_type, NormalisationType::Auto);
    assert_eq!(
        player_cfg.normalisation_method,
        NormalisationMethod::Dynamic
    );
    assert_eq!(
        player_cfg.normalisation_pregain_db,
        defaults.normalisation_pregain_db
    );
    assert_eq!(
        player_cfg.normalisation_threshold_dbfs,
        defaults.normalisation_threshold_dbfs
    );
    assert_eq!(
        player_cfg.normalisation_knee_db,
        defaults.normalisation_knee_db
    );
    assert_eq!(
        player_cfg.normalisation_attack_cf,
        defaults.normalisation_attack_cf
    );
    assert_eq!(
        player_cfg.normalisation_release_cf,
        defaults.normalisation_release_cf
    );
    assert!(!player_cfg.passthrough);
    assert_eq!(
        player_cfg.local_file_directories,
        vec![PathBuf::from("/media/usb0/FLAC")]
    );

    let connect_cfg = cfg.build_connect_config();
    assert_eq!(connect_cfg.name, "LG OLED B7");
    assert_eq!(connect_cfg.device_type, DeviceType::Tv);
    assert_eq!(connect_cfg.initial_volume, 32_768);
    assert!(!connect_cfg.disable_volume);
    assert_eq!(connect_cfg.volume_steps, 64);

    let mixer = cfg.build_soft_mixer().expect("softvol mixer available");
    assert_eq!(mixer.volume(), 32_768);
    assert!(cfg.open_cache().is_ok());
}

#[test]
fn full_player_event_folding_stale_filtering_and_session_disconnected() {
    let engine = WebOsPlaybackEngine::new(EngineConfig::default());
    let u1 = track_uri("1111111111111111111111");
    let u2 = track_uri("2222222222222222222222");
    engine.set_queue(vec![u1.to_uri(), u2.to_uri()], 0);

    let t0 = Instant::now();

    engine.handle_player_event(
        &PlayerEvent::PlayRequestIdChanged {
            play_request_id: 42,
        },
        t0,
    );
    engine.handle_player_event(
        &PlayerEvent::SessionConnected {
            connection_id: "conn-1".into(),
            user_name: "tv_listener".into(),
        },
        t0,
    );
    engine.handle_player_event(
        &PlayerEvent::SessionClientChanged {
            client_id: "cid".into(),
            client_name: "Spotifast".into(),
            client_brand_name: "LG".into(),
            client_model_name: "webOS35".into(),
        },
        t0,
    );
    engine.handle_player_event(
        &PlayerEvent::Loading {
            play_request_id: 42,
            track_id: u1.clone(),
            position_ms: 0,
        },
        t0,
    );

    let s = engine.state_snapshot();
    assert_eq!(s.play_request_id, Some(42));
    assert!(s.session_connected);
    assert_eq!(s.username, "tv_listener");
    assert_eq!(s.active_client, "Spotifast");
    assert_eq!(s.playback, Playback::Loading);
    assert!(s.loading);

    engine.handle_player_event(
        &PlayerEvent::TrackChanged {
            audio_item: Box::new(make_audio_item(
                &u1.to_uri(),
                "Opening Song",
                200_000,
                false,
            )),
        },
        t0,
    );
    engine.handle_player_event(
        &PlayerEvent::Playing {
            play_request_id: 42,
            track_id: u1.clone(),
            position_ms: 1_000,
        },
        t0,
    );

    // Stale events from superseded play_request_id 41 MUST be ignored without
    // corrupting LocalState or advancing GaplessQueueController.
    assert_eq!(
        engine.handle_player_event(
            &PlayerEvent::EndOfTrack {
                play_request_id: 41,
                track_id: u1.clone(),
            },
            t0 + Duration::from_secs(1),
        ),
        None
    );
    engine.handle_player_event(
        &PlayerEvent::Stopped {
            play_request_id: 41,
            track_id: u1.clone(),
        },
        t0 + Duration::from_secs(1),
    );
    engine.handle_player_event(
        &PlayerEvent::Unavailable {
            play_request_id: 41,
            track_id: u2.clone(),
        },
        t0 + Duration::from_secs(1),
    );
    let after_stale = engine.state_snapshot();
    assert!(after_stale.playing);
    assert_eq!(after_stale.playback, Playback::Playing);
    assert_eq!(after_stale.last_error, None);
    assert_eq!(engine.gapless_metrics(), (0, 0));

    // PositionCorrection updates position monotonically.
    engine.handle_player_event(
        &PlayerEvent::PositionCorrection {
            play_request_id: 42,
            track_id: u1.clone(),
            position_ms: 15_000,
        },
        t0 + Duration::from_secs(14),
    );
    assert_eq!(
        engine.effective_position_ms(t0 + Duration::from_secs(19)),
        20_000
    );

    // Seeked updates position and increments seek_sequence.
    engine.handle_player_event(
        &PlayerEvent::Seeked {
            play_request_id: 42,
            track_id: u1.clone(),
            position_ms: 120_000,
        },
        t0 + Duration::from_secs(20),
    );
    let s = engine.state_snapshot();
    assert_eq!(s.position_ms, 120_000);
    assert_eq!(s.seek_sequence, 1);

    // Paused freezes effective_position_ms.
    engine.handle_player_event(
        &PlayerEvent::Paused {
            play_request_id: 42,
            track_id: u1.clone(),
            position_ms: 125_000,
        },
        t0 + Duration::from_secs(25),
    );
    assert_eq!(
        engine.effective_position_ms(t0 + Duration::from_secs(90)),
        125_000
    );

    // Options & error events.
    engine.handle_player_event(&PlayerEvent::VolumeChanged { volume: 50_000 }, t0);
    engine.handle_player_event(&PlayerEvent::ShuffleChanged { shuffle: true }, t0);
    engine.handle_player_event(
        &PlayerEvent::RepeatChanged {
            context: true,
            track: false,
        },
        t0,
    );
    engine.handle_player_event(&PlayerEvent::AutoPlayChanged { auto_play: false }, t0);
    engine.handle_player_event(
        &PlayerEvent::FilterExplicitContentChanged { filter: true },
        t0,
    );
    engine.handle_player_event(
        &PlayerEvent::AudioKeyUnavailable {
            play_request_id: 42,
            track_id: u2.clone(),
        },
        t0,
    );
    let s = engine.state_snapshot();
    assert_eq!(s.volume, 50_000);
    assert!(s.shuffle);
    assert!(s.repeat_context);
    assert!(!s.repeat_track);
    assert!(!s.autoplay_enabled);
    assert!(s.filter_explicit_content);
    assert_eq!(s.last_error.as_deref(), Some(AUDIO_KEY_REFUSED));

    // SessionDisconnected means Connect device became inactive (another device
    // took over), NOT that the Spotify session died.
    engine.handle_player_event(
        &PlayerEvent::SessionDisconnected {
            connection_id: "conn-1".into(),
            user_name: "tv_listener".into(),
        },
        t0,
    );
    let after_inactive = engine.state_snapshot();
    assert!(
        after_inactive.session_connected,
        "SessionDisconnected must keep session_connected == true"
    );
    assert!(after_inactive.active_client.is_empty());

    engine.handle_player_event(
        &PlayerEvent::Stopped {
            play_request_id: 42,
            track_id: u2,
        },
        t0,
    );
    assert_eq!(engine.state_snapshot().playback, Playback::Stopped);
}

#[test]
fn true_gapless_transitions_and_sink_bridge_hooks() {
    let mut engine = WebOsPlaybackEngine::new(EngineConfig::default());
    let u1 = track_uri("1111111111111111111111");
    let u2 = track_uri("2222222222222222222222");
    let u3 = track_uri("3333333333333333333333");
    engine.set_queue(vec![u1.to_uri(), u2.to_uri(), u3.to_uri()], 0);
    let now = Instant::now();

    // Mark u2 unavailable; TimeToPreloadNextTrack should skip u2 and preload u3.
    engine.handle_player_event(
        &PlayerEvent::Unavailable {
            play_request_id: 1,
            track_id: u2,
        },
        now,
    );
    let preload = engine.handle_player_event(
        &PlayerEvent::TimeToPreloadNextTrack {
            play_request_id: 1,
            track_id: u1.clone(),
        },
        now,
    );
    assert_eq!(preload, Some(GaplessAction::Preload(u3.to_uri())));

    // Natural EndOfTrack promotes u3 seamlessly with 0 sink resets and signals
    // a gapless track boundary on SinkBridge.
    let end_action = engine.handle_player_event(
        &PlayerEvent::EndOfTrack {
            play_request_id: 1,
            track_id: u1,
        },
        now,
    );
    assert_eq!(
        end_action,
        Some(GaplessAction::AdvanceGapless {
            uri: u3.to_uri(),
            was_preloaded: true,
        })
    );
    // Following TrackChanged for u3 recognizes GaplessNatural without double-counting.
    engine.handle_player_event(
        &PlayerEvent::TrackChanged {
            audio_item: Box::new(make_audio_item(&u3.to_uri(), "Track 3", 180_000, false)),
        },
        now,
    );
    assert_eq!(engine.gapless_metrics(), (1, 0));
    assert_eq!(engine.sink_bridge().requested_track_boundaries(), 1);
    assert_eq!(engine.sink_bridge().requested_seek_flushes(), 0);

    // RepeatMode::Track preloads u3 again.
    engine
        .execute_command(PlaybackCommand::SetRepeat(RepeatMode::Track))
        .unwrap();
    let repeat_one = engine.handle_player_event(
        &PlayerEvent::TimeToPreloadNextTrack {
            play_request_id: 1,
            track_id: u3.clone(),
        },
        now,
    );
    assert_eq!(repeat_one, Some(GaplessAction::Preload(u3.to_uri())));

    // RepeatMode::Context wraps back to u1.
    engine
        .execute_command(PlaybackCommand::SetRepeat(RepeatMode::Context))
        .unwrap();
    let wrap = engine.handle_player_event(
        &PlayerEvent::TimeToPreloadNextTrack {
            play_request_id: 1,
            track_id: u3.clone(),
        },
        now,
    );
    assert_eq!(
        wrap,
        Some(GaplessAction::Preload(
            "spotify:track:1111111111111111111111".into()
        ))
    );

    // RepeatMode::Off at last track exhausts queue cleanly.
    engine
        .execute_command(PlaybackCommand::SetRepeat(RepeatMode::Off))
        .unwrap();
    engine
        .execute_command(PlaybackCommand::SetGapless(false))
        .unwrap();
    engine
        .execute_command(PlaybackCommand::SetGapless(true))
        .unwrap();
    let exhausted = engine.handle_player_event(
        &PlayerEvent::EndOfTrack {
            play_request_id: 1,
            track_id: u3,
        },
        now,
    );
    assert_eq!(exhausted, Some(GaplessAction::QueueExhausted));
    assert_eq!(engine.state_snapshot().playback, Playback::Stopped);

    // Previous on a queue where current is unavailable returns QueueExhausted
    // and stops playback cleanly.
    let solo = track_uri("4444444444444444444444");
    engine.set_queue(vec![solo.to_uri()], 0);
    engine.handle_player_event(
        &PlayerEvent::Unavailable {
            play_request_id: 2,
            track_id: solo,
        },
        now,
    );
    let prev_outcome = engine.execute_command(PlaybackCommand::Previous).unwrap();
    assert_eq!(
        prev_outcome.gapless_action,
        Some(GaplessAction::QueueExhausted)
    );
    assert_eq!(engine.state_snapshot().playback, Playback::Stopped);
}

#[test]
fn seeking_clamping_volume_scaling_and_bitrate_commands() {
    let mut engine = WebOsPlaybackEngine::new(EngineConfig::default());
    let u1 = track_uri("14XWXWv5FoCbFzLksawpEe");
    let t0 = Instant::now();

    engine.handle_player_event(
        &PlayerEvent::TrackChanged {
            audio_item: Box::new(make_audio_item(&u1.to_uri(), "Bounded", 60_000, false)),
        },
        t0,
    );
    engine.handle_player_event(
        &PlayerEvent::Playing {
            play_request_id: 1,
            track_id: u1,
            position_ms: 5_000,
        },
        t0,
    );

    // Seek beyond duration clamps to 60_000, marks ManualInterrupt, and flushes sink.
    let seek_outcome = engine
        .execute_command(PlaybackCommand::Seek(99_999))
        .unwrap();
    assert_eq!(
        seek_outcome.transition,
        Some(TransitionKind::ManualInterrupt)
    );
    assert_eq!(engine.state_snapshot().position_ms, 60_000);
    assert_eq!(engine.gapless_metrics().1, 1);
    assert_eq!(engine.sink_bridge().requested_seek_flushes(), 1);

    // Volume scaling 0..=65535 <-> 0..=100%.
    let raw = engine.set_volume_percent(75).unwrap();
    assert_eq!(volume_u16_to_percent(raw), 75);
    assert_eq!(engine.state_snapshot().volume, raw);
    assert_eq!(engine.state_snapshot().volume_percent(), 75);
    assert_eq!(percent_to_volume_u16(0), 0);
    assert_eq!(percent_to_volume_u16(100), u16::MAX);

    // Bitrate and normalisation changes flag player reload only when value changes.
    let b1 = engine
        .execute_command(PlaybackCommand::UpdateBitrate(160))
        .unwrap();
    assert!(b1.requires_player_reload);
    assert_eq!(engine.state_snapshot().bitrate_kbps, 160);

    let b2 = engine
        .execute_command(PlaybackCommand::UpdateBitrate(160))
        .unwrap();
    assert!(!b2.requires_player_reload);

    let n1 = engine
        .execute_command(PlaybackCommand::SetNormalisation(false))
        .unwrap();
    assert!(n1.requires_player_reload);
    assert!(!engine.state_snapshot().normalisation_enabled);
}

#[tokio::test]
async fn async_event_consumer_updates_state_and_triggers_gapless_preload() {
    let mut engine = WebOsPlaybackEngine::with_headless_player(EngineConfig::default())
        .expect("headless librespot player wired to WebOsAudioSink");
    assert!(engine.has_live_player());
    assert!(engine.has_event_loop());

    let notifications = Arc::new(AtomicUsize::new(0));
    let notify_counter = Arc::clone(&notifications);
    engine.set_notify(Some(Arc::new(move |_state| {
        notify_counter.fetch_add(1, Ordering::Relaxed);
    })));

    let u1 = track_uri("1111111111111111111111");
    let u2 = track_uri("2222222222222222222222");
    engine.set_queue(vec![u1.to_uri(), u2.to_uri()], 0);

    // 1) Verify real librespot::Player::get_player_event_channel() consumer task.
    let player = engine.live_player().expect("live player");
    player.emit_volume_changed_event(41_234);

    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline
        && (engine.state_snapshot().volume != 41_234 || notifications.load(Ordering::Relaxed) == 0)
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(engine.state_snapshot().volume, 41_234);
    assert!(
        notifications.load(Ordering::Relaxed) > 0,
        "live Player event channel must deliver notifications after late set_notify"
    );

    // 2) Verify spawned consumer processes TrackChanged + TimeToPreloadNextTrack asynchronously.
    let (tx, rx) = mpsc::unbounded_channel();
    let task = engine.spawn_event_consumer(rx);

    tx.send(PlayerEvent::PlayRequestIdChanged { play_request_id: 7 })
        .unwrap();
    tx.send(PlayerEvent::TrackChanged {
        audio_item: Box::new(make_audio_item(
            &u1.to_uri(),
            "Async Track 1",
            90_000,
            false,
        )),
    })
    .unwrap();
    tx.send(PlayerEvent::Playing {
        play_request_id: 7,
        track_id: u1.clone(),
        position_ms: 80_000,
    })
    .unwrap();
    tx.send(PlayerEvent::TimeToPreloadNextTrack {
        play_request_id: 7,
        track_id: u1,
    })
    .unwrap();
    drop(tx);
    task.await.expect("event consumer task exits cleanly");

    let s = engine.state_snapshot();
    assert_eq!(s.track_name, "Async Track 1");
    assert!(s.playing);
    assert_eq!(s.preloaded_uri.as_deref(), Some(u2.to_uri().as_str()));
    assert!(notifications.load(Ordering::Relaxed) >= 3);
}

#[tokio::test]
async fn disconnect_preserves_queue_and_offline_reconnect_is_honest() {
    let mut engine = WebOsPlaybackEngine::with_headless_player(EngineConfig::default())
        .expect("headless librespot player wired to WebOsAudioSink");

    let queue = vec![
        "spotify:track:1111111111111111111111".to_string(),
        "spotify:track:2222222222222222222222".to_string(),
        "spotify:track:3333333333333333333333".to_string(),
    ];
    engine.set_queue(queue.clone(), 0);

    engine
        .execute_command(PlaybackCommand::LoadUri {
            uri: queue[0].clone(),
            start_ms: 12_345,
        })
        .unwrap();
    engine.execute_command(PlaybackCommand::Play).unwrap();

    // Disconnect preserves queue and interrupted playback snapshot.
    engine.execute_command(PlaybackCommand::Disconnect).unwrap();
    let disconnected = engine.state_snapshot();
    assert!(!disconnected.session_connected);
    assert_eq!(engine.queue_snapshot(), queue);
    let saved = engine
        .interrupted_snapshot()
        .expect("interrupted playback snapshot saved");
    assert_eq!(saved.track_uri.as_deref(), Some(queue[0].as_str()));
    assert!(saved.position_ms >= 12_345);
    assert!(saved.was_playing);

    // Synchronous PlaybackCommand::Reconnect must NOT falsely claim session_connected = true
    // on a dead session; it honestly signals `reconnect_required = true`.
    let outcome = engine.execute_command(PlaybackCommand::Reconnect).unwrap();
    assert!(outcome.reconnect_required);
    assert!(!engine.state_snapshot().session_connected);
    assert_eq!(engine.queue_snapshot(), queue);

    // Async reconnect without stored/provided credentials fails cleanly with an error.
    assert!(engine.reconnect(None).await.is_err());
    assert!(!engine.state_snapshot().session_connected);
    assert_eq!(engine.queue_snapshot(), queue);
}

#[test]
fn soloist_honestly_unsupported_exact_failure_parity_and_fallback() {
    assert!(!SoloistEngine::supported());

    let mut soloist = SoloistEngine::new();
    let valid_key = SoloistKey {
        account: "acct_webos".into(),
        value: "valid_key_0123456789".into(),
    };
    assert_eq!(
        soloist.start(Some(&valid_key)),
        Err(SoloistFailure::Unsupported)
    );
    assert_eq!(
        soloist.status(),
        &SoloistStatus::Failed(SoloistFailure::Unsupported)
    );

    // Exact upstream SoloistFailure retry policy (upstream/src/soloist/mod.rs:68-73).
    for non_retriable in [
        SoloistFailure::Unsupported,
        SoloistFailure::InvalidKey,
        SoloistFailure::KeyStore,
        SoloistFailure::Expired,
        SoloistFailure::BadBuild,
    ] {
        assert!(!non_retriable.retries());
    }
    for retriable in [
        SoloistFailure::NotSignedIn,
        SoloistFailure::Download,
        SoloistFailure::NotReady,
        SoloistFailure::SlowStart,
        SoloistFailure::Stopped,
        SoloistFailure::Unstable,
        SoloistFailure::AudioLost,
        SoloistFailure::Other("oops".into()),
    ] {
        assert!(retriable.retries());
    }

    // Edge cases for SoloistKey::valid() matching upstream.
    assert!(valid_key.valid());
    assert!(
        !SoloistKey {
            account: "".into(),
            value: "abc".into(),
        }
        .valid()
    );
    assert!(
        !SoloistKey {
            account: "acct".into(),
            value: "".into(),
        }
        .valid()
    );
    assert!(
        !SoloistKey {
            account: "acct".into(),
            value: "abc def".into(),
        }
        .valid()
    );
    assert!(
        !SoloistKey {
            account: "acct".into(),
            value: "abc\n".into(),
        }
        .valid()
    );
    assert!(
        !SoloistKey {
            account: "acct".into(),
            value: "ключ".into(),
        }
        .valid()
    );
    assert!(
        SoloistKey {
            account: "acct".into(),
            value: "x".repeat(4096),
        }
        .valid()
    );
    assert!(
        !SoloistKey {
            account: "acct".into(),
            value: "x".repeat(4097),
        }
        .valid()
    );

    // Quality preferences map cleanly to librespot bitrates on webOS.
    assert_eq!(
        SoloistQualityPrefs {
            quality: Some(2),
            normalize: true
        }
        .to_librespot_bitrate_kbps(),
        96
    );
    assert_eq!(
        SoloistQualityPrefs {
            quality: Some(3),
            normalize: true
        }
        .to_librespot_bitrate_kbps(),
        160
    );
    assert_eq!(
        SoloistQualityPrefs {
            quality: Some(5),
            normalize: false
        }
        .normalized_quality(),
        Some(AudioQuality::Lossless)
    );
    assert_eq!(
        SoloistQualityPrefs {
            quality: Some(5),
            normalize: false
        }
        .to_librespot_bitrate_kbps(),
        320
    );

    // Engine transparently routes Soloist requests to Librespot.
    let mut engine = WebOsPlaybackEngine::new(EngineConfig::default());
    let (active, failure) = engine.request_backend(PlaybackBackend::Soloist, Some(&valid_key));
    assert_eq!(active, PlaybackBackend::Librespot);
    assert_eq!(failure, Some(SoloistFailure::Unsupported));
    assert_eq!(
        engine.state_snapshot().active_backend,
        PlaybackBackend::Librespot
    );
    assert_eq!(
        engine.soloist_status(),
        &SoloistStatus::Failed(SoloistFailure::Unsupported)
    );
    assert_eq!(engine.soloist_router().fallback_count(), 1);
}

#[test]
fn normalisation_config_commands_and_seek_coalescing() {
    use spotifast::platform::webos::player_engine::DEFAULT_SEEK_DEBOUNCE;

    let cfg = EngineConfig {
        normalisation_type: NormalisationType::Album,
        normalisation_method: NormalisationMethod::Basic,
        normalisation_pregain_db: -2.5,
        ..EngineConfig::default()
    }
    .with_local_files_dirs(vec![PathBuf::from("/media/usb0/HiRes")]);

    let pcfg = cfg.build_player_config(None);
    assert_eq!(pcfg.normalisation_type, NormalisationType::Album);
    assert_eq!(pcfg.normalisation_method, NormalisationMethod::Basic);
    assert!((pcfg.normalisation_pregain_db - (-2.5)).abs() < f64::EPSILON);
    assert_eq!(
        pcfg.local_file_directories,
        vec![PathBuf::from("/media/usb0/HiRes")]
    );

    let mut engine = WebOsPlaybackEngine::new(cfg);
    let u1 = track_uri("1111111111111111111111");
    let t0 = Instant::now();
    engine.handle_player_event(
        &PlayerEvent::TrackChanged {
            audio_item: Box::new(make_audio_item(&u1.to_uri(), "Seekable", 120_000, false)),
        },
        t0,
    );

    // NormalisationType / Method / PregainDb commands flag reload only when changed.
    let r1 = engine
        .execute_command(PlaybackCommand::SetNormalisationType(
            NormalisationType::Track,
        ))
        .unwrap();
    assert!(r1.requires_player_reload);
    assert_eq!(
        engine.state_snapshot().normalisation_type,
        NormalisationType::Track
    );
    let r2 = engine
        .execute_command(PlaybackCommand::SetNormalisationType(
            NormalisationType::Track,
        ))
        .unwrap();
    assert!(!r2.requires_player_reload);

    let m1 = engine
        .execute_command(PlaybackCommand::SetNormalisationMethod(
            NormalisationMethod::Dynamic,
        ))
        .unwrap();
    assert!(m1.requires_player_reload);

    let p1 = engine
        .execute_command(PlaybackCommand::SetNormalisationPregainDb(1.5))
        .unwrap();
    assert!(p1.requires_player_reload);
    assert!((engine.state_snapshot().normalisation_pregain_db - 1.5).abs() < f64::EPSILON);

    // Seek coalescing: first seek dispatches immediately, rapid follow-ups within
    // DEFAULT_SEEK_DEBOUNCE coalesce into pending_seek_ms without extra sink flushes.
    let first = engine.queue_seek(10_000, t0).unwrap();
    assert!(first.is_some());
    assert_eq!(engine.sink_bridge().requested_seek_flushes(), 1);
    assert_eq!(engine.state_snapshot().seek_sequence, 1);

    let coalesced1 = engine
        .queue_seek(25_000, t0 + Duration::from_millis(40))
        .unwrap();
    assert!(coalesced1.is_none());
    assert_eq!(engine.pending_seek_ms(), Some(25_000));
    assert_eq!(engine.state_snapshot().position_ms, 25_000);
    assert_eq!(engine.sink_bridge().requested_seek_flushes(), 1);

    let coalesced2 = engine
        .queue_seek(45_000, t0 + Duration::from_millis(80))
        .unwrap();
    assert!(coalesced2.is_none());
    assert_eq!(engine.pending_seek_ms(), Some(45_000));
    assert_eq!(engine.sink_bridge().requested_seek_flushes(), 1);

    // After debounce window, next seek or flush dispatches the coalesced position.
    let flushed = engine
        .flush_pending_seek(t0 + DEFAULT_SEEK_DEBOUNCE + Duration::from_millis(10))
        .unwrap();
    assert!(flushed.is_some());
    assert_eq!(engine.pending_seek_ms(), None);
    assert_eq!(engine.sink_bridge().requested_seek_flushes(), 2);
    assert_eq!(engine.state_snapshot().seek_sequence, 2);
}

#[test]
fn interrupt_write_gate_and_focus_lifecycle_commands() {
    let mut engine = WebOsPlaybackEngine::new(EngineConfig::default());
    let u1 = track_uri("1111111111111111111111");
    let u2 = track_uri("2222222222222222222222");
    engine.set_queue(vec![u1.to_uri(), u2.to_uri()], 0);
    let now = Instant::now();

    assert!(!engine.sink_bridge().waiting_for_track());

    // Next closes the write-gate and requests a seek flush.
    engine.execute_command(PlaybackCommand::Next).unwrap();
    assert!(engine.sink_bridge().waiting_for_track());
    assert_eq!(engine.sink_bridge().requested_seek_flushes(), 1);

    // TrackChanged opens the write-gate.
    engine.handle_player_event(
        &PlayerEvent::TrackChanged {
            audio_item: Box::new(make_audio_item(&u2.to_uri(), "Next", 150_000, false)),
        },
        now,
    );
    assert!(!engine.sink_bridge().waiting_for_track());

    // Seeked also opens the write-gate (e.g. Previous rewind).
    engine.execute_command(PlaybackCommand::Previous).unwrap();
    assert!(engine.sink_bridge().waiting_for_track());
    engine.handle_player_event(
        &PlayerEvent::Seeked {
            play_request_id: 1,
            track_id: u2.clone(),
            position_ms: 0,
        },
        now,
    );
    assert!(!engine.sink_bridge().waiting_for_track());

    // Lifecycle & audio focus commands.
    engine.execute_command(PlaybackCommand::Play).unwrap();
    assert!(engine.state_snapshot().playing);

    engine.execute_command(PlaybackCommand::DuckAudio).unwrap();
    assert!(engine.sink_bridge().is_ducked());

    engine
        .execute_command(PlaybackCommand::UnduckAudio)
        .unwrap();
    assert!(!engine.sink_bridge().is_ducked());

    engine
        .execute_command(PlaybackCommand::PauseForBackground)
        .unwrap();
    assert!(engine.sink_bridge().is_background_paused());
    assert!(!engine.state_snapshot().playing);

    engine
        .execute_command(PlaybackCommand::ResumeFromForeground)
        .unwrap();
    assert!(!engine.sink_bridge().is_background_paused());

    engine
        .execute_command(PlaybackCommand::ReleaseFocus)
        .unwrap();
    assert!(engine.sink_bridge().is_focus_released());
}

#[test]
fn stall_watchdog_7s_reconnect_backoff_and_soloist_modules() {
    use spotifast::platform::webos::player_engine::{
        ReconnectBackoff, STALL_AFTER, SoloistCommand, SoloistListeningVolume,
        SoloistPlaybackSnapshot, SoloistPriorityPlan,
    };

    let engine = WebOsPlaybackEngine::new(EngineConfig::default());
    let u1 = track_uri("1111111111111111111111");
    let t0 = Instant::now();

    engine.handle_player_event(
        &PlayerEvent::Playing {
            play_request_id: 1,
            track_id: u1.clone(),
            position_ms: 10_000,
        },
        t0,
    );
    assert!(!engine.check_stall(t0 + Duration::from_secs(6), false));
    assert!(!engine.is_stalled());

    // At 7s without events (and not excused), stall watchdog triggers.
    assert!(engine.check_stall(t0 + STALL_AFTER, false));
    assert!(engine.is_stalled());
    let st = engine.state_snapshot();
    assert!(st.stalled);
    assert!(st.loading);
    assert!(st.position_updated_at.is_none());

    // Subsequent PositionChanged clears stall.
    engine.handle_player_event(
        &PlayerEvent::PositionChanged {
            play_request_id: 1,
            track_id: u1,
            position_ms: 11_000,
        },
        t0 + Duration::from_secs(8),
    );
    assert!(!engine.is_stalled());
    assert!(!engine.state_snapshot().stalled);

    // ReconnectBackoff exponential progression capped at 30s.
    let backoff = ReconnectBackoff::default();
    assert_eq!(backoff.delay_for_attempt(0), Duration::from_secs(1));
    assert_eq!(backoff.delay_for_attempt(1), Duration::from_secs(2));
    assert_eq!(backoff.delay_for_attempt(2), Duration::from_secs(4));
    assert_eq!(backoff.delay_for_attempt(5), Duration::from_secs(30));

    // SoloistFailure::Display matches upstream Debug/Other formatting.
    assert_eq!(format!("{}", SoloistFailure::Unsupported), "Unsupported");
    assert_eq!(
        format!("{}", SoloistFailure::Other("custom err".into())),
        "custom err"
    );

    // Capability report documents PipeWire / glibc 2.12 rather than blanket arch check.
    let cap = SoloistEngine::detect_capability();
    assert!(!cap.supported);
    assert!(!cap.reason.is_empty());

    // Non-desktop Soloist protocol, volume, and priority modules work on webOS.
    let cmd_json = SoloistCommand::Seek(42_000).to_json();
    assert_eq!(cmd_json["command"], "seek_to");
    assert_eq!(cmd_json["position"], 42_000);

    let state_json = serde_json::json!({
        "type": "playback_state",
        "is_active": true,
        "status": "playing",
        "position_ms": 15_200,
        "volume": 80,
        "shuffle": true,
        "repeating_context": false,
        "repeating_track": true,
        "track": { "uri": "spotify:track:1111111111111111111111", "name": "HiRes", "duration_ms": 200_000 }
    });
    let snap = SoloistPlaybackSnapshot::from_state_json(&state_json, 200).unwrap();
    assert!(snap.playing);
    assert_eq!(snap.position_ms, 15_000);
    assert_eq!(snap.volume_percent, 80);

    let mut lvol = SoloistListeningVolume::default();
    let (send, remembered) = lvol.observe(&state_json, true, Some(65), t0);
    assert_eq!(send, Some(65));
    assert_eq!(remembered, None);

    let prio = SoloistPriorityPlan::default();
    assert_eq!(prio.rt_priority, 15);
    assert_eq!(prio.nice_level, -11);
}

#[tokio::test]
async fn live_player_reload_single_seek_sequence_and_clean_shutdown() {
    let mut engine = WebOsPlaybackEngine::with_headless_player(EngineConfig::default())
        .expect("headless librespot player");
    assert!(engine.has_live_player());
    assert!(engine.session_cache().is_some());

    let u1 = track_uri("1111111111111111111111");
    let u2 = track_uri("2222222222222222222222");
    engine.set_queue(vec![u1.to_uri(), u2.to_uri()], 0);

    let t0 = Instant::now();
    engine.handle_player_event(
        &PlayerEvent::TrackChanged {
            audio_item: Box::new(make_audio_item(&u1.to_uri(), "Live Track", 120_000, false)),
        },
        t0,
    );
    engine.handle_player_event(
        &PlayerEvent::Playing {
            play_request_id: 1,
            track_id: u1.clone(),
            position_ms: 5_000,
        },
        t0,
    );

    // On a live runtime, Seek does NOT pre-increment seek_sequence; only Seeked does.
    engine
        .execute_command(PlaybackCommand::Seek(30_000))
        .unwrap();
    assert_eq!(engine.state_snapshot().seek_sequence, 0);
    engine.handle_player_event(
        &PlayerEvent::Seeked {
            play_request_id: 1,
            track_id: u1.clone(),
            position_ms: 30_000,
        },
        t0,
    );
    assert_eq!(engine.state_snapshot().seek_sequence, 1);

    // UpdateBitrate triggers real reload_player() on active runtime while preserving track/state.
    let prev_player_ptr = Arc::as_ptr(&engine.live_player().unwrap());
    let outcome = engine
        .execute_command(PlaybackCommand::UpdateBitrate(96))
        .unwrap();
    assert!(outcome.requires_player_reload);
    let new_player_ptr = Arc::as_ptr(&engine.live_player().unwrap());
    assert_ne!(
        prev_player_ptr, new_player_ptr,
        "reload_player must replace the active librespot Player"
    );
    assert_eq!(engine.state_snapshot().bitrate_kbps, 96);
    assert_eq!(
        engine.state_snapshot().track_uri.as_deref(),
        Some(u1.to_uri().as_str())
    );

    // Clean shutdown tears down runtime without hanging.
    engine.shutdown();
    assert!(!engine.has_live_player());
    assert!(!engine.state_snapshot().session_connected);
}
