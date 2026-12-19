//! Persistent background ambient audio layer (dual-track mixer) for LG webOS 3.5.
//!
//! Allows saving up to 10 real Spotify tracks (e.g., rain on a tent, rain on a car
//! roof, thunderstorm, fireplace) to persistent app storage in compact 44.1 kHz
//! stereo IMA ADPCM (`.amb`, ~2.65 MB/min, O(1) block seek) and looping them
//! seamlessly with a 3.5-second equal-power loop crossfade directly into the
//! lock-free SDL2 real-time audio callback alongside the main Spotify playlist.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::audio;
use super::paths;

/// Magic header for `.amb` stereo IMA ADPCM ambient files.
pub const AMBIENT_MAGIC: [u8; 4] = *b"SPFA";
pub const AMBIENT_VERSION: u32 = 1;
pub const AMBIENT_SOURCE_RATE: u32 = 44_100;
pub const AMBIENT_CHANNELS: u16 = 2;
pub const AMBIENT_BLOCK_FRAMES: usize = 1024;
/// Each stereo IMA ADPCM block: 4B L-state + 4B R-state + `AMBIENT_BLOCK_FRAMES` packed nibbles.
pub const AMBIENT_BLOCK_BYTES: usize = 8 + AMBIENT_BLOCK_FRAMES;
/// Fixed binary header size in bytes.
pub const AMBIENT_HEADER_BYTES: usize = 32;
/// Maximum captured duration per saved ambient track (3 minutes ≈ 7.9 MB in IMA ADPCM).
pub const MAX_AMBIENT_SECS: u32 = 180;
pub const MAX_AMBIENT_FRAMES: usize = (AMBIENT_SOURCE_RATE as usize) * (MAX_AMBIENT_SECS as usize);
/// Maximum number of saved ambient tracks in persistent storage.
pub const MAX_SAVED_AMBIENT_TRACKS: usize = 10;
/// Default equal-power loop crossfade length (3.5 seconds at 44.1 kHz).
pub const DEFAULT_LOOP_XFADE_FRAMES: usize = 44_100 * 3 + 22_050;
/// Default ambient volume percentage (comfortable rain level under music).
pub const DEFAULT_AMBIENT_VOLUME_PCT: u8 = 45;

// Standard IMA ADPCM tables (89 step sizes, 16 index adjustments).
const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

const IMA_INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

#[derive(Clone, Copy, Debug, Default)]
struct ImaState {
    predictor: i32,
    index: usize,
}

impl ImaState {
    #[inline]
    fn encode_sample(&mut self, sample: i16) -> u8 {
        let step = IMA_STEP_TABLE[self.index];
        let mut diff = i32::from(sample) - self.predictor;
        let mut nibble: u8 = 0;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }
        let mut vpdiff = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            vpdiff += step;
        }
        if diff >= (step >> 1) {
            nibble |= 2;
            diff -= step >> 1;
            vpdiff += step >> 1;
        }
        if diff >= (step >> 2) {
            nibble |= 1;
            vpdiff += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor -= vpdiff;
        } else {
            self.predictor += vpdiff;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.index =
            (self.index as i32 + i32::from(IMA_INDEX_TABLE[nibble as usize])).clamp(0, 88) as usize;
        nibble
    }

    #[inline]
    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = IMA_STEP_TABLE[self.index];
        let mut vpdiff = step >> 3;
        if (nibble & 4) != 0 {
            vpdiff += step;
        }
        if (nibble & 2) != 0 {
            vpdiff += step >> 1;
        }
        if (nibble & 1) != 0 {
            vpdiff += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor -= vpdiff;
        } else {
            self.predictor += vpdiff;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.index = (self.index as i32 + i32::from(IMA_INDEX_TABLE[(nibble & 0x0f) as usize]))
            .clamp(0, 88) as usize;
        self.predictor as i16
    }
}

/// Encodes `AMBIENT_BLOCK_FRAMES` interleaved stereo `i16` frames (`2 * AMBIENT_BLOCK_FRAMES`
/// samples) into a self-contained `AMBIENT_BLOCK_BYTES` IMA ADPCM block.
pub fn encode_stereo_ima_block(
    interleaved_pcm: &[i16],
    state_l: &mut i32,
    index_l: &mut usize,
    state_r: &mut i32,
    index_r: &mut usize,
    out_block: &mut [u8; AMBIENT_BLOCK_BYTES],
) {
    let mut sl = ImaState {
        predictor: *state_l,
        index: (*index_l).min(88),
    };
    let mut sr = ImaState {
        predictor: *state_r,
        index: (*index_r).min(88),
    };
    // Write block start state so any block can be decoded independently in O(1).
    let pl = sl.predictor.clamp(-32768, 32767) as i16;
    let pr = sr.predictor.clamp(-32768, 32767) as i16;
    out_block[0..2].copy_from_slice(&pl.to_le_bytes());
    out_block[2] = sl.index as u8;
    out_block[3] = 0;
    out_block[4..6].copy_from_slice(&pr.to_le_bytes());
    out_block[6] = sr.index as u8;
    out_block[7] = 0;

    let frames = (interleaved_pcm.len() / 2).min(AMBIENT_BLOCK_FRAMES);
    for f in 0..AMBIENT_BLOCK_FRAMES {
        let (l, r) = if f < frames {
            (interleaved_pcm[f * 2], interleaved_pcm[f * 2 + 1])
        } else {
            (0, 0)
        };
        let nl = sl.encode_sample(l);
        let nr = sr.encode_sample(r);
        out_block[8 + f] = (nl & 0x0f) | ((nr & 0x0f) << 4);
    }
    *state_l = sl.predictor;
    *index_l = sl.index;
    *state_r = sr.predictor;
    *index_r = sr.index;
}

/// Decodes one self-contained `AMBIENT_BLOCK_BYTES` stereo IMA ADPCM block into
/// `2 * AMBIENT_BLOCK_FRAMES` interleaved stereo `i16` samples.
pub fn decode_stereo_ima_block(
    in_block: &[u8; AMBIENT_BLOCK_BYTES],
    out_pcm: &mut [i16; AMBIENT_BLOCK_FRAMES * 2],
) {
    let mut sl = ImaState {
        predictor: i32::from(i16::from_le_bytes([in_block[0], in_block[1]])),
        index: usize::from(in_block[2]).min(88),
    };
    let mut sr = ImaState {
        predictor: i32::from(i16::from_le_bytes([in_block[4], in_block[5]])),
        index: usize::from(in_block[6]).min(88),
    };
    for f in 0..AMBIENT_BLOCK_FRAMES {
        let byte = in_block[8 + f];
        out_pcm[f * 2] = sl.decode_nibble(byte & 0x0f);
        out_pcm[f * 2 + 1] = sr.decode_nibble((byte >> 4) & 0x0f);
    }
}

/// Streaming writer for `.amb` stereo IMA ADPCM files.
pub struct AmbientFileWriter {
    file: File,
    tmp_path: PathBuf,
    final_path: PathBuf,
    sample_rate: u32,
    pending_pcm: Vec<i16>,
    total_frames: u32,
    state_l: i32,
    index_l: usize,
    state_r: i32,
    index_r: usize,
}

impl AmbientFileWriter {
    pub fn create(final_path: PathBuf, sample_rate: u32) -> io::Result<Self> {
        if let Some(parent) = final_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut tmp_os = final_path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp_path = PathBuf::from(tmp_os);
        let mut file = File::create(&tmp_path)?;
        // Reserve 32-byte header, filled in on `finish()`.
        file.write_all(&[0u8; AMBIENT_HEADER_BYTES])?;
        Ok(Self {
            file,
            tmp_path,
            final_path,
            sample_rate,
            pending_pcm: Vec::with_capacity(AMBIENT_BLOCK_FRAMES * 2),
            total_frames: 0,
            state_l: 0,
            index_l: 0,
            state_r: 0,
            index_r: 0,
        })
    }

    pub fn total_frames(&self) -> u32 {
        self.total_frames
    }

    /// Appends interleaved stereo `i16` samples, encoding full 1024-frame ADPCM blocks.
    /// Returns `true` once `MAX_AMBIENT_FRAMES` has been reached.
    pub fn push_stereo_i16(&mut self, samples: &[i16]) -> io::Result<bool> {
        let max_frames = MAX_AMBIENT_FRAMES as u32;
        if self.total_frames >= max_frames {
            return Ok(true);
        }
        let mut offset = 0usize;
        while offset + 1 < samples.len() && self.total_frames < max_frames {
            let room_frames = AMBIENT_BLOCK_FRAMES - (self.pending_pcm.len() / 2);
            let avail_frames = (samples.len() - offset) / 2;
            let cap_frames = (max_frames - self.total_frames) as usize;
            let take_frames = room_frames.min(avail_frames).min(cap_frames);
            self.pending_pcm
                .extend_from_slice(&samples[offset..offset + take_frames * 2]);
            offset += take_frames * 2;
            self.total_frames += take_frames as u32;
            if self.pending_pcm.len() == AMBIENT_BLOCK_FRAMES * 2 {
                self.flush_block()?;
            }
        }
        Ok(self.total_frames >= max_frames)
    }

    fn flush_block(&mut self) -> io::Result<()> {
        if self.pending_pcm.is_empty() {
            return Ok(());
        }
        let mut block = [0u8; AMBIENT_BLOCK_BYTES];
        encode_stereo_ima_block(
            &self.pending_pcm,
            &mut self.state_l,
            &mut self.index_l,
            &mut self.state_r,
            &mut self.index_r,
            &mut block,
        );
        self.file.write_all(&block)?;
        self.pending_pcm.clear();
        Ok(())
    }

    /// Flushes any trailing partial block, writes the final header, and atomically renames.
    /// Returns `(total_frames, duration_ms, file_size_bytes)`.
    pub fn finish(mut self) -> io::Result<(u32, u32, u64)> {
        if !self.pending_pcm.is_empty() {
            self.flush_block()?;
        }
        let total = self.total_frames;
        let xfade = (DEFAULT_LOOP_XFADE_FRAMES as u32).min(total / 4);
        let mut hdr = [0u8; AMBIENT_HEADER_BYTES];
        hdr[0..4].copy_from_slice(&AMBIENT_MAGIC);
        hdr[4..8].copy_from_slice(&AMBIENT_VERSION.to_le_bytes());
        hdr[8..12].copy_from_slice(&self.sample_rate.to_le_bytes());
        hdr[12..14].copy_from_slice(&AMBIENT_CHANNELS.to_le_bytes());
        hdr[14..16].copy_from_slice(&(AMBIENT_BLOCK_FRAMES as u16).to_le_bytes());
        hdr[16..20].copy_from_slice(&total.to_le_bytes());
        hdr[20..24].copy_from_slice(&xfade.to_le_bytes());
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&hdr)?;
        self.file.sync_all()?;
        let size_bytes = self.file.metadata()?.len();
        drop(self.file);
        fs::rename(&self.tmp_path, &self.final_path)?;
        let duration_ms = if self.sample_rate > 0 {
            ((u64::from(total) * 1000) / u64::from(self.sample_rate)) as u32
        } else {
            0
        };
        Ok((total, duration_ms, size_bytes))
    }

    pub fn abort(self) {
        drop(self.file);
        let _ = fs::remove_file(&self.tmp_path);
    }
}

/// Streaming O(1)-seek reader for `.amb` files with seamless equal-power loop crossfading.
pub struct AmbientLoopReader {
    file: File,
    pub sample_rate: u32,
    pub total_frames: usize,
    pub xfade_frames: usize,
    frame_pos: usize,
    cached_block_idx: usize,
    cached_block_pcm: [i16; AMBIENT_BLOCK_FRAMES * 2],
    head_block_idx: usize,
    head_block_pcm: [i16; AMBIENT_BLOCK_FRAMES * 2],
}

impl AmbientLoopReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let mut hdr = [0u8; AMBIENT_HEADER_BYTES];
        file.read_exact(&mut hdr)?;
        if hdr[0..4] != AMBIENT_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid .amb magic header",
            ));
        }
        let version = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        if version != AMBIENT_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported .amb version {version}"),
            ));
        }
        let sample_rate = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let channels = u16::from_le_bytes([hdr[12], hdr[13]]);
        let block_frames = u16::from_le_bytes([hdr[14], hdr[15]]) as usize;
        let total_frames = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]) as usize;
        let xfade_frames = u32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]) as usize;
        if channels != 2 || block_frames != AMBIENT_BLOCK_FRAMES || total_frames == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid .amb geometry",
            ));
        }
        let xfade = xfade_frames.min(total_frames / 4);
        Ok(Self {
            file,
            sample_rate: sample_rate.max(8_000),
            total_frames,
            xfade_frames: xfade,
            frame_pos: 0,
            cached_block_idx: usize::MAX,
            cached_block_pcm: [0i16; AMBIENT_BLOCK_FRAMES * 2],
            head_block_idx: usize::MAX,
            head_block_pcm: [0i16; AMBIENT_BLOCK_FRAMES * 2],
        })
    }

    fn read_block_into(
        file: &mut File,
        block_idx: usize,
        dst: &mut [i16; AMBIENT_BLOCK_FRAMES * 2],
    ) -> io::Result<()> {
        let offset = (AMBIENT_HEADER_BYTES + block_idx * AMBIENT_BLOCK_BYTES) as u64;
        file.seek(SeekFrom::Start(offset))?;
        let mut raw = [0u8; AMBIENT_BLOCK_BYTES];
        file.read_exact(&mut raw)?;
        decode_stereo_ima_block(&raw, dst);
        Ok(())
    }

    #[inline]
    fn sample_at(&mut self, frame: usize, use_head_cache: bool) -> io::Result<(i16, i16)> {
        let b_idx = frame / AMBIENT_BLOCK_FRAMES;
        let f_in = frame % AMBIENT_BLOCK_FRAMES;
        if use_head_cache {
            if self.head_block_idx != b_idx {
                Self::read_block_into(&mut self.file, b_idx, &mut self.head_block_pcm)?;
                self.head_block_idx = b_idx;
            }
            Ok((
                self.head_block_pcm[f_in * 2],
                self.head_block_pcm[f_in * 2 + 1],
            ))
        } else {
            if self.cached_block_idx != b_idx {
                Self::read_block_into(&mut self.file, b_idx, &mut self.cached_block_pcm)?;
                self.cached_block_idx = b_idx;
            }
            Ok((
                self.cached_block_pcm[f_in * 2],
                self.cached_block_pcm[f_in * 2 + 1],
            ))
        }
    }

    /// Reads `frames` stereo frames (interleaved into `out[..frames*2]`) with seamless
    /// equal-power loop crossfading across the track boundary.
    pub fn read_looped_frames(&mut self, out: &mut [i16]) -> io::Result<usize> {
        let frames = out.len() / 2;
        let xfade_start = self.total_frames.saturating_sub(self.xfade_frames);
        for i in 0..frames {
            if self.frame_pos >= self.total_frames {
                self.frame_pos = self.xfade_frames.min(self.total_frames.saturating_sub(1));
            }
            let (l, r) = if self.xfade_frames > 0 && self.frame_pos >= xfade_start {
                let tail = self.sample_at(self.frame_pos, false)?;
                let head_pos = self.frame_pos - xfade_start;
                let head = self.sample_at(head_pos, true)?;
                let t = (head_pos as f32) / (self.xfade_frames as f32);
                let angle = t * std::f32::consts::FRAC_PI_2;
                let g_tail = angle.cos();
                let g_head = angle.sin();
                let ml = (f32::from(tail.0) * g_tail + f32::from(head.0) * g_head)
                    .round()
                    .clamp(-32768.0, 32767.0) as i16;
                let mr = (f32::from(tail.1) * g_tail + f32::from(head.1) * g_head)
                    .round()
                    .clamp(-32768.0, 32767.0) as i16;
                (ml, mr)
            } else {
                self.sample_at(self.frame_pos, false)?
            };
            out[i * 2] = l;
            out[i * 2 + 1] = r;
            self.frame_pos += 1;
            if self.frame_pos >= self.total_frames {
                self.frame_pos = self.xfade_frames.min(self.total_frames.saturating_sub(1));
            }
        }
        Ok(frames)
    }
}

/// Persistent metadata for a saved ambient track.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmbientTrackMeta {
    pub id: String,
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub duration_ms: u32,
    pub file_name: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AmbientIndex {
    volume_pct: u8,
    tracks: Vec<AmbientTrackMeta>,
}

impl Default for AmbientIndex {
    fn default() -> Self {
        Self {
            volume_pct: DEFAULT_AMBIENT_VOLUME_PCT,
            tracks: Vec::new(),
        }
    }
}

/// Persistent directory & JSON index for saved ambient tracks.
pub struct AmbientLibrary {
    dir: PathBuf,
    index: AmbientIndex,
}

impl AmbientLibrary {
    pub fn open_default() -> Self {
        let dir = paths::discover().state.join("ambient");
        Self::open_in(dir)
    }

    pub fn open_in(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let index_path = dir.join("index.json");
        let mut index: AmbientIndex = fs::read_to_string(&index_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        index.volume_pct = index.volume_pct.clamp(5, 100);
        // Drop stale entries whose `.amb` file is missing on disk.
        index.tracks.retain(|t| dir.join(&t.file_name).is_file());
        Self { dir, index }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn tracks(&self) -> &[AmbientTrackMeta] {
        &self.index.tracks
    }

    pub fn volume_pct(&self) -> u8 {
        self.index.volume_pct
    }

    pub fn set_volume_pct(&mut self, pct: u8) {
        self.index.volume_pct = pct.clamp(5, 100);
        let _ = self.save_index();
    }

    pub fn find_by_uri(&self, uri: &str) -> Option<&AmbientTrackMeta> {
        self.index.tracks.iter().find(|t| t.uri == uri)
    }

    pub fn path_for_uri(&self, uri: &str) -> Option<PathBuf> {
        self.find_by_uri(uri).map(|t| self.dir.join(&t.file_name))
    }

    /// Generates a deterministic filesystem-safe filename for a Spotify URI.
    pub fn file_path_for_new_track(&self, uri: &str) -> (String, String, PathBuf) {
        let id = sanitize_uri_id(uri);
        let file_name = format!("{id}.amb");
        let path = self.dir.join(&file_name);
        (id, file_name, path)
    }

    pub fn register_track(&mut self, meta: AmbientTrackMeta) {
        self.index.tracks.retain(|t| t.uri != meta.uri);
        self.index.tracks.push(meta);
        while self.index.tracks.len() > MAX_SAVED_AMBIENT_TRACKS {
            let evicted = self.index.tracks.remove(0);
            let _ = fs::remove_file(self.dir.join(&evicted.file_name));
        }
        let _ = self.save_index();
    }

    pub fn remove_by_uri(&mut self, uri: &str) -> bool {
        let before = self.index.tracks.len();
        let mut removed_files = Vec::new();
        self.index.tracks.retain(|t| {
            if t.uri == uri {
                removed_files.push(t.file_name.clone());
                false
            } else {
                true
            }
        });
        for fname in removed_files {
            let _ = fs::remove_file(self.dir.join(fname));
        }
        let changed = self.index.tracks.len() != before;
        if changed {
            let _ = self.save_index();
        }
        changed
    }

    fn save_index(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join("index.json.tmp");
        let final_p = self.dir.join("index.json");
        let json = serde_json::to_string_pretty(&self.index).map_err(io::Error::other)?;
        fs::write(&tmp, json)?;
        fs::rename(tmp, final_p)?;
        Ok(())
    }
}

fn sanitize_uri_id(uri: &str) -> String {
    let tail = uri.rsplit(':').next().unwrap_or(uri);
    let cleaned: String = tail
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(40)
        .collect();
    if cleaned.is_empty() {
        format!("amb_{:x}", fnv1a_64(uri.as_bytes()))
    } else {
        cleaned
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

// ---------------------------------------------------------------------------
// Lock-free SPSC Ambient Ring Buffer + Real-Time Mixer
// ---------------------------------------------------------------------------

const AMBIENT_RING_CAP: usize = 65_536; // power of two: 32,768 stereo frames (~0.68s @ 48 kHz)
const AMBIENT_RING_MASK: usize = AMBIENT_RING_CAP - 1;
const GAIN_FP_SCALE: u32 = 16_384;

struct AmbientRing {
    buf: Box<[AtomicU32]>, // packed pairs? No, simple boxed AtomicI16/UnsafeCell? Use AtomicU32 packing 2 i16s (1 stereo frame per slot!)
    write_pos: AtomicUsize,
    read_pos: AtomicUsize,
}

impl AmbientRing {
    fn new() -> Self {
        let frames_cap = AMBIENT_RING_CAP / 2;
        let mut v = Vec::with_capacity(frames_cap);
        for _ in 0..frames_cap {
            v.push(AtomicU32::new(0));
        }
        Self {
            buf: v.into_boxed_slice(),
            write_pos: AtomicUsize::new(0),
            read_pos: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn capacity_frames(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    fn available_frames(&self) -> usize {
        let w = self.write_pos.load(Ordering::Acquire);
        let r = self.read_pos.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    #[inline]
    fn clear(&self) {
        let w = self.write_pos.load(Ordering::Acquire);
        self.read_pos.store(w, Ordering::Release);
    }

    /// Producer-only push of interleaved stereo `i16` samples. Returns frames written.
    fn push_stereo(&self, interleaved: &[i16]) -> usize {
        let cap = self.capacity_frames();
        let mask = cap - 1;
        let mut w = self.write_pos.load(Ordering::Relaxed);
        let r = self.read_pos.load(Ordering::Acquire);
        let free = cap.saturating_sub(w.wrapping_sub(r));
        let req = (interleaved.len() / 2).min(free);
        for i in 0..req {
            let l = interleaved[i * 2] as u16;
            let r_s = interleaved[i * 2 + 1] as u16;
            let packed = u32::from(l) | (u32::from(r_s) << 16);
            self.buf[w & mask].store(packed, Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write_pos.store(w, Ordering::Release);
        req
    }

    /// Consumer-only lock-free pop of one stereo frame `(l, r)`.
    #[inline]
    fn pop_frame(&self) -> Option<(i16, i16)> {
        let r = self.read_pos.load(Ordering::Relaxed);
        let w = self.write_pos.load(Ordering::Acquire);
        if r == w {
            return None;
        }
        let mask = self.buf.len() - 1;
        let packed = self.buf[r & mask].load(Ordering::Relaxed);
        self.read_pos.store(r.wrapping_add(1), Ordering::Release);
        let l = (packed & 0xffff) as u16 as i16;
        let r_s = ((packed >> 16) & 0xffff) as u16 as i16;
        Some((l, r_s))
    }
}

struct AmbientControl {
    active_path: Option<PathBuf>,
    active_uri: Option<String>,
}

struct AmbientEngine {
    ring: AmbientRing,
    playing: AtomicBool,
    target_gain_fp: AtomicU32,
    current_gain_bits: AtomicU32, // f32 bits owned by audio callback
    generation: AtomicU64,
    ctrl: Mutex<AmbientControl>,
    wake_cv: Condvar,
    thread_started: AtomicBool,
}

impl AmbientEngine {
    fn new() -> Self {
        let default_fp = ((f32::from(DEFAULT_AMBIENT_VOLUME_PCT) / 100.0) * (GAIN_FP_SCALE as f32))
            .round() as u32;
        Self {
            ring: AmbientRing::new(),
            playing: AtomicBool::new(false),
            target_gain_fp: AtomicU32::new(default_fp),
            current_gain_bits: AtomicU32::new(0.0_f32.to_bits()),
            generation: AtomicU64::new(0),
            ctrl: Mutex::new(AmbientControl {
                active_path: None,
                active_uri: None,
            }),
            wake_cv: Condvar::new(),
            thread_started: AtomicBool::new(false),
        }
    }

    fn ensure_decoder_thread(self: &Arc<Self>) {
        if self.thread_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let engine = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("webos-ambient-dec".to_string())
            .spawn(move || decoder_loop(engine));
    }
}

fn engine() -> &'static Arc<AmbientEngine> {
    static ENGINE: OnceLock<Arc<AmbientEngine>> = OnceLock::new();
    let _ = AMBIENT_RING_MASK; // keep constant referenced
    ENGINE.get_or_init(|| Arc::new(AmbientEngine::new()))
}

/// Starts looping the `.amb` file at `path` (associated with `uri`) as the background ambient layer.
pub fn start_playback(uri: String, path: PathBuf) {
    let eng = engine();
    eng.ensure_decoder_thread();
    {
        let mut g = eng.ctrl.lock().unwrap_or_else(|e| e.into_inner());
        g.active_path = Some(path);
        g.active_uri = Some(uri);
    }
    eng.ring.clear();
    eng.generation.fetch_add(1, Ordering::AcqRel);
    eng.playing.store(true, Ordering::Release);
    audio::notify_ambient_playback_changed(true);
    eng.wake_cv.notify_all();
}

/// Stops the background ambient layer cleanly (ramping to 0 in the audio callback).
pub fn stop_playback() {
    let eng = engine();
    eng.playing.store(false, Ordering::Release);
    audio::notify_ambient_playback_changed(false);
    {
        let mut g = eng.ctrl.lock().unwrap_or_else(|e| e.into_inner());
        g.active_path = None;
        g.active_uri = None;
    }
    eng.generation.fetch_add(1, Ordering::AcqRel);
    eng.wake_cv.notify_all();
}

/// Returns `true` while an ambient background track is actively playing.
#[inline]
pub fn is_playing() -> bool {
    engine().playing.load(Ordering::Acquire)
}

/// Returns the URI of the currently playing ambient track, if any.
pub fn active_uri() -> Option<String> {
    let eng = engine();
    if !eng.playing.load(Ordering::Acquire) {
        return None;
    }
    eng.ctrl
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active_uri
        .clone()
}

/// Sets ambient volume percentage (`5..=100`, perceptual quadratic curve for smooth low levels).
pub fn set_volume_pct(pct: u8) {
    let clamped = pct.clamp(5, 100);
    let norm = f32::from(clamped) / 100.0;
    // Gentle perceptual curve: 50% -> ~0.35 gain, 100% -> 0.85 gain (headroom under main music).
    let gain = (norm * norm * 0.65 + norm * 0.20).clamp(0.0, 0.90);
    let fp = (gain * (GAIN_FP_SCALE as f32)).round() as u32;
    engine().target_gain_fp.store(fp, Ordering::Release);
}

/// Soft cubic limiter above `0.90` FS so `main + ambient` never harshly clips.
#[inline]
fn soft_mix_sample(main_s: i16, amb_s: i16, gain: f32) -> i16 {
    let sum = (f32::from(main_s) + f32::from(amb_s) * gain) * (1.0 / 32768.0);
    let shaped = if sum.abs() <= 0.90 {
        sum
    } else {
        // Smooth asymptotic knee in [0.90, 1.0)
        let sign = sum.signum();
        let excess = sum.abs() - 0.90;
        sign * (0.90 + 0.10 * (excess / (excess + 0.10)))
    };
    (shaped * 32767.0).round().clamp(-32768.0, 32767.0) as i16
}

/// Real-time lock-free ambient mixer called directly from `audio::fill_sdl_audio_stream`.
///
/// Zero locks, zero allocations, zero syscalls. Smoothly ramps gain (~30 ms) and
/// automatically multiplies by `audio::sleep_fade_gain()` so the Sleep Timer fades
/// both music and rain together.
#[inline]
pub fn mix_into_i16(out: &mut [i16]) {
    let eng = engine();
    let playing = eng.playing.load(Ordering::Acquire);
    let mut cur_gain = f32::from_bits(eng.current_gain_bits.load(Ordering::Relaxed));
    if !playing && cur_gain <= 1e-5 {
        return;
    }
    let target_gain = if playing {
        let base = (eng.target_gain_fp.load(Ordering::Acquire) as f32) / (GAIN_FP_SCALE as f32);
        base * audio::sleep_fade_gain()
    } else {
        0.0
    };
    // ~30 ms linear ramp at 48 kHz (step ≈ 1 / 1440 per stereo frame).
    const RAMP_STEP: f32 = 1.0 / 1440.0;
    let frames = out.len() / 2;
    for i in 0..frames {
        if cur_gain < target_gain {
            cur_gain = (cur_gain + RAMP_STEP).min(target_gain);
        } else if cur_gain > target_gain {
            cur_gain = (cur_gain - RAMP_STEP).max(target_gain);
        }
        if let Some((al, ar)) = eng.ring.pop_frame()
            && cur_gain > 1e-5
        {
            out[i * 2] = soft_mix_sample(out[i * 2], al, cur_gain);
            out[i * 2 + 1] = soft_mix_sample(out[i * 2 + 1], ar, cur_gain);
        }
    }
    eng.current_gain_bits
        .store(cur_gain.to_bits(), Ordering::Relaxed);
}

fn decoder_loop(eng: Arc<AmbientEngine>) {
    let mut src_chunk = [0i16; 1024 * 2];
    let mut resampled = Vec::<i16>::with_capacity(2048 * 2);

    loop {
        let (path_opt, gen_id) = {
            let mut g = eng.ctrl.lock().unwrap_or_else(|e| e.into_inner());
            while !eng.playing.load(Ordering::Acquire) || g.active_path.is_none() {
                g = eng.wake_cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            (
                g.active_path.clone(),
                eng.generation.load(Ordering::Acquire),
            )
        };

        let Some(path) = path_opt else {
            continue;
        };
        let Ok(mut reader) = AmbientLoopReader::open(&path) else {
            super::log_server::push_log(
                "WARN",
                &format!("[AMBIENT] Failed to open {}", path.display()),
            );
            eng.playing.store(false, Ordering::Release);
            continue;
        };

        let mut phase: f64 = 0.0;
        let mut prev_l: i16 = 0;
        let mut prev_r: i16 = 0;
        let mut have_prev = false;

        while eng.playing.load(Ordering::Acquire)
            && eng.generation.load(Ordering::Acquire) == gen_id
        {
            // Keep ring buffer ~75% full without burning CPU.
            if eng.ring.available_frames() >= (eng.ring.capacity_frames() * 3) / 4 {
                std::thread::sleep(Duration::from_millis(12));
                continue;
            }
            let Ok(frames) = reader.read_looped_frames(&mut src_chunk) else {
                break;
            };
            if frames == 0 {
                break;
            }
            let out_rate = audio::output_sample_rate().max(8_000);
            if out_rate == reader.sample_rate {
                let mut pushed = 0usize;
                while pushed < frames
                    && eng.playing.load(Ordering::Acquire)
                    && eng.generation.load(Ordering::Acquire) == gen_id
                {
                    let n = eng.ring.push_stereo(&src_chunk[pushed * 2..frames * 2]);
                    pushed += n;
                    if n == 0 {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
            } else {
                // Linear interpolation resampler (44.1 kHz -> 48 kHz on LG webOS 3.5).
                let ratio = f64::from(reader.sample_rate) / f64::from(out_rate);
                resampled.clear();
                if !have_prev {
                    prev_l = src_chunk[0];
                    prev_r = src_chunk[1];
                    have_prev = true;
                }
                let src_len = frames;
                while phase < (src_len as f64) {
                    let idx = phase.floor() as isize;
                    let frac = (phase - phase.floor()) as f32;
                    let (l0, r0) = if idx < 0 {
                        (prev_l, prev_r)
                    } else {
                        let u = (idx as usize).min(src_len - 1);
                        (src_chunk[u * 2], src_chunk[u * 2 + 1])
                    };
                    let u1 = ((idx + 1).max(0) as usize).min(src_len - 1);
                    let (l1, r1) = (src_chunk[u1 * 2], src_chunk[u1 * 2 + 1]);
                    let ol = (f32::from(l0) + (f32::from(l1) - f32::from(l0)) * frac)
                        .round()
                        .clamp(-32768.0, 32767.0) as i16;
                    let or = (f32::from(r0) + (f32::from(r1) - f32::from(r0)) * frac)
                        .round()
                        .clamp(-32768.0, 32767.0) as i16;
                    resampled.push(ol);
                    resampled.push(or);
                    phase += ratio;
                }
                phase -= src_len as f64;
                prev_l = src_chunk[(src_len - 1) * 2];
                prev_r = src_chunk[(src_len - 1) * 2 + 1];

                let out_frames = resampled.len() / 2;
                let mut pushed = 0usize;
                while pushed < out_frames
                    && eng.playing.load(Ordering::Acquire)
                    && eng.generation.load(Ordering::Acquire) == gen_id
                {
                    let n = eng.ring.push_stereo(&resampled[pushed * 2..out_frames * 2]);
                    pushed += n;
                    if n == 0 {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Background Spotify Track Capture (independent of main Player / Spirc)
// ---------------------------------------------------------------------------

struct AmbientCaptureSink {
    writer: Arc<Mutex<Option<AmbientFileWriter>>>,
    cap_reached: Arc<AtomicBool>,
    scratch: Vec<i16>,
}

impl librespot_playback::audio_backend::Sink for AmbientCaptureSink {
    fn start(&mut self) -> librespot_playback::audio_backend::SinkResult<()> {
        Ok(())
    }

    fn stop(&mut self) -> librespot_playback::audio_backend::SinkResult<()> {
        Ok(())
    }

    fn write(
        &mut self,
        packet: librespot_playback::decoder::AudioPacket,
        _converter: &mut librespot_playback::convert::Converter,
    ) -> librespot_playback::audio_backend::SinkResult<()> {
        if self.cap_reached.load(Ordering::Acquire) {
            return Ok(());
        }
        if let Ok(samples) = packet.samples() {
            self.scratch.clear();
            self.scratch.reserve(samples.len());
            for &s in samples {
                let v = (s * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16;
                self.scratch.push(v);
            }
            let mut g = self.writer.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = g.as_mut() {
                match w.push_stereo_i16(&self.scratch) {
                    Ok(true) => self.cap_reached.store(true, Ordering::Release),
                    Ok(false) => {}
                    Err(_) => self.cap_reached.store(true, Ordering::Release),
                }
            }
        }
        Ok(())
    }
}

/// Captures a Spotify track into a persistent `.amb` stereo IMA ADPCM file
/// (up to `MAX_AMBIENT_SECS` = 3 minutes) using a short-lived `librespot` `Player`
/// that never touches `Spirc` or interrupts the active main playlist.
pub async fn capture_spotify_track_to_ambient(
    session: librespot_core::Session,
    uri: String,
    title: String,
    artist: String,
) -> Result<AmbientTrackMeta, String> {
    use librespot_core::SpotifyUri;
    use librespot_playback::audio_backend::Sink;
    use librespot_playback::config::{Bitrate, NormalisationMethod, PlayerConfig};
    use librespot_playback::mixer::NoOpVolume;
    use librespot_playback::player::{Player, PlayerEvent};

    let parsed_uri =
        SpotifyUri::from_uri(&uri).map_err(|e| format!("Некорректный URI трека: {e}"))?;

    let (id, file_name, final_path) = {
        let lib = AmbientLibrary::open_default();
        lib.file_path_for_new_track(&uri)
    };

    let writer = AmbientFileWriter::create(final_path.clone(), AMBIENT_SOURCE_RATE)
        .map_err(|e| format!("Не удалось создать файл фона: {e}"))?;
    let writer_slot = Arc::new(Mutex::new(Some(writer)));
    let cap_reached = Arc::new(AtomicBool::new(false));

    let sink_writer = Arc::clone(&writer_slot);
    let sink_cap = Arc::clone(&cap_reached);
    let sink_builder: Box<dyn FnOnce() -> Box<dyn Sink> + Send> = Box::new(move || {
        Box::new(AmbientCaptureSink {
            writer: sink_writer,
            cap_reached: sink_cap,
            scratch: Vec::with_capacity(4096),
        })
    });

    let cfg = PlayerConfig {
        bitrate: Bitrate::Bitrate160,
        normalisation: true,
        normalisation_method: NormalisationMethod::Basic,
        gapless: false,
        ..PlayerConfig::default()
    };

    let player = Player::new(cfg, session, Box::new(NoOpVolume), sink_builder);
    let mut events = player.get_player_event_channel();
    player.load(parsed_uri, true, 0);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    let mut failed_reason: Option<String> = None;

    loop {
        if cap_reached.load(Ordering::Acquire) {
            break;
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let wait = (deadline - now).min(Duration::from_millis(120));
        match tokio::time::timeout(wait, events.recv()).await {
            Ok(Some(PlayerEvent::EndOfTrack { .. })) => break,
            Ok(Some(PlayerEvent::Unavailable { .. })) => {
                failed_reason = Some("Трек недоступен в Spotify".to_string());
                break;
            }
            Ok(None) => break,
            Ok(Some(_)) | Err(_) => {}
        }
    }

    player.stop();
    // Brief yield so the sink finishes any in-flight write before we take ownership.
    tokio::time::sleep(Duration::from_millis(40)).await;
    drop(player);

    let writer_opt = writer_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(writer) = writer_opt else {
        return Err("Внутренняя ошибка записи фона".to_string());
    };

    if let Some(reason) = failed_reason {
        writer.abort();
        return Err(reason);
    }

    if writer.total_frames() < AMBIENT_SOURCE_RATE / 2 {
        writer.abort();
        return Err("Не удалось получить аудиоданные трека".to_string());
    }

    let (_frames, duration_ms, size_bytes) = writer
        .finish()
        .map_err(|e| format!("Ошибка сохранения файла фона: {e}"))?;

    let meta = AmbientTrackMeta {
        id,
        uri,
        title,
        artist,
        duration_ms,
        file_name,
        size_bytes,
    };

    let mut lib = AmbientLibrary::open_default();
    lib.register_track(meta.clone());
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ima_adpcm_stereo_roundtrip_preserves_high_snr() {
        let mut pcm = [0i16; AMBIENT_BLOCK_FRAMES * 2];
        for f in 0..AMBIENT_BLOCK_FRAMES {
            let t = f as f32 / 44_100.0;
            // Left: 440 Hz tone; Right: 660 Hz tone + broadband texture
            let l = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 18_000.0;
            let r = (2.0 * std::f32::consts::PI * 660.0 * t).sin() * 14_000.0;
            pcm[f * 2] = l as i16;
            pcm[f * 2 + 1] = r as i16;
        }
        let mut block = [0u8; AMBIENT_BLOCK_BYTES];
        let (mut sl, mut il, mut sr, mut ir) = (0, 0, 0, 0);
        encode_stereo_ima_block(&pcm, &mut sl, &mut il, &mut sr, &mut ir, &mut block);
        let mut decoded = [0i16; AMBIENT_BLOCK_FRAMES * 2];
        decode_stereo_ima_block(&block, &mut decoded);

        let mut sig_p = 0.0_f64;
        let mut err_p = 0.0_f64;
        for i in 64..pcm.len() {
            let s = f64::from(pcm[i]);
            let e = s - f64::from(decoded[i]);
            sig_p += s * s;
            err_p += e * e;
        }
        let snr_db = 10.0 * (sig_p / err_p.max(1.0)).log10();
        assert!(
            snr_db > 32.0,
            "expected stereo IMA ADPCM SNR > 32 dB, got {snr_db:.2} dB"
        );
    }

    #[test]
    fn ambient_file_write_read_and_seamless_loop_work() {
        let dir = std::env::temp_dir().join(format!("spotifast_amb_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("rain.amb");

        // Write 4096 stereo frames (~93 ms) of smooth tone.
        let mut writer = AmbientFileWriter::create(path.clone(), 44_100).unwrap();
        let mut pcm = vec![0i16; 4096 * 2];
        for f in 0..4096 {
            let v = ((2.0 * std::f32::consts::PI * 220.0 * (f as f32) / 44_100.0).sin() * 12_000.0)
                as i16;
            pcm[f * 2] = v;
            pcm[f * 2 + 1] = v;
        }
        writer.push_stereo_i16(&pcm).unwrap();
        let (frames, dur_ms, size_bytes) = writer.finish().unwrap();
        assert_eq!(frames, 4096);
        assert!(dur_ms >= 90);
        assert!(size_bytes == (AMBIENT_HEADER_BYTES + 4 * AMBIENT_BLOCK_BYTES) as u64);

        let mut reader = AmbientLoopReader::open(&path).unwrap();
        assert_eq!(reader.total_frames, 4096);
        assert_eq!(reader.xfade_frames, 1024); // clamped to total_frames / 4
        // Read past two full loops without error or silence.
        let mut out = vec![0i16; 9000 * 2];
        reader.read_looped_frames(&mut out).unwrap();
        let energy: i64 = out.iter().map(|&s| i64::from(s).abs()).sum();
        assert!(energy > 100_000);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ambient_library_persists_evicts_and_deletes() {
        let dir = std::env::temp_dir().join(format!("spotifast_amb_lib_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut lib = AmbientLibrary::open_in(dir.clone());
        for i in 0..(MAX_SAVED_AMBIENT_TRACKS + 2) {
            let uri = format!("spotify:track:rain{i}");
            let (id, file_name, path) = lib.file_path_for_new_track(&uri);
            fs::write(&path, b"dummy").unwrap();
            lib.register_track(AmbientTrackMeta {
                id,
                uri,
                title: format!("Rain {i}"),
                artist: "Nature".to_string(),
                duration_ms: 120_000,
                file_name,
                size_bytes: 5,
            });
        }
        assert_eq!(lib.tracks().len(), MAX_SAVED_AMBIENT_TRACKS);
        assert!(lib.find_by_uri("spotify:track:rain0").is_none());
        assert!(lib.find_by_uri("spotify:track:rain11").is_some());

        lib.set_volume_pct(70);
        let reloaded = AmbientLibrary::open_in(dir.clone());
        assert_eq!(reloaded.volume_pct(), 70);
        assert_eq!(reloaded.tracks().len(), MAX_SAVED_AMBIENT_TRACKS);

        let mut lib2 = reloaded;
        assert!(lib2.remove_by_uri("spotify:track:rain11"));
        assert_eq!(lib2.tracks().len(), MAX_SAVED_AMBIENT_TRACKS - 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn soft_mix_sample_never_overflows_on_full_scale_sum() {
        let clipped = soft_mix_sample(32_000, 32_000, 0.9);
        assert!(clipped > 30_000);
        let neg = soft_mix_sample(-32_000, -32_000, 0.9);
        assert!(neg < -30_000);
    }
}
