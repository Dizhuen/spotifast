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
const LUT_SEGMENTS: usize = 256;
const LUT_LEN: usize = LUT_SEGMENTS + 1;

/// Exact inverse of `i16::MAX` for symmetric round-trip quantization (`f32 -> i16 -> f32`).
const INV_I16_MAX: f32 = 1.0 / 32_767.0;

/// Peak amplitude threshold for trailing silence trimming (`130 / 32767 ≈ -48.0 dBFS`).
const TRAILING_SILENCE_PEAK_I16: u16 = 130;

/// Peak amplitude threshold for incoming leading digital silence (`0.002 ≈ -54.0 dBFS`).
const LEADING_SILENCE_PEAK_F32: f32 = 0.002;

/// Selectable crossfade gain curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum CrossfadeCurve {
    /// Classic constant-power $\cos(\frac{\pi}{2} t) / \sin(\frac{\pi}{2} t)$ curve.
    /// Maintains constant acoustic energy ($g_{\text{out}}^2 + g_{\text{in}}^2 = 1$) for
    /// uncorrelated music tracks.
    #[default]
    EqualPower = 0,
    /// $C^2$-smooth raised-cosine warped equal-power curve.
    /// Zero slope at both entry and exit ($g'(0) = g'(1) = 0$) while preserving exact
    /// constant power throughout.
    SmoothS = 1,
    /// Asymmetric DJ-style warm overlap: Track B blooms in smoothly while Track A holds
    /// presence briefly before gliding out, energy-normalized so total power stays $\le 1$.
    Harmonic = 2,
    /// Constant-amplitude linear fade ($g_{\text{out}} + g_{\text{in}} = 1$).
    /// Ideal for correlated signals, ambient/classical passages, and Repeat-One loops.
    Linear = 3,
}

impl CrossfadeCurve {
    pub const ALL: [Self; 4] = [
        Self::EqualPower,
        Self::SmoothS,
        Self::Harmonic,
        Self::Linear,
    ];

    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::SmoothS,
            2 => Self::Harmonic,
            3 => Self::Linear,
            _ => Self::EqualPower,
        }
    }

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn next(self) -> Self {
        match self {
            Self::EqualPower => Self::SmoothS,
            Self::SmoothS => Self::Harmonic,
            Self::Harmonic => Self::Linear,
            Self::Linear => Self::EqualPower,
        }
    }

    #[inline]
    pub const fn prev(self) -> Self {
        match self {
            Self::EqualPower => Self::Linear,
            Self::SmoothS => Self::EqualPower,
            Self::Harmonic => Self::SmoothS,
            Self::Linear => Self::Harmonic,
        }
    }

    #[inline]
    pub const fn label_ru(self) -> &'static str {
        match self {
            Self::EqualPower => "Равная мощность",
            Self::SmoothS => "Плавная S-кривая",
            Self::Harmonic => "Гармоничная",
            Self::Linear => "Линейная",
        }
    }

    #[inline]
    pub const fn short_hint_ru(self) -> &'static str {
        match self {
            Self::EqualPower => "Стандартный DJ-переход без провала громкости",
            Self::SmoothS => "Максимально мягкое начало и завершение перехода",
            Self::Harmonic => "Тёплое наложение: новый трек вступает заранее",
            Self::Linear => "Без пика суммы — идеально для повтора и классики",
        }
    }
}

/// Precomputed 256-segment gain LUT for one curve (~2 KB, fits in Cortex-A9 L1 cache).
#[repr(align(32))]
struct CurveLut {
    out_gain: [f32; LUT_LEN],
    in_gain: [f32; LUT_LEN],
}

impl CurveLut {
    fn build(curve: CrossfadeCurve) -> Self {
        let mut out_gain = [0.0f32; LUT_LEN];
        let mut in_gain = [0.0f32; LUT_LEN];
        for i in 0..LUT_LEN {
            if i == 0 {
                out_gain[i] = 1.0;
                in_gain[i] = 0.0;
                continue;
            }
            if i == LUT_SEGMENTS {
                out_gain[i] = 0.0;
                in_gain[i] = 1.0;
                continue;
            }
            let t = i as f32 / LUT_SEGMENTS as f32;
            let (og, ig) = match curve {
                CrossfadeCurve::EqualPower => {
                    let (s, c) = (t * FRAC_PI_2).sin_cos();
                    (c, s)
                }
                CrossfadeCurve::SmoothS => {
                    let u = 0.5 * (1.0 - (PI * t).cos());
                    let (s, c) = (u * FRAC_PI_2).sin_cos();
                    (c, s)
                }
                CrossfadeCurve::Harmonic => {
                    // Track B blooms in smoothly over [0.0, 0.78]; Track A holds for [0.0, 0.22]
                    // then glides out over [0.22, 1.0], energy-normalized to constant power <= 1.
                    let u_in = (t / 0.78).clamp(0.0, 1.0);
                    let u_out = ((t - 0.22) / 0.78).clamp(0.0, 1.0);
                    let w_in = 0.5 * (1.0 - (PI * u_in).cos());
                    let w_out = 0.5 * (1.0 - (PI * u_out).cos());
                    let raw_in = (w_in * FRAC_PI_2).sin();
                    let raw_out = (w_out * FRAC_PI_2).cos();
                    let power = raw_out * raw_out + raw_in * raw_in;
                    let scale = if power > 1.0 { 1.0 / power.sqrt() } else { 1.0 };
                    (raw_out * scale, raw_in * scale)
                }
                CrossfadeCurve::Linear => (1.0 - t, t),
            };
            out_gain[i] = og;
            in_gain[i] = ig;
        }
        Self { out_gain, in_gain }
    }

    /// Evaluates `(out_gain, in_gain)` at normalized progress `t in [0.0, 1.0]` using
    /// linear interpolation between adjacent LUT entries (zero trig calls).
    #[inline(always)]
    fn sample(&self, t: f32) -> (f32, f32) {
        let clamped = t.clamp(0.0, 1.0);
        let scaled = clamped * LUT_SEGMENTS as f32;
        let idx = (scaled as usize).min(LUT_SEGMENTS - 1);
        let frac = scaled - idx as f32;
        let og0 = self.out_gain[idx];
        let og1 = self.out_gain[idx + 1];
        let ig0 = self.in_gain[idx];
        let ig1 = self.in_gain[idx + 1];
        (og0 + (og1 - og0) * frac, ig0 + (ig1 - ig0) * frac)
    }
}

struct AllCurveLuts {
    curves: [CurveLut; 4],
}

fn curve_lut(curve: CrossfadeCurve) -> &'static CurveLut {
    static LUTS: OnceLock<AllCurveLuts> = OnceLock::new();
    let all = LUTS.get_or_init(|| AllCurveLuts {
        curves: [
            CurveLut::build(CrossfadeCurve::EqualPower),
            CurveLut::build(CrossfadeCurve::SmoothS),
            CurveLut::build(CrossfadeCurve::Harmonic),
            CurveLut::build(CrossfadeCurve::Linear),
        ],
    });
    &all.curves[curve.as_u8() as usize]
}

/// Evaluates `(out_gain, in_gain)` for a given `curve` at progress `t in [0.0, 1.0]`.
#[inline]
pub fn evaluate_curve(curve: CrossfadeCurve, t: f32) -> (f32, f32) {
    curve_lut(curve).sample(t)
}

/// $C^1$-continuous rational soft-knee headroom protector.
///
/// - Bit-exact transparent for `|x| <= 0.89125` (`-1.0 dBFS`).
/// - Smoothly compresses peaks above `-1.0 dBFS` asymptotically toward `±1.0`, eliminating
///   hard-clipping distortion during equal-power overlaps without extra latency or filter state.
#[inline(always)]
pub fn soft_knee_limit(x: f32) -> f32 {
    const KNEE: f32 = 0.891_250_9; // 10^(-1.0 / 20.0)
    const HEADROOM: f32 = 1.0 - KNEE;
    let ax = x.abs();
    if ax <= KNEE {
        x
    } else {
        let excess = ax - KNEE;
        let limited = KNEE + HEADROOM * (excess / (excess + HEADROOM));
        limited.copysign(x)
    }
}

/// Rounds and clamps an `f32` sample in `[-1.0, 1.0]` to symmetric `i16` (`±32767`).
#[inline(always)]
pub fn f32_to_s16_symmetric(sample: f32) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0) * 32_767.0;
    let rounded = if clamped >= 0.0 {
        clamped + 0.5
    } else {
        clamped - 0.5
    };
    rounded as i16
}

/// Global lock-free crossfade control plane.
///
/// Hot-path guarantee: when no crossfade is active, `phase() == PHASE_IDLE` is checked with a
/// single `Relaxed` atomic load (zero RMWs, zero memory barriers).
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

/// Result of feeding a pre-volume, post-EQ/Limiter/Resampler stereo packet into the crossfade
/// engine during the capture/wait phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureStep {
    /// Not capturing — proceed with normal playback pipeline.
    PassThrough,
    /// Packet is part of the live cushion (first `cushion_len` interleaved samples must be
    /// played normally through volume/sleep/ring); any remaining samples were already captured
    /// into the outgoing tail.
    CushionSlice {
        cushion_len: usize,
        /// Yield briefly (`3 ms`) every few packets so cushion fill never starves TV UI.
        should_yield: bool,
    },
    /// Entire packet was absorbed into the outgoing tail (do not push to live ring).
    AbsorbedIntoTail {
        /// Whether caller should yield briefly (`3 ms`) to pace CPU decode burst.
        should_yield: bool,
    },
    /// Tail is already full and waiting for Track B handoff — drop packet before DSP.
    DropWaitingHandoff,
}

/// Per-sink crossfade DSP & buffer engine owned exclusively by the audio sink thread.
pub struct CrossfadeEngine {
    bus: Arc<AudioRuntimeBus>,
    capture_seen: u64,
    cancel_seen: u64,
    capturing: bool,
    waiting_handoff: bool,
    mixing: bool,
    target_samples: usize,
    tail: Vec<i16>,
    tail_sample_rate: u32,
    capture_packets: u32,
    mix_pos_frames: usize,
    mix_total_frames: usize,
    active_curve: CrossfadeCurve,
    smart_silence_active: bool,
    leading_silence_skipped_frames: usize,
    max_leading_silence_frames: usize,
    underruns_at_handoff: u64,
    target_cushion_samples: usize,
    cushion_pushed_samples: usize,
    capture_started_at: Option<std::time::Instant>,
    last_yield_at: Option<std::time::Instant>,
    mix_started_at: Option<std::time::Instant>,
    cushion_logged: bool,
}

impl Default for CrossfadeEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl CrossfadeEngine {
    pub fn new() -> Self {
        Self::with_bus(Arc::clone(default_audio_bus()))
    }

    pub fn with_bus(bus: Arc<AudioRuntimeBus>) -> Self {
        let last_cap = bus.crossfade_capture_seq.load(Ordering::Acquire);
        let last_can = bus.crossfade_cancel_seq.load(Ordering::Acquire);
        Self {
            bus,
            capture_seen: last_cap,
            cancel_seen: last_can,
            capturing: false,
            waiting_handoff: false,
            mixing: false,
            target_samples: 0,
            tail: Vec::new(),
            tail_sample_rate: 48_000,
            capture_packets: 0,
            mix_pos_frames: 0,
            mix_total_frames: 0,
            active_curve: CrossfadeCurve::EqualPower,
            smart_silence_active: true,
            leading_silence_skipped_frames: 0,
            max_leading_silence_frames: 0,
            underruns_at_handoff: 0,
            target_cushion_samples: 0,
            cushion_pushed_samples: 0,
            capture_started_at: None,
            last_yield_at: None,
            mix_started_at: None,
            cushion_logged: false,
        }
    }

    /// Ultra-cheap fast-path check: returns `true` only if there is any pending control signal
    /// or local active state. When crossfade is idle, costs 1 `Relaxed` load.
    #[inline(always)]
    pub fn is_idle_fast(&self) -> bool {
        !self.capturing
            && !self.waiting_handoff
            && !self.mixing
            && self.bus.crossfade_phase.load(Ordering::Relaxed) == PHASE_IDLE
    }

    #[inline(always)]
    pub fn is_capturing(&self) -> bool {
        self.capturing
    }

    #[inline]
    pub fn is_waiting_handoff(&self) -> bool {
        self.waiting_handoff
    }

    #[inline]
    pub fn is_mixing(&self) -> bool {
        self.mixing
    }

    #[inline]
    pub fn mix_pos_frames(&self) -> usize {
        self.mix_pos_frames
    }

    #[inline]
    pub fn mix_total_frames(&self) -> usize {
        self.mix_total_frames
    }

    #[inline]
    pub fn has_tail(&self) -> bool {
        !self.tail.is_empty()
    }

    /// Returns `true` if `stop()` should preserve the live ring and captured tail rather than
    /// flushing (because a crossfade handoff is in flight and has not been cancelled).
    pub fn should_preserve_on_stop(&mut self) -> bool {
        // Poll cancellation FIRST so a `cancel_crossfade_on(&self.bus)` issued right before `sink.stop()`
        // is honored immediately without waiting for another `write()`.
        self.poll_cancel();

        // If Track B ended mid-crossfade, finish/clear mixing so Track A's leftover tail never
        // bleeds into Track C.
        if self.mixing {
            self.clear();
            return false;
        }

        let preserve = (self.capturing || self.waiting_handoff)
            && !self.tail.is_empty()
            && is_crossfade_capturing_or_ready_on(&self.bus);
        if preserve {
            self.capturing = false;
            self.waiting_handoff = true;
            if self.smart_silence_active {
                self.trim_tail_silence();
            }
            if self.bus.crossfade_phase.load(Ordering::Acquire) == PHASE_CAPTURING {
                self.bus
                    .crossfade_phase
                    .store(PHASE_TAIL_READY, Ordering::Release);
            }
        }
        preserve
    }

    /// Polls `self.bus.crossfade_cancel_seq` and clears local state only if a cancellation happened
    /// *after* the latest capture request (preventing a stale idle-time cancel from swallowing
    /// a newly issued `begin_crossfade_capture()`).
    #[inline]
    pub fn poll_cancel(&mut self) -> bool {
        let cancel_seq = self.bus.crossfade_cancel_seq.load(Ordering::Acquire);
        if cancel_seq != self.cancel_seen {
            self.cancel_seen = cancel_seq;
            let capture_seq = self.bus.crossfade_capture_seq.load(Ordering::Acquire);
            if cancel_seq > capture_seq {
                self.capture_seen = capture_seq;
                self.clear();
                return true;
            }
            // A newer capture was issued after this stale cancel: drop only obsolete local
            // state without advancing `self.capture_seen` or clobbering `PHASE_CAPTURING`.
            self.capturing = false;
            self.waiting_handoff = false;
            self.mixing = false;
            self.tail.clear();
        }
        false
    }

    /// Clears all local crossfade state and trims tail memory if crossfade was shrunk/disabled.
    pub fn clear(&mut self) {
        self.capturing = false;
        self.waiting_handoff = false;
        self.mixing = false;
        self.target_samples = 0;
        self.capture_packets = 0;
        self.mix_pos_frames = 0;
        self.mix_total_frames = 0;
        self.leading_silence_skipped_frames = 0;
        self.tail.clear();

        // Keep memory footprint tight on 1 GB RAM webOS TVs:
        // shrink immediately when disabled, or when capacity exceeds 2x current configured target.
        let cf_ms = crossfade_ms_on(&self.bus);
        if cf_ms == 0 {
            self.tail.shrink_to(0);
        } else {
            let max_needed = ((cf_ms as usize).saturating_mul(self.tail_sample_rate as usize)
                / 1_000)
                .saturating_mul(2)
                .saturating_add(4_096);
            if self.tail.capacity() > max_needed.saturating_mul(2) {
                self.tail.shrink_to(max_needed);
            }
        }

        self.bus
            .crossfade_tail_captured_samples
            .store(0, Ordering::Release);
        self.bus
            .crossfade_progress_per_mille
            .store(0, Ordering::Release);
        if self.bus.crossfade_phase.load(Ordering::Acquire) != PHASE_IDLE {
            let _ = self.bus.crossfade_phase.compare_exchange(
                PHASE_MIXING,
                PHASE_IDLE,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    /// Activates crossfade mixing from `Sink::start()`, which `librespot` may invoke for
    /// incoming Track B *before* `PlayerEvent::TrackChanged` arrives on the async event loop.
    ///
    /// Returns `true` if mixing just activated (caller MUST reset EQ/Limiter/Resampler).
    pub fn try_activate_on_start(
        &mut self,
        output_sample_rate: u32,
        current_underruns: u64,
    ) -> bool {
        self.poll_cancel();
        if self.mixing {
            return false;
        }
        let phase = self.bus.crossfade_phase.load(Ordering::Acquire);
        let eligible = phase == PHASE_HANDOFF_ARMED
            || self.waiting_handoff
            || self.capturing
            || matches!(phase, PHASE_CAPTURING | PHASE_TAIL_READY);
        if !eligible || self.tail.len() < 4 {
            return false;
        }
        self.bus
            .crossfade_phase
            .store(PHASE_MIXING, Ordering::Release);
        self.finish_activate_mixing(output_sample_rate, current_underruns)
    }

    /// Checks whether a handoff has been armed for incoming Track B inside `Sink::write()`.
    ///
    /// Returns `true` if mixing just activated (caller MUST reset EQ/Limiter/Resampler so zero
    /// stale Track A delay-line audio leaks into Track B!).
    pub fn try_activate_handoff(
        &mut self,
        output_sample_rate: u32,
        current_underruns: u64,
    ) -> bool {
        self.poll_cancel();

        if self.mixing {
            return false;
        }

        if self.bus.crossfade_phase.load(Ordering::Acquire) != PHASE_HANDOFF_ARMED {
            return false;
        }

        if self
            .bus
            .crossfade_phase
            .compare_exchange(
                PHASE_HANDOFF_ARMED,
                PHASE_MIXING,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return false;
        }
        self.finish_activate_mixing(output_sample_rate, current_underruns)
    }

    fn finish_activate_mixing(&mut self, output_sample_rate: u32, current_underruns: u64) -> bool {
        if self.tail.len() < 4 {
            // Nothing meaningful to blend — fall back to clean Track B start.
            self.clear();
            return false;
        }

        let underrun_delta = current_underruns.saturating_sub(self.underruns_at_handoff);
        if underrun_delta > 0 {
            super::log_server::push_log(
                "WARN",
                &format!(
                    "[XFADE] Mixing after {underrun_delta} underrun callbacks during slow load (ring={}ms)",
                    super::audio::current_ring_buffered_ms()
                ),
            );
        }

        if self.smart_silence_active {
            self.trim_tail_silence();
        }

        let total_frames = self.tail.len() / 2;
        if total_frames < 2 {
            self.clear();
            return false;
        }

        self.capturing = false;
        self.waiting_handoff = false;
        self.mixing = true;
        self.mix_pos_frames = 0;
        self.mix_total_frames = total_frames;
        self.active_curve = crossfade_curve_on(&self.bus);
        self.smart_silence_active = crossfade_smart_silence_on(&self.bus);
        self.leading_silence_skipped_frames = 0;
        self.max_leading_silence_frames = ((output_sample_rate.max(8_000) as usize)
            * MAX_LEADING_SILENCE_SKIP_MS as usize)
            / 1_000;
        self.mix_started_at = Some(std::time::Instant::now());
        self.bus
            .crossfade_progress_per_mille
            .store(0, Ordering::Release);
        let dur_ms = (total_frames as u64 * 1_000) / output_sample_rate.max(8_000) as u64;
        super::log_server::push_log(
            "INFO",
            &format!(
                "[XFADE] Mixing started: frames={total_frames} ({dur_ms}ms), curve={:?}, smart_silence={}, ring={}ms",
                self.active_curve,
                self.smart_silence_active,
                super::audio::current_ring_buffered_ms(),
            ),
        );
        true
    }

    /// Polls for a new `begin_crossfade_capture()` trigger.
    ///
    /// Computes the exact cushion delta `needed_cushion = target_cushion - already_buffered`
    /// so we NEVER overflow the SPSC ring buffer or bloat latency beyond `CROSSFADE_CUSHION_MS`.
    pub fn poll_capture_trigger(
        &mut self,
        output_sample_rate: u32,
        ring_buffered_samples: usize,
        current_underruns: u64,
    ) {
        self.poll_cancel();

        let cap_seq = self.bus.crossfade_capture_seq.load(Ordering::Acquire);
        if cap_seq == self.capture_seen {
            return;
        }
        self.capture_seen = cap_seq;

        let cf_ms = crossfade_ms_on(&self.bus);
        if cf_ms == 0 {
            self.clear();
            return;
        }

        let out_rate = output_sample_rate.max(8_000) as usize;
        let target_samples = ((cf_ms as usize).saturating_mul(out_rate) / 1_000)
            .saturating_mul(2)
            .min((MAX_CROSSFADE_MS as usize) * 96 * 2);

        let cushion_ms = effective_cushion_ms(cf_ms);
        let target_cushion_samples =
            ((cushion_ms as usize).saturating_mul(out_rate) / 1_000).saturating_mul(2);

        self.tail.clear();
        if self.tail.capacity() < target_samples {
            self.tail.reserve(target_samples - self.tail.len());
        }
        self.tail_sample_rate = output_sample_rate.max(8_000);
        self.target_samples = target_samples;
        let needed_cushion = target_cushion_samples.saturating_sub(ring_buffered_samples);
        self.target_cushion_samples = target_cushion_samples;
        self.cushion_pushed_samples = 0;
        self.capturing = true;
        self.waiting_handoff = false;
        self.mixing = false;
        self.capture_packets = 0;
        self.mix_pos_frames = 0;
        self.mix_total_frames = 0;
        self.smart_silence_active = crossfade_smart_silence_on(&self.bus);
        self.underruns_at_handoff = current_underruns;
        let now = std::time::Instant::now();
        self.capture_started_at = Some(now);
        self.last_yield_at = Some(now);
        self.cushion_logged = false;

        self.bus
            .crossfade_tail_sample_rate
            .store(self.tail_sample_rate, Ordering::Release);
        super::log_server::push_log(
            "INFO",
            &format!(
                "[XFADE] Capture armed: cf={}ms, target_samples={}, needed_cushion_samples={} (ring_buf={}), rate={}",
                cf_ms, target_samples, needed_cushion, ring_buffered_samples, out_rate
            ),
        );
        self.bus
            .crossfade_tail_captured_samples
            .store(0, Ordering::Release);
        self.bus
            .crossfade_progress_per_mille
            .store(0, Ordering::Release);
    }

    /// Processes a post-EQ/Limiter/Resampler (pre-volume!) stereo `f32` packet during capture.
    ///
    /// - Cushion samples are returned via `CaptureStep::CushionSlice { cushion_len }` so the
    ///   caller applies live volume + sleep fade + ring push.
    /// - Tail samples are quantized symmetrically (`±32767`) into `self.tail` **pre-volume**,
    ///   so any live volume/sleep changes during the 1–12 s crossfade affect both tracks equally.
    pub fn process_capture_packet(
        &mut self,
        resampled_stereo: &[f32],
        ring_buffered_samples: usize,
        _current_underruns: u64,
    ) -> CaptureStep {
        if self.poll_cancel() {
            return CaptureStep::PassThrough;
        }
        if self.waiting_handoff {
            return CaptureStep::DropWaitingHandoff;
        }
        if !self.capturing {
            return CaptureStep::PassThrough;
        }

        let mut offset = 0usize;
        let mut cushion_len = 0usize;

        // Dynamic net cushion: fill live ring until it genuinely holds `target_cushion_samples`
        // (compensating for real-time SDL2 drain during cushion fill), capped at 1.5x target.
        let max_cushion_push = self.target_cushion_samples.saturating_mul(3) / 2;
        if self.tail.is_empty()
            && ring_buffered_samples < self.target_cushion_samples
            && self.cushion_pushed_samples < max_cushion_push
        {
            let deficit = self
                .target_cushion_samples
                .saturating_sub(ring_buffered_samples)
                .min(max_cushion_push.saturating_sub(self.cushion_pushed_samples));
            let take = (resampled_stereo.len().min(deficit)) & !1;
            if take > 0 {
                cushion_len = take;
                self.cushion_pushed_samples = self.cushion_pushed_samples.saturating_add(take);
                offset = take;
            }
        }

        if offset < resampled_stereo.len() {
            let remaining_needed = self.target_samples.saturating_sub(self.tail.len());
            let tail_slice = &resampled_stereo[offset..];
            let take = tail_slice.len().min(remaining_needed) & !1;
            self.tail.reserve(take);
            for &s in &tail_slice[..take] {
                self.tail.push(f32_to_s16_symmetric(s));
            }
            self.bus.crossfade_tail_captured_samples.store(
                self.tail.len().min(u32::MAX as usize) as u32,
                Ordering::Release,
            );

            if !self.cushion_logged {
                self.cushion_logged = true;
                let elapsed_ms = self
                    .capture_started_at
                    .map(|t| t.elapsed().as_millis())
                    .unwrap_or(0);
                super::log_server::push_log(
                    "INFO",
                    &format!(
                        "[XFADE] Cushion filled in {elapsed_ms}ms (ring={}ms)",
                        super::audio::current_ring_buffered_ms()
                    ),
                );
            }
            if self.tail.len() >= self.target_samples {
                let raw_samples = self.tail.len();
                if self.smart_silence_active {
                    self.trim_tail_silence();
                }
                let final_samples = self.tail.len();
                self.capturing = false;
                self.waiting_handoff = true;
                let elapsed_ms = self
                    .capture_started_at
                    .map(|t| t.elapsed().as_millis())
                    .unwrap_or(0);
                super::log_server::push_log(
                    "INFO",
                    &format!(
                        "[XFADE] Tail ready in {elapsed_ms}ms: raw={raw_samples} trimmed={final_samples} samples, ring={}ms",
                        super::audio::current_ring_buffered_ms()
                    ),
                );
                // Only transition CAPTURING -> TAIL_READY so a concurrent cancel_crossfade_on(&self.bus)
                // setting PHASE_IDLE can never be resurrected.
                let _ = self.bus.crossfade_phase.compare_exchange(
                    PHASE_CAPTURING,
                    PHASE_TAIL_READY,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }

        self.capture_packets = self.capture_packets.wrapping_add(1);
        // Wall-clock-budgeted cooperative yield every 12 ms (invariant to Vorbis short blocks
        // and immune to ARMv7 Linux timer_slack on thread::sleep).
        let should_yield = if self.capturing {
            let now = std::time::Instant::now();
            let due = self.last_yield_at.is_none_or(|t| {
                now.saturating_duration_since(t) >= std::time::Duration::from_millis(12)
            });
            if due {
                self.last_yield_at = Some(now);
            }
            due
        } else {
            false
        };
        if cushion_len > 0 {
            CaptureStep::CushionSlice {
                cushion_len,
                should_yield,
            }
        } else {
            CaptureStep::AbsorbedIntoTail { should_yield }
        }
    }

    /// Blends an incoming Track B stereo `f32` packet (post-EQ/Limiter/Resampler, pre-volume)
    /// in-place with the captured outgoing Track A tail using 64-frame NEON-friendly micro-blocks
    /// and $C^1$ soft-knee headroom protection.
    ///
    /// Returns `true` if the packet was pure leading digital silence and was skipped by Smart
    /// Silence (caller should return `Ok(())` without pushing this silent packet to the ring).
    pub fn mix_incoming_in_place(&mut self, incoming_stereo: &mut [f32]) -> bool {
        if !self.mixing {
            return false;
        }

        let packet_frames = incoming_stereo.len() / 2;
        if packet_frames == 0 {
            return false;
        }

        // Smart Silence: skip pure leading digital silence at the start of Track B (strictly
        // capped at MAX_LEADING_SILENCE_SKIP_MS so quiet intros are never swallowed).
        if self.smart_silence_active
            && self.mix_pos_frames == 0
            && self.leading_silence_skipped_frames < self.max_leading_silence_frames
            && is_packet_digital_silence(incoming_stereo)
        {
            self.leading_silence_skipped_frames += packet_frames;
            return true;
        }

        let total_frames = self.mix_total_frames.max(1);
        let inv_total = 1.0 / (total_frames as f32);
        let lut = curve_lut(self.active_curve);

        let mut frame_offset = 0usize;
        while frame_offset < packet_frames && self.mix_pos_frames < total_frames {
            let remaining_in_packet = packet_frames - frame_offset;
            let remaining_in_tail = total_frames - self.mix_pos_frames;
            let block_frames = remaining_in_packet
                .min(remaining_in_tail)
                .min(MIX_BLOCK_FRAMES);

            let t0 = (self.mix_pos_frames as f32) * inv_total;
            let t1 = ((self.mix_pos_frames + block_frames) as f32 * inv_total).min(1.0);
            let (g_out_0, g_in_0) = lut.sample(t0);
            let (g_out_1, g_in_1) = lut.sample(t1);

            let inv_block = if block_frames == MIX_BLOCK_FRAMES {
                1.0 / (MIX_BLOCK_FRAMES as f32)
            } else {
                1.0 / (block_frames as f32)
            };
            let dg_out = (g_out_1 - g_out_0) * inv_block;
            let dg_in = (g_in_1 - g_in_0) * inv_block;

            let in_start = frame_offset * 2;
            let in_end = in_start + block_frames * 2;
            let tail_start = self.mix_pos_frames * 2;
            let tail_end = tail_start + block_frames * 2;

            let in_block = &mut incoming_stereo[in_start..in_end];
            let tail_block = &self.tail[tail_start..tail_end];

            // Inner micro-block loop: zero trig, zero division, zero branches, zero bounds checks.
            // LLVM auto-vectorizes this cleanly to ARMv7 NEON vmla.f32.
            let mut g_out = g_out_0;
            let mut g_in = g_in_0;
            for (in_lr, tail_lr) in in_block
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(tail_block.as_chunks::<2>().0.iter())
            {
                let tl = (tail_lr[0] as f32) * INV_I16_MAX;
                let tr = (tail_lr[1] as f32) * INV_I16_MAX;
                in_lr[0] = tl * g_out + in_lr[0] * g_in;
                in_lr[1] = tr * g_out + in_lr[1] * g_in;
                g_out += dg_out;
                g_in += dg_in;
            }

            // Only run soft-knee headroom protection when the gain sum can exceed 1.0
            // (skipped completely for Linear curve and near curve endpoints!).
            if (g_out_0 + g_in_0) > 1.0001 || (g_out_1 + g_in_1) > 1.0001 {
                for s in in_block.iter_mut() {
                    *s = soft_knee_limit(*s);
                }
            }

            frame_offset += block_frames;
            self.mix_pos_frames += block_frames;
        }

        if self.mix_pos_frames >= total_frames {
            self.mixing = false;
            self.tail.clear();
            let elapsed_ms = self
                .mix_started_at
                .take()
                .map(|t| t.elapsed().as_millis())
                .unwrap_or(0);
            super::log_server::push_log(
                "INFO",
                &format!(
                    "[XFADE] Mixing completed in {elapsed_ms}ms (frames={total_frames}, skipped_silence_frames={}, ring={}ms)",
                    self.leading_silence_skipped_frames,
                    super::audio::current_ring_buffered_ms(),
                ),
            );
            let cf_ms = crossfade_ms_on(&self.bus);
            if cf_ms == 0 {
                self.tail.shrink_to(0);
            }
            self.bus
                .crossfade_tail_captured_samples
                .store(0, Ordering::Release);
            self.bus
                .crossfade_progress_per_mille
                .store(1_000, Ordering::Release);
            self.bus
                .crossfade_phase
                .store(PHASE_IDLE, Ordering::Release);
        } else {
            // Avoid 64-bit integer division (`__aeabi_uldivmod`) on Cortex-A9: use VFPv3 f32.
            let permille = ((self.mix_pos_frames as f32) * inv_total * 1_000.0) as u32;
            self.bus
                .crossfade_progress_per_mille
                .store(permille.min(999), Ordering::Relaxed);
        }

        false
    }

    /// Scans `self.tail` backward in 10 ms stereo blocks and trims trailing dead air below
    /// `-48 dBFS` while preserving at least `400 ms` (or the full tail if shorter) plus a
    /// `20 ms` reverb safety margin. Runs once per track transition (< 50 µs on Cortex-A9).
    fn trim_tail_silence(&mut self) {
        let rate = self.tail_sample_rate.max(8_000) as usize;
        let chunk_samples = ((rate / 100) * 2).max(2); // 10 ms stereo
        let min_keep_samples = ((rate * 400) / 1_000) * 2;
        if self.tail.len() <= min_keep_samples {
            return;
        }

        let mut end = self.tail.len() & !1;
        while end > min_keep_samples {
            let start = end.saturating_sub(chunk_samples).max(min_keep_samples) & !1;
            let peak = self.tail[start..end]
                .iter()
                .fold(0u16, |acc, &s| acc.max(s.unsigned_abs()));
            if peak >= TRAILING_SILENCE_PEAK_I16 {
                break;
            }
            end = start;
        }

        // Preserve 20 ms of natural decay margin after the last audible block.
        let margin = chunk_samples * 2;
        let new_len = (end + margin).min(self.tail.len()) & !1;
        if new_len < self.tail.len() {
            self.tail.truncate(new_len);
            self.bus.crossfade_tail_captured_samples.store(
                self.tail.len().min(u32::MAX as usize) as u32,
                Ordering::Release,
            );
        }
    }
}

/// Fast peak detector for pure digital leading silence (`-54 dBFS`).
#[inline]
pub fn is_packet_digital_silence(samples: &[f32]) -> bool {
    for &s in samples {
        if s.abs() >= LEADING_SILENCE_PEAK_F32 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_power_lut_matches_exact_trig_within_minus_100_db() {
        for i in 0..=1_000 {
            let t = i as f32 / 1_000.0;
            let (og, ig) = evaluate_curve(CrossfadeCurve::EqualPower, t);
            let expected_og = (t * FRAC_PI_2).cos();
            let expected_ig = (t * FRAC_PI_2).sin();
            assert!(
                (og - expected_og).abs() < 1e-5,
                "out_gain error at t={t}: got {og}, expected {expected_og}"
            );
            assert!(
                (ig - expected_ig).abs() < 1e-5,
                "in_gain error at t={t}: got {ig}, expected {expected_ig}"
            );
            let power = og * og + ig * ig;
            assert!((power - 1.0).abs() < 2e-5, "power drift at t={t}: {power}");
        }
    }

    #[test]
    fn all_curves_have_exact_endpoints_and_energy_bounds() {
        for curve in CrossfadeCurve::ALL {
            let (og0, ig0) = evaluate_curve(curve, 0.0);
            let (og1, ig1) = evaluate_curve(curve, 1.0);
            assert!((og0 - 1.0).abs() < 1e-6 && ig0.abs() < 1e-6);
            assert!(og1.abs() < 1e-6 && (ig1 - 1.0).abs() < 1e-6);

            for i in 0..=500 {
                let t = i as f32 / 500.0;
                let (og, ig) = evaluate_curve(curve, t);
                assert!((0.0..=1.0).contains(&og));
                assert!((0.0..=1.0).contains(&ig));
                match curve {
                    CrossfadeCurve::EqualPower | CrossfadeCurve::SmoothS => {
                        let p = og * og + ig * ig;
                        assert!((p - 1.0).abs() < 2e-5, "{curve:?} power={p} at t={t}");
                    }
                    CrossfadeCurve::Harmonic => {
                        let p = og * og + ig * ig;
                        assert!((0.999..=1.0001).contains(&p), "Harmonic power={p} at t={t}");
                    }
                    CrossfadeCurve::Linear => {
                        assert!(((og + ig) - 1.0).abs() < 1e-5);
                    }
                }
            }
        }
    }

    #[test]
    fn soft_knee_limiter_is_transparent_below_knee_and_strictly_bounded() {
        // Below -1 dBFS: bit-exact identity
        for &v in &[0.0f32, 0.25, -0.5, 0.89, -0.891] {
            assert_eq!(soft_knee_limit(v), v);
        }
        // Monotonic and strictly inside (-1.0, 1.0) even for extreme +6 dB overs
        let mut prev = 0.0f32;
        for i in 0..=200 {
            let x = i as f32 * 0.01;
            let y = soft_knee_limit(x);
            assert!(y >= prev, "non-monotonic at x={x}: {y} < {prev}");
            assert!(y < 1.0, "exceeded 1.0 at x={x}: {y}");
            assert_eq!(soft_knee_limit(-x), -y);
            prev = y;
        }
    }

    #[test]
    fn trailing_silence_trimmer_removes_dead_air_and_keeps_audible_tail() {
        let mut engine = CrossfadeEngine::new();
        engine.tail_sample_rate = 48_000;
        // 1.0s of audible tone + 2.0s of trailing silence (at 48 kHz stereo)
        let audible_samples = 48_000 * 2;
        let silent_samples = 96_000 * 2;
        engine.tail.resize(audible_samples + silent_samples, 0);
        for s in &mut engine.tail[..audible_samples] {
            *s = 12_000;
        }
        engine.trim_tail_silence();
        // Should trim almost all of the 2.0s silence while keeping 1.0s + ~20ms margin
        assert!(engine.tail.len() >= audible_samples);
        assert!(
            engine.tail.len() <= audible_samples + 4_000,
            "expected trailing silence trimmed, len={}",
            engine.tail.len()
        );
    }

    #[test]
    fn leading_silence_skip_respects_cap_and_passes_music() {
        let mut engine = CrossfadeEngine::new();
        engine.tail_sample_rate = 48_000;
        engine.tail = vec![10_000; 48_000]; // 500 ms stereo
        engine.mixing = true;
        engine.mix_pos_frames = 0;
        engine.mix_total_frames = 24_000;
        engine.smart_silence_active = true;
        engine.max_leading_silence_frames = 4_800; // 100 ms cap for test

        let mut silent_pkt = vec![0.0f32; 2_400 * 2]; // 50 ms
        assert!(engine.mix_incoming_in_place(&mut silent_pkt));
        assert!(engine.mix_incoming_in_place(&mut silent_pkt));
        // Third silent packet exceeds 100 ms cap -> must NOT be skipped
        assert!(!engine.mix_incoming_in_place(&mut silent_pkt));
        assert_eq!(engine.mix_pos_frames, 2_400);
    }

    #[test]
    fn stale_cancel_before_capture_does_not_swallow_next_crossfade() {
        set_crossfade_ms(500);
        let mut engine = CrossfadeEngine::new();
        // Simulate user pressing Seek/Pause while crossfade is idle.
        cancel_crossfade();
        assert!(engine.is_idle_fast());
        // Later, track approaches end and triggers crossfade capture.
        begin_crossfade_capture();
        assert!(!engine.is_idle_fast());
        engine.poll_capture_trigger(48_000, 0, 0);
        assert!(
            engine.is_capturing(),
            "stale cancel must not swallow new capture"
        );
        cancel_crossfade();
        set_crossfade_ms(DEFAULT_CROSSFADE_MS);
    }
}
