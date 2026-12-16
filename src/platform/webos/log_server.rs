//! Built-in LAN HTTP diagnostic & log server for LG webOS 3.5.
//!
//! Runs on `0.0.0.0:8787` using pure `std::net::TcpListener` (zero extra crates).
//! Binds synchronously before SDL2/EGL initialization so startup errors,
//! `dlerror()`, `SDL_GetError()`, Rust panics, AND C-level signals
//! (`SIGSEGV`/`SIGABRT`/`SIGILL`/`SIGBUS`/`SIGFPE`) can be inspected at
//! `http://<TV-IP>:8787/`.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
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
const MAX_LOG_LINES: usize = 1000;

struct LogState {
    started_at: Instant,
    status: String,
    fatal_error: Option<String>,
    previous_crash_log: Option<String>,
    lines: VecDeque<String>,
    telemetry_json: Option<String>,
}

static STATE: OnceLock<Mutex<LogState>> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);
static LOGGER: WebOsRingLogger = WebOsRingLogger;
static CRASH_SIGNAL: AtomicI32 = AtomicI32::new(0);
static LAST_STEP_ID: AtomicUsize = AtomicUsize::new(0);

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

fn crash_log_path() -> std::path::PathBuf {
    let base = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    std::path::PathBuf::from(base).join("spotifast-last.log")
}

fn state() -> &'static Mutex<LogState> {
    STATE.get_or_init(|| {
        let prev = std::fs::read_to_string(crash_log_path())
            .ok()
            .filter(|s| !s.trim().is_empty());
        Mutex::new(LogState {
            started_at: Instant::now(),
            status: "starting".to_string(),
            fatal_error: None,
            previous_crash_log: prev,
            lines: VecDeque::with_capacity(MAX_LOG_LINES),
            telemetry_json: None,
        })
    })
}

/// Appends a timestamped line to the in-memory ring buffer, stderr, and `spotifast-last.log`.
pub fn push_log(level: &str, msg: &str) {
    let line = {
        let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
        let secs = guard.started_at.elapsed().as_secs_f64();
        let line = format!("[{secs:8.3}s] [{level}] {msg}");
        if guard.lines.len() >= MAX_LOG_LINES {
            guard.lines.pop_front();
        }
        guard.lines.push_back(line.clone());
        line
    };
    eprintln!("{line}");
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(crash_log_path())
    {
        let _ = writeln!(f, "{line}");
        let _ = f.flush();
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

struct WebOsRingLogger;

impl log::Log for WebOsRingLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Debug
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

/// Async-signal-safe crash handler: records the fatal signal atomically and pauses
/// the crashing thread so the background HTTP log server remains reachable at `:8787`.
extern "C" fn crash_signal_handler(sig: libc::c_int) {
    CRASH_SIGNAL.store(sig, Ordering::SeqCst);
    let msg = b"\n[FATAL] Caught fatal POSIX signal - keeping HTTP log server alive on :8787\n";
    unsafe {
        let _ = libc::write(libc::STDERR_FILENO, msg.as_ptr().cast(), msg.len());
        // Keep the faulting thread paused so the HTTP server thread continues serving logs.
        loop {
            libc::sleep(60);
        }
    }
}

fn install_signal_handlers() {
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
            sa.sa_flags = 0;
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
    let _ = state();
    let _ = std::fs::write(crash_log_path(), b"");

    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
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
    let bind_addr = format!("0.0.0.0:{port}");
    push_log(
        "INFO",
        &format!(
            "Spotifast webOS diagnostic log server starting on {bind_addr} (LAN: http://{}:{port}/)",
            detect_lan_ip()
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
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = String::new();
    if let Some(sig_msg) = signal_banner_text() {
        out.push_str(&format!("[CRASH] {sig_msg}\n"));
    }
    for line in &guard.lines {
        out.push_str(line);
        out.push('\n');
    }
    if let Some(prev) = &guard.previous_crash_log {
        out.push_str("\n=== PREVIOUS RUN LOG ===\n");
        out.push_str(prev);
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
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let uptime = guard.started_at.elapsed().as_secs_f64();
    let fatal_opt = signal_banner_text().or_else(|| guard.fatal_error.clone());
    let fatal = match fatal_opt {
        Some(f) => format!("\"{}\"", json_escape(&f)),
        None => "null".to_string(),
    };
    let step_idx = LAST_STEP_ID.load(Ordering::SeqCst);
    let step = STEP_NAMES.get(step_idx).copied().unwrap_or("unknown");
    let telemetry = guard.telemetry_json.as_deref().unwrap_or("null");
    format!(
        "{{\"version\":\"{}\",\"upstream_version\":\"{}\",\"status\":\"{}\",\"checkpoint\":\"{}\",\"uptime_secs\":{uptime:.2},\"log_lines\":{},\"fatal_error\":{fatal},\"telemetry\":{telemetry}}}\n",
        json_escape(WEBOS_PORT_VERSION),
        json_escape(UPSTREAM_VERSION),
        json_escape(&guard.status),
        json_escape(step),
        guard.lines.len()
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render_html_page() -> String {
    let (status, fatal, logs_text, prev_log, uptime) = {
        let guard = state().lock().unwrap_or_else(|e| e.into_inner());
        let mut txt = String::new();
        for line in &guard.lines {
            txt.push_str(line);
            txt.push('\n');
        }
        (
            guard.status.clone(),
            signal_banner_text().or_else(|| guard.fatal_error.clone()),
            txt,
            guard.previous_crash_log.clone(),
            guard.started_at.elapsed().as_secs(),
        )
    };

    let fatal_banner = match fatal {
        Some(err) => format!(
            "<div class=\"fatal\"><strong>FATAL ERROR:</strong> {}</div>",
            html_escape(&err)
        ),
        None => String::new(),
    };

    let prev_block = match prev_log {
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
}
