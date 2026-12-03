//! Ahead-of-time runner for the pretrained UltraFace UltraSlim INT8 TFLite model.
//! Activations are NHWC unsigned-offset INT8; KPU transfers use planar CHW.
//! Burn Flex computes face probabilities from the trained detector heads.
#![allow(clippy::excessive_precision)] // Preserve exported model scales.

extern crate alloc;

use crate::{
    KpuError, KpuKernel as Kernel, KpuPool as Pool, KpuTensor as Tensor, QuantizedConv,
    QuantizedKpu,
};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug)]
pub enum Error {
    Buffer,
    Kpu(KpuError),
}
impl From<KpuError> for Error {
    fn from(value: KpuError) -> Self {
        Self::Kpu(value)
    }
}

#[derive(Clone, Copy)]
pub struct TensorDesc {
    pub offset: usize,
    pub height: usize,
    pub width: usize,
    pub channels: usize,
    pub scale: f32,
    pub zero: i8,
}
impl TensorDesc {
    fn len(self) -> usize {
        self.height * self.width * self.channels
    }
}
#[derive(Clone, Copy)]
pub struct Op {
    pub index: usize,
    input: usize,
    output: usize,
    depthwise: usize,
    kernel: usize,
    stride: usize,
    activation: usize,
    cpu: usize,
    weight: usize,
    weight_len: usize,
    batchnorm: usize,
    bias: usize,
    scales: usize,
}
include!("ultraface_generated.rs");
pub const PARAMETERS: &[u8] = include_bytes!("../../../models/ultraface/ultraface-params.bin");
pub const SCRATCH_BYTES: usize = 131_072;

#[cfg(target_arch = "riscv64")]
fn cycles() -> u64 {
    let value;
    unsafe { core::arch::asm!("rdcycle {}", out(reg) value, options(nomem, nostack)) };
    value
}
#[cfg(not(target_arch = "riscv64"))]
fn cycles() -> u64 {
    0
}

fn desc(id: usize) -> Result<TensorDesc, Error> {
    TENSORS.get(id).copied().flatten().ok_or(Error::Buffer)
}
fn bytes(at: usize, len: usize) -> Result<&'static [u8], Error> {
    PARAMETERS.get(at..at + len).ok_or(Error::Buffer)
}
fn round(value: f32) -> i32 {
    libm::roundf(value) as i32
}

pub struct Runtime<'a> {
    arena: &'a mut [u8],
    scratch: &'a mut [u8],
}
impl<'a> Runtime<'a> {
    pub fn new(arena: &'a mut [u8], scratch: &'a mut [u8]) -> Result<Self, Error> {
        if arena.len() < ARENA_BYTES || scratch.len() < SCRATCH_BYTES {
            return Err(Error::Buffer);
        }
        Ok(Self { arena, scratch })
    }
    pub fn input_mut(&mut self) -> &mut [u8] {
        &mut self.arena[..128 * 128 * 3]
    }
    /// Return a detector head retained in CPU memory by the chained runner.
    pub fn head(&self, id: usize) -> Result<&[u8], Error> {
        if ![133, 136, 142, 148, 151, 153].contains(&id) {
            return Err(Error::Buffer);
        }
        self.output(id)
    }
    fn output(&self, id: usize) -> Result<&[u8], Error> {
        let d = desc(id)?;
        self.arena
            .get(d.offset..d.offset + d.len())
            .ok_or(Error::Buffer)
    }
    fn execute_cpu(&mut self, op: Op, input: TensorDesc, output: TensorDesc) -> Result<(), Error> {
        if input.offset + input.len() > output.offset || output.channels > 256 {
            return Err(Error::Buffer);
        }
        let (earlier, later) = self.arena.split_at_mut(output.offset);
        let source = &earlier[input.offset..input.offset + input.len()];
        let result = &mut later[..output.len()];
        let weights = bytes(op.weight, op.weight_len)?;
        let bias = bytes(op.bias, output.channels * 4)?;
        let scales = bytes(op.scales, output.channels * 4)?;
        let mut channel_bias = [0i64; 256];
        let mut channel_scale = [0f32; 256];
        for c in 0..output.channels {
            channel_bias[c] = i64::from(i32::from_le_bytes(
                bias[c * 4..c * 4 + 4].try_into().unwrap(),
            ));
            let scale = f32::from_le_bytes(scales[c * 4..c * 4 + 4].try_into().unwrap());
            channel_scale[c] = input.scale * scale / output.scale;
        }
        let input_zero = 128 + i32::from(input.zero);
        let output_zero = 128 + i32::from(output.zero);
        let minimum = if op.activation == 1 { output_zero } else { 0 };
        if op.kernel == 1 {
            for pixel in 0..output.width * output.height {
                let input_at = pixel * input.channels;
                let output_at = pixel * output.channels;
                for c in 0..output.channels {
                    let weight_at = c * input.channels;
                    let mut acc = channel_bias[c];
                    for ic in 0..input.channels {
                        let x = i32::from(source[input_at + ic]) - input_zero;
                        let w = i32::from(weights[weight_at + ic]) - 128;
                        acc += i64::from(x * w);
                    }
                    let value = round(acc as f32 * channel_scale[c]) + output_zero;
                    result[output_at + c] = value.clamp(minimum, 255) as u8;
                }
            }
            return Ok(());
        }
        let pad = (op.kernel - 1) / 2;
        for y in 0..output.height {
            for x in 0..output.width {
                for c in 0..output.channels {
                    let mut acc = channel_bias[c];
                    for ky in 0..op.kernel {
                        let iy = y * op.stride + ky;
                        if iy < pad || iy - pad >= input.height {
                            continue;
                        }
                        for kx in 0..op.kernel {
                            let ix = x * op.stride + kx;
                            if ix < pad || ix - pad >= input.width {
                                continue;
                            }
                            for ic in 0..input.channels {
                                let pixel = i32::from(
                                    source[((iy - pad) * input.width + ix - pad) * input.channels
                                        + ic],
                                ) - input_zero;
                                let w = i32::from(
                                    weights[((c * input.channels + ic) * op.kernel + ky)
                                        * op.kernel
                                        + kx],
                                ) - 128;
                                acc += i64::from(pixel * w);
                            }
                        }
                    }
                    let value = round(acc as f32 * channel_scale[c]) + output_zero;
                    result[(y * output.width + x) * output.channels + c] =
                        value.clamp(minimum, 255) as u8;
                }
            }
        }
        Ok(())
    }
    pub fn invoke(&mut self, backend: &mut QuantizedKpu<'_, '_>) -> Result<(), Error> {
        self.invoke_inner(backend, None)
    }
    pub fn invoke_timed(
        &mut self,
        backend: &mut QuantizedKpu<'_, '_>,
        elapsed: &mut [u64; 38],
    ) -> Result<(), Error> {
        self.invoke_inner(backend, Some(elapsed))
    }
    fn invoke_inner(
        &mut self,
        backend: &mut QuantizedKpu<'_, '_>,
        mut elapsed: Option<&mut [u64; 38]>,
    ) -> Result<(), Error> {
        // Keep consecutive layers in AI SRAM. A host copy is required only
        // for branches, detector heads, small padded layers, and stride-two
        // depthwise layers whose full-resolution KPU output must be sampled.
        let mut previous: Option<(usize, Tensor)> = None;
        for (position, op) in OPERATIONS.iter().copied().enumerate() {
            let started = cycles();
            let input = desc(op.input)?;
            let output = desc(op.output)?;
            if op.cpu != 0 {
                self.execute_cpu(op, input, output)?;
                previous = None;
                if let Some(profile) = elapsed.as_deref_mut() {
                    profile[position] = cycles().wrapping_sub(started);
                }
                continue;
            }
            let small = input.width < 4;
            let tensor = if let Some((id, tensor)) = previous.filter(|(id, _)| *id == op.input) {
                debug_assert_eq!(id, op.input);
                tensor
            } else {
                let source = &self.arena[input.offset..input.offset + input.len()];
                if small {
                    if input.width != 2 || input.height != 2 || op.stride != 1 || op.depthwise != 0
                    {
                        return Err(Error::Buffer);
                    }
                    self.scratch[..input.channels * 16].fill((i32::from(input.zero) + 128) as u8);
                    for c in 0..input.channels {
                        for y in 0..2 {
                            for x in 0..2 {
                                self.scratch[c * 16 + y * 4 + x] =
                                    source[(y * 2 + x) * input.channels + c];
                            }
                        }
                    }
                    let tensor = Tensor::new(0, 4, 4, input.channels)?;
                    backend.upload(tensor, &self.scratch[..input.channels * 16])?;
                    tensor
                } else {
                    let pixels = input.width * input.height;
                    for c in 0..input.channels {
                        for p in 0..pixels {
                            self.scratch[c * pixels + p] = source[p * input.channels + c];
                        }
                    }
                    let tensor = Tensor::new(0, input.width, input.height, input.channels)?;
                    backend.upload(tensor, &self.scratch[..input.len()])?;
                    tensor
                }
            };
            let kernel = match (op.depthwise, op.kernel) {
                (1, 3) => Kernel::Depthwise3x3,
                (0, 3) => Kernel::Spatial3x3,
                (0, 1) => Kernel::Pointwise,
                _ => return Err(Error::Buffer),
            };
            let pool = if op.depthwise == 0 && op.stride == 2 {
                Pool::SampleTopLeft2
            } else {
                Pool::None
            };
            let output_offset = if tensor.offset() == 0 { 0x40000 } else { 0 };
            let bn_bytes = bytes(op.batchnorm, output.channels * 12)?;
            let output_tensor = backend.conv2d_i8(QuantizedConv {
                input: tensor,
                output_offset,
                output_channels: output.channels,
                kernel,
                pool,
                weights: bytes(op.weight, op.weight_len)?,
                batchnorm: bn_bytes,
                input_zero: input.zero,
                output_zero: output.zero,
                relu: op.activation == 1,
            })?;
            let next = OPERATIONS.get(position + 1);
            let chains = next.is_some_and(|next| next.cpu == 0 && next.input == op.output)
                && !(op.depthwise == 1 && op.stride == 2)
                && output.width >= 4;
            let needed_later = OPERATIONS
                .get(position + 2..)
                .unwrap_or(&[])
                .iter()
                .any(|later| later.input == op.output);
            if !chains || needed_later {
                let result_len = output.len();
                if op.depthwise == 1 && op.stride == 2 {
                    backend.download_sample_top_left2(
                        output_tensor,
                        &mut self.scratch[..result_len],
                    )?;
                } else {
                    backend
                        .download(output_tensor, &mut self.scratch[..output_tensor.elements()])?;
                }
                let result = &mut self.arena[output.offset..output.offset + result_len];
                let out_pixels = output.width * output.height;
                if small {
                    for c in 0..output.channels {
                        for y in 0..2 {
                            for x in 0..2 {
                                result[(y * 2 + x) * output.channels + c] =
                                    self.scratch[c * 16 + y * 4 + x];
                            }
                        }
                    }
                } else {
                    for c in 0..output.channels {
                        for p in 0..out_pixels {
                            result[p * output.channels + c] = self.scratch[c * out_pixels + p];
                        }
                    }
                }
            }
            previous = chains.then_some((op.output, output_tensor));
            if let Some(profile) = elapsed.as_deref_mut() {
                profile[position] = cycles().wrapping_sub(started);
            }
        }
        Ok(())
    }
    pub fn decode(&self, threshold: f32, result: &mut [Detection]) -> Result<usize, Error> {
        let score_ids = [133, 136, 142];
        let box_ids = [148, 151, 153];
        let probabilities = self.face_probabilities()?;
        let mut count = 0;
        let mut anchor = 0;
        for head in 0..3 {
            let scores = self.output(score_ids[head])?;
            let boxes = self.output(box_ids[head])?;
            let box_quant = desc(box_ids[head])?;
            for row in 0..scores.len() / 2 {
                let probability = probabilities[anchor];
                if probability >= threshold {
                    let mut delta = [0.0; 4];
                    for k in 0..4 {
                        delta[k] =
                            (f32::from(boxes[row * 4 + k]) - 128.0 - f32::from(box_quant.zero))
                                * box_quant.scale;
                    }
                    let center_bytes = bytes(PRIOR_CENTER_OFFSET + anchor * 2, 2)?;
                    let size_bytes = bytes(PRIOR_SIZE_OFFSET + anchor * 2, 2)?;
                    let pc =
                        [0, 1].map(|k| (f32::from(center_bytes[k] as i8) + 128.0) * 0.0036764706);
                    let ps =
                        [0, 1].map(|k| (f32::from(size_bytes[k] as i8) + 128.0) * 0.0078431377);
                    let cx = delta[0] * 0.1 * ps[0] + pc[0];
                    let cy = delta[1] * 0.1 * ps[1] + pc[1];
                    let w = libm::expf(delta[2] * 0.2) * ps[0] * 0.5;
                    let h = libm::expf(delta[3] * 0.2) * ps[1] * 0.5;
                    if count < result.len() {
                        result[count] = Detection {
                            score: probability,
                            x1: (cx - w).clamp(0.0, 1.0),
                            y1: (cy - h).clamp(0.0, 1.0),
                            x2: (cx + w).clamp(0.0, 1.0),
                            y2: (cy + h).clamp(0.0, 1.0),
                        };
                        count += 1;
                    }
                }
                anchor += 1;
            }
        }
        // Tiny NMS: sort by score and compact survivors in place.
        for i in 0..count {
            let mut best = i;
            for j in i + 1..count {
                if result[j].score > result[best].score {
                    best = j;
                }
            }
            result.swap(i, best);
        }
        let mut kept = 0;
        for i in 0..count {
            if (0..kept).all(|j| iou(result[i], result[j]) < 0.3) {
                result[kept] = result[i];
                kept += 1;
            }
        }
        Ok(kept)
    }

    /// Dequantize every background/face logit pair, then let Burn Flex apply
    /// sigmoid(face - background) across the detector's 172 anchors.
    fn face_probabilities(&self) -> Result<Vec<f32>, Error> {
        const ANCHORS: usize = 172;
        let mut logits = Vec::with_capacity(ANCHORS);
        for id in [133, 136, 142] {
            let scores = self.output(id)?;
            let quant = desc(id)?;
            for pair in scores.as_chunks::<2>().0 {
                logits.push((f32::from(pair[1]) - f32::from(pair[0])) * quant.scale);
            }
        }
        if logits.len() != ANCHORS {
            return Err(Error::Buffer);
        }
        Ok(crate::sigmoid_f32(logits))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Detection {
    pub score: f32,
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}
impl Detection {
    pub const EMPTY: Self = Self {
        score: 0.0,
        x1: 0.0,
        y1: 0.0,
        x2: 0.0,
        y2: 0.0,
    };
}
fn iou(a: Detection, b: Detection) -> f32 {
    let w = (a.x2.min(b.x2) - a.x1.max(b.x1)).max(0.0);
    let h = (a.y2.min(b.y2) - a.y1.max(b.y1)).max(0.0);
    let intersection = w * h;
    let area_a = (a.x2 - a.x1).max(0.0) * (a.y2 - a.y1).max(0.0);
    let area_b = (b.x2 - b.x1).max(0.0) * (b.y2 - b.y1).max(0.0);
    intersection / (area_a + area_b - intersection).max(1e-9)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn burn_head_probabilities_match_scalar_reference_and_decode_faces() {
        let mut arena = alloc::vec![0; ARENA_BYTES];
        let mut scratch = alloc::vec![0; SCRATCH_BYTES];
        let runtime = Runtime::new(&mut arena, &mut scratch).unwrap();
        for (id, data) in [
            (
                133,
                &include_bytes!("../../../models/ultraface/fixtures/ultraface_head_133.bin")[..],
            ),
            (
                136,
                &include_bytes!("../../../models/ultraface/fixtures/ultraface_head_136.bin")[..],
            ),
            (
                142,
                &include_bytes!("../../../models/ultraface/fixtures/ultraface_head_142.bin")[..],
            ),
            (
                148,
                &include_bytes!("../../../models/ultraface/fixtures/ultraface_head_148.bin")[..],
            ),
            (
                151,
                &include_bytes!("../../../models/ultraface/fixtures/ultraface_head_151.bin")[..],
            ),
            (
                153,
                &include_bytes!("../../../models/ultraface/fixtures/ultraface_head_153.bin")[..],
            ),
        ] {
            let tensor = desc(id).unwrap();
            assert_eq!(data.len(), tensor.len());
            runtime.arena[tensor.offset..tensor.offset + tensor.len()].copy_from_slice(data);
        }
        let probabilities = runtime.face_probabilities().unwrap();
        let mut index = 0;
        for id in [133, 136, 142] {
            let scores = runtime.head(id).unwrap();
            let quant = desc(id).unwrap();
            for pair in scores.as_chunks::<2>().0 {
                let logit = (f32::from(pair[1]) - f32::from(pair[0])) * quant.scale;
                let expected = 1.0 / (1.0 + libm::expf(-logit));
                assert!((probabilities[index] - expected).abs() < 1e-5);
                index += 1;
            }
        }
        assert_eq!(index, 172);
        let mut faces = [Detection::EMPTY; 16];
        assert_eq!(runtime.decode(0.5, &mut faces).unwrap(), 2);
    }
}
