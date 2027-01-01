//! Audiophile-grade real-time 10-band Auto-Equalizer for LG webOS 3.5.
//!
//! Runs directly on the pre-EQ stereo `f32` stream inside `WebOsAudioSink`:
//! - **Zero Spotify API quota** and **zero heap allocations** in the hot audio path.
//! - **Pink-noise-calibrated 1024-point Hann-windowed FFT** sampled every 4096 frames
//!   (~93 ms at 44.1 kHz, <0.15% of one Cortex-A9 core).
//! - **Bandwidth-normalized PSD (`P(f) * f`)** mapped to Spotifast's exact 10 Winamp
//!   EQ bands (`60..16000 Hz`), so pure pink noise measures identically `0.0 dB` across
//!   all bands despite uneven octave spacing.
//! - **Noise gate (-42 dBFS)** pauses learning on silence/intros/fade-outs.
//! - **Mean-centered tonal balance + 3-tap spatial smoothing** prevents loudness bias
//!   and jagged neighboring-band fighting.
//! - **Slew-rate limiting (~1.9 dB/s)** and **automatic preamp headroom compensation**
//!   prevent pumping, clicks, and clipping.
//! - **Two musical modes**: `LockPerTrack` (learns during first ~7.5 s of active audio,
//!   then locks for the rest of the track) and `Continuous` (slow 4.5 s musical EMA).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// FFT size for spectral analysis (power of two).
const FFT_SIZE: usize = 1024;
const FFT_HALF: usize = FFT_SIZE / 2;
/// Frames between consecutive FFT analyses (~93 ms at 44.1 kHz, ~85 ms at 48 kHz).
const HOP_FRAMES: usize = 4096;
/// Minimum mono RMS (~ -42 dBFS) required to accumulate spectral statistics.
const NOISE_GATE_RMS: f32 = 0.008;
/// Number of active (above-gate) analysis windows before `LockPerTrack` locks (~7.5 s).
const LOCK_WINDOWS: u32 = 80;
/// Maximum per-band correction in dB at 100% strength.
const MAX_CORRECTION_DB: f32 = 4.8;
/// Maximum slew per analysis step (~0.18 dB / 93 ms ≈ 1.9 dB/s).
const MAX_SLEW_DB_PER_STEP: f32 = 0.18;
/// Proportional correction damping so artistic tonal character is preserved.
const CORRECTION_DAMPING: f32 = 0.68;

/// Geometric midpoint boundaries (Hz) for Spotifast's 10 Winamp EQ bands:
/// `60, 170, 310, 600, 1000, 3000, 6000, 12000, 14000, 16000 Hz`.
const BAND_EDGES_HZ: [(f32, f32); 10] = [
    (25.0, 101.0),
    (101.0, 230.0),
    (230.0, 431.0),
    (431.0, 775.0),
    (775.0, 1732.0),
    (1732.0, 4243.0),
    (4243.0, 8485.0),
    (8485.0, 12961.0),
    (12961.0, 14967.0),
    (14967.0, 19000.0),
];

/// Operating mode of the automatic equalizer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoEqMode {
    #[default]
    Off,
    /// Adapts smoothly over the first ~7.5 s of active audio, then locks for the track.
    LockPerTrack,
    /// Continuously adapts with a slow 4.5 s musical EMA across the entire track.
    Continuous,
}

impl AutoEqMode {
    pub const fn next(self) -> Self {
        match self {
            Self::Off => Self::LockPerTrack,
            Self::LockPerTrack => Self::Continuous,
            Self::Continuous => Self::Off,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::Off => Self::Continuous,
            Self::LockPerTrack => Self::Off,
            Self::Continuous => Self::LockPerTrack,
        }
    }

    pub const fn label_ru(self) -> &'static str {
        match self {
            Self::Off => "Выкл",
            Self::LockPerTrack => "Фикс. трек",
            Self::Continuous => "Плавный",
        }
    }

    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Target tonal balance curve (in dB relative to ideal pink noise).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutoEqTarget {
    /// Tuned for thin TV speakers: controlled warmth, tamed 310 Hz boxiness & 3 kHz harshness, airy clarity.
    #[default]
    TvSpeakers,
    /// Natural studio/Harman pink-noise reference balance.
    Balanced,
    /// Lush cinema / evening listening curve with relaxed highs.
    Warm,
    /// Speech & vocal intelligibility focus.
    Vocal,
    /// Energetic V-curve with controlled punchy bass and crisp treble.
    BassPunch,
}

impl AutoEqTarget {
    pub const fn next(self) -> Self {
        match self {
            Self::TvSpeakers => Self::Balanced,
            Self::Balanced => Self::Warm,
            Self::Warm => Self::Vocal,
            Self::Vocal => Self::BassPunch,
            Self::BassPunch => Self::TvSpeakers,
        }
    }

    pub const fn prev(self) -> Self {
        match self {
            Self::TvSpeakers => Self::BassPunch,
            Self::Balanced => Self::TvSpeakers,
            Self::Warm => Self::Balanced,
            Self::Vocal => Self::Warm,
            Self::BassPunch => Self::Vocal,
        }
    }

    pub const fn label_ru(self) -> &'static str {
        match self {
            Self::TvSpeakers => "Динамики ТВ",
            Self::Balanced => "Сбалансир.",
            Self::Warm => "Тёплый",
            Self::Vocal => "Вокал",
            Self::BassPunch => "Панч-бас",
        }
    }

    /// Target spectral shape in dB relative to pink noise (`P(f) * f = const`).
    pub const fn target_db(self) -> [f32; 10] {
        match self {
            Self::TvSpeakers => [1.4, 1.0, -1.0, -0.4, 0.2, -1.2, 0.7, 1.1, 1.0, 0.8],
            Self::Balanced => [0.8, 0.3, 0.0, 0.0, 0.0, -0.3, -0.2, 0.0, -0.3, -0.6],
            Self::Warm => [2.2, 1.5, 0.5, 0.0, -0.4, -1.2, -1.4, -1.6, -1.8, -2.0],
            Self::Vocal => [-1.5, -0.6, -0.5, 0.5, 1.6, 1.5, 0.8, 0.0, -0.5, -0.8],
            Self::BassPunch => [2.6, 1.8, -0.4, -0.9, -0.4, 0.4, 1.4, 1.6, 1.2, 0.8],
        }
    }
}

/// Persisted user configuration for Auto-EQ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoEqConfig {
    #[serde(default)]
    pub mode: AutoEqMode,
    #[serde(default)]
    pub target: AutoEqTarget,
    /// Adaptation strength percentage (`25`, `50`, `75`, `100`).
    #[serde(default = "default_strength_pct")]
    pub strength_pct: u8,
}

const fn default_strength_pct() -> u8 {
    75
}

impl Default for AutoEqConfig {
    fn default() -> Self {
        Self {
            mode: AutoEqMode::Off,
            target: AutoEqTarget::TvSpeakers,
            strength_pct: default_strength_pct(),
        }
    }
}

impl AutoEqConfig {
    pub fn clamped(mut self) -> Self {
        self.strength_pct = self.strength_pct.clamp(25, 100);
        self
    }

    pub fn step_strength(self, up: bool) -> Self {
        let next = if up {
            match self.strength_pct {
                0..=37 => 50,
                38..=62 => 75,
                63..=87 => 100,
                _ => 25,
            }
        } else {
            match self.strength_pct {
                0..=37 => 100,
                38..=62 => 25,
                63..=87 => 50,
                _ => 75,
            }
        };
        Self {
            strength_pct: next,
            ..self
        }
    }
}

/// Live operational phase reported to the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoEqPhase {
    #[default]
    Off,
    WaitingAudio,
    Analyzing,
    Active,
    Locked,
}

impl AutoEqPhase {
    pub const fn label_ru(self) -> &'static str {
        match self {
            Self::Off => "Выкл",
            Self::WaitingAudio => "Ожидание звука",
            Self::Analyzing => "Анализ трека",
            Self::Active => "Адаптация",
            Self::Locked => "Зафиксирован",
        }
    }
}

/// Live telemetry snapshot exposed to the Equalizer UI.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AutoEqTelemetry {
    pub phase: AutoEqPhase,
    pub bands_db: [f32; 10],
    pub preamp_db: f32,
    pub progress_pct: u8,
}

struct SharedAutoEq {
    config: Mutex<AutoEqConfig>,
    telemetry: Mutex<AutoEqTelemetry>,
    config_gen: AtomicU64,
    track_gen: AtomicU64,
}

fn shared_auto_eq() -> &'static SharedAutoEq {
    static INSTANCE: OnceLock<SharedAutoEq> = OnceLock::new();
    INSTANCE.get_or_init(|| SharedAutoEq {
        config: Mutex::new(AutoEqConfig::default()),
        telemetry: Mutex::new(AutoEqTelemetry::default()),
        config_gen: AtomicU64::new(1),
        track_gen: AtomicU64::new(0),
    })
}

/// Updates global Auto-EQ configuration (called from UI / live bridge).
pub fn set_auto_eq_config(config: AutoEqConfig) {
    let clamped = config.clamped();
    let shared = shared_auto_eq();
    if let Ok(mut guard) = shared.config.lock() {
        if *guard == clamped {
            return;
        }
        *guard = clamped;
    }
    shared.config_gen.fetch_add(1, Ordering::Release);
    if !clamped.mode.is_enabled() {
        publish_telemetry(AutoEqTelemetry::default());
    }
}

/// Reads the current global Auto-EQ configuration.
pub fn get_auto_eq_config() -> AutoEqConfig {
    shared_auto_eq()
        .config
        .lock()
        .map(|g| *g)
        .unwrap_or_default()
}

/// Signals a track change to the Auto-EQ engine (resets lock-per-track learning).
pub fn notify_auto_eq_new_track() {
    shared_auto_eq().track_gen.fetch_add(1, Ordering::Release);
}

/// Returns the latest live Auto-EQ telemetry for UI visualization.
pub fn get_auto_eq_telemetry() -> AutoEqTelemetry {
    shared_auto_eq()
        .telemetry
        .lock()
        .map(|g| *g)
        .unwrap_or_default()
}

fn publish_telemetry(telemetry: AutoEqTelemetry) {
    if let Ok(mut guard) = shared_auto_eq().telemetry.lock() {
        *guard = telemetry;
    }
}

/// Precomputed radix-2 FFT tables and zero-allocation real-time Auto-EQ engine.
pub struct AutoEqEngine {
    sample_rate: u32,
    config: AutoEqConfig,
    seen_config_gen: u64,
    seen_track_gen: u64,

    // Precomputed FFT tables (stack/struct-owned, allocated once at startup).
    hann: [f32; FFT_SIZE],
    twiddle_cos: [f32; FFT_HALF],
    twiddle_sin: [f32; FFT_HALF],
    band_bins: [(usize, usize); 10],

    // Rolling mono capture ring and FFT scratch buffers.
    mono_ring: [f32; FFT_SIZE],
    ring_pos: usize,
    frames_since_analysis: usize,
    fft_re: [f32; FFT_SIZE],
    fft_im: [f32; FFT_SIZE],

    // Spectral smoothing & control state.
    smoothed_energy: [f32; 10],
    has_energy: bool,
    active_windows: u32,
    locked: bool,
    target_bands_db: [f32; 10],
    current_bands_db: [f32; 10],
    current_preamp_db: f32,
}

impl AutoEqEngine {
    pub fn new(sample_rate: u32) -> Self {
        let mut hann = [0.0f32; FFT_SIZE];
        let n_minus_1 = (FFT_SIZE - 1) as f32;
        for (i, w) in hann.iter_mut().enumerate() {
            *w = 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / n_minus_1).cos());
        }

        let mut twiddle_cos = [0.0f32; FFT_HALF];
        let mut twiddle_sin = [0.0f32; FFT_HALF];
        for i in 0..FFT_HALF {
            let angle = -std::f32::consts::TAU * (i as f32) / (FFT_SIZE as f32);
            twiddle_cos[i] = angle.cos();
            twiddle_sin[i] = angle.sin();
        }

        let sr = sample_rate.max(8_000);
        let mut engine = Self {
            sample_rate: sr,
            config: get_auto_eq_config(),
            seen_config_gen: 0,
            seen_track_gen: shared_auto_eq().track_gen.load(Ordering::Acquire),
            hann,
            twiddle_cos,
            twiddle_sin,
            band_bins: compute_band_bins(sr),
            mono_ring: [0.0; FFT_SIZE],
            ring_pos: 0,
            frames_since_analysis: 0,
            fft_re: [0.0; FFT_SIZE],
            fft_im: [0.0; FFT_SIZE],
            smoothed_energy: [0.0; 10],
            has_energy: false,
            active_windows: 0,
            locked: false,
            target_bands_db: [0.0; 10],
            current_bands_db: [0.0; 10],
            current_preamp_db: 0.0,
        };
        engine.sync_shared_config();
        engine
    }

    /// Updates sample rate and recomputes FFT bin-to-band mapping.
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        let sr = sample_rate.max(8_000);
        if sr != self.sample_rate {
            self.sample_rate = sr;
            self.band_bins = compute_band_bins(sr);
        }
    }

    /// Resets per-track spectral learning while keeping `current_bands_db` smooth
    /// so the EQ glides seamlessly into the next track with zero tonal jump.
    pub fn on_new_track(&mut self) {
        self.mono_ring.fill(0.0);
        self.ring_pos = 0;
        self.frames_since_analysis = 0;
        self.smoothed_energy = [0.0; 10];
        self.has_energy = false;
        self.active_windows = 0;
        self.locked = false;
        self.target_bands_db = [0.0; 10];
        if self.config.mode.is_enabled() {
            publish_telemetry(AutoEqTelemetry {
                phase: AutoEqPhase::WaitingAudio,
                bands_db: self.current_bands_db,
                preamp_db: self.current_preamp_db,
                progress_pct: 0,
            });
        }
    }

    /// Directly sets configuration (useful for deterministic unit tests).
    #[cfg(test)]
    pub fn set_local_config(&mut self, config: AutoEqConfig) {
        self.config = config.clamped();
        self.on_new_track();
    }

    /// Returns whether Auto-EQ is currently active (or smoothly ramping back to 0).
    pub fn is_active(&self) -> bool {
        self.config.mode.is_enabled()
            || self.current_bands_db.iter().any(|&v| v.abs() > 0.02)
            || self.current_preamp_db.abs() > 0.02
    }

    /// Current live per-band offset in dB.
    pub fn live_bands_db(&self) -> &[f32; 10] {
        &self.current_bands_db
    }

    /// Current automatic preamp headroom offset in dB (`<= 0.0`).
    pub fn live_preamp_db(&self) -> f32 {
        self.current_preamp_db
    }

    #[cfg(test)]
    pub fn is_locked(&self) -> bool {
        self.locked
    }

    fn sync_shared_config(&mut self) {
        let shared = shared_auto_eq();
        let cfg_gen = shared.config_gen.load(Ordering::Acquire);
        if cfg_gen != self.seen_config_gen {
            self.seen_config_gen = cfg_gen;
            let new_cfg = get_auto_eq_config();
            let mode_changed = new_cfg.mode != self.config.mode;
            let target_changed = new_cfg.target != self.config.target;
            let strength_changed = new_cfg.strength_pct != self.config.strength_pct;
            self.config = new_cfg;
            if !new_cfg.mode.is_enabled() {
                self.target_bands_db = [0.0; 10];
                self.locked = false;
            } else if mode_changed || target_changed || strength_changed {
                // Re-unlock so target/strength changes take effect immediately on current track.
                self.locked = false;
                if mode_changed {
                    self.active_windows = 0;
                }
                if self.has_energy {
                    self.recompute_target_bands();
                }
            }
        }

        let trk_gen = shared.track_gen.load(Ordering::Acquire);
        if trk_gen != self.seen_track_gen {
            self.seen_track_gen = trk_gen;
            self.on_new_track();
        }
    }

    /// Feeds interleaved stereo `f32` pre-EQ samples into the analyzer.
    /// Zero allocations; runs FFT at most once per `HOP_FRAMES` (~93 ms).
    pub fn process_stereo_f32(&mut self, stereo: &[f32]) {
        self.sync_shared_config();

        if !self.config.mode.is_enabled() {
            // Smoothly ramp existing auto-EQ offsets back to 0 when turned off.
            if self.is_active() {
                let hop_steps = (stereo.len() / 2).max(1) as f32 / HOP_FRAMES as f32;
                let step = (MAX_SLEW_DB_PER_STEP * 2.5 * hop_steps).clamp(0.05, 1.0);
                self.slew_toward_target(step);
            }
            return;
        }

        for frame in stereo.as_chunks::<2>().0 {
            let mono = (frame[0] + frame[1]) * 0.5;
            self.mono_ring[self.ring_pos] = mono;
            self.ring_pos = (self.ring_pos + 1) & (FFT_SIZE - 1);
            self.frames_since_analysis += 1;
            if self.frames_since_analysis >= HOP_FRAMES {
                self.frames_since_analysis = 0;
                self.analyze_window();
            }
        }
    }

    fn analyze_window(&mut self) {
        // 1. Copy ring in chronological order + compute RMS for noise gate.
        let mut sum_sq = 0.0f32;
        let start = self.ring_pos;
        for i in 0..FFT_SIZE {
            let s = self.mono_ring[(start + i) & (FFT_SIZE - 1)];
            sum_sq += s * s;
            self.fft_re[i] = s * self.hann[i];
            self.fft_im[i] = 0.0;
        }
        let rms = (sum_sq / FFT_SIZE as f32).sqrt();

        let above_gate = rms >= NOISE_GATE_RMS;
        if above_gate && !self.locked {
            self.run_fft_in_place();
            self.accumulate_band_energies();
            self.recompute_target_bands();
            self.active_windows = self.active_windows.saturating_add(1);
            if self.config.mode == AutoEqMode::LockPerTrack && self.active_windows >= LOCK_WINDOWS {
                self.locked = true;
            }
        }

        // Smoothly slew current gains toward target on every hop.
        self.slew_toward_target(MAX_SLEW_DB_PER_STEP);

        // Publish live telemetry for the UI.
        let phase = if !self.config.mode.is_enabled() {
            AutoEqPhase::Off
        } else if self.locked {
            AutoEqPhase::Locked
        } else if !self.has_energy {
            AutoEqPhase::WaitingAudio
        } else if self.config.mode == AutoEqMode::LockPerTrack {
            AutoEqPhase::Analyzing
        } else {
            AutoEqPhase::Active
        };
        let progress_pct = if self.config.mode == AutoEqMode::LockPerTrack {
            ((self.active_windows.min(LOCK_WINDOWS) * 100) / LOCK_WINDOWS) as u8
        } else if self.has_energy {
            100
        } else {
            0
        };
        publish_telemetry(AutoEqTelemetry {
            phase,
            bands_db: self.current_bands_db,
            preamp_db: self.current_preamp_db,
            progress_pct,
        });
    }

    fn run_fft_in_place(&mut self) {
        // Bit-reversal permutation (10-bit for FFT_SIZE = 1024).
        let mut j = 0usize;
        for i in 1..FFT_SIZE {
            let mut bit = FFT_HALF;
            while j & bit != 0 {
                j ^= bit;
                bit >>= 1;
            }
            j ^= bit;
            if i < j {
                self.fft_re.swap(i, j);
                self.fft_im.swap(i, j);
            }
        }

        // Iterative Cooley-Tukey radix-2 DIT butterflies.
        let mut len = 2usize;
        while len <= FFT_SIZE {
            let half = len / 2;
            let step = FFT_SIZE / len;
            let mut start = 0usize;
            while start < FFT_SIZE {
                for k in 0..half {
                    let tw = k * step;
                    let wr = self.twiddle_cos[tw];
                    let wi = self.twiddle_sin[tw];
                    let idx1 = start + k;
                    let idx2 = idx1 + half;
                    let tr = wr * self.fft_re[idx2] - wi * self.fft_im[idx2];
                    let ti = wr * self.fft_im[idx2] + wi * self.fft_re[idx2];
                    let ur = self.fft_re[idx1];
                    let ui = self.fft_im[idx1];
                    self.fft_re[idx1] = ur + tr;
                    self.fft_im[idx1] = ui + ti;
                    self.fft_re[idx2] = ur - tr;
                    self.fft_im[idx2] = ui - ti;
                }
                start += len;
            }
            len <<= 1;
        }
    }

    fn accumulate_band_energies(&mut self) {
        let bin_hz = self.sample_rate as f32 / FFT_SIZE as f32;
        let hop_secs = HOP_FRAMES as f32 / self.sample_rate as f32;
        // Faster convergence during LockPerTrack learning (~1.6 s), slower musical EMA in Continuous (~4.5 s).
        let tau_secs = match self.config.mode {
            AutoEqMode::LockPerTrack => 1.6,
            AutoEqMode::Continuous | AutoEqMode::Off => 4.5,
        };
        let alpha = if !self.has_energy {
            1.0
        } else {
            (1.0 - (-hop_secs / tau_secs).exp()).clamp(0.01, 0.35)
        };

        for (b, &(lo, hi)) in self.band_bins.iter().enumerate() {
            let mut weighted_sum = 0.0f32;
            let mut count = 0u32;
            for k in lo..=hi {
                let re = self.fft_re[k];
                let im = self.fft_im[k];
                let power = re * re + im * im;
                // Pink-noise weighting: P(f) * f is constant for ideal 1/f pink noise.
                let freq = (k as f32) * bin_hz;
                weighted_sum += power * freq;
                count += 1;
            }
            let band_energy = if count > 0 {
                (weighted_sum / count as f32).max(1e-12)
            } else {
                1e-12
            };
            if !self.has_energy {
                self.smoothed_energy[b] = band_energy;
            } else {
                self.smoothed_energy[b] += (band_energy - self.smoothed_energy[b]) * alpha;
            }
        }
        self.has_energy = true;
    }

    fn recompute_target_bands(&mut self) {
        let mut meas_db = [0.0f32; 10];
        for (b, &e) in self.smoothed_energy.iter().enumerate() {
            meas_db[b] = 10.0 * e.max(1e-12).log10();
        }
        // Mean-center using core musical bands (170 Hz .. 14 kHz) so track loudness
        // never shifts all bands up or down.
        let core_mean: f32 = meas_db[1..=8].iter().sum::<f32>() / 8.0;
        let target_curve = self.config.target.target_db();
        let target_mean: f32 = target_curve[1..=8].iter().sum::<f32>() / 8.0;

        let mut raw_err = [0.0f32; 10];
        for b in 0..10 {
            let rel_meas = meas_db[b] - core_mean;
            let rel_tgt = target_curve[b] - target_mean;
            raw_err[b] = rel_tgt - rel_meas;
        }

        // Gentle 3-tap spatial smoothing [0.15, 0.70, 0.15] so adjacent bands stay smooth.
        let strength = f32::from(self.config.strength_pct) / 100.0;
        let max_db = MAX_CORRECTION_DB * strength;
        for b in 0..10usize {
            let prev = raw_err[b.saturating_sub(1)];
            let curr = raw_err[b];
            let next = raw_err[(b + 1).min(9)];
            let smooth = 0.15 * prev + 0.70 * curr + 0.15 * next;
            self.target_bands_db[b] =
                (smooth * CORRECTION_DAMPING * strength).clamp(-max_db, max_db);
        }
    }

    fn slew_toward_target(&mut self, max_step: f32) {
        let mut max_boost = 0.0f32;
        for b in 0..10 {
            let diff = self.target_bands_db[b] - self.current_bands_db[b];
            let delta = diff.clamp(-max_step, max_step);
            let next = self.current_bands_db[b] + delta;
            self.current_bands_db[b] = if next.abs() < 0.01 && self.target_bands_db[b] == 0.0 {
                0.0
            } else {
                next
            };
            if self.current_bands_db[b] > max_boost {
                max_boost = self.current_bands_db[b];
            }
        }
        // Automatic headroom compensation prevents boosted bands from clipping or jumping loudness.
        self.current_preamp_db = -(max_boost * 0.85);
    }
}

fn compute_band_bins(sample_rate: u32) -> [(usize, usize); 10] {
    let sr = sample_rate.max(8_000) as f32;
    let bin_hz = sr / FFT_SIZE as f32;
    let max_bin = FFT_HALF - 1;
    let mut out = [(1usize, 1usize); 10];
    for (i, &(lo_hz, hi_hz)) in BAND_EDGES_HZ.iter().enumerate() {
        let lo = ((lo_hz / bin_hz).floor() as usize).clamp(1, max_bin);
        let hi = ((hi_hz / bin_hz).ceil() as usize).clamp(lo, max_bin);
        out[i] = (lo, hi);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth_sine_stereo(freq_hz: f32, amp: f32, sample_rate: u32, frames: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        let w = std::f32::consts::TAU * freq_hz / sample_rate as f32;
        for i in 0..frames {
            let s = (w * i as f32).sin() * amp;
            out.push(s);
            out.push(s);
        }
        out
    }

    #[test]
    fn silence_below_noise_gate_does_not_adapt() {
        let mut eng = AutoEqEngine::new(44_100);
        eng.set_local_config(AutoEqConfig {
            mode: AutoEqMode::Continuous,
            target: AutoEqTarget::Balanced,
            strength_pct: 100,
        });
        let quiet = synth_sine_stereo(200.0, 0.001, 44_100, 44_100 * 3);
        eng.process_stereo_f32(&quiet);
        assert!(
            eng.live_bands_db().iter().all(|&v| v.abs() < 0.01),
            "noise below gate must not trigger EQ adaptation: {:?}",
            eng.live_bands_db()
        );
    }

    #[test]
    fn bass_heavy_signal_gets_treble_lift_and_bass_trim_with_headroom() {
        let mut eng = AutoEqEngine::new(44_100);
        eng.set_local_config(AutoEqConfig {
            mode: AutoEqMode::Continuous,
            target: AutoEqTarget::Balanced,
            strength_pct: 100,
        });
        // Muffled bass-heavy signal (170 Hz strong, no highs).
        let bass = synth_sine_stereo(170.0, 0.4, 44_100, 44_100 * 5);
        eng.process_stereo_f32(&bass);
        let bands = eng.live_bands_db();
        assert!(
            bands[1] < -1.0,
            "170 Hz band should be trimmed on bass-only signal, got {:.2}",
            bands[1]
        );
        assert!(
            bands[6] > 1.0,
            "6 kHz band should be lifted on muffled signal, got {:.2}",
            bands[6]
        );
        assert!(
            bands.iter().all(|&v| v.abs() <= MAX_CORRECTION_DB + 0.01),
            "all bands must respect clamp: {bands:?}"
        );
        assert!(
            eng.live_preamp_db() <= 0.0,
            "auto preamp must compensate positive boosts: {}",
            eng.live_preamp_db()
        );
    }

    #[test]
    fn lock_per_track_locks_after_learning_window_and_resets_on_new_track() {
        let mut eng = AutoEqEngine::new(44_100);
        eng.set_local_config(AutoEqConfig {
            mode: AutoEqMode::LockPerTrack,
            target: AutoEqTarget::TvSpeakers,
            strength_pct: 75,
        });
        // Feed 9 seconds of active audio (>80 hops at ~93 ms each).
        let track_a = synth_sine_stereo(3000.0, 0.35, 44_100, 44_100 * 9);
        eng.process_stereo_f32(&track_a);
        assert!(eng.is_locked(), "LockPerTrack should lock after ~7.5s");
        let locked_bands = *eng.live_bands_db();

        // Feed drastically different signal while locked: target stays frozen.
        let later_part = synth_sine_stereo(80.0, 0.35, 44_100, 44_100 * 4);
        eng.process_stereo_f32(&later_part);
        for (live, locked) in eng.live_bands_db().iter().zip(locked_bands.iter()) {
            assert!(
                (live - locked).abs() < 0.25,
                "locked bands should stay stable during track"
            );
        }

        // New track unlocks and adapts cleanly.
        eng.on_new_track();
        assert!(!eng.is_locked());
    }
}
