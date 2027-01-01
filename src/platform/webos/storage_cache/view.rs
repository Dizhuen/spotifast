use super::*;
use std::path::PathBuf;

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
