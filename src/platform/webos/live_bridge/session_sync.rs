//! Zero-quota librespot session catalog, home shelves, radio, and discography sync.

use super::*;
use crate::platform::webos::local_files::{self, CachedLocalTrack};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use librespot_core::session::Session;
use librespot_core::{SpotifyId, SpotifyUri};
use librespot_metadata::{Album as SessionAlbum, Artist as SessionArtist, Metadata};
use serde_json::Value;

use super::covers::normalize_spotify_image_url;
use super::parsers::*;
use super::queue_sync::liked_collection_uri;
use super::transport::QuotaTransport;
use super::types::*;
use crate::platform::webos::log_server;

pub(super) async fn sync_playlists_from_session(
    session: &Session,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
    account_id: Option<&str>,
) {
    use librespot_metadata::Playlist as SessionPlaylist;
    use librespot_metadata::playlist::attribute::PlaylistAttributes;
    use librespot_protocol::playlist4_external::SelectedListContent;
    use protobuf::Message as _;

    let mut slots: Vec<Option<LiveCardItem>> = Vec::new();
    let mut unresolved: Vec<(usize, String)> = Vec::new();
    let mut seen_rootlist_ids: HashSet<String> = HashSet::new();
    let mut from = 0usize;
    let mut pages = 0usize;
    let mut raw_items = 0usize;
    let mut skipped_gone = 0usize;

    loop {
        let bytes = match session.spclient().get_rootlist(from, Some(500)).await {
            Ok(b) => b,
            Err(e) => {
                log_server::push_log(
                    "WARN",
                    &format!("[LIVE] Session rootlist playlist sync failed: {e}"),
                );
                break;
            }
        };
        let Ok(resp) = SelectedListContent::parse_from_bytes(&bytes) else {
            break;
        };
        let total_len = resp
            .has_length()
            .then(|| usize::try_from(resp.length()).unwrap_or(0));
        let Some(contents) = resp.contents.into_option() else {
            break;
        };
        pages += 1;
        let page_len = contents.items.len();
        raw_items += page_len;
        let more = (contents.truncated() || total_len.is_some_and(|t| from + page_len < t))
            && page_len > 0;
        for (idx, item) in contents.items.iter().enumerate() {
            let Some(id) = item
                .uri()
                .trim()
                .strip_prefix("spotify:playlist:")
                .or_else(|| {
                    item.uri()
                        .trim()
                        .strip_prefix("spotify:user:")
                        .and_then(|rest| rest.split_once(":playlist:"))
                        .map(|(_, pid)| pid)
                })
            else {
                continue;
            };
            let id = id.split('?').next().unwrap_or(id).trim();
            if id.is_empty() || !seen_rootlist_ids.insert(id.to_string()) {
                continue;
            }
            let meta_opt = contents.meta_items.get(idx);
            if let Some(meta) = meta_opt
                && matches!(meta.status_code(), 404 | 410)
            {
                skipped_gone += 1;
                continue;
            }
            let inline_card = meta_opt.and_then(|meta| {
                if !matches!(meta.status_code(), 0 | 200) {
                    return None;
                }
                let attrs = PlaylistAttributes::try_from(&*meta.attributes).ok()?;
                let name = attrs.name.trim();
                if name.is_empty() {
                    return None;
                }
                let owner_label = format_playlist_owner(meta.owner_username());
                let track_count = if meta.has_length() {
                    meta.length().max(0) as u64
                } else {
                    0
                };
                let subtitle = if track_count > 0 {
                    format!("{owner_label} • {track_count} треков")
                } else {
                    owner_label.to_string()
                };
                Some(LiveCardItem {
                    id: id.to_string(),
                    uri: format!("spotify:playlist:{id}"),
                    title: name.to_string(),
                    subtitle,
                    image_url: playlist_image_from_attrs(&attrs),
                    kind: LiveItemKind::Playlist,
                })
            });
            let slot_idx = slots.len();
            if let Some(card) = inline_card {
                slots.push(Some(card));
            } else {
                slots.push(None);
                unresolved.push((slot_idx, id.to_string()));
            }
        }
        if !more {
            break;
        }
        from += page_len;
    }

    // Resolve rootlist playlists whose inline meta_items were missing, empty, or non-200
    // (common for Blend, collaborative, shared/private, and personalized playlists) via
    // zero-quota header-only SessionPlaylist::get_range(0, 0).
    let mut resolved_via_header = 0usize;
    if !unresolved.is_empty() {
        const MAX_CONCURRENT_HEADERS: usize = 8;
        let semaphore = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_HEADERS));
        let mut join_set = tokio::task::JoinSet::new();
        for (slot_idx, pid) in unresolved {
            let sess = session.clone();
            let sem = Arc::clone(&semaphore);
            join_set.spawn(async move {
                let _permit = sem.acquire_owned().await.ok()?;
                let sp_id = SpotifyId::from_base62(&pid).ok()?;
                let uri = SpotifyUri::Playlist {
                    id: sp_id,
                    user: None,
                };
                let pl = SessionPlaylist::get_range(&sess, &uri, 0, 0).await.ok()?;
                let name = pl.attributes.name.trim();
                let title = if name.is_empty() {
                    "Плейлист".to_string()
                } else {
                    name.to_string()
                };
                let owner_raw = match &pl.id {
                    SpotifyUri::Playlist {
                        user: Some(user), ..
                    } => user.as_str(),
                    _ => "",
                };
                let owner_label = format_playlist_owner(owner_raw);
                let track_count = u64::try_from(pl.length).unwrap_or(0);
                let subtitle = if track_count > 0 {
                    format!("{owner_label} • {track_count} треков")
                } else {
                    owner_label.to_string()
                };
                Some((
                    slot_idx,
                    LiveCardItem {
                        id: pid.clone(),
                        uri: format!("spotify:playlist:{pid}"),
                        title,
                        subtitle,
                        image_url: playlist_image_from_attrs(&pl.attributes),
                        kind: LiveItemKind::Playlist,
                    },
                ))
            });
        }
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(res) = join_set.join_next().await {
                if let Ok(Some((slot_idx, card))) = res
                    && let Some(slot) = slots.get_mut(slot_idx)
                {
                    *slot = Some(card);
                    resolved_via_header += 1;
                }
            }
        })
        .await;
    }

    let mut mapped: Vec<LiveCardItem> = slots.into_iter().flatten().collect();
    if mapped.is_empty() {
        log_server::push_log(
            "INFO",
            &format!(
                "[LIVE] Session rootlist returned 0 playlists (pages={pages}, raw_items={raw_items}, skipped_gone={skipped_gone})"
            ),
        );
        return;
    }

    let count = mapped.len();
    let liked_uri =
        liked_collection_uri(account_id).unwrap_or_else(|| "spotify:collection:tracks".to_string());
    // Grab Arc handles briefly under lock and deduplicate in O(P) outside the mutex.
    let (existing_playlists, existing_top_artists, saved_total) = {
        let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        (
            Arc::clone(&g.playlists),
            Arc::clone(&g.home_top_artists),
            g.saved_tracks_total.max(g.saved_tracks.len()),
        )
    };

    let mut existing_images: HashMap<&str, &str> = HashMap::with_capacity(existing_playlists.len());
    for e in existing_playlists.iter() {
        if let Some(ref img) = e.image_url
            && (!img.contains("mosaic.scdn.co")
                || !img
                    .split("mosaic.scdn.co/")
                    .nth(1)
                    .unwrap_or("")
                    .contains(':'))
        {
            existing_images.insert(e.id.as_str(), img.as_str());
        }
    }

    let mut combined = Vec::with_capacity(mapped.len() + existing_playlists.len() + 1);
    let mut seen_ids: HashMap<String, usize> =
        HashMap::with_capacity(mapped.len() + existing_playlists.len() + 1);
    combined.push(LiveCardItem {
        id: "liked".to_string(),
        uri: liked_uri.clone(),
        title: "Любимые треки".to_string(),
        subtitle: format!("{saved_total} треков"),
        image_url: None,
        kind: LiveItemKind::LikedSongs,
    });
    seen_ids.insert("liked".to_string(), 0);

    for mut pl in mapped.drain(..) {
        if pl.image_url.is_none() {
            pl.image_url = existing_images
                .get(pl.id.as_str())
                .map(|url| (*url).to_string());
        }
        if !seen_ids.contains_key(&pl.id) {
            let idx = combined.len();
            seen_ids.insert(pl.id.clone(), idx);
            combined.push(pl);
        }
    }
    for existing in existing_playlists.iter() {
        if existing.kind != LiveItemKind::LikedSongs && !seen_ids.contains_key(&existing.id) {
            let idx = combined.len();
            seen_ids.insert(existing.id.clone(), idx);
            combined.push(existing.clone());
        }
    }

    let mut home_cards: Vec<LiveCardItem> = combined
        .iter()
        .filter(|p| p.kind != LiveItemKind::LikedSongs)
        .take(8)
        .cloned()
        .collect();
    let mut home_uris: HashSet<String> = home_cards.iter().map(|c| c.uri.clone()).collect();
    for artist in existing_top_artists.iter() {
        if home_cards.len() >= 8 {
            break;
        }
        if home_uris.insert(artist.uri.clone()) {
            home_cards.push(artist.clone());
        }
    }

    let combined_arc = Arc::new(combined);
    let home_cards_arc = (!home_cards.is_empty()).then(|| Arc::new(home_cards));
    update_snapshot(snapshot, on_change, |s| {
        s.playlists = combined_arc;
        if let Some(hc) = home_cards_arc {
            s.home_cards = hc;
        }
    });
    log_server::push_log(
        "INFO",
        &format!(
            "[LIVE] Synced {count} playlists via librespot session rootlist (pages={pages}, raw_items={raw_items}, resolved_header={resolved_via_header}, skipped_gone={skipped_gone}, 0 Web API quota)"
        ),
    );
}

pub(super) async fn sync_home_shelves_from_session(
    http: &reqwest::Client,
    session: &Session,
    web_token: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
) {
    const ENDPOINT: &str = "https://api-partner.spotify.com/pathfinder/v2/query";
    const MADE_FOR_YOU: &str = "spotify:section:0JQ5DAUnp4wcj0bCb3wh3S";
    const TOP_MIXES: &str = "spotify:section:0JQ5DAnM3wGh0gz1MXnu89";
    const HOME_HASH: &str = "eb3fba2d388cf4fc4d696b1757a58584e9538a3b515ea742e9cc9465807340be";
    const WHATS_NEW_HASH: &str = "d889c8c936ab192af8ced595427f5ba2acdf63478fdc0a181c8d477f8322630e";
    const UNSUPPORTED_DJ_URI: &str = "spotify:playlist:37i9dQZF1EYkqdzj48dyYq";

    let Ok(auth_tok) = session.login5().auth_token().await else {
        return;
    };
    let Ok(client_token) = session.spclient().client_token().await else {
        return;
    };
    let country = session.country();
    let tz = jiff::tz::TimeZone::system();
    let timezone = tz.iana_name().unwrap_or("UTC");

    let fetch_home_section = |section_uri: &'static str, fallback_sub: &'static str| {
        let http = http.clone();
        let token = auth_tok.access_token.clone();
        let ctok = client_token.clone();
        let country = country.clone();
        let tz_str = timezone.to_string();
        let sp_t = web_token.to_string();
        async move {
            let body = serde_json::json!({
                "operationName": "homeSection",
                "variables": {
                    "uri": section_uri,
                    "country": country,
                    "timeZone": tz_str,
                    "sp_t": sp_t,
                    "sectionItemsLimit": 20,
                    "sectionItemsOffset": 0
                },
                "extensions": {"persistedQuery": {"version": 1, "sha256Hash": HOME_HASH}}
            });
            let Ok(resp) = http
                .post(ENDPOINT)
                .bearer_auth(&token)
                .header("client-token", &ctok)
                .json(&body)
                .send()
                .await
            else {
                return Vec::new();
            };
            if !resp.status().is_success() {
                return Vec::new();
            }
            let Ok(val) = resp.json::<Value>().await else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            let Some(sections) = val
                .pointer("/data/homeSections/sections")
                .and_then(Value::as_array)
            else {
                return out;
            };
            for sec in sections {
                let Some(items) = sec.pointer("/sectionItems/items").and_then(Value::as_array)
                else {
                    continue;
                };
                for item in items {
                    let Some(data) = item.pointer("/content/data") else {
                        continue;
                    };
                    if data.get("__typename").and_then(Value::as_str) != Some("Playlist") {
                        continue;
                    }
                    let Some(uri) = data.get("uri").and_then(Value::as_str) else {
                        continue;
                    };
                    if uri == UNSUPPORTED_DJ_URI {
                        continue;
                    }
                    let Some(id) = uri.strip_prefix("spotify:playlist:") else {
                        continue;
                    };
                    if !seen.insert(id.to_string()) {
                        continue;
                    }
                    let Some(name) = data.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let desc = data
                        .get("description")
                        .and_then(Value::as_str)
                        .map(strip_html_description)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| fallback_sub.to_string());
                    let img = data
                        .pointer("/images/items/0/sources/0/url")
                        .and_then(Value::as_str)
                        .and_then(normalize_spotify_image_url);
                    out.push(LiveCardItem {
                        id: id.to_string(),
                        uri: uri.to_string(),
                        title: name.to_string(),
                        subtitle: desc,
                        image_url: img,
                        kind: LiveItemKind::Playlist,
                    });
                }
            }
            out
        }
    };

    let fetch_new_releases = {
        let http = http.clone();
        let token = auth_tok.access_token.clone();
        let ctok = client_token.clone();
        async move {
            let body = serde_json::json!({
                "operationName": "queryWhatsNewFeed",
                "variables": {
                    "offset": 0,
                    "limit": 20,
                    "onlyUnPlayedItems": false,
                    "includedContentTypes": ["ALBUM"],
                    "includeEpisodeContentRatingsV2": false
                },
                "extensions": {"persistedQuery": {"version": 1, "sha256Hash": WHATS_NEW_HASH}}
            });
            let Ok(resp) = http
                .post(ENDPOINT)
                .bearer_auth(&token)
                .header("client-token", &ctok)
                .json(&body)
                .send()
                .await
            else {
                return Vec::new();
            };
            if !resp.status().is_success() {
                return Vec::new();
            }
            let Ok(val) = resp.json::<Value>().await else {
                return Vec::new();
            };
            let Some(items) = val
                .pointer("/data/whatsNewFeedItems/items")
                .and_then(Value::as_array)
            else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let mut seen = HashSet::new();
            for item in items {
                if item.pointer("/content/__typename").and_then(Value::as_str)
                    != Some("AlbumResponseWrapper")
                {
                    continue;
                }
                let Some(data) = item.pointer("/content/data") else {
                    continue;
                };
                let Some(uri) = data.get("uri").and_then(Value::as_str) else {
                    continue;
                };
                let Some(id) = uri.strip_prefix("spotify:album:") else {
                    continue;
                };
                if !seen.insert(id.to_string()) {
                    continue;
                }
                let Some(name) = data.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let artist = data
                    .pointer("/artists/items")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|a| a.pointer("/profile/name").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let img = data
                    .pointer("/coverArt/sources/0/url")
                    .and_then(Value::as_str)
                    .and_then(normalize_spotify_image_url);
                out.push(LiveCardItem {
                    id: id.to_string(),
                    uri: uri.to_string(),
                    title: name.to_string(),
                    subtitle: if artist.is_empty() {
                        "Новый релиз".to_string()
                    } else {
                        artist
                    },
                    image_url: img,
                    kind: LiveItemKind::Album,
                });
                if out.len() >= 16 {
                    break;
                }
            }
            out
        }
    };

    let (made_for_you_cards, top_mixes_cards, new_release_cards) = tokio::join!(
        fetch_home_section(MADE_FOR_YOU, "Spotify"),
        fetch_home_section(TOP_MIXES, "Микс дня"),
        fetch_new_releases,
    );

    if !made_for_you_cards.is_empty()
        || !top_mixes_cards.is_empty()
        || !new_release_cards.is_empty()
    {
        log_server::push_log(
            "INFO",
            &format!(
                "[LIVE] Synced Spotifast Home shelves via session: made_for_you={} top_mixes={} new_releases={}",
                made_for_you_cards.len(),
                top_mixes_cards.len(),
                new_release_cards.len()
            ),
        );
        update_snapshot(snapshot, on_change, |s| {
            if !made_for_you_cards.is_empty() {
                s.home_made_for_you = Arc::new(made_for_you_cards);
            }
            if !top_mixes_cards.is_empty() {
                s.home_top_mixes = Arc::new(top_mixes_cards);
            }
            if !new_release_cards.is_empty() {
                s.home_new_releases = Arc::new(new_release_cards);
            }
        });
    }
}

pub(super) async fn fetch_track_radio_via_session(
    session: &Session,
    station: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    use librespot_core::SpotifyId;
    use librespot_metadata::{Metadata as _, Track};
    use std::collections::BTreeSet;

    let context = session
        .spclient()
        .get_context(station)
        .await
        .map_err(|e| format!("get_context({station}) failed: {e}"))?;

    let mut seen = BTreeSet::new();
    let raw_uris: Vec<SpotifyUri> = context
        .pages
        .iter()
        .flat_map(|page| &page.tracks)
        .filter_map(
            |track| match track.uri.as_deref().filter(|uri| !uri.is_empty()) {
                Some(uri) => SpotifyUri::from_uri(uri).ok(),
                None => SpotifyId::from_raw(track.gid.as_deref()?)
                    .ok()
                    .map(|id| SpotifyUri::Track { id }),
            },
        )
        .filter(|uri| matches!(uri, SpotifyUri::Track { .. }))
        .filter(|uri| seen.insert(uri.to_uri()))
        .collect();

    if raw_uris.is_empty() {
        return Err("Spotify не вернул треки для этого радио".to_string());
    }

    let uris = seed_first_uris(station, raw_uris);
    const MAX_CONCURRENT_TRACK_META: usize = 16;
    let mut indexed: Vec<(usize, LiveTrackItem)> = Vec::new();
    let mut join_set = tokio::task::JoinSet::new();
    for (idx, track_uri) in uris.into_iter().enumerate() {
        while join_set.len() >= MAX_CONCURRENT_TRACK_META {
            if let Some(Ok(Some(item))) = join_set.join_next().await {
                indexed.push(item);
            }
        }
        let sess = session.clone();
        join_set.spawn(async move {
            let tr = Track::get(&sess, &track_uri).await.ok()?;
            let artist = tr
                .artists
                .0
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let image_url = tr
                .album
                .covers
                .0
                .first()
                .map(|c| format!("https://i.scdn.co/image/{}", c.id));
            Some((
                idx,
                LiveTrackItem {
                    uri: tr.id.to_uri(),
                    title: tr.name,
                    artist,
                    album: tr.album.name,
                    duration_ms: tr.duration.max(0) as u32,
                    image_url,
                },
            ))
        });
    }
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some(item)) = res {
            indexed.push(item);
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, item)| item).collect())
}

pub(super) async fn fetch_playlist_tracks_via_session(
    session: &Session,
    playlist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    use librespot_metadata::{Metadata as _, Playlist, Track};

    let uri = SpotifyUri::from_uri(&format!("spotify:playlist:{playlist_id}"))
        .map_err(|e| format!("invalid playlist uri: {e}"))?;
    let pl = Playlist::get(session, &uri)
        .await
        .map_err(|e| format!("session playlist read failed: {e}"))?;
    const MAX_CONCURRENT_TRACK_META: usize = 16;
    let mut indexed: Vec<(usize, LiveTrackItem)> = Vec::new();
    let mut join_set = tokio::task::JoinSet::new();
    for (idx, track_uri) in pl
        .tracks()
        .take(MAX_PLAYLIST_TRACKS_PAGINATED)
        .cloned()
        .enumerate()
    {
        let uri_str = track_uri.to_uri();
        if local_files::is_local_uri(&uri_str) {
            if let Some(local) = CachedLocalTrack::from_uri(&uri_str) {
                indexed.push((
                    idx,
                    LiveTrackItem {
                        uri: local.uri,
                        title: local.title,
                        artist: local.artist,
                        album: local.album,
                        duration_ms: local.duration_ms,
                        image_url: None,
                    },
                ));
            }
            continue;
        }
        while join_set.len() >= MAX_CONCURRENT_TRACK_META {
            if let Some(Ok(Some(item))) = join_set.join_next().await {
                indexed.push(item);
            }
        }
        let sess = session.clone();
        join_set.spawn(async move {
            let tr = Track::get(&sess, &track_uri).await.ok()?;
            let artist = tr
                .artists
                .0
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let image_url = tr
                .album
                .covers
                .0
                .first()
                .map(|c| format!("https://i.scdn.co/image/{}", c.id));
            Some((
                idx,
                LiveTrackItem {
                    uri: tr.id.to_uri(),
                    title: tr.name,
                    artist,
                    album: tr.album.name,
                    duration_ms: tr.duration.max(0) as u32,
                    image_url,
                },
            ))
        });
    }
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some(item)) = res {
            indexed.push(item);
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, item)| item).collect())
}

pub(super) async fn fetch_related_artists_via_session(
    http: &reqwest::Client,
    session: &Session,
    artist_id: &str,
) -> Vec<LiveCardItem> {
    let Ok(login) = session.login5().auth_token().await else {
        return Vec::new();
    };
    let Ok(client_token) = session.spclient().client_token().await else {
        return Vec::new();
    };
    let query = serde_json::json!({
        "operationName": "queryArtistRelated",
        "variables": { "uri": format!("spotify:artist:{artist_id}") },
        "extensions": {
            "persistedQuery": {
                "version": 1,
                "sha256Hash": "3d031d6cb22a2aa7c8d203d49b49df731f58b1e2799cc38d9876d58771aa66f3"
            }
        }
    });
    let Ok(resp) = http
        .post("https://api-partner.spotify.com/pathfinder/v1/query")
        .bearer_auth(&login.access_token)
        .header("client-token", client_token)
        .json(&query)
        .send()
        .await
    else {
        return Vec::new();
    };
    let Ok(body) = resp.json::<Value>().await else {
        return Vec::new();
    };
    let Some(entries) = body
        .pointer("/data/artistUnion/relatedContent/relatedArtists/items")
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.iter().take(8) {
        let Some(uri) = entry.get("uri").and_then(Value::as_str) else {
            continue;
        };
        let Some(id) = uri.strip_prefix("spotify:artist:") else {
            continue;
        };
        let Some(name) = entry.pointer("/profile/name").and_then(Value::as_str) else {
            continue;
        };
        let image_url = entry
            .pointer("/visuals/avatarImage/sources")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|s| s.get("url"))
            .and_then(Value::as_str)
            .map(str::to_string);
        out.push(LiveCardItem {
            id: id.to_string(),
            uri: uri.to_string(),
            title: name.to_string(),
            subtitle: "Исполнитель".to_string(),
            image_url,
            kind: LiveItemKind::Artist,
        });
    }
    out
}

pub(super) async fn fetch_artist_discography_via_session(
    session: &Session,
    artist_id: &str,
) -> Vec<LiveCardItem> {
    let Ok(id) = SpotifyId::from_base62(artist_id) else {
        return Vec::new();
    };
    let uri = SpotifyUri::Artist { id };
    let Ok(artist) = SessionArtist::get(session, &uri).await else {
        return Vec::new();
    };

    let mut targets: Vec<(SpotifyUri, &'static str)> = Vec::new();
    let mut seen_uris: HashSet<String> = HashSet::new();
    for (album_uri, group) in artist
        .albums_current()
        .take(18)
        .map(|u| (u, "album"))
        .chain(artist.singles_current().take(15).map(|u| (u, "single")))
        .chain(
            artist
                .compilations
                .current_releases()
                .take(6)
                .map(|u| (u, "compilation")),
        )
    {
        if targets.len() >= 35 {
            break;
        }
        if seen_uris.insert(album_uri.to_uri()) {
            targets.push((album_uri.clone(), group));
        }
    }
    if targets.is_empty() {
        return Vec::new();
    }

    const MAX_CONCURRENT_ALBUM_META: usize = 12;
    let mut join_set = tokio::task::JoinSet::new();
    let mut resolved: Vec<(i32, usize, LiveCardItem)> = Vec::new();

    for (idx, (album_uri, group)) in targets.into_iter().enumerate() {
        while join_set.len() >= MAX_CONCURRENT_ALBUM_META {
            if let Some(Ok(Some(item))) = join_set.join_next().await {
                resolved.push(item);
            }
        }
        let sess = session.clone();
        join_set.spawn(async move {
            let alb = SessionAlbum::get(&sess, &album_uri).await.ok()?;
            let uri_str = album_uri.to_uri();
            let id_str = uri_str
                .strip_prefix("spotify:album:")
                .unwrap_or(&uri_str)
                .to_string();
            let total_tracks: u64 = alb.discs.iter().map(|d| d.tracks.len() as u64).sum();
            let year_num = alb.date.year();
            let kind_label = classify_discography_release(group, &alb.name, total_tracks);
            let subtitle = if year_num > 0 {
                format!("{year_num} · {kind_label}")
            } else {
                kind_label.to_string()
            };
            let image_url = alb
                .covers
                .iter()
                .chain(alb.cover_group.iter())
                .next()
                .map(|c| format!("https://i.scdn.co/image/{}", c.id));
            Some((
                year_num,
                idx,
                LiveCardItem {
                    id: id_str,
                    uri: uri_str,
                    title: alb.name,
                    subtitle,
                    image_url,
                    kind: LiveItemKind::Album,
                },
            ))
        });
    }
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some(item)) = res {
            resolved.push(item);
        }
    }

    // Sort newest-first by release year, preserving original order within the same year.
    resolved.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(resolved.len());
    for (_, _, item) in resolved {
        if seen_names.insert(item.title.to_lowercase()) {
            out.push(item);
        }
    }
    out
}

/// Paginated Web API fallback strictly respecting the Dev Mode `limit=10` ceiling.
pub(super) async fn fetch_artist_discography_web_api(
    http: &reqwest::Client,
    token: &str,
    artist_id: &str,
) -> Vec<LiveCardItem> {
    let mut transport = QuotaTransport::new(http.clone());
    let mut all_items: Vec<Value> = Vec::new();
    for page in 0..3 {
        let offset = page * 10;
        let path = format!(
            "/artists/{artist_id}/albums?include_groups=album,single,compilation&limit=10&offset={offset}"
        );
        let Ok(val) = transport.get_json(token, &path).await else {
            break;
        };
        let Some(items) = val.get("items").and_then(Value::as_array) else {
            break;
        };
        let count = items.len();
        all_items.extend(items.iter().cloned());
        if count < 10 {
            break;
        }
    }
    if all_items.is_empty() {
        return Vec::new();
    }
    let combined = serde_json::json!({ "items": all_items });
    parse_artist_discography(&combined)
}
