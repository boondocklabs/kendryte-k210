//! Fixed-point Micro Speech frontend with constants from the reference model.

#[path = "frontend_params.rs"]
mod params;
use params::*;

pub const WINDOW_SAMPLES: usize = 480;
pub const FFT_POINTS: usize = 512;
pub const BANDS: usize = 40;

pub struct Frontend {
    noise: [u32; BANDS],
}

impl Frontend {
    pub const fn new() -> Self {
        Self { noise: [0; BANDS] }
    }
    pub fn reset(&mut self) {
        self.noise.fill(0);
    }

    /// Apply the reference integer window and FFT automatic input scaling.
    pub fn prepare(pcm: &[i16; WINDOW_SAMPLES], output: &mut [i16; FFT_POINTS]) -> u32 {
        let mut maximum = 0u32;
        for i in 0..WINDOW_SAMPLES {
            let shaped = (i32::from(pcm[i]) * i32::from(WINDOW[i])) >> 12;
            let shaped = shaped.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            output[i] = shaped;
            maximum = maximum.max(shaped.unsigned_abs() as u32);
        }
        let shift = if maximum == 0 {
            0
        } else {
            15u32.saturating_sub(32 - maximum.leading_zeros())
        };
        for sample in &mut output[..WINDOW_SAMPLES] {
            *sample = (i32::from(*sample) * (1 << shift)) as i16;
        }
        output[WINDOW_SAMPLES..].fill(0);
        shift
    }

    /// The 257 real FFT bins must use 1/512 stage scaling.
    pub fn transform(&mut self, spectrum: &[(i16, i16); 257], shift: u32) -> [i8; BANDS] {
        let mut energy = [0u32; 257];
        for i in 5..241 {
            let (re, im) = spectrum[i];
            let re = i32::from(re);
            let im = i32::from(im);
            // KissFFT's fixed-point butterflies retain a one-LSB noise floor
            // in quiet bins. The K210 FFT can return exact zeros there.
            energy[i] = ((re * re + im * im) as u32).max(1);
        }
        let mut channels = [0u64; 41];
        let mut weight_accumulator = 0u64;
        let mut unweight_accumulator = 0u64;
        for i in 0..41 {
            let frequency = FREQUENCY_STARTS[i] as usize;
            let start = WEIGHT_STARTS[i] as usize;
            for j in 0..WIDTHS[i] as usize {
                weight_accumulator += WEIGHTS[start + j] as u64 * energy[frequency + j] as u64;
                unweight_accumulator += UNWEIGHTS[start + j] as u64 * energy[frequency + j] as u64;
            }
            channels[i] = weight_accumulator;
            weight_accumulator = unweight_accumulator;
            unweight_accumulator = 0;
        }
        let mut features = [0i8; BANDS];
        for i in 0..BANDS {
            let signal = sqrt_rounded(channels[i + 1]) >> shift;
            let smoothing = if i & 1 == 0 { 409u64 } else { 983u64 };
            let complement = if i & 1 == 0 { 15975u64 } else { 15401u64 };
            let scaled = signal.wrapping_shl(10);
            self.noise[i] = ((u64::from(scaled) * smoothing
                + u64::from(self.noise[i]) * complement)
                >> 14) as u32;
            let bounded_noise = self.noise[i].min(scaled);
            let floor = ((u64::from(signal) * 819) >> 14) as u32;
            let clean = ((scaled - bounded_noise) >> 10).max(floor);
            let gain = wide_dynamic(self.noise[i]);
            let snr = ((u64::from(clean) * u64::from(gain)) >> 6) as u32;
            let pcan = if snr < 8192 {
                snr.wrapping_mul(snr) >> 20
            } else {
                (snr >> 6) - 64
            };
            let corrected = pcan.wrapping_shl(3);
            let logged = if corrected > 1 {
                log32(corrected, 64).min(i16::MAX as u32)
            } else {
                0
            };
            features[i] = (((logged * 256 + 333) / 666) as i32 - 128).clamp(-128, 127) as i8;
        }
        features
    }
}
impl Default for Frontend {
    fn default() -> Self {
        Self::new()
    }
}

fn sqrt_rounded(value: u64) -> u32 {
    let root = value.isqrt();
    (root + u64::from(value - root * root > root)) as u32
}

fn wide_dynamic(x: u32) -> u32 {
    if x <= 2 {
        return PCAN_LUT[x as usize] as u16 as u32;
    }
    let interval = 32 - x.leading_zeros();
    let offset = (4 * interval - 6) as usize;
    let fraction = if interval < 11 {
        x << (11 - interval)
    } else {
        x >> (interval - 11)
    } & 0x3ff;
    let mut result = (i32::from(PCAN_LUT[offset + 2]) * fraction as i32) >> 5;
    result = result.wrapping_add((PCAN_LUT[offset + 1] as i32).wrapping_shl(5));
    result = result.wrapping_mul(fraction as i32);
    result = result.wrapping_add(1 << 14) >> 15;
    result = result.wrapping_add(i32::from(PCAN_LUT[offset]));
    result as u16 as u32
}

fn log32(x: u32, output_scale: u32) -> u32 {
    let integer = 31 - x.leading_zeros();
    let mut fraction = x - (1 << integer);
    if integer < 16 {
        fraction <<= 16 - integer;
    } else {
        fraction >>= integer - 16;
    }
    let segment = (fraction >> 9) as usize;
    let c0 = LOG_LUT[segment] as i32;
    let c1 = LOG_LUT[segment + 1] as i32;
    let relative = ((c1 - c0) * (fraction as i32 - (segment * 512) as i32)) >> 16;
    let log2 = (integer << 16) + fraction + (c0 + relative) as u32;
    let loge = ((45426u64 * u64::from(log2) + 32768) >> 16) as u32;
    (output_scale * loge + 32768) >> 16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(wav: &[u8]) -> [i8; BANDS] {
        let mut pcm = [0i16; WINDOW_SAMPLES];
        for i in 0..WINDOW_SAMPLES {
            pcm[i] = i16::from_le_bytes([wav[44 + i * 2], wav[45 + i * 2]]);
        }
        let mut shaped = [0i16; FFT_POINTS];
        let shift = Frontend::prepare(&pcm, &mut shaped);
        let mut fft = [(0i16, 0i16); 257];
        for (bin, output) in fft.iter_mut().enumerate() {
            let mut re = 0f64;
            let mut im = 0f64;
            for (sample, &value) in shaped.iter().enumerate() {
                let angle = 2.0 * core::f64::consts::PI * (bin * sample) as f64 / 512.0;
                re += f64::from(value) * angle.cos();
                im -= f64::from(value) * angle.sin();
            }
            *output = ((re / 512.0).round() as i16, (im / 512.0).round() as i16);
        }
        Frontend::new().transform(&fft, shift)
    }

    #[test]
    fn reference_audio_features() {
        let yes = fixture(include_bytes!("../../../models/micro-speech/yes_30ms.wav"));
        let no = fixture(include_bytes!("../../../models/micro-speech/no_30ms.wav"));
        let yes_expected = [
            124, 105, 126, 103, 125, 101, 123, 100, 116, 98, 115, 97, 113, 90, 91, 82, 104, 96,
            117, 97, 121, 103, 126, 101, 125, 104, 126, 104, 125, 101, 116, 90, 81, 74, 80, 71, 83,
            76, 82, 71,
        ];
        let no_expected = [
            126, 103, 124, 102, 124, 102, 123, 100, 118, 97, 118, 100, 118, 98, 121, 100, 121, 98,
            117, 91, 96, 74, 54, 87, 100, 87, 109, 92, 91, 80, 64, 55, 83, 74, 74, 78, 114, 95,
            101, 81,
        ];
        let yes_error = yes
            .iter()
            .zip(yes_expected)
            .map(|(&a, b)| (i16::from(a) - b).abs())
            .max()
            .unwrap();
        let no_error = no
            .iter()
            .zip(no_expected)
            .map(|(&a, b)| (i16::from(a) - b).abs())
            .max()
            .unwrap();
        std::println!("yes={yes:?} max_error={yes_error}; no={no:?} max_error={no_error}");
        assert!(yes_error <= 9 && no_error <= 9);
    }
}
