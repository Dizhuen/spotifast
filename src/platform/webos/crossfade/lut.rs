use super::*;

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
pub(super) struct CurveLut {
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
    pub(super) fn sample(&self, t: f32) -> (f32, f32) {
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

pub(super) fn curve_lut(curve: CrossfadeCurve) -> &'static CurveLut {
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
