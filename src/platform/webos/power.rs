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
}
