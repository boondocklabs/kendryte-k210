//! Fixed-point preprocessing and display scaling for the live-spectrum example.
use kendryte_k210::fft::Complex;

pub const POINTS: usize = 512;
pub const BARS: usize = 32;
pub const HEIGHT: u16 = 130;
pub const INPUT_GAIN: i32 = 8;

/// Remove per-block DC and apply a symmetric Q15 Hann window and fixed gain.
/// Returns true if the boosted, windowed input clipped.
pub fn prepare(samples: &[i16; POINTS], input: &mut [Complex; POINTS]) -> bool {
    let mean = samples.iter().map(|&x| i32::from(x)).sum::<i32>() / POINTS as i32;
    let mut clipped = false;
    for (index, (&sample, out)) in samples.iter().zip(input.iter_mut()).enumerate() {
        let window = i64::from(HANN_HALF[index.min(POINTS - 1 - index)]);
        let value = i64::from(i32::from(sample) - mean) * window * i64::from(INPUT_GAIN) / 32768;
        clipped |= value < i64::from(i16::MIN) || value > i64::from(i16::MAX);
        *out = Complex::new(
            value.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16,
            0,
        );
    }
    clipped
}

#[derive(Clone, Copy)]
pub struct Frame {
    pub heights: [u16; BARS],
    pub peak_hz: u32,
    /// Relative peak-bin level, in tenths of a dB, with a -72 dB floor.
    pub level_db10: i32,
}

pub fn analyze(bins: &[Complex; POINTS], sample_rate: u32) -> Frame {
    let mut powers = [0u32; BARS];
    let mut peak_power = 0;
    let mut peak_bin = 0;
    // Exclude DC, include Nyquist. Each bar covers eight positive-frequency bins.
    for (bin, value) in bins.iter().enumerate().take(POINTS / 2 + 1).skip(1) {
        let re = i32::from(value.re);
        let im = i32::from(value.im);
        let power = (i64::from(re) * i64::from(re) + i64::from(im) * i64::from(im)) as u32;
        powers[(bin - 1) / 8] = powers[(bin - 1) / 8].max(power);
        if power > peak_power {
            peak_power = power;
            peak_bin = bin;
        }
    }
    Frame {
        heights: powers
            .map(|power| ((relative_db10(power) + 720) * i32::from(HEIGHT) / 720) as u16),
        peak_hz: (peak_bin as u32 * sample_rate + POINTS as u32 / 2) / POINTS as u32,
        level_db10: relative_db10(peak_power),
    }
}

/// Peak attack with a short release; separate slowly falling peak markers.
pub fn smooth(frame: &Frame, heights: &mut [u16; BARS], peaks: &mut [u16; BARS]) {
    for index in 0..BARS {
        heights[index] = frame.heights[index].max(heights[index].saturating_sub(4));
        peaks[index] = heights[index].max(peaks[index].saturating_sub(1));
    }
}

// 10 log10(power / 8192^2), approximated with an integer log2 and fractional
// interpolation. This is a relative visualization scale, not a calibrated SPL
// measurement or an integrated band-energy estimate.
fn relative_db10(power: u32) -> i32 {
    if power == 0 {
        return -720;
    }
    let exponent = 31 - power.leading_zeros();
    let base = 1u64 << exponent;
    let fraction = ((u64::from(power) - base) * 256 / base) as i32;
    let log2_q8 = exponent as i32 * 256 + fraction;
    ((log2_q8 - 26 * 256) * 301 / 2560).clamp(-720, 0)
}

// First half of a 512-point Hann window; the second half is mirrored.
const HANN_HALF: [u16; 256] = [
    0, 1, 5, 11, 20, 31, 45, 61, 79, 100, 124, 150, 178, 209, 242, 278, 316, 357, 400, 445, 493,
    543, 596, 651, 708, 768, 830, 895, 961, 1031, 1102, 1176, 1252, 1330, 1411, 1494, 1579, 1666,
    1756, 1848, 1942, 2038, 2137, 2237, 2340, 2445, 2552, 2661, 2772, 2885, 3000, 3117, 3236, 3358,
    3481, 3606, 3733, 3862, 3993, 4125, 4260, 4396, 4535, 4675, 4816, 4960, 5105, 5252, 5401, 5551,
    5703, 5857, 6012, 6169, 6327, 6487, 6648, 6811, 6975, 7140, 7308, 7476, 7646, 7817, 7989, 8163,
    8338, 8514, 8691, 8869, 9049, 9230, 9411, 9594, 9778, 9963, 10149, 10335, 10523, 10712, 10901,
    11091, 11282, 11474, 11667, 11860, 12054, 12249, 12444, 12640, 12836, 13033, 13230, 13428,
    13627, 13826, 14025, 14224, 14424, 14624, 14825, 15025, 15226, 15427, 15628, 15830, 16031,
    16232, 16434, 16635, 16837, 17038, 17239, 17440, 17641, 17842, 18043, 18243, 18443, 18643,
    18842, 19041, 19239, 19438, 19635, 19833, 20029, 20225, 20421, 20616, 20810, 21004, 21197,
    21389, 21580, 21771, 21961, 22150, 22338, 22525, 22711, 22897, 23081, 23264, 23447, 23628,
    23808, 23987, 24165, 24342, 24517, 24691, 24864, 25036, 25206, 25375, 25543, 25710, 25874,
    26038, 26200, 26360, 26520, 26677, 26833, 26987, 27140, 27291, 27441, 27588, 27735, 27879,
    28022, 28163, 28302, 28439, 28575, 28708, 28840, 28970, 29098, 29224, 29348, 29470, 29591,
    29709, 29825, 29939, 30051, 30161, 30269, 30375, 30479, 30580, 30680, 30777, 30872, 30965,
    31056, 31145, 31231, 31315, 31397, 31476, 31553, 31628, 31701, 31771, 31839, 31905, 31968,
    32029, 32088, 32144, 32198, 32249, 32298, 32345, 32389, 32431, 32470, 32507, 32542, 32574,
    32603, 32631, 32655, 32678, 32697, 32715, 32730, 32742, 32752, 32759, 32764, 32767,
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn constant_dc_disappears_and_hann_is_symmetric() {
        let mut input = [Complex::default(); POINTS];
        assert!(!prepare(&[1200; POINTS], &mut input));
        assert!(input.iter().all(|value| *value == Complex::default()));
        let mut samples = [0; POINTS];
        samples[100] = 100;
        samples[411] = 100;
        prepare(&samples, &mut input);
        assert_eq!(input[100], input[411]);
        assert_eq!(input[0].re, 0);
        assert_eq!(input[511].re, 0);
    }
    #[test]
    fn boosted_input_saturates_without_wrapping() {
        let mut input = [Complex::default(); POINTS];
        let mut samples = [0; POINTS];
        samples[255] = i16::MAX;
        samples[256] = i16::MIN;
        assert!(prepare(&samples, &mut input));
        assert_eq!(input[255].re, i16::MAX);
        assert_eq!(input[256].re, i16::MIN);
        assert!(input.iter().all(|value| value.im == 0));
    }
    #[test]
    fn positive_frequency_bins_map_to_correct_bars() {
        let mut bins = [Complex::default(); POINTS];
        bins[0] = Complex::new(32767, 0); // DC must not dominate.
        bins[32] = Complex::new(4096, 0);
        bins[256] = Complex::new(1024, 0);
        bins[480] = Complex::new(32767, 0); // Ignore the mirrored negative half.
        let frame = analyze(&bins, 15625);
        assert_eq!(frame.peak_hz, 977);
        assert!(frame.heights[3] > frame.heights[31]);
        assert_eq!(frame.heights[0], 0);
        assert!((-61..=-59).contains(&frame.level_db10));
    }
    #[test]
    fn silence_and_full_scale_have_bounded_levels() {
        let bins = [Complex::default(); POINTS];
        let frame = analyze(&bins, 15625);
        assert_eq!(frame.heights, [0; BARS]);
        assert_eq!(frame.peak_hz, 0);
        assert_eq!(frame.level_db10, -720);
        assert_eq!(relative_db10(8192 * 8192), 0);
        assert_eq!(relative_db10(u32::MAX), 0);
        assert_eq!(relative_db10(0), -720);
    }
    #[test]
    fn release_and_peak_hold_decay_without_underflow() {
        let frame = Frame {
            heights: [0; BARS],
            peak_hz: 0,
            level_db10: -720,
        };
        let mut heights = [10; BARS];
        let mut peaks = [15; BARS];
        smooth(&frame, &mut heights, &mut peaks);
        assert_eq!(heights, [6; BARS]);
        assert_eq!(peaks, [14; BARS]);
        for _ in 0..20 {
            smooth(&frame, &mut heights, &mut peaks);
        }
        assert_eq!(heights, [0; BARS]);
        assert_eq!(peaks, [0; BARS]);
    }
}
