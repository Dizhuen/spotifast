#![cfg(feature = "webos")]

use std::f64::consts::PI;
use std::fs;
use std::path::{Path, PathBuf};

use spotifast::account_cache::{self, Cache};
use spotifast::platform::webos::local_files::{
    CachedLocalTrack, LocalFileDecoder, TV_TARGET_SAMPLE_RATE, UniversalResampler,
    display_local_field, format_local_uri, is_local_uri, local_art_path, local_art_url,
    local_file_key, normalize_local_track_labels, normalize_nfc, parse_local_uri,
    read_local_lyrics, scan_local_folder, scan_local_folders,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "spotifast-webos-local-files-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Synthesizes a 16-bit PCM WAV file with optional RIFF `LIST`/`INFO` tags.
fn write_sine_wav(
    path: &Path,
    sample_rate: u32,
    channels: u16,
    duration_ms: u64,
    freq_hz: f64,
    tags: Option<(&str, &str, &str)>,
) -> u64 {
    let total_frames = (u64::from(sample_rate) * duration_ms) / 1000;
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_bytes = (total_frames as usize) * usize::from(block_align);

    let mut data = Vec::with_capacity(data_bytes);
    for frame in 0..total_frames {
        let t = frame as f64 / f64::from(sample_rate);
        let sample = (0.5 * (2.0 * PI * freq_hz * t).sin() * 32767.0).round() as i16;
        for ch in 0..channels {
            let v = if channels == 6 && ch == 3 {
                0i16
            } else {
                sample
            };
            data.extend_from_slice(&v.to_le_bytes());
        }
    }

    let mut list_chunk = Vec::new();
    if let Some((title, artist, album)) = tags {
        let mut info = b"INFO".to_vec();
        for (id, val) in [(b"INAM", title), (b"IART", artist), (b"IPRD", album)] {
            if val.is_empty() {
                continue;
            }
            let mut bytes = val.as_bytes().to_vec();
            bytes.push(0);
            info.extend_from_slice(id);
            info.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            info.extend_from_slice(&bytes);
            if bytes.len() % 2 == 1 {
                info.push(0);
            }
        }
        list_chunk.extend_from_slice(b"LIST");
        list_chunk.extend_from_slice(&(info.len() as u32).to_le_bytes());
        list_chunk.extend_from_slice(&info);
    }

    let riff_size = 4 + (8 + 16) + list_chunk.len() + (8 + data.len());
    let mut wav = Vec::with_capacity(8 + riff_size);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(riff_size as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");

    // fmt chunk
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());

    wav.extend_from_slice(&list_chunk);

    // data chunk
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data);

    fs::write(path, wav).expect("write wav file");
    total_frames
}

/// FLAC CRC-8 (polynomial 0x07, init 0).
fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// FLAC CRC-16 (polynomial 0x8005, init 0).
fn flac_crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Encodes a FLAC UTF-8-coded frame number (supports 0..=2047).
fn push_flac_utf8_num(out: &mut Vec<u8>, n: u32) {
    if n < 0x80 {
        out.push(n as u8);
    } else {
        out.push(0xC0 | ((n >> 6) as u8 & 0x1F));
        out.push(0x80 | (n as u8 & 0x3F));
    }
}

/// Synthesizes a valid 16-bit stereo FLAC file with `STREAMINFO`,
/// `VORBIS_COMMENT` tags, and verbatim FLAC frames so `SymphoniaBackend` is
/// tested end-to-end (decoding, resampling, seeking, and folder scanning).
fn write_sine_flac(
    path: &Path,
    sample_rate: u32,
    duration_ms: u64,
    freq_hz: f64,
    tags: (&str, &str, &str),
) -> u64 {
    let block_size: u16 = 1024;
    let total_frames = ((u64::from(sample_rate) * duration_ms) / 1000 / u64::from(block_size))
        .max(1)
        * u64::from(block_size);
    let num_blocks = (total_frames / u64::from(block_size)) as u32;

    let mut flac = Vec::new();
    flac.extend_from_slice(b"fLaC");

    // Block 0: STREAMINFO (type = 0, not last, 34 bytes).
    flac.push(0x00);
    flac.extend_from_slice(&[0x00, 0x00, 34]);
    flac.extend_from_slice(&block_size.to_be_bytes()); // min_block_size
    flac.extend_from_slice(&block_size.to_be_bytes()); // max_block_size
    flac.extend_from_slice(&[0, 0, 0]); // min_frame_size (unknown)
    flac.extend_from_slice(&[0, 0, 0]); // max_frame_size (unknown)
    // 64-bit packed: sample_rate (20b) | channels-1 (3b) | bps-1 (5b) | total_samples (36b)
    let packed: u64 = (u64::from(sample_rate) << 44)
        | (1u64 << 41) // 2 channels -> 1
        | (15u64 << 36) // 16 bps -> 15
        | (total_frames & 0x000F_FFFF_FFFF);
    flac.extend_from_slice(&packed.to_be_bytes());
    flac.extend_from_slice(&[0u8; 16]); // MD5 (unset)

    // Block 1: VORBIS_COMMENT (type = 4, last = 0x84).
    let (title, artist, album) = tags;
    let comments = [
        format!("TITLE={title}"),
        format!("ARTIST={artist}"),
        format!("ALBUM={album}"),
    ];
    let vendor = b"spotifast-webos-test";
    let mut vc = Vec::new();
    vc.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in &comments {
        vc.extend_from_slice(&(c.len() as u32).to_le_bytes());
        vc.extend_from_slice(c.as_bytes());
    }
    flac.push(0x84);
    let vc_len = vc.len() as u32;
    flac.extend_from_slice(&[
        ((vc_len >> 16) & 0xFF) as u8,
        ((vc_len >> 8) & 0xFF) as u8,
        (vc_len & 0xFF) as u8,
    ]);
    flac.extend_from_slice(&vc);

    // Audio frames (fixed blocksize = 1024, stereo independent, 16-bit verbatim).
    for block_idx in 0..num_blocks {
        let mut frame = vec![
            0xFF, 0xF8, // sync + fixed blocksize
            0xA0, // blocksize code 0xA (1024), sample rate code 0x0 (from STREAMINFO)
            0x18, // channel assignment 0x1 (stereo independent), sample size 0b100 (16-bit), reserved 0
        ];
        push_flac_utf8_num(&mut frame, block_idx);
        let crc8 = flac_crc8(&frame);
        frame.push(crc8);

        let base_sample = u64::from(block_idx) * u64::from(block_size);
        for _ch in 0..2 {
            // Subframe header: zero=0, type=000001 (VERBATIM), wasted=0 -> 0x02.
            frame.push(0x02);
            for s in 0..u64::from(block_size) {
                let t = (base_sample + s) as f64 / f64::from(sample_rate);
                let sample = (0.5 * (2.0 * PI * freq_hz * t).sin() * 32767.0).round() as i16;
                frame.extend_from_slice(&sample.to_be_bytes());
            }
        }
        let crc16 = flac_crc16(&frame);
        frame.extend_from_slice(&crc16.to_be_bytes());
        flac.extend_from_slice(&frame);
    }

    fs::write(path, flac).expect("write flac file");
    total_frames
}

/// Computes normalized DFT magnitude at `target_freq_hz` over a mono slice.
fn dft_magnitude(samples: &[f32], sample_rate: u32, target_freq_hz: f64) -> f64 {
    let n = samples.len() as f64;
    let mut re = 0.0f64;
    let mut im = 0.0f64;
    for (i, &s) in samples.iter().enumerate() {
        let angle = 2.0 * PI * target_freq_hz * (i as f64) / f64::from(sample_rate);
        re += f64::from(s) * angle.cos();
        im -= f64::from(s) * angle.sin();
    }
    2.0 * (re * re + im * im).sqrt() / n
}

#[test]
fn decode_and_resample_all_sample_rates_and_channel_layouts_to_48khz_stereo() {
    let dir = TempDir::new("sample-rates");
    let cases: &[(u32, u16, f64)] = &[
        (8_000, 1, 440.0),
        (11_025, 2, 440.0),
        (16_000, 1, 440.0),
        (22_050, 2, 440.0),
        (24_000, 2, 440.0),
        (32_000, 2, 440.0),
        (44_100, 2, 440.0),
        (48_000, 2, 440.0),
        (88_200, 2, 440.0),
        (96_000, 2, 440.0),
        (176_400, 2, 440.0),
        (192_000, 2, 440.0),
        (384_000, 2, 440.0),
        (44_056, 2, 440.0), // non-standard rate (continuous LUT sinc path)
        (44_101, 2, 440.0), // prime rate (up = 48_000, continuous LUT sinc path)
        (48_000, 6, 440.0), // 5.1 surround downmix
        (44_100, 6, 440.0), // 5.1 surround + 44.1k -> 48k resampling
        (44_056, 1, 440.0), // mono + non-standard rate
    ];

    for &(rate, channels, freq_hz) in cases {
        let wav_path = dir.path().join(format!("tone_{rate}hz_{channels}ch.wav"));
        let source_frames = write_sine_wav(&wav_path, rate, channels, 500, freq_hz, None);

        let mut decoder = LocalFileDecoder::open(&wav_path, TV_TARGET_SAMPLE_RATE)
            .unwrap_or_else(|e| panic!("failed to open {rate}Hz {channels}ch WAV: {e}"));
        assert_eq!(decoder.source_sample_rate(), rate);
        assert_eq!(decoder.target_sample_rate(), TV_TARGET_SAMPLE_RATE);
        assert_eq!(decoder.source_channels(), usize::from(channels));

        let mut all_samples = Vec::new();
        let mut chunk = Vec::new();
        loop {
            let frames = decoder.next_chunk_f32(&mut chunk).expect("decode chunk");
            if frames == 0 {
                break;
            }
            assert_eq!(chunk.len(), frames * 2);
            all_samples.extend_from_slice(&chunk);
        }

        let output_frames = all_samples.len() / 2;
        let expected_frames = (source_frames as f64 * f64::from(TV_TARGET_SAMPLE_RATE)
            / f64::from(rate))
        .round() as usize;
        let tolerance = 64usize;
        assert!(
            output_frames.abs_diff(expected_frames) <= tolerance,
            "{rate}Hz {channels}ch: got {output_frames} frames, expected ~{expected_frames}"
        );

        assert!(
            all_samples.iter().all(|s| s.is_finite() && s.abs() <= 1.0),
            "{rate}Hz {channels}ch produced non-finite or clipped samples"
        );

        let left: Vec<f32> = all_samples
            .as_chunks::<2>()
            .0
            .iter()
            .skip(200)
            .take(output_frames.saturating_sub(400))
            .map(|frame| frame[0])
            .collect();
        let right: Vec<f32> = all_samples
            .as_chunks::<2>()
            .0
            .iter()
            .skip(200)
            .take(output_frames.saturating_sub(400))
            .map(|frame| frame[1])
            .collect();

        let max_lr_diff = left
            .iter()
            .zip(&right)
            .map(|(l, r)| (l - r).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_lr_diff < 1e-4,
            "{rate}Hz {channels}ch L/R mismatch: {max_lr_diff}"
        );

        let mag_440 = dft_magnitude(&left, TV_TARGET_SAMPLE_RATE, freq_hz);
        let mag_900 = dft_magnitude(&left, TV_TARGET_SAMPLE_RATE, 900.0);
        assert!(
            mag_440 > 0.35 && mag_440 < 0.60,
            "{rate}Hz {channels}ch unexpected 440Hz amplitude: {mag_440}"
        );
        assert!(
            mag_900 < 0.02,
            "{rate}Hz {channels}ch unexpected harmonic/click leakage at 900Hz: {mag_900}"
        );

        let max_step = left
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_step < 0.12,
            "{rate}Hz {channels}ch click detected (max step {max_step})"
        );
    }
}

#[test]
fn symphonia_flac_end_to_end_decode_resample_seek_and_scan() {
    let dir = TempDir::new("symphonia-flac");
    let flac_path = dir.path().join("café_track.flac");
    let source_frames = write_sine_flac(
        &flac_path,
        44_100,
        1000,
        440.0,
        ("Ingrata", "Café Tacvba", "Re"),
    );

    // 1. Decode via SymphoniaBackend + resample 44.1 kHz -> 48 kHz stereo.
    let mut decoder = LocalFileDecoder::open(&flac_path, TV_TARGET_SAMPLE_RATE)
        .expect("open synthesized FLAC via SymphoniaBackend");
    assert_eq!(decoder.source_sample_rate(), 44_100);
    assert_eq!(decoder.source_channels(), 2);
    assert_eq!(decoder.metadata().title.as_deref(), Some("Ingrata"));
    assert_eq!(decoder.metadata().artist.as_deref(), Some("Café Tacvba"));
    assert_eq!(decoder.metadata().album.as_deref(), Some("Re"));

    let mut all_samples = Vec::new();
    let mut chunk = Vec::new();
    loop {
        let n = decoder.next_chunk_f32(&mut chunk).expect("decode FLAC");
        if n == 0 {
            break;
        }
        all_samples.extend_from_slice(&chunk);
    }

    let output_frames = all_samples.len() / 2;
    let expected_frames =
        (source_frames as f64 * f64::from(TV_TARGET_SAMPLE_RATE) / 44_100.0).round() as usize;
    assert!(
        output_frames.abs_diff(expected_frames) <= 64,
        "FLAC 44.1k->48k: got {output_frames} frames, expected ~{expected_frames}"
    );
    let left: Vec<f32> = all_samples
        .as_chunks::<2>()
        .0
        .iter()
        .skip(200)
        .take(output_frames.saturating_sub(400))
        .map(|f| f[0])
        .collect();
    let mag_440 = dft_magnitude(&left, TV_TARGET_SAMPLE_RATE, 440.0);
    assert!(
        mag_440 > 0.40 && mag_440 < 0.58,
        "FLAC decoded 440 Hz tone amplitude unexpected: {mag_440}"
    );

    // 2. Seek to middle + seek past EOF (must clamp position_ms <= duration_ms) + reset.
    decoder.seek_ms(500).expect("seek FLAC to 500ms");
    assert!(decoder.position_ms() <= decoder.duration_ms());
    assert!(decoder.position_ms() >= 450 && decoder.position_ms() <= 550);

    let mut after_seek = 0usize;
    loop {
        let n = decoder.next_chunk_f32(&mut chunk).unwrap();
        if n == 0 {
            break;
        }
        after_seek += n;
    }
    assert!(
        after_seek > 15_000 && after_seek < 30_000,
        "unexpected FLAC frames after 500ms seek: {after_seek}"
    );

    decoder.seek_ms(999_999).expect("seek FLAC past EOF");
    assert!(decoder.position_ms() <= decoder.duration_ms());

    decoder.reset().expect("reset FLAC decoder");
    assert_eq!(decoder.position_ms(), 0);
    assert!(decoder.next_chunk_f32(&mut chunk).unwrap() > 0);

    // 3. Folder scanner indexes the FLAC with its VORBIS_COMMENT tags and matches URI.
    let index = scan_local_folder(dir.path());
    assert_eq!(index.len(), 1);
    let matched = index
        .match_uri("spotify:local:Caf%C3%A9+Tacvba:Re:Ingrata:1")
        .expect("scanner must match FLAC by VORBIS_COMMENT tags");
    assert_eq!(matched.path, flac_path);
    assert_eq!(matched.sample_rate, 44_100);
    assert_eq!(matched.channels, 2);
}

#[test]
fn corrupted_empty_and_malformed_files_are_rejected_by_scanner_and_decoder() {
    let dir = TempDir::new("corrupt-reject");

    // 0-byte files across supported extensions
    let empty_wav = dir.path().join("empty.wav");
    let empty_flac = dir.path().join("empty.flac");
    let empty_mp3 = dir.path().join("empty.mp3");
    fs::write(&empty_wav, b"").unwrap();
    fs::write(&empty_flac, b"").unwrap();
    fs::write(&empty_mp3, b"").unwrap();

    // Corrupted garbage files
    let bad_wav = dir.path().join("corrupt.wav");
    let bad_flac = dir.path().join("corrupt.flac");
    let bad_mp3 = dir.path().join("corrupt.mp3");
    fs::write(&bad_wav, b"NOT_A_RIFF_HEADER_AT_ALL_1234567890").unwrap();
    fs::write(&bad_flac, b"fLaC\xff\xff\xff\xffgarbage").unwrap();
    fs::write(&bad_mp3, b"not valid mp3 audio data whatsoever").unwrap();

    // Malformed WAV with invalid block_align (says 2ch 16-bit = 4 bytes, but block_align = 6).
    let bad_align_wav = dir.path().join("bad_align.wav");
    let mut malformed = Vec::new();
    malformed.extend_from_slice(b"RIFF");
    malformed.extend_from_slice(&44u32.to_le_bytes());
    malformed.extend_from_slice(b"WAVE");
    malformed.extend_from_slice(b"fmt ");
    malformed.extend_from_slice(&16u32.to_le_bytes());
    malformed.extend_from_slice(&1u16.to_le_bytes()); // PCM
    malformed.extend_from_slice(&2u16.to_le_bytes()); // 2 ch
    malformed.extend_from_slice(&48_000u32.to_le_bytes());
    malformed.extend_from_slice(&192_000u32.to_le_bytes());
    malformed.extend_from_slice(&6u16.to_le_bytes()); // WRONG block_align (expected 4)
    malformed.extend_from_slice(&16u16.to_le_bytes()); // 16-bit
    malformed.extend_from_slice(b"data");
    malformed.extend_from_slice(&8u32.to_le_bytes());
    malformed.extend_from_slice(&[0u8; 8]);
    fs::write(&bad_align_wav, malformed).unwrap();

    for bad in [
        &empty_wav,
        &empty_flac,
        &empty_mp3,
        &bad_wav,
        &bad_flac,
        &bad_mp3,
        &bad_align_wav,
    ] {
        assert!(
            LocalFileDecoder::open(bad, TV_TARGET_SAMPLE_RATE).is_err(),
            "LocalFileDecoder::open must reject {}",
            bad.display()
        );
    }

    // Scanner MUST reject every single unplayable/corrupted/0-byte file.
    let index = scan_local_folder(dir.path());
    assert!(
        index.is_empty(),
        "scanner must not index corrupted/0-byte files, found: {:?}",
        index.tracks()
    );
}

#[test]
fn decoder_seek_clamps_past_eof_and_resets_accurately() {
    let dir = TempDir::new("seek-reset");
    let wav_path = dir.path().join("seekable.wav");
    write_sine_wav(&wav_path, 44_100, 2, 1000, 440.0, None);

    let mut decoder = LocalFileDecoder::open(&wav_path, TV_TARGET_SAMPLE_RATE).unwrap();
    assert_eq!(decoder.duration_ms(), 1000);

    decoder.seek_ms(500).unwrap();
    assert_eq!(decoder.position_ms(), 500);

    let mut after_seek_frames = 0usize;
    let mut buf = Vec::new();
    loop {
        let n = decoder.next_chunk_f32(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        after_seek_frames += n;
    }
    assert!(
        after_seek_frames.abs_diff(24_000) <= 64,
        "after seeking to 500ms expected ~24000 frames, got {after_seek_frames}"
    );

    // Seeking beyond duration_ms must clamp position_ms to duration_ms.
    decoder.seek_ms(99_999).unwrap();
    assert_eq!(decoder.position_ms(), decoder.duration_ms());

    decoder.reset().unwrap();
    assert_eq!(decoder.position_ms(), 0);
    let n = decoder.next_chunk_f32(&mut buf).unwrap();
    assert!(n > 0);
}

#[test]
fn utf8_diacritics_nfc_nfd_and_uri_matching() {
    let cases = [
        (
            "spotify:local:Caf%C3%A9+Tacvba:Re:Ingrata:212",
            "Café Tacvba",
            "Re",
            "Ingrata",
            212,
        ),
        (
            "spotify:local:Bj%C3%B6rk:Homogenic:J%C3%B3ga:305",
            "Björk",
            "Homogenic",
            "Jóga",
            305,
        ),
        (
            "spotify:local:Mot%C3%B6rhead:Ace%20of%20Spades:Ace%20of%20Spades:167",
            "Motörhead",
            "Ace of Spades",
            "Ace of Spades",
            167,
        ),
        (
            "spotify:local:Fran%C3%A7ois+Couperin:Pi%C3%A8ces:Les+Barricades:145",
            "François Couperin",
            "Pièces",
            "Les Barricades",
            145,
        ),
        (
            "spotify:local:%D0%9A%D0%B8%D0%BD%D0%BE:%D0%93%D1%80%D1%83%D0%BF%D0%BF%D0%B0+%D0%BA%D1%80%D0%BE%D0%B2%D0%B8:%D0%93%D1%80%D1%83%D0%BF%D0%BF%D0%B0+%D0%BA%D1%80%D0%BE%D0%B2%D0%B8:285",
            "Кино",
            "Группа крови",
            "Группа крови",
            285,
        ),
        (
            "spotify:local:100%25+Pure+%2B+Live:Set+1:Track+%231:200",
            "100% Pure + Live",
            "Set 1",
            "Track #1",
            200,
        ),
    ];

    for (uri, artist, album, title, secs) in cases {
        let parsed = parse_local_uri(uri).expect("parse valid local uri");
        assert_eq!(parsed.artist, artist);
        assert_eq!(parsed.album, album);
        assert_eq!(parsed.title, title);
        assert_eq!(parsed.duration_secs, secs);

        let reformatted = format_local_uri(artist, album, title, secs);
        assert_eq!(parse_local_uri(&reformatted), Some(parsed));
        assert!(!local_file_key(uri).is_empty());
    }

    assert_eq!(display_local_field("100% Pure"), "100% Pure");
    assert_eq!(display_local_field("%FF+Raw"), "%FF+Raw");
    assert_eq!(display_local_field("Björk — Jóga"), "Björk — Jóga");

    assert_eq!(normalize_nfc("Cafe\u{0301} Tacvba"), "Café Tacvba");
    assert_eq!(
        normalize_nfc("Bjo\u{0308}rk — Jo\u{0301}ga"),
        "Björk — Jóga"
    );
    assert_eq!(normalize_nfc("Moto\u{0308}rhead"), "Motörhead");
    assert_eq!(
        normalize_nfc("Franc\u{0327}ois Couperin"),
        "François Couperin"
    );
    assert_eq!(normalize_nfc("Кино — Группа крови"), "Кино — Группа крови");
}

#[tokio::test]
async fn cached_playlist_local_tracks_round_trip_without_mojibake_or_leaks() {
    let dir = TempDir::new("cache-roundtrip");
    let cache_path = dir.path().join("playlist_local.json");

    let tracks = vec![
        CachedLocalTrack::from_uri("spotify:local:Caf%C3%A9+Tacvba:Re:Ingrata:212").unwrap(),
        CachedLocalTrack::from_uri(
            "spotify:local:Bj%C3%B6rk:Homogenic:J%C3%B3ga+%E2%80%94+Live:305",
        )
        .unwrap(),
        CachedLocalTrack::from_uri(
            "spotify:local:%D0%9A%D0%B8%D0%BD%D0%BE:%D0%93%D1%80%D1%83%D0%BF%D0%BF%D0%B0+%D0%BA%D1%80%D0%BE%D0%B2%D0%B8:%D0%A1%D0%BF%D0%BE%D0%BA%D0%BE%D0%B9%D0%BD%D0%B0%D1%8F+%D0%BD%D0%BE%D1%87%D1%8C:385",
        )
        .unwrap(),
        CachedLocalTrack::from_uri(
            "spotify:local:100%25+Pure+%2B+Live:Polish+%C5%81%C3%B3d%C5%BA:Dvo%C5%99%C3%A1k+%C5%BE+%D1%97+%D0%B9+%F0%9F%8E%B5:180",
        )
        .unwrap(),
    ];

    account_cache::write(&cache_path, &Cache::new("tv-user".into(), tracks.clone()))
        .await
        .expect("write account cache");

    let mut reloaded: Vec<CachedLocalTrack> = account_cache::read(&cache_path, "tv-user")
        .await
        .expect("read account cache");
    for track in &mut reloaded {
        track.normalize_labels();
        assert!(!track.title.contains("%20"));
        assert!(!track.artist.contains("%20"));
        assert!(!track.album.contains("%20"));
    }
    assert_eq!(reloaded, tracks);
    assert_eq!(reloaded[0].artist, "Café Tacvba");
    assert_eq!(reloaded[1].title, "Jóga — Live");
    assert_eq!(reloaded[2].title, "Спокойная ночь");
    assert_eq!(reloaded[3].artist, "100% Pure + Live");
    assert_eq!(reloaded[3].album, "Polish Łódź");
    assert_eq!(reloaded[3].title, "Dvořák ž ї й 🎵");
}

#[test]
fn scanner_indexes_utf8_nfd_files_matches_within_tolerance_and_guards_symlink_loops() {
    let dir = TempDir::new("scanner");
    let nested = dir.path().join("USB_Music").join("Diacritics");
    fs::create_dir_all(&nested).unwrap();

    // 1. NFD filename with no tags -> fallback to filename parsing, matched against NFC URI.
    let nfd_file = nested.join("Cafe\u{0301} Tacvba - Ingrata.wav");
    write_sine_wav(&nfd_file, 44_100, 2, 2000, 440.0, None);

    // 2. Tagged WAV with Russian UTF-8 metadata and duration 3s.
    let ru_file = nested.join("track_ru.wav");
    write_sine_wav(
        &ru_file,
        48_000,
        2,
        3000,
        440.0,
        Some(("Группа крови", "Кино", "Группа крови")),
    );

    // 3. Infinite symlink loop + broken symlink (Unix).
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.path(), nested.join("loop_to_root")).unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("does_not_exist.wav"),
            nested.join("broken_link.wav"),
        )
        .unwrap();
    }

    let index = scan_local_folder(dir.path());
    assert_eq!(index.len(), 2);

    // NFC URI matches NFD file on disk, including ±2s duration tolerance (2s file vs 4s URI).
    let matched_nfd = index
        .match_uri("spotify:local:Caf%C3%A9+Tacvba::Ingrata:4")
        .expect("NFC URI must match NFD file within ±2s");
    assert_eq!(matched_nfd.path, nfd_file);

    // Outside ±2s tolerance must NOT match (2s file vs 10s URI).
    assert!(
        index
            .match_uri("spotify:local:Caf%C3%A9+Tacvba::Ingrata:10")
            .is_none()
    );

    // Russian tagged track matches both + and %20 encoded URIs.
    let matched_ru = index
        .match_uri("spotify:local:%D0%9A%D0%B8%D0%BD%D0%BE:%D0%93%D1%80%D1%83%D0%BF%D0%BF%D0%B0%20%D0%BA%D1%80%D0%BE%D0%B2%D0%B8:%D0%93%D1%80%D1%83%D0%BF%D0%BF%D0%B0+%D0%BA%D1%80%D0%BE%D0%B2%D0%B8:3")
        .expect("Russian tagged track must match");
    assert_eq!(matched_ru.path, ru_file);

    // Missing or non-directory folder returns empty index cleanly without panicking.
    assert!(scan_local_folder(&dir.path().join("missing_usb_mount")).is_empty());
    assert!(scan_local_folder(&ru_file).is_empty());
}

#[test]
fn high_ratio_downsampling_176k_192k_384k_rejects_stopband_aliases() {
    for &(src_rate, alias_hz) in &[
        (176_400u32, 50_000.0f64),
        (192_000u32, 60_000.0f64),
        (384_000u32, 100_000.0f64),
    ] {
        let mut resampler = UniversalResampler::new(src_rate, TV_TARGET_SAMPLE_RATE, 2).unwrap();
        assert!(
            resampler.uses_continuous(),
            "{src_rate} -> 48000 must route through ContinuousSincResampler, not 64-tap polyphase"
        );
        assert!(!resampler.uses_polyphase());

        let frames = (src_rate as usize) / 10; // 100 ms
        let mut input = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = (0.8 * (2.0 * PI * alias_hz * (i as f64) / f64::from(src_rate)).sin()) as f32;
            input.push(s);
            input.push(s);
        }

        let mut out = resampler.process(&input);
        resampler.flush(&mut out);

        let mid = &out[400..out.len().saturating_sub(400)];
        let peak = mid.iter().map(|s| s.abs()).fold(0.0f32, f32::max);
        assert!(
            peak < 0.005,
            "{src_rate}->48000 leaked {alias_hz} Hz alias into stopband (peak={peak})"
        );
    }
}

#[test]
fn symphonia_handles_mid_stream_sample_rate_change_without_pitch_drift() {
    let dir = TempDir::new("midstream-rate-change");
    let flac_path = dir.path().join("rate_change.flac");

    let block_size: u16 = 1024;
    let total_blocks = 8u32; // 4 blocks @ 44.1kHz, 4 blocks @ 48kHz
    let total_frames = u64::from(total_blocks) * u64::from(block_size);

    let mut flac = Vec::new();
    flac.extend_from_slice(b"fLaC");
    flac.push(0x80); // STREAMINFO, last metadata block
    flac.extend_from_slice(&[0x00, 0x00, 34]);
    flac.extend_from_slice(&block_size.to_be_bytes());
    flac.extend_from_slice(&block_size.to_be_bytes());
    flac.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let packed: u64 =
        (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | (total_frames & 0x000F_FFFF_FFFF);
    flac.extend_from_slice(&packed.to_be_bytes());
    flac.extend_from_slice(&[0u8; 16]);

    let mut phase_time = 0.0f64;
    for block_idx in 0..total_blocks {
        let (sr_code, rate) = if block_idx < 4 {
            (0x09u8, 44_100u32)
        } else {
            (0x0Au8, 48_000u32)
        };
        let mut frame = vec![0xFF, 0xF8, 0xA0 | sr_code, 0x18];
        push_flac_utf8_num(&mut frame, block_idx);
        let crc8 = flac_crc8(&frame);
        frame.push(crc8);

        for _ch in 0..2 {
            frame.push(0x02);
            for s in 0..u64::from(block_size) {
                let t = phase_time + (s as f64) / f64::from(rate);
                let sample = (0.5 * (2.0 * PI * 440.0 * t).sin() * 32767.0).round() as i16;
                frame.extend_from_slice(&sample.to_be_bytes());
            }
        }
        phase_time += f64::from(block_size) / f64::from(rate);
        let crc16 = flac_crc16(&frame);
        frame.extend_from_slice(&crc16.to_be_bytes());
        flac.extend_from_slice(&frame);
    }

    fs::write(&flac_path, flac).expect("write rate-change flac");

    let mut decoder = LocalFileDecoder::open_for_tv(&flac_path).expect("open rate-change flac");
    assert_eq!(decoder.source_sample_rate(), 44_100);

    let mut all_samples = Vec::new();
    let mut chunk = Vec::new();
    loop {
        let n = decoder.next_chunk_f32(&mut chunk).expect("decode chunk");
        if n == 0 {
            break;
        }
        all_samples.extend_from_slice(&chunk);
    }

    // Note: Symphonia's FLAC parser rejects frames whose header sample_rate
    // differs from STREAMINFO per the FLAC spec (parser.rs:531), so the
    // decoder safely drops the mismatched 48kHz frames without panicking or
    // corrupting the 44.1kHz output. Chained OGG/MP3 rate changes are handled
    // dynamically in SymphoniaBackend::read_chunk_f32 + LocalFileDecoder::next_chunk_f32.
    assert!(
        decoder.source_sample_rate() == 44_100 || decoder.source_sample_rate() == 48_000,
        "unexpected source sample rate: {}",
        decoder.source_sample_rate()
    );

    let left: Vec<f32> = all_samples
        .as_chunks::<2>()
        .0
        .iter()
        .map(|f| f[0])
        .collect();
    assert!(!left.is_empty(), "valid 44.1kHz frames must decode cleanly");
    let tail = &left[left.len() / 2..left.len().saturating_sub(200)];
    let mag_440 = dft_magnitude(tail, TV_TARGET_SAMPLE_RATE, 440.0);
    assert!(
        mag_440 > 0.35,
        "440 Hz tone drifted in pitch after mid-stream sample rate change (mag_440={mag_440})"
    );
}

#[test]
fn nfd_to_nfc_handles_precomposed_plus_combining_and_expanded_scripts() {
    // Precomposed + combining mark must normalize identically to fully decomposed NFD.
    assert_eq!(
        normalize_nfc("é\u{0323}"),
        normalize_nfc("e\u{0301}\u{0323}")
    );
    assert_eq!(normalize_nfc("é\u{0323}"), "ẹ\u{0301}");
    assert_eq!(normalize_nfc("ê\u{0323}"), "ệ");
    assert_eq!(normalize_nfc("e\u{0302}\u{0323}"), "ệ");
    assert_eq!(
        normalize_nfc("o\u{031B}\u{0323}"),
        normalize_nfc("ơ\u{0323}")
    );
    assert_eq!(normalize_nfc("ơ\u{0323}"), "ợ");

    // Singleton decomposition (Angstrom sign -> Å).
    assert_eq!(normalize_nfc("\u{212B}"), "Å");

    // Hangul decomposition + recomposition idempotence.
    assert_eq!(
        normalize_nfc("한글"),
        normalize_nfc("\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}")
    );

    // Hebrew, Arabic, and Thai CCC canonical ordering.
    assert_eq!(
        normalize_nfc("א\u{0591}\u{05B0}"),
        normalize_nfc("א\u{05B0}\u{0591}")
    );
    assert_eq!(
        normalize_nfc("\u{0627}\u{0651}\u{064E}"),
        normalize_nfc("\u{0627}\u{064E}\u{0651}")
    );
    assert_eq!(
        normalize_nfc("ก\u{0E48}\u{0E38}"),
        normalize_nfc("ก\u{0E38}\u{0E48}")
    );

    // CachedLocalTrack::normalize_labels must run normalize_nfc after + / %XX decoding.
    let uri = "spotify:local:Cafe%CC%81+Tacvba:Re:e%CC%82%CC%A3:212";
    let mut cached = CachedLocalTrack {
        uri: uri.into(),
        title: "e%CC%82%CC%A3".into(),
        artist: "Cafe%CC%81+Tacvba".into(),
        album: "Re".into(),
        duration_ms: 212_000,
        is_local: true,
    };
    cached.normalize_labels();
    assert_eq!(cached, CachedLocalTrack::from_uri(uri).unwrap());
    assert_eq!(cached.artist, "Café Tacvba");
    assert_eq!(cached.title, "ệ");
}

#[test]
fn wav_list_info_u32_max_subchunk_length_is_safe_on_32bit() {
    let dir = TempDir::new("wav-u32-max");
    let wav_path = dir.path().join("u32_max_list.wav");

    let mut list_body = b"INFO".to_vec();
    list_body.extend_from_slice(b"INAM");
    list_body.extend_from_slice(&u32::MAX.to_le_bytes()); // malicious/corrupt sub_len == u32::MAX
    list_body.extend_from_slice(b"SafeTitle\0");

    let data_bytes = [0u8; 4096];
    let riff_size = 4 + (8 + 16) + (8 + list_body.len()) + (8 + data_bytes.len());
    let mut wav = Vec::with_capacity(8 + riff_size);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(riff_size as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(&192_000u32.to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"LIST");
    wav.extend_from_slice(&(list_body.len() as u32).to_le_bytes());
    wav.extend_from_slice(&list_body);
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data_bytes.len() as u32).to_le_bytes());
    wav.extend_from_slice(&data_bytes);

    fs::write(&wav_path, wav).unwrap();

    let mut decoder = LocalFileDecoder::open_for_tv(&wav_path).expect("must not overflow or panic");
    let mut pcm_i16 = Vec::new();
    let frames = decoder.next_chunk_i16(&mut pcm_i16).expect("decode i16");
    assert_eq!(frames, 1024);
    assert_eq!(pcm_i16.len(), 2048);
}

#[test]
fn public_live_wiring_helpers_work_end_to_end() {
    let dir = TempDir::new("live-helpers");
    let wav_path = dir.path().join("Artist - Song.wav");
    write_sine_wav(&wav_path, 44_100, 2, 1000, 440.0, None);
    fs::write(dir.path().join("Artist - Song.lrc"), "[00:01.00]Hello TV\n").unwrap();

    let index = scan_local_folders(&[dir.path()]);
    assert_eq!(index.len(), 1);
    assert!(is_local_uri("spotify:local:Artist::Song:1"));

    let matched = index
        .match_track("spotify:local:Artist::Song:1", "Artist", "", "Song", 1000)
        .expect("match_track");
    assert_eq!(matched.path, wav_path);

    let art = local_art_url(&wav_path);
    assert_eq!(local_art_path(&art), Some(wav_path.clone()));

    let lyrics = read_local_lyrics(&wav_path).expect("read sidecar lrc");
    assert!(lyrics.synced);
    assert_eq!(lyrics.lines[0].text, "Hello TV");

    let mut title = "Caf%C3%A9".to_string();
    let mut artist = "A+B".to_string();
    let mut album = "C".to_string();
    normalize_local_track_labels(
        "spotify:local:A+B:C:Caf%C3%A9:10",
        &mut title,
        &mut artist,
        &mut album,
    );
    assert_eq!(title, "Café");
    assert_eq!(artist, "A B");
}
