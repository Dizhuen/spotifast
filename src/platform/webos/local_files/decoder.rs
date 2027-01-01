use super::resampler::{UniversalResampler, normalize_to_stereo};
use super::*;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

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

pub(super) struct WavBackend {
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
    pub(super) fn open(path: &Path) -> Result<(Self, AudioMetadata), LocalFileError> {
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

pub(super) struct SymphoniaBackend {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    sample_rate: u32,
    time_base: Option<TimeBase>,
    channels: usize,
    sample_buf: Option<SampleBuffer<f32>>,
}

impl SymphoniaBackend {
    pub(super) fn open(path: &Path) -> Result<(Self, AudioMetadata), LocalFileError> {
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

pub(super) fn has_riff_wave_magic(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 12];
    file.read_exact(&mut magic).is_ok() && &magic[0..4] == b"RIFF" && &magic[8..12] == b"WAVE"
}
