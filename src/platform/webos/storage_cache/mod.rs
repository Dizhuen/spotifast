//! Audio cache quota management, background storage usage tracking, safe cache
//! clearing, and Settings UI path inspection for LG webOS 3.5.
//!
//! Mirrors upstream `src/storage.rs`, `src/paths.rs`, `src/settings.rs`,
//! `src/player.rs`, and the Storage section of `src/ui/settings.rs`, adapted
//! for constrained TV RAM-backed `/tmp` tmpfs and flash `$HOME/data`.

use std::collections::HashSet;
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

use librespot_core::cache::Cache;

use crate::paths::AppDirs;
use crate::platform::webos::paths;

/// Minimum allowed audio cache quota in MiB (mirrors upstream `settings.audio_cache_mb.max(64)`).
pub const MIN_AUDIO_CACHE_MB: u64 = 64;
/// Safe default audio cache quota for LG webOS 3.5 RAM-backed tmpfs (128 MiB).
pub const WEBOS_DEFAULT_AUDIO_CACHE_MB: u64 = 128;
/// Hard ceiling for audio cache on LG webOS 3.5 TVs (512 MiB).
pub const WEBOS_MAX_AUDIO_CACHE_MB: u64 = 512;
/// Binary megabyte multiplier matching upstream `src/app.rs` (`* 1024 * 1024`).
pub const BYTES_PER_MIB: u64 = 1024 * 1024;
/// Default interval between background storage scans, matching upstream `REFRESH_AFTER`.
pub const DEFAULT_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
/// Default emergency eviction target ratio (50% of configured quota) when `ENOSPC` occurs.
pub const DEFAULT_EMERGENCY_TARGET_RATIO: f32 = 0.5;

mod clear;
mod measure;
mod quota;
mod view;

#[cfg(test)]
mod tests;

pub use clear::*;
pub use measure::*;
pub use quota::*;
pub use view::*;
