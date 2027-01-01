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

use std::collections::HashSet;
use std::f32::consts::FRAC_1_SQRT_2;
use std::f64::consts::PI;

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
const POLYPHASE_HALF: usize = crate::resample::HALF_TAPS;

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

mod decoder;
mod nfc;
mod nfc_tables;
mod resampler;
mod scanner;
mod uri;

#[cfg(test)]
mod tests;

pub use decoder::*;
pub use nfc::normalize_nfc;
pub use resampler::*;
pub use scanner::*;
pub use uri::*;
