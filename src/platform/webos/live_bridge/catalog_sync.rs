//! Local playback engine startup, core catalog refresh, and Web API tracklist fetchers.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use librespot_core::authentication::Credentials;
use librespot_core::session::Session;
use librespot_core::{SpotifyId, SpotifyUri};
use librespot_metadata::{Artist as SessionArtist, Metadata, Track as SessionTrack};
use serde_json::Value;

use super::parsers::*;
use super::queue_sync::{liked_collection_uri, merge_liked_tracks_prefix};
use super::transport::QuotaTransport;
use super::types::*;
use super::*;
use crate::eq::{self, EqSettings};
use crate::platform::webos::log_server;
use crate::platform::webos::paths as webos_paths;
use crate::platform::webos::player_engine::{EngineConfig, WebOsPlaybackEngine};
use crate::platform::webos::storage_cache;

pub(super) async fn try_start_local_engine(
    creds: Credentials,
    cache_dir: &Path,
    initial_eq: EqSettings,
    audio_cache_quota_mb: u64,
    audio_cache_manager: Arc<Mutex<storage_cache::AudioCacheManager>>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    on_playback_connected: &Arc<dyn Fn(Credentials) + Send + Sync>,
) -> Option<WebOsPlaybackEngine> {
    let eq_shared = eq::shared();
    if let Ok(mut g) = eq_shared.lock() {
        *g = initial_eq;
    }
    let app_dirs = webos_paths::discover();
    let audio_cache_dir = app_dirs.audio_cache_dir();
    let volume_dir = cache_dir.join("volume");
    let clamped_mb = audio_cache_quota_mb.clamp(
        storage_cache::MIN_AUDIO_CACHE_MB,
        storage_cache::WEBOS_MAX_AUDIO_CACHE_MB,
    );
    let quota_bytes = clamped_mb * storage_cache::BYTES_PER_MIB;
    let local_dir = webos_paths::default_local_files_dirs_for(&app_dirs)
        .into_iter()
        .next();
    let config = EngineConfig {
        eq: eq_shared,
        audio_cache_dir: Some(audio_cache_dir),
        volume_dir: Some(volume_dir),
        audio_cache_limit: Some(quota_bytes),
        local_files: local_dir,
        ..EngineConfig::default()
    }
    .with_storage_cache(audio_cache_manager);
    let mut engine = WebOsPlaybackEngine::new(config.clone());
    if let Some(ref cb) = on_change {
        let cb = Arc::clone(cb);
        engine.set_notify(Some(Arc::new(move |_| cb())));
    }
    match engine.connect(creds.clone(), None).await {
        Ok(()) => {
            let reusable = engine
                .session_cache()
                .and_then(|c| c.credentials())
                .unwrap_or(creds);
            (on_playback_connected)(reusable);
            log_server::push_log(
                "INFO",
                "[LIVE] Local webOS librespot + Spirc player started (48 kHz SDL2, native context queue)",
            );
            return Some(engine);
        }
        Err(e) => {
            log_server::push_log(
                "WARN",
                &format!("[LIVE] Spirc connect failed ({e}); falling back to direct local player"),
            );
        }
    }

    let session_cfg = config.build_session_config(None);
    let cache = config.open_cache().ok();
    let session = Session::new(session_cfg, cache);
    match session.connect(creds.clone(), true).await {
        Ok(()) => {
            let reusable = config
                .open_cache()
                .ok()
                .and_then(|c| c.credentials())
                .unwrap_or(creds);
            (on_playback_connected)(reusable);
            let mut fallback_engine = WebOsPlaybackEngine::new(config);
            if let Some(cb) = on_change {
                fallback_engine.set_notify(Some(Arc::new(move |_| cb())));
            }
            match fallback_engine.start_local_player(session) {
                Ok(_) => {
                    log_server::push_log(
                        "INFO",
                        "[LIVE] Local webOS librespot audio player started (48 kHz SDL2)",
                    );
                    Some(fallback_engine)
                }
                Err(e) => {
                    log_server::push_log(
                        "WARN",
                        &format!("[LIVE] Failed to start local webOS player: {e}"),
                    );
                    None
                }
            }
        }
        Err(e) => {
            log_server::push_log(
                "WARN",
                &format!("[LIVE] librespot session connect failed: {e}"),
            );
            None
        }
    }
}

/// Fetches only the minimal initial catalog (playlists, liked tracks, recently played)
/// to stay well within Spotify Web API rate limits. Albums, artists, and podcasts are
/// lazy-loaded only when the user opens those tabs.
pub(super) async fn refresh_core_catalog(
    transport: &QuotaTransport,
    token: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
    display_name: Option<String>,
    account_id: Option<&str>,
    skip_liked_fetch: bool,
) -> Option<usize> {
    log_server::push_log(
        "INFO",
        if skip_liked_fetch {
            "[LIVE] Fetching core Spotify catalog (2 requests; Liked Songs fresh in 15m cache)..."
        } else {
            "[LIVE] Fetching core Spotify catalog (3 quota-friendly requests)..."
        },
    );

    let mut t_playlists = transport.clone();
    let mut t_saved = transport.clone();
    let mut t_top = transport.clone();
    let mut t_recent = transport.clone();
    let mut t_top_tracks = transport.clone();
    let mut t_new_rel = transport.clone();
    let (playlists_res, saved_res, top_artists_res, recent_res, top_tracks_res, new_rel_res) = tokio::join!(
        async {
            let mut all_pages: Vec<LiveCardItem> = Vec::new();
            let mut first_err: Option<String> = None;
            let mut next_path = "/me/playlists?limit=50&offset=0".to_string();
            let mut offset = 0usize;
            for page in 0..20usize {
                match t_playlists.get_json(token, &next_path).await {
                    Ok(v) => {
                        let raw_len = v.get("items").and_then(Value::as_array).map_or(0, Vec::len);
                        all_pages.extend(parse_playlists(&v));
                        let next_url = v.get("next").and_then(Value::as_str);
                        if raw_len == 0 || next_url.is_none() {
                            break;
                        }
                        offset += raw_len;
                        next_path = next_url
                            .and_then(next_spotify_api_path)
                            .unwrap_or_else(|| format!("/me/playlists?limit=50&offset={offset}"));
                    }
                    Err(e) => {
                        if page == 0 {
                            first_err = Some(e);
                        }
                        break;
                    }
                }
            }
            if let Some(e) = first_err {
                Err(e)
            } else {
                Ok(all_pages)
            }
        },
        async {
            if skip_liked_fetch {
                None
            } else {
                Some(t_saved.get_json(token, "/me/tracks?limit=50").await)
            }
        },
        t_top.get_json(token, "/me/top/artists?limit=12&time_range=short_term"),
        t_recent.get_json(token, "/me/player/recently-played?limit=20"),
        t_top_tracks.get_json(token, "/me/top/tracks?limit=10&time_range=short_term"),
        t_new_rel.get_json(token, "/browse/new-releases?limit=12"),
    );

    let (existing_saved, existing_total, existing_playlists) = {
        let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        (
            Arc::clone(&g.saved_tracks),
            g.saved_tracks_total,
            Arc::clone(&g.playlists),
        )
    };

    let (merged_saved, saved_total, next_offset) = if let Some(Ok(ref val)) = saved_res {
        let server_total = val.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
        let page0 = parse_saved_tracks(val);
        let (merged, complete) = merge_liked_tracks_prefix(&existing_saved, page0, server_total);
        let eff_total = server_total.max(merged.len());
        let next = if !complete && merged.len() < eff_total {
            Some(merged.len())
        } else {
            None
        };
        (Arc::new(merged), eff_total, next)
    } else {
        let eff_total = existing_total.max(existing_saved.len());
        let next = (existing_saved.len() < eff_total).then_some(existing_saved.len());
        (existing_saved, eff_total, next)
    };

    let liked_uri =
        liked_collection_uri(account_id).unwrap_or_else(|| "spotify:collection:tracks".to_string());
    let mut playlists = Vec::new();
    playlists.push(LiveCardItem {
        id: "liked".to_string(),
        uri: liked_uri.clone(),
        title: "Любимые треки".to_string(),
        subtitle: format!("{} треков", saved_total),
        image_url: None,
        kind: LiveItemKind::LikedSongs,
    });
    let existing_img_by_id: HashMap<&str, &str> = existing_playlists
        .iter()
        .filter_map(|p| {
            p.image_url
                .as_deref()
                .filter(|u| {
                    !u.contains("mosaic.scdn.co")
                        || !u
                            .split("mosaic.scdn.co/")
                            .nth(1)
                            .unwrap_or("")
                            .contains(':')
                })
                .map(|u| (p.id.as_str(), u))
        })
        .collect();
    if let Ok(ref fetched) = playlists_res {
        for mut pl in fetched.iter().cloned() {
            if pl.image_url.is_none()
                && let Some(img) = existing_img_by_id.get(pl.id.as_str())
            {
                pl.image_url = Some((*img).to_string());
            }
            if !playlists.iter().any(|p| p.id == pl.id) {
                playlists.push(pl);
            }
        }
    }
    // Always preserve session-synced playlists (private/collaborative/followed beyond Web API).
    for prev in existing_playlists.iter() {
        if prev.kind != LiveItemKind::LikedSongs && !playlists.iter().any(|p| p.id == prev.id) {
            playlists.push(prev.clone());
        }
    }

    let home_top_artists = top_artists_res
        .as_ref()
        .ok()
        .map(parse_artists_array)
        .unwrap_or_default();
    let home_recently_played = recent_res
        .as_ref()
        .ok()
        .map(parse_recently_played_cards)
        .unwrap_or_default();
    let home_top_tracks = top_tracks_res
        .as_ref()
        .ok()
        .map(parse_tracks_array)
        .unwrap_or_default();
    let home_new_releases_web = new_rel_res
        .as_ref()
        .ok()
        .map(parse_new_releases_web)
        .unwrap_or_default();

    // Quick Access (4x2): mix recently played + user playlists + top artists.
    let mut home_cards: Vec<LiveCardItem> = Vec::with_capacity(8);
    for card in &home_recently_played {
        if home_cards.len() >= 4 {
            break;
        }
        if !home_cards.iter().any(|c| c.uri == card.uri) {
            home_cards.push(card.clone());
        }
    }
    for card in playlists
        .iter()
        .filter(|p| p.kind != LiveItemKind::LikedSongs)
    {
        if home_cards.len() >= 8 {
            break;
        }
        if !home_cards.iter().any(|c| c.uri == card.uri) {
            home_cards.push(card.clone());
        }
    }
    for artist in &home_top_artists {
        if home_cards.len() >= 8 {
            break;
        }
        if !home_cards.iter().any(|c| c.uri == artist.uri) {
            home_cards.push(artist.clone());
        }
    }

    let saved_failed = saved_res.as_ref().is_some_and(Result::is_err);
    let err = if playlists_res.is_err() && saved_failed && top_artists_res.is_err() {
        playlists_res.err()
    } else {
        None
    };

    log_server::push_log(
        "INFO",
        &format!(
            "[LIVE] Core catalog synced: user={:?} playlists={} liked_tracks={}/{} next_offset={:?} home_cards={}",
            display_name,
            playlists.len(),
            merged_saved.len(),
            saved_total,
            next_offset,
            home_cards.len(),
        ),
    );

    let liked_set: HashSet<String> = merged_saved.iter().map(|t| t.uri.clone()).collect();
    update_snapshot(snapshot, on_change, |s| {
        s.signed_in = true;
        s.loading = false;
        s.last_error = err;
        if display_name.is_some() {
            s.display_name = display_name;
        }
        s.home_cards = Arc::new(home_cards);
        if !home_top_artists.is_empty() {
            s.home_top_artists = Arc::new(home_top_artists);
        }
        if !home_recently_played.is_empty() {
            s.home_recently_played = Arc::new(home_recently_played);
        }
        if !home_top_tracks.is_empty() {
            s.home_top_tracks = Arc::new(home_top_tracks);
        }
        if !home_new_releases_web.is_empty() && s.home_new_releases.is_empty() {
            s.home_new_releases = Arc::new(home_new_releases_web);
        }
        s.playlists = Arc::new(playlists);
        s.saved_tracks_total = saved_total;
        s.liked_uris = Arc::new(liked_set);
        if (s.active_tracks.is_empty() || s.active_context_kind == Some(LiveItemKind::LikedSongs))
            && !merged_saved.is_empty()
        {
            s.active_context_kind = Some(LiveItemKind::LikedSongs);
            s.active_context_id = Some("liked".to_string());
            s.active_context_uri = Some(liked_uri);
            s.active_context_saved = true;
            s.active_list_title = "Любимые треки".to_string();
            s.active_list_subtitle = format!("Ваша медиатека • {} треков", saved_total);
            s.active_tracks = Arc::clone(&merged_saved);
        }
        s.saved_tracks = merged_saved;
    });

    next_offset
}

pub(super) fn next_spotify_api_path(next_url: &str) -> Option<String> {
    if let Some(rest) = next_url.strip_prefix("https://api.spotify.com/v1")
        && rest.starts_with('/')
    {
        return Some(rest.to_string());
    }
    if next_url.starts_with('/') {
        return Some(next_url.to_string());
    }
    None
}

pub(super) async fn fetch_playlist_tracks(
    transport: &mut QuotaTransport,
    token: &str,
    playlist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    let mut use_legacy_tracks = false;
    while offset < MAX_PLAYLIST_TRACKS_PAGINATED {
        let endpoint = if use_legacy_tracks {
            format!("/playlists/{playlist_id}/tracks?limit=50&offset={offset}")
        } else {
            format!("/playlists/{playlist_id}/items?limit=50&offset={offset}")
        };
        let val = match transport.get_json(token, &endpoint).await {
            Ok(v) => v,
            Err(_) if !use_legacy_tracks && offset == 0 => {
                use_legacy_tracks = true;
                transport
                    .get_json(
                        token,
                        &format!("/playlists/{playlist_id}/tracks?limit=50&offset={offset}"),
                    )
                    .await?
            }
            Err(e) => return Err(e),
        };
        let raw_len = val
            .get("items")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        out.extend(parse_saved_tracks(&val));
        if raw_len == 0 || val.get("next").and_then(Value::as_str).is_none() {
            break;
        }
        offset += raw_len;
    }
    Ok(out)
}

pub(super) async fn fetch_album_tracks(
    transport: &mut QuotaTransport,
    token: &str,
    album_id: &str,
    album_name: &str,
    album_image_url: Option<&str>,
) -> Result<Vec<LiveTrackItem>, String> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset < MAX_PLAYLIST_TRACKS_PAGINATED {
        let val = transport
            .get_json(
                token,
                &format!("/albums/{album_id}/tracks?limit=50&offset={offset}"),
            )
            .await?;
        let mut count = 0usize;
        if let Some(items) = val.get("items").and_then(Value::as_array) {
            for item in items {
                if let Some(mut track) = parse_track_object(item) {
                    if track.album.is_empty() {
                        track.album = album_name.to_string();
                    }
                    if track.image_url.is_none() {
                        track.image_url = album_image_url.map(ToOwned::to_owned);
                    }
                    out.push(track);
                    count += 1;
                }
            }
        }
        if count < 50 || val.get("next").and_then(Value::as_str).is_none() {
            break;
        }
        offset += count;
    }
    Ok(out)
}

pub(super) async fn fetch_artist_top_tracks_via_session(
    session: &Session,
    artist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    let id = SpotifyId::from_base62(artist_id).map_err(|e| format!("bad id: {e}"))?;
    let uri = SpotifyUri::Artist { id };
    let artist = SessionArtist::get(session, &uri)
        .await
        .map_err(|e| format!("session artist: {e}"))?;
    let country = session.country();
    let top = artist
        .top_tracks
        .iter()
        .find(|t| t.country == country)
        .or_else(|| artist.top_tracks.iter().find(|t| t.country == "ZZ"))
        .ok_or_else(|| "no top tracks".to_string())?;
    let mut join_set = tokio::task::JoinSet::new();
    for (idx, track_uri) in top.tracks.iter().take(15).cloned().enumerate() {
        let sess = session.clone();
        join_set.spawn(async move {
            let tr = SessionTrack::get(&sess, &track_uri).await.ok()?;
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
            Some((
                idx,
                LiveTrackItem {
                    uri: track_uri.to_uri(),
                    title: tr.name,
                    artist: artists,
                    album: tr.album.name,
                    duration_ms: tr.duration.max(0) as u32,
                    image_url: img,
                },
            ))
        });
    }
    let mut indexed: Vec<(usize, LiveTrackItem)> = Vec::new();
    while let Some(res) = join_set.join_next().await {
        if let Ok(Some(item)) = res {
            indexed.push(item);
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, item)| item).collect())
}

pub(super) async fn fetch_artist_top_tracks_with_fallback(
    transport: &mut QuotaTransport,
    token: &str,
    artist_id: &str,
) -> Result<Vec<LiveTrackItem>, String> {
    // 1. Try /artists/{id}/top-tracks?market=from_token
    if let Ok(val) = transport
        .get_json(
            token,
            &format!("/artists/{artist_id}/top-tracks?market=from_token"),
        )
        .await
    {
        let mut out = Vec::new();
        if let Some(tracks) = val.get("tracks").and_then(Value::as_array) {
            for item in tracks {
                if let Some(track) = parse_track_object(item) {
                    out.push(track);
                }
            }
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }

    // 2. Fallback: fetch artist's albums and load tracks from top releases
    let albums_val = transport
        .get_json(
            token,
            &format!("/artists/{artist_id}/albums?include_groups=album,single&limit=5"),
        )
        .await?;
    let mut tracks = Vec::new();
    if let Some(items) = albums_val.get("items").and_then(Value::as_array) {
        for alb in items.iter().take(2) {
            let Some(alb_id) = alb.get("id").and_then(Value::as_str) else {
                continue;
            };
            let alb_name = alb.get("name").and_then(Value::as_str).unwrap_or("");
            let alb_img = first_image_url(alb);
            if let Ok(alb_tracks) =
                fetch_album_tracks(transport, token, alb_id, alb_name, alb_img.as_deref()).await
            {
                tracks.extend(alb_tracks);
                if tracks.len() >= 15 {
                    break;
                }
            }
        }
    }
    if tracks.is_empty() {
        Err("Треки исполнителя недоступны".to_string())
    } else {
        Ok(tracks)
    }
}
