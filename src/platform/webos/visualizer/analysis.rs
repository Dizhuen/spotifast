use super::*;

/// Real-time audio analysis state derived from live PCM samples.
#[derive(Clone, Debug)]
pub struct AudioAnalysis {
    pub bands: [f32; 16],
    pub peaks: [f32; 16],
    pub wave: [f32; 64],
    pub bass: f32,
    pub mid: f32,
    pub treble: f32,
    pub energy: f32,
    pub beat: f32,
    prev_bass_flux: f32,
    beat_cooldown: f32,
    fft_re: [f32; 256],
    fft_im: [f32; 256],
    hann: [f32; 256],
    twiddle_re: [f32; 128],
    twiddle_im: [f32; 128],
}

impl Default for AudioAnalysis {
    fn default() -> Self {
        let mut hann = [0.0_f32; 256];
        for (i, slot) in hann.iter_mut().enumerate() {
            *slot = 0.5 * (1.0 - (TAU * i as f32 / 255.0).cos());
        }
        let mut twiddle_re = [0.0_f32; 128];
        let mut twiddle_im = [0.0_f32; 128];
        for k in 0..128 {
            let angle = -TAU * k as f32 / 256.0;
            let (s, c) = angle.sin_cos();
            twiddle_re[k] = c;
            twiddle_im[k] = s;
        }
        Self {
            bands: [0.0; 16],
            peaks: [0.0; 16],
            wave: [0.0; 64],
            bass: 0.0,
            mid: 0.0,
            treble: 0.0,
            energy: 0.0,
            beat: 0.0,
            prev_bass_flux: 0.0,
            beat_cooldown: 0.0,
            fft_re: [0.0; 256],
            fft_im: [0.0; 256],
            hann,
            twiddle_re,
            twiddle_im,
        }
    }
}

impl AudioAnalysis {
    /// Updates FFT bands, waveform, and beat detector from a mono PCM window.
    pub fn update(&mut self, samples: &[f32], dt: f32, time: f32, is_playing: bool) {
        let dt = dt.clamp(0.001, 0.1);
        self.beat_cooldown = (self.beat_cooldown - dt).max(0.0);

        let mut rms_acc = 0.0_f32;
        if samples.len() >= 256 && is_playing {
            let start = samples.len() - 256;
            let slice = &samples[start..];
            for (i, &raw) in slice.iter().enumerate().take(256) {
                let s = raw.clamp(-1.5, 1.5);
                rms_acc += s * s;
                self.fft_re[i] = s * self.hann[i];
                self.fft_im[i] = 0.0;
            }
            for i in 0..64 {
                let s = slice[i * 4];
                self.wave[i] = self.wave[i] * 0.35 + s * 0.65;
            }
        } else {
            // Gentle ambient idle breath when paused or no signal yet.
            for i in 0..64 {
                let target = if is_playing {
                    0.06 * (time * 3.0 + i as f32 * 0.22).sin()
                } else {
                    0.0
                };
                self.wave[i] = self.wave[i] * 0.85 + target * 0.15;
            }
            self.fft_re.fill(0.0);
            self.fft_im.fill(0.0);
        }

        let rms = (rms_acc / 256.0).sqrt();
        let has_signal = rms > 0.002 && is_playing;

        if has_signal {
            radix2_fft(
                &mut self.fft_re,
                &mut self.fft_im,
                &self.twiddle_re,
                &self.twiddle_im,
            );
        }

        // Map 128 positive FFT bins to 16 logarithmic musical bands.
        const BAND_EDGES: [usize; 17] = [
            1, 2, 3, 4, 6, 8, 11, 15, 20, 27, 36, 48, 62, 78, 96, 112, 128,
        ];
        let attack = 1.0 - (-dt * 26.0).exp();
        let decay = 1.0 - (-dt * 7.5).exp();
        let peak_fall = dt * 0.42;

        for b in 0..16 {
            let target = if has_signal {
                let lo = BAND_EDGES[b];
                let hi = BAND_EDGES[b + 1].max(lo + 1);
                let mut sum = 0.0_f32;
                for k in lo..hi {
                    sum += self.fft_re[k].hypot(self.fft_im[k]);
                }
                let avg = sum / (hi - lo) as f32;
                // Gentle high-frequency tilt so treble is lively without clipping bass.
                let tilt = 1.0 + (b as f32 / 15.0) * 1.35;
                ((avg * 0.095 * tilt).powf(0.72)).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let k = if target > self.bands[b] {
                attack
            } else {
                decay
            };
            self.bands[b] += (target - self.bands[b]) * k;
            if self.bands[b] > self.peaks[b] {
                self.peaks[b] = self.bands[b];
            } else {
                self.peaks[b] = (self.peaks[b] - peak_fall).max(self.bands[b]);
            }
        }

        let raw_bass = (self.bands[0] + self.bands[1] + self.bands[2] + self.bands[3]) * 0.25;
        let raw_mid = (self.bands[4]
            + self.bands[5]
            + self.bands[6]
            + self.bands[7]
            + self.bands[8]
            + self.bands[9])
            / 6.0;
        let raw_treble = (self.bands[10]
            + self.bands[11]
            + self.bands[12]
            + self.bands[13]
            + self.bands[14]
            + self.bands[15])
            / 6.0;

        self.bass += (raw_bass - self.bass) * (1.0 - (-dt * 18.0).exp());
        self.mid += (raw_mid - self.mid) * (1.0 - (-dt * 14.0).exp());
        self.treble += (raw_treble - self.treble) * (1.0 - (-dt * 16.0).exp());
        self.energy += ((rms * 2.4).clamp(0.0, 1.0) - self.energy) * (1.0 - (-dt * 10.0).exp());

        // Spectral-flux beat trigger on bass transients.
        let flux = (raw_bass - self.prev_bass_flux).max(0.0);
        self.prev_bass_flux = self.prev_bass_flux * 0.72 + raw_bass * 0.28;
        if flux > 0.11 && raw_bass > 0.26 && self.beat_cooldown <= 0.0 {
            self.beat = (self.beat + (flux * 3.5).clamp(0.45, 1.0)).min(1.0);
            self.beat_cooldown = 0.16;
        } else {
            self.beat *= (-dt * 6.5).exp();
        }
    }
}

/// In-place 256-point radix-2 Cooley-Tukey FFT using precomputed twiddle factors.
fn radix2_fft(
    re: &mut [f32; 256],
    im: &mut [f32; 256],
    twiddle_re: &[f32; 128],
    twiddle_im: &[f32; 128],
) {
    let n = 256usize;
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    let mut step = n >> 1;
    while len <= n {
        let half = len >> 1;
        let mut i = 0usize;
        while i < n {
            let mut tw_idx = 0usize;
            for k in 0..half {
                let w_re = twiddle_re[tw_idx];
                let w_im = twiddle_im[tw_idx];
                tw_idx += step;
                let u_re = re[i + k];
                let u_im = im[i + k];
                let v_re = re[i + k + half] * w_re - im[i + k + half] * w_im;
                let v_im = re[i + k + half] * w_im + im[i + k + half] * w_re;
                re[i + k] = u_re + v_re;
                im[i + k] = u_im + v_im;
                re[i + k + half] = u_re - v_re;
                im[i + k + half] = u_im - v_im;
            }
            i += len;
        }
        len <<= 1;
        step >>= 1;
    }
}
