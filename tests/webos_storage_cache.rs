//! Integration tests for the LG webOS 3.5 Audio Cache & Storage Management
//! subsystem (`spotifast::platform::webos::storage_cache` and `paths`).
#![cfg(feature = "webos")]

use std::collections::HashSet;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

use librespot_core::file_id::FileId;
use spotifast::paths::AppDirs;
use spotifast::platform::webos::paths as webos_paths;
use spotifast::platform::webos::storage_cache::{
    AudioCacheManager, BYTES_PER_MIB, CacheQuotaPolicy, ClearCacheError, MIN_AUDIO_CACHE_MB,
    StoragePathKind, StoragePathsView, StorageSize, StorageSnapshot, StorageUsageTracker,
    UpstreamStorageBuckets, WEBOS_DEFAULT_AUDIO_CACHE_MB, WEBOS_MAX_AUDIO_CACHE_MB,
    clear_all_caches, clear_audio_cache, clear_cache_dir_checked, clear_image_cache,
    clear_play_history, format_bytes, measure_path, measure_storage_snapshot,
    measure_upstream_buckets,
};

struct TempSandbox {
    root: PathBuf,
}

impl TempSandbox {
    fn new(name: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "spotifast-webos-storage-it-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn dirs(&self) -> AppDirs {
        let data = self.root.join("data");
        AppDirs {
            config: data.clone(),
            state: data,
            cache: self.root.join("cache"),
        }
    }
}

impl Drop for TempSandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write_with_mtime(path: &Path, data: &[u8], secs_since_epoch: u64) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let mut file = fs::File::create(path).unwrap();
    file.write_all(data).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs_since_epoch))
        .unwrap();
}

#[test]
fn accurate_byte_counting_nested_fanout_empty_missing_and_symlinks() {
    let sb = TempSandbox::new("counting");
    let dirs = sb.dirs();

    // Missing cache dirs must report Bytes(0), never Unavailable.
    let initial = measure_storage_snapshot(&dirs);
    assert_eq!(initial.audio_cache, StorageSize::Bytes(0));
    assert_eq!(initial.image_cache, StorageSize::Bytes(0));
    assert_eq!(initial.app_data, StorageSize::Bytes(0));

    // Populate librespot-style 2-hex fan-out audio cache + empty bucket dirs.
    let audio = webos_paths::audio_cache_dir(&dirs);
    fs::create_dir_all(audio.join("0a")).unwrap();
    fs::create_dir_all(audio.join("ff")).unwrap();
    fs::create_dir_all(audio.join("ee")).unwrap(); // empty dir
    fs::write(
        audio.join("0a/0123456789abcdef0123456789abcdef012345"),
        vec![0xAA; 1_200],
    )
    .unwrap();
    fs::write(
        audio.join("ff/fedcba9876543210fedcba9876543210fedcba"),
        vec![0xBB; 800],
    )
    .unwrap();

    // Populate image/artwork cache.
    let art = webos_paths::image_cache_dir(&dirs);
    fs::create_dir_all(&art).unwrap();
    fs::write(art.join("album1.jpg"), vec![0xCC; 350]).unwrap();

    // Populate app data (config == state on webOS: must not double-count!).
    fs::create_dir_all(webos_paths::credentials_dir(&dirs)).unwrap();
    fs::write(dirs.config.join("settings.json"), vec![0xDD; 200]).unwrap();
    fs::write(
        webos_paths::credentials_dir(&dirs).join("sealed.bin"),
        vec![0xEE; 150],
    )
    .unwrap();

    // Add symlinks (file alias, directory loop, dangling link) on Unix: must be skipped.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(
            audio.join("0a/0123456789abcdef0123456789abcdef012345"),
            audio.join("0a/alias"),
        )
        .unwrap();
        symlink(&audio, audio.join("self_loop")).unwrap();
        symlink(audio.join("nonexistent"), audio.join("broken_link")).unwrap();
    }

    let snap = measure_storage_snapshot(&dirs);
    assert_eq!(snap.audio_cache, StorageSize::Bytes(2_000));
    assert_eq!(snap.image_cache, StorageSize::Bytes(350));
    assert_eq!(snap.app_data, StorageSize::Bytes(350));
    assert_eq!(snap.total_bytes(), Some(2_700));
}

#[test]
fn nested_cache_inside_state_is_not_double_counted_and_remains_clearable() {
    let sb = TempSandbox::new("nested-cache");
    let data = sb.root.join("data");
    let dirs = AppDirs {
        config: data.clone(),
        state: data.clone(),
        cache: data.join("cache"),
    };

    fs::create_dir_all(dirs.audio_cache_dir()).unwrap();
    fs::write(dirs.audio_cache_dir().join("track.ogg"), vec![1; 500]).unwrap();
    fs::write(dirs.state.join("history.json"), vec![2; 120]).unwrap();

    let snap = measure_storage_snapshot(&dirs);
    assert_eq!(snap.audio_cache, StorageSize::Bytes(500));
    assert_eq!(snap.app_data, StorageSize::Bytes(120));
    assert_eq!(snap.total_bytes(), Some(620));

    // Clearing audio cache inside a nested cache directory MUST succeed
    // while leaving `dirs.state/history.json` untouched.
    let busy = AtomicBool::new(false);
    let cleared = clear_audio_cache(&dirs, None, &HashSet::new(), &busy, false, None).unwrap();
    assert_eq!(cleared.bytes_cleared, 500);
    assert_eq!(
        fs::read(dirs.state.join("history.json")).unwrap().len(),
        120
    );
}

#[test]
fn invalidation_race_discards_stale_in_flight_scan_and_remeasures_zero() {
    let sb = TempSandbox::new("invalidation-race");
    let dirs = sb.dirs();
    let audio = dirs.audio_cache_dir();
    fs::create_dir_all(&audio).unwrap();
    fs::write(audio.join("old_track"), vec![7; 4_096]).unwrap();

    let (tx, rx) = mpsc::channel();
    let mut tracker = StorageUsageTracker::new();
    let gen_before = tracker.attach_pending_scan(rx);

    // Clear audio cache; this automatically calls `tracker.invalidate()`.
    let clearing_flag = AtomicBool::new(false);
    let report = clear_audio_cache(
        &dirs,
        None,
        &HashSet::new(),
        &clearing_flag,
        false,
        Some(&mut tracker),
    )
    .unwrap();
    assert_eq!(report.bytes_cleared, 4_096);
    assert!(tracker.generation() > gen_before);
    assert_eq!(tracker.snapshot(), StorageSnapshot::checking());

    // Now the stale pre-clear worker thread finally delivers its old 4_096 B measurement.
    tx.send(StorageSnapshot {
        audio_cache: StorageSize::Bytes(4_096),
        image_cache: StorageSize::Bytes(0),
        app_data: StorageSize::Bytes(0),
    })
    .unwrap();

    // Polling MUST discard the stale result rather than overwriting Checking with 4_096 B.
    assert!(!tracker.poll());
    assert_eq!(tracker.snapshot(), StorageSnapshot::checking());

    // Trigger background scan via update() and wait briefly for it to complete with 0 B.
    tracker.update(&dirs);
    let mut settled = false;
    for _ in 0..50 {
        if tracker.poll() {
            settled = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(settled, "background storage scan should complete promptly");
    assert_eq!(tracker.snapshot().audio_cache, StorageSize::Bytes(0));
}

#[test]
fn hard_lru_quota_evicts_oldest_spares_protected_and_prunes_empty_dirs_when_offline() {
    let sb = TempSandbox::new("lru-hard-quota");
    let dirs = sb.dirs();
    let audio = dirs.audio_cache_dir();

    let f1 = audio.join("11/track_oldest");
    let f2 = audio.join("22/track_second");
    let f3 = audio.join("33/track_protected");
    let f4 = audio.join("44/track_fourth");
    let f5 = audio.join("55/track_newest");

    write_with_mtime(&f1, &[1; 100], 100);
    write_with_mtime(&f2, &[2; 100], 200);
    write_with_mtime(&f3, &[3; 100], 300);
    write_with_mtime(&f4, &[4; 100], 400);
    write_with_mtime(&f5, &[5; 100], 500);

    // Also add an already-empty fan-out bucket to verify pruning.
    fs::create_dir_all(audio.join("00/nested_empty")).unwrap();

    let mgr = AudioCacheManager::new(dirs.clone(), CacheQuotaPolicy::with_exact_bytes(200));
    let mut protected = HashSet::new();
    protected.insert(f3.clone());

    let report = mgr.enforce_quota_with_protected(None, &protected).unwrap();
    assert_eq!(report.bytes_before, 500);
    assert_eq!(report.bytes_after, 200);
    assert_eq!(report.bytes_evicted, 300);
    assert_eq!(report.files_evicted, 3);
    assert_eq!(report.files_protected_skipped, 1);
    assert!(report.quota_satisfied);
    assert!(report.bytes_after <= 200);
    assert_eq!(
        report.evicted_paths,
        vec![f1.clone(), f2.clone(), f4.clone()]
    );

    assert!(!f1.exists());
    assert!(!f2.exists());
    assert!(f3.exists(), "currently playing track must NEVER be evicted");
    assert!(!f4.exists());
    assert!(f5.exists(), "newest track should survive");

    // Empty fan-out subdirs pruned when cache is offline, root audio cache dir preserved.
    assert!(!audio.join("11").exists());
    assert!(!audio.join("22").exists());
    assert!(!audio.join("44").exists());
    assert!(!audio.join("00").exists());
    assert!(audio.exists());
    assert_eq!(measure_path(&audio, true).unwrap(), 200);

    // Simulate ENOSPC recovery via handle_write_error: emergency_evict trims to 50% (100 B).
    let enospc = io::Error::new(io::ErrorKind::StorageFull, "No space left on device");
    let emergency = mgr
        .handle_write_error(&enospc, None, &protected)
        .expect("ENOSPC should trigger emergency eviction")
        .unwrap();
    assert!(emergency.emergency);
    assert_eq!(emergency.bytes_after, 100);
    assert!(f3.exists(), "protected track survives emergency eviction");
    assert!(
        !f5.exists(),
        "unprotected newest track evicted to satisfy emergency target"
    );
}

#[test]
fn live_librespot_cache_quota_eviction_keeps_accounting_coherent_for_subsequent_saves() {
    let sb = TempSandbox::new("live-lru-accounting");
    let dirs = sb.dirs();
    let mut mgr = AudioCacheManager::new(dirs.clone(), CacheQuotaPolicy::with_exact_bytes(100));
    let cache = mgr
        .make_librespot_cache()
        .unwrap()
        .expect("enabled cache should open");

    let id1 = FileId::from_raw(&[0x11; 20]);
    let id2 = FileId::from_raw(&[0x22; 20]);
    cache.save_file(id1, &mut Cursor::new([0xAA; 45])).unwrap();
    cache.save_file(id2, &mut Cursor::new([0xBB; 45])).unwrap();

    let p1 = cache.file_path(id1).unwrap();
    let p2 = cache.file_path(id2).unwrap();
    fs::File::options()
        .write(true)
        .open(&p1)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(100))
        .unwrap();
    fs::File::options()
        .write(true)
        .open(&p2)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(200))
        .unwrap();

    // Enforce tighter quota (50 B) through the live cache handle.
    mgr.set_policy(CacheQuotaPolicy::with_exact_bytes(50));
    let report = mgr.enforce_quota(Some(&cache)).unwrap();
    assert_eq!(report.files_evicted, 1);
    assert_eq!(report.bytes_evicted, 45);
    assert_eq!(
        report.empty_dirs_pruned, 0,
        "must NOT prune bucket directories while a live Cache exists"
    );
    assert!(!p1.exists());
    assert!(p1.parent().unwrap().exists(), "bucket dir kept alive");
    assert!(p2.exists());

    // Saving a new 50 B file (filling the 100 B live cache limit) MUST succeed
    // without librespot hitting NotFound on stale internal size accounting!
    let id3 = FileId::from_raw(&[0x33; 20]);
    cache.save_file(id3, &mut Cursor::new([0xCC; 50])).unwrap();
    assert!(cache.file_path(id3).unwrap().exists());
    assert_eq!(measure_path(&dirs.audio_cache_dir(), true).unwrap(), 95);
}

#[test]
fn librespot_cache_integration_preserves_volume_playing_and_active_tmp_downloads() {
    let sb = TempSandbox::new("librespot-cache");
    let dirs = sb.dirs();

    // Disabled policy STILL creates a volume-only Cache (parity with upstream player.rs).
    let disabled_mgr = AudioCacheManager::new(dirs.clone(), CacheQuotaPolicy::disabled());
    let vol_cache = disabled_mgr
        .make_librespot_cache()
        .unwrap()
        .expect("disabled audio cache must still persist volume");
    vol_cache.save_volume(12_345);
    assert_eq!(vol_cache.volume(), Some(12_345));
    assert!(vol_cache.file_path(FileId::from_raw(&[0x99; 20])).is_none());

    // Enabled policy opens a real librespot Cache with volume_dir + audio_cache_dir + limit.
    let mgr = AudioCacheManager::new(dirs.clone(), CacheQuotaPolicy::with_exact_bytes(200));
    let cache = mgr
        .make_librespot_cache()
        .unwrap()
        .expect("enabled cache should return Some(Cache)");

    let id1 = FileId::from_raw(&[0x11; 20]);
    let id2 = FileId::from_raw(&[0x22; 20]);
    cache.save_file(id1, &mut Cursor::new([0xAA; 60])).unwrap();
    cache.save_file(id2, &mut Cursor::new([0xBB; 50])).unwrap();
    cache.save_volume(42_000);

    let p1_bucket = cache
        .file_path(id1)
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    // Add an active .tmp download file and an unrecognized stray file.
    // While `cache` is active (`Some(&cache)`), BOTH must be left untouched!
    let tmp_file = dirs.audio_cache_dir().join("partial.tmp");
    let stray_file = dirs.audio_cache_dir().join(".keep-stray");
    fs::write(&tmp_file, [0xCC; 10]).unwrap();
    fs::write(&stray_file, [0xDD; 7]).unwrap();

    // Open id1 to simulate active playback.
    let mut playing = cache.file(id1).unwrap();

    let mut tracker = StorageUsageTracker::new();
    let report = mgr
        .clear_audio_cache(Some(&cache), &HashSet::new(), Some(&mut tracker))
        .unwrap();
    assert_eq!(report.bytes_cleared, 110); // 60 + 50 (only recognized FileIds)
    assert_eq!(report.files_removed, 2);
    assert_eq!(report.skipped, 2); // active .tmp + stray file left untouched
    assert_eq!(report.empty_dirs_pruned, 0);
    assert!(p1_bucket.exists(), "bucket dir kept while Cache is live");
    assert!(tmp_file.exists(), "live .tmp download must NOT be deleted");
    assert!(stray_file.exists());
    assert_eq!(cache.volume(), Some(42_000));

    // Open handle continues reading cleanly on Unix after unlink.
    let mut buf = Vec::new();
    playing.read_to_end(&mut buf).unwrap();
    assert_eq!(buf, vec![0xAA; 60]);

    // Subsequent save into the live librespot cache succeeds cleanly.
    let id3 = FileId::from_raw(&[0x33; 20]);
    cache.save_file(id3, &mut Cursor::new([0xEE; 90])).unwrap();
    assert_eq!(measure_path(&dirs.audio_cache_dir(), true).unwrap(), 107); // 90 + 10 tmp + 7 stray

    // Offline clear (`cache: None`) cleans up stale `.tmp` files and prunes empty buckets.
    let offline_report = mgr
        .clear_audio_cache(None, &HashSet::new(), Some(&mut tracker))
        .unwrap();
    assert_eq!(offline_report.bytes_cleared, 107);
    assert!(!tmp_file.exists());
    assert!(!p1_bucket.exists());
}

#[cfg(unix)]
#[test]
fn write_cache_file_refuses_symlinked_bucket_and_symlinked_target() {
    use std::os::unix::fs::symlink;
    let sb = TempSandbox::new("symlink-write-guard");
    let dirs = sb.dirs();
    let outside = sb.root.join("outside");
    fs::create_dir_all(&outside).unwrap();

    let audio = dirs.audio_cache_dir();
    fs::create_dir_all(&audio).unwrap();
    symlink(&outside, audio.join("ab")).unwrap();

    let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::with_exact_bytes(1024));
    let err = mgr
        .write_cache_file_with_enospc_recovery(
            Path::new("ab/secret_overwrite"),
            b"escaped",
            None,
            &HashSet::new(),
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert!(!outside.join("secret_overwrite").exists());

    // Also test direct symlinked target file inside a real bucket dir.
    fs::create_dir_all(audio.join("cd")).unwrap();
    let outside_target = outside.join("victim.txt");
    fs::write(&outside_target, b"original").unwrap();
    symlink(&outside_target, audio.join("cd/linkfile")).unwrap();

    let err2 = mgr
        .write_cache_file_with_enospc_recovery(
            Path::new("cd/linkfile"),
            b"overwritten",
            None,
            &HashSet::new(),
        )
        .unwrap_err();
    assert_eq!(err2.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read(&outside_target).unwrap(), b"original");
}

#[test]
fn safe_cache_clearing_confines_to_cache_dir_and_never_touches_credentials_or_settings() {
    let sb = TempSandbox::new("safe-clear");
    let dirs = sb.dirs();

    // Create persistent credentials & settings alongside caches.
    fs::create_dir_all(dirs.credentials_dir()).unwrap();
    fs::write(dirs.credentials_dir().join("oauth.sealed"), b"top-secret").unwrap();
    fs::write(dirs.config.join("settings.toml"), b"audio_cache_mb = 128\n").unwrap();
    fs::write(dirs.config.join("settings.json"), b"{\"audio_cache\":true}").unwrap();

    fs::create_dir_all(dirs.audio_cache_dir().join("ab")).unwrap();
    fs::write(dirs.audio_cache_dir().join("ab/chunk"), [1; 300]).unwrap();
    fs::create_dir_all(webos_paths::image_cache_dir(&dirs)).unwrap();
    fs::write(
        webos_paths::image_cache_dir(&dirs).join("art.webp"),
        [2; 150],
    )
    .unwrap();

    // Defense-in-depth refusals (including arbitrary system paths like `/usr/lib`):
    let empty = HashSet::new();
    for unsafe_path in [
        PathBuf::from("/"),
        PathBuf::from("/tmp"),
        PathBuf::from("/usr/lib"),
        PathBuf::from("/etc/ssl"),
        PathBuf::from(webos_paths::DEFAULT_APP_HOME),
        dirs.config.clone(),
        dirs.state.clone(),
        dirs.credentials_dir(),
        dirs.cache.join("credentials"),
        dirs.cache.join("audio/../credentials"),
    ] {
        assert!(
            matches!(
                clear_cache_dir_checked(&unsafe_path, &dirs, &empty),
                Err(ClearCacheError::UnsafePath(_))
            ),
            "expected UnsafePath for {}",
            unsafe_path.display()
        );
    }

    // Refuses symlinked cache root AND symlinked ancestor inside `dirs.cache`:
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = sb.root.join("cache/symlinked_audio");
        symlink(&dirs.config, &link).unwrap();
        assert_eq!(
            clear_cache_dir_checked(&link, &dirs, &empty),
            Err(ClearCacheError::FolderIsLink)
        );
        assert_eq!(
            clear_cache_dir_checked(&link.join("nested"), &dirs, &empty),
            Err(ClearCacheError::FolderIsLink)
        );
    }

    // Clear all caches cleanly:
    let busy_audio = AtomicBool::new(false);
    let busy_image = AtomicBool::new(false);
    let mut tracker = StorageUsageTracker::new();
    let all = clear_all_caches(
        &dirs,
        None,
        &empty,
        &busy_audio,
        &busy_image,
        false,
        Some(&mut tracker),
    )
    .unwrap();
    assert_eq!(all.audio.bytes_cleared, 300);
    assert_eq!(all.image.bytes_cleared, 150);
    assert_eq!(all.total_bytes_cleared(), 450);
    assert!(
        !busy_audio.load(Ordering::Acquire) && !busy_image.load(Ordering::Acquire),
        "atomic guard must be released"
    );

    // Cache roots remain intact; credentials and settings are completely untouched!
    assert!(dirs.audio_cache_dir().exists());
    assert!(webos_paths::image_cache_dir(&dirs).exists());
    assert_eq!(
        fs::read_to_string(dirs.credentials_dir().join("oauth.sealed")).unwrap(),
        "top-secret"
    );
    assert_eq!(
        fs::read_to_string(dirs.config.join("settings.toml")).unwrap(),
        "audio_cache_mb = 128\n"
    );
    assert_eq!(
        fs::read_to_string(dirs.config.join("settings.json")).unwrap(),
        "{\"audio_cache\":true}"
    );
}

#[test]
fn storage_paths_view_reflects_all_paths_formatted_sizes_quota_and_local_files() {
    let sb = TempSandbox::new("paths-view");
    let dirs = sb.dirs();

    // Verify quota clamping constants.
    assert_eq!(MIN_AUDIO_CACHE_MB, 64);
    assert_eq!(WEBOS_DEFAULT_AUDIO_CACHE_MB, 128);
    assert_eq!(WEBOS_MAX_AUDIO_CACHE_MB, 512);

    let policy = CacheQuotaPolicy::from_settings(true, 256);
    let snapshot = StorageSnapshot {
        audio_cache: StorageSize::Bytes(64_000_000),
        image_cache: StorageSize::Bytes(1_500),
        app_data: StorageSize::Bytes(0),
    };
    let custom_music = PathBuf::from("/tmp/usb/sda1/Music");
    let view = StoragePathsView::from_dirs(&dirs, Some(&custom_music), policy, snapshot);

    assert_eq!(view.rows.len(), 7);
    assert_eq!(view.total_measured_bytes, Some(64_001_500));

    let audio = view.row(StoragePathKind::AudioCache).unwrap();
    assert_eq!(audio.path, webos_paths::audio_cache_dir(&dirs));
    assert_eq!(audio.size_display, "64.0 MB");
    assert_eq!(audio.quota_bytes, Some(256 * BYTES_PER_MIB));
    assert_eq!(audio.quota_display, Some(format_bytes(256 * BYTES_PER_MIB)));
    assert!(audio.clearable);

    let art = view.row(StoragePathKind::ImageCache).unwrap();
    assert_eq!(art.path, webos_paths::image_cache_dir(&dirs));
    assert_eq!(art.size_display, "1.5 kB");
    assert!(art.clearable);

    let app_data = view.row(StoragePathKind::AppData).unwrap();
    assert_eq!(app_data.path, dirs.state);
    assert_eq!(app_data.size_display, "0 B");
    assert!(!app_data.clearable);

    let creds = view.row(StoragePathKind::Credentials).unwrap();
    assert_eq!(creds.path, webos_paths::credentials_dir(&dirs));
    assert!(!creds.clearable);

    let logs = view.row(StoragePathKind::Logs).unwrap();
    assert_eq!(logs.path, webos_paths::logs_path(&dirs));
    assert!(!logs.clearable);

    let local = view.row(StoragePathKind::LocalFiles).unwrap();
    assert_eq!(local.path, custom_music);
    assert_eq!(local.path_display, "/tmp/usb/sda1/Music");
    assert!(!local.clearable);

    // When no custom local_files_folder is configured, falls back to default `$HOME/data/music`.
    let default_view = StoragePathsView::from_dirs(&dirs, None, policy, snapshot);
    let default_local = default_view.row(StoragePathKind::LocalFiles).unwrap();
    assert_eq!(default_local.path, dirs.state.join("music"));
}

#[cfg(unix)]
#[test]
fn hardlinks_are_deduplicated_in_byte_accounting_and_lru_eviction() {
    let sb = TempSandbox::new("hardlinks");
    let dirs = sb.dirs();
    let audio = dirs.audio_cache_dir();

    let f1 = audio.join("aa/original");
    let f1_link = audio.join("bb/hardlink_alias");
    let f2 = audio.join("cc/second");

    write_with_mtime(&f1, &[0x11; 100], 100);
    fs::create_dir_all(f1_link.parent().unwrap()).unwrap();
    fs::hard_link(&f1, &f1_link).unwrap();
    write_with_mtime(&f2, &[0x22; 100], 200);

    // Byte measurement must count the 100-byte inode once, not 200 bytes.
    assert_eq!(measure_path(&audio, true).unwrap(), 200);

    // LRU eviction must also count total as 200 B (not 300 B) and only evict 100 B
    // to satisfy a 100 B quota.
    let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::with_exact_bytes(100));
    let report = mgr.enforce_quota(None).unwrap();
    assert_eq!(report.bytes_before, 200);
    assert_eq!(report.files_evicted, 1);
    assert_eq!(report.bytes_after, 100);
}

#[test]
fn pre_write_quota_enforcement_and_atomic_tmp_write() {
    let sb = TempSandbox::new("prewrite-atomic");
    let dirs = sb.dirs();
    let audio = dirs.audio_cache_dir();

    let old_file = audio.join("01/oldest");
    write_with_mtime(&old_file, &[0xAA; 80], 100);

    // Quota is 100 B; writing 60 B when 80 B is already present (140 > 100)
    // must evict `oldest` BEFORE writing, leaving 60 B total and no `.tmp` files.
    let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::with_exact_bytes(100));
    let eviction = mgr
        .write_cache_file_with_enospc_recovery(
            Path::new("02/newest"),
            &[0xBB; 60],
            None,
            &HashSet::new(),
        )
        .unwrap()
        .expect("pre-write quota enforcement should report eviction");

    assert_eq!(eviction.files_evicted, 1);
    assert_eq!(eviction.bytes_evicted, 80);
    assert!(!old_file.exists());
    assert_eq!(fs::read(audio.join("02/newest")).unwrap(), vec![0xBB; 60]);
    assert_eq!(measure_path(&audio, true).unwrap(), 60);

    // Verify no leftover `.tmp` files exist in the bucket directory.
    let bucket_entries: Vec<_> = fs::read_dir(audio.join("02"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(bucket_entries, vec!["newest".to_string()]);
}

#[test]
fn clear_image_cache_concurrency_guard_and_audio_reconnecting_guard() {
    let sb = TempSandbox::new("clear-guards");
    let dirs = sb.dirs();
    let art = webos_paths::image_cache_dir(&dirs);
    fs::create_dir_all(&art).unwrap();
    fs::write(art.join("cover.png"), [0x55; 64]).unwrap();

    let busy_image = AtomicBool::new(true);
    assert_eq!(
        clear_image_cache(&dirs, &busy_image, None),
        Err(ClearCacheError::AlreadyInProgress)
    );
    assert!(art.join("cover.png").exists());

    busy_image.store(false, Ordering::Release);
    let img_report = clear_image_cache(&dirs, &busy_image, None).unwrap();
    assert_eq!(img_report.bytes_cleared, 64);
    assert!(!busy_image.load(Ordering::Acquire));

    let busy_audio = AtomicBool::new(false);
    assert_eq!(
        clear_audio_cache(&dirs, None, &HashSet::new(), &busy_audio, true, None),
        Err(ClearCacheError::Reconnecting)
    );

    let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::default());
    assert_eq!(
        mgr.clear_audio_cache_checked(None, &HashSet::new(), true, None),
        Err(ClearCacheError::Reconnecting)
    );
}

#[test]
fn unified_art_path_legacy_covers_migration_upstream_buckets_and_webos_default_quota() {
    let sb = TempSandbox::new("upstream-parity");
    let dirs = sb.dirs();

    // Unified artwork path agreement:
    assert_eq!(webos_paths::image_cache_dir(&dirs), dirs.art_cache_dir());
    assert_eq!(webos_paths::art_cache_dir(&dirs), dirs.art_cache_dir());
    assert_eq!(
        webos_paths::image_cache_dir_from_cache_root(&dirs.cache),
        dirs.art_cache_dir()
    );

    // Legacy `<cache>/covers` migration moves files into `<cache>/art`:
    let legacy = webos_paths::legacy_covers_cache_dir(&dirs);
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("album.rgba"), [0x77; 40]).unwrap();
    let migrated = webos_paths::migrate_legacy_covers_cache(&dirs).unwrap();
    assert_eq!(migrated, 1);
    assert!(dirs.art_cache_dir().join("album.rgba").exists());
    assert!(!legacy.exists());

    // Upstream 3-bucket parity: [art_cache_dir, audio_cache_dir, history_file]
    fs::create_dir_all(dirs.audio_cache_dir()).unwrap();
    fs::write(dirs.audio_cache_dir().join("track"), [0x88; 90]).unwrap();
    fs::create_dir_all(&dirs.state).unwrap();
    fs::write(dirs.history_file(), br#"[{"id":"1"}]"#).unwrap();

    let buckets = measure_upstream_buckets(&dirs);
    assert_eq!(
        buckets,
        UpstreamStorageBuckets {
            art_cache: StorageSize::Bytes(40),
            audio_cache: StorageSize::Bytes(90),
            play_history: StorageSize::Bytes(12),
        }
    );
    assert_eq!(buckets.total_bytes(), Some(142));

    let mut tracker = StorageUsageTracker::new();
    tracker.refresh_blocking(&dirs);
    assert_eq!(tracker.upstream_buckets(), buckets);

    let cleared_hist = clear_play_history(&dirs, Some(&mut tracker)).unwrap();
    assert_eq!(cleared_hist.bytes_cleared, 12);
    assert_eq!(cleared_hist.files_removed, 1);
    assert!(!dirs.history_file().exists());
    assert_eq!(
        tracker.upstream_buckets().play_history,
        StorageSize::Checking
    );

    // webOS default audio_cache_mb in Settings must be 128 MiB:
    let settings = spotifast::settings::Settings::default();
    assert_eq!(settings.audio_cache_mb, 128);
}
