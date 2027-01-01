use super::*;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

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
            "spotifast-auth-session-{label}-{}-{nanos}",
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

#[derive(Clone, Default)]
struct MockConfig {
    known_client: Option<bool>,
    me_status: u16,
    me_product: Option<String>,
    me_id: String,
    me_display_name: Option<String>,
    refresh_status: u16,
    refresh_error: Option<String>,
    fail_first_me_401: bool,
    offline_token_endpoint: bool,
    offline_me_endpoint: bool,
    token_counter: u32,
}

struct MockServer {
    endpoints: Endpoints,
    config: Arc<Mutex<MockConfig>>,
}

impl MockServer {
    async fn start(initial: MockConfig) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = Arc::new(Mutex::new(initial));
        let cfg = Arc::clone(&config);

        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let cfg = Arc::clone(&cfg);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut lines = req.lines();
                    let request_line = lines.next().unwrap_or("");
                    let path = request_line.split_whitespace().nth(1).unwrap_or("/");
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");

                    let (status, resp_body) = {
                        let mut c = cfg.lock().unwrap();
                        if path == "/api/token" {
                            if c.offline_token_endpoint {
                                (503, r#"{"error":"temporarily_unavailable"}"#.to_string())
                            } else {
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

                                if form.get("code").map(String::as_str)
                                    == Some("spotifast-client-check")
                                {
                                    match c.known_client {
                                        Some(false) => {
                                            (400, r#"{"error":"invalid_client"}"#.to_string())
                                        }
                                        Some(true) => {
                                            (400, r#"{"error":"invalid_grant"}"#.to_string())
                                        }
                                        None => (500, "unavailable".to_string()),
                                    }
                                } else if form.get("grant_type").map(String::as_str)
                                    == Some("refresh_token")
                                {
                                    if c.refresh_status >= 400 {
                                        let err =
                                            c.refresh_error.as_deref().unwrap_or("invalid_grant");
                                        (c.refresh_status, format!(r#"{{"error":"{err}"}}"#))
                                    } else {
                                        c.token_counter += 1;
                                        let idx = c.token_counter;
                                        (
                                            200,
                                            format!(
                                                r#"{{"access_token":"refreshed-access-{idx}","refresh_token":"refresh-{idx}","expires_in":3600,"scope":"{}"}}"#,
                                                WEB_SCOPES.join(" ")
                                            ),
                                        )
                                    }
                                } else {
                                    c.token_counter += 1;
                                    let idx = c.token_counter;
                                    (
                                        200,
                                        format!(
                                            r#"{{"access_token":"access-{idx}","refresh_token":"refresh-{idx}","expires_in":3600,"scope":"{}"}}"#,
                                            WEB_SCOPES.join(" ")
                                        ),
                                    )
                                }
                            }
                        } else if path == "/v1/me" {
                            if c.offline_me_endpoint {
                                (503, "offline".to_string())
                            } else if c.fail_first_me_401 {
                                c.fail_first_me_401 = false;
                                (401, r#"{"error":{"status":401}}"#.to_string())
                            } else if c.me_status >= 400 {
                                (
                                    c.me_status,
                                    format!(r#"{{"error":{{"status":{}}}}}"#, c.me_status),
                                )
                            } else {
                                let product_json = match &c.me_product {
                                    Some(p) => format!(r#""{p}""#),
                                    None => "null".to_string(),
                                };
                                let name_json = match &c.me_display_name {
                                    Some(n) => format!(r#""{n}""#),
                                    None => "null".to_string(),
                                };
                                (
                                    200,
                                    format!(
                                        r#"{{"id":"{}","display_name":{name_json},"product":{product_json}}}"#,
                                        c.me_id
                                    ),
                                )
                            }
                        } else {
                            (404, "not found".to_string())
                        }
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
            config,
        }
    }
}

fn test_http() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::new()
}

fn extract_state(url: &str) -> String {
    let parsed = reqwest::Url::parse(url).unwrap();
    parsed
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

#[tokio::test]
async fn premium_dual_grant_and_restore_across_restart() {
    let temp = TempDir::new("premium-dual");
    let server = MockServer::start(MockConfig {
        known_client: Some(true),
        me_status: 200,
        me_product: Some("premium".into()),
        me_id: "user-premium".into(),
        me_display_name: Some("Alex".into()),
        refresh_status: 200,
        ..Default::default()
    })
    .await;

    let store = Arc::new(Store::in_memory(temp.dirs()));
    let http = test_http();
    let mut session = WebOsAuthSession::with_endpoints(
        Arc::clone(&store),
        http.clone(),
        server.endpoints.clone(),
    );

    let client_id = "0123456789abcdef0123456789abcdef";
    let web_url = session.begin_web_signin(client_id).await.unwrap();
    let web_state = extract_state(&web_url);
    assert!(matches!(
        session.web_state(),
        WebAuthState::WaitingForOAuth {
            port: WEB_REDIRECT_PORT,
            ..
        }
    ));

    session
        .complete_web_callback(&format!(
            "http://127.0.0.1:{WEB_REDIRECT_PORT}/login?code=web-code&state={web_state}"
        ))
        .await
        .unwrap();

    assert_eq!(
        session.web_state(),
        &WebAuthState::SignedIn {
            account_id: "user-premium".into(),
            display_name: Some("Alex".into()),
            plan: AccountPlan::Premium,
        }
    );

    let pb_url = session.begin_playback_signin().await.unwrap();
    let pb_state = extract_state(&pb_url);
    assert!(matches!(
        session.playback_state(),
        PlaybackAuthState::Authorizing {
            port: PLAYBACK_REDIRECT_PORT,
            ..
        }
    ));

    let creds = session
        .complete_playback_callback(&format!(
            "http://127.0.0.1:{PLAYBACK_REDIRECT_PORT}/login?code=pb-code&state={pb_state}"
        ))
        .await
        .unwrap();
    assert_eq!(creds.username.as_deref(), Some("user-premium"));
    assert_eq!(session.playback_state(), &PlaybackAuthState::ReadyToConnect);

    let reusable = Credentials::with_password("user-premium", "reusable-token");
    session.on_librespot_connected(reusable, true).await;
    assert_eq!(
        session.playback_state(),
        &PlaybackAuthState::Connected {
            username: "user-premium".into()
        }
    );

    // Simulate app restart with a fresh session backed by the same Store.
    let mut restored =
        WebOsAuthSession::with_endpoints(Arc::clone(&store), http, server.endpoints.clone());
    restored.restore().await;
    assert_eq!(
        restored.web_state(),
        &WebAuthState::SignedIn {
            account_id: "user-premium".into(),
            display_name: Some("Alex".into()),
            plan: AccountPlan::Premium,
        }
    );
    assert_eq!(
        restored.playback_state(),
        &PlaybackAuthState::ReadyToConnect
    );
    assert!(restored.playback_credentials().is_some());
}

#[tokio::test]
async fn free_account_keeps_web_signed_in_and_gates_playback() {
    let temp = TempDir::new("free-gating");
    let server = MockServer::start(MockConfig {
        known_client: Some(true),
        me_status: 200,
        me_product: Some("free".into()),
        me_id: "user-free".into(),
        me_display_name: Some("Free Listener".into()),
        ..Default::default()
    })
    .await;

    let store = Arc::new(Store::in_memory(temp.dirs()));
    let mut session =
        WebOsAuthSession::with_endpoints(Arc::clone(&store), test_http(), server.endpoints.clone());

    let url = session
        .begin_web_signin("0123456789abcdef0123456789abcdef")
        .await
        .unwrap();
    let state = extract_state(&url);
    session
        .complete_web_callback(&format!("code=free-code&state={state}"))
        .await
        .unwrap();

    assert!(session.is_signed_in());
    assert!(session.has_web_token());
    assert_eq!(session.plan(), AccountPlan::Free);
    assert_eq!(
        session.playback_state(),
        &PlaybackAuthState::PremiumRequired
    );
    assert!(session.playback_credentials().is_none());

    // Attempting playback auth on Free must fail and keep PremiumRequired.
    let err = session.begin_playback_signin().await.unwrap_err();
    assert!(err.to_string().contains(PREMIUM_NEEDED));
    assert_eq!(
        session.playback_state(),
        &PlaybackAuthState::PremiumRequired
    );
}

#[tokio::test]
async fn client_id_validation_unknown_client_and_403_account_not_allowed() {
    let temp = TempDir::new("refusals");
    let server = MockServer::start(MockConfig {
        known_client: Some(false),
        me_status: 403,
        me_id: "blocked".into(),
        ..Default::default()
    })
    .await;

    let store = Arc::new(Store::in_memory(temp.dirs()));
    let mut session =
        WebOsAuthSession::with_endpoints(Arc::clone(&store), test_http(), server.endpoints.clone());

    // Malformed Client ID
    assert!(session.begin_web_signin("not-hex").await.is_err());
    assert_eq!(
        session.web_state(),
        &WebAuthState::Refused(SignInProblem::MalformedClientId)
    );

    // Unknown Client ID
    assert!(
        session
            .begin_web_signin("0123456789abcdef0123456789abcdef")
            .await
            .is_err()
    );
    assert_eq!(
        session.web_state(),
        &WebAuthState::Refused(SignInProblem::UnknownClient)
    );

    // Known client, but /v1/me returns 403 (Dev Mode owner mismatch)
    server.config.lock().unwrap().known_client = Some(true);
    let url = session
        .begin_web_signin("0123456789abcdef0123456789abcdef")
        .await
        .unwrap();
    let state = extract_state(&url);
    assert!(
        session
            .complete_web_callback(&format!("code=ok&state={state}"))
            .await
            .is_err()
    );
    assert_eq!(
        session.web_state(),
        &WebAuthState::Refused(SignInProblem::AccountNotAllowed)
    );
}

#[tokio::test]
async fn token_expiry_refresh_and_401_retry() {
    let temp = TempDir::new("refresh-401");
    let server = MockServer::start(MockConfig {
        known_client: Some(true),
        me_status: 200,
        me_product: Some("premium".into()),
        me_id: "user-1".into(),
        fail_first_me_401: true,
        ..Default::default()
    })
    .await;

    let store = Arc::new(Store::in_memory(temp.dirs()));
    let expired_token = StoredToken {
        client_id: "0123456789abcdef0123456789abcdef".into(),
        access_token: "stale-access".into(),
        refresh_token: "initial-refresh".into(),
        expires_at: 9999999999,
        scope: WEB_SCOPES.join(" "),
    };
    store
        .lease(Slot::Personal)
        .save(StoredGrant::Web(expired_token))
        .await
        .unwrap();

    let mut session =
        WebOsAuthSession::with_endpoints(Arc::clone(&store), test_http(), server.endpoints.clone());
    session.restore().await;
    assert!(session.is_signed_in());

    // Force needs_refresh via expired expires_at
    session.web_token.as_mut().unwrap().expires_at = 1;
    let fresh = session.ensure_fresh_web_token().await.unwrap();
    assert!(fresh.starts_with("refreshed-access-"));
}

#[tokio::test]
async fn revoked_refresh_token_revokes_slot_and_transitions_to_expired() {
    let temp = TempDir::new("revoked");
    let server = MockServer::start(MockConfig {
        me_status: 200,
        me_product: Some("premium".into()),
        me_id: "user-1".into(),
        refresh_status: 400,
        refresh_error: Some("invalid_grant".into()),
        ..Default::default()
    })
    .await;

    let store = Arc::new(Store::in_memory(temp.dirs()));
    let token = StoredToken {
        client_id: "0123456789abcdef0123456789abcdef".into(),
        access_token: "access".into(),
        refresh_token: "revoked-refresh".into(),
        expires_at: 1, // expired -> triggers refresh on restore
        scope: WEB_SCOPES.join(" "),
    };
    store
        .lease(Slot::Personal)
        .save(StoredGrant::Web(token))
        .await
        .unwrap();

    let mut session =
        WebOsAuthSession::with_endpoints(Arc::clone(&store), test_http(), server.endpoints.clone());
    session.restore().await;

    assert_eq!(
        session.web_state(),
        &WebAuthState::Refused(SignInProblem::Expired)
    );
    assert!(!session.has_web_token());
    assert!(
        store
            .lease(Slot::Personal)
            .load()
            .await
            .unwrap()
            .grant
            .is_none()
    );
}

#[tokio::test]
async fn offline_error_retains_stored_token_and_recovers_when_online() {
    let temp = TempDir::new("offline-retain");
    let server = MockServer::start(MockConfig {
        me_status: 200,
        me_product: Some("premium".into()),
        me_id: "user-offline".into(),
        offline_token_endpoint: true,
        ..Default::default()
    })
    .await;

    let store = Arc::new(Store::in_memory(temp.dirs()));
    let token = StoredToken {
        client_id: "0123456789abcdef0123456789abcdef".into(),
        access_token: "access".into(),
        refresh_token: "valid-refresh".into(),
        expires_at: 1, // needs refresh
        scope: WEB_SCOPES.join(" "),
    };
    store
        .lease(Slot::Personal)
        .save(StoredGrant::Web(token))
        .await
        .unwrap();

    let mut session =
        WebOsAuthSession::with_endpoints(Arc::clone(&store), test_http(), server.endpoints.clone());
    session.restore().await;

    assert!(session.is_offline());
    assert!(matches!(
        session.web_state(),
        WebAuthState::OfflineRetained { .. }
    ));
    assert!(session.has_web_token());
    // Token MUST remain in Store
    assert!(
        store
            .lease(Slot::Personal)
            .load()
            .await
            .unwrap()
            .grant
            .is_some()
    );

    // Network returns: ensure_fresh_web_token also verifies /v1/me and transitions to SignedIn
    server.config.lock().unwrap().offline_token_endpoint = false;
    let fresh = session.ensure_fresh_web_token().await.unwrap();
    assert!(fresh.starts_with("refreshed-access-"));
    assert!(!session.is_offline());
    assert_eq!(
        session.web_state(),
        &WebAuthState::SignedIn {
            account_id: "user-offline".into(),
            display_name: None,
            plan: AccountPlan::Premium,
        }
    );
}

#[tokio::test]
async fn offline_restore_does_not_promote_playback_until_me_verifies_account() {
    for (product, expected_playback) in [
        ("premium", PlaybackAuthState::ReadyToConnect),
        ("free", PlaybackAuthState::PremiumRequired),
    ] {
        let temp = TempDir::new(&format!("offline-pb-{product}"));
        let server = MockServer::start(MockConfig {
            me_status: 200,
            me_product: Some(product.into()),
            me_id: "user-verified".into(),
            offline_token_endpoint: true,
            ..Default::default()
        })
        .await;

        let store = Arc::new(Store::in_memory(temp.dirs()));
        let token = StoredToken {
            client_id: "0123456789abcdef0123456789abcdef".into(),
            access_token: "access".into(),
            refresh_token: "valid-refresh".into(),
            expires_at: 1,
            scope: WEB_SCOPES.join(" "),
        };
        store
            .lease(Slot::Personal)
            .save(StoredGrant::Web(token))
            .await
            .unwrap();
        store
            .lease(Slot::Playback)
            .save(StoredGrant::Playback(Credentials::with_password(
                "user-verified",
                "pw",
            )))
            .await
            .unwrap();

        let mut session = WebOsAuthSession::with_endpoints(
            Arc::clone(&store),
            test_http(),
            server.endpoints.clone(),
        );
        session.restore().await;

        // Offline with unverified account_id: MUST NOT promote Slot::Playback yet
        assert!(session.is_offline());
        assert!(session.account_id().is_none());
        assert!(session.playback_credentials().is_none());
        assert_eq!(session.playback_state(), &PlaybackAuthState::Unavailable);

        // Network returns: ensure_fresh_web_token verifies /v1/me and promotes or gates playback
        server.config.lock().unwrap().offline_token_endpoint = false;
        session.ensure_fresh_web_token().await.unwrap();

        assert!(!session.is_offline());
        assert_eq!(session.account_id(), Some("user-verified"));
        assert_eq!(session.playback_state(), &expected_playback);
        assert_eq!(
            session.playback_credentials().is_some(),
            product == "premium"
        );
    }
}

#[tokio::test]
async fn mismatched_playback_username_is_rejected_on_restore() {
    let temp = TempDir::new("mismatch-pb");
    let server = MockServer::start(MockConfig {
        me_status: 200,
        me_product: Some("premium".into()),
        me_id: "actual-user".into(),
        ..Default::default()
    })
    .await;

    let store = Arc::new(Store::in_memory(temp.dirs()));
    let token = StoredToken {
        client_id: "0123456789abcdef0123456789abcdef".into(),
        access_token: "access".into(),
        refresh_token: "valid-refresh".into(),
        expires_at: 9_999_999_999,
        scope: WEB_SCOPES.join(" "),
    };
    store
        .lease(Slot::Personal)
        .save(StoredGrant::Web(token))
        .await
        .unwrap();
    store
        .lease(Slot::Playback)
        .save(StoredGrant::Playback(Credentials::with_password(
            "different-user",
            "pw",
        )))
        .await
        .unwrap();

    let mut session =
        WebOsAuthSession::with_endpoints(Arc::clone(&store), test_http(), server.endpoints.clone());
    session.restore().await;

    assert!(session.is_signed_in());
    assert_eq!(session.account_id(), Some("actual-user"));
    assert!(session.playback_credentials().is_none());
    assert_eq!(session.playback_state(), &PlaybackAuthState::Unavailable);
}

#[tokio::test]
async fn sign_out_revokes_all_grants_and_blocks_stale_callbacks() {
    let temp = TempDir::new("sign-out");
    let server = MockServer::start(MockConfig {
        known_client: Some(true),
        me_status: 200,
        me_product: Some("premium".into()),
        me_id: "user-1".into(),
        ..Default::default()
    })
    .await;

    let store = Arc::new(Store::in_memory(temp.dirs()));
    let mut session =
        WebOsAuthSession::with_endpoints(Arc::clone(&store), test_http(), server.endpoints.clone());

    let url = session
        .begin_web_signin("0123456789abcdef0123456789abcdef")
        .await
        .unwrap();
    let state = extract_state(&url);

    session.sign_out().await;
    assert_eq!(session.web_state(), &WebAuthState::SignedOut);
    assert_eq!(session.playback_state(), &PlaybackAuthState::Unavailable);

    // Stale callback after sign_out must fail
    assert!(
        session
            .complete_web_callback(&format!("code=late&state={state}"))
            .await
            .is_err()
    );

    // Stale librespot connection after sign_out must not save
    session
        .on_librespot_connected(Credentials::with_password("user-1", "tok"), false)
        .await;
    assert!(
        store
            .lease(Slot::Playback)
            .load()
            .await
            .unwrap()
            .grant
            .is_none()
    );
}

#[tokio::test]
async fn librespot_error_classification_and_cancel_preserve_grants() {
    let temp = TempDir::new("librespot-err");
    let store = Arc::new(Store::in_memory(temp.dirs()));
    let mut session = WebOsAuthSession::new(Arc::clone(&store), test_http());

    store
        .lease(Slot::Playback)
        .save(StoredGrant::Playback(Credentials::with_password(
            "u1", "pw",
        )))
        .await
        .unwrap();

    // Transient error keeps Slot::Playback intact
    session.on_librespot_error("connection reset by peer").await;
    assert!(
        store
            .lease(Slot::Playback)
            .load()
            .await
            .unwrap()
            .grant
            .is_some()
    );

    // Terminal BadCredentials revokes Slot::Playback
    session
        .on_librespot_error("AP login failed: BadCredentials")
        .await;
    assert!(
        store
            .lease(Slot::Playback)
            .load()
            .await
            .unwrap()
            .grant
            .is_none()
    );
}
