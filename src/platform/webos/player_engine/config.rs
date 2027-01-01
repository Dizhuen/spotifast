use super::*;

/// Maps a numeric bitrate in kbps to `librespot`'s [`Bitrate`], matching
/// upstream `src/player.rs` verbatim (96 -> 96, 160 -> 160, everything else -> 320).
pub fn map_bitrate(bitrate_kbps: u16) -> Bitrate {
    match bitrate_kbps {
        96 => Bitrate::Bitrate96,
        160 => Bitrate::Bitrate160,
        _ => Bitrate::Bitrate320,
    }
}

/// Normalizes an arbitrary bitrate setting to the canonical kbps value used by
/// `librespot` (`96`, `160`, or `320`).
pub fn canonical_bitrate_kbps(bitrate_kbps: u16) -> u16 {
    match bitrate_kbps {
        96 => 96,
        160 => 160,
        _ => 320,
    }
}

/// Converts a `librespot` / Spotify Connect `u16` volume (`0..=65535`) to an
/// integer percentage (`0..=100`).
pub fn volume_u16_to_percent(volume: u16) -> u8 {
    let scaled = (u32::from(volume) * 100 + u32::from(u16::MAX) / 2) / u32::from(u16::MAX);
    scaled.min(100) as u8
}

/// Converts an integer volume percentage (`0..=100`, clamped) to a `librespot`
/// `u16` volume (`0..=65535`).
pub fn percent_to_volume_u16(percent: u8) -> u16 {
    let clamped = u32::from(percent.min(100));
    let scaled = (clamped * u32::from(u16::MAX) + 50) / 100;
    scaled.min(u32::from(u16::MAX)) as u16
}

/// Audio quality tier shared across `librespot` and Spotify Soloist settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioQuality {
    /// 96 kbps Ogg Vorbis (Soloist level 2).
    Low,
    /// 160 kbps Ogg Vorbis (Soloist level 3).
    Normal,
    /// 320 kbps Ogg Vorbis (Soloist level 4).
    #[default]
    VeryHigh,
    /// Lossless FLAC (Soloist level 5; gracefully maps to 320 kbps on `librespot`).
    Lossless,
}

impl AudioQuality {
    pub fn from_bitrate_kbps(bitrate_kbps: u16) -> Self {
        match bitrate_kbps {
            96 => Self::Low,
            160 => Self::Normal,
            _ => Self::VeryHigh,
        }
    }

    pub fn from_soloist_level(level: u8) -> Option<Self> {
        match level {
            2 => Some(Self::Low),
            3 => Some(Self::Normal),
            4 => Some(Self::VeryHigh),
            5 => Some(Self::Lossless),
            _ => None,
        }
    }

    pub fn soloist_level(self) -> u8 {
        match self {
            Self::Low => 2,
            Self::Normal => 3,
            Self::VeryHigh => 4,
            Self::Lossless => 5,
        }
    }

    pub fn effective_librespot_bitrate_kbps(self) -> u16 {
        match self {
            Self::Low => 96,
            Self::Normal => 160,
            Self::VeryHigh | Self::Lossless => 320,
        }
    }

    pub fn librespot_bitrate(self) -> Bitrate {
        map_bitrate(self.effective_librespot_bitrate_kbps())
    }
}

/// Active or requested playback backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackBackend {
    #[default]
    Librespot,
    Soloist,
}

/// Configuration for [`WebOsPlaybackEngine`], matching upstream `src/player.rs`.
#[derive(Clone)]
pub struct EngineConfig {
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub normalisation: bool,
    pub normalisation_type: NormalisationType,
    pub normalisation_method: NormalisationMethod,
    pub normalisation_pregain_db: f64,
    pub autoplay: bool,
    pub gapless: bool,
    pub audio_cache_dir: Option<PathBuf>,
    pub audio_cache_limit: Option<u64>,
    pub local_files: Option<PathBuf>,
    pub extra_local_file_dirs: Vec<PathBuf>,
    pub storage_cache: Option<Arc<Mutex<AudioCacheManager>>>,
    pub initial_volume: u16,
    pub volume_dir: Option<PathBuf>,
    pub seek_debounce: Duration,
    pub eq: SharedEq,
}

impl fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineConfig")
            .field("device_name", &self.device_name)
            .field("bitrate_kbps", &self.bitrate_kbps)
            .field("normalisation", &self.normalisation)
            .field("normalisation_type", &self.normalisation_type)
            .field("normalisation_method", &self.normalisation_method)
            .field("normalisation_pregain_db", &self.normalisation_pregain_db)
            .field("autoplay", &self.autoplay)
            .field("gapless", &self.gapless)
            .field("audio_cache_dir", &self.audio_cache_dir)
            .field("audio_cache_limit", &self.audio_cache_limit)
            .field("local_files", &self.local_files)
            .field("extra_local_file_dirs", &self.extra_local_file_dirs)
            .field("has_storage_cache", &self.storage_cache.is_some())
            .field("initial_volume", &self.initial_volume)
            .field("volume_dir", &self.volume_dir)
            .field("seek_debounce", &self.seek_debounce)
            .finish()
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        let defaults = PlayerConfig::default();
        Self {
            device_name: DEFAULT_DEVICE_NAME.to_string(),
            bitrate_kbps: 320,
            normalisation: true,
            normalisation_type: NormalisationType::Auto,
            normalisation_method: NormalisationMethod::Dynamic,
            normalisation_pregain_db: defaults.normalisation_pregain_db,
            autoplay: true,
            gapless: true,
            audio_cache_dir: None,
            audio_cache_limit: None,
            local_files: None,
            extra_local_file_dirs: Vec::new(),
            storage_cache: None,
            initial_volume: u16::MAX,
            volume_dir: None,
            seek_debounce: DEFAULT_SEEK_DEBOUNCE,
            eq: eq::shared(),
        }
    }
}

impl EngineConfig {
    /// Stable Spotify Connect device ID derived from SHA-1 of `device_name`,
    /// matching upstream `src/player.rs`.
    pub fn device_id(&self) -> String {
        hex_encode(&Sha1::digest(self.device_name.as_bytes()))
    }

    /// Maps `bitrate_kbps` to `librespot`'s [`Bitrate`].
    pub fn bitrate(&self) -> Bitrate {
        map_bitrate(self.bitrate_kbps)
    }

    /// Collects all configured local-file directories (`local_files` + `extra_local_file_dirs`).
    pub fn local_file_directories(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self.local_files.iter().cloned().collect();
        for dir in &self.extra_local_file_dirs {
            if !dirs.contains(dir) {
                dirs.push(dir.clone());
            }
        }
        dirs
    }

    /// Attaches additional local-file scan directories for `librespot` local playback.
    pub fn with_local_files_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.extra_local_file_dirs = dirs;
        self
    }

    /// Attaches a quota-managed [`AudioCacheManager`] from `storage_cache.rs`.
    pub fn with_storage_cache(mut self, manager: Arc<Mutex<AudioCacheManager>>) -> Self {
        self.storage_cache = Some(manager);
        self
    }

    /// Opens `librespot_core::cache::Cache` with in-memory credentials, preferring
    /// any attached [`AudioCacheManager`] and falling back to [`Cache::new`].
    pub fn open_cache(&self) -> Result<Cache> {
        if let Some(manager) = &self.storage_cache {
            let guard = lock_unpoisoned(manager);
            if let Some(cache) = guard
                .make_librespot_cache()
                .context("unable to open quota-managed webOS playback cache")?
            {
                return Ok(cache.with_memory_credentials());
            }
        }
        Cache::new(
            None,
            self.volume_dir.as_deref(),
            self.audio_cache_dir.as_deref(),
            self.audio_cache_limit,
        )
        .map(Cache::with_memory_credentials)
        .context("unable to open the webOS playback cache")
    }

    /// Constructs `librespot`'s [`PlayerConfig`] with exact upstream defaults
    /// and configured ReplayGain / normalization parameters.
    pub fn build_player_config(
        &self,
        normalisation_report: Option<Arc<AtomicU64>>,
    ) -> PlayerConfig {
        let defaults = PlayerConfig::default();
        PlayerConfig {
            bitrate: self.bitrate(),
            gapless: self.gapless,
            passthrough: false,
            normalisation: self.normalisation,
            normalisation_type: self.normalisation_type,
            normalisation_method: self.normalisation_method,
            normalisation_report,
            normalisation_pregain_db: self.normalisation_pregain_db,
            normalisation_threshold_dbfs: defaults.normalisation_threshold_dbfs,
            normalisation_attack_cf: defaults.normalisation_attack_cf,
            normalisation_release_cf: defaults.normalisation_release_cf,
            normalisation_knee_db: defaults.normalisation_knee_db,
            local_file_directories: self.local_file_directories(),
            position_update_interval: Some(POSITION_UPDATE_INTERVAL),
            ..defaults
        }
    }

    /// Constructs `librespot_connect`'s [`ConnectConfig`] advertising this LG
    /// webOS TV as [`DeviceType::Tv`] with software volume control enabled.
    pub fn build_connect_config(&self) -> ConnectConfig {
        ConnectConfig {
            name: self.device_name.clone(),
            device_type: DeviceType::Tv,
            initial_volume: self.initial_volume,
            disable_volume: false,
            volume_steps: DEFAULT_VOLUME_STEPS,
            emit_set_queue_events: true,
            ..ConnectConfig::default()
        }
    }

    /// Constructs `librespot_core`'s [`SessionConfig`] with stable device ID
    /// and configured autoplay preference.
    pub fn build_session_config(&self, proxy: Option<reqwest::Url>) -> SessionConfig {
        SessionConfig {
            device_id: self.device_id(),
            autoplay: Some(self.autoplay),
            proxy,
            ..SessionConfig::default()
        }
    }

    /// Constructs `librespot`'s [`MixerConfig`] using the upstream cubic curve
    /// across `VolumeCtrl::DEFAULT_DB_RANGE` (60 dB).
    pub fn build_mixer_config(&self) -> MixerConfig {
        MixerConfig {
            volume_ctrl: VolumeCtrl::Cubic(VolumeCtrl::DEFAULT_DB_RANGE),
            ..MixerConfig::default()
        }
    }

    /// Instantiates `librespot`'s `SoftMixer` with [`Self::build_mixer_config`].
    pub fn build_soft_mixer(&self) -> Result<Arc<dyn Mixer>> {
        let mixer_builder =
            mixer::find(Some("softvol")).ok_or_else(|| anyhow!("soft volume mixer missing"))?;
        let mixer = mixer_builder(self.build_mixer_config())
            .context("unable to create the soft volume mixer")?;
        mixer.set_volume(self.initial_volume);
        Ok(mixer)
    }
}
