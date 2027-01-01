use super::*;

#[test]
fn equal_power_lut_matches_exact_trig_within_minus_100_db() {
    for i in 0..=1_000 {
        let t = i as f32 / 1_000.0;
        let (og, ig) = evaluate_curve(CrossfadeCurve::EqualPower, t);
        let expected_og = (t * FRAC_PI_2).cos();
        let expected_ig = (t * FRAC_PI_2).sin();
        assert!(
            (og - expected_og).abs() < 1e-5,
            "out_gain error at t={t}: got {og}, expected {expected_og}"
        );
        assert!(
            (ig - expected_ig).abs() < 1e-5,
            "in_gain error at t={t}: got {ig}, expected {expected_ig}"
        );
        let power = og * og + ig * ig;
        assert!((power - 1.0).abs() < 2e-5, "power drift at t={t}: {power}");
    }
}

#[test]
fn all_curves_have_exact_endpoints_and_energy_bounds() {
    for curve in CrossfadeCurve::ALL {
        let (og0, ig0) = evaluate_curve(curve, 0.0);
        let (og1, ig1) = evaluate_curve(curve, 1.0);
        assert!((og0 - 1.0).abs() < 1e-6 && ig0.abs() < 1e-6);
        assert!(og1.abs() < 1e-6 && (ig1 - 1.0).abs() < 1e-6);

        for i in 0..=500 {
            let t = i as f32 / 500.0;
            let (og, ig) = evaluate_curve(curve, t);
            assert!((0.0..=1.0).contains(&og));
            assert!((0.0..=1.0).contains(&ig));
            match curve {
                CrossfadeCurve::EqualPower | CrossfadeCurve::SmoothS => {
                    let p = og * og + ig * ig;
                    assert!((p - 1.0).abs() < 2e-5, "{curve:?} power={p} at t={t}");
                }
                CrossfadeCurve::Harmonic => {
                    let p = og * og + ig * ig;
                    assert!((0.999..=1.0001).contains(&p), "Harmonic power={p} at t={t}");
                }
                CrossfadeCurve::Linear => {
                    assert!(((og + ig) - 1.0).abs() < 1e-5);
                }
            }
        }
    }
}

#[test]
fn soft_knee_limiter_is_transparent_below_knee_and_strictly_bounded() {
    // Below -1 dBFS: bit-exact identity
    for &v in &[0.0f32, 0.25, -0.5, 0.89, -0.891] {
        assert_eq!(soft_knee_limit(v), v);
    }
    // Monotonic and strictly inside (-1.0, 1.0) even for extreme +6 dB overs
    let mut prev = 0.0f32;
    for i in 0..=200 {
        let x = i as f32 * 0.01;
        let y = soft_knee_limit(x);
        assert!(y >= prev, "non-monotonic at x={x}: {y} < {prev}");
        assert!(y < 1.0, "exceeded 1.0 at x={x}: {y}");
        assert_eq!(soft_knee_limit(-x), -y);
        prev = y;
    }
}

#[test]
fn trailing_silence_trimmer_removes_dead_air_and_keeps_audible_tail() {
    let mut engine = CrossfadeEngine::new();
    engine.tail_sample_rate = 48_000;
    // 1.0s of audible tone + 2.0s of trailing silence (at 48 kHz stereo)
    let audible_samples = 48_000 * 2;
    let silent_samples = 96_000 * 2;
    engine.tail.resize(audible_samples + silent_samples, 0);
    for s in &mut engine.tail[..audible_samples] {
        *s = 12_000;
    }
    engine.trim_tail_silence();
    // Should trim almost all of the 2.0s silence while keeping 1.0s + ~20ms margin
    assert!(engine.tail.len() >= audible_samples);
    assert!(
        engine.tail.len() <= audible_samples + 4_000,
        "expected trailing silence trimmed, len={}",
        engine.tail.len()
    );
}

#[test]
fn leading_silence_skip_respects_cap_and_passes_music() {
    let mut engine = CrossfadeEngine::new();
    engine.tail_sample_rate = 48_000;
    engine.tail = vec![10_000; 48_000]; // 500 ms stereo
    engine.mixing = true;
    engine.mix_pos_frames = 0;
    engine.mix_total_frames = 24_000;
    engine.smart_silence_active = true;
    engine.max_leading_silence_frames = 4_800; // 100 ms cap for test

    let mut silent_pkt = vec![0.0f32; 2_400 * 2]; // 50 ms
    assert!(engine.mix_incoming_in_place(&mut silent_pkt));
    assert!(engine.mix_incoming_in_place(&mut silent_pkt));
    // Third silent packet exceeds 100 ms cap -> must NOT be skipped
    assert!(!engine.mix_incoming_in_place(&mut silent_pkt));
    assert_eq!(engine.mix_pos_frames, 2_400);
}

#[test]
fn stale_cancel_before_capture_does_not_swallow_next_crossfade() {
    set_crossfade_ms(500);
    let mut engine = CrossfadeEngine::new();
    // Simulate user pressing Seek/Pause while crossfade is idle.
    cancel_crossfade();
    assert!(engine.is_idle_fast());
    // Later, track approaches end and triggers crossfade capture.
    begin_crossfade_capture();
    assert!(!engine.is_idle_fast());
    engine.poll_capture_trigger(48_000, 0, 0);
    assert!(
        engine.is_capturing(),
        "stale cancel must not swallow new capture"
    );
    cancel_crossfade();
    set_crossfade_ms(DEFAULT_CROSSFADE_MS);
}
