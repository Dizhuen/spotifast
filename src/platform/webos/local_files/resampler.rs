use super::*;

// ============================================================================
// 1. Universal Resampler & Channel Layout Normalization
// ============================================================================

/// Computes the greatest common divisor of two positive integers.
pub const fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

/// Computes the polyphase upsampling factor `to_hz / gcd(from_hz, to_hz)`.
pub const fn polyphase_upsample_factor(from_hz: u32, to_hz: u32) -> usize {
    if from_hz == 0 || to_hz == 0 {
        return 0;
    }
    (to_hz / gcd_u32(from_hz, to_hz)) as usize
}

/// Stateful, bounded-memory, linearly-interpolated Blackman-windowed sinc
/// resampler with precomputed phase LUT.
///
/// Used when `up > MAX_POLYPHASE_UPSAMPLE` (e.g. prime or non-standard rates
/// such as `44_056 -> 48_000`, `44_101 -> 48_000`, or `384_001 -> 48_000`).
///
/// - **Zero trig calls in `process_into`**: precomputes `257 * taps` `f32`
///   coefficients (~33–131 KB total) once in `new()`.
/// - **Anti-aliased downsampling**: scales `half` with the downsampling ratio
///   (up to 64 taps/side = 128 taps) so high-ratio downsampling retains full
///   sinc zero-crossings and rejects aliasing.
/// - **Exact rational phase**: tracks `(next, phase_num / to_hz)` in integers
///   for zero clock drift and click-free chunk-boundary invariance.
struct ContinuousSincResampler {
    from_hz: u64,
    to_hz: u64,
    channels: usize,
    taps: usize,
    half: usize,
    /// `(CONTINUOUS_LUT_PHASES + 1)` phases of `taps` normalized `f32` weights.
    lut: Vec<f32>,
    input: Vec<f32>,
    next: usize,
    phase_num: u64,
}

/// Zero-th order modified Bessel function of the first kind `I_0(z)` for
/// Kaiser window computation.
fn bessel_i0(z: f64) -> f64 {
    let half_z = 0.5 * z;
    let mut sum = 1.0;
    let mut term = 1.0;
    for k in 1..=32 {
        let ratio = half_z / f64::from(k);
        term *= ratio * ratio;
        sum += term;
        if term < sum * 1e-15 {
            break;
        }
    }
    sum
}

impl ContinuousSincResampler {
    fn new(from_hz: u32, to_hz: u32, channels: usize) -> Self {
        let ratio = f64::from(to_hz) / f64::from(from_hz);
        let cutoff = 0.45 * ratio.min(1.0);
        // Scale half-length with downsampling ratio so we keep >= 10 sinc
        // zero-crossings per side (up to 256 taps), rounded up to a multiple of 8.
        let downsample = (f64::from(from_hz) / f64::from(to_hz)).max(1.0);
        let desired_half = (10.0 * downsample).ceil() as usize;
        let aligned_half = desired_half.div_ceil(CONTINUOUS_LANES) * CONTINUOUS_LANES;
        let half = aligned_half.clamp(CONTINUOUS_MIN_HALF, CONTINUOUS_MAX_HALF);
        let taps = half * 2;

        // Kaiser window with beta = 9.0 (~90+ dB stopband attenuation).
        const KAISER_BETA: f64 = 9.0;
        let inv_i0_beta = 1.0 / bessel_i0(KAISER_BETA);

        let half_f64 = half as f64;
        let mut lut = Vec::with_capacity((CONTINUOUS_LUT_PHASES + 1) * taps);
        for phase_idx in 0..=CONTINUOUS_LUT_PHASES {
            let offset = phase_idx as f64 / CONTINUOUS_LUT_PHASES as f64;
            let start = lut.len();
            let mut sum = 0.0f64;
            for k in 0..taps {
                let u = offset + half_f64 - 1.0 - k as f64;
                let x = u / half_f64;
                let window = if x.abs() >= 1.0 {
                    0.0
                } else {
                    bessel_i0(KAISER_BETA * (1.0 - x * x).sqrt()) * inv_i0_beta
                };
                let angle = 2.0 * PI * cutoff * u;
                let sinc = if u.abs() < 1e-12 {
                    1.0
                } else {
                    angle.sin() / angle
                };
                let coeff = 2.0 * cutoff * sinc * window;
                lut.push(coeff as f32);
                sum += coeff;
            }
            if sum.abs() > 1e-12 {
                let inv = (1.0 / sum) as f32;
                for tap in &mut lut[start..] {
                    *tap *= inv;
                }
            }
        }

        Self {
            from_hz: u64::from(from_hz),
            to_hz: u64::from(to_hz),
            channels,
            taps,
            half,
            lut,
            input: vec![0.0; (half - 1) * channels],
            next: half - 1,
            phase_num: 0,
        }
    }

    fn process_into(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        self.input.extend_from_slice(samples);
        let frames = self.input.len() / self.channels;
        let lut_scale = CONTINUOUS_LUT_PHASES as f64 / self.to_hz as f64;

        while self.next + self.half < frames {
            let lut_pos = self.phase_num as f64 * lut_scale;
            let idx = (lut_pos as usize).min(CONTINUOUS_LUT_PHASES - 1);
            let frac = (lut_pos - idx as f64) as f32;

            let taps_a = &self.lut[idx * self.taps..(idx + 1) * self.taps];
            let taps_b = &self.lut[(idx + 1) * self.taps..(idx + 2) * self.taps];

            let start = (self.next + 1 - self.half) * self.channels;
            let reach = &self.input[start..start + self.taps * self.channels];

            if self.channels == 2 {
                let [l, r] = stereo_lerp_dot(reach, taps_a, taps_b, frac);
                out.push(l);
                out.push(r);
            } else {
                for ch in 0..self.channels {
                    let mut acc = 0.0f32;
                    for (k, (&ta, &tb)) in taps_a.iter().zip(taps_b).enumerate() {
                        let tap = ta + frac * (tb - ta);
                        acc += reach[k * self.channels + ch] * tap;
                    }
                    out.push(acc);
                }
            }

            let advanced = self.phase_num + self.from_hz;
            self.next += (advanced / self.to_hz) as usize;
            self.phase_num = advanced % self.to_hz;
        }

        let keep_from = (self.next + 1 - self.half).min(frames);
        self.input.drain(..keep_from * self.channels);
        self.next -= keep_from;
    }

    fn reset(&mut self) {
        self.input.clear();
        self.input.resize((self.half - 1) * self.channels, 0.0);
        self.next = self.half - 1;
        self.phase_num = 0;
    }
}

/// 8-lane unrolled stereo dot product against linearly-interpolated LUT taps.
#[inline]
fn stereo_lerp_dot(reach: &[f32], taps_a: &[f32], taps_b: &[f32], frac: f32) -> [f32; 2] {
    let mut left = [0.0f32; CONTINUOUS_LANES];
    let mut right = [0.0f32; CONTINUOUS_LANES];
    let (pairs, _) = reach.as_chunks::<2>();
    let (frame_blocks, _) = pairs.as_chunks::<CONTINUOUS_LANES>();
    let (a_blocks, _) = taps_a.as_chunks::<CONTINUOUS_LANES>();
    let (b_blocks, _) = taps_b.as_chunks::<CONTINUOUS_LANES>();
    for ((frames, ta_blk), tb_blk) in frame_blocks.iter().zip(a_blocks).zip(b_blocks) {
        for i in 0..CONTINUOUS_LANES {
            let tap = ta_blk[i] + frac * (tb_blk[i] - ta_blk[i]);
            left[i] += frames[i][0] * tap;
            right[i] += frames[i][1] * tap;
        }
    }
    let sum = |lanes: [f32; CONTINUOUS_LANES]| {
        ((lanes[0] + lanes[4]) + (lanes[2] + lanes[6]))
            + ((lanes[1] + lanes[5]) + (lanes[3] + lanes[7]))
    };
    [sum(left), sum(right)]
}

enum ResamplerBackend {
    PassThrough,
    Polyphase(Resampler),
    Continuous(ContinuousSincResampler),
}

/// Sample-rate converter supporting **any** positive source and target sample
/// rate while bounding memory and CPU for 512 MB ARMv7 TVs.
pub struct UniversalResampler {
    from_hz: u32,
    to_hz: u32,
    channels: usize,
    backend: ResamplerBackend,
}

impl UniversalResampler {
    /// Creates a resampler converting interleaved `channels`-channel audio from
    /// `from_hz` to `to_hz`.
    ///
    /// - `from_hz == to_hz`: zero-cost pass-through.
    /// - `up <= MAX_POLYPHASE_UPSAMPLE` (2048): stateful 64-tap polyphase
    ///   windowed-sinc (`crate::resample::Resampler`).
    /// - `up > MAX_POLYPHASE_UPSAMPLE`: bounded-memory, precomputed
    ///   linearly-interpolated windowed-sinc LUT (`ContinuousSincResampler`).
    pub fn new(from_hz: u32, to_hz: u32, channels: usize) -> Result<Self, LocalFileError> {
        if from_hz == 0 || to_hz == 0 || channels == 0 {
            return Err(LocalFileError::InvalidParameters(format!(
                "from_hz={from_hz}, to_hz={to_hz}, channels={channels} must all be non-zero"
            )));
        }
        let backend = if from_hz == to_hz {
            ResamplerBackend::PassThrough
        } else {
            let up = polyphase_upsample_factor(from_hz, to_hz);
            let is_high_ratio_downsample = u64::from(from_hz) > u64::from(to_hz) * 2;
            if up <= MAX_POLYPHASE_UPSAMPLE && !is_high_ratio_downsample {
                match Resampler::new(from_hz, to_hz, channels) {
                    Some(resampler) => ResamplerBackend::Polyphase(resampler),
                    None => ResamplerBackend::PassThrough,
                }
            } else {
                ResamplerBackend::Continuous(ContinuousSincResampler::new(from_hz, to_hz, channels))
            }
        };
        Ok(Self {
            from_hz,
            to_hz,
            channels,
            backend,
        })
    }

    pub fn from_hz(&self) -> u32 {
        self.from_hz
    }

    pub fn to_hz(&self) -> u32 {
        self.to_hz
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn is_passthrough(&self) -> bool {
        matches!(self.backend, ResamplerBackend::PassThrough)
    }

    pub fn uses_polyphase(&self) -> bool {
        matches!(self.backend, ResamplerBackend::Polyphase(_))
    }

    pub fn uses_continuous(&self) -> bool {
        matches!(self.backend, ResamplerBackend::Continuous(_))
    }

    /// Converts a chunk of interleaved frames, returning the resampled output.
    pub fn process(&mut self, samples: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        self.process_into(samples, &mut out);
        out
    }

    /// Converts a chunk of interleaved frames, appending to `out`.
    pub fn process_into(&mut self, samples: &[f32], out: &mut Vec<f32>) {
        if samples.is_empty() {
            return;
        }
        match &mut self.backend {
            ResamplerBackend::PassThrough => out.extend_from_slice(samples),
            ResamplerBackend::Polyphase(resampler) => resampler.process_into(samples, out),
            ResamplerBackend::Continuous(resampler) => resampler.process_into(samples, out),
        }
    }

    /// Flushes the remaining filter tail at end-of-stream so total output frame
    /// count matches `source_frames * to_hz / from_hz`.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        let pad_frames = match &self.backend {
            ResamplerBackend::PassThrough => return,
            ResamplerBackend::Polyphase(_) => POLYPHASE_HALF,
            ResamplerBackend::Continuous(resampler) => resampler.half,
        };
        let zeros = vec![0.0f32; pad_frames * self.channels];
        self.process_into(&zeros, out);
    }

    /// Resets internal filter state without changing sample rates.
    pub fn reset(&mut self) {
        match &mut self.backend {
            ResamplerBackend::PassThrough => {}
            ResamplerBackend::Polyphase(resampler) => {
                #[cfg(target_os = "linux")]
                {
                    resampler.reset();
                }
                #[cfg(not(target_os = "linux"))]
                {
                    if let Some(fresh) = Resampler::new(self.from_hz, self.to_hz, self.channels) {
                        *resampler = fresh;
                    }
                }
            }
            ResamplerBackend::Continuous(resampler) => resampler.reset(),
        }
    }
}

/// Sanitizes a sample so non-finite values become silence and out-of-range
/// values do not clip.
#[inline]
fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

/// Normalizes interleaved `channels`-channel PCM `f32` audio into interleaved
/// stereo (`L, R`) appended to `out`.
///
/// - 1 ch (Mono): duplicated (`L = R = M`).
/// - 2 ch (Stereo): pass-through with NaN/clipping sanitization.
/// - 3..=8 ch (e.g. 5.1 surround): ITU-R BS.775 downmix normalized so full-scale
///   inputs never clip:
///   `L' = (L + 0.707*C + 0.707*Ls) * norm`, `R' = (R + 0.707*C + 0.707*Rs) * norm`.
pub fn normalize_to_stereo(samples: &[f32], channels: usize, out: &mut Vec<f32>) {
    if samples.is_empty() || channels == 0 {
        return;
    }
    let frames = samples.len() / channels;
    out.reserve(frames * 2);

    match channels {
        1 => {
            for &s in samples {
                let v = sanitize_sample(s);
                out.push(v);
                out.push(v);
            }
        }
        2 => {
            let (pairs, _) = samples.as_chunks::<2>();
            for frame in pairs {
                out.push(sanitize_sample(frame[0]));
                out.push(sanitize_sample(frame[1]));
            }
        }
        3 => {
            let norm = 1.0 / (1.0 + FRAC_1_SQRT_2);
            let (chunks, _) = samples.as_chunks::<3>();
            for f in chunks {
                let l = (f[0] + FRAC_1_SQRT_2 * f[2]) * norm;
                let r = (f[1] + FRAC_1_SQRT_2 * f[2]) * norm;
                out.push(sanitize_sample(l));
                out.push(sanitize_sample(r));
            }
        }
        4 => {
            let norm = 1.0 / (1.0 + FRAC_1_SQRT_2);
            let (chunks, _) = samples.as_chunks::<4>();
            for f in chunks {
                let l = (f[0] + FRAC_1_SQRT_2 * f[2]) * norm;
                let r = (f[1] + FRAC_1_SQRT_2 * f[3]) * norm;
                out.push(sanitize_sample(l));
                out.push(sanitize_sample(r));
            }
        }
        5 => {
            let norm = 1.0 / (1.0 + 2.0 * FRAC_1_SQRT_2);
            let (chunks, _) = samples.as_chunks::<5>();
            for f in chunks {
                let l = (f[0] + FRAC_1_SQRT_2 * f[2] + FRAC_1_SQRT_2 * f[3]) * norm;
                let r = (f[1] + FRAC_1_SQRT_2 * f[2] + FRAC_1_SQRT_2 * f[4]) * norm;
                out.push(sanitize_sample(l));
                out.push(sanitize_sample(r));
            }
        }
        6 => {
            let norm = 1.0 / (1.0 + 2.0 * FRAC_1_SQRT_2);
            let (chunks, _) = samples.as_chunks::<6>();
            for f in chunks {
                let l = (f[0] + FRAC_1_SQRT_2 * f[2] + FRAC_1_SQRT_2 * f[4]) * norm;
                let r = (f[1] + FRAC_1_SQRT_2 * f[2] + FRAC_1_SQRT_2 * f[5]) * norm;
                out.push(sanitize_sample(l));
                out.push(sanitize_sample(r));
            }
        }
        7 => {
            let norm = 1.0 / (1.0 + 2.0 * FRAC_1_SQRT_2 + 0.5);
            let (chunks, _) = samples.as_chunks::<7>();
            for f in chunks {
                let l = (f[0] + FRAC_1_SQRT_2 * f[2] + FRAC_1_SQRT_2 * f[5] + 0.5 * f[4]) * norm;
                let r = (f[1] + FRAC_1_SQRT_2 * f[2] + FRAC_1_SQRT_2 * f[6] + 0.5 * f[4]) * norm;
                out.push(sanitize_sample(l));
                out.push(sanitize_sample(r));
            }
        }
        8 => {
            let norm = 1.0 / (1.0 + 3.0 * FRAC_1_SQRT_2);
            let (chunks, _) = samples.as_chunks::<8>();
            for f in chunks {
                let l = (f[0] + FRAC_1_SQRT_2 * f[2] + FRAC_1_SQRT_2 * f[4] + FRAC_1_SQRT_2 * f[6])
                    * norm;
                let r = (f[1] + FRAC_1_SQRT_2 * f[2] + FRAC_1_SQRT_2 * f[5] + FRAC_1_SQRT_2 * f[7])
                    * norm;
                out.push(sanitize_sample(l));
                out.push(sanitize_sample(r));
            }
        }
        other => {
            let half = (other.div_ceil(2)) as f32;
            let norm = 1.0 / half;
            for frame in samples.chunks_exact(other) {
                let mut l = 0.0f32;
                let mut r = 0.0f32;
                for (idx, &s) in frame.iter().enumerate() {
                    if idx % 2 == 0 {
                        l += s;
                    } else {
                        r += s;
                    }
                }
                out.push(sanitize_sample(l * norm));
                out.push(sanitize_sample(r * norm));
            }
        }
    }
}
