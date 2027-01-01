use super::*;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener as TokioTcpListener;

use crate::auth::WEB_SCOPES;
use crate::paths::AppDirs;

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "spotifast-tv-auth-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn dirs(&self) -> AppDirs {
        AppDirs {
            config: self.path.join("config"),
            state: self.path.join("state"),
            cache: self.path.join("cache"),
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct MockSpotify {
    endpoints: Endpoints,
}

impl MockSpotify {
    async fn start() -> Self {
        let listener = TokioTcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");

                    let (status, resp_body) = if path == "/api/token" {
                        let form: HashMap<String, String> = body
                            .split('&')
                            .filter_map(|p| p.split_once('='))
                            .map(|(k, v)| {
                                (
                                    urlencoding::decode(k)
                                        .map(|s| s.into_owned())
                                        .unwrap_or_else(|_| k.to_string()),
                                    urlencoding::decode(v)
                                        .map(|s| s.into_owned())
                                        .unwrap_or_else(|_| v.to_string()),
                                )
                            })
                            .collect();
                        if form.get("code").map(String::as_str) == Some("spotifast-client-check") {
                            (400, r#"{"error":"invalid_grant"}"#.to_string())
                        } else {
                            (
                                200,
                                format!(
                                    r#"{{"access_token":"secret-access-token-123","refresh_token":"secret-refresh-token-456","expires_in":3600,"scope":"{}"}}"#,
                                    WEB_SCOPES.join(" ")
                                ),
                            )
                        }
                    } else if path == "/v1/me" {
                        (
                            200,
                            r#"{"id":"tv-user-1","display_name":"TV Listener","product":"premium"}"#
                                .to_string(),
                        )
                    } else {
                        (404, "not found".to_string())
                    };

                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        Self {
            endpoints: Endpoints {
                token_url: format!("http://{addr}/api/token"),
                api_base_url: format!("http://{addr}/v1"),
            },
        }
    }
}

fn extract_state(url: &str) -> String {
    let parsed = reqwest::Url::parse(url).unwrap();
    parsed
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

#[test]
fn qr_matrix_generates_square_modules() {
    let qr = QrMatrix::from_url("http://192.168.1.42:8788/?t=abc123").unwrap();
    assert!(qr.width > 0);
    assert_eq!(qr.modules.len(), qr.width * qr.width);
    assert!(qr.modules.iter().any(|&m| m));
    assert!(qr.modules.iter().any(|&m| !m));
}

#[tokio::test]
async fn companion_http_end_to_end_auth_flow_and_no_secrets_leaked() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mock = MockSpotify::start().await;
    let temp = TempDir::new("e2e");
    let store = Arc::new(Store::in_memory(temp.dirs()));
    let http = reqwest::Client::new();

    let change_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cb_counter = Arc::clone(&change_count);
    let companion = TvAuthCompanion::start_with_options(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        mock.endpoints.clone(),
        Arc::clone(&store),
        http.clone(),
        Some(Arc::new(move || {
            cb_counter.fetch_add(1, Ordering::SeqCst);
        })),
    )
    .unwrap();

    let base = format!("http://127.0.0.1:{}", companion.local_addr().port());
    let token = companion.lan_token().to_string();

    // 1. Unauthorized /api/status returns 401.
    let unauth = http.get(format!("{base}/api/status")).send().await.unwrap();
    assert_eq!(unauth.status(), 401);

    // 2. GET /?t=<token> sets HttpOnly cookie and redirects (302) to /, then Cookie authenticates GET /.
    let no_redir_http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let redir_resp = no_redir_http
        .get(format!("{base}/?t={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(redir_resp.status(), 302);
    let set_cookie = redir_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(set_cookie.contains(&format!("spotifast_lan={token}")));
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let html_resp = http
        .get(format!("{base}/"))
        .header("Cookie", format!("spotifast_lan={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(html_resp.status(), 200);
    let html = html_resp.text().await.unwrap();
    assert!(html.contains(&format!("http://127.0.0.1:{WEB_REDIRECT_PORT}/login")));
    assert!(!html.contains("secret-access-token"));
    assert!(!html.contains("secret-refresh-token"));

    // 3. POST /api/web/start -> POST /api/web/callback -> GET /api/status shows signed_in (premium).
    let client_id = "0123456789abcdef0123456789abcdef";
    let start_web = http
        .post(format!("{base}/api/web/start"))
        .header("X-Companion-Token", &token)
        .json(&serde_json::json!({ "client_id": client_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(start_web.status(), 200);
    let start_web_json: serde_json::Value = start_web.json().await.unwrap();
    let web_auth_url = start_web_json["authorize_url"].as_str().unwrap();
    let web_state = extract_state(web_auth_url);

    let cb_web = http
        .post(format!("{base}/api/web/callback"))
        .header("X-Companion-Token", &token)
        .json(&serde_json::json!({
            "callback_url": format!("http://127.0.0.1:{WEB_REDIRECT_PORT}/login?code=web-code&state={web_state}")
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cb_web.status(), 200);

    let status_after_web = http
        .get(format!("{base}/api/status?t={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(status_after_web.status(), 200);
    let status_text = status_after_web.text().await.unwrap();
    assert!(!status_text.contains("access_token"));
    assert!(!status_text.contains("refresh_token"));
    assert!(!status_text.contains("verifier"));
    assert!(!status_text.contains("auth_data"));
    assert!(!status_text.contains("secret-access-token"));
    assert!(!status_text.contains("secret-refresh-token"));
    let status_json: serde_json::Value = serde_json::from_str(&status_text).unwrap();
    assert_eq!(status_json["web_status"], "signed_in");
    assert_eq!(status_json["plan"], "premium");
    assert_eq!(status_json["account_id"], "tv-user-1");

    // 4. POST /api/playback/start -> POST /api/playback/callback -> ready_to_connect.
    let start_pb = http
        .post(format!("{base}/api/playback/start"))
        .header("X-Companion-Token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(start_pb.status(), 200);
    let start_pb_json: serde_json::Value = start_pb.json().await.unwrap();
    let pb_auth_url = start_pb_json["authorize_url"].as_str().unwrap();
    let pb_state = extract_state(pb_auth_url);

    let cb_pb = http
        .post(format!("{base}/api/playback/callback"))
        .header("X-Companion-Token", &token)
        .json(&serde_json::json!({
            "callback_url": format!("http://127.0.0.1:{PLAYBACK_REDIRECT_PORT}/login?code=pb-code&state={pb_state}")
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cb_pb.status(), 200);
    let cb_pb_json: serde_json::Value = cb_pb.json().await.unwrap();
    assert_eq!(cb_pb_json["playback_status"], "ready_to_connect");

    // 5. POST /api/signout -> signed_out and credentials revoked.
    let signout = http
        .post(format!("{base}/api/signout"))
        .header("X-Companion-Token", &token)
        .send()
        .await
        .unwrap();
    assert_eq!(signout.status(), 200);
    let signout_json: serde_json::Value = signout.json().await.unwrap();
    assert_eq!(signout_json["web_status"], "signed_out");
    assert_eq!(signout_json["playback_status"], "unavailable");
    assert!(change_count.load(Ordering::SeqCst) >= 4);
}

#[test]
fn host_validation_blocks_dns_rebinding_and_allows_lan_literals() {
    assert!(is_allowed_host(None));
    assert!(is_allowed_host(Some("127.0.0.1:8788")));
    assert!(is_allowed_host(Some("192.168.1.42:8788")));
    assert!(is_allowed_host(Some("192.168.1.42")));
    assert!(is_allowed_host(Some("[::1]:8788")));
    assert!(is_allowed_host(Some("localhost:8788")));
    assert!(is_allowed_host(Some("LOCALHOST")));
    assert!(!is_allowed_host(Some("evil.com")));
    assert!(!is_allowed_host(Some("evil.com:8788")));
    assert!(!is_allowed_host(Some("127.0.0.1.evil.com")));
    assert!(!is_allowed_host(Some("")));
}

#[test]
fn companion_html_omits_token_and_uses_same_origin_cookie() {
    let html = render_companion_html();
    assert!(!html.contains("const TOKEN"));
    assert!(!html.contains("?t="));
    assert!(html.contains("credentials: 'same-origin'"));
    assert!(html.contains("127.0.0.1:8989/login"));
    assert!(html.contains("127.0.0.1:8898/login"));
}

#[test]
fn auth_rate_limiter_locks_after_10_consecutive_failures_and_resets_on_success() {
    let mut limiter = AuthRateLimiter::default();
    let t0 = Instant::now();
    for _ in 0..9 {
        limiter.record_failure(t0);
        assert!(!limiter.is_locked(t0));
    }
    limiter.record_failure(t0);
    assert!(limiter.is_locked(t0));
    assert!(limiter.is_locked(t0 + Duration::from_secs(5)));
    assert!(!limiter.is_locked(t0 + Duration::from_secs(11)));
    limiter.record_failure(t0);
    limiter.record_success();
    assert_eq!(limiter.consecutive_failures, 0);
}
