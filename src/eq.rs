//! Ten-band equalizer for local playback.
//!
//! Each Winamp band uses a second-order peaking filter. Bands and preamp range
//! from -12 to +12 dB. The UI writes settings behind a mutex; the player reads
//! them once per packet and rebuilds filters only after changes.
//!
//! This stage does not clip boosted samples. `vis::Tapped` limits the signal
//! later, after accounting for output volume.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use librespot_playback::{NUM_CHANNELS, SAMPLE_RATE};

/// The centre frequencies, Winamp's, in hertz.
pub const BANDS: [f32; 10] = [
    60.0, 170.0, 310.0, 600.0, 1000.0, 3000.0, 6000.0, 12000.0, 14000.0, 16000.0,
];
/// How far a band goes either way, in decibels.
pub const RANGE_DB: f32 = 12.0;
/// Bands closer to flat than this are skipped rather than run for nothing.
const FLAT: f32 = 0.05;
/// How far the solved gains may go past the sliders while making the
/// combined response meet them; a guard, not a target.
const SOLVED_LIMIT: f64 = 36.0;

/// Flushes subnormal `f32` values to `+0.0` so IIR filters never stall on
/// denormalized floats on any CPU architecture.
#[inline]
pub fn flush_denormal_f32(x: f32) -> f32 {
    if x.abs() < 1e-20 { 0.0 } else { x }
}

/// RAII guard enabling hardware Flush-to-Zero (`FZ`, bit 24) and Default-NaN
/// (`DN`, bit 25) in ARMv7 VFP/NEON `FPSCR`, restoring the previous register
/// value on drop. No-op on other architectures.
///
/// Uses `all(target_arch = "arm", target_os = "linux", feature = "webos")` rather
/// than `target_feature = "vfp2"` because `rustc` does not expose `vfp2`/`vfp3`/`neon`
/// in `cfg(target_feature)` on `armv7-unknown-linux-gnueabi`, while
/// `.cargo/config.toml` guarantees `-C target-feature=+neon,+vfp3,-soft-float`
/// for webOS ARMv7 builds.
#[derive(Debug)]
pub struct ScopedFlushToZero {
    #[cfg(all(target_arch = "arm", target_os = "linux", feature = "webos"))]
    prev_fpscr: u32,
}

impl ScopedFlushToZero {
    #[inline]
    pub fn enter() -> Self {
        #[cfg(all(target_arch = "arm", target_os = "linux", feature = "webos"))]
        {
            let prev: u32;
            unsafe {
                core::arch::asm!(
                    "vmrs {}, fpscr",
                    out(reg) prev,
                    options(nomem, nostack, preserves_flags),
                );
                let next = prev | (1 << 24) | (1 << 25);
                if next != prev {
                    core::arch::asm!(
                        "vmsr fpscr, {}",
                        in(reg) next,
                        options(nomem, nostack, preserves_flags),
                    );
                }
            }
            Self { prev_fpscr: prev }
        }
        #[cfg(not(all(target_arch = "arm", target_os = "linux", feature = "webos")))]
        {
            Self {}
        }
    }
}

impl Drop for ScopedFlushToZero {
    #[inline]
    fn drop(&mut self) {
        #[cfg(all(target_arch = "arm", target_os = "linux", feature = "webos"))]
        unsafe {
            core::arch::asm!(
                "vmsr fpscr, {}",
                in(reg) self.prev_fpscr,
                options(nomem, nostack, preserves_flags),
            );
        }
    }
}

/// Equalizer, preamp, balance, and mono settings.
///
/// Balance and mono apply even when the equalizer is off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EqSettings {
    pub on: bool,
    /// Twelve decibels either way, like the bands.
    pub preamp_db: f32,
    pub bands_db: [f32; 10],
    /// -1 is all left, 1 all right.
    pub balance: f32,
    pub mono: bool,
}

impl Default for EqSettings {
    fn default() -> Self {
        Self {
            on: false,
            preamp_db: 0.0,
            bands_db: [0.0; 10],
            balance: 0.0,
            mono: false,
        }
    }
}

impl EqSettings {
    /// The same settings kept within what the equalizer can do.
    pub fn clamped(mut self) -> Self {
        self.preamp_db = self.preamp_db.clamp(-RANGE_DB, RANGE_DB);
        for band in &mut self.bands_db {
            *band = band.clamp(-RANGE_DB, RANGE_DB);
        }
        self.balance = self.balance.clamp(-1.0, 1.0);
        self
    }

    /// Per-channel balance gains. The quieter side is attenuated.
    pub fn channel_gains(&self) -> [f64; 2] {
        let balance = f64::from(self.balance);
        [(1.0 - balance).min(1.0), (1.0 + balance).min(1.0)]
    }

    /// Filter response used for playback and the curve display.
    pub fn curve(&self) -> Curve {
        Curve {
            preamp_db: self.preamp_db,
            filters: chain(&self.bands_db),
        }
    }

    /// The response at one frequency, in decibels, with the switch on.
    pub fn response_db(&self, hz: f32) -> f32 {
        self.curve().db_at(hz)
    }
}

/// Equalizer response by frequency.
pub struct Curve {
    preamp_db: f32,
    filters: Vec<Biquad>,
}

impl Curve {
    pub fn db_at(&self, hz: f32) -> f32 {
        let mut db = f64::from(self.preamp_db);
        for filter in &self.filters {
            db += filter.gain_db_at(f64::from(hz));
        }
        db as f32
    }
}

/// Band widths in octaves, based on the midpoint between adjacent bands.
///
/// The bands are unevenly spaced. A shared width makes the high bands overlap
/// and overboost presets such as Full Treble. The outer bands extend three
/// octaves below 60 Hz and one octave above 16 kHz, matching Winamp.
fn band_widths() -> [f64; 10] {
    let octaves: Vec<f64> = BANDS.iter().map(|hz| f64::from(*hz).log2()).collect();
    let mut widths = [0.0; 10];
    for (index, width) in widths.iter_mut().enumerate() {
        let below = index
            .checked_sub(1)
            .map_or(octaves[index] - 3.0, |i| octaves[i]);
        let above = octaves
            .get(index + 1)
            .copied()
            .unwrap_or(octaves[index] + 1.0);
        *width = (octaves[index] - below) / 2.0 + (above - octaves[index]) / 2.0;
    }
    widths
}

/// Builds filters whose combined response matches each slider at its centre.
/// Adjacent filters overlap, so their individual gains are solved together.
fn chain(bands_db: &[f32; 10]) -> Vec<Biquad> {
    chain_at_rate(bands_db, f64::from(SAMPLE_RATE))
}

fn solved_bands_at_rate(bands_db: &[f32; 10], sample_rate: f64) -> [Option<Biquad>; 10] {
    let widths = band_widths();
    let target: [f64; 10] = bands_db.map(f64::from);
    if target.iter().all(|gain| gain.abs() <= f64::from(FLAT)) {
        return [None; 10];
    }
    // How much each band moves every centre, per decibel it is given.
    let mut unit = [[0.0; 10]; 10];
    for (j, (hz, width)) in BANDS.iter().zip(widths).enumerate() {
        let filter = Biquad::peaking(f64::from(*hz), width, 1.0, sample_rate);
        for (i, centre) in BANDS.iter().enumerate() {
            unit[i][j] = filter.gain_db_at(f64::from(*centre));
        }
    }
    let mut gains = target;
    for _ in 0..6 {
        let filters: Vec<(usize, Biquad)> = filters_for(&gains, &widths, sample_rate);
        let mut residual = [0.0; 10];
        for (i, centre) in BANDS.iter().enumerate() {
            let played: f64 = filters
                .iter()
                .map(|(_, filter)| filter.gain_db_at(f64::from(*centre)))
                .sum();
            residual[i] = played - target[i];
        }
        if residual.iter().all(|r| r.abs() < 0.01) {
            break;
        }
        let correction = solve(unit, residual);
        for (gain, step) in gains.iter_mut().zip(correction) {
            *gain = (*gain - step).clamp(-SOLVED_LIMIT, SOLVED_LIMIT);
        }
    }
    let mut slots = [None; 10];
    for (index, filter) in filters_for(&gains, &widths, sample_rate) {
        slots[index] = Some(filter);
    }
    slots
}

fn chain_at_rate(bands_db: &[f32; 10], sample_rate: f64) -> Vec<Biquad> {
    solved_bands_at_rate(bands_db, sample_rate)
        .into_iter()
        .flatten()
        .collect()
}

/// The bands worth running, with the filter for each.
fn filters_for(gains: &[f64; 10], widths: &[f64; 10], sample_rate: f64) -> Vec<(usize, Biquad)> {
    BANDS
        .iter()
        .zip(widths)
        .zip(gains)
        .enumerate()
        .filter(|(_, (_, gain))| gain.abs() > f64::from(FLAT))
        .map(|(index, ((hz, width), gain))| {
            (
                index,
                Biquad::peaking(f64::from(*hz), *width, *gain, sample_rate),
            )
        })
        .collect()
}

/// Gaussian elimination with partial pivoting, for the ten-by-ten
/// interaction of the bands.
fn solve(mut matrix: [[f64; 10]; 10], mut rhs: [f64; 10]) -> [f64; 10] {
    let n = 10;
    for column in 0..n {
        let pivot = (column..n)
            .max_by(|a, b| {
                matrix[*a][column]
                    .abs()
                    .total_cmp(&matrix[*b][column].abs())
            })
            .unwrap_or(column);
        matrix.swap(column, pivot);
        rhs.swap(column, pivot);
        let lead = matrix[column][column];
        if lead.abs() < 1e-12 {
            continue;
        }
        let pivot_row = matrix[column];
        let pivot_rhs = rhs[column];
        for row in column + 1..n {
            let factor = matrix[row][column] / lead;
            if factor == 0.0 {
                continue;
            }
            for (cell, above) in matrix[row][column..].iter_mut().zip(&pivot_row[column..]) {
                *cell -= factor * above;
            }
            rhs[row] -= factor * pivot_rhs;
        }
    }
    let mut solution = [0.0; 10];
    for row in (0..n).rev() {
        let mut sum = rhs[row];
        for k in row + 1..n {
            sum -= matrix[row][k] * solution[k];
        }
        let lead = matrix[row][row];
        solution[row] = if lead.abs() < 1e-12 { 0.0 } else { sum / lead };
    }
    solution
}

/// A named set of band gains, as Winamp shipped them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preset {
    pub name: &'static str,
    pub bands_db: [f32; 10],
}

/// Winamp's presets, in its order.
/// How many of `PRESETS` are Winamp's own, in its order; what follows
/// are scenario presets of this app's, shown behind a separator.
pub const WINAMP_PRESET_COUNT: usize = 18;

pub const PRESETS: &[Preset] = &[
    Preset {
        name: "Flat",
        bands_db: [0.0; 10],
    },
    Preset {
        name: "Classical",
        bands_db: [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -7.2, -7.2, -7.2, -9.6],
    },
    Preset {
        name: "Club",
        bands_db: [0.0, 0.0, 8.0, 5.6, 5.6, 5.6, 3.2, 0.0, 0.0, 0.0],
    },
    Preset {
        name: "Dance",
        bands_db: [9.6, 7.2, 2.4, 0.0, 0.0, -5.6, -7.2, -7.2, 0.0, 0.0],
    },
    Preset {
        name: "Full Bass",
        bands_db: [-8.0, 9.6, 9.6, 5.6, 1.6, -4.0, -8.0, -10.4, -11.2, -11.2],
    },
    Preset {
        name: "Full Bass & Treble",
        bands_db: [7.2, 5.6, 0.0, -7.2, -4.8, 1.6, 8.0, 11.2, 12.0, 12.0],
    },
    Preset {
        name: "Full Treble",
        bands_db: [-9.6, -9.6, -9.6, -4.0, 2.4, 11.2, 12.0, 12.0, 12.0, 12.0],
    },
    Preset {
        name: "Laptop Speakers / Headphones",
        bands_db: [4.8, 11.2, 5.6, -3.2, -2.4, 1.6, 4.8, 9.6, 12.0, 12.0],
    },
    Preset {
        name: "Large Hall",
        bands_db: [10.4, 10.4, 5.6, 5.6, 0.0, -4.8, -4.8, -4.8, 0.0, 0.0],
    },
    Preset {
        name: "Live",
        bands_db: [-4.8, 0.0, 4.0, 5.6, 5.6, 5.6, 4.0, 2.4, 2.4, 2.4],
    },
    Preset {
        name: "Party",
        bands_db: [7.2, 7.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 7.2, 7.2],
    },
    Preset {
        name: "Pop",
        bands_db: [-1.6, 4.8, 7.2, 8.0, 5.6, 0.0, -2.4, -2.4, -1.6, -1.6],
    },
    Preset {
        name: "Reggae",
        bands_db: [0.0, 0.0, 0.0, -5.6, 0.0, 6.4, 6.4, 0.0, 0.0, 0.0],
    },
    Preset {
        name: "Rock",
        bands_db: [8.0, 4.8, -5.6, -8.0, -3.2, 4.0, 8.8, 11.2, 11.2, 11.2],
    },
    Preset {
        name: "Ska",
        bands_db: [-2.4, -4.8, -4.0, 0.0, 4.0, 5.6, 8.8, 9.6, 11.2, 9.6],
    },
    Preset {
        name: "Soft",
        bands_db: [4.8, 1.6, 0.0, -2.4, 0.0, 4.0, 8.0, 9.6, 11.2, 12.0],
    },
    Preset {
        name: "Soft Rock",
        bands_db: [4.0, 4.0, 2.4, 0.0, -4.0, -5.6, -3.2, 0.0, 2.4, 8.8],
    },
    Preset {
        name: "Techno",
        bands_db: [8.0, 5.6, 0.0, -5.6, -4.8, 0.0, 8.0, 9.6, 9.6, 8.8],
    },
    Preset {
        name: "Bass Booster",
        bands_db: [8.8, 7.2, 5.6, 3.2, 0.8, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Preset {
        name: "Bass Reducer",
        bands_db: [-8.8, -7.2, -5.6, -3.2, -0.8, 0.0, 0.0, 0.0, 0.0, 0.0],
    },
    Preset {
        name: "Treble Booster",
        bands_db: [0.0, 0.0, 0.0, 0.0, 0.0, 0.8, 3.2, 5.6, 7.2, 8.8],
    },
    Preset {
        name: "Vocal Booster",
        bands_db: [-2.4, -4.8, -4.8, 1.6, 5.6, 5.6, 4.0, 1.6, 0.0, -2.4],
    },
    Preset {
        name: "Small Speakers",
        bands_db: [-8.0, -6.4, -4.0, -1.6, 1.6, 3.2, 4.8, 5.6, 5.6, 5.6],
    },
    Preset {
        name: "Spoken Word",
        bands_db: [-3.2, -0.8, 0.0, 0.8, 4.0, 5.6, 4.8, 2.4, 0.8, 0.0],
    },
    Preset {
        name: "Loudness",
        bands_db: [9.6, 6.4, 0.0, 0.0, -2.4, 0.0, -1.6, 0.0, 8.0, 1.6],
    },
    Preset {
        name: "Night Listening",
        bands_db: [-4.8, -3.2, -1.6, 0.8, 2.4, 3.2, 2.4, 0.8, -1.6, -3.2],
    },
];

/// Monotonic generation counter bumped on EQ settings writes so `Processor::sync_fast`
/// avoids taking the mutex on every audio packet when settings are unchanged.
static EQ_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Periodic fallback poll interval (in packets) for legacy callers that mutate
/// `SharedEq` directly through `Mutex::lock` without calling [`bump_eq_generation`].
const LEGACY_SYNC_POLL_INTERVAL: u32 = 8;

/// Signals active [`Processor`] instances that shared EQ settings changed.
#[inline]
pub fn bump_eq_generation() {
    EQ_GENERATION.fetch_add(1, Ordering::Release);
}

/// Writes `settings` into `shared` and bumps the lock-free EQ generation counter.
pub fn write_shared(shared: &SharedEq, settings: EqSettings) {
    if let Ok(mut guard) = shared.lock() {
        *guard = settings;
    }
    bump_eq_generation();
}

/// The settings as the window and the player's thread share them.
pub type SharedEq = Arc<Mutex<EqSettings>>;

pub fn shared() -> SharedEq {
    Arc::new(Mutex::new(EqSettings::default()))
}

/// A second-order section in direct form I, one per band and channel.
#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    sample_rate: f64,
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Biquad {
    /// A peaking filter after the Audio EQ Cookbook, `width` octaves wide
    /// between its half-gain points and normalised by `a0`. The width is
    /// taken the cookbook's digital way, with its `w0 / sin(w0)` term: near
    /// the top of the band the plain analog Q would have come out three
    /// times too narrow, which is what rippled the treble.
    fn peaking(hz: f64, width: f64, gain_db: f64, sample_rate: f64) -> Self {
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = std::f64::consts::TAU * hz / sample_rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin * ((std::f64::consts::LN_2 / 2.0) * width * w0 / sin).sinh();
        let a0 = 1.0 + alpha / a;
        Self {
            sample_rate,
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha / a) / a0,
            ..Self::default()
        }
    }

    /// The filter's gain at a frequency, in decibels, from its transfer
    /// function on the unit circle: what is played, including the bend
    /// the bilinear transform puts near the top of the band.
    fn gain_db_at(&self, hz: f64) -> f64 {
        let w = std::f64::consts::TAU * hz / self.sample_rate;
        let (sin1, cos1) = w.sin_cos();
        let (sin2, cos2) = (2.0 * w).sin_cos();
        let numerator = (self.b0 + self.b1 * cos1 + self.b2 * cos2).powi(2)
            + (self.b1 * sin1 + self.b2 * sin2).powi(2);
        let denominator = (1.0 + self.a1 * cos1 + self.a2 * cos2).powi(2)
            + (self.a1 * sin1 + self.a2 * sin2).powi(2);
        10.0 * (numerator / denominator).log10()
    }

    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Single-precision biquad filter for ARMv7 NEON / `f32` audio paths with
/// click-free linear coefficient ramping and continuous delay-line tracking.
/// Coefficients are solved in `f64` for filter accuracy, then narrowed to `f32`.
#[derive(Clone, Copy, Debug)]
struct BiquadF32 {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    tb0: f32,
    tb1: f32,
    tb2: f32,
    ta1: f32,
    ta2: f32,
    db0: f32,
    db1: f32,
    db2: f32,
    da1: f32,
    da2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
    active: bool,
}

impl Default for BiquadF32 {
    fn default() -> Self {
        Self::identity()
    }
}

impl From<&Biquad> for BiquadF32 {
    fn from(filter: &Biquad) -> Self {
        let b0 = filter.b0 as f32;
        let b1 = filter.b1 as f32;
        let b2 = filter.b2 as f32;
        let a1 = filter.a1 as f32;
        let a2 = filter.a2 as f32;
        Self {
            b0,
            b1,
            b2,
            a1,
            a2,
            tb0: b0,
            tb1: b1,
            tb2: b2,
            ta1: a1,
            ta2: a2,
            db0: 0.0,
            db1: 0.0,
            db2: 0.0,
            da1: 0.0,
            da2: 0.0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
            active: true,
        }
    }
}

impl BiquadF32 {
    const fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            tb0: 1.0,
            tb1: 0.0,
            tb2: 0.0,
            ta1: 0.0,
            ta2: 0.0,
            db0: 0.0,
            db1: 0.0,
            db2: 0.0,
            da1: 0.0,
            da2: 0.0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
            active: false,
        }
    }

    #[inline]
    fn is_identity_current(&self) -> bool {
        (self.b0 - 1.0).abs() <= 1e-6
            && self.b1.abs() <= 1e-6
            && self.b2.abs() <= 1e-6
            && self.a1.abs() <= 1e-6
            && self.a2.abs() <= 1e-6
    }

    fn set_target(&mut self, target: Option<&Biquad>, inv_ramp_frames: f32) {
        let (tb0, tb1, tb2, ta1, ta2) = match target {
            Some(f) => (
                f.b0 as f32,
                f.b1 as f32,
                f.b2 as f32,
                f.a1 as f32,
                f.a2 as f32,
            ),
            None => (1.0, 0.0, 0.0, 0.0, 0.0),
        };
        self.tb0 = tb0;
        self.tb1 = tb1;
        self.tb2 = tb2;
        self.ta1 = ta1;
        self.ta2 = ta2;
        self.db0 = (tb0 - self.b0) * inv_ramp_frames;
        self.db1 = (tb1 - self.b1) * inv_ramp_frames;
        self.db2 = (tb2 - self.b2) * inv_ramp_frames;
        self.da1 = (ta1 - self.a1) * inv_ramp_frames;
        self.da2 = (ta2 - self.a2) * inv_ramp_frames;
        self.active = self.active || target.is_some() || !self.is_identity_current();
    }

    fn snap_to_target(&mut self) {
        self.b0 = self.tb0;
        self.b1 = self.tb1;
        self.b2 = self.tb2;
        self.a1 = self.ta1;
        self.a2 = self.ta2;
        self.db0 = 0.0;
        self.db1 = 0.0;
        self.db2 = 0.0;
        self.da1 = 0.0;
        self.da2 = 0.0;
        self.active = !self.is_identity_current();
    }

    #[inline]
    fn step_ramp(&mut self) {
        if self.active {
            self.b0 += self.db0;
            self.b1 += self.db1;
            self.b2 += self.db2;
            self.a1 += self.da1;
            self.a2 += self.da2;
        }
    }

    #[inline]
    fn run(&mut self, x: f32) -> f32 {
        if !self.active {
            // Keep delay lines continuously tracking the signal while bypassed
            // so activating this band later has zero state discontinuity.
            self.x2 = self.x1;
            self.x1 = x;
            self.y2 = self.y1;
            self.y1 = x;
            return x;
        }
        let y = self.b0 * x + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        #[cfg(not(all(target_arch = "arm", target_os = "linux", feature = "webos")))]
        let y = flush_denormal_f32(y);
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Duration (seconds) of the per-sample coefficient & gain ramp on live EQ changes.
const F32_SMOOTH_RAMP_SECS: f64 = 0.016;

/// The filters on the player's thread, rebuilt when the settings change.
pub struct Processor {
    sample_rate: f64,
    shared: SharedEq,
    applied: EqSettings,
    /// Last effective settings (manual + dynamic auto-EQ offset) currently loaded into biquads.
    effective_applied: EqSettings,
    /// Last observed `EQ_GENERATION` (`u64::MAX` forces an initial sync).
    synced_generation: u64,
    packets_since_poll: u32,
    /// One chain per channel; a band at flat is left out of the `f64` chain.
    chains: Vec<Vec<Biquad>>,
    /// Fixed 10-band per-channel `f32` chains so crossing 0 dB never resets delay lines.
    chains_f32: Vec<[BiquadF32; 10]>,
    gain: f64,
    gain_f32: f32,
    target_gain_f32: f32,
    gain_step_f32: f32,
    channel_gains_f32: [f32; 2],
    target_channel_gains_f32: [f32; 2],
    channel_gain_steps_f32: [f32; 2],
    ramp_remaining_f32: u32,
    has_processed_f32: bool,
    any_band_active_f32: bool,
}

impl Processor {
    pub fn new(shared: SharedEq) -> Self {
        Self::at_rate(shared, SAMPLE_RATE)
    }

    /// Process native-rate audio without resampling it for the equalizer.
    pub fn at_rate(shared: SharedEq, sample_rate: u32) -> Self {
        let mut processor = Self {
            sample_rate: f64::from(sample_rate.max(1)),
            shared,
            applied: EqSettings::default(),
            effective_applied: EqSettings::default(),
            synced_generation: u64::MAX,
            packets_since_poll: 0,
            chains: vec![Vec::new(); NUM_CHANNELS as usize],
            chains_f32: vec![[BiquadF32::identity(); 10]; NUM_CHANNELS as usize],
            gain: 1.0,
            gain_f32: 1.0,
            target_gain_f32: 1.0,
            gain_step_f32: 0.0,
            channel_gains_f32: [1.0, 1.0],
            target_channel_gains_f32: [1.0, 1.0],
            channel_gain_steps_f32: [0.0, 0.0],
            ramp_remaining_f32: 0,
            has_processed_f32: false,
            any_band_active_f32: false,
        };
        processor.rebuild();
        processor
    }

    fn rebuild(&mut self) {
        self.rebuild_for_settings(self.applied, false);
    }

    fn snap_f32_ramp(&mut self) {
        self.gain_f32 = self.target_gain_f32;
        self.gain_step_f32 = 0.0;
        self.channel_gains_f32 = self.target_channel_gains_f32;
        self.channel_gain_steps_f32 = [0.0, 0.0];
        for chain in &mut self.chains_f32 {
            for biquad in chain.iter_mut() {
                biquad.snap_to_target();
            }
        }
        self.ramp_remaining_f32 = 0;
        self.any_band_active_f32 = self
            .chains_f32
            .first()
            .is_some_and(|chain| chain.iter().any(|b| b.active));
    }

    fn rebuild_for_settings(&mut self, settings: EqSettings, preserve_state: bool) {
        self.effective_applied = settings;
        self.gain = 10f64.powf(f64::from(settings.preamp_db) / 20.0);
        let solved = solved_bands_at_rate(&settings.bands_db, self.sample_rate);
        let new_chain_f64: Vec<Biquad> = solved.iter().flatten().cloned().collect();
        self.chains = vec![new_chain_f64; NUM_CHANNELS as usize];

        let target_gain_f32 = if settings.on { self.gain as f32 } else { 1.0 };
        let gains_f64 = settings.channel_gains();
        let target_ch_gains = [gains_f64[0] as f32, gains_f64[1] as f32];

        if preserve_state
            && self.has_processed_f32
            && self.chains_f32.len() == NUM_CHANNELS as usize
        {
            // Fixed 10-band layout preserves delay lines even when bands cross 0 dB,
            // and ramps coefficients + preamp smoothly over ~16 ms to eliminate clicks.
            let ramp_frames = ((self.sample_rate * F32_SMOOTH_RAMP_SECS).round() as u32).max(64);
            let inv = 1.0 / ramp_frames as f32;
            self.target_gain_f32 = target_gain_f32;
            self.gain_step_f32 = (target_gain_f32 - self.gain_f32) * inv;
            self.target_channel_gains_f32 = target_ch_gains;
            self.channel_gain_steps_f32 = [
                (target_ch_gains[0] - self.channel_gains_f32[0]) * inv,
                (target_ch_gains[1] - self.channel_gains_f32[1]) * inv,
            ];
            for chain in &mut self.chains_f32 {
                for (slot, target_band) in chain.iter_mut().zip(solved.iter()) {
                    let target = if settings.on {
                        target_band.as_ref()
                    } else {
                        None
                    };
                    slot.set_target(target, inv);
                }
            }
            self.ramp_remaining_f32 = ramp_frames;
            self.any_band_active_f32 = self.chains_f32[0].iter().any(|b| b.active);
        } else {
            self.gain_f32 = target_gain_f32;
            self.target_gain_f32 = target_gain_f32;
            self.gain_step_f32 = 0.0;
            self.channel_gains_f32 = target_ch_gains;
            self.target_channel_gains_f32 = target_ch_gains;
            self.channel_gain_steps_f32 = [0.0, 0.0];
            let mut template = [BiquadF32::identity(); 10];
            if settings.on {
                for (slot, band) in template.iter_mut().zip(solved.iter()) {
                    if let Some(filter) = band {
                        *slot = BiquadF32::from(filter);
                    }
                }
            }
            self.chains_f32 = vec![template; NUM_CHANNELS as usize];
            self.ramp_remaining_f32 = 0;
            self.any_band_active_f32 = template.iter().any(|b| b.active);
        }
    }

    /// Discards the previous signal without changing the filter settings.
    pub fn reset(&mut self) {
        for filter in self.chains.iter_mut().flatten() {
            filter.x1 = 0.0;
            filter.x2 = 0.0;
            filter.y1 = 0.0;
            filter.y2 = 0.0;
        }
        for filter in self.chains_f32.iter_mut().flatten() {
            filter.x1 = 0.0;
            filter.x2 = 0.0;
            filter.y1 = 0.0;
            filter.y2 = 0.0;
        }
        self.snap_f32_ramp();
        self.has_processed_f32 = false;
    }

    /// Runs interleaved stereo samples through the equalizer, in place.
    pub fn process(&mut self, samples: &mut [f64]) {
        self.sync();
        self.apply(samples);
    }

    /// Runs interleaved stereo `f32` samples through the equalizer in place
    /// with hardware/software Flush-to-Zero protection.
    pub fn process_f32(&mut self, samples: &mut [f32]) {
        self.sync_fast();
        if self.effective_applied != self.applied {
            self.rebuild_for_settings(self.applied, true);
        }
        self.apply_f32(samples);
    }

    /// Runs interleaved stereo `f32` samples with an additional dynamic offset
    /// (used by the real-time Auto-EQ engine). Preserves biquad state across
    /// smooth updates and skips coefficient rebuilds when changes are below `0.12 dB`.
    pub fn process_f32_with_offset(
        &mut self,
        samples: &mut [f32],
        extra_preamp_db: f32,
        extra_bands_db: &[f32; 10],
        auto_active: bool,
    ) {
        self.sync_fast();
        if !auto_active {
            if self.effective_applied != self.applied {
                self.rebuild_for_settings(self.applied, true);
            }
            self.apply_f32(samples);
            return;
        }
        let mut wanted = self.applied;
        wanted.on = true;
        if self.applied.on {
            wanted.preamp_db += extra_preamp_db;
            for (dst, &delta) in wanted.bands_db.iter_mut().zip(extra_bands_db.iter()) {
                *dst += delta;
            }
        } else {
            wanted.preamp_db = extra_preamp_db;
            wanted.bands_db = *extra_bands_db;
        }
        wanted = wanted.clamped();
        let max_diff = (wanted.preamp_db - self.effective_applied.preamp_db)
            .abs()
            .max(
                wanted
                    .bands_db
                    .iter()
                    .zip(self.effective_applied.bands_db.iter())
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0f32, f32::max),
            );
        if wanted.on != self.effective_applied.on
            || wanted.mono != self.effective_applied.mono
            || (wanted.balance - self.effective_applied.balance).abs() > 1e-4
            || max_diff >= 0.12
        {
            self.rebuild_for_settings(wanted, true);
        }
        self.apply_f32(samples);
    }

    /// Lock-free generation-guarded sync for the hot `f32` audio path: skips
    /// the mutex when `EQ_GENERATION` has not changed (with a low-frequency
    /// fallback poll so legacy direct-mutex writers still take effect promptly).
    fn sync_fast(&mut self) {
        let generation = EQ_GENERATION.load(Ordering::Relaxed);
        if generation == self.synced_generation {
            self.packets_since_poll = self.packets_since_poll.wrapping_add(1);
            if self.packets_since_poll < LEGACY_SYNC_POLL_INTERVAL {
                return;
            }
        }
        self.sync();
    }

    /// Takes up the shared settings. Locks and may allocate, so a realtime
    /// thread leaves this to another one: see `prepared`.
    fn sync(&mut self) {
        self.synced_generation = EQ_GENERATION.load(Ordering::Relaxed);
        self.packets_since_poll = 0;
        let wanted = self
            .shared
            .lock()
            .map(|settings| settings.clamped())
            .unwrap_or(self.applied);
        if wanted != self.applied {
            self.applied = wanted;
            self.rebuild_for_settings(self.applied, true);
        }
    }

    /// A processor with the shared settings already applied, for handing to
    /// a realtime thread that calls `apply` and never looks at them.
    #[cfg(target_os = "linux")]
    pub fn prepared(shared: SharedEq, sample_rate: u32) -> Self {
        let mut processor = Self::at_rate(shared, sample_rate);
        processor.sync();
        processor
    }

    /// `process` with the settings as they stand. No lock, no allocation.
    pub fn apply(&mut self, samples: &mut [f64]) {
        let shaping = self.applied.on && !(self.chains[0].is_empty() && self.gain == 1.0);
        let gains = self.applied.channel_gains();
        let placing = self.applied.mono || gains != [1.0, 1.0];
        if !shaping && !placing {
            return;
        }
        let channels = self.chains.len();
        for frame in samples.chunks_exact_mut(channels) {
            if shaping {
                for (sample, chain) in frame.iter_mut().zip(self.chains.iter_mut()) {
                    let mut y = *sample * self.gain;
                    for filter in chain.iter_mut() {
                        y = filter.run(y);
                    }
                    *sample = y;
                }
            }
            if self.applied.mono && frame.len() == 2 {
                let middle = (frame[0] + frame[1]) / 2.0;
                frame[0] = middle;
                frame[1] = middle;
            }
            for (sample, gain) in frame.iter_mut().zip(gains) {
                // No ceiling here. These are floats with room to spare, and
                // the one ceiling in the chain sits at the end, past the
                // volume: a boost that would clip at full volume is fine
                // three notches down, and holding it back here would take
                // that away for good. See `vis::Tapped`.
                *sample *= gain;
            }
        }
    }

    /// `process_f32` with the settings as they stand. No lock, no allocation.
    pub fn apply_f32(&mut self, samples: &mut [f32]) {
        if samples.is_empty() {
            return;
        }
        self.has_processed_f32 = true;
        let _ftz = ScopedFlushToZero::enter();
        let ramping = self.ramp_remaining_f32 > 0;
        let shaping = ramping
            || (self.effective_applied.on
                && (self.any_band_active_f32 || (self.gain_f32 - 1.0).abs() > 1e-6));
        let placing =
            ramping || self.effective_applied.mono || self.channel_gains_f32 != [1.0, 1.0];
        if !shaping && !placing {
            return;
        }
        let mono = self.effective_applied.mono;
        if self.chains_f32.len() == 2 {
            let (left_slice, right_slice) = self.chains_f32.split_at_mut(1);
            let left_chain = &mut left_slice[0];
            let right_chain = &mut right_slice[0];
            if ramping {
                let mut rem = self.ramp_remaining_f32;
                let mut gain = self.gain_f32;
                let mut ch_g = self.channel_gains_f32;
                let gain_step = self.gain_step_f32;
                let ch_step = self.channel_gain_steps_f32;
                let mut finished = false;
                for frame in samples.as_chunks_mut::<2>().0 {
                    if rem > 0 {
                        gain += gain_step;
                        ch_g[0] += ch_step[0];
                        ch_g[1] += ch_step[1];
                        for filter in left_chain.iter_mut() {
                            filter.step_ramp();
                        }
                        for filter in right_chain.iter_mut() {
                            filter.step_ramp();
                        }
                        rem -= 1;
                        if rem == 0 {
                            gain = self.target_gain_f32;
                            ch_g = self.target_channel_gains_f32;
                            for filter in left_chain.iter_mut() {
                                filter.snap_to_target();
                            }
                            for filter in right_chain.iter_mut() {
                                filter.snap_to_target();
                            }
                            finished = true;
                        }
                    }
                    let mut l = frame[0] * gain;
                    for filter in left_chain.iter_mut() {
                        l = filter.run(l);
                    }
                    let mut r = frame[1] * gain;
                    for filter in right_chain.iter_mut() {
                        r = filter.run(r);
                    }
                    if mono {
                        let middle = (l + r) * 0.5;
                        l = middle;
                        r = middle;
                    }
                    frame[0] = l * ch_g[0];
                    frame[1] = r * ch_g[1];
                }
                self.gain_f32 = gain;
                self.channel_gains_f32 = ch_g;
                self.ramp_remaining_f32 = rem;
                if finished {
                    self.gain_step_f32 = 0.0;
                    self.channel_gain_steps_f32 = [0.0, 0.0];
                    self.any_band_active_f32 = self.chains_f32[0].iter().any(|b| b.active);
                }
            } else {
                let gain = self.gain_f32;
                let gains = self.channel_gains_f32;
                for frame in samples.as_chunks_mut::<2>().0 {
                    let mut l = frame[0];
                    let mut r = frame[1];
                    if shaping {
                        l *= gain;
                        for filter in left_chain.iter_mut() {
                            l = filter.run(l);
                        }
                        r *= gain;
                        for filter in right_chain.iter_mut() {
                            r = filter.run(r);
                        }
                    }
                    if mono {
                        let middle = (l + r) * 0.5;
                        l = middle;
                        r = middle;
                    }
                    frame[0] = l * gains[0];
                    frame[1] = r * gains[1];
                }
            }
        } else {
            let channels = self.chains_f32.len();
            let gains = self.channel_gains_f32;
            for frame in samples.chunks_exact_mut(channels) {
                if shaping {
                    for (sample, chain) in frame.iter_mut().zip(self.chains_f32.iter_mut()) {
                        let mut y = *sample * self.gain_f32;
                        for filter in chain.iter_mut() {
                            y = filter.run(y);
                        }
                        *sample = y;
                    }
                }
                for (sample, gain) in frame.iter_mut().zip(gains) {
                    *sample *= gain;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, frames: usize) -> Vec<f64> {
        (0..frames)
            .flat_map(|i| {
                let t = i as f64 / f64::from(SAMPLE_RATE);
                let sample = 0.25 * (std::f64::consts::TAU * f64::from(hz) * t).sin();
                [sample, sample]
            })
            .collect()
    }

    fn rms(samples: &[f64]) -> f64 {
        (samples.iter().map(|s| s * s).sum::<f64>() / samples.len() as f64).sqrt()
    }

    #[test]
    fn a_boosted_band_makes_its_tone_louder_and_leaves_others_alone() {
        let shared = shared();
        shared.lock().unwrap().on = true;
        shared.lock().unwrap().bands_db[4] = 12.0; // 1 kHz
        let mut processor = Processor::new(shared);
        let mut at_band = tone(1000.0, 8192);
        let before = rms(&at_band[4096..]);
        processor.process(&mut at_band);
        let after = rms(&at_band[4096..]);
        let gain_db = 20.0 * (after / before).log10();
        assert!((gain_db - 12.0).abs() < 1.0, "1 kHz gained {gain_db:.1} dB");

        let mut far = tone(60.0, 8192);
        let before = rms(&far[4096..]);
        processor.process(&mut far);
        let after = rms(&far[4096..]);
        let gain_db = 20.0 * (after / before).log10();
        assert!(gain_db.abs() < 1.0, "60 Hz moved {gain_db:.1} dB");
    }

    #[test]
    fn off_or_flat_changes_nothing_and_the_preamp_scales() {
        let shared = shared();
        let mut processor = Processor::new(shared.clone());
        let original = tone(440.0, 1024);
        let mut samples = original.clone();
        processor.process(&mut samples);
        assert_eq!(samples, original);

        shared.lock().unwrap().on = true;
        let mut samples = original.clone();
        processor.process(&mut samples);
        assert_eq!(samples, original);

        shared.lock().unwrap().preamp_db = 6.0;
        let mut samples = original.clone();
        processor.process(&mut samples);
        let ratio = rms(&samples) / rms(&original);
        assert!((20.0 * ratio.log10() - 6.0).abs() < 0.1);

        shared.lock().unwrap().preamp_db = -6.0;
        let mut samples = original.clone();
        processor.process(&mut samples);
        let ratio = rms(&samples) / rms(&original);
        assert!((20.0 * ratio.log10() + 6.0).abs() < 0.1);
    }

    #[test]
    fn the_drawn_response_peaks_at_the_band_and_adds_the_preamp() {
        let mut settings = EqSettings::default();
        settings.bands_db[7] = 6.0; // 12 kHz
        settings.preamp_db = -3.0;
        assert!((settings.response_db(12_000.0) - 3.0).abs() < 0.1);
        assert!((settings.response_db(100.0) + 3.0).abs() < 0.2);
        let clamped = EqSettings {
            preamp_db: 20.0,
            bands_db: [20.0; 10],
            ..settings
        }
        .clamped();
        assert_eq!(clamped.preamp_db, RANGE_DB);
        assert!(clamped.bands_db.iter().all(|band| *band == RANGE_DB));
    }

    #[test]
    fn balance_turns_one_side_down_and_mono_makes_the_sides_the_same() {
        let shared = shared();
        let mut processor = Processor::new(shared.clone());
        let mut samples = vec![0.5, -0.25, 0.5, -0.25];
        shared.lock().unwrap().balance = 0.5;
        processor.process(&mut samples);
        assert_eq!(samples, vec![0.25, -0.25, 0.25, -0.25]);

        shared.lock().unwrap().balance = 0.0;
        shared.lock().unwrap().mono = true;
        let mut samples = vec![0.5, -0.25];
        processor.process(&mut samples);
        assert_eq!(samples, vec![0.125, 0.125]);
        assert_eq!(
            EqSettings {
                balance: 3.0,
                ..EqSettings::default()
            }
            .clamped()
            .balance,
            1.0
        );
    }

    /// Every preset, played, meets its sliders at every band's centre,
    /// which the top three bands, a fifth of an octave apart, did not.
    #[test]
    fn what_is_played_meets_the_sliders_at_every_band() {
        for preset in PRESETS {
            let settings = EqSettings {
                on: true,
                bands_db: preset.bands_db,
                ..EqSettings::default()
            };
            let curve = settings.curve();
            for (hz, wanted) in BANDS.iter().zip(preset.bands_db) {
                let got = curve.db_at(*hz);
                assert!(
                    (got - wanted).abs() < 0.3,
                    "{} at {hz} Hz plays {got:.1} dB for {wanted:.1}",
                    preset.name
                );
            }
        }
    }

    /// One slider moves its own band and leaves the neighbours' centres
    /// alone, even at the top where they sit close together.
    #[test]
    fn a_slider_leaves_its_neighbours_centres_alone() {
        let mut settings = EqSettings::default();
        settings.bands_db[8] = 12.0; // 14 kHz
        let curve = settings.curve();
        assert!((curve.db_at(14_000.0) - 12.0).abs() < 0.3);
        assert!(
            curve.db_at(12_000.0).abs() < 0.3,
            "12 kHz moved {:.1}",
            curve.db_at(12_000.0)
        );
        assert!(
            curve.db_at(16_000.0).abs() < 0.3,
            "16 kHz moved {:.1}",
            curve.db_at(16_000.0)
        );
        assert!(curve.db_at(1_000.0).abs() < 0.1);
        // Between two boosted neighbours the response does not sag away.
        settings.bands_db[7] = 12.0; // 12 kHz too
        let curve = settings.curve();
        assert!(
            curve.db_at(13_000.0) > 9.0,
            "13 kHz sags to {:.1}",
            curve.db_at(13_000.0)
        );
    }

    /// The outer sliders reach past their centres: the sub-bass follows
    /// the 60 Hz slider and the air follows the 16 kHz one, as they did.
    #[test]
    fn the_outer_sliders_reach_the_ends() {
        let mut settings = EqSettings::default();
        settings.bands_db[0] = 12.0;
        let curve = settings.curve();
        assert!(
            curve.db_at(30.0) > 6.0,
            "30 Hz gets {:.1}",
            curve.db_at(30.0)
        );
        assert!(curve.db_at(170.0).abs() < 0.3);
        let mut settings = EqSettings::default();
        settings.bands_db[9] = 12.0;
        let curve = settings.curve();
        // A peaking filter is back at 0 dB by the sample rate's top, so
        // half the slider is what 19 kHz can hold.
        assert!(
            curve.db_at(19_000.0) > 5.0,
            "19 kHz gets {:.1}",
            curve.db_at(19_000.0)
        );
        assert!(curve.db_at(14_000.0).abs() < 0.3);
    }

    #[test]
    fn every_preset_stays_within_the_range() {
        assert_eq!(PRESETS[0].name, "Flat");
        for preset in PRESETS {
            assert!(
                preset.bands_db.iter().all(|band| band.abs() <= RANGE_DB),
                "{} leaves the range",
                preset.name
            );
        }
    }

    #[test]
    fn flush_denormal_zeroes_subnormals_and_preserves_normal_samples() {
        assert_eq!(flush_denormal_f32(1e-38_f32), 0.0);
        assert_eq!(flush_denormal_f32(-1e-38_f32), 0.0);
        assert_eq!(flush_denormal_f32(1e-21_f32), 0.0);
        assert_eq!(flush_denormal_f32(0.0_f32), 0.0);
        assert_eq!(flush_denormal_f32(1e-6_f32), 1e-6_f32);
        assert_eq!(flush_denormal_f32(-0.5_f32), -0.5_f32);

        let _ftz = ScopedFlushToZero::enter();
        let mut biquad =
            BiquadF32::from(&Biquad::peaking(1000.0, 1.0, 6.0, f64::from(SAMPLE_RATE)));
        biquad.y1 = 1e-38_f32;
        biquad.y2 = -1e-38_f32;
        let out = biquad.run(0.0);
        assert_eq!(out, 0.0);
    }

    #[test]
    fn process_f32_matches_f64_across_presets_balance_and_mono() {
        let mut signal_f64 = Vec::with_capacity(4096 * 2);
        for i in 0..4096 {
            let t = i as f64 / f64::from(SAMPLE_RATE);
            let l = 0.25 * (std::f64::consts::TAU * 120.0 * t).sin()
                + 0.15 * (std::f64::consts::TAU * 3500.0 * t).sin();
            let r = 0.20 * (std::f64::consts::TAU * 440.0 * t).sin()
                + 0.10 * (std::f64::consts::TAU * 10_000.0 * t).sin();
            signal_f64.push(l);
            signal_f64.push(r);
        }
        let signal_f32: Vec<f32> = signal_f64.iter().map(|&s| s as f32).collect();

        for (name, settings) in [
            (
                "Rock",
                EqSettings {
                    on: true,
                    preamp_db: 2.0,
                    bands_db: PRESETS
                        .iter()
                        .find(|p| p.name == "Rock")
                        .expect("Rock preset")
                        .bands_db,
                    balance: 0.0,
                    mono: false,
                },
            ),
            (
                "Full Bass",
                EqSettings {
                    on: true,
                    preamp_db: -3.0,
                    bands_db: PRESETS
                        .iter()
                        .find(|p| p.name == "Full Bass")
                        .expect("Full Bass preset")
                        .bands_db,
                    balance: 0.0,
                    mono: false,
                },
            ),
            (
                "Balance",
                EqSettings {
                    on: true,
                    preamp_db: 1.5,
                    bands_db: PRESETS[1].bands_db,
                    balance: -0.45,
                    mono: false,
                },
            ),
            (
                "Mono",
                EqSettings {
                    on: true,
                    preamp_db: 0.0,
                    bands_db: PRESETS
                        .iter()
                        .find(|p| p.name == "Rock")
                        .expect("Rock preset")
                        .bands_db,
                    balance: 0.25,
                    mono: true,
                },
            ),
        ] {
            let eq64 = shared();
            *eq64.lock().unwrap() = settings;
            let mut proc64 = Processor::new(eq64);

            let eq32 = shared();
            *eq32.lock().unwrap() = settings;
            let mut proc32 = Processor::new(eq32);

            let mut out64 = signal_f64.clone();
            let mut out32 = signal_f32.clone();
            proc64.process(&mut out64);
            proc32.process_f32(&mut out32);

            let max_diff = out64
                .iter()
                .zip(out32.iter())
                .map(|(&a, &b)| (a - f64::from(b)).abs())
                .fold(0.0_f64, f64::max);
            assert!(
                max_diff < 0.01,
                "{name}: f32 vs f64 max sample diff {max_diff} >= 0.01"
            );

            let rms64 = rms(&out64[2048..]);
            let rms32 = (out32[2048..]
                .iter()
                .map(|&s| f64::from(s) * f64::from(s))
                .sum::<f64>()
                / (out32.len() - 2048) as f64)
                .sqrt();
            let db_diff = (20.0 * (rms32 / rms64).log10()).abs();
            assert!(
                db_diff < 0.05,
                "{name}: f32 vs f64 RMS diff {db_diff:.4} dB >= 0.05 dB"
            );
        }
    }

    #[test]
    fn process_f32_zero_crossing_and_manual_changes_are_click_free() {
        let eq = shared();
        {
            let mut g = eq.lock().unwrap();
            g.on = true;
            g.preamp_db = 0.0;
            g.bands_db = [0.0; 10];
        }
        let mut proc = Processor::new(eq.clone());

        // Continuous 440 Hz stereo sine wave split into 512-frame packets.
        // At 44.1 kHz, max sample-to-sample derivative of 0.3 * sin(2*pi*440*t) is
        // 0.3 * 2 * pi * 440 / 44100 ~= 0.0188. A biquad state reset or abrupt
        // gain step creates a spike > 0.15; smooth ramping keeps transitions clean.
        let mut prev_l: Option<f32> = None;
        let mut max_step = 0.0_f32;
        let mut frame_idx = 0usize;

        let auto_profiles: &[(f32, [f32; 10])] = &[
            (0.0, [0.5, 0.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            (-1.0, [2.0, -0.5, 0.8, 1.5, 0.0, -0.4, 0.6, 0.0, 0.0, 0.0]),
            (-2.0, [0.0, 1.2, -1.0, 0.0, 2.5, 0.0, -1.2, 1.8, 0.0, 0.5]),
            (0.0, [-1.5, 0.0, 0.0, 3.0, -1.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            (0.0, [0.0; 10]),
        ];

        for (packet_i, &(extra_preamp, extra_bands)) in auto_profiles.iter().enumerate() {
            // Also test a live manual EQ toggle + preset change mid-stream
            if packet_i == 2 {
                let mut g = eq.lock().unwrap();
                g.preamp_db = -1.5;
                g.bands_db = [3.0, 2.0, 0.0, -1.0, 0.0, 1.5, 2.5, 1.0, 0.0, 0.0];
                drop(g);
                bump_eq_generation();
            } else if packet_i == 4 {
                let mut g = eq.lock().unwrap();
                g.on = false;
                drop(g);
                bump_eq_generation();
            }

            let mut buf = Vec::with_capacity(512 * 2);
            for _ in 0..512 {
                let t = frame_idx as f64 / f64::from(SAMPLE_RATE);
                let s = (0.3 * (std::f64::consts::TAU * 440.0 * t).sin()) as f32;
                buf.push(s);
                buf.push(s);
                frame_idx += 1;
            }

            proc.process_f32_with_offset(&mut buf, extra_preamp, &extra_bands, packet_i < 4);

            for frame in buf.as_chunks::<2>().0 {
                let l = frame[0];
                if let Some(p) = prev_l {
                    max_step = max_step.max((l - p).abs());
                }
                prev_l = Some(l);
            }
        }

        assert!(
            max_step < 0.06,
            "EQ transition produced audible click discontinuity: max_step={max_step:.4}"
        );
    }
}
