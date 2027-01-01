//! Dynamic SDL2 audio FFI, spec validation, RT callback, and SDL device handle.

use std::ffi::{c_char, c_int, c_void};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use std::time::Instant;

use super::envelopes::RtAudioState;
use super::focus::AudioFocusState;
use super::ring_buffer::AudioRingBuffer;
use super::tap::{is_visualizer_active, shared_audio_tap_ref};
use super::{
    AUDIO_S16LSB, CALLBACK_JOIN_TIMEOUT, MIN_BUFFER_SAMPLES, QUEUE_AHEAD_MS, SDL_AUDIO_STOPPED,
};

#[repr(C)]
pub(super) struct SdlAudioSpec {
    pub(super) freq: c_int,
    pub(super) format: u16,
    pub(super) channels: u8,
    pub(super) silence: u8,
    pub(super) samples: u16,
    pub(super) padding: u16,
    pub(super) size: u32,
    pub(super) callback:
        Option<unsafe extern "C" fn(userdata: *mut c_void, stream: *mut u8, len: c_int)>,
    pub(super) userdata: *mut c_void,
}

pub(super) type SdlInitSubSystemFn = unsafe extern "C" fn(flags: u32) -> c_int;
pub(super) type SdlOpenAudioDeviceFn = unsafe extern "C" fn(
    device: *const c_char,
    iscapture: c_int,
    desired: *const SdlAudioSpec,
    obtained: *mut SdlAudioSpec,
    allowed_changes: c_int,
) -> u32;
pub(super) type SdlPauseAudioDeviceFn = unsafe extern "C" fn(dev: u32, pause_on: c_int);
pub(super) type SdlCloseAudioDeviceFn = unsafe extern "C" fn(dev: u32);
pub(super) type SdlGetAudioDeviceStatusFn = unsafe extern "C" fn(dev: u32) -> c_int;
pub(super) type SdlGetErrorFn = unsafe extern "C" fn() -> *const c_char;

/// Validated audio format negotiated with SDL2 / PulseAudio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NegotiatedAudioSpec {
    pub sample_rate: u32,
    pub channels: u8,
    pub format: u16,
    pub quantum_samples: u16,
}

/// Validates an `obtained` `SDL_AudioSpec` returned by `SDL_OpenAudioDevice`.
///
/// Rejects unsupported sample formats or channel layouts, and adopts actual
/// negotiated frequency, channel count (mono or stereo), and quantum size.
pub fn validate_obtained_spec(
    desired_rate: u32,
    desired_channels: u8,
    desired_quantum: u16,
    obtained_rate: i32,
    obtained_format: u16,
    obtained_channels: u8,
    obtained_samples: u16,
) -> Result<NegotiatedAudioSpec, String> {
    if obtained_format != 0 && obtained_format != AUDIO_S16LSB {
        return Err(format!(
            "unsupported SDL2 audio format 0x{obtained_format:04x}; expected AUDIO_S16LSB (0x{AUDIO_S16LSB:04x})"
        ));
    }

    let sample_rate = if obtained_rate <= 0 {
        desired_rate
    } else if !(8_000..=192_000).contains(&obtained_rate) {
        return Err(format!(
            "unsupported SDL2 obtained sample rate {obtained_rate} Hz"
        ));
    } else {
        obtained_rate as u32
    };

    let channels = if obtained_channels == 0 {
        desired_channels
    } else if obtained_channels > 2 {
        return Err(format!(
            "unsupported SDL2 obtained channel count {obtained_channels}"
        ));
    } else {
        obtained_channels
    };

    let quantum_samples = if obtained_samples == 0 {
        desired_quantum
    } else if obtained_samples < MIN_BUFFER_SAMPLES {
        return Err(format!(
            "unsupported SDL2 obtained quantum {obtained_samples}; minimum is {MIN_BUFFER_SAMPLES}"
        ));
    } else {
        obtained_samples
    };

    Ok(NegotiatedAudioSpec {
        sample_rate,
        channels,
        format: AUDIO_S16LSB,
        quantum_samples,
    })
}

/// Computes the number of audio frames for a linear fade of `duration_ms` at `sample_rate`.
#[inline]
pub fn fade_frames_for_rate(sample_rate: u32, duration_ms: u32) -> usize {
    let rate = u64::from(sample_rate.max(1));
    ((rate * u64::from(duration_ms)) / 1_000).max(1) as usize
}

/// Computes the 200 ms queue-ahead sample threshold for any negotiated output format.
#[inline]
pub fn queue_ahead_samples_for(sample_rate: u32, channels: u8) -> usize {
    ((u64::from(sample_rate.max(1)) * u64::from(channels.max(1)) * QUEUE_AHEAD_MS) / 1_000) as usize
}

/// Diagnostic telemetry snapshot for the webOS audio pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioTelemetrySnapshot {
    pub sample_rate: u32,
    pub source_sample_rate: u32,
    pub channels: u8,
    pub quantum_samples: u16,
    pub paused: bool,
    pub focus_state: AudioFocusState,
    pub ring_buffered_ms: u32,
    pub written_frames: u64,
    pub played_frames: u64,
    pub flush_generation: u64,
    pub underrun_callbacks: u64,
    pub dropped_samples: u64,
    pub track_boundaries: u64,
    pub has_sdl_device: bool,
}

pub(super) struct CallbackContext {
    pub(super) ring: AudioRingBuffer,
    pub(super) rt: Arc<RtAudioState>,
    pub(super) in_callback: AtomicBool,
    pub(super) shutting_down: AtomicBool,
}

/// Alignment-safe real-time stream writer for `sdl_audio_callback`.
///
/// # Safety
/// `stream` must be valid for writes of `len` bytes when `len > 0` and `!stream.is_null()`.
pub unsafe fn fill_sdl_audio_stream(
    ring: &AudioRingBuffer,
    rt: &RtAudioState,
    shutting_down: bool,
    stream: *mut u8,
    len: c_int,
) {
    if stream.is_null() || len <= 0 {
        return;
    }
    let byte_len = len as usize;
    if shutting_down {
        // SAFETY: Caller guarantees `stream` is valid for `byte_len` writable bytes.
        unsafe {
            std::ptr::write_bytes(stream, 0, byte_len);
        }
        return;
    }
    let sample_count = byte_len / std::mem::size_of::<i16>();
    if (stream as usize).is_multiple_of(std::mem::align_of::<i16>()) {
        // SAFETY: `stream` is non-null, aligned to `i16`, and valid for `sample_count * 2 <= byte_len` bytes.
        let out = unsafe { std::slice::from_raw_parts_mut(stream.cast::<i16>(), sample_count) };
        ring.drain_into_with_rt(out, rt);
        if is_visualizer_active() {
            shared_audio_tap_ref().push_stereo_i16(out);
        }
        let written_bytes = sample_count * std::mem::size_of::<i16>();
        if written_bytes < byte_len {
            // SAFETY: `written_bytes < byte_len`, so trailing byte(s) lie inside the caller's `stream` buffer.
            unsafe {
                std::ptr::write_bytes(stream.add(written_bytes), 0, byte_len - written_bytes);
            }
        }
    } else {
        // Unaligned SDL2 buffer fallback: drain into aligned stack scratch, then byte-copy.
        let mut aligned_buf = [0_i16; 1024];
        let mut remaining = sample_count;
        let mut byte_offset = 0usize;
        while remaining > 0 {
            let chunk_samples = remaining.min(aligned_buf.len());
            ring.drain_into_with_rt(&mut aligned_buf[..chunk_samples], rt);
            if is_visualizer_active() {
                shared_audio_tap_ref().push_stereo_i16(&aligned_buf[..chunk_samples]);
            }
            let chunk_bytes = chunk_samples * std::mem::size_of::<i16>();
            // SAFETY: `aligned_buf` is stack-local and disjoint from `stream`; `byte_offset + chunk_bytes <= byte_len`.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    aligned_buf.as_ptr().cast::<u8>(),
                    stream.add(byte_offset),
                    chunk_bytes,
                );
            }
            remaining -= chunk_samples;
            byte_offset += chunk_bytes;
        }
        if byte_offset < byte_len {
            // SAFETY: `byte_offset < byte_len`, so trailing byte(s) lie inside the caller's `stream` buffer.
            unsafe {
                std::ptr::write_bytes(stream.add(byte_offset), 0, byte_len - byte_offset);
            }
        }
    }
}

/// Real-time SDL2 audio callback.
///
/// Strictly real-time safe on ARMv7 Cortex-A9: zero locks, zero allocations,
/// zero syscalls, zero panics, and alignment-safe for arbitrary `*mut u8` buffers.
pub(super) unsafe extern "C" fn sdl_audio_callback(
    userdata: *mut c_void,
    stream: *mut u8,
    len: c_int,
) {
    if userdata.is_null() || stream.is_null() || len <= 0 {
        return;
    }
    // SAFETY: `userdata` is the `Box<CallbackContext>` allocated in `try_open_sdl`
    // and kept alive until after `SDL_CloseAudioDevice` joins this callback thread.
    let ctx = unsafe { &*(userdata as *const CallbackContext) };
    // Dekker handshake (SeqCst) paired with `SdlAudioHandle::drop` for weakly-ordered ARMv7.
    ctx.in_callback.store(true, Ordering::SeqCst);
    let shutting_down = ctx.shutting_down.load(Ordering::SeqCst);
    // SAFETY: SDL2 guarantees `stream` is valid for `len` writable bytes for the duration of this callback.
    unsafe {
        fill_sdl_audio_stream(&ctx.ring, &ctx.rt, shutting_down, stream, len);
    }
    ctx.in_callback.store(false, Ordering::Release);
}

pub(super) struct SdlAudioHandle {
    pub(super) lib: *mut c_void,
    pub(super) dev_id: u32,
    pub(super) pause_fn: SdlPauseAudioDeviceFn,
    pub(super) close_fn: SdlCloseAudioDeviceFn,
    pub(super) status_fn: Option<SdlGetAudioDeviceStatusFn>,
    pub(super) ctx_ptr: *mut CallbackContext,
    pub(super) negotiated: NegotiatedAudioSpec,
}

// SAFETY: `SdlAudioHandle` owns `dev_id` and `ctx_ptr` exclusively; SDL2 audio
// device IDs and `dlopen` handles can be transferred across threads safely.
unsafe impl Send for SdlAudioHandle {}
// SAFETY: All `&self` operations on `SdlAudioHandle` only call thread-safe SDL2
// device control/status APIs (`SDL_PauseAudioDevice`, `SDL_GetAudioDeviceStatus`);
// `ctx_ptr` and `lib` are only mutated/freed in `Drop` (`&mut self`).
unsafe impl Sync for SdlAudioHandle {}

impl SdlAudioHandle {
    pub(super) fn is_stopped_unexpectedly(&self, expected_paused: bool) -> bool {
        if expected_paused {
            return false;
        }
        let Some(status_fn) = self.status_fn else {
            return false;
        };
        // SAFETY: `self.dev_id` is a live SDL2 audio device ID owned by `self`.
        unsafe { status_fn(self.dev_id) == SDL_AUDIO_STOPPED }
    }
}

impl Drop for SdlAudioHandle {
    /// Strict teardown order:
    /// 1. Pause device (`SDL_PauseAudioDevice(dev, 1)`)
    /// 2. Signal callback shutdown & wait briefly for any active callback to exit
    /// 3. Close device (`SDL_CloseAudioDevice(dev)` — joins SDL audio thread)
    /// 4. Free `CallbackContext` userdata
    ///
    /// Note: `SDL_QuitSubSystem(SDL_INIT_AUDIO)` and `dlclose(libSDL2)` are
    /// intentionally never called mid-process because `libSDL2` is shared with
    /// the active Wayland/GLES2 window on LG webOS 3.5.
    fn drop(&mut self) {
        // SAFETY: `Drop` has exclusive `&mut self` access; we pause the device,
        // wait for any active RT callback via SeqCst Dekker handshake, close the
        // SDL2 device (joining the audio thread), and only then free `ctx_ptr`.
        unsafe {
            (self.pause_fn)(self.dev_id, 1);
            (*self.ctx_ptr).shutting_down.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + CALLBACK_JOIN_TIMEOUT;
            while (*self.ctx_ptr).in_callback.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_micros(500));
            }
            (self.close_fn)(self.dev_id);
            let _ = self.lib;
            drop(Box::from_raw(self.ctx_ptr));
        }
    }
}
