//! Built-in LAN HTTP diagnostic & log server for LG webOS 3.5.
//!
//! Runs on `0.0.0.0:8787` using pure `std::net::TcpListener` (zero extra crates).
//! Binds synchronously before SDL2/EGL initialization so startup errors,
//! `dlerror()`, `SDL_GetError()`, Rust panics, AND C-level signals
//! (`SIGSEGV`/`SIGABRT`/`SIGILL`/`SIGBUS`/`SIGFPE`) can be inspected at
//! `http://<TV-IP>:8787/`.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read as _, Write as _};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

pub const LOG_SERVER_PORT: u16 = 8787;
pub const WEBOS_PORT_VERSION: &str = env!("SPOTIFAST_WEBOS_VERSION");
pub const UPSTREAM_VERSION: &str = env!("CARGO_PKG_VERSION");

fn server_port() -> u16 {
    std::env::var("SPOTIFAST_LOG_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(LOG_SERVER_PORT)
}

fn lan_exposure_enabled() -> bool {
    std::env::var("SPOTIFAST_LOG_LAN")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

/// Returns the active HTTP diagnostic URL (`127.0.0.1` by default, or LAN IP
/// when `SPOTIFAST_LOG_LAN=1` is explicitly enabled).
pub fn listen_url() -> String {
    let port = server_port();
    if lan_exposure_enabled() {
        format!("http://{}:{port}/", detect_lan_ip())
    } else {
        format!("http://127.0.0.1:{port}/")
    }
}

const MAX_LOG_LINES: usize = 4000;
const DISK_LOG_CHANNEL_CAP: usize = 512;
const DISK_LOG_MAX_BYTES: u64 = 2 * 1024 * 1024;
const DISK_LOG_FLUSH_INTERVAL: Duration = Duration::from_millis(500);

struct LogState {
    status: String,
    fatal_error: Option<String>,
    lines: VecDeque<Arc<str>>,
    telemetry_json: Option<String>,
}

static STARTED_AT: OnceLock<Instant> = OnceLock::new();
static STATE: OnceLock<Mutex<LogState>> = OnceLock::new();
static PREVIOUS_CRASH_LOG: OnceLock<Option<Arc<str>>> = OnceLock::new();
static DISK_LOG_TX: OnceLock<mpsc::SyncSender<Arc<str>>> = OnceLock::new();
static DEBUG_LOG_ENABLED: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);
static LOGGER: WebOsRingLogger = WebOsRingLogger;
static CRASH_SIGNAL: AtomicI32 = AtomicI32::new(0);
static LAST_STEP_ID: AtomicUsize = AtomicUsize::new(0);
/// Pre-computed NUL-terminated path to `$HOME/spotifast-last.log` so the
/// async-signal-safe crash handler can append the fatal signal and checkpoint
/// via raw `open`/`write`/`close` without heap allocation or locks.
static CRASH_LOG_PATH_CSTR: OnceLock<std::ffi::CString> = OnceLock::new();

/// Numeric checkpoints recorded with `Ordering::SeqCst` so an async-signal-safe
/// crash handler can report the exact step that triggered `SIGSEGV`/`SIGABRT`.
pub const STEP_NAMES: &[&str] = &[
    "0:boot",
    "1:dlopen_sdl2",
    "2:sdl_set_hint",
    "3:sdl_init_video",
    "4:sdl_create_window",
    "5:sdl_gl_create_context",
    "6:dlopen_libglesv2",
    "7:glow_context_init",
    "8:gl_get_strings",
    "9:egui_glow_painter_new",
    "10:event_loop_running",
];

pub fn set_checkpoint(step_idx: usize) {
    LAST_STEP_ID.store(step_idx, Ordering::SeqCst);
    let label = STEP_NAMES.get(step_idx).copied().unwrap_or("unknown");
    push_log("STEP", label);
}

fn started_at() -> Instant {
    *STARTED_AT.get_or_init(Instant::now)
}

fn crash_log_path() -> PathBuf {
    let base = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(base).join("spotifast-last.log")
}

fn rotated_log_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".prev");
    PathBuf::from(os)
}

fn previous_crash_log() -> Option<Arc<str>> {
    PREVIOUS_CRASH_LOG
        .get_or_init(|| {
            std::fs::read_to_string(crash_log_path())
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(Arc::<str>::from)
        })
        .clone()
}

fn state() -> &'static Mutex<LogState> {
    let _ = started_at();
    STATE.get_or_init(|| {
        Mutex::new(LogState {
            status: "starting".to_string(),
            fatal_error: None,
            lines: VecDeque::with_capacity(MAX_LOG_LINES),
            telemetry_json: None,
        })
    })
}

fn open_disk_log(path: &Path) -> Option<BufWriter<File>> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
        .map(BufWriter::new)
}

fn start_disk_writer() {
    let _ = DISK_LOG_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Arc<str>>(DISK_LOG_CHANNEL_CAP);
        let path = crash_log_path();
        let mirror_stderr = std::env::var("SPOTIFAST_WEBOS_STDERR_LOG")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let _ = std::thread::Builder::new()
            .name("webos-log-disk".to_string())
            .spawn(move || run_disk_writer(rx, path, mirror_stderr));
        tx
    });
}

fn run_disk_writer(rx: mpsc::Receiver<Arc<str>>, path: PathBuf, mirror_stderr: bool) {
    let mut writer = open_disk_log(&path);
    let mut written_bytes: u64 = 0;
    let mut dirty = false;
    let mut last_flush = Instant::now();

    loop {
        let received = if dirty {
            let wait = DISK_LOG_FLUSH_INTERVAL.saturating_sub(last_flush.elapsed());
            match rx.recv_timeout(wait) {
                Ok(line) => Some(line),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(w) = writer.as_mut() {
                        let _ = w.flush();
                    }
                    dirty = false;
                    last_flush = Instant::now();
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            }
        } else {
            rx.recv().ok()
        };

        let Some(line) = received else {
            if dirty && let Some(w) = writer.as_mut() {
                let _ = w.flush();
            }
            break;
        };

        let is_fatal = line.contains("] [FATAL] ");
        if mirror_stderr && !is_fatal {
            eprintln!("{line}");
        }

        if writer.is_none() {
            writer = open_disk_log(&path);
        }

        if let Some(w) = writer.as_mut() {
            if w.write_all(line.as_bytes()).is_ok() && w.write_all(b"\n").is_ok() {
                written_bytes = written_bytes.saturating_add((line.len() + 1) as u64);
                dirty = true;
            }

            let is_urgent = is_fatal || line.contains("] [ERROR] ");
            if is_urgent || last_flush.elapsed() >= DISK_LOG_FLUSH_INTERVAL {
                let _ = w.flush();
                dirty = false;
                last_flush = Instant::now();
            }

            if written_bytes >= DISK_LOG_MAX_BYTES {
                let _ = w.flush();
                let _ = writer.take();
                let prev_path = rotated_log_path(&path);
                let _ = std::fs::rename(&path, &prev_path);
                writer = open_disk_log(&path);
                written_bytes = 0;
                dirty = false;
                last_flush = Instant::now();
            }
        }
    }
}

/// Appends a timestamped line to the in-memory ring buffer and the async disk writer.
/// Only `FATAL` lines write directly to stderr so UI/audio threads never block on flash I/O.
pub fn push_log(level: &str, msg: &str) {
    let secs = started_at().elapsed().as_secs_f64();
    let line: Arc<str> = Arc::from(format!("[{secs:8.3}s] [{level}] {msg}"));
    {
        let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
        if guard.lines.len() >= MAX_LOG_LINES {
            guard.lines.pop_front();
        }
        guard.lines.push_back(Arc::clone(&line));
    }
    if level == "FATAL" {
        eprintln!("{line}");
    }
    if let Some(tx) = DISK_LOG_TX.get() {
        let _ = tx.try_send(line);
    }
}

/// Updates the short status banner displayed at the top of `http://<TV-IP>:8787/`.
pub fn set_status(status: impl Into<String>) {
    let s = status.into();
    push_log("STATUS", &s);
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    guard.status = s;
}

/// Records a fatal startup/runtime error so the diagnostic UI highlights it.
pub fn set_telemetry_json(json_fragment: String) {
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    guard.telemetry_json = Some(json_fragment);
}

pub fn set_fatal_error(err: impl Into<String>) {
    let e = err.into();
    push_log("FATAL", &e);
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    guard.status = "fatal_error".to_string();
    guard.fatal_error = Some(e);
}

/// Best-effort detection of the TV's LAN IPv4 address (no packets sent).
pub fn detect_lan_ip() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("8.8.8.8:80").is_ok()
        && let Ok(addr) = sock.local_addr()
    {
        return addr.ip().to_string();
    }
    "<TV-IP>".to_string()
}

fn is_noisy_target(target: &str) -> bool {
    const NOISY_PREFIXES: &[&str] = &[
        "h2", "hyper", "rustls", "reqwest", "mio", "tokio", "want", "polling",
    ];
    NOISY_PREFIXES.iter().any(|&prefix| {
        target == prefix
            || target
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with("::") || rest.starts_with('_'))
    })
}

struct WebOsRingLogger;

impl log::Log for WebOsRingLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        let level = metadata.level();
        if is_noisy_target(metadata.target()) {
            return level <= log::Level::Warn;
        }
        let max = if DEBUG_LOG_ENABLED.load(Ordering::Relaxed) {
            log::Level::Debug
        } else {
            log::Level::Info
        };
        level <= max
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            push_log(
                record.level().as_str(),
                &format!("{}: {}", record.target(), record.args()),
            );
        }
    }

    fn flush(&self) {}
}

#[inline]
fn format_u64_ascii(mut val: u64, buf: &mut [u8; 20]) -> &[u8] {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (val % 10) as u8;
        val /= 10;
        if val == 0 {
            break;
        }
    }
    &buf[i..]
}

#[inline]
unsafe fn write_crash_record(fd: libc::c_int, sig: libc::c_int, step_idx: usize) {
    let mut num_buf = [0u8; 20];
    let p1 = b"\n[FATAL] Caught POSIX signal=";
    let p2 = b" checkpoint=";
    let p3 = b" - terminating cleanly so webOS reclaims memory\n";
    let sig_bytes = format_u64_ascii(sig.max(0) as u64, &mut num_buf);
    unsafe {
        let _ = libc::write(fd, p1.as_ptr().cast(), p1.len());
        let _ = libc::write(fd, sig_bytes.as_ptr().cast(), sig_bytes.len());
        let _ = libc::write(fd, p2.as_ptr().cast(), p2.len());
    }
    let step_bytes = format_u64_ascii(step_idx as u64, &mut num_buf);
    unsafe {
        let _ = libc::write(fd, step_bytes.as_ptr().cast(), step_bytes.len());
        let _ = libc::write(fd, p3.as_ptr().cast(), p3.len());
    }
}

/// Async-signal-safe crash handler: persists the fatal signal number and last
/// startup checkpoint to stderr and `$HOME/spotifast-last.log`, then re-raises
/// the default signal so the process exits promptly and returns all RAM/VRAM
/// to webOS (instead of hanging forever in `sleep`).
extern "C" fn crash_signal_handler(sig: libc::c_int) {
    CRASH_SIGNAL.store(sig, Ordering::SeqCst);
    let step_idx = LAST_STEP_ID.load(Ordering::SeqCst);
    unsafe {
        write_crash_record(libc::STDERR_FILENO, sig, step_idx);
        if let Some(path_c) = CRASH_LOG_PATH_CSTR.get() {
            let fd = libc::open(
                path_c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
                0o644,
            );
            if fd >= 0 {
                write_crash_record(fd, sig, step_idx);
                let _ = libc::close(fd);
            }
        }
        // Restore default disposition and re-raise so the OS terminates the
        // process cleanly and reclaims all RAM/VRAM/audio handles immediately.
        let _ = libc::signal(sig, libc::SIG_DFL);
        let _ = libc::raise(sig);
        libc::_exit(128 + (sig & 0x7f));
    }
}

fn install_signal_handlers() {
    if let Ok(cstr) = std::ffi::CString::new(crash_log_path().to_string_lossy().as_bytes()) {
        let _ = CRASH_LOG_PATH_CSTR.set(cstr);
    }
    unsafe {
        for sig in [
            libc::SIGSEGV,
            libc::SIGABRT,
            libc::SIGILL,
            libc::SIGBUS,
            libc::SIGFPE,
        ] {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = crash_signal_handler as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESETHAND;
            let _ = libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

/// Initializes the global `log` sink, panic hook, POSIX signal handlers, and
/// synchronously binds the HTTP server on `0.0.0.0:8787` before returning.
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }

    // Read previous run's log BEFORE truncating spotifast-last.log.
    let _ = previous_crash_log();
    let _ = state();
    let _ = std::fs::write(crash_log_path(), b"");
    start_disk_writer();

    let debug_enabled = std::env::var("SPOTIFAST_WEBOS_DEBUG_LOG")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    DEBUG_LOG_ENABLED.store(debug_enabled, Ordering::Relaxed);

    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(if debug_enabled {
            log::LevelFilter::Debug
        } else {
            log::LevelFilter::Info
        });
    }

    install_signal_handlers();

    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        set_fatal_error(format!("PANIC at {loc}: {payload}"));
        prev_hook(info);
    }));

    push_log(
        "VERSION",
        &format!("Spotifast webOS v{WEBOS_PORT_VERSION} (upstream v{UPSTREAM_VERSION})"),
    );

    let port = server_port();
    let lan_enabled = lan_exposure_enabled();
    let bind_addr = if lan_enabled {
        format!("0.0.0.0:{port}")
    } else {
        format!("127.0.0.1:{port}")
    };
    push_log(
        "INFO",
        &format!(
            "Spotifast webOS diagnostic log server starting on {bind_addr} (url: {}, SPOTIFAST_LOG_LAN={})",
            listen_url(),
            if lan_enabled { "1" } else { "0" }
        ),
    );
    log_runtime_env();

    match TcpListener::bind(&bind_addr) {
        Ok(listener) => {
            push_log("INFO", &format!("HTTP log server listening on {bind_addr}"));
            let _ = std::thread::Builder::new()
                .name("webos-log-http".to_string())
                .spawn(move || run_server_loop(listener));
        }
        Err(e) => {
            push_log(
                "ERROR",
                &format!("Failed to bind HTTP log server on {bind_addr}: {e}"),
            );
        }
    }
}

fn log_runtime_env() {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("<err: {e}>"));
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("<err: {e}>"));
    push_log("ENV", &format!("exe={exe} cwd={cwd}"));
    for key in [
        "HOME",
        "LD_LIBRARY_PATH",
        "EGL_PLATFORM",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XKB_CONFIG_ROOT",
        "APPID",
        "APP_ID",
    ] {
        let val = std::env::var(key).unwrap_or_else(|_| "<unset>".to_string());
        push_log("ENV", &format!("{key}={val}"));
    }
}

/// Keeps the diagnostic HTTP server alive after a fatal startup error so the user
/// can inspect the crash details from a LAN browser before the process exits.
pub fn hold_on_fatal_error(duration: Duration) {
    push_log(
        "INFO",
        &format!(
            "Holding process alive for {}s so logs remain readable at http://{}:{}/",
            duration.as_secs(),
            detect_lan_ip(),
            server_port()
        ),
    );
    let deadline = std::time::Instant::now() + duration;
    while std::time::Instant::now() < deadline {
        if crate::platform::webos::lifecycle::is_termination_requested() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn run_server_loop(listener: TcpListener) {
    for stream in listener.incoming().flatten() {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        handle_client(stream);
    }
}

fn handle_client(mut stream: TcpStream) {
    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf).unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]);
    let path = req
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/");

    let clean_path = path.split('?').next().unwrap_or("/");
    let (status_line, content_type, extra_headers, body) = match clean_path {
        "/download" | "/logs/download" | "/spotifast-webos.log" => (
            "HTTP/1.1 200 OK",
            "text/plain; charset=utf-8",
            format!(
                "Content-Disposition: attachment; filename=\"spotifast-webos-v{WEBOS_PORT_VERSION}.log\"\r\n"
            ),
            render_plain_logs(),
        ),
        "/logs.txt" => (
            "HTTP/1.1 200 OK",
            "text/plain; charset=utf-8",
            String::new(),
            render_plain_logs(),
        ),
        "/status.json" => (
            "HTTP/1.1 200 OK",
            "application/json; charset=utf-8",
            String::new(),
            render_status_json(),
        ),
        _ => (
            "HTTP/1.1 200 OK",
            "text/html; charset=utf-8",
            String::new(),
            render_html_page(),
        ),
    };

    let resp = format!(
        "{status_line}\r\nContent-Type: {content_type}\r\n{extra_headers}Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn signal_banner_text() -> Option<String> {
    let sig = CRASH_SIGNAL.load(Ordering::SeqCst);
    if sig == 0 {
        return None;
    }
    let sig_name = match sig {
        libc::SIGSEGV => "SIGSEGV (11)",
        libc::SIGABRT => "SIGABRT (6)",
        libc::SIGILL => "SIGILL (4)",
        libc::SIGBUS => "SIGBUS (7)",
        libc::SIGFPE => "SIGFPE (8)",
        _ => "SIGNAL",
    };
    let step_idx = LAST_STEP_ID.load(Ordering::SeqCst);
    let step = STEP_NAMES.get(step_idx).copied().unwrap_or("unknown");
    Some(format!(
        "FATAL SIGNAL {sig_name} (code={sig}) at checkpoint {step}"
    ))
}

fn render_plain_logs() -> String {
    let lines: Vec<Arc<str>> = {
        let guard = state().lock().unwrap_or_else(|e| e.into_inner());
        guard.lines.iter().cloned().collect()
    };
    let mut out = String::with_capacity(lines.len() * 80);
    if let Some(sig_msg) = signal_banner_text() {
        out.push_str(&format!("[CRASH] {sig_msg}\n"));
    }
    for line in &lines {
        out.push_str(line);
        out.push('\n');
    }
    if let Some(prev) = previous_crash_log() {
        out.push_str("\n=== PREVIOUS RUN LOG ===\n");
        out.push_str(&prev);
        if !prev.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn render_status_json() -> String {
    let uptime = started_at().elapsed().as_secs_f64();
    let (status, fatal_opt, telemetry, line_count) = {
        let guard = state().lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.status.clone(),
            signal_banner_text().or_else(|| guard.fatal_error.clone()),
            guard.telemetry_json.clone(),
            guard.lines.len(),
        )
    };
    let fatal = match fatal_opt {
        Some(f) => format!("\"{}\"", json_escape(&f)),
        None => "null".to_string(),
    };
    let step_idx = LAST_STEP_ID.load(Ordering::SeqCst);
    let step = STEP_NAMES.get(step_idx).copied().unwrap_or("unknown");
    let telemetry_str = telemetry.as_deref().unwrap_or("null");
    format!(
        "{{\"version\":\"{}\",\"upstream_version\":\"{}\",\"status\":\"{}\",\"checkpoint\":\"{}\",\"uptime_secs\":{uptime:.2},\"log_lines\":{line_count},\"fatal_error\":{fatal},\"telemetry\":{telemetry_str}}}\n",
        json_escape(WEBOS_PORT_VERSION),
        json_escape(UPSTREAM_VERSION),
        json_escape(&status),
        json_escape(step),
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render_html_page() -> String {
    let uptime = started_at().elapsed().as_secs();
    let (status, fatal, lines) = {
        let guard = state().lock().unwrap_or_else(|e| e.into_inner());
        (
            guard.status.clone(),
            signal_banner_text().or_else(|| guard.fatal_error.clone()),
            guard.lines.iter().cloned().collect::<Vec<Arc<str>>>(),
        )
    };

    let mut logs_text = String::with_capacity(lines.len() * 80);
    for line in &lines {
        logs_text.push_str(line);
        logs_text.push('\n');
    }

    let fatal_banner = match fatal {
        Some(err) => format!(
            "<div class=\"fatal\"><strong>FATAL ERROR:</strong> {}</div>",
            html_escape(&err)
        ),
        None => String::new(),
    };

    let prev_block = match previous_crash_log() {
        Some(p) => format!("<h2>Previous Run Log</h2><pre>{}</pre>", html_escape(&p)),
        None => String::new(),
    };

    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta http-equiv="refresh" content="3">
<title>Spotifast webOS 3.5 — Live Logs</title>
<style>
  body {{ background:#111; color:#e6e6e6; font-family:monospace; margin:16px; }}
  h1 {{ color:#1DB954; font-size:18px; margin:0 0 8px; }}
  h2 {{ color:#aaa; font-size:14px; margin:16px 0 6px; }}
  .meta {{ color:#aaa; margin-bottom:12px; font-size:13px; }}
  .meta a {{ color:#1DB954; margin-left:12px; }}
  .meta a.btn {{ background:#1DB954; color:#000; font-weight:bold; text-decoration:none; padding:4px 10px; border-radius:4px; }}
  .fatal {{ background:#4a1010; border:1px solid #ff5555; color:#ffdddd; padding:10px; margin-bottom:12px; border-radius:4px; }}
  pre {{ background:#1a1a1a; border:1px solid #333; padding:12px; overflow-x:auto; white-space:pre-wrap; word-break:break-word; font-size:12px; line-height:1.45; }}
</style>
</head>
<body>
<h1>Spotifast LG webOS 3.5 v{} — Live Diagnostic Logs</h1>
<div class="meta">Version: <strong>v{}</strong> (upstream v{}) | Status: <strong>{}</strong> | Uptime: {}s | Auto-refresh: 3s <a class="btn" href="/download">Download .log</a> <a href="/logs.txt">Raw logs.txt</a> <a href="/status.json">status.json</a></div>
{}
<pre>{}</pre>
{}
</body>
</html>"#,
        html_escape(WEBOS_PORT_VERSION),
        html_escape(WEBOS_PORT_VERSION),
        html_escape(UPSTREAM_VERSION),
        html_escape(&status),
        uptime,
        fatal_banner,
        html_escape(&logs_text),
        prev_block
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_and_renderers_work() {
        push_log("INFO", "unit test log line");
        let plain = render_plain_logs();
        assert!(plain.contains("unit test log line"));
        let json = render_status_json();
        assert!(json.contains("\"status\""));
        assert!(json.contains(&format!("\"version\":\"{WEBOS_PORT_VERSION}\"")));
        let html = render_html_page();
        assert!(html.contains("Spotifast LG webOS 3.5"));
    }

    #[test]
    fn noisy_target_filtering_matches_expected_crates() {
        assert!(is_noisy_target("h2"));
        assert!(is_noisy_target("h2::codec::framed_read"));
        assert!(is_noisy_target("hyper::proto::h1"));
        assert!(is_noisy_target("hyper_util::client::legacy"));
        assert!(is_noisy_target("rustls::client::hs"));
        assert!(is_noisy_target("reqwest::connect"));
        assert!(is_noisy_target("mio::poll"));
        assert!(is_noisy_target("tokio::runtime"));
        assert!(is_noisy_target("want"));
        assert!(is_noisy_target("polling::epoll"));
        assert!(!is_noisy_target("spotifast::platform::webos"));
        assert!(!is_noisy_target("librespot_core::session"));
    }
}
