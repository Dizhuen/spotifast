//! LG webOS 3.5 power management, screensaver inhibition, and memchute low-memory handling.
//!
//! Dynamically loads `libluna-service2.so.3` via `dlopen`/`dlsym` so desktop and
//! `--all-features` host builds do not require Luna Service at link time.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const LS2_LIB: &CStr = c"libluna-service2.so.3";
const APP_ID: &CStr = c"rocks.spotifast.app";

type LSRegisterFn =
    unsafe extern "C" fn(name: *const c_char, sh: *mut *mut c_void, lserror: *mut c_void) -> bool;
type LSUnregisterFn = unsafe extern "C" fn(sh: *mut c_void, lserror: *mut c_void) -> bool;
type LSCallOneReplyFn = unsafe extern "C" fn(
    sh: *mut c_void,
    uri: *const c_char,
    payload: *const c_char,
    callback: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> bool>,
    ctx: *mut c_void,
    ret_token: *mut u64,
    lserror: *mut c_void,
) -> bool;
type LSErrorInitFn = unsafe extern "C" fn(lserror: *mut c_void) -> bool;
type LSErrorFreeFn = unsafe extern "C" fn(lserror: *mut c_void);

/// Properly aligned opaque storage for `libluna-service2`'s `LSError` struct.
#[repr(C, align(8))]
struct LsErrorBuf([u8; 256]);

/// RAII wrapper ensuring every `LSError` passed into `libluna-service2` is
/// initialized with `LSErrorInit` and released with `LSErrorFree` (preventing
/// heap leaks on error messages and satisfying LS2 magic/alignment invariants).
struct LsErrorGuard {
    buf: LsErrorBuf,
    free_fn: Option<LSErrorFreeFn>,
}

impl LsErrorGuard {
    unsafe fn new(init_fn: Option<LSErrorInitFn>, free_fn: Option<LSErrorFreeFn>) -> Self {
        let mut buf = LsErrorBuf([0u8; 256]);
        if let Some(init) = init_fn {
            let _ = unsafe { init(buf.0.as_mut_ptr().cast()) };
        }
        Self { buf, free_fn }
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.buf.0.as_mut_ptr().cast()
    }
}

impl Drop for LsErrorGuard {
    fn drop(&mut self) {
        if let Some(free) = self.free_fn {
            unsafe {
                free(self.buf.0.as_mut_ptr().cast());
            }
        }
    }
}

struct Ls2Handle {
    lib: *mut c_void,
    sh: *mut c_void,
    unregister: LSUnregisterFn,
    call_one_reply: LSCallOneReplyFn,
    error_init: Option<LSErrorInitFn>,
    error_free: Option<LSErrorFreeFn>,
}

unsafe impl Send for Ls2Handle {}
unsafe impl Sync for Ls2Handle {}

impl Drop for Ls2Handle {
    fn drop(&mut self) {
        unsafe {
            if !self.sh.is_null() {
                let mut err = LsErrorGuard::new(self.error_init, self.error_free);
                let _ = (self.unregister)(self.sh, err.as_mut_ptr());
            }
            if !self.lib.is_null() {
                libc::dlclose(self.lib);
            }
        }
    }
}

impl Ls2Handle {
    fn try_open() -> Option<Self> {
        unsafe {
            let lib = libc::dlopen(LS2_LIB.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let register_sym = libc::dlsym(lib, c"LSRegister".as_ptr());
            let unregister_sym = libc::dlsym(lib, c"LSUnregister".as_ptr());
            let call_sym = libc::dlsym(lib, c"LSCallOneReply".as_ptr());
            if register_sym.is_null() || unregister_sym.is_null() || call_sym.is_null() {
                libc::dlclose(lib);
                return None;
            }
            let error_init_sym = libc::dlsym(lib, c"LSErrorInit".as_ptr());
            let error_free_sym = libc::dlsym(lib, c"LSErrorFree".as_ptr());

            let register: LSRegisterFn = std::mem::transmute(register_sym);
            let unregister: LSUnregisterFn = std::mem::transmute(unregister_sym);
            let call_one_reply: LSCallOneReplyFn = std::mem::transmute(call_sym);
            let error_init: Option<LSErrorInitFn> = if error_init_sym.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut c_void, LSErrorInitFn>(
                    error_init_sym,
                ))
            };
            let error_free: Option<LSErrorFreeFn> = if error_free_sym.is_null() {
                None
            } else {
                Some(std::mem::transmute::<*mut c_void, LSErrorFreeFn>(
                    error_free_sym,
                ))
            };

            let mut sh: *mut c_void = std::ptr::null_mut();
            let registered = {
                let mut err = LsErrorGuard::new(error_init, error_free);
                register(APP_ID.as_ptr(), &mut sh, err.as_mut_ptr()) && !sh.is_null()
            };
            if !registered {
                libc::dlclose(lib);
                return None;
            }
            Some(Self {
                lib,
                sh,
                unregister,
                call_one_reply,
                error_init,
                error_free,
            })
        }
    }

    fn call(&self, uri: &CStr, payload: &CStr) {
        let mut token: u64 = 0;
        unsafe {
            let mut err = LsErrorGuard::new(self.error_init, self.error_free);
            let _ = (self.call_one_reply)(
                self.sh,
                uri.as_ptr(),
                payload.as_ptr(),
                None,
                std::ptr::null_mut(),
                &mut token,
                err.as_mut_ptr(),
            );
        }
    }
}

/// Callback invoked when webOS `memchute` or `SDL_APP_LOWMEMORY` signals memory pressure.
pub type LowMemoryCallback = Arc<dyn Fn() + Send + Sync>;

/// webOS power/screensaver and memory-pressure manager.
pub struct WebOsPower {
    ls2: Option<Ls2Handle>,
    keep_awake: AtomicBool,
    low_memory_notified: AtomicBool,
    low_memory_cb: Mutex<Option<LowMemoryCallback>>,
}

impl Default for WebOsPower {
    fn default() -> Self {
        Self::new()
    }
}

impl WebOsPower {
    pub fn new() -> Self {
        Self {
            ls2: Ls2Handle::try_open(),
            keep_awake: AtomicBool::new(false),
            low_memory_notified: AtomicBool::new(false),
            low_memory_cb: Mutex::new(None),
        }
    }

    pub fn is_ls2_available(&self) -> bool {
        self.ls2.is_some()
    }

    pub fn is_keep_awake(&self) -> bool {
        self.keep_awake.load(Ordering::Relaxed)
    }

    pub fn on_low_memory(&self, cb: LowMemoryCallback) {
        *self.low_memory_cb.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    /// Invoked on `SDL_APP_LOWMEMORY` or LS2 `memchute` notification.
    pub fn notify_low_memory(&self) {
        self.low_memory_notified.store(true, Ordering::Release);
        if let Some(cb) = self
            .low_memory_cb
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
        {
            cb();
        }
    }

    pub fn low_memory_signaled(&self) -> bool {
        self.low_memory_notified.swap(false, Ordering::AcqRel)
    }
}

impl crate::platform::PowerInhibitor for WebOsPower {
    fn set_keep_awake(&self, active: bool, _reason: &str) {
        let prev = self.keep_awake.swap(active, Ordering::AcqRel);
        if prev == active {
            return;
        }
        if let Some(ls2) = &self.ls2 {
            let payload = if active {
                c"{\"clientName\":\"rocks.spotifast.app\",\"disable\":true}"
            } else {
                c"{\"clientName\":\"rocks.spotifast.app\",\"disable\":false}"
            };
            ls2.call(
                c"luna://com.webos.service.tvpower/power/setScreenSaverState",
                payload,
            );
        }
        let _ = c_int::from(active);
    }
}

// ---------------------------------------------------------------------------
// LG webOS 3.5 Local SSAP WebSocket Client (`ws://127.0.0.1:3000`)
// ---------------------------------------------------------------------------
// On non-rooted LG webOS 3.5 TVs (e.g. LG LJ615V), private Luna calls to
// `com.webos.service.tvpower/power/turnOffScreen` are blocked by the app
// jailer/ACG. LG's built-in SSAP WebSocket server on `127.0.0.1:3000` accepts
// `ssap://com.webos.service.tvpower/power/turnOffScreen` with
// `{"standbyMode":"active"}` after a one-time on-screen pairing confirmation,
// persisting the granted `client-key` under `$HOME/.../ssap_client_key.txt`.

fn ssap_key_path() -> std::path::PathBuf {
    super::paths::discover().state.join("ssap_client_key.txt")
}

fn load_ssap_client_key() -> Option<String> {
    std::fs::read_to_string(ssap_key_path())
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn save_ssap_client_key(key: &str) {
    let path = ssap_key_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, key);
}

fn build_ssap_register_payload(client_key: Option<&str>) -> String {
    let key_field = match client_key {
        Some(k) if !k.is_empty() => format!(r#""client-key":"{k}","#),
        _ => String::new(),
    };
    format!(
        r#"{{"id":"sf_reg_1","type":"register","payload":{{{key_field}"forcePairing":false,"pairingType":"PROMPT","manifest":{{"manifestVersion":1,"appVersion":"1.0","signed":{{"created":"20260101","appId":"rocks.spotifast.app","vendorId":"Spotifast","localizedAppNames":{{"":"Spotifast"}},"localizedVendorNames":{{"":"Spotifast"}},"permissions":["CONTROL_POWER","CONTROL_DISPLAY","READ_POWER_STATE","WRITE_NOTIFICATION_TOAST"],"serial":"spotifast-webos-35"}},"permissions":["CONTROL_POWER","CONTROL_DISPLAY","READ_POWER_STATE","WRITE_NOTIFICATION_TOAST"]}}}}}}"#
    )
}

fn ws_encode_client_text_frame(text: &str) -> Vec<u8> {
    let payload = text.as_bytes();
    let len = payload.len();
    let mask = [0x53u8, 0x50, 0x46, 0x54]; // "SPFT"
    let mut frame = Vec::with_capacity(len + 14);
    frame.push(0x81); // FIN + text opcode
    if len < 126 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65_535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i & 3]);
    }
    frame
}

fn ws_read_text_frame<R: std::io::Read>(reader: &mut R) -> std::io::Result<Option<String>> {
    let mut hdr = [0u8; 2];
    reader.read_exact(&mut hdr)?;
    let opcode = hdr[0] & 0x0f;
    let masked = (hdr[1] & 0x80) != 0;
    let mut len = u64::from(hdr[1] & 0x7f);
    if len == 126 {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext)?;
        len = u64::from(u16::from_be_bytes(ext));
    } else if len == 127 {
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext)?;
        len = u64::from_be_bytes(ext);
    }
    if len > 1_048_576 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "oversized SSAP WebSocket frame",
        ));
    }
    let mut mask_key = [0u8; 4];
    if masked {
        reader.read_exact(&mut mask_key)?;
    }
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload)?;
    if masked {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask_key[i & 3];
        }
    }
    if opcode == 0x08 {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&payload).into_owned()))
}

fn send_ssap_request(uri: &str, payload_json: &str) -> Result<String, String> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    let addr = SocketAddr::from(([127, 0, 0, 1], 3000));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| format!("{e}"))?;
    let saved_key = load_ssap_client_key();
    let timeout = if saved_key.is_some() {
        Duration::from_secs(3)
    } else {
        Duration::from_secs(18)
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let handshake = concat!(
        "GET / HTTP/1.1\r\n",
        "Host: 127.0.0.1:3000\r\n",
        "Upgrade: websocket\r\n",
        "Connection: Upgrade\r\n",
        "Sec-WebSocket-Key: c3BvdGlmYXN0d2Vib3NzYXA=\r\n",
        "Sec-WebSocket-Version: 13\r\n\r\n",
    );
    stream
        .write_all(handshake.as_bytes())
        .map_err(|e| format!("handshake write: {e}"))?;

    // Read HTTP response headers up to CRLF CRLF.
    let mut resp_buf = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while resp_buf.len() < 4096 {
        stream
            .read_exact(&mut byte)
            .map_err(|e| format!("handshake read: {e}"))?;
        resp_buf.push(byte[0]);
        if resp_buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let resp_str = String::from_utf8_lossy(&resp_buf);
    if !resp_str.contains("101") {
        return Err(format!("SSAP upgrade rejected: {}", resp_str.trim()));
    }

    // 1. Register / authenticate with LG SSAP server.
    let reg_json = build_ssap_register_payload(saved_key.as_deref());
    stream
        .write_all(&ws_encode_client_text_frame(&reg_json))
        .map_err(|e| format!("register write: {e}"))?;

    let mut registered = false;
    for _ in 0..8 {
        let Some(msg) = ws_read_text_frame(&mut stream).map_err(|e| format!("reg read: {e}"))?
        else {
            break;
        };
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&msg) {
            let msg_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if msg_type == "registered" {
                if let Some(new_key) = val
                    .get("payload")
                    .and_then(|p| p.get("client-key"))
                    .and_then(|k| k.as_str())
                {
                    save_ssap_client_key(new_key);
                }
                registered = true;
                break;
            } else if msg_type == "error" {
                return Err(format!("SSAP register error: {msg}"));
            }
        }
    }
    if !registered {
        return Err("SSAP registration did not complete (awaiting TV prompt)".to_string());
    }

    // 2. Send the actual screen/power command.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let req_json =
        format!(r#"{{"id":"sf_cmd_1","type":"request","uri":"{uri}","payload":{payload_json}}}"#);
    stream
        .write_all(&ws_encode_client_text_frame(&req_json))
        .map_err(|e| format!("cmd write: {e}"))?;

    for _ in 0..4 {
        let Some(msg) = ws_read_text_frame(&mut stream).map_err(|e| format!("cmd read: {e}"))?
        else {
            break;
        };
        if msg.contains("sf_cmd_1") {
            return Ok(msg);
        }
    }
    Ok("sent".to_string())
}

/// Physically turns the LG webOS 3.5 panel backlight off or on via local SSAP
/// (`ws://127.0.0.1:3000`, `standbyMode: "active"`), working even on non-rooted TVs.
pub fn ssap_turn_screen(on: bool) -> Result<String, String> {
    let uri = if on {
        "ssap://com.webos.service.tvpower/power/turnOnScreen"
    } else {
        "ssap://com.webos.service.tvpower/power/turnOffScreen"
    };
    send_ssap_request(uri, r#"{"standbyMode":"active"}"#)
}

/// Powers off the LG webOS TV via local SSAP (`ssap://system/turnOff`).
pub fn ssap_power_off_tv() -> Result<String, String> {
    send_ssap_request("ssap://system/turnOff", "{}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PowerInhibitor;

    #[test]
    fn power_manager_gracefully_handles_missing_ls2() {
        let power = WebOsPower::new();
        power.set_keep_awake(true, "playback");
        assert!(power.is_keep_awake());
        power.set_keep_awake(false, "paused");
        assert!(!power.is_keep_awake());
    }

    #[test]
    fn low_memory_callback_is_invoked() {
        let power = WebOsPower::new();
        let hit = Arc::new(AtomicBool::new(false));
        let hit_clone = Arc::clone(&hit);
        power.on_low_memory(Arc::new(move || {
            hit_clone.store(true, Ordering::Release);
        }));
        power.notify_low_memory();
        assert!(hit.load(Ordering::Acquire));
        assert!(power.low_memory_signaled());
        assert!(!power.low_memory_signaled());
    }

    #[test]
    fn ssap_websocket_frame_roundtrip_and_register_json_are_valid() {
        let reg = build_ssap_register_payload(Some("abc123key"));
        let val: serde_json::Value = serde_json::from_str(&reg).expect("valid register JSON");
        assert_eq!(val["type"], "register");
        assert_eq!(val["payload"]["client-key"], "abc123key");

        let frame = ws_encode_client_text_frame(&reg);
        let mut cursor = std::io::Cursor::new(frame);
        let decoded = ws_read_text_frame(&mut cursor)
            .expect("frame decode")
            .expect("text frame");
        assert_eq!(decoded, reg);
    }
}
