//! End-to-end integration tests for the LG webOS 3.5 authentication,
//! session lifecycle, LAN Companion QR server, and sealed credential storage.
#![cfg(all(feature = "webos", not(feature = "desktop")))]

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use spotifast::auth::{PLAYBACK_CLIENT_ID, StoredToken, TokenResponse, WEB_SCOPES};
use spotifast::credentials::{Grant as CredGrant, Slot, Store};
use spotifast::paths::AppDirs;
use spotifast::platform::webos::auth_session::{
    AccountPlan, Endpoints, PlaybackAuthState, SignInProblem, WebAuthState, WebOsAuthSession,
};
use spotifast::platform::webos::tv_auth::{QrMatrix, TvAuthCompanion};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

struct TempSandbox {
    root: PathBuf,
}

impl TempSandbox {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "spotifast-webos-auth-it-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn dirs(&self) -> AppDirs {
        let data = self.root.join("data");
        AppDirs {
            config: data.clone(),
            state: data,
            cache: self.root.join("cache"),
        }
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Clone)]
struct MockSpotifyConfig {
    product: Arc<Mutex<String>>,
    account_id: Arc<Mutex<String>>,
    reject_refresh: Arc<AtomicBool>,
    offline: Arc<AtomicBool>,
    refresh_calls: Arc<AtomicUsize>,
}

impl MockSpotifyConfig {
    fn new(account_id: &str, product: &str) -> Self {
        Self {
            product: Arc::new(Mutex::new(product.to_string())),
            account_id: Arc::new(Mutex::new(account_id.to_string())),
            reject_refresh: Arc::new(AtomicBool::new(false)),
            offline: Arc::new(AtomicBool::new(false)),
            refresh_calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

async fn spawn_mock_spotify(cfg: MockSpotifyConfig) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let cfg = cfg.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                if cfg.offline.load(Ordering::SeqCst) {
                    let _ = stream.shutdown().await;
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let target = first_line.split_whitespace().nth(1).unwrap_or("/");
                let body_part = req.split("\r\n\r\n").nth(1).unwrap_or("");

                let (status, json) = if target == "/api/token" {
                    if body_part.contains("grant_type=refresh_token") {
                        cfg.refresh_calls.fetch_add(1, Ordering::SeqCst);
                        if cfg.reject_refresh.load(Ordering::SeqCst) {
                            (
                                "400 Bad Request",
                                r#"{"error":"invalid_grant","error_description":"revoked"}"#
                                    .to_string(),
                            )
                        } else {
                            (
                                "200 OK",
                                serde_json::json!({
                                    "access_token": "refreshed-web-access-token-secret",
                                    "refresh_token": "refreshed-web-refresh-token-secret",
                                    "expires_in": 3600,
                                    "scope": WEB_SCOPES.join(" ")
                                })
                                .to_string(),
                            )
                        }
                    } else if body_part.contains("code=spotifast-client-check") {
                        (
                            "400 Bad Request",
                            r#"{"error":"invalid_grant","error_description":"Invalid authorization code"}"#
                                .to_string(),
                        )
                    } else if body_part.contains(PLAYBACK_CLIENT_ID) {
                        (
                            "200 OK",
                            serde_json::json!({
                                "access_token": "playback-streaming-access-secret",
                                "refresh_token": "playback-refresh-secret",
                                "expires_in": 3600,
                                "scope": "streaming"
                            })
                            .to_string(),
                        )
                    } else {
                        (
                            "200 OK",
                            serde_json::json!({
                                "access_token": "initial-web-access-token-secret",
                                "refresh_token": "initial-web-refresh-token-secret",
                                "expires_in": 3600,
                                "scope": WEB_SCOPES.join(" ")
                            })
                            .to_string(),
                        )
                    }
                } else if target == "/v1/me" {
                    let id = cfg.account_id.lock().unwrap().clone();
                    let prod = cfg.product.lock().unwrap().clone();
                    (
                        "200 OK",
                        serde_json::json!({
                            "id": id,
                            "display_name": "WebOS Listener",
                            "product": prod
                        })
                        .to_string(),
                    )
                } else {
                    ("404 Not Found", r#"{"error":"not_found"}"#.to_string())
                };

                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, handle)
}

fn extract_state(url: &str) -> String {
    url.split('&')
        .find_map(|p| p.strip_prefix("state="))
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn companion_dual_grant_persists_across_restart_and_never_leaks_plaintext() {
    let sandbox = TempSandbox::new("dual-grant-restart");
    let cfg = MockSpotifyConfig::new("tv-user-premium", "premium");
    let (mock_addr, mock_handle) = spawn_mock_spotify(cfg.clone()).await;
    let endpoints = Endpoints {
        token_url: format!("http://{mock_addr}/api/token"),
        api_base_url: format!("http://{mock_addr}/v1"),
    };
    let http = spotifast::http::webos_http_client().unwrap();

    // 1. First TV boot: pair via LAN Companion + complete both OAuth stages.
    {
        let store = Arc::new(Store::new(sandbox.dirs()));
        let companion = TvAuthCompanion::start_with_options(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            endpoints.clone(),
            store,
            http.clone(),
            None,
        )
        .unwrap();

        let qr = QrMatrix::from_url(companion.companion_url()).unwrap();
        assert!(qr.width >= 21);
        assert_eq!(qr.modules.len(), qr.width * qr.width);

        let base = format!("http://{}", companion.local_addr());
        let token = companion.lan_token().to_string();

        // Start Web API OAuth
        let start_web: serde_json::Value = http
            .post(format!("{base}/api/web/start?t={token}"))
            .json(&serde_json::json!({"client_id": "0123456789abcdef0123456789abcdef"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let web_url = start_web["authorize_url"].as_str().unwrap();
        assert!(web_url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8989%2Flogin"));
        let web_state = extract_state(web_url);

        // Complete Web API OAuth
        let cb_web = http
            .post(format!("{base}/api/web/callback?t={token}"))
            .json(&serde_json::json!({
                "callback_url": format!("http://127.0.0.1:8989/login?code=web-code-1&state={web_state}")
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(cb_web.status(), 200);
        let snap: serde_json::Value = cb_web.json().await.unwrap();
        assert_eq!(snap["web_status"], "signed_in");
        assert_eq!(snap["plan"], "premium");
        assert!(!snap.to_string().contains("secret"));

        // Start Playback OAuth
        let start_pb: serde_json::Value = http
            .post(format!("{base}/api/playback/start?t={token}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let pb_url = start_pb["authorize_url"].as_str().unwrap();
        assert!(pb_url.contains(PLAYBACK_CLIENT_ID));
        assert!(pb_url.contains("show_dialog=true"));
        let pb_state = extract_state(pb_url);

        // Complete Playback OAuth
        let cb_pb = http
            .post(format!("{base}/api/playback/callback?t={token}"))
            .json(&serde_json::json!({
                "callback_url": format!("http://127.0.0.1:8898/login?code=pb-code-1&state={pb_state}")
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(cb_pb.status(), 200);
        let snap: serde_json::Value = cb_pb.json().await.unwrap();
        assert_eq!(snap["playback_status"], "ready_to_connect");
        assert!(!snap.to_string().contains("secret"));
    }

    // Verify no plaintext secrets exist anywhere on disk under sandbox root.
    let creds_dir = sandbox.dirs().state.join("credentials");
    for entry in fs::read_dir(&creds_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) == Some("sealed") {
            let raw = fs::read(&path).unwrap();
            let lossy = String::from_utf8_lossy(&raw);
            assert!(!lossy.contains("initial-web-access-token-secret"));
            assert!(!lossy.contains("initial-web-refresh-token-secret"));
        }
    }

    // 2. Simulate TV reboot: start a fresh Store + WebOsAuthSession and restore.
    let store2 = Arc::new(Store::new(sandbox.dirs()));
    let mut session2 = WebOsAuthSession::with_endpoints(store2, http, endpoints);
    session2.restore().await;
    assert!(matches!(
        session2.web_state(),
        WebAuthState::SignedIn {
            account_id,
            plan: AccountPlan::Premium,
            ..
        } if account_id == "tv-user-premium"
    ));

    mock_handle.abort();
}

#[tokio::test]
async fn free_account_allows_web_browsing_but_blocks_playback_oauth_via_companion() {
    let sandbox = TempSandbox::new("free-account");
    let cfg = MockSpotifyConfig::new("tv-user-free", "free");
    let (mock_addr, mock_handle) = spawn_mock_spotify(cfg).await;
    let endpoints = Endpoints {
        token_url: format!("http://{mock_addr}/api/token"),
        api_base_url: format!("http://{mock_addr}/v1"),
    };
    let http = spotifast::http::webos_http_client().unwrap();
    let store = Arc::new(Store::new(sandbox.dirs()));
    let companion = TvAuthCompanion::start_with_options(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        endpoints,
        store,
        http.clone(),
        None,
    )
    .unwrap();

    let base = format!("http://{}", companion.local_addr());
    let token = companion.lan_token();
    let start_web: serde_json::Value = http
        .post(format!("{base}/api/web/start?t={token}"))
        .json(&serde_json::json!({"client_id": "0123456789abcdef0123456789abcdef"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let web_state = extract_state(start_web["authorize_url"].as_str().unwrap());

    let snap: serde_json::Value = http
        .post(format!("{base}/api/web/callback?t={token}"))
        .json(&serde_json::json!({
            "callback_url": format!("http://127.0.0.1:8989/login?code=free-code&state={web_state}")
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap["web_status"], "signed_in");
    assert_eq!(snap["plan"], "free");
    assert_eq!(snap["playback_status"], "premium_required");

    // Playback start must be refused on Free account (403).
    let pb_resp = http
        .post(format!("{base}/api/playback/start?t={token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(pb_resp.status(), 403);

    mock_handle.abort();
}

#[tokio::test]
async fn expired_token_refreshes_on_boot_and_offline_retains_until_network_returns() {
    let sandbox = TempSandbox::new("refresh-offline");
    let cfg = MockSpotifyConfig::new("tv-user-refresh", "premium");
    let (mock_addr, mock_handle) = spawn_mock_spotify(cfg.clone()).await;
    let endpoints = Endpoints {
        token_url: format!("http://{mock_addr}/api/token"),
        api_base_url: format!("http://{mock_addr}/v1"),
    };
    let http = spotifast::http::webos_http_client().unwrap();

    // Seed an expired Personal token in sealed storage.
    let store = Arc::new(Store::new(sandbox.dirs()));
    let lease = store.lease(Slot::Personal);
    let mut expired = StoredToken::from_response(
        "0123456789abcdef0123456789abcdef",
        TokenResponse {
            access_token: "stale-access".into(),
            refresh_token: Some("valid-refresh".into()),
            expires_in: Some(0),
            scope: Some(WEB_SCOPES.join(" ")),
        },
        None,
    )
    .unwrap();
    expired.expires_at = 1;
    assert!(lease.save(CredGrant::Web(expired)).await.is_ok());

    // Offline boot: must retain token in Store and report OfflineRetained.
    cfg.offline.store(true, Ordering::SeqCst);
    let mut session = WebOsAuthSession::with_endpoints(store.clone(), http.clone(), endpoints);
    session.restore().await;
    assert!(matches!(
        session.web_state(),
        WebAuthState::OfflineRetained { .. }
    ));

    // Network returns: ensure_fresh_web_token refreshes and verifies /v1/me.
    cfg.offline.store(false, Ordering::SeqCst);
    let fresh = session.ensure_fresh_web_token().await.unwrap();
    assert_eq!(fresh, "refreshed-web-access-token-secret");
    assert_eq!(cfg.refresh_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        session.web_state(),
        WebAuthState::SignedIn {
            account_id,
            plan: AccountPlan::Premium,
            ..
        } if account_id == "tv-user-refresh"
    ));

    // Token is still in sealed Store.
    assert!(
        store
            .lease(Slot::Personal)
            .load()
            .await
            .unwrap()
            .grant
            .is_some()
    );

    // sign_out clears everything cleanly.
    session.sign_out().await;
    assert_eq!(session.web_state(), &WebAuthState::SignedOut);
    assert_eq!(session.playback_state(), &PlaybackAuthState::Unavailable);
    assert!(
        store
            .lease(Slot::Personal)
            .load()
            .await
            .unwrap()
            .grant
            .is_none()
    );
    assert!(
        store
            .lease(Slot::Playback)
            .load()
            .await
            .unwrap()
            .grant
            .is_none()
    );

    // Revoked refresh token: reject_refresh -> revokes slot & Refused(Expired).
    cfg.reject_refresh.store(true, Ordering::SeqCst);
    let lease2 = store.lease(Slot::Personal);
    let mut expired2 = StoredToken::from_response(
        "0123456789abcdef0123456789abcdef",
        TokenResponse {
            access_token: "stale2".into(),
            refresh_token: Some("revoked-refresh".into()),
            expires_in: Some(0),
            scope: Some(WEB_SCOPES.join(" ")),
        },
        None,
    )
    .unwrap();
    expired2.expires_at = 1;
    assert!(lease2.save(CredGrant::Web(expired2)).await.is_ok());

    let mut session2 = WebOsAuthSession::with_endpoints(
        store.clone(),
        http,
        Endpoints {
            token_url: format!("http://{mock_addr}/api/token"),
            api_base_url: format!("http://{mock_addr}/v1"),
        },
    );
    session2.restore().await;
    assert_eq!(
        session2.web_state(),
        &WebAuthState::Refused(SignInProblem::Expired)
    );
    assert!(
        store
            .lease(Slot::Personal)
            .load()
            .await
            .unwrap()
            .grant
            .is_none()
    );

    mock_handle.abort();
}

#[tokio::test]
async fn companion_http_hardening_cookie_redirect_host_smuggling_and_lockout() {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let tmp = TempSandbox::new("http_hardening");
    let store = Arc::new(Store::new(tmp.dirs()));
    let companion = TvAuthCompanion::start_with_options(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        Endpoints::default(),
        store,
        spotifast::http::webos_http_client().unwrap(),
        None,
    )
    .expect("companion start");
    let url = companion.companion_url().to_string();
    let (base, token) = url.split_once("?t=").expect("companion url has ?t=");
    let addr = base
        .strip_prefix("http://")
        .expect("http:// prefix")
        .trim_end_matches('/');

    let send_raw = |raw: &str| -> String {
        let mut s = TcpStream::connect(addr).expect("connect companion");
        s.set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        resp
    };

    // 1. GET /?t=<token> -> 302 Found + Set-Cookie: spotifast_lan=<token>; HttpOnly; SameSite=Strict; Path=/
    let r1 = send_raw(&format!(
        "GET /?t={token} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    ));
    assert!(
        r1.starts_with("HTTP/1.1 302 Found"),
        "expected 302, got: {r1}"
    );
    assert!(r1.contains(&format!(
        "Set-Cookie: spotifast_lan={token}; HttpOnly; SameSite=Strict; Path=/"
    )));
    assert!(r1.contains("Location: /\r\n"));

    // 2. GET /api/status with Cookie ONLY -> 200 OK
    let r2 = send_raw(&format!(
        "GET /api/status HTTP/1.1\r\nHost: {addr}\r\nCookie: spotifast_lan={token}\r\nConnection: close\r\n\r\n"
    ));
    assert!(
        r2.starts_with("HTTP/1.1 200 OK"),
        "expected 200 with cookie, got: {r2}"
    );

    // 3. GET / with Cookie ONLY -> 200 OK and HTML does NOT leak token
    let r3 = send_raw(&format!(
        "GET / HTTP/1.1\r\nHost: {addr}\r\nCookie: spotifast_lan={token}\r\nConnection: close\r\n\r\n"
    ));
    assert!(
        r3.starts_with("HTTP/1.1 200 OK"),
        "expected 200 HTML, got: {r3}"
    );
    assert!(!r3.contains(token), "HTML must not embed LAN token");

    // 4. Host: evil.com -> 403 Forbidden
    let r4 = send_raw(&format!(
        "GET /api/status HTTP/1.1\r\nHost: evil.com\r\nCookie: spotifast_lan={token}\r\nConnection: close\r\n\r\n"
    ));
    assert!(
        r4.starts_with("HTTP/1.1 403 Forbidden"),
        "expected 403 for evil.com, got: {r4}"
    );

    // 5. Transfer-Encoding: chunked -> 400 Bad Request
    let r5 = send_raw(&format!(
        "POST /api/cancel HTTP/1.1\r\nHost: {addr}\r\nTransfer-Encoding: chunked\r\nCookie: spotifast_lan={token}\r\nConnection: close\r\n\r\n0\r\n\r\n"
    ));
    assert!(
        r5.starts_with("HTTP/1.1 400 Bad Request"),
        "expected 400 for TE:chunked, got: {r5}"
    );

    // 6. Duplicate Content-Length -> 400 Bad Request
    let r6 = send_raw(&format!(
        "POST /api/cancel HTTP/1.1\r\nHost: {addr}\r\nContent-Length: 2\r\nContent-Length: 2\r\nCookie: spotifast_lan={token}\r\nConnection: close\r\n\r\n{{}}"
    ));
    assert!(
        r6.starts_with("HTTP/1.1 400 Bad Request"),
        "expected 400 for dup CL, got: {r6}"
    );

    // 7. 10 consecutive 401s -> 11th request locked out with 429 Too Many Requests
    for _ in 0..10 {
        let r = send_raw(&format!(
            "GET /api/status HTTP/1.1\r\nHost: {addr}\r\nX-Companion-Token: wrong\r\nConnection: close\r\n\r\n"
        ));
        assert!(
            r.starts_with("HTTP/1.1 401 Unauthorized"),
            "expected 401, got: {r}"
        );
    }
    let r_locked = send_raw(&format!(
        "GET /api/status HTTP/1.1\r\nHost: {addr}\r\nCookie: spotifast_lan={token}\r\nConnection: close\r\n\r\n"
    ));
    assert!(
        r_locked.starts_with("HTTP/1.1 429 Too Many Requests"),
        "expected 429 lockout, got: {r_locked}"
    );

    drop(companion);
}
