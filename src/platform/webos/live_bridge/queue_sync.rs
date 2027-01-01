//! Queue windowing, shuffle ordering, liked-track merge, and metadata cache helpers.

use super::*;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Instant;

use super::types::LiveTrackItem;
use librespot_core::SpotifyUri;
use librespot_core::session::Session;
use librespot_metadata::{Metadata, Track as SessionTrack};

pub(super) fn connect_play_window(uris: &[String], start_index: usize) -> (&[String], usize) {
    if uris.len() <= CONNECT_MAX_URIS {
        return (uris, start_index.min(uris.len().saturating_sub(1)));
    }
    let start = start_index.min(uris.len().saturating_sub(1));
    let end = (start + CONNECT_MAX_URIS).min(uris.len());
    (&uris[start..end], 0)
}

/// Merges a fresh page-0 prefix of `/me/tracks?limit=50` with previously cached
/// Liked Songs so restarts reuse all 800+ cached tracks with zero extra API calls
/// when unchanged, and cleanly prepend any newly liked songs without losing the tail.
pub(super) fn merge_liked_tracks_prefix(
    existing: &[LiveTrackItem],
    page0: Vec<LiveTrackItem>,
    server_total: usize,
) -> (Vec<LiveTrackItem>, bool) {
    if existing.is_empty() {
        let complete = server_total > 0 && page0.len() >= server_total;
        return (page0, complete);
    }
    if existing.len() == server_total
        && existing.first().map(|t| t.uri.as_str()) == page0.first().map(|t| t.uri.as_str())
    {
        return (existing.to_vec(), true);
    }
    let mut seen: HashSet<String> = HashSet::with_capacity(page0.len() + existing.len());
    let mut merged = Vec::with_capacity(page0.len() + existing.len());
    for tr in page0 {
        if seen.insert(tr.uri.clone()) {
            merged.push(tr);
        }
    }
    let mut overlapped = false;
    for tr in existing {
        if seen.contains(&tr.uri) {
            overlapped = true;
            continue;
        }
        if seen.insert(tr.uri.clone()) {
            merged.push(tr.clone());
        }
    }
    if server_total > 0 && merged.len() > server_total {
        merged.truncate(server_total);
    }
    let complete = overlapped && server_total > 0 && merged.len() >= server_total;
    (merged, complete)
}

pub(super) fn now_unix_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(super) fn liked_cache_is_fresh(refreshed_at: i64, now_secs: i64) -> bool {
    refreshed_at > 0 && (0..LIKED_CACHE_FRESH_SECS).contains(&now_secs.saturating_sub(refreshed_at))
}

pub(super) fn liked_collection_uri(account_id: Option<&str>) -> Option<String> {
    account_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| format!("spotify:user:{id}:collection"))
}

pub(super) async fn fetch_track_metadata_via_session(
    session: &Session,
    uri_str: &str,
) -> Option<LiveTrackItem> {
    let parsed = SpotifyUri::from_uri(uri_str).ok()?;
    let tr = SessionTrack::get(session, &parsed).await.ok()?;
    let artists = tr
        .artists
        .iter()
        .map(|a| a.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let img = tr
        .album
        .covers
        .first()
        .map(|c| format!("https://i.scdn.co/image/{}", c.id));
    Some(LiveTrackItem {
        uri: uri_str.to_string(),
        title: tr.name,
        artist: artists,
        album: tr.album.name,
        duration_ms: tr.duration.max(0) as u32,
        image_url: img,
    })
}

// Returns `true` when `title` is empty or still holds a raw Spotify URI
// (`spotify:track:...` / `spotify:episode:...`) instead of a human title.

pub(super) struct QueueShufflePending {
    pub(super) current_uri: Option<String>,
    pub(super) context_uris: Vec<String>,
    pub(super) at: Instant,
}

impl QueueShufflePending {
    pub(super) fn is_stale_response(
        &self,
        current_uri: Option<&str>,
        next_uris: &[String],
    ) -> bool {
        if self.at.elapsed() >= QUEUE_PLAYBACK_HOLD {
            return false;
        }
        if current_uri != self.current_uri.as_deref() {
            return false;
        }
        next_uris.len() == self.context_uris.len()
            && next_uris
                .iter()
                .map(String::as_str)
                .eq(self.context_uris.iter().map(String::as_str))
    }
}

pub(super) fn cache_resolved_track(
    cache: &Mutex<HashMap<String, LiveTrackItem>>,
    item: LiveTrackItem,
) {
    if item.uri.is_empty() || is_unresolved_track_title(&item.title, &item.uri) {
        return;
    }
    let mut g = cache.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() >= MAX_RESOLVED_TRACK_CACHE && !g.contains_key(&item.uri) {
        let to_remove: Vec<String> = g.keys().take(256).cloned().collect();
        for k in to_remove {
            g.remove(&k);
        }
    }
    g.insert(item.uri.clone(), item);
}

pub fn shuffle_tracks_vec(
    tracks: &[LiveTrackItem],
    anchor_index: Option<usize>,
) -> Vec<LiveTrackItem> {
    if tracks.len() <= 1 {
        return tracks.to_vec();
    }
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    let mut seed = RandomState::new().build_hasher().finish();
    if let Ok(dur) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        seed ^= dur.as_nanos() as u64;
    }
    let mut next_u64 = move || -> u64 {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        seed ^ (seed >> 32)
    };

    let mut out = Vec::with_capacity(tracks.len());
    if let Some(anchor) = anchor_index {
        let clamped = anchor.min(tracks.len() - 1);
        out.push(tracks[clamped].clone());
        let mut rest: Vec<LiveTrackItem> = tracks
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != clamped)
            .map(|(_, t)| t.clone())
            .collect();
        for i in (1..rest.len()).rev() {
            let j = (next_u64() as usize) % (i + 1);
            rest.swap(i, j);
        }
        out.extend(rest);
    } else {
        out.extend_from_slice(tracks);
        for i in (1..out.len()).rev() {
            let j = (next_u64() as usize) % (i + 1);
            out.swap(i, j);
        }
    }
    out
}
