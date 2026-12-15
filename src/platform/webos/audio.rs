//! LG webOS 3.5 audio output adapter over SDL2 Audio (`48 kHz`, `s16le`, stereo).
//!
//! Resamples Spotify's 44.1 kHz `f32` audio using [`crate::resample::Resampler`]
//! to 48 kHz `s16le` stereo, feeds an SDL2 audio callback via a non-blocking
//! ring buffer, and calls `SDL_PauseAudioDevice(dev, 1)` when paused for 0% CPU.

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::resample::Resampler;

pub const SOURCE_SAMPLE_RATE: u32 = 44_100;
pub const WEBOS_SAMPLE_RATE: u32 = 48_000;
pub const WEBOS_CHANNELS: usize = 2;
pub const DEFAULT_BUFFER_SAMPLES: u16 = 1024;
const MAX_RING_SAMPLES: usize = WEBOS_SAMPLE_RATE as usize * WEBOS_CHANNELS * 2;

const AUDIO_S16SYS: u16 = 0x8010;
const SDL2_LIB: &CStr = c"libSDL2-2.0.so.0";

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

type SdlOpenAudioDeviceFn = unsafe extern "C" fn(
    device: *const c_char,
    iscapture: c_int,
    desired: *const SdlAudioSpec,
    obtained: *mut SdlAudioSpec,
    allowed_changes: c_int,
) -> u32;
type SdlPauseAudioDeviceFn = unsafe extern "C" fn(dev: u32, pause_on: c_int);
type SdlCloseAudioDeviceFn = unsafe extern "C" fn(dev: u32);

/// Shared sample ring buffer drained by the SDL2 audio callback.
#[derive(Clone)]
pub struct AudioRingBuffer {
    buf: Arc<Mutex<VecDeque<i16>>>,
}

impl Default for AudioRingBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioRingBuffer {
    pub fn new() -> Self {
        Self {
            buf: Arc::new(Mutex::new(VecDeque::with_capacity(
                WEBOS_SAMPLE_RATE as usize * WEBOS_CHANNELS / 4,
            ))),
        }
    }

    pub fn push_s16(&self, samples: &[i16]) {
        if let Ok(mut guard) = self.buf.lock() {
            let len = guard.len();
            let overflow = (len + samples.len()).saturating_sub(MAX_RING_SAMPLES);
            if overflow > 0 {
                guard.drain(..overflow.min(len));
            }
            guard.extend(samples.iter().copied());
        }
    }

    /// Drains `out.len()` samples into `out`, zero-filling on underflow or lock contention.
    pub fn drain_into(&self, out: &mut [i16]) {
        let filled = match self.buf.try_lock() {
            Ok(mut guard) => {
                let n = out.len().min(guard.len());
                for slot in &mut out[..n] {
                    *slot = guard.pop_front().unwrap_or(0);
                }
                n
            }
            Err(_) => 0,
        };
        out[filled..].fill(0);
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.buf.lock() {
            guard.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.buf.lock().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Converts normalized `f32` audio samples to `i16` (`s16le`) with saturation.
#[inline]
pub fn f32_to_s16(sample: f32) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * 32767.0) as i16
}

unsafe extern "C" fn sdl_audio_callback(userdata: *mut c_void, stream: *mut u8, len: c_int) {
    if userdata.is_null() || stream.is_null() || len <= 0 {
        return;
    }
    let ring = unsafe { &*(userdata as *const AudioRingBuffer) };
    let sample_count = (len as usize) / std::mem::size_of::<i16>();
    let out = unsafe { std::slice::from_raw_parts_mut(stream as *mut i16, sample_count) };
    ring.drain_into(out);
}

struct SdlAudioHandle {
    lib: *mut c_void,
    dev_id: u32,
    pause_fn: SdlPauseAudioDeviceFn,
    close_fn: SdlCloseAudioDeviceFn,
    ring_ptr: *mut AudioRingBuffer,
}

unsafe impl Send for SdlAudioHandle {}

impl Drop for SdlAudioHandle {
    fn drop(&mut self) {
        unsafe {
            (self.pause_fn)(self.dev_id, 1);
            (self.close_fn)(self.dev_id);
            drop(Box::from_raw(self.ring_ptr));
            libc::dlclose(self.lib);
        }
    }
}

/// webOS 3.5 SDL2 audio output with 44.1 kHz -> 48 kHz polyphase resampling.
pub struct WebOsAudioOutput {
    ring: AudioRingBuffer,
    resampler: Option<Resampler>,
    scratch_f32: Vec<f32>,
    scratch_i16: Vec<i16>,
    paused: AtomicBool,
    sdl: Option<SdlAudioHandle>,
}

impl WebOsAudioOutput {
    /// Creates the audio output, opening an SDL2 audio device if `libSDL2-2.0.so.0` is available.
    pub fn new() -> Self {
        let ring = AudioRingBuffer::new();
        let sdl = Self::try_open_sdl(&ring);
        Self {
            ring,
            resampler: Resampler::new(SOURCE_SAMPLE_RATE, WEBOS_SAMPLE_RATE, WEBOS_CHANNELS),
            scratch_f32: Vec::with_capacity(8192),
            scratch_i16: Vec::with_capacity(8192),
            paused: AtomicBool::new(true),
            sdl,
        }
    }

    fn try_open_sdl(ring: &AudioRingBuffer) -> Option<SdlAudioHandle> {
        unsafe {
            let lib = libc::dlopen(SDL2_LIB.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
            if lib.is_null() {
                return None;
            }
            let open_sym = libc::dlsym(lib, c"SDL_OpenAudioDevice".as_ptr());
            let pause_sym = libc::dlsym(lib, c"SDL_PauseAudioDevice".as_ptr());
            let close_sym = libc::dlsym(lib, c"SDL_CloseAudioDevice".as_ptr());
            if open_sym.is_null() || pause_sym.is_null() || close_sym.is_null() {
                libc::dlclose(lib);
                return None;
            }
            let open_fn: SdlOpenAudioDeviceFn = std::mem::transmute(open_sym);
            let pause_fn: SdlPauseAudioDeviceFn = std::mem::transmute(pause_sym);
            let close_fn: SdlCloseAudioDeviceFn = std::mem::transmute(close_sym);

            let ring_ptr = Box::into_raw(Box::new(ring.clone()));
            let desired = SdlAudioSpec {
                freq: WEBOS_SAMPLE_RATE as c_int,
                format: AUDIO_S16SYS,
                channels: WEBOS_CHANNELS as u8,
                silence: 0,
                samples: DEFAULT_BUFFER_SAMPLES,
                padding: 0,
                size: 0,
                callback: Some(sdl_audio_callback),
                userdata: ring_ptr.cast(),
            };
            let mut obtained = std::mem::zeroed::<SdlAudioSpec>();
            let dev_id = open_fn(std::ptr::null(), 0, &desired, &mut obtained, 0);
            if dev_id == 0 {
                drop(Box::from_raw(ring_ptr));
                libc::dlclose(lib);
                return None;
            }
            Some(SdlAudioHandle {
                lib,
                dev_id,
                pause_fn,
                close_fn,
                ring_ptr,
            })
        }
    }

    /// Pushes interleaved 44.1 kHz stereo `f32` samples, resampling to 48 kHz `s16le`.
    pub fn push_44100_f32(&mut self, samples: &[f32]) {
        self.scratch_f32.clear();
        if let Some(resampler) = &mut self.resampler {
            resampler.process_into(samples, &mut self.scratch_f32);
        } else {
            self.scratch_f32.extend_from_slice(samples);
        }
        self.scratch_i16.clear();
        self.scratch_i16
            .extend(self.scratch_f32.iter().copied().map(f32_to_s16));
        self.ring.push_s16(&self.scratch_i16);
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
}

impl Default for WebOsAudioOutput {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32_to_s16_saturates_out_of_range_samples() {
        assert_eq!(f32_to_s16(0.0), 0);
        assert_eq!(f32_to_s16(1.0), 32767);
        assert_eq!(f32_to_s16(2.5), 32767);
        assert_eq!(f32_to_s16(-1.0), -32767);
        assert_eq!(f32_to_s16(-2.5), -32767);
    }

    #[test]
    fn resampler_produces_48khz_from_44100hz_stereo() {
        let mut out = WebOsAudioOutput::new();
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
    fn ring_buffer_zero_fills_on_underflow() {
        let ring = AudioRingBuffer::new();
        ring.push_s16(&[100, -200, 300]);
        let mut out = [999_i16; 6];
        ring.drain_into(&mut out);
        assert_eq!(out, [100, -200, 300, 0, 0, 0]);
        assert!(ring.is_empty());
    }
}
