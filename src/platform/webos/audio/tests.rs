use super::*;
use librespot_playback::audio_backend::Sink;
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;

use crate::eq;

#[test]
fn f32_to_s16_saturates_out_of_range_samples() {
    assert_eq!(f32_to_s16(0.0), 0);
    assert_eq!(f32_to_s16(1.0), 32767);
    assert_eq!(f32_to_s16(2.5), 32767);
    assert_eq!(f32_to_s16(-1.0), -32767);
    assert_eq!(f32_to_s16(-2.5), -32767);
}

#[test]
fn parse_quantum_samples_clamps_to_power_of_two_range() {
    assert_eq!(parse_quantum_samples(None), 1024);
    assert_eq!(parse_quantum_samples(Some("")), 1024);
    assert_eq!(parse_quantum_samples(Some("abc")), 1024);
    assert_eq!(parse_quantum_samples(Some("0")), 1024);
    assert_eq!(parse_quantum_samples(Some("256")), 512);
    assert_eq!(parse_quantum_samples(Some("512")), 512);
    assert_eq!(parse_quantum_samples(Some("1024")), 1024);
    assert_eq!(parse_quantum_samples(Some("1500")), 2048);
    assert_eq!(parse_quantum_samples(Some("4096")), 2048);
}

#[test]
fn validate_obtained_spec_accepts_negotiated_rates_and_rejects_invalid_format() {
    let negotiated = validate_obtained_spec(48_000, 2, 1024, 44_100, AUDIO_S16LSB, 2, 512).unwrap();
    assert_eq!(negotiated.sample_rate, 44_100);
    assert_eq!(negotiated.channels, 2);
    assert_eq!(negotiated.quantum_samples, 512);

    let mono = validate_obtained_spec(48_000, 2, 1024, 48_000, AUDIO_S16LSB, 1, 1024).unwrap();
    assert_eq!(mono.channels, 1);

    // Wrong format rejected.
    assert!(validate_obtained_spec(48_000, 2, 1024, 48_000, 0x8120, 2, 1024).is_err());
    // Unsupported 6-channel surround rejected.
    assert!(validate_obtained_spec(48_000, 2, 1024, 48_000, AUDIO_S16LSB, 6, 1024).is_err());
    // Out-of-range frequency rejected.
    assert!(validate_obtained_spec(48_000, 2, 1024, 1_000, AUDIO_S16LSB, 2, 1024).is_err());
}

#[test]
fn spsc_ring_wrap_around_and_drop_counting() {
    let ring = AudioRingBuffer::with_capacity(8);
    assert_eq!(ring.capacity(), 8);
    assert_eq!(ring.free_space(), 8);

    assert_eq!(ring.push_s16(&[1, 2, 3, 4, 5, 6]), 6);
    assert_eq!(ring.len(), 6);
    assert_eq!(ring.free_space(), 2);
    assert_eq!(ring.written_frames(), 3);

    let mut out = [0_i16; 4];
    ring.drain_into(&mut out);
    assert_eq!(out, [1, 2, 3, 4]);
    assert_eq!(ring.len(), 2);
    assert_eq!(ring.played_frames(), 2);

    // Push 7 samples when only 6 slots are free -> wraps around and drops 1.
    assert_eq!(ring.push_s16(&[10, 20, 30, 40, 50, 60, 70]), 6);
    assert_eq!(ring.dropped_samples(), 1);
    assert_eq!(ring.len(), 8);

    let mut all = [0_i16; 8];
    ring.drain_into(&mut all);
    assert_eq!(all, [5, 6, 10, 20, 30, 40, 50, 60]);
    assert!(ring.is_empty());
    assert_eq!(ring.underrun_callbacks(), 0);
    assert_eq!(ring.played_frames(), 6);
}

#[test]
fn ring_buffer_zero_fills_on_underflow_and_counts_underrun() {
    let ring = AudioRingBuffer::with_capacity(16);
    ring.push_s16(&[100, -200, 300]);
    let mut out = [999_i16; 6];
    ring.drain_into(&mut out);
    assert_eq!(out, [100, -200, 300, 0, 0, 0]);
    assert!(ring.is_empty());
    assert_eq!(ring.underrun_callbacks(), 1);
}

#[test]
fn atomic_flush_discards_stale_samples_without_producer_mutating_read_pos() {
    let ring = AudioRingBuffer::with_capacity(32);
    ring.push_s16(&[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(ring.len(), 8);

    let flush_gen = ring.request_flush();
    assert_eq!(flush_gen, 1);
    assert_eq!(ring.flush_generation(), 1);
    assert_eq!(ring.consumed_flush_generation(), 0);
    // Logical length is immediately 0 even before consumer acknowledges.
    assert!(ring.is_empty());

    // Consumer drains: advances its own read_pos to write_pos and outputs silence.
    let mut flushed_out = [99_i16; 4];
    ring.drain_into(&mut flushed_out);
    assert_eq!(flushed_out, [0, 0, 0, 0]);
    assert_eq!(ring.consumed_flush_generation(), 1);
    assert!(ring.is_empty());

    // Post-flush samples pushed after acknowledgement are read cleanly.
    ring.push_s16(&[101, 102, 103, 104]);
    assert_eq!(ring.len(), 4);
    let mut out = [0_i16; 4];
    ring.drain_into(&mut out);
    assert_eq!(out, [101, 102, 103, 104]);
    assert!(ring.is_empty());
}

#[test]
fn resampler_produces_48khz_from_44100hz_stereo() {
    let mut out = WebOsAudioOutput::headless();
    // 4410 stereo frames = 0.1s at 44.1 kHz
    let input = vec![0.25_f32; 4410 * 2];
    out.push_44100_f32(&input);
    let produced_frames = out.ring().len() / 2;
    assert!(
        (4700..=4850).contains(&produced_frames),
        "expected ~4800 48kHz frames, got {produced_frames}"
    );
}

#[test]
fn transport_fade_ramps_smoothly_to_full_and_silent() {
    let mut fade = TransportFade::default();
    fade.fade_in();
    let mut samples = vec![1.0_f32; (TRANSPORT_FADE_FRAMES + 4) * 2];
    fade.apply_stereo(&mut samples);
    assert_eq!(fade, TransportFade::Full);
    assert!(samples[0] > 0.0 && samples[0] < 0.01);
    assert!((samples[samples.len() - 1] - 1.0).abs() < 1e-6);

    fade.fade_out();
    let mut tail = vec![1.0_f32; (TRANSPORT_FADE_FRAMES + 4) * 2];
    fade.apply_stereo(&mut tail);
    assert_eq!(fade, TransportFade::Silent);
    assert!((tail[tail.len() - 1]).abs() < 1e-6);
}

#[test]
fn transport_fade_mid_reversal_has_no_click_discontinuity() {
    let mut fade = TransportFade::default();
    fade.fade_in_at_rate(48_000);

    // Ramp halfway up (240 frames of 480).
    let mut part1 = vec![1.0_f32; 240 * 2];
    fade.apply_stereo(&mut part1);
    let mid_gain = fade.current_gain();
    assert!((mid_gain - 0.5).abs() < 0.01, "mid_gain={mid_gain}");

    // Reverse to fade-out mid-ramp: must start from ~0.5, NOT jump to 1.0.
    fade.fade_out_at_rate(48_000);
    let mut part2 = vec![1.0_f32; 260 * 2];
    fade.apply_stereo(&mut part2);
    assert_eq!(fade, TransportFade::Silent);

    // Verify max sample-to-sample delta across the entire joined left channel.
    let left: Vec<f32> = part1
        .as_chunks::<2>()
        .0
        .iter()
        .chain(part2.as_chunks::<2>().0.iter())
        .map(|frame| frame[0])
        .collect();
    let max_delta = left
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0_f32, f32::max);
    let expected_step = 1.0 / TRANSPORT_FADE_FRAMES as f32;
    assert!(
        max_delta <= expected_step * 1.5,
        "click detected on mid-fade reversal: max_delta={max_delta}, expected<={}",
        expected_step * 1.5
    );
}

#[test]
fn rt_gain_envelope_ramps_and_reverses_smoothly() {
    let env = RtGainEnvelope::new(48_000, 0.0, 10);
    env.ramp_to(1.0, 10);
    let mut prev = 0.0_f32;
    for _ in 0..240 {
        let g = env.next_gain_rt();
        assert!((g - prev).abs() < 0.005);
        prev = g;
    }
    assert!((prev - 0.5).abs() < 0.02);

    env.ramp_to(0.0, 10);
    for _ in 0..250 {
        let g = env.next_gain_rt();
        assert!((g - prev).abs() < 0.005);
        prev = g;
    }
    assert!(env.is_silent());
}

#[test]
fn audio_tap_wait_free_window_and_clear() {
    let tap = AudioTap::with_capacity(128);
    assert!(tap.is_empty());

    let stereo: Vec<f32> = (0..64)
        .flat_map(|i| {
            let v = i as f32 / 64.0;
            [v, v]
        })
        .collect();
    tap.push_stereo_f32(&stereo, 1.0);
    assert_eq!(tap.len(), 64);

    let win = tap.window(16, 0);
    assert_eq!(win.len(), 16);
    assert!((win[15] - 63.0 / 64.0).abs() < 1e-6);

    let lagged = tap.window(8, 8);
    assert!((lagged[7] - 55.0 / 64.0).abs() < 1e-6);

    tap.clear();
    assert!(tap.is_empty());
    assert!(tap.window(8, 0).iter().all(|&s| s == 0.0));
}

#[test]
fn webos_audio_sink_start_write_stop_and_paused_cpu_guarantee() {
    let bus = AudioRuntimeBus::new();
    let output = WebOsAudioOutput::headless_with_bus(bus);
    let mut sink = WebOsAudioSink::with_output(output, eq::shared());
    assert!(sink.output().is_paused());
    assert!(sink.telemetry().paused);
    assert_eq!(sink.focus_state(), AudioFocusState::Idle);

    sink.start().expect("sink start");
    assert!(!sink.output().is_paused());
    assert_eq!(sink.focus_state(), AudioFocusState::Acquired);

    let mut converter = Converter::new(None);
    // 4410 stereo frames at 44.1 kHz (0.1s)
    let packet = AudioPacket::Samples(vec![0.3_f64; 4410 * 2]);
    sink.write(packet, &mut converter).expect("sink write");

    let telem = sink.telemetry();
    assert_eq!(telem.sample_rate, WEBOS_SAMPLE_RATE);
    assert_eq!(telem.source_sample_rate, SOURCE_SAMPLE_RATE);
    assert!(!telem.paused);
    assert!(telem.ring_buffered_ms > 0);
    assert!(telem.written_frames > 0);

    // `Sink::stop()` performs a soft track-change flush keeping SDL2/focus alive
    // so rapid Next/Previous switches never destabilize webOS 3.5 `audiod`.
    sink.stop().expect("sink stop");
    let soft_stopped = sink.telemetry();
    assert!(!soft_stopped.paused);
    assert_eq!(soft_stopped.focus_state, AudioFocusState::Acquired);
    assert_eq!(soft_stopped.ring_buffered_ms, 0);
    assert!(sink.output().ring().is_empty());
    assert_eq!(soft_stopped.flush_generation, 1);

    // Full hardware stop (`stop_and_flush`) pauses SDL2 (0% CPU) and releases focus.
    sink.stop_and_flush();
    let stopped = sink.telemetry();
    assert!(stopped.paused);
    assert_eq!(stopped.focus_state, AudioFocusState::Idle);
    assert_eq!(stopped.ring_buffered_ms, 0);
    assert!(sink.output().ring().is_empty());
    assert_eq!(stopped.flush_generation, 2);
}

#[test]
fn equal_power_crossfade_mixes_tail_and_incoming_smoothly() {
    let bus = AudioRuntimeBus::new();
    bus.set_crossfade_ms(200);
    let eq = eq::SharedEq::new(std::sync::Mutex::new(eq::EqSettings::default()));
    let mut sink =
        WebOsAudioSink::with_output(WebOsAudioOutput::headless_with_bus(Arc::clone(&bus)), eq);
    let mut conv = Converter::new(None);
    sink.start().unwrap();

    // Capture outgoing constant +0.5 signal into crossfade tail.
    bus.begin_crossfade_capture();
    let out_pkt = AudioPacket::Samples(vec![0.5_f64; 44_100 * 2 * 4]);
    sink.write(out_pkt, &mut conv).unwrap();
    assert!(bus.is_crossfade_tail_ready());

    // Arm handoff across stop() -> start() and write incoming -0.5 signal.
    bus.arm_crossfade_handoff();
    sink.stop().unwrap();
    sink.start().unwrap();
    assert!(sink.crossfade.is_mixing());

    let in_pkt = AudioPacket::Samples(vec![-0.5_f64; 44_100 * 2]);
    sink.write(in_pkt, &mut conv).unwrap();
    assert!(!sink.crossfade.is_mixing());
    assert!(!sink.output.ring().is_empty());
}

#[test]
fn stop_then_start_keeps_audio_audible_after_track_change_flush() {
    let bus = AudioRuntimeBus::new();
    bus.set_track_transition_fade_ms(TRANSPORT_FADE_MS);
    let eq = eq::SharedEq::new(std::sync::Mutex::new(eq::EqSettings::default()));
    let mut sink = WebOsAudioSink::with_output(WebOsAudioOutput::headless_with_bus(bus), eq);
    let mut conv = Converter::new(None);

    sink.start().expect("first start");
    assert!(sink.output.rt_state().transport_fade.target_gain() > 0.99);

    // Simulate track switch: stop() calls flush_for_track_change() which ramps
    // rt.transport_fade to 0.0 without pausing SDL or releasing audio focus.
    sink.stop().expect("stop");
    assert!(
        sink.output.rt_state().transport_fade.target_gain() < 0.01,
        "stop() should ramp transport_fade to silence"
    );

    // Next track starts while focus is still Acquired and SDL is unpaused.
    sink.start().expect("second start");
    assert!(
        sink.output.rt_state().transport_fade.target_gain() > 0.99,
        "start() must ramp transport_fade back to 1.0 after flush_for_track_change()"
    );

    // Push loud stereo samples and verify rendered RT callback output is non-zero.
    let loud = vec![0.5_f64; 4096];
    sink.write(AudioPacket::Samples(loud), &mut conv)
        .expect("write after second start");
    let mut out = vec![0_i16; 4096];
    sink.output
        .ring()
        .drain_into_with_rt(&mut out, sink.output.rt_state());
    let peak = out.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0);
    assert!(
        peak > 2000,
        "expected audible output after stop()->start(), got peak={peak}"
    );
}
