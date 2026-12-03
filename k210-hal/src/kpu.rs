//! Synchronous, allocation-free K210 8-bit KPU convolution driver.
//!
//! Owns the KPU and its 2 MiB AI SRAM. Feature tensors use planar CHW bytes at
//! the API boundary; padded channel-group layout is handled internally. Layer
//! parameters are copied into permanently owned uncached workspace before use.
//! This is a hardware driver, not a `.kmodel` file interpreter.
use crate::{
    clock::{ClockError, Clocks, Hertz},
    delay::cycle_count,
    pac,
};
use core::mem::MaybeUninit;
use embedded_hal::delay::DelayNs;

const AI_BASE: usize = 0x4060_0000;
pub const AI_SRAM_BYTES: usize = 2 * 1024 * 1024;
/// Total relocated weights per layer; hardware fetches at most 30 KiB per load.
pub const MAX_WEIGHTS: usize = 64 * 1024;
const WEIGHT_LOAD_BYTES: usize = 30 * 1024;
const SIGN36_MIN: i64 = -(1i64 << 35);
const SIGN36_MAX: i64 = (1i64 << 35) - 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Clock(ClockError),
    WorkspaceNotUncached,
    InvalidShape,
    InvalidAddress,
    Length,
    Overlap,
    WeightCapacity,
    InvalidQuantization,
    InvalidActivation,
    Timeout,
    Faulted,
    InvalidTimeout,
    Dma(crate::dma::Error),
}

/// Permanently reserved KPU parameter storage (73,984 bytes, alignment 256).
/// Place a static `Workspace::new()` in `.dma`; cached aliases are rejected.
#[repr(C, align(256))]
pub struct Workspace {
    weights: [MaybeUninit<u8>; MAX_WEIGHTS],
    batchnorm: [MaybeUninit<u64>; 1024],
    activation: [MaybeUninit<u64>; 32],
}
impl Workspace {
    pub const fn new() -> Self {
        Self {
            weights: [MaybeUninit::uninit(); MAX_WEIGHTS],
            batchnorm: [MaybeUninit::uninit(); 1024],
            activation: [MaybeUninit::uninit(); 32],
        }
    }
}
impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}

/// A bounds-checked region of AI SRAM; offset is in bytes, aligned to 64.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tensor {
    offset: usize,
    width: usize,
    height: usize,
    channels: usize,
}
impl Tensor {
    pub fn new(offset: usize, width: usize, height: usize, channels: usize) -> Result<Self, Error> {
        if !(1..=960).contains(&width)
            || !(1..=512).contains(&height)
            || !(1..=1024).contains(&channels)
        {
            return Err(Error::InvalidShape);
        }
        let tensor = Self {
            offset,
            width,
            height,
            channels,
        };
        if offset % 64 != 0
            || offset
                .checked_add(tensor.storage_bytes())
                .map_or(true, |end| end > AI_SRAM_BYTES)
        {
            return Err(Error::InvalidAddress);
        }
        Ok(tensor)
    }
    pub fn width(self) -> usize {
        self.width
    }
    pub fn height(self) -> usize {
        self.height
    }
    pub fn channels(self) -> usize {
        self.channels
    }
    pub fn offset(self) -> usize {
        self.offset
    }
    pub fn elements(self) -> usize {
        self.width * self.height * self.channels
    }
    pub fn storage_bytes(self) -> usize {
        let (groups, row, _) = self.layout();
        self.channels.div_ceil(groups) * row * self.height * 64
    }
    fn layout(self) -> (usize, usize, usize) {
        match self.width {
            1..=16 => (4, 1, 16),
            17..=32 => (2, 1, 32),
            _ => (1, self.width.div_ceil(64), 64),
        }
    }
    fn physical_offset(self, c: usize, y: usize, x: usize) -> usize {
        let (groups, row, padding) = self.layout();
        self.offset
            + (c / groups) * row * self.height * 64
            + (c % groups) * padding
            + y * row * 64
            + x
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kernel {
    Pointwise,
    Spatial3x3,
    Depthwise3x3,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pool {
    None,
    Max2,
    Average2,
    Max4,
    Average4,
    SampleTopLeft2,
    SampleTopRight2,
}
impl Pool {
    fn factor(self) -> usize {
        match self {
            Self::None => 1,
            Self::Max2 | Self::Average2 | Self::SampleTopLeft2 | Self::SampleTopRight2 => 2,
            _ => 4,
        }
    }
    fn bits(self) -> u64 {
        match self {
            Self::None => 0,
            Self::Max2 => 1,
            Self::Average2 => 2,
            Self::Max4 => 3,
            Self::Average4 => 4,
            Self::SampleTopLeft2 => 5,
            Self::SampleTopRight2 => 6,
        }
    }
}

/// Convolution correction terms. The regular convolution adds
/// `(arg_w*sum(w)>>shift_w) + (arg_x*sum(x)>>shift_x) + arg_add*input_channels`
/// to `sum(w*x)`. Depthwise applies arg_add once per channel.
/// Signed fields are range checked.
#[derive(Clone, Copy, Debug, Default)]
pub struct Quantization {
    pub arg_w: i32,
    pub shift_w: u8,
    pub arg_x: i32,
    pub shift_x: u8,
    pub arg_add: i64,
    pub pad_value: u8,
}
impl Quantization {
    /// Map signed INT8 TFLite convolution operands to the KPU's unsigned bytes.
    ///
    /// Store each INT8 operand as `q + 128`. The correction terms then make the
    /// KPU accumulator equal `sum((input - input_zero) * (weight - weight_zero))`.
    /// For 3x3 same padding, the pad byte represents real zero.
    pub fn from_tflite_i8(input_zero: i8, weight_zero: i8, kernel: Kernel) -> Self {
        let x_zero = i32::from(input_zero) + 128;
        let w_zero = i32::from(weight_zero) + 128;
        let area = if kernel == Kernel::Pointwise { 1 } else { 9 };
        Self {
            arg_w: -x_zero,
            shift_w: 0,
            arg_x: -w_zero,
            shift_x: 0,
            arg_add: i64::from(x_zero) * i64::from(w_zero) * area,
            pad_value: x_zero as u8,
        }
    }

    fn valid(self) -> bool {
        self.shift_w <= 15
            && self.shift_x <= 15
            && (-(1 << 23)..(1 << 23)).contains(&self.arg_w)
            && (-(1 << 23)..(1 << 23)).contains(&self.arg_x)
            && (-(1i64 << 39)..(1i64 << 39)).contains(&self.arg_add)
    }
}
#[derive(Clone, Copy, Debug)]
pub struct BatchNorm {
    pub multiplier: i32,
    pub add: i32,
    pub shift: u8,
}
impl BatchNorm {
    pub const fn identity() -> Self {
        Self {
            multiplier: 1,
            add: 0,
            shift: 0,
        }
    }
    pub(crate) fn word(self) -> Result<u64, Error> {
        if !(-(1 << 23)..(1 << 23)).contains(&self.multiplier) || self.shift > 15 {
            return Err(Error::InvalidQuantization);
        }
        Ok((self.multiplier as u64 & 0xff_ffff)
            | ((self.add as u32 as u64) << 24)
            | ((self.shift as u64) << 56))
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Segment {
    pub start: i64,
    pub multiplier: u16,
    pub shift: u8,
    pub bias: u8,
}
#[derive(Clone, Copy, Debug)]
pub struct Activation {
    segments: [Segment; 16],
}
impl Activation {
    pub fn new(segments: [Segment; 16]) -> Result<Self, Error> {
        if segments[0].start != SIGN36_MIN {
            return Err(Error::InvalidActivation);
        }
        for (i, s) in segments.iter().enumerate() {
            if !(SIGN36_MIN..=SIGN36_MAX).contains(&s.start)
                || s.shift > 63
                || (i > 0 && s.start <= segments[i - 1].start)
            {
                return Err(Error::InvalidActivation);
            }
        }
        Ok(Self { segments })
    }
    /// Clamp negative values to zero and positive values to 255.
    pub fn relu() -> Self {
        let mut segments = [Segment {
            start: 0,
            multiplier: 0,
            shift: 0,
            bias: 0,
        }; 16];
        segments[0].start = SIGN36_MIN;
        for (i, s) in segments.iter_mut().enumerate().skip(1) {
            s.start = i as i64 - 15;
        }
        segments[15].multiplier = 1;
        Self { segments }
    }
    /// Apply the final power-of-two requantization stage to an INT8 output.
    ///
    /// `zero` is the signed TFLite output zero point. `minimum` and `maximum`
    /// are already shifted to the KPU's unsigned byte domain. The preceding
    /// batchnorm must produce values scaled by `2^post_shift`.
    pub fn requantize_i8(
        zero: i8,
        minimum: u8,
        maximum: u8,
        post_shift: u8,
    ) -> Result<Self, Error> {
        if minimum > maximum || post_shift > 24 {
            return Err(Error::InvalidActivation);
        }
        let zero = i64::from(zero) + 128;
        let low = (i64::from(minimum) - zero) << post_shift;
        let high = ((i64::from(maximum) - zero) << post_shift).max(low + 1);
        let mut segments = [Segment {
            start: SIGN36_MIN,
            multiplier: 0,
            shift: 0,
            bias: minimum,
        }; 16];
        segments[1] = Segment {
            start: low,
            multiplier: 1,
            shift: post_shift,
            bias: minimum,
        };
        segments[2] = Segment {
            start: high,
            multiplier: 0,
            shift: 0,
            bias: maximum,
        };
        for (i, segment) in segments.iter_mut().enumerate().skip(3) {
            segment.start = SIGN36_MAX - 15 + i as i64;
            segment.bias = maximum;
        }
        Self::new(segments)
    }
    fn words(self) -> [u64; 32] {
        let mut words = [0u64; 32];
        for (i, s) in self.segments.iter().enumerate() {
            words[i] = u64::from(s.shift)
                | (u64::from(s.multiplier) << 8)
                | ((s.start as u64 & 0xf_ffff_ffff) << 24);
            words[16 + i / 8] |= u64::from(s.bias) << ((i % 8) * 8);
        }
        words
    }
}

/// Same-padding convolution followed by optional non-overlapping pooling.
/// Widths above 64 must be multiples of eight for both input and output;
/// a 65-wide hardware convolution stalled during validation. Smaller odd widths
/// are supported. Weights are unsigned bytes in output-channel/input-channel/kernel-y/kernel-x
/// order, or channel/kernel-y/kernel-x for depthwise. Up to 64 KiB weights, fetched in hardware loads of at most 30 KiB.
#[derive(Clone, Copy, Debug)]
pub struct Conv2d {
    input: Tensor,
    output: Tensor,
    kernel: Kernel,
    pool: Pool,
}
impl Conv2d {
    pub fn new(
        input: Tensor,
        output_offset: usize,
        output_channels: usize,
        kernel: Kernel,
        pool: Pool,
    ) -> Result<Self, Error> {
        let factor = pool.factor();
        // The K210 ignores the pooling field in depthwise mode. Describing a
        // smaller output then aliases the hardware's full-resolution write.
        if kernel == Kernel::Depthwise3x3 && pool != Pool::None {
            return Err(Error::InvalidShape);
        }
        if input.width < 4
            || (input.width > 64 && input.width % 8 != 0)
            || input.height < 4
            || input.width % factor != 0
            || input.height % factor != 0
        {
            return Err(Error::InvalidShape);
        }
        if kernel == Kernel::Depthwise3x3 && output_channels != input.channels {
            return Err(Error::InvalidShape);
        }
        let output = Tensor::new(
            output_offset,
            input.width / factor,
            input.height / factor,
            output_channels,
        )?;
        if output.width * output.height > 65536 || (output.width > 64 && output.width % 8 != 0) {
            return Err(Error::InvalidShape);
        }
        if input.offset < output.offset + output.storage_bytes()
            && output.offset < input.offset + input.storage_bytes()
        {
            return Err(Error::Overlap);
        }
        let conv = Self {
            input,
            output,
            kernel,
            pool,
        };
        if conv.weights_len() > MAX_WEIGHTS {
            return Err(Error::WeightCapacity);
        }
        Ok(conv)
    }
    pub fn input(self) -> Tensor {
        self.input
    }
    pub fn output(self) -> Tensor {
        self.output
    }
    pub fn weights_len(self) -> usize {
        let kernel = if self.kernel == Kernel::Pointwise {
            1
        } else {
            9
        };
        self.output.channels
            * kernel
            * if self.kernel == Kernel::Depthwise3x3 {
                1
            } else {
                self.input.channels
            }
    }
    pub(crate) fn registers(
        self,
        weights: u32,
        bn: u32,
        activation: u32,
        q: Quantization,
    ) -> [u64; 12] {
        let i = self.input;
        let o = self.output;
        let (ig, ir, _) = i.layout();
        let (og, or, _) = o.layout();
        let channel_bytes = self.weights_len() / o.channels;
        let load_channels = if self.kernel == Kernel::Depthwise3x3 {
            o.channels
        } else {
            o.channels.min(WEIGHT_LOAD_BYTES / channel_bytes)
        };
        let load_bytes = channel_bytes * load_channels;
        let load_times = o.channels.div_ceil(load_channels);
        [
            1 | if self.kernel == Kernel::Depthwise3x3 {
                8
            } else {
                0
            },
            (i.offset / 64) as u64 | (((o.offset / 64) as u64) << 32),
            (i.channels - 1) as u64
                | (((o.channels - 1) as u64) << 32)
                | (((load_channels - 1) as u64) << 48),
            (i.width - 1) as u64
                | (((i.height - 1) as u64) << 10)
                | (((o.width - 1) as u64) << 32)
                | (((o.height - 1) as u64) << 42),
            if self.kernel == Kernel::Pointwise {
                0
            } else {
                1
            } | (self.pool.bits() << 4)
                | (1 << 10)
                | (15 << 16)
                | ((q.pad_value as u64) << 24)
                | ((bn as u64) << 32),
            1 | (((load_times - 1) as u64) << 1)
                | ((load_bytes as u64) << 15)
                | ((weights as u64) << 32),
            0,
            (ir * i.height) as u64
                | ((ir as u64) << 16)
                | ((ig as u64) << 28)
                | (1 << 31)
                | ((activation as u64) << 32),
            (or * o.height) as u64 | ((or as u64) << 16) | ((og as u64) << 20),
            q.shift_w as u64
                | ((q.shift_x as u64) << 4)
                | ((q.arg_w as u64 & 0xff_ffff) << 8)
                | ((q.arg_x as u64 & 0xff_ffff) << 32),
            q.arg_add as u64 & 0xff_ffff_ffff,
            (((o.width * o.height - 1) as u64) << 16) | (((o.elements() - 1) as u64) << 32),
        ]
    }
}

/// Exclusively owns KPU/AI SRAM and parameter workspace on one hart.
/// PLL1 must already be active; existing PLL settings are preserved.
/// A Blocking-mode timeout permanently poisons the driver. In Async mode a
/// cancelled layer is collected with finish_pending before parameter/AI access.
/// Workspace is never returned, so a stalled fetch cannot outlive its memory.
pub struct Kpu<'c, M: crate::mode::Mode = crate::mode::Blocking> {
    _mode: core::marker::PhantomData<M>,
    regs: pac::KPU,
    workspace: &'static mut Workspace,
    clocks: &'c Clocks,
    frequency: Hertz,
    timeout_us: u32,
    faulted: bool,
}
impl<'c> Kpu<'c> {
    pub fn new(
        regs: pac::KPU,
        workspace: &'static mut Workspace,
        clocks: &'c Clocks,
        delay: &mut impl DelayNs,
    ) -> Result<Self, Error> {
        let address = workspace as *mut _ as usize;
        if address % 256 != 0
            || address < 0x4000_0000
            || address
                .checked_add(core::mem::size_of::<Workspace>())
                .map_or(true, |end| end > 0x4060_0000)
        {
            return Err(Error::WorkspaceNotUncached);
        }
        let frequency = clocks.enable_kpu(delay).map_err(Error::Clock)?;
        // SAFETY: exclusive KPU, reset above; polling only, all interrupts masked.
        unsafe {
            regs.interrupt_mask.write(|w| w.bits(7));
            regs.interrupt_clear.write(|w| w.bits(7));
            regs.fifo_ctrl.write(|w| w.bits(0x1f));
            regs.fifo_threshold.write(|w| w.bits(0x1a));
            regs.eight_bit_mode.write(|w| w.bits(1));
        }
        Ok(Self {
            _mode: core::marker::PhantomData,
            regs,
            workspace,
            clocks,
            frequency,
            timeout_us: 1_000_000,
            faulted: false,
        })
    }
}
impl<M: crate::mode::Mode> Kpu<'_, M> {
    pub fn frequency(&self) -> Hertz {
        self.frequency
    }
    fn ready(&self) -> Result<(), Error> {
        if self.faulted {
            Err(Error::Faulted)
        } else {
            Ok(())
        }
    }
    /// Upload contiguous planar CHW bytes, clearing all row/channel padding.
    pub fn upload(&mut self, tensor: Tensor, data: &[u8]) -> Result<(), Error> {
        self.ready()?;
        if data.len() != tensor.elements() {
            return Err(Error::Length);
        }
        // Widths divisible by 64 have no row or channel-group padding: CHW
        // is already the physical AI layout. Write full bus words instead of
        // clearing SRAM and doing per-byte layout division/addressing.
        if tensor.width % 64 == 0 {
            // SAFETY: validated owned AI SRAM, 64-byte aligned and exact length.
            unsafe {
                upload_contiguous((AI_BASE + tensor.offset) as *mut u64, data);
            }
            crate::dma::fence();
            return Ok(());
        }
        // SAFETY: tensor validated wholly within owned AI SRAM; no layer
        // running. Every row begins at an eight-byte-aligned physical offset.
        unsafe {
            for n in (0..tensor.storage_bytes()).step_by(8) {
                core::ptr::write_volatile((AI_BASE + tensor.offset + n) as *mut u64, 0);
            }
            for c in 0..tensor.channels {
                for y in 0..tensor.height {
                    let row = &data[(c * tensor.height + y) * tensor.width
                        ..(c * tensor.height + y + 1) * tensor.width];
                    let physical = AI_BASE + tensor.physical_offset(c, y, 0);
                    for (word_index, chunk) in row.chunks(8).enumerate() {
                        let mut bytes = [0u8; 8];
                        bytes[..chunk.len()].copy_from_slice(chunk);
                        core::ptr::write_volatile(
                            (physical + word_index * 8) as *mut u64,
                            u64::from_le_bytes(bytes),
                        );
                    }
                }
            }
        }
        crate::dma::fence();
        Ok(())
    }
    /// Upload one scalar per channel into a zero-padded 4x4 tensor, matching
    /// the legacy kmodel K210_ADD_PADDING operator.
    pub fn upload_vector(&mut self, offset: usize, values: &[u8]) -> Result<Tensor, Error> {
        self.ready()?;
        let t = Tensor::new(offset, 4, 4, values.len())?;
        // SAFETY: validated owned AI SRAM, no calculation running.
        unsafe {
            for n in (0..t.storage_bytes()).step_by(8) {
                core::ptr::write_volatile((AI_BASE + t.offset + n) as *mut u64, 0);
            }
            for (c, &value) in values.iter().enumerate() {
                core::ptr::write_volatile((AI_BASE + t.physical_offset(c, 0, 0)) as *mut u8, value);
            }
        }
        crate::dma::fence();
        Ok(t)
    }
    pub fn download(&mut self, tensor: Tensor, data: &mut [u8]) -> Result<(), Error> {
        self.ready()?;
        if data.len() != tensor.elements() {
            return Err(Error::Length);
        }
        crate::dma::fence();
        for c in 0..tensor.channels {
            for y in 0..tensor.height {
                let row = &mut data[(c * tensor.height + y) * tensor.width
                    ..(c * tensor.height + y + 1) * tensor.width];
                let physical = AI_BASE + tensor.physical_offset(c, y, 0);
                for (word_index, chunk) in row.chunks_mut(8).enumerate() {
                    // SAFETY: the owned AI SRAM row is eight-byte aligned;
                    // completion was observed before reading its words.
                    let word = unsafe {
                        core::ptr::read_volatile((physical + word_index * 8) as *const u64)
                    };
                    chunk.copy_from_slice(&word.to_le_bytes()[..chunk.len()]);
                }
            }
        }
        Ok(())
    }
    /// Read even rows and columns of a full-resolution KPU tensor into CHW.
    /// Use after depthwise convolution when a TFLite stride-two layer is
    /// lowered to a KPU stride-one convolution. Depthwise KPU pooling is inert.
    pub fn download_sample_top_left2(
        &mut self,
        tensor: Tensor,
        data: &mut [u8],
    ) -> Result<(), Error> {
        self.ready()?;
        if tensor.width % 2 != 0 || tensor.height % 2 != 0 || data.len() != tensor.elements() / 4 {
            return Err(Error::Length);
        }
        crate::dma::fence();
        let output_width = tensor.width / 2;
        let output_height = tensor.height / 2;
        for c in 0..tensor.channels {
            for y in 0..output_height {
                let start = (c * output_height + y) * output_width;
                let row = &mut data[start..start + output_width];
                for (group, chunk) in row.chunks_mut(4).enumerate() {
                    let physical = AI_BASE + tensor.physical_offset(c, y * 2, group * 8);
                    // SAFETY: this is an aligned read from owned AI SRAM after
                    // KPU completion; even the last short chunk fits a row.
                    let word = unsafe { core::ptr::read_volatile(physical as *const u64) };
                    let bytes = word.to_le_bytes();
                    for (offset, value) in chunk.iter_mut().enumerate() {
                        *value = bytes[offset * 2];
                    }
                }
            }
        }
        Ok(())
    }
    /// Execute one layer to AI SRAM. Parameters may originate in ordinary cached
    /// RAM; they are copied and relocated into uncached workspace before launch.
    fn prepare_convolution(
        &mut self,
        conv: Conv2d,
        weights: &[u8],
        bn: &[BatchNorm],
        activation: &Activation,
        q: Quantization,
    ) -> Result<[u64; 12], Error> {
        self.ready()?;
        if weights.len() != conv.weights_len() || bn.len() != conv.output.channels {
            return Err(Error::Length);
        }
        if !q.valid() {
            return Err(Error::InvalidQuantization);
        }
        // Validate every entry before touching the accelerator or its buffers.
        for entry in bn {
            entry.word()?;
        }
        // Copy parameter bus words, clearing only the hardware burst tail.
        // The whole permanent workspace need not be zeroed on each layer.
        let full = weights.len() / 8 * 8;
        // SAFETY: workspace is 256-byte aligned and has MAX_WEIGHTS capacity;
        // every full word is initialized before the accelerator is launched.
        unsafe {
            upload_contiguous(self.workspace.weights.as_mut_ptr().cast(), &weights[..full]);
        }
        for (dest, &src) in self.workspace.weights[full..]
            .iter_mut()
            .zip(&weights[full..])
        {
            dest.write(src);
        }
        for byte in &mut self.workspace.weights[weights.len()..weights.len().next_multiple_of(128)]
        {
            byte.write(0);
        }
        for word in self
            .workspace
            .batchnorm
            .iter_mut()
            .take(bn.len().next_multiple_of(16))
        {
            word.write(0);
        }
        for (dest, &src) in self.workspace.batchnorm.iter_mut().zip(bn) {
            dest.write(src.word()?);
        }
        for (dest, src) in self.workspace.activation.iter_mut().zip(activation.words()) {
            dest.write(src);
        }
        let words = conv.registers(
            self.workspace.weights.as_ptr() as usize as u32,
            self.workspace.batchnorm.as_ptr() as usize as u32,
            self.workspace.activation.as_ptr() as usize as u32,
            q,
        );
        Ok(words)
    }
}
impl Kpu<'_> {
    /// Upload a planar CHW tensor through the shared DMA engine.
    /// `staging` holds the tensor's padded physical AI SRAM layout in uncached
    /// main SRAM; the method returns only after DMA stops using it.
    pub fn upload_dma(
        &mut self,
        tensor: Tensor,
        data: &[u8],
        dma: &mut crate::dma::Dma<'_, '_>,
        staging: &mut [u64],
    ) -> Result<(), Error> {
        self.ready()?;
        if data.len() != tensor.elements() || staging.len() < tensor.storage_bytes() / 8 {
            return Err(Error::Length);
        }
        let words = tensor.storage_bytes() / 8;
        let stage = &mut staging[..words];
        stage.fill(0);
        // SAFETY: u64 staging is fully initialized; byte views cover exactly
        // its storage and preserve the exclusive mutable borrow.
        let bytes = unsafe {
            core::slice::from_raw_parts_mut(stage.as_mut_ptr().cast::<u8>(), tensor.storage_bytes())
        };
        for c in 0..tensor.channels {
            for y in 0..tensor.height {
                let src = (c * tensor.height + y) * tensor.width;
                let dst = tensor.physical_offset(c, y, 0) - tensor.offset;
                bytes[dst..dst + tensor.width].copy_from_slice(&data[src..src + tensor.width]);
            }
        }
        // SAFETY: Tensor::new validated the complete AI SRAM footprint and
        // this blocking KPU owner has no pending layer. DMA retains both
        // borrows until completion or controller reset.
        let destination = unsafe {
            core::slice::from_raw_parts_mut((AI_BASE + tensor.offset) as *mut u64, words)
        };
        dma.copy(stage, destination).map_err(Error::Dma)
    }

    /// Download AI SRAM through DMA into uncached staging, then unpack CHW.
    pub fn download_dma(
        &mut self,
        tensor: Tensor,
        data: &mut [u8],
        dma: &mut crate::dma::Dma<'_, '_>,
        staging: &mut [u64],
    ) -> Result<(), Error> {
        self.ready()?;
        if data.len() != tensor.elements() || staging.len() < tensor.storage_bytes() / 8 {
            return Err(Error::Length);
        }
        let words = tensor.storage_bytes() / 8;
        let stage = &mut staging[..words];
        // SAFETY: validated AI SRAM footprint; a blocking convolution has
        // finished before this method can be called on the KPU owner.
        let source =
            unsafe { core::slice::from_raw_parts((AI_BASE + tensor.offset) as *const u64, words) };
        dma.copy(source, stage).map_err(Error::Dma)?;
        // SAFETY: completed DMA initialized every byte of the staging slice.
        let bytes = unsafe {
            core::slice::from_raw_parts(stage.as_ptr().cast::<u8>(), tensor.storage_bytes())
        };
        for c in 0..tensor.channels {
            for y in 0..tensor.height {
                let src = tensor.physical_offset(c, y, 0) - tensor.offset;
                let dst = (c * tensor.height + y) * tensor.width;
                data[dst..dst + tensor.width].copy_from_slice(&bytes[src..src + tensor.width]);
            }
        }
        Ok(())
    }

    pub fn set_timeout_us(&mut self, us: u32) -> Result<(), Error> {
        if us == 0 {
            return Err(Error::InvalidTimeout);
        }
        self.timeout_us = us;
        Ok(())
    }
    /// Execute one layer to AI SRAM. Parameters may originate in ordinary cached
    /// RAM; they are copied and relocated into uncached workspace before launch.
    pub fn convolve(
        &mut self,
        conv: Conv2d,
        weights: &[u8],
        bn: &[BatchNorm],
        activation: &Activation,
        q: Quantization,
    ) -> Result<(), Error> {
        let words = self.prepare_convolution(conv, weights, bn, activation, q)?;
        self.execute(&words)
    }
    /// Execute an expert-provided 12-word descriptor in 8-bit/SRAM-output mode.
    /// Calculation interrupt is enabled in the command; external IRQs stay masked.
    ///
    /// # Safety
    /// Every hardware parameter pointer/read range must address initialized,
    /// uncached, correctly aligned storage which remains valid even after a
    /// timeout. SRAM source/destination footprints must fit owned AI SRAM.
    /// Caller must obey all K210 layer constraints; no other hart/peripheral may
    /// access the referenced storage while execution or a timed-out fetch persists.
    pub unsafe fn run_layer_unchecked(&mut self, words: &[u64; 12]) -> Result<(), Error> {
        self.ready()?;
        let mut layer = *words;
        layer[0] |= 1;
        layer[11] &= !1;
        self.execute(&layer)
    }
    fn execute(&mut self, words: &[u64; 12]) -> Result<(), Error> {
        crate::dma::fence();
        // SAFETY: safe descriptors point only into permanently owned parameters
        // and AI SRAM, or caller has met run_layer_unchecked's safety contract.
        unsafe {
            self.regs.interrupt_clear.write(|w| w.bits(7));
            for &word in words {
                self.regs.layer_argument_fifo.write(|w| w.bits(word));
            }
        }
        let start = cycle_count();
        let timeout =
            (u64::from(self.clocks.cpu().0) * u64::from(self.timeout_us)).div_ceil(1_000_000);
        while self.regs.interrupt_raw.read().bits() & 1 == 0 {
            if cycle_count().wrapping_sub(start) >= timeout {
                self.faulted = true;
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
        unsafe {
            self.regs.interrupt_clear.write(|w| w.bits(7));
        }
        crate::dma::fence();
        Ok(())
    }
}
impl<M: crate::mode::Mode> Drop for Kpu<'_, M> {
    fn drop(&mut self) {
        #[cfg(feature = "async")]
        if M::ASYNC {
            async_io::shutdown();
        }
        // SAFETY: mask external interrupts; permanent workspace/AI SRAM are not
        // exposed as references or released, even if hardware has stalled.
        unsafe {
            self.regs.interrupt_mask.write(|w| w.bits(7));
        }
    }
}

// SAFETY: destination is aligned, writable AI SRAM for data.len() bytes;
// data length is a multiple of eight. Source bytes may have any alignment.
unsafe fn upload_contiguous(destination: *mut u64, data: &[u8]) {
    for (i, chunk) in data.chunks_exact(8).enumerate() {
        let value = if chunk.as_ptr() as usize % 8 == 0 {
            // SAFETY: checked alignment and a complete initialized source word.
            // One SRAM bus read matters for native uncached DVP input.
            unsafe { core::ptr::read_volatile(chunk.as_ptr().cast::<u64>()) }
        } else {
            u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ])
        };
        unsafe {
            core::ptr::write_volatile(destination.add(i), value);
        }
    }
}

#[cfg(feature = "async")]
#[path = "kpu/async_io.rs"]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{interrupt_count, InterruptHandler};
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn contiguous_upload_preserves_unaligned_source_bytes_and_bounds() {
        let mut source = [0u8; 64 * 4 * 3 + 1];
        for (i, byte) in source.iter_mut().enumerate() {
            *byte = (i * 13) as u8;
        }
        let mut destination = [u64::MAX; 64 * 4 * 3 / 8 + 2];
        // SAFETY: aligned backing array with guard words, length multiple of 8.
        unsafe {
            upload_contiguous(destination.as_mut_ptr().add(1), &source[1..]);
        }
        assert_eq!(destination[0], u64::MAX);
        assert_eq!(*destination.last().unwrap(), u64::MAX);
        for (i, word) in destination[1..destination.len() - 1].iter().enumerate() {
            assert_eq!(&word.to_le_bytes(), &source[1 + i * 8..1 + (i + 1) * 8]);
        }
        let tensor = Tensor::new(0, 64, 4, 3).unwrap();
        for c in 0..3 {
            for y in 0..4 {
                for x in 0..64 {
                    assert_eq!(tensor.physical_offset(c, y, x), (c * 4 + y) * 64 + x);
                }
            }
        }
        assert_eq!(tensor.storage_bytes(), source.len() - 1);
    }
    #[test]
    fn tensor_layout_grouping_padding_and_bounds() {
        for (width, groups, row, pad) in [
            (16, 4, 1, 16),
            (17, 2, 1, 32),
            (32, 2, 1, 32),
            (33, 1, 1, 64),
            (65, 1, 2, 64),
        ] {
            let t = Tensor::new(0, width, 4, 5).unwrap();
            assert_eq!(t.layout(), (groups, row, pad));
            assert_eq!(
                t.physical_offset(1, 0, 0),
                if groups > 1 { pad } else { row * 4 * 64 }
            );
            assert!(t.physical_offset(4, 3, width - 1) < t.storage_bytes());
        }
        assert_eq!(Tensor::new(1, 8, 8, 1), Err(Error::InvalidAddress));
        assert_eq!(
            Tensor::new(AI_SRAM_BYTES - 64, 8, 8, 1),
            Err(Error::InvalidAddress)
        );
        assert_eq!(
            Tensor::new(usize::MAX - 63, 8, 8, 1),
            Err(Error::InvalidAddress)
        );
        assert_eq!(Tensor::new(0, 0, 8, 1), Err(Error::InvalidShape));
    }
    #[test]
    fn layer_fields_and_parameter_relocation_match_hardware() {
        let c = Conv2d::new(
            Tensor::new(0, 8, 8, 2).unwrap(),
            0x10000,
            3,
            Kernel::Spatial3x3,
            Pool::Max2,
        )
        .unwrap();
        let w = c.registers(0x40001000, 0x40002000, 0x40003000, Quantization::default());
        assert_eq!(c.weights_len(), 54);
        assert_eq!(w[1], 0x400_0000_0000);
        assert_eq!(w[2], 1 | (2 << 32) | (2 << 48));
        assert_eq!(w[4] >> 32, 0x40002000);
        assert_eq!(w[5] >> 32, 0x40001000);
        assert_eq!(w[7] >> 32, 0x40003000);
        assert_eq!(w[4] & 0xf, 1);
        assert_eq!((w[4] >> 4) & 15, 1);
        assert_eq!(w[11] & 1, 0);
    }
    #[test]
    fn multi_load_descriptor_matches_nncase_face_model() {
        for (input_channels, bytes, channels_per_load, loads) in
            [(128, 32768, 240, 2), (256, 65536, 120, 3)]
        {
            let conv = Conv2d::new(
                Tensor::new(0, 20, 15, input_channels).unwrap(),
                0x40000,
                256,
                Kernel::Pointwise,
                Pool::None,
            )
            .unwrap();
            assert_eq!(conv.weights_len(), bytes);
            let words = conv.registers(0x40001000, 0x40012000, 0x40014000, Quantization::default());
            assert_eq!((words[2] >> 48) & 1023, channels_per_load - 1);
            assert_eq!((words[5] >> 1) & 63, loads - 1);
            assert_eq!((words[5] >> 15) & 0x1ffff, 30720);
            assert_eq!(words[5] >> 32, 0x40001000);
        }
        assert_eq!(core::mem::size_of::<Workspace>(), 73984);
    }
    #[test]
    fn wide_convolution_alignment_is_rejected_before_execution() {
        let odd = Tensor::new(0, 65, 4, 2).unwrap();
        assert_eq!(
            Conv2d::new(odd, 0x10000, 2, Kernel::Pointwise, Pool::None).unwrap_err(),
            Error::InvalidShape
        );
        let aligned = Tensor::new(0, 72, 4, 2).unwrap();
        assert!(Conv2d::new(aligned, 0x10000, 2, Kernel::Pointwise, Pool::None).is_ok());
        let bad_output = Tensor::new(0, 136, 4, 2).unwrap();
        assert!(Conv2d::new(bad_output, 0x10000, 2, Kernel::Pointwise, Pool::Max2).is_err());
        let depthwise_input = Tensor::new(0, 64, 64, 32).unwrap();
        assert_eq!(
            Conv2d::new(
                depthwise_input,
                0x40000,
                32,
                Kernel::Depthwise3x3,
                Pool::SampleTopLeft2,
            )
            .unwrap_err(),
            Error::InvalidShape
        );
    }
    #[test]
    fn signed_quantization_activation_and_rejections() {
        assert_eq!(
            BatchNorm {
                multiplier: -1,
                add: -2,
                shift: 15
            }
            .word()
            .unwrap(),
            0x0fff_ffff_feff_ffff
        );
        assert!(BatchNorm {
            multiplier: 1 << 23,
            add: 0,
            shift: 0
        }
        .word()
        .is_err());
        let a = Activation::relu();
        assert!(Activation::new(a.segments).is_ok());
        assert_eq!((a.words()[15] >> 8) & 0xffff, 1);
        let mut invalid = a.segments;
        invalid[1].start = SIGN36_MIN;
        assert!(Activation::new(invalid).is_err());
        assert!(Conv2d::new(
            Tensor::new(0, 8, 8, 1).unwrap(),
            0,
            1,
            Kernel::Pointwise,
            Pool::None
        )
        .is_err());
        assert!(Conv2d::new(
            Tensor::new(0, 8, 8, 128).unwrap(),
            0x10000,
            128,
            Kernel::Spatial3x3,
            Pool::None
        )
        .is_err());
    }

    #[test]
    fn tflite_int8_mapping_preserves_signed_accumulator() {
        for kernel in [Kernel::Pointwise, Kernel::Spatial3x3, Kernel::Depthwise3x3] {
            let q = Quantization::from_tflite_i8(-37, 9, kernel);
            let area = if kernel == Kernel::Pointwise { 1 } else { 9 };
            assert_eq!(q.pad_value, 91);
            for input in [-128i8, -37, 0, 127] {
                for weight in [-128i8, 9, 0, 127] {
                    let x = i32::from(input) + 128;
                    let w = i32::from(weight) + 128;
                    let actual = area * (x * w + q.arg_x * x + q.arg_w * w) + q.arg_add as i32;
                    let expected = area * (i32::from(input) + 37) * (i32::from(weight) - 9);
                    assert_eq!(actual, expected);
                }
            }
        }
    }
}
