use super::*;

pub(super) struct ActiveClientGuard(Arc<AtomicUsize>);

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(super) fn run_http_loop(
    listener: TcpListener,
    lan_token: String,
    snapshot: Arc<Mutex<AuthUiSnapshot>>,
    cached_token: CachedToken,
    cmd_tx: mpsc::Sender<WorkerCommand>,
    shutdown: Arc<AtomicBool>,
) {
    let active_clients = Arc::new(AtomicUsize::new(0));
    let rate_limiter = Arc::new(Mutex::new(AuthRateLimiter::default()));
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
        let limiter = Arc::clone(&rate_limiter);
        let _ = std::thread::Builder::new()
            .name("webos-auth-conn".to_string())
            .spawn(move || {
                let _guard = guard;
                let _ = stream.set_read_timeout(Some(HTTP_IO_TIMEOUT));
                let _ = stream.set_write_timeout(Some(HTTP_IO_TIMEOUT));
                handle_http_client(stream, &token, &snap, &cached_tok, &tx, &limiter);
            });
    }
}

pub(super) const AUTH_COOKIE_NAME: &str = "spotifast_lan";
pub(super) const AUTH_LOCKOUT_THRESHOLD: u32 = 10;
pub(super) const AUTH_LOCKOUT_DURATION: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct AuthRateLimiter {
    pub(super) consecutive_failures: u32,
    pub(super) locked_until: Option<Instant>,
}

impl AuthRateLimiter {
    pub(super) fn is_locked(&mut self, now: Instant) -> bool {
        if let Some(until) = self.locked_until {
            if now < until {
                return true;
            }
            self.locked_until = None;
            self.consecutive_failures = 0;
        }
        false
    }

    pub(super) fn record_failure(&mut self, now: Instant) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        if self.consecutive_failures >= AUTH_LOCKOUT_THRESHOLD {
            self.locked_until = Some(now + AUTH_LOCKOUT_DURATION);
        }
    }

    pub(super) fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.locked_until = None;
    }
}

pub(super) struct ParsedRequest {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) query: String,
    pub(super) host: Option<String>,
    pub(super) header_token: Option<String>,
    pub(super) cookie_token: Option<String>,
    pub(super) body: Vec<u8>,
}

pub(super) enum ReadRequestError {
    TooLarge,
    Malformed,
}

pub(super) fn read_http_request(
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

    let mut content_length: Option<usize> = None;
    let mut host: Option<String> = None;
    let mut header_token: Option<String> = None;
    let mut cookie_token: Option<String> = None;

    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let lname = name.trim().to_ascii_lowercase();
            let tval = val.trim();
            if lname == "transfer-encoding" {
                return Err(ReadRequestError::Malformed);
            } else if lname == "content-length" {
                if content_length.is_some() {
                    return Err(ReadRequestError::Malformed);
                }
                content_length = Some(
                    tval.parse::<usize>()
                        .map_err(|_| ReadRequestError::Malformed)?,
                );
            } else if lname == "host" {
                host = Some(tval.to_string());
            } else if lname == "x-companion-token" {
                header_token = Some(tval.to_string());
            } else if lname == "cookie"
                && let Some(tok) = extract_cookie(tval, AUTH_COOKIE_NAME)
            {
                cookie_token = Some(tok.to_string());
            }
        }
    }
    let content_length = content_length.unwrap_or(0);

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
        host,
        header_token,
        cookie_token,
        body,
    })
}

pub(super) fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

pub(super) fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == key
        {
            return Some(v);
        }
    }
    None
}

pub(super) fn extract_cookie<'a>(header_val: &'a str, name: &str) -> Option<&'a str> {
    for part in header_val.split(';') {
        if let Some((k, v)) = part.trim().split_once('=')
            && k.trim() == name
        {
            return Some(v.trim());
        }
    }
    None
}

pub(super) fn is_allowed_host(host: Option<&str>) -> bool {
    let Some(raw) = host else {
        return true;
    };
    let h = raw.trim();
    if h.is_empty() {
        return false;
    }
    if let Some(rest) = h.strip_prefix('[') {
        let Some((ip_part, after)) = rest.split_once(']') else {
            return false;
        };
        if ip_part.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        return after.is_empty()
            || after
                .strip_prefix(':')
                .is_some_and(|p| p.parse::<u16>().is_ok());
    }
    let host_only = match h.rsplit_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        _ => h,
    };
    if host_only.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host_only.parse::<std::net::Ipv4Addr>().is_ok()
}

pub(super) fn is_authorized(req: &ParsedRequest, expected_token: &str) -> bool {
    if let Some(ref c) = req.cookie_token
        && constant_time_eq(c, expected_token)
    {
        return true;
    }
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

pub(super) fn send_cookie_redirect(stream: &mut TcpStream, token: &str) {
    let resp = format!(
        "HTTP/1.1 302 Found\r\nLocation: /\r\nSet-Cookie: {AUTH_COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

pub(super) fn send_http_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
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

pub(super) fn send_json_error(stream: &mut TcpStream, status: u16, msg: &str) {
    let payload = serde_json::json!({ "error": msg }).to_string();
    send_http_response(stream, status, "application/json; charset=utf-8", &payload);
}

#[derive(Deserialize)]
pub(super) struct StartWebPayload {
    pub(super) client_id: String,
}

#[derive(Deserialize)]
pub(super) struct CallbackPayload {
    pub(super) callback_url: String,
}

pub(super) fn handle_http_client(
    mut stream: TcpStream,
    lan_token: &str,
    snapshot: &Arc<Mutex<AuthUiSnapshot>>,
    cached_token: &CachedToken,
    cmd_tx: &mpsc::Sender<WorkerCommand>,
    rate_limiter: &Arc<Mutex<AuthRateLimiter>>,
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

    if !is_allowed_host(req.host.as_deref()) {
        send_json_error(&mut stream, 403, "Forbidden Host header");
        return;
    }

    let now = Instant::now();
    {
        let mut limiter = rate_limiter.lock().unwrap_or_else(|e| e.into_inner());
        if limiter.is_locked(now) {
            send_json_error(&mut stream, 429, "Too many failed authentication attempts");
            return;
        }
    }

    if !is_authorized(&req, lan_token) {
        {
            let mut limiter = rate_limiter.lock().unwrap_or_else(|e| e.into_inner());
            limiter.record_failure(now);
        }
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

    {
        let mut limiter = rate_limiter.lock().unwrap_or_else(|e| e.into_inner());
        limiter.record_success();
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            if let Some(q) = query_param(&req.query, "t")
                && constant_time_eq(q, lan_token)
            {
                send_cookie_redirect(&mut stream, lan_token);
                return;
            }
            let html = render_companion_html();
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

pub(super) const COMPANION_HTML_TEMPLATE: &str = include_str!("../companion.html");

pub(super) fn render_companion_html() -> String {
    let web_redirect = format!("http://127.0.0.1:{WEB_REDIRECT_PORT}/login");
    let playback_redirect = format!("http://127.0.0.1:{PLAYBACK_REDIRECT_PORT}/login");
    COMPANION_HTML_TEMPLATE
        .replace("{{WEB_REDIRECT}}", &web_redirect)
        .replace("{{PLAYBACK_REDIRECT}}", &playback_redirect)
}
