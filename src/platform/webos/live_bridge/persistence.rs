//! Persisted EQ, sleep, playback settings, catalog cache, and session restore.

use super::*;
use crate::account_cache;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::types::{LiveCatalogSnapshot, LiveTrackItem, PersistedCatalog};
use crate::eq::EqSettings;
use crate::platform::webos::log_server;
use crate::platform::webos::player_engine::RepeatMode;
use crate::platform::webos::storage_cache;
use crate::platform::webos::storage_cache::WEBOS_DEFAULT_AUDIO_CACHE_MB;

#[derive(Serialize, Deserialize)]
struct PersistedEq {
    on: bool,
    preamp_db: f32,
    bands_db: [f32; 10],
    #[serde(default)]
    balance: f32,
    #[serde(default)]
    mono: bool,
    #[serde(default)]
    auto_eq: crate::platform::webos::auto_eq::AutoEqConfig,
}

/// Persists the user's 10-band equalizer settings to `<config_dir>/webos_eq.json`.
pub fn save_persisted_eq(config_dir: &std::path::Path, settings: &EqSettings) {
    if let Err(e) = std::fs::create_dir_all(config_dir) {
        log_server::push_log("WARN", &format!("[EQ] Failed to create config dir: {e}"));
        return;
    }
    let path = config_dir.join("webos_eq.json");
    let tmp = config_dir.join("webos_eq.json.tmp");
    let payload = PersistedEq {
        on: settings.on,
        preamp_db: settings.preamp_db,
        bands_db: settings.bands_db,
        balance: settings.balance,
        mono: settings.mono,
        auto_eq: crate::platform::webos::auto_eq::get_auto_eq_config(),
    };
    match serde_json::to_vec_pretty(&payload) {
        Ok(bytes) => {
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        Err(e) => log_server::push_log("WARN", &format!("[EQ] Failed to serialize EQ: {e}")),
    }
}

/// Loads persisted equalizer settings from `<config_dir>/webos_eq.json`, or returns defaults.
#[must_use]
pub fn load_persisted_eq(config_dir: &std::path::Path) -> EqSettings {
    let path = config_dir.join("webos_eq.json");
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<PersistedEq>(&bytes).ok())
        .map(|p| {
            crate::platform::webos::auto_eq::set_auto_eq_config(p.auto_eq.clamped());
            EqSettings {
                on: p.on,
                preamp_db: p.preamp_db,
                bands_db: p.bands_db,
                balance: p.balance,
                mono: p.mono,
            }
            .clamped()
        })
        .unwrap_or_default()
}

/// Persisted Sleep Mode settings for LG webOS 3.5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepSettings {
    /// Sleep timer duration in minutes (`0` = off, `15`, `30`, `45`, `60`, `90`).
    pub timer_minutes: u32,
    /// Turn TV screen off while sleep mode is active.
    pub screen_off: bool,
    /// Power off the TV when the sleep timer expires.
    pub power_off_tv: bool,
    /// Limit peak audio volume while sleep mode is active.
    pub peak_limit_on: bool,
    /// Peak volume ceiling percentage (`10..=100`, default `35`).
    pub peak_limit_pct: u8,
}

impl Default for SleepSettings {
    fn default() -> Self {
        Self {
            timer_minutes: 30,
            screen_off: true,
            power_off_tv: true,
            peak_limit_on: true,
            peak_limit_pct: 35,
        }
    }
}

impl SleepSettings {
    /// Converts `peak_limit_pct` (`10..=100`) to linear amplitude ceiling (`0.05..=1.0`)
    /// using a perceptual curve so low percentages sound gently quiet.
    #[must_use]
    pub fn peak_ceiling_linear(&self) -> f32 {
        let p = (f32::from(self.peak_limit_pct.clamp(10, 100)) / 100.0).clamp(0.1, 1.0);
        (p * p).clamp(0.05, 1.0)
    }
}

pub(super) fn sleep_settings_path(config_dir: &Path) -> PathBuf {
    config_dir.join("webos_sleep.json")
}

#[must_use]
pub fn load_persisted_sleep(config_dir: &Path) -> SleepSettings {
    let path = sleep_settings_path(config_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return SleepSettings::default();
    };
    serde_json::from_str::<SleepSettings>(&raw).unwrap_or_default()
}

pub fn save_persisted_sleep(config_dir: &Path, settings: &SleepSettings) {
    let _ = std::fs::create_dir_all(config_dir);
    let path = sleep_settings_path(config_dir);
    let tmp = config_dir.join("webos_sleep.json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(settings)
        && std::fs::write(&tmp, json).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Persisted playback preferences (`shuffle`, `repeat_mode`, `crossfade_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackSettings {
    #[serde(default)]
    pub shuffle: bool,
    /// `0` = Off, `1` = Context (playlist), `2` = Track (repeat one).
    #[serde(default)]
    pub repeat_mode: u8,
    #[serde(default = "default_crossfade_ms")]
    pub crossfade_ms: u32,
    #[serde(default)]
    pub crossfade_curve: crate::platform::webos::audio::CrossfadeCurve,
    #[serde(default = "default_crossfade_smart_silence")]
    pub crossfade_smart_silence: bool,
    #[serde(default = "default_audio_cache_quota_mb")]
    pub audio_cache_quota_mb: u64,
}

pub(super) fn default_crossfade_ms() -> u32 {
    crate::platform::webos::audio::DEFAULT_CROSSFADE_MS
}

pub(super) fn default_crossfade_smart_silence() -> bool {
    true
}

pub(super) fn default_audio_cache_quota_mb() -> u64 {
    WEBOS_DEFAULT_AUDIO_CACHE_MB
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            shuffle: false,
            repeat_mode: 0,
            crossfade_ms: crate::platform::webos::audio::DEFAULT_CROSSFADE_MS,
            crossfade_curve: crate::platform::webos::audio::CrossfadeCurve::EqualPower,
            crossfade_smart_silence: true,
            audio_cache_quota_mb: WEBOS_DEFAULT_AUDIO_CACHE_MB,
        }
    }
}

impl PlaybackSettings {
    #[must_use]
    pub fn repeat_enum(self) -> RepeatMode {
        match self.repeat_mode {
            1 => RepeatMode::Context,
            2 => RepeatMode::Track,
            _ => RepeatMode::Off,
        }
    }

    pub fn set_repeat_enum(&mut self, mode: RepeatMode) {
        self.repeat_mode = match mode {
            RepeatMode::Off => 0,
            RepeatMode::Context => 1,
            RepeatMode::Track => 2,
        };
    }
}

pub fn load_persisted_playback_settings(config_dir: &std::path::Path) -> PlaybackSettings {
    let path = config_dir.join("webos_playback.json");
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<PlaybackSettings>(&bytes).ok())
        .map(|mut s| {
            s.crossfade_ms = s
                .crossfade_ms
                .min(crate::platform::webos::audio::MAX_CROSSFADE_MS);
            if s.repeat_mode > 2 {
                s.repeat_mode = 0;
            }
            s.audio_cache_quota_mb = s.audio_cache_quota_mb.clamp(
                storage_cache::MIN_AUDIO_CACHE_MB,
                storage_cache::WEBOS_MAX_AUDIO_CACHE_MB,
            );
            s
        })
        .unwrap_or_default()
}

pub fn save_persisted_playback_settings(config_dir: &std::path::Path, settings: &PlaybackSettings) {
    let _ = std::fs::create_dir_all(config_dir);
    let path = config_dir.join("webos_playback.json");
    let tmp = config_dir.join("webos_playback.json.tmp");
    if let Ok(json) = serde_json::to_string_pretty(settings)
        && std::fs::write(&tmp, json).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

// Maximum queue tracks persisted to `webos_session.json` to keep TV flash I/O
// fast and compact while preserving plenty of history and upcoming tracks.
// Periodic autosave interval while audio is actively playing so sudden TV
// power-off loses at most a few seconds of playback position.

// Persisted snapshot of the currently playing track and its exact position.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersistedNowPlaying {
    pub uri: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub position_ms: u32,
    pub image_url: Option<String>,
}

/// Full playback session persisted across app restarts in `<config_dir>/webos_session.json`:
/// last track, playback position, active queue (shuffled + original), queue index,
/// and the source context (playlist/album/artist/liked songs) it was started from.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersistedPlaybackSession {
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub now_playing: Option<PersistedNowPlaying>,
    #[serde(default)]
    pub queue_tracks: Vec<LiveTrackItem>,
    #[serde(default)]
    pub queue_original_tracks: Vec<LiveTrackItem>,
    #[serde(default)]
    pub queue_index: usize,
    #[serde(default)]
    pub is_liked_context: bool,
    #[serde(default)]
    pub source_context_kind: Option<LiveItemKind>,
    #[serde(default)]
    pub source_context_id: Option<String>,
    #[serde(default)]
    pub source_context_uri: Option<String>,
    #[serde(default)]
    pub source_context_image_url: Option<String>,
    #[serde(default)]
    pub source_context_saved: bool,
    #[serde(default)]
    pub source_list_title: String,
    #[serde(default)]
    pub source_list_subtitle: String,
    #[serde(default)]
    pub saved_at_unix: i64,
}

pub(super) fn slice_queue_window(
    tracks: &[LiveTrackItem],
    index: usize,
    cap: usize,
) -> (Vec<LiveTrackItem>, usize) {
    if tracks.is_empty() || cap == 0 {
        return (Vec::new(), 0);
    }
    let clamped = index.min(tracks.len() - 1);
    if tracks.len() <= cap {
        return (tracks.to_vec(), clamped);
    }
    let keep_before = 50usize.min(cap / 4);
    let start = clamped.saturating_sub(keep_before);
    let end = (start + cap).min(tracks.len());
    let adjusted_start = end.saturating_sub(cap);
    (
        tracks[adjusted_start..end].to_vec(),
        clamped.saturating_sub(adjusted_start),
    )
}

pub fn load_persisted_playback_session(config_dir: &Path) -> Option<PersistedPlaybackSession> {
    let path = config_dir.join("webos_session.json");
    let raw = std::fs::read_to_string(path).ok()?;
    let sess: PersistedPlaybackSession = serde_json::from_str(&raw).ok()?;
    sess.now_playing.as_ref()?;
    Some(sess)
}

pub fn save_persisted_playback_session(config_dir: &Path, session: &PersistedPlaybackSession) {
    let _ = std::fs::create_dir_all(config_dir);
    let path = config_dir.join("webos_session.json");
    let tmp = config_dir.join("webos_session.json.tmp");
    if let Ok(json) = serde_json::to_string(session)
        && std::fs::write(&tmp, json).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub fn clear_persisted_playback_session(config_dir: &Path) {
    let _ = std::fs::remove_file(config_dir.join("webos_session.json"));
    let _ = std::fs::remove_file(config_dir.join("webos_session.json.tmp"));
}

pub(super) fn build_persisted_session_from_snapshot(
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    account_id: Option<&str>,
    is_liked_context: bool,
    live_pos_override: Option<u32>,
) -> Option<PersistedPlaybackSession> {
    let (
        np,
        q_tracks,
        q_orig,
        q_idx,
        ctx_kind,
        ctx_id,
        ctx_uri,
        ctx_img,
        ctx_saved,
        list_title,
        list_sub,
    ) = {
        let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let np = g.now_playing.clone()?;
        (
            np,
            Arc::clone(&g.queue_tracks),
            Arc::clone(&g.queue_original_tracks),
            g.queue_index,
            g.active_context_kind,
            g.active_context_id.clone(),
            g.active_context_uri.clone(),
            g.active_context_image_url.clone(),
            g.active_context_saved,
            g.active_list_title.clone(),
            g.active_list_subtitle.clone(),
        )
    };
    let pos_ms = live_pos_override
        .unwrap_or(np.position_ms)
        .min(np.duration_ms.max(1));
    let (queue_tracks, queue_index) =
        slice_queue_window(&q_tracks, q_idx, MAX_PERSISTED_QUEUE_TRACKS);
    let orig_anchor = np
        .uri
        .as_deref()
        .and_then(|u| q_orig.iter().position(|t| t.uri == u))
        .unwrap_or(0);
    let (queue_original_tracks, _) =
        slice_queue_window(&q_orig, orig_anchor, MAX_PERSISTED_QUEUE_TRACKS);
    let saved_at_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Some(PersistedPlaybackSession {
        account_id: account_id.map(str::to_string),
        now_playing: Some(PersistedNowPlaying {
            uri: np.uri,
            title: np.title,
            artist: np.artist,
            album: np.album,
            duration_ms: np.duration_ms,
            position_ms: pos_ms,
            image_url: np.image_url,
        }),
        queue_tracks,
        queue_original_tracks,
        queue_index,
        is_liked_context,
        source_context_kind: ctx_kind,
        source_context_id: ctx_id,
        source_context_uri: ctx_uri,
        source_context_image_url: ctx_img,
        source_context_saved: ctx_saved,
        source_list_title: list_title,
        source_list_subtitle: list_sub,
        saved_at_unix,
    })
}

// Entropy-seeded Fisher-Yates shuffle.
// When `anchor_index` is `Some(idx)`, that track stays at index `0` and all
// other tracks are randomly shuffled into `1..N`. When `None`, every track
// (including index `0`) is randomly placed.

pub(super) fn persist_snapshot(
    rt: &tokio::runtime::Runtime,
    path: &Path,
    account_id: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    saved_tracks_next_offset: Option<usize>,
    saved_tracks_refreshed_at: i64,
) {
    // Sub-microsecond lock hold: clone only Arc handles and small scalars under the mutex.
    let cache = build_persisted_cache(
        account_id,
        snapshot,
        saved_tracks_next_offset,
        saved_tracks_refreshed_at,
    );
    if let Err(e) = rt.block_on(account_cache::write(path, &cache)) {
        log_server::push_log(
            "WARN",
            &format!("[LIVE] Failed to persist account_cache snapshot: {e}"),
        );
    }
}

pub(super) async fn persist_snapshot_async(
    path: &Path,
    account_id: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    saved_tracks_next_offset: Option<usize>,
    saved_tracks_refreshed_at: i64,
) {
    let cache = build_persisted_cache(
        account_id,
        snapshot,
        saved_tracks_next_offset,
        saved_tracks_refreshed_at,
    );
    if let Err(e) = account_cache::write(path, &cache).await {
        log_server::push_log(
            "WARN",
            &format!("[LIVE] Failed to persist account_cache async: {e}"),
        );
    }
}

pub(super) fn build_persisted_cache(
    account_id: &str,
    snapshot: &Arc<Mutex<LiveCatalogSnapshot>>,
    saved_tracks_next_offset: Option<usize>,
    saved_tracks_refreshed_at: i64,
) -> account_cache::Cache<PersistedCatalog> {
    let (
        display_name,
        home_cards,
        home_top_artists,
        home_made_for_you,
        home_top_mixes,
        home_new_releases,
        home_recently_played,
        home_top_tracks,
        playlists,
        albums,
        artists,
        saved_tracks,
        saved_tracks_total,
    ) = {
        let g = snapshot.lock().unwrap_or_else(|e| e.into_inner());
        (
            g.display_name.clone(),
            Arc::clone(&g.home_cards),
            Arc::clone(&g.home_top_artists),
            Arc::clone(&g.home_made_for_you),
            Arc::clone(&g.home_top_mixes),
            Arc::clone(&g.home_new_releases),
            Arc::clone(&g.home_recently_played),
            Arc::clone(&g.home_top_tracks),
            Arc::clone(&g.playlists),
            Arc::clone(&g.albums),
            Arc::clone(&g.artists),
            Arc::clone(&g.saved_tracks),
            g.saved_tracks_total,
        )
    };
    let persisted = PersistedCatalog {
        display_name,
        home_cards: (*home_cards).clone(),
        home_top_artists: (*home_top_artists).clone(),
        home_made_for_you: (*home_made_for_you).clone(),
        home_top_mixes: (*home_top_mixes).clone(),
        home_new_releases: (*home_new_releases).clone(),
        home_recently_played: (*home_recently_played).clone(),
        home_top_tracks: (*home_top_tracks).clone(),
        playlists: (*playlists).clone(),
        albums: (*albums).clone(),
        artists: (*artists).clone(),
        saved_tracks: (*saved_tracks).clone(),
        saved_tracks_total,
        saved_tracks_next_offset,
        saved_tracks_refreshed_at,
    };
    account_cache::Cache::new(account_id.to_string(), persisted)
}
