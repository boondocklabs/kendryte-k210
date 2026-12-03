//! The TensorFlow Lite Micro Speech classifier, exported as fixed int8 kernels.
//! Input is 49 consecutive 40-channel audio features. Output order is
//! silence, unknown, yes, no.

pub mod frontend;
mod model_params;
use model_params::*;

pub const FEATURE_FRAMES: usize = 49;
pub const FEATURE_CHANNELS: usize = 40;
pub const INPUT_LEN: usize = FEATURE_FRAMES * FEATURE_CHANNELS;
pub const LABELS: [&str; 4] = ["silence", "unknown", "yes", "no"];

const WEIGHTS: &[u8; 16_640] = include_bytes!("../../../models/micro-speech/weights.bin");

/// Caller owns the activation memory, allowing inference without an allocator.
pub struct Scratch {
    conv: [i8; 25 * 20 * 8],
}

impl Scratch {
    pub const fn new() -> Self {
        Self { conv: [0; 4000] }
    }
}

impl Default for Scratch {
    fn default() -> Self {
        Self::new()
    }
}

/// Quantized softmax scores in 0..=255. Sum may differ slightly from 255.
pub fn infer(features: &[i8; INPUT_LEN], scratch: &mut Scratch) -> [u8; 4] {
    // TFLite SAME padding: (49,40), (10,8), stride (2,2) -> (25,20),
    // with top=4 and left=3. Each output channel has its own 10x8 filter.
    for oy in 0..25 {
        for ox in 0..20 {
            for ch in 0..8 {
                let mut acc = CONV_BIAS[ch];
                for ky in 0..10 {
                    let iy = oy * 2 + ky;
                    if !(4..53).contains(&iy) {
                        continue;
                    }
                    for kx in 0..8 {
                        let ix = ox * 2 + kx;
                        if !(3..43).contains(&ix) {
                            continue;
                        }
                        let input = i32::from(features[(iy - 4) * 40 + ix - 3]) - INPUT_ZERO[0];
                        let weight =
                            i32::from(WEIGHTS[(ky * 8 + kx) * 8 + ch] as i8) - CONV_WEIGHT_ZERO[ch];
                        acc += input * weight;
                    }
                }
                let scale = INPUT_SCALE[0] * CONV_WEIGHT_SCALE[ch] / CONV_OUTPUT_SCALE[0];
                let quantized = libm::roundf(acc as f32 * scale) as i32 + CONV_OUTPUT_ZERO[0];
                // Fused ReLU; the output tensor zero point is -128.
                scratch.conv[(oy * 20 + ox) * 8 + ch] =
                    quantized.clamp(CONV_OUTPUT_ZERO[0], 127) as i8;
            }
        }
    }

    let mut logits = [0f32; 4];
    for class in 0..4 {
        let mut acc = FC_BIAS[class];
        for i in 0..4000 {
            let value = i32::from(scratch.conv[i]) - CONV_OUTPUT_ZERO[0];
            let weight = i32::from(WEIGHTS[640 + class * 4000 + i] as i8) - FC_WEIGHT_ZERO[0];
            acc += value * weight;
        }
        let scale = CONV_OUTPUT_SCALE[0] * FC_WEIGHT_SCALE[0] / FC_OUTPUT_SCALE[0];
        let quantized =
            (libm::roundf(acc as f32 * scale) as i32 + FC_OUTPUT_ZERO[0]).clamp(-128, 127);
        logits[class] = (quantized - FC_OUTPUT_ZERO[0]) as f32 * FC_OUTPUT_SCALE[0];
    }
    let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut exps = [0f32; 4];
    let mut sum = 0f32;
    for i in 0..4 {
        exps[i] = libm::expf(logits[i] - max);
        sum += exps[i];
    }
    let mut scores = [0u8; 4];
    for i in 0..4 {
        scores[i] = (libm::roundf(exps[i] * 256.0 / sum) as i32).clamp(0, 255) as u8;
    }
    scores
}

pub fn best_label(scores: &[u8; 4]) -> (&'static str, u8) {
    let index = (0..4).max_by_key(|&i| scores[i]).unwrap();
    (LABELS[index], scores[index])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_litert_for_uniform_inputs() {
        let mut scratch = Scratch::new();
        // ai-edge-litert 2.4.1, using the checked-in upstream FlatBuffer.
        for (value, expected) in [
            (-128, [64, 64, 64, 64]),
            (-100, [0, 60, 60, 136]),
            (0, [0, 7, 8, 241]),
            (100, [0, 90, 75, 90]),
            (127, [0, 85, 85, 85]),
        ] {
            let scores = infer(&[value; INPUT_LEN], &mut scratch);
            for i in 0..4 {
                assert!(
                    (i16::from(scores[i]) - expected[i]).abs() <= 3,
                    "input={value}, class={i}, scores={scores:?}"
                );
            }
        }
    }

    #[test]
    fn matches_litert_for_varying_features() {
        let mut features = [0i8; INPUT_LEN];
        for (i, feature) in features.iter_mut().enumerate() {
            *feature = (((i * 73 + 19) & 255) as i16 - 128) as i8;
        }
        let scores = infer(&features, &mut Scratch::new());
        for (actual, expected) in scores.into_iter().zip([0, 9, 101, 146]) {
            assert!(
                (i16::from(actual) - expected).abs() <= 3,
                "scores={scores:?}"
            );
        }
    }
}
