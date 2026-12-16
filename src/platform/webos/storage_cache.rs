//! Audio cache quota management, background storage usage tracking, safe cache
//! clearing, and Settings UI path inspection for LG webOS 3.5.
//!
//! Mirrors upstream `src/storage.rs`, `src/paths.rs`, `src/settings.rs`,
//! `src/player.rs`, and the Storage section of `src/ui/settings.rs`, adapted
//! for constrained TV RAM-backed `/tmp` tmpfs and flash `$HOME/data`.

use std::collections::HashSet;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant, SystemTime};

use librespot_core::cache::Cache;
use librespot_core::file_id::FileId;

use crate::paths::AppDirs;
use crate::platform::webos::paths;

/// Minimum allowed audio cache quota in MiB (mirrors upstream `settings.audio_cache_mb.max(64)`).
pub const MIN_AUDIO_CACHE_MB: u64 = 64;
/// Safe default audio cache quota for LG webOS 3.5 RAM-backed tmpfs (128 MiB).
pub const WEBOS_DEFAULT_AUDIO_CACHE_MB: u64 = 128;
/// Hard ceiling for audio cache on LG webOS 3.5 TVs (512 MiB).
pub const WEBOS_MAX_AUDIO_CACHE_MB: u64 = 512;
/// Binary megabyte multiplier matching upstream `src/app.rs` (`* 1024 * 1024`).
pub const BYTES_PER_MIB: u64 = 1024 * 1024;
/// Default interval between background storage scans, matching upstream `REFRESH_AFTER`.
pub const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Default emergency eviction target ratio (50% of configured quota) when `ENOSPC` occurs.
pub const DEFAULT_EMERGENCY_TARGET_RATIO: f32 = 0.5;

/// Configurable disk quota policy for the webOS audio cache.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CacheQuotaPolicy {
    /// Whether on-disk audio caching is enabled (mirrors `Settings::audio_cache`).
    pub enabled: bool,
    /// Hard maximum cache size in bytes.
    pub quota_bytes: u64,
    /// Target fraction of `quota_bytes` to evict down to on `ENOSPC` (0.0..=1.0).
    pub emergency_target_ratio: f32,
}

impl Default for CacheQuotaPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            quota_bytes: WEBOS_DEFAULT_AUDIO_CACHE_MB * BYTES_PER_MIB,
            emergency_target_ratio: DEFAULT_EMERGENCY_TARGET_RATIO,
        }
    }
}

impl CacheQuotaPolicy {
    /// Builds a TV-safe quota policy from upstream-compatible settings values,
    /// clamping `audio_cache_mb` to `[MIN_AUDIO_CACHE_MB, WEBOS_MAX_AUDIO_CACHE_MB]`.
    pub fn from_settings(enabled: bool, audio_cache_mb: u64) -> Self {
        let clamped_mb = audio_cache_mb.clamp(MIN_AUDIO_CACHE_MB, WEBOS_MAX_AUDIO_CACHE_MB);
        Self {
            enabled,
            quota_bytes: clamped_mb.saturating_mul(BYTES_PER_MIB),
            emergency_target_ratio: DEFAULT_EMERGENCY_TARGET_RATIO,
        }
    }

    /// Builds an enabled policy from a MiB value clamped to webOS TV bounds.
    pub fn with_mb(audio_cache_mb: u64) -> Self {
        Self::from_settings(true, audio_cache_mb)
    }

    /// Builds an enabled policy with an exact byte ceiling (useful for custom
    /// quotas and deterministic tests).
    pub fn with_exact_bytes(quota_bytes: u64) -> Self {
        Self {
            enabled: true,
            quota_bytes,
            emergency_target_ratio: DEFAULT_EMERGENCY_TARGET_RATIO,
        }
    }

    /// Builds a disabled audio cache policy.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            quota_bytes: 0,
            emergency_target_ratio: DEFAULT_EMERGENCY_TARGET_RATIO,
        }
    }

    /// Effective quota in whole MiB.
    pub fn quota_mb(&self) -> u64 {
        self.quota_bytes / BYTES_PER_MIB
    }

    /// Target byte budget during emergency `ENOSPC` eviction.
    pub fn emergency_target_bytes(&self) -> u64 {
        let ratio = f64::from(self.emergency_target_ratio.clamp(0.0, 1.0));
        ((self.quota_bytes as f64) * ratio) as u64
    }
}

/// Summary of an LRU quota enforcement or emergency eviction pass.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EvictionReport {
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub bytes_evicted: u64,
    pub files_evicted: usize,
    pub files_protected_skipped: usize,
    /// Non-`FileId` files left untouched when a live librespot `Cache` is active.
    pub files_unrecognized_skipped: usize,
    pub empty_dirs_pruned: usize,
    pub emergency: bool,
    pub quota_satisfied: bool,
    pub evicted_paths: Vec<PathBuf>,
}

/// Manages the webOS audio cache directory, librespot cache handle creation,
/// deterministic LRU quota enforcement, and atomic cache clearing.
#[derive(Clone, Debug)]
pub struct AudioCacheManager {
    dirs: AppDirs,
    policy: CacheQuotaPolicy,
    clearing_audio_cache: Arc<AtomicBool>,
    clearing_image_cache: Arc<AtomicBool>,
}

impl AudioCacheManager {
    pub fn new(dirs: AppDirs, policy: CacheQuotaPolicy) -> Self {
        Self {
            dirs,
            policy,
            clearing_audio_cache: Arc::new(AtomicBool::new(false)),
            clearing_image_cache: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn dirs(&self) -> &AppDirs {
        &self.dirs
    }

    pub fn policy(&self) -> CacheQuotaPolicy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: CacheQuotaPolicy) {
        self.policy = policy;
    }

    pub fn audio_cache_dir(&self) -> PathBuf {
        paths::audio_cache_dir(&self.dirs)
    }

    pub fn is_clearing_audio(&self) -> bool {
        self.clearing_audio_cache.load(Ordering::Acquire)
    }

    pub fn clearing_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.clearing_audio_cache)
    }

    pub fn is_clearing_image(&self) -> bool {
        self.clearing_image_cache.load(Ordering::Acquire)
    }

    pub fn clearing_image_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.clearing_image_cache)
    }

    /// Creates a `librespot_core::cache::Cache` matching upstream `src/player.rs:78-87`
    /// and `src/app.rs:16252-16253`:
    /// - Always passes `Some(volume_dir)` and `.with_memory_credentials()` so
    ///   volume persistence keeps working even when audio caching is disabled.
    /// - Only passes `audio_cache_dir` and `audio_cache_limit` when
    ///   `self.policy.enabled` is `true`.
    /// - Preserves the underlying `io::ErrorKind` on failure and retries once
    ///   after emergency eviction if `ENOSPC` / `StorageFull` is encountered.
    pub fn make_librespot_cache(&self) -> io::Result<Option<Cache>> {
        let volume_dir = self.dirs.volume_dir();
        let audio_dir = self.policy.enabled.then(|| self.audio_cache_dir());
        let audio_limit = self.policy.enabled.then_some(self.policy.quota_bytes);

        let open = || {
            Cache::new(
                None::<&Path>,
                Some(volume_dir.as_path()),
                audio_dir.as_deref(),
                audio_limit,
            )
            .map(Cache::with_memory_credentials)
            .map_err(librespot_error_to_io)
        };

        match open() {
            Ok(cache) => Ok(Some(cache)),
            Err(first_err) if self.policy.enabled && is_enospc(&first_err) => {
                let _ = self.emergency_evict(None, &HashSet::new());
                open().map(Some)
            }
            Err(first_err) => Err(first_err),
        }
    }

    /// Enforces `policy.quota_bytes` with deterministic oldest-first LRU eviction.
    ///
    /// When `cache` is `Some`, recognized librespot entries are deleted via
    /// `cache.remove_file(file_id)` to keep live size accounting coherent,
    /// non-`FileId` files (such as in-flight `.tmp` downloads) are left
    /// untouched, and empty bucket directories are NOT pruned.
    pub fn enforce_quota(&self, cache: Option<&Cache>) -> io::Result<EvictionReport> {
        self.enforce_quota_with_protected(cache, &HashSet::new())
    }

    /// Enforces `policy.quota_bytes` while guaranteeing that no path in
    /// `protected_files` (e.g. currently streaming track) is evicted.
    pub fn enforce_quota_with_protected(
        &self,
        cache: Option<&Cache>,
        protected_files: &HashSet<PathBuf>,
    ) -> io::Result<EvictionReport> {
        self.enforce_limit_internal(self.policy.quota_bytes, cache, protected_files, false)
    }

    /// Emergency eviction invoked on `ENOSPC`, trimming down to
    /// `policy.emergency_target_bytes()` while preserving `protected_files`
    /// and keeping live `cache` accounting coherent when `cache` is `Some`.
    pub fn emergency_evict(
        &self,
        cache: Option<&Cache>,
        protected_files: &HashSet<PathBuf>,
    ) -> io::Result<EvictionReport> {
        self.enforce_limit_internal(
            self.policy.emergency_target_bytes(),
            cache,
            protected_files,
            true,
        )
    }

    /// Inspects a write error; if it represents `ENOSPC` / `StorageFull`, runs
    /// emergency eviction and returns `Some(report_result)`.
    pub fn handle_write_error(
        &self,
        error: &io::Error,
        cache: Option<&Cache>,
        protected_files: &HashSet<PathBuf>,
    ) -> Option<io::Result<EvictionReport>> {
        if is_enospc(error) {
            Some(self.emergency_evict(cache, protected_files))
        } else {
            None
        }
    }

    /// Writes a file inside `audio_cache_dir` safely (refusing path traversal
    /// and checking every intermediate directory and target component for
    /// symlinks so a symlinked bucket can never escape `audio_cache_dir`),
    /// automatically triggering emergency eviction + one retry on `ENOSPC`.
    pub fn write_cache_file_with_enospc_recovery(
        &self,
        relative_path: &Path,
        data: &[u8],
        cache: Option<&Cache>,
        protected_files: &HashSet<PathBuf>,
    ) -> io::Result<Option<EvictionReport>> {
        if relative_path.as_os_str().is_empty()
            || relative_path.is_absolute()
            || relative_path.components().any(|c| {
                matches!(
                    c,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cache file path must be a non-empty relative path inside audio cache root",
            ));
        }

        let root = self.audio_cache_dir();
        reject_symlinks_in_hierarchy(&self.dirs.cache, &root, relative_path)?;

        // Pre-write quota enforcement: if adding `data` would exceed `quota_bytes`,
        // evict oldest entries first so the cache stays within budget.
        let mut pre_eviction = None;
        if self.policy.enabled {
            let current_bytes = measure_path(&root, true)?;
            let incoming_bytes = u64::try_from(data.len()).unwrap_or(u64::MAX);
            if current_bytes.saturating_add(incoming_bytes) > self.policy.quota_bytes {
                let target_bytes = self.policy.quota_bytes.saturating_sub(incoming_bytes);
                let report =
                    self.enforce_limit_internal(target_bytes, cache, protected_files, false)?;
                if report.files_evicted > 0 {
                    pre_eviction = Some(report);
                }
            }
        }

        let target = root.join(relative_path);
        let write_once = || -> io::Result<()> {
            use std::io::Write;
            static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Re-verify after directory creation to guard against symlink races.
            reject_symlinks_in_hierarchy(&self.dirs.cache, &root, relative_path)?;

            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let stem = target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("cache");
            let tmp_name = format!(".{stem}.{}.{seq}.tmp", std::process::id());
            let tmp_path = match target.parent() {
                Some(parent) => parent.join(tmp_name),
                None => root.join(tmp_name),
            };

            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.custom_flags(libc::O_NOFOLLOW);
            }

            let write_res = (|| -> io::Result<()> {
                let mut file = opts.open(&tmp_path)?;
                file.write_all(data)?;
                file.sync_all()?;
                Ok(())
            })();
            if let Err(err) = write_res {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err);
            }

            // Re-check target immediately before atomic rename.
            if let Ok(meta) = std::fs::symlink_metadata(&target)
                && meta.is_symlink()
            {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing to traverse or write through symlink: {}",
                        target.display()
                    ),
                ));
            }

            if let Err(err) = std::fs::rename(&tmp_path, &target) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err);
            }
            Ok(())
        };

        match write_once() {
            Ok(()) => Ok(pre_eviction),
            Err(err) if is_enospc(&err) => {
                let report = self.emergency_evict(cache, protected_files)?;
                write_once()?;
                Ok(Some(report))
            }
            Err(err) => Err(err),
        }
    }

    /// Safely clears the audio cache directory using this manager's atomic guard.
    pub fn clear_audio_cache(
        &self,
        cache: Option<&Cache>,
        protected_files: &HashSet<PathBuf>,
        tracker: Option<&mut StorageUsageTracker>,
    ) -> Result<ClearReport, ClearCacheError> {
        self.clear_audio_cache_checked(cache, protected_files, false, tracker)
    }

    /// Safely clears the audio cache directory, refusing with
    /// [`ClearCacheError::Reconnecting`] when `is_reconnecting` is `true`.
    pub fn clear_audio_cache_checked(
        &self,
        cache: Option<&Cache>,
        protected_files: &HashSet<PathBuf>,
        is_reconnecting: bool,
        tracker: Option<&mut StorageUsageTracker>,
    ) -> Result<ClearReport, ClearCacheError> {
        clear_audio_cache(
            &self.dirs,
            cache,
            protected_files,
            &self.clearing_audio_cache,
            is_reconnecting,
            tracker,
        )
    }

    /// Safely clears the artwork / image cache directory using this manager's atomic guard.
    pub fn clear_image_cache(
        &self,
        tracker: Option<&mut StorageUsageTracker>,
    ) -> Result<ClearReport, ClearCacheError> {
        clear_image_cache(&self.dirs, &self.clearing_image_cache, tracker)
    }

    /// Safely clears both audio and image caches.
    pub fn clear_all_caches(
        &self,
        cache: Option<&Cache>,
        protected_files: &HashSet<PathBuf>,
        tracker: Option<&mut StorageUsageTracker>,
    ) -> Result<AllCachesClearReport, ClearCacheError> {
        self.clear_all_caches_checked(cache, protected_files, false, tracker)
    }

    /// Safely clears both audio and image caches, respecting `is_reconnecting`.
    pub fn clear_all_caches_checked(
        &self,
        cache: Option<&Cache>,
        protected_files: &HashSet<PathBuf>,
        is_reconnecting: bool,
        tracker: Option<&mut StorageUsageTracker>,
    ) -> Result<AllCachesClearReport, ClearCacheError> {
        clear_all_caches(
            &self.dirs,
            cache,
            protected_files,
            &self.clearing_audio_cache,
            &self.clearing_image_cache,
            is_reconnecting,
            tracker,
        )
    }

    fn enforce_limit_internal(
        &self,
        target_bytes: u64,
        cache: Option<&Cache>,
        protected_files: &HashSet<PathBuf>,
        emergency: bool,
    ) -> io::Result<EvictionReport> {
        let root = self.audio_cache_dir();
        let root_meta = match std::fs::symlink_metadata(&root) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(EvictionReport {
                    emergency,
                    quota_satisfied: true,
                    ..EvictionReport::default()
                });
            }
            Err(err) => return Err(err),
        };
        if root_meta.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio cache root is a symlink",
            ));
        }
        if !root_meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio cache root is not a directory",
            ));
        }

        let mut entries = collect_cache_files(&root)?;
        let bytes_before = entries
            .iter()
            .fold(0_u64, |acc, e| acc.saturating_add(e.len));

        // Deterministic LRU ordering: oldest modified timestamp first, then path.
        entries.sort_by(|a, b| {
            a.modified
                .cmp(&b.modified)
                .then_with(|| a.path.cmp(&b.path))
        });

        let protected_set = ProtectedSet::from_paths(protected_files);
        let mut current_bytes = bytes_before;
        let mut bytes_evicted = 0_u64;
        let mut files_evicted = 0_usize;
        let mut files_protected_skipped = 0_usize;
        let mut files_unrecognized_skipped = 0_usize;
        let mut evicted_paths = Vec::new();

        if current_bytes > target_bytes {
            for entry in entries {
                if current_bytes <= target_bytes {
                    break;
                }
                if protected_set.contains(&entry.path) {
                    files_protected_skipped += 1;
                    continue;
                }

                let deleted = if let Some(live_cache) = cache {
                    let Some(file) = audio_file_id(&root, &entry.path)
                        .filter(|file| live_cache.file_path(*file).as_ref() == Some(&entry.path))
                    else {
                        files_unrecognized_skipped += 1;
                        continue;
                    };
                    match live_cache.remove_file(file) {
                        Ok(()) => true,
                        Err(err) if err.kind == librespot_core::error::ErrorKind::NotFound => {
                            current_bytes = current_bytes.saturating_sub(entry.len);
                            false
                        }
                        Err(err) => return Err(librespot_error_to_io(err)),
                    }
                } else {
                    match std::fs::remove_file(&entry.path) {
                        Ok(()) => true,
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            current_bytes = current_bytes.saturating_sub(entry.len);
                            false
                        }
                        Err(err) => return Err(err),
                    }
                };

                if deleted {
                    current_bytes = current_bytes.saturating_sub(entry.len);
                    bytes_evicted = bytes_evicted.saturating_add(entry.len);
                    files_evicted += 1;
                    evicted_paths.push(entry.path);
                }
            }
        }

        // Upstream `src/storage.rs:148-152`: NEVER prune bucket directories while a
        // live librespot `Cache` is active because a download may be finishing into one.
        let empty_dirs_pruned = if cache.is_none() {
            prune_empty_subdirs(&root)?
        } else {
            0
        };

        Ok(EvictionReport {
            bytes_before,
            bytes_after: current_bytes,
            bytes_evicted,
            files_evicted,
            files_protected_skipped,
            files_unrecognized_skipped,
            empty_dirs_pruned,
            emergency,
            quota_satisfied: current_bytes <= target_bytes,
            evicted_paths,
        })
    }
}

/// Converts a `librespot_core::Error` into an `io::Error` while preserving the
/// underlying `io::Error` (and its `ErrorKind` / raw OS error code) whenever present.
fn librespot_error_to_io(err: librespot_core::Error) -> io::Error {
    match err.error.downcast::<io::Error>() {
        Ok(io_err) => *io_err,
        Err(boxed) => {
            let kind = match err.kind {
                librespot_core::error::ErrorKind::NotFound => io::ErrorKind::NotFound,
                librespot_core::error::ErrorKind::PermissionDenied => {
                    io::ErrorKind::PermissionDenied
                }
                librespot_core::error::ErrorKind::AlreadyExists => io::ErrorKind::AlreadyExists,
                librespot_core::error::ErrorKind::InvalidArgument => io::ErrorKind::InvalidInput,
                librespot_core::error::ErrorKind::ResourceExhausted => io::ErrorKind::StorageFull,
                _ => io::ErrorKind::Other,
            };
            io::Error::new(kind, boxed)
        }
    }
}

/// Checks `cache_root`, every component from `cache_root` to `audio_root`, and
/// every component of `relative_path` (intermediate directories and target file)
/// via `symlink_metadata`, rejecting any symlink with `PermissionDenied`.
fn reject_symlinks_in_hierarchy(
    cache_root: &Path,
    audio_root: &Path,
    relative_path: &Path,
) -> io::Result<()> {
    let check_not_symlink = |p: &Path| -> io::Result<()> {
        match std::fs::symlink_metadata(p) {
            Ok(meta) if meta.is_symlink() => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "refusing to traverse or write through symlink: {}",
                    p.display()
                ),
            )),
            Ok(_) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    };

    check_not_symlink(cache_root)?;
    let cache_norm = normalize_lexical(cache_root);
    let audio_norm = normalize_lexical(audio_root);
    if let Ok(rel_root) = audio_norm.strip_prefix(&cache_norm) {
        let mut cursor = cache_root.to_path_buf();
        for comp in rel_root.components() {
            if let Component::Normal(part) = comp {
                cursor.push(part);
                check_not_symlink(&cursor)?;
            }
        }
    } else {
        check_not_symlink(audio_root)?;
    }

    let mut cursor = audio_root.to_path_buf();
    for comp in relative_path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                cursor.push(part);
                check_not_symlink(&cursor)?;
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid path component in relative cache path",
                ));
            }
        }
    }
    Ok(())
}

/// Checks whether an `io::Error` indicates out-of-space (`ENOSPC` / `StorageFull`).
pub fn is_enospc(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::StorageFull {
        return true;
    }
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ENOSPC) {
        return true;
    }
    false
}

#[derive(Debug)]
struct CacheFileEntry {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

fn collect_cache_files(root: &Path) -> io::Result<Vec<CacheFileEntry>> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    #[cfg(unix)]
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();

    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            if meta.is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if meta.nlink() > 1 && !seen_inodes.insert((meta.dev(), meta.ino())) {
                        continue;
                    }
                }
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                files.push(CacheFileEntry {
                    path,
                    len: meta.len(),
                    modified,
                });
            }
        }
    }

    Ok(files)
}

/// Prunes empty subdirectories strictly inside `root` (bottom-up), never
/// deleting `root` itself and never following symlinks.
fn prune_empty_subdirs(root: &Path) -> io::Result<usize> {
    let mut dirs = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            if meta.is_symlink() {
                continue;
            }
            if meta.is_dir() {
                dirs.push(path.clone());
                stack.push(path);
            }
        }
    }

    // Deepest subdirectories first so newly-emptied parent buckets are also pruned.
    dirs.sort_by_key(|a| std::cmp::Reverse(a.components().count()));

    let mut pruned = 0_usize;
    for dir in dirs {
        if dir == root {
            continue;
        }
        let is_empty = match std::fs::read_dir(&dir) {
            Ok(mut iter) => iter.next().is_none(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => false,
            Err(err) => return Err(err),
        };
        if is_empty {
            match std::fs::remove_dir(&dir) {
                Ok(()) => pruned += 1,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(err) => return Err(err),
            }
        }
    }
    Ok(pruned)
}

struct ProtectedSet {
    raw: HashSet<PathBuf>,
    canonical: HashSet<PathBuf>,
}

impl ProtectedSet {
    fn from_paths(paths: &HashSet<PathBuf>) -> Self {
        let mut raw = HashSet::with_capacity(paths.len());
        let mut canonical = HashSet::with_capacity(paths.len());
        for p in paths {
            raw.insert(p.clone());
            if let Ok(canon) = std::fs::canonicalize(p) {
                canonical.insert(canon);
            }
        }
        Self { raw, canonical }
    }

    fn contains(&self, path: &Path) -> bool {
        if self.raw.is_empty() {
            return false;
        }
        if self.raw.contains(path) {
            return true;
        }
        std::fs::canonicalize(path)
            .map(|canon| self.canonical.contains(&canon))
            .unwrap_or(false)
    }
}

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

// ---------------------------------------------------------------------------
// Safe Cache Clearing with Defense-in-Depth Guards
// ---------------------------------------------------------------------------

/// Result of clearing a single cache directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClearReport {
    pub bytes_cleared: u64,
    pub files_removed: usize,
    /// Unrecognized / non-`FileId` files (including active `.tmp` downloads)
    /// left untouched when a live librespot cache is active.
    pub skipped: usize,
    /// Protected active files (e.g. currently playing track) spared from deletion.
    pub protected_skipped: usize,
    pub empty_dirs_pruned: usize,
}

/// Combined result of clearing both audio and image caches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AllCachesClearReport {
    pub audio: ClearReport,
    pub image: ClearReport,
}

impl AllCachesClearReport {
    pub fn total_bytes_cleared(&self) -> u64 {
        self.audio
            .bytes_cleared
            .saturating_add(self.image.bytes_cleared)
    }

    pub fn total_files_removed(&self) -> usize {
        self.audio
            .files_removed
            .saturating_add(self.image.files_removed)
    }
}

/// Structured errors returned when cache clearing is refused or fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClearCacheError {
    /// Another cache clear of the same kind is already running concurrently.
    AlreadyInProgress,
    /// Playback / session is reconnecting; clearing audio cache is deferred
    /// (matches upstream `ClearAudioError::Reconnecting`).
    Reconnecting,
    /// Target cache folder (or an ancestor inside `dirs.cache`) is a symlink
    /// (matches upstream `ClearAudioError::FolderIsLink`).
    FolderIsLink,
    /// Target path failed defense-in-depth safety validation (e.g. outside
    /// `dirs.cache`, `/`, `$HOME`, `dirs.config`, or contains `credentials`).
    UnsafePath(String),
    /// Underlying filesystem or librespot cache error.
    Failed(String),
}

impl std::fmt::Display for ClearCacheError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyInProgress => write!(f, "cache clear already in progress"),
            Self::Reconnecting => write!(f, "cannot clear audio cache while reconnecting"),
            Self::FolderIsLink => write!(f, "cache folder is a symbolic link"),
            Self::UnsafePath(reason) => write!(f, "refused unsafe cache clear path: {reason}"),
            Self::Failed(detail) => write!(f, "cache clear failed: {detail}"),
        }
    }
}

impl std::error::Error for ClearCacheError {}

struct ClearingGuard<'a>(&'a AtomicBool);

impl Drop for ClearingGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Defense-in-depth validator confining cache clearing strictly to `dirs.cache`
/// while ensuring it can never target `/`, `$HOME`, `dirs.config`, `dirs.state`,
/// any `credentials` path, or traverse any symlink inside `dirs.cache`.
///
/// Works cleanly even when `dirs.cache` itself is nested inside `dirs.state`.
pub fn validate_clearable_cache_path(target: &Path, dirs: &AppDirs) -> Result<(), ClearCacheError> {
    if target.as_os_str().is_empty() {
        return Err(ClearCacheError::UnsafePath("path is empty".into()));
    }

    for comp in target.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(ClearCacheError::UnsafePath(format!(
                "path contains parent traversal: {}",
                target.display()
            )));
        }
        if let Component::Normal(part) = comp
            && part.to_string_lossy().eq_ignore_ascii_case("credentials")
        {
            return Err(ClearCacheError::UnsafePath(format!(
                "path references credentials: {}",
                target.display()
            )));
        }
    }

    let norm = normalize_lexical(target);
    let cache_norm = normalize_lexical(&dirs.cache);

    if norm == Path::new("/") {
        return Err(ClearCacheError::UnsafePath(
            "refusing to clear filesystem root '/'".into(),
        ));
    }

    let normal_count = norm
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if normal_count <= 1 {
        return Err(ClearCacheError::UnsafePath(format!(
            "refusing to clear top-level directory: {}",
            norm.display()
        )));
    }

    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home_norm = normalize_lexical(Path::new(&home));
        if norm == home_norm || home_norm.starts_with(&norm) {
            return Err(ClearCacheError::UnsafePath(format!(
                "refusing to clear HOME directory: {}",
                norm.display()
            )));
        }
    }

    let default_home_norm = normalize_lexical(Path::new(paths::DEFAULT_APP_HOME));
    if norm == default_home_norm || default_home_norm.starts_with(&norm) {
        return Err(ClearCacheError::UnsafePath(format!(
            "refusing to clear app home directory: {}",
            norm.display()
        )));
    }

    // Strict confinement: `target` MUST reside inside (or equal) `dirs.cache`.
    if norm != cache_norm && !norm.starts_with(&cache_norm) {
        return Err(ClearCacheError::UnsafePath(format!(
            "path is outside cache directory {}: {}",
            cache_norm.display(),
            norm.display()
        )));
    }

    // Never clear `config`, `state`, or `credentials` (or any ancestor of them).
    // Note: if `dirs.cache` is nested inside `dirs.state`, a subpath of `dirs.cache`
    // is neither equal to nor an ancestor of `dirs.state`, so it remains allowed.
    for protected_dir in [&dirs.config, &dirs.state] {
        let protected_norm = normalize_lexical(protected_dir);
        if norm == protected_norm || protected_norm.starts_with(&norm) {
            return Err(ClearCacheError::UnsafePath(format!(
                "path equals or is an ancestor of protected directory {}: {}",
                protected_norm.display(),
                norm.display()
            )));
        }
    }
    let creds_norm = normalize_lexical(&paths::credentials_dir(dirs));
    if norm == creds_norm || creds_norm.starts_with(&norm) || norm.starts_with(&creds_norm) {
        return Err(ClearCacheError::UnsafePath(format!(
            "path overlaps credentials directory {}: {}",
            creds_norm.display(),
            norm.display()
        )));
    }

    // Walk `dirs.cache` and every component down to `target`, rejecting any symlink.
    check_not_symlink_for_clear(&dirs.cache)?;
    if let Ok(rel) = norm.strip_prefix(&cache_norm) {
        let mut cursor = dirs.cache.clone();
        for comp in rel.components() {
            if let Component::Normal(part) = comp {
                cursor.push(part);
                check_not_symlink_for_clear(&cursor)?;
            }
        }
    }

    // Additional guard: never clear a directory directly containing credentials or settings files.
    match std::fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.is_symlink() {
                return Err(ClearCacheError::FolderIsLink);
            }
            if meta.is_dir() {
                for sentinel in ["credentials", "settings.json", "settings.toml"] {
                    if target.join(sentinel).exists() {
                        return Err(ClearCacheError::UnsafePath(format!(
                            "directory contains protected entry '{sentinel}': {}",
                            target.display()
                        )));
                    }
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(ClearCacheError::Failed(format!(
                "{}: {err}",
                target.display()
            )));
        }
    }

    Ok(())
}

fn check_not_symlink_for_clear(path: &Path) -> Result<(), ClearCacheError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_symlink() => Err(ClearCacheError::FolderIsLink),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ClearCacheError::Failed(format!(
            "{}: {err}",
            path.display()
        ))),
    }
}

/// Safely clears a caller-specified cache directory after validating it against
/// all defense-in-depth safety guards.
pub fn clear_cache_dir_checked(
    target: &Path,
    dirs: &AppDirs,
    protected_files: &HashSet<PathBuf>,
) -> Result<ClearReport, ClearCacheError> {
    validate_clearable_cache_path(target, dirs)?;
    clear_dir_contents(target, None, protected_files)
}

/// Safely clears the audio cache directory (`dirs.audio_cache_dir()`), using an
/// atomic `clearing_audio_cache` guard against concurrent double-clears,
/// sparing `protected_files`, keeping the root directory intact, and
/// invalidating `tracker` before and after clearing.
pub fn clear_audio_cache(
    dirs: &AppDirs,
    cache: Option<&Cache>,
    protected_files: &HashSet<PathBuf>,
    clearing_audio_cache: &AtomicBool,
    is_reconnecting: bool,
    mut tracker: Option<&mut StorageUsageTracker>,
) -> Result<ClearReport, ClearCacheError> {
    if is_reconnecting {
        return Err(ClearCacheError::Reconnecting);
    }

    let audio_dir = paths::audio_cache_dir(dirs);
    validate_clearable_cache_path(&audio_dir, dirs)?;

    if clearing_audio_cache
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(ClearCacheError::AlreadyInProgress);
    }
    let _guard = ClearingGuard(clearing_audio_cache);

    if let Some(t) = tracker.as_deref_mut() {
        t.invalidate();
    }

    let report = clear_dir_contents(&audio_dir, cache, protected_files)?;

    // Keep/recreate the audio cache root directory intact.
    if !audio_dir.exists() {
        std::fs::create_dir_all(&audio_dir)
            .map_err(|err| ClearCacheError::Failed(format!("{}: {err}", audio_dir.display())))?;
    }

    if let Some(t) = tracker {
        t.invalidate();
    }

    Ok(report)
}

/// Safely clears the artwork / image cache directory (`paths::image_cache_dir(dirs)`),
/// using an atomic `clearing_image_cache` guard against concurrent double-clears,
/// keeping the root directory intact, and invalidating `tracker`.
pub fn clear_image_cache(
    dirs: &AppDirs,
    clearing_image_cache: &AtomicBool,
    mut tracker: Option<&mut StorageUsageTracker>,
) -> Result<ClearReport, ClearCacheError> {
    let image_dir = paths::image_cache_dir(dirs);
    validate_clearable_cache_path(&image_dir, dirs)?;

    if clearing_image_cache
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(ClearCacheError::AlreadyInProgress);
    }
    let _guard = ClearingGuard(clearing_image_cache);

    if let Some(t) = tracker.as_deref_mut() {
        t.invalidate();
    }

    let mut report = clear_dir_contents(&image_dir, None, &HashSet::new())?;

    // Also clean up any legacy `<cache>/covers` files if present and safe.
    let legacy_covers = paths::legacy_covers_cache_dir(dirs);
    if legacy_covers.exists() && validate_clearable_cache_path(&legacy_covers, dirs).is_ok() {
        let legacy_report = clear_dir_contents(&legacy_covers, None, &HashSet::new())?;
        report.bytes_cleared = report
            .bytes_cleared
            .saturating_add(legacy_report.bytes_cleared);
        report.files_removed = report
            .files_removed
            .saturating_add(legacy_report.files_removed);
        report.empty_dirs_pruned = report
            .empty_dirs_pruned
            .saturating_add(legacy_report.empty_dirs_pruned);
        let _ = std::fs::remove_dir(&legacy_covers);
    }

    if !image_dir.exists() {
        std::fs::create_dir_all(&image_dir)
            .map_err(|err| ClearCacheError::Failed(format!("{}: {err}", image_dir.display())))?;
    }

    if let Some(t) = tracker {
        t.invalidate();
    }

    Ok(report)
}

/// Safely clears both audio and image caches, invalidating `tracker`.
pub fn clear_all_caches(
    dirs: &AppDirs,
    cache: Option<&Cache>,
    protected_files: &HashSet<PathBuf>,
    clearing_audio_cache: &AtomicBool,
    clearing_image_cache: &AtomicBool,
    is_reconnecting: bool,
    mut tracker: Option<&mut StorageUsageTracker>,
) -> Result<AllCachesClearReport, ClearCacheError> {
    let audio = clear_audio_cache(
        dirs,
        cache,
        protected_files,
        clearing_audio_cache,
        is_reconnecting,
        tracker.as_deref_mut(),
    )?;
    let image = clear_image_cache(dirs, clearing_image_cache, tracker)?;
    Ok(AllCachesClearReport { audio, image })
}

/// Safely removes the local play history file (`dirs.history_file()`) without
/// following symlinks, invalidating `tracker` before and after removal.
pub fn clear_play_history(
    dirs: &AppDirs,
    mut tracker: Option<&mut StorageUsageTracker>,
) -> Result<ClearReport, ClearCacheError> {
    let history = paths::history_file(dirs);
    let meta = match std::fs::symlink_metadata(&history) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(t) = tracker {
                t.invalidate();
            }
            return Ok(ClearReport::default());
        }
        Err(err) => {
            return Err(ClearCacheError::Failed(format!(
                "{}: {err}",
                history.display()
            )));
        }
    };
    if meta.is_symlink() {
        return Err(ClearCacheError::FolderIsLink);
    }
    if !meta.is_file() {
        return Err(ClearCacheError::UnsafePath(format!(
            "history path is not a regular file: {}",
            history.display()
        )));
    }

    if let Some(t) = tracker.as_deref_mut() {
        t.invalidate();
    }

    match std::fs::remove_file(&history) {
        Ok(()) => {
            if let Some(t) = tracker {
                t.invalidate();
            }
            Ok(ClearReport {
                bytes_cleared: meta.len(),
                files_removed: 1,
                ..ClearReport::default()
            })
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(t) = tracker {
                t.invalidate();
            }
            Ok(ClearReport::default())
        }
        Err(err) => Err(ClearCacheError::Failed(format!(
            "{}: {err}",
            history.display()
        ))),
    }
}

fn clear_dir_contents(
    root: &Path,
    cache: Option<&Cache>,
    protected_files: &HashSet<PathBuf>,
) -> Result<ClearReport, ClearCacheError> {
    let failed = |path: &Path, error: &dyn std::fmt::Display| {
        ClearCacheError::Failed(format!("{}: {error}", path.display()))
    };

    let protected_set = ProtectedSet::from_paths(protected_files);
    let mut report = ClearReport::default();
    let mut stack = vec![root.to_path_buf()];

    while let Some(path) = stack.pop() {
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(failed(&path, &error)),
        };
        if metadata.is_symlink() {
            if path == root {
                return Err(ClearCacheError::FolderIsLink);
            }
            continue;
        }
        if metadata.is_dir() {
            for entry in std::fs::read_dir(&path).map_err(|error| failed(&path, &error))? {
                stack.push(entry.map_err(|error| failed(&path, &error))?.path());
            }
        } else if metadata.is_file() {
            if protected_set.contains(&path) {
                report.protected_skipped += 1;
                continue;
            }

            // Upstream `src/storage.rs:179-186`: when a live librespot `Cache` is
            // active, ONLY remove recognized `FileId` entries via `cache.remove_file`;
            // leave non-`FileId` files (including active `.tmp` downloads) untouched.
            let deleted = if let Some(cache) = cache {
                let Some(file) = audio_file_id(root, &path)
                    .filter(|file| cache.file_path(*file).as_ref() == Some(&path))
                else {
                    log::warn!("left unrecognized audio cache file: {}", path.display());
                    report.skipped += 1;
                    continue;
                };
                match cache.remove_file(file) {
                    Ok(()) => true,
                    Err(error) if error.kind == librespot_core::error::ErrorKind::NotFound => false,
                    Err(error) => return Err(failed(&path, &error)),
                }
            } else {
                match std::fs::remove_file(&path) {
                    Ok(()) => true,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                    Err(error) => return Err(failed(&path, &error)),
                }
            };
            if deleted {
                report.bytes_cleared = report.bytes_cleared.saturating_add(metadata.len());
                report.files_removed += 1;
            }
        }
    }

    // Upstream `src/storage.rs:151-152`: keep bucket directories while a live
    // `Cache` is active because a download may be finishing into one.
    if cache.is_none() && root.exists() {
        report.empty_dirs_pruned =
            prune_empty_subdirs(root).map_err(|error| failed(root, &error))?;
    }

    Ok(report)
}

/// Parses a librespot 2-hex-bucket / 38-hex-name audio cache path into a `FileId`,
/// matching upstream `src/storage.rs::audio_file_id`.
fn audio_file_id(root: &Path, path: &Path) -> Option<FileId> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = relative.iter();
    let bucket = parts.next()?.to_str()?;
    let name = parts.next()?.to_str()?;
    if parts.next().is_some() || bucket.len() != 2 || name.len() != 38 {
        return None;
    }
    let hex = format!("{bucket}{name}");
    if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut id = [0_u8; 20];
    for (index, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(FileId::from_raw(&id))
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Storage Paths Inspection for TV Settings UI
// ---------------------------------------------------------------------------

/// Semantic category for a row in [`StoragePathsView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StoragePathKind {
    AudioCache,
    ImageCache,
    PlayHistory,
    AppData,
    Credentials,
    Logs,
    LocalFiles,
}

/// One structured row ready for direct rendering in the TV Settings Storage panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoragePathRow {
    pub kind: StoragePathKind,
    pub label: String,
    pub path: PathBuf,
    pub path_display: String,
    pub size: Option<StorageSize>,
    pub size_display: String,
    pub quota_bytes: Option<u64>,
    pub quota_display: Option<String>,
    pub clearable: bool,
}

/// Structured Storage section view model for the webOS TV Settings UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoragePathsView {
    pub rows: Vec<StoragePathRow>,
    pub total_measured_bytes: Option<u64>,
}

impl StoragePathsView {
    /// Builds all Storage rows from `dirs`, optional configured `local_files_folder`,
    /// active `quota_policy`, and current `usage_snapshot`.
    pub fn from_dirs(
        dirs: &AppDirs,
        local_files_folder: Option<&Path>,
        quota_policy: CacheQuotaPolicy,
        usage_snapshot: StorageSnapshot,
    ) -> Self {
        let play_history = measure_path(&paths::history_file(dirs), false).into();
        Self::from_dirs_with_history(
            dirs,
            local_files_folder,
            quota_policy,
            usage_snapshot,
            play_history,
        )
    }

    pub fn from_dirs_with_history(
        dirs: &AppDirs,
        local_files_folder: Option<&Path>,
        quota_policy: CacheQuotaPolicy,
        usage_snapshot: StorageSnapshot,
        play_history: StorageSize,
    ) -> Self {
        let audio_path = paths::audio_cache_dir(dirs);
        let image_path = paths::image_cache_dir(dirs);
        let history_path = paths::history_file(dirs);
        let app_data_path = dirs.state.clone();
        let creds_path = paths::credentials_dir(dirs);
        let logs_path = paths::logs_path(dirs);
        let local_files_path = local_files_folder
            .map(Path::to_path_buf)
            .or_else(|| paths::default_local_files_dirs_for(dirs).into_iter().next())
            .unwrap_or_else(|| dirs.state.join("music"));

        let audio_quota_bytes = quota_policy.enabled.then_some(quota_policy.quota_bytes);
        let audio_quota_display = audio_quota_bytes.map(format_bytes);

        let rows = vec![
            StoragePathRow {
                kind: StoragePathKind::AudioCache,
                label: "Audio cache".to_string(),
                path_display: audio_path.display().to_string(),
                path: audio_path,
                size: Some(usage_snapshot.audio_cache),
                size_display: format_storage_size(usage_snapshot.audio_cache),
                quota_bytes: audio_quota_bytes,
                quota_display: audio_quota_display,
                clearable: true,
            },
            StoragePathRow {
                kind: StoragePathKind::ImageCache,
                label: "Artwork cache".to_string(),
                path_display: image_path.display().to_string(),
                path: image_path,
                size: Some(usage_snapshot.image_cache),
                size_display: format_storage_size(usage_snapshot.image_cache),
                quota_bytes: None,
                quota_display: None,
                clearable: true,
            },
            StoragePathRow {
                kind: StoragePathKind::PlayHistory,
                label: "Play history".to_string(),
                path_display: history_path.display().to_string(),
                path: history_path,
                size: Some(play_history),
                size_display: format_storage_size(play_history),
                quota_bytes: None,
                quota_display: None,
                clearable: true,
            },
            StoragePathRow {
                kind: StoragePathKind::AppData,
                label: "App data".to_string(),
                path_display: app_data_path.display().to_string(),
                path: app_data_path,
                size: Some(usage_snapshot.app_data),
                size_display: format_storage_size(usage_snapshot.app_data),
                quota_bytes: None,
                quota_display: None,
                clearable: false,
            },
            StoragePathRow {
                kind: StoragePathKind::Credentials,
                label: "Sign-in credentials".to_string(),
                path_display: creds_path.display().to_string(),
                path: creds_path,
                size: None,
                size_display: String::new(),
                quota_bytes: None,
                quota_display: None,
                clearable: false,
            },
            StoragePathRow {
                kind: StoragePathKind::Logs,
                label: "Logs".to_string(),
                path_display: logs_path.display().to_string(),
                path: logs_path,
                size: None,
                size_display: String::new(),
                quota_bytes: None,
                quota_display: None,
                clearable: false,
            },
            StoragePathRow {
                kind: StoragePathKind::LocalFiles,
                label: "Local files".to_string(),
                path_display: local_files_path.display().to_string(),
                path: local_files_path,
                size: None,
                size_display: String::new(),
                quota_bytes: None,
                quota_display: None,
                clearable: false,
            },
        ];

        Self {
            rows,
            total_measured_bytes: usage_snapshot.total_bytes(),
        }
    }

    pub fn row(&self, kind: StoragePathKind) -> Option<&StoragePathRow> {
        self.rows.iter().find(|r| r.kind == kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::atomic::AtomicU64;

    struct TestSandbox {
        root: PathBuf,
    }

    impl TestSandbox {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "spotifast-webos-sc-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn dirs(&self) -> AppDirs {
            let data = self.root.join("data");
            AppDirs {
                config: data.clone(),
                state: data,
                cache: self.root.join("cache"),
            }
        }
    }

    impl Drop for TestSandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn write_with_mtime(path: &Path, bytes: &[u8], secs_since_epoch: u64) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let file = std::fs::File::create(path).unwrap();
        std::io::Write::write_all(&mut &file, bytes).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs_since_epoch))
            .unwrap();
    }

    #[test]
    fn quota_policy_clamps_to_webos_tv_bounds() {
        assert_eq!(
            CacheQuotaPolicy::default().quota_mb(),
            WEBOS_DEFAULT_AUDIO_CACHE_MB
        );
        assert_eq!(
            CacheQuotaPolicy::from_settings(true, 16).quota_mb(),
            MIN_AUDIO_CACHE_MB
        );
        assert_eq!(
            CacheQuotaPolicy::from_settings(true, 4096).quota_mb(),
            WEBOS_MAX_AUDIO_CACHE_MB
        );
        assert!(!CacheQuotaPolicy::disabled().enabled);
    }

    #[test]
    fn format_bytes_matches_upstream_decimal_boundaries() {
        for (bytes, expected) in [
            (0, "0 B"),
            (2, "2 B"),
            (999, "999 B"),
            (1_000, "1.0 kB"),
            (1_500, "1.5 kB"),
            (999_999, "1.0 MB"),
            (64_000_000, "64.0 MB"),
            (1_200_000_000, "1.2 GB"),
            (u64::MAX, "18.4 EB"),
        ] {
            assert_eq!(format_bytes(bytes), expected);
        }
    }

    #[test]
    fn measure_counts_nested_fanout_dirs_and_handles_missing_and_empty() {
        let sb = TestSandbox::new("measure");
        let dirs = sb.dirs();
        let snap_missing = measure_storage_snapshot(&dirs);
        assert_eq!(snap_missing.audio_cache, StorageSize::Bytes(0));
        assert_eq!(snap_missing.image_cache, StorageSize::Bytes(0));
        assert_eq!(snap_missing.app_data, StorageSize::Bytes(0));

        let audio = dirs.audio_cache_dir();
        std::fs::create_dir_all(audio.join("ab")).unwrap();
        std::fs::create_dir_all(audio.join("cd")).unwrap();
        std::fs::write(audio.join("ab/01"), [1; 100]).unwrap();
        std::fs::write(audio.join("cd/02"), [2; 250]).unwrap();
        std::fs::create_dir_all(audio.join("empty")).unwrap();

        let art = paths::image_cache_dir(&dirs);
        std::fs::create_dir_all(&art).unwrap();
        std::fs::write(art.join("cover.jpg"), [3; 50]).unwrap();

        std::fs::create_dir_all(&dirs.state).unwrap();
        std::fs::write(dirs.state.join("settings.json"), [4; 75]).unwrap();

        let snap = measure_storage_snapshot(&dirs);
        assert_eq!(snap.audio_cache, StorageSize::Bytes(350));
        assert_eq!(snap.image_cache, StorageSize::Bytes(50));
        // `dirs.config == dirs.state` on webOS: must NOT double-count!
        assert_eq!(snap.app_data, StorageSize::Bytes(75));
        assert_eq!(snap.total_bytes(), Some(475));
    }

    #[cfg(unix)]
    #[test]
    fn measure_skips_symlinks_and_avoids_loops() {
        use std::os::unix::fs::symlink;
        let sb = TestSandbox::new("symlink");
        let root = sb.root.join("cache/audio");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("real"), [9; 42]).unwrap();
        symlink(root.join("real"), root.join("alias")).unwrap();
        symlink(&root, root.join("loop")).unwrap();
        symlink(root.join("does-not-exist"), root.join("dangling")).unwrap();

        assert_eq!(measure_path(&root, true).unwrap(), 42);
        assert_eq!(measure_path(&root.join("alias"), true).unwrap(), 0);
        assert_eq!(measure_path(&root.join("loop"), true).unwrap(), 0);
    }

    #[test]
    fn tracker_invalidation_discards_stale_in_flight_scan() {
        let sb = TestSandbox::new("invalidation");
        let dirs = sb.dirs();
        let (tx, rx) = mpsc::channel();

        let mut tracker = StorageUsageTracker::new();
        let gen0 = tracker.attach_pending_scan(rx);
        let gen1 = tracker.invalidate();
        assert_ne!(gen0, gen1);
        assert_eq!(tracker.snapshot(), StorageSnapshot::checking());

        // Stale pre-clear result arrives after invalidate(): MUST be discarded.
        tx.send(StorageSnapshot {
            audio_cache: StorageSize::Bytes(9_999_999),
            image_cache: StorageSize::Bytes(1_234),
            app_data: StorageSize::Bytes(567),
        })
        .unwrap();

        assert!(!tracker.poll());
        assert_eq!(tracker.snapshot(), StorageSnapshot::checking());
        assert!(!tracker.is_scanning());

        // Subsequent refresh measures actual post-clear state (0 B).
        let fresh = tracker.refresh_blocking(&dirs);
        assert_eq!(fresh.audio_cache, StorageSize::Bytes(0));
    }

    #[test]
    fn lru_eviction_deletes_oldest_spares_protected_and_prunes_empty_dirs_offline() {
        let sb = TestSandbox::new("lru");
        let dirs = sb.dirs();
        let audio = dirs.audio_cache_dir();

        let oldest = audio.join("aa/oldest");
        let protected = audio.join("bb/active_track");
        let middle = audio.join("cc/middle");
        let newest = audio.join("dd/newest");

        write_with_mtime(&oldest, &[1; 100], 1_000);
        write_with_mtime(&protected, &[2; 100], 2_000);
        write_with_mtime(&middle, &[3; 100], 3_000);
        write_with_mtime(&newest, &[4; 100], 4_000);

        let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::with_exact_bytes(200));
        let mut protected_set = HashSet::new();
        protected_set.insert(protected.clone());

        let report = mgr
            .enforce_quota_with_protected(None, &protected_set)
            .unwrap();
        assert_eq!(report.bytes_before, 400);
        assert_eq!(report.bytes_after, 200);
        assert_eq!(report.bytes_evicted, 200);
        assert_eq!(report.files_evicted, 2);
        assert_eq!(report.files_protected_skipped, 1);
        assert!(report.quota_satisfied);
        assert_eq!(report.empty_dirs_pruned, 2);

        assert!(!oldest.exists());
        assert!(!middle.exists());
        assert!(protected.exists());
        assert!(newest.exists());
        assert!(!audio.join("aa").exists());
        assert!(!audio.join("cc").exists());
        assert!(audio.exists(), "cache root must remain intact");
    }

    #[test]
    fn lru_eviction_with_live_librespot_cache_preserves_accounting_and_buckets() {
        let sb = TestSandbox::new("lru-live");
        let dirs = sb.dirs();
        let mgr = AudioCacheManager::new(dirs.clone(), CacheQuotaPolicy::with_exact_bytes(100));
        let cache = mgr.make_librespot_cache().unwrap().unwrap();

        let id1 = FileId::from_raw(&[0x11; 20]);
        let id2 = FileId::from_raw(&[0x22; 20]);
        cache.save_file(id1, &mut Cursor::new([1; 40])).unwrap();
        cache.save_file(id2, &mut Cursor::new([2; 40])).unwrap();

        // Set explicit mtimes so id1 is deterministically older than id2.
        let p1 = cache.file_path(id1).unwrap();
        let p2 = cache.file_path(id2).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&p1)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000))
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(&p2)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(2_000))
            .unwrap();

        // Tighten policy to 50 B and enforce with live cache handle.
        let mut tight_mgr = mgr;
        tight_mgr.set_policy(CacheQuotaPolicy::with_exact_bytes(50));
        let report = tight_mgr.enforce_quota(Some(&cache)).unwrap();
        assert_eq!(report.files_evicted, 1);
        assert_eq!(report.bytes_evicted, 40);
        assert_eq!(
            report.empty_dirs_pruned, 0,
            "bucket dirs must not be pruned while live Cache exists"
        );
        assert!(!p1.exists());
        assert!(p1.parent().unwrap().exists(), "bucket dir stays intact");
        assert!(p2.exists());

        // Subsequent save into the live cache MUST succeed without NotFound errors.
        let id3 = FileId::from_raw(&[0x33; 20]);
        cache.save_file(id3, &mut Cursor::new([3; 60])).unwrap();
        assert!(cache.file_path(id3).unwrap().exists());
    }

    #[test]
    fn disabled_audio_cache_still_persists_volume_in_librespot_cache() {
        let sb = TestSandbox::new("disabled-vol");
        let dirs = sb.dirs();
        let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::disabled());
        let cache = mgr
            .make_librespot_cache()
            .unwrap()
            .expect("disabled audio cache must still open volume Cache");

        cache.save_volume(32_768);
        assert_eq!(cache.volume(), Some(32_768));
        assert!(cache.file_path(FileId::from_raw(&[0x44; 20])).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn write_cache_file_refuses_symlinked_bucket_escape() {
        use std::os::unix::fs::symlink;
        let sb = TestSandbox::new("symlink-escape");
        let dirs = sb.dirs();
        let outside = sb.root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let audio = dirs.audio_cache_dir();
        std::fs::create_dir_all(&audio).unwrap();
        symlink(&outside, audio.join("ab")).unwrap();

        let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::with_exact_bytes(1024));
        let err = mgr
            .write_cache_file_with_enospc_recovery(
                Path::new("ab/escaped_file"),
                b"malicious",
                None,
                &HashSet::new(),
            )
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(!outside.join("escaped_file").exists());
    }

    #[test]
    fn clear_audio_cache_guards_against_unsafe_paths_and_double_clear() {
        let sb = TestSandbox::new("guards");
        let dirs = sb.dirs();
        std::fs::create_dir_all(dirs.credentials_dir()).unwrap();
        std::fs::write(dirs.credentials_dir().join("token"), b"secret").unwrap();
        std::fs::write(dirs.config.join("settings.json"), b"{}").unwrap();

        let empty = HashSet::new();
        for bad in [
            PathBuf::from("/"),
            PathBuf::from("/usr/lib"),
            dirs.config.clone(),
            dirs.credentials_dir(),
            dirs.cache.join("credentials"),
        ] {
            assert!(
                matches!(
                    clear_cache_dir_checked(&bad, &dirs, &empty),
                    Err(ClearCacheError::UnsafePath(_))
                ),
                "expected UnsafePath for {}",
                bad.display()
            );
        }

        // Nested cache inside state MUST still allow clearing `dirs.audio_cache_dir()`.
        let nested_dirs = AppDirs {
            config: sb.root.join("nested_state"),
            state: sb.root.join("nested_state"),
            cache: sb.root.join("nested_state/cache"),
        };
        std::fs::create_dir_all(nested_dirs.audio_cache_dir()).unwrap();
        std::fs::write(nested_dirs.audio_cache_dir().join("song"), [1; 16]).unwrap();
        let busy = AtomicBool::new(false);
        let cleared = clear_audio_cache(&nested_dirs, None, &empty, &busy, false, None).unwrap();
        assert_eq!(cleared.bytes_cleared, 16);

        // Concurrent double-clear race guard:
        let busy = AtomicBool::new(true);
        assert_eq!(
            clear_audio_cache(&dirs, None, &empty, &busy, false, None),
            Err(ClearCacheError::AlreadyInProgress)
        );
        assert!(dirs.credentials_dir().join("token").exists());
        assert!(dirs.config.join("settings.json").exists());
    }

    #[test]
    fn storage_paths_view_populates_all_rows_and_quota() {
        let sb = TestSandbox::new("view");
        let dirs = sb.dirs();
        let policy = CacheQuotaPolicy::with_mb(128);
        let snap = StorageSnapshot {
            audio_cache: StorageSize::Bytes(64_000_000),
            image_cache: StorageSize::Bytes(1_500_000),
            app_data: StorageSize::Bytes(25_000),
        };
        let local_music = sb.root.join("usb_music");
        let view = StoragePathsView::from_dirs(&dirs, Some(&local_music), policy, snap);

        assert_eq!(view.rows.len(), 7);
        let audio = view.row(StoragePathKind::AudioCache).unwrap();
        assert_eq!(audio.size_display, "64.0 MB");
        assert_eq!(audio.quota_bytes, Some(128 * BYTES_PER_MIB));
        assert!(audio.clearable);

        let art = view.row(StoragePathKind::ImageCache).unwrap();
        assert_eq!(art.size_display, "1.5 MB");
        assert!(art.clearable);

        let app_data = view.row(StoragePathKind::AppData).unwrap();
        assert_eq!(app_data.size_display, "25.0 kB");
        assert!(!app_data.clearable);

        let local = view.row(StoragePathKind::LocalFiles).unwrap();
        assert_eq!(local.path, local_music);
        assert!(!local.clearable);
    }
}
