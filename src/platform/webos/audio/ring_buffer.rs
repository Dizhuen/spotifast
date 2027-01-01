//! Lock-free SPSC PCM ring buffer with cache-line padding and RT Q15 scaling.

use std::cell::UnsafeCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::envelopes::RtAudioState;
use super::{AudioRuntimeBus, DEFAULT_RING_CAPACITY, WEBOS_CHANNELS, default_audio_bus};

#[repr(align(64))]
struct CachePadded<T>(T);

impl<T> std::ops::Deref for CachePadded<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        &self.0
    }
}

struct SpscRingInner {
    buf: UnsafeCell<Box<[i16]>>,
    capacity: usize,
    bus: Arc<AudioRuntimeBus>,
    mask: usize,
    channels: AtomicUsize,
    /// Consumer-owned cache line (`drain_into` / `drain_into_with_rt`).
    read_pos: CachePadded<AtomicUsize>,
    consumed_flush_generation: AtomicU64,
    played_frames: AtomicU64,
    /// Monotonic consumer stream frame position (`played_frames` + flushed frames),
    /// matching producer `written_frames` one-to-one even across seeks/flushes.
    stream_read_frames: AtomicU64,
    underrun_callbacks: AtomicU64,
    /// Producer-owned cache line (`push_s16` / `request_flush`).
    write_pos: CachePadded<AtomicUsize>,
    flush_target_pos: AtomicUsize,
    flush_generation: AtomicU64,
    written_frames: AtomicU64,
    dropped_samples: AtomicU64,
}

unsafe impl Send for SpscRingInner {}
unsafe impl Sync for SpscRingInner {}

/// Lock-free single-producer single-consumer ring buffer for `s16le` audio samples.
///
/// The producer (`librespot` decoder thread) calls [`Self::push_s16`] and
/// [`Self::request_flush`], while the consumer (real-time SDL2 audio callback)
/// calls [`Self::drain_into`] / [`Self::drain_into_with_rt`] without any mutex,
/// allocation, or syscall. The producer never mutates `read_pos`.
#[derive(Clone)]
pub struct AudioRingBuffer {
    inner: Arc<SpscRingInner>,
}

impl Default for AudioRingBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioRingBuffer {
    pub fn bus(&self) -> &Arc<AudioRuntimeBus> {
        &self.inner.bus
    }

    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_RING_CAPACITY)
    }

    /// Creates a ring buffer whose capacity is rounded up to a power of two (minimum 2),
    /// bound to the process-wide default [`AudioRuntimeBus`].
    pub fn with_capacity(requested_capacity: usize) -> Self {
        Self::with_capacity_and_bus(requested_capacity, Arc::clone(default_audio_bus()))
    }

    /// Creates a ring buffer bound to a specific [`AudioRuntimeBus`].
    pub fn with_capacity_and_bus(requested_capacity: usize, bus: Arc<AudioRuntimeBus>) -> Self {
        let capacity = requested_capacity.max(2).next_power_of_two();
        Self {
            inner: Arc::new(SpscRingInner {
                buf: UnsafeCell::new(vec![0_i16; capacity].into_boxed_slice()),
                capacity,
                bus,
                mask: capacity - 1,
                channels: AtomicUsize::new(WEBOS_CHANNELS),
                read_pos: CachePadded(AtomicUsize::new(0)),
                write_pos: CachePadded(AtomicUsize::new(0)),
                flush_target_pos: AtomicUsize::new(0),
                flush_generation: AtomicU64::new(0),
                consumed_flush_generation: AtomicU64::new(0),
                written_frames: AtomicU64::new(0),
                played_frames: AtomicU64::new(0),
                stream_read_frames: AtomicU64::new(0),
                underrun_callbacks: AtomicU64::new(0),
                dropped_samples: AtomicU64::new(0),
            }),
        }
    }

    pub fn set_channels(&self, channels: usize) {
        self.inner
            .channels
            .store(channels.max(1), Ordering::Release);
    }

    pub fn channels(&self) -> usize {
        self.inner.channels.load(Ordering::Acquire).max(1)
    }

    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }

    /// Logical number of unplayed samples queued (excluding samples invalidated by
    /// a pending atomic flush, while preserving post-flush samples).
    pub fn len(&self) -> usize {
        let r = self.inner.read_pos.load(Ordering::Acquire);
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let flush_gen = self.inner.flush_generation.load(Ordering::Acquire);
        let consumed_gen = self.inner.consumed_flush_generation.load(Ordering::Acquire);
        let effective_r = if flush_gen != consumed_gen {
            let target = self.inner.flush_target_pos.load(Ordering::Acquire);
            if target.wrapping_sub(r) <= w.wrapping_sub(r) {
                target
            } else {
                r
            }
        } else {
            r
        };
        w.wrapping_sub(effective_r)
    }

    /// Physical free capacity available to the producer without overwriting slots
    /// the consumer may still be reading.
    pub fn free_space(&self) -> usize {
        let r = self.inner.read_pos.load(Ordering::Acquire);
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let physical_used = w.wrapping_sub(r);
        self.inner.capacity.saturating_sub(physical_used)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn flush_generation(&self) -> u64 {
        self.inner.flush_generation.load(Ordering::Acquire)
    }

    pub fn consumed_flush_generation(&self) -> u64 {
        self.inner.consumed_flush_generation.load(Ordering::Acquire)
    }

    pub fn written_frames(&self) -> u64 {
        self.inner.written_frames.load(Ordering::Acquire)
    }

    pub fn played_frames(&self) -> u64 {
        self.inner.played_frames.load(Ordering::Acquire)
    }

    pub fn underrun_callbacks(&self) -> u64 {
        self.inner.underrun_callbacks.load(Ordering::Relaxed)
    }

    pub fn dropped_samples(&self) -> u64 {
        self.inner.dropped_samples.load(Ordering::Relaxed)
    }

    /// Non-blocking SPSC write from the producer thread. Returns the number of
    /// samples written; any excess samples are dropped and counted.
    pub fn push_s16(&self, samples: &[i16]) -> usize {
        let r = self.inner.read_pos.load(Ordering::Acquire);
        let w = self.inner.write_pos.load(Ordering::Relaxed);
        let used = w.wrapping_sub(r);
        let free = self.inner.capacity.saturating_sub(used);
        let to_write = samples.len().min(free);

        if to_write < samples.len() {
            let dropped = (samples.len() - to_write) as u64;
            self.inner
                .dropped_samples
                .fetch_add(dropped, Ordering::Relaxed);
        }

        if to_write > 0 {
            let start = w & self.inner.mask;
            let first = to_write.min(self.inner.capacity - start);
            let second = to_write - first;
            // SAFETY: Single producer owns `[w .. w + to_write]` exclusively;
            // the consumer only reads `[r .. w]` and `to_write <= free`.
            unsafe {
                let buf = &mut *self.inner.buf.get();
                buf[start..start + first].copy_from_slice(&samples[..first]);
                if second > 0 {
                    buf[..second].copy_from_slice(&samples[first..to_write]);
                }
            }
            self.inner
                .write_pos
                .store(w.wrapping_add(to_write), Ordering::Release);
            let ch = self.inner.channels.load(Ordering::Relaxed).max(1);
            let frames = if ch == 2 {
                to_write >> 1
            } else {
                to_write / ch
            };
            self.inner
                .written_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            let new_used = w.wrapping_add(to_write).wrapping_sub(r);
            self.inner
                .bus
                .ring_buffered_ms
                .store((new_used / 96) as u32, Ordering::Relaxed);
        }

        to_write
    }

    /// Lock-free SPSC read from the SDL2 audio callback. Applies any pending
    /// atomic flush without racing the producer, zero-fills the tail on underflow,
    /// and updates `played_frames` and `underrun_callbacks`.
    ///
    /// Real-time safe: zero locks, zero allocations, zero syscalls, zero panics.
    pub fn drain_into(&self, out: &mut [i16]) {
        let _ = self.drain_into_raw(out);
    }

    fn drain_into_raw(&self, out: &mut [i16]) -> usize {
        if out.is_empty() {
            return 0;
        }

        let flush_gen = self.inner.flush_generation.load(Ordering::Acquire);
        let consumed_gen = self.inner.consumed_flush_generation.load(Ordering::Relaxed);
        let mut r = self.inner.read_pos.load(Ordering::Relaxed);
        if flush_gen != consumed_gen {
            let target = self.inner.flush_target_pos.load(Ordering::Acquire);
            let skipped = target.wrapping_sub(r);
            if skipped <= self.inner.capacity {
                let ch = self.inner.channels.load(Ordering::Relaxed).max(1);
                let skipped_frames = if ch == 2 { skipped >> 1 } else { skipped / ch };
                self.inner
                    .stream_read_frames
                    .fetch_add(skipped_frames as u64, Ordering::Relaxed);
                r = target;
                self.inner.read_pos.store(r, Ordering::Release);
            }
            self.inner
                .consumed_flush_generation
                .store(flush_gen, Ordering::Release);
        }
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r);
        let to_read = out.len().min(avail);

        if to_read > 0 {
            let start = r & self.inner.mask;
            let first = to_read.min(self.inner.capacity - start);
            let second = to_read - first;
            // SAFETY: Single consumer owns `[r .. r + to_read]` exclusively;
            // `write_pos` Acquire load ensures all producer writes are visible.
            unsafe {
                let buf = &*self.inner.buf.get();
                out[..first].copy_from_slice(&buf[start..start + first]);
                if second > 0 {
                    out[first..to_read].copy_from_slice(&buf[..second]);
                }
            }
            self.inner
                .read_pos
                .store(r.wrapping_add(to_read), Ordering::Release);
            let ch = self.inner.channels.load(Ordering::Relaxed).max(1);
            let frames = if ch == 2 { to_read >> 1 } else { to_read / ch };
            self.inner
                .played_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            self.inner
                .stream_read_frames
                .fetch_add(frames as u64, Ordering::Relaxed);
            let remaining = avail.saturating_sub(to_read);
            self.inner
                .bus
                .ring_buffered_ms
                .store((remaining / 96) as u32, Ordering::Relaxed);
        }

        if to_read < out.len() {
            out[to_read..].fill(0);
            self.inner
                .underrun_callbacks
                .fetch_add(1, Ordering::Relaxed);
        }
        to_read
    }

    /// Real-time callback read that drains samples, applies underrun pop/click
    /// protection (short fade-out on partial underrun tail and short fade-in on
    /// recovery), and applies lock-free transport fade and ducking gain envelopes.
    ///
    /// Real-time safe: zero locks, zero allocations, zero syscalls, zero panics.
    pub fn drain_into_with_rt(&self, out: &mut [i16], rt: &RtAudioState) {
        let to_read = self.drain_into_raw(out);
        self.inner.bus.speaker_frame.store(
            self.inner.stream_read_frames.load(Ordering::Relaxed),
            Ordering::Release,
        );
        if out.is_empty() {
            return;
        }
        let ch = self.inner.channels.load(Ordering::Relaxed).max(1);
        let was_underrun = rt.underrun_active.load(Ordering::Relaxed);
        let is_underrun = to_read < out.len();

        if to_read == 0 {
            rt.underrun_active.store(true, Ordering::Relaxed);
        } else {
            let read_frames = to_read / ch;
            if was_underrun && read_frames > 0 {
                let fade_in_frames = read_frames.min(64);
                for frame_idx in 0..fade_in_frames {
                    let gain_q15 = (((frame_idx + 1) * 32_768) / fade_in_frames) as i32;
                    let base = frame_idx * ch;
                    for c in 0..ch {
                        out[base + c] = scale_i16_q15(out[base + c], gain_q15);
                    }
                }
            }
            if is_underrun && read_frames > 0 {
                let fade_out_frames = read_frames.min(64);
                let start_frame = read_frames - fade_out_frames;
                for k in 0..fade_out_frames {
                    let gain_q15 = (((fade_out_frames - 1 - k) * 32_768) / fade_out_frames) as i32;
                    let base = (start_frame + k) * ch;
                    for c in 0..ch {
                        out[base + c] = scale_i16_q15(out[base + c], gain_q15);
                    }
                }
                for sample in &mut out[read_frames * ch..to_read] {
                    *sample = 0;
                }
            }
            rt.underrun_active.store(is_underrun, Ordering::Relaxed);
        }

        // Hoist envelope atomics once per callback buffer (zero per-frame barriers).
        let mut fade = rt.transport_fade.begin_buffer_rt();
        let fade_init = fade.level;
        let mut duck = rt.ducking_gain.begin_buffer_rt();
        let duck_init = duck.level;

        if fade.is_stationary_unity() && duck.is_stationary_unity() {
            // Steady-state playback fast path: pure copy_from_slice, zero sample math.
            return;
        }
        if fade.is_stationary_silent() || duck.is_stationary_silent() {
            out.fill(0);
            let frame_count = if ch == 2 {
                out.len().div_ceil(2)
            } else {
                out.len()
            };
            if !fade.is_stationary() {
                fade.advance_frames(frame_count);
                rt.transport_fade.commit_buffer_rt(fade, fade_init);
            }
            if !duck.is_stationary() {
                duck.advance_frames(frame_count);
                rt.ducking_gain.commit_buffer_rt(duck, duck_init);
            }
            return;
        }
        if fade.is_stationary() && duck.is_stationary() {
            let gain_q15 = combine_gain_q15(fade.level, duck.level);
            if gain_q15 != 32_768 {
                for sample in out.iter_mut() {
                    *sample = scale_i16_q15(*sample, gain_q15);
                }
            }
            return;
        }

        if ch == 2 {
            let (frames, tail) = out.as_chunks_mut::<2>();
            for frame in frames {
                let gain_q15 = combine_gain_q15(fade.next_fixed(), duck.next_fixed());
                if gain_q15 != 32_768 {
                    frame[0] = scale_i16_q15(frame[0], gain_q15);
                    frame[1] = scale_i16_q15(frame[1], gain_q15);
                }
            }
            if !tail.is_empty() {
                let gain_q15 = combine_gain_q15(fade.next_fixed(), duck.next_fixed());
                if gain_q15 != 32_768 {
                    tail[0] = scale_i16_q15(tail[0], gain_q15);
                }
            }
        } else {
            for sample in out.iter_mut() {
                let gain_q15 = combine_gain_q15(fade.next_fixed(), duck.next_fixed());
                if gain_q15 != 32_768 {
                    *sample = scale_i16_q15(*sample, gain_q15);
                }
            }
        }

        rt.transport_fade.commit_buffer_rt(fade, fade_init);
        rt.ducking_gain.commit_buffer_rt(duck, duck_init);
    }

    /// Requests a lock-free atomic flush from any thread without ever mutating
    /// `read_pos`. Records the current `write_pos` as `flush_target_pos` so
    /// post-flush pushes are never wiped by `drain_into`.
    pub fn request_flush(&self) -> u64 {
        let target = self.inner.write_pos.load(Ordering::Acquire);
        self.inner.flush_target_pos.store(target, Ordering::Release);
        self.inner.flush_generation.fetch_add(1, Ordering::Release) + 1
    }

    /// Requests a safe lock-free flush (never mutates `read_pos` from the producer).
    pub fn clear(&self) {
        let _ = self.request_flush();
    }
}

/// Combines two `0..=GAIN_SCALE` (`1 << 24`) fixed-point gains into a Q15 (`0..=32768`) multiplier.
#[inline]
fn combine_gain_q15(a: u32, b: u32) -> i32 {
    (((u64::from(a) * u64::from(b)) >> 33) as i32).min(32_768)
}

/// Applies a Q15 (`0..=32768`) fixed-point gain to an `i16` sample without `f32`/`roundf`.
#[inline]
fn scale_i16_q15(sample: i16, gain_q15: i32) -> i16 {
    ((i32::from(sample) * gain_q15) >> 15) as i16
}
