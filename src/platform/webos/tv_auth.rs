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

struct ActiveClientGuard(Arc<AtomicUsize>);

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn run_http_loop(
    listener: TcpListener,
    lan_token: String,
    snapshot: Arc<Mutex<AuthUiSnapshot>>,
    cached_token: CachedToken,
    cmd_tx: mpsc::Sender<WorkerCommand>,
    shutdown: Arc<AtomicBool>,
) {
    let active_clients = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(mut stream) = stream else {
            continue;
        };
        let acquired = active_clients
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                (cur < MAX_CONCURRENT_HTTP_CLIENTS).then_some(cur + 1)
            })
            .is_ok();
        if !acquired {
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
            send_json_error(&mut stream, 503, "Too many concurrent requests");
            continue;
        }
        let guard = ActiveClientGuard(Arc::clone(&active_clients));
        let token = lan_token.clone();
        let snap = Arc::clone(&snapshot);
        let cached_tok = Arc::clone(&cached_token);
        let tx = cmd_tx.clone();
        let _ = std::thread::Builder::new()
            .name("webos-auth-conn".to_string())
            .spawn(move || {
                let _guard = guard;
                let _ = stream.set_read_timeout(Some(HTTP_IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(HTTP_IO_TIMEOUT));
                handle_http_client(stream, &token, &snap, &cached_tok, &tx);
            });
    }
}

struct ParsedRequest {
    method: String,
    path: String,
    query: String,
    header_token: Option<String>,
    body: Vec<u8>,
}

enum ReadRequestError {
    TooLarge,
    Malformed,
}

fn read_http_request(
    stream: &mut TcpStream,
) -> std::result::Result<ParsedRequest, ReadRequestError> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let mut header_end: Option<usize> = None;

    while header_end.is_none() {
        let n = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return Err(ReadRequestError::Malformed),
        };
        if buf.len() + n > MAX_HTTP_REQUEST_BYTES {
            return Err(ReadRequestError::TooLarge);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_header_end(&buf) {
            header_end = Some(pos);
        }
    }

    let Some(hdr_end) = header_end else {
        return Err(ReadRequestError::Malformed);
    };

    let hdr_text = std::str::from_utf8(&buf[..hdr_end]).map_err(|_| ReadRequestError::Malformed)?;
    let mut lines = hdr_text.split("\r\n");
    let req_line = lines.next().ok_or(ReadRequestError::Malformed)?;
    let mut parts = req_line.split_whitespace();
    let method = parts
        .next()
        .ok_or(ReadRequestError::Malformed)?
        .to_ascii_uppercase();
    let raw_target = parts.next().ok_or(ReadRequestError::Malformed)?;

    let (path, query) = match raw_target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (raw_target.to_string(), String::new()),
    };

    let mut content_length: usize = 0;
    let mut header_token: Option<String> = None;

    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let lname = name.trim().to_ascii_lowercase();
            let tval = val.trim();
            if lname == "content-length" {
                content_length = tval
                    .parse::<usize>()
                    .map_err(|_| ReadRequestError::Malformed)?;
            } else if lname == "x-companion-token" {
                header_token = Some(tval.to_string());
            }
        }
    }

    let body_start = hdr_end + 4;
    if body_start + content_length > MAX_HTTP_REQUEST_BYTES {
        return Err(ReadRequestError::TooLarge);
    }

    while buf.len() < body_start + content_length {
        let n = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return Err(ReadRequestError::Malformed),
        };
        if buf.len() + n > MAX_HTTP_REQUEST_BYTES {
            return Err(ReadRequestError::TooLarge);
        }
        buf.extend_from_slice(&chunk[..n]);
    }

    if buf.len() < body_start + content_length {
        return Err(ReadRequestError::Malformed);
    }

    let body = buf[body_start..body_start + content_length].to_vec();
    Ok(ParsedRequest {
        method,
        path,
        query,
        header_token,
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

fn is_authorized(req: &ParsedRequest, expected_token: &str) -> bool {
    if let Some(ref h) = req.header_token
        && constant_time_eq(h, expected_token)
    {
        return true;
    }
    if let Some(q) = query_param(&req.query, "t")
        && constant_time_eq(q, expected_token)
    {
        return true;
    }
    false
}

fn send_http_response(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn send_json_error(stream: &mut TcpStream, status: u16, msg: &str) {
    let payload = serde_json::json!({ "error": msg }).to_string();
    send_http_response(stream, status, "application/json; charset=utf-8", &payload);
}

#[derive(Deserialize)]
struct StartWebPayload {
    client_id: String,
}

#[derive(Deserialize)]
struct CallbackPayload {
    callback_url: String,
}

fn handle_http_client(
    mut stream: TcpStream,
    lan_token: &str,
    snapshot: &Arc<Mutex<AuthUiSnapshot>>,
    cached_token: &CachedToken,
    cmd_tx: &mpsc::Sender<WorkerCommand>,
) {
    let req = match read_http_request(&mut stream) {
        Ok(r) => r,
        Err(ReadRequestError::TooLarge) => {
            send_json_error(&mut stream, 413, "Request exceeds 16 KiB limit");
            return;
        }
        Err(ReadRequestError::Malformed) => {
            send_json_error(&mut stream, 400, "Malformed HTTP request");
            return;
        }
    };

    if !is_authorized(&req, lan_token) {
        if req.path == "/" {
            send_http_response(
                &mut stream,
                401,
                "text/html; charset=utf-8",
                "<!doctype html><meta charset=\"utf-8\"><title>Spotifast TV</title><body style=\"background:#0B0D10;color:#fff;font-family:sans-serif;padding:24px\"><h2>Требуется токен доступа</h2><p>Отсканируйте QR-код на экране телевизора.</p></body>",
            );
        } else {
            send_json_error(&mut stream, 401, "Missing or invalid companion token");
        }
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            let html = render_companion_html(lan_token);
            send_http_response(&mut stream, 200, "text/html; charset=utf-8", &html);
        }
        ("GET", "/api/status") => {
            let snap = snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let json = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
            send_http_response(&mut stream, 200, "application/json; charset=utf-8", &json);
        }
        ("POST", "/api/web/start") => {
            let Ok(payload) = serde_json::from_slice::<StartWebPayload>(&req.body) else {
                send_json_error(&mut stream, 400, "Invalid JSON payload");
                return;
            };
            let (tx, rx) = mpsc::channel();
            if cmd_tx
                .send(WorkerCommand::BeginWeb {
                    client_id: payload.client_id,
                    reply: tx,
                })
                .is_err()
            {
                send_json_error(&mut stream, 500, "Auth worker unavailable");
                return;
            }
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(Ok(url)) => {
                    let body = serde_json::json!({ "authorize_url": url }).to_string();
                    send_http_response(&mut stream, 200, "application/json; charset=utf-8", &body);
                }
                Ok(Err((status, msg))) => send_json_error(&mut stream, status, &msg),
                Err(_) => send_json_error(&mut stream, 500, "Auth request timed out"),
            }
        }
        ("POST", "/api/web/callback") => {
            let Ok(payload) = serde_json::from_slice::<CallbackPayload>(&req.body) else {
                send_json_error(&mut stream, 400, "Invalid JSON payload");
                return;
            };
            let (tx, rx) = mpsc::channel();
            if cmd_tx
                .send(WorkerCommand::CompleteWeb {
                    callback_url: payload.callback_url,
                    reply: tx,
                })
                .is_err()
            {
                send_json_error(&mut stream, 500, "Auth worker unavailable");
                return;
            }
            match rx.recv_timeout(Duration::from_secs(20)) {
                Ok(Ok(snap)) => {
                    let json = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
                    send_http_response(&mut stream, 200, "application/json; charset=utf-8", &json);
                }
                Ok(Err((status, msg))) => send_json_error(&mut stream, status, &msg),
                Err(_) => send_json_error(&mut stream, 500, "Auth callback timed out"),
            }
        }
        ("POST", "/api/playback/start") => {
            let (tx, rx) = mpsc::channel();
            if cmd_tx
                .send(WorkerCommand::BeginPlayback { reply: tx })
                .is_err()
            {
                send_json_error(&mut stream, 500, "Auth worker unavailable");
                return;
            }
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok(Ok(url)) => {
                    let body = serde_json::json!({ "authorize_url": url }).to_string();
                    send_http_response(&mut stream, 200, "application/json; charset=utf-8", &body);
                }
                Ok(Err((status, msg))) => send_json_error(&mut stream, status, &msg),
                Err(_) => send_json_error(&mut stream, 500, "Playback start timed out"),
            }
        }
        ("POST", "/api/playback/callback") => {
            let Ok(payload) = serde_json::from_slice::<CallbackPayload>(&req.body) else {
                send_json_error(&mut stream, 400, "Invalid JSON payload");
                return;
            };
            let (tx, rx) = mpsc::channel();
            if cmd_tx
                .send(WorkerCommand::CompletePlayback {
                    callback_url: payload.callback_url,
                    reply: tx,
                })
                .is_err()
            {
                send_json_error(&mut stream, 500, "Auth worker unavailable");
                return;
            }
            match rx.recv_timeout(Duration::from_secs(20)) {
                Ok(Ok(snap)) => {
                    let json = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
                    send_http_response(&mut stream, 200, "application/json; charset=utf-8", &json);
                }
                Ok(Err((status, msg))) => send_json_error(&mut stream, status, &msg),
                Err(_) => send_json_error(&mut stream, 500, "Playback callback timed out"),
            }
        }
        ("POST", "/api/cancel") => {
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(WorkerCommand::Cancel { reply: tx });
            let snap = rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone());
            let json = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
            send_http_response(&mut stream, 200, "application/json; charset=utf-8", &json);
        }
        ("POST", "/api/signout") => {
            *cached_token.write().unwrap_or_else(|e| e.into_inner()) = None;
            let (tx, rx) = mpsc::channel();
            let _ = cmd_tx.send(WorkerCommand::SignOut { reply: tx });
            let snap = rx
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone());
            let json = serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string());
            send_http_response(&mut stream, 200, "application/json; charset=utf-8", &json);
        }
        _ => send_json_error(&mut stream, 404, "Not found"),
    }
}

fn render_companion_html(lan_token: &str) -> String {
    let web_redirect = format!("http://127.0.0.1:{WEB_REDIRECT_PORT}/login");
    let playback_redirect = format!("http://127.0.0.1:{PLAYBACK_REDIRECT_PORT}/login");
    format!(
        r##"<!doctype html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Spotifast TV — Подключение Spotify</title>
<style>
  :root {{ --bg:#0B0D10; --card:#121417; --panel:#1A1D22; --green:#1DB954; --text:#F3F4F6; --muted:#9CA3AF; --danger:#EF4444; --warn:#F59E0B; }}
  * {{ box-sizing:border-box; }}
  body {{ margin:0; background:var(--bg); color:var(--text); font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif; padding:16px; line-height:1.45; }}
  .wrap {{ max-width:540px; margin:0 auto; }}
  h1 {{ font-size:22px; margin:0 0 6px; color:var(--text); }}
  .sub {{ color:var(--muted); font-size:14px; margin:0 0 16px; }}
  .card {{ background:var(--card); border:1px solid #242830; border-radius:14px; padding:16px; margin-bottom:14px; }}
  .card h2 {{ font-size:16px; margin:0 0 10px; display:flex; align-items:center; justify-content:space-between; }}
  .badge {{ font-size:12px; padding:3px 9px; border-radius:999px; background:#242830; color:var(--muted); }}
  .badge.ok {{ background:rgba(29,185,84,.18); color:var(--green); }}
  .badge.warn {{ background:rgba(245,158,11,.18); color:var(--warn); }}
  .badge.err {{ background:rgba(239,68,68,.18); color:var(--danger); }}
  label {{ display:block; font-size:13px; color:var(--muted); margin:10px 0 5px; }}
  input {{ width:100%; padding:11px 12px; border-radius:10px; border:1px solid #2C313A; background:var(--panel); color:var(--text); font-size:14px; font-family:ui-monospace,monospace; }}
  button {{ width:100%; margin-top:10px; padding:12px 14px; border:0; border-radius:10px; font-size:15px; font-weight:600; cursor:pointer; background:var(--green); color:#07120B; }}
  button.sec {{ background:#242830; color:var(--text); }}
  button.danger {{ background:#3A1619; color:#FCA5A5; }}
  button:disabled {{ opacity:.45; cursor:not-allowed; }}
  .copy-row {{ display:flex; gap:8px; align-items:center; }}
  .copy-row input {{ flex:1; }}
  .copy-row button {{ width:auto; margin-top:0; padding:10px 12px; font-size:13px; }}
  .msg {{ margin-top:10px; padding:10px 12px; border-radius:10px; font-size:13px; background:var(--panel); color:var(--muted); display:none; }}
  .msg.show {{ display:block; }}
  .msg.err {{ background:rgba(239,68,68,.14); color:#FCA5A5; border:1px solid rgba(239,68,68,.35); }}
  .msg.ok {{ background:rgba(29,185,84,.14); color:#86EFAC; border:1px solid rgba(29,185,84,.35); }}
  a.btn-link {{ display:block; text-align:center; margin-top:10px; padding:11px; border-radius:10px; background:#1E293B; color:#93C5FD; text-decoration:none; font-weight:600; font-size:14px; }}
  .hint {{ font-size:12px; color:var(--muted); margin-top:6px; }}
</style>
</head>
<body>
<div class="wrap">
  <h1>Spotifast для LG webOS 3.5</h1>
  <p class="sub">Вход в Spotify с телефона или ПК. Токены шифруются и сохраняются на ТВ.</p>

  <div class="card">
    <h2>Статус аккаунта <span id="plan-badge" class="badge">—</span></h2>
    <div id="account-line" class="hint">Загрузка статуса…</div>
    <div id="global-err" class="msg err"></div>
    <div id="global-ok" class="msg ok"></div>
    <div style="display:flex;gap:8px;margin-top:10px;">
      <button id="btn-cancel" class="sec" style="display:none" onclick="postJson('/api/cancel',{{}})">Отменить вход</button>
      <button id="btn-signout" class="danger" style="display:none" onclick="postJson('/api/signout',{{}})">Выйти из аккаунта</button>
    </div>
  </div>

  <div class="card">
    <h2>Шаг 1. Библиотека (Web API) <span id="web-badge" class="badge">—</span></h2>
    <div class="hint">Создайте приложение в <a href="https://developer.spotify.com/dashboard" target="_blank" rel="noopener" style="color:#1DB954">Spotify Developer Dashboard</a> и добавьте этот Redirect URI:</div>
    <label>Redirect URI (Web API)</label>
    <div class="copy-row">
      <input id="web-redir" readonly value="{web_redirect}">
      <button class="sec" onclick="copyVal('web-redir')">Копировать</button>
    </div>
    <label>Spotify Client ID (32 hex-символа)</label>
    <input id="client-id" placeholder="0123456789abcdef0123456789abcdef" maxlength="32" autocomplete="off">
    <button onclick="startWeb()">Начать вход в Spotify</button>
    <a id="web-auth-link" class="btn-link" href="#" target="_blank" rel="noopener" style="display:none">Открыть страницу входа Spotify</a>
    <label>Вставьте ссылку возврата (после «Не удаётся получить доступ к сайту»)</label>
    <input id="web-cb" placeholder="http://127.0.0.1:8989/login?code=...&state=...">
    <button class="sec" onclick="completeWeb()">Подтвердить вход (Web API)</button>
  </div>

  <div class="card">
    <h2>Шаг 2. Воспроизведение (Spotify Connect) <span id="pb-badge" class="badge">—</span></h2>
    <div id="free-notice" class="msg warn">Аккаунт Free: библиотека и поиск работают, для локального воспроизведения нужен Spotify Premium.</div>
    <div id="pb-controls">
      <div class="hint">Для локального звука на ТВ добавьте также Redirect URI воспроизведения:</div>
      <label>Redirect URI (Playback)</label>
      <div class="copy-row">
        <input id="pb-redir" readonly value="{playback_redirect}">
        <button class="sec" onclick="copyVal('pb-redir')">Копировать</button>
      </div>
      <button id="btn-pb-start" onclick="startPlayback()">Подключить воспроизведение (Spotify Connect)</button>
      <a id="pb-auth-link" class="btn-link" href="#" target="_blank" rel="noopener" style="display:none">Открыть вход для воспроизведения</a>
      <label>Вставьте ссылку возврата воспроизведения</label>
      <input id="pb-cb" placeholder="http://127.0.0.1:8898/login?code=...&state=...">
      <button class="sec" onclick="completePlayback()">Подтвердить воспроизведение</button>
    </div>
  </div>
</div>
<script>
const TOKEN = {token_json};
function showErr(m) {{
  const el = document.getElementById('global-err');
  el.textContent = m || '';
  el.classList.toggle('show', !!m);
}}
function showOk(m) {{
  const el = document.getElementById('global-ok');
  el.textContent = m || '';
  el.classList.toggle('show', !!m);
}}
function copyVal(id) {{
  const inp = document.getElementById(id);
  inp.select();
  if (navigator.clipboard) navigator.clipboard.writeText(inp.value).catch(()=>{{}});
  showOk('Redirect URI скопирован');
}}
async function api(path, method, body) {{
  const opts = {{ method, headers: {{ 'X-Companion-Token': TOKEN }} }};
  if (body !== undefined) {{
    opts.headers['Content-Type'] = 'application/json';
    opts.body = JSON.stringify(body);
  }}
  const res = await fetch(path + '?t=' + encodeURIComponent(TOKEN), opts);
  const data = await res.json().catch(()=>({{}}));
  if (!res.ok) throw new Error(data.error || ('HTTP ' + res.status));
  return data;
}}
async function postJson(path, body) {{
  try {{
    showErr('');
    const snap = await api(path, 'POST', body);
    applySnap(snap);
  }} catch (e) {{ showErr(e.message); }}
}}
async function startWeb() {{
  try {{
    showErr(''); showOk('');
    const client_id = document.getElementById('client-id').value.trim();
    const res = await api('/api/web/start', 'POST', {{ client_id }});
    const a = document.getElementById('web-auth-link');
    a.href = res.authorize_url;
    a.style.display = 'block';
    window.open(res.authorize_url, '_blank');
    refresh();
  }} catch (e) {{ showErr(e.message); }}
}}
async function completeWeb() {{
  try {{
    showErr('');
    const callback_url = document.getElementById('web-cb').value.trim();
    const snap = await api('/api/web/callback', 'POST', {{ callback_url }});
    document.getElementById('web-cb').value = '';
    showOk('Web API подключён и сохранён на ТВ!');
    applySnap(snap);
  }} catch (e) {{ showErr(e.message); }}
}}
async function startPlayback() {{
  try {{
    showErr(''); showOk('');
    const res = await api('/api/playback/start', 'POST', {{}});
    const a = document.getElementById('pb-auth-link');
    a.href = res.authorize_url;
    a.style.display = 'block';
    window.open(res.authorize_url, '_blank');
    refresh();
  }} catch (e) {{ showErr(e.message); }}
}}
async function completePlayback() {{
  try {{
    showErr('');
    const callback_url = document.getElementById('pb-cb').value.trim();
    const snap = await api('/api/playback/callback', 'POST', {{ callback_url }});
    document.getElementById('pb-cb').value = '';
    showOk('Воспроизведение Spotify Connect подключено!');
    applySnap(snap);
  }} catch (e) {{ showErr(e.message); }}
}}
function applySnap(s) {{
  const wb = document.getElementById('web-badge');
  wb.textContent = s.web_status;
  wb.className = 'badge ' + (s.web_status === 'signed_in' ? 'ok' : (s.web_status === 'failed' || s.web_status === 'refused' ? 'err' : ''));
  const pb = document.getElementById('pb-badge');
  pb.textContent = s.playback_status;
  pb.className = 'badge ' + (s.playback_status === 'ready_to_connect' || s.playback_status === 'connected' ? 'ok' : (s.playback_status === 'premium_required' ? 'warn' : ''));
  const plan = document.getElementById('plan-badge');
  plan.textContent = s.plan === 'premium' ? 'Premium' : (s.plan === 'free' ? 'Free' : '—');
  plan.className = 'badge ' + (s.plan === 'premium' ? 'ok' : (s.plan === 'free' ? 'warn' : ''));
  const acc = document.getElementById('account-line');
  acc.textContent = s.account_id ? ('Аккаунт: ' + (s.display_name || s.account_id) + ' (' + s.account_id + ')') : 'Аккаунт не подключён';
  document.getElementById('free-notice').classList.toggle('show', s.plan === 'free');
  document.getElementById('pb-controls').style.display = s.plan === 'free' ? 'none' : 'block';
  document.getElementById('btn-pb-start').disabled = s.web_status !== 'signed_in';
  document.getElementById('btn-signout').style.display = (s.web_status === 'signed_in' || s.web_status === 'offline_retained') ? 'block' : 'none';
  document.getElementById('btn-cancel').style.display = (s.web_status === 'waiting_for_oauth' || s.playback_status === 'authorizing') ? 'block' : 'none';
  if (s.web_authorize_url) {{
    const a = document.getElementById('web-auth-link');
    a.href = s.web_authorize_url; a.style.display = 'block';
  }}
  if (s.playback_authorize_url) {{
    const a = document.getElementById('pb-auth-link');
    a.href = s.playback_authorize_url; a.style.display = 'block';
  }}
  if (s.error_message) showErr(s.error_message);
}}
async function refresh() {{
  try {{
    const snap = await api('/api/status', 'GET');
    applySnap(snap);
  }} catch (e) {{}}
}}
refresh();
setInterval(refresh, 2000);
</script>
</body>
</html>"##,
        token_json = serde_json::to_string(lan_token).unwrap_or_else(|_| "\"\"".to_string()),
    )
}

#[cfg(test)]
mod tests {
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
                            if form.get("code").map(String::as_str)
                                == Some("spotifast-client-check")
                            {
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

        // 2. GET /?t=<token> returns HTML with redirect URI and no secrets.
        let html_resp = http.get(format!("{base}/?t={token}")).send().await.unwrap();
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
}
