//! Built-in LAN Companion HTTP server & QR code generator for LG webOS 3.5.
//!
//! Allows a user on LG webOS 3.5 to scan a QR code on the TV screen with their
//! smartphone or PC, enter their Spotify Client ID, complete both OAuth stages
//! (Web API + Playback for Spotify Connect) in their phone/PC browser, and
//! verify/encrypt/save tokens on the TV immediately without typing on the TV.

use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Vec2};
use librespot_core::authentication::Credentials;
use qrcode::{Color as QrColor, EcLevel, QrCode};
use rand::RngCore as _;
use serde::{Deserialize, Serialize};

use crate::auth::{PLAYBACK_REDIRECT_PORT, WEB_REDIRECT_PORT};
use crate::credentials::Store;
use crate::platform::webos::auth_session::{
    AccountPlan, Endpoints, PlaybackAuthState, SignInProblem, WebAuthState, WebOsAuthSession,
};
use crate::platform::webos::log_server;

pub const AUTH_SERVER_PORT: u16 = 8788;
const MAX_HTTP_REQUEST_BYTES: usize = 16 * 1024;
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(5);
const QR_QUIET_ZONE_MODULES: usize = 2;
const MAX_CONCURRENT_HTTP_CLIENTS: usize = 4;
const CACHED_TOKEN_MIN_TTL: Duration = Duration::from_secs(60);

/// QR code module matrix (`true` = dark module, `false` = light module).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    pub width: usize,
    pub modules: Vec<bool>,
}

impl QrMatrix {
    /// Generates a QR code matrix with `EcLevel::M` from a URL or text payload.
    pub fn from_url(url: &str) -> Result<Self> {
        let code = QrCode::with_error_correction_level(url.as_bytes(), EcLevel::M)
            .map_err(|e| anyhow!("QR encode failed: {e:?}"))?;
        let width = code.width();
        let modules = code
            .to_colors()
            .into_iter()
            .map(|c| matches!(c, QrColor::Dark))
            .collect();
        Ok(Self { width, modules })
    }
}

/// Renders a [`QrMatrix`] inside `rect` with a crisp 2-module white quiet zone.
pub fn paint_qr_code(painter: &Painter, rect: Rect, qr: &QrMatrix) {
    if qr.width == 0 || qr.modules.len() != qr.width * qr.width {
        return;
    }
    let side = rect.width().min(rect.height()).max(1.0);
    let qr_rect = Rect::from_center_size(rect.center(), Vec2::splat(side));

    painter.rect_filled(qr_rect, CornerRadius::same(8), Color32::WHITE);

    let total_modules = (qr.width + QR_QUIET_ZONE_MODULES * 2) as f32;
    let cell = side / total_modules;
    let dark = Color32::from_rgb(0x0B, 0x0D, 0x10);

    for row in 0..qr.width {
        let y0 = qr_rect.top() + (row + QR_QUIET_ZONE_MODULES) as f32 * cell;
        let y1 = qr_rect.top() + (row + QR_QUIET_ZONE_MODULES + 1) as f32 * cell;
        for col in 0..qr.width {
            if qr.modules[row * qr.width + col] {
                let x0 = qr_rect.left() + (col + QR_QUIET_ZONE_MODULES) as f32 * cell;
                let x1 = qr_rect.left() + (col + QR_QUIET_ZONE_MODULES + 1) as f32 * cell;
                let mod_rect = Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x1, y1));
                painter.rect_filled(mod_rect, 0.0, dark);
            }
        }
    }
}

/// Action triggered from the 10-foot TV UI (remote control).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TvAuthCommand {
    SignOut,
    CancelSignIn,
}

/// Secret-free authentication snapshot exposed to both the TV UI and `GET /api/status`.
///
/// Never includes `access_token`, `refresh_token`, `verifier`, `state`, `code`,
/// or `auth_data`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AuthUiSnapshot {
    pub initializing: bool,
    pub web_status: String,
    pub playback_status: String,
    pub plan: String,
    pub account_id: Option<String>,
    pub display_name: Option<String>,
    pub offline: bool,
    pub error_message: Option<String>,
    pub has_client_id: bool,
    pub web_authorize_url: Option<String>,
    pub playback_authorize_url: Option<String>,
}

impl Default for AuthUiSnapshot {
    fn default() -> Self {
        Self {
            initializing: false,
            web_status: "signed_out".to_string(),
            playback_status: "unavailable".to_string(),
            plan: "unknown".to_string(),
            account_id: None,
            display_name: None,
            offline: false,
            error_message: None,
            has_client_id: false,
            web_authorize_url: None,
            playback_authorize_url: None,
        }
    }
}

impl AuthUiSnapshot {
    pub fn from_session(session: &WebOsAuthSession) -> Self {
        let mut error_message: Option<String> = None;
        let mut web_authorize_url: Option<String> = None;

        let web_status = match session.web_state() {
            WebAuthState::SignedOut => "signed_out",
            WebAuthState::WaitingForOAuth { url, .. } => {
                web_authorize_url = Some(url.clone());
                "waiting_for_oauth"
            }
            WebAuthState::Verifying => "verifying",
            WebAuthState::SignedIn { .. } => "signed_in",
            WebAuthState::OfflineRetained { message, .. } => {
                error_message = Some(message.clone());
                "offline_retained"
            }
            WebAuthState::Refused(problem) => {
                error_message = Some(sign_in_problem_ru(*problem).to_string());
                "refused"
            }
            WebAuthState::Failed(msg) => {
                error_message = Some(msg.clone());
                "failed"
            }
        }
        .to_string();

        let mut playback_authorize_url: Option<String> = None;
        let playback_status = match session.playback_state() {
            PlaybackAuthState::Unavailable => "unavailable",
            PlaybackAuthState::Authorizing { url, .. } => {
                playback_authorize_url = Some(url.clone());
                "authorizing"
            }
            PlaybackAuthState::ReadyToConnect => "ready_to_connect",
            PlaybackAuthState::Connected { .. } => "connected",
            PlaybackAuthState::PremiumRequired => "premium_required",
            PlaybackAuthState::Failed(msg) => {
                if error_message.is_none() {
                    error_message = Some(msg.clone());
                }
                "failed"
            }
        }
        .to_string();

        let plan = match session.plan() {
            AccountPlan::Unknown => "unknown",
            AccountPlan::Free => "free",
            AccountPlan::Premium => "premium",
        }
        .to_string();

        let has_client_id = session.has_web_token() || web_authorize_url.is_some();

        Self {
            initializing: false,
            web_status,
            playback_status,
            plan,
            account_id: session.account_id().map(str::to_string),
            display_name: session.display_name().map(str::to_string),
            offline: session.is_offline(),
            error_message,
            has_client_id,
            web_authorize_url,
            playback_authorize_url,
        }
    }

    pub fn is_signed_in(&self) -> bool {
        self.web_status == "signed_in"
    }

    pub fn can_sign_out(&self) -> bool {
        matches!(
            self.web_status.as_str(),
            "signed_in" | "offline_retained" | "verifying"
        )
    }

    pub fn is_waiting_oauth(&self) -> bool {
        self.web_status == "waiting_for_oauth" || self.playback_status == "authorizing"
    }

    pub fn web_status_ru(&self) -> &'static str {
        match self.web_status.as_str() {
            "signed_in" => "Подключено",
            "waiting_for_oauth" => "Ожидает входа в браузере",
            "verifying" => "Проверка токена…",
            "offline_retained" => "Офлайн (токен сохранён)",
            "refused" => "Отклонено Spotify",
            "failed" => "Ошибка авторизации",
            _ => "Не подключено",
        }
    }

    pub fn playback_status_ru(&self) -> &'static str {
        match self.playback_status.as_str() {
            "ready_to_connect" => "Готово к подключению",
            "connected" => "Подключено (Connect)",
            "authorizing" => "Ожидает входа в браузере",
            "premium_required" => "Нужен Spotify Premium",
            "failed" => "Ошибка воспроизведения",
            _ => "Не подключено",
        }
    }

    pub fn plan_badge_ru(&self) -> Option<&'static str> {
        match self.plan.as_str() {
            "premium" => Some("Premium"),
            "free" => Some("Free"),
            _ => None,
        }
    }
}

fn sign_in_problem_ru(problem: SignInProblem) -> &'static str {
    match problem {
        SignInProblem::MalformedClientId => "Client ID должен содержать 32 hex-символа.",
        SignInProblem::UnknownClient => "Spotify не распознал этот Client ID.",
        SignInProblem::AccountNotAllowed => {
            "Аккаунт не добавлен в список пользователей этого приложения Spotify (403)."
        }
        SignInProblem::SharedRetired => "Общая сессия устарела. Войдите со своим Client ID.",
        SignInProblem::Expired => "Сессия истекла или была отозвана. Войдите снова.",
    }
}

/// Best-effort detection of the TV's LAN IPv4 address (no packets sent),
/// falling back to `127.0.0.1` when no network route is available.
pub fn detect_lan_ip_or_loopback() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("8.8.8.8:80").is_ok()
        && let Ok(addr) = sock.local_addr()
    {
        return addr.ip().to_string();
    }
    "127.0.0.1".to_string()
}

fn configured_auth_port() -> u16 {
    std::env::var("SPOTIFAST_AUTH_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(AUTH_SERVER_PORT)
}

fn generate_lan_token() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

enum WorkerCommand {
    BeginWeb {
        client_id: String,
        reply: mpsc::Sender<Result<String, (u16, String)>>,
    },
    CompleteWeb {
        callback_url: String,
        reply: mpsc::Sender<Result<AuthUiSnapshot, (u16, String)>>,
    },
    BeginPlayback {
        reply: mpsc::Sender<Result<String, (u16, String)>>,
    },
    CompletePlayback {
        callback_url: String,
        reply: mpsc::Sender<Result<AuthUiSnapshot, (u16, String)>>,
    },
    Cancel {
        reply: mpsc::Sender<AuthUiSnapshot>,
    },
    SignOut {
        reply: mpsc::Sender<AuthUiSnapshot>,
    },
    GetWebToken {
        reply: mpsc::Sender<std::result::Result<String, String>>,
    },
    GetPlaybackCreds {
        reply: mpsc::Sender<Option<Credentials>>,
    },
    PersistPlaybackCreds {
        creds: Credentials,
    },
    Shutdown,
}

/// Running LAN Companion HTTP server + background `WebOsAuthSession` driver.
type CachedToken = Arc<RwLock<Option<(String, Instant)>>>;

pub struct TvAuthCompanion {
    local_addr: SocketAddr,
    companion_url: String,
    lan_token: String,
    snapshot: Arc<Mutex<AuthUiSnapshot>>,
    version: Arc<AtomicU64>,
    cached_token: CachedToken,
    cmd_tx: mpsc::Sender<WorkerCommand>,
    shutdown: Arc<AtomicBool>,
    http_thread: Option<JoinHandle<()>>,
    worker_thread: Option<JoinHandle<()>>,
}

impl TvAuthCompanion {
    /// Starts the LAN Companion HTTP server on `0.0.0.0:<SPOTIFAST_AUTH_PORT | 8788>`.
    pub fn start(
        store: Arc<Store>,
        http: reqwest::Client,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self> {
        let port = configured_auth_port();
        Self::start_with_options(
            SocketAddr::from(([0, 0, 0, 0], port)),
            Endpoints::default(),
            store,
            http,
            on_change,
        )
    }

    /// Starts the LAN Companion HTTP server with explicit bind address and endpoints (for tests).
    pub fn start_with_options(
        bind_addr: SocketAddr,
        endpoints: Endpoints,
        store: Arc<Store>,
        http: reqwest::Client,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        let local_addr = listener.local_addr()?;
        let lan_token = generate_lan_token();
        let ip = if local_addr.ip().is_loopback() {
            "127.0.0.1".to_string()
        } else {
            detect_lan_ip_or_loopback()
        };
        let companion_url = format!("http://{ip}:{}/?t={lan_token}", local_addr.port());

        let initial_snap = AuthUiSnapshot {
            initializing: true,
            ..AuthUiSnapshot::default()
        };
        let snapshot = Arc::new(Mutex::new(initial_snap));
        let version = Arc::new(AtomicU64::new(0));
        let cached_token: CachedToken = Arc::new(RwLock::new(None));
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCommand>();
        let shutdown = Arc::new(AtomicBool::new(false));

        let worker_snap = Arc::clone(&snapshot);
        let worker_version = Arc::clone(&version);
        let worker_cached_token = Arc::clone(&cached_token);
        let worker_on_change = on_change.clone();
        let worker_thread = std::thread::Builder::new()
            .name("webos-auth-worker".to_string())
            .spawn(move || {
                run_auth_worker(
                    store,
                    http,
                    endpoints,
                    worker_snap,
                    worker_version,
                    worker_cached_token,
                    worker_on_change,
                    cmd_rx,
                );
            })?;

        let http_snap = Arc::clone(&snapshot);
        let http_cached_token = Arc::clone(&cached_token);
        let http_tx = cmd_tx.clone();
        let http_token = lan_token.clone();
        let http_shutdown = Arc::clone(&shutdown);
        let http_thread = std::thread::Builder::new()
            .name("webos-auth-http".to_string())
            .spawn(move || {
                run_http_loop(
                    listener,
                    http_token,
                    http_snap,
                    http_cached_token,
                    http_tx,
                    http_shutdown,
                );
            })?;

        log_server::push_log(
            "INFO",
            &format!(
                "LAN Auth Companion listening on {local_addr} (http://{ip}:{}/)",
                local_addr.port()
            ),
        );

        Ok(Self {
            local_addr,
            companion_url,
            lan_token,
            snapshot,
            version,
            cached_token,
            cmd_tx,
            shutdown,
            http_thread: Some(http_thread),
            worker_thread: Some(worker_thread),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn companion_url(&self) -> &str {
        &self.companion_url
    }

    pub fn lan_token(&self) -> &str {
        &self.lan_token
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> AuthUiSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn sign_out(&self) {
        *self.cached_token.write().unwrap_or_else(|e| e.into_inner()) = None;
        let (tx, _rx) = mpsc::channel();
        let _ = self.cmd_tx.send(WorkerCommand::SignOut { reply: tx });
    }

    pub fn cancel_sign_in(&self) {
        let (tx, _rx) = mpsc::channel();
        let _ = self.cmd_tx.send(WorkerCommand::Cancel { reply: tx });
    }

    /// Returns a fresh Spotify Web API access token from the auth worker, refreshing
    /// transparently if needed.
    pub fn fresh_web_token(&self) -> std::result::Result<String, String> {
        {
            let guard = self.cached_token.read().unwrap_or_else(|e| e.into_inner());
            if let Some((ref tok, expires_at)) = *guard
                && expires_at.saturating_duration_since(Instant::now()) > CACHED_TOKEN_MIN_TTL
            {
                return Ok(tok.clone());
            }
        }
        let (tx, rx) = mpsc::channel();
        self.cmd_tx
            .send(WorkerCommand::GetWebToken { reply: tx })
            .map_err(|_| "Auth worker is not running".to_string())?;
        rx.recv_timeout(Duration::from_secs(15))
            .map_err(|_| "Timed out waiting for Web API token".to_string())?
    }

    /// Returns cached `librespot` playback credentials if Playback OAuth has been completed.
    pub fn playback_credentials(&self) -> Option<Credentials> {
        let (tx, rx) = mpsc::channel();
        self.cmd_tx
            .send(WorkerCommand::GetPlaybackCreds { reply: tx })
            .ok()?;
        rx.recv_timeout(Duration::from_secs(5)).ok().flatten()
    }

    /// Persists reusable `librespot` credentials to encrypted `Slot::Playback` after a
    /// successful connection so Spotify Connect survives app restarts.
    pub fn persist_playback_credentials(&self, creds: Credentials) {
        let _ = self
            .cmd_tx
            .send(WorkerCommand::PersistPlaybackCreds { creds });
    }
}

impl Drop for TvAuthCompanion {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
        // Unblock TcpListener::accept()
        let wake_addr = SocketAddr::from(([127, 0, 0, 1], self.local_addr.port()));
        let _ = TcpStream::connect_timeout(&wake_addr, Duration::from_millis(100));
        if let Some(h) = self.http_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.worker_thread.take() {
            let _ = h.join();
        }
    }
}

fn publish_snapshot(
    session: &WebOsAuthSession,
    snapshot: &Arc<Mutex<AuthUiSnapshot>>,
    version: &Arc<AtomicU64>,
    cached_token: &CachedToken,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let next = AuthUiSnapshot::from_session(session);
    {
        let mut guard = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        *guard = next;
    }
    {
        let mut tok_guard = cached_token.write().unwrap_or_else(|e| e.into_inner());
        *tok_guard = session
            .cached_web_token_with_ttl()
            .and_then(|(tok, ttl)| Instant::now().checked_add(ttl).map(|exp| (tok, exp)));
    }
    version.fetch_add(1, Ordering::Release);
    if let Some(cb) = on_change {
        cb();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_auth_worker(
    store: Arc<Store>,
    http: reqwest::Client,
    endpoints: Endpoints,
    snapshot: Arc<Mutex<AuthUiSnapshot>>,
    version: Arc<AtomicU64>,
    cached_token: CachedToken,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    cmd_rx: mpsc::Receiver<WorkerCommand>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            let msg = format!("Failed to build auth tokio runtime: {e}");
            log_server::push_log("ERROR", &msg);
            {
                let mut guard = snapshot.lock().unwrap_or_else(|e| e.into_inner());
                guard.initializing = false;
                guard.web_status = "failed".to_string();
                guard.error_message = Some(msg);
            }
            *cached_token.write().unwrap_or_else(|e| e.into_inner()) = None;
            version.fetch_add(1, Ordering::Release);
            if let Some(cb) = on_change {
                cb();
            }
            return;
        }
    };

    let mut session = WebOsAuthSession::with_endpoints(store, http, endpoints);
    rt.block_on(session.restore());
    publish_snapshot(&session, &snapshot, &version, &cached_token, &on_change);

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            WorkerCommand::BeginWeb { client_id, reply } => {
                let res = rt.block_on(session.begin_web_signin(&client_id));
                publish_snapshot(&session, &snapshot, &version, &cached_token, &on_change);
                let mapped = res.map_err(|e| (400, e.to_string()));
                let _ = reply.send(mapped);
            }
            WorkerCommand::CompleteWeb {
                callback_url,
                reply,
            } => {
                let res = rt.block_on(session.complete_web_callback(&callback_url));
                publish_snapshot(&session, &snapshot, &version, &cached_token, &on_change);
                let mapped = match res {
                    Ok(()) => Ok(AuthUiSnapshot::from_session(&session)),
                    Err(e) => Err((400, e.to_string())),
                };
                let _ = reply.send(mapped);
            }
            WorkerCommand::BeginPlayback { reply } => {
                let res = rt.block_on(session.begin_playback_signin());
                publish_snapshot(&session, &snapshot, &version, &cached_token, &on_change);
                let mapped = res.map_err(|e| {
                    let status = if session.plan() == AccountPlan::Free {
                        403
                    } else {
                        400
                    };
                    (status, e.to_string())
                });
                let _ = reply.send(mapped);
            }
            WorkerCommand::CompletePlayback {
                callback_url,
                reply,
            } => {
                let res = rt.block_on(session.complete_playback_callback(&callback_url));
                publish_snapshot(&session, &snapshot, &version, &cached_token, &on_change);
                let mapped = match res {
                    Ok(_) => Ok(AuthUiSnapshot::from_session(&session)),
                    Err(e) => {
                        let status = if session.plan() == AccountPlan::Free {
                            403
                        } else {
                            400
                        };
                        Err((status, e.to_string()))
                    }
                };
                let _ = reply.send(mapped);
            }
            WorkerCommand::Cancel { reply } => {
                session.cancel_active_signin();
                publish_snapshot(&session, &snapshot, &version, &cached_token, &on_change);
                let _ = reply.send(AuthUiSnapshot::from_session(&session));
            }
            WorkerCommand::SignOut { reply } => {
                rt.block_on(session.sign_out());
                publish_snapshot(&session, &snapshot, &version, &cached_token, &on_change);
                let _ = reply.send(AuthUiSnapshot::from_session(&session));
            }
            WorkerCommand::GetWebToken { reply } => {
                let res = rt
                    .block_on(session.ensure_fresh_web_token())
                    .map_err(|e| format!("{e:?}"));
                publish_snapshot(&session, &snapshot, &version, &cached_token, &on_change);
                let _ = reply.send(res);
            }
            WorkerCommand::GetPlaybackCreds { reply } => {
                let creds = session.playback_credentials().cloned();
                let _ = reply.send(creds);
            }
            WorkerCommand::PersistPlaybackCreds { creds } => {
                rt.block_on(session.on_librespot_connected(creds, true));
                log_server::push_log(
                    "INFO",
                    "[AUTH] Persisted reusable librespot playback credentials to Slot::Playback",
                );
                publish_snapshot(&session, &snapshot, &version, &cached_token, &on_change);
            }
            WorkerCommand::Shutdown => break,
        }
    }
}

mod http;
use http::*;

#[cfg(test)]
mod tests;
