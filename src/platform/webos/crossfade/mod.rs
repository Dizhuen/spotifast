//! Ultra-optimized, mathematically grounded crossfade engine for LG webOS 3.5 (ARMv7 Cortex-A9).
//!
//! Design goals:
//! - **Zero per-sample trigonometry or integer division**: All fade curves are precomputed into
//!   L1-cache-resident 256-segment `f32` LUTs (~2 KB per active curve, accuracy better than -106 dB).
//! - **NEON-friendly 64-frame micro-block mixing**: Gain ramps are linearly interpolated across
//!   64-frame (~1.33 ms) blocks with curvature error < -140 dB, eliminating loop-carried FP
//!   rotations so LLVM auto-vectorizes the inner loop to ARMv7 NEON `vmla.f32`.
//! - **Zero hard-clipping**: A $C^1$-continuous rational soft-knee headroom protector engages only
//!   when `g_out + g_in > 1.0` and a sample exceeds `-1.0 dBFS`, eliminating the +3.01 dB harsh
//!   clipping artifacts of equal-power mixing on hot or correlated tracks.
//! - **Zero overhead when idle**: A single `Relaxed` atomic load guards the audio hot path when
//!   no crossfade is active—no `AcqRel` RMWs or memory barriers per packet.
//! - **Smart silence handling**: Optional trailing dead-air trimming on the captured outgoing tail
//!   and capped leading digital-silence skipping on the incoming track.

use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use crate::platform::webos::audio::{AudioRuntimeBus, default_audio_bus};

/// Default crossfade duration in milliseconds (3 seconds).
pub const DEFAULT_CROSSFADE_MS: u32 = 3_000;

/// Maximum supported crossfade duration in milliseconds (12 seconds).
pub const MAX_CROSSFADE_MS: u32 = 12_000;

/// Live ring-buffer cushion in milliseconds maintained before capturing the outgoing tail,
/// bridging `librespot` track-switch and CDN/Vorbis decode startup latency.
pub const CROSSFADE_CUSHION_MS: u32 = 3_000;

/// Returns the live ring cushion target in milliseconds for a given crossfade duration.
/// Longer crossfades (>8 s) reserve 3.5 s so tail capture always finishes with >1.8 s headroom.
#[must_use]
#[inline]
pub const fn effective_cushion_ms(cf_ms: u32) -> u32 {
    if cf_ms > 8_000 {
        3_500
    } else {
        CROSSFADE_CUSHION_MS
    }
}

/// Minimum captured tail duration in milliseconds required to perform a partial-tail crossfade
/// if the outgoing track ends or capture times out early.
pub const MIN_CAPTURED_TAIL_MS: u32 = 250;

/// Maximum incoming leading digital silence (in milliseconds) that Smart Silence will skip
/// so quiet/ambient intros are never swallowed.
pub const MAX_LEADING_SILENCE_SKIP_MS: u32 = 1_500;

/// Number of stereo frames per micro-block in the NEON-friendly mixer (~1.33 ms @ 48 kHz).
const MIX_BLOCK_FRAMES: usize = 64;

/// Number of LUT segments (257 entries = 1,028 bytes per channel curve).
const LUT_SEGMENTS: usize = 512;
const LUT_LEN: usize = LUT_SEGMENTS + 1;

/// Exact inverse of `i16::MAX` for symmetric round-trip quantization (`f32 -> i16 -> f32`).
const INV_I16_MAX: f32 = 1.0 / 32_767.0;

/// Peak amplitude threshold for trailing silence trimming (`130 / 32767 ≈ -48.0 dBFS`).
const TRAILING_SILENCE_PEAK_I16: u16 = 130;

/// Peak amplitude threshold for incoming leading digital silence (`0.002 ≈ -54.0 dBFS`).
const LEADING_SILENCE_PEAK_F32: f32 = 0.002;

mod engine;
mod lut;
#[cfg(test)]
mod tests;

pub use engine::{CaptureStep, CrossfadeEngine, is_packet_digital_silence};
use lut::curve_lut;
pub use lut::{CrossfadeCurve, evaluate_curve, f32_to_s16_symmetric, soft_knee_limit};

pub(crate) const PHASE_IDLE: u8 = 0;
const PHASE_CAPTURING: u8 = 1;
const PHASE_TAIL_READY: u8 = 2;
const PHASE_HANDOFF_ARMED: u8 = 3;
const PHASE_MIXING: u8 = 4;

/// Sets the crossfade duration in milliseconds (`0..=12_000`; `0` disables crossfade).
pub fn set_crossfade_ms_on(bus: &AudioRuntimeBus, ms: u32) {
    bus.crossfade_ms
        .store(ms.min(MAX_CROSSFADE_MS), Ordering::Release);
}

pub fn set_crossfade_ms(ms: u32) {
    set_crossfade_ms_on(default_audio_bus(), ms)
}

/// Returns the configured crossfade duration in milliseconds.
#[inline]
pub fn crossfade_ms_on(bus: &AudioRuntimeBus) -> u32 {
    bus.crossfade_ms.load(Ordering::Acquire)
}

pub fn crossfade_ms() -> u32 {
    crossfade_ms_on(default_audio_bus())
}

/// Sets the active crossfade gain curve.
pub fn set_crossfade_curve_on(bus: &AudioRuntimeBus, curve: CrossfadeCurve) {
    bus.crossfade_curve.store(curve.as_u8(), Ordering::Release);
}

pub fn set_crossfade_curve(curve: CrossfadeCurve) {
    set_crossfade_curve_on(default_audio_bus(), curve)
}

/// Returns the active crossfade gain curve.
#[inline]
pub fn crossfade_curve_on(bus: &AudioRuntimeBus) -> CrossfadeCurve {
    CrossfadeCurve::from_u8(bus.crossfade_curve.load(Ordering::Acquire))
}

pub fn crossfade_curve() -> CrossfadeCurve {
    crossfade_curve_on(default_audio_bus())
}

/// Enables or disables Smart Silence (trailing dead-air trim + capped leading silence skip).
pub fn set_crossfade_smart_silence_on(bus: &AudioRuntimeBus, enabled: bool) {
    bus.crossfade_smart_silence
        .store(enabled, Ordering::Release);
}

pub fn set_crossfade_smart_silence(enabled: bool) {
    set_crossfade_smart_silence_on(default_audio_bus(), enabled)
}

/// Returns whether Smart Silence trimming/skipping is enabled.
#[inline]
pub fn crossfade_smart_silence_on(bus: &AudioRuntimeBus) -> bool {
    bus.crossfade_smart_silence.load(Ordering::Acquire)
}

pub fn crossfade_smart_silence() -> bool {
    crossfade_smart_silence_on(default_audio_bus())
}

/// Signals the audio sink to start capturing the outgoing track's tail.
pub fn begin_crossfade_capture_on(bus: &AudioRuntimeBus) {
    bus.mix_start_speaker_frame.store(0, Ordering::Release);
    bus.mix_total_speaker_frames.store(0, Ordering::Release);
    bus.crossfade_tail_captured_samples
        .store(0, Ordering::Release);
    bus.crossfade_progress_per_mille.store(0, Ordering::Release);
    let seq = bus.crossfade_seq.fetch_add(1, Ordering::AcqRel) + 1;
    bus.crossfade_capture_seq.store(seq, Ordering::Release);
    bus.crossfade_phase
        .store(PHASE_CAPTURING, Ordering::Release);
}

pub fn begin_crossfade_capture() {
    begin_crossfade_capture_on(default_audio_bus())
}

/// Returns `true` once the outgoing crossfade tail has finished capturing.
#[inline]
pub fn is_crossfade_tail_ready_on(bus: &AudioRuntimeBus) -> bool {
    bus.crossfade_phase.load(Ordering::Acquire) == PHASE_TAIL_READY
}

pub fn is_crossfade_tail_ready() -> bool {
    is_crossfade_tail_ready_on(default_audio_bus())
}

/// Returns `true` if at least `MIN_CAPTURED_TAIL_MS` (~250 ms) of outgoing audio has been
/// captured at the actual output sample rate.
#[inline]
pub fn has_captured_crossfade_tail_on(bus: &AudioRuntimeBus) -> bool {
    let rate = bus
        .crossfade_tail_sample_rate
        .load(Ordering::Acquire)
        .max(8_000) as u64;
    let min_samples = ((rate * MIN_CAPTURED_TAIL_MS as u64) / 1_000) * 2;
    (bus.crossfade_tail_captured_samples.load(Ordering::Acquire) as u64) >= min_samples
}

pub fn has_captured_crossfade_tail() -> bool {
    has_captured_crossfade_tail_on(default_audio_bus())
}

/// Returns `true` while the sink is capturing, holding a captured tail, or armed for handoff.
#[inline]
pub fn is_crossfade_capturing_or_ready_on(bus: &AudioRuntimeBus) -> bool {
    matches!(
        bus.crossfade_phase.load(Ordering::Acquire),
        PHASE_CAPTURING | PHASE_TAIL_READY | PHASE_HANDOFF_ARMED
    )
}

pub fn is_crossfade_capturing_or_ready() -> bool {
    is_crossfade_capturing_or_ready_on(default_audio_bus())
}

/// Returns `true` while crossfade mixing is actively blending outgoing and incoming tracks.
#[inline]
pub fn is_crossfade_active_on(bus: &AudioRuntimeBus) -> bool {
    bus.crossfade_phase.load(Ordering::Acquire) == PHASE_MIXING
}

pub fn is_crossfade_active() -> bool {
    is_crossfade_active_on(default_audio_bus())
}

/// High-level crossfade lifecycle phase for lock-free 60 FPS UI synchronization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CrossfadeUiPhase {
    #[default]
    Idle,
    Preparing,
    Mixing,
}

/// Returns the current crossfade mix progress in `0.0..=1.0`.
#[inline]
pub fn crossfade_progress_on(bus: &AudioRuntimeBus) -> f32 {
    (bus.crossfade_progress_per_mille.load(Ordering::Relaxed) as f32 / 1_000.0).clamp(0.0, 1.0)
}

pub fn crossfade_progress() -> f32 {
    crossfade_progress_on(default_audio_bus())
}

/// Speaker-synchronized crossfade telemetry for 60 FPS timeline & droplet rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CrossfadeTelemetry {
    /// Active lifecycle phase as heard at the speakers.
    pub phase: CrossfadeUiPhase,
    /// Exact audible mix progress in `0.0..=1.0` (`0.5` = exact 50/50 midpoint, `1.0` = end).
    pub progress: f32,
    /// Effective mix duration in milliseconds (post-Smart-Silence trim, or configured `cf_ms`).
    pub duration_ms: u32,
    /// User-configured crossfade duration in milliseconds (`0..=12_000`).
    pub configured_ms: u32,
    /// `true` when derived directly from the hardware speaker ring clock.
    pub speaker_locked: bool,
    /// Remaining Track A cushion in milliseconds before audible mixing begins (`0` once mixing).
    pub cushion_remaining_ms: u32,
    /// Monotonic generation ID incremented once per speaker mix window.
    pub mix_generation: u64,
}

/// Latches the exact SPSC ring frame boundaries of a crossfade mix right before its first
/// blended packet enters the speaker ring buffer.
pub fn record_speaker_mix_window_on(
    bus: &AudioRuntimeBus,
    start_frame: u64,
    total_frames: u64,
    sample_rate: u32,
) {
    if total_frames == 0 {
        return;
    }
    bus.mix_speaker_sample_rate
        .store(sample_rate.max(8_000), Ordering::Release);
    bus.mix_total_speaker_frames
        .store(total_frames, Ordering::Release);
    // Offset by 1 so `0` unambiguously means "no latched speaker window".
    bus.mix_start_speaker_frame
        .store(start_frame.saturating_add(1), Ordering::Release);
    bus.mix_generation.fetch_add(1, Ordering::AcqRel);
}

pub fn record_speaker_mix_window(start_frame: u64, total_frames: u64, sample_rate: u32) {
    record_speaker_mix_window_on(default_audio_bus(), start_frame, total_frames, sample_rate)
}

/// Evaluates lock-free speaker-synchronized crossfade telemetry for a given speaker frame
/// (allowing sub-quantum 60 FPS interpolation on the UI thread without syscalls in the RT audio callback).
#[inline]
#[must_use]
pub fn crossfade_telemetry_at_frame_on(
    bus: &AudioRuntimeBus,
    speaker_frame: u64,
) -> CrossfadeTelemetry {
    let cfg_ms = crossfade_ms_on(bus);
    let raw_start = bus.mix_start_speaker_frame.load(Ordering::Acquire);
    let total = bus.mix_total_speaker_frames.load(Ordering::Acquire);
    let mix_gen = bus.mix_generation.load(Ordering::Acquire);

    if raw_start > 0 && total > 0 {
        let start = raw_start - 1;
        let sr = u64::from(
            bus.mix_speaker_sample_rate
                .load(Ordering::Acquire)
                .max(8_000),
        );
        let eff_dur_ms = ((total.saturating_mul(1_000)) / sr).max(1) as u32;
        if speaker_frame < start {
            let cushion_rem_ms = (((start - speaker_frame).saturating_mul(1_000)) / sr) as u32;
            return CrossfadeTelemetry {
                phase: CrossfadeUiPhase::Preparing,
                progress: 0.0,
                duration_ms: eff_dur_ms,
                configured_ms: cfg_ms,
                speaker_locked: true,
                cushion_remaining_ms: cushion_rem_ms,
                mix_generation: mix_gen,
            };
        }
        let end = start.saturating_add(total);
        if speaker_frame < end {
            let progress = ((speaker_frame - start) as f32 / (total as f32)).clamp(0.0, 1.0);
            return CrossfadeTelemetry {
                phase: CrossfadeUiPhase::Mixing,
                progress,
                duration_ms: eff_dur_ms,
                configured_ms: cfg_ms,
                speaker_locked: true,
                cushion_remaining_ms: 0,
                mix_generation: mix_gen,
            };
        }
        return CrossfadeTelemetry {
            phase: CrossfadeUiPhase::Idle,
            progress: 0.0,
            duration_ms: eff_dur_ms,
            configured_ms: cfg_ms,
            speaker_locked: true,
            cushion_remaining_ms: 0,
            mix_generation: mix_gen,
        };
    }

    let phase = match bus.crossfade_phase.load(Ordering::Acquire) {
        PHASE_CAPTURING | PHASE_TAIL_READY | PHASE_HANDOFF_ARMED => CrossfadeUiPhase::Preparing,
        PHASE_MIXING => CrossfadeUiPhase::Mixing,
        _ => CrossfadeUiPhase::Idle,
    };
    let progress = if phase == CrossfadeUiPhase::Mixing {
        crossfade_progress_on(bus)
    } else {
        0.0
    };
    CrossfadeTelemetry {
        phase,
        progress,
        duration_ms: cfg_ms,
        configured_ms: cfg_ms,
        speaker_locked: false,
        cushion_remaining_ms: 0,
        mix_generation: mix_gen,
    }
}

pub fn crossfade_telemetry_at_frame(speaker_frame: u64) -> CrossfadeTelemetry {
    crossfade_telemetry_at_frame_on(default_audio_bus(), speaker_frame)
}

/// Lock-free speaker-synchronized crossfade telemetry using the current hardware ring frame.
#[inline]
#[must_use]
pub fn crossfade_telemetry_on(bus: &AudioRuntimeBus) -> CrossfadeTelemetry {
    crossfade_telemetry_at_frame_on(bus, bus.current_speaker_frame())
}

pub fn crossfade_telemetry() -> CrossfadeTelemetry {
    crossfade_telemetry_on(default_audio_bus())
}

/// Lock-free UI snapshot returning `(phase, mix_progress_0_to_1, configured_crossfade_ms)`.
#[inline]
pub fn crossfade_ui_snapshot_on(bus: &AudioRuntimeBus) -> (CrossfadeUiPhase, f32, u32) {
    let t = crossfade_telemetry_on(bus);
    (t.phase, t.progress, t.configured_ms)
}

pub fn crossfade_ui_snapshot() -> (CrossfadeUiPhase, f32, u32) {
    crossfade_ui_snapshot_on(default_audio_bus())
}

/// Compact diagnostic status string for per-second FPS/telemetry logging.
#[must_use]
pub fn crossfade_status_label_on(bus: &AudioRuntimeBus) -> String {
    match bus.crossfade_phase.load(Ordering::Relaxed) {
        PHASE_IDLE => "idle".to_string(),
        PHASE_CAPTURING => "capturing".to_string(),
        PHASE_TAIL_READY => "tail_ready".to_string(),
        PHASE_HANDOFF_ARMED => "handoff".to_string(),
        PHASE_MIXING => {
            let pct = (bus.crossfade_progress_per_mille.load(Ordering::Relaxed) / 10).min(100);
            format!("mixing({pct}%)")
        }
        _ => "unknown".to_string(),
    }
}

pub fn crossfade_status_label() -> String {
    crossfade_status_label_on(default_audio_bus())
}

/// Arms crossfade handoff right when the incoming track takes over so `start()` or the first
/// incoming `write()` begins blending against the captured outgoing tail.
pub fn arm_crossfade_handoff_on(bus: &AudioRuntimeBus) {
    // Only arm if we are in Capturing or TailReady (do not clobber Idle or an already-active mix).
    let armed_from_ready = bus
        .crossfade_phase
        .compare_exchange(
            PHASE_TAIL_READY,
            PHASE_HANDOFF_ARMED,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok();
    let armed_from_cap = !armed_from_ready
        && bus
            .crossfade_phase
            .compare_exchange(
                PHASE_CAPTURING,
                PHASE_HANDOFF_ARMED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok();
    if armed_from_ready || armed_from_cap {
        super::log_server::push_log(
            "INFO",
            &format!(
                "[XFADE] Handoff armed (from={}, tail_samples={}, ring={}ms)",
                if armed_from_ready {
                    "tail_ready"
                } else {
                    "capturing"
                },
                bus.crossfade_tail_captured_samples.load(Ordering::Relaxed),
                super::audio::current_ring_buffered_ms(),
            ),
        );
    }
}

pub fn arm_crossfade_handoff() {
    arm_crossfade_handoff_on(default_audio_bus())
}

/// Cancels any active, capturing, or armed crossfade (used on manual seek/pause/stop/skip).
pub fn cancel_crossfade_on(bus: &AudioRuntimeBus) {
    let prev = bus.crossfade_phase.swap(PHASE_IDLE, Ordering::AcqRel);
    let seq = bus.crossfade_seq.fetch_add(1, Ordering::AcqRel) + 1;
    bus.crossfade_cancel_seq.store(seq, Ordering::Release);
    bus.mix_start_speaker_frame.store(0, Ordering::Release);
    bus.mix_total_speaker_frames.store(0, Ordering::Release);
    bus.crossfade_tail_captured_samples
        .store(0, Ordering::Release);
    bus.crossfade_progress_per_mille.store(0, Ordering::Release);
    if prev != PHASE_IDLE {
        super::log_server::push_log(
            "INFO",
            &format!(
                "[XFADE] Cancelled (prev_phase={prev}, ring={}ms)",
                super::audio::current_ring_buffered_ms()
            ),
        );
    }
}

pub fn cancel_crossfade() {
    cancel_crossfade_on(default_audio_bus())
}
