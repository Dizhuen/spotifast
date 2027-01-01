//! Rate-limited Spotify Web API transport with 429 backoff and token refresh.

use super::queue_sync::connect_play_window;
use super::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use librespot_core::authentication::Credentials;
use serde_json::Value;

use crate::platform::webos::log_server;

pub struct AuthTokenFetcher {
    pub fresh_web_token: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    pub playback_credentials: Arc<dyn Fn() -> Option<Credentials> + Send + Sync>,
    pub on_playback_connected: Arc<dyn Fn(Credentials) + Send + Sync>,
}

/// Shared Spotify Web API rate-limit coordinator matching `src/api/client.rs`.
#[derive(Clone)]
pub(super) struct QuotaTransport {
    http: reqwest::Client,
    cooldown_until: Arc<Mutex<Instant>>,
}

impl QuotaTransport {
    pub(super) fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            cooldown_until: Arc::new(Mutex::new(Instant::now())),
        }
    }

    pub(super) fn set_cooldown(&self, retry_after: Duration) {
        let until = Instant::now() + retry_after;
        let mut g = self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if until > *g {
            *g = until;
        }
    }

    pub(super) async fn wait_cooldown(&self) {
        let until = *self
            .cooldown_until
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if until > now {
            let wait = (until - now).min(MAX_RETRY_AFTER);
            tokio::time::sleep(wait).await;
        }
    }

    pub(super) async fn get_json(&mut self, token: &str, path: &str) -> Result<Value, String> {
        let url = format!("{SPOTIFY_API_BASE}{path}");
        for attempt in 0..=RATE_LIMIT_RETRIES {
            self.wait_cooldown().await;
            let resp = self
                .http
                .get(&url)
                .bearer_auth(token)
                .timeout(Duration::from_secs(12))
                .send()
                .await
                .map_err(|e| format!("network error: {e}"))?;
            let status = resp.status();
            if status.as_u16() == 429 {
                let retry_after = parse_retry_after(resp.headers());
                self.set_cooldown(retry_after);
                log_server::push_log(
                    "WARN",
                    &format!(
                        "[LIVE] Spotify 429 rate limit on {path}; cooling down for {}s (attempt {}/{})",
                        retry_after.as_secs(),
                        attempt + 1,
                        RATE_LIMIT_RETRIES + 1
                    ),
                );
                if attempt < RATE_LIMIT_RETRIES {
                    continue;
                }
                return Err(format!(
                    "Rate limited (429), retry after {}s",
                    retry_after.as_secs()
                ));
            }
            if status.as_u16() == 204 {
                return Ok(Value::Null);
            }
            if !status.is_success() {
                return Err(format!("HTTP {}", status.as_u16()));
            }
            return resp
                .json::<Value>()
                .await
                .map_err(|e| format!("json parse error: {e}"));
        }
        Err("Rate limited (429)".to_string())
    }

    pub(super) async fn put_empty(&mut self, token: &str, path: &str) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}{path}");
        let resp = self
            .http
            .put(&url)
            .bearer_auth(token)
            .header("Content-Length", "0")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.set_cooldown(wait);
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }

    pub(super) async fn delete_empty(&mut self, token: &str, path: &str) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}{path}");
        let resp = self
            .http
            .delete(&url)
            .bearer_auth(token)
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.set_cooldown(wait);
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }

    pub(super) async fn post_empty(&mut self, token: &str, path: &str) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}{path}");
        let resp = self
            .http
            .post(&url)
            .bearer_auth(token)
            .header("Content-Length", "0")
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.set_cooldown(wait);
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }

    pub(super) async fn connect_play_uris(
        &mut self,
        token: &str,
        uris: &[String],
        start_index: usize,
    ) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}/me/player/play");
        let (window, offset) = connect_play_window(uris, start_index);
        let body = serde_json::json!({
            "uris": window,
            "offset": { "position": offset }
        });
        let resp = self
            .http
            .put(&url)
            .bearer_auth(token)
            .json(&body)
            .timeout(Duration::from_secs(8))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.set_cooldown(wait);
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }

    #[allow(dead_code)]
    pub(super) async fn connect_play_context(
        &mut self,
        token: &str,
        context_uri: &str,
        offset_uri: Option<&str>,
    ) -> Result<(), String> {
        self.wait_cooldown().await;
        let url = format!("{SPOTIFY_API_BASE}/me/player/play");
        let body = if let Some(uri) = offset_uri {
            serde_json::json!({
                "context_uri": context_uri,
                "offset": { "uri": uri }
            })
        } else {
            serde_json::json!({
                "context_uri": context_uri
            })
        };
        let resp = self
            .http
            .put(&url)
            .bearer_auth(token)
            .json(&body)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| format!("network error: {e}"))?;
        if resp.status().as_u16() == 429 {
            let wait = parse_retry_after(resp.headers());
            self.set_cooldown(wait);
            return Err("Rate limited (429)".to_string());
        }
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(format!("HTTP {}", resp.status().as_u16()))
        }
    }
}

pub(super) fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .map(|d| d.clamp(Duration::from_secs(1), MAX_RETRY_AFTER))
        .unwrap_or(Duration::from_secs(3))
}
