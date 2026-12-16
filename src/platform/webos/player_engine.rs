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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use librespot_connect::{
    ConnectConfig, LoadContextOptions, LoadRequest, LoadRequestOptions, Options, PlayingTrack,
    Spirc,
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
    mixer::{self, Mixer, MixerConfig},
    player::{Player, PlayerEvent},
};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use tokio::sync::mpsc;

use crate::eq::{self, SharedEq};
use crate::platform::webos::audio::{
    AudioErrorHook, AudioRingBuffer, WebOsAudioOutput, WebOsAudioSink,
};

/// Upstream engine error message when Spotify refuses an audio decryption key.
pub const AUDIO_KEY_REFUSED: &str = "Spotify refused the audio key. Try again later";

/// Default Spotify Connect device name on LG webOS TVs.
pub const DEFAULT_DEVICE_NAME: &str = "Spotifast webOS TV";

/// Default Spotify Connect volume step count (matches upstream `src/player.rs`).
pub const DEFAULT_VOLUME_STEPS: u16 = 64;

/// Default periodic position update interval emitted by `librespot`.
pub const POSITION_UPDATE_INTERVAL: Duration = Duration::from_secs(1);

/// Valid Spotify Soloist quality enumeration levels (matches upstream `soloist::quality::LEVELS`).
pub const SOLOIST_QUALITY_LEVELS: [u8; 4] = [2, 3, 4, 5];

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
#[derive(Clone, Debug)]
pub struct EngineConfig {
    pub device_name: String,
    pub bitrate_kbps: u16,
    pub normalisation: bool,
    pub autoplay: bool,
    pub gapless: bool,
    pub audio_cache_dir: Option<PathBuf>,
    pub audio_cache_limit: Option<u64>,
    pub local_files: Option<PathBuf>,
    pub initial_volume: u16,
    pub volume_dir: Option<PathBuf>,
    pub eq: SharedEq,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            device_name: DEFAULT_DEVICE_NAME.to_string(),
            bitrate_kbps: 320,
            normalisation: true,
            autoplay: true,
            gapless: true,
            audio_cache_dir: None,
            audio_cache_limit: None,
            local_files: None,
            initial_volume: u16::MAX / 2,
            volume_dir: None,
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

    /// Opens `librespot_core::cache::Cache` with in-memory credentials, matching
    /// upstream `src/player.rs`.
    pub fn open_cache(&self) -> Result<Cache> {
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
    /// and normalization parameters.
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
            normalisation_type: NormalisationType::Auto,
            normalisation_method: NormalisationMethod::Dynamic,
            normalisation_report,
            normalisation_pregain_db: defaults.normalisation_pregain_db,
            normalisation_threshold_dbfs: defaults.normalisation_threshold_dbfs,
            normalisation_attack_cf: defaults.normalisation_attack_cf,
            normalisation_release_cf: defaults.normalisation_release_cf,
            normalisation_knee_db: defaults.normalisation_knee_db,
            local_file_directories: self.local_files.iter().cloned().collect(),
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
    pub gapless_enabled: bool,
    pub preloaded_uri: Option<String>,
    pub session_connected: bool,
    pub username: String,
    pub active_client: String,
    pub autoplay_enabled: bool,
    pub filter_explicit_content: bool,
    pub play_request_id: Option<u64>,
    pub last_error: Option<String>,
    pub is_local_track: bool,
    pub active_backend: PlaybackBackend,
    pub track_sequence: u64,
    pub seek_sequence: u64,
    pub replay_pending: bool,
}

impl Default for LocalState {
    fn default() -> Self {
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
            volume: u16::MAX / 2,
            shuffle: false,
            repeat_track: false,
            repeat_context: false,
            bitrate_kbps: 320,
            normalisation_enabled: true,
            gapless_enabled: true,
            preloaded_uri: None,
            session_connected: false,
            username: String::new(),
            active_client: String::new(),
            autoplay_enabled: true,
            filter_explicit_content: false,
            play_request_id: None,
            last_error: None,
            is_local_track: false,
            active_backend: PlaybackBackend::Librespot,
            track_sequence: 0,
            seek_sequence: 0,
            replay_pending: false,
        }
    }
}

impl LocalState {
    pub fn from_config(config: &EngineConfig) -> Self {
        Self {
            volume: config.initial_volume,
            bitrate_kbps: canonical_bitrate_kbps(config.bitrate_kbps),
            normalisation_enabled: config.normalisation,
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
                let mut changed = if self.playback == Playback::Stopped {
                    set_if_changed(&mut self.playback, Playback::Loading)
                } else {
                    false
                };
                changed |= set_if_changed(&mut self.loading, true);
                changed |= set_if_changed(&mut self.loading_uri, Some(track_id.to_uri()));
                changed |= set_if_changed(&mut self.position_ms, *position_ms);
                changed |= set_if_changed(&mut self.position_updated_at, None);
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
            PlayerEvent::SetQueue { .. } => false,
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

        self.replay_pending = self.track_uri.as_deref() == Some(item.uri.as_str());
        if self.preloaded_uri.as_deref() == Some(item.uri.as_str()) {
            self.preloaded_uri = None;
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

    fn rebuild_shuffle_order(&mut self) {
        let len = self.queue.len();
        self.shuffle_order.clear();
        if len == 0 {
            return;
        }
        if !self.shuffle {
            self.shuffle_order.extend(0..len);
            return;
        }
        // Deterministic rotation/interleave anchored on current_index so shuffle
        // order is reproducible in tests while visiting every track once.
        let current = self.current_index.unwrap_or(0).min(len - 1);
        self.shuffle_order.push(current);
        let mut step = 1usize;
        while self.shuffle_order.len() < len {
            let candidate = (current + step * 3) % len;
            if !self.shuffle_order.contains(&candidate) {
                self.shuffle_order.push(candidate);
            } else {
                for fallback in 0..len {
                    if !self.shuffle_order.contains(&fallback) {
                        self.shuffle_order.push(fallback);
                        break;
                    }
                }
            }
            step += 1;
        }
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlaybackCommand {
    Play,
    Pause,
    TogglePlayPause,
    Next,
    Previous,
    Seek(u32),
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
    PreloadNext(String),
    UpdateBitrate(u16),
    SetNormalisation(bool),
    SetGapless(bool),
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
/// [`WebOsAudioSink::mark_track_boundary`] and [`WebOsAudioSink::flush_for_seek`].
#[derive(Default)]
pub struct SinkBridge {
    ring: Mutex<Option<AudioRingBuffer>>,
    pending_seek_flush: AtomicBool,
    pending_track_boundaries: AtomicU64,
    requested_seek_flushes: AtomicU64,
    requested_track_boundaries: AtomicU64,
    applied_seek_flushes: AtomicU64,
    applied_track_boundaries: AtomicU64,
}

impl SinkBridge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn bind_ring(&self, ring: AudioRingBuffer) {
        *lock_unpoisoned(&self.ring) = Some(ring);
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
/// deliver lock-free `flush_for_seek()` and `mark_track_boundary()` signals.
struct EngineAudioSink {
    inner: WebOsAudioSink,
    bridge: Arc<SinkBridge>,
}

impl EngineAudioSink {
    fn new(inner: WebOsAudioSink, bridge: Arc<SinkBridge>) -> Self {
        bridge.bind_ring(inner.output().ring().clone());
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

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        self.apply_pending_signals();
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
        f.write_str(&self.message())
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

    /// Always `false` on LG webOS 3.5 ARMv7 softfp.
    pub const fn supported() -> bool {
        false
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

struct EventContext<'a> {
    state: &'a Arc<Mutex<LocalState>>,
    gapless: &'a Arc<Mutex<GaplessQueueController>>,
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
    let mut changed = state.apply_player_event(event, now);

    let mut gapless = lock_unpoisoned(ctx.gapless);
    let action = match event {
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
            let already_promoted = gapless.is_promoted_uri(&audio_item.uri);
            let transition = gapless.on_track_changed(&audio_item.uri);
            let next_preloaded = gapless.preloaded_uri().map(str::to_string);
            changed |= set_if_changed(&mut state.preloaded_uri, next_preloaded);
            if transition == TransitionKind::GaplessNatural && !already_promoted {
                ctx.sink_bridge.request_track_boundary();
            }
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
                    GaplessAction::AdvanceGapless { uri, was_preloaded } => {
                        changed |= set_if_changed(&mut state.track_uri, Some(uri.clone()));
                        changed |= set_if_changed(&mut state.position_ms, 0);
                        if *was_preloaded {
                            ctx.sink_bridge.request_track_boundary();
                        } else if let Some(player) = ctx.player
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

// ---------------------------------------------------------------------------
// Active librespot runtime & WebOsPlaybackEngine
// ---------------------------------------------------------------------------

struct ActiveRuntime {
    session: Session,
    player: Arc<Player>,
    mixer: Arc<dyn Mixer>,
    spirc: Option<Arc<Spirc>>,
    spirc_active: Arc<AtomicBool>,
    event_task: Option<tokio::task::JoinHandle<()>>,
    spirc_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for ActiveRuntime {
    fn drop(&mut self) {
        if let Some(task) = self.event_task.take() {
            task.abort();
        }
        if let Some(task) = self.spirc_task.take() {
            task.abort();
        }
        self.spirc_active.store(false, Ordering::Release);
    }
}

/// Complete webOS 3.5 playback engine coordinating `librespot`, live async
/// `PlayerEvent` consumption, gapless queue transitions, [`WebOsAudioSink`],
/// and [`SoloistFallbackRouter`].
pub struct WebOsPlaybackEngine {
    config: EngineConfig,
    state: Arc<Mutex<LocalState>>,
    gapless: Arc<Mutex<GaplessQueueController>>,
    sink_bridge: Arc<SinkBridge>,
    normalisation_factor: Arc<AtomicU64>,
    runtime: Option<ActiveRuntime>,
    interrupted: Option<InterruptedPlayback>,
    soloist_router: SoloistFallbackRouter,
    notify: Arc<Mutex<Option<StateNotify>>>,
    last_credentials: Option<Credentials>,
    last_proxy: Option<reqwest::Url>,
}

impl WebOsPlaybackEngine {
    /// Creates a new webOS playback engine initialized from `config`.
    pub fn new(config: EngineConfig) -> Self {
        let state = LocalState::from_config(&config);
        let gapless = GaplessQueueController::new(config.gapless);
        Self {
            config,
            state: Arc::new(Mutex::new(state)),
            gapless: Arc::new(Mutex::new(gapless)),
            sink_bridge: SinkBridge::new(),
            normalisation_factor: Arc::new(AtomicU64::new(1.0_f64.to_bits())),
            runtime: None,
            interrupted: None,
            soloist_router: SoloistFallbackRouter::new(),
            notify: Arc::new(Mutex::new(None)),
            last_credentials: None,
            last_proxy: None,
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
        let session_config = engine.config.build_session_config(None);
        let session = Session::new(session_config, None);
        engine.attach_player(session, true)?;
        Ok(engine)
    }

    /// Starts a live `librespot` [`Player`] wired to [`WebOsAudioSink::new`]
    /// and spawns its async `PlayerEvent` consumer task.
    pub fn start_local_player(&mut self, session: Session) -> Result<Arc<Player>> {
        self.attach_player(session, false)
    }

    fn attach_player(&mut self, session: Session, headless: bool) -> Result<Arc<Player>> {
        let player_config = self
            .config
            .build_player_config(Some(Arc::clone(&self.normalisation_factor)));
        let mixer = self.config.build_soft_mixer()?;
        let volume_getter = mixer.get_soft_volume();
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

        let player = Player::new(player_config, session.clone(), volume_getter, sink_builder);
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
            player,
            mixer,
            spirc: None,
            spirc_active,
            event_task: Some(event_task),
            spirc_task: None,
        });
        Ok(player_ref)
    }

    /// Spawns an async task consuming `event_rx` into this engine's
    /// [`LocalState`] and [`GaplessQueueController`].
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
        let sink_bridge = Arc::clone(&self.sink_bridge);
        let notify = Arc::clone(&self.notify);
        tokio::spawn(async move {
            while let Some(event) = event_rx.recv().await {
                let ctx = EventContext {
                    state: &state,
                    gapless: &gapless,
                    sink_bridge: &sink_bridge,
                    player: player.as_ref(),
                    spirc_active: spirc_active.load(Ordering::Acquire),
                    notify: &notify,
                };
                let _ = process_player_event(&ctx, &event, Instant::now());
            }
        })
    }

    /// Connects to Spotify Connect as a [`DeviceType::Tv`] device using
    /// `credentials`, wiring `Session`, `Cache`, `Player`, `SoftMixer`,
    /// `Spirc`, and the live `PlayerEvent` consumer task together.
    pub async fn connect(
        &mut self,
        credentials: Credentials,
        proxy: Option<reqwest::Url>,
    ) -> Result<()> {
        self.last_credentials = Some(credentials.clone());
        self.last_proxy = proxy.clone();
        let cache = self.config.open_cache()?;
        let session = Session::new(self.config.build_session_config(proxy), Some(cache));
        if self.runtime.is_none() {
            self.attach_player(session.clone(), false)?;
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

        runtime.player.set_session(session.clone());
        runtime.session = session.clone();
        runtime.spirc = Some(Arc::new(spirc));
        runtime.spirc_active.store(true, Ordering::Release);

        {
            let mut state = lock_unpoisoned(&self.state);
            state.session_connected = true;
            state.username = session.username();
            state.last_error = None;
        }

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
                state.clone()
            };
            fire_notify(&notify_ref, snapshot);
        }));

        Ok(())
    }

    /// Rebuilds the underlying `Session` and `Spirc` after a disconnect,
    /// re-attaches the kept `Player` via `player.set_session(...)`, and
    /// restores any interrupted track/position/queue state.
    pub async fn reconnect(&mut self, credentials: Option<Credentials>) -> Result<()> {
        let creds = credentials
            .or_else(|| self.last_credentials.clone())
            .ok_or_else(|| anyhow!("cannot reconnect without Spotify credentials"))?;
        let proxy = self.last_proxy.clone();
        self.connect(creds, proxy).await?;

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
                let _ = spirc.activate();
                let _ = spirc.load(request);
            }
        }
        Ok(())
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    pub fn state_snapshot(&self) -> LocalState {
        lock_unpoisoned(&self.state).clone()
    }

    pub fn effective_position_ms(&self, now: Instant) -> u32 {
        lock_unpoisoned(&self.state).effective_position_ms(now)
    }

    pub fn has_live_player(&self) -> bool {
        self.runtime.is_some()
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
                        let _ = spirc.play();
                    } else {
                        runtime.player.play();
                    }
                }
                let mut state = lock_unpoisoned(&self.state);
                state.playback = Playback::Playing;
                state.playing = true;
                state.position_updated_at = Some(now);
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::Pause => {
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        let _ = spirc.pause();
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
            PlaybackCommand::Next => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    let _ = spirc.next();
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
                self.sink_bridge.request_seek_flush();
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
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    let _ = spirc.prev();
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
                self.sink_bridge.request_seek_flush();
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
                    state.seek_sequence = state.seek_sequence.wrapping_add(1);
                    clamped
                };
                let transition = lock_unpoisoned(&self.gapless).manual_seek();
                self.sink_bridge.request_seek_flush();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        let _ = spirc.set_position_ms(clamped_ms);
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
            PlaybackCommand::SetVolume(volume) => {
                if let Some(runtime) = &self.runtime {
                    runtime.mixer.set_volume(volume);
                    if let Some(spirc) = &runtime.spirc {
                        let _ = spirc.set_volume(volume);
                    }
                }
                self.config.initial_volume = volume;
                lock_unpoisoned(&self.state).volume = volume;
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::SetShuffle(enabled) => {
                if let Some(runtime) = &self.runtime
                    && let Some(spirc) = &runtime.spirc
                {
                    let _ = spirc.shuffle(enabled);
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
                            let _ = spirc.repeat_track(false);
                            let _ = spirc.repeat(false);
                        }
                        RepeatMode::Context => {
                            let _ = spirc.repeat_track(false);
                            let _ = spirc.repeat(true);
                        }
                        RepeatMode::Track => {
                            let _ = spirc.repeat(false);
                            let _ = spirc.repeat_track(true);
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
                self.sink_bridge.request_seek_flush();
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
                        let _ = spirc.activate();
                        let _ = spirc.load(request);
                    } else {
                        runtime.player.load(parsed, true, start_ms);
                    }
                }
                let mut state = lock_unpoisoned(&self.state);
                state.playback = Playback::Loading;
                state.loading = true;
                state.loading_uri = Some(uri.clone());
                state.track_uri = Some(uri.clone());
                state.is_local_track = uri.starts_with("spotify:local:");
                state.position_ms = start_ms;
                state.position_updated_at = None;
                state.preloaded_uri = None;
                state.last_error = None;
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
                self.sink_bridge.request_seek_flush();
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
                        let _ = spirc.activate();
                        let _ = spirc.load(request);
                    } else if let Some(ref uri) = offset_uri
                        && let Ok(parsed) = SpotifyUri::from_uri(uri)
                    {
                        runtime.player.load(parsed, true, start_ms);
                    }
                }
                lock_unpoisoned(&self.gapless).set_shuffle(shuffle);
                let mut state = lock_unpoisoned(&self.state);
                state.playback = Playback::Loading;
                state.loading = true;
                state.shuffle = shuffle;
                state.loading_uri = offset_uri.clone();
                state.track_uri = offset_uri;
                state.is_local_track = false;
                state.position_ms = start_ms;
                state.position_updated_at = None;
                state.preloaded_uri = None;
                state.last_error = None;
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
                self.sink_bridge.request_seek_flush();
                if let Some(runtime) = &self.runtime {
                    if let Some(spirc) = &runtime.spirc {
                        let repeat = lock_unpoisoned(&self.state).repeat_mode();
                        // Match upstream Spotifast's `local_load`: load straight when
                        // starting at a chosen row in a plain track list, then enable
                        // shuffle right after so the chosen track plays first.
                        let options = LoadRequestOptions {
                            start_playing: true,
                            seek_to: start_ms,
                            playing_track: Some(PlayingTrack::Uri(chosen_uri.clone())),
                            context_options: Some(LoadContextOptions::Options(Options {
                                shuffle: false,
                                repeat: repeat == RepeatMode::Context,
                                repeat_track: repeat == RepeatMode::Track,
                            })),
                        };
                        let request = LoadRequest::from_tracks(uris, options);
                        let _ = spirc.activate();
                        let _ = spirc.load(request);
                        if shuffle {
                            let _ = spirc.shuffle(true);
                        }
                    } else if let Ok(parsed) = SpotifyUri::from_uri(&chosen_uri) {
                        runtime.player.load(parsed, true, start_ms);
                    }
                }
                let mut state = lock_unpoisoned(&self.state);
                state.playback = Playback::Loading;
                state.loading = true;
                state.shuffle = shuffle;
                state.loading_uri = Some(chosen_uri.clone());
                state.track_uri = Some(chosen_uri.clone());
                state.is_local_track = chosen_uri.starts_with("spotify:local:");
                state.position_ms = start_ms;
                state.position_updated_at = None;
                state.preloaded_uri = None;
                state.last_error = None;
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
                let mut state = lock_unpoisoned(&self.state);
                state.gapless_enabled = enabled;
                if !enabled {
                    state.preloaded_uri = None;
                }
                Ok(CommandOutcome {
                    transition: None,
                    gapless_action: None,
                    requires_player_reload: changed,
                    reconnect_required: false,
                })
            }
            PlaybackCommand::Disconnect => {
                // Preserve track URI, interpolated position, playing intent, and
                // the entire queue across disconnect so async `reconnect()` resumes cleanly.
                let mut state = lock_unpoisoned(&self.state);
                let position_ms = state.effective_position_ms(now);
                self.interrupted = Some(InterruptedPlayback {
                    track_uri: state.track_uri.clone(),
                    position_ms,
                    was_playing: state.playing || state.playback == Playback::Loading,
                });
                state.session_connected = false;
                state.active_client.clear();
                state.position_ms = position_ms;
                state.position_updated_at = None;
                if let Some(runtime) = &mut self.runtime {
                    runtime.spirc_active.store(false, Ordering::Release);
                    if let Some(task) = runtime.spirc_task.take() {
                        task.abort();
                    }
                    if let Some(spirc) = runtime.spirc.take() {
                        let _ = spirc.shutdown();
                    }
                    runtime.session.shutdown();
                }
                Ok(CommandOutcome::none())
            }
            PlaybackCommand::Reconnect => {
                // Synchronous command cannot perform network/TLS handshakes;
                // honestly report `reconnect_required = true` without falsely
                // marking a dead session as `session_connected = true`.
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
}
