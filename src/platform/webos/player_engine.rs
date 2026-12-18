//! Full LG webOS 3.5 playback engine built on `librespot` with Spotify Soloist
//! parity and automatic fallback.
//!
//! Mirrors upstream `src/player.rs` and `src/soloist/` while honoring webOS 3.5
//! ARMv7 softfp constraints:
//! - Audio output routes exclusively through [`crate::platform::webos::audio::WebOsAudioSink`]
//!   (no desktop crates such as `fastframe-audio`, `rodio`, `pipewire`, `zbus`, or `eframe`).
//! - Spotify Connect advertises [`DeviceType::Tv`] with software volume control.
//! - Spawns a live async `Player::get_player_event_channel()` consumer task that
//!   filters stale `play_request_id` events, folds [`PlayerEvent`]s into
//!   [`LocalState`], and drives [`GaplessQueueController`] + sink hooks.
//! - True gapless transitions keep the audio sink and DSP chain continuous across
//!   natural track boundaries (`mark_track_boundary`) while reserving sink flushes
//!   (`flush_for_seek`) for manual skip/seek.
//! - Spotify Soloist reports `supported() == false` and returns
//!   `Err(SoloistFailure::Unsupported)` honestly on webOS 3.5, with
//!   [`SoloistFallbackRouter`] routing playback transparently to `librespot`.

use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use librespot_connect::{
    ConnectConfig, LoadContextOptions, LoadRequest, LoadRequestOptions, Options, PlaybackSnapshot,
    PlayingTrack, Spirc,
};
use librespot_core::{
    SpotifyUri,
    authentication::Credentials,
    cache::Cache,
    config::{DeviceType, SessionConfig},
    session::Session,
};
use librespot_metadata::audio::{AudioItem, UniqueFields};
use librespot_playback::{
    audio_backend::{Sink, SinkResult},
    config::{Bitrate, NormalisationMethod, NormalisationType, PlayerConfig, VolumeCtrl},
    convert::Converter,
    decoder::AudioPacket,
    mixer::{self, Mixer, MixerConfig, NoOpVolume, VolumeGetter},
    player::{Player, PlayerEvent},
};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tokio::sync::mpsc;

use crate::eq::{self, SharedEq};
use crate::platform::webos::audio::{
    AudioErrorHook, AudioFocusController, AudioRingBuffer, WebOsAudioOutput, WebOsAudioSink,
};
use crate::platform::webos::storage_cache::{AudioCacheManager, EvictionReport};

/// Upstream engine error message when Spotify refuses an audio decryption key.
pub const AUDIO_KEY_REFUSED: &str = "Spotify refused the audio key. Try again later";

/// Default Spotify Connect device name on LG webOS TVs.
pub const DEFAULT_DEVICE_NAME: &str = "Spotifast webOS TV";

/// Default Spotify Connect volume step count (matches upstream `src/player.rs`).
pub const DEFAULT_VOLUME_STEPS: u16 = 64;

/// Default periodic position update interval emitted by `librespot`.
pub const POSITION_UPDATE_INTERVAL: Duration = Duration::from_secs(1);

/// Valid Spotify Soloist quality enumeration levels (matches upstream `soloist::quality::LEVELS`).
pub const SOLOIST_QUALITY_LEVELS: [u8; 4] = crate::soloist::quality::LEVELS;

/// Maximum quiet duration while playing/loading before the stall watchdog triggers (upstream: 7s).
pub const STALL_AFTER: Duration = Duration::from_secs(7);

/// Interrupt fade duration applied on manual skip/load (upstream: 50ms).
pub const INTERRUPT_FADE: Duration = Duration::from_millis(50);

/// Default debounce window for coalescing rapid remote-control seek events.
pub const DEFAULT_SEEK_DEBOUNCE: Duration = Duration::from_millis(150);

/// Initial exponential backoff delay for automatic reconnect.
pub const RECONNECT_INITIAL_BACKOFF: Duration = Duration::from_secs(1);

/// Maximum exponential backoff delay for automatic reconnect.
pub const RECONNECT_MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Callback notified whenever [`LocalState`] changes from the async event loop.
pub type StateNotify = Arc<dyn Fn(LocalState) + Send + Sync>;

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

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

/// High-level playback transport state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Playback {
    #[default]
    Stopped,
    Loading,
    Playing,
    Paused,
}

/// Track/context repeat mode, matching upstream `src/player.rs`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    #[default]
    Off,
    Context,
    Track,
}

impl RepeatMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Context,
            Self::Context => Self::Track,
            Self::Track => Self::Off,
        }
    }

    pub fn api_name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Context => "context",
            Self::Track => "track",
        }
    }

    pub fn from_api(name: &str) -> Self {
        match name {
            "context" => Self::Context,
            "track" => Self::Track,
            _ => Self::Off,
        }
    }
}

/// O(1)-cloneable shared URI list backing [`LocalState`] queue snapshots.
///
/// Derefs to `[String]` and implements `IntoIterator` for `&SharedUriList` so
/// callers iterating `&state.queue_next_uris` / `&state.queue_prev_uris` keep
/// zero-allocation clones without any interface changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedUriList(Arc<Vec<String>>);

impl Default for SharedUriList {
    fn default() -> Self {
        static EMPTY: std::sync::OnceLock<Arc<Vec<String>>> = std::sync::OnceLock::new();
        Self(Arc::clone(EMPTY.get_or_init(|| Arc::new(Vec::new()))))
    }
}

impl From<Vec<String>> for SharedUriList {
    fn from(uris: Vec<String>) -> Self {
        if uris.is_empty() {
            Self::default()
        } else {
            Self(Arc::new(uris))
        }
    }
}

impl std::ops::Deref for SharedUriList {
    type Target = [String];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> IntoIterator for &'a SharedUriList {
    type Item = &'a String;
    type IntoIter = std::slice::Iter<'a, String>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl PartialEq<Vec<String>> for SharedUriList {
    fn eq(&self, other: &Vec<String>) -> bool {
        self.0.as_slice() == other.as_slice()
    }
}

impl PartialEq<Vec<&str>> for SharedUriList {
    fn eq(&self, other: &Vec<&str>) -> bool {
        self.0.len() == other.len()
            && self
                .0
                .iter()
                .zip(other.iter())
                .all(|(a, b)| a.as_str() == *b)
    }
}

/// Snapshot of local playback state folded from `librespot` [`PlayerEvent`]s.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalState {
    pub playback: Playback,
    pub playing: bool,
    pub loading: bool,
    pub loading_uri: Option<String>,
    pub track_uri: Option<String>,
    pub track_name: String,
    pub artist_names: Vec<String>,
    pub album_name: String,
    pub duration_ms: u32,
    pub position_ms: u32,
    pub position_updated_at: Option<Instant>,
    pub volume: u16,
    pub shuffle: bool,
    pub repeat_track: bool,
    pub repeat_context: bool,
    pub bitrate_kbps: u16,
    pub normalisation_enabled: bool,
    pub normalisation_type: NormalisationType,
    pub normalisation_method: NormalisationMethod,
    pub normalisation_pregain_db: f64,
    pub gapless_enabled: bool,
    pub preloaded_uri: Option<String>,
    pub session_connected: bool,
    pub username: String,
    pub active_client: String,
    pub active_device_id: Option<String>,
    pub autoplay_enabled: bool,
    pub filter_explicit_content: bool,
    pub play_request_id: Option<u64>,
    pub last_error: Option<String>,
    pub is_local_track: bool,
    pub stalled: bool,
    pub active_backend: PlaybackBackend,
    pub track_sequence: u64,
    pub seek_sequence: u64,
    pub replay_pending: bool,
    pub queue_context_uri: String,
    pub queue_current_uri: Option<String>,
    pub queue_next_uris: SharedUriList,
    pub queue_prev_uris: SharedUriList,
    pub queue_sequence: u64,
}

impl Default for LocalState {
    fn default() -> Self {
        let defaults = PlayerConfig::default();
        Self {
            playback: Playback::Stopped,
            playing: false,
            loading: false,
            loading_uri: None,
            track_uri: None,
            track_name: String::new(),
            artist_names: Vec::new(),
            album_name: String::new(),
            duration_ms: 0,
            position_ms: 0,
            position_updated_at: None,
            volume: u16::MAX,
            shuffle: false,
            repeat_track: false,
            repeat_context: false,
            bitrate_kbps: 320,
            normalisation_enabled: true,
            normalisation_type: NormalisationType::Auto,
            normalisation_method: NormalisationMethod::Dynamic,
            normalisation_pregain_db: defaults.normalisation_pregain_db,
            gapless_enabled: true,
            preloaded_uri: None,
            session_connected: false,
            username: String::new(),
            active_client: String::new(),
            active_device_id: None,
            autoplay_enabled: true,
            filter_explicit_content: false,
            play_request_id: None,
            last_error: None,
            is_local_track: false,
            stalled: false,
            active_backend: PlaybackBackend::Librespot,
            track_sequence: 0,
            seek_sequence: 0,
            replay_pending: false,
            queue_context_uri: String::new(),
            queue_current_uri: None,
            queue_next_uris: SharedUriList::default(),
            queue_prev_uris: SharedUriList::default(),
            queue_sequence: 0,
        }
    }
}

impl LocalState {
    pub fn from_config(config: &EngineConfig) -> Self {
        Self {
            volume: config.initial_volume,
            bitrate_kbps: canonical_bitrate_kbps(config.bitrate_kbps),
            normalisation_enabled: config.normalisation,
            normalisation_type: config.normalisation_type,
            normalisation_method: config.normalisation_method,
            normalisation_pregain_db: config.normalisation_pregain_db,
            gapless_enabled: config.gapless,
            autoplay_enabled: config.autoplay,
            active_backend: PlaybackBackend::Librespot,
            ..Self::default()
        }
    }

    pub fn repeat_mode(&self) -> RepeatMode {
        if self.repeat_track {
            RepeatMode::Track
        } else if self.repeat_context {
            RepeatMode::Context
        } else {
            RepeatMode::Off
        }
    }

    pub fn set_repeat_mode(&mut self, mode: RepeatMode) {
        self.repeat_track = mode == RepeatMode::Track;
        self.repeat_context = mode == RepeatMode::Context;
    }

    pub fn volume_percent(&self) -> u8 {
        volume_u16_to_percent(self.volume)
    }

    /// Computes live interpolated playback position at `now`, clamped to
    /// `duration_ms` when known and frozen whenever playback is not `Playing`.
    pub fn effective_position_ms(&self, now: Instant) -> u32 {
        match (self.playing, self.playback, self.position_updated_at) {
            (true, Playback::Playing, Some(updated_at)) => {
                let elapsed = now
                    .saturating_duration_since(updated_at)
                    .as_millis()
                    .min(u128::from(u32::MAX)) as u32;
                let limit = if self.duration_ms > 0 {
                    self.duration_ms.max(self.position_ms)
                } else {
                    u32::MAX
                };
                self.position_ms.saturating_add(elapsed).min(limit)
            }
            _ => self.position_ms,
        }
    }

    /// Live interpolated playback position at `Instant::now()`.
    pub fn position_now(&self) -> u32 {
        self.effective_position_ms(Instant::now())
    }

    /// Returns `true` if `event` belongs to a superseded `play_request_id` and
    /// must be ignored (matching `upstream/src/player.rs:1287-1299`).
    pub fn is_stale_event(&self, event: &PlayerEvent) -> bool {
        if matches!(event, PlayerEvent::PlayRequestIdChanged { .. }) {
            return false;
        }
        matches!(
            (self.play_request_id, event.get_play_request_id()),
            (Some(current), Some(incoming)) if current != incoming
        )
    }

    /// Folds any [`PlayerEvent`] variant into [`LocalState`], ignoring events
    /// from superseded `play_request_id`s. Returns `true` if the state changed.
    pub fn apply_player_event(&mut self, event: &PlayerEvent, now: Instant) -> bool {
        if self.is_stale_event(event) {
            return false;
        }
        match event {
            PlayerEvent::PlayRequestIdChanged { play_request_id } => {
                set_if_changed(&mut self.play_request_id, Some(*play_request_id))
            }
            PlayerEvent::Stopped { .. } => {
                // During a seamless crossfade handoff, librespot emits a transient Stopped for
                // the outgoing track right before Loading/TrackChanged for Track B. Preserve
                // playing/position state so the UI never flickers to Paused 0:00 and the stall
                // watchdog stays armed.
                if super::audio::is_crossfade_capturing_or_ready()
                    || super::audio::is_crossfade_active()
                {
                    return false;
                }
                let mut changed = set_if_changed(&mut self.playback, Playback::Stopped);
                changed |= set_if_changed(&mut self.playing, false);
                changed |= set_if_changed(&mut self.loading, false);
                changed |= set_if_changed(&mut self.loading_uri, None);
                changed |= set_if_changed(&mut self.position_ms, 0);
                changed |= set_if_changed(&mut self.position_updated_at, None);
                changed
            }
            PlayerEvent::Loading {
                track_id,
                position_ms,
                ..
            } => {
                let incoming_uri = track_id.to_uri();
                let same_or_none = self.track_uri.is_none()
                    || self.track_uri.as_deref() == Some(incoming_uri.as_str());
                let mut changed = if self.playback == Playback::Stopped {
                    set_if_changed(&mut self.playback, Playback::Loading)
                } else {
                    false
                };
                changed |= set_if_changed(&mut self.loading, true);
                changed |= set_if_changed(&mut self.loading_uri, Some(incoming_uri));
                // Do not overwrite the outgoing track's clock with 0 ms while preloading /
                // crossfading into a different track; wait for TrackChanged / Playing.
                if same_or_none {
                    changed |= set_if_changed(&mut self.position_ms, *position_ms);
                    changed |= set_if_changed(&mut self.position_updated_at, None);
                }
                changed |= set_if_changed(&mut self.last_error, None);
                changed
            }
            PlayerEvent::Preloading { track_id } => {
                set_if_changed(&mut self.preloaded_uri, Some(track_id.to_uri()))
            }
            PlayerEvent::Playing {
                track_id,
                position_ms,
                ..
            } => {
                let uri = track_id.to_uri();
                if self.track_uri.is_none() {
                    self.is_local_track = uri.starts_with("spotify:local:");
                    self.track_uri = Some(uri);
                }
                self.playback = Playback::Playing;
                self.playing = true;
                self.position_ms = *position_ms;
                self.position_updated_at = Some(now);
                self.loading = false;
                self.loading_uri = None;
                self.last_error = None;
                if std::mem::take(&mut self.replay_pending) {
                    self.seek_sequence = self.seek_sequence.wrapping_add(1);
                }
                true
            }
            PlayerEvent::Paused { position_ms, .. } => {
                let mut changed = set_if_changed(&mut self.playback, Playback::Paused);
                changed |= set_if_changed(&mut self.playing, false);
                changed |= set_if_changed(&mut self.loading, false);
                changed |= set_if_changed(&mut self.loading_uri, None);
                changed |= set_if_changed(&mut self.position_ms, *position_ms);
                changed |= set_if_changed(&mut self.position_updated_at, None);
                if std::mem::take(&mut self.replay_pending) {
                    self.seek_sequence = self.seek_sequence.wrapping_add(1);
                    changed = true;
                }
                changed
            }
            PlayerEvent::TimeToPreloadNextTrack { .. } => false,
            PlayerEvent::EndOfTrack { .. } => {
                // Keep `playing` intact when a preloaded track is ready for a
                // seamless gapless boundary; only freeze the clock until the
                // next `Playing` or `Stopped` arrives.
                set_if_changed(&mut self.position_updated_at, None)
            }
            PlayerEvent::Unavailable { track_id, .. } => {
                let mut changed = set_if_changed(
                    &mut self.last_error,
                    Some(format!("This item isn't available: {}", track_id.to_uri())),
                );
                changed |= set_if_changed(&mut self.loading, false);
                changed |= set_if_changed(&mut self.loading_uri, None);
                changed
            }
            PlayerEvent::AudioKeyUnavailable { .. } => {
                let mut changed =
                    set_if_changed(&mut self.last_error, Some(AUDIO_KEY_REFUSED.to_string()));
                changed |= set_if_changed(&mut self.loading, false);
                changed |= set_if_changed(&mut self.loading_uri, None);
                changed
            }
            PlayerEvent::VolumeChanged { volume } => set_if_changed(&mut self.volume, *volume),
            PlayerEvent::PositionCorrection { position_ms, .. }
            | PlayerEvent::PositionChanged { position_ms, .. } => {
                self.position_ms = *position_ms;
                if self.playing && self.playback == Playback::Playing {
                    self.position_updated_at = Some(now);
                }
                true
            }
            PlayerEvent::Seeked { position_ms, .. } => {
                let clamped = if self.duration_ms > 0 {
                    (*position_ms).min(self.duration_ms)
                } else {
                    *position_ms
                };
                self.position_ms = clamped;
                if self.playing && self.playback == Playback::Playing {
                    self.position_updated_at = Some(now);
                }
                self.seek_sequence = self.seek_sequence.wrapping_add(1);
                true
            }
            PlayerEvent::TrackChanged { audio_item } => {
                self.apply_audio_item(audio_item);
                true
            }
            PlayerEvent::SessionConnected { user_name, .. } => {
                let mut changed = set_if_changed(&mut self.session_connected, true);
                changed |= set_if_changed(&mut self.username, user_name.clone());
                changed
            }
            // Match upstream `src/player.rs:1661-1664`: in librespot this event
            // means the Connect device became inactive (e.g. another device took
            // over), NOT that the Spotify session died. Only clear `active_client`
            // and pause active local playback state while preserving `session_connected`.
            PlayerEvent::SessionDisconnected { .. } => {
                let mut changed = set_if_changed(&mut self.active_client, String::new());
                if self.playing {
                    changed |= set_if_changed(&mut self.playing, false);
                    changed |= set_if_changed(&mut self.playback, Playback::Paused);
                    changed |= set_if_changed(&mut self.position_updated_at, None);
                }
                changed
            }
            PlayerEvent::SessionClientChanged { client_name, .. } => {
                set_if_changed(&mut self.active_client, client_name.clone())
            }
            PlayerEvent::ShuffleChanged { shuffle } => set_if_changed(&mut self.shuffle, *shuffle),
            PlayerEvent::RepeatChanged { context, track } => {
                let mut changed = set_if_changed(&mut self.repeat_context, *context);
                changed |= set_if_changed(&mut self.repeat_track, *track);
                changed
            }
            PlayerEvent::AutoPlayChanged { auto_play } => {
                set_if_changed(&mut self.autoplay_enabled, *auto_play)
            }
            PlayerEvent::FilterExplicitContentChanged { filter } => {
                set_if_changed(&mut self.filter_explicit_content, *filter)
            }
            PlayerEvent::SetQueue {
                context_uri,
                current_track,
                next_tracks,
                prev_tracks,
            } => {
                let cur = current_track.as_ref().map(|t| t.uri.clone());
                let next: Vec<String> = next_tracks.iter().map(|t| t.uri.clone()).collect();
                let prev: Vec<String> = prev_tracks.iter().map(|t| t.uri.clone()).collect();
                let mut changed = set_if_changed(&mut self.queue_context_uri, context_uri.clone());
                changed |= set_if_changed(&mut self.queue_current_uri, cur);
                if &*self.queue_next_uris != next.as_slice() {
                    self.queue_next_uris = SharedUriList::from(next);
                    changed = true;
                }
                if &*self.queue_prev_uris != prev.as_slice() {
                    self.queue_prev_uris = SharedUriList::from(prev);
                    changed = true;
                }
                if changed {
                    self.queue_sequence = self.queue_sequence.wrapping_add(1);
                }
                changed
            }
        }
    }

    fn apply_audio_item(&mut self, item: &AudioItem) {
        let (artist_names, album_name, is_local_track) = match &item.unique_fields {
            UniqueFields::Track { artists, album, .. } => (
                artists.iter().map(|artist| artist.name.clone()).collect(),
                album.clone(),
                item.uri.starts_with("spotify:local:"),
            ),
            UniqueFields::Episode { show_name, .. } => {
                (vec![show_name.clone()], show_name.clone(), false)
            }
            UniqueFields::Local { artists, album, .. } => (
                artists.iter().cloned().collect(),
                album.clone().unwrap_or_default(),
                true,
            ),
        };

        let uri_changed = self.track_uri.as_deref() != Some(item.uri.as_str());
        self.replay_pending = !uri_changed;
        if self.preloaded_uri.as_deref() == Some(item.uri.as_str()) {
            self.preloaded_uri = None;
        }
        if uri_changed {
            // Clear the previous track's tail position immediately so callers
            // polling between TrackChanged and the first Playing event never
            // see the new track at the old track's end-of-song position (which
            // could otherwise falsely trigger an immediate second crossfade).
            self.position_ms = 0;
            self.position_updated_at = None;
        }
        self.track_uri = Some(item.uri.clone());
        self.track_name = item.name.clone();
        self.artist_names = artist_names;
        self.album_name = album_name;
        self.duration_ms = item.duration_ms;
        self.is_local_track = is_local_track;
        self.last_error = None;
        self.track_sequence = self.track_sequence.wrapping_add(1);
    }
}

fn set_if_changed<T: PartialEq>(target: &mut T, value: T) -> bool {
    if *target == value {
        false
    } else {
        *target = value;
        true
    }
}

/// Distinguishes seamless gapless track boundaries from manual interruptions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionKind {
    /// Natural end-of-track promotion of a preloaded track; keeps DSP & sink continuous.
    GaplessNatural,
    /// Manual skip, previous, seek, or explicit load; flushes sink and triggers fade.
    ManualInterrupt,
}

/// Action produced by [`GaplessQueueController`] on queue or player boundary events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GaplessAction {
    /// Issue `Player::preload` for the upcoming track URI.
    Preload(String),
    /// Promote the next track seamlessly without resetting the sink.
    /// `was_preloaded` is `true` when `Player::preload` already buffered it;
    /// when `false`, a standalone `Player` should fall back to `Player::load`.
    AdvanceGapless { uri: String, was_preloaded: bool },
    /// Load a track fresh (with explicit start offset and transition semantics).
    LoadFresh {
        uri: String,
        start_ms: u32,
        transition: TransitionKind,
    },
    /// Queue has no further playable tracks under the active repeat mode.
    QueueExhausted,
}

/// Explicit gapless queue and preload state machine.
///
/// Tracks queue order, unavailable-track skipping, repeat/shuffle semantics,
/// and distinguishes natural gapless boundaries (`sink_resets` unchanged) from
/// manual skip/seek transitions (`sink_resets` incremented).
#[derive(Clone, Debug, Default)]
pub struct GaplessQueueController {
    queue: Vec<String>,
    current_index: Option<usize>,
    unavailable: HashSet<String>,
    preloaded_uri: Option<String>,
    /// Tracks the URI just promoted by `on_end_of_track()` so a subsequent
    /// `TrackChanged` for the same URI is accurately classified as
    /// [`TransitionKind::GaplessNatural`] without double-counting.
    last_gapless_promoted_uri: Option<String>,
    shuffle: bool,
    shuffle_order: Vec<usize>,
    repeat_mode: RepeatMode,
    gapless_enabled: bool,
    gapless_transitions: u64,
    sink_resets: u64,
}

impl GaplessQueueController {
    pub fn new(gapless_enabled: bool) -> Self {
        Self {
            gapless_enabled,
            ..Self::default()
        }
    }

    pub fn set_queue(&mut self, uris: Vec<String>, start_index: usize) {
        self.queue = uris;
        self.current_index = if self.queue.is_empty() {
            None
        } else {
            Some(start_index.min(self.queue.len() - 1))
        };
        self.unavailable.clear();
        self.preloaded_uri = None;
        self.last_gapless_promoted_uri = None;
        self.rebuild_shuffle_order();
    }

    pub fn enqueue(&mut self, uri: String) {
        self.queue.push(uri);
        if self.current_index.is_none() {
            self.current_index = Some(0);
        }
        self.rebuild_shuffle_order();
    }

    pub fn queue(&self) -> &[String] {
        &self.queue
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn current_uri(&self) -> Option<&str> {
        self.current_index
            .and_then(|idx| self.queue.get(idx))
            .map(String::as_str)
    }

    pub fn preloaded_uri(&self) -> Option<&str> {
        self.preloaded_uri.as_deref()
    }

    pub fn gapless_transitions(&self) -> u64 {
        self.gapless_transitions
    }

    pub fn sink_resets(&self) -> u64 {
        self.sink_resets
    }

    pub fn set_gapless(&mut self, enabled: bool) {
        self.gapless_enabled = enabled;
        if !enabled {
            self.preloaded_uri = None;
            self.last_gapless_promoted_uri = None;
        }
    }

    pub fn set_repeat(&mut self, mode: RepeatMode) {
        self.repeat_mode = mode;
    }

    pub fn set_shuffle(&mut self, enabled: bool) {
        if self.shuffle != enabled {
            self.shuffle = enabled;
            self.rebuild_shuffle_order();
        }
    }

    pub fn mark_unavailable(&mut self, uri: &str) {
        self.unavailable.insert(uri.to_string());
        if self.preloaded_uri.as_deref() == Some(uri) {
            self.preloaded_uri = None;
        }
        if self.last_gapless_promoted_uri.as_deref() == Some(uri) {
            self.last_gapless_promoted_uri = None;
        }
    }

    pub fn set_preloaded_uri(&mut self, uri: Option<String>) {
        self.preloaded_uri = uri;
    }

    fn fresh_shuffle_seed() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0xD1B5_4A32_D192_ED03);
        let seq = COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
        nanos ^ seq.rotate_left(17)
    }

    pub fn rebuild_shuffle_order_with_seed(&mut self, seed: u64) {
        let len = self.queue.len();
        self.shuffle_order.clear();
        if len == 0 {
            return;
        }
        if !self.shuffle {
            self.shuffle_order.extend(0..len);
            return;
        }
        let current = self.current_index.unwrap_or(0).min(len - 1);
        self.shuffle_order.reserve(len);
        self.shuffle_order.push(current);
        for idx in 0..len {
            if idx != current {
                self.shuffle_order.push(idx);
            }
        }
        // True Fisher-Yates shuffle on tail [1..len] using splitmix64 PRNG so every
        // permutation is uniform, current stays anchored at slot 0, and every track
        // is visited exactly once.
        let mut state = seed;
        let tail_len = self.shuffle_order.len();
        for i in (2..tail_len).rev() {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            // Choose j uniformly in 1..=i
            let j = 1 + (z as usize % i);
            self.shuffle_order.swap(i, j);
        }
    }

    fn rebuild_shuffle_order(&mut self) {
        let seed = Self::fresh_shuffle_seed();
        self.rebuild_shuffle_order_with_seed(seed);
    }

    fn order(&self) -> Vec<usize> {
        if self.shuffle && self.shuffle_order.len() == self.queue.len() {
            self.shuffle_order.clone()
        } else {
            (0..self.queue.len()).collect()
        }
    }

    fn resolve_next_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        let current = self.current_index?;

        if self.repeat_mode == RepeatMode::Track {
            let uri = &self.queue[current];
            if !self.unavailable.contains(uri) {
                return Some(current);
            }
        }

        let order = self.order();
        let pos = order.iter().position(|&idx| idx == current)?;
        let len = order.len();

        // Forward scan after current position.
        for offset in 1..len {
            let next_pos = pos + offset;
            if next_pos < len {
                let candidate = order[next_pos];
                if !self.unavailable.contains(&self.queue[candidate]) {
                    return Some(candidate);
                }
            } else if self.repeat_mode == RepeatMode::Context {
                let candidate = order[next_pos % len];
                if !self.unavailable.contains(&self.queue[candidate]) {
                    return Some(candidate);
                }
            } else {
                break;
            }
        }

        // Context repeat with a single playable track wraps back to current.
        if self.repeat_mode == RepeatMode::Context
            && !self.unavailable.contains(&self.queue[current])
        {
            return Some(current);
        }

        None
    }

    fn resolve_previous_index(&self) -> Option<usize> {
        if self.queue.is_empty() {
            return None;
        }
        let current = self.current_index?;
        let order = self.order();
        let pos = order.iter().position(|&idx| idx == current)?;
        let len = order.len();

        for offset in 1..=len {
            if pos >= offset {
                let candidate = order[pos - offset];
                if !self.unavailable.contains(&self.queue[candidate]) {
                    return Some(candidate);
                }
            } else if self.repeat_mode == RepeatMode::Context {
                let candidate = order[(pos + len - offset) % len];
                if !self.unavailable.contains(&self.queue[candidate]) {
                    return Some(candidate);
                }
            } else {
                // At the start of the queue without Context repeat: stay on
                // `current` only if it is actually playable.
                return (!self.unavailable.contains(&self.queue[current])).then_some(current);
            }
        }
        None
    }

    /// Resolves the next playable track URI respecting repeat, shuffle, and
    /// unavailable-track skipping.
    pub fn resolve_next_uri(&self) -> Option<String> {
        self.resolve_next_index()
            .and_then(|idx| self.queue.get(idx).cloned())
    }

    /// Handles `PlayerEvent::TimeToPreloadNextTrack`.
    pub fn on_time_to_preload(&mut self) -> Option<GaplessAction> {
        if !self.gapless_enabled {
            return None;
        }
        let next_uri = self.resolve_next_uri()?;
        self.preloaded_uri = Some(next_uri.clone());
        Some(GaplessAction::Preload(next_uri))
    }

    /// Handles `PlayerEvent::EndOfTrack`, promoting a preloaded track seamlessly
    /// without resetting the audio sink or DSP pipeline.
    pub fn on_end_of_track(&mut self) -> GaplessAction {
        if self.gapless_enabled
            && let Some(preloaded) = self.preloaded_uri.take()
            && !self.unavailable.contains(&preloaded)
        {
            if let Some(idx) = self.queue.iter().position(|u| u == &preloaded) {
                self.current_index = Some(idx);
            }
            self.last_gapless_promoted_uri = Some(preloaded.clone());
            self.gapless_transitions = self.gapless_transitions.saturating_add(1);
            return GaplessAction::AdvanceGapless {
                uri: preloaded,
                was_preloaded: true,
            };
        }

        if let Some(next_idx) = self.resolve_next_index() {
            self.current_index = Some(next_idx);
            let uri = self.queue[next_idx].clone();
            if self.gapless_enabled {
                self.last_gapless_promoted_uri = Some(uri.clone());
                self.gapless_transitions = self.gapless_transitions.saturating_add(1);
                GaplessAction::AdvanceGapless {
                    uri,
                    was_preloaded: false,
                }
            } else {
                self.last_gapless_promoted_uri = None;
                self.sink_resets = self.sink_resets.saturating_add(1);
                GaplessAction::LoadFresh {
                    uri,
                    start_ms: 0,
                    transition: TransitionKind::ManualInterrupt,
                }
            }
        } else {
            self.preloaded_uri = None;
            self.last_gapless_promoted_uri = None;
            GaplessAction::QueueExhausted
        }
    }

    /// Returns `true` if `uri` was already promoted gaplessly by `on_end_of_track`.
    pub fn is_promoted_uri(&self, uri: &str) -> bool {
        self.last_gapless_promoted_uri.as_deref() == Some(uri)
    }

    /// Handles `PlayerEvent::TrackChanged`, identifying whether the boundary
    /// was a natural gapless promotion or a manual interruption.
    pub fn on_track_changed(&mut self, new_uri: &str) -> TransitionKind {
        if let Some(idx) = self.queue.iter().position(|u| u == new_uri) {
            self.current_index = Some(idx);
        }
        // Case 1: `EndOfTrack` already promoted this URI gaplessly.
        if self.last_gapless_promoted_uri.as_deref() == Some(new_uri) {
            self.last_gapless_promoted_uri = None;
            return TransitionKind::GaplessNatural;
        }
        // Case 2: `TrackChanged` arrived before `EndOfTrack` for the preloaded URI.
        if self.gapless_enabled && self.preloaded_uri.as_deref() == Some(new_uri) {
            self.preloaded_uri = None;
            self.last_gapless_promoted_uri = None;
            self.gapless_transitions = self.gapless_transitions.saturating_add(1);
            return TransitionKind::GaplessNatural;
        }
        self.last_gapless_promoted_uri = None;
        TransitionKind::ManualInterrupt
    }

    /// Manual next-track skip: cancels any preload and increments `sink_resets`.
    pub fn manual_next(&mut self) -> GaplessAction {
        self.preloaded_uri = None;
        self.last_gapless_promoted_uri = None;
        self.sink_resets = self.sink_resets.saturating_add(1);
        match self.resolve_next_index() {
            Some(next_idx) => {
                self.current_index = Some(next_idx);
                GaplessAction::LoadFresh {
                    uri: self.queue[next_idx].clone(),
                    start_ms: 0,
                    transition: TransitionKind::ManualInterrupt,
                }
            }
            None => GaplessAction::QueueExhausted,
        }
    }

    /// Manual previous-track skip: cancels any preload and increments `sink_resets`.
    pub fn manual_previous(&mut self) -> GaplessAction {
        self.preloaded_uri = None;
        self.last_gapless_promoted_uri = None;
        self.sink_resets = self.sink_resets.saturating_add(1);
        match self.resolve_previous_index() {
            Some(prev_idx) => {
                self.current_index = Some(prev_idx);
                GaplessAction::LoadFresh {
                    uri: self.queue[prev_idx].clone(),
                    start_ms: 0,
                    transition: TransitionKind::ManualInterrupt,
                }
            }
            None => GaplessAction::QueueExhausted,
        }
    }

    /// Manual seek: triggers sink flush + fade without discarding the queue.
    pub fn manual_seek(&mut self) -> TransitionKind {
        self.sink_resets = self.sink_resets.saturating_add(1);
        TransitionKind::ManualInterrupt
    }

    /// Manual URI load: cancels any preload, inserts/selects URI, and resets sink.
    pub fn manual_load(&mut self, uri: String, start_ms: u32) -> GaplessAction {
        self.preloaded_uri = None;
        self.last_gapless_promoted_uri = None;
        self.sink_resets = self.sink_resets.saturating_add(1);
        if let Some(idx) = self.queue.iter().position(|existing| existing == &uri) {
            self.current_index = Some(idx);
        } else {
            self.queue.push(uri.clone());
            self.current_index = Some(self.queue.len() - 1);
            self.rebuild_shuffle_order();
        }
        GaplessAction::LoadFresh {
            uri,
            start_ms,
            transition: TransitionKind::ManualInterrupt,
        }
    }
}

/// Playback commands accepted by [`WebOsPlaybackEngine`].
#[derive(Clone, Debug, PartialEq)]
pub enum PlaybackCommand {
    Play,
    Pause,
    TogglePlayPause,
    Next,
    CrossfadeNext,
    CrossfadeRepeatRestart,
    Previous,
    Seek(u32),
    SeekCoalesced(u32),
    FlushPendingSeek,
    SetVolume(u16),
    SetShuffle(bool),
    SetRepeat(RepeatMode),
    LoadUri {
        uri: String,
        start_ms: u32,
    },
    LoadContext {
        context_uri: String,
        offset_uri: Option<String>,
        start_ms: u32,
        shuffle: bool,
    },
    LoadTracks {
        uris: Vec<String>,
        start_index: usize,
        start_ms: u32,
        shuffle: bool,
    },
    ReplaceQueue {
        uris: Vec<String>,
        current_index: usize,
    },
    AddToQueue(String),
    RemoveNextTrack {
        index: usize,
        uri: String,
    },
    ClearQueue,
    /// Reorders an upcoming queue prefix without interrupting the currently playing track
    /// by removing `remove_uris` from the front of `next_tracks` and re-queuing `readd_uris`.
    ReorderUpcomingQueue {
        remove_uris: Vec<String>,
        readd_uris: Vec<String>,
    },
    /// Upstream Spotifast `play_queue_item`: drop skipped upcoming rows via
    /// `spirc.remove_next_track(0, uri)` and advance once via `spirc.next()`,
    /// preserving the active context, shuffle state, and remaining queue.
    PlayQueueItem {
        skip_uris: Vec<String>,
    },
    PreloadNext(String),
    UpdateBitrate(u16),
    SetNormalisation(bool),
    SetNormalisationType(NormalisationType),
    SetNormalisationMethod(NormalisationMethod),
    SetNormalisationPregainDb(f64),
    SetGapless(bool),
    PauseForBackground,
    ResumeFromForeground,
    DuckAudio,
    UnduckAudio,
    ReleaseFocus,
    Disconnect,
    Reconnect,
}

/// Outcome of executing a [`PlaybackCommand`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandOutcome {
    pub transition: Option<TransitionKind>,
    pub gapless_action: Option<GaplessAction>,
    pub requires_player_reload: bool,
    /// `true` when `PlaybackCommand::Reconnect` was requested synchronously
    /// without a live reconnected session/Spirc — caller must invoke the async
    /// [`WebOsPlaybackEngine::reconnect`] method with credentials.
    pub reconnect_required: bool,
}

impl CommandOutcome {
    fn none() -> Self {
        Self {
            transition: None,
            gapless_action: None,
            requires_player_reload: false,
            reconnect_required: false,
        }
    }
}

/// Saved playback snapshot used to recover cleanly across network disconnects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterruptedPlayback {
    pub track_uri: Option<String>,
    pub position_ms: u32,
    pub was_playing: bool,
}

// ---------------------------------------------------------------------------
// Sink lifecycle bridge (wires WebOsPlaybackEngine -> WebOsAudioSink)
// ---------------------------------------------------------------------------

/// Lock-free bridge connecting [`WebOsPlaybackEngine`] lifecycle decisions to
/// [`WebOsAudioSink::mark_track_boundary`], [`WebOsAudioSink::flush_for_seek`],
/// output-stage volume/normalisation, audio focus, and `AudioControl::interrupt()`
/// write-gating.
pub struct SinkBridge {
    ring: Mutex<Option<AudioRingBuffer>>,
    focus: Mutex<Option<Arc<AudioFocusController>>>,
    volume_getter: Mutex<Option<Box<dyn VolumeGetter + Send>>>,
    volume: AtomicU16,
    cached_attenuation: AtomicU64,
    normalisation_factor: Arc<AtomicU64>,
    waiting_for_track: AtomicBool,
    crossfade_handoff_pending: AtomicBool,
    pending_seek_flush: AtomicBool,
    pending_track_boundaries: AtomicU64,
    requested_seek_flushes: AtomicU64,
    requested_track_boundaries: AtomicU64,
    applied_seek_flushes: AtomicU64,
    applied_track_boundaries: AtomicU64,
    discarded_packets: AtomicU64,
    background_paused: AtomicBool,
    ducked: AtomicBool,
    focus_released: AtomicBool,
}

impl Default for SinkBridge {
    fn default() -> Self {
        Self {
            ring: Mutex::new(None),
            focus: Mutex::new(None),
            volume_getter: Mutex::new(None),
            volume: AtomicU16::new(u16::MAX),
            cached_attenuation: AtomicU64::new(1.0_f64.to_bits()),
            normalisation_factor: Arc::new(AtomicU64::new(1.0_f64.to_bits())),
            waiting_for_track: AtomicBool::new(false),
            crossfade_handoff_pending: AtomicBool::new(false),
            pending_seek_flush: AtomicBool::new(false),
            pending_track_boundaries: AtomicU64::new(0),
            requested_seek_flushes: AtomicU64::new(0),
            requested_track_boundaries: AtomicU64::new(0),
            applied_seek_flushes: AtomicU64::new(0),
            applied_track_boundaries: AtomicU64::new(0),
            discarded_packets: AtomicU64::new(0),
            background_paused: AtomicBool::new(false),
            ducked: AtomicBool::new(false),
            focus_released: AtomicBool::new(false),
        }
    }
}

impl SinkBridge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn bind_ring(&self, ring: AudioRingBuffer) {
        *lock_unpoisoned(&self.ring) = Some(ring);
    }

    fn bind_focus(&self, focus: Arc<AudioFocusController>) {
        *lock_unpoisoned(&self.focus) = Some(focus);
    }

    /// Binds the `SoftMixer`'s [`VolumeGetter`] so volume changes apply at the
    /// output stage with zero decoder-buffer lag (matching `NoOpVolume` in `Player::new`).
    pub fn bind_volume_getter(&self, getter: Box<dyn VolumeGetter + Send>) {
        let atten = getter.attenuation_factor().clamp(0.0, 1.0);
        *lock_unpoisoned(&self.volume_getter) = Some(getter);
        self.cached_attenuation
            .store(atten.to_bits(), Ordering::Relaxed);
    }

    /// Returns a clone of the lock-free `normalisation_factor` atomic shared with
    /// `librespot`'s `PlayerConfig`.
    pub fn normalisation_factor_arc(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.normalisation_factor)
    }

    pub fn set_volume(&self, volume: u16) {
        self.volume.store(volume, Ordering::Relaxed);
        let atten = if let Some(getter) = lock_unpoisoned(&self.volume_getter).as_ref() {
            getter.attenuation_factor().clamp(0.0, 1.0)
        } else {
            f64::from(volume) / f64::from(u16::MAX)
        };
        self.cached_attenuation
            .store(atten.to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> u16 {
        self.volume.load(Ordering::Relaxed)
    }

    pub fn normalisation_factor(&self) -> f64 {
        f64::from_bits(self.normalisation_factor.load(Ordering::Relaxed))
    }

    /// Returns the lock-free cached output-stage attenuation factor (`0.0..=1.0`).
    #[inline]
    pub fn output_attenuation(&self) -> f64 {
        f64::from_bits(self.cached_attenuation.load(Ordering::Relaxed))
    }

    /// Closes the write-gate and flushes the ring buffer before a user-requested
    /// track change (`Next`, `Previous`, `LoadUri`, `LoadContext`, `LoadTracks`).
    /// Trailing packets from the old decoder are discarded until `TrackChanged`,
    /// `Seeked`, or `Stopped` arrives (matching `AudioControl::interrupt()`).
    pub fn interrupt(&self) {
        self.crossfade_handoff_pending
            .store(false, Ordering::SeqCst);
        self.waiting_for_track.store(true, Ordering::SeqCst);
        self.request_seek_flush();
    }

    /// Closes the write-gate for a seamless crossfade handoff WITHOUT flushing the
    /// SDL ring buffer or clearing the captured outgoing tail.
    pub fn begin_crossfade_handoff(&self) {
        self.crossfade_handoff_pending.store(true, Ordering::SeqCst);
        self.waiting_for_track.store(true, Ordering::SeqCst);
    }

    /// Aborts a failed or manually interrupted crossfade handoff, reopening the write-gate
    /// and cancelling any pending crossfade state so audio never deadlocks.
    pub fn abort_crossfade_handoff(&self) {
        self.crossfade_handoff_pending
            .store(false, Ordering::SeqCst);
        self.waiting_for_track.store(false, Ordering::SeqCst);
        super::audio::cancel_crossfade();
    }

    /// Opens the write-gate once `librespot` emits `TrackChanged` or `Seeked`.
    /// If a crossfade handoff (or early natural transition during capture) is pending,
    /// synchronously arms equal-power mixing right before opening the write-gate.
    pub fn track_changed(&self) {
        let pending = self.crossfade_handoff_pending.swap(false, Ordering::SeqCst);
        if pending || super::audio::is_crossfade_capturing_or_ready() {
            super::audio::arm_crossfade_handoff();
        }
        self.waiting_for_track.store(false, Ordering::SeqCst);
    }

    /// Opens the write-gate if the requested replacement stopped instead.
    /// During an active crossfade handoff, `librespot` emits `PlayerEvent::Stopped`
    /// for the outgoing track right before `TrackChanged` for the incoming track —
    /// preserve `crossfade_handoff_pending` so `TrackChanged` still arms mixing!
    pub fn stopped(&self) {
        if self.crossfade_handoff_pending.load(Ordering::SeqCst)
            || super::audio::is_crossfade_capturing_or_ready()
        {
            return;
        }
        self.waiting_for_track.store(false, Ordering::SeqCst);
    }

    /// Ensures the write-gate is opened if `Playing` arrives after a crossfade handoff.
    pub fn on_playing(&self) {
        if self.crossfade_handoff_pending.swap(false, Ordering::SeqCst)
            || super::audio::is_crossfade_capturing_or_ready()
        {
            super::audio::arm_crossfade_handoff();
        }
        self.waiting_for_track.store(false, Ordering::SeqCst);
    }

    pub fn waiting_for_track(&self) -> bool {
        self.waiting_for_track.load(Ordering::SeqCst)
    }

    pub fn discarded_packets(&self) -> u64 {
        self.discarded_packets.load(Ordering::Relaxed)
    }

    /// Signals a manual seek/skip/load flush immediately on the lock-free ring
    /// and schedules `WebOsAudioSink::flush_for_seek()` on the audio thread.
    pub fn request_seek_flush(&self) {
        self.requested_seek_flushes.fetch_add(1, Ordering::Relaxed);
        self.pending_seek_flush.store(true, Ordering::Release);
        if let Some(ring) = lock_unpoisoned(&self.ring).as_ref() {
            let _ = ring.request_flush();
        }
    }

    /// Signals a natural gapless track boundary without flushing or resetting DSP.
    pub fn request_track_boundary(&self) {
        self.requested_track_boundaries
            .fetch_add(1, Ordering::Relaxed);
        self.pending_track_boundaries
            .fetch_add(1, Ordering::Release);
    }

    pub fn on_lifecycle_background(&self) {
        self.background_paused.store(true, Ordering::Release);
        if let Some(focus) = lock_unpoisoned(&self.focus).as_ref() {
            focus.on_lifecycle_background();
        }
    }

    pub fn on_lifecycle_foreground(&self) -> bool {
        self.background_paused.store(false, Ordering::Release);
        self.focus_released.store(false, Ordering::Release);
        if let Some(focus) = lock_unpoisoned(&self.focus).as_ref() {
            focus.on_lifecycle_foreground()
        } else {
            true
        }
    }

    pub fn set_ducking(&self, duck: bool) {
        self.ducked.store(duck, Ordering::Release);
        if let Some(focus) = lock_unpoisoned(&self.focus).as_ref() {
            focus.set_ducking(duck);
        }
    }

    pub fn release_focus(&self) {
        self.ducked.store(false, Ordering::Release);
        self.focus_released.store(true, Ordering::Release);
        if let Some(focus) = lock_unpoisoned(&self.focus).as_ref() {
            focus.set_ducking(false);
            focus.release_focus();
        }
    }

    pub fn is_background_paused(&self) -> bool {
        self.background_paused.load(Ordering::Acquire)
    }

    pub fn is_ducked(&self) -> bool {
        self.ducked.load(Ordering::Acquire)
    }

    pub fn is_focus_released(&self) -> bool {
        self.focus_released.load(Ordering::Acquire)
    }

    pub fn requested_seek_flushes(&self) -> u64 {
        self.requested_seek_flushes.load(Ordering::Relaxed)
    }

    pub fn requested_track_boundaries(&self) -> u64 {
        self.requested_track_boundaries.load(Ordering::Relaxed)
    }

    pub fn applied_seek_flushes(&self) -> u64 {
        self.applied_seek_flushes.load(Ordering::Relaxed)
    }

    pub fn applied_track_boundaries(&self) -> u64 {
        self.applied_track_boundaries.load(Ordering::Relaxed)
    }
}

/// Thin `Sink` adapter wrapping [`WebOsAudioSink`] so the playback engine can
/// deliver lock-free `flush_for_seek()` / `mark_track_boundary()`, enforce the
/// `waiting_for_track` write-gate, and apply output-stage volume with zero lag.
struct EngineAudioSink {
    inner: WebOsAudioSink,
    bridge: Arc<SinkBridge>,
}

impl EngineAudioSink {
    fn new(inner: WebOsAudioSink, bridge: Arc<SinkBridge>) -> Self {
        bridge.bind_ring(inner.output().ring().clone());
        bridge.bind_focus(inner.focus_controller());
        Self { inner, bridge }
    }

    fn apply_pending_signals(&mut self) {
        if self.bridge.pending_seek_flush.swap(false, Ordering::AcqRel) {
            let _ = self.inner.flush_for_seek();
            self.bridge
                .applied_seek_flushes
                .fetch_add(1, Ordering::Relaxed);
        }
        let boundaries = self
            .bridge
            .pending_track_boundaries
            .swap(0, Ordering::AcqRel);
        for _ in 0..boundaries {
            self.inner.mark_track_boundary();
            self.bridge
                .applied_track_boundaries
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Sink for EngineAudioSink {
    fn start(&mut self) -> SinkResult<()> {
        self.apply_pending_signals();
        self.inner.start()
    }

    fn stop(&mut self) -> SinkResult<()> {
        self.inner.stop()
    }

    fn write(&mut self, mut packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        if self.bridge.waiting_for_track() {
            // Discard trailing packets from the interrupted decoder while pacing
            // one packet so it cannot race to EndOfTrack before the new load.
            self.bridge
                .discarded_packets
                .fetch_add(1, Ordering::Relaxed);
            if super::audio::is_crossfade_capturing_or_ready() {
                // During crossfade handoff, yield only 4 ms so Track B starts mixing
                // immediately once Tokio delivers PlayerEvent::TrackChanged.
                std::thread::sleep(Duration::from_millis(4));
            } else if let Ok(samples) = packet.samples() {
                let frames = samples.len() / 2;
                if frames > 0 {
                    std::thread::sleep(
                        Duration::from_secs_f64(frames as f64 / 44_100.0).min(INTERRUPT_FADE),
                    );
                }
            }
            return Ok(());
        }
        self.apply_pending_signals();
        let gain = self.bridge.output_attenuation();
        if (gain - 1.0).abs() > f64::EPSILON
            && let AudioPacket::Samples(ref mut samples) = packet
        {
            for sample in samples.iter_mut() {
                *sample *= gain;
            }
        }
        self.inner.write(packet, converter)
    }
}

// ---------------------------------------------------------------------------
// Spotify Soloist parity types & honest webOS 3.5 fallback
// ---------------------------------------------------------------------------

/// Personal Spotify Soloist key (no `Debug` impl: matches upstream secret policy).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoloistKey {
    pub account: String,
    pub value: String,
}

impl SoloistKey {
    /// Exact upstream `soloist::Key::valid()` validation rule.
    pub fn valid(&self) -> bool {
        !self.account.is_empty()
            && !self.value.is_empty()
            && self.value.len() <= 4096
            && self.value.bytes().all(|b| b.is_ascii_graphic())
    }
}

/// Soloist failure modes, matching `upstream/src/soloist/mod.rs:49-73` verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoloistFailure {
    Unsupported,
    NotSignedIn,
    InvalidKey,
    KeyStore,
    Download,
    NotReady,
    SlowStart,
    Stopped,
    Unstable,
    AudioLost,
    Expired,
    BadBuild,
    Other(String),
}

impl SoloistFailure {
    /// Whether retrying automatically without user intervention could succeed.
    pub fn retries(&self) -> bool {
        !matches!(
            self,
            Self::Unsupported | Self::InvalidKey | Self::KeyStore | Self::Expired | Self::BadBuild
        )
    }

    pub fn message(&self) -> String {
        match self {
            Self::Unsupported => {
                "Spotify has not published Soloist for this platform. The built-in player remains available."
                    .into()
            }
            Self::NotSignedIn => {
                "Spotify hasn't confirmed your sign-in yet. Try again in a moment.".into()
            }
            Self::InvalidKey => "That doesn't look like a Soloist key.".into(),
            Self::KeyStore => {
                "Spotifast couldn't reach your saved key. Unlock the system credential store and try again."
                    .into()
            }
            Self::Download => {
                "Spotifast couldn't download Soloist. Check your connection and try again.".into()
            }
            Self::NotReady => {
                "Soloist stopped while starting. Check your key and this device's audio service."
                    .into()
            }
            Self::SlowStart => "Soloist took too long to start.".into(),
            Self::Stopped => "Soloist stopped unexpectedly.".into(),
            Self::Unstable => "Soloist keeps losing its connection.".into(),
            Self::AudioLost => "Soloist lost its audio output.".into(),
            Self::Expired => {
                "This Soloist build has expired, and Spotify hasn't published a new one yet.".into()
            }
            Self::BadBuild => {
                "Spotify's current Soloist build keeps crashing on this device. Use the built-in player until Spotify publishes a new one."
                    .into()
            }
            Self::Other(error) => error.clone(),
        }
    }
}

impl fmt::Display for SoloistFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Other(error) => f.write_str(error),
            other => write!(f, "{other:?}"),
        }
    }
}

impl std::error::Error for SoloistFailure {}

/// Soloist lifecycle status, mirroring upstream `src/soloist/mod.rs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum SoloistStatus {
    #[default]
    Off,
    Starting,
    NeedsKey,
    Downloading {
        received: u64,
        total: u64,
    },
    Pairing {
        name: String,
        version: String,
    },
    Ready {
        name: String,
        version: String,
        expires: u64,
    },
    Failed(SoloistFailure),
}

impl SoloistStatus {
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Pairing { name, .. } | Self::Ready { name, .. } => Some(name),
            _ => None,
        }
    }
}

/// Soloist audio quality preferences (mirrors upstream `src/soloist/quality.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoloistQualityPrefs {
    pub quality: Option<u8>,
    pub normalize: bool,
}

impl Default for SoloistQualityPrefs {
    fn default() -> Self {
        Self {
            quality: None,
            normalize: true,
        }
    }
}

impl SoloistQualityPrefs {
    pub fn normalized_quality(&self) -> Option<AudioQuality> {
        self.quality
            .filter(|level| SOLOIST_QUALITY_LEVELS.contains(level))
            .and_then(AudioQuality::from_soloist_level)
    }

    pub fn to_librespot_bitrate_kbps(&self) -> u16 {
        self.normalized_quality()
            .map_or(320, AudioQuality::effective_librespot_bitrate_kbps)
    }
}

pub use crate::soloist::priority::PriorityPlan as SoloistPriorityPlan;
pub use crate::soloist::protocol::{
    Client as SoloistProtocolClient, SoloistCommand, SoloistPlaybackSnapshot,
};
pub use crate::soloist::volume::ListeningVolume as SoloistListeningVolume;

/// Runtime capability report for Spotify Soloist on the current host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoloistCapability {
    pub supported: bool,
    pub has_pipewire: bool,
    pub glibc_compatible: bool,
    pub reason: &'static str,
}

fn detect_pipewire_socket() -> bool {
    let runtime_dir =
        std::env::var_os("PIPEWIRE_RUNTIME_DIR").or_else(|| std::env::var_os("XDG_RUNTIME_DIR"));
    if let Some(dir) = runtime_dir {
        let sock = PathBuf::from(dir).join("pipewire-0");
        if sock.exists() {
            return true;
        }
    }
    PathBuf::from("/run/pipewire-0").exists()
}

/// Honest webOS 3.5 Soloist controller.
///
/// LG webOS 3.5 runs 32-bit ARMv7 `softfp` (`glibc 2.12`) without PipeWire or
/// RTKit and Spotify publishes no compatible ARMv7 softfp Soloist binary.
#[derive(Clone, Debug, Default)]
pub struct SoloistEngine {
    status: SoloistStatus,
}

impl SoloistEngine {
    pub fn new() -> Self {
        Self {
            status: SoloistStatus::Off,
        }
    }

    /// Inspects actual host capabilities (PipeWire audio socket, glibc ABI,
    /// and Spotify Soloist runtime availability) rather than a blanket arch check.
    pub fn detect_capability() -> SoloistCapability {
        let has_pipewire = detect_pipewire_socket();
        let glibc_compatible = !cfg!(target_env = "gnu") || !cfg!(target_arch = "arm");
        if !glibc_compatible {
            SoloistCapability {
                supported: false,
                has_pipewire,
                glibc_compatible: false,
                reason: "LG webOS 3.5 ARMv7 softfp (glibc 2.12) has no compatible Spotify Soloist build",
            }
        } else if !has_pipewire {
            SoloistCapability {
                supported: false,
                has_pipewire: false,
                glibc_compatible,
                reason: "PipeWire audio daemon (pipewire-0) is not available on webOS 3.5",
            }
        } else {
            SoloistCapability {
                supported: false,
                has_pipewire: true,
                glibc_compatible,
                reason: "webOS playback engine builds without desktop Soloist native/install runtime",
            }
        }
    }

    /// Returns `true` only when all Soloist host capabilities are satisfied.
    pub fn supported() -> bool {
        Self::detect_capability().supported
    }

    /// Honestly fails with [`SoloistFailure::Unsupported`] on webOS 3.5.
    pub fn start(&mut self, _key: Option<&SoloistKey>) -> std::result::Result<(), SoloistFailure> {
        self.status = SoloistStatus::Failed(SoloistFailure::Unsupported);
        Err(SoloistFailure::Unsupported)
    }

    pub fn status(&self) -> &SoloistStatus {
        &self.status
    }
}

/// Routes playback backend selection cleanly to `librespot` whenever Soloist is
/// unsupported on webOS 3.5, while preserving the user's preferred backend and
/// surfacing the exact [`SoloistFailure`] reason.
#[derive(Clone, Debug)]
pub struct SoloistFallbackRouter {
    preferred_backend: PlaybackBackend,
    active_backend: PlaybackBackend,
    soloist: SoloistEngine,
    last_failure: Option<SoloistFailure>,
    fallback_count: u64,
}

impl Default for SoloistFallbackRouter {
    fn default() -> Self {
        Self {
            preferred_backend: PlaybackBackend::Librespot,
            active_backend: PlaybackBackend::Librespot,
            soloist: SoloistEngine::new(),
            last_failure: None,
            fallback_count: 0,
        }
    }
}

impl SoloistFallbackRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn preferred_backend(&self) -> PlaybackBackend {
        self.preferred_backend
    }

    pub fn active_backend(&self) -> PlaybackBackend {
        self.active_backend
    }

    pub fn last_failure(&self) -> Option<&SoloistFailure> {
        self.last_failure.as_ref()
    }

    pub fn fallback_count(&self) -> u64 {
        self.fallback_count
    }

    pub fn soloist_status(&self) -> &SoloistStatus {
        self.soloist.status()
    }

    /// Attempts to activate `preferred`. If `Soloist` is requested on webOS 3.5,
    /// `SoloistEngine::start` fails with [`SoloistFailure::Unsupported`] and the
    /// router transparently falls back to [`PlaybackBackend::Librespot`].
    pub fn select_backend(
        &mut self,
        preferred: PlaybackBackend,
        key: Option<&SoloistKey>,
    ) -> (PlaybackBackend, Option<SoloistFailure>) {
        self.preferred_backend = preferred;
        match preferred {
            PlaybackBackend::Librespot => {
                self.active_backend = PlaybackBackend::Librespot;
                self.last_failure = None;
                (PlaybackBackend::Librespot, None)
            }
            PlaybackBackend::Soloist => match self.soloist.start(key) {
                Ok(()) => {
                    self.active_backend = PlaybackBackend::Soloist;
                    self.last_failure = None;
                    (PlaybackBackend::Soloist, None)
                }
                Err(failure) => {
                    self.active_backend = PlaybackBackend::Librespot;
                    self.last_failure = Some(failure.clone());
                    self.fallback_count = self.fallback_count.saturating_add(1);
                    (PlaybackBackend::Librespot, Some(failure))
                }
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Shared PlayerEvent processor (used by both live async loop and direct calls)
// ---------------------------------------------------------------------------

fn fire_notify(notify_slot: &Arc<Mutex<Option<StateNotify>>>, snapshot: LocalState) {
    let cb = lock_unpoisoned(notify_slot).clone();
    if let Some(notify) = cb {
        notify(snapshot);
    }
}

// ---------------------------------------------------------------------------
// 7s Stall Watchdog & Reconnect Backoff (mirrors upstream `src/player.rs`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReloadState {
    request: Option<u64>,
    stop_pending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchSeen {
    Apply,
    Ignore,
    Stalled,
}

#[derive(Clone, Debug, Default)]
struct Watch {
    heard_at: Option<Instant>,
    request: Option<u64>,
    loading: Option<(String, u32)>,
    stalled: bool,
    reloading: Option<ReloadState>,
    reloaded_from: Option<u64>,
    recovered: bool,
}

fn watched_playback(state: &LocalState) -> bool {
    matches!(state.playback, Playback::Playing | Playback::Loading)
}

fn freeze_for_stall(state: &mut LocalState) {
    state.position_updated_at = None;
    state.loading = true;
    state.stalled = true;
}

impl Watch {
    fn observe(&mut self, event: &PlayerEvent, state: &mut LocalState, now: Instant) -> WatchSeen {
        self.heard_at = Some(now);
        if let PlayerEvent::PlayRequestIdChanged { play_request_id } = event {
            self.request = Some(*play_request_id);
        }
        if let Some(reload) = &mut self.reloading
            && event.get_play_request_id() == reload.request
        {
            match event {
                PlayerEvent::Stopped { .. } if std::mem::take(&mut reload.stop_pending) => {
                    return WatchSeen::Ignore;
                }
                PlayerEvent::Unavailable { .. } | PlayerEvent::EndOfTrack { .. } => {
                    return WatchSeen::Ignore;
                }
                _ => {}
            }
        }
        match event {
            PlayerEvent::Loading {
                track_id,
                position_ms,
                ..
            } => {
                self.loading = Some((track_id.to_uri(), *position_ms));
                self.stalled = false;
                self.reloading = None;
                state.stalled = false;
            }
            PlayerEvent::Playing { .. } | PlayerEvent::Paused { .. } => {
                self.loading = None;
                self.stalled = false;
                self.reloading = None;
                state.stalled = false;
            }
            PlayerEvent::PositionChanged {
                play_request_id, ..
            } if self.reloaded_from.is_some() && self.reloaded_from != Some(*play_request_id) => {
                self.reloaded_from = None;
                self.recovered = true;
                self.stalled = false;
                state.stalled = false;
            }
            PlayerEvent::PositionChanged { .. }
            | PlayerEvent::PositionCorrection { .. }
            | PlayerEvent::Seeked { .. } => {
                if std::mem::take(&mut self.stalled) && self.loading.is_none() {
                    state.loading = false;
                    state.stalled = false;
                }
            }
            PlayerEvent::Stopped { .. } => {
                self.loading = None;
                self.stalled = false;
                self.reloading = None;
                state.stalled = false;
            }
            PlayerEvent::Unavailable { .. } if self.stalled => return WatchSeen::Ignore,
            PlayerEvent::Unavailable { track_id, .. } if !state.session_connected => {
                let uri = track_id.to_uri();
                if self
                    .loading
                    .as_ref()
                    .is_some_and(|(loading, _)| *loading == uri)
                {
                    self.stalled = true;
                    freeze_for_stall(state);
                    return WatchSeen::Stalled;
                }
                return WatchSeen::Apply;
            }
            _ => {}
        }
        WatchSeen::Apply
    }

    fn check(&mut self, state: &mut LocalState, now: Instant, excused: bool) -> bool {
        if !watched_playback(state) {
            self.heard_at = None;
            return false;
        }
        if excused {
            self.heard_at = Some(now);
            return false;
        }
        let heard_at = *self.heard_at.get_or_insert(now);
        if self.stalled || now.duration_since(heard_at) < STALL_AFTER {
            return false;
        }
        self.stalled = true;
        freeze_for_stall(state);
        true
    }

    fn begin_reload(&mut self, now: Instant) -> bool {
        if !std::mem::take(&mut self.stalled) {
            return false;
        }
        self.reloading = Some(ReloadState {
            request: self.request,
            stop_pending: true,
        });
        self.reloaded_from = self.request;
        self.recovered = false;
        self.heard_at = Some(now);
        true
    }

    #[allow(dead_code)]
    fn pickup(&self, state: &LocalState) -> Option<InterruptedPlayback> {
        match &self.loading {
            Some((uri, position_ms)) if state.playback != Playback::Stopped => {
                Some(InterruptedPlayback {
                    track_uri: Some(uri.clone()),
                    position_ms: *position_ms,
                    was_playing: matches!(state.playback, Playback::Playing | Playback::Loading),
                })
            }
            _ => state.track_uri.as_ref().map(|uri| InterruptedPlayback {
                track_uri: Some(uri.clone()),
                position_ms: state.position_ms,
                was_playing: matches!(state.playback, Playback::Playing | Playback::Loading),
            }),
        }
    }
}

/// Exponential backoff policy for automatic Spotify session reconnects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconnectBackoff {
    pub initial: Duration,
    pub max: Duration,
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self {
            initial: RECONNECT_INITIAL_BACKOFF,
            max: RECONNECT_MAX_BACKOFF,
        }
    }
}

impl ReconnectBackoff {
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.min(16);
        let mult = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial.saturating_mul(mult).min(self.max)
    }
}

struct EventContext<'a> {
    state: &'a Arc<Mutex<LocalState>>,
    gapless: &'a Arc<Mutex<GaplessQueueController>>,
    watch: &'a Arc<Mutex<Watch>>,
    sink_bridge: &'a Arc<SinkBridge>,
    player: Option<&'a Arc<Player>>,
    spirc_active: bool,
    notify: &'a Arc<Mutex<Option<StateNotify>>>,
}

fn process_player_event(
    ctx: &EventContext<'_>,
    event: &PlayerEvent,
    now: Instant,
) -> Option<GaplessAction> {
    let mut state = lock_unpoisoned(ctx.state);
    if state.is_stale_event(event) {
        return None;
    }

    let seen = lock_unpoisoned(ctx.watch).observe(event, &mut state, now);
    match seen {
        WatchSeen::Ignore => return None,
        WatchSeen::Stalled => {
            let snapshot = state.clone();
            drop(state);
            fire_notify(ctx.notify, snapshot);
            return None;
        }
        WatchSeen::Apply => {}
    }

    let mut changed = state.apply_player_event(event, now);

    let mut gapless = lock_unpoisoned(ctx.gapless);
    let action = match event {
        PlayerEvent::VolumeChanged { volume } => {
            ctx.sink_bridge.set_volume(*volume);
            None
        }
        PlayerEvent::ShuffleChanged { shuffle } => {
            gapless.set_shuffle(*shuffle);
            None
        }
        PlayerEvent::RepeatChanged { context, track } => {
            let mode = if *track {
                RepeatMode::Track
            } else if *context {
                RepeatMode::Context
            } else {
                RepeatMode::Off
            };
            gapless.set_repeat(mode);
            None
        }
        PlayerEvent::Unavailable { track_id, .. } => {
            gapless.mark_unavailable(&track_id.to_uri());
            let next_preloaded = gapless.preloaded_uri().map(str::to_string);
            changed |= set_if_changed(&mut state.preloaded_uri, next_preloaded);
            None
        }
        PlayerEvent::Preloading { track_id } => {
            gapless.set_preloaded_uri(Some(track_id.to_uri()));
            None
        }
        PlayerEvent::TimeToPreloadNextTrack { .. } => {
            // When Spirc is active, Spirc owns the Connect queue and issues its
            // own preloads; do not issue conflicting local preloads.
            if ctx.spirc_active {
                None
            } else {
                let action = gapless.on_time_to_preload();
                if let Some(GaplessAction::Preload(ref uri)) = action {
                    changed |= set_if_changed(&mut state.preloaded_uri, Some(uri.clone()));
                    if let Some(player) = ctx.player
                        && let Ok(parsed) = SpotifyUri::from_uri(uri)
                    {
                        player.preload(parsed);
                    }
                }
                action
            }
        }
        PlayerEvent::TrackChanged { audio_item } => {
            super::log_server::push_log(
                "INFO",
                &format!(
                    "[PLAYER] TrackChanged: \"{}\" (uri={}, dur={}ms, ring={}ms, cf={})",
                    audio_item.name,
                    audio_item.uri,
                    audio_item.duration_ms,
                    super::audio::current_ring_buffered_ms(),
                    super::audio::crossfade_status_label(),
                ),
            );
            ctx.sink_bridge.track_changed();
            let already_promoted = gapless.is_promoted_uri(&audio_item.uri);
            let transition = gapless.on_track_changed(&audio_item.uri);
            let next_preloaded = gapless.preloaded_uri().map(str::to_string);
            changed |= set_if_changed(&mut state.preloaded_uri, next_preloaded);
            if transition == TransitionKind::GaplessNatural && !already_promoted {
                ctx.sink_bridge.request_track_boundary();
            }
            None
        }
        PlayerEvent::Playing { position_ms, .. } => {
            super::log_server::push_log(
                "INFO",
                &format!(
                    "[PLAYER] Playing (pos={position_ms}ms, ring={}ms, cf={})",
                    super::audio::current_ring_buffered_ms(),
                    super::audio::crossfade_status_label(),
                ),
            );
            if ctx.sink_bridge.waiting_for_track() {
                ctx.sink_bridge.on_playing();
            }
            None
        }
        PlayerEvent::Seeked { position_ms, .. } => {
            super::log_server::push_log(
                "INFO",
                &format!(
                    "[PLAYER] Seeked (pos={position_ms}ms, ring={}ms, cf={})",
                    super::audio::current_ring_buffered_ms(),
                    super::audio::crossfade_status_label(),
                ),
            );
            ctx.sink_bridge.track_changed();
            None
        }
        PlayerEvent::Stopped { .. } => {
            super::log_server::push_log(
                "INFO",
                &format!(
                    "[PLAYER] Stopped (ring={}ms, cf={})",
                    super::audio::current_ring_buffered_ms(),
                    super::audio::crossfade_status_label(),
                ),
            );
            ctx.sink_bridge.stopped();
            None
        }
        PlayerEvent::EndOfTrack { .. } => {
            if ctx.spirc_active {
                None
            } else {
                let action = gapless.on_end_of_track();
                let next_preloaded = gapless.preloaded_uri().map(str::to_string);
                changed |= set_if_changed(&mut state.preloaded_uri, next_preloaded);
                match &action {
                    GaplessAction::AdvanceGapless { uri, .. } => {
                        changed |= set_if_changed(&mut state.track_uri, Some(uri.clone()));
                        changed |= set_if_changed(&mut state.position_ms, 0);
                        ctx.sink_bridge.request_track_boundary();
                        // librespot 0.8 requires `player.load(parsed, true, 0)` even when
                        // `was_preloaded == true` to promote the preloaded track.
                        if let Some(player) = ctx.player
                            && let Ok(parsed) = SpotifyUri::from_uri(uri)
                        {
                            player.load(parsed, true, 0);
                        }
                    }
                    GaplessAction::LoadFresh { uri, start_ms, .. } => {
                        changed |= set_if_changed(&mut state.track_uri, Some(uri.clone()));
                        changed |= set_if_changed(&mut state.position_ms, *start_ms);
                        ctx.sink_bridge.request_seek_flush();
                        if let Some(player) = ctx.player
                            && let Ok(parsed) = SpotifyUri::from_uri(uri)
                        {
                            player.load(parsed, true, *start_ms);
                        }
                    }
                    GaplessAction::QueueExhausted => {
                        changed |= set_if_changed(&mut state.playback, Playback::Stopped);
                        changed |= set_if_changed(&mut state.playing, false);
                        changed |= set_if_changed(&mut state.position_ms, 0);
                        changed |= set_if_changed(&mut state.position_updated_at, None);
                    }
                    GaplessAction::Preload(_) => {}
                }
                Some(action)
            }
        }
        _ => None,
    };

    let snapshot = changed.then(|| state.clone());
    drop(gapless);
    drop(state);

    if let Some(snapshot) = snapshot {
        fire_notify(ctx.notify, snapshot);
    }

    action
}

fn record_spirc_result<T, E: fmt::Display>(
    state: &Arc<Mutex<LocalState>>,
    notify: &Arc<Mutex<Option<StateNotify>>>,
    op: &str,
    res: std::result::Result<T, E>,
) -> Result<T> {
    res.map_err(|err| {
        let msg = format!("Spotify Connect {op} failed: {err}");
        log::warn!("{msg}");
        let snapshot = {
            let mut guard = lock_unpoisoned(state);
            guard.last_error = Some(msg.clone());
            guard.clone()
        };
        fire_notify(notify, snapshot);
        anyhow!(msg)
    })
}

// ---------------------------------------------------------------------------
// Active librespot runtime & WebOsPlaybackEngine
// ---------------------------------------------------------------------------

struct ActiveRuntime {
    session: Session,
    cache: Option<Arc<Cache>>,
    player: Arc<Player>,
    mixer: Arc<dyn Mixer>,
    spirc: Option<Arc<Spirc>>,
    spirc_active: Arc<AtomicBool>,
    headless: bool,
    event_task: Option<tokio::task::JoinHandle<()>>,
    spirc_task: Option<tokio::task::JoinHandle<()>>,
    cluster_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for ActiveRuntime {
    fn drop(&mut self) {
        self.spirc_active.store(false, Ordering::Release);
        if let Some(spirc) = self.spirc.take()
            && let Err(err) = spirc.shutdown()
        {
            log::warn!("Spotify Connect shutdown on runtime drop failed: {err}");
        }
        self.player.stop();
        self.session.shutdown();
        if let Some(task) = self.cluster_task.take() {
            task.abort();
        }
        if let Some(task) = self.spirc_task.take() {
            task.abort();
        }
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
    }
}

/// Complete webOS 3.5 playback engine coordinating `librespot`, live async
/// `PlayerEvent` consumption, gapless queue transitions, [`WebOsAudioSink`],
/// 7s stall watchdog, exponential-backoff reconnect, and [`SoloistFallbackRouter`].
pub struct WebOsPlaybackEngine {
    config: EngineConfig,
    state: Arc<Mutex<LocalState>>,
    gapless: Arc<Mutex<GaplessQueueController>>,
    watch: Arc<Mutex<Watch>>,
    watchdog_wake: Arc<tokio::sync::Notify>,
    sink_bridge: Arc<SinkBridge>,
    normalisation_factor: Arc<AtomicU64>,
    runtime: Option<ActiveRuntime>,
    interrupted: Option<InterruptedPlayback>,
    disconnected_snapshot: Option<Arc<PlaybackSnapshot>>,
    soloist_router: SoloistFallbackRouter,
    notify: Arc<Mutex<Option<StateNotify>>>,
    last_credentials: Option<Credentials>,
    last_proxy: Option<reqwest::Url>,
    pending_seek_ms: Option<u32>,
    last_seek_dispatched_at: Option<Instant>,
}

impl WebOsPlaybackEngine {
    /// Creates a new webOS playback engine initialized from `config`.
    pub fn new(config: EngineConfig) -> Self {
        let state = LocalState::from_config(&config);
        let gapless = GaplessQueueController::new(config.gapless);
        let sink_bridge = SinkBridge::new();
        let normalisation_factor = sink_bridge.normalisation_factor_arc();
        sink_bridge.set_volume(config.initial_volume);
        Self {
            config,
            state: Arc::new(Mutex::new(state)),
            gapless: Arc::new(Mutex::new(gapless)),
            watch: Arc::new(Mutex::new(Watch::default())),
            watchdog_wake: Arc::new(tokio::sync::Notify::new()),
            sink_bridge,
            normalisation_factor,
            runtime: None,
            interrupted: None,
            disconnected_snapshot: None,
            soloist_router: SoloistFallbackRouter::new(),
            notify: Arc::new(Mutex::new(None)),
            last_credentials: None,
            last_proxy: None,
            pending_seek_ms: None,
            last_seek_dispatched_at: None,
        }
    }

    /// Registers an optional callback invoked whenever [`LocalState`] updates.
    pub fn set_notify(&mut self, notify: Option<StateNotify>) {
        *lock_unpoisoned(&self.notify) = notify;
    }

    /// Builds a live `librespot` [`Player`] wired to a headless
    /// [`WebOsAudioSink`] (no SDL2 device open, no network traffic) and spawns
    /// its async `Player::get_player_event_channel()` consumer task.
    ///
    /// Must be called inside a Tokio runtime context.
    pub fn with_headless_player(config: EngineConfig) -> Result<Self> {
        let mut engine = Self::new(config);
        let cache = engine.config.open_cache().ok().map(Arc::new);
        let session_config = engine.config.build_session_config(None);
        let session = Session::new(session_config, cache.as_deref().cloned());
        engine.attach_player(session, cache, true)?;
        Ok(engine)
    }

    /// Starts a live `librespot` [`Player`] wired to [`WebOsAudioSink::new`]
    /// and spawns its async `PlayerEvent` consumer task.
    pub fn start_local_player(&mut self, session: Session) -> Result<Arc<Player>> {
        let cache = self.config.open_cache().ok().map(Arc::new);
        self.attach_player(session, cache, false)
    }

    fn attach_player(
        &mut self,
        session: Session,
        cache: Option<Arc<Cache>>,
        headless: bool,
    ) -> Result<Arc<Player>> {
        let player_config = self
            .config
            .build_player_config(Some(Arc::clone(&self.normalisation_factor)));
        let mixer = self.config.build_soft_mixer()?;
        self.sink_bridge.bind_volume_getter(mixer.get_soft_volume());
        self.sink_bridge.set_volume(self.config.initial_volume);

        let eq = Arc::clone(&self.config.eq);
        let bridge = Arc::clone(&self.sink_bridge);
        let err_state = Arc::clone(&self.state);
        let err_notify = Arc::clone(&self.notify);
        let error_hook: AudioErrorHook = Arc::new(move |message: String| {
            let snapshot = {
                let mut state = lock_unpoisoned(&err_state);
                state.last_error = Some(message);
                state.clone()
            };
            fire_notify(&err_notify, snapshot);
        });

        let sink_builder: Box<dyn FnOnce() -> Box<dyn Sink> + Send> = if headless {
            Box::new(move || {
                let sink = WebOsAudioSink::with_output(WebOsAudioOutput::headless(), eq)
                    .with_error_hook(error_hook);
                Box::new(EngineAudioSink::new(sink, bridge))
            })
        } else {
            Box::new(move || {
                let sink = WebOsAudioSink::new(eq).with_error_hook(error_hook);
                Box::new(EngineAudioSink::new(sink, bridge))
            })
        };

        // Pass `NoOpVolume` to `Player::new` (matching upstream `src/player.rs:1194-1215`)
        // so volume changes apply at the output stage via `SinkBridge` with zero buffer lag.
        let player = Player::new(
            player_config,
            session.clone(),
            Box::new(NoOpVolume),
            sink_builder,
        );
        let event_rx = player.get_player_event_channel();
        let spirc_active = Arc::new(AtomicBool::new(false));
        let event_task = self.spawn_event_loop(
            event_rx,
            Some(Arc::clone(&player)),
            Arc::clone(&spirc_active),
        );

        let player_ref = Arc::clone(&player);
        self.runtime = Some(ActiveRuntime {
            session,
            cache,
            player,
            mixer,
            spirc: None,
            spirc_active,
            headless,
            event_task: Some(event_task),
            spirc_task: None,
            cluster_task: None,
        });
        Ok(player_ref)
    }

    /// Spawns an async task consuming `event_rx` into this engine's
    /// [`LocalState`], [`GaplessQueueController`], and 7s stall watchdog.
    pub fn spawn_event_consumer(
        &self,
        event_rx: mpsc::UnboundedReceiver<PlayerEvent>,
    ) -> tokio::task::JoinHandle<()> {
        let player = self.runtime.as_ref().map(|rt| Arc::clone(&rt.player));
        let spirc_active = self
            .runtime
            .as_ref()
            .map(|rt| Arc::clone(&rt.spirc_active))
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        self.spawn_event_loop(event_rx, player, spirc_active)
    }

    fn spawn_event_loop(
        &self,
        mut event_rx: mpsc::UnboundedReceiver<PlayerEvent>,
        player: Option<Arc<Player>>,
        spirc_active: Arc<AtomicBool>,
    ) -> tokio::task::JoinHandle<()> {
        let state = Arc::clone(&self.state);
        let gapless = Arc::clone(&self.gapless);
        let watch = Arc::clone(&self.watch);
        let watchdog_wake = Arc::clone(&self.watchdog_wake);
        let sink_bridge = Arc::clone(&self.sink_bridge);
        let notify = Arc::clone(&self.notify);
        tokio::spawn(async move {
            let mut watchdog_tick = tokio::time::interval(Duration::from_secs(1));
            watchdog_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut watchdog_armed = {
                let st = lock_unpoisoned(&state);
                !matches!(st.playback, Playback::Paused | Playback::Stopped)
            };
            loop {
                tokio::select! {
                    maybe_event = event_rx.recv() => {
                        let Some(event) = maybe_event else {
                            break;
                        };
                        let ctx = EventContext {
                            state: &state,
                            gapless: &gapless,
                            watch: &watch,
                            sink_bridge: &sink_bridge,
                            player: player.as_ref(),
                            spirc_active: spirc_active.load(Ordering::Acquire),
                            notify: &notify,
                        };
                        let _ = process_player_event(&ctx, &event, Instant::now());
                        let should_arm = {
                            let st = lock_unpoisoned(&state);
                            !matches!(st.playback, Playback::Paused | Playback::Stopped)
                        };
                        if should_arm && !watchdog_armed {
                            watchdog_tick.reset();
                        }
                        watchdog_armed = should_arm;
                    }
                    _ = watchdog_wake.notified() => {
                        let should_arm = {
                            let st = lock_unpoisoned(&state);
                            !matches!(st.playback, Playback::Paused | Playback::Stopped)
                        };
                        if should_arm && !watchdog_armed {
                            watchdog_tick.reset();
                        }
                        watchdog_armed = should_arm;
                    }
                    _ = watchdog_tick.tick(), if watchdog_armed => {
                        let now = Instant::now();
                        let snapshot = {
                            let mut st = lock_unpoisoned(&state);
                            let excused = st.last_error.as_deref() == Some(AUDIO_KEY_REFUSED);
                            let stalled = lock_unpoisoned(&watch).check(&mut st, now, excused);
                            stalled.then(|| st.clone())
                        };
                        if let Some(snapshot) = snapshot {
                            fire_notify(&notify, snapshot);
                        }
                    }
                }
            }
        })
    }

    /// Rebuilds the active standalone `Player` with updated `EngineConfig` settings
    /// (bitrate, ReplayGain normalisation, gapless), preserving the current track,
    /// position, and play state.
    pub fn reload_player(&mut self) -> Result<()> {
        let now = Instant::now();
        let Some(old_rt) = self.runtime.take() else {
            return Ok(());
        };
        if old_rt.spirc.is_some() {
            // Spirc holds its own `Arc<Player>` reference; keep runtime intact and
            // let `reload_player_async()` rebuild Spirc + Player together.
            self.runtime = Some(old_rt);
            return Ok(());
        }

        let (track_uri, position_ms, was_playing) = {
            let state = lock_unpoisoned(&self.state);
            (
                state.track_uri.clone(),
                state.effective_position_ms(now),
                state.playing || state.playback == Playback::Loading,
            )
        };

        let session = old_rt.session.clone();
        let cache = old_rt.cache.clone();
        let headless = old_rt.headless;
        old_rt.player.stop();
        if let Some(mut rt) = Some(old_rt) {
            if let Some(t) = rt.event_task.take() {
                t.abort();
            }
            // Prevent `Drop` from shutting down the shared `Session` we are reusing.
            let new_player = {
                // Temporarily swap out session? `Session::shutdown()` only closes
                // the session if we drop `rt`. Instead we construct a fresh session
                // from config if needed, or attach with the kept `session` when
                // `old_rt` is dropped? Wait: `old_rt.drop()` calls `session.shutdown()`!
                // So for a clean reload on standalone player, open a fresh `Session`
                // with the same cache or `Session::new`!
                let _ = &session;
                let fresh_session = Session::new(
                    self.config.build_session_config(self.last_proxy.clone()),
                    cache.as_deref().cloned(),
                );
                drop(rt);
                self.attach_player(fresh_session, cache, headless)?
            };
            if let Some(uri) = track_uri
                && let Ok(parsed) = SpotifyUri::from_uri(&uri)
            {
                new_player.load(parsed, was_playing, position_ms);
            }
        }
        Ok(())
    }

    /// Rebuilds both `Player` and `Spirc` (when active) with updated `EngineConfig`
    /// settings, preserving track, position, and play state.
    pub async fn reload_player_async(&mut self) -> Result<()> {
        let now = Instant::now();
        let has_spirc = self.runtime.as_ref().is_some_and(|rt| rt.spirc.is_some());
        if !has_spirc {
            return self.reload_player();
        }
        let Some(creds) = self.last_credentials.clone() else {
            return Err(anyhow!(
                "cannot reload Spotify Connect player without credentials"
            ));
        };
        let interrupted = {
            let state = lock_unpoisoned(&self.state);
            let pos = state.effective_position_ms(now);
            InterruptedPlayback {
                track_uri: state.track_uri.clone(),
                position_ms: pos,
                was_playing: state.playing || state.playback == Playback::Loading,
            }
        };
        self.interrupted = Some(interrupted);
        self.runtime = None;
        self.reconnect(Some(creds)).await
    }

    /// Connects to Spotify Connect as a [`DeviceType::Tv`] device using
    /// `credentials`, wiring `Session`, `Cache`, `Player`, `SoftMixer`,
    /// `Spirc`, cluster monitoring, and the live `PlayerEvent` consumer task.
    pub async fn connect(
        &mut self,
        credentials: Credentials,
        proxy: Option<reqwest::Url>,
    ) -> Result<()> {
        self.last_credentials = Some(credentials.clone());
        self.last_proxy = proxy.clone();
        let cache = Arc::new(self.config.open_cache()?);
        let session = Session::new(
            self.config.build_session_config(proxy),
            Some((*cache).clone()),
        );
        if self.runtime.is_none() {
            self.attach_player(session.clone(), Some(Arc::clone(&cache)), false)?;
        }
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow!("playback runtime not initialized"))?;

        let connect_config = self.config.build_connect_config();
        let (spirc, spirc_task) = Spirc::new(
            connect_config,
            session.clone(),
            credentials,
            Arc::clone(&runtime.player),
            Arc::clone(&runtime.mixer),
        )
        .await
        .context("unable to connect to Spotify on webOS")?;

        let spirc = Arc::new(spirc);
        runtime.player.set_session(session.clone());
        runtime.session = session.clone();
        runtime.cache = Some(cache);
        runtime.spirc = Some(Arc::clone(&spirc));
        runtime.spirc_active.store(true, Ordering::Release);

        let mut cluster_rx = spirc.watch_cluster_state();
        let mut queue_rx = spirc.watch_queue_list();
        let player_state_rx = spirc.watch_player_state();
        let initial_device_id = cluster_rx.borrow().active_device_id.clone();

        {
            let mut state = lock_unpoisoned(&self.state);
            state.session_connected = true;
            state.username = session.username();
            state.active_device_id = initial_device_id;
            state.last_error = None;
            state.stalled = false;
        }

        let cluster_state = Arc::clone(&self.state);
        let cluster_notify = Arc::clone(&self.notify);
        if let Some(prev) = runtime.cluster_task.take() {
            prev.abort();
        }
        runtime.cluster_task = Some(tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = cluster_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                        let device_id = cluster_rx.borrow_and_update().active_device_id.clone();
                        let snapshot = {
                            let mut st = lock_unpoisoned(&cluster_state);
                            set_if_changed(&mut st.active_device_id, device_id).then(|| st.clone())
                        };
                        if let Some(snapshot) = snapshot {
                            fire_notify(&cluster_notify, snapshot);
                        }
                    }
                    res = queue_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                        let q = queue_rx.borrow_and_update().clone();
                        let cur_uri = player_state_rx
                            .borrow()
                            .as_ref()
                            .and_then(|ps| ps.track.as_ref().map(|t| t.uri.clone()))
                            .filter(|u| !u.is_empty());
                        let snapshot = {
                            let mut st = lock_unpoisoned(&cluster_state);
                            let mut changed = false;
                            if &*st.queue_prev_uris != q.prev_tracks.as_slice() {
                                st.queue_prev_uris = SharedUriList::from(q.prev_tracks);
                                changed = true;
                            }
                            if &*st.queue_next_uris != q.next_tracks.as_slice() {
                                st.queue_next_uris = SharedUriList::from(q.next_tracks);
                                changed = true;
                            }
                            if let Some(u) = cur_uri {
                                changed |= set_if_changed(&mut st.queue_current_uri, Some(u));
                            } else if st.queue_current_uri.is_none() && st.track_uri.is_some() {
                                st.queue_current_uri = st.track_uri.clone();
                                changed = true;
                            }
                            if changed {
                                st.queue_sequence = st.queue_sequence.wrapping_add(1);
                                Some(st.clone())
                            } else {
                                None
                            }
                        };
                        if let Some(snapshot) = snapshot {
                            fire_notify(&cluster_notify, snapshot);
                        }
                    }
                }
            }
        }));

        let state_ref = Arc::clone(&self.state);
        let spirc_active_ref = Arc::clone(&runtime.spirc_active);
        let notify_ref = Arc::clone(&self.notify);
        if let Some(prev_task) = runtime.spirc_task.take() {
            prev_task.abort();
        }
        runtime.spirc_task = Some(tokio::spawn(async move {
            spirc_task.await;
            spirc_active_ref.store(false, Ordering::Release);
            let snapshot = {
                let mut state = lock_unpoisoned(&state_ref);
                state.session_connected = false;
                state.active_client.clear();
                state.active_device_id = None;
                state.clone()
            };
            fire_notify(&notify_ref, snapshot);
        }));

        Ok(())
    }

    /// Rebuilds the underlying `Session` and `Spirc` after a disconnect,
    /// re-attaches the kept `Player` via `player.set_session(...)`, and
    /// restores playback via `spirc.restore_playback(...)` or `LoadRequest`.
    pub async fn reconnect(&mut self, credentials: Option<Credentials>) -> Result<()> {
        let creds = credentials
            .or_else(|| self.last_credentials.clone())
            .ok_or_else(|| anyhow!("cannot reconnect without Spotify credentials"))?;
        let proxy = self.last_proxy.clone();
        self.connect(creds, proxy).await?;

        if let Some(runtime) = &self.runtime
            && let Some(spirc) = &runtime.spirc
        {
            let _ = lock_unpoisoned(&self.watch).begin_reload(Instant::now());
            if let Some(snapshot) = self.disconnected_snapshot.take() {
                record_spirc_result(
                    &self.state,
                    &self.notify,
                    "restore_playback",
                    spirc.restore_playback(snapshot),
                )?;
                self.interrupted = None;
                return Ok(());
            }
        }

        if let Some(saved) = self.interrupted.take()
            && let Some(uri) = saved.track_uri
        {
            let repeat = lock_unpoisoned(&self.state).repeat_mode();
            let shuffle = lock_unpoisoned(&self.state).shuffle;
            let queue = self.queue_snapshot();
            let (tracks, playing_track) = if queue.iter().any(|u| u == &uri) {
                (queue, Some(PlayingTrack::Uri(uri)))
            } else {
                (vec![uri], None)
            };
            if let Some(runtime) = &self.runtime
                && let Some(spirc) = &runtime.spirc
            {
                let options = LoadRequestOptions {
                    start_playing: saved.was_playing,
                    seek_to: saved.position_ms,
                    playing_track,
                    context_options: Some(LoadContextOptions::Options(Options {
                        shuffle,
                        repeat: repeat == RepeatMode::Context,
                        repeat_track: repeat == RepeatMode::Track,
                    })),
                };
                let request = LoadRequest::from_tracks(tracks, options);
                record_spirc_result(&self.state, &self.notify, "activate", spirc.activate())?;
                record_spirc_result(&self.state, &self.notify, "load", spirc.load(request))?;
            }
        }
        Ok(())
    }

    /// Attempts to reconnect with exponential backoff up to `max_attempts` times.
    pub async fn reconnect_with_backoff(
        &mut self,
        credentials: Option<Credentials>,
        max_attempts: u32,
    ) -> Result<()> {
        let backoff = ReconnectBackoff::default();
        let mut last_err = anyhow!("reconnect failed");
        for attempt in 0..max_attempts.max(1) {
            if attempt > 0 {
                tokio::time::sleep(backoff.delay_for_attempt(attempt - 1)).await;
            }
            match self.reconnect(credentials.clone()).await {
                Ok(()) => return Ok(()),
                Err(err) => {
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }

    /// Cleanly shuts down `Spirc`, `Player`, `Session`, and background tasks.
    pub fn shutdown(&mut self) {
        self.runtime = None;
        let mut state = lock_unpoisoned(&self.state);
        state.session_connected = false;
        state.active_client.clear();
        state.active_device_id = None;
        state.playback = Playback::Stopped;
        state.playing = false;
        state.loading = false;
        state.position_updated_at = None;
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    pub fn session_cache(&self) -> Option<Arc<Cache>> {
        self.runtime.as_ref().and_then(|rt| rt.cache.clone())
    }

    pub fn set_local_files_dirs(&mut self, dirs: Vec<PathBuf>) {
        self.config.extra_local_file_dirs = dirs;
    }

    pub fn enforce_storage_quota(&self) -> Result<Option<EvictionReport>> {
        let Some(manager) = &self.config.storage_cache else {
            return Ok(None);
        };
        let cache = self.session_cache();
        let guard = lock_unpoisoned(manager);
        let report = guard
            .enforce_quota(cache.as_deref())
            .context("unable to enforce storage cache quota")?;
        Ok(Some(report))
    }

    pub fn state_snapshot(&self) -> LocalState {
        lock_unpoisoned(&self.state).clone()
    }

    pub fn effective_position_ms(&self, now: Instant) -> u32 {
        lock_unpoisoned(&self.state).effective_position_ms(now)
    }

    pub fn active_device(&self) -> Option<String> {
        if let Some(runtime) = &self.runtime
            && let Some(spirc) = &runtime.spirc
        {
            return spirc
                .watch_cluster_state()
                .borrow()
                .active_device_id
                .clone();
        }
        lock_unpoisoned(&self.state).active_device_id.clone()
    }

    /// Evaluates the 7s stall watchdog at `now`; returns `true` when a new stall
    /// was detected and `LocalState` was frozen.
    pub fn check_stall(&self, now: Instant, excused: bool) -> bool {
        let snapshot = {
            let mut state = lock_unpoisoned(&self.state);
            let stalled = lock_unpoisoned(&self.watch).check(&mut state, now, excused);
            stalled.then(|| state.clone())
        };
        if let Some(snapshot) = snapshot {
            fire_notify(&self.notify, snapshot);
            true
        } else {
            false
        }
    }

    pub fn is_stalled(&self) -> bool {
        lock_unpoisoned(&self.watch).stalled
    }

    pub fn has_live_player(&self) -> bool {
        self.runtime.is_some()
    }

    /// Aborts any timed-out or interrupted crossfade handoff, reopening the sink write-gate.
    pub fn abort_crossfade_handoff(&self) {
        self.sink_bridge.abort_crossfade_handoff();
    }

    pub fn has_spirc(&self) -> bool {
        self.runtime
            .as_ref()
            .is_some_and(|rt| rt.spirc.is_some() && rt.spirc_active.load(Ordering::Acquire))
    }

    pub fn has_event_loop(&self) -> bool {
        self.runtime
            .as_ref()
            .and_then(|rt| rt.event_task.as_ref())
            .is_some_and(|task| !task.is_finished())
    }

    pub fn live_player(&self) -> Option<Arc<Player>> {
        self.runtime.as_ref().map(|rt| Arc::clone(&rt.player))
    }

    pub fn sink_bridge(&self) -> &Arc<SinkBridge> {
        &self.sink_bridge
    }

    pub fn normalisation_factor(&self) -> f64 {
        f64::from_bits(self.normalisation_factor.load(Ordering::Relaxed))
    }

    pub fn set_queue(&self, uris: Vec<String>, start_index: usize) {
        let mut gapless = lock_unpoisoned(&self.gapless);
        gapless.set_queue(uris, start_index);
    }

    pub fn enqueue(&self, uri: String) {
        lock_unpoisoned(&self.gapless).enqueue(uri);
    }

    pub fn queue_snapshot(&self) -> Vec<String> {
        lock_unpoisoned(&self.gapless).queue().to_vec()
    }

    pub fn session(&self) -> Option<&Session> {
        self.runtime.as_ref().map(|rt| &rt.session)
    }

    pub fn eq_handle(&self) -> SharedEq {
        Arc::clone(&self.config.eq)
    }

    pub fn gapless_metrics(&self) -> (u64, u64) {
        let gapless = lock_unpoisoned(&self.gapless);
        (gapless.gapless_transitions(), gapless.sink_resets())
    }

    pub fn interrupted_snapshot(&self) -> Option<InterruptedPlayback> {
        self.interrupted.clone()
    }

    pub fn pending_seek_ms(&self) -> Option<u32> {
        self.pending_seek_ms
    }

    /// Coalesces rapid seek requests (e.g. TV remote D-pad scrubbing) within
    /// `config.seek_debounce`, updating `LocalState.position_ms` immediately for
    /// UI responsiveness while dispatching at most once per debounce window.
    pub fn queue_seek(
        &mut self,
        requested_ms: u32,
        now: Instant,
    ) -> Result<Option<CommandOutcome>> {
        let clamped = {
            let mut state = lock_unpoisoned(&self.state);
            let c = if state.duration_ms > 0 {
                requested_ms.min(state.duration_ms)
            } else {
                requested_ms
            };
            state.position_ms = c;
            if state.playing && state.playback == Playback::Playing {
                state.position_updated_at = Some(now);
            }
            c
        };

        let should_dispatch = self
            .last_seek_dispatched_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= self.config.seek_debounce);

        if should_dispatch {
            self.pending_seek_ms = None;
            self.last_seek_dispatched_at = Some(now);
            let outcome = self.execute_seek_immediate(clamped, now)?;
            Ok(Some(outcome))
        } else {
            self.pending_seek_ms = Some(clamped);
            Ok(None)
        }
    }

    /// Flushes any pending coalesced seek immediately.
    pub fn flush_pending_seek(&mut self, now: Instant) -> Result<Option<CommandOutcome>> {
        let Some(ms) = self.pending_seek_ms.take() else {
            return Ok(None);
        };
        self.last_seek_dispatched_at = Some(now);
        let outcome = self.execute_seek_immediate(ms, now)?;
        Ok(Some(outcome))
    }

    fn execute_seek_immediate(
        &mut self,
        requested_ms: u32,
        now: Instant,
    ) -> Result<CommandOutcome> {
        let has_live_runtime = self.runtime.is_some();
        let clamped_ms = {
            let mut state = lock_unpoisoned(&self.state);
            let clamped = if state.duration_ms > 0 {
                requested_ms.min(state.duration_ms)
            } else {
                requested_ms
            };
            state.position_ms = clamped;
            if state.playing && state.playback == Playback::Playing {
                state.position_updated_at = Some(now);
            }
            // Increment `seek_sequence` here ONLY when no live `Player` will emit
            // `PlayerEvent::Seeked`, preventing double-increment per seek.
            if !has_live_runtime {
                state.seek_sequence = state.seek_sequence.wrapping_add(1);
            }
            clamped
        };
        let transition = lock_unpoisoned(&self.gapless).manual_seek();
        self.sink_bridge.abort_crossfade_handoff();
        self.sink_bridge.request_seek_flush();
        if let Some(runtime) = &self.runtime {
            if let Some(spirc) = &runtime.spirc {
                record_spirc_result(
                    &self.state,
                    &self.notify,
                    "seek",
                    spirc.set_position_ms(clamped_ms),
                )?;
            } else {
                runtime.player.seek(clamped_ms);
            }
        }
        Ok(CommandOutcome {
            transition: Some(transition),
            gapless_action: None,
            requires_player_reload: false,
            reconnect_required: false,
        })
    }

    pub fn soloist_router(&self) -> &SoloistFallbackRouter {
        &self.soloist_router
    }

    pub fn soloist_status(&self) -> &SoloistStatus {
        self.soloist_router.soloist_status()
    }

    /// Requests `preferred` playback backend, transparently falling back to
    /// [`PlaybackBackend::Librespot`] when Soloist is unsupported on webOS 3.5.
    pub fn request_backend(
        &mut self,
        preferred: PlaybackBackend,
        soloist_key: Option<&SoloistKey>,
    ) -> (PlaybackBackend, Option<SoloistFailure>) {
        let (resolved, failure) = self.soloist_router.select_backend(preferred, soloist_key);
        lock_unpoisoned(&self.state).active_backend = resolved;
        (resolved, failure)
    }

    /// Folds a `librespot` [`PlayerEvent`] into [`LocalState`] and updates
    /// [`GaplessQueueController`] for preload and natural track boundaries.
    pub fn handle_player_event(&self, event: &PlayerEvent, now: Instant) -> Option<GaplessAction> {
        let ctx = EventContext {
            state: &self.state,
            gapless: &self.gapless,
            watch: &self.watch,
            sink_bridge: &self.sink_bridge,
            player: self.runtime.as_ref().map(|rt| &rt.player),
            spirc_active: self
                .runtime
                .as_ref()
                .is_some_and(|rt| rt.spirc_active.load(Ordering::Acquire)),
            notify: &self.notify,
        };
        process_player_event(&ctx, event, now)
    }

    /// Convenience helper setting volume by percentage (`0..=100`).
    pub fn set_volume_percent(&mut self, percent: u8) -> Result<u16> {
        let volume = percent_to_volume_u16(percent);
        self.execute_command(PlaybackCommand::SetVolume(volume))?;
        Ok(volume)
    }

    /// Executes a [`PlaybackCommand`], validating bounds, updating local state
    /// and gapless queue transitions, signaling the sink bridge, and forwarding
    /// to any active `librespot` `Player` / `Spirc` / `SoftMixer`.
    pub fn execute_command(&mut self, command: PlaybackCommand) -> Result<CommandOutcome> {
        let now = Instant::now();
        match command {
            PlaybackCommand::Play => {
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        record_spirc_result(&self.state, &self.notify, "play", spirc.play())?;
                    } else {
                        runtime.player.play();
                    }
                }
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.playback = Playback::Playing;
                    state.playing = true;
                    state.position_updated_at = Some(now);
                }
                self.watchdog_wake.notify_one();
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::Pause => {
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        record_spirc_result(&self.state, &self.notify, "pause", spirc.pause())?;
                    } else {
                        runtime.player.pause();
                    }
                }
                let mut state = lock_unpoisoned(&self.state);
                state.position_ms = state.effective_position_ms(now);
                state.position_updated_at = None;
                state.playback = Playback::Paused;
                state.playing = false;
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::TogglePlayPause => {
                let is_playing = lock_unpoisoned(&self.state).playing;
                if is_playing {
                    self.execute_command(PlaybackCommand::Pause)
                } else {
                    self.execute_command(PlaybackCommand::Play)
                }
            }
            PlaybackCommand::CrossfadeNext => {
                self.sink_bridge.begin_crossfade_handoff();
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    if let Err(err) =
                        record_spirc_result(&self.state, &self.notify, "next", spirc.next())
                    {
                        self.sink_bridge.abort_crossfade_handoff();
                        return Err(err);
                    }
                    let mut state = lock_unpoisoned(&self.state);
                    state.preloaded_uri = None;
                    return Ok(CommandOutcome {
                        transition: Some(TransitionKind::GaplessNatural),
                        gapless_action: None,
                        requires_player_reload: false,
                        reconnect_required: false,
                    });
                }
                let action = lock_unpoisoned(&self.gapless).manual_next();
                if let Some(runtime) = &self.runtime
                    && let GaplessAction::LoadFresh {
                        ref uri, start_ms, ..
                    } = action
                    && let Ok(parsed) = SpotifyUri::from_uri(uri)
                {
                    runtime.player.load(parsed, true, start_ms);
                }
                let mut state = lock_unpoisoned(&self.state);
                state.preloaded_uri = None;
                match &action {
                    GaplessAction::LoadFresh { uri, start_ms, .. } => {
                        state.track_uri = Some(uri.clone());
                        state.position_ms = *start_ms;
                        state.position_updated_at = state.playing.then_some(now);
                    }
                    GaplessAction::QueueExhausted => {
                        self.sink_bridge.abort_crossfade_handoff();
                        state.playback = Playback::Stopped;
                        state.playing = false;
                        state.position_ms = 0;
                        state.position_updated_at = None;
                    }
                    _ => {}
                }
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::GaplessNatural),
                    gapless_action: Some(action),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::CrossfadeRepeatRestart => {
                self.sink_bridge.begin_crossfade_handoff();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "seek",
                            spirc.set_position_ms(0),
                        ) {
                            self.sink_bridge.abort_crossfade_handoff();
                            return Err(err);
                        }
                    } else {
                        runtime.player.seek(0);
                    }
                }
                let mut state = lock_unpoisoned(&self.state);
                state.position_ms = 0;
                state.position_updated_at = state.playing.then_some(now);
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::GaplessNatural),
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::Next => {
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    if let Err(err) =
                        record_spirc_result(&self.state, &self.notify, "next", spirc.next())
                    {
                        self.sink_bridge.stopped();
                        return Err(err);
                    }
                    let mut state = lock_unpoisoned(&self.state);
                    state.preloaded_uri = None;
                    return Ok(CommandOutcome {
                        transition: Some(TransitionKind::ManualInterrupt),
                        gapless_action: None,
                        requires_player_reload: false,
                        reconnect_required: false,
                    });
                }
                let action = lock_unpoisoned(&self.gapless).manual_next();
                if let Some(runtime) = &self.runtime
                    && let GaplessAction::LoadFresh {
                        ref uri, start_ms, ..
                    } = action
                    && let Ok(parsed) = SpotifyUri::from_uri(uri)
                {
                    runtime.player.load(parsed, true, start_ms);
                }
                let mut state = lock_unpoisoned(&self.state);
                state.preloaded_uri = None;
                match &action {
                    GaplessAction::LoadFresh { uri, start_ms, .. } => {
                        state.track_uri = Some(uri.clone());
                        state.position_ms = *start_ms;
                        state.position_updated_at = state.playing.then_some(now);
                    }
                    GaplessAction::QueueExhausted => {
                        self.sink_bridge.stopped();
                        state.playback = Playback::Stopped;
                        state.playing = false;
                        state.position_ms = 0;
                        state.position_updated_at = None;
                    }
                    _ => {}
                }
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: Some(action),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::Previous => {
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    if let Err(err) =
                        record_spirc_result(&self.state, &self.notify, "previous", spirc.prev())
                    {
                        self.sink_bridge.stopped();
                        return Err(err);
                    }
                    let mut state = lock_unpoisoned(&self.state);
                    state.preloaded_uri = None;
                    return Ok(CommandOutcome {
                        transition: Some(TransitionKind::ManualInterrupt),
                        gapless_action: None,
                        requires_player_reload: false,
                        reconnect_required: false,
                    });
                }
                let action = lock_unpoisoned(&self.gapless).manual_previous();
                if let Some(runtime) = &self.runtime
                    && let GaplessAction::LoadFresh {
                        ref uri, start_ms, ..
                    } = action
                    && let Ok(parsed) = SpotifyUri::from_uri(uri)
                {
                    runtime.player.load(parsed, true, start_ms);
                }
                let mut state = lock_unpoisoned(&self.state);
                state.preloaded_uri = None;
                match &action {
                    GaplessAction::LoadFresh { uri, start_ms, .. } => {
                        state.track_uri = Some(uri.clone());
                        state.position_ms = *start_ms;
                        state.position_updated_at = state.playing.then_some(now);
                    }
                    GaplessAction::QueueExhausted => {
                        self.sink_bridge.stopped();
                        state.playback = Playback::Stopped;
                        state.playing = false;
                        state.position_ms = 0;
                        state.position_updated_at = None;
                    }
                    _ => {}
                }
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: Some(action),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::Seek(requested_ms) => {
                self.pending_seek_ms = None;
                self.last_seek_dispatched_at = Some(now);
                self.execute_seek_immediate(requested_ms, now)
            }
            PlaybackCommand::SeekCoalesced(requested_ms) => Ok(self
                .queue_seek(requested_ms, now)?
                .unwrap_or_else(CommandOutcome::none)),
            PlaybackCommand::FlushPendingSeek => Ok(self
                .flush_pending_seek(now)?
                .unwrap_or_else(CommandOutcome::none)),
            PlaybackCommand::SetVolume(volume) => {
                if let Some(runtime) = &self.runtime {
                    runtime.mixer.set_volume(volume);
                }
                self.sink_bridge.set_volume(volume);
                self.config.initial_volume = volume;
                lock_unpoisoned(&self.state).volume = volume;
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "set_volume",
                        spirc.set_volume(volume),
                    )?;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::SetShuffle(enabled) => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "shuffle",
                        spirc.shuffle(enabled),
                    )?;
                }
                lock_unpoisoned(&self.gapless).set_shuffle(enabled);
                lock_unpoisoned(&self.state).shuffle = enabled;
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::SetRepeat(mode) => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    match mode {
                        RepeatMode::Off => {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat_track",
                                spirc.repeat_track(false),
                            )?;
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat",
                                spirc.repeat(false),
                            )?;
                        }
                        RepeatMode::Context => {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat_track",
                                spirc.repeat_track(false),
                            )?;
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat",
                                spirc.repeat(true),
                            )?;
                        }
                        RepeatMode::Track => {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat",
                                spirc.repeat(false),
                            )?;
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "repeat_track",
                                spirc.repeat_track(true),
                            )?;
                        }
                    }
                }
                lock_unpoisoned(&self.gapless).set_repeat(mode);
                lock_unpoisoned(&self.state).set_repeat_mode(mode);
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::LoadUri { uri, start_ms } => {
                let parsed = SpotifyUri::from_uri(&uri)
                    .with_context(|| format!("invalid Spotify URI: {uri}"))?;
                let action = lock_unpoisoned(&self.gapless).manual_load(uri.clone(), start_ms);
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        let repeat = lock_unpoisoned(&self.state).repeat_mode();
                        let shuffle = lock_unpoisoned(&self.state).shuffle;
                        let options = LoadRequestOptions {
                            start_playing: true,
                            seek_to: start_ms,
                            playing_track: None,
                            context_options: Some(LoadContextOptions::Options(Options {
                                shuffle,
                                repeat: repeat == RepeatMode::Context,
                                repeat_track: repeat == RepeatMode::Track,
                            })),
                        };
                        let request = LoadRequest::from_tracks(vec![uri.clone()], options);
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "activate",
                            spirc.activate(),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "load",
                            spirc.load(request),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                    } else {
                        runtime.player.load(parsed, true, start_ms);
                    }
                }
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.playback = Playback::Loading;
                    state.loading = true;
                    state.loading_uri = Some(uri.clone());
                    state.track_uri = Some(uri.clone());
                    state.track_name.clear();
                    state.artist_names.clear();
                    state.album_name.clear();
                    state.is_local_track = uri.starts_with("spotify:local:");
                    state.position_ms = start_ms;
                    state.position_updated_at = None;
                    state.preloaded_uri = None;
                    state.last_error = None;
                }
                self.watchdog_wake.notify_one();
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: Some(action),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::LoadContext {
                context_uri,
                offset_uri,
                start_ms,
                shuffle,
            } => {
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        let repeat = lock_unpoisoned(&self.state).repeat_mode();
                        let options = LoadRequestOptions {
                            start_playing: true,
                            seek_to: start_ms,
                            playing_track: offset_uri.clone().map(PlayingTrack::Uri),
                            context_options: Some(LoadContextOptions::Options(Options {
                                shuffle,
                                repeat: repeat == RepeatMode::Context,
                                repeat_track: repeat == RepeatMode::Track,
                            })),
                        };
                        let request = LoadRequest::from_context_uri(context_uri.clone(), options);
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "activate",
                            spirc.activate(),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "load",
                            spirc.load(request),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                    } else if let Some(ref uri) = offset_uri
                        && let Ok(parsed) = SpotifyUri::from_uri(uri)
                    {
                        runtime.player.load(parsed, true, start_ms);
                    }
                }
                lock_unpoisoned(&self.gapless).set_shuffle(shuffle);
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.playback = Playback::Loading;
                    state.loading = true;
                    state.shuffle = shuffle;
                    state.loading_uri = offset_uri.clone();
                    state.track_uri = offset_uri;
                    state.track_name.clear();
                    state.artist_names.clear();
                    state.album_name.clear();
                    state.is_local_track = false;
                    state.position_ms = start_ms;
                    state.position_updated_at = None;
                    state.preloaded_uri = None;
                    state.last_error = None;
                }
                self.watchdog_wake.notify_one();
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::LoadTracks {
                uris,
                start_index,
                start_ms,
                shuffle,
            } => {
                if uris.is_empty() {
                    return Ok(CommandOutcome::none());
                }
                let clamped = start_index.min(uris.len().saturating_sub(1));
                let chosen_uri = uris[clamped].clone();
                {
                    let mut gapless = lock_unpoisoned(&self.gapless);
                    gapless.set_queue(uris.clone(), clamped);
                    gapless.set_shuffle(shuffle);
                }
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        let repeat = lock_unpoisoned(&self.state).repeat_mode();
                        let options = LoadRequestOptions {
                            start_playing: true,
                            seek_to: start_ms,
                            playing_track: Some(PlayingTrack::Uri(chosen_uri.clone())),
                            context_options: Some(LoadContextOptions::Options(Options {
                                shuffle,
                                repeat: repeat == RepeatMode::Context,
                                repeat_track: repeat == RepeatMode::Track,
                            })),
                        };
                        let request = LoadRequest::from_tracks(uris, options);
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "activate",
                            spirc.activate(),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                        if let Err(err) = record_spirc_result(
                            &self.state,
                            &self.notify,
                            "load",
                            spirc.load(request),
                        ) {
                            self.sink_bridge.stopped();
                            return Err(err);
                        }
                    } else if let Ok(parsed) = SpotifyUri::from_uri(&chosen_uri) {
                        runtime.player.load(parsed, true, start_ms);
                    }
                }
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.playback = Playback::Loading;
                    state.loading = true;
                    state.shuffle = shuffle;
                    state.loading_uri = Some(chosen_uri.clone());
                    state.track_uri = Some(chosen_uri.clone());
                    state.track_name.clear();
                    state.artist_names.clear();
                    state.album_name.clear();
                    state.is_local_track = chosen_uri.starts_with("spotify:local:");
                    state.position_ms = start_ms;
                    state.position_updated_at = None;
                    state.preloaded_uri = None;
                    state.last_error = None;
                }
                self.watchdog_wake.notify_one();
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::ReplaceQueue {
                uris,
                current_index,
            } => {
                if !uris.is_empty() {
                    let clamped = current_index.min(uris.len().saturating_sub(1));
                    let mut gapless = lock_unpoisoned(&self.gapless);
                    gapless.set_queue(uris, clamped);
                    gapless.set_shuffle(false);
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::AddToQueue(uri) => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    let parsed = SpotifyUri::from_uri(&uri)
                        .with_context(|| format!("invalid queue Spotify URI: {uri}"))?;
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "add_to_queue",
                        spirc.add_to_queue(parsed),
                    )?;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::RemoveNextTrack { index, uri } => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    let parsed = SpotifyUri::from_uri(&uri)
                        .with_context(|| format!("invalid remove_next_track URI: {uri}"))?;
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "remove_next_track",
                        spirc.remove_next_track(index, parsed),
                    )?;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::ClearQueue => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    record_spirc_result(
                        &self.state,
                        &self.notify,
                        "clear_queue",
                        spirc.clear_queue(),
                    )?;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::ReorderUpcomingQueue {
                remove_uris,
                readd_uris,
            } => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    for uri in &remove_uris {
                        if let Ok(parsed) = SpotifyUri::from_uri(uri) {
                            let _ = record_spirc_result(
                                &self.state,
                                &self.notify,
                                "remove_next_track",
                                spirc.remove_next_track(0, parsed),
                            );
                        }
                    }
                    for uri in &readd_uris {
                        if let Ok(parsed) = SpotifyUri::from_uri(uri) {
                            let _ = record_spirc_result(
                                &self.state,
                                &self.notify,
                                "add_to_queue",
                                spirc.add_to_queue(parsed),
                            );
                        }
                    }
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::PlayQueueItem { skip_uris } => {
                self.sink_bridge.interrupt();
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    for uri in &skip_uris {
                        if let Ok(parsed) = SpotifyUri::from_uri(uri) {
                            let _ = record_spirc_result(
                                &self.state,
                                &self.notify,
                                "remove_next_track",
                                spirc.remove_next_track(0, parsed),
                            );
                        }
                    }
                    if let Err(err) =
                        record_spirc_result(&self.state, &self.notify, "next", spirc.next())
                    {
                        self.sink_bridge.stopped();
                        return Err(err);
                    }
                }
                Ok(CommandOutcome {
                    transition: Some(TransitionKind::ManualInterrupt),
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::PreloadNext(uri) => {
                let parsed = SpotifyUri::from_uri(&uri)
                    .with_context(|| format!("invalid preload Spotify URI: {uri}"))?;
                if let Some(runtime) = &self.runtime
                    && !runtime.spirc_active.load(Ordering::Acquire)
                {
                    runtime.player.preload(parsed);
                }
                lock_unpoisoned(&self.gapless).set_preloaded_uri(Some(uri.clone()));
                lock_unpoisoned(&self.state).preloaded_uri = Some(uri.clone());
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: Some(GaplessAction::Preload(uri)),
                    requires_player_reload: false,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::UpdateBitrate(bitrate_kbps) => {
                let canonical = canonical_bitrate_kbps(bitrate_kbps);
                let changed = self.config.bitrate_kbps != canonical;
                self.config.bitrate_kbps = canonical;
                lock_unpoisoned(&self.state).bitrate_kbps = canonical;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetNormalisation(enabled) => {
                let changed = self.config.normalisation != enabled;
                self.config.normalisation = enabled;
                lock_unpoisoned(&self.state).normalisation_enabled = enabled;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetNormalisationType(norm_type) => {
                let changed = self.config.normalisation_type != norm_type;
                self.config.normalisation_type = norm_type;
                lock_unpoisoned(&self.state).normalisation_type = norm_type;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetNormalisationMethod(method) => {
                let changed = self.config.normalisation_method != method;
                self.config.normalisation_method = method;
                lock_unpoisoned(&self.state).normalisation_method = method;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetNormalisationPregainDb(pregain_db) => {
                let changed =
                    (self.config.normalisation_pregain_db - pregain_db).abs() > f64::EPSILON;
                self.config.normalisation_pregain_db = pregain_db;
                lock_unpoisoned(&self.state).normalisation_pregain_db = pregain_db;
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::SetGapless(enabled) => {
                let changed = self.config.gapless != enabled;
                self.config.gapless = enabled;
                lock_unpoisoned(&self.gapless).set_gapless(enabled);
                {
                    let mut state = lock_unpoisoned(&self.state);
                    state.gapless_enabled = enabled;
                    if !enabled {
                        state.preloaded_uri = None;
                    }
                }
                if changed && self.runtime.is_some() {
                    self.reload_player()?;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::PauseForBackground => {
                self.sink_bridge.on_lifecycle_background();
                let was_playing = lock_unpoisoned(&self.state).playing;
                if was_playing {
                    if let Some(runtime) = &self.runtime {
                        if let Some(spirc) = &runtime.spirc {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "background_pause",
                                spirc.pause(),
                            )?;
                        } else {
                            runtime.player.pause();
                        }
                    }
                    let mut state = lock_unpoisoned(&self.state);
                    state.position_ms = state.effective_position_ms(now);
                    state.position_updated_at = None;
                    state.playback = Playback::Paused;
                    state.playing = false;
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::ResumeFromForeground => {
                let should_resume = self.sink_bridge.on_lifecycle_foreground();
                if should_resume {
                    if let Some(runtime) = &self.runtime {
                        if let Some(spirc) = &runtime.spirc {
                            record_spirc_result(
                                &self.state,
                                &self.notify,
                                "foreground_resume",
                                spirc.play(),
                            )?;
                        } else {
                            runtime.player.play();
                        }
                    }
                    let resumed_playing = {
                        let mut state = lock_unpoisoned(&self.state);
                        if state.track_uri.is_some() {
                            state.playback = Playback::Playing;
                            state.playing = true;
                            state.position_updated_at = Some(now);
                            true
                        } else {
                            false
                        }
                    };
                    if resumed_playing {
                        self.watchdog_wake.notify_one();
                    }
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::DuckAudio => {
                self.sink_bridge.set_ducking(true);
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::UnduckAudio => {
                self.sink_bridge.set_ducking(false);
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::ReleaseFocus => {
                self.sink_bridge.release_focus();
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::Disconnect => {
                let mut state = lock_unpoisoned(&self.state);
                let position_ms = state.effective_position_ms(now);
                self.interrupted = Some(InterruptedPlayback {
                    track_uri: state.track_uri.clone(),
                    position_ms,
                    was_playing: state.playing || state.playback == Playback::Loading,
                });
                state.session_connected = false;
                state.active_client.clear();
                state.active_device_id = None;
                state.position_ms = position_ms;
                state.position_updated_at = None;
                if let Some(runtime) = &mut self.runtime {
                    runtime.spirc_active.store(false, Ordering::Release);
                    if let Some(task) = runtime.cluster_task.take() {
                        task.abort();
                    }
                    if let Some(task) = runtime.spirc_task.take() {
                        task.abort();
                    }
                    if let Some(spirc) = runtime.spirc.take() {
                        self.disconnected_snapshot = spirc.disconnected_playback();
                        if let Err(err) = spirc.shutdown() {
                            log::warn!("Spotify Connect disconnect shutdown failed: {err}");
                        }
                    }
                    runtime.session.shutdown();
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::Reconnect => {
                let connected = self
                    .runtime
                    .as_ref()
                    .is_some_and(|rt| rt.spirc.is_some() && !rt.session.is_invalid());
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: false,
                    reconnect_required: !connected,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use librespot_metadata::artist::{ArtistWithRole, ArtistsWithRole};

    fn sample_uri(suffix: &str) -> SpotifyUri {
        SpotifyUri::from_uri(&format!("spotify:track:{suffix}")).expect("valid sample track uri")
    }

    fn sample_audio_item(uri_str: &str, name: &str, duration_ms: u32, local: bool) -> AudioItem {
        let track_id = SpotifyUri::from_uri(uri_str).expect("valid uri");
        let unique_fields = if local {
            UniqueFields::Local {
                artists: Some("Local Artist".into()),
                album: Some("Local Album".into()),
                album_artists: None,
                number: Some(1),
                disc_number: Some(1),
                path: PathBuf::from("/media/usb0/local.mp3"),
            }
        } else {
            UniqueFields::Track {
                artists: ArtistsWithRole(vec![ArtistWithRole {
                    id: SpotifyUri::from_uri("spotify:artist:0000000000000000000001").unwrap(),
                    name: "Test Artist".into(),
                    role: Default::default(),
                }]),
                album: "Test Album".into(),
                album_artists: vec![],
                popularity: 50,
                number: 1,
                disc_number: 1,
            }
        };

        AudioItem {
            track_id,
            uri: uri_str.to_string(),
            files: Default::default(),
            name: name.to_string(),
            covers: vec![],
            language: vec![],
            duration_ms,
            is_explicit: false,
            availability: Ok(()),
            alternatives: None,
            unique_fields,
        }
    }

    #[test]
    fn bitrate_mapping_and_player_config_match_upstream() {
        assert_eq!(map_bitrate(96), Bitrate::Bitrate96);
        assert_eq!(map_bitrate(160), Bitrate::Bitrate160);
        assert_eq!(map_bitrate(320), Bitrate::Bitrate320);
        assert_eq!(map_bitrate(0), Bitrate::Bitrate320);
        assert_eq!(map_bitrate(999), Bitrate::Bitrate320);

        let cfg = EngineConfig {
            device_name: "Living Room LG".into(),
            bitrate_kbps: 160,
            normalisation: true,
            autoplay: false,
            gapless: true,
            local_files: Some(PathBuf::from("/media/usb1/Music")),
            initial_volume: 42_000,
            ..EngineConfig::default()
        };

        let pcfg = cfg.build_player_config(None);
        let defaults = PlayerConfig::default();
        assert_eq!(pcfg.bitrate, Bitrate::Bitrate160);
        assert!(pcfg.gapless);
        assert!(pcfg.normalisation);
        assert_eq!(pcfg.normalisation_type, NormalisationType::Auto);
        assert_eq!(pcfg.normalisation_method, NormalisationMethod::Dynamic);
        assert!(!pcfg.passthrough);
        assert_eq!(
            pcfg.normalisation_pregain_db,
            defaults.normalisation_pregain_db
        );
        assert_eq!(
            pcfg.normalisation_threshold_dbfs,
            defaults.normalisation_threshold_dbfs
        );
        assert_eq!(pcfg.normalisation_knee_db, defaults.normalisation_knee_db);
        assert_eq!(
            pcfg.normalisation_attack_cf,
            defaults.normalisation_attack_cf
        );
        assert_eq!(
            pcfg.normalisation_release_cf,
            defaults.normalisation_release_cf
        );
        assert_eq!(
            pcfg.local_file_directories,
            vec![PathBuf::from("/media/usb1/Music")]
        );

        let ccfg = cfg.build_connect_config();
        assert_eq!(ccfg.device_type, DeviceType::Tv);
        assert_eq!(ccfg.initial_volume, 42_000);
        assert!(!ccfg.disable_volume);
        assert_eq!(ccfg.volume_steps, 64);

        let scfg = cfg.build_session_config(None);
        assert_eq!(scfg.device_id, cfg.device_id());
        assert_eq!(scfg.autoplay, Some(false));
    }

    #[test]
    fn stale_play_request_id_and_session_disconnected_match_upstream() {
        let mut state = LocalState::default();
        let u1 = sample_uri("1111111111111111111111");
        let u2 = sample_uri("2222222222222222222222");
        let t0 = Instant::now();

        state.apply_player_event(
            &PlayerEvent::SessionConnected {
                connection_id: "c1".into(),
                user_name: "tv_user".into(),
            },
            t0,
        );
        state.apply_player_event(
            &PlayerEvent::PlayRequestIdChanged { play_request_id: 2 },
            t0,
        );
        state.apply_player_event(
            &PlayerEvent::Playing {
                play_request_id: 2,
                track_id: u2.clone(),
                position_ms: 5_000,
            },
            t0,
        );

        // Delayed Stopped / EndOfTrack / Unavailable from play_request_id 1 MUST be ignored.
        assert!(!state.apply_player_event(
            &PlayerEvent::Stopped {
                play_request_id: 1,
                track_id: u1.clone(),
            },
            t0
        ));
        assert!(!state.apply_player_event(
            &PlayerEvent::Unavailable {
                play_request_id: 1,
                track_id: u1,
            },
            t0
        ));
        assert!(state.playing);
        assert_eq!(state.playback, Playback::Playing);
        assert_eq!(state.track_uri.as_deref(), Some(u2.to_uri().as_str()));
        assert_eq!(state.last_error, None);

        // SessionDisconnected means Connect device became inactive, NOT session death.
        state.apply_player_event(
            &PlayerEvent::SessionClientChanged {
                client_id: "cid".into(),
                client_name: "Phone".into(),
                client_brand_name: "Phone".into(),
                client_model_name: "Model".into(),
            },
            t0,
        );
        assert!(state.apply_player_event(
            &PlayerEvent::SessionDisconnected {
                connection_id: "c1".into(),
                user_name: "tv_user".into(),
            },
            t0
        ));
        assert!(
            state.session_connected,
            "SessionDisconnected must not clear session_connected"
        );
        assert!(state.active_client.is_empty());
        assert!(!state.playing);
    }

    #[test]
    fn gapless_end_of_track_followed_by_track_changed_is_natural() {
        let mut ctrl = GaplessQueueController::new(true);
        let u1 = "spotify:track:1111111111111111111111".to_string();
        let u2 = "spotify:track:2222222222222222222222".to_string();
        let u3 = "spotify:track:3333333333333333333333".to_string();
        ctrl.set_queue(vec![u1.clone(), u2.clone(), u3.clone()], 0);

        assert_eq!(
            ctrl.on_time_to_preload(),
            Some(GaplessAction::Preload(u2.clone()))
        );
        assert_eq!(
            ctrl.on_end_of_track(),
            GaplessAction::AdvanceGapless {
                uri: u2.clone(),
                was_preloaded: true,
            }
        );
        // Subsequent TrackChanged for u2 MUST be classified as GaplessNatural and not double-counted.
        assert_eq!(ctrl.on_track_changed(&u2), TransitionKind::GaplessNatural);
        assert_eq!(ctrl.gapless_transitions(), 1);
        assert_eq!(ctrl.sink_resets(), 0);

        // Previous when current is unavailable returns QueueExhausted.
        ctrl.set_queue(vec![u1.clone()], 0);
        ctrl.mark_unavailable(&u1);
        assert_eq!(ctrl.manual_previous(), GaplessAction::QueueExhausted);
    }

    #[test]
    fn volume_scaling_round_trips_cleanly() {
        assert_eq!(volume_u16_to_percent(0), 0);
        assert_eq!(volume_u16_to_percent(u16::MAX), 100);
        assert_eq!(percent_to_volume_u16(0), 0);
        assert_eq!(percent_to_volume_u16(100), u16::MAX);
        assert_eq!(percent_to_volume_u16(150), u16::MAX);
        for pct in 0..=100_u8 {
            let raw = percent_to_volume_u16(pct);
            assert_eq!(volume_u16_to_percent(raw), pct);
        }
    }

    #[test]
    fn soloist_failure_matches_upstream_exact_variants_and_retries() {
        assert!(!SoloistEngine::supported());
        let mut engine = SoloistEngine::new();
        assert_eq!(engine.start(None), Err(SoloistFailure::Unsupported));
        assert_eq!(
            engine.status(),
            &SoloistStatus::Failed(SoloistFailure::Unsupported)
        );

        // Non-retriable failures matching upstream/src/soloist/mod.rs:68-73 verbatim.
        for fatal in [
            SoloistFailure::Unsupported,
            SoloistFailure::InvalidKey,
            SoloistFailure::KeyStore,
            SoloistFailure::Expired,
            SoloistFailure::BadBuild,
        ] {
            assert!(!fatal.retries(), "{fatal:?} must not auto-retry");
        }
        // Transient failures that may retry (including NotSignedIn).
        for transient in [
            SoloistFailure::NotSignedIn,
            SoloistFailure::Download,
            SoloistFailure::NotReady,
            SoloistFailure::SlowStart,
            SoloistFailure::Stopped,
            SoloistFailure::Unstable,
            SoloistFailure::AudioLost,
            SoloistFailure::Other("transient".into()),
        ] {
            assert!(transient.retries(), "{transient:?} should be retriable");
        }

        let item = sample_audio_item("spotify:local:a:b:c:10", "Local", 10_000, true);
        let mut state = LocalState::default();
        state.apply_player_event(
            &PlayerEvent::TrackChanged {
                audio_item: Box::new(item),
            },
            Instant::now(),
        );
        assert!(state.is_local_track);
    }

    #[tokio::test]
    async fn live_player_event_loop_consumes_librespot_player_events() {
        let engine = WebOsPlaybackEngine::with_headless_player(EngineConfig::default())
            .expect("headless player");
        assert!(engine.has_event_loop());
        let player = engine.live_player().expect("live player");

        // Trigger a real event directly from librespot::Player's event channel.
        player.emit_volume_changed_event(54_321);
        player.emit_shuffle_changed_event(true);

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let s = engine.state_snapshot();
            if s.volume == 54_321 && s.shuffle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let final_state = engine.state_snapshot();
        assert_eq!(final_state.volume, 54_321);
        assert!(final_state.shuffle);
    }

    #[test]
    fn loading_next_track_during_crossfade_does_not_clobber_outgoing_position() {
        let mut state = LocalState::default();
        let t0 = Instant::now();
        let track_a = SpotifyUri::from_uri("spotify:track:4cOdK2wGLETKBW3PvgPWqT").unwrap();
        let track_b = SpotifyUri::from_uri("spotify:track:0VjIjW4GlUZAMYd2vXMi3b").unwrap();

        state.apply_player_event(
            &PlayerEvent::Playing {
                play_request_id: 1,
                track_id: track_a,
                position_ms: 195_000,
            },
            t0,
        );
        assert_eq!(state.position_ms, 195_000);
        assert!(state.position_updated_at.is_some());

        // Incoming Track B emits Loading(0) before TrackChanged: outgoing Track A's
        // position_ms and clock must remain intact so the seekbar never snaps to 00:00.
        state.apply_player_event(
            &PlayerEvent::Loading {
                play_request_id: 2,
                track_id: track_b,
                position_ms: 0,
            },
            t0,
        );
        assert_eq!(state.position_ms, 195_000);
        assert!(state.position_updated_at.is_some());
    }

    #[test]
    fn crossfade_survives_librespot_stop_event_and_duplicate_start_calls() {
        use crate::platform::webos::audio::{
            WebOsAudioOutput, WebOsAudioSink, begin_crossfade_capture, cancel_crossfade,
            is_crossfade_active, is_crossfade_tail_ready, set_crossfade_ms,
        };
        use librespot_playback::audio_backend::Sink;
        use librespot_playback::convert::Converter;
        use librespot_playback::decoder::AudioPacket;

        cancel_crossfade();
        set_crossfade_ms(600);

        let eq = crate::eq::SharedEq::new(std::sync::Mutex::new(crate::eq::EqSettings::default()));
        let bridge = SinkBridge::new();
        bridge.set_volume(u16::MAX);
        let inner = WebOsAudioSink::with_output(WebOsAudioOutput::headless(), eq);
        let ring = inner.output().ring().clone();
        bridge.bind_ring(ring.clone());
        let mut sink = EngineAudioSink::new(inner, bridge.clone());
        let mut conv = Converter::new(None);
        sink.start().unwrap();

        let rate = 44_100u32;
        let make_tone = |freq: f64, start: usize, frames: usize| -> AudioPacket {
            let mut s = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                let v = (2.0 * std::f64::consts::PI * freq * ((start + i) as f64) / rate as f64)
                    .sin()
                    * 0.55;
                s.push(v);
                s.push(v);
            }
            AudioPacket::Samples(s)
        };

        // 1. Capture 1000ms cushion + 600ms tail of Track A (440 Hz).
        begin_crossfade_capture();
        let mut a_frame = 0usize;
        while !is_crossfade_tail_ready() {
            sink.write(make_tone(440.0, a_frame, 2048), &mut conv)
                .unwrap();
            a_frame += 2048;
        }
        // Drain cushion (must be >= 900 ms in ring).
        let n_cushion = ring.len();
        assert!(
            n_cushion >= 44_100 * 2 * 9 / 10,
            "cushion too short: {n_cushion}"
        );
        let mut cushion = vec![0i16; n_cushion & !1];
        ring.drain_into(&mut cushion);

        // 2. Simulate real librespot `spirc.next()` sequence:
        //    begin_crossfade_handoff() -> sink.stop() -> PlayerEvent::Stopped (bridge.stopped())
        //    -> sink.start() -> duplicate sink.start() -> PlayerEvent::TrackChanged (bridge.track_changed())!
        bridge.begin_crossfade_handoff();
        sink.stop().unwrap();
        bridge.stopped();
        sink.start().unwrap();
        sink.start().unwrap();
        bridge.track_changed();

        // 3. Feed 1.0s of Track B (880 Hz) and verify Track A (440 Hz) is STILL mixed in!
        let mut mixed = Vec::<f32>::new();
        let mut b_frame = 0usize;
        let mut saw_active = false;
        let mut tmp = vec![0i16; 8192];
        for _ in 0..44 {
            sink.write(make_tone(880.0, b_frame, 1024), &mut conv)
                .unwrap();
            b_frame += 1024;
            if is_crossfade_active() {
                saw_active = true;
            }
            loop {
                let even = ring.len().min(tmp.len()) & !1;
                if even == 0 {
                    break;
                }
                ring.drain_into(&mut tmp[..even]);
                for ch in tmp[..even].as_chunks::<2>().0 {
                    mixed.push(f32::from(ch[0]) / 32768.0);
                }
            }
        }
        assert!(
            saw_active,
            "crossfade was wiped by stop/Stopped/duplicate start!"
        );

        // Measure 440 Hz & 880 Hz amplitudes at the midpoint of the 600ms crossfade (~300ms = 14_400 frames @ 48kHz).
        let dft = |slice: &[f32], freq: f64, sr: f64| -> f64 {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, &x) in slice.iter().enumerate() {
                let ph = 2.0 * std::f64::consts::PI * freq * (i as f64) / sr;
                re += f64::from(x) * ph.cos();
                im -= f64::from(x) * ph.sin();
            }
            2.0 * (re * re + im * im).sqrt() / slice.len() as f64
        };
        let mid = &mixed[12_000..16_000];
        let a440 = dft(mid, 440.0, 48_000.0);
        let a880 = dft(mid, 880.0, 48_000.0);
        assert!(
            a440 > 0.25 && a880 > 0.25,
            "expected both Track A and Track B audible at crossfade midpoint, got a440={a440:.3}, a880={a880:.3}"
        );
        cancel_crossfade();
    }

    #[test]
    fn synthetic_dual_stream_crossfade_end_to_end_is_gapless_click_free_and_equal_power() {
        use super::super::audio::{
            DEFAULT_CROSSFADE_MS, WebOsAudioOutput, WebOsAudioSink, begin_crossfade_capture,
            cancel_crossfade, crossfade_progress, is_crossfade_active, is_crossfade_tail_ready,
            set_crossfade_ms,
        };
        use librespot_playback::audio_backend::Sink;
        use librespot_playback::convert::Converter;
        use librespot_playback::decoder::AudioPacket;

        // Helper: Goertzel DFT magnitude at target frequency on mono f32 slice.
        fn goertzel_mag(samples: &[f32], sample_rate: f64, target_hz: f64) -> f64 {
            let n = samples.len() as f64;
            let omega = 2.0 * std::f64::consts::PI * target_hz / sample_rate;
            let (mut re, mut im) = (0.0_f64, 0.0_f64);
            for (i, &s) in samples.iter().enumerate() {
                let ang = omega * i as f64;
                re += f64::from(s) * ang.cos();
                im -= f64::from(s) * ang.sin();
            }
            (re.hypot(im) * 2.0) / n
        }

        fn make_sine_packet(
            freq_hz: f64,
            amp: f64,
            start_frame: usize,
            frames: usize,
            rate: f64,
        ) -> AudioPacket {
            let mut out = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                let t = (start_frame + i) as f64 / rate;
                let s = (2.0 * std::f64::consts::PI * freq_hz * t).sin() * amp;
                out.push(s);
                out.push(s);
            }
            AudioPacket::Samples(out)
        }

        let rate = 44_100.0_f64;
        let eq = crate::eq::SharedEq::new(std::sync::Mutex::new(crate::eq::EqSettings::default()));
        let bridge = SinkBridge::new();
        bridge.set_volume(u16::MAX);
        let inner = WebOsAudioSink::with_output(WebOsAudioOutput::headless(), eq);
        let out_rate = f64::from(inner.output().output_sample_rate());
        let ring = inner.output().ring().clone();
        bridge.bind_ring(ring.clone());
        let mut sink = EngineAudioSink::new(inner, bridge.clone());
        let mut conv = Converter::new(None);

        cancel_crossfade();
        set_crossfade_ms(600);
        sink.start().unwrap();

        // Drain helper collecting mono f32 samples from SpscRing.
        let mut collected: Vec<f32> = Vec::new();
        let drain_ring = |ring: &AudioRingBuffer, dst: &mut Vec<f32>| {
            let mut tmp = vec![0i16; 8192];
            loop {
                let avail = ring.len().min(tmp.len());
                let even = avail & !1;
                if even == 0 {
                    break;
                }
                ring.drain_into(&mut tmp[..even]);
                for pair in tmp[..even].as_chunks::<2>().0 {
                    dst.push(f32::from(pair[0]) / 32768.0);
                }
            }
        };

        // 1. Play 1.0s of Track A (440 Hz) normally so initial fade-in finishes completely.
        let mut a_frame = 0usize;
        for _ in 0..40 {
            let pkt = make_sine_packet(440.0, 0.55, a_frame, 1102, rate);
            a_frame += 1102;
            sink.write(pkt, &mut conv).unwrap();
            drain_ring(&ring, &mut collected);
        }
        collected.clear();

        // 2. Begin crossfade capture (500ms live cushion + 600ms tail).
        begin_crossfade_capture();
        while !is_crossfade_tail_ready() {
            let pkt = make_sine_packet(440.0, 0.55, a_frame, 2048, rate);
            a_frame += 2048;
            sink.write(pkt, &mut conv).unwrap();
        }
        // Cushion MUST be sitting in the live ring right now (>= 450 ms of Track A)!
        assert!(
            ring.len() >= 44_100 * 2 * 45 / 100,
            "expected >=450ms cushion in ring, got {} samples",
            ring.len()
        );

        // 3. Simulate PlaybackCommand::CrossfadeNext -> begin_crossfade_handoff()
        //    Feed 5 leftover Track A packets while waiting_for_track is true;
        //    they MUST be discarded WITHOUT flushing the ring or wiping crossfade_tail!
        bridge.begin_crossfade_handoff();
        for _ in 0..5 {
            let pkt = make_sine_packet(440.0, 0.55, a_frame, 512, rate);
            a_frame += 512;
            sink.write(pkt, &mut conv).unwrap();
        }
        assert!(
            ring.len() >= 44_100 * 2 * 45 / 100,
            "ring was flushed during crossfade handoff!"
        );
        // Drain the cushion now into `collected` (simulating speaker playback while Track B loads).
        drain_ring(&ring, &mut collected);
        let cushion_frames = collected.len();
        assert!(
            cushion_frames >= 20_000,
            "cushion too short: {cushion_frames}"
        );

        // 4. Simulate PlayerEvent::TrackChanged -> bridge.track_changed(), then feed 1.2s of Track B (880 Hz).
        bridge.track_changed();
        let mut b_frame = 0usize;
        let mut saw_active = false;
        let mut max_progress = 0.0_f32;
        for _ in 0..48 {
            let pkt = make_sine_packet(880.0, 0.55, b_frame, 1102, rate);
            b_frame += 1102;
            sink.write(pkt, &mut conv).unwrap();
            if is_crossfade_active() {
                saw_active = true;
            }
            max_progress = max_progress.max(crossfade_progress());
            drain_ring(&ring, &mut collected);
        }
        assert!(saw_active, "crossfade never activated!");
        assert!(
            (max_progress - 1.0).abs() < 0.05,
            "crossfade progress did not reach completion: {max_progress}"
        );
        assert!(
            !is_crossfade_active(),
            "crossfade should finish after 600ms"
        );

        // 5. Verify ZERO silence holes across the entire cushion + crossfade + Track B stream.
        let win_10ms = 441usize;
        for (idx, chunk) in collected.chunks_exact(win_10ms).enumerate() {
            let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt();
            assert!(
                rms > 0.25,
                "silence/dip detected at window {idx} (frame {}): rms={rms:.4}",
                idx * win_10ms
            );
        }

        // 6. Verify ZERO click/discontinuity at cushion -> crossfade boundary.
        let max_jump_around_boundary = collected
            [cushion_frames.saturating_sub(16)..(cushion_frames + 16).min(collected.len())]
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_jump_around_boundary < 0.12,
            "click discontinuity at cushion->crossfade boundary: {max_jump_around_boundary:.4}"
        );

        // 7. Spectral verification at 5 points: cushion, 25%, 50%, 75%, post-crossfade.
        let cf_frames = (out_rate * 0.600) as usize;
        let probe = 2048usize;
        let w_pre = &collected[cushion_frames / 2..cushion_frames / 2 + probe];
        let w_25 =
            &collected[cushion_frames + cf_frames / 4..cushion_frames + cf_frames / 4 + probe];
        let w_50 =
            &collected[cushion_frames + cf_frames / 2..cushion_frames + cf_frames / 2 + probe];
        let w_75 = &collected
            [cushion_frames + (cf_frames * 3) / 4..cushion_frames + (cf_frames * 3) / 4 + probe];
        let post_start = cushion_frames + cf_frames + 2048;
        let w_post = &collected[post_start..post_start + probe];

        let (a_pre, b_pre) = (
            goertzel_mag(w_pre, out_rate, 440.0),
            goertzel_mag(w_pre, out_rate, 880.0),
        );
        let (a_25, b_25) = (
            goertzel_mag(w_25, out_rate, 440.0),
            goertzel_mag(w_25, out_rate, 880.0),
        );
        let (a_50, b_50) = (
            goertzel_mag(w_50, out_rate, 440.0),
            goertzel_mag(w_50, out_rate, 880.0),
        );
        let (a_75, b_75) = (
            goertzel_mag(w_75, out_rate, 440.0),
            goertzel_mag(w_75, out_rate, 880.0),
        );
        let (a_post, b_post) = (
            goertzel_mag(w_post, out_rate, 440.0),
            goertzel_mag(w_post, out_rate, 880.0),
        );
        println!(
            "CROSSFADE SPECTRAL CHECK (out_rate={out_rate}): pre=({a_pre:.3},{b_pre:.3}) 25%=({a_25:.3},{b_25:.3}) 50%=({a_50:.3},{b_50:.3}) 75%=({a_75:.3},{b_75:.3}) post=({a_post:.3},{b_post:.3})"
        );

        assert!(
            a_pre > 0.45 && b_pre < 0.02,
            "pre: 440={a_pre:.3}, 880={b_pre:.3}"
        );
        assert!(
            a_25 > 0.35 && b_25 > 0.15 && a_25 > b_25,
            "25%: 440={a_25:.3}, 880={b_25:.3}"
        );
        assert!(
            a_50 > 0.30 && b_50 > 0.30 && (a_50 - b_50).abs() < 0.08,
            "50% equal-power: 440={a_50:.3}, 880={b_50:.3}"
        );
        assert!(
            b_75 > 0.35 && a_75 > 0.15 && b_75 > a_75,
            "75%: 440={a_75:.3}, 880={b_75:.3}"
        );
        assert!(
            b_post > 0.45 && a_post < 0.02,
            "post: 440={a_post:.3}, 880={b_post:.3}"
        );

        // Restore default crossfade setting.
        cancel_crossfade();
        set_crossfade_ms(DEFAULT_CROSSFADE_MS);
    }

    #[test]
    #[ignore]
    fn export_musical_crossfade_wav() {
        use super::super::audio::{
            DEFAULT_CROSSFADE_MS, WebOsAudioOutput, WebOsAudioSink, begin_crossfade_capture,
            cancel_crossfade, is_crossfade_tail_ready, set_crossfade_ms,
        };
        use librespot_playback::audio_backend::Sink;
        use librespot_playback::convert::Converter;
        use librespot_playback::decoder::AudioPacket;
        use std::f64::consts::TAU;

        // Track A: Warm lush analog synthwave chords (Cm -> Ab -> Eb -> Bb) + sub-bass + 120 BPM pulse
        fn synth_track_a(start_frame: usize, frames: usize, rate: f64) -> AudioPacket {
            const CHORDS: [[f64; 3]; 4] = [
                [130.81, 155.56, 196.00], // Cm
                [103.83, 130.81, 155.56], // Ab
                [155.56, 196.00, 233.08], // Eb
                [116.54, 146.83, 174.61], // Bb
            ];
            let mut out = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                let t = (start_frame + i) as f64 / rate;
                let bar = ((t / 2.0) as usize) % CHORDS.len();
                let ch = CHORDS[bar];
                let beat_t = t % 0.5;
                let kick = (-beat_t * 22.0).exp()
                    * (TAU * (52.0 + 75.0 * (-beat_t * 32.0).exp()) * beat_t).sin()
                    * 0.42;
                let sidechain = 0.55 + 0.45 * (1.0 - (-beat_t * 10.0).exp());
                let mut pad_l = 0.0;
                let mut pad_r = 0.0;
                for &f in &ch {
                    // Warm detuned stereo pad (fundamental + gentle 2nd/3rd harmonics)
                    pad_l +=
                        (TAU * (f * 2.003) * t).sin() * 0.14 + (TAU * (f * 4.006) * t).sin() * 0.05;
                    pad_r +=
                        (TAU * (f * 1.997) * t).sin() * 0.14 + (TAU * (f * 3.994) * t).sin() * 0.05;
                }
                let bass = (TAU * (ch[0] * 0.5) * t).sin() * 0.24 * sidechain;
                let l = (kick + bass + pad_l * sidechain).clamp(-0.92, 0.92);
                let r = (kick + bass + pad_r * sidechain).clamp(-0.92, 0.92);
                out.push(l);
                out.push(r);
            }
            AudioPacket::Samples(out)
        }

        // Track B: Bright uplifting stereo electric-piano / synth arpeggio in G major + warm bass
        fn synth_track_b(start_frame: usize, frames: usize, rate: f64) -> AudioPacket {
            const ARP: [f64; 8] = [
                392.00, 493.88, 587.33, 739.99, 783.99, 739.99, 587.33, 493.88,
            ];
            const BASS: [f64; 4] = [98.00, 123.47, 130.81, 146.83]; // G, B, C, D
            let mut out = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                let t = (start_frame + i) as f64 / rate;
                let step = ((t / 0.125) as usize) % ARP.len();
                let step_t = t % 0.125;
                let note = ARP[step];
                let pluck = (-step_t * 16.0).exp();
                let arp_sig =
                    ((TAU * note * t).sin() * 0.28 + (TAU * note * 2.0 * t).sin() * 0.10) * pluck;
                let pan = 0.5 + 0.35 * (t * 1.4).sin();
                let bar = ((t / 2.0) as usize) % BASS.len();
                let b_freq = BASS[bar];
                let bass = ((TAU * b_freq * t).sin() * 0.26
                    + (TAU * b_freq * 2.0 * t).sin() * 0.06)
                    * (0.7 + 0.3 * (TAU * 2.0 * t).cos());
                let beat_t = t % 0.5;
                let kick = (-beat_t * 24.0).exp()
                    * (TAU * (58.0 + 60.0 * (-beat_t * 36.0).exp()) * beat_t).sin()
                    * 0.34;
                let shimmer = (TAU * 587.33 * t).sin() * 0.08 + (TAU * 783.99 * t).sin() * 0.07;
                let l = (kick + bass + shimmer + arp_sig * (1.0 - pan * 0.5)).clamp(-0.92, 0.92);
                let r = (kick + bass + shimmer + arp_sig * (0.5 + pan * 0.5)).clamp(-0.92, 0.92);
                out.push(l);
                out.push(r);
            }
            AudioPacket::Samples(out)
        }

        let src_rate = 44_100.0_f64;
        let eq = crate::eq::SharedEq::new(std::sync::Mutex::new(crate::eq::EqSettings::default()));
        let bridge = SinkBridge::new();
        bridge.set_volume(u16::MAX);
        let inner = WebOsAudioSink::with_output(WebOsAudioOutput::headless(), eq);
        let out_rate = inner.output().output_sample_rate();
        let ring = inner.output().ring().clone();
        bridge.bind_ring(ring.clone());
        let mut sink = EngineAudioSink::new(inner, bridge.clone());
        let mut conv = Converter::new(None);

        cancel_crossfade();
        set_crossfade_ms(4_000); // 4-second studio equal-power crossfade!
        sink.start().unwrap();

        let mut wav_pcm: Vec<i16> = Vec::new();
        let drain_into_wav = |ring: &AudioRingBuffer, dst: &mut Vec<i16>| {
            let mut tmp = vec![0i16; 8192];
            loop {
                let avail = ring.len().min(tmp.len()) & !1;
                if avail == 0 {
                    break;
                }
                ring.drain_into(&mut tmp[..avail]);
                dst.extend_from_slice(&tmp[..avail]);
            }
        };

        // 1. Play 5.5 seconds of Track A
        let mut a_frame = 0usize;
        let chunk = 1102usize;
        for _ in 0..220 {
            sink.write(synth_track_a(a_frame, chunk, src_rate), &mut conv)
                .unwrap();
            a_frame += chunk;
            drain_into_wav(&ring, &mut wav_pcm);
        }

        // 2. Trigger crossfade capture (500ms cushion + 4000ms Track A tail)
        begin_crossfade_capture();
        while !is_crossfade_tail_ready() {
            sink.write(synth_track_a(a_frame, 2048, src_rate), &mut conv)
                .unwrap();
            a_frame += 2048;
        }

        // 3. Crossfade handoff (no flush!), discard 4 leftover Track A packets, drain cushion
        bridge.begin_crossfade_handoff();
        for _ in 0..4 {
            sink.write(synth_track_a(a_frame, 512, src_rate), &mut conv)
                .unwrap();
            a_frame += 512;
        }
        drain_into_wav(&ring, &mut wav_pcm);

        // 4. Track B starts -> equal-power 4s crossfade -> 5s pure Track B
        bridge.track_changed();
        let mut b_frame = 0usize;
        for _ in 0..360 {
            sink.write(synth_track_b(b_frame, chunk, src_rate), &mut conv)
                .unwrap();
            b_frame += chunk;
            drain_into_wav(&ring, &mut wav_pcm);
        }

        // Write standard 48 kHz 16-bit Stereo PCM WAV file
        let out_path = std::path::PathBuf::from(
            "/working_dir/c_8f1ed205efb86d65/artifacts/file_generation/ttl=63d/output/spotifast_webos_crossfade_demo.wav",
        );
        let data_bytes = (wav_pcm.len() * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&2u16.to_le_bytes()); // Stereo
        wav.extend_from_slice(&out_rate.to_le_bytes());
        wav.extend_from_slice(&(out_rate * 4).to_le_bytes()); // byte rate
        wav.extend_from_slice(&4u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for s in wav_pcm {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        std::fs::write(&out_path, wav).unwrap();
        println!(
            "Saved {} ({:.2}s @ {} Hz stereo)",
            out_path.display(),
            data_bytes as f64 / (f64::from(out_rate) * 4.0),
            out_rate
        );

        cancel_crossfade();
        set_crossfade_ms(DEFAULT_CROSSFADE_MS);
    }

    #[test]
    fn default_volume_is_100_percent_and_set_queue_syncs_local_state() {
        let cfg = EngineConfig::default();
        assert_eq!(cfg.initial_volume, u16::MAX);
        let ccfg = cfg.build_connect_config();
        assert_eq!(ccfg.initial_volume, u16::MAX);
        assert!(ccfg.emit_set_queue_events);

        let mut state = LocalState::from_config(&cfg);
        assert_eq!(state.volume, u16::MAX);
        assert_eq!(state.volume_percent(), 100);

        let ev = PlayerEvent::SetQueue {
            context_uri: "spotify:playlist:abc".into(),
            current_track: Some(librespot_playback::player::QueueTrack {
                uri: "spotify:track:2".into(),
                provider: "context".into(),
            }),
            next_tracks: vec![
                librespot_playback::player::QueueTrack {
                    uri: "spotify:track:3".into(),
                    provider: "context".into(),
                },
                librespot_playback::player::QueueTrack {
                    uri: "spotify:track:4".into(),
                    provider: "context".into(),
                },
            ],
            prev_tracks: vec![librespot_playback::player::QueueTrack {
                uri: "spotify:track:1".into(),
                provider: "context".into(),
            }],
        };
        assert!(state.apply_player_event(&ev, Instant::now()));
        assert_eq!(state.queue_sequence, 1);
        assert_eq!(state.queue_current_uri.as_deref(), Some("spotify:track:2"));
        assert_eq!(state.queue_prev_uris, vec!["spotify:track:1"]);
        assert_eq!(
            state.queue_next_uris,
            vec!["spotify:track:3", "spotify:track:4"]
        );
    }
    #[test]
    fn fisher_yates_shuffle_anchors_current_visits_all_and_varies_by_seed() {
        let uris: Vec<String> = (0..12).map(|i| format!("spotify:track:{i:02}")).collect();
        let mut q = GaplessQueueController::default();
        q.set_queue(uris.clone(), 4);
        q.set_shuffle(true);

        q.rebuild_shuffle_order_with_seed(1111);
        let o1 = q.order();
        assert_eq!(o1[0], 4, "current track must stay anchored at slot 0");
        let mut s1 = o1.clone();
        s1.sort_unstable();
        assert_eq!(
            s1,
            (0..12).collect::<Vec<_>>(),
            "must visit every track once"
        );

        q.rebuild_shuffle_order_with_seed(2222);
        let o2 = q.order();
        assert_eq!(o2[0], 4);
        assert_ne!(
            o1, o2,
            "different seeds must produce distinct Fisher-Yates orders"
        );
    }

    #[test]
    fn track_changed_resets_stale_position_from_previous_track() {
        let mut state = LocalState {
            track_uri: Some("spotify:track:1111111111111111111111".into()),
            duration_ms: 210_000,
            position_ms: 204_500,
            position_updated_at: Some(Instant::now()),
            playing: true,
            ..Default::default()
        };
        let item = sample_audio_item(
            "spotify:track:2222222222222222222222",
            "Track Two",
            195_000,
            false,
        );
        state.apply_audio_item(&item);
        assert_eq!(
            state.track_uri.as_deref(),
            Some("spotify:track:2222222222222222222222")
        );
        assert_eq!(state.duration_ms, 195_000);
        assert_eq!(
            state.position_ms, 0,
            "switching to a new track URI must reset stale position_ms"
        );
        assert!(
            state.position_updated_at.is_none(),
            "switching to a new track URI must clear stale position_updated_at"
        );
    }
}
