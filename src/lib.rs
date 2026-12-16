//! Spotifast's internals, exposed so diagnostics and tests can reach them.

#[cfg(not(any(feature = "desktop", feature = "webos")))]
compile_error!("Either `desktop` or `webos` feature must be enabled.");

pub mod account_cache;
#[cfg(feature = "desktop")]
pub mod api;
#[cfg(feature = "desktop")]
pub mod app;
#[cfg(all(target_os = "linux", feature = "desktop"))]
pub mod appearance;
pub mod auth;
pub mod autoscroll;
#[cfg(feature = "desktop")]
pub mod backend;
pub mod bidi;
pub mod cast;
pub mod credentials;
#[cfg(all(feature = "desktop", any(test, feature = "demo")))]
pub mod demo;
pub mod device_history;
pub mod emoji;
pub mod eq;
#[cfg(feature = "desktop")]
pub mod history;
pub mod http;
#[cfg(all(target_os = "linux", feature = "desktop"))]
pub mod hyprland;
pub mod i18n;
pub mod images;
#[cfg(feature = "desktop")]
pub mod liked;
pub mod limiter;
pub mod link;
pub mod local_tags;
pub mod look;
pub mod lyrics;
#[cfg(all(target_os = "macos", feature = "desktop"))]
pub mod mac_links;
#[cfg(feature = "desktop")]
pub mod mac_menu;
#[cfg(all(target_os = "macos", feature = "desktop"))]
pub mod mac_notch;
#[cfg(all(target_os = "macos", feature = "desktop"))]
pub mod mac_touchbar_crash_guard;
#[cfg(feature = "desktop")]
pub mod made_for_you;
#[cfg(feature = "desktop")]
pub mod milkdrop;
#[cfg(feature = "desktop")]
pub mod model;
pub mod motion;
#[cfg(feature = "desktop")]
pub mod new_releases;
#[cfg(feature = "desktop")]
pub mod notch;
#[cfg(feature = "desktop")]
pub mod opener;
pub mod paths;
pub mod platform;
#[cfg(feature = "desktop")]
pub mod player;
#[cfg(feature = "desktop")]
pub mod playlist_cover;
#[cfg(feature = "desktop")]
pub mod power;
#[cfg(feature = "desktop")]
pub mod prerelease;
pub mod resample;
#[cfg(feature = "desktop")]
pub mod session_reads;
pub mod settings;
#[cfg(feature = "desktop")]
pub mod single_instance;
#[cfg(feature = "desktop")]
pub mod sink;
pub mod skin;
#[cfg(feature = "desktop")]
pub mod skin_previews;
#[cfg(feature = "desktop")]
pub mod soloist;
#[cfg(not(feature = "desktop"))]
pub mod soloist {
    use serde::{Deserialize, Serialize};

    #[path = "quality.rs"]
    pub mod quality;

    /// Non-desktop Soloist WebSocket command & state protocol (mirrors `src/soloist/protocol.rs`).
    pub mod protocol {
        use serde::{Deserialize, Serialize};
        use serde_json::{Value, json};
        use std::sync::{
            Arc, RwLock,
            atomic::{AtomicBool, AtomicU32, Ordering},
        };

        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum SoloistCommand {
            GetState,
            Play,
            Pause,
            Resume,
            Next,
            Previous,
            Seek(u32),
            Volume(u8),
            Shuffle(bool),
            Repeat {
                context: bool,
                track: bool,
            },
            LoadUri {
                uri: String,
                play: bool,
                position_ms: u32,
            },
        }

        impl SoloistCommand {
            pub fn to_json(&self) -> Value {
                match self {
                    Self::GetState => json!({"type": "command", "command": "get_state"}),
                    Self::Play | Self::Resume => json!({"type": "command", "command": "resume"}),
                    Self::Pause => json!({"type": "command", "command": "pause"}),
                    Self::Next => json!({"type": "command", "command": "skip_next"}),
                    Self::Previous => json!({"type": "command", "command": "skip_prev"}),
                    Self::Seek(ms) => {
                        json!({"type": "command", "command": "seek_to", "position": ms})
                    }
                    Self::Volume(pct) => {
                        json!({"type": "command", "command": "set_volume", "volume": (*pct).min(100)})
                    }
                    Self::Shuffle(on) => {
                        json!({"type": "command", "command": "set_shuffle", "shuffle": on})
                    }
                    Self::Repeat { context, track } => json!({
                        "type": "command",
                        "command": "set_repeat",
                        "repeating_context": context,
                        "repeating_track": track,
                    }),
                    Self::LoadUri {
                        uri,
                        play,
                        position_ms,
                    } => json!({
                        "type": "command",
                        "command": "load",
                        "uri": uri,
                        "play": play,
                        "position": position_ms,
                    }),
                }
            }
        }

        #[derive(Clone, Debug, Default, PartialEq, Eq)]
        pub struct SoloistPlaybackSnapshot {
            pub is_active: bool,
            pub status: String,
            pub playing: bool,
            pub paused: bool,
            pub track_uri: Option<String>,
            pub track_name: String,
            pub duration_ms: u32,
            pub position_ms: u32,
            pub volume_percent: u8,
            pub shuffle: bool,
            pub repeating_context: bool,
            pub repeating_track: bool,
        }

        impl SoloistPlaybackSnapshot {
            pub fn from_state_json(state: &Value, audio_delay_ms: u32) -> Option<Self> {
                let is_active = state["is_active"].as_bool().unwrap_or(false);
                let status = state["status"].as_str().unwrap_or_default().to_string();
                let playing = status == "playing";
                let paused = status == "paused";
                let track = &state["track"];
                let track_uri = track["uri"].as_str().map(str::to_string);
                let track_name = track["name"].as_str().unwrap_or_default().to_string();
                let duration_ms = track["duration_ms"].as_u64().unwrap_or(0) as u32;
                let raw_pos = state["position_ms"].as_u64().unwrap_or(0) as u32;
                let position_ms = if playing {
                    raw_pos.saturating_sub(audio_delay_ms)
                } else {
                    raw_pos
                };
                let volume_percent = state["volume"].as_u64().unwrap_or(50).min(100) as u8;
                let shuffle = state["shuffle"].as_bool().unwrap_or(false);
                let repeating_context = state["repeating_context"].as_bool().unwrap_or(false);
                let repeating_track = state["repeating_track"].as_bool().unwrap_or(false);
                Some(Self {
                    is_active,
                    status,
                    playing,
                    paused,
                    track_uri,
                    track_name,
                    duration_ms,
                    position_ms,
                    volume_percent,
                    shuffle,
                    repeating_context,
                    repeating_track,
                })
            }
        }

        #[derive(Default)]
        struct Endpoint {
            port: Option<u16>,
            active: bool,
        }

        #[derive(Clone, Default)]
        pub struct Client {
            endpoint: Arc<RwLock<Endpoint>>,
            audio_delay_ms: Arc<AtomicU32>,
            no_autoplay: Arc<AtomicBool>,
        }

        impl Client {
            pub fn listening(&self, port: Option<u16>) {
                let mut state = self.endpoint.write().unwrap_or_else(|e| e.into_inner());
                state.port = port;
                state.active = false;
            }

            pub fn active(&self, active: bool) {
                self.endpoint
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .active = active;
            }

            pub fn is_active(&self) -> bool {
                self.endpoint
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .active
            }

            pub fn port(&self) -> Option<u16> {
                self.endpoint.read().unwrap_or_else(|e| e.into_inner()).port
            }

            pub fn audio_delay(&self, ms: u32) {
                self.audio_delay_ms.store(ms, Ordering::Relaxed);
            }

            pub fn audio_delay_ms(&self) -> u32 {
                self.audio_delay_ms.load(Ordering::Relaxed)
            }

            pub fn set_autoplay(&self, on: bool) {
                self.no_autoplay.store(!on, Ordering::Relaxed);
            }

            pub fn autoplay(&self) -> bool {
                !self.no_autoplay.load(Ordering::Relaxed)
            }

            pub fn clear(&self) {
                *self.endpoint.write().unwrap_or_else(|e| e.into_inner()) = Endpoint::default();
            }
        }
    }

    /// Non-desktop Soloist volume state machine (mirrors `src/soloist/volume.rs`).
    pub mod volume {
        use serde_json::Value;
        use std::time::{Duration, Instant};

        pub const RESTORE_RETRY: Duration = Duration::from_secs(2);
        pub const RESTORE_TRIES: u32 = 5;
        pub const FRESH_STREAM: Duration = Duration::from_secs(2);

        #[derive(Default)]
        pub struct ListeningVolume {
            restored: bool,
            asked: Option<Instant>,
            tries: u32,
            status: String,
            fresh: Option<(Instant, bool)>,
        }

        impl ListeningVolume {
            /// Returns `(level_to_send, new_remembered_level)`.
            pub fn observe(
                &mut self,
                message: &Value,
                ready: bool,
                remembered: Option<u8>,
                now: Instant,
            ) -> (Option<u8>, Option<u8>) {
                let kind = message["type"].as_str();
                if let Some(status) = message["status"].as_str()
                    && matches!(kind, Some("playback_state" | "playback_changed"))
                {
                    if matches!(status, "playing" | "buffering") && self.status != status {
                        self.fresh = Some((now + FRESH_STREAM, false));
                    }
                    status.clone_into(&mut self.status);
                }
                if kind == Some("track_changed") {
                    self.fresh = Some((now + FRESH_STREAM, false));
                }
                if !matches!(kind, Some("playback_state" | "volume_changed")) {
                    return (None, None);
                }
                let Some(percent) = message["volume"].as_u64().map(|v| v.min(100) as u8) else {
                    return (None, None);
                };
                if !ready {
                    return (None, None);
                }
                if self.restored
                    && let Some((until, answered)) = self.fresh
                    && now < until
                    && let Some(wanted) = remembered.filter(|wanted| *wanted != percent)
                {
                    self.fresh = Some((until, true));
                    return (if answered { None } else { Some(wanted) }, None);
                }
                if !self.restored {
                    match remembered.filter(|wanted| *wanted != percent) {
                        None => self.restored = true,
                        Some(_) if self.tries >= RESTORE_TRIES => self.restored = true,
                        Some(wanted) => {
                            if self
                                .asked
                                .is_some_and(|at| now.duration_since(at) < RESTORE_RETRY)
                            {
                                return (None, None);
                            }
                            self.asked = Some(now);
                            self.tries += u32::from(message["is_active"] == true);
                            return (Some(wanted), None);
                        }
                    }
                }
                let changed = (remembered != Some(percent)).then_some(percent);
                (None, changed)
            }
        }
    }

    /// Non-desktop Soloist thread priority policy (mirrors `src/soloist/priority.rs`).
    pub mod priority {
        pub const AUDIO_THREADS: [&str; 3] =
            ["pipewire-loop", "Audio Driver Th", "Media Mixer Ren"];
        pub const RT_PRIORITY: u32 = 15;
        pub const NICE_LEVEL: i32 = -11;

        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct PriorityPlan {
            pub rt_priority: u32,
            pub nice_level: i32,
            pub thread_names: [&'static str; 3],
            pub requires_rtkit: bool,
            pub requires_pipewire: bool,
        }

        impl Default for PriorityPlan {
            fn default() -> Self {
                Self {
                    rt_priority: RT_PRIORITY,
                    nice_level: NICE_LEVEL,
                    thread_names: AUDIO_THREADS,
                    requires_rtkit: true,
                    requires_pipewire: true,
                }
            }
        }
    }

    /// No Debug: a personal Soloist key is a usable secret.
    #[derive(Clone, PartialEq, Serialize, Deserialize)]
    pub struct Key {
        pub account: String,
        pub value: String,
    }
    impl Key {
        pub fn valid(&self) -> bool {
            !self.account.is_empty()
                && !self.value.is_empty()
                && self.value.len() <= 4096
                && self.value.bytes().all(|b| b.is_ascii_graphic())
        }
    }
}
#[cfg(feature = "desktop")]
pub mod sonos;
#[cfg(feature = "desktop")]
mod storage;
pub mod system_fonts;
#[cfg(feature = "desktop")]
pub mod terminate;
pub mod theme;
#[cfg(feature = "desktop")]
pub mod thumbbar;
#[cfg(feature = "desktop")]
pub mod ui;
#[cfg(feature = "desktop")]
pub mod updates;
pub mod util;
#[cfg(feature = "desktop")]
pub mod vis;
#[cfg(feature = "desktop")]
pub mod winamp;
#[cfg(feature = "desktop")]
pub mod window;
pub mod zeroconf;
