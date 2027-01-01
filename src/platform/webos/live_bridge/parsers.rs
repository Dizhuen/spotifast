//! Spotify Web API & librespot metadata JSON/HTML parsers.

use crate::platform::webos::local_files::{self, CachedLocalTrack};
use std::collections::HashSet;
use std::fmt::Write;

use librespot_core::SpotifyUri;
use serde_json::Value;

use super::covers::normalize_spotify_image_url;
use super::types::{LiveCardItem, LiveItemKind, LiveSearchResults, LiveTrackItem};

pub(super) fn first_image_url(val: &Value) -> Option<String> {
    val.get("images")
        .and_then(Value::as_array)
        .and_then(|arr| {
            // Prefer the largest available image (typically 640x640) for sharp full-screen artwork.
            arr.iter()
                .max_by_key(|img| img.get("width").and_then(Value::as_u64).unwrap_or(0))
                .or_else(|| arr.first())
                .or_else(|| arr.last())
        })
        .and_then(|img| img.get("url"))
        .and_then(Value::as_str)
        .and_then(normalize_spotify_image_url)
}

pub(super) fn join_artists(val: &Value) -> String {
    val.get("artists")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

pub(super) fn parse_track_object(track: &Value) -> Option<LiveTrackItem> {
    let uri = track.get("uri").and_then(Value::as_str)?.to_string();
    let mut title = track.get("name").and_then(Value::as_str)?.to_string();
    let mut artist = join_artists(track);
    let mut album = track
        .get("album")
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if local_files::is_local_uri(&uri) {
        let mut local = CachedLocalTrack {
            uri: uri.clone(),
            title,
            artist,
            album,
            duration_ms: track
                .get("duration_ms")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            is_local: true,
        };
        local.normalize_labels();
        title = local.title;
        artist = local.artist;
        album = local.album;
    }
    let duration_ms = track
        .get("duration_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    let image_url = track.get("album").and_then(first_image_url);
    Some(LiveTrackItem {
        uri,
        title,
        artist,
        album,
        duration_ms,
        image_url,
    })
}

pub(super) fn parse_saved_tracks(val: &Value) -> Vec<LiveTrackItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            if let Some(track_obj) = item.get("track").or_else(|| item.get("item"))
                && let Some(track) = parse_track_object(track_obj)
            {
                out.push(track);
            }
        }
    }
    out
}

pub(super) fn parse_playlists(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Плейлист");
            let owner = item
                .get("owner")
                .and_then(|o| o.get("display_name").or_else(|| o.get("id")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Плейлист");
            let total = item
                .get("tracks")
                .or_else(|| item.get("items"))
                .and_then(|t| t.get("total"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let uri = item
                .get("uri")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or_else(|| format!("spotify:playlist:{id}"), ToOwned::to_owned);
            let subtitle = if total > 0 {
                format!("{owner} • {total} треков")
            } else {
                owner.to_string()
            };
            out.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle,
                image_url: first_image_url(item),
                kind: LiveItemKind::Playlist,
            });
        }
    }
    out
}

pub(super) fn parse_saved_albums(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            let Some(album) = item.get("album") else {
                continue;
            };
            let Some(id) = album.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = album.get("name").and_then(Value::as_str) else {
                continue;
            };
            let artist = join_artists(album);
            let uri = album
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle: if artist.is_empty() {
                    "Альбом".to_string()
                } else {
                    artist
                },
                image_url: first_image_url(album),
                kind: LiveItemKind::Album,
            });
        }
    }
    out
}

pub(super) fn parse_followed_artists(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val
        .get("artists")
        .and_then(|a| a.get("items"))
        .and_then(Value::as_array)
    {
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let uri = item
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle: "Исполнитель".to_string(),
                image_url: first_image_url(item),
                kind: LiveItemKind::Artist,
            });
        }
    }
    out
}

pub(super) fn playlist_image_from_attrs(
    attrs: &librespot_metadata::playlist::attribute::PlaylistAttributes,
) -> Option<String> {
    let direct_picture_size = attrs
        .picture_sizes
        .iter()
        .filter_map(|p| normalize_spotify_image_url(&p.url))
        .find(|url| !url.contains("mosaic.scdn.co"));
    let raw_picture = (!attrs.picture.is_empty()).then(|| {
        let mut hex = String::with_capacity(attrs.picture.len() * 2);
        for b in &attrs.picture {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        format!("https://i.scdn.co/image/{hex}")
    });
    let mosaic_picture = attrs
        .picture_sizes
        .iter()
        .filter_map(|p| normalize_spotify_image_url(&p.url))
        .next();
    direct_picture_size.or(raw_picture).or(mosaic_picture)
}

pub(super) fn format_playlist_owner(owner: &str) -> &str {
    let trimmed = owner.trim();
    if trimmed.is_empty() {
        "Плейлист"
    } else if trimmed == "spotify" {
        "Spotify"
    } else {
        trimmed
    }
}

pub(super) fn parse_recently_played_cards(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let Some(items) = val.get("items").and_then(Value::as_array) else {
        return out;
    };
    for entry in items {
        let Some(track) = entry.get("track") else {
            continue;
        };
        let Some(album) = track.get("album") else {
            continue;
        };
        let Some(id) = album.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = album.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let uri = album
            .get("uri")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("spotify:album:{id}"));
        let artist = track
            .get("artists")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        out.push(LiveCardItem {
            id: id.to_string(),
            uri,
            title: name.to_string(),
            subtitle: artist,
            image_url: first_image_url(album),
            kind: LiveItemKind::Album,
        });
        if out.len() >= 12 {
            break;
        }
    }
    out
}

pub(super) fn parse_tracks_array(val: &Value) -> Vec<LiveTrackItem> {
    let Some(items) = val.get("items").and_then(Value::as_array) else {
        return Vec::new();
    };
    items.iter().filter_map(parse_track_object).collect()
}

pub(super) fn parse_new_releases_web(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    let Some(items) = val
        .get("albums")
        .and_then(|a| a.get("items"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for album in items {
        let Some(id) = album.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = album.get("name").and_then(Value::as_str) else {
            continue;
        };
        let uri = album
            .get("uri")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("spotify:album:{id}"));
        let artist = album
            .get("artists")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let year = album
            .get("release_date")
            .and_then(Value::as_str)
            .map(|d| d.chars().take(4).collect::<String>())
            .unwrap_or_default();
        let subtitle = if !artist.is_empty() && !year.is_empty() {
            format!("{artist} · {year}")
        } else if !artist.is_empty() {
            artist
        } else {
            year
        };
        out.push(LiveCardItem {
            id: id.to_string(),
            uri,
            title: name.to_string(),
            subtitle,
            image_url: first_image_url(album),
            kind: LiveItemKind::Album,
        });
    }
    out
}

/// Strips HTML tags (such as `<a href=spotify:playlist:...>Text</a>`) and decodes
/// common HTML entities in Spotify playlist descriptions, matching desktop `util::strip_html`.
pub(crate) fn strip_html_description(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut inside_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => inside_tag = true,
            '>' => inside_tag = false,
            _ if !inside_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = out
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&#x2F;", "/")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Converts `spotify:track:<id>` into `spotify:station:track:<id>` (desktop `util::station_for`).
pub(crate) fn station_uri_for_track(track_uri: &str) -> Option<String> {
    let id = track_uri.strip_prefix("spotify:track:")?;
    if id.is_empty() {
        return None;
    }
    Some(format!("spotify:station:track:{id}"))
}

/// Exact copy of desktop `session_reads::seed_first`: places the seed track URI
/// first exactly once, followed by the rest of Spotify's station tracks in order.
pub(crate) fn seed_first_uris(station: &str, uris: Vec<SpotifyUri>) -> Vec<SpotifyUri> {
    let seed = station
        .strip_prefix("spotify:station:track:")
        .filter(|id| !id.is_empty())
        .and_then(|id| SpotifyUri::from_uri(&format!("spotify:track:{id}")).ok());
    let Some(seed) = seed else {
        return uris;
    };
    let seed_uri = seed.to_uri();
    let mut ordered = Vec::with_capacity(uris.len() + 1);
    ordered.push(seed);
    ordered.extend(uris.into_iter().filter(|u| u.to_uri() != seed_uri));
    ordered
}

// Exact copy of desktop `session_reads::station` using `spclient().get_context(station)`
// + unique track URI/GID extraction + `seed_first` + concurrent session metadata resolution.

pub(super) fn parse_artists_array(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    if let Some(items) = val.get("items").and_then(Value::as_array) {
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let uri = item
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            out.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle: "Исполнитель".to_string(),
                image_url: first_image_url(item),
                kind: LiveItemKind::Artist,
            });
        }
    }
    out
}

pub(super) fn classify_discography_release(
    group: &str,
    name: &str,
    total_tracks: u64,
) -> &'static str {
    let name_lower = name.to_lowercase();
    let looks_like_ep = name_lower.ends_with(" ep")
        || name_lower.contains("(ep)")
        || name_lower.contains("[ep]")
        || name_lower.contains("- ep")
        || name_lower.contains("mini-album")
        || name_lower.contains("mini album")
        || name_lower.contains("мини-альбом");
    match group {
        "single" => {
            if (2..=6).contains(&total_tracks) || looks_like_ep {
                "Мини-альбом"
            } else {
                "Сингл"
            }
        }
        "compilation" => "Сборник",
        _ => {
            if looks_like_ep {
                "Мини-альбом"
            } else {
                "Альбом"
            }
        }
    }
}

// Fetches an artist's full discography (albums, singles/EPs, mini-albums, compilations)
// directly via zero-quota `librespot` session metadata (`spclient`), bypassing the
// Feb 2026 Spotify Web API Dev Mode `limit=10` cap and 400/429 errors.

pub(super) fn parse_artist_discography(val: &Value) -> Vec<LiveCardItem> {
    let mut out = Vec::new();
    let Some(items) = val.get("items").and_then(Value::as_array) else {
        return out;
    };
    let mut seen = HashSet::new();
    for album in items {
        let Some(id) = album.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(name) = album.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(name.to_lowercase()) {
            continue;
        }
        let uri = album
            .get("uri")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let year = album
            .get("release_date")
            .and_then(Value::as_str)
            .map(|d| d.chars().take(4).collect::<String>())
            .unwrap_or_default();
        let total_tracks = album
            .get("total_tracks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let name_lower = name.to_lowercase();
        let looks_like_ep = name_lower.ends_with(" ep")
            || name_lower.contains("(ep)")
            || name_lower.contains("[ep]")
            || name_lower.contains("- ep")
            || name_lower.contains("mini-album")
            || name_lower.contains("mini album")
            || name_lower.contains("мини-альбом");
        let kind_label = match album
            .get("album_group")
            .or_else(|| album.get("album_type"))
            .and_then(Value::as_str)
        {
            Some("single") => {
                if (2..=6).contains(&total_tracks) || looks_like_ep {
                    "Мини-альбом"
                } else {
                    "Сингл"
                }
            }
            Some("compilation") => "Сборник",
            _ => {
                if looks_like_ep {
                    "Мини-альбом"
                } else {
                    "Альбом"
                }
            }
        };
        let subtitle = if year.is_empty() {
            kind_label.to_string()
        } else {
            format!("{year} · {kind_label}")
        };
        out.push(LiveCardItem {
            id: id.to_string(),
            uri,
            title: name.to_string(),
            subtitle,
            image_url: first_image_url(album),
            kind: LiveItemKind::Album,
        });
    }
    out
}

pub(super) fn parse_search_results(query: &str, val: &Value) -> LiveSearchResults {
    let mut tracks = Vec::new();
    if let Some(items) = val
        .get("tracks")
        .and_then(|t| t.get("items"))
        .and_then(Value::as_array)
    {
        for item in items {
            if let Some(tr) = parse_track_object(item) {
                tracks.push(tr);
            }
        }
    }
    let artists = val
        .get("artists")
        .map(parse_artists_array)
        .unwrap_or_default();
    let mut albums = Vec::new();
    if let Some(items) = val
        .get("albums")
        .and_then(|a| a.get("items"))
        .and_then(Value::as_array)
    {
        for album in items {
            let Some(id) = album.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(name) = album.get("name").and_then(Value::as_str) else {
                continue;
            };
            let uri = album
                .get("uri")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let artist = join_artists(album);
            let year = album
                .get("release_date")
                .and_then(Value::as_str)
                .map(|d| d.chars().take(4).collect::<String>())
                .unwrap_or_default();
            let subtitle = match (year.is_empty(), artist.is_empty()) {
                (false, false) => format!("{year} · {artist}"),
                (true, false) => artist,
                (false, true) => format!("{year} · Альбом"),
                (true, true) => "Альбом".to_string(),
            };
            albums.push(LiveCardItem {
                id: id.to_string(),
                uri,
                title: name.to_string(),
                subtitle,
                image_url: first_image_url(album),
                kind: LiveItemKind::Album,
            });
        }
    }
    let playlists = val
        .get("playlists")
        .map(parse_playlists)
        .unwrap_or_default();
    LiveSearchResults {
        query: query.to_string(),
        loading: false,
        error: None,
        tracks,
        artists,
        albums,
        playlists,
    }
}

pub(super) fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => {
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

pub(super) fn format_ru_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}
