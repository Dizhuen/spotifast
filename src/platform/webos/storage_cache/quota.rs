use super::clear::{audio_file_id, normalize_lexical};
use super::*;
use librespot_core::cache::Cache;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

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
pub(super) fn reject_symlinks_in_hierarchy(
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
pub(super) struct CacheFileEntry {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

pub(super) fn collect_cache_files(root: &Path) -> io::Result<Vec<CacheFileEntry>> {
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
pub(super) fn prune_empty_subdirs(root: &Path) -> io::Result<usize> {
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

pub(super) struct ProtectedSet {
    raw: HashSet<PathBuf>,
    canonical: HashSet<PathBuf>,
}

impl ProtectedSet {
    pub(super) fn from_paths(paths: &HashSet<PathBuf>) -> Self {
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

    pub(super) fn contains(&self, path: &Path) -> bool {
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
