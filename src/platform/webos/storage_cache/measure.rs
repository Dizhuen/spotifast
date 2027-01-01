use super::clear::normalize_lexical;
use super::*;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Accurate Disk Usage Calculation (matching upstream `src/storage.rs`)
// ---------------------------------------------------------------------------

/// Measurement state of one storage bucket, mirroring upstream `storage::Size`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StorageSize {
    #[default]
    Checking,
    Bytes(u64),
    Unavailable,
}

impl From<io::Result<u64>> for StorageSize {
    fn from(result: io::Result<u64>) -> Self {
        result.map_or(Self::Unavailable, Self::Bytes)
    }
}

/// Three-slot storage measurement snapshot for LG webOS 3.5:
/// 1. Audio cache (`dirs.audio_cache_dir()`)
/// 2. Image / artwork cache (`paths::image_cache_dir(dirs)`)
/// 3. App data / state / config (`dirs.state` / `dirs.config`, deduplicated and excluding caches)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageSnapshot {
    pub audio_cache: StorageSize,
    pub image_cache: StorageSize,
    pub app_data: StorageSize,
}

impl StorageSnapshot {
    pub const fn checking() -> Self {
        Self {
            audio_cache: StorageSize::Checking,
            image_cache: StorageSize::Checking,
            app_data: StorageSize::Checking,
        }
    }

    pub const fn unavailable() -> Self {
        Self {
            audio_cache: StorageSize::Unavailable,
            image_cache: StorageSize::Unavailable,
            app_data: StorageSize::Unavailable,
        }
    }

    pub const fn as_array(self) -> [StorageSize; 3] {
        [self.audio_cache, self.image_cache, self.app_data]
    }

    /// Total bytes across all three buckets when every bucket has a concrete
    /// byte measurement; `None` if any bucket is `Checking` or `Unavailable`.
    pub fn total_bytes(self) -> Option<u64> {
        match (self.audio_cache, self.image_cache, self.app_data) {
            (StorageSize::Bytes(a), StorageSize::Bytes(i), StorageSize::Bytes(d)) => {
                a.checked_add(i)?.checked_add(d)
            }
            _ => None,
        }
    }
}

/// Upstream `src/storage.rs` 3-bucket measurement parity:
/// `[art_cache_dir, audio_cache_dir, history_file]`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpstreamStorageBuckets {
    pub art_cache: StorageSize,
    pub audio_cache: StorageSize,
    pub play_history: StorageSize,
}

impl UpstreamStorageBuckets {
    pub const fn checking() -> Self {
        Self {
            art_cache: StorageSize::Checking,
            audio_cache: StorageSize::Checking,
            play_history: StorageSize::Checking,
        }
    }

    pub const fn unavailable() -> Self {
        Self {
            art_cache: StorageSize::Unavailable,
            audio_cache: StorageSize::Unavailable,
            play_history: StorageSize::Unavailable,
        }
    }

    pub const fn as_array(self) -> [StorageSize; 3] {
        [self.art_cache, self.audio_cache, self.play_history]
    }

    pub fn total_bytes(self) -> Option<u64> {
        match (self.art_cache, self.audio_cache, self.play_history) {
            (StorageSize::Bytes(art), StorageSize::Bytes(audio), StorageSize::Bytes(hist)) => {
                art.checked_add(audio)?.checked_add(hist)
            }
            _ => None,
        }
    }
}

enum ScanReceiver {
    Snapshot(Receiver<StorageSnapshot>),
    Full(Receiver<(StorageSnapshot, StorageSize)>),
}

struct PendingScan {
    generation: u64,
    rx: ScanReceiver,
}

/// Off-UI-thread storage usage tracker with generation-based invalidation.
///
/// Mirrors upstream `src/storage.rs::Usage`: calling [`invalidate`](Self::invalidate)
/// before or after clearing cache increments a monotonic generation token and
/// discards any in-flight scan result, so a stale pre-clear measurement can
/// never overwrite a post-clear `0 B` reading.
pub struct StorageUsageTracker {
    snapshot: StorageSnapshot,
    play_history: StorageSize,
    generation: u64,
    pending: Option<PendingScan>,
    checked: Option<Instant>,
    refresh_interval: Duration,
}

impl Default for StorageUsageTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl StorageUsageTracker {
    pub fn new() -> Self {
        Self {
            snapshot: StorageSnapshot::checking(),
            play_history: StorageSize::Checking,
            generation: 0,
            pending: None,
            checked: None,
            refresh_interval: DEFAULT_REFRESH_INTERVAL,
        }
    }

    pub fn with_refresh_interval(refresh_interval: Duration) -> Self {
        Self {
            refresh_interval,
            ..Self::new()
        }
    }

    pub fn snapshot(&self) -> StorageSnapshot {
        self.snapshot
    }

    /// Returns upstream-parity 3-bucket sizes `[art_cache, audio_cache, play_history]`.
    pub fn upstream_buckets(&self) -> UpstreamStorageBuckets {
        UpstreamStorageBuckets {
            art_cache: self.snapshot.image_cache,
            audio_cache: self.snapshot.audio_cache,
            play_history: self.play_history,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn is_scanning(&self) -> bool {
        self.pending.is_some()
    }

    /// Marks the current measurement stale, resets all buckets to `Checking`,
    /// and bumps the generation counter so any in-flight scan answer is ignored.
    pub fn invalidate(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.snapshot = StorageSnapshot::checking();
        self.play_history = StorageSize::Checking;
        self.checked = None;
        self.generation
    }

    /// Attaches an external receiver tagged with the current generation.
    /// Useful for custom executors and deterministic invalidation-race tests.
    pub fn attach_pending_scan(&mut self, rx: Receiver<StorageSnapshot>) -> u64 {
        let generation = self.generation;
        self.pending = Some(PendingScan {
            generation,
            rx: ScanReceiver::Snapshot(rx),
        });
        generation
    }

    /// Polls any in-flight background scan without spawning a new thread.
    /// Returns `true` if a fresh, non-stale snapshot was applied.
    pub fn poll(&mut self) -> bool {
        let Some(pending) = self.pending.as_ref() else {
            return false;
        };
        let pending_gen = pending.generation;
        let recv_result = match &pending.rx {
            ScanReceiver::Snapshot(rx) => rx.try_recv().map(|s| (s, self.play_history)),
            ScanReceiver::Full(rx) => rx.try_recv(),
        };
        match recv_result {
            Ok((measured, history)) => {
                self.pending = None;
                if pending_gen == self.generation {
                    self.snapshot = measured;
                    self.play_history = history;
                    self.checked = Some(Instant::now());
                    true
                } else {
                    false
                }
            }
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                if pending_gen == self.generation {
                    self.snapshot = StorageSnapshot::unavailable();
                    self.play_history = StorageSize::Unavailable;
                    self.checked = Some(Instant::now());
                }
                false
            }
            Err(TryRecvError::Empty) => false,
        }
    }

    /// Polls any completed background scan and starts a new off-UI-thread scan
    /// when idle and due for refresh.
    pub fn update(&mut self, dirs: &AppDirs) {
        self.poll();
        let remaining = self.remaining_before_refresh();
        if self.pending.is_none() && remaining.is_zero() {
            self.spawn_scan(dirs.clone(), None);
        }
    }

    /// Same as [`update`](Self::update), additionally waking an `egui::Context`
    /// when the background scan finishes (matching upstream `Usage::update`).
    pub fn update_with_repaint(&mut self, dirs: &AppDirs, ctx: &egui::Context) {
        self.poll();
        let remaining = self.remaining_before_refresh();
        if self.pending.is_none() && remaining.is_zero() {
            self.spawn_scan(dirs.clone(), Some(ctx.clone()));
        }
        ctx.request_repaint_after(if remaining.is_zero() {
            self.refresh_interval
        } else {
            remaining
        });
    }

    /// Synchronously measures all buckets and updates the tracker snapshot.
    pub fn refresh_blocking(&mut self, dirs: &AppDirs) -> StorageSnapshot {
        self.pending = None;
        let measured = measure_storage_snapshot(dirs);
        self.play_history = measure_path(&paths::history_file(dirs), false).into();
        self.snapshot = measured;
        self.checked = Some(Instant::now());
        measured
    }

    fn remaining_before_refresh(&self) -> Duration {
        self.checked
            .map(|checked| self.refresh_interval.saturating_sub(checked.elapsed()))
            .unwrap_or_default()
    }

    fn spawn_scan(&mut self, dirs: AppDirs, ctx: Option<egui::Context>) {
        let (tx, rx) = mpsc::channel();
        let scan_gen = self.generation;
        match std::thread::Builder::new()
            .name("webos-storage-usage".into())
            .spawn(move || {
                let measured = measure_storage_snapshot(&dirs);
                let history = measure_path(&paths::history_file(&dirs), false).into();
                let _ = tx.send((measured, history));
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            }) {
            Ok(_) => {
                self.pending = Some(PendingScan {
                    generation: scan_gen,
                    rx: ScanReceiver::Full(rx),
                });
            }
            Err(error) => {
                log::warn!("could not start webOS storage measurement: {error}");
                self.snapshot = StorageSnapshot::unavailable();
                self.play_history = StorageSize::Unavailable;
                self.checked = Some(Instant::now());
            }
        }
    }
}

/// Measures all three storage buckets synchronously.
pub fn measure_storage_snapshot(dirs: &AppDirs) -> StorageSnapshot {
    let audio_dir = paths::audio_cache_dir(dirs);
    let image_dir = paths::image_cache_dir(dirs);

    let audio_cache = measure_path(&audio_dir, true).into();
    let image_cache = measure_path(&image_dir, true).into();
    let app_data = measure_app_data(dirs).into();

    StorageSnapshot {
        audio_cache,
        image_cache,
        app_data,
    }
}

/// Measures upstream's exact 3 buckets (`[art_cache_dir, audio_cache_dir, history_file]`)
/// synchronously.
pub fn measure_upstream_buckets(dirs: &AppDirs) -> UpstreamStorageBuckets {
    UpstreamStorageBuckets {
        art_cache: measure_path(&paths::image_cache_dir(dirs), false).into(),
        audio_cache: measure_path(&paths::audio_cache_dir(dirs), true).into(),
        play_history: measure_path(&paths::history_file(dirs), false).into(),
    }
}

/// Measures app data (`dirs.state` and `dirs.config`) without double-counting
/// when `config == state` (as on webOS) or when caches are nested inside data.
pub fn measure_app_data(dirs: &AppDirs) -> io::Result<u64> {
    let excluded = [
        dirs.cache.as_path(),
        &paths::audio_cache_dir(dirs),
        &paths::image_cache_dir(dirs),
    ];

    let config_norm = normalize_lexical(&dirs.config);
    let state_norm = normalize_lexical(&dirs.state);

    let roots: Vec<&Path> = if config_norm == state_norm || state_norm.starts_with(&config_norm) {
        vec![dirs.config.as_path()]
    } else if config_norm.starts_with(&state_norm) {
        vec![dirs.state.as_path()]
    } else {
        vec![dirs.config.as_path(), dirs.state.as_path()]
    };

    let mut total = 0_u64;
    #[cfg(unix)]
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
    for root in roots {
        let size = measure_path_excluding_inner(
            root,
            true,
            &excluded,
            #[cfg(unix)]
            &mut seen_inodes,
        )?;
        total = total
            .checked_add(size)
            .ok_or_else(|| io::Error::other("storage size overflow"))?;
    }
    Ok(total)
}

/// Sums regular file lengths at `path`, without following symlinks or counting
/// directory metadata. Missing paths return `Ok(0)`; unreadable entries return
/// `Err` so a partial sum is never presented as a total.
pub fn measure_path(path: &Path, recursive: bool) -> io::Result<u64> {
    measure_path_excluding(path, recursive, &[])
}

/// Like [`measure_path`], skipping any directory or file whose normalized path
/// matches or lies under any entry in `excluded`, and deduplicating Unix
/// hardlinks (`(dev, ino)` when `nlink() > 1`).
pub fn measure_path_excluding(path: &Path, recursive: bool, excluded: &[&Path]) -> io::Result<u64> {
    #[cfg(unix)]
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
    measure_path_excluding_inner(
        path,
        recursive,
        excluded,
        #[cfg(unix)]
        &mut seen_inodes,
    )
}

fn measure_path_excluding_inner(
    path: &Path,
    recursive: bool,
    excluded: &[&Path],
    #[cfg(unix)] seen_inodes: &mut HashSet<(u64, u64)>,
) -> io::Result<u64> {
    let excluded_norm: Vec<PathBuf> = excluded.iter().map(|p| normalize_lexical(p)).collect();
    let mut total = 0_u64;
    let mut stack = vec![path.to_path_buf()];

    while let Some(current) = stack.pop() {
        let current_norm = normalize_lexical(&current);
        if excluded_norm
            .iter()
            .any(|ex| current_norm == *ex || current_norm.starts_with(ex))
        {
            continue;
        }

        let metadata = match std::fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if metadata.is_symlink() {
            continue;
        }
        if metadata.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if metadata.nlink() > 1 && !seen_inodes.insert((metadata.dev(), metadata.ino())) {
                    continue;
                }
            }
            total = total
                .checked_add(metadata.len())
                .ok_or_else(|| io::Error::other("storage size overflow"))?;
        } else if metadata.is_dir() {
            for entry in std::fs::read_dir(&current)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_symlink() {
                    continue;
                }
                if kind.is_file() || (recursive && kind.is_dir()) {
                    stack.push(entry.path());
                }
            }
        }
    }
    Ok(total)
}

/// Decimal byte formatter matching upstream `src/storage.rs::format_bytes`.
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let units = ["kB", "MB", "GB", "TB", "PB", "EB"];
    let mut value = bytes as f64 / 1_000.0;
    let mut unit = 0;
    while value >= 999.95 && unit + 1 < units.len() {
        value /= 1_000.0;
        unit += 1;
    }
    format!("{value:.1} {}", units[unit])
}

/// Formats a [`StorageSize`] for the Settings UI.
pub fn format_storage_size(size: StorageSize) -> String {
    match size {
        StorageSize::Checking => "Checking…".to_string(),
        StorageSize::Bytes(bytes) => format_bytes(bytes),
        StorageSize::Unavailable => "Unavailable".to_string(),
    }
}
