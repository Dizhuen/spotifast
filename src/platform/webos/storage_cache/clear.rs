use super::quota::prune_empty_subdirs;
use super::*;
use librespot_core::FileId;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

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
pub(super) fn audio_file_id(root: &Path, path: &Path) -> Option<FileId> {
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

pub(super) fn normalize_lexical(path: &Path) -> PathBuf {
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
