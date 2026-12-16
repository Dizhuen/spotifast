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
