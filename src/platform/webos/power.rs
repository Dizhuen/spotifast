//! LG webOS 3.5 power management, screensaver inhibition, and memchute low-memory handling.
//!
//! Delegates all Luna Service 2 calls to the unified [`crate::platform::webos::luna::LunaClient`].

use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::platform::webos::luna::LunaClient;

/// Callback invoked when webOS `memchute` or `SDL_APP_LOWMEMORY` signals memory pressure.
pub type LowMemoryCallback = Arc<dyn Fn() + Send + Sync>;

/// webOS power/screensaver and memory-pressure manager.
pub struct WebOsPower {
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
        let _ = LunaClient::global();
        Self {
            keep_awake: AtomicBool::new(false),
            low_memory_notified: AtomicBool::new(false),
            low_memory_cb: Mutex::new(None),
        }
    }

    pub fn is_ls2_available(&self) -> bool {
        LunaClient::global().is_ls2_available()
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
        let payload = if active {
            c"{\"clientName\":\"rocks.spotifast.app\",\"disable\":true}"
        } else {
            c"{\"clientName\":\"rocks.spotifast.app\",\"disable\":false}"
        };
        let _ = LunaClient::global().call_ls2_cstr(
            c"luna://com.webos.service.tvpower/power/setScreenSaverState",
            payload,
        );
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
