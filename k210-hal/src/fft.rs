//! K210 fixed-point complex FFT/IFFT, using blocking or async DMA and uncached scratch.
use crate::{
    clock::Clocks,
    delay::Delay,
    dma::{self, Dma},
    mode::{Blocking, Mode},
    pac,
};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct Complex {
    pub re: i16,
    pub im: i16,
}
impl Complex {
    pub const fn new(re: i16, im: i16) -> Self {
        Self { re, im }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Inverse,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub direction: Direction,
    pub shift_mask: u16,
}
impl Config {
    pub const fn forward() -> Self {
        Self {
            direction: Direction::Forward,
            shift_mask: 0,
        }
    }
    /// Shift each active butterfly stage, giving the usual inverse 1/N scaling.
    pub const fn inverse() -> Self {
        Self {
            direction: Direction::Inverse,
            shift_mask: 0x1ff,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidLength,
    OutputLength,
    InvalidShift,
    Dma(dma::Error),
}
pub struct Fft<'c, M: Mode = Blocking> {
    _mode: core::marker::PhantomData<M>,
    regs: pac::FFT,
    clocks: &'c Clocks,
}
impl<'c> Fft<'c> {
    pub fn new(regs: pac::FFT, clocks: &'c Clocks) -> Self {
        clocks.enable_fft(&mut Delay::new(clocks));
        Self {
            regs,
            clocks,
            _mode: core::marker::PhantomData,
        }
    }
    /// Input/output must have equal lengths of 64, 128, 256, or 512. Forward
    /// transforms are unscaled unless shift_mask is set; prevent i16 overflow.
    pub fn transform(
        &mut self,
        dma: &mut Dma<'_, '_>,
        input: &[Complex],
        output: &mut [Complex],
        config: Config,
    ) -> Result<(), Error> {
        let control = control(input.len(), output.len(), config)?;
        self.clocks.enable_fft(&mut Delay::new(self.clocks));
        for (index, pair) in input.chunks_exact(2).enumerate() {
            // SAFETY: scratch is exclusively owned, uncached, and holds 256 packed pairs.
            unsafe {
                core::ptr::write_volatile(
                    dma.workspace.input.as_mut_ptr().add(index).cast::<u64>(),
                    pack(pair[0], pair[1]),
                );
            }
        }
        // SAFETY: documented FFT controls; DMA receives the exact number of input pairs.
        unsafe {
            self.regs.interruptmask.write(|w| w.bits(1));
            self.regs.intr_clear.write(|w| w.bits(1));
            self.regs.ctrl.write(|w| w.bits(control));
        }
        dma::fence();
        if let Err(e) = dma.exchange_fft(input.len() / 2) {
            self.clocks.enable_fft(&mut Delay::new(self.clocks));
            return Err(Error::Dma(e));
        }
        for (index, pair) in output.chunks_exact_mut(2).enumerate() {
            // SAFETY: completed DMA initialized these uncached words; no DMA remains active.
            let word = unsafe {
                core::ptr::read_volatile(dma.workspace.output.as_ptr().add(index).cast::<u64>())
            };
            let samples = unpack(word);
            pair.copy_from_slice(&samples);
        }
        self.regs.ctrl.write(|w| unsafe { w.bits(0) });
        Ok(())
    }
    pub fn release(self) -> pac::FFT {
        self.regs
    }
}
fn control(n: usize, out: usize, c: Config) -> Result<u64, Error> {
    let points = match n {
        512 => 0,
        256 => 1,
        128 => 2,
        64 => 3,
        _ => return Err(Error::InvalidLength),
    };
    if out != n {
        return Err(Error::OutputLength);
    }
    if c.shift_mask > 0x1ff {
        return Err(Error::InvalidShift);
    }
    Ok(points
        | if c.direction == Direction::Forward {
            1 << 3
        } else {
            0
        }
        | (u64::from(c.shift_mask) << 4)
        | (1 << 13)
        | (1 << 14))
}
fn pack(a: Complex, b: Complex) -> u64 {
    u64::from(a.im as u16)
        | (u64::from(a.re as u16) << 16)
        | (u64::from(b.im as u16) << 32)
        | (u64::from(b.re as u16) << 48)
}
fn unpack(w: u64) -> [Complex; 2] {
    [
        Complex::new((w >> 16) as i16, w as i16),
        Complex::new((w >> 48) as i16, (w >> 32) as i16),
    ]
}
#[cfg(feature = "async")]
#[path = "fft/async_io.rs"]
mod async_io;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_packing_follows_sdk_i1_r1_i2_r2() {
        let a = Complex::new(-32768, 32767);
        let b = Complex::new(-1, -2);
        assert_eq!(pack(a, b), 0xffff_fffe_8000_7fff);
        assert_eq!(unpack(pack(a, b)), [a, b]);
    }
    #[test]
    fn validates_size_shift_and_direction_before_dma() {
        for (n, bits) in [(64, 3), (128, 2), (256, 1), (512, 0)] {
            assert_eq!(control(n, n, Config::forward()).unwrap() & 15, bits | 8);
            assert_eq!(
                (control(n, n, Config::inverse()).unwrap() >> 4) & 0x1ff,
                0x1ff
            );
        }
        assert_eq!(
            control(32, 32, Config::forward()),
            Err(Error::InvalidLength)
        );
        assert_eq!(control(64, 63, Config::forward()), Err(Error::OutputLength));
        assert_eq!(
            control(
                64,
                64,
                Config {
                    shift_mask: 512,
                    ..Config::forward()
                }
            ),
            Err(Error::InvalidShift)
        );
    }
}
