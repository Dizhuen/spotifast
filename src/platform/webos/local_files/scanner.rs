use super::decoder::{SymphoniaBackend, WavBackend, has_riff_wave_magic};
use super::uri::{canonical_match_text, format_local_uri, parse_local_uri};
use super::*;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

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
