//! Live Spotify Web API + librespot playback bridge for LG webOS 3.5.

mod catalog_sync;
mod commands;
mod commands_catalog;
mod commands_playback;
mod covers;
mod crossfade_orch;
mod lyrics_providers;
mod parsers;
mod persistence;
mod queue_sync;
mod session_sync;
#[cfg(test)]
mod tests;
mod transport;
mod types;
mod worker;

use egui::ColorImage;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::platform::webos::log_server;
use crate::platform::webos::paths as webos_paths;

pub use persistence::{
    PersistedNowPlaying, PersistedPlaybackSession, PlaybackSettings, SleepSettings,
    clear_persisted_playback_session, load_persisted_eq, load_persisted_playback_session,
    load_persisted_playback_settings, load_persisted_sleep, save_persisted_eq,
    save_persisted_playback_session, save_persisted_playback_settings, save_persisted_sleep,
};
pub use queue_sync::shuffle_tracks_vec;
pub use transport::AuthTokenFetcher;
pub use types::*;

pub(super) const SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1";
pub(super) const RATE_LIMIT_RETRIES: u32 = 3;
pub(super) const MAX_RETRY_AFTER: Duration = Duration::from_secs(30);
pub(super) const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(120);
pub(super) const LIKED_CACHE_FRESH_SECS: i64 = 15 * 60;
pub(super) const LIKED_CHECKPOINT_STRIDE: usize = 500;
pub(super) const LIKED_PAGE_PACING: Duration = Duration::from_millis(1400);
pub(super) const CONNECT_MAX_URIS: usize = 100;
pub(super) const MAX_PLAYLIST_TRACKS_PAGINATED: usize = 200;
pub(super) const COVER_MAX_SIDE: u32 = 128;
pub(super) const COVER_HQ_MAX_SIDE: u32 = 640;

pub fn webos_turn_screen(on: bool) {
    let attempts = if on {
        vec![("luna://com.webos.service.tvpower/power/turnOnScreen", "{}")]
    } else {
        vec![
            ("luna://com.webos.service.tvpower/power/turnOffScreen", "{}"),
            (
                "luna://com.webos.settingsservice/setSystemSettings",
                r#"{"category":"picture","settings":{"energySaving":"screen_off"}}"#,
            ),
        ]
    };
    crate::platform::webos::luna::LunaClient::global().call_first_succeeding_async(
        "webos-luna-screen",
        "SLEEP",
        attempts,
    );
}

/// Best-effort LG webOS 3.5 TV power-off via unified Luna client when the sleep timer expires.
pub fn webos_power_off_tv() {
    let attempts = vec![
        (
            "luna://com.webos.service.tvpower/power/powerOff",
            r#"{"reason":"sleepTimer"}"#,
        ),
        (
            "luna://com.webos.service.power2/shutdown",
            r#"{"reason":"sleepTimer"}"#,
        ),
        (
            "luna://com.webos.service.systemservice/power/powerOff",
            r#"{"reason":"sleepTimer"}"#,
        ),
        ("luna://com.webos.service.tvpower/power/turnOffScreen", "{}"),
        (
            "luna://com.webos.settingsservice/setSystemSettings",
            r#"{"category":"picture","settings":{"energySaving":"screen_off"}}"#,
        ),
    ];
    crate::platform::webos::luna::LunaClient::global().call_first_succeeding_async(
        "webos-luna-poweroff",
        "SLEEP",
        attempts,
    );
}

// Normalizes Spotify image/mosaic URIs into fetchable HTTPS CDN URLs.

pub struct WebOsLiveBridge {
    snapshot: Arc<Mutex<LiveCatalogSnapshot>>,
    cmd_tx: mpsc::Sender<LiveCommand>,
    cover_tx: Option<mpsc::Sender<(String, bool)>>,
    decoded_covers: Arc<Mutex<Vec<DecodedCoverEntry>>>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    cover_worker: Option<JoinHandle<()>>,
    _runtime: Option<Arc<tokio::runtime::Runtime>>,
}

impl WebOsLiveBridge {
    #[must_use]
    pub fn start(
        http: reqwest::Client,
        cache_dir: PathBuf,
        auth: AuthTokenFetcher,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Self {
        let snapshot = Arc::new(Mutex::new(LiveCatalogSnapshot::default()));
        let (cmd_tx, cmd_rx) = mpsc::channel::<LiveCommand>();
        let (cover_tx, cover_rx) = mpsc::channel::<(String, bool)>();
        let decoded_covers = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let cover_fail_counts = Arc::new(Mutex::new(HashMap::<String, u8>::new()));

        // Share a single 2-thread Tokio runtime across both the live worker and cover loader.
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
        {
            Ok(rt) => Some(Arc::new(rt)),
            Err(e) => {
                log_server::push_log(
                    "ERROR",
                    &format!("[LIVE] Failed to create shared tokio runtime: {e}"),
                );
                None
            }
        };

        let (worker, cover_worker) = if let Some(ref rt) = runtime {
            let snap_worker = Arc::clone(&snapshot);
            let shutdown_worker = Arc::clone(&shutdown);
            let http_worker = http.clone();
            let cache_worker = cache_dir.clone();
            let on_change_worker = on_change.clone();
            let rt_worker = Arc::clone(rt);
            let fail_counts_worker = Arc::clone(&cover_fail_counts);
            let worker = thread::Builder::new()
                .name("webos-live-bridge".to_string())
                .spawn(move || {
                    worker::run_live_worker(
                        rt_worker,
                        http_worker,
                        cache_worker,
                        auth,
                        snap_worker,
                        on_change_worker,
                        cmd_rx,
                        shutdown_worker,
                        fail_counts_worker,
                    );
                })
                .ok();

            let decoded_ref = Arc::clone(&decoded_covers);
            let shutdown_cover = Arc::clone(&shutdown);
            let rt_cover = Arc::clone(rt);
            let cover_worker = thread::Builder::new()
                .name("webos-cover-loader".to_string())
                .spawn(move || {
                    let dirs = webos_paths::discover();
                    let _ = webos_paths::migrate_legacy_covers_cache(&dirs);
                    let art_dir = webos_paths::image_cache_dir_from_cache_root(&cache_dir);
                    covers::run_cover_worker(
                        rt_cover,
                        http,
                        art_dir,
                        cover_rx,
                        decoded_ref,
                        on_change,
                        shutdown_cover,
                        cover_fail_counts,
                    );
                })
                .ok();

            (worker, cover_worker)
        } else {
            (None, None)
        };

        Self {
            snapshot,
            cmd_tx,
            cover_tx: Some(cover_tx),
            decoded_covers,
            shutdown,
            worker,
            cover_worker,
            _runtime: runtime,
        }
    }

    /// Lock-free monotonically increasing snapshot version so the UI loop only
    /// locks and clones `LiveCatalogSnapshot` when data actually changed.
    #[must_use]
    pub fn version(&self) -> u64 {
        SNAPSHOT_VERSION.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn snapshot(&self) -> LiveCatalogSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    #[must_use]
    pub fn command_sender(&self) -> mpsc::Sender<LiveCommand> {
        self.cmd_tx.clone()
    }

    pub fn send(&self, cmd: LiveCommand) {
        match cmd {
            LiveCommand::RequestCover(url) => {
                if let Some(ref tx) = self.cover_tx {
                    let _ = tx.send((url, false));
                }
            }
            LiveCommand::RequestCoverHighRes(url) => {
                if let Some(ref tx) = self.cover_tx {
                    let _ = tx.send((url, true));
                }
            }
            other => {
                let _ = self.cmd_tx.send(other);
            }
        }
    }

    /// Drains decoded album covers along with their pre-extracted gradient palette colors.
    #[must_use]
    pub fn take_decoded_covers_with_colors(&self) -> Vec<DecodedCoverEntry> {
        let mut g = self
            .decoded_covers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    }

    /// Drains decoded album covers without gradient colors (backward-compatible helper).
    #[must_use]
    pub fn take_decoded_covers(&self) -> Vec<(String, ColorImage)> {
        self.take_decoded_covers_with_colors()
            .into_iter()
            .map(|(url, img, _)| (url, img))
            .collect()
    }

    pub fn drain_decoded_covers(&self) -> Vec<(String, ColorImage)> {
        self.take_decoded_covers()
    }
}

impl Drop for WebOsLiveBridge {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.send(LiveCommand::ClearSession);
        // Drop cover_tx so `run_cover_worker`'s blocking `cover_rx.recv()` exits immediately.
        let _ = self.cover_tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.cover_worker.take() {
            let _ = handle.join();
        }
    }
}

static SNAPSHOT_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(super) fn update_snapshot(
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    on_change: &Option<Arc<dyn Fn() + Send + Sync>>,
    mutate: impl FnOnce(&mut LiveCatalogSnapshot),
) {
    {
        let mut guard = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        mutate(&mut guard);
        SNAPSHOT_VERSION.fetch_add(1, Ordering::AcqRel);
    }
    if let Some(cb) = on_change {
        cb();
    }
}

const MAX_COVER_FAIL_COUNTS: usize = 512;
const MAX_TRACKLIST_CACHE_ENTRIES: usize = 16;

pub(crate) const TRACK_LOADING_PLACEHOLDER: &str = "Загрузка трека…";
pub(super) const QUEUE_PLAYBACK_HOLD: Duration = Duration::from_secs(5);
pub(super) const MAX_RESOLVED_TRACK_CACHE: usize = 2000;
pub(super) const MAX_BATCH_METADATA_FETCH: usize = 32;
pub(super) const MAX_PERSISTED_QUEUE_TRACKS: usize = 500;
pub(super) const SESSION_AUTOSAVE_INTERVAL: Duration = Duration::from_secs(10);

pub type DecodedCoverEntry = (String, ColorImage, [[u8; 3]; 2]);
