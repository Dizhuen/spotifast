#![cfg(feature = "webos")]

use std::f64::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use librespot_playback::audio_backend::Sink;
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use spotifast::eq;
use spotifast::platform::webos::audio::{
    AudioFocusState, AudioRingBuffer, AudioTap, DUCKING_GAIN, QUEUE_AHEAD_SAMPLES,
    SOURCE_SAMPLE_RATE, TransportFade, WEBOS_SAMPLE_RATE, WebOsAudioOutput, WebOsAudioSink,
};

#[test]
fn spsc_multithreaded_producer_and_rt_consumer_preserve_exact_samples() {
    let ring = AudioRingBuffer::with_capacity(4096);
    let total_samples: usize = 200_000;
    let producer_ring = ring.clone();
    let done = Arc::new(AtomicBool::new(false));
    let done_consumer = Arc::clone(&done);

    let producer = thread::spawn(move || {
        let mut produced = 0usize;
        let mut chunk = [0_i16; 256];
        while produced < total_samples {
            let n = chunk.len().min(total_samples - produced);
            for (i, slot) in chunk[..n].iter_mut().enumerate() {
                *slot = ((produced + i) % 30_000) as i16 - 15_000;
            }
            let mut offset = 0;
            while offset < n {
                let free = producer_ring.free_space();
                if free == 0 {
                    thread::yield_now();
                    continue;
                }
                let batch = (n - offset).min(free);
                let pushed = producer_ring.push_s16(&chunk[offset..offset + batch]);
                offset += pushed;
            }
            produced += n;
        }
        done.store(true, Ordering::Release);
    });

    let consumer_ring = ring.clone();
    let consumer = thread::spawn(move || {
        let mut received = Vec::with_capacity(total_samples);
        let mut block = [0_i16; 192];
        while received.len() < total_samples {
            let avail = consumer_ring.len();
            if avail == 0 {
                if done_consumer.load(Ordering::Acquire) && consumer_ring.is_empty() {
                    break;
                }
                thread::yield_now();
                continue;
            }
            let to_read = block.len().min(avail);
            consumer_ring.drain_into(&mut block[..to_read]);
            received.extend_from_slice(&block[..to_read]);
        }
        received
    });

    producer.join().expect("producer thread panicked");
    let received = consumer.join().expect("consumer thread panicked");

    assert_eq!(received.len(), total_samples);
    assert_eq!(ring.dropped_samples(), 0);
    assert_eq!(ring.underrun_callbacks(), 0);
    assert_eq!(ring.written_frames(), (total_samples / 2) as u64);
    assert_eq!(ring.played_frames(), (total_samples / 2) as u64);

    for (idx, &sample) in received.iter().enumerate() {
        let expected = (idx % 30_000) as i16 - 15_000;
        assert_eq!(sample, expected, "sample mismatch at index {idx}");
    }
}

#[test]
fn atomic_flush_seek_synchronization_under_concurrent_rt_draining() {
    let ring = AudioRingBuffer::with_capacity(2048);

    // Phase 1: push pre-seek sentinel audio (negative values).
    let pre_seek = vec![-12_345_i16; 1024];
    assert_eq!(ring.push_s16(&pre_seek), 1024);

    // Trigger atomic flush from any thread (never mutates read_pos or snapshots write_pos).
    let gen1 = ring.request_flush();
    assert_eq!(gen1, 1);
    assert!(ring.is_empty());

    // Consumer callback runs: advances read_pos to write_pos and outputs silence (zero stale audio).
    let mut flushed = vec![-1_i16; 512];
    ring.drain_into(&mut flushed);
    assert_eq!(ring.consumed_flush_generation(), 1);
    assert!(
        flushed.iter().all(|&s| s == 0),
        "stale pre-seek samples leaked past atomic flush"
    );

    // Push post-seek audio (positive values) after consumer acknowledged flush.
    let post_seek = vec![7_777_i16; 512];
    assert_eq!(ring.push_s16(&post_seek), 512);
    assert_eq!(ring.len(), 512);

    let mut out = vec![0_i16; 512];
    ring.drain_into(&mut out);
    assert!(
        out.iter().all(|&s| s == 7_777),
        "post-seek samples must play cleanly after flush acknowledgement"
    );

    // Phase 2: stress concurrent seeks while an RT consumer drains continuously.
    let stop_flag = Arc::new(AtomicBool::new(false));
    let consumer_ring = ring.clone();
    let consumer_stop = Arc::clone(&stop_flag);
    let consumer = thread::spawn(move || {
        let mut buf = [0_i16; 128];
        while !consumer_stop.load(Ordering::Acquire) {
            consumer_ring.drain_into(&mut buf);
            thread::yield_now();
        }
    });

    for epoch in 2..=25_u64 {
        let _ = ring.push_s16(&[100_i16; 256]);
        let flush_gen = ring.request_flush();
        assert_eq!(flush_gen, epoch);
        let _ = ring.push_s16(&[200_i16; 128]);
        thread::yield_now();
    }

    stop_flag.store(true, Ordering::Release);
    consumer.join().expect("consumer thread panicked");

    // Final drain must acknowledge the latest flush epoch cleanly.
    let mut final_buf = [0_i16; 256];
    ring.drain_into(&mut final_buf);
    assert_eq!(ring.consumed_flush_generation(), ring.flush_generation());
}

#[test]
fn mid_fade_reversal_continuity_has_zero_clicks_across_sample_rates() {
    for rate in [44_100_u32, 48_000_u32, 96_000_u32] {
        let mut fade = TransportFade::default();
        fade.fade_in_at_rate(rate);

        let full_frames = (rate as usize * 10) / 1_000;
        let half_frames = full_frames / 2;

        // Ramp halfway up.
        let mut up = vec![1.0_f32; half_frames * 2];
        fade.apply_stereo(&mut up);
        let mid_gain = fade.current_gain();
        assert!(
            (0.45..=0.55).contains(&mid_gain),
            "rate={rate}: expected mid_gain ~0.5, got {mid_gain}"
        );

        // Reverse direction to fade-out mid-ramp.
        fade.fade_out_at_rate(rate);
        let mut down = vec![1.0_f32; (half_frames + 16) * 2];
        fade.apply_stereo(&mut down);
        assert_eq!(fade, TransportFade::Silent);

        // Reverse again from 25% of fade-in -> fade-out -> fade-in.
        fade.fade_in_at_rate(rate);
        let mut quarter = vec![1.0_f32; (full_frames / 4) * 2];
        fade.apply_stereo(&mut quarter);
        fade.fade_out_at_rate(rate);
        let mut quarter_down = vec![1.0_f32; (full_frames / 4 + 8) * 2];
        fade.apply_stereo(&mut quarter_down);
        assert_eq!(fade, TransportFade::Silent);

        let max_allowed_delta = (1.0 / full_frames as f32) * 1.5;
        for segment in [
            up.iter().chain(down.iter()).copied().collect::<Vec<_>>(),
            quarter
                .iter()
                .chain(quarter_down.iter())
                .copied()
                .collect::<Vec<_>>(),
        ] {
            let left: Vec<f32> = segment.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
            let max_delta = left
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0_f32, f32::max);
            assert!(
                max_delta <= max_allowed_delta,
                "rate={rate}: discontinuity click detected (max_delta={max_delta}, limit={max_allowed_delta})"
            );
        }
    }
}

#[test]
fn audio_focus_lifecycle_background_pause_foreground_resume_and_ducking() {
    let output = WebOsAudioOutput::headless();
    let mut sink = WebOsAudioSink::with_output(output, eq::shared());
    let mut converter = Converter::new(None);

    // 1. Start playing in foreground.
    sink.start().expect("start");
    assert_eq!(sink.focus_state(), AudioFocusState::Acquired);
    assert!(!sink.output().is_paused());

    // Push steady audio and let RT transport fade reach full gain (1.0).
    let packet = AudioPacket::Samples(vec![0.5_f64; 4410 * 2]);
    sink.write(packet, &mut converter).expect("write");
    let mut warmup = vec![0_i16; 600 * 2];
    sink.output().drain_rt_callback(&mut warmup);
    assert!((sink.output().rt_state().transport_fade.current_gain() - 1.0).abs() < 1e-4);

    // 2. App minimizes / switches HDMI input -> click-free fade-out + pause (0% CPU).
    sink.on_lifecycle_background();
    assert_eq!(sink.focus_state(), AudioFocusState::PausedByLifecycle);
    assert!(sink.output().is_paused());
    assert_eq!(sink.output().rt_state().transport_fade.target_gain(), 0.0);

    // Simulate RT callback finishing the 10ms fade-out -> verify smooth ramp to 0.
    let mut fade_out_buf = vec![0_i16; 500 * 2];
    sink.output().drain_rt_callback(&mut fade_out_buf);
    assert!(sink.output().rt_state().transport_fade.is_silent());
    let left_out: Vec<i16> = fade_out_buf
        .as_chunks::<2>()
        .0
        .iter()
        .map(|f| f[0])
        .collect();
    assert_eq!(*left_out.last().unwrap(), 0);

    // 3. Return to foreground -> auto-resumes because playback was active before backgrounding.
    assert!(sink.on_lifecycle_foreground());
    assert_eq!(sink.focus_state(), AudioFocusState::Acquired);
    assert!(!sink.output().is_paused());
    assert_eq!(sink.output().rt_state().transport_fade.target_gain(), 1.0);

    // 4. Explicit user pause -> background -> foreground MUST NOT auto-play!
    sink.user_pause();
    assert!(sink.output().is_paused());
    assert_eq!(sink.focus_state(), AudioFocusState::Idle);

    sink.on_lifecycle_background();
    assert_eq!(sink.focus_state(), AudioFocusState::PausedByLifecycle);
    assert!(sink.output().is_paused());

    assert!(
        !sink.on_lifecycle_foreground(),
        "foreground must NOT auto-play when user explicitly paused before backgrounding"
    );
    assert!(sink.output().is_paused());
    assert_eq!(sink.focus_state(), AudioFocusState::Idle);

    // 5. Resume explicitly, then test transient focus loss -> regain (resumes).
    sink.user_resume();
    assert_eq!(sink.focus_state(), AudioFocusState::Acquired);
    assert!(!sink.output().is_paused());

    sink.on_focus_lost(true);
    assert_eq!(sink.focus_state(), AudioFocusState::Lost);
    assert!(sink.output().is_paused());

    assert!(sink.on_focus_regained());
    assert_eq!(sink.focus_state(), AudioFocusState::Acquired);
    assert!(!sink.output().is_paused());

    // 6. Permanent focus loss -> regain MUST NOT auto-resume.
    sink.on_focus_lost(false);
    assert_eq!(sink.focus_state(), AudioFocusState::Lost);
    assert!(sink.output().is_paused());
    assert!(!sink.on_focus_regained());
    assert!(sink.output().is_paused());

    // 7. Smooth ducking (0.25x gain) and unducking (1.0x gain).
    sink.user_resume();
    assert_eq!(sink.focus_state(), AudioFocusState::Acquired);
    sink.set_ducking(true);
    assert_eq!(sink.focus_state(), AudioFocusState::Ducking);
    assert!((sink.output().rt_state().ducking_gain.target_gain() - DUCKING_GAIN).abs() < 1e-4);

    // Flush earlier warmup audio and acknowledge via one RT callback, then push fresh 20_000 samples.
    let _ = sink.output().request_flush();
    let mut ack = [0_i16; 16];
    sink.output().drain_rt_callback(&mut ack);
    sink.output().ring().push_s16(&vec![20_000_i16; 1200 * 2]);
    let mut duck_buf = vec![0_i16; 1000 * 2];
    sink.output().drain_rt_callback(&mut duck_buf);
    let settled_gain = sink.output().rt_state().ducking_gain.current_gain();
    assert!(
        (settled_gain - DUCKING_GAIN).abs() < 0.01,
        "expected ducking gain ~{DUCKING_GAIN}, got {settled_gain}"
    );
    // Final samples should be ~20_000 * 0.25 = 5_000.
    let tail_sample = duck_buf[duck_buf.len() - 2];
    assert!(
        (4_800..=5_200).contains(&tail_sample),
        "expected ducked sample ~5000, got {tail_sample}"
    );

    sink.set_ducking(false);
    assert_eq!(sink.focus_state(), AudioFocusState::Acquired);
    assert!((sink.output().rt_state().ducking_gain.target_gain() - 1.0).abs() < 1e-4);
}

#[test]
fn dynamic_sample_rate_switching_resamples_cleanly_without_reopening_device() {
    let output = WebOsAudioOutput::headless();
    let mut sink = WebOsAudioSink::with_output(output, eq::shared());
    let mut converter = Converter::new(None);
    sink.start().expect("start");

    // Sequence: 44.1 kHz -> 48 kHz -> 96 kHz -> 44.1 kHz
    for rate in [44_100_u32, 48_000_u32, 96_000_u32, 44_100_u32] {
        sink.set_source_sample_rate(rate);
        assert_eq!(sink.telemetry().source_sample_rate, rate);
        assert_eq!(sink.telemetry().sample_rate, WEBOS_SAMPLE_RATE);

        // Drain any previous samples so we can measure this rate's exact output count.
        let mut scratch = vec![0_i16; sink.output().ring().len()];
        if !scratch.is_empty() {
            sink.output().ring().drain_into(&mut scratch);
        }

        // Feed 0.05s of stereo audio at `rate`.
        let in_frames = (rate as usize) / 20;
        let samples: Vec<f64> = (0..in_frames)
            .flat_map(|i| {
                let s = 0.25 * (TAU * 440.0 * i as f64 / f64::from(rate)).sin();
                [s, s]
            })
            .collect();
        sink.write(AudioPacket::Samples(samples), &mut converter)
            .expect("write at dynamic rate");

        let out_frames = sink.output().ring().len() / 2;
        // 0.05s at 48 kHz = 2400 frames (allow filter priming margin).
        assert!(
            (2250..=2450).contains(&out_frames),
            "rate={rate}: expected ~2400 output frames at 48 kHz, got {out_frames}"
        );
    }

    assert_eq!(sink.telemetry().source_sample_rate, SOURCE_SAMPLE_RATE);
    assert!(!sink.output().is_paused());
}

#[test]
fn gapless_track_boundary_preserves_continuous_sine_wave_with_zero_discontinuity() {
    let output = WebOsAudioOutput::headless();
    let mut sink = WebOsAudioSink::with_output(output, eq::shared());
    let mut converter = Converter::new(None);
    sink.start().expect("start");

    // Generate a continuous 440 Hz stereo sine wave split across a gapless track boundary.
    let rate = SOURCE_SAMPLE_RATE;
    let total_frames = 8820usize; // 0.2s at 44.1 kHz
    let split_frame = 4410usize;
    let full_wave: Vec<f64> = (0..total_frames)
        .flat_map(|i| {
            let s = 0.35 * (TAU * 440.0 * i as f64 / f64::from(rate)).sin();
            [s, s]
        })
        .collect();

    // Track 1
    sink.write(
        AudioPacket::Samples(full_wave[..split_frame * 2].to_vec()),
        &mut converter,
    )
    .expect("track 1 write");

    // Gapless boundary: MUST NOT flush, fade, pause, or reset DSP filters.
    let flush_gen_before = sink.output().ring().flush_generation();
    sink.mark_track_boundary();
    assert_eq!(sink.telemetry().track_boundaries, 1);
    assert_eq!(sink.output().ring().flush_generation(), flush_gen_before);
    assert!(!sink.output().is_paused());

    // Track 2 continues seamlessly from the exact next sine phase.
    sink.write(
        AudioPacket::Samples(full_wave[split_frame * 2..].to_vec()),
        &mut converter,
    )
    .expect("track 2 write");

    let buffered = sink.output().ring().len();
    let mut rendered = vec![0_i16; buffered];
    sink.output().ring().drain_into(&mut rendered);

    let left: Vec<i16> = rendered.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
    // Skip the initial 10ms fade-in + limiter lookahead (~1200 frames) and inspect
    // the entire steady-state region spanning the track boundary around frame ~4800.
    let boundary_region = &left[1500..left.len() - 100];
    let max_step = boundary_region
        .windows(2)
        .map(|w| (i32::from(w[1]) - i32::from(w[0])).abs())
        .max()
        .unwrap_or(0);

    // For a 440 Hz sine wave of amplitude ~0.35 * 32767 ≈ 11468 at 48 kHz,
    // theoretical max sample-to-sample step is 11468 * 2*pi*440/48000 ≈ 661.
    assert!(
        max_step < 900,
        "discontinuity detected across gapless track boundary: max_step={max_step}"
    );
}

#[test]
fn backpressure_wakes_immediately_on_stop_or_pause() {
    let output = Arc::new(WebOsAudioOutput::headless());
    output.acquire_focus();
    assert!(!output.is_paused());

    // Fill ring beyond QUEUE_AHEAD_SAMPLES so wait_for_backpressure blocks.
    let filler = vec![100_i16; QUEUE_AHEAD_SAMPLES + 2048];
    assert_eq!(output.ring().push_s16(&filler), filler.len());
    let flush_gen = output.ring().flush_generation();

    let waiter_out = Arc::clone(&output);
    let started = Instant::now();
    let waiter = thread::spawn(move || {
        let flushed = waiter_out.wait_for_backpressure(flush_gen);
        (flushed, started.elapsed())
    });

    // Give the waiter thread a moment to enter the condvar wait, then stop_and_flush().
    thread::sleep(Duration::from_millis(15));
    let stop_at = Instant::now();
    output.stop_and_flush();

    let (flushed, total_elapsed) = waiter.join().expect("waiter thread panicked");
    let wake_latency = stop_at.elapsed();

    assert!(flushed, "wait_for_backpressure should report flush abort");
    assert!(
        total_elapsed < Duration::from_millis(120),
        "backpressure did not wake immediately (total={total_elapsed:?}, wake={wake_latency:?})"
    );
}

#[test]
fn non_blocking_audio_tap_receives_post_eq_samples_and_clears_on_stop() {
    let tap = AudioTap::new();
    let output = WebOsAudioOutput::headless();
    let mut sink = WebOsAudioSink::with_output(output, eq::shared()).with_tap(Arc::clone(&tap));
    let mut converter = Converter::new(None);

    sink.start().expect("start");
    let packet = AudioPacket::Samples(vec![0.4_f64; 1024 * 2]);
    sink.write(packet, &mut converter).expect("write");

    assert_eq!(tap.len(), 1024);
    let win = tap.window(64, 0);
    assert!(win.iter().any(|&s| s.abs() > 0.1));

    sink.stop().expect("stop");
    assert!(tap.is_empty());
}

#[test]
fn user_pause_is_not_overridden_by_write_and_paused_writes_are_paced() {
    let output = WebOsAudioOutput::headless();
    let mut sink = WebOsAudioSink::with_output(output, eq::shared());
    let mut converter = Converter::new(None);

    sink.start().expect("start");
    assert!(!sink.output().is_paused());
    assert!(!sink.output().is_user_paused());

    // 1. User explicitly pauses -> an in-flight `write()` MUST NOT unpause or re-acquire focus,
    //    and MUST pace for the packet's real-time duration instead of spinning unpaced.
    sink.user_pause();
    assert!(sink.output().is_paused());
    assert!(sink.output().is_user_paused());
    assert_eq!(sink.focus_state(), AudioFocusState::Idle);

    // 2205 stereo frames at 44.1 kHz = 50 ms real-time duration.
    let packet_50ms = AudioPacket::Samples(vec![0.4_f64; 2205 * 2]);
    let t0 = Instant::now();
    sink.write(packet_50ms, &mut converter)
        .expect("write while user-paused");
    let elapsed_user_pause = t0.elapsed();

    assert!(
        sink.output().is_paused(),
        "in-flight write() must NEVER cancel user_pause()"
    );
    assert!(sink.output().is_user_paused());
    assert_eq!(sink.focus_state(), AudioFocusState::Idle);
    assert!(
        elapsed_user_pause >= Duration::from_millis(35),
        "write() while user-paused must pace decoder (~50ms), took {elapsed_user_pause:?}"
    );

    // 2. Backgrounded (`PausedByLifecycle`) -> `write()` paces instead of spinning at 100% CPU.
    sink.user_resume();
    assert!(!sink.output().is_paused());
    sink.on_lifecycle_background();
    assert_eq!(sink.focus_state(), AudioFocusState::PausedByLifecycle);

    let t1 = Instant::now();
    sink.write(
        AudioPacket::Samples(vec![0.4_f64; 2205 * 2]),
        &mut converter,
    )
    .expect("write while backgrounded");
    let elapsed_bg = t1.elapsed();
    assert_eq!(sink.focus_state(), AudioFocusState::PausedByLifecycle);
    assert!(sink.output().is_paused());
    assert!(
        elapsed_bg >= Duration::from_millis(35),
        "write() while backgrounded must pace decoder (~50ms), took {elapsed_bg:?}"
    );

    // 3. External focus loss (`Lost`) -> `write()` paces and stays paused.
    assert!(sink.on_lifecycle_foreground());
    sink.on_focus_lost(true);
    assert_eq!(sink.focus_state(), AudioFocusState::Lost);

    let t2 = Instant::now();
    sink.write(
        AudioPacket::Samples(vec![0.4_f64; 2205 * 2]),
        &mut converter,
    )
    .expect("write while focus-lost");
    let elapsed_lost = t2.elapsed();
    assert_eq!(sink.focus_state(), AudioFocusState::Lost);
    assert!(sink.output().is_paused());
    assert!(
        elapsed_lost >= Duration::from_millis(35),
        "write() while focus-lost must pace decoder (~50ms), took {elapsed_lost:?}"
    );
}

#[test]
fn set_source_sample_rate_rejects_out_of_range_and_handles_coprime_rates_bounded() {
    let output = WebOsAudioOutput::headless();
    let mut sink = WebOsAudioSink::with_output(output, eq::shared());
    let mut converter = Converter::new(None);
    sink.start().expect("start");

    // Out-of-range rates must be rejected cleanly without OOM or mutating state.
    for invalid in [0_u32, 1, 7_999, 384_001, 10_000_000, u32::MAX] {
        assert!(
            !sink.set_source_sample_rate(invalid),
            "expected set_source_sample_rate({invalid}) to return false"
        );
        assert_eq!(sink.telemetry().source_sample_rate, SOURCE_SAMPLE_RATE);
    }

    // Coprime rate (44_101 Hz -> 48_000 Hz, gcd=1, up=48_000 > 2048) must succeed via
    // UniversalResampler's bounded-memory zero-trig LUT backend.
    assert!(sink.set_source_sample_rate(44_101));
    assert_eq!(sink.telemetry().source_sample_rate, 44_101);

    let in_frames = 2205usize; // ~50 ms
    let samples: Vec<f64> = (0..in_frames)
        .flat_map(|i| {
            let s = 0.25 * (TAU * 440.0 * i as f64 / 44_101.0).sin();
            [s, s]
        })
        .collect();
    sink.write(AudioPacket::Samples(samples), &mut converter)
        .expect("write at coprime 44101 Hz");

    let out_frames = sink.output().ring().len() / 2;
    assert!(
        (2250..=2450).contains(&out_frames),
        "coprime 44101 Hz -> 48000 Hz: expected ~2400 output frames, got {out_frames}"
    );
}

#[test]
fn stop_then_start_ramps_smoothly_from_zero_without_snapping_to_full() {
    let output = WebOsAudioOutput::headless();
    let mut sink = WebOsAudioSink::with_output(output, eq::shared());
    let mut converter = Converter::new(None);

    // First play session reaches full gain.
    sink.start().expect("first start");
    sink.write(
        AudioPacket::Samples(vec![0.5_f64; 4410 * 2]),
        &mut converter,
    )
    .expect("first write");
    sink.stop().expect("stop");

    // Acknowledge the flush from stop() via one consumer drain.
    let mut ack = [0_i16; 16];
    sink.output().ring().drain_into(&mut ack);

    // Second play session: producer fade MUST ramp smoothly from ~0.0 -> 1.0,
    // NOT snap immediately to full scale (~16384).
    sink.start().expect("second start");
    // Use 48 kHz pass-through so we observe exact limiter+fade output without resampler delay.
    assert!(sink.set_source_sample_rate(WEBOS_SAMPLE_RATE));
    sink.write(
        AudioPacket::Samples(vec![0.5_f64; 1024 * 2]),
        &mut converter,
    )
    .expect("second write");

    let buffered = sink.output().ring().len();
    let mut out = vec![0_i16; buffered];
    sink.output().ring().drain_into(&mut out);

    let left: Vec<i16> = out.as_chunks::<2>().0.iter().map(|f| f[0]).collect();
    // Skip the limiter's 8 ms look-ahead silence (384 frames at 48 kHz) to inspect the
    // first non-zero sample and verify it ramps smoothly from near-0.0 up to ~16383.
    let first_nonzero_idx = left
        .iter()
        .position(|&s| s != 0)
        .expect("expected non-zero audio after limiter lookahead");
    assert!(
        first_nonzero_idx >= 380,
        "expected limiter lookahead before signal, got idx={first_nonzero_idx}"
    );
    // At frame 384 of a 480-frame 10 ms fade-in, gain is ~0.80, and by frame 480 it reaches 1.0.
    // Critically, sample 0..384 must be 0 and the transition from first_nonzero must be smooth
    // (NOT already at full 16383 immediately after lookahead if fade had snapped to Full).
    let peak_steady = *left.last().unwrap();
    assert!(
        peak_steady >= 15_000,
        "expected steady-state sample ~16383, got {peak_steady}"
    );
    assert!(
        left[first_nonzero_idx] < peak_steady - 1_500,
        "fade snapped to Full after stop() -> start(): first_nonzero={}, steady={peak_steady}",
        left[first_nonzero_idx]
    );
}
