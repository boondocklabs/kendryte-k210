//! MLPerf Tiny keyword spotting DS-CNN, lowered to the K210 KPU.
//! The first 10x4 convolution uses an im2col-to-1x1 transformation.

use crate::{KpuError, KpuKernel, KpuPool, KpuTensor, QuantizedConv, QuantizedKpu};

pub mod frontend;

pub const INPUT_LEN: usize = 49 * 10;
pub const CLASSES: usize = 12;
const PARAMETERS: &[u8] = include_bytes!("../../../models/mlperf-tiny/kws-params.bin");

#[derive(Clone, Copy)]
pub struct Layer {
    weight: usize,
    weight_len: usize,
    bn: usize,
    input_zero: i32,
    output_zero: i32,
    depthwise: u8,
}
#[path = "kws_generated.rs"]
mod generated;
use generated::*;

pub struct Runtime {
    patches: [u8; 25 * 5 * 40],
    output: [u8; 25 * 5 * 64],
}

impl Runtime {
    pub const fn new() -> Self {
        Self {
            patches: [0; 5000],
            output: [0; 8000],
        }
    }

    /// Model-only inference over the official 49x10 INT8 MFCC input tensor.
    pub fn infer(
        &mut self,
        backend: &mut QuantizedKpu<'_, '_>,
        input: &[i8; INPUT_LEN],
    ) -> Result<[u8; CLASSES], KpuError> {
        self.fill_patches(input);
        let source = KpuTensor::new(0, 5, 25, 40)?;
        backend.upload(source, &self.patches)?;
        let mut current = source;
        for (index, layer) in LAYERS.iter().enumerate() {
            let offset = if index % 2 == 0 { 0x40000 } else { 0 };
            current = backend.conv2d_i8(QuantizedConv {
                input: current,
                output_offset: offset,
                output_channels: 64,
                kernel: if layer.depthwise != 0 {
                    KpuKernel::Depthwise3x3
                } else {
                    KpuKernel::Pointwise
                },
                pool: KpuPool::None,
                weights: &PARAMETERS[layer.weight..layer.weight + layer.weight_len],
                batchnorm: &PARAMETERS[layer.bn..layer.bn + 64 * 12],
                input_zero: layer.input_zero as i8,
                output_zero: layer.output_zero as i8,
                relu: true,
            })?;
        }
        backend.download(current, &mut self.output)?;
        Ok(self.postprocess())
    }

    fn fill_patches(&mut self, input: &[i8; INPUT_LEN]) {
        // TFLite SAME padding for 49x10, kernel 10x4, stride 2:
        // top=4, left=1. Store 40 patch values as KPU planar channels.
        let padded = (LAYERS[0].input_zero + 128) as u8;
        self.patches.fill(padded);
        for oy in 0..25 {
            for ox in 0..5 {
                for ky in 0..10 {
                    let iy = oy * 2 + ky;
                    if !(4..53).contains(&iy) {
                        continue;
                    }
                    for kx in 0..4 {
                        let ix = ox * 2 + kx;
                        if !(1..11).contains(&ix) {
                            continue;
                        }
                        let channel = ky * 4 + kx;
                        self.patches[channel * 125 + oy * 5 + ox] =
                            (i32::from(input[(iy - 4) * 10 + ix - 1]) + 128) as u8;
                    }
                }
            }
        }
    }

    fn postprocess(&self) -> [u8; CLASSES] {
        let mut pooled = [0i32; 64];
        for (c, value) in pooled.iter_mut().enumerate() {
            let mut sum = 0i32;
            for p in 0..125 {
                sum += i32::from(self.output[c * 125 + p]);
            }
            *value = (sum + 62) / 125;
        }
        let mut logits = [0f32; CLASSES];
        let fc_scale = FC_INPUT_SCALE * f32_at(FC_SCALES) / FC_OUTPUT_SCALE;
        for class in 0..CLASSES {
            let mut acc = i32_at(FC_BIAS + class * 4);
            for channel in 0..64 {
                let value = pooled[channel] - (FC_INPUT_ZERO + 128);
                let weight = PARAMETERS[FC_WEIGHT + class * 64 + channel] as i8;
                acc += value * i32::from(weight);
            }
            let q = (libm::roundf(acc as f32 * fc_scale) as i32 + FC_OUTPUT_ZERO).clamp(-128, 127);
            logits[class] = (q - FC_OUTPUT_ZERO) as f32 * FC_OUTPUT_SCALE;
        }
        let max = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let mut exps = [0f32; CLASSES];
        let mut sum = 0f32;
        for c in 0..CLASSES {
            exps[c] = libm::expf(logits[c] - max);
            sum += exps[c];
        }
        let mut scores = [0u8; CLASSES];
        for c in 0..CLASSES {
            scores[c] = (libm::roundf(exps[c] * 256.0 / sum) as i32).clamp(0, 255) as u8;
        }
        scores
    }
}
impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

fn i32_at(at: usize) -> i32 {
    i32::from_le_bytes(PARAMETERS[at..at + 4].try_into().unwrap())
}
fn f32_at(at: usize) -> f32 {
    f32::from_le_bytes(PARAMETERS[at..at + 4].try_into().unwrap())
}
