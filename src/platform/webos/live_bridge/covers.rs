//! Background cover-art fetcher, disk cache, and bounded tracklist cache.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use super::types::LiveTrackItem;
use super::*;
use egui::ColorImage;
use image::imageops::FilterType;
use sha1::{Digest, Sha1};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn normalize_spotify_image_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        return Some(trimmed.to_string());
    }
    if let Some(id) = trimmed.strip_prefix("spotify:image:") {
        return Some(format!("https://i.scdn.co/image/{id}"));
    }
    if let Some(id) = trimmed.strip_prefix("spotify:mosaic:") {
        let compact: String = id.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        if compact.len() >= 40 {
            return Some(format!("https://mosaic.scdn.co/640/{compact}"));
        }
        return None;
    }
    None
}

// Background worker managing live Spotify API reads and playback on webOS 3.5.

#[derive(Default)]
pub(super) struct BoundedTracklistCache {
    pub(super) entries: HashMap<String, Arc<Vec<LiveTrackItem>>>,
    order: VecDeque<String>,
}

impl BoundedTracklistCache {
    pub(super) fn get(&self, key: &str) -> Option<Arc<Vec<LiveTrackItem>>> {
        self.entries.get(key).cloned()
    }

    pub(super) fn insert(&mut self, key: String, val: Arc<Vec<LiveTrackItem>>) {
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= MAX_TRACKLIST_CACHE_ENTRIES {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                } else {
                    break;
                }
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, val);
    }

    pub(super) fn invalidate(&mut self, key: &str) {
        self.entries.remove(key);
        self.order.retain(|k| k != key);
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_cover_worker(
    rt: Arc<tokio::runtime::Runtime>,
    http: reqwest::Client,
    covers_dir: PathBuf,
    cover_rx: mpsc::Receiver<(String, bool)>,
    decoded_covers: Arc<Mutex<Vec<DecodedCoverEntry>>>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    shutdown: Arc<AtomicBool>,
    fail_counts: Arc<Mutex<HashMap<String, u8>>>,
) {
    let _ = std::fs::create_dir_all(&covers_dir);
    let sem = Arc::new(tokio::sync::Semaphore::new(4));
    let in_flight = Arc::new(Mutex::new(HashSet::<(String, bool)>::new()));

    // Block cleanly on `cover_rx.recv()` with zero idle polling; Drop closes `cover_tx`.
    while let Ok((raw_url, high_res)) = cover_rx.recv() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Some(fetch_url) = normalize_spotify_image_url(&raw_url) else {
            continue;
        };
        let key = (raw_url.clone(), high_res);
        {
            let fc = fail_counts.lock().unwrap_or_else(|e| e.into_inner());
            if fc.get(&raw_url).copied().unwrap_or(0) >= 2 {
                continue;
            }
        }
        {
            let mut inf = in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if !inf.insert(key.clone()) {
                continue;
            }
        }

        let http_c = http.clone();
        let dir_c = covers_dir.clone();
        let decoded_c = Arc::clone(&decoded_covers);
        let on_change_c = on_change.clone();
        let sem_c = Arc::clone(&sem);
        let in_flight_c = Arc::clone(&in_flight);
        let fail_c = Arc::clone(&fail_counts);

        rt.spawn(async move {
            let _permit = sem_c.acquire().await;
            let res = load_or_fetch_cover(&http_c, &dir_c, &fetch_url, high_res).await;
            in_flight_c
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&key);
            if let Some((img, colors)) = res {
                {
                    let mut g = decoded_c.lock().unwrap_or_else(|e| e.into_inner());
                    g.push((raw_url, img, colors));
                }
                if let Some(ref cb) = on_change_c {
                    cb();
                }
            } else {
                let mut fc = fail_c.lock().unwrap_or_else(|e| e.into_inner());
                if fc.len() >= MAX_COVER_FAIL_COUNTS && !fc.contains_key(&raw_url) {
                    fc.clear();
                }
                *fc.entry(raw_url).or_insert(0) += 1;
            }
        });
    }
}

pub(super) fn cover_cache_path(covers_dir: &Path, url: &str, high_res: bool) -> PathBuf {
    let hash = Sha1::digest(url.as_bytes());
    let mut hex = String::with_capacity(40);
    for b in hash {
        use std::fmt::Write;
        let _ = write!(hex, "{b:02x}");
    }
    if high_res {
        covers_dir.join(format!("{hex}_hq640.rgba"))
    } else {
        covers_dir.join(format!("{hex}.rgba"))
    }
}

async fn load_or_fetch_cover(
    http: &reqwest::Client,
    covers_dir: &Path,
    url: &str,
    high_res: bool,
) -> Option<(ColorImage, [[u8; 3]; 2])> {
    let path = cover_cache_path(covers_dir, url, high_res);
    if let Ok(bytes) = tokio::fs::read(&path).await
        && bytes.len() >= 8
    {
        let w = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let h = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        let expected = 8 + w.saturating_mul(h).saturating_mul(4);
        if w > 0
            && h > 0
            && bytes.len() == expected
            && let Ok(Some(res)) = tokio::task::spawn_blocking(move || {
                let img = ColorImage::from_rgba_unmultiplied([w, h], &bytes[8..]);
                let colors = crate::platform::webos::tv_ui::extract_cover_gradient_colors(&img);
                Some((img, colors))
            })
            .await
        {
            return Some(res);
        }
    }

    // When fetching high-res cover art for the active track, upgrade Spotify 64px/300px CDN
    // hashes (`ab67616d00004851` / `ab67616d00001e02`) to native 640x640 (`ab67616d0000b273`)
    // with seamless fallback to the original URL if the CDN does not carry the 640px variant.
    let upgraded_hq_url = if high_res {
        if url.contains("i.scdn.co/image/ab67616d00001e02") {
            Some(url.replacen("ab67616d00001e02", "ab67616d0000b273", 1))
        } else if url.contains("i.scdn.co/image/ab67616d00004851") {
            Some(url.replacen("ab67616d00004851", "ab67616d0000b273", 1))
        } else {
            None
        }
    } else {
        None
    };

    let mut raw_bytes = None;
    if let Some(ref hq_url) = upgraded_hq_url
        && let Ok(resp) = http
            .get(hq_url)
            .timeout(Duration::from_secs(12))
            .send()
            .await
        && resp.status().is_success()
        && let Ok(bytes) = resp.bytes().await
    {
        raw_bytes = Some(bytes);
    }
    let raw = match raw_bytes {
        Some(b) => b,
        None => {
            let resp = http
                .get(url)
                .timeout(Duration::from_secs(12))
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            resp.bytes().await.ok()?
        }
    };
    let max_side = if high_res {
        COVER_HQ_MAX_SIDE
    } else {
        COVER_MAX_SIDE
    };
    let filter = if high_res {
        FilterType::Lanczos3
    } else {
        FilterType::Triangle
    };
    let tmp_path = path.with_extension("rgba.tmp");
    let final_path = path;
    let (img, colors) =
        tokio::task::spawn_blocking(move || -> Option<(ColorImage, [[u8; 3]; 2])> {
            let dyn_img = image::load_from_memory(&raw).ok()?;
            let resized = if dyn_img.width() > max_side || dyn_img.height() > max_side {
                dyn_img.resize(max_side, max_side, filter)
            } else {
                dyn_img
            };
            let rgba = resized.to_rgba8();
            let (w, h) = rgba.dimensions();
            let pixels = rgba.into_raw();
            // Atomic cover cache write directly from `pixels` without allocating a duplicate
            // 1.64 MB `Vec<u8>` buffer (saves peak RAM on LG LJ615V).
            if let Ok(mut f) = std::fs::File::create(&tmp_path) {
                use std::io::Write;
                if f.write_all(&w.to_le_bytes()).is_ok()
                    && f.write_all(&h.to_le_bytes()).is_ok()
                    && f.write_all(&pixels).is_ok()
                {
                    let _ = std::fs::rename(&tmp_path, &final_path);
                } else {
                    let _ = std::fs::remove_file(&tmp_path);
                }
            }
            let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &pixels);
            let colors = crate::platform::webos::tv_ui::extract_cover_gradient_colors(&img);
            Some((img, colors))
        })
        .await
        .ok()??;

    Some((img, colors))
}
