//! Application directories for LG webOS 3.5.
//!
//! Persistent config and state live under `$HOME/data` (inside the app's
//! installation data directory), while ephemeral caches live under
//! `/tmp/rocks.spotifast.app/cache`.

use std::io;
use std::path::{Path, PathBuf};

use crate::paths::AppDirs;

pub const DEFAULT_APP_HOME: &str =
    "/media/developer/apps/usr/palm/applications/rocks.spotifast.app";
pub const WEBOS_CACHE_DIR: &str = "/tmp/rocks.spotifast.app/cache";
pub const WEBOS_INTERNAL_MUSIC_DIR: &str = "/media/internal/music";
pub const WEBOS_USB_MOUNT_ROOT: &str = "/tmp/usb";
pub const WEBOS_LAST_LOG_FILE: &str = "spotifast-last.log";

/// Resolves `AppDirs` from the current `HOME` environment variable.
pub fn discover() -> AppDirs {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    dirs_from_home(home.as_deref())
}

/// Resolves `AppDirs` from an explicit `home` directory (or the default webOS app directory).
pub fn dirs_from_home(home: Option<&Path>) -> AppDirs {
    let base = home.unwrap_or_else(|| Path::new(DEFAULT_APP_HOME));
    let data = base.join("data");
    AppDirs {
        config: data.clone(),
        state: data,
        cache: PathBuf::from(WEBOS_CACHE_DIR),
    }
}

/// Audio cache directory (`<cache>/audio`), matching upstream [`AppDirs::audio_cache_dir`].
pub fn audio_cache_dir(dirs: &AppDirs) -> PathBuf {
    dirs.audio_cache_dir()
}

/// Image / artwork cache directory (`<cache>/art`), matching upstream [`AppDirs::art_cache_dir`].
pub fn image_cache_dir(dirs: &AppDirs) -> PathBuf {
    dirs.art_cache_dir()
}

/// Alias for [`image_cache_dir`] matching upstream [`AppDirs::art_cache_dir`].
pub fn art_cache_dir(dirs: &AppDirs) -> PathBuf {
    dirs.art_cache_dir()
}

/// Derives the unified artwork cache directory (`<cache_dir>/art`) from a bare
/// cache root path, for subsystems (e.g. `live_bridge`) that receive `cache_dir`.
pub fn image_cache_dir_from_cache_root(cache_dir: &Path) -> PathBuf {
    cache_dir.join("art")
}

/// Legacy webOS cover cache path (`<cache>/covers`) superseded by `<cache>/art`.
pub fn legacy_covers_cache_dir(dirs: &AppDirs) -> PathBuf {
    dirs.cache.join("covers")
}

/// Migrates regular files from the legacy `<cache>/covers` directory into the
/// unified `<cache>/art` directory (`AppDirs::art_cache_dir()`), skipping
/// symlinks and removing `<cache>/covers` once empty.
pub fn migrate_legacy_covers_cache(dirs: &AppDirs) -> io::Result<usize> {
    let legacy = legacy_covers_cache_dir(dirs);
    let legacy_meta = match std::fs::symlink_metadata(&legacy) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };
    if legacy_meta.is_symlink() || !legacy_meta.is_dir() {
        return Ok(0);
    }

    let art = image_cache_dir(dirs);
    match std::fs::symlink_metadata(&art) {
        Ok(meta) if meta.is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "art cache directory is a symbolic link",
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&art)?;
        }
        Err(err) => return Err(err),
    }

    let mut migrated = 0_usize;
    for entry in std::fs::read_dir(&legacy)? {
        let entry = entry?;
        let src = entry.path();
        let meta = match std::fs::symlink_metadata(&src) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        if meta.is_symlink() || !meta.is_file() {
            continue;
        }
        let dest = art.join(entry.file_name());
        match std::fs::symlink_metadata(&dest) {
            Ok(_) => {
                // Destination already exists in unified `art` dir; remove duplicate.
                let _ = std::fs::remove_file(&src);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if std::fs::rename(&src, &dest).is_err() {
                    std::fs::copy(&src, &dest)?;
                    std::fs::remove_file(&src)?;
                }
                migrated += 1;
            }
            Err(err) => return Err(err),
        }
    }

    if let Ok(mut iter) = std::fs::read_dir(&legacy)
        && iter.next().is_none()
    {
        let _ = std::fs::remove_dir(&legacy);
    }

    Ok(migrated)
}

/// Play history file path (`<state>/history.json`), matching upstream [`AppDirs::history_file`].
/// User-customized TV remote keymap JSON (`<config>/keymap.json`).
pub fn keymap_file(dirs: &AppDirs) -> PathBuf {
    dirs.config.join("keymap.json")
}

/// Persisted scheduled track timer JSON (`<config>/scheduled_timer.json`).
pub fn scheduled_timer_file(dirs: &AppDirs) -> PathBuf {
    dirs.config.join("scheduled_timer.json")
}

pub fn history_file(dirs: &AppDirs) -> PathBuf {
    dirs.history_file()
}

/// Sealed credentials directory (`<state>/credentials`), matching upstream [`AppDirs::credentials_dir`].
pub fn credentials_dir(dirs: &AppDirs) -> PathBuf {
    dirs.credentials_dir()
}

/// Primary runtime log file path (`<state>/spotifast.log`), matching upstream [`AppDirs::log_file`].
pub fn logs_path(dirs: &AppDirs) -> PathBuf {
    dirs.log_file()
}

/// Crash-diagnostics ring-buffer log flushed by `log_server` (`$HOME/spotifast-last.log`).
pub fn last_run_log_path(home: Option<&Path>) -> PathBuf {
    let base = home.unwrap_or_else(|| Path::new(DEFAULT_APP_HOME));
    base.join(WEBOS_LAST_LOG_FILE)
}

/// Default local-music search roots on LG webOS 3.5:
/// 1. `$HOME/data/music` (app-private flash directory)
/// 2. `/media/internal/music` (TV internal media storage)
/// 3. `/tmp/usb` (mounted USB storage root)
pub fn default_local_files_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let base = home.unwrap_or_else(|| Path::new(DEFAULT_APP_HOME));
    vec![
        base.join("data").join("music"),
        PathBuf::from(WEBOS_INTERNAL_MUSIC_DIR),
        PathBuf::from(WEBOS_USB_MOUNT_ROOT),
    ]
}

/// Default local-music search roots derived from an existing [`AppDirs`].
pub fn default_local_files_dirs_for(dirs: &AppDirs) -> Vec<PathBuf> {
    vec![
        dirs.state.join("music"),
        PathBuf::from(WEBOS_INTERNAL_MUSIC_DIR),
        PathBuf::from(WEBOS_USB_MOUNT_ROOT),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirs_use_home_data_for_config_and_state_and_tmp_for_cache() {
        let dirs = dirs_from_home(Some(Path::new("/tmp/test-webos-app")));
        assert_eq!(dirs.config, PathBuf::from("/tmp/test-webos-app/data"));
        assert_eq!(dirs.state, PathBuf::from("/tmp/test-webos-app/data"));
        assert_eq!(dirs.cache, PathBuf::from(WEBOS_CACHE_DIR));
    }

    #[test]
    fn dirs_fall_back_to_default_app_home_when_unset() {
        let dirs = dirs_from_home(None);
        assert_eq!(dirs.config, PathBuf::from(DEFAULT_APP_HOME).join("data"));
        assert_eq!(dirs.state, dirs.config);
        assert_eq!(dirs.cache, PathBuf::from(WEBOS_CACHE_DIR));
    }

    #[test]
    fn helper_paths_match_upstream_app_dirs_and_webos_layout() {
        let home = Path::new("/tmp/test-webos-app");
        let dirs = dirs_from_home(Some(home));
        assert_eq!(
            audio_cache_dir(&dirs),
            PathBuf::from(WEBOS_CACHE_DIR).join("audio")
        );
        assert_eq!(
            image_cache_dir(&dirs),
            PathBuf::from(WEBOS_CACHE_DIR).join("art")
        );
        assert_eq!(art_cache_dir(&dirs), image_cache_dir(&dirs));
        assert_eq!(
            image_cache_dir_from_cache_root(Path::new(WEBOS_CACHE_DIR)),
            image_cache_dir(&dirs)
        );
        assert_eq!(
            history_file(&dirs),
            PathBuf::from("/tmp/test-webos-app/data/history.json")
        );
        assert_eq!(
            credentials_dir(&dirs),
            PathBuf::from("/tmp/test-webos-app/data/credentials")
        );
        assert_eq!(
            logs_path(&dirs),
            PathBuf::from("/tmp/test-webos-app/data/spotifast.log")
        );
        assert_eq!(
            last_run_log_path(Some(home)),
            PathBuf::from("/tmp/test-webos-app/spotifast-last.log")
        );
        assert_eq!(
            last_run_log_path(None),
            PathBuf::from(DEFAULT_APP_HOME).join(WEBOS_LAST_LOG_FILE)
        );
    }

    #[test]
    fn default_local_files_dirs_include_app_music_internal_and_usb() {
        let home = Path::new("/tmp/test-webos-app");
        let dirs = dirs_from_home(Some(home));
        let expected = vec![
            PathBuf::from("/tmp/test-webos-app/data/music"),
            PathBuf::from(WEBOS_INTERNAL_MUSIC_DIR),
            PathBuf::from(WEBOS_USB_MOUNT_ROOT),
        ];
        assert_eq!(default_local_files_dirs(Some(home)), expected);
        assert_eq!(default_local_files_dirs_for(&dirs), expected);
    }
}
