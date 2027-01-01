use super::catalog_sync::next_spotify_api_path;
use super::covers::BoundedTracklistCache;
use super::covers::normalize_spotify_image_url;
use super::lyrics_providers::{extract_genius_lines, parse_musixmatch_response};
use super::parsers::*;
use super::persistence::slice_queue_window;
use super::queue_sync::QueueShufflePending;
use super::queue_sync::cache_resolved_track;
use super::queue_sync::{
    connect_play_window, liked_cache_is_fresh, liked_collection_uri, merge_liked_tracks_prefix,
};
use super::transport::parse_retry_after;
use super::types::is_unresolved_track_title;
use super::*;
use serde_json::json;
use std::time::Instant;

#[test]
fn liked_prefix_merge_preserves_850_cached_tracks_with_zero_extra_pages() {
    let make = |n: usize| LiveTrackItem {
        uri: format!("spotify:track:{n}"),
        title: format!("Song {n}"),
        artist: "Artist".into(),
        album: "Album".into(),
        duration_ms: 180_000,
        image_url: None,
    };
    let cached: Vec<LiveTrackItem> = (0..850).map(make).collect();
    let page0: Vec<LiveTrackItem> = (0..50).map(make).collect();
    let (merged, complete) = merge_liked_tracks_prefix(&cached, page0, 850);
    assert!(complete);
    assert_eq!(merged.len(), 850);
    assert_eq!(merged[0].uri, "spotify:track:0");
    assert_eq!(merged[849].uri, "spotify:track:849");
}

#[test]
fn liked_prefix_merge_prepends_new_likes_without_dropping_cached_tail() {
    let make = |n: usize| LiveTrackItem {
        uri: format!("spotify:track:{n}"),
        title: format!("Song {n}"),
        artist: "Artist".into(),
        album: "Album".into(),
        duration_ms: 180_000,
        image_url: None,
    };
    let cached: Vec<LiveTrackItem> = (0..850).map(make).collect();
    let mut page0 = vec![make(9001), make(9002)];
    page0.extend((0..48).map(make));
    let (merged, complete) = merge_liked_tracks_prefix(&cached, page0, 852);
    assert!(complete);
    assert_eq!(merged.len(), 852);
    assert_eq!(merged[0].uri, "spotify:track:9001");
    assert_eq!(merged[1].uri, "spotify:track:9002");
    assert_eq!(merged[2].uri, "spotify:track:0");
    assert_eq!(merged[851].uri, "spotify:track:849");
}

#[test]
fn connect_play_window_caps_large_queues_to_100_uris() {
    let uris: Vec<String> = (0..850).map(|i| format!("spotify:track:{i}")).collect();
    let (win, offset) = connect_play_window(&uris, 420);
    assert_eq!(win.len(), 100);
    assert_eq!(offset, 0);
    assert_eq!(win[0], "spotify:track:420");
    assert_eq!(win[99], "spotify:track:519");
}

#[test]
fn liked_cache_freshness_and_collection_uri_match_upstream() {
    assert!(liked_cache_is_fresh(10_000, 10_001));
    assert!(liked_cache_is_fresh(10_000, 10_899));
    assert!(!liked_cache_is_fresh(10_000, 10_900));
    assert!(!liked_cache_is_fresh(0, 10_000));
    assert_eq!(
        liked_collection_uri(Some("alice")).as_deref(),
        Some("spotify:user:alice:collection")
    );
    assert_eq!(liked_collection_uri(Some("   ")), None);
}

use super::*;

#[test]
fn next_spotify_api_path_strips_host_and_keeps_query() {
    assert_eq!(
        next_spotify_api_path("https://api.spotify.com/v1/me/playlists?offset=50&limit=50")
            .as_deref(),
        Some("/me/playlists?offset=50&limit=50")
    );
    assert_eq!(
        next_spotify_api_path("/me/playlists?offset=100&limit=50").as_deref(),
        Some("/me/playlists?offset=100&limit=50")
    );
    assert_eq!(next_spotify_api_path("https://example.com/other"), None);
}

#[test]
fn parses_playlists_skipping_nulls_and_supporting_items_tracks_schema() {
    let pl_json = serde_json::json!({
        "items": [
            null,
            {
                "id": "75akzlRwm6rApW7oF9EmvP",
                "name": "Blend & Private",
                "owner": { "id": "friend123" },
                "items": { "total": 18 }
            }
        ]
    });
    let pls = parse_playlists(&pl_json);
    assert_eq!(pls.len(), 1);
    assert_eq!(pls[0].id, "75akzlRwm6rApW7oF9EmvP");
    assert_eq!(pls[0].uri, "spotify:playlist:75akzlRwm6rApW7oF9EmvP");
    assert_eq!(pls[0].subtitle, "friend123 • 18 треков");

    let items_json = serde_json::json!({
        "items": [
            {
                "item": {
                    "uri": "spotify:track:abc",
                    "name": "New Schema Song",
                    "duration_ms": 180000,
                    "artists": [{ "name": "Artist" }],
                    "album": { "name": "Album" }
                }
            }
        ]
    });
    let tracks = parse_saved_tracks(&items_json);
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].title, "New Schema Song");
}

#[test]
fn parses_playlists_and_tracks_from_spotify_json() {
    let pl_json = serde_json::json!({
        "items": [{
            "id": "pl123",
            "uri": "spotify:playlist:pl123",
            "name": "Мой микс",
            "owner": { "display_name": "Dizhuen" },
            "tracks": { "total": 42 },
            "images": [{ "url": "https://img/1.jpg" }]
        }]
    });
    let pls = parse_playlists(&pl_json);
    assert_eq!(pls.len(), 1);
    assert_eq!(pls[0].title, "Мой микс");
    assert_eq!(pls[0].subtitle, "Dizhuen • 42 треков");

    let tr_json = serde_json::json!({
        "items": [{
            "track": {
                "uri": "spotify:track:abc",
                "name": "Test Song",
                "duration_ms": 215000,
                "artists": [{ "name": "Artist A" }, { "name": "Artist B" }],
                "album": { "name": "Test Album" }
            }
        }]
    });
    let tracks = parse_saved_tracks(&tr_json);
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].artist, "Artist A, Artist B");
    assert_eq!(tracks[0].duration_label(), "3:35");
}

#[test]
fn clamps_retry_after_header_like_upstream() {
    let mut h = reqwest::header::HeaderMap::new();
    h.insert(reqwest::header::RETRY_AFTER, "120".parse().unwrap());
    assert_eq!(parse_retry_after(&h), MAX_RETRY_AFTER);
    h.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
    assert_eq!(parse_retry_after(&h), Duration::from_secs(7));
}

#[test]
fn extracts_genius_lyrics_blocks_cleanly() {
    let html = r#"<div data-lyrics-container="true">Line one<br/>Line &amp; two</div>"#;
    let lines = extract_genius_lines(html);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].text, "Line one");
    assert_eq!(lines[1].text, "Line & two");
}

#[test]
fn genius_parser_strips_headers_ads_and_noise() {
    let html = r#"
            <div data-lyrics-container="true">
                <div data-exclude-from-selection="true" class="LyricsHeader__Container">
                    <span>42 Contributors</span>
                    <span>Translations</span>
                    <h2>Rosewood Lyrics</h2>
                    <button>Read More</button>
                </div>
                <script>window.__AD__ = 1;</script>
                [Verse 1]<br/>
                First real line &amp; melody<br />
                [Припев]<br/>
                <div class="InReadAd__Box">Get tickets as low as $25</div>
                Second real line &#x27;alive&#x27;<br>
                You might also like<br/>
                123Embed
            </div>
        "#;
    let lines = extract_genius_lines(html);
    let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(
        texts,
        vec!["First real line & melody", "Second real line 'alive'",]
    );
}

#[test]
fn musixmatch_rejects_mismatched_fallback_track() {
    let bogus = serde_json::json!({
        "message": {
            "header": { "status_code": 200 },
            "body": {
                "macro_calls": {
                    "matcher.track.get": {
                        "message": {
                            "header": { "status_code": 200 },
                            "body": {
                                "track": {
                                    "track_name": "أغنية عربية",
                                    "artist_name": "Unknown"
                                }
                            }
                        }
                    },
                    "track.lyrics.get": {
                        "message": {
                            "header": { "status_code": 200 },
                            "body": {
                                "lyrics": { "lyrics_body": "كلمات عربية" }
                            }
                        }
                    }
                }
            }
        }
    });
    assert!(parse_musixmatch_response(&bogus, "Queen", "Bohemian Rhapsody").is_none());
}

#[test]
fn search_results_parser_maps_tracks_artists_albums_playlists() {
    let json = serde_json::json!({
        "tracks": {
            "items": [{
                "uri": "spotify:track:t1",
                "name": "Rosewood",
                "duration_ms": 240000,
                "artists": [{"name": "Bonobo"}],
                "album": {"name": "Fragments", "images": [{"url": "https://img/1"}]}
            }]
        },
        "artists": {
            "items": [{
                "id": "a1",
                "uri": "spotify:artist:a1",
                "name": "Bonobo",
                "images": [{"url": "https://img/a1"}]
            }]
        },
        "albums": {
            "items": [{
                "id": "al1",
                "uri": "spotify:album:al1",
                "name": "Fragments",
                "release_date": "2022-01-14",
                "artists": [{"name": "Bonobo"}],
                "images": [{"url": "https://img/al1"}]
            }]
        },
        "playlists": {
            "items": [{
                "id": "p1",
                "uri": "spotify:playlist:p1",
                "name": "Electronic Focus",
                "owner": {"display_name": "Spotify"},
                "items": {"total": 45},
                "images": [{"url": "https://img/p1"}]
            }]
        }
    });
    let res = parse_search_results("bonobo", &json);
    assert_eq!(res.tracks.len(), 1);
    assert_eq!(res.artists.len(), 1);
    assert_eq!(res.albums.len(), 1);
    assert_eq!(res.playlists.len(), 1);
    assert_eq!(res.playlists[0].subtitle, "Spotify • 45 треков");
}

#[test]
fn bounded_tracklist_cache_evicts_oldest_beyond_cap() {
    let mut cache = BoundedTracklistCache::default();
    for i in 0..(MAX_TRACKLIST_CACHE_ENTRIES + 4) {
        cache.insert(format!("pl:{i}"), Arc::new(Vec::new()));
    }
    assert_eq!(cache.entries.len(), MAX_TRACKLIST_CACHE_ENTRIES);
    assert!(cache.get("pl:0").is_none());
    assert!(cache.get("pl:3").is_none());
    assert!(cache.get("pl:4").is_some());
    assert!(
        cache
            .get(&format!("pl:{}", MAX_TRACKLIST_CACHE_ENTRIES + 3))
            .is_some()
    );
}

#[test]
fn live_catalog_snapshot_defaults_zero_copy_fields() {
    let snap = LiveCatalogSnapshot::default();
    assert_eq!(snap.audio_cache_bytes, 0);
    assert_eq!(snap.art_cache_bytes, 0);
    assert_eq!(snap.last_applied_command_seq, 0);
    assert!(snap.home_cards.is_empty());
    assert!(snap.lyrics.lines.is_empty());
    let cloned = snap.clone();
    assert!(Arc::ptr_eq(&snap.home_cards, &cloned.home_cards));
    assert!(Arc::ptr_eq(&snap.playlists, &cloned.playlists));
    assert!(Arc::ptr_eq(&snap.search, &cloned.search));
    assert!(Arc::ptr_eq(&snap.lyrics.lines, &cloned.lyrics.lines));
}
#[test]
fn unresolved_track_title_rejects_raw_spotify_uris_and_placeholders() {
    assert!(is_unresolved_track_title("", "spotify:track:abc"));
    assert!(is_unresolved_track_title(
        "spotify:track:4cOdK2wGLETKBW3PvgPWqT",
        "spotify:track:4cOdK2wGLETKBW3PvgPWqT"
    ));
    assert!(is_unresolved_track_title(
        "spotify:episode:123456",
        "spotify:episode:123456"
    ));
    assert!(is_unresolved_track_title(
        TRACK_LOADING_PLACEHOLDER,
        "spotify:track:abc"
    ));
    assert!(!is_unresolved_track_title("Rosewood", "spotify:track:abc"));
}

#[test]
fn queue_shuffle_pending_ignores_lagging_pre_toggle_order_only() {
    let pending = QueueShufflePending {
        current_uri: Some("spotify:track:0".to_string()),
        context_uris: vec![
            "spotify:track:1".to_string(),
            "spotify:track:2".to_string(),
            "spotify:track:3".to_string(),
        ],
        at: Instant::now(),
    };
    assert!(pending.is_stale_response(
        Some("spotify:track:0"),
        &[
            "spotify:track:1".to_string(),
            "spotify:track:2".to_string(),
            "spotify:track:3".to_string(),
        ]
    ));
    assert!(!pending.is_stale_response(
        Some("spotify:track:0"),
        &[
            "spotify:track:3".to_string(),
            "spotify:track:1".to_string(),
            "spotify:track:2".to_string(),
        ]
    ));
    assert!(!pending.is_stale_response(
        Some("spotify:track:9"),
        &[
            "spotify:track:1".to_string(),
            "spotify:track:2".to_string(),
            "spotify:track:3".to_string(),
        ]
    ));
}

#[test]
fn cache_resolved_track_never_stores_placeholders() {
    let cache = Mutex::new(HashMap::new());
    cache_resolved_track(
        &cache,
        LiveTrackItem {
            uri: "spotify:track:a".to_string(),
            title: "spotify:track:a".to_string(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            image_url: None,
        },
    );
    assert!(cache.lock().unwrap().is_empty());

    cache_resolved_track(
        &cache,
        LiveTrackItem {
            uri: "spotify:track:a".to_string(),
            title: "Rosewood".to_string(),
            artist: "Bonobo".to_string(),
            album: "Fragments".to_string(),
            duration_ms: 180_000,
            image_url: None,
        },
    );
    assert_eq!(cache.lock().unwrap()["spotify:track:a"].title, "Rosewood");
}
