//! Unified LG webOS 3.5 Luna Service 2 (LS2) client.
//!
//! Dynamically loads `libluna-service2.so.3` (or `libluna-service2.so`) via
//! `dlopen`/`dlsym` once per process and provides a bounded `<= 2` concurrent
//! `luna-send` fallback for fire-and-forget system commands when LS2 symbols are
//! unavailable or return an error.
//!
//! **ABI invariant:** Never calls `LSErrorInit` or `LSErrorFree` (not present
//! in all webOS 3.5 `libluna-service2.so.3` builds); passes a zero-initialized
//! stack buffer for `LSError`.

use std::ffi::{CStr, CString, c_char, c_void};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;

use crate::platform::webos::log_server;

const LS2_CANDIDATES: [&CStr; 2] = [c"libluna-service2.so.3", c"libluna-service2.so"];
const APP_ID: &CStr = c"rocks.spotifast.app";
const MAX_CONCURRENT_LUNA_SEND: usize = 2;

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

struct Ls2Inner {
    lib: *mut c_void,
    sh: *mut c_void,
    unregister: LSUnregisterFn,
    call_one_reply: LSCallOneReplyFn,
}

// SAFETY: `Ls2Inner` owns the opaque `LSHandle` and `dlopen` handle exclusively
// and is only accessed while holding the outer `Mutex<Ls2Inner>`, so transferring
// ownership across threads is sound.
unsafe impl Send for Ls2Inner {}

impl Drop for Ls2Inner {
    fn drop(&mut self) {
        // SAFETY: `self.sh` and `self.lib` were obtained from `LSRegister`/`dlopen`
        // and `Drop` has exclusive `&mut self` access (also serialized by `Mutex`).
        unsafe {
            if !self.sh.is_null() {
                let mut err = [0u8; 256];
                let _ = (self.unregister)(self.sh, err.as_mut_ptr().cast());
            }
            if !self.lib.is_null() {
                libc::dlclose(self.lib);
            }
        }
    }
}

/// Process-wide LG webOS Luna Service 2 client.
pub struct LunaClient {
    ls2: Option<Mutex<Ls2Inner>>,
    in_flight_cli: AtomicUsize,
}

impl LunaClient {
    /// Returns the process-wide singleton [`LunaClient`].
    pub fn global() -> &'static Self {
        static CLIENT: OnceLock<LunaClient> = OnceLock::new();
        CLIENT.get_or_init(Self::open)
    }

    fn open() -> Self {
        Self {
            ls2: Self::try_open_ls2().map(Mutex::new),
            in_flight_cli: AtomicUsize::new(0),
        }
    }

    fn try_open_ls2() -> Option<Ls2Inner> {
        // SAFETY: `dlopen`/`dlsym`/`LSRegister`/`dlclose` are called with valid
        // NUL-terminated C strings and properly aligned stack buffers; symbol
        // pointers are checked for null before transmuting to their C ABI signatures.
        unsafe {
            let mut lib = std::ptr::null_mut();
            for candidate in LS2_CANDIDATES {
                lib = libc::dlopen(candidate.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                if !lib.is_null() {
                    break;
                }
            }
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
            let register: LSRegisterFn = std::mem::transmute(register_sym);
            let unregister: LSUnregisterFn = std::mem::transmute(unregister_sym);
            let call_one_reply: LSCallOneReplyFn = std::mem::transmute(call_sym);

            let mut sh: *mut c_void = std::ptr::null_mut();
            let mut err = [0u8; 256];
            if !register(APP_ID.as_ptr(), &mut sh, err.as_mut_ptr().cast()) || sh.is_null() {
                libc::dlclose(lib);
                return None;
            }
            Some(Ls2Inner {
                lib,
                sh,
                unregister,
                call_one_reply,
            })
        }
    }

    /// Returns `true` if `libluna-service2` was loaded and registered successfully.
    pub fn is_ls2_available(&self) -> bool {
        self.ls2.is_some()
    }

    /// Sends a one-shot LS2 request directly via `LSCallOneReply`.
    /// Returns `false` if LS2 is unavailable or the call failed.
    pub fn call_ls2_cstr(&self, uri: &CStr, payload: &CStr) -> bool {
        let Some(ls2_mutex) = &self.ls2 else {
            return false;
        };
        let ls2 = ls2_mutex.lock().unwrap_or_else(PoisonError::into_inner);
        let mut token: u64 = 0;
        let mut err = [0u8; 256];
        // SAFETY: `ls2.sh` is a live `LSHandle` protected by `ls2_mutex` against
        // concurrent LS2 calls; `uri` and `payload` are valid NUL-terminated C strings
        // and `err` is a zeroed 256-byte `LSError` buffer.
        unsafe {
            (ls2.call_one_reply)(
                ls2.sh,
                uri.as_ptr(),
                payload.as_ptr(),
                None,
                std::ptr::null_mut(),
                &mut token,
                err.as_mut_ptr().cast(),
            )
        }
    }

    /// Requests LG webOS audio focus via `luna://com.webos.service.audiofocus/acquire`.
    /// Safely returns `false` (no-op) when LS2 is unavailable on non-webOS hosts.
    pub fn audio_focus_acquire(&self) -> bool {
        self.call_ls2_cstr(
            c"luna://com.webos.service.audiofocus/acquire",
            c"{\"appId\":\"rocks.spotifast.app\",\"category\":\"media\"}",
        )
    }

    /// Releases LG webOS audio focus via `luna://com.webos.service.audiofocus/release`.
    pub fn audio_focus_release(&self) -> bool {
        self.call_ls2_cstr(
            c"luna://com.webos.service.audiofocus/release",
            c"{\"appId\":\"rocks.spotifast.app\"}",
        )
    }

    /// Notifies `com.webos.service.audiofocus` that the app moved to background.
    pub fn audio_focus_background(&self) -> bool {
        self.call_ls2_cstr(
            c"luna://com.webos.service.audiofocus/pause",
            c"{\"appId\":\"rocks.spotifast.app\",\"reason\":\"background\"}",
        )
    }

    /// Notifies `com.webos.service.audiofocus` that the app returned to foreground.
    pub fn audio_focus_foreground(&self) -> bool {
        self.call_ls2_cstr(
            c"luna://com.webos.service.audiofocus/resume",
            c"{\"appId\":\"rocks.spotifast.app\",\"reason\":\"foreground\"}",
        )
    }

    /// Sends a one-shot LS2 request from Rust `&str` arguments.
    pub fn call_ls2(&self, uri: &str, payload: &str) -> bool {
        let (Ok(c_uri), Ok(c_payload)) = (CString::new(uri), CString::new(payload)) else {
            return false;
        };
        self.call_ls2_cstr(&c_uri, &c_payload)
    }

    /// Attempts a synchronous `luna-send -n 1` fallback, bounded to at most
    /// `MAX_CONCURRENT_LUNA_SEND` (2) simultaneous child processes.
    pub fn call_luna_send_bounded(&self, uri: &str, payload: &str) -> Result<String, String> {
        let prev = self.in_flight_cli.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_CONCURRENT_LUNA_SEND {
            self.in_flight_cli.fetch_sub(1, Ordering::AcqRel);
            return Err("luna-send concurrency limit reached".to_string());
        }
        struct Guard<'a>(&'a AtomicUsize);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _guard = Guard(&self.in_flight_cli);
        match Command::new("luna-send")
            .args(["-n", "1", uri, payload])
            .output()
        {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if out.status.success() && stdout.contains(r#""returnValue":true"#) {
                    Ok(stdout)
                } else {
                    Err(stdout)
                }
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// Runs a sequence of `(uri, payload)` commands on a detached worker thread,
    /// stopping at the first command that succeeds (via LS2 or bounded `luna-send`).
    pub fn call_first_succeeding_async(
        &'static self,
        thread_name: &'static str,
        tag: &'static str,
        attempts: Vec<(&'static str, &'static str)>,
    ) {
        let _ = thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                for (uri, payload) in attempts {
                    if self.call_ls2(uri, payload) {
                        log_server::push_log("INFO", &format!("[{tag}] LS2 {uri} -> ok=true"));
                        return;
                    }
                    match self.call_luna_send_bounded(uri, payload) {
                        Ok(resp) => {
                            log_server::push_log(
                                "INFO",
                                &format!("[{tag}] {uri} -> ok=true resp={resp}"),
                            );
                            return;
                        }
                        Err(err) => {
                            log_server::push_log(
                                "INFO",
                                &format!("[{tag}] {uri} -> ok=false resp={err}"),
                            );
                        }
                    }
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luna_client_gracefully_handles_missing_ls2_on_host() {
        let client = LunaClient::global();
        let _ = client.is_ls2_available();
        let ok = client.call_ls2(
            "luna://com.webos.service.tvpower/power/setScreenSaverState",
            r#"{"clientName":"rocks.spotifast.app","disable":false}"#,
        );
        if !client.is_ls2_available() {
            assert!(!ok);
        }
    }
}
