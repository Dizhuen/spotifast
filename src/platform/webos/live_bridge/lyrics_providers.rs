//! Multi-provider lyrics cascade with circuit breakers and bounded HTML reads.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::lyrics::{self, Line as LyricLine, Lyrics, Query as LyricsQuery};
use crate::platform::webos::util::lock_unpoisoned;
use librespot_core::session::Session;
use std::path::Path;

/// Hard cap (512 KiB) on Genius HTML response bodies to prevent OOM on webOS 3.5.
pub(super) const GENIUS_MAX_HTML_BYTES: usize = 512 * 1024;
const BREAKER_FAILURE_THRESHOLD: u32 = 3;
const BREAKER_COOLDOWN: Duration = Duration::from_secs(300);

#[derive(Default)]
struct BreakerState {
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

/// Simple 3-failure / 300s cooldown circuit breaker for external lyrics providers.
pub(super) struct ProviderCircuitBreaker {
    state: Mutex<BreakerState>,
}

impl ProviderCircuitBreaker {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(BreakerState::default()),
        }
    }

    pub(super) fn allow_request(&self, now: Instant) -> bool {
        let mut st = lock_unpoisoned(&self.state);
        if let Some(until) = st.open_until {
            if now < until {
                return false;
            }
            st.open_until = None;
            st.consecutive_failures = 0;
        }
        true
    }

    pub(super) fn record_success(&self) {
        let mut st = lock_unpoisoned(&self.state);
        st.consecutive_failures = 0;
        st.open_until = None;
    }

    pub(super) fn record_failure(&self, now: Instant) {
        let mut st = lock_unpoisoned(&self.state);
        st.consecutive_failures = st.consecutive_failures.saturating_add(1);
        if st.consecutive_failures >= BREAKER_FAILURE_THRESHOLD {
            st.open_until = Some(now + BREAKER_COOLDOWN);
        }
    }
}

fn genius_breaker() -> &'static ProviderCircuitBreaker {
    static B: OnceLock<ProviderCircuitBreaker> = OnceLock::new();
    B.get_or_init(ProviderCircuitBreaker::new)
}

fn musixmatch_breaker() -> &'static ProviderCircuitBreaker {
    static B: OnceLock<ProviderCircuitBreaker> = OnceLock::new();
    B.get_or_init(ProviderCircuitBreaker::new)
}

async fn read_bounded_utf8(mut resp: reqwest::Response, max_bytes: usize) -> Option<String> {
    let mut buf = Vec::with_capacity(max_bytes.min(64 * 1024));
    while let Ok(Some(chunk)) = resp.chunk().await {
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
        if buf.len() >= max_bytes {
            break;
        }
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

pub(super) async fn fetch_lyrics_cascade(
    http: &reqwest::Client,
    cache_dir: &Path,
    session: Option<&Session>,
    uri: &str,
    query: &LyricsQuery,
) -> Result<Option<(String, Lyrics)>, String> {
    // 1. Spotify color-lyrics via playback session (if available)
    if let Some(sess) = session
        && let Some(track_id) = uri.strip_prefix("spotify:track:")
        && let Ok(login) = sess.login5().auth_token().await
        && let Ok(client_token) = sess.spclient().client_token().await
    {
        let url = format!(
            "https://spclient.wg.spotify.com/color-lyrics/v2/track/{track_id}?format=json&vocalRemoval=false&market=from_token"
        );
        if let Ok(resp) = http
            .get(&url)
            .bearer_auth(&login.access_token)
            .header("client-token", &client_token)
            .header("app-platform", "WebPlayer")
            .timeout(Duration::from_secs(6))
            .send()
            .await
            && resp.status().is_success()
            && let Ok(json) = resp.json::<Value>().await
            && let Some(lyr) = lyrics::from_spotify(&json)
        {
            return Ok(Some(("Spotify".to_string(), lyr)));
        }
    }

    // 2. LRCLIB (upstream Spotifast primary external lyrics provider, disk cached)
    if let Ok(Some(lyr)) = lyrics::fetch(http, cache_dir, query).await {
        return Ok(Some(("LRCLIB".to_string(), lyr)));
    }

    // 3. Genius (public search + HTML lyrics container scrape)
    if let Some(lyr) = fetch_genius_lyrics(http, &query.artist, &query.title).await {
        return Ok(Some(("Genius".to_string(), lyr)));
    }

    // 4. Musixmatch (best-effort desktop API / fallback gracefully if captcha/rate-limited)
    if let Some(lyr) = fetch_musixmatch_lyrics(http, &query.artist, &query.title).await {
        return Ok(Some(("Musixmatch".to_string(), lyr)));
    }

    // 5. Lyrics.ovh plain-text fallback
    if let Some(lyr) = fetch_lyrics_ovh(http, &query.artist, &query.title).await {
        return Ok(Some(("Lyrics.ovh".to_string(), lyr)));
    }

    Ok(None)
}

pub(super) async fn fetch_genius_lyrics(
    http: &reqwest::Client,
    artist: &str,
    title: &str,
) -> Option<Lyrics> {
    if !genius_breaker().allow_request(Instant::now()) {
        return None;
    }
    let res = fetch_genius_lyrics_inner(http, artist, title).await;
    if res.is_some() {
        genius_breaker().record_success();
    } else {
        genius_breaker().record_failure(Instant::now());
    }
    res
}

async fn fetch_genius_lyrics_inner(
    http: &reqwest::Client,
    artist: &str,
    title: &str,
) -> Option<Lyrics> {
    let q = format!("{artist} {title}");
    let resp = http
        .get("https://genius.com/api/search/multi")
        .query(&[("q", q.as_str())])
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux armv7l) AppleWebKit/537.36",
        )
        .timeout(Duration::from_secs(6))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json = resp.json::<Value>().await.ok()?;
    let sections = json.pointer("/response/sections")?.as_array()?;
    let mut song_url: Option<String> = None;
    for sec in sections {
        if sec.get("type").and_then(Value::as_str) == Some("song")
            && let Some(hits) = sec.get("hits").and_then(Value::as_array)
            && let Some(first) = hits.first()
            && let Some(url) = first.pointer("/result/url").and_then(Value::as_str)
        {
            song_url = Some(url.to_string());
            break;
        }
    }
    let page_url = song_url?;
    let html_resp = http
        .get(&page_url)
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (X11; Linux armv7l) AppleWebKit/537.36",
        )
        .timeout(Duration::from_secs(8))
        .send()
        .await
        .ok()?;
    if !html_resp.status().is_success() {
        return None;
    }
    let html = read_bounded_utf8(html_resp, GENIUS_MAX_HTML_BYTES).await?;
    let lines = extract_genius_lines(&html);
    if lines.is_empty() {
        None
    } else {
        Some(Lyrics {
            lines,
            synced: false,
            instrumental: false,
        })
    }
}

pub(super) fn extract_genius_lines(html: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("data-lyrics-container=\"true\"") {
        let after_attr = &rest[pos..];
        let Some(gt) = after_attr.find('>') else {
            break;
        };
        let content_start = &after_attr[gt + 1..];
        let (cleaned_text, consumed) = extract_balanced_genius_container(content_start);
        for line in cleaned_text.lines() {
            let decoded = decode_basic_entities(line);
            let trimmed = decoded.trim();
            if trimmed.is_empty() || is_genius_noise_line(trimmed) {
                continue;
            }
            out.push(LyricLine {
                at_ms: None,
                text: trimmed.to_string(),
            });
        }
        rest = &content_start[consumed.min(content_start.len())..];
    }
    out
}

/// Walks a `<div data-lyrics-container="true">...</div>` block with balanced `<div>` depth,
/// stripping Genius header/contributor/ad subtrees (`data-exclude-from-selection="true"`,
/// `LyricsHeader`, `RightSidebar`, `<script>`, `<style>`, `<svg>`, `<button>`, `<noscript>`).
pub(super) fn extract_balanced_genius_container(s: &str) -> (String, usize) {
    let mut out = String::with_capacity(2048);
    let mut i = 0usize;
    let bytes = s.as_bytes();
    let mut div_depth: i32 = 1;
    let mut excluded_div_depth: i32 = 0;
    let mut skip_tag: Option<&'static str> = None;

    while i < bytes.len() && div_depth > 0 {
        if bytes[i] == b'<' {
            let Some(rel_end) = s[i..].find('>') else {
                break;
            };
            let tag_raw = &s[i + 1..i + rel_end];
            let tag_trim = tag_raw.trim();
            let tag_lower = tag_trim.to_ascii_lowercase();
            let next_i = i + rel_end + 1;

            if let Some(closing) = skip_tag {
                if tag_lower.starts_with('/') && tag_lower[1..].trim_start().starts_with(closing) {
                    skip_tag = None;
                }
                i = next_i;
                continue;
            }

            if tag_lower.starts_with("script") {
                skip_tag = Some("script");
            } else if tag_lower.starts_with("style") {
                skip_tag = Some("style");
            } else if tag_lower.starts_with("svg") {
                skip_tag = Some("svg");
            } else if tag_lower.starts_with("button") {
                skip_tag = Some("button");
            } else if tag_lower.starts_with("noscript") {
                skip_tag = Some("noscript");
            } else if tag_lower.starts_with("div")
                && (tag_lower.len() == 3 || tag_lower.as_bytes()[3].is_ascii_whitespace())
            {
                let self_closing = tag_lower.ends_with('/');
                if !self_closing {
                    div_depth += 1;
                    if excluded_div_depth > 0
                        || tag_lower.contains("data-exclude-from-selection=\"true\"")
                        || tag_lower.contains("lyricsheader")
                        || tag_lower.contains("rightsidebar")
                        || tag_lower.contains("inreadad")
                        || tag_lower.contains("adcontainer")
                    {
                        excluded_div_depth += 1;
                    }
                }
            } else if tag_lower.starts_with("/div") {
                if excluded_div_depth > 0 {
                    excluded_div_depth -= 1;
                } else if !out.ends_with('\n') {
                    out.push('\n');
                }
                div_depth -= 1;
            } else if excluded_div_depth == 0
                && (tag_lower == "br"
                    || tag_lower == "br/"
                    || tag_lower.starts_with("br ")
                    || tag_lower.starts_with("/p"))
            {
                out.push('\n');
            }
            i = next_i;
        } else {
            let next_lt = s[i..].find('<').map(|p| i + p).unwrap_or(bytes.len());
            if skip_tag.is_none() && excluded_div_depth == 0 {
                out.push_str(&s[i..next_lt]);
            }
            i = next_lt;
        }
    }
    (out, i)
}

pub(super) fn is_genius_noise_line(line: &str) -> bool {
    let trimmed = line.trim();
    // Strip Genius section headers such as [Припев], [Куплет 1], [Chorus], [Verse 2], [Bridge], etc.
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "embed"
        || lower == "read more"
        || lower == "share url"
        || lower == "copy"
        || lower == "contributors"
        || lower == "translations"
        || lower == "lyrics"
        || lower.starts_with("you might also like")
        || lower.starts_with("get tickets as low as")
        || lower.starts_with("see upcoming ")
        || lower.ends_with(" lyrics")
        || lower.contains("contributors")
            && lower.chars().next().is_some_and(|c| c.is_ascii_digit())
        || lower.contains("translations") && lower.len() < 40
    {
        return true;
    }
    // Trailing "123Embed" glued by Genius at the end of a song.
    if lower.ends_with("embed") && lower.len() <= 12 {
        return true;
    }
    false
}

pub(super) fn decode_basic_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&#8217;", "’")
        .replace("&#8216;", "‘")
        .replace("&#8220;", "“")
        .replace("&#8221;", "”")
        .replace("&#8212;", "—")
        .replace("&#8211;", "–")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

pub(super) fn normalize_match_tokens(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

pub(super) fn musixmatch_track_matches(
    req_artist: &str,
    req_title: &str,
    got_artist: &str,
    got_title: &str,
) -> bool {
    let req_t = normalize_match_tokens(req_title);
    let got_t = normalize_match_tokens(got_title);
    if req_t.is_empty() || got_t.is_empty() {
        return false;
    }
    let title_hits = req_t.iter().filter(|w| got_t.contains(w)).count();
    if title_hits == 0 || title_hits * 2 < req_t.len().min(got_t.len()) {
        return false;
    }
    let primary_artist = req_artist.split(',').next().unwrap_or(req_artist).trim();
    let req_a = normalize_match_tokens(primary_artist);
    let got_a = normalize_match_tokens(got_artist);
    if req_a.is_empty() || got_a.is_empty() {
        return true;
    }
    req_a.iter().any(|w| got_a.contains(w))
}

pub(super) fn parse_musixmatch_response(json: &Value, artist: &str, title: &str) -> Option<Lyrics> {
    let top_status = json
        .pointer("/message/header/status_code")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if top_status != 200 {
        return None;
    }
    // Verify the matched track actually corresponds to the requested song;
    // Musixmatch returns an unrelated placeholder track when a token is invalid/throttled.
    let track = json.pointer("/message/body/macro_calls/matcher.track.get/message/body/track")?;
    let got_title = track
        .get("track_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let got_artist = track
        .get("artist_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !musixmatch_track_matches(artist, title, got_artist, got_title) {
        return None;
    }

    let lyr_status = json
        .pointer("/message/body/macro_calls/track.lyrics.get/message/header/status_code")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if lyr_status != 200 {
        return None;
    }
    let body = json
        .pointer("/message/body/macro_calls/track.lyrics.get/message/body/lyrics/lyrics_body")
        .and_then(Value::as_str)?;
    let lines: Vec<LyricLine> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains("*******") && !l.starts_with("..."))
        .map(|l| LyricLine {
            at_ms: None,
            text: l.to_string(),
        })
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(Lyrics {
            lines,
            synced: false,
            instrumental: false,
        })
    }
}

pub(super) async fn fetch_musixmatch_lyrics(
    http: &reqwest::Client,
    artist: &str,
    title: &str,
) -> Option<Lyrics> {
    if !musixmatch_breaker().allow_request(Instant::now()) {
        return None;
    }
    let res = fetch_musixmatch_lyrics_inner(http, artist, title).await;
    if res.is_some() {
        musixmatch_breaker().record_success();
    } else {
        musixmatch_breaker().record_failure(Instant::now());
    }
    res
}

async fn fetch_musixmatch_lyrics_inner(
    http: &reqwest::Client,
    artist: &str,
    title: &str,
) -> Option<Lyrics> {
    let primary_artist = artist.split(',').next().unwrap_or(artist).trim();
    let tok_resp = http
        .get("https://apic-desktop.musixmatch.com/ws/1.1/token.get")
        .query(&[("app_id", "web-desktop-app-v1.0"), ("format", "json")])
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
        )
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    if !tok_resp.status().is_success() {
        return None;
    }
    let tok_json = tok_resp.json::<Value>().await.ok()?;
    let user_token = tok_json
        .pointer("/message/body/user_token")
        .and_then(Value::as_str)?;
    if user_token.is_empty() || user_token.chars().all(|c| c == '0') {
        return None;
    }

    let resp = http
        .get("https://apic-desktop.musixmatch.com/ws/1.1/macro.subtitles.get")
        .query(&[
            ("format", "json"),
            ("namespace", "lyrics_richsynched"),
            ("subtitle_format", "mxm"),
            ("app_id", "web-desktop-app-v1.0"),
            ("usertoken", user_token),
            ("q_track", title),
            ("q_artist", primary_artist),
        ])
        .header(
            reqwest::header::USER_AGENT,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36",
        )
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json = resp.json::<Value>().await.ok()?;
    parse_musixmatch_response(&json, primary_artist, title)
}

pub(super) async fn fetch_lyrics_ovh(
    http: &reqwest::Client,
    artist: &str,
    title: &str,
) -> Option<Lyrics> {
    let primary_artist = artist.split(',').next().unwrap_or(artist).trim();
    let resp = http
        .get(format!(
            "https://api.lyrics.ovh/v1/{}/{}",
            urlencoding::encode(primary_artist),
            urlencoding::encode(title)
        ))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json = resp.json::<Value>().await.ok()?;
    let raw = json.get("lyrics").and_then(Value::as_str)?;
    let lines: Vec<LyricLine> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| LyricLine {
            at_ms: None,
            text: l.to_string(),
        })
        .collect();
    if lines.is_empty() {
        None
    } else {
        Some(Lyrics {
            lines,
            synced: false,
            instrumental: false,
        })
    }
}

#[cfg(test)]
mod breaker_tests {
    use super::*;

    #[test]
    fn circuit_breaker_opens_after_3_failures_for_300s() {
        let cb = ProviderCircuitBreaker::new();
        let t0 = Instant::now();
        assert!(cb.allow_request(t0));
        cb.record_failure(t0);
        assert!(cb.allow_request(t0));
        cb.record_failure(t0);
        assert!(cb.allow_request(t0));
        cb.record_failure(t0);
        assert!(!cb.allow_request(t0 + Duration::from_secs(10)));
        assert!(!cb.allow_request(t0 + Duration::from_secs(299)));
        assert!(cb.allow_request(t0 + Duration::from_secs(300)));
    }
}
