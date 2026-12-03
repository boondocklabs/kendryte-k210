//! MLPerf Tiny KWS MFCC frontend for a 16 kHz, one-second PCM clip.
//! Matches the pinned MLCommons training graph: peak normalization, periodic
//! Hann, magnitude STFT, TensorFlow's HTK mel bank, and unnormalized DCT-II.

use super::INPUT_LEN;

pub const AUDIO_LEN: usize = 16_000;
const WINDOW: usize = 480;
const STEP: usize = 320;
const FFT: usize = 512;
const MEL_BANDS: usize = 40;
const FRAMES: usize = 49;
const SCALE: f32 = 0.584_702_9;
const ZERO: f32 = 83.0;

pub struct Frontend {
    hann: [f32; WINDOW],
    mel_position: [f32; FFT / 2 + 1],
    dct: [[f32; MEL_BANDS]; 10],
    real: [f32; FFT],
    imag: [f32; FFT],
    mel: [f32; MEL_BANDS],
}

impl Frontend {
    pub fn new() -> Self {
        let mut result = Self {
            hann: [0.0; WINDOW],
            mel_position: [0.0; FFT / 2 + 1],
            dct: [[0.0; MEL_BANDS]; 10],
            real: [0.0; FFT],
            imag: [0.0; FFT],
            mel: [0.0; MEL_BANDS],
        };
        for i in 0..WINDOW {
            result.hann[i] =
                0.5 - 0.5 * libm::cosf(2.0 * core::f32::consts::PI * i as f32 / WINDOW as f32);
        }
        let low = hz_to_mel(20.0);
        let span = hz_to_mel(4000.0) - low;
        for i in 1..=FFT / 2 {
            result.mel_position[i] =
                (hz_to_mel(i as f32 * 16_000.0 / FFT as f32) - low) * 41.0 / span;
        }
        let dct_scale = libm::sqrtf(2.0 / MEL_BANDS as f32);
        for coefficient in 0..10 {
            for band in 0..MEL_BANDS {
                result.dct[coefficient][band] = dct_scale
                    * libm::cosf(
                        core::f32::consts::PI * coefficient as f32 * (band as f32 + 0.5)
                            / MEL_BANDS as f32,
                    );
            }
        }
        result
    }

    /// Quantize one second of PCM with the reference model's input scale.
    /// The training pipeline divides by the largest signed sample in the clip.
    pub fn extract(&mut self, audio: &[i16; AUDIO_LEN], output: &mut [i8; INPUT_LEN]) {
        let peak = audio.iter().copied().max().unwrap_or(0).max(1) as f32;
        for frame in 0..FRAMES {
            self.real.fill(0.0);
            self.imag.fill(0.0);
            for i in 0..WINDOW {
                self.real[i] = audio[frame * STEP + i] as f32 / peak * self.hann[i];
            }
            self.fft();
            self.mel.fill(0.0);
            for bin in 1..=FFT / 2 {
                let position = self.mel_position[bin];
                if !(0.0..41.0).contains(&position) {
                    continue;
                }
                let left = position as usize;
                let fraction = position - left as f32;
                let magnitude =
                    libm::sqrtf(self.real[bin] * self.real[bin] + self.imag[bin] * self.imag[bin]);
                if left > 0 {
                    self.mel[left - 1] += magnitude * (1.0 - fraction);
                }
                if left < MEL_BANDS {
                    self.mel[left] += magnitude * fraction;
                }
            }
            for band in &mut self.mel {
                *band = libm::logf(*band + 1e-6);
            }
            for coefficient in 0..10 {
                let mut value = 0.0;
                for band in 0..MEL_BANDS {
                    value += self.mel[band] * self.dct[coefficient][band];
                }
                // Official make_bin_files.py casts to int8, truncating toward zero.
                output[frame * 10 + coefficient] =
                    (value / SCALE + ZERO).clamp(-128.0, 127.0) as i8;
            }
        }
    }

    fn fft(&mut self) {
        for i in 1..FFT {
            let j = i.reverse_bits() >> (usize::BITS - 9);
            if j > i {
                self.real.swap(i, j);
                self.imag.swap(i, j);
            }
        }
        let mut width = 2;
        while width <= FFT {
            let angle = -2.0 * core::f32::consts::PI / width as f32;
            let step_re = libm::cosf(angle);
            let step_im = libm::sinf(angle);
            for start in (0..FFT).step_by(width) {
                let mut twiddle_re = 1.0;
                let mut twiddle_im = 0.0;
                for j in 0..width / 2 {
                    let a = start + j;
                    let b = a + width / 2;
                    let re = self.real[b] * twiddle_re - self.imag[b] * twiddle_im;
                    let im = self.real[b] * twiddle_im + self.imag[b] * twiddle_re;
                    self.real[b] = self.real[a] - re;
                    self.imag[b] = self.imag[a] - im;
                    self.real[a] += re;
                    self.imag[a] += im;
                    let next_re = twiddle_re * step_re - twiddle_im * step_im;
                    twiddle_im = twiddle_re * step_im + twiddle_im * step_re;
                    twiddle_re = next_re;
                }
            }
            width *= 2;
        }
    }
}

impl Default for Frontend {
    fn default() -> Self {
        Self::new()
    }
}

fn hz_to_mel(hz: f32) -> f32 {
    1127.0 * libm::logf(1.0 + hz / 700.0)
}
