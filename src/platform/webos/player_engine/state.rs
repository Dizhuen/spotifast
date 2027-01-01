use super::*;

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
                if crate::platform::webos::audio::is_crossfade_capturing_or_ready()
                    || crate::platform::webos::audio::is_crossfade_active()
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

    pub(super) fn apply_audio_item(&mut self, item: &AudioItem) {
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

pub(super) fn set_if_changed<T: PartialEq>(target: &mut T, value: T) -> bool {
    if *target == value {
        false
    } else {
        *target = value;
        true
    }
}
