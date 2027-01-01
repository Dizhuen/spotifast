use super::*;
use std::path::Path;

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
        normalize_nfc("W\u{0300}W\u{0301}W\u{0308}Y\u{0300}A\u{030C}I\u{030C}O\u{030C}U\u{030C}"),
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
