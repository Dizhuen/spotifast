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

pub(super) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

mod commands;
mod config;
mod engine;
mod gapless;
mod sink_bridge;
mod soloist_fallback;
mod state;
mod watchdog;

#[cfg(test)]
mod tests;

pub use crate::soloist::protocol::{SoloistCommand, SoloistPlaybackSnapshot};
pub use commands::*;
pub use config::*;
pub use engine::*;
pub use gapless::*;
pub use sink_bridge::*;
pub use soloist_fallback::*;
pub use state::*;
pub use watchdog::ReconnectBackoff;
