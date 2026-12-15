//! Application directories for LG webOS 3.5.
//!
//! Persistent config and state live under `$HOME/data` (inside the app's
//! installation data directory), while ephemeral caches live under
//! `/tmp/rocks.spotifast.app/cache`.

use std::path::{Path, PathBuf};

use crate::paths::AppDirs;

pub const DEFAULT_APP_HOME: &str =
    "/media/developer/apps/usr/palm/applications/rocks.spotifast.app";
pub const WEBOS_CACHE_DIR: &str = "/tmp/rocks.spotifast.app/cache";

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
}
