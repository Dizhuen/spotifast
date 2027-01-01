use super::*;
use librespot_core::FileId;
use std::io;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::mpsc;
use std::time::SystemTime;

struct TestSandbox {
    root: PathBuf,
}

impl TestSandbox {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "spotifast-webos-sc-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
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

impl Drop for TestSandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write_with_mtime(path: &Path, bytes: &[u8], secs_since_epoch: u64) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let file = std::fs::File::create(path).unwrap();
    std::io::Write::write_all(&mut &file, bytes).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs_since_epoch))
        .unwrap();
}

#[test]
fn quota_policy_clamps_to_webos_tv_bounds() {
    assert_eq!(
        CacheQuotaPolicy::default().quota_mb(),
        WEBOS_DEFAULT_AUDIO_CACHE_MB
    );
    assert_eq!(
        CacheQuotaPolicy::from_settings(true, 16).quota_mb(),
        MIN_AUDIO_CACHE_MB
    );
    assert_eq!(
        CacheQuotaPolicy::from_settings(true, 4096).quota_mb(),
        WEBOS_MAX_AUDIO_CACHE_MB
    );
    assert!(!CacheQuotaPolicy::disabled().enabled);
}

#[test]
fn format_bytes_matches_upstream_decimal_boundaries() {
    for (bytes, expected) in [
        (0, "0 B"),
        (2, "2 B"),
        (999, "999 B"),
        (1_000, "1.0 kB"),
        (1_500, "1.5 kB"),
        (999_999, "1.0 MB"),
        (64_000_000, "64.0 MB"),
        (1_200_000_000, "1.2 GB"),
        (u64::MAX, "18.4 EB"),
    ] {
        assert_eq!(format_bytes(bytes), expected);
    }
}

#[test]
fn measure_counts_nested_fanout_dirs_and_handles_missing_and_empty() {
    let sb = TestSandbox::new("measure");
    let dirs = sb.dirs();
    let snap_missing = measure_storage_snapshot(&dirs);
    assert_eq!(snap_missing.audio_cache, StorageSize::Bytes(0));
    assert_eq!(snap_missing.image_cache, StorageSize::Bytes(0));
    assert_eq!(snap_missing.app_data, StorageSize::Bytes(0));

    let audio = dirs.audio_cache_dir();
    std::fs::create_dir_all(audio.join("ab")).unwrap();
    std::fs::create_dir_all(audio.join("cd")).unwrap();
    std::fs::write(audio.join("ab/01"), [1; 100]).unwrap();
    std::fs::write(audio.join("cd/02"), [2; 250]).unwrap();
    std::fs::create_dir_all(audio.join("empty")).unwrap();

    let art = paths::image_cache_dir(&dirs);
    std::fs::create_dir_all(&art).unwrap();
    std::fs::write(art.join("cover.jpg"), [3; 50]).unwrap();

    std::fs::create_dir_all(&dirs.state).unwrap();
    std::fs::write(dirs.state.join("settings.json"), [4; 75]).unwrap();

    let snap = measure_storage_snapshot(&dirs);
    assert_eq!(snap.audio_cache, StorageSize::Bytes(350));
    assert_eq!(snap.image_cache, StorageSize::Bytes(50));
    // `dirs.config == dirs.state` on webOS: must NOT double-count!
    assert_eq!(snap.app_data, StorageSize::Bytes(75));
    assert_eq!(snap.total_bytes(), Some(475));
}

#[cfg(unix)]
#[test]
fn measure_skips_symlinks_and_avoids_loops() {
    use std::os::unix::fs::symlink;
    let sb = TestSandbox::new("symlink");
    let root = sb.root.join("cache/audio");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("real"), [9; 42]).unwrap();
    symlink(root.join("real"), root.join("alias")).unwrap();
    symlink(&root, root.join("loop")).unwrap();
    symlink(root.join("does-not-exist"), root.join("dangling")).unwrap();

    assert_eq!(measure_path(&root, true).unwrap(), 42);
    assert_eq!(measure_path(&root.join("alias"), true).unwrap(), 0);
    assert_eq!(measure_path(&root.join("loop"), true).unwrap(), 0);
}

#[test]
fn tracker_invalidation_discards_stale_in_flight_scan() {
    let sb = TestSandbox::new("invalidation");
    let dirs = sb.dirs();
    let (tx, rx) = mpsc::channel();

    let mut tracker = StorageUsageTracker::new();
    let gen0 = tracker.attach_pending_scan(rx);
    let gen1 = tracker.invalidate();
    assert_ne!(gen0, gen1);
    assert_eq!(tracker.snapshot(), StorageSnapshot::checking());

    // Stale pre-clear result arrives after invalidate(): MUST be discarded.
    tx.send(StorageSnapshot {
        audio_cache: StorageSize::Bytes(9_999_999),
        image_cache: StorageSize::Bytes(1_234),
        app_data: StorageSize::Bytes(567),
    })
    .unwrap();

    assert!(!tracker.poll());
    assert_eq!(tracker.snapshot(), StorageSnapshot::checking());
    assert!(!tracker.is_scanning());

    // Subsequent refresh measures actual post-clear state (0 B).
    let fresh = tracker.refresh_blocking(&dirs);
    assert_eq!(fresh.audio_cache, StorageSize::Bytes(0));
}

#[test]
fn lru_eviction_deletes_oldest_spares_protected_and_prunes_empty_dirs_offline() {
    let sb = TestSandbox::new("lru");
    let dirs = sb.dirs();
    let audio = dirs.audio_cache_dir();

    let oldest = audio.join("aa/oldest");
    let protected = audio.join("bb/active_track");
    let middle = audio.join("cc/middle");
    let newest = audio.join("dd/newest");

    write_with_mtime(&oldest, &[1; 100], 1_000);
    write_with_mtime(&protected, &[2; 100], 2_000);
    write_with_mtime(&middle, &[3; 100], 3_000);
    write_with_mtime(&newest, &[4; 100], 4_000);

    let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::with_exact_bytes(200));
    let mut protected_set = HashSet::new();
    protected_set.insert(protected.clone());

    let report = mgr
        .enforce_quota_with_protected(None, &protected_set)
        .unwrap();
    assert_eq!(report.bytes_before, 400);
    assert_eq!(report.bytes_after, 200);
    assert_eq!(report.bytes_evicted, 200);
    assert_eq!(report.files_evicted, 2);
    assert_eq!(report.files_protected_skipped, 1);
    assert!(report.quota_satisfied);
    assert_eq!(report.empty_dirs_pruned, 2);

    assert!(!oldest.exists());
    assert!(!middle.exists());
    assert!(protected.exists());
    assert!(newest.exists());
    assert!(!audio.join("aa").exists());
    assert!(!audio.join("cc").exists());
    assert!(audio.exists(), "cache root must remain intact");
}

#[test]
fn lru_eviction_with_live_librespot_cache_preserves_accounting_and_buckets() {
    let sb = TestSandbox::new("lru-live");
    let dirs = sb.dirs();
    let mgr = AudioCacheManager::new(dirs.clone(), CacheQuotaPolicy::with_exact_bytes(100));
    let cache = mgr.make_librespot_cache().unwrap().unwrap();

    let id1 = FileId::from_raw(&[0x11; 20]);
    let id2 = FileId::from_raw(&[0x22; 20]);
    cache.save_file(id1, &mut Cursor::new([1; 40])).unwrap();
    cache.save_file(id2, &mut Cursor::new([2; 40])).unwrap();

    // Set explicit mtimes so id1 is deterministically older than id2.
    let p1 = cache.file_path(id1).unwrap();
    let p2 = cache.file_path(id2).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&p1)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_000))
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&p2)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(2_000))
        .unwrap();

    // Tighten policy to 50 B and enforce with live cache handle.
    let mut tight_mgr = mgr;
    tight_mgr.set_policy(CacheQuotaPolicy::with_exact_bytes(50));
    let report = tight_mgr.enforce_quota(Some(&cache)).unwrap();
    assert_eq!(report.files_evicted, 1);
    assert_eq!(report.bytes_evicted, 40);
    assert_eq!(
        report.empty_dirs_pruned, 0,
        "bucket dirs must not be pruned while live Cache exists"
    );
    assert!(!p1.exists());
    assert!(p1.parent().unwrap().exists(), "bucket dir stays intact");
    assert!(p2.exists());

    // Subsequent save into the live cache MUST succeed without NotFound errors.
    let id3 = FileId::from_raw(&[0x33; 20]);
    cache.save_file(id3, &mut Cursor::new([3; 60])).unwrap();
    assert!(cache.file_path(id3).unwrap().exists());
}

#[test]
fn disabled_audio_cache_still_persists_volume_in_librespot_cache() {
    let sb = TestSandbox::new("disabled-vol");
    let dirs = sb.dirs();
    let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::disabled());
    let cache = mgr
        .make_librespot_cache()
        .unwrap()
        .expect("disabled audio cache must still open volume Cache");

    cache.save_volume(32_768);
    assert_eq!(cache.volume(), Some(32_768));
    assert!(cache.file_path(FileId::from_raw(&[0x44; 20])).is_none());
}

#[cfg(unix)]
#[test]
fn write_cache_file_refuses_symlinked_bucket_escape() {
    use std::os::unix::fs::symlink;
    let sb = TestSandbox::new("symlink-escape");
    let dirs = sb.dirs();
    let outside = sb.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let audio = dirs.audio_cache_dir();
    std::fs::create_dir_all(&audio).unwrap();
    symlink(&outside, audio.join("ab")).unwrap();

    let mgr = AudioCacheManager::new(dirs, CacheQuotaPolicy::with_exact_bytes(1024));
    let err = mgr
        .write_cache_file_with_enospc_recovery(
            Path::new("ab/escaped_file"),
            b"malicious",
            None,
            &HashSet::new(),
        )
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    assert!(!outside.join("escaped_file").exists());
}

#[test]
fn clear_audio_cache_guards_against_unsafe_paths_and_double_clear() {
    let sb = TestSandbox::new("guards");
    let dirs = sb.dirs();
    std::fs::create_dir_all(dirs.credentials_dir()).unwrap();
    std::fs::write(dirs.credentials_dir().join("token"), b"secret").unwrap();
    std::fs::write(dirs.config.join("settings.json"), b"{}").unwrap();

    let empty = HashSet::new();
    for bad in [
        PathBuf::from("/"),
        PathBuf::from("/usr/lib"),
        dirs.config.clone(),
        dirs.credentials_dir(),
        dirs.cache.join("credentials"),
    ] {
        assert!(
            matches!(
                clear_cache_dir_checked(&bad, &dirs, &empty),
                Err(ClearCacheError::UnsafePath(_))
            ),
            "expected UnsafePath for {}",
            bad.display()
        );
    }

    // Nested cache inside state MUST still allow clearing `dirs.audio_cache_dir()`.
    let nested_dirs = AppDirs {
        config: sb.root.join("nested_state"),
        state: sb.root.join("nested_state"),
        cache: sb.root.join("nested_state/cache"),
    };
    std::fs::create_dir_all(nested_dirs.audio_cache_dir()).unwrap();
    std::fs::write(nested_dirs.audio_cache_dir().join("song"), [1; 16]).unwrap();
    let busy = AtomicBool::new(false);
    let cleared = clear_audio_cache(&nested_dirs, None, &empty, &busy, false, None).unwrap();
    assert_eq!(cleared.bytes_cleared, 16);

    // Concurrent double-clear race guard:
    let busy = AtomicBool::new(true);
    assert_eq!(
        clear_audio_cache(&dirs, None, &empty, &busy, false, None),
        Err(ClearCacheError::AlreadyInProgress)
    );
    assert!(dirs.credentials_dir().join("token").exists());
    assert!(dirs.config.join("settings.json").exists());
}

#[test]
fn storage_paths_view_populates_all_rows_and_quota() {
    let sb = TestSandbox::new("view");
    let dirs = sb.dirs();
    let policy = CacheQuotaPolicy::with_mb(128);
    let snap = StorageSnapshot {
        audio_cache: StorageSize::Bytes(64_000_000),
        image_cache: StorageSize::Bytes(1_500_000),
        app_data: StorageSize::Bytes(25_000),
    };
    let local_music = sb.root.join("usb_music");
    let view = StoragePathsView::from_dirs(&dirs, Some(&local_music), policy, snap);

    assert_eq!(view.rows.len(), 7);
    let audio = view.row(StoragePathKind::AudioCache).unwrap();
    assert_eq!(audio.size_display, "64.0 MB");
    assert_eq!(audio.quota_bytes, Some(128 * BYTES_PER_MIB));
    assert!(audio.clearable);

    let art = view.row(StoragePathKind::ImageCache).unwrap();
    assert_eq!(art.size_display, "1.5 MB");
    assert!(art.clearable);

    let app_data = view.row(StoragePathKind::AppData).unwrap();
    assert_eq!(app_data.size_display, "25.0 kB");
    assert!(!app_data.clearable);

    let local = view.row(StoragePathKind::LocalFiles).unwrap();
    assert_eq!(local.path, local_music);
    assert!(!local.clearable);
}
