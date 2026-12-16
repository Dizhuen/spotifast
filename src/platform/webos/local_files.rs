//! LG webOS 3.5 local audio files subsystem.
//!
//! Provides:
//! 1. **Universal sample-rate decoding & resampling** to the TV's 48 kHz stereo
//!    output (`LocalFileDecoder`, `UniversalResampler`, `normalize_to_stereo`).
//!    Supports MP3, FLAC, OGG/Vorbis (via `symphonia`) and PCM/Float WAV (via
//!    native RIFF/WAVE decoder). Standard ratios (`up <= 2048`) use
//!    `crate::resample::Resampler` (64-tap polyphase windowed-sinc); unusual or
//!    prime ratios (`up > 2048`, e.g. 44,056 Hz or 44,101 Hz -> 48,000 Hz) use
//!    a bounded-memory, precomputed linearly-interpolated windowed-sinc LUT
//!    (`ContinuousSincResampler`) with zero trig calls in the hot loop.
//! 2. **UTF-8, spaces, accents & diacritics** URI parsing, Unicode NFC
//!    normalization (with CCC reordering, Latin/Vietnamese/Pinyin, Cyrillic,
//!    Greek, Japanese kana, and Korean Hangul Jamo composition), and cached
//!    playlist label round-tripping with upstream parity.
//! 3. **TV / USB safe folder scanner** (`scan_local_folder`, `LocalFileIndex`)
//!    with depth limits (`MAX_SCAN_DEPTH = 16`), canonical symlink-loop
//!    protection, strict rejection of unplayable/0-byte/corrupted files, tag
//!    extraction with UTF-8 filename fallback, and `±2s` duration-tolerant
//!    matching.

use std::collections::{HashMap, HashSet};
use std::f32::consts::FRAC_1_SQRT_2;
use std::f64::consts::PI;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use librespot_core::SpotifyUri;
use serde::{Deserialize, Serialize};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, Decoder, DecoderOptions};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{Metadata, MetadataOptions, StandardTagKey};
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};
use thiserror::Error;

use crate::resample::Resampler;

/// Default LG webOS 3.5 audio output sample rate (48 kHz stereo).
pub const TV_TARGET_SAMPLE_RATE: u32 = 48_000;

/// Maximum polyphase upsampling factor allowed before switching to the
/// bounded-memory continuous-phase resampler.
///
/// `Resampler` allocates `up * 64 * 4` bytes (~512 KB at `up = 2048`).
/// All standard audio rates (8 kHz through 384 kHz) to 48 kHz have `up <= 640`.
pub const MAX_POLYPHASE_UPSAMPLE: usize = 2048;

/// Maximum directory nesting depth when scanning a local files folder on TV/USB.
pub const MAX_SCAN_DEPTH: usize = 16;

/// Maximum number of local audio files indexed from a USB/TV folder scan to
/// bound memory usage on 512 MB ARMv7 TVs.
pub const MAX_INDEXED_FILES: usize = 10_000;

/// Allowed duration difference (in seconds) when matching a `spotify:local:`
/// URI against a scanned local file, matching upstream tolerance.
pub const DURATION_MATCH_TOLERANCE_SECS: u32 = 2;

/// Prefix for Spotify local track URIs.
pub const LOCAL_URI_PREFIX: &str = "spotify:local:";

/// Supported local audio file extensions (lowercase) that are decodable on
/// webOS (`mp3`, `flac`, `ogg`/`oga` via `symphonia`, plus `wav` via native
/// RIFF/WAVE decoder).
pub const SUPPORTED_AUDIO_EXTENSIONS: &[&str] = &["mp3", "flac", "ogg", "oga", "wav"];

/// Default number of source frames decoded per chunk from WAV files.
const WAV_CHUNK_FRAMES: usize = 2048;

/// Number of precomputed fractional phases in `ContinuousSincResampler`.
/// `256` phases with linear interpolation keeps table RAM in 32–131 KB while
/// eliminating all trig calls from the ARMv7 audio hot loop.
const CONTINUOUS_LUT_PHASES: usize = 256;

/// Minimum and maximum half-filter lengths for `ContinuousSincResampler`.
/// Always a multiple of 8 so the stereo inner loop uses `as_chunks::<8>()`.
const CONTINUOUS_MIN_HALF: usize = 16;
const CONTINUOUS_MAX_HALF: usize = 128;

/// Vector lanes for stereo dot product in `ContinuousSincResampler`.
const CONTINUOUS_LANES: usize = 8;

/// Half-length of `crate::resample::Resampler`'s 64-tap kernel, used to flush
/// the filter delay at end-of-stream.
const POLYPHASE_HALF: usize = 32;

/// Errors produced while opening, decoding, or seeking a local audio file.
#[derive(Debug, Error)]
pub enum LocalFileError {
    #[error("failed to open or read local audio file: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported or invalid audio format: {0}")]
    UnsupportedFormat(String),
    #[error("audio decoding failed: {0}")]
    Decode(String),
    #[error("seek failed: {0}")]
    Seek(String),
    #[error("invalid audio parameters: {0}")]
    InvalidParameters(String),
}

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

// ============================================================================
// 2. LocalFileDecoder (Native RIFF/WAV + Symphonia for MP3/FLAC/OGG/Vorbis)
// ============================================================================

/// Extracted audio stream & tag metadata for a local file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: usize,
    pub total_source_frames: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WavSampleFormat {
    PcmU8,
    PcmI16,
    PcmI24,
    PcmI32,
    Float32,
}

struct WavBackend {
    file: File,
    data_offset: u64,
    total_frames: u64,
    current_frame: u64,
    channels: usize,
    block_align: usize,
    sample_format: WavSampleFormat,
    raw_buf: Vec<u8>,
}

impl WavBackend {
    fn open(path: &Path) -> Result<(Self, AudioMetadata), LocalFileError> {
        let mut file = File::open(path)?;
        let mut riff = [0u8; 12];
        file.read_exact(&mut riff).map_err(|_| {
            LocalFileError::UnsupportedFormat("file too short for RIFF/WAVE header".into())
        })?;
        if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
            return Err(LocalFileError::UnsupportedFormat(
                "not a RIFF/WAVE file".into(),
            ));
        }

        let mut sample_rate: Option<u32> = None;
        let mut channels: Option<usize> = None;
        let mut block_align: Option<usize> = None;
        let mut sample_format: Option<WavSampleFormat> = None;
        let mut data_offset: Option<u64> = None;
        let mut data_size: Option<u64> = None;
        let mut title: Option<String> = None;
        let mut artist: Option<String> = None;
        let mut album: Option<String> = None;

        let file_len = file.metadata()?.len();
        let mut pos = 12u64;
        while pos + 8 <= file_len {
            file.seek(SeekFrom::Start(pos))?;
            let mut header = [0u8; 8];
            if file.read_exact(&mut header).is_err() {
                break;
            }
            let chunk_id = &header[0..4];
            let chunk_size = u64::from(u32::from_le_bytes([
                header[4], header[5], header[6], header[7],
            ]));
            let chunk_data_start = pos + 8;

            match chunk_id {
                b"fmt " => {
                    if chunk_size < 16 {
                        return Err(LocalFileError::UnsupportedFormat(
                            "WAV fmt chunk too short".into(),
                        ));
                    }
                    let mut fmt = vec![0u8; chunk_size.min(64) as usize];
                    file.read_exact(&mut fmt)?;
                    let format_tag = u16::from_le_bytes([fmt[0], fmt[1]]);
                    let ch = usize::from(u16::from_le_bytes([fmt[2], fmt[3]]));
                    let sr = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
                    let align = usize::from(u16::from_le_bytes([fmt[12], fmt[13]]));
                    let bits_per_sample = u16::from_le_bytes([fmt[14], fmt[15]]);

                    let effective_tag = if format_tag == 0xFFFE && fmt.len() >= 26 {
                        u16::from_le_bytes([fmt[24], fmt[25]])
                    } else {
                        format_tag
                    };

                    let parsed_fmt = match (effective_tag, bits_per_sample) {
                        (1, 8) => WavSampleFormat::PcmU8,
                        (1, 16) => WavSampleFormat::PcmI16,
                        (1, 24) => WavSampleFormat::PcmI24,
                        (1, 32) => WavSampleFormat::PcmI32,
                        (3, 32) => WavSampleFormat::Float32,
                        _ => {
                            return Err(LocalFileError::UnsupportedFormat(format!(
                                "unsupported WAV format tag={effective_tag} bits={bits_per_sample}"
                            )));
                        }
                    };
                    if ch == 0 || sr == 0 || align == 0 {
                        return Err(LocalFileError::InvalidParameters(
                            "WAV has zero channels, sample rate, or block align".into(),
                        ));
                    }
                    let bytes_per_sample = usize::from(bits_per_sample / 8);
                    let expected_align = ch.checked_mul(bytes_per_sample);
                    if expected_align != Some(align) {
                        return Err(LocalFileError::InvalidParameters(format!(
                            "malformed WAV block_align={align}, expected {ch}*{bytes_per_sample}"
                        )));
                    }
                    channels = Some(ch);
                    sample_rate = Some(sr);
                    block_align = Some(align);
                    sample_format = Some(parsed_fmt);
                }
                b"data" => {
                    data_offset = Some(chunk_data_start);
                    data_size = Some(chunk_size.min(file_len.saturating_sub(chunk_data_start)));
                }
                b"LIST" if chunk_size >= 4 => {
                    let read_len = chunk_size.min(64 * 1024) as usize;
                    let mut list_buf = vec![0u8; read_len];
                    if file.read_exact(&mut list_buf).is_ok() && &list_buf[0..4] == b"INFO" {
                        let mut off = 4usize;
                        while off + 8 <= list_buf.len() {
                            let sub_id = &list_buf[off..off + 4];
                            let sub_len = u64::from(u32::from_le_bytes([
                                list_buf[off + 4],
                                list_buf[off + 5],
                                list_buf[off + 6],
                                list_buf[off + 7],
                            ]));
                            let val_start = off + 8;
                            let val_end = (val_start as u64)
                                .saturating_add(sub_len)
                                .min(list_buf.len() as u64)
                                as usize;
                            let raw_str = String::from_utf8_lossy(&list_buf[val_start..val_end]);
                            let trimmed = raw_str.trim_end_matches('\0').trim();
                            if !trimmed.is_empty() {
                                let normalized = normalize_nfc(trimmed);
                                match sub_id {
                                    b"INAM" => title = Some(normalized),
                                    b"IART" => artist = Some(normalized),
                                    b"IPRD" => album = Some(normalized),
                                    _ => {}
                                }
                            }
                            let padded = sub_len.saturating_add(sub_len & 1);
                            let next_off = (val_start as u64).saturating_add(padded);
                            if next_off >= list_buf.len() as u64 {
                                break;
                            }
                            off = next_off as usize;
                        }
                    }
                }
                _ => {}
            }

            let padded_size = chunk_size.saturating_add(chunk_size & 1);
            pos = chunk_data_start.saturating_add(padded_size);
        }

        let (Some(sample_rate), Some(channels), Some(block_align), Some(sample_format)) =
            (sample_rate, channels, block_align, sample_format)
        else {
            return Err(LocalFileError::UnsupportedFormat(
                "WAV missing fmt chunk".into(),
            ));
        };
        let (Some(data_offset), Some(data_size)) = (data_offset, data_size) else {
            return Err(LocalFileError::UnsupportedFormat(
                "WAV missing data chunk".into(),
            ));
        };

        let total_frames = data_size / block_align as u64;
        let duration_ms = total_frames
            .saturating_mul(1000)
            .checked_div(u64::from(sample_rate))
            .unwrap_or(0);
        file.seek(SeekFrom::Start(data_offset))?;

        let metadata = AudioMetadata {
            title,
            artist,
            album,
            duration_ms,
            sample_rate,
            channels,
            total_source_frames: Some(total_frames),
        };
        let backend = Self {
            file,
            data_offset,
            total_frames,
            current_frame: 0,
            channels,
            block_align,
            sample_format,
            raw_buf: Vec::new(),
        };
        Ok((backend, metadata))
    }

    fn read_chunk_f32(&mut self, out_interleaved: &mut Vec<f32>) -> Result<usize, LocalFileError> {
        out_interleaved.clear();
        let remaining = self.total_frames.saturating_sub(self.current_frame);
        if remaining == 0 {
            return Ok(0);
        }
        let frames_to_read = remaining.min(WAV_CHUNK_FRAMES as u64) as usize;
        let bytes_to_read = frames_to_read * self.block_align;
        self.raw_buf.resize(bytes_to_read, 0);

        let mut total_read = 0usize;
        while total_read < bytes_to_read {
            let n = self.file.read(&mut self.raw_buf[total_read..])?;
            if n == 0 {
                break;
            }
            total_read += n;
        }
        let actual_frames = total_read / self.block_align;
        if actual_frames == 0 {
            self.current_frame = self.total_frames;
            return Ok(0);
        }
        self.current_frame += actual_frames as u64;

        let valid_bytes = &self.raw_buf[..actual_frames * self.block_align];
        out_interleaved.reserve(actual_frames * self.channels);
        match self.sample_format {
            WavSampleFormat::PcmU8 => {
                for &b in valid_bytes {
                    out_interleaved.push((f32::from(b) - 128.0) / 128.0);
                }
            }
            WavSampleFormat::PcmI16 => {
                let (chunks, _) = valid_bytes.as_chunks::<2>();
                for &bytes in chunks {
                    let s = i16::from_le_bytes(bytes);
                    out_interleaved.push(f32::from(s) / 32768.0);
                }
            }
            WavSampleFormat::PcmI24 => {
                let (chunks, _) = valid_bytes.as_chunks::<3>();
                for &bytes in chunks {
                    let raw = i32::from(bytes[0])
                        | (i32::from(bytes[1]) << 8)
                        | (i32::from(bytes[2]) << 16);
                    let signed = if raw & 0x0080_0000 != 0 {
                        raw | !0x00FF_FFFF
                    } else {
                        raw
                    };
                    out_interleaved.push(signed as f32 / 8_388_608.0);
                }
            }
            WavSampleFormat::PcmI32 => {
                let (chunks, _) = valid_bytes.as_chunks::<4>();
                for &bytes in chunks {
                    let s = i32::from_le_bytes(bytes);
                    out_interleaved.push(s as f32 / 2_147_483_648.0);
                }
            }
            WavSampleFormat::Float32 => {
                let (chunks, _) = valid_bytes.as_chunks::<4>();
                for &bytes in chunks {
                    out_interleaved.push(f32::from_le_bytes(bytes));
                }
            }
        }
        Ok(actual_frames)
    }

    /// Seeks to `frame` (clamped to `0..=total_frames`) and returns the actual
    /// clamped frame position.
    fn seek_frame(&mut self, frame: u64) -> Result<u64, LocalFileError> {
        let clamped = frame.min(self.total_frames);
        let byte_pos = self
            .data_offset
            .saturating_add(clamped.saturating_mul(self.block_align as u64));
        self.file.seek(SeekFrom::Start(byte_pos))?;
        self.current_frame = clamped;
        Ok(clamped)
    }
}

struct SymphoniaBackend {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    sample_rate: u32,
    time_base: Option<TimeBase>,
    channels: usize,
    sample_buf: Option<SampleBuffer<f32>>,
}

impl SymphoniaBackend {
    fn open(path: &Path) -> Result<(Self, AudioMetadata), LocalFileError> {
        let file = File::open(path)?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let mut probed = symphonia::default::get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(|e| LocalFileError::UnsupportedFormat(e.to_string()))?;

        let (mut title, mut artist, mut album) = (None, None, None);
        let mut read_meta = |mut meta: Metadata<'_>| {
            if let Some(rev) = meta.skip_to_latest() {
                for tag in rev.tags() {
                    let val = tag.value.to_string();
                    let trimmed = val.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    match tag.std_key {
                        Some(StandardTagKey::TrackTitle) if title.is_none() => {
                            title = Some(normalize_nfc(trimmed));
                        }
                        Some(StandardTagKey::Artist) if artist.is_none() => {
                            artist = Some(normalize_nfc(trimmed));
                        }
                        Some(StandardTagKey::AlbumArtist) if artist.is_none() => {
                            artist = Some(normalize_nfc(trimmed));
                        }
                        Some(StandardTagKey::Album) if album.is_none() => {
                            album = Some(normalize_nfc(trimmed));
                        }
                        _ => {}
                    }
                }
            }
        };
        if let Some(meta) = probed.metadata.get() {
            read_meta(meta);
        }
        read_meta(probed.format.metadata());

        let track = probed
            .format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| LocalFileError::UnsupportedFormat("no supported audio track".into()))?;
        let track_id = track.id;
        let codec_params = track.codec_params.clone();
        let sample_rate = codec_params.sample_rate.ok_or_else(|| {
            LocalFileError::UnsupportedFormat("audio track missing sample rate".into())
        })?;
        let time_base = codec_params.time_base;
        let channels = codec_params.channels.map(|c| c.count()).unwrap_or(2).max(1);
        let total_source_frames = codec_params.n_frames;
        let duration_ms = total_source_frames
            .map(|frames| {
                frames
                    .saturating_mul(1000)
                    .checked_div(u64::from(sample_rate))
                    .unwrap_or(0)
            })
            .unwrap_or(0);

        let decoder = symphonia::default::get_codecs()
            .make(&codec_params, &DecoderOptions::default())
            .map_err(|e| LocalFileError::UnsupportedFormat(e.to_string()))?;

        let metadata = AudioMetadata {
            title,
            artist,
            album,
            duration_ms,
            sample_rate,
            channels,
            total_source_frames,
        };
        let backend = Self {
            format: probed.format,
            decoder,
            track_id,
            sample_rate,
            time_base,
            channels,
            sample_buf: None,
        };
        Ok((backend, metadata))
    }

    fn read_chunk_f32(&mut self, out_interleaved: &mut Vec<f32>) -> Result<usize, LocalFileError> {
        out_interleaved.clear();
        loop {
            let packet = match self.format.next_packet() {
                Ok(pkt) => pkt,
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(0);
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(err) => return Err(LocalFileError::Decode(err.to_string())),
            };

            if packet.track_id() != self.track_id {
                continue;
            }

            let decoded = match self.decoder.decode(&packet) {
                Ok(buf) => buf,
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(SymphoniaError::IoError(err))
                    if err.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(0);
                }
                Err(err) => return Err(LocalFileError::Decode(err.to_string())),
            };

            let spec = *decoded.spec();
            let new_channels = spec.channels.count().max(1);
            let rate_changed = spec.rate > 0 && spec.rate != self.sample_rate;
            let channels_changed = new_channels != self.channels;
            if spec.rate > 0 {
                self.sample_rate = spec.rate;
            }
            self.channels = new_channels;
            let frames = decoded.frames();
            if frames == 0 {
                continue;
            }

            let required_samples = decoded
                .capacity()
                .checked_mul(self.channels)
                .ok_or_else(|| LocalFileError::Decode("sample buffer capacity overflow".into()))?;
            let needs_realloc = rate_changed
                || channels_changed
                || self
                    .sample_buf
                    .as_ref()
                    .is_none_or(|b| b.capacity() < required_samples);
            if needs_realloc {
                self.sample_buf = Some(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
            }
            let sample_buf = self
                .sample_buf
                .as_mut()
                .ok_or_else(|| LocalFileError::Decode("sample buffer unavailable".into()))?;
            sample_buf.copy_interleaved_ref(decoded);
            out_interleaved.extend_from_slice(sample_buf.samples());
            return Ok(frames);
        }
    }

    /// Seeks to `pos_ms` using `SeekMode::Accurate`, falling back to
    /// `SeekMode::Coarse` for unindexed VBR streams. Returns the actual seeked
    /// position in milliseconds computed from `SeekedTo.actual_ts`.
    fn seek_ms(&mut self, pos_ms: u64) -> Result<u64, LocalFileError> {
        let secs = pos_ms / 1000;
        let frac = (pos_ms % 1000) as f64 / 1000.0;
        let make_target = || SeekTo::Time {
            time: Time::new(secs, frac),
            track_id: Some(self.track_id),
        };
        let seeked = self
            .format
            .seek(SeekMode::Accurate, make_target())
            .or_else(|_| self.format.seek(SeekMode::Coarse, make_target()))
            .map_err(|e| LocalFileError::Seek(e.to_string()))?;
        self.decoder.reset();

        let actual_ms = if let Some(tb) = self.time_base {
            let t = tb.calc_time(seeked.actual_ts);
            t.seconds
                .saturating_mul(1000)
                .saturating_add((t.frac * 1000.0).round() as u64)
        } else {
            seeked
                .actual_ts
                .saturating_mul(1000)
                .checked_div(u64::from(self.sample_rate))
                .unwrap_or(pos_ms)
        };
        Ok(actual_ms)
    }
}

enum DecoderBackend {
    Wav(WavBackend),
    Symphonia(SymphoniaBackend),
}

/// Decodes a local audio file at **any** sample rate and channel count into
/// stereo `f32` PCM at `target_hz` (typically 48,000 Hz for LG webOS 3.5).
pub struct LocalFileDecoder {
    backend: DecoderBackend,
    metadata: AudioMetadata,
    target_hz: u32,
    resampler: UniversalResampler,
    raw_interleaved: Vec<f32>,
    stereo_source: Vec<f32>,
    emitted_output_frames: u64,
    eof_flushed: bool,
}

impl LocalFileDecoder {
    /// Opens `path` configured for LG webOS 3.5's 48 kHz stereo output.
    pub fn open_for_tv(path: &Path) -> Result<Self, LocalFileError> {
        Self::open(path, TV_TARGET_SAMPLE_RATE)
    }

    /// Opens `path` and prepares decoding + stereo normalization + resampling
    /// to `target_hz`.
    pub fn open(path: &Path, target_hz: u32) -> Result<Self, LocalFileError> {
        if target_hz == 0 {
            return Err(LocalFileError::InvalidParameters(
                "target_hz must be non-zero".into(),
            ));
        }

        let is_wav = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
            || has_riff_wave_magic(path);

        let (backend, metadata) = if is_wav {
            let (wav, meta) = WavBackend::open(path)?;
            (DecoderBackend::Wav(wav), meta)
        } else {
            let (sym, meta) = SymphoniaBackend::open(path)?;
            (DecoderBackend::Symphonia(sym), meta)
        };

        let resampler = UniversalResampler::new(metadata.sample_rate, target_hz, 2)?;
        Ok(Self {
            backend,
            metadata,
            target_hz,
            resampler,
            raw_interleaved: Vec::new(),
            stereo_source: Vec::new(),
            emitted_output_frames: 0,
            eof_flushed: false,
        })
    }

    pub fn metadata(&self) -> &AudioMetadata {
        &self.metadata
    }

    pub fn source_sample_rate(&self) -> u32 {
        self.metadata.sample_rate
    }

    pub fn target_sample_rate(&self) -> u32 {
        self.target_hz
    }

    pub fn source_channels(&self) -> usize {
        self.metadata.channels
    }

    pub fn duration_ms(&self) -> u64 {
        self.metadata.duration_ms
    }

    pub fn position_ms(&self) -> u64 {
        let pos = self
            .emitted_output_frames
            .saturating_mul(1000)
            .checked_div(u64::from(self.target_hz))
            .unwrap_or(0);
        if self.metadata.duration_ms > 0 {
            pos.min(self.metadata.duration_ms)
        } else {
            pos
        }
    }

    /// Decodes the next chunk of stereo `i16` samples at `target_hz` into `buf`
    /// (clearing `buf` first). Returns the number of stereo frames written
    /// (`buf.len() / 2`), or `Ok(0)` at end-of-stream.
    pub fn next_chunk_i16(&mut self, buf: &mut Vec<i16>) -> Result<usize, LocalFileError> {
        buf.clear();
        let mut f32_buf = Vec::new();
        let frames = self.next_chunk_f32(&mut f32_buf)?;
        if frames == 0 {
            return Ok(0);
        }
        buf.reserve(f32_buf.len());
        for s in f32_buf {
            let clamped = if s.is_finite() {
                s.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            buf.push((clamped * 32767.0).round() as i16);
        }
        Ok(frames)
    }

    /// Decodes the next chunk of stereo `f32` samples at `target_hz` into `buf`
    /// (clearing `buf` first). Returns the number of stereo frames written
    /// (`buf.len() / 2`), or `Ok(0)` at end-of-stream.
    pub fn next_chunk_f32(&mut self, buf: &mut Vec<f32>) -> Result<usize, LocalFileError> {
        buf.clear();
        if self.eof_flushed {
            return Ok(0);
        }

        loop {
            let (source_frames, source_channels, source_rate) = match &mut self.backend {
                DecoderBackend::Wav(wav) => {
                    let frames = wav.read_chunk_f32(&mut self.raw_interleaved)?;
                    (frames, wav.channels, self.metadata.sample_rate)
                }
                DecoderBackend::Symphonia(sym) => {
                    let frames = sym.read_chunk_f32(&mut self.raw_interleaved)?;
                    (frames, sym.channels, sym.sample_rate)
                }
            };

            if source_frames == 0 {
                self.eof_flushed = true;
                self.resampler.flush(buf);
                let out_frames = buf.len() / 2;
                self.emitted_output_frames += out_frames as u64;
                return Ok(out_frames);
            }

            if source_rate > 0 && source_rate != self.resampler.from_hz() {
                self.resampler.flush(buf);
                self.resampler = UniversalResampler::new(source_rate, self.target_hz, 2)?;
                self.metadata.sample_rate = source_rate;
            }
            self.metadata.channels = source_channels;

            self.stereo_source.clear();
            normalize_to_stereo(
                &self.raw_interleaved,
                source_channels,
                &mut self.stereo_source,
            );
            self.resampler.process_into(&self.stereo_source, buf);
            if !buf.is_empty() {
                let out_frames = buf.len() / 2;
                self.emitted_output_frames += out_frames as u64;
                return Ok(out_frames);
            }
        }
    }

    /// Seeks to `pos_ms` milliseconds (clamped to `duration_ms`) and resets
    /// resampler state so playback resumes cleanly without stale tail audio.
    pub fn seek_ms(&mut self, pos_ms: u64) -> Result<(), LocalFileError> {
        let clamped_req_ms = if self.metadata.duration_ms > 0 {
            pos_ms.min(self.metadata.duration_ms)
        } else {
            pos_ms
        };
        let actual_ms = match &mut self.backend {
            DecoderBackend::Wav(wav) => {
                let target_frame =
                    clamped_req_ms.saturating_mul(u64::from(self.metadata.sample_rate)) / 1000;
                let actual_frame = wav.seek_frame(target_frame)?;
                actual_frame
                    .saturating_mul(1000)
                    .checked_div(u64::from(self.metadata.sample_rate))
                    .unwrap_or(0)
            }
            DecoderBackend::Symphonia(sym) => {
                let actual = sym.seek_ms(clamped_req_ms)?;
                if self.metadata.duration_ms > 0 {
                    actual.min(self.metadata.duration_ms)
                } else {
                    actual
                }
            }
        };
        self.resampler.reset();
        self.raw_interleaved.clear();
        self.stereo_source.clear();
        self.eof_flushed = false;
        self.emitted_output_frames = actual_ms.saturating_mul(u64::from(self.target_hz)) / 1000;
        Ok(())
    }

    /// Resets the decoder to the beginning of the file.
    pub fn reset(&mut self) -> Result<(), LocalFileError> {
        self.seek_ms(0)
    }
}

fn has_riff_wave_magic(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 12];
    file.read_exact(&mut magic).is_ok() && &magic[0..4] == b"RIFF" && &magic[8..12] == b"WAVE"
}

// ============================================================================
// 3. UTF-8, Full NFC Normalization (CCC + Hangul + Greek + Vietnamese + Kana)
// ============================================================================

// Unicode Hangul Jamo algorithmic composition constants (Unicode Standard §3.12).
const HANGUL_S_BASE: u32 = 0xAC00;
const HANGUL_L_BASE: u32 = 0x1100;
const HANGUL_L_COUNT: u32 = 19;
const HANGUL_V_BASE: u32 = 0x1161;
const HANGUL_V_COUNT: u32 = 21;
const HANGUL_T_BASE: u32 = 0x11A7;
const HANGUL_T_COUNT: u32 = 28;
const HANGUL_N_COUNT: u32 = HANGUL_V_COUNT * HANGUL_T_COUNT; // 588
const HANGUL_S_COUNT: u32 = HANGUL_L_COUNT * HANGUL_N_COUNT; // 11172

/// Canonical Combining Class (CCC) for combining marks across Latin,
/// Cyrillic, Greek, Hebrew, Arabic, Thai, and Japanese Kana.
const fn combining_class(c: char) -> u8 {
    match c {
        // Japanese Kana Voiced / Semi-voiced sound marks
        '\u{3099}' | '\u{309A}' => 8,
        // Thai Phinthu
        '\u{0E3A}' => 9,
        // Hebrew points (Sheva .. Rafe, Shin/Sin dots)
        '\u{05B0}' => 10,
        '\u{05B1}' => 11,
        '\u{05B2}' => 12,
        '\u{05B3}' => 13,
        '\u{05B4}' => 14,
        '\u{05B5}' => 15,
        '\u{05B6}' => 16,
        '\u{05B7}' => 17,
        '\u{05B8}' | '\u{05C7}' => 18,
        '\u{05B9}'..='\u{05BA}' => 19,
        '\u{05BB}' => 20,
        '\u{05BC}' => 21,
        '\u{05BD}' => 22,
        '\u{05BF}' => 23,
        '\u{05C1}' => 24,
        '\u{05C2}' => 25,
        // Arabic tashkeel (Fathatan .. Sukun, Superscript Alef)
        '\u{064B}' => 27,
        '\u{064C}' => 28,
        '\u{064D}' => 29,
        '\u{064E}' => 30,
        '\u{064F}' => 31,
        '\u{0650}' => 32,
        '\u{0651}' => 33,
        '\u{0652}' => 34,
        '\u{0670}' => 35,
        // Thai vowels below & tone marks
        '\u{0E38}'..='\u{0E39}' => 103,
        '\u{0E48}'..='\u{0E4B}' => 107,
        // Overlays (Combining Diacritical Marks)
        '\u{0334}'..='\u{0338}' => 1,
        // Attached below (Palatalized/Retroflex hook, Cedilla, Ogonek)
        '\u{0321}'..='\u{0322}' | '\u{0327}'..='\u{0328}' => 202,
        // Attached top-right (Horn for Vietnamese ơ / ư)
        '\u{031B}' => 216,
        // Below marks (Latin/Greek/Hebrew/Arabic)
        '\u{0316}'..='\u{0319}'
        | '\u{031C}'..='\u{0320}'
        | '\u{0323}'..='\u{0326}'
        | '\u{0329}'..='\u{0333}'
        | '\u{0339}'..='\u{033C}'
        | '\u{0347}'..='\u{0349}'
        | '\u{034D}'..='\u{034E}'
        | '\u{0353}'..='\u{0356}'
        | '\u{0359}'..='\u{035A}'
        | '\u{0591}'
        | '\u{0596}'
        | '\u{059B}'
        | '\u{05A2}'..='\u{05A7}'
        | '\u{05AA}'
        | '\u{05C5}'
        | '\u{0655}'..='\u{0656}'
        | '\u{065C}'
        | '\u{06E3}'
        | '\u{06EA}'
        | '\u{06ED}' => 220,
        // Hebrew below-right / left marks
        '\u{059A}' | '\u{05AD}' => 222,
        '\u{05AE}' => 228,
        // Above marks (Latin, Greek, Cyrillic, Hebrew, Arabic)
        '\u{0300}'..='\u{0314}'
        | '\u{033D}'..='\u{0344}'
        | '\u{0346}'
        | '\u{034A}'..='\u{034C}'
        | '\u{0350}'..='\u{0352}'
        | '\u{0357}'
        | '\u{035B}'
        | '\u{0363}'..='\u{036F}'
        | '\u{0483}'..='\u{0487}'
        | '\u{0592}'..='\u{0595}'
        | '\u{0597}'..='\u{0599}'
        | '\u{059C}'..='\u{05A1}'
        | '\u{05A8}'..='\u{05A9}'
        | '\u{05AB}'..='\u{05AC}'
        | '\u{05AF}'
        | '\u{05C4}'
        | '\u{0610}'..='\u{061A}'
        | '\u{0653}'..='\u{0654}'
        | '\u{0657}'..='\u{065B}'
        | '\u{065D}'..='\u{065F}'
        | '\u{06D6}'..='\u{06DC}'
        | '\u{06DF}'..='\u{06E2}'
        | '\u{06E4}'
        | '\u{06E7}'..='\u{06E8}'
        | '\u{06EB}'..='\u{06EC}' => 230,
        // Above-right marks
        '\u{0315}' | '\u{031A}' | '\u{0358}' => 232,
        // Double below / double above marks
        '\u{035C}' | '\u{035F}' | '\u{0362}' => 233,
        '\u{035D}'..='\u{035E}' | '\u{0360}'..='\u{0361}' => 234,
        // Greek ypogegrammeni
        '\u{0345}' => 240,
        _ => 0,
    }
}

/// Composes Unicode NFD sequences into canonical NFC form with:
/// - Unicode Canonical Ordering (CCC reordering) for multi-mark sequences
///   (Vietnamese `ệ`/`ấ`/`ữ`, Pinyin `ǚ`, multi-diacritic Latin).
/// - Algorithmic Korean Hangul Jamo composition (`L + V [+ T] -> Syllable`).
/// - Canonical composition for Latin-1, Latin Extended-A/B/Additional,
///   Vietnamese, Pinyin, Cyrillic, Greek, and Japanese Hiragana/Katakana.
///
/// Recursively pushes the canonical NFD decomposition of `c` into `out`.
fn push_nfd(c: char, out: &mut Vec<char>) {
    let cp = c as u32;
    // Hangul algorithmic decomposition (Unicode Standard §3.12).
    if (HANGUL_S_BASE..HANGUL_S_BASE + HANGUL_S_COUNT).contains(&cp) {
        let s_idx = cp - HANGUL_S_BASE;
        let l = HANGUL_L_BASE + s_idx / HANGUL_N_COUNT;
        let v = HANGUL_V_BASE + (s_idx % HANGUL_N_COUNT) / HANGUL_T_COUNT;
        let t_idx = s_idx % HANGUL_T_COUNT;
        if let Some(ch) = char::from_u32(l) {
            out.push(ch);
        }
        if let Some(ch) = char::from_u32(v) {
            out.push(ch);
        }
        if t_idx > 0
            && let Some(ch) = char::from_u32(HANGUL_T_BASE + t_idx)
        {
            out.push(ch);
        }
        return;
    }
    if let Some(single) = singleton_decomposition(c) {
        push_nfd(single, out);
        return;
    }
    if let Some((base, mark)) = decompose_pair(c) {
        push_nfd(base, out);
        out.push(mark);
        return;
    }
    out.push(c);
}

pub fn normalize_nfc(input: &str) -> String {
    if input.is_ascii() {
        return input.to_owned();
    }
    let mut chars = Vec::with_capacity(input.len());
    for c in input.chars() {
        push_nfd(c, &mut chars);
    }
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < chars.len() {
        let mut starter = chars[i];
        i += 1;

        // Hangul Jamo algorithmic composition: L + V (+ optional T), or LV + T.
        if let Some((composed, consumed)) = try_compose_hangul(starter, &chars[i..]) {
            starter = composed;
            i += consumed;
        }

        // Gather all following non-zero CCC combining marks for this starter.
        let mark_start = i;
        while i < chars.len() && combining_class(chars[i]) != 0 {
            i += 1;
        }
        if mark_start == i {
            out.push(starter);
            continue;
        }

        // Canonical Ordering Algorithm: stable sort combining marks by CCC.
        let mut marks: Vec<char> = chars[mark_start..i].to_vec();
        marks.sort_by_key(|&c| combining_class(c));

        // Canonical Composition Algorithm: compose unblocked marks with starter.
        let mut remaining = Vec::new();
        let mut last_ccc: u8 = 0;
        for mark in marks {
            let cur_ccc = combining_class(mark);
            let unblocked = last_ccc == 0 || last_ccc < cur_ccc;
            if unblocked && let Some(composed) = compose_pair(starter, mark) {
                starter = composed;
            } else {
                remaining.push(mark);
                last_ccc = cur_ccc;
            }
        }

        out.push(starter);
        for mark in remaining {
            out.push(mark);
        }
    }

    out
}

/// Composes Hangul Jamo `L + V (+ T)` or `LV + T` per Unicode Standard §3.12.
fn try_compose_hangul(first: char, rest: &[char]) -> Option<(char, usize)> {
    let cp = first as u32;
    // Case 1: Leading consonant L + Vowel V (+ optional Trailing consonant T).
    if (HANGUL_L_BASE..HANGUL_L_BASE + HANGUL_L_COUNT).contains(&cp) {
        let next = *rest.first()? as u32;
        if (HANGUL_V_BASE..HANGUL_V_BASE + HANGUL_V_COUNT).contains(&next) {
            let l_idx = cp - HANGUL_L_BASE;
            let v_idx = next - HANGUL_V_BASE;
            let mut s = HANGUL_S_BASE + (l_idx * HANGUL_V_COUNT + v_idx) * HANGUL_T_COUNT;
            let mut consumed = 1;
            if let Some(&third) = rest.get(1) {
                let t_cp = third as u32;
                if (HANGUL_T_BASE + 1..HANGUL_T_BASE + HANGUL_T_COUNT).contains(&t_cp) {
                    s += t_cp - HANGUL_T_BASE;
                    consumed = 2;
                }
            }
            return char::from_u32(s).map(|ch| (ch, consumed));
        }
    }
    // Case 2: Precomposed LV syllable + Trailing consonant T.
    if (HANGUL_S_BASE..HANGUL_S_BASE + HANGUL_S_COUNT).contains(&cp)
        && (cp - HANGUL_S_BASE).is_multiple_of(HANGUL_T_COUNT)
    {
        let next = *rest.first()? as u32;
        if (HANGUL_T_BASE + 1..HANGUL_T_BASE + HANGUL_T_COUNT).contains(&next) {
            let s = cp + (next - HANGUL_T_BASE);
            return char::from_u32(s).map(|ch| (ch, 1));
        }
    }
    None
}

/// Canonical composition table for `(base, combining_mark) -> precomposed`.
const fn compose_pair(base: char, mark: char) -> Option<char> {
    match (base, mark) {
        // Combining Grave Accent (U+0300)
        ('A', '\u{0300}') => Some('À'),
        ('E', '\u{0300}') => Some('È'),
        ('I', '\u{0300}') => Some('Ì'),
        ('O', '\u{0300}') => Some('Ò'),
        ('U', '\u{0300}') => Some('Ù'),
        ('W', '\u{0300}') => Some('Ẁ'),
        ('Y', '\u{0300}') => Some('Ỳ'),
        ('N', '\u{0300}') => Some('Ǹ'),
        ('a', '\u{0300}') => Some('à'),
        ('e', '\u{0300}') => Some('è'),
        ('i', '\u{0300}') => Some('ì'),
        ('o', '\u{0300}') => Some('ò'),
        ('u', '\u{0300}') => Some('ù'),
        ('w', '\u{0300}') => Some('ẁ'),
        ('y', '\u{0300}') => Some('ỳ'),
        ('n', '\u{0300}') => Some('ǹ'),
        // Vietnamese & Pinyin grave on precomposed vowels
        ('Â', '\u{0300}') => Some('Ầ'),
        ('â', '\u{0300}') => Some('ầ'),
        ('Ă', '\u{0300}') => Some('Ằ'),
        ('ă', '\u{0300}') => Some('ằ'),
        ('Ê', '\u{0300}') => Some('Ề'),
        ('ê', '\u{0300}') => Some('ề'),
        ('Ô', '\u{0300}') => Some('Ồ'),
        ('ô', '\u{0300}') => Some('ồ'),
        ('Ơ', '\u{0300}') => Some('Ờ'),
        ('ơ', '\u{0300}') => Some('ờ'),
        ('Ư', '\u{0300}') => Some('Ừ'),
        ('ư', '\u{0300}') => Some('ừ'),
        ('Ü', '\u{0300}') => Some('Ǜ'),
        ('ü', '\u{0300}') => Some('ǜ'),

        // Combining Acute Accent (U+0301)
        ('A', '\u{0301}') => Some('Á'),
        ('C', '\u{0301}') => Some('Ć'),
        ('E', '\u{0301}') => Some('É'),
        ('I', '\u{0301}') => Some('Í'),
        ('L', '\u{0301}') => Some('Ĺ'),
        ('N', '\u{0301}') => Some('Ń'),
        ('O', '\u{0301}') => Some('Ó'),
        ('R', '\u{0301}') => Some('Ŕ'),
        ('S', '\u{0301}') => Some('Ś'),
        ('U', '\u{0301}') => Some('Ú'),
        ('W', '\u{0301}') => Some('Ẃ'),
        ('Y', '\u{0301}') => Some('Ý'),
        ('Z', '\u{0301}') => Some('Ź'),
        ('a', '\u{0301}') => Some('á'),
        ('c', '\u{0301}') => Some('ć'),
        ('e', '\u{0301}') => Some('é'),
        ('i', '\u{0301}') => Some('í'),
        ('l', '\u{0301}') => Some('ĺ'),
        ('n', '\u{0301}') => Some('ń'),
        ('o', '\u{0301}') => Some('ó'),
        ('r', '\u{0301}') => Some('ŕ'),
        ('s', '\u{0301}') => Some('ś'),
        ('u', '\u{0301}') => Some('ú'),
        ('w', '\u{0301}') => Some('ẃ'),
        ('y', '\u{0301}') => Some('ý'),
        ('z', '\u{0301}') => Some('ź'),
        // Vietnamese & Pinyin acute on precomposed vowels
        ('Â', '\u{0301}') => Some('Ấ'),
        ('â', '\u{0301}') => Some('ấ'),
        ('Ă', '\u{0301}') => Some('Ắ'),
        ('ă', '\u{0301}') => Some('ắ'),
        ('Ê', '\u{0301}') => Some('Ế'),
        ('ê', '\u{0301}') => Some('ế'),
        ('Ô', '\u{0301}') => Some('Ố'),
        ('ô', '\u{0301}') => Some('ố'),
        ('Ơ', '\u{0301}') => Some('Ớ'),
        ('ơ', '\u{0301}') => Some('ớ'),
        ('Ư', '\u{0301}') => Some('Ứ'),
        ('ư', '\u{0301}') => Some('ứ'),
        ('Ü', '\u{0301}') => Some('Ǘ'),
        ('ü', '\u{0301}') => Some('ǘ'),
        // Cyrillic acute
        ('Г', '\u{0301}') => Some('Ѓ'),
        ('г', '\u{0301}') => Some('ѓ'),
        ('К', '\u{0301}') => Some('Ќ'),
        ('к', '\u{0301}') => Some('ќ'),
        // Greek tonos / acute
        ('Α', '\u{0301}') => Some('Ά'),
        ('Ε', '\u{0301}') => Some('Έ'),
        ('Η', '\u{0301}') => Some('Ή'),
        ('Ι', '\u{0301}') => Some('Ί'),
        ('Ο', '\u{0301}') => Some('Ό'),
        ('Υ', '\u{0301}') => Some('Ύ'),
        ('Ω', '\u{0301}') => Some('Ώ'),
        ('α', '\u{0301}') => Some('ά'),
        ('ε', '\u{0301}') => Some('έ'),
        ('η', '\u{0301}') => Some('ή'),
        ('ι', '\u{0301}') => Some('ί'),
        ('ο', '\u{0301}') => Some('ό'),
        ('υ', '\u{0301}') => Some('ύ'),
        ('ω', '\u{0301}') => Some('ώ'),
        ('ϊ', '\u{0301}') => Some('ΐ'),
        ('ϋ', '\u{0301}') => Some('ΰ'),

        // Combining Circumflex Accent (U+0302)
        ('A', '\u{0302}') => Some('Â'),
        ('C', '\u{0302}') => Some('Ĉ'),
        ('E', '\u{0302}') => Some('Ê'),
        ('G', '\u{0302}') => Some('Ĝ'),
        ('H', '\u{0302}') => Some('Ĥ'),
        ('I', '\u{0302}') => Some('Î'),
        ('J', '\u{0302}') => Some('Ĵ'),
        ('O', '\u{0302}') => Some('Ô'),
        ('S', '\u{0302}') => Some('Ŝ'),
        ('U', '\u{0302}') => Some('Û'),
        ('W', '\u{0302}') => Some('Ŵ'),
        ('Y', '\u{0302}') => Some('Ŷ'),
        ('a', '\u{0302}') => Some('â'),
        ('c', '\u{0302}') => Some('ĉ'),
        ('e', '\u{0302}') => Some('ê'),
        ('g', '\u{0302}') => Some('ĝ'),
        ('h', '\u{0302}') => Some('ĥ'),
        ('i', '\u{0302}') => Some('î'),
        ('j', '\u{0302}') => Some('ĵ'),
        ('o', '\u{0302}') => Some('ô'),
        ('s', '\u{0302}') => Some('ŝ'),
        ('u', '\u{0302}') => Some('û'),
        ('w', '\u{0302}') => Some('ŵ'),
        ('y', '\u{0302}') => Some('ŷ'),
        // Vietnamese circumflex after dot-below (CCC 220 < 230)
        ('Ạ', '\u{0302}') => Some('Ậ'),
        ('ạ', '\u{0302}') => Some('ậ'),
        ('Ẹ', '\u{0302}') => Some('Ệ'),
        ('ẹ', '\u{0302}') => Some('ệ'),
        ('Ọ', '\u{0302}') => Some('Ộ'),
        ('ọ', '\u{0302}') => Some('ộ'),

        // Combining Tilde (U+0303)
        ('A', '\u{0303}') => Some('Ã'),
        ('E', '\u{0303}') => Some('Ẽ'),
        ('I', '\u{0303}') => Some('Ĩ'),
        ('N', '\u{0303}') => Some('Ñ'),
        ('O', '\u{0303}') => Some('Õ'),
        ('U', '\u{0303}') => Some('Ũ'),
        ('Y', '\u{0303}') => Some('Ỹ'),
        ('a', '\u{0303}') => Some('ã'),
        ('e', '\u{0303}') => Some('ẽ'),
        ('i', '\u{0303}') => Some('ĩ'),
        ('n', '\u{0303}') => Some('ñ'),
        ('o', '\u{0303}') => Some('õ'),
        ('u', '\u{0303}') => Some('ũ'),
        ('y', '\u{0303}') => Some('ỹ'),
        ('Â', '\u{0303}') => Some('Ẫ'),
        ('â', '\u{0303}') => Some('ẫ'),
        ('Ă', '\u{0303}') => Some('Ẵ'),
        ('ă', '\u{0303}') => Some('ẵ'),
        ('Ê', '\u{0303}') => Some('Ễ'),
        ('ê', '\u{0303}') => Some('ễ'),
        ('Ô', '\u{0303}') => Some('Ỗ'),
        ('ô', '\u{0303}') => Some('ỗ'),
        ('Ơ', '\u{0303}') => Some('Ỡ'),
        ('ơ', '\u{0303}') => Some('ỡ'),
        ('Ư', '\u{0303}') => Some('Ữ'),
        ('ư', '\u{0303}') => Some('ữ'),

        // Combining Macron (U+0304)
        ('A', '\u{0304}') => Some('Ā'),
        ('E', '\u{0304}') => Some('Ē'),
        ('I', '\u{0304}') => Some('Ī'),
        ('O', '\u{0304}') => Some('Ō'),
        ('U', '\u{0304}') => Some('Ū'),
        ('a', '\u{0304}') => Some('ā'),
        ('e', '\u{0304}') => Some('ē'),
        ('i', '\u{0304}') => Some('ī'),
        ('o', '\u{0304}') => Some('ō'),
        ('u', '\u{0304}') => Some('ū'),
        ('Ü', '\u{0304}') => Some('Ǖ'),
        ('ü', '\u{0304}') => Some('ǖ'),

        // Combining Breve (U+0306)
        ('A', '\u{0306}') => Some('Ă'),
        ('E', '\u{0306}') => Some('Ĕ'),
        ('G', '\u{0306}') => Some('Ğ'),
        ('I', '\u{0306}') => Some('Ĭ'),
        ('O', '\u{0306}') => Some('Ŏ'),
        ('U', '\u{0306}') => Some('Ŭ'),
        ('a', '\u{0306}') => Some('ă'),
        ('e', '\u{0306}') => Some('ĕ'),
        ('g', '\u{0306}') => Some('ğ'),
        ('i', '\u{0306}') => Some('ĭ'),
        ('o', '\u{0306}') => Some('ŏ'),
        ('u', '\u{0306}') => Some('ŭ'),
        ('Ạ', '\u{0306}') => Some('Ặ'),
        ('ạ', '\u{0306}') => Some('ặ'),
        ('И', '\u{0306}') => Some('Й'),
        ('и', '\u{0306}') => Some('й'),
        ('У', '\u{0306}') => Some('Ў'),
        ('у', '\u{0306}') => Some('ў'),

        // Combining Dot Above (U+0307)
        ('C', '\u{0307}') => Some('Ċ'),
        ('E', '\u{0307}') => Some('Ė'),
        ('G', '\u{0307}') => Some('Ġ'),
        ('I', '\u{0307}') => Some('İ'),
        ('Z', '\u{0307}') => Some('Ż'),
        ('c', '\u{0307}') => Some('ċ'),
        ('e', '\u{0307}') => Some('ė'),
        ('g', '\u{0307}') => Some('ġ'),
        ('z', '\u{0307}') => Some('ż'),

        // Combining Diaeresis / Umlaut (U+0308)
        ('A', '\u{0308}') => Some('Ä'),
        ('E', '\u{0308}') => Some('Ë'),
        ('I', '\u{0308}') => Some('Ï'),
        ('O', '\u{0308}') => Some('Ö'),
        ('U', '\u{0308}') => Some('Ü'),
        ('W', '\u{0308}') => Some('Ẅ'),
        ('Y', '\u{0308}') => Some('Ÿ'),
        ('a', '\u{0308}') => Some('ä'),
        ('e', '\u{0308}') => Some('ë'),
        ('i', '\u{0308}') => Some('ï'),
        ('o', '\u{0308}') => Some('ö'),
        ('u', '\u{0308}') => Some('ü'),
        ('w', '\u{0308}') => Some('ẅ'),
        ('y', '\u{0308}') => Some('ÿ'),
        ('Е', '\u{0308}') => Some('Ё'),
        ('е', '\u{0308}') => Some('ё'),
        ('І', '\u{0308}') => Some('Ї'),
        ('і', '\u{0308}') => Some('ї'),
        ('Ι', '\u{0308}') => Some('Ϊ'),
        ('Υ', '\u{0308}') => Some('Ϋ'),
        ('ι', '\u{0308}') => Some('ϊ'),
        ('υ', '\u{0308}') => Some('ϋ'),

        // Combining Hook Above (U+0309, Vietnamese)
        ('A', '\u{0309}') => Some('Ả'),
        ('E', '\u{0309}') => Some('Ẻ'),
        ('I', '\u{0309}') => Some('Ỉ'),
        ('O', '\u{0309}') => Some('Ỏ'),
        ('U', '\u{0309}') => Some('Ủ'),
        ('Y', '\u{0309}') => Some('Ỷ'),
        ('a', '\u{0309}') => Some('ả'),
        ('e', '\u{0309}') => Some('ẻ'),
        ('i', '\u{0309}') => Some('ỉ'),
        ('o', '\u{0309}') => Some('ỏ'),
        ('u', '\u{0309}') => Some('ủ'),
        ('y', '\u{0309}') => Some('ỷ'),
        ('Â', '\u{0309}') => Some('Ẩ'),
        ('â', '\u{0309}') => Some('ẩ'),
        ('Ă', '\u{0309}') => Some('Ẳ'),
        ('ă', '\u{0309}') => Some('ẳ'),
        ('Ê', '\u{0309}') => Some('Ể'),
        ('ê', '\u{0309}') => Some('ể'),
        ('Ô', '\u{0309}') => Some('Ổ'),
        ('ô', '\u{0309}') => Some('ổ'),
        ('Ơ', '\u{0309}') => Some('Ở'),
        ('ơ', '\u{0309}') => Some('ở'),
        ('Ư', '\u{0309}') => Some('Ử'),
        ('ư', '\u{0309}') => Some('ử'),

        // Combining Ring Above (U+030A)
        ('A', '\u{030A}') => Some('Å'),
        ('U', '\u{030A}') => Some('Ů'),
        ('a', '\u{030A}') => Some('å'),
        ('u', '\u{030A}') => Some('ů'),

        // Combining Double Acute (U+030B)
        ('O', '\u{030B}') => Some('Ő'),
        ('U', '\u{030B}') => Some('Ű'),
        ('o', '\u{030B}') => Some('ő'),
        ('u', '\u{030B}') => Some('ű'),

        // Combining Caron (U+030C)
        ('A', '\u{030C}') => Some('Ǎ'),
        ('C', '\u{030C}') => Some('Č'),
        ('D', '\u{030C}') => Some('Ď'),
        ('E', '\u{030C}') => Some('Ě'),
        ('I', '\u{030C}') => Some('Ǐ'),
        ('L', '\u{030C}') => Some('Ľ'),
        ('N', '\u{030C}') => Some('Ň'),
        ('O', '\u{030C}') => Some('Ǒ'),
        ('R', '\u{030C}') => Some('Ř'),
        ('S', '\u{030C}') => Some('Š'),
        ('T', '\u{030C}') => Some('Ť'),
        ('U', '\u{030C}') => Some('Ǔ'),
        ('Z', '\u{030C}') => Some('Ž'),
        ('a', '\u{030C}') => Some('ǎ'),
        ('c', '\u{030C}') => Some('č'),
        ('d', '\u{030C}') => Some('ď'),
        ('e', '\u{030C}') => Some('ě'),
        ('i', '\u{030C}') => Some('ǐ'),
        ('l', '\u{030C}') => Some('ľ'),
        ('n', '\u{030C}') => Some('ň'),
        ('o', '\u{030C}') => Some('ǒ'),
        ('r', '\u{030C}') => Some('ř'),
        ('s', '\u{030C}') => Some('š'),
        ('t', '\u{030C}') => Some('ť'),
        ('u', '\u{030C}') => Some('ǔ'),
        ('z', '\u{030C}') => Some('ž'),
        ('Ü', '\u{030C}') => Some('Ǚ'),
        ('ü', '\u{030C}') => Some('ǚ'),

        // Combining Horn (U+031B, Vietnamese)
        ('O', '\u{031B}') => Some('Ơ'),
        ('o', '\u{031B}') => Some('ơ'),
        ('U', '\u{031B}') => Some('Ư'),
        ('u', '\u{031B}') => Some('ư'),

        // Combining Dot Below (U+0323, Vietnamese)
        ('A', '\u{0323}') => Some('Ạ'),
        ('E', '\u{0323}') => Some('Ẹ'),
        ('I', '\u{0323}') => Some('Ị'),
        ('O', '\u{0323}') => Some('Ọ'),
        ('U', '\u{0323}') => Some('Ụ'),
        ('Y', '\u{0323}') => Some('Ỵ'),
        ('a', '\u{0323}') => Some('ạ'),
        ('e', '\u{0323}') => Some('ẹ'),
        ('i', '\u{0323}') => Some('ị'),
        ('o', '\u{0323}') => Some('ọ'),
        ('u', '\u{0323}') => Some('ụ'),
        ('y', '\u{0323}') => Some('ỵ'),
        ('Â', '\u{0323}') => Some('Ậ'),
        ('â', '\u{0323}') => Some('ậ'),
        ('Ă', '\u{0323}') => Some('Ặ'),
        ('ă', '\u{0323}') => Some('ặ'),
        ('Ê', '\u{0323}') => Some('Ệ'),
        ('ê', '\u{0323}') => Some('ệ'),
        ('Ô', '\u{0323}') => Some('Ộ'),
        ('ô', '\u{0323}') => Some('ộ'),
        ('Ơ', '\u{0323}') => Some('Ợ'),
        ('ơ', '\u{0323}') => Some('ợ'),
        ('Ư', '\u{0323}') => Some('Ự'),
        ('ư', '\u{0323}') => Some('ự'),

        // Combining Comma Below (U+0326, Romanian)
        ('S', '\u{0326}') => Some('Ș'),
        ('T', '\u{0326}') => Some('Ț'),
        ('s', '\u{0326}') => Some('ș'),
        ('t', '\u{0326}') => Some('ț'),

        // Combining Cedilla (U+0327)
        ('C', '\u{0327}') => Some('Ç'),
        ('G', '\u{0327}') => Some('Ģ'),
        ('K', '\u{0327}') => Some('Ķ'),
        ('L', '\u{0327}') => Some('Ļ'),
        ('N', '\u{0327}') => Some('Ņ'),
        ('R', '\u{0327}') => Some('Ŗ'),
        ('S', '\u{0327}') => Some('Ş'),
        ('T', '\u{0327}') => Some('Ţ'),
        ('c', '\u{0327}') => Some('ç'),
        ('g', '\u{0327}') => Some('ģ'),
        ('k', '\u{0327}') => Some('ķ'),
        ('l', '\u{0327}') => Some('ļ'),
        ('n', '\u{0327}') => Some('ņ'),
        ('r', '\u{0327}') => Some('ŗ'),
        ('s', '\u{0327}') => Some('ş'),
        ('t', '\u{0327}') => Some('ţ'),

        // Combining Ogonek (U+0328)
        ('A', '\u{0328}') => Some('Ą'),
        ('E', '\u{0328}') => Some('Ę'),
        ('I', '\u{0328}') => Some('Į'),
        ('U', '\u{0328}') => Some('Ų'),
        ('a', '\u{0328}') => Some('ą'),
        ('e', '\u{0328}') => Some('ę'),
        ('i', '\u{0328}') => Some('į'),
        ('u', '\u{0328}') => Some('ų'),

        // Japanese Hiragana / Katakana Dakuten (U+3099) & Handakuten (U+309A)
        ('う', '\u{3099}') => Some('ゔ'),
        ('か', '\u{3099}') => Some('が'),
        ('き', '\u{3099}') => Some('ぎ'),
        ('く', '\u{3099}') => Some('ぐ'),
        ('け', '\u{3099}') => Some('げ'),
        ('こ', '\u{3099}') => Some('ご'),
        ('さ', '\u{3099}') => Some('ざ'),
        ('し', '\u{3099}') => Some('じ'),
        ('す', '\u{3099}') => Some('ず'),
        ('せ', '\u{3099}') => Some('ぜ'),
        ('そ', '\u{3099}') => Some('ぞ'),
        ('た', '\u{3099}') => Some('だ'),
        ('ち', '\u{3099}') => Some('ぢ'),
        ('つ', '\u{3099}') => Some('づ'),
        ('て', '\u{3099}') => Some('で'),
        ('と', '\u{3099}') => Some('ど'),
        ('は', '\u{3099}') => Some('ば'),
        ('ひ', '\u{3099}') => Some('び'),
        ('ふ', '\u{3099}') => Some('ぶ'),
        ('へ', '\u{3099}') => Some('べ'),
        ('ほ', '\u{3099}') => Some('ぼ'),
        ('は', '\u{309A}') => Some('ぱ'),
        ('ひ', '\u{309A}') => Some('ぴ'),
        ('ふ', '\u{309A}') => Some('ぷ'),
        ('へ', '\u{309A}') => Some('ぺ'),
        ('ほ', '\u{309A}') => Some('ぽ'),
        ('ウ', '\u{3099}') => Some('ヴ'),
        ('カ', '\u{3099}') => Some('ガ'),
        ('キ', '\u{3099}') => Some('ギ'),
        ('ク', '\u{3099}') => Some('グ'),
        ('ケ', '\u{3099}') => Some('ゲ'),
        ('コ', '\u{3099}') => Some('ゴ'),
        ('サ', '\u{3099}') => Some('ザ'),
        ('シ', '\u{3099}') => Some('ジ'),
        ('ス', '\u{3099}') => Some('ズ'),
        ('セ', '\u{3099}') => Some('ゼ'),
        ('ソ', '\u{3099}') => Some('ゾ'),
        ('タ', '\u{3099}') => Some('ダ'),
        ('チ', '\u{3099}') => Some('ヂ'),
        ('ツ', '\u{3099}') => Some('ヅ'),
        ('テ', '\u{3099}') => Some('デ'),
        ('ト', '\u{3099}') => Some('ド'),
        ('ハ', '\u{3099}') => Some('バ'),
        ('ヒ', '\u{3099}') => Some('ビ'),
        ('フ', '\u{3099}') => Some('ブ'),
        ('ヘ', '\u{3099}') => Some('ベ'),
        ('ホ', '\u{3099}') => Some('ボ'),
        ('ハ', '\u{309A}') => Some('パ'),
        ('ヒ', '\u{309A}') => Some('ピ'),
        ('フ', '\u{309A}') => Some('プ'),
        ('ヘ', '\u{309A}') => Some('ペ'),
        ('ホ', '\u{309A}') => Some('ポ'),

        // Extra Cyrillic compositions
        ('И', '\u{0300}') => Some('Ѝ'),
        ('и', '\u{0300}') => Some('ѝ'),
        ('Е', '\u{0300}') => Some('Ѐ'),
        ('е', '\u{0300}') => Some('ѐ'),
        ('Ж', '\u{0306}') => Some('Ӂ'),
        ('ж', '\u{0306}') => Some('ӂ'),
        ('А', '\u{0306}') => Some('Ӑ'),
        ('а', '\u{0306}') => Some('ӑ'),
        ('Е', '\u{0306}') => Some('Ӗ'),
        ('е', '\u{0306}') => Some('ӗ'),
        ('А', '\u{0308}') => Some('Ӓ'),
        ('а', '\u{0308}') => Some('ӓ'),
        ('О', '\u{0308}') => Some('Ӧ'),
        ('о', '\u{0308}') => Some('ӧ'),
        ('У', '\u{0308}') => Some('Ӱ'),
        ('у', '\u{0308}') => Some('ӱ'),
        ('Ч', '\u{0308}') => Some('Ӵ'),
        ('ч', '\u{0308}') => Some('ӵ'),
        ('Э', '\u{0308}') => Some('Ӭ'),
        ('э', '\u{0308}') => Some('ӭ'),
        ('Ы', '\u{0308}') => Some('Ӹ'),
        ('ы', '\u{0308}') => Some('ӹ'),
        ('И', '\u{0304}') => Some('Ӣ'),
        ('и', '\u{0304}') => Some('ӣ'),
        ('У', '\u{0304}') => Some('Ӯ'),
        ('у', '\u{0304}') => Some('ӯ'),

        // Arabic compositions
        ('ا', '\u{0653}') => Some('آ'),
        ('ا', '\u{0654}') => Some('أ'),
        ('ا', '\u{0655}') => Some('إ'),
        ('و', '\u{0654}') => Some('ؤ'),
        ('ي', '\u{0654}') => Some('ئ'),
        ('ه', '\u{0654}') => Some('ۀ'),
        ('ے', '\u{0654}') => Some('ۓ'),
        ('ە', '\u{0654}') => Some('ۂ'),

        _ => None,
    }
}

/// Canonical singleton decompositions (Unicode Composition Exclusions / singletons).
const fn singleton_decomposition(c: char) -> Option<char> {
    match c {
        '\u{212B}' => Some('Å'),        // Angstrom sign -> A with ring above
        '\u{2126}' => Some('Ω'),        // Ohm sign -> Greek Omega
        '\u{212A}' => Some('K'),        // Kelvin sign -> K
        '\u{037E}' => Some(';'),        // Greek question mark
        '\u{0387}' => Some('\u{00B7}'), // Greek ano teleia
        '\u{1FBE}' => Some('ι'),        // Greek prosgegrammeni
        _ => None,
    }
}

/// Canonical pairwise NFD decomposition (inverse of `compose_pair` plus
/// standard composition exclusions).
const fn decompose_pair(c: char) -> Option<(char, char)> {
    match c {
        'À' => Some(('A', '\u{0300}')),
        'È' => Some(('E', '\u{0300}')),
        'Ì' => Some(('I', '\u{0300}')),
        'Ò' => Some(('O', '\u{0300}')),
        'Ù' => Some(('U', '\u{0300}')),
        'Ẁ' => Some(('W', '\u{0300}')),
        'Ỳ' => Some(('Y', '\u{0300}')),
        'Ǹ' => Some(('N', '\u{0300}')),
        'à' => Some(('a', '\u{0300}')),
        'è' => Some(('e', '\u{0300}')),
        'ì' => Some(('i', '\u{0300}')),
        'ò' => Some(('o', '\u{0300}')),
        'ù' => Some(('u', '\u{0300}')),
        'ẁ' => Some(('w', '\u{0300}')),
        'ỳ' => Some(('y', '\u{0300}')),
        'ǹ' => Some(('n', '\u{0300}')),
        'Ầ' => Some(('Â', '\u{0300}')),
        'ầ' => Some(('â', '\u{0300}')),
        'Ằ' => Some(('Ă', '\u{0300}')),
        'ằ' => Some(('ă', '\u{0300}')),
        'Ề' => Some(('Ê', '\u{0300}')),
        'ề' => Some(('ê', '\u{0300}')),
        'Ồ' => Some(('Ô', '\u{0300}')),
        'ồ' => Some(('ô', '\u{0300}')),
        'Ờ' => Some(('Ơ', '\u{0300}')),
        'ờ' => Some(('ơ', '\u{0300}')),
        'Ừ' => Some(('Ư', '\u{0300}')),
        'ừ' => Some(('ư', '\u{0300}')),
        'Ǜ' => Some(('Ü', '\u{0300}')),
        'ǜ' => Some(('ü', '\u{0300}')),
        'Á' => Some(('A', '\u{0301}')),
        'Ć' => Some(('C', '\u{0301}')),
        'É' => Some(('E', '\u{0301}')),
        'Í' => Some(('I', '\u{0301}')),
        'Ĺ' => Some(('L', '\u{0301}')),
        'Ń' => Some(('N', '\u{0301}')),
        'Ó' => Some(('O', '\u{0301}')),
        'Ŕ' => Some(('R', '\u{0301}')),
        'Ś' => Some(('S', '\u{0301}')),
        'Ú' => Some(('U', '\u{0301}')),
        'Ẃ' => Some(('W', '\u{0301}')),
        'Ý' => Some(('Y', '\u{0301}')),
        'Ź' => Some(('Z', '\u{0301}')),
        'á' => Some(('a', '\u{0301}')),
        'ć' => Some(('c', '\u{0301}')),
        'é' => Some(('e', '\u{0301}')),
        'í' => Some(('i', '\u{0301}')),
        'ĺ' => Some(('l', '\u{0301}')),
        'ń' => Some(('n', '\u{0301}')),
        'ó' => Some(('o', '\u{0301}')),
        'ŕ' => Some(('r', '\u{0301}')),
        'ś' => Some(('s', '\u{0301}')),
        'ú' => Some(('u', '\u{0301}')),
        'ẃ' => Some(('w', '\u{0301}')),
        'ý' => Some(('y', '\u{0301}')),
        'ź' => Some(('z', '\u{0301}')),
        'Ấ' => Some(('Â', '\u{0301}')),
        'ấ' => Some(('â', '\u{0301}')),
        'Ắ' => Some(('Ă', '\u{0301}')),
        'ắ' => Some(('ă', '\u{0301}')),
        'Ế' => Some(('Ê', '\u{0301}')),
        'ế' => Some(('ê', '\u{0301}')),
        'Ố' => Some(('Ô', '\u{0301}')),
        'ố' => Some(('ô', '\u{0301}')),
        'Ớ' => Some(('Ơ', '\u{0301}')),
        'ớ' => Some(('ơ', '\u{0301}')),
        'Ứ' => Some(('Ư', '\u{0301}')),
        'ứ' => Some(('ư', '\u{0301}')),
        'Ǘ' => Some(('Ü', '\u{0301}')),
        'ǘ' => Some(('ü', '\u{0301}')),
        'Ѓ' => Some(('Г', '\u{0301}')),
        'ѓ' => Some(('г', '\u{0301}')),
        'Ќ' => Some(('К', '\u{0301}')),
        'ќ' => Some(('к', '\u{0301}')),
        'Ά' => Some(('Α', '\u{0301}')),
        'Έ' => Some(('Ε', '\u{0301}')),
        'Ή' => Some(('Η', '\u{0301}')),
        'Ί' => Some(('Ι', '\u{0301}')),
        'Ό' => Some(('Ο', '\u{0301}')),
        'Ύ' => Some(('Υ', '\u{0301}')),
        'Ώ' => Some(('Ω', '\u{0301}')),
        'ά' => Some(('α', '\u{0301}')),
        'έ' => Some(('ε', '\u{0301}')),
        'ή' => Some(('η', '\u{0301}')),
        'ί' => Some(('ι', '\u{0301}')),
        'ό' => Some(('ο', '\u{0301}')),
        'ύ' => Some(('υ', '\u{0301}')),
        'ώ' => Some(('ω', '\u{0301}')),
        'ΐ' => Some(('ϊ', '\u{0301}')),
        'ΰ' => Some(('ϋ', '\u{0301}')),
        'Â' => Some(('A', '\u{0302}')),
        'Ĉ' => Some(('C', '\u{0302}')),
        'Ê' => Some(('E', '\u{0302}')),
        'Ĝ' => Some(('G', '\u{0302}')),
        'Ĥ' => Some(('H', '\u{0302}')),
        'Î' => Some(('I', '\u{0302}')),
        'Ĵ' => Some(('J', '\u{0302}')),
        'Ô' => Some(('O', '\u{0302}')),
        'Ŝ' => Some(('S', '\u{0302}')),
        'Û' => Some(('U', '\u{0302}')),
        'Ŵ' => Some(('W', '\u{0302}')),
        'Ŷ' => Some(('Y', '\u{0302}')),
        'â' => Some(('a', '\u{0302}')),
        'ĉ' => Some(('c', '\u{0302}')),
        'ê' => Some(('e', '\u{0302}')),
        'ĝ' => Some(('g', '\u{0302}')),
        'ĥ' => Some(('h', '\u{0302}')),
        'î' => Some(('i', '\u{0302}')),
        'ĵ' => Some(('j', '\u{0302}')),
        'ô' => Some(('o', '\u{0302}')),
        'ŝ' => Some(('s', '\u{0302}')),
        'û' => Some(('u', '\u{0302}')),
        'ŵ' => Some(('w', '\u{0302}')),
        'ŷ' => Some(('y', '\u{0302}')),
        'Ậ' => Some(('Ạ', '\u{0302}')),
        'ậ' => Some(('ạ', '\u{0302}')),
        'Ệ' => Some(('Ẹ', '\u{0302}')),
        'ệ' => Some(('ẹ', '\u{0302}')),
        'Ộ' => Some(('Ọ', '\u{0302}')),
        'ộ' => Some(('ọ', '\u{0302}')),
        'Ã' => Some(('A', '\u{0303}')),
        'Ẽ' => Some(('E', '\u{0303}')),
        'Ĩ' => Some(('I', '\u{0303}')),
        'Ñ' => Some(('N', '\u{0303}')),
        'Õ' => Some(('O', '\u{0303}')),
        'Ũ' => Some(('U', '\u{0303}')),
        'Ỹ' => Some(('Y', '\u{0303}')),
        'ã' => Some(('a', '\u{0303}')),
        'ẽ' => Some(('e', '\u{0303}')),
        'ĩ' => Some(('i', '\u{0303}')),
        'ñ' => Some(('n', '\u{0303}')),
        'õ' => Some(('o', '\u{0303}')),
        'ũ' => Some(('u', '\u{0303}')),
        'ỹ' => Some(('y', '\u{0303}')),
        'Ẫ' => Some(('Â', '\u{0303}')),
        'ẫ' => Some(('â', '\u{0303}')),
        'Ẵ' => Some(('Ă', '\u{0303}')),
        'ẵ' => Some(('ă', '\u{0303}')),
        'Ễ' => Some(('Ê', '\u{0303}')),
        'ễ' => Some(('ê', '\u{0303}')),
        'Ỗ' => Some(('Ô', '\u{0303}')),
        'ỗ' => Some(('ô', '\u{0303}')),
        'Ỡ' => Some(('Ơ', '\u{0303}')),
        'ỡ' => Some(('ơ', '\u{0303}')),
        'Ữ' => Some(('Ư', '\u{0303}')),
        'ữ' => Some(('ư', '\u{0303}')),
        'Ā' => Some(('A', '\u{0304}')),
        'Ē' => Some(('E', '\u{0304}')),
        'Ī' => Some(('I', '\u{0304}')),
        'Ō' => Some(('O', '\u{0304}')),
        'Ū' => Some(('U', '\u{0304}')),
        'ā' => Some(('a', '\u{0304}')),
        'ē' => Some(('e', '\u{0304}')),
        'ī' => Some(('i', '\u{0304}')),
        'ō' => Some(('o', '\u{0304}')),
        'ū' => Some(('u', '\u{0304}')),
        'Ǖ' => Some(('Ü', '\u{0304}')),
        'ǖ' => Some(('ü', '\u{0304}')),
        'Ă' => Some(('A', '\u{0306}')),
        'Ĕ' => Some(('E', '\u{0306}')),
        'Ğ' => Some(('G', '\u{0306}')),
        'Ĭ' => Some(('I', '\u{0306}')),
        'Ŏ' => Some(('O', '\u{0306}')),
        'Ŭ' => Some(('U', '\u{0306}')),
        'ă' => Some(('a', '\u{0306}')),
        'ĕ' => Some(('e', '\u{0306}')),
        'ğ' => Some(('g', '\u{0306}')),
        'ĭ' => Some(('i', '\u{0306}')),
        'ŏ' => Some(('o', '\u{0306}')),
        'ŭ' => Some(('u', '\u{0306}')),
        'Ặ' => Some(('Ạ', '\u{0306}')),
        'ặ' => Some(('ạ', '\u{0306}')),
        'Й' => Some(('И', '\u{0306}')),
        'й' => Some(('и', '\u{0306}')),
        'Ў' => Some(('У', '\u{0306}')),
        'ў' => Some(('у', '\u{0306}')),
        'Ċ' => Some(('C', '\u{0307}')),
        'Ė' => Some(('E', '\u{0307}')),
        'Ġ' => Some(('G', '\u{0307}')),
        'İ' => Some(('I', '\u{0307}')),
        'Ż' => Some(('Z', '\u{0307}')),
        'ċ' => Some(('c', '\u{0307}')),
        'ė' => Some(('e', '\u{0307}')),
        'ġ' => Some(('g', '\u{0307}')),
        'ż' => Some(('z', '\u{0307}')),
        'Ä' => Some(('A', '\u{0308}')),
        'Ë' => Some(('E', '\u{0308}')),
        'Ï' => Some(('I', '\u{0308}')),
        'Ö' => Some(('O', '\u{0308}')),
        'Ü' => Some(('U', '\u{0308}')),
        'Ẅ' => Some(('W', '\u{0308}')),
        'Ÿ' => Some(('Y', '\u{0308}')),
        'ä' => Some(('a', '\u{0308}')),
        'ë' => Some(('e', '\u{0308}')),
        'ï' => Some(('i', '\u{0308}')),
        'ö' => Some(('o', '\u{0308}')),
        'ü' => Some(('u', '\u{0308}')),
        'ẅ' => Some(('w', '\u{0308}')),
        'ÿ' => Some(('y', '\u{0308}')),
        'Ё' => Some(('Е', '\u{0308}')),
        'ё' => Some(('е', '\u{0308}')),
        'Ї' => Some(('І', '\u{0308}')),
        'ї' => Some(('і', '\u{0308}')),
        'Ϊ' => Some(('Ι', '\u{0308}')),
        'Ϋ' => Some(('Υ', '\u{0308}')),
        'ϊ' => Some(('ι', '\u{0308}')),
        'ϋ' => Some(('υ', '\u{0308}')),
        'Ả' => Some(('A', '\u{0309}')),
        'Ẻ' => Some(('E', '\u{0309}')),
        'Ỉ' => Some(('I', '\u{0309}')),
        'Ỏ' => Some(('O', '\u{0309}')),
        'Ủ' => Some(('U', '\u{0309}')),
        'Ỷ' => Some(('Y', '\u{0309}')),
        'ả' => Some(('a', '\u{0309}')),
        'ẻ' => Some(('e', '\u{0309}')),
        'ỉ' => Some(('i', '\u{0309}')),
        'ỏ' => Some(('o', '\u{0309}')),
        'ủ' => Some(('u', '\u{0309}')),
        'ỷ' => Some(('y', '\u{0309}')),
        'Ẩ' => Some(('Â', '\u{0309}')),
        'ẩ' => Some(('â', '\u{0309}')),
        'Ẳ' => Some(('Ă', '\u{0309}')),
        'ẳ' => Some(('ă', '\u{0309}')),
        'Ể' => Some(('Ê', '\u{0309}')),
        'ể' => Some(('ê', '\u{0309}')),
        'Ổ' => Some(('Ô', '\u{0309}')),
        'ổ' => Some(('ô', '\u{0309}')),
        'Ở' => Some(('Ơ', '\u{0309}')),
        'ở' => Some(('ơ', '\u{0309}')),
        'Ử' => Some(('Ư', '\u{0309}')),
        'ử' => Some(('ư', '\u{0309}')),
        'Å' => Some(('A', '\u{030A}')),
        'Ů' => Some(('U', '\u{030A}')),
        'å' => Some(('a', '\u{030A}')),
        'ů' => Some(('u', '\u{030A}')),
        'Ő' => Some(('O', '\u{030B}')),
        'Ű' => Some(('U', '\u{030B}')),
        'ő' => Some(('o', '\u{030B}')),
        'ű' => Some(('u', '\u{030B}')),
        'Ǎ' => Some(('A', '\u{030C}')),
        'Č' => Some(('C', '\u{030C}')),
        'Ď' => Some(('D', '\u{030C}')),
        'Ě' => Some(('E', '\u{030C}')),
        'Ǐ' => Some(('I', '\u{030C}')),
        'Ľ' => Some(('L', '\u{030C}')),
        'Ň' => Some(('N', '\u{030C}')),
        'Ǒ' => Some(('O', '\u{030C}')),
        'Ř' => Some(('R', '\u{030C}')),
        'Š' => Some(('S', '\u{030C}')),
        'Ť' => Some(('T', '\u{030C}')),
        'Ǔ' => Some(('U', '\u{030C}')),
        'Ž' => Some(('Z', '\u{030C}')),
        'ǎ' => Some(('a', '\u{030C}')),
        'č' => Some(('c', '\u{030C}')),
        'ď' => Some(('d', '\u{030C}')),
        'ě' => Some(('e', '\u{030C}')),
        'ǐ' => Some(('i', '\u{030C}')),
        'ľ' => Some(('l', '\u{030C}')),
        'ň' => Some(('n', '\u{030C}')),
        'ǒ' => Some(('o', '\u{030C}')),
        'ř' => Some(('r', '\u{030C}')),
        'š' => Some(('s', '\u{030C}')),
        'ť' => Some(('t', '\u{030C}')),
        'ǔ' => Some(('u', '\u{030C}')),
        'ž' => Some(('z', '\u{030C}')),
        'Ǚ' => Some(('Ü', '\u{030C}')),
        'ǚ' => Some(('ü', '\u{030C}')),
        'Ơ' => Some(('O', '\u{031B}')),
        'ơ' => Some(('o', '\u{031B}')),
        'Ư' => Some(('U', '\u{031B}')),
        'ư' => Some(('u', '\u{031B}')),
        'Ạ' => Some(('A', '\u{0323}')),
        'Ẹ' => Some(('E', '\u{0323}')),
        'Ị' => Some(('I', '\u{0323}')),
        'Ọ' => Some(('O', '\u{0323}')),
        'Ụ' => Some(('U', '\u{0323}')),
        'Ỵ' => Some(('Y', '\u{0323}')),
        'ạ' => Some(('a', '\u{0323}')),
        'ẹ' => Some(('e', '\u{0323}')),
        'ị' => Some(('i', '\u{0323}')),
        'ọ' => Some(('o', '\u{0323}')),
        'ụ' => Some(('u', '\u{0323}')),
        'ỵ' => Some(('y', '\u{0323}')),
        'Ợ' => Some(('Ơ', '\u{0323}')),
        'ợ' => Some(('ơ', '\u{0323}')),
        'Ự' => Some(('Ư', '\u{0323}')),
        'ự' => Some(('ư', '\u{0323}')),
        'Ș' => Some(('S', '\u{0326}')),
        'Ț' => Some(('T', '\u{0326}')),
        'ș' => Some(('s', '\u{0326}')),
        'ț' => Some(('t', '\u{0326}')),
        'Ç' => Some(('C', '\u{0327}')),
        'Ģ' => Some(('G', '\u{0327}')),
        'Ķ' => Some(('K', '\u{0327}')),
        'Ļ' => Some(('L', '\u{0327}')),
        'Ņ' => Some(('N', '\u{0327}')),
        'Ŗ' => Some(('R', '\u{0327}')),
        'Ş' => Some(('S', '\u{0327}')),
        'Ţ' => Some(('T', '\u{0327}')),
        'ç' => Some(('c', '\u{0327}')),
        'ģ' => Some(('g', '\u{0327}')),
        'ķ' => Some(('k', '\u{0327}')),
        'ļ' => Some(('l', '\u{0327}')),
        'ņ' => Some(('n', '\u{0327}')),
        'ŗ' => Some(('r', '\u{0327}')),
        'ş' => Some(('s', '\u{0327}')),
        'ţ' => Some(('t', '\u{0327}')),
        'Ą' => Some(('A', '\u{0328}')),
        'Ę' => Some(('E', '\u{0328}')),
        'Į' => Some(('I', '\u{0328}')),
        'Ų' => Some(('U', '\u{0328}')),
        'ą' => Some(('a', '\u{0328}')),
        'ę' => Some(('e', '\u{0328}')),
        'į' => Some(('i', '\u{0328}')),
        'ų' => Some(('u', '\u{0328}')),
        'ゔ' => Some(('う', '\u{3099}')),
        'が' => Some(('か', '\u{3099}')),
        'ぎ' => Some(('き', '\u{3099}')),
        'ぐ' => Some(('く', '\u{3099}')),
        'げ' => Some(('け', '\u{3099}')),
        'ご' => Some(('こ', '\u{3099}')),
        'ざ' => Some(('さ', '\u{3099}')),
        'じ' => Some(('し', '\u{3099}')),
        'ず' => Some(('す', '\u{3099}')),
        'ぜ' => Some(('せ', '\u{3099}')),
        'ぞ' => Some(('そ', '\u{3099}')),
        'だ' => Some(('た', '\u{3099}')),
        'ぢ' => Some(('ち', '\u{3099}')),
        'づ' => Some(('つ', '\u{3099}')),
        'で' => Some(('て', '\u{3099}')),
        'ど' => Some(('と', '\u{3099}')),
        'ば' => Some(('は', '\u{3099}')),
        'び' => Some(('ひ', '\u{3099}')),
        'ぶ' => Some(('ふ', '\u{3099}')),
        'べ' => Some(('へ', '\u{3099}')),
        'ぼ' => Some(('ほ', '\u{3099}')),
        'ぱ' => Some(('は', '\u{309A}')),
        'ぴ' => Some(('ひ', '\u{309A}')),
        'ぷ' => Some(('ふ', '\u{309A}')),
        'ぺ' => Some(('へ', '\u{309A}')),
        'ぽ' => Some(('ほ', '\u{309A}')),
        'ヴ' => Some(('ウ', '\u{3099}')),
        'ガ' => Some(('カ', '\u{3099}')),
        'ギ' => Some(('キ', '\u{3099}')),
        'グ' => Some(('ク', '\u{3099}')),
        'ゲ' => Some(('ケ', '\u{3099}')),
        'ゴ' => Some(('コ', '\u{3099}')),
        'ザ' => Some(('サ', '\u{3099}')),
        'ジ' => Some(('シ', '\u{3099}')),
        'ズ' => Some(('ス', '\u{3099}')),
        'ゼ' => Some(('セ', '\u{3099}')),
        'ゾ' => Some(('ソ', '\u{3099}')),
        'ダ' => Some(('タ', '\u{3099}')),
        'ヂ' => Some(('チ', '\u{3099}')),
        'ヅ' => Some(('ツ', '\u{3099}')),
        'デ' => Some(('テ', '\u{3099}')),
        'ド' => Some(('ト', '\u{3099}')),
        'バ' => Some(('ハ', '\u{3099}')),
        'ビ' => Some(('ヒ', '\u{3099}')),
        'ブ' => Some(('フ', '\u{3099}')),
        'ベ' => Some(('ヘ', '\u{3099}')),
        'ボ' => Some(('ホ', '\u{3099}')),
        'パ' => Some(('ハ', '\u{309A}')),
        'ピ' => Some(('ヒ', '\u{309A}')),
        'プ' => Some(('フ', '\u{309A}')),
        'ペ' => Some(('ヘ', '\u{309A}')),
        'ポ' => Some(('ホ', '\u{309A}')),
        'Ѝ' => Some(('И', '\u{0300}')),
        'ѝ' => Some(('и', '\u{0300}')),
        'Ѐ' => Some(('Е', '\u{0300}')),
        'ѐ' => Some(('е', '\u{0300}')),
        'Ӂ' => Some(('Ж', '\u{0306}')),
        'ӂ' => Some(('ж', '\u{0306}')),
        'Ӑ' => Some(('А', '\u{0306}')),
        'ӑ' => Some(('а', '\u{0306}')),
        'Ӗ' => Some(('Е', '\u{0306}')),
        'ӗ' => Some(('е', '\u{0306}')),
        'Ӓ' => Some(('А', '\u{0308}')),
        'ӓ' => Some(('а', '\u{0308}')),
        'Ӧ' => Some(('О', '\u{0308}')),
        'ӧ' => Some(('о', '\u{0308}')),
        'Ӱ' => Some(('У', '\u{0308}')),
        'ӱ' => Some(('у', '\u{0308}')),
        'Ӵ' => Some(('Ч', '\u{0308}')),
        'ӵ' => Some(('ч', '\u{0308}')),
        'Ӭ' => Some(('Э', '\u{0308}')),
        'ӭ' => Some(('э', '\u{0308}')),
        'Ӹ' => Some(('Ы', '\u{0308}')),
        'ӹ' => Some(('ы', '\u{0308}')),
        'Ӣ' => Some(('И', '\u{0304}')),
        'ӣ' => Some(('и', '\u{0304}')),
        'Ӯ' => Some(('У', '\u{0304}')),
        'ӯ' => Some(('у', '\u{0304}')),
        'آ' => Some(('ا', '\u{0653}')),
        'أ' => Some(('ا', '\u{0654}')),
        'إ' => Some(('ا', '\u{0655}')),
        'ؤ' => Some(('و', '\u{0654}')),
        'ئ' => Some(('ي', '\u{0654}')),
        'ۀ' => Some(('ه', '\u{0654}')),
        'ۓ' => Some(('ے', '\u{0654}')),
        'ۂ' => Some(('ە', '\u{0654}')),
        '\u{FB2A}' => Some(('ש', '\u{05C1}')),
        '\u{FB2B}' => Some(('ש', '\u{05C2}')),
        '\u{1F71}' => Some(('α', '\u{0301}')),
        '\u{1F73}' => Some(('ε', '\u{0301}')),
        '\u{1F75}' => Some(('η', '\u{0301}')),
        '\u{1F77}' => Some(('ι', '\u{0301}')),
        '\u{1F79}' => Some(('ο', '\u{0301}')),
        '\u{1F7B}' => Some(('υ', '\u{0301}')),
        '\u{1F7D}' => Some(('ω', '\u{0301}')),
        _ => None,
    }
}

/// Decodes a single `spotify:local:` URI component for display.
///
/// Exact parity with upstream `session_reads::normalize_local_track_labels`:
/// - Replaces `+` with space **before** percent-decoding, so `%2B` stays `+`.
/// - Decodes percent-encoded UTF-8 sequences **once** (`%252B` -> `%2B`).
/// - Preserves literal/partial `%` sequences (`100% Pure` -> `100% Pure`).
/// - Preserves invalid UTF-8 percent sequences verbatim (`%FF+Name` -> `%FF+Name`).
/// - Normalizes valid decoded UTF-8 to NFC so NFD macOS/USB strings display cleanly.
pub fn display_local_field(raw: &str) -> String {
    if !raw.contains(['+', '%']) {
        return normalize_nfc(raw);
    }
    let spaced = raw.replace('+', " ");
    match percent_encoding::percent_decode_str(&spaced).decode_utf8() {
        Ok(decoded) => normalize_nfc(&decoded),
        Err(_) => raw.to_owned(),
    }
}

/// Parsed components of a `spotify:local:<artist>:<album>:<title>:<duration>` URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTrackUri {
    pub artist: String,
    pub album: String,
    pub title: String,
    pub duration_secs: u32,
}

/// Parses a `spotify:local:<artist>:<album>:<title>:<duration>` URI into its
/// decoded, NFC-normalized components.
pub fn parse_local_uri(uri: &str) -> Option<LocalTrackUri> {
    if !uri.starts_with(LOCAL_URI_PREFIX) {
        return None;
    }
    if let Ok(SpotifyUri::Local {
        artist,
        album_title,
        track_title,
        duration,
    }) = SpotifyUri::from_uri(uri)
    {
        return Some(LocalTrackUri {
            artist: display_local_field(&artist),
            album: display_local_field(&album_title),
            title: display_local_field(&track_title),
            duration_secs: duration.as_secs().min(u64::from(u32::MAX)) as u32,
        });
    }
    let rest = uri.strip_prefix(LOCAL_URI_PREFIX)?;
    let mut parts = rest.splitn(4, ':');
    let artist = parts.next()?;
    let album = parts.next()?;
    let title = parts.next()?;
    let duration_str = parts.next()?;
    if duration_str.contains(':') {
        return None;
    }
    let duration_secs = duration_str.parse::<u32>().ok()?;
    Some(LocalTrackUri {
        artist: display_local_field(artist),
        album: display_local_field(album),
        title: display_local_field(title),
        duration_secs,
    })
}

/// Percent-encodes one field of a `spotify:local:` URI (spaces as `+`,
/// non-unreserved bytes as uppercase `%XX`, NFC-normalized first).
fn encode_local_component(text: &str) -> String {
    let nfc = normalize_nfc(text);
    let mut out = String::with_capacity(nfc.len());
    for byte in nfc.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            other => {
                use std::fmt::Write;
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
    out
}

/// Formats a canonical `spotify:local:<artist>:<album>:<title>:<duration>` URI.
pub fn format_local_uri(artist: &str, album: &str, title: &str, duration_secs: u32) -> String {
    format!(
        "{LOCAL_URI_PREFIX}{}:{}:{}:{duration_secs}",
        encode_local_component(artist),
        encode_local_component(album),
        encode_local_component(title),
    )
}

/// A `spotify:local:` URI as the player keys it, parsed and written back
/// identically to upstream `src/app.rs::local_file_key` via `librespot_core::SpotifyUri`;
/// empty for any other URI.
pub fn local_file_key(uri: &str) -> String {
    if !uri.starts_with(LOCAL_URI_PREFIX) {
        return String::new();
    }
    SpotifyUri::from_uri(uri)
        .map(|parsed| parsed.to_uri())
        .unwrap_or_default()
}

/// Normalizes a metadata field for case-insensitive, NFC-normalized matching.
fn canonical_match_text(text: &str) -> String {
    let nfc = normalize_nfc(text);
    let mut collapsed = String::with_capacity(nfc.len());
    for word in nfc.split_whitespace() {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(&word.to_lowercase());
    }
    collapsed
}

/// Cached local track representation compatible with `crate::account_cache::Cache`.
///
/// Preserves spaces, accents, diacritics, Cyrillic/CJK scripts, em-dashes, and
/// emojis verbatim across JSON save/reload cycles with zero `+` or `%20` leaks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedLocalTrack {
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub is_local: bool,
}

impl CachedLocalTrack {
    /// Builds a `CachedLocalTrack` from a `spotify:local:` URI with decoded
    /// display labels while preserving the original `uri` verbatim.
    pub fn from_uri(uri: &str) -> Option<Self> {
        let parsed = parse_local_uri(uri)?;
        Some(Self {
            uri: uri.to_owned(),
            title: parsed.title,
            artist: parsed.artist,
            album: parsed.album,
            duration_ms: parsed.duration_secs.saturating_mul(1000),
            is_local: true,
        })
    }

    /// Repairs URI-derived labels (including older cached snapshots that stored
    /// raw `+`/`%XX` fields), matching upstream `session_reads::normalize_local_track_labels`
    /// and normalizing decoded UTF-8 to Unicode NFC.
    pub fn normalize_labels(&mut self) {
        normalize_local_track_labels(
            &self.uri,
            &mut self.title,
            &mut self.artist,
            &mut self.album,
        );
    }
}

/// Returns `true` if `uri` is a `spotify:local:` track URI.
pub fn is_local_uri(uri: &str) -> bool {
    uri.starts_with(LOCAL_URI_PREFIX)
}

/// Repairs URI-derived labels (`title`, `artist`, `album`) for a
/// `spotify:local:` track, decoding `+`/`%XX` UTF-8 and normalizing to NFC.
pub fn normalize_local_track_labels(
    uri: &str,
    title: &mut String,
    artist: &mut String,
    album: &mut String,
) {
    if !uri.starts_with(LOCAL_URI_PREFIX) {
        return;
    }
    let Ok(SpotifyUri::Local {
        artist: uri_artist,
        album_title,
        track_title,
        ..
    }) = SpotifyUri::from_uri(uri)
    else {
        return;
    };
    let decode = |name: &mut String, encoded: &str| {
        if name != encoded || !encoded.contains(['+', '%']) {
            return;
        }
        // Replace spaces before unescaping, so %2B stays a literal plus.
        let spaced = encoded.replace('+', " ");
        if let Ok(decoded) = percent_encoding::percent_decode_str(&spaced).decode_utf8() {
            *name = normalize_nfc(&decoded);
        }
    };
    decode(title, &track_title);
    decode(artist, &uri_artist);
    decode(album, &album_title);
}

// ============================================================================
// 4. TV / USB Safe Local Files Folder Scanner
// ============================================================================

/// A playable local audio file discovered in the user's configured folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedLocalTrack {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_secs: u32,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: usize,
    pub canonical_uri: String,
}

/// Index of playable audio files scanned from a local folder (TV storage or USB drive).
#[derive(Clone, Debug, Default)]
pub struct LocalFileIndex {
    tracks: Vec<ScannedLocalTrack>,
    by_exact_key: HashMap<String, usize>,
}

impl LocalFileIndex {
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn tracks(&self) -> &[ScannedLocalTrack] {
        &self.tracks
    }

    /// Matches a `spotify:local:` URI against the scanned folder index.
    ///
    /// Lookup order:
    /// 1. Exact `librespot` key match (`local_file_key(uri)`).
    /// 2. NFC-normalized, case-insensitive artist/album/title match with `±2s`
    ///    duration tolerance (matching upstream).
    /// 3. Fallback when album (or artist) is missing in either the URI or a
    ///    filename-derived track: matches normalized title (+ artist when both
    ///    present) within `±2s` duration tolerance.
    pub fn match_uri(&self, uri: &str) -> Option<&ScannedLocalTrack> {
        let key = local_file_key(uri);
        if !key.is_empty()
            && let Some(&idx) = self.by_exact_key.get(&key)
        {
            return self.tracks.get(idx);
        }

        let parsed = parse_local_uri(uri)?;
        let want_title = canonical_match_text(&parsed.title);
        let want_artist = canonical_match_text(&parsed.artist);
        let want_album = canonical_match_text(&parsed.album);

        let duration_ok = |track_secs: u32| -> bool {
            parsed.duration_secs == 0
                || track_secs.abs_diff(parsed.duration_secs) <= DURATION_MATCH_TOLERANCE_SECS
        };

        // Pass 1: exact normalized artist + album + title within duration tolerance.
        if let Some(track) = self.tracks.iter().find(|t| {
            canonical_match_text(&t.title) == want_title
                && canonical_match_text(&t.artist) == want_artist
                && canonical_match_text(&t.album) == want_album
                && duration_ok(t.duration_secs)
        }) {
            return Some(track);
        }

        // Pass 2: tolerate missing album or artist on filename-only tracks.
        self.tracks.iter().find(|t| {
            let t_title = canonical_match_text(&t.title);
            let t_artist = canonical_match_text(&t.artist);
            let t_album = canonical_match_text(&t.album);
            let artist_matches =
                want_artist.is_empty() || t_artist.is_empty() || t_artist == want_artist;
            let album_matches =
                want_album.is_empty() || t_album.is_empty() || t_album == want_album;
            !want_title.is_empty()
                && t_title == want_title
                && artist_matches
                && album_matches
                && duration_ok(t.duration_secs)
        })
    }

    /// Matches a local track using explicit metadata fields (fallback when the
    /// caller already decoded labels or has no canonical `spotify:local:` URI).
    pub fn match_track(
        &self,
        uri: &str,
        artist: &str,
        album: &str,
        title: &str,
        duration_ms: u32,
    ) -> Option<&ScannedLocalTrack> {
        if let Some(found) = self.match_uri(uri) {
            return Some(found);
        }
        let duration_secs = (u64::from(duration_ms).saturating_add(500) / 1000) as u32;
        let synthetic = format_local_uri(artist, album, title, duration_secs);
        self.match_uri(&synthetic)
    }

    /// Returns the `spotifast-local-art:` URL for a matched local track.
    pub fn art_url_for_uri(&self, uri: &str) -> Option<String> {
        self.match_uri(uri)
            .map(|track| crate::local_tags::art_url(&track.path))
    }

    /// Reads embedded or `.lrc` sidecar lyrics for a matched local track.
    pub fn lyrics_for_uri(&self, uri: &str) -> Option<crate::lyrics::Lyrics> {
        self.match_uri(uri)
            .and_then(|track| crate::local_tags::lyrics(&track.path))
    }
}

/// Returns the `spotifast-local-art:` URL for `path`.
pub fn local_art_url(path: &Path) -> String {
    crate::local_tags::art_url(path)
}

/// Extracts the filesystem path from a `spotifast-local-art:` URL.
pub fn local_art_path(url: &str) -> Option<PathBuf> {
    crate::local_tags::art_path(url)
}

/// Reads embedded cover art bytes from either a `spotifast-local-art:` URL or a
/// local audio file path.
pub fn read_local_art_bytes(url_or_path: &str) -> Option<Vec<u8>> {
    let path = local_art_path(url_or_path).unwrap_or_else(|| PathBuf::from(url_or_path));
    crate::local_tags::picture(&path)
}

/// Reads `.lrc` sidecar or embedded lyrics for the local audio file at `path`.
pub fn read_local_lyrics(path: &Path) -> Option<crate::lyrics::Lyrics> {
    crate::local_tags::lyrics(path)
}

/// Scans multiple local folders (e.g. TV internal music + USB mount points) into
/// a single bounded `LocalFileIndex`.
pub fn scan_local_folders<P: AsRef<Path>>(roots: &[P]) -> LocalFileIndex {
    let mut index = LocalFileIndex::default();
    let mut visited_dirs = HashSet::new();
    for root in roots {
        if index.len() >= MAX_INDEXED_FILES {
            break;
        }
        let root_path = root.as_ref();
        let Ok(canonical_root) = std::fs::canonicalize(root_path) else {
            continue;
        };
        if !canonical_root.is_dir() || !visited_dirs.insert(canonical_root) {
            continue;
        }
        scan_dir_recursive(root_path, 0, &mut visited_dirs, &mut index);
    }
    index
}

/// Returns `true` if `path` has a supported, decodable audio file extension.
pub fn is_supported_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            SUPPORTED_AUDIO_EXTENSIONS
                .iter()
                .any(|&supported| ext.eq_ignore_ascii_case(supported))
        })
}

/// Parses `(artist, title)` from an audio filename stem when embedded tags are
/// absent. Recognizes `"Artist - Title"`, `"Artist — Title"`, and `"Artist – Title"`.
pub fn parse_filename_metadata(path: &Path) -> (String, String) {
    let raw_stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    let stem = normalize_nfc(raw_stem.trim());
    for sep in [" - ", " — ", " – "] {
        if let Some((artist, title)) = stem.split_once(sep) {
            let a = artist.trim();
            let t = title.trim();
            if !a.is_empty() && !t.is_empty() {
                return (a.to_owned(), t.to_owned());
            }
        }
    }
    (String::new(), stem)
}

/// Scans `root` recursively for playable local audio files, safe for TV/USB mounts.
///
/// - Enforces `MAX_SCAN_DEPTH` (16 levels).
/// - Tracks canonicalized visited directory paths to break infinite symlink loops.
/// - Rejects 0-byte, corrupted, unreadable, or unsupported files.
pub fn scan_local_folder(root: &Path) -> LocalFileIndex {
    let mut index = LocalFileIndex::default();
    let Ok(canonical_root) = std::fs::canonicalize(root) else {
        return index;
    };
    if !canonical_root.is_dir() {
        return index;
    }

    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(canonical_root);
    scan_dir_recursive(root, 0, &mut visited_dirs, &mut index);
    index
}

fn scan_dir_recursive(
    dir: &Path,
    depth: usize,
    visited_dirs: &mut HashSet<PathBuf>,
    index: &mut LocalFileIndex,
) {
    if depth > MAX_SCAN_DEPTH || index.len() >= MAX_INDEXED_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    paths.sort();

    for path in paths {
        if index.len() >= MAX_INDEXED_FILES {
            break;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if depth >= MAX_SCAN_DEPTH {
                continue;
            }
            if let Ok(canon) = std::fs::canonicalize(&path)
                && visited_dirs.insert(canon)
            {
                scan_dir_recursive(&path, depth + 1, visited_dirs, index);
            }
        } else if meta.is_file()
            && is_supported_audio_path(&path)
            && let Some(track) = index_audio_file(&path)
        {
            let idx = index.tracks.len();
            let key = local_file_key(&track.canonical_uri);
            if !key.is_empty() {
                index.by_exact_key.entry(key).or_insert(idx);
            }
            index.tracks.push(track);
        }
    }
}

fn index_audio_file(path: &Path) -> Option<ScannedLocalTrack> {
    // Reject 0-byte, corrupted, unreadable, or unsupported files.
    let meta = probe_audio_metadata(path)?;
    let (fallback_artist, fallback_title) = parse_filename_metadata(path);

    let title = meta
        .title
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_title);
    let artist = meta
        .artist
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(fallback_artist);
    let album = meta.album.unwrap_or_default();

    if title.is_empty() {
        return None;
    }

    let duration_secs =
        (meta.duration_ms.saturating_add(500) / 1000).min(u64::from(u32::MAX)) as u32;
    let canonical_uri = format_local_uri(&artist, &album, &title, duration_secs);
    Some(ScannedLocalTrack {
        path: path.to_path_buf(),
        title,
        artist,
        album,
        duration_secs,
        duration_ms: meta.duration_ms,
        sample_rate: meta.sample_rate,
        channels: meta.channels,
        canonical_uri,
    })
}

fn probe_audio_metadata(path: &Path) -> Option<AudioMetadata> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("wav"))
        || has_riff_wave_magic(path)
    {
        return WavBackend::open(path).ok().map(|(_, meta)| meta);
    }
    SymphoniaBackend::open(path).ok().map(|(_, meta)| meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_stereo(freq_hz: f64, sample_rate: u32, frames: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = (0.5 * (2.0 * PI * freq_hz * i as f64 / f64::from(sample_rate)).sin()) as f32;
            out.push(s);
            out.push(s);
        }
        out
    }

    #[test]
    fn universal_resampler_selects_optimal_backend_by_upsample_factor() {
        let pass = UniversalResampler::new(48_000, 48_000, 2).unwrap();
        assert!(pass.is_passthrough());

        for rate in [
            8_000, 11_025, 16_000, 22_050, 24_000, 32_000, 44_100, 88_200, 96_000,
        ] {
            let r = UniversalResampler::new(rate, TV_TARGET_SAMPLE_RATE, 2).unwrap();
            assert!(
                r.uses_polyphase(),
                "expected polyphase for {rate} -> 48000 (up={})",
                polyphase_upsample_factor(rate, TV_TARGET_SAMPLE_RATE)
            );
        }

        // High-ratio downsampling (>2x) and prime/non-standard rates use bounded-memory
        // continuous Kaiser-windowed sinc LUT with scaled taps for strong alias rejection.
        for rate in [176_400, 192_000, 384_000, 44_056, 44_101, 47_999, 384_001] {
            let r = UniversalResampler::new(rate, TV_TARGET_SAMPLE_RATE, 2).unwrap();
            assert!(
                r.uses_continuous(),
                "expected continuous sinc for {rate} -> 48000 (up={})",
                polyphase_upsample_factor(rate, TV_TARGET_SAMPLE_RATE)
            );
        }
    }

    #[test]
    fn continuous_lut_resampler_is_chunk_invariant_and_anti_aliased() {
        let input = sine_stereo(1000.0, 44_056, 12_000);
        let mut whole_r = UniversalResampler::new(44_056, 48_000, 2).unwrap();
        assert!(whole_r.uses_continuous());
        let mut whole = whole_r.process(&input);
        whole_r.flush(&mut whole);

        let mut chunked_r = UniversalResampler::new(44_056, 48_000, 2).unwrap();
        let mut chunked = Vec::new();
        let mut offset = 0;
        for size in [2, 14, 128, 1024, 6, 510, 4096].iter().cycle() {
            if offset >= input.len() {
                break;
            }
            let end = (offset + size).min(input.len());
            chunked_r.process_into(&input[offset..end], &mut chunked);
            offset = end;
        }
        chunked_r.flush(&mut chunked);

        assert_eq!(chunked, whole);
        assert!(chunked.iter().all(|s| s.is_finite() && s.abs() <= 1.0));

        // High-ratio prime downsampling (384,001 Hz -> 48,000 Hz): 100 kHz alias tone must be attenuated.
        let alias_in = sine_stereo(100_000.0, 384_001, 8_000);
        let mut down_r = UniversalResampler::new(384_001, 48_000, 2).unwrap();
        assert!(down_r.uses_continuous());
        let mut down_out = down_r.process(&alias_in);
        down_r.flush(&mut down_out);
        let peak_mid = down_out[200..down_out.len().saturating_sub(200)]
            .iter()
            .map(|s| s.abs())
            .fold(0.0f32, f32::max);
        assert!(
            peak_mid < 0.01,
            "100 kHz tone leaked through 384001->48000 downsampler (peak={peak_mid})"
        );
    }

    #[test]
    fn channel_normalization_handles_mono_stereo_and_surround_without_clipping() {
        let mut out = Vec::new();
        normalize_to_stereo(&[0.5, -0.25], 1, &mut out);
        assert_eq!(out, vec![0.5, 0.5, -0.25, -0.25]);

        out.clear();
        normalize_to_stereo(&[1.0, 1.0, 1.0, 1.0, 1.0, 1.0], 6, &mut out);
        assert_eq!(out.len(), 2);
        assert!(out[0] > 0.99 && out[0] <= 1.0);
        assert!(out[1] > 0.99 && out[1] <= 1.0);

        out.clear();
        normalize_to_stereo(&[f32::NAN, f32::INFINITY], 2, &mut out);
        assert_eq!(out, vec![0.0, 0.0]);
    }

    #[test]
    fn display_local_field_matches_upstream_decoding_rules() {
        for (encoded, expected) in [
            ("A+B", "A B"),
            ("A%20B", "A B"),
            ("C%2B%2B", "C++"),
            ("100%25+Pure", "100% Pure"),
            ("100%25+Pure+%2B+Live", "100% Pure + Live"),
            ("%252B", "%2B"),
            ("%FF+Name", "%FF+Name"),
            ("%C3%28", "%C3%28"),
            ("Caf%C3%A9", "Café"),
            ("Bj%C3%B6rk", "Björk"),
            ("Chopin%20%E2%80%94%20Nocturne", "Chopin — Nocturne"),
            ("R%C3%A9sum%C3%A9", "Résumé"),
            ("%D0%9A%D0%B8%D0%BD%D0%BE", "Кино"),
            ("%E6%97%A5%E6%9C%AC%E8%AA%9E", "日本語"),
            ("Already decoded", "Already decoded"),
            ("", ""),
        ] {
            assert_eq!(display_local_field(encoded), expected, "input={encoded}");
        }
    }

    #[test]
    fn local_file_key_matches_upstream_librespot_exact_parity() {
        // Exact parity with upstream src/app.rs::local_file_key (librespot SpotifyUri):
        // preserves raw component spelling (+ vs %20) as librespot does.
        assert_eq!(
            local_file_key("spotify:local:The+Artist:An+Album:A+Song:215"),
            "spotify:local:The+Artist:An+Album:A+Song:215"
        );
        assert_ne!(
            local_file_key("spotify:local:The+Artist:An+Album:A+Song:215"),
            local_file_key("spotify:local:The%20Artist:An%20Album:A%20Song:215")
        );
        // Invalid UTF-8 percent sequence is NOT double-encoded.
        let raw_invalid = "spotify:local:%FF+Name:Album:Song:180";
        let expected_librespot = SpotifyUri::from_uri(raw_invalid)
            .map(|u| u.to_uri())
            .unwrap_or_default();
        assert_eq!(local_file_key(raw_invalid), expected_librespot);
        assert_eq!(local_file_key("spotify:track:abc"), "");
    }

    #[test]
    fn cached_local_track_normalizes_once_and_preserves_custom_labels() {
        let uri = "spotify:local:Tan+Bi%C3%B3nica:Boquitas+Pintadas:Tel%C3%A9fonos:180";
        let mut stale = CachedLocalTrack {
            uri: uri.into(),
            title: "Tel%C3%A9fonos".into(),
            artist: "Tan+Bi%C3%B3nica".into(),
            album: "Boquitas+Pintadas".into(),
            duration_ms: 180_000,
            is_local: true,
        };
        stale.normalize_labels();
        assert_eq!(stale.title, "Teléfonos");
        assert_eq!(stale.artist, "Tan Biónica");
        assert_eq!(stale.album, "Boquitas Pintadas");
        assert_eq!(stale.uri, uri);

        // Idempotent across repeated JSON round-trips.
        let json = serde_json::to_string(&stale).unwrap();
        let mut restored: CachedLocalTrack = serde_json::from_str(&json).unwrap();
        restored.normalize_labels();
        assert_eq!(restored, stale);

        // Custom / non-matching fields must remain completely untouched (even if NFD or containing +/%).
        let mut custom = CachedLocalTrack {
            uri: "spotify:local:A+B:C%2BD:%252B:180".into(),
            title: "Custom %2B+title".into(),
            artist: "Cafe\u{0301}+Custom".into(),
            album: "Custom%25album".into(),
            duration_ms: 180_000,
            is_local: true,
        };
        let snapshot = custom.clone();
        custom.normalize_labels();
        assert_eq!(custom, snapshot);
    }

    #[test]
    fn normalize_nfc_handles_ccc_reordering_vietnamese_greek_hangul_and_kana() {
        // Vietnamese multi-mark sequences in BOTH mark orders (CCC reordering!).
        assert_eq!(normalize_nfc("e\u{0302}\u{0323}"), "ệ");
        assert_eq!(normalize_nfc("e\u{0323}\u{0302}"), "ệ");
        assert_eq!(normalize_nfc("a\u{0302}\u{0301}"), "ấ");
        assert_eq!(normalize_nfc("u\u{031B}\u{0303}"), "ữ");
        assert_eq!(
            normalize_nfc("Tie\u{0302}\u{0301}ng Vie\u{0323}\u{0302}t"),
            "Tiếng Việt"
        );

        // Pinyin multi-mark (u + diaeresis + caron).
        assert_eq!(normalize_nfc("u\u{0308}\u{030C}"), "ǚ");

        // Greek monotonic & diaeresis+tonos.
        assert_eq!(
            normalize_nfc("Ελλα\u{0301}δα & Αθη\u{0301}να & Μαι\u{0308}\u{0301}ου"),
            "Ελλάδα & Αθήνα & Μαΐου"
        );

        // Korean Hangul Jamo algorithmic NFC composition ("한글" = ㅎ+ㅏ+ㄴ + ㄱ+ㅡ+ㄹ).
        assert_eq!(
            normalize_nfc("\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}"),
            "한글"
        );
        // Precomposed LV ("하") + trailing Jamo T ("ㄴ") -> "한".
        assert_eq!(normalize_nfc("하\u{11AB}"), "한");

        // Missing Japanese & Latin pairs.
        assert_eq!(normalize_nfc("う\u{3099}ウ\u{3099}"), "ゔヴ");
        assert_eq!(
            normalize_nfc(
                "W\u{0300}W\u{0301}W\u{0308}Y\u{0300}A\u{030C}I\u{030C}O\u{030C}U\u{030C}"
            ),
            "ẀẂẄỲǍǏǑǓ"
        );
    }

    #[test]
    fn supported_extensions_match_decodable_webos_formats_only() {
        for ok in ["a.mp3", "b.flac", "c.ogg", "d.oga", "e.wav", "F.WAV"] {
            assert!(
                is_supported_audio_path(Path::new(ok)),
                "should support {ok}"
            );
        }
        for unsupported in ["x.m4a", "y.aac", "z.opus", "readme.txt"] {
            assert!(
                !is_supported_audio_path(Path::new(unsupported)),
                "must NOT claim support for undecodable {unsupported}"
            );
        }
    }
}
