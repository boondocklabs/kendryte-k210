#![no_std]

//! A Burn Conv2d router for the K210 KPU and Flex CPU backend.
//!
//! Call [`Router::conv2d`] in a Burn model's forward path. Eligible unsigned
//! 8-bit convolutions run on the KPU; other convolutions use Burn Flex.

#[path = "models/micro_speech/mod.rs"]
pub mod micro_speech;
#[path = "models/mlperf_tiny/mod.rs"]
pub mod mlperf_tiny;
#[path = "models/ultraface/mod.rs"]
pub mod ultraface;

extern crate alloc;
#[cfg(test)]
extern crate std;

use alloc::vec::Vec;
use burn::tensor::{activation::sigmoid, module, ops::ConvOptions, Device, Tensor, TensorData};

use kendryte_k210::kpu::{self, Activation, BatchNorm, Conv2d, Kernel, Kpu, Pool, Quantization};

pub use kendryte_k210::kpu::{
    Error as KpuError, Kernel as KpuKernel, Pool as KpuPool, Tensor as KpuTensor,
};

/// A signed INT8 convolution already lowered from a trained model graph.
pub struct QuantizedConv<'a> {
    pub input: KpuTensor,
    pub output_offset: usize,
    pub output_channels: usize,
    pub kernel: KpuKernel,
    pub pool: KpuPool,
    pub weights: &'a [u8],
    pub batchnorm: &'a [u8],
    pub input_zero: i8,
    pub output_zero: i8,
    pub relu: bool,
}

/// Owns the KPU transfer and quantized convolution path used by model crates.
pub struct QuantizedKpu<'a, 'c> {
    kpu: &'a mut Kpu<'c>,
}

impl<'a, 'c> QuantizedKpu<'a, 'c> {
    pub fn new(kpu: &'a mut Kpu<'c>) -> Self {
        Self { kpu }
    }

    pub fn upload(&mut self, tensor: KpuTensor, data: &[u8]) -> Result<(), KpuError> {
        self.kpu.upload(tensor, data)
    }

    pub fn download(&mut self, tensor: KpuTensor, data: &mut [u8]) -> Result<(), KpuError> {
        self.kpu.download(tensor, data)
    }

    pub fn download_sample_top_left2(
        &mut self,
        tensor: KpuTensor,
        data: &mut [u8],
    ) -> Result<(), KpuError> {
        self.kpu.download_sample_top_left2(tensor, data)
    }

    pub fn conv2d_i8(&mut self, spec: QuantizedConv<'_>) -> Result<KpuTensor, KpuError> {
        if spec.output_channels > 1024 || spec.batchnorm.len() != spec.output_channels * 12 {
            return Err(KpuError::Length);
        }
        let conv = Conv2d::new(
            spec.input,
            spec.output_offset,
            spec.output_channels,
            spec.kernel,
            spec.pool,
        )?;
        let mut bn = [BatchNorm::identity(); 1024];
        for (channel, item) in bn[..spec.output_channels].iter_mut().enumerate() {
            let at = channel * 12;
            *item = BatchNorm {
                multiplier: i32::from_le_bytes(spec.batchnorm[at..at + 4].try_into().unwrap()),
                add: i32::from_le_bytes(spec.batchnorm[at + 4..at + 8].try_into().unwrap()),
                shift: spec.batchnorm[at + 8],
            };
        }
        let minimum = if spec.relu {
            (i32::from(spec.output_zero) + 128) as u8
        } else {
            0
        };
        let activation = Activation::requantize_i8(spec.output_zero, minimum, 255, 16)?;
        self.kpu.convolve(
            conv,
            spec.weights,
            &bn[..spec.output_channels],
            &activation,
            Quantization::from_tflite_i8(spec.input_zero, 0, spec.kernel),
        )?;
        Ok(conv.output())
    }
}

/// Apply Burn Flex sigmoid to a model's dequantized logits.
pub fn sigmoid_f32(logits: Vec<f32>) -> Vec<f32> {
    let len = logits.len();
    let device = Device::flex();
    let tensor = Tensor::<1>::from_data(TensorData::new(logits, [len]), &device);
    sigmoid(tensor)
        .into_data()
        .try_to_vec::<f32>()
        .expect("Burn Flex sigmoid output")
}

/// The processor that executed a convolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Kpu,
    Flex,
}

/// A KPU execution failure. Unsupported operations use Flex instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error(pub kpu::Error);

/// Routes Burn convolutions between the KPU and Flex.
pub struct Router<'a, 'c> {
    kpu: &'a mut Kpu<'c>,
}

impl<'a, 'c> Router<'a, 'c> {
    pub fn new(kpu: &'a mut Kpu<'c>) -> Self {
        Self { kpu }
    }

    /// Execute a Burn Conv2d, offloading when its semantics fit KPU 8-bit mode.
    ///
    /// The KPU route requires batch size one, no bias, unit stride/dilation,
    /// 1x1 or same-padded 3x3 kernels, and unsigned integral inputs/weights.
    /// A conservative bound excludes results that might saturate at 255.
    pub fn conv2d(
        &mut self,
        input: Tensor<4>,
        weight: Tensor<4>,
        bias: Option<Tensor<1>>,
        options: ConvOptions<2>,
    ) -> Result<(Tensor<4>, Route), Error> {
        if let Some((conv, input_bytes, weight_bytes, output_shape)) =
            prepare(&input, &weight, bias.as_ref(), &options)
        {
            self.kpu.upload(conv.input(), &input_bytes).map_err(Error)?;
            let mut bn = Vec::new();
            bn.resize(conv.output().channels(), BatchNorm::identity());
            self.kpu
                .convolve(
                    conv,
                    &weight_bytes,
                    &bn,
                    &Activation::relu(),
                    Quantization::default(),
                )
                .map_err(Error)?;
            let mut result = alloc::vec![0u8; conv.output().elements()];
            self.kpu
                .download(conv.output(), &mut result)
                .map_err(Error)?;
            let device = input.device();
            let result = Tensor::from_data(
                TensorData::new(
                    result.into_iter().map(f32::from).collect::<Vec<_>>(),
                    output_shape,
                ),
                &device,
            );
            return Ok((result, Route::Kpu));
        }
        Ok((module::conv2d(input, weight, bias, options), Route::Flex))
    }
}

type PreparedConv = (Conv2d, Vec<u8>, Vec<u8>, [usize; 4]);

fn prepare(
    input: &Tensor<4>,
    weight: &Tensor<4>,
    bias: Option<&Tensor<1>>,
    options: &ConvOptions<2>,
) -> Option<PreparedConv> {
    let [batch, channels, height, width] = input.dims();
    let [output_channels, weight_channels, kernel_height, kernel_width] = weight.dims();
    if batch != 1
        || bias.is_some()
        || options.groups != 1
        || options.stride != [1, 1]
        || options.dilation != [1, 1]
        || weight_channels != channels
    {
        return None;
    }
    let kernel = match (kernel_height, kernel_width, options.padding) {
        (1, 1, [(0, 0), (0, 0)]) => Kernel::Pointwise,
        (3, 3, [(1, 1), (1, 1)]) => Kernel::Spatial3x3,
        _ => return None,
    };
    let input_values = input.clone().into_data().try_to_vec::<f32>().ok()?;
    let weight_values = weight.clone().into_data().try_to_vec::<f32>().ok()?;
    let input_bytes = u8_values(&input_values)?;
    let weight_bytes = u8_values(&weight_values)?;
    let input_tensor = kpu::Tensor::new(0, width, height, channels).ok()?;
    let output_offset = input_tensor.storage_bytes().checked_add(63)? & !63;
    let conv = Conv2d::new(
        input_tensor,
        output_offset,
        output_channels,
        kernel,
        Pool::None,
    )
    .ok()?;
    if weight_bytes.len() != conv.weights_len() {
        return None;
    }
    let max_input = input_bytes.iter().copied().max().unwrap_or(0) as usize;
    let per_channel = weight_bytes.len() / output_channels;
    if weight_bytes.chunks_exact(per_channel).any(|channel| {
        max_input * channel.iter().map(|&weight| weight as usize).sum::<usize>() > 255
    }) {
        return None;
    }
    Some((
        conv,
        input_bytes,
        weight_bytes,
        [1, output_channels, height, width],
    ))
}

fn u8_values(values: &[f32]) -> Option<Vec<u8>> {
    values
        .iter()
        .map(|&value| {
            if value.is_finite() && (0.0..=255.0).contains(&value) && value == (value as u8) as f32
            {
                Some(value as u8)
            } else {
                None
            }
        })
        .collect()
}
