//! LG webOS 3.5 audio output adapter over SDL2 Audio (`48 kHz`, `s16le`, stereo).
//!
//! Uses a lock-free SPSC ring buffer (`AudioRingBuffer`) between the `librespot`
//! decoder thread and the real-time SDL2 audio callback, resamples Spotify's
//! 44.1 kHz audio to 48 kHz via [`crate::resample::Resampler`], applies EQ and
//! look-ahead limiting, and calls `SDL_PauseAudioDevice(dev, 1)` when paused
//! to guarantee 0% CPU usage.

use std::cell::UnsafeCell;
use std::ffi::{CString, c_char, c_int, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use librespot_playback::audio_backend::{Sink, SinkError, SinkResult};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;

use crate::eq::{Processor as EqProcessor, SharedEq};
use crate::limiter::LimiterF32;
use crate::platform::webos::display;
use crate::resample::Resampler;

pub const SOURCE_SAMPLE_RATE: u32 = 44_100;
pub const WEBOS_SAMPLE_RATE: u32 = 48_000;
pub const WEBOS_CHANNELS: usize = 2;
pub const DEFAULT_BUFFER_SAMPLES: u16 = 1024;
pub const MIN_BUFFER_SAMPLES: u16 = 512;
pub const MAX_BUFFER_SAMPLES: u16 = 2048;

/// Default SPSC ring capacity in `i16` samples (`131_072` ≈ 1.365s at 48 kHz stereo).
pub const DEFAULT_RING_CAPACITY: usize = 131_072;

/// Target queue-ahead threshold (~200 ms at 48 kHz stereo = `19_200` samples).
pub const QUEUE_AHEAD_SAMPLES: usize = (WEBOS_SAMPLE_RATE as usize * WEBOS_CHANNELS * 200) / 1000;

/// Linear transport fade duration (10 ms at 48 kHz = 480 stereo frames).
const TRANSPORT_FADE_FRAMES: usize = (WEBOS_SAMPLE_RATE as usize * 10) / 1000;

const BACKPRESSURE_POLL_INTERVAL: Duration = Duration::from_millis(5);
const BACKPRESSURE_TIMEOUT: Duration = Duration::from_millis(250);

const SDL_INIT_AUDIO: u32 = 0x0000_0010;
const AUDIO_S16LSB: u16 = 0x8010;

#[repr(C)]
struct SdlAudioSpec {
    freq: c_int,
    format: u16,
    channels: u8,
    silence: u8,
    samples: u16,
    padding: u16,
    size: u32,
    callback: Option<unsafe extern "C" fn(userdata: *mut c_void, stream: *mut u8, len: c_int)>,
    userdata: *mut c_void,
}

type SdlInitSubSystemFn = unsafe extern "C" fn(flags: u32) -> c_int;
type SdlQuitSubSystemFn = unsafe extern "C" fn(flags: u32);
type SdlOpenAudioDeviceFn = unsafe extern "C" fn(
    device: *const c_char,
    iscapture: c_int,
    desired: *const SdlAudioSpec,
    obtained: *mut SdlAudioSpec,
    allowed_changes: c_int,
) -> u32;
type SdlPauseAudioDeviceFn = unsafe extern "C" fn(dev: u32, pause_on: c_int);
type SdlCloseAudioDeviceFn = unsafe extern "C" fn(dev: u32);

struct SpscRingInner {
    buf: UnsafeCell<Box<[i16]>>,
    capacity: usize,
    mask: usize,
    read_pos: AtomicUsize,
    write_pos: AtomicUsize,
    underrun_callbacks: AtomicU64,
    dropped_samples: AtomicU64,
}

unsafe impl Send for SpscRingInner {}
unsafe impl Sync for SpscRingInner {}

/// Lock-free single-producer single-consumer ring buffer for `s16le` audio samples.
///
/// The producer (`librespot` decoder thread) calls [`Self::push_s16`] and the
/// consumer (real-time SDL2 audio callback) calls [`Self::drain_into`] without
/// any mutex or blocking.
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
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_RING_CAPACITY)
    }

    /// Creates a ring buffer whose capacity is rounded up to a power of two (minimum 2).
    pub fn with_capacity(requested_capacity: usize) -> Self {
        let capacity = requested_capacity.max(2).next_power_of_two();
        Self {
            inner: Arc::new(SpscRingInner {
                buf: UnsafeCell::new(vec![0_i16; capacity].into_boxed_slice()),
                capacity,
                mask: capacity - 1,
                read_pos: AtomicUsize::new(0),
                write_pos: AtomicUsize::new(0),
                underrun_callbacks: AtomicU64::new(0),
                dropped_samples: AtomicU64::new(0),
            }),
        }
    }

    pub fn capacity(&self) -> usize {
        self.inner.capacity
    }

    pub fn len(&self) -> usize {
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let r = self.inner.read_pos.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    pub fn free_space(&self) -> usize {
        self.inner.capacity.saturating_sub(self.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
        }

        to_write
    }

    /// Lock-free SPSC read from the SDL2 audio callback. Zero-fills the tail
    /// and increments `underrun_callbacks` if fewer than `out.len()` samples
    /// are available.
    pub fn drain_into(&self, out: &mut [i16]) {
        if out.is_empty() {
            return;
        }
        let w = self.inner.write_pos.load(Ordering::Acquire);
        let r = self.inner.read_pos.load(Ordering::Relaxed);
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
        }

        if to_read < out.len() {
            out[to_read..].fill(0);
            self.inner
                .underrun_callbacks
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Resets the ring buffer to empty (should be called while SDL audio is paused).
    pub fn clear(&self) {
        let w = self.inner.write_pos.load(Ordering::Acquire);
        self.inner.read_pos.store(w, Ordering::Release);
    }
}

/// Converts normalized `f32` audio samples to `i16` (`s16le`) with saturation.
#[inline]
pub fn f32_to_s16(sample: f32) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * 32767.0) as i16
}

/// Parses `SPOTIFAST_WEBOS_AUDIO_SAMPLES` into a power-of-two quantum in `[512, 2048]`.
pub fn parse_quantum_samples(raw: Option<&str>) -> u16 {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_BUFFER_SAMPLES;
    };
    let Ok(parsed) = val.parse::<u16>() else {
        return DEFAULT_BUFFER_SAMPLES;
    };
    if parsed == 0 {
        return DEFAULT_BUFFER_SAMPLES;
    }
    let clamped = parsed.clamp(MIN_BUFFER_SAMPLES, MAX_BUFFER_SAMPLES);
    clamped
        .next_power_of_two()
        .clamp(MIN_BUFFER_SAMPLES, MAX_BUFFER_SAMPLES)
}

/// 10 ms linear transport fade to eliminate clicks on start/pause/stop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransportFade {
    #[default]
    Silent,
    FadingIn {
        pos: usize,
        total: usize,
    },
    Full,
    FadingOut {
        pos: usize,
        total: usize,
    },
}

impl TransportFade {
    pub fn fade_in(&mut self) {
        *self = Self::FadingIn {
            pos: 0,
            total: TRANSPORT_FADE_FRAMES.max(1),
        };
    }

    pub fn fade_out(&mut self) {
        *self = Self::FadingOut {
            pos: 0,
            total: TRANSPORT_FADE_FRAMES.max(1),
        };
    }

    /// Applies the current fade envelope in-place to interleaved stereo `f32` samples.
    pub fn apply_stereo(&mut self, samples: &mut [f32]) {
        for frame in samples.as_chunks_mut::<WEBOS_CHANNELS>().0 {
            match *self {
                Self::Full => break,
                Self::Silent => {
                    frame[0] = 0.0;
                    frame[1] = 0.0;
                }
                Self::FadingIn { pos, total } => {
                    let next = pos + 1;
                    let gain = (next as f32 / total as f32).min(1.0);
                    frame[0] *= gain;
                    frame[1] *= gain;
                    *self = if next >= total {
                        Self::Full
                    } else {
                        Self::FadingIn { pos: next, total }
                    };
                }
                Self::FadingOut { pos, total } => {
                    let next = pos + 1;
                    let gain = (1.0 - next as f32 / total as f32).max(0.0);
                    frame[0] *= gain;
                    frame[1] *= gain;
                    *self = if next >= total {
                        Self::Silent
                    } else {
                        Self::FadingOut { pos: next, total }
                    };
                }
            }
        }
    }
}

/// Diagnostic telemetry snapshot for the webOS audio pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioTelemetrySnapshot {
    pub sample_rate: u32,
    pub quantum_samples: u16,
    pub paused: bool,
    pub ring_buffered_ms: u32,
    pub underrun_callbacks: u64,
    pub dropped_samples: u64,
    pub has_sdl_device: bool,
}

unsafe extern "C" fn sdl_audio_callback(userdata: *mut c_void, stream: *mut u8, len: c_int) {
    if userdata.is_null() || stream.is_null() || len <= 0 {
        return;
    }
    let ring = unsafe { &*(userdata as *const AudioRingBuffer) };
    let sample_count = (len as usize) / std::mem::size_of::<i16>();
    let out = unsafe { std::slice::from_raw_parts_mut(stream.cast::<i16>(), sample_count) };
    ring.drain_into(out);
}

struct SdlAudioHandle {
    lib: *mut c_void,
    dev_id: u32,
    pause_fn: SdlPauseAudioDeviceFn,
    close_fn: SdlCloseAudioDeviceFn,
    quit_sub_fn: Option<SdlQuitSubSystemFn>,
    ring_ptr: *mut AudioRingBuffer,
}

unsafe impl Send for SdlAudioHandle {}

impl Drop for SdlAudioHandle {
    fn drop(&mut self) {
        unsafe {
            (self.pause_fn)(self.dev_id, 1);
            (self.close_fn)(self.dev_id);
            if let Some(quit_sub) = self.quit_sub_fn {
                quit_sub(SDL_INIT_AUDIO);
            }
            drop(Box::from_raw(self.ring_ptr));
            libc::dlclose(self.lib);
        }
    }
}

/// webOS 3.5 SDL2 audio output with 44.1 kHz -> 48 kHz polyphase resampling.
pub struct WebOsAudioOutput {
    ring: AudioRingBuffer,
    resampler: Option<Resampler>,
    scratch_in_f32: Vec<f32>,
    scratch_f32: Vec<f32>,
    scratch_i16: Vec<i16>,
    quantum_samples: u16,
    paused: AtomicBool,
    sdl: Option<SdlAudioHandle>,
}

impl WebOsAudioOutput {
    /// Creates the audio output, opening an SDL2 audio device if available.
    pub fn new() -> Self {
        let quantum_samples = parse_quantum_samples(
            std::env::var("SPOTIFAST_WEBOS_AUDIO_SAMPLES")
                .ok()
                .as_deref(),
        );
        let ring = AudioRingBuffer::new();
        let sdl = Self::try_open_sdl(&ring, quantum_samples);
        Self {
            ring,
            resampler: Resampler::new(SOURCE_SAMPLE_RATE, WEBOS_SAMPLE_RATE, WEBOS_CHANNELS),
            scratch_in_f32: Vec::with_capacity(8192),
            scratch_f32: Vec::with_capacity(8192),
            scratch_i16: Vec::with_capacity(8192),
            quantum_samples,
            paused: AtomicBool::new(true),
            sdl,
        }
    }

    /// Creates a headless output without opening an SDL2 device (for unit tests).
    pub fn headless() -> Self {
        Self::with_ring_capacity(DEFAULT_RING_CAPACITY)
    }

    /// Creates a headless output with a custom ring buffer capacity.
    pub fn with_ring_capacity(capacity: usize) -> Self {
        Self {
            ring: AudioRingBuffer::with_capacity(capacity),
            resampler: Resampler::new(SOURCE_SAMPLE_RATE, WEBOS_SAMPLE_RATE, WEBOS_CHANNELS),
            scratch_in_f32: Vec::with_capacity(8192),
            scratch_f32: Vec::with_capacity(8192),
            scratch_i16: Vec::with_capacity(8192),
            quantum_samples: DEFAULT_BUFFER_SAMPLES,
            paused: AtomicBool::new(true),
            sdl: None,
        }
    }

    fn try_open_sdl(ring: &AudioRingBuffer, quantum_samples: u16) -> Option<SdlAudioHandle> {
        for cand in display::sdl2_candidate_paths() {
            let Ok(c_cand) = CString::new(cand.as_str()) else {
                continue;
            };
            unsafe {
                let _ = libc::dlerror();
                let lib = libc::dlopen(c_cand.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
                if lib.is_null() {
                    continue;
                }
                let init_sub_sym = libc::dlsym(lib, c"SDL_InitSubSystem".as_ptr());
                let quit_sub_sym = libc::dlsym(lib, c"SDL_QuitSubSystem".as_ptr());
                let open_sym = libc::dlsym(lib, c"SDL_OpenAudioDevice".as_ptr());
                let pause_sym = libc::dlsym(lib, c"SDL_PauseAudioDevice".as_ptr());
                let close_sym = libc::dlsym(lib, c"SDL_CloseAudioDevice".as_ptr());

                if init_sub_sym.is_null()
                    || open_sym.is_null()
                    || pause_sym.is_null()
                    || close_sym.is_null()
                {
                    libc::dlclose(lib);
                    continue;
                }

                let init_sub_fn: SdlInitSubSystemFn = std::mem::transmute(init_sub_sym);
                let quit_sub_fn: Option<SdlQuitSubSystemFn> = if quit_sub_sym.is_null() {
                    None
                } else {
                    Some(std::mem::transmute::<*mut c_void, SdlQuitSubSystemFn>(
                        quit_sub_sym,
                    ))
                };
                let open_fn: SdlOpenAudioDeviceFn = std::mem::transmute(open_sym);
                let pause_fn: SdlPauseAudioDeviceFn = std::mem::transmute(pause_sym);
                let close_fn: SdlCloseAudioDeviceFn = std::mem::transmute(close_sym);

                if init_sub_fn(SDL_INIT_AUDIO) != 0 {
                    libc::dlclose(lib);
                    continue;
                }

                let ring_ptr = Box::into_raw(Box::new(ring.clone()));
                let desired = SdlAudioSpec {
                    freq: WEBOS_SAMPLE_RATE as c_int,
                    format: AUDIO_S16LSB,
                    channels: WEBOS_CHANNELS as u8,
                    silence: 0,
                    samples: quantum_samples,
                    padding: 0,
                    size: 0,
                    callback: Some(sdl_audio_callback),
                    userdata: ring_ptr.cast(),
                };
                let mut obtained = std::mem::zeroed::<SdlAudioSpec>();
                let dev_id = open_fn(std::ptr::null(), 0, &desired, &mut obtained, 0);
                if dev_id == 0 {
                    if let Some(quit_sub) = quit_sub_fn {
                        quit_sub(SDL_INIT_AUDIO);
                    }
                    drop(Box::from_raw(ring_ptr));
                    libc::dlclose(lib);
                    continue;
                }

                // Ensure the device starts paused (0% CPU until playback starts).
                pause_fn(dev_id, 1);

                return Some(SdlAudioHandle {
                    lib,
                    dev_id,
                    pause_fn,
                    close_fn,
                    quit_sub_fn,
                    ring_ptr,
                });
            }
        }
        None
    }

    /// Pushes interleaved 44.1 kHz stereo `f32` samples, resampling to 48 kHz `s16le`.
    pub fn push_44100_f32(&mut self, samples: &[f32]) -> usize {
        self.prepare_48khz_f32(samples);
        self.convert_and_push_f32()
    }

    /// Pushes interleaved 44.1 kHz stereo `f32` samples with transport fade applied at 48 kHz.
    pub fn push_44100_f32_with_fade(&mut self, samples: &[f32], fade: &mut TransportFade) -> usize {
        self.prepare_48khz_f32(samples);
        fade.apply_stereo(&mut self.scratch_f32);
        self.convert_and_push_f32()
    }

    fn prepare_48khz_f32(&mut self, samples: &[f32]) {
        self.scratch_f32.clear();
        if let Some(resampler) = &mut self.resampler {
            resampler.process_into(samples, &mut self.scratch_f32);
        } else {
            self.scratch_f32.extend_from_slice(samples);
        }
    }

    fn convert_and_push_f32(&mut self) -> usize {
        self.scratch_i16.clear();
        self.scratch_i16
            .extend(self.scratch_f32.iter().copied().map(f32_to_s16));
        self.ring.push_s16(&self.scratch_i16)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if let Some(sdl) = &self.sdl {
            unsafe {
                (sdl.pause_fn)(sdl.dev_id, c_int::from(paused));
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn ring(&self) -> &AudioRingBuffer {
        &self.ring
    }

    pub fn has_sdl_device(&self) -> bool {
        self.sdl.is_some()
    }

    pub fn quantum_samples(&self) -> u16 {
        self.quantum_samples
    }

    pub fn telemetry(&self) -> AudioTelemetrySnapshot {
        let buffered_samples = self.ring.len() as u64;
        let samples_per_sec = u64::from(WEBOS_SAMPLE_RATE) * WEBOS_CHANNELS as u64;
        let ring_buffered_ms = ((buffered_samples * 1000) / samples_per_sec) as u32;
        AudioTelemetrySnapshot {
            sample_rate: WEBOS_SAMPLE_RATE,
            quantum_samples: self.quantum_samples,
            paused: self.is_paused(),
            ring_buffered_ms,
            underrun_callbacks: self.ring.underrun_callbacks(),
            dropped_samples: self.ring.dropped_samples(),
            has_sdl_device: self.has_sdl_device(),
        }
    }
}

impl Default for WebOsAudioOutput {
    fn default() -> Self {
        Self::new()
    }
}

/// `librespot_playback::audio_backend::Sink` implementation for LG webOS 3.5.
pub struct WebOsAudioSink {
    output: WebOsAudioOutput,
    eq: EqProcessor,
    limiter: LimiterF32,
    fade: TransportFade,
}

impl WebOsAudioSink {
    pub fn new(eq: SharedEq) -> Self {
        Self::with_output(WebOsAudioOutput::new(), eq)
    }

    pub fn with_output(output: WebOsAudioOutput, eq: SharedEq) -> Self {
        Self {
            output,
            eq: EqProcessor::new(eq),
            limiter: LimiterF32::new(SOURCE_SAMPLE_RATE as f32),
            fade: TransportFade::Silent,
        }
    }

    pub fn telemetry(&self) -> AudioTelemetrySnapshot {
        self.output.telemetry()
    }

    pub fn output(&self) -> &WebOsAudioOutput {
        &self.output
    }

    pub fn output_mut(&mut self) -> &mut WebOsAudioOutput {
        &mut self.output
    }
}

impl Sink for WebOsAudioSink {
    fn start(&mut self) -> SinkResult<()> {
        self.fade.fade_in();
        self.output.set_paused(false);
        Ok(())
    }

    fn stop(&mut self) -> SinkResult<()> {
        self.fade.fade_out();
        self.output.set_paused(true);
        self.output.ring().clear();
        self.eq.reset();
        self.limiter.reset();
        #[cfg(target_os = "linux")]
        if let Some(resampler) = &mut self.output.resampler {
            resampler.reset();
        }
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        let _ = converter;
        let samples = packet
            .samples()
            .map_err(|error| SinkError::OnWrite(error.to_string()))?;
        if samples.is_empty() {
            return Ok(());
        }

        if self.output.is_paused() {
            self.fade.fade_in();
            self.output.set_paused(false);
        }

        self.output.scratch_in_f32.clear();
        self.output
            .scratch_in_f32
            .extend(samples.iter().map(|&s| s as f32));
        self.eq.process_f32(&mut self.output.scratch_in_f32);
        self.limiter
            .process_f32(&mut self.output.scratch_in_f32, 1.0);

        self.output.scratch_f32.clear();
        if let Some(resampler) = &mut self.output.resampler {
            resampler.process_into(&self.output.scratch_in_f32, &mut self.output.scratch_f32);
        } else {
            self.output
                .scratch_f32
                .extend_from_slice(&self.output.scratch_in_f32);
        }

        self.fade.apply_stereo(&mut self.output.scratch_f32);

        self.output.scratch_i16.clear();
        self.output
            .scratch_i16
            .extend(self.output.scratch_f32.iter().copied().map(f32_to_s16));

        let deadline = Instant::now() + BACKPRESSURE_TIMEOUT;
        while !self.output.is_paused()
            && self.output.ring().len() > QUEUE_AHEAD_SAMPLES
            && Instant::now() < deadline
        {
            std::thread::sleep(BACKPRESSURE_POLL_INTERVAL);
        }

        self.output.ring().push_s16(&self.output.scratch_i16);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq;

    #[test]
    fn f32_to_s16_saturates_out_of_range_samples() {
        assert_eq!(f32_to_s16(0.0), 0);
        assert_eq!(f32_to_s16(1.0), 32767);
        assert_eq!(f32_to_s16(2.5), 32767);
        assert_eq!(f32_to_s16(-1.0), -32767);
        assert_eq!(f32_to_s16(-2.5), -32767);
    }

    #[test]
    fn parse_quantum_samples_clamps_to_power_of_two_range() {
        assert_eq!(parse_quantum_samples(None), 1024);
        assert_eq!(parse_quantum_samples(Some("")), 1024);
        assert_eq!(parse_quantum_samples(Some("abc")), 1024);
        assert_eq!(parse_quantum_samples(Some("0")), 1024);
        assert_eq!(parse_quantum_samples(Some("256")), 512);
        assert_eq!(parse_quantum_samples(Some("512")), 512);
        assert_eq!(parse_quantum_samples(Some("1024")), 1024);
        assert_eq!(parse_quantum_samples(Some("1500")), 2048);
        assert_eq!(parse_quantum_samples(Some("4096")), 2048);
    }

    #[test]
    fn spsc_ring_wrap_around_and_drop_counting() {
        let ring = AudioRingBuffer::with_capacity(8);
        assert_eq!(ring.capacity(), 8);
        assert_eq!(ring.free_space(), 8);

        assert_eq!(ring.push_s16(&[1, 2, 3, 4, 5, 6]), 6);
        assert_eq!(ring.len(), 6);
        assert_eq!(ring.free_space(), 2);

        let mut out = [0_i16; 4];
        ring.drain_into(&mut out);
        assert_eq!(out, [1, 2, 3, 4]);
        assert_eq!(ring.len(), 2);

        // Push 7 samples when only 6 slots are free -> wraps around and drops 1.
        assert_eq!(ring.push_s16(&[10, 20, 30, 40, 50, 60, 70]), 6);
        assert_eq!(ring.dropped_samples(), 1);
        assert_eq!(ring.len(), 8);

        let mut all = [0_i16; 8];
        ring.drain_into(&mut all);
        assert_eq!(all, [5, 6, 10, 20, 30, 40, 50, 60]);
        assert!(ring.is_empty());
        assert_eq!(ring.underrun_callbacks(), 0);
    }

    #[test]
    fn ring_buffer_zero_fills_on_underflow_and_counts_underrun() {
        let ring = AudioRingBuffer::with_capacity(16);
        ring.push_s16(&[100, -200, 300]);
        let mut out = [999_i16; 6];
        ring.drain_into(&mut out);
        assert_eq!(out, [100, -200, 300, 0, 0, 0]);
        assert!(ring.is_empty());
        assert_eq!(ring.underrun_callbacks(), 1);
    }

    #[test]
    fn resampler_produces_48khz_from_44100hz_stereo() {
        let mut out = WebOsAudioOutput::headless();
        // 4410 stereo frames = 0.1s at 44.1 kHz
        let input = vec![0.25_f32; 4410 * 2];
        out.push_44100_f32(&input);
        let produced_frames = out.ring().len() / 2;
        assert!(
            (4700..=4850).contains(&produced_frames),
            "expected ~4800 48kHz frames, got {produced_frames}"
        );
    }

    #[test]
    fn transport_fade_ramps_smoothly_to_full_and_silent() {
        let mut fade = TransportFade::default();
        fade.fade_in();
        let mut samples = vec![1.0_f32; (TRANSPORT_FADE_FRAMES + 4) * 2];
        fade.apply_stereo(&mut samples);
        assert_eq!(fade, TransportFade::Full);
        assert!(samples[0] > 0.0 && samples[0] < 0.01);
        assert!((samples[samples.len() - 1] - 1.0).abs() < 1e-6);

        fade.fade_out();
        let mut tail = vec![1.0_f32; (TRANSPORT_FADE_FRAMES + 4) * 2];
        fade.apply_stereo(&mut tail);
        assert_eq!(fade, TransportFade::Silent);
        assert!((tail[tail.len() - 1]).abs() < 1e-6);
    }

    #[test]
    fn webos_audio_sink_start_write_stop_and_paused_cpu_guarantee() {
        let output = WebOsAudioOutput::headless();
        let mut sink = WebOsAudioSink::with_output(output, eq::shared());
        assert!(sink.output().is_paused());
        assert!(sink.telemetry().paused);

        sink.start().expect("sink start");
        assert!(!sink.output().is_paused());

        let mut converter = Converter::new(None);
        // 4410 stereo frames at 44.1 kHz (0.1s)
        let packet = AudioPacket::Samples(vec![0.3_f64; 4410 * 2]);
        sink.write(packet, &mut converter).expect("sink write");

        let telem = sink.telemetry();
        assert_eq!(telem.sample_rate, WEBOS_SAMPLE_RATE);
        assert!(!telem.paused);
        assert!(telem.ring_buffered_ms > 0);

        sink.stop().expect("sink stop");
        let stopped = sink.telemetry();
        assert!(stopped.paused);
        assert_eq!(stopped.ring_buffered_ms, 0);
        assert!(sink.output().ring().is_empty());
    }
}
