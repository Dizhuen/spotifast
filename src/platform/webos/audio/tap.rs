//! Lock-free mono f32 visualizer audio tap.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use super::{DEFAULT_TAP_CAPACITY, default_audio_bus};

pub(super) fn shared_audio_tap_ref() -> &'static Arc<AudioTap> {
    static TAP: OnceLock<Arc<AudioTap>> = OnceLock::new();
    TAP.get_or_init(|| Arc::new(AudioTap::new()))
}

pub fn shared_audio_tap() -> Arc<AudioTap> {
    Arc::clone(shared_audio_tap_ref())
}

pub fn set_visualizer_active(active: bool) {
    default_audio_bus()
        .visualizer_active
        .store(active, Ordering::Relaxed);
}

pub fn is_visualizer_active() -> bool {
    default_audio_bus()
        .visualizer_active
        .load(Ordering::Relaxed)
}

/// Wait-free, non-blocking audio tap for optional downstream spectrum/visualizer
/// consumers (matching upstream `src/vis.rs` concept without any mutex contention).
pub struct AudioTap {
    samples: Box<[AtomicU32]>,
    capacity: usize,
    mask: u64,
    write_pos: AtomicU64,
    valid_start: AtomicU64,
}

impl std::fmt::Debug for AudioTap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioTap")
            .field("capacity", &self.capacity)
            .field("len", &self.len())
            .finish()
    }
}

impl Default for AudioTap {
    fn default() -> Self {
        Self::new_inner(DEFAULT_TAP_CAPACITY)
    }
}

impl AudioTap {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn with_capacity(requested_capacity: usize) -> Arc<Self> {
        Arc::new(Self::new_inner(requested_capacity))
    }

    fn new_inner(requested_capacity: usize) -> Self {
        let capacity = requested_capacity.max(64).next_power_of_two();
        let samples: Vec<AtomicU32> = (0..capacity).map(|_| AtomicU32::new(0)).collect();
        Self {
            samples: samples.into_boxed_slice(),
            capacity,
            mask: (capacity - 1) as u64,
            write_pos: AtomicU64::new(0),
            valid_start: AtomicU64::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        let w = self.write_pos.load(Ordering::Acquire);
        let start = self.valid_start.load(Ordering::Acquire);
        w.wrapping_sub(start).min(self.capacity as u64) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Wait-free push of interleaved stereo `i16` samples mixed down to mono.
    /// Called from the real-time SDL2 consumer callback so MilkDrop stays sample-accurate
    /// with speaker output (zero 200–3000 ms producer-side lead).
    pub fn push_stereo_i16(&self, interleaved: &[i16]) {
        const INV_TWO_I16: f32 = 1.0 / (2.0 * 32_768.0);
        let mut w = self.write_pos.load(Ordering::Relaxed);
        for frame in interleaved.as_chunks::<2>().0 {
            let mono = (f32::from(frame[0]) + f32::from(frame[1])) * INV_TWO_I16;
            self.samples[(w & self.mask) as usize].store(mono.to_bits(), Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write_pos.store(w, Ordering::Release);
    }

    /// Wait-free push of interleaved stereo `f32` samples mixed down to mono.
    pub fn push_stereo_f32(&self, interleaved: &[f32], gain: f32) {
        let mut w = self.write_pos.load(Ordering::Relaxed);
        for frame in interleaved.as_chunks::<2>().0 {
            let mono = (frame[0] + frame[1]) * 0.5 * gain;
            self.samples[(w & self.mask) as usize].store(mono.to_bits(), Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write_pos.store(w, Ordering::Release);
    }

    /// Wait-free push of interleaved stereo `f64` samples (matching upstream `vis::AudioTap::push`).
    pub fn push_stereo_f64(&self, interleaved: &[f64], gain: f32) {
        let mut w = self.write_pos.load(Ordering::Relaxed);
        for frame in interleaved.as_chunks::<2>().0 {
            let mono = ((frame[0] + frame[1]) * 0.5) as f32 * gain;
            self.samples[(w & self.mask) as usize].store(mono.to_bits(), Ordering::Relaxed);
            w = w.wrapping_add(1);
        }
        self.write_pos.store(w, Ordering::Release);
    }

    /// Zero-allocation read of `dst.len()` mono samples ending `offset` samples
    /// before the newest, left-padded with silence when fewer samples are buffered.
    pub fn window_into(&self, dst: &mut [f32], offset: usize) {
        let count = dst.len();
        if count == 0 {
            return;
        }
        let w = self.write_pos.load(Ordering::Acquire);
        let start = self.valid_start.load(Ordering::Acquire);
        let available = w.wrapping_sub(start).min(self.capacity as u64) as usize;
        let end = available.saturating_sub(offset);
        let take_start = end.saturating_sub(count);
        let taken = end - take_start;
        let pad = count - taken;
        if pad > 0 {
            dst[..pad].fill(0.0);
        }
        let base = w
            .wrapping_sub(available as u64)
            .wrapping_add(take_start as u64);
        for (i, slot) in dst[pad..].iter_mut().enumerate() {
            let idx = (base.wrapping_add(i as u64) & self.mask) as usize;
            let bits = self.samples[idx].load(Ordering::Relaxed);
            *slot = f32::from_bits(bits);
        }
    }

    /// Returns `count` mono samples ending `lag` samples before the newest,
    /// left-padded with silence when fewer samples are buffered.
    pub fn window(&self, count: usize, lag: usize) -> Vec<f32> {
        let mut out = vec![0.0_f32; count];
        self.window_into(&mut out, lag);
        out
    }

    /// Wait-free clear of buffered tap history.
    pub fn clear(&self) {
        let w = self.write_pos.load(Ordering::Acquire);
        self.valid_start.store(w, Ordering::Release);
    }
}
