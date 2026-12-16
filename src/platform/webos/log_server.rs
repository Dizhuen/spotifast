//! Built-in LAN HTTP diagnostic & log server for LG webOS 3.5.
//!
//! Runs on `0.0.0.0:8787` using pure `std::net::TcpListener` (zero extra crates).
//! Started at the very beginning of `run_webos()` before SDL2/EGL initialization
//! so startup errors, `dlerror()`, `SDL_GetError()`, and Rust panics can be read
//! from any browser on the local network at `http://<TV-IP>:8787/`.

use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const LOG_SERVER_PORT: u16 = 8787;
const MAX_LOG_LINES: usize = 1000;

struct LogState {
    started_at: Instant,
    status: String,
    fatal_error: Option<String>,
    lines: VecDeque<String>,
}

static STATE: OnceLock<Mutex<LogState>> = OnceLock::new();
static STARTED: AtomicBool = AtomicBool::new(false);
static LOGGER: WebOsRingLogger = WebOsRingLogger;

fn state() -> &'static Mutex<LogState> {
    STATE.get_or_init(|| {
        Mutex::new(LogState {
            started_at: Instant::now(),
            status: "starting".to_string(),
            fatal_error: None,
            lines: VecDeque::with_capacity(MAX_LOG_LINES),
        })
    })
}

/// Appends a timestamped line to the in-memory ring buffer (and stderr).
pub fn push_log(level: &str, msg: &str) {
    let elapsed = {
        let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
        let secs = guard.started_at.elapsed().as_secs_f64();
        let line = format!("[{secs:8.3}s] [{level}] {msg}");
        if guard.lines.len() >= MAX_LOG_LINES {
            guard.lines.pop_front();
        }
        guard.lines.push_back(line.clone());
        line
    };
    eprintln!("{elapsed}");
}

/// Updates the short status banner displayed at the top of `http://<TV-IP>:8787/`.
pub fn set_status(status: impl Into<String>) {
    let s = status.into();
    push_log("STATUS", &s);
    let mut guard = state().lock().unwrap_or_else(|e| e.into_inner());
    guard.status = s;
}

/// Records a fatal startup/runtime error so the diagnostic UI highlights it.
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

/// Initializes the global `log` sink, panic hook, and background HTTP server on `0.0.0.0:8787`.
pub fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }

    // Initialize ring buffer immediately.
    let _ = state();

    // Hook standard `log` crate macros into our ring buffer.
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }

    // Capture Rust panics into the ring buffer before abort/unwind.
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
        "INFO",
        &format!(
            "Spotifast webOS diagnostic log server starting on 0.0.0.0:{LOG_SERVER_PORT} (LAN: http://{}:{LOG_SERVER_PORT}/)",
            detect_lan_ip()
        ),
    );
    log_runtime_env();

    let _ = std::thread::Builder::new()
        .name("webos-log-http".to_string())
        .spawn(run_server_loop);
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
            "Holding process alive for {}s so logs remain readable at http://{}:{LOG_SERVER_PORT}/",
            duration.as_secs(),
            detect_lan_ip()
        ),
    );
    std::thread::sleep(duration);
}

fn run_server_loop() {
    let bind_addr = format!("0.0.0.0:{LOG_SERVER_PORT}");
    let listener = match TcpListener::bind(&bind_addr) {
        Ok(l) => {
            push_log("INFO", &format!("HTTP log server listening on {bind_addr}"));
            l
        }
        Err(e) => {
            push_log(
                "ERROR",
                &format!("Failed to bind HTTP log server on {bind_addr}: {e}"),
            );
            return;
        }
    };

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

    let (status_line, content_type, body) = match path {
        "/logs.txt" => (
            "HTTP/1.1 200 OK",
            "text/plain; charset=utf-8",
            render_plain_logs(),
        ),
        "/status.json" => (
            "HTTP/1.1 200 OK",
            "application/json; charset=utf-8",
            render_status_json(),
        ),
        _ => (
            "HTTP/1.1 200 OK",
            "text/html; charset=utf-8",
            render_html_page(),
        ),
    };

    let resp = format!(
        "{status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn render_plain_logs() -> String {
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let mut out = String::new();
    for line in &guard.lines {
        out.push_str(line);
        out.push('\n');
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
    let fatal = match &guard.fatal_error {
        Some(f) => format!("\"{}\"", json_escape(f)),
        None => "null".to_string(),
    };
    format!(
        "{{\"status\":\"{}\",\"uptime_secs\":{uptime:.2},\"log_lines\":{},\"fatal_error\":{fatal}}}\n",
        json_escape(&guard.status),
        guard.lines.len()
    )
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn render_html_page() -> String {
    let (status, fatal, logs_text, uptime) = {
        let guard = state().lock().unwrap_or_else(|e| e.into_inner());
        let mut txt = String::new();
        for line in &guard.lines {
            txt.push_str(line);
            txt.push('\n');
        }
        (
            guard.status.clone(),
            guard.fatal_error.clone(),
            txt,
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
  .meta {{ color:#aaa; margin-bottom:12px; font-size:13px; }}
  .meta a {{ color:#1DB954; margin-left:12px; }}
  .fatal {{ background:#4a1010; border:1px solid #ff5555; color:#ffdddd; padding:10px; margin-bottom:12px; border-radius:4px; }}
  pre {{ background:#1a1a1a; border:1px solid #333; padding:12px; overflow-x:auto; white-space:pre-wrap; word-break:break-word; font-size:12px; line-height:1.45; }}
</style>
</head>
<body>
<h1>Spotifast LG webOS 3.5 — Live Diagnostic Logs</h1>
<div class="meta">Status: <strong>{}</strong> | Uptime: {}s | Auto-refresh: 3s <a href="/logs.txt">Raw logs.txt</a> <a href="/status.json">status.json</a></div>
{}
<pre>{}</pre>
</body>
</html>"#,
        html_escape(&status),
        uptime,
        fatal_banner,
        html_escape(&logs_text)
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
        let html = render_html_page();
        assert!(html.contains("Spotifast LG webOS 3.5"));
    }
}
