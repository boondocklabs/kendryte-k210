//! Bounds-checked, allocation-free kmodel v3 runtime for the K210.
//!
//! Supports 8-bit, bounded multi-weight-load KPU layers plus quantize/dequantize,
//! float fully connected, TensorFlow flatten, softmax, K210 padding and upload.
//! Unsupported versions/operators are rejected at load, before hardware access.
use crate::kpu::{
    self, Activation, BatchNorm, Conv2d, Kernel, Kpu, Pool, Quantization, Segment, Tensor,
};
use core::ops::Range;
const CONV: u32 = 10240;
const ADD_PADDING: u32 = 10241;
const REMOVE_PADDING: u32 = 10242;
const UPLOAD: u32 = 10243;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Truncated,
    ModelNotUncached,
    Version(u32),
    Flags,
    Architecture,
    Limits,
    UnsupportedOperator(u32),
    InvalidLayer,
    Register(u8),
    MemoryRange,
    Overlap,
    Parameters,
    Workspace,
    InputLength,
    OutputIndex,
    Numerical,
    Kpu(kpu::Error),
}
impl From<kpu::Error> for Error {
    fn from(e: kpu::Error) -> Self {
        Self::Kpu(e)
    }
}
fn bytes(b: &[u8], offset: usize, len: usize) -> Result<&[u8], Error> {
    b.get(offset..offset.checked_add(len).ok_or(Error::Truncated)?)
        .ok_or(Error::Truncated)
}
fn u32_at(b: &[u8], offset: usize) -> Result<u32, Error> {
    let x = bytes(b, offset, 4)?;
    Ok(u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}
fn arg(b: &[u8], index: usize) -> Result<usize, Error> {
    Ok(u32_at(b, index.checked_mul(4).ok_or(Error::Limits)?)? as usize)
}
fn float(b: &[u8], offset: usize) -> Result<f32, Error> {
    Ok(f32::from_bits(u32_at(b, offset)?))
}
fn word(b: &[u8], offset: usize) -> Result<u64, Error> {
    let x = bytes(b, offset, 8)?;
    Ok(u64::from_le_bytes([
        x[0], x[1], x[2], x[3], x[4], x[5], x[6], x[7],
    ]))
}
fn mul(a: usize, b: usize) -> Result<usize, Error> {
    a.checked_mul(b).ok_or(Error::Limits)
}
fn signed(v: u64, bits: u32) -> i64 {
    ((v << (64 - bits)) as i64) >> (64 - bits)
}
fn memory(address: usize, len: usize, total: usize) -> Result<Range<usize>, Error> {
    let end = address.checked_add(len).ok_or(Error::MemoryRange)?;
    if end > total {
        return Err(Error::MemoryRange);
    }
    Ok(address..end)
}
fn disjoint(a: Range<usize>, b: Range<usize>) -> Result<(), Error> {
    if a.start < b.end && b.start < a.end {
        Err(Error::Overlap)
    } else {
        Ok(())
    }
}
fn finite(v: f32) -> Result<(), Error> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(Error::Numerical)
    }
}

/// Immutable validated model view. Model bytes need no special alignment or
/// uncached placement: hardware parameters are relocated into Kpu's workspace.
#[derive(Clone, Copy, Debug)]
pub struct Model<'m> {
    data: &'m [u8],
    layers: usize,
    outputs: usize,
    memory: usize,
    headers: usize,
    bodies: usize,
    input: Tensor,
    direct_parameters: bool,
}
struct Layer<'m> {
    kind: u32,
    body: &'m [u8],
}
impl<'m> Model<'m> {
    pub fn load(data: &'m [u8]) -> Result<Self, Error> {
        let version = u32_at(data, 0)?;
        if version != 3 {
            return Err(Error::Version(version));
        }
        if arg(data, 1)? != 1 {
            return Err(Error::Flags);
        }
        if arg(data, 2)? != 0 {
            return Err(Error::Architecture);
        }
        let layers = arg(data, 3)?;
        let outputs = arg(data, 6)?;
        let main = arg(data, 5)?;
        if layers == 0
            || layers > 256
            || outputs == 0
            || outputs > 32
            || main == 0
            || main > 4 * 1024 * 1024
            || data.len() > 16 * 1024 * 1024
            || arg(data, 4)? > 32768
        {
            return Err(Error::Limits);
        }
        let headers = 28 + outputs * 8;
        let bodies = headers + layers * 8;
        bytes(data, 0, bodies)?;
        for n in 0..outputs {
            memory(arg(&data[28..], n * 2)?, arg(&data[28..], n * 2 + 1)?, main)?;
        }
        if u32_at(data, headers)? != CONV {
            return Err(Error::InvalidLayer);
        }
        let first_size = u32_at(data, headers + 4)? as usize;
        let first = bytes(data, bodies, first_size)?;
        let input = decode_conv(data, first)?.conv.input();
        let model = Self {
            data,
            layers,
            outputs,
            memory: main,
            headers,
            bodies,
            input,
            direct_parameters: false,
        };
        let mut position = bodies;
        for n in 0..layers {
            let kind = u32_at(data, headers + n * 8)?;
            let size = u32_at(data, headers + n * 8 + 4)? as usize;
            let body = bytes(data, position, size)?;
            if arg(body, 0)? > 1 {
                return Err(Error::Flags);
            }
            model.validate_layer(Layer { kind, body })?;
            position = position.checked_add(size).ok_or(Error::Truncated)?;
        }
        Ok(model)
    }
    /// Load a permanently immutable model in reserved uncached SRAM, allowing
    /// hardware to read its parameters directly rather than copying each layer.
    /// The entire slice must be 256-byte aligned and include initialized burst
    /// tails (weights/BN to 128 bytes, activation to 256 bytes). Static lifetime
    /// keeps stalled parameter fetches valid even after a KPU timeout.
    pub fn load_static_uncached(data: &'static [u8]) -> Result<Model<'static>, Error> {
        let address = data.as_ptr() as usize;
        if address % 256 != 0
            || address < 0x4000_0000
            || address
                .checked_add(data.len())
                .map_or(true, |end| end > 0x4060_0000)
        {
            return Err(Error::ModelNotUncached);
        }
        let mut model = Model::load(data)?;
        let mut position = model.bodies;
        for i in 0..model.layers {
            let layer = model.layer(i, position)?;
            if layer.kind == CONV {
                let c = decode_conv(data, layer.body)?;
                for (offset, size, alignment) in [
                    (arg(layer.body, 3)?, c.weights.len(), 128),
                    (arg(layer.body, 4)?, c.bn.len(), 128),
                    (arg(layer.body, 5)?, 144, 256),
                ] {
                    if offset % alignment != 0 {
                        return Err(Error::Parameters);
                    }
                    bytes(data, offset, size.next_multiple_of(alignment))?;
                }
            }
            position += layer.body.len();
        }
        model.direct_parameters = true;
        Ok(model)
    }
    pub fn input_tensor(&self) -> Tensor {
        self.input
    }
    pub fn memory_required(&self) -> usize {
        self.memory
    }
    pub fn layer_count(&self) -> usize {
        self.layers
    }
    pub fn output_count(&self) -> usize {
        self.outputs
    }
    fn layer(&self, n: usize, position: usize) -> Result<Layer<'m>, Error> {
        let kind = u32_at(self.data, self.headers + n * 8)?;
        let len = u32_at(self.data, self.headers + n * 8 + 4)? as usize;
        Ok(Layer {
            kind,
            body: bytes(self.data, position, len)?,
        })
    }
    fn validate_layer(&self, layer: Layer<'_>) -> Result<(), Error> {
        let b = layer.body;
        let total = self.memory;
        match layer.kind {
            CONV => {
                let c = decode_conv(self.data, b)?;
                if arg(b, 0)? & 1 != 0 {
                    memory(arg(b, 1)?, c.conv.output().elements(), total)?;
                }
            }
            ADD_PADDING => {
                let channels = arg(b, 3)?;
                memory(arg(b, 1)?, channels, total)?;
                Tensor::new(mul(arg(b, 2)?, 64)?, 4, 4, channels)?;
                bytes(b, 0, 16)?;
            }
            REMOVE_PADDING => {
                let count = arg(b, 3)?;
                let src = memory(arg(b, 1)?, mul(count, 16)?, total)?;
                let dest = memory(arg(b, 2)?, count, total)?;
                disjoint(src, dest)?;
                bytes(b, 0, 16)?;
            }
            UPLOAD => {
                let t = Tensor::new(mul(arg(b, 2)?, 64)?, arg(b, 3)?, arg(b, 4)?, arg(b, 5)?)?;
                memory(arg(b, 1)?, t.elements(), total)?;
            }
            11 | 12 => {
                let count = arg(b, 3)?;
                let scale = float(b, 16)?;
                let bias = float(b, 20)?;
                if !scale.is_finite() || scale <= 0.0 || !bias.is_finite() {
                    return Err(Error::Parameters);
                }
                let (ins, outs) = if layer.kind == 11 { (4, 1) } else { (1, 4) };
                let src = memory(arg(b, 1)?, mul(count, ins)?, total)?;
                let dest = memory(arg(b, 2)?, mul(count, outs)?, total)?;
                disjoint(src, dest)?;
            }
            18 => {
                let inc = arg(b, 3)?;
                let outc = arg(b, 4)?;
                let count = mul(inc, outc)?;
                if inc == 0 || outc == 0 || count > 16 * 1024 * 1024 || arg(b, 5)? > 2 {
                    return Err(Error::Limits);
                }
                let src = memory(arg(b, 1)?, mul(inc, 4)?, total)?;
                let dest = memory(arg(b, 2)?, mul(outc, 4)?, total)?;
                disjoint(src, dest)?;
                let params = count.checked_add(outc).ok_or(Error::Limits)?;
                bytes(b, 24, mul(params, 4)?)?;
                for n in 0..params {
                    finite(float(b, 24 + n * 4)?)?;
                }
            }
            20 => {
                let count = mul(mul(arg(b, 3)?, arg(b, 4)?)?, arg(b, 5)?)?;
                if count == 0 {
                    return Err(Error::InvalidLayer);
                }
                let size = mul(count, 4)?;
                disjoint(
                    memory(arg(b, 1)?, size, total)?,
                    memory(arg(b, 2)?, size, total)?,
                )?;
            }
            15 => {
                let count = arg(b, 3)?;
                if count == 0 {
                    return Err(Error::InvalidLayer);
                }
                let size = mul(count, 4)?;
                disjoint(
                    memory(arg(b, 1)?, size, total)?,
                    memory(arg(b, 2)?, size, total)?,
                )?;
            }
            op => return Err(Error::UnsupportedOperator(op)),
        }
        Ok(())
    }
}
struct Conv<'a> {
    conv: Conv2d,
    weights: &'a [u8],
    bn: &'a [u8],
    activation: Activation,
    q: Quantization,
}
fn decode_bn(w: u64) -> Result<BatchNorm, Error> {
    if w >> 60 != 0 {
        return Err(Error::Parameters);
    }
    let b = BatchNorm {
        multiplier: signed(w & 0xff_ffff, 24) as i32,
        add: (w >> 24) as u32 as i32,
        shift: ((w >> 56) & 15) as u8,
    };
    b.word()?;
    Ok(b)
}
fn decode_conv<'a>(data: &'a [u8], b: &[u8]) -> Result<Conv<'a>, Error> {
    bytes(b, 0, 24)?;
    let offset = arg(b, 2)?;
    let mut r = [0u64; 12];
    for (i, v) in r.iter_mut().enumerate() {
        *v = word(data, offset.checked_add(i * 8).ok_or(Error::Truncated)?)?;
    }
    let input = Tensor::new(
        ((r[1] & 0x7fff) as usize) * 64,
        ((r[3] & 1023) + 1) as usize,
        (((r[3] >> 10) & 511) + 1) as usize,
        ((r[2] & 1023) + 1) as usize,
    )?;
    let kernel = match (r[0] & 8 != 0, r[4] & 7) {
        (false, 0) => Kernel::Pointwise,
        (false, 1) => Kernel::Spatial3x3,
        (true, 1) => Kernel::Depthwise3x3,
        _ => return Err(Error::InvalidLayer),
    };
    let pool = match (r[4] >> 4) & 15 {
        0 => Pool::None,
        1 => Pool::Max2,
        2 => Pool::Average2,
        3 => Pool::Max4,
        4 => Pool::Average4,
        _ => return Err(Error::InvalidLayer),
    };
    let conv = Conv2d::new(
        input,
        (((r[1] >> 32) & 0x7fff) as usize) * 64,
        (((r[2] >> 32) & 1023) + 1) as usize,
        kernel,
        pool,
    )?;
    let q = Quantization {
        shift_w: (r[9] & 15) as u8,
        shift_x: ((r[9] >> 4) & 15) as u8,
        arg_w: signed((r[9] >> 8) & 0xff_ffff, 24) as i32,
        arg_x: signed((r[9] >> 32) & 0xff_ffff, 24) as i32,
        arg_add: signed(r[10] & 0xff_ffff_ffff, 40),
        pad_value: ((r[4] >> 24) & 255) as u8,
    };
    let expected = conv.registers(0, 0, 0, q);
    r[0] |= 1;
    r[4] &= 0xffff_ffff;
    r[5] &= 0xffff_ffff;
    r[7] &= 0xffff_ffff;
    r[11] &= !1;
    for i in 0..12 {
        if r[i] != expected[i] {
            return Err(Error::Register(i as u8));
        }
    }
    let weights = bytes(data, arg(b, 3)?, conv.weights_len())?;
    let bn = bytes(data, arg(b, 4)?, conv.output().channels() * 8)?;
    for i in 0..conv.output().channels() {
        decode_bn(word(bn, i * 8)?)?;
    }
    let act = bytes(data, arg(b, 5)?, 18 * 8)?;
    let mut segments = [Segment {
        start: 0,
        multiplier: 0,
        shift: 0,
        bias: 0,
    }; 16];
    for (i, s) in segments.iter_mut().enumerate() {
        let w = word(act, i * 8)?;
        *s = Segment {
            start: signed(w >> 24, 36),
            multiplier: ((w >> 8) & 65535) as u16,
            shift: (w & 255) as u8,
            bias: act[128 + i],
        };
    }
    let activation = Activation::new(segments)?;
    Ok(Conv {
        conv,
        weights,
        bn,
        activation,
        q,
    })
}

/// A model and caller-owned CPU workspace. No allocator or static model buffer
/// is required. All operators are validated at Model::load; run clears workspace
/// and performs KPU work before exposing output bytes. run uses Blocking KPU;
/// run_async uses calculation IRQs and FIFO DMA for CPU-bound outputs.
pub struct Runtime<'m, 'w> {
    model: Model<'m>,
    main: &'w mut [u8],
    has_output: bool,
}
impl<'m, 'w> Runtime<'m, 'w> {
    pub fn new(model: Model<'m>, workspace: &'w mut [u8]) -> Result<Self, Error> {
        if workspace.len() < model.memory {
            return Err(Error::Workspace);
        }
        Ok(Self {
            model,
            main: &mut workspace[..model.memory],
            has_output: false,
        })
    }
    pub fn run(&mut self, kpu: &mut Kpu<'_>, input: &[u8]) -> Result<(), Error> {
        self.has_output = false;
        if input.len() != self.model.input.elements() {
            return Err(Error::InputLength);
        }
        self.main.fill(0);
        kpu.upload(self.model.input, input)?;
        let mut position = self.model.bodies;
        for index in 0..self.model.layers {
            let layer = self.model.layer(index, position)?;
            let b = layer.body;
            match layer.kind {
                CONV => {
                    let c = decode_conv(self.model.data, b)?;
                    if self.model.direct_parameters {
                        let registers = c.conv.registers(
                            c.weights.as_ptr() as usize as u32,
                            c.bn.as_ptr() as usize as u32,
                            self.model.data.as_ptr().wrapping_add(arg(b, 5)?) as usize as u32,
                            c.q,
                        );
                        // SAFETY: load_static_uncached requires permanent immutable,
                        // aligned uncached parameters and initialized burst tails.
                        // decode_conv validates shapes, SRAM ranges and modes.
                        unsafe {
                            kpu.run_layer_unchecked(&registers)?;
                        }
                    } else {
                        let mut bn = [BatchNorm::identity(); 1024];
                        for (i, v) in bn.iter_mut().take(c.conv.output().channels()).enumerate() {
                            *v = decode_bn(word(c.bn, i * 8)?)?;
                        }
                        kpu.convolve(
                            c.conv,
                            c.weights,
                            &bn[..c.conv.output().channels()],
                            &c.activation,
                            c.q,
                        )?;
                    }
                    if arg(b, 0)? & 1 != 0 {
                        let range =
                            memory(arg(b, 1)?, c.conv.output().elements(), self.main.len())?;
                        kpu.download(c.conv.output(), &mut self.main[range])?;
                    }
                }
                ADD_PADDING => {
                    let range = memory(arg(b, 1)?, arg(b, 3)?, self.main.len())?;
                    kpu.upload_vector(mul(arg(b, 2)?, 64)?, &self.main[range])?;
                }
                UPLOAD => {
                    let t = Tensor::new(mul(arg(b, 2)?, 64)?, arg(b, 3)?, arg(b, 4)?, arg(b, 5)?)?;
                    let range = memory(arg(b, 1)?, t.elements(), self.main.len())?;
                    kpu.upload(t, &self.main[range])?;
                }
                op => run_cpu(op, b, self.main)?,
            }
            position += b.len();
        }
        self.has_output = true;
        Ok(())
    }
    /// Run the validated model using KPU calculation-complete interrupts.
    /// CPU operators/copies remain synchronous; CPU-bound KPU outputs use FIFO
    /// DMA into retained staging (maximum 16 KiB per output tensor). Output is
    /// unavailable until all operators finish. Cancellation during an SRAM layer
    /// requires finish_pending().await before retrying. Cancellation during FIFO
    /// output poisons KPU until device restart. No CPU workspace reaches HW.
    #[cfg(feature = "async")]
    pub async fn run_async(
        &mut self,
        kpu: &mut Kpu<'_, crate::mode::Async>,
        dma: &mut crate::dma::AsyncDma<'_>,
        input: &[u8],
    ) -> Result<(), Error> {
        self.has_output = false;
        if input.len() != self.model.input.elements() {
            return Err(Error::InputLength);
        }
        self.main.fill(0);
        kpu.upload(self.model.input, input)?;
        let mut position = self.model.bodies;
        for index in 0..self.model.layers {
            let layer = self.model.layer(index, position)?;
            let b = layer.body;
            match layer.kind {
                CONV => {
                    let c = decode_conv(self.model.data, b)?;
                    let cpu_output = arg(b, 0)? & 1 != 0;
                    if self.model.direct_parameters {
                        let registers = c.conv.registers(
                            c.weights.as_ptr() as usize as u32,
                            c.bn.as_ptr() as usize as u32,
                            self.model.data.as_ptr().wrapping_add(arg(b, 5)?) as usize as u32,
                            c.q,
                        );
                        // SAFETY: validated static uncached model parameters remain
                        // permanent across execution, cancellation and faults.
                        unsafe {
                            if cpu_output {
                                let range = memory(
                                    arg(b, 1)?,
                                    c.conv.output().elements(),
                                    self.main.len(),
                                )?;
                                kpu.run_layer_to_memory_unchecked(
                                    dma,
                                    &registers,
                                    &mut self.main[range],
                                )
                                .await?;
                            } else {
                                kpu.run_layer_unchecked(&registers).await?;
                            }
                        }
                    } else {
                        let mut bn = [BatchNorm::identity(); 1024];
                        for (i, v) in bn.iter_mut().take(c.conv.output().channels()).enumerate() {
                            *v = decode_bn(word(c.bn, i * 8)?)?;
                        }
                        if cpu_output {
                            let range =
                                memory(arg(b, 1)?, c.conv.output().elements(), self.main.len())?;
                            kpu.convolve_to_memory(
                                dma,
                                c.conv,
                                c.weights,
                                &bn[..c.conv.output().channels()],
                                &c.activation,
                                c.q,
                                &mut self.main[range],
                            )
                            .await?;
                        } else {
                            kpu.convolve(
                                c.conv,
                                c.weights,
                                &bn[..c.conv.output().channels()],
                                &c.activation,
                                c.q,
                            )
                            .await?;
                        }
                    }
                }
                ADD_PADDING => {
                    let range = memory(arg(b, 1)?, arg(b, 3)?, self.main.len())?;
                    kpu.upload_vector(mul(arg(b, 2)?, 64)?, &self.main[range])?;
                }
                UPLOAD => {
                    let t = Tensor::new(mul(arg(b, 2)?, 64)?, arg(b, 3)?, arg(b, 4)?, arg(b, 5)?)?;
                    let range = memory(arg(b, 1)?, t.elements(), self.main.len())?;
                    kpu.upload(t, &self.main[range])?;
                }
                op => run_cpu(op, b, self.main)?,
            }
            position += b.len();
        }
        self.has_output = true;
        Ok(())
    }
    pub fn output(&self, index: usize) -> Result<&[u8], Error> {
        if !self.has_output || index >= self.model.outputs {
            return Err(Error::OutputIndex);
        }
        let address = u32_at(self.model.data, 28 + index * 8)? as usize;
        let len = u32_at(self.model.data, 32 + index * 8)? as usize;
        Ok(&self.main[memory(address, len, self.main.len())?])
    }
    pub fn output_f32(&self, index: usize, out: &mut [f32]) -> Result<(), Error> {
        let b = self.output(index)?;
        if b.len() != out.len() * 4 {
            return Err(Error::Parameters);
        }
        for (i, v) in out.iter_mut().enumerate() {
            *v = float(b, i * 4)?;
        }
        Ok(())
    }
}
fn read(main: &[u8], at: usize) -> f32 {
    f32::from_le_bytes([main[at], main[at + 1], main[at + 2], main[at + 3]])
}
fn write(main: &mut [u8], at: usize, v: f32) {
    main[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn run_cpu(op: u32, b: &[u8], main: &mut [u8]) -> Result<(), Error> {
    let src = arg(b, 1)?;
    let dest = arg(b, 2)?;
    let count = arg(b, 3)?;
    match op {
        11 => {
            let scale = float(b, 16)?;
            let bias = float(b, 20)?;
            for i in 0..count {
                let x = read(main, src + i * 4);
                finite(x)?;
                main[dest + i] = libm::roundf((x - bias) / scale).clamp(0.0, 255.0) as u8;
            }
        }
        12 => {
            let scale = float(b, 16)?;
            let bias = float(b, 20)?;
            for i in 0..count {
                let value = f32::from(main[src + i]) * scale + bias;
                finite(value)?;
                write(main, dest + i * 4, value);
            }
        }
        18 => {
            let inc = count;
            let outc = arg(b, 4)?;
            let activation = arg(b, 5)?;
            for oc in 0..outc {
                let mut sum = 0.0f32;
                for ic in 0..inc {
                    sum += read(main, src + ic * 4) * float(b, 24 + (oc * inc + ic) * 4)?;
                }
                sum += float(b, 24 + (outc * inc + oc) * 4)?;
                finite(sum)?;
                if activation != 0 {
                    sum = sum.max(0.0);
                }
                if activation == 2 {
                    sum = sum.min(6.0);
                }
                finite(sum)?;
                write(main, dest + oc * 4, sum);
            }
        }
        20 => {
            let width = count;
            let height = arg(b, 4)?;
            let channels = arg(b, 5)?;
            for y in 0..height {
                for x in 0..width {
                    for c in 0..channels {
                        let value = read(main, src + ((c * height + y) * width + x) * 4);
                        write(main, dest + ((y * width + x) * channels + c) * 4, value);
                    }
                }
            }
        }
        REMOVE_PADDING => {
            for i in 0..count {
                main[dest + i] = main[src + i * 16];
            }
        }
        15 => {
            let mut max = f32::NEG_INFINITY;
            for i in 0..count {
                let x = read(main, src + i * 4);
                finite(x)?;
                max = max.max(x);
            }
            let mut sum = 0.0f32;
            for i in 0..count {
                let e = libm::expf(read(main, src + i * 4) - max);
                sum += e;
                write(main, dest + i * 4, e);
            }
            if !sum.is_finite() || sum <= 0.0 {
                return Err(Error::Numerical);
            }
            for i in 0..count {
                let x = read(main, dest + i * 4) / sum;
                write(main, dest + i * 4, x);
            }
        }
        _ => return Err(Error::UnsupportedOperator(op)),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;
    const MODEL: &[u8] = include_bytes!("../models/mnist.kmodel");
    #[test]
    fn direct_model_rejects_normal_cached_or_host_memory() {
        assert!(matches!(
            Model::load_static_uncached(MODEL),
            Err(Error::ModelNotUncached)
        ));
    }
    #[test]
    fn face_model_parses_with_multiload_weights() {
        let m = Model::load(include_bytes!("../models/face.kmodel")).unwrap();
        assert_eq!(m.layer_count(), 24);
        assert_eq!(m.memory_required(), 45000);
        assert_eq!(
            (m.input.width(), m.input.height(), m.input.channels()),
            (320, 240, 3)
        );
    }
    #[test]
    fn real_model_parses_and_all_operator_ranges_are_valid() {
        let m = Model::load(MODEL).unwrap();
        assert_eq!(m.layer_count(), 11);
        assert_eq!(m.memory_required(), 14112);
        assert_eq!(
            (m.input.width(), m.input.height(), m.input.channels()),
            (28, 28, 1)
        );
        let mut ram = [0u8; 128];
        assert!(matches!(Runtime::new(m, &mut ram), Err(Error::Workspace)));
    }
    #[test]
    fn rejects_bad_versions_truncation_offsets_and_operators() {
        for n in [0, 3, 27, 123, 152, 6287, 208071] {
            assert!(Model::load(&MODEL[..n]).is_err());
        }
        let mut b = MODEL.to_vec();
        b[0..4].copy_from_slice(&4u32.to_le_bytes());
        assert!(matches!(Model::load(&b), Err(Error::Version(4))));
        let mut b = MODEL.to_vec();
        b[128 + 8..128 + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Model::load(&b).is_err());
        let mut b = MODEL.to_vec();
        b[36 + 8 * 2..40 + 8 * 2].copy_from_slice(&999u32.to_le_bytes());
        assert!(matches!(
            Model::load(&b),
            Err(Error::UnsupportedOperator(999))
        ));
        let mut b = MODEL.to_vec();
        b[156..160].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Model::load(&b).is_err());
    }
    fn args(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|x| x.to_le_bytes()).collect()
    }
    #[test]
    fn cpu_quantization_flatten_and_softmax_match_expected_values() {
        let mut ram = [0u8; 256];
        for (i, v) in [-1.0f32, 0.0, 0.5, 1.0, 200.0].iter().enumerate() {
            write(&mut ram, i * 4, *v);
        }
        let q = args(&[0, 0, 32, 5, 0.5f32.to_bits(), 0]);
        run_cpu(11, &q, &mut ram).unwrap();
        assert_eq!(&ram[32..37], &[0, 0, 1, 2, 255]);
        let q = args(&[0, 32, 64, 5, 0.5f32.to_bits(), (-1.0f32).to_bits()]);
        run_cpu(12, &q, &mut ram).unwrap();
        assert_eq!(read(&ram, 64 + 3 * 4), 0.0);
        for i in 0..8 {
            write(&mut ram, i * 4, i as f32);
        }
        let flat = args(&[0, 0, 64, 2, 2, 2]);
        run_cpu(20, &flat, &mut ram).unwrap();
        assert_eq!(
            (0..8)
                .map(|i| read(&ram, 64 + i * 4) as u32)
                .collect::<Vec<_>>(),
            [0, 4, 1, 5, 2, 6, 3, 7]
        );
        write(&mut ram, 0, -1001.0);
        write(&mut ram, 4, -1000.0);
        let soft = args(&[0, 0, 128, 2]);
        run_cpu(15, &soft, &mut ram).unwrap();
        assert!((read(&ram, 128) - 0.26894143).abs() < 1e-6);
        assert!((read(&ram, 128) + read(&ram, 132) - 1.0).abs() < 1e-6);
    }
    #[test]
    fn cpu_dense_bias_relu_is_numerically_checked() {
        let mut ram = [0u8; 32];
        write(&mut ram, 0, 2.0);
        write(&mut ram, 4, -1.0);
        let mut b = args(&[0, 0, 16, 2, 2, 1]);
        for v in [1.0f32, 2.0, -1.0, 1.0, 3.0, -2.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        run_cpu(18, &b, &mut ram).unwrap();
        assert_eq!(read(&ram, 16), 3.0);
        assert_eq!(read(&ram, 20), 0.0);
    }
}
