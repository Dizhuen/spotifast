use super::nfc::normalize_nfc;
use super::*;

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
pub(super) fn canonical_match_text(text: &str) -> String {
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
