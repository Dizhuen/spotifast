//! Look-ahead soft-knee limiter for final audio output.
//!
//! Equalizer and preamp boosts can exceed full scale. Hard clipping would add
//! audible harmonics, so this limiter reduces gain before the output:
//!
//! - Both channels use the same gain to preserve the stereo image.
//! - Fast attack and slow release catch transients without pumping.
//! - A soft knee introduces gain reduction gradually.
//! - A -1 dBFS threshold leaves room for inter-sample peaks after resampling.
//! - Eight milliseconds of look-ahead lets gain settle before a peak arrives.
//!
//! Samples below the knee pass unchanged. A final clamp only guards against
//! numerical overshoot.

/// Limiting threshold, below full scale to allow for inter-sample peaks.
///
/// With [`KNEE_DB`], unity gain begins at -2 dBFS. This matches librespot's
/// normalisation threshold, so flat normalized audio passes unchanged. Keep
/// both values aligned when changing either one.
const THRESHOLD_DB: f64 = -1.0;
/// Width of the soft knee below the threshold.
const KNEE_DB: f64 = 2.0;
/// Attack and release times in milliseconds.
const ATTACK_MS: f64 = 1.5;
const RELEASE_MS: f64 = 100.0;
/// Look-ahead duration, long enough for the attack to settle.
const LOOKAHEAD_MS: f64 = 8.0;

/// One-pole smoothing coefficient for a time constant in milliseconds:
/// the fraction of the distance left to travel each sample.
fn coefficient(ms: f64, sample_rate: f64) -> f64 {
    if ms <= 0.0 {
        return 1.0;
    }
    1.0 - (-1.0 / (ms / 1000.0 * sample_rate)).exp()
}

fn to_db(linear: f64) -> f64 {
    20.0 * linear.max(1e-12).log10()
}

fn from_db(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// Gain reduction for a signal `over_db` above the threshold.
/// Uses a quadratic curve through the knee.
fn reduction_db(over_db: f64) -> f64 {
    if over_db <= -KNEE_DB / 2.0 {
        0.0
    } else if over_db >= KNEE_DB / 2.0 {
        over_db
    } else {
        let above = over_db + KNEE_DB / 2.0;
        above * above / (2.0 * KNEE_DB)
    }
}

/// Limiter state shared across audio blocks.
pub struct Limiter {
    /// Current linear gain. One means no reduction.
    gain: f64,
    attack: f64,
    release: f64,
    /// Delayed frames, oldest first. Initial silence preserves block lengths.
    held: std::collections::VecDeque<[f64; 2]>,
}

impl Limiter {
    pub fn new(sample_rate: f64) -> Self {
        let lookahead = ((LOOKAHEAD_MS / 1000.0 * sample_rate).round() as usize).max(1);
        // One over: each frame goes in before the oldest comes out, and this
        // must not need to grow on an audio thread.
        let mut held = std::collections::VecDeque::with_capacity(lookahead + 1);
        held.resize(lookahead, [0.0; 2]);
        Self {
            gain: 1.0,
            attack: coefficient(ATTACK_MS, sample_rate),
            release: coefficient(RELEASE_MS, sample_rate),
            held,
        }
    }

    /// Forgets the signal, as a new limiter would start, without allocating.
    #[cfg(target_os = "linux")]
    pub fn reset(&mut self) {
        self.gain = 1.0;
        self.held.iter_mut().for_each(|frame| *frame = [0.0; 2]);
    }

    /// Limits interleaved stereo `frames` to `full_scale`.
    ///
    /// `full_scale` may exceed one when output volume is applied later. For
    /// example, at quarter volume a sample level of four reaches full scale.
    pub fn process(&mut self, frames: &mut [f64], full_scale: f64) {
        if !(full_scale.is_finite() && full_scale > 0.0) {
            return;
        }
        let threshold_db = to_db(full_scale) + THRESHOLD_DB;
        let ceiling = full_scale;
        for frame in frames.chunks_mut(2) {
            // Calculate gain from the incoming frame and apply it to the
            // delayed frame. Use the louder channel for both channels.
            let peak = frame
                .iter()
                .fold(0.0f64, |loudest, sample| loudest.max(sample.abs()));
            let target = from_db(-reduction_db(to_db(peak) - threshold_db));
            // Reduce gain quickly and restore it slowly.
            let coefficient = if target < self.gain {
                self.attack
            } else {
                self.release
            };
            self.gain += (target - self.gain) * coefficient;

            self.held
                .push_back([frame[0], frame.get(1).copied().unwrap_or(0.0)]);
            let due = self.held.pop_front().unwrap_or([0.0; 2]);
            for (sample, held) in frame.iter_mut().zip(due) {
                // Guard against numerical overshoot after gain reduction.
                *sample = (held * self.gain).clamp(-ceiling, ceiling);
            }
        }
    }
}

#[inline]
fn to_db_f32(linear: f32) -> f32 {
    20.0 * linear.max(1e-12).log10()
}

#[inline]
fn from_db_f32(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

#[inline]
fn reduction_db_f32(over_db: f32) -> f32 {
    const HALF_KNEE: f32 = (KNEE_DB / 2.0) as f32;
    const TWO_KNEE: f32 = (2.0 * KNEE_DB) as f32;
    if over_db <= -HALF_KNEE {
        0.0
    } else if over_db >= HALF_KNEE {
        over_db
    } else {
        let above = over_db + HALF_KNEE;
        above * above / TWO_KNEE
    }
}

/// Linear amplitude where the soft knee starts: `10^((THRESHOLD_DB - KNEE_DB / 2) / 20)`
/// = `10^(-2.0 / 20.0)` ≈ `0.7943282`. Any sample at or below `full_scale * KNEE_START_LINEAR`
/// has zero gain reduction (`target = 1.0`), skipping `log10f`/`powf` completely.
const KNEE_START_LINEAR: f32 = 0.794_328_2;

/// Single-precision look-ahead soft-knee limiter for ARMv7 NEON / `f32` paths.
/// Uses [`crate::eq::ScopedFlushToZero`], a fixed circular buffer, and a linear-domain
/// fast path that skips `log10f`/`powf` whenever the signal is below the soft knee.
pub struct LimiterF32 {
    gain: f32,
    attack: f32,
    release: f32,
    held: Vec<[f32; 2]>,
    cursor: usize,
}

impl LimiterF32 {
    pub fn new(sample_rate: f32) -> Self {
        let rate_f64 = f64::from(sample_rate.max(1.0));
        let lookahead = ((LOOKAHEAD_MS / 1000.0 * rate_f64).round() as usize).max(1);
        Self {
            gain: 1.0,
            attack: coefficient(ATTACK_MS, rate_f64) as f32,
            release: coefficient(RELEASE_MS, rate_f64) as f32,
            held: vec![[0.0; 2]; lookahead],
            cursor: 0,
        }
    }

    /// Forgets the signal, as a new limiter would start, without allocating.
    pub fn reset(&mut self) {
        self.gain = 1.0;
        self.held.fill([0.0; 2]);
        self.cursor = 0;
    }

    #[inline]
    fn step_gain(&mut self, peak: f32, knee_linear: f32, threshold_db: f32) -> f32 {
        if peak <= knee_linear {
            if self.gain >= 0.999_99 {
                self.gain = 1.0;
            } else {
                self.gain =
                    crate::eq::flush_denormal_f32(self.gain + (1.0 - self.gain) * self.release);
            }
        } else {
            let target = from_db_f32(-reduction_db_f32(to_db_f32(peak) - threshold_db));
            let coeff = if target < self.gain {
                self.attack
            } else {
                self.release
            };
            self.gain = crate::eq::flush_denormal_f32(self.gain + (target - self.gain) * coeff);
        }
        self.gain
    }

    /// Limits interleaved stereo `f32` `frames` to `full_scale`.
    pub fn process_f32(&mut self, frames: &mut [f32], full_scale: f32) {
        let _ftz = crate::eq::ScopedFlushToZero::enter();
        if !(full_scale.is_finite() && full_scale > 0.0) {
            return;
        }
        let knee_linear = full_scale * KNEE_START_LINEAR;
        let threshold_db = to_db_f32(full_scale) + THRESHOLD_DB as f32;
        let ceiling = full_scale;
        let len = self.held.len();
        let (chunks, remainder) = frames.as_chunks_mut::<2>();
        for frame in chunks {
            let peak = frame[0].abs().max(frame[1].abs());
            let gain = self.step_gain(peak, knee_linear, threshold_db);

            let due = self.held[self.cursor];
            self.held[self.cursor] = [frame[0], frame[1]];
            self.cursor += 1;
            if self.cursor == len {
                self.cursor = 0;
            }
            if gain == 1.0 {
                frame[0] = due[0].clamp(-ceiling, ceiling);
                frame[1] = due[1].clamp(-ceiling, ceiling);
            } else {
                frame[0] = (due[0] * gain).clamp(-ceiling, ceiling);
                frame[1] = (due[1] * gain).clamp(-ceiling, ceiling);
            }
        }
        if !remainder.is_empty() {
            let peak = remainder[0].abs();
            let gain = self.step_gain(peak, knee_linear, threshold_db);

            let due = self.held[self.cursor];
            self.held[self.cursor] = [remainder[0], 0.0];
            self.cursor += 1;
            if self.cursor == len {
                self.cursor = 0;
            }
            remainder[0] = (due[0] * gain).clamp(-ceiling, ceiling);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 44_100.0;
    /// Number of frames held for look-ahead.
    const DELAY: usize = 353;

    fn tone(level: f64, frames: usize) -> Vec<f64> {
        (0..frames * 2).map(|_| level).collect()
    }

    fn peak(samples: &[f64]) -> f64 {
        samples
            .iter()
            .fold(0.0f64, |loudest, sample| loudest.max(sample.abs()))
    }

    /// Samples below the knee pass unchanged.
    #[test]
    fn quiet_sound_passes_through_untouched() {
        let mut limiter = Limiter::new(RATE);
        let mut samples = tone(0.5, DELAY * 2);
        limiter.process(&mut samples, 1.0);
        assert!(
            samples[DELAY * 2..]
                .iter()
                .all(|sample| (sample - 0.5).abs() < 1e-12),
            "half scale is well under the knee and must be left alone"
        );
    }

    /// Output never exceeds full scale, including with a +12 dB preamp.
    #[test]
    fn a_loud_boost_is_held_to_full_scale() {
        let mut limiter = Limiter::new(RATE);
        let mut samples = tone(4.0, 44_100);
        limiter.process(&mut samples, 1.0);
        assert!(peak(&samples) <= 1.0, "nothing may leave above full scale");
    }

    /// Look-ahead reduces gain before the first loud sample reaches output.
    #[test]
    fn a_sudden_transient_is_caught_before_it_arrives() {
        let mut limiter = Limiter::new(RATE);
        let mut samples = tone(0.0, DELAY);
        samples.extend(tone(4.0, DELAY * 2));
        limiter.process(&mut samples, 1.0);
        // Exponential smoothing approaches but does not reach its target. The
        // first sample may slightly exceed the threshold but not the ceiling.
        let loudest = peak(&samples);
        assert!(
            loudest < 0.95,
            "the gain was down in time and the clamp never fired: {loudest}"
        );
        assert!(
            loudest > from_db(THRESHOLD_DB),
            "and it really did have to limit: {loudest}"
        );
    }

    /// Sustained output settles at the threshold, leaving resampling headroom.
    #[test]
    fn it_settles_a_decibel_under_the_ceiling() {
        let mut limiter = Limiter::new(RATE);
        let mut samples = tone(4.0, 44_100);
        limiter.process(&mut samples, 1.0);
        let settled = peak(&samples[80_000..]);
        let wanted = from_db(THRESHOLD_DB);
        assert!(
            (settled - wanted).abs() < 0.01,
            "settled at {settled}, wanted about {wanted}"
        );
    }

    /// The ceiling accounts for volume applied after the limiter.
    #[test]
    fn a_volume_still_to_come_raises_the_ceiling() {
        let mut limiter = Limiter::new(RATE);
        let mut samples = tone(1.0, DELAY * 2);
        limiter.process(&mut samples, 4.0);
        assert!(
            samples[DELAY * 2..]
                .iter()
                .all(|sample| (sample - 1.0).abs() < 1e-12),
            "a quarter volume leaves room for four times the signal"
        );
    }

    /// Both channels use the same gain, preserving the stereo image.
    #[test]
    fn the_stereo_image_does_not_move() {
        let mut limiter = Limiter::new(RATE);
        // Only the left channel peaks.
        let mut samples: Vec<f64> = (0..DELAY * 4).flat_map(|_| [4.0, 0.25]).collect();
        limiter.process(&mut samples, 1.0);
        for frame in samples[DELAY * 2..].chunks(2) {
            let ratio = frame[0] / frame[1];
            assert!(
                (ratio - 16.0).abs() < 1e-9,
                "the two channels kept their proportion: {ratio}"
            );
        }
    }

    /// Gain recovers slowly after a loud passage.
    #[test]
    fn it_lets_go_slowly() {
        let mut limiter = Limiter::new(RATE);
        limiter.process(&mut tone(4.0, 4410), 1.0);
        let held = limiter.gain;
        assert!(held < 0.3, "a four-times signal is well turned down");
        // After 100 ms of quiet, gain is recovering but has not reached unity.
        limiter.process(&mut tone(0.1, 441), 1.0);
        assert!(limiter.gain > held, "it recovers");
        assert!(limiter.gain < 1.0, "but not all at once");
    }

    /// Output block length always matches input block length.
    #[test]
    fn a_block_leaves_as_long_as_it_arrived() {
        let mut limiter = Limiter::new(RATE);
        for frames in [1, 7, 512, 4410] {
            let mut samples = tone(0.3, frames);
            let before = samples.len();
            limiter.process(&mut samples, 1.0);
            assert_eq!(samples.len(), before, "a block of {frames} frames");
        }
    }

    #[test]
    fn limiter_f32_matches_f64_on_quiet_transient_and_settled() {
        // 1. Quiet signal below knee passes untouched.
        let mut lim64 = Limiter::new(RATE);
        let mut lim32 = LimiterF32::new(RATE as f32);
        let mut quiet64 = tone(0.5, DELAY * 2);
        let mut quiet32: Vec<f32> = quiet64.iter().map(|&s| s as f32).collect();
        lim64.process(&mut quiet64, 1.0);
        lim32.process_f32(&mut quiet32, 1.0);
        for (&a, &b) in quiet64[DELAY * 2..].iter().zip(quiet32[DELAY * 2..].iter()) {
            assert!((a - f64::from(b)).abs() < 1e-6);
        }

        // 2. Sudden transient (4.0) after silence.
        lim64 = Limiter::new(RATE);
        lim32.reset();
        let mut trans64 = tone(0.0, DELAY);
        trans64.extend(tone(4.0, DELAY * 2));
        let mut trans32: Vec<f32> = trans64.iter().map(|&s| s as f32).collect();
        lim64.process(&mut trans64, 1.0);
        lim32.process_f32(&mut trans32, 1.0);
        let peak64 = peak(&trans64);
        let peak32 = trans32.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
        let db_diff_trans = (20.0 * (f64::from(peak32) / peak64).log10()).abs();
        assert!(
            db_diff_trans < 0.05,
            "transient peak diff {db_diff_trans:.5} dB >= 0.05 dB (f64={peak64}, f32={peak32})"
        );
        assert!(peak32 <= 1.0);

        // 3. Sustained 4.0 signal settles at -1 dBFS within 0.05 dB of f64.
        lim64 = Limiter::new(RATE);
        lim32.reset();
        let mut sus64 = tone(4.0, 44_100);
        let mut sus32: Vec<f32> = sus64.iter().map(|&s| s as f32).collect();
        lim64.process(&mut sus64, 1.0);
        lim32.process_f32(&mut sus32, 1.0);
        let settled64 = peak(&sus64[80_000..]);
        let settled32 = sus32[80_000..].iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
        let db_diff_settled = (20.0 * (f64::from(settled32) / settled64).log10()).abs();
        assert!(
            db_diff_settled < 0.05,
            "settled diff {db_diff_settled:.5} dB >= 0.05 dB (f64={settled64}, f32={settled32})"
        );
        let wanted = from_db(THRESHOLD_DB);
        assert!((f64::from(settled32) - wanted).abs() < 0.01);
    }
}
