//! Blocking DMA for memory copies, FFT/APU/LCD and optional async peripherals.
//! All hardware buffers reside in explicitly uncached, reserved RAM.
//! Owns the whole DMAC; channels 0/1 are private to these transfers. Safe
//! memory copies accept typed slices in the uncached SRAM aliases. Peripheral
//! endpoints remain internal to their drivers. See the linker script for
//! `.dma` placement.
use crate::{clock::Clocks, delay::cycle_count, pac};
use core::mem::MaybeUninit;

const INPUT_WORDS: usize = if cfg!(feature = "async") { 512 } else { 256 };
const OUTPUT_WORDS: usize = if cfg!(feature = "async") { 2048 } else { 256 };

/// 4 KiB scratch area (20 KiB with async SPI/KPU staging). Place in an uncached, reserved SRAM section, not on a
/// cached stack. MaybeUninit allows a NOLOAD section without startup zeroing.
#[repr(C, align(64))]
pub struct Workspace {
    pub(crate) input: [MaybeUninit<u64>; INPUT_WORDS],
    pub(crate) output: [MaybeUninit<u64>; OUTPUT_WORDS],
}
impl Workspace {
    pub const fn new() -> Self {
        Self {
            input: [MaybeUninit::uninit(); INPUT_WORDS],
            output: [MaybeUninit::uninit(); OUTPUT_WORDS],
        }
    }
}
impl Default for Workspace {
    fn default() -> Self {
        Self::new()
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    WorkspaceNotUncached,
    BufferNotUncached,
    InvalidLength,
    Overlap,
    Timeout,
    TransferFault { channel: u8, status: u64 },
    InvalidTimeout,
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for u16 {}
    impl Sealed for u32 {}
    impl Sealed for u64 {}
}

/// Element types supported by a DMA memory-to-memory transfer.
pub trait Word: sealed::Sealed + Copy {
    /// Hardware transfer-width field: 0, 1, 2, or 3 for 1, 2, 4, or 8 bytes.
    const WIDTH: u8;
}
impl Word for u8 {
    const WIDTH: u8 = 0;
}
impl Word for u16 {
    const WIDTH: u8 = 1;
}
impl Word for u32 {
    const WIDTH: u8 = 2;
}
impl Word for u64 {
    const WIDTH: u8 = 3;
}

#[derive(Clone, Copy)]
enum Flow {
    MemoryToMemory,
    MemoryToPeripheral,
    PeripheralToMemory,
}
impl Flow {
    fn bits(self) -> u64 {
        match self {
            Self::MemoryToMemory => 0,
            Self::MemoryToPeripheral => 1,
            Self::PeripheralToMemory => 2,
        }
    }
}

#[derive(Clone, Copy)]
struct Transfer {
    source: u64,
    destination: u64,
    beats: usize,
    width: u8,
    flow: Flow,
}

pub struct Dma<'w, 'c> {
    regs: pac::DMAC,
    pub(crate) workspace: &'w mut Workspace,
    clocks: &'c Clocks,
    timeout_us: u32,
}
impl<'w, 'c> Dma<'w, 'c> {
    /// Validates that the entire workspace is in the uncached 6 MiB SRAM alias.
    /// The linker must also reserve its physical memory against cached sections.
    pub fn new(
        regs: pac::DMAC,
        workspace: &'w mut Workspace,
        clocks: &'c Clocks,
    ) -> Result<Self, Error> {
        if !uncached_range(
            workspace as *mut _ as usize,
            core::mem::size_of::<Workspace>(),
        ) {
            return Err(Error::WorkspaceNotUncached);
        }
        clocks.enable_dma();
        let mut dma = Self {
            regs,
            workspace,
            clocks,
            timeout_us: 100_000,
        };
        dma.reset();
        Ok(dma)
    }
    pub fn set_timeout_us(&mut self, timeout_us: u32) -> Result<(), Error> {
        if timeout_us == 0 {
            return Err(Error::InvalidTimeout);
        }
        self.timeout_us = timeout_us;
        Ok(())
    }
    pub(crate) fn deadline_ticks(&self) -> u64 {
        (u64::from(self.clocks.cpu().0) * u64::from(self.timeout_us)).div_ceil(1_000_000)
    }
    pub(crate) fn wait_ready(&self, mut ready: impl FnMut() -> bool) -> Result<(), Error> {
        let start = cycle_count();
        loop {
            if ready() {
                return Ok(());
            }
            if cycle_count().wrapping_sub(start) >= self.deadline_ticks() {
                return Err(Error::Timeout);
            }
            core::hint::spin_loop();
        }
    }
    // Reset synchronously before releasing access to DMA memory. If hardware
    // cannot acknowledge reset, remain here instead of returning a live buffer.
    fn reset(&mut self) {
        // SAFETY: owns the entire controller; reset cancels all outstanding accesses.
        self.regs.reset.write(|w| unsafe { w.bits(1) });
        while self.regs.reset.read().bits() & 1 != 0 {
            core::hint::spin_loop();
        }
        unsafe {
            self.regs.cfg.write(|w| w.bits(3));
            self.regs.com_intsignal_en.write(|w| w.bits(0));
            self.regs.com_intclear.write(|w| w.bits(0x1f));
        }
        fence();
    }
    fn configure(
        &self,
        ch: usize,
        source: u64,
        dest: u64,
        words: usize,
        width: u8,
        to_peripheral: bool,
    ) {
        let flow = if to_peripheral {
            Flow::MemoryToPeripheral
        } else {
            Flow::PeripheralToMemory
        };
        self.configure_transfer(
            ch,
            Transfer {
                source,
                destination: dest,
                beats: words,
                width,
                flow,
            },
        );
    }
    fn configure_transfer(&self, ch: usize, transfer: Transfer) {
        let c = &self.regs.channel[ch];
        let cfg = channel_cfg_flow(ch as u8, transfer.flow);
        let ctl = channel_ctl_flow(transfer.width, transfer.flow);
        // SAFETY: private fixed channels, validated internal buffer sizes and FIFO endpoints.
        unsafe {
            c.cfg.write(|w| w.bits(cfg));
            c.sar.write(|w| w.bits(transfer.source));
            c.dar.write(|w| w.bits(transfer.destination));
            c.ctl.write(|w| w.bits(ctl));
            c.block_ts.write(|w| w.bits((transfer.beats - 1) as u64));
            c.intsignal_en.write(|w| w.bits(0));
            c.intstatus_en.write(|w| w.bits(0x1fe3));
            c.intclear.write(|w| w.bits(0x1fe3));
        }
    }
    /// Copy nonoverlapping uncached SRAM or AI SRAM slices using channel 0.
    ///
    /// Source and destination must have the same number of elements and live
    /// in the uncached 0x4000_0000..0x4080_0000 alias. Cached slices are
    /// rejected to avoid stale reads and invisible writes. The operation is
    /// synchronous: both borrows are released only after completion or reset.
    pub fn copy<T: Word>(&mut self, source: &[T], destination: &mut [T]) -> Result<(), Error> {
        let bytes = core::mem::size_of_val(source);
        if !valid_copy_length(source.len(), destination.len()) {
            return Err(Error::InvalidLength);
        }
        let from = source.as_ptr() as usize;
        let to = destination.as_mut_ptr() as usize;
        if !dma_memory_range(from, bytes) || !dma_memory_range(to, bytes) {
            return Err(Error::BufferNotUncached);
        }
        if from < to + bytes && to < from + bytes {
            return Err(Error::Overlap);
        }
        self.configure_transfer(
            0,
            Transfer {
                source: from as u64,
                destination: to as u64,
                beats: source.len(),
                width: T::WIDTH,
                flow: Flow::MemoryToMemory,
            },
        );
        fence();
        // SAFETY: exclusive controller ownership, validated regions and
        // nonoverlapping slice borrows remain live through finish/reset.
        self.regs.chen.write(|w| unsafe { w.bits((1 << 8) | 1) });
        self.finish(1)
    }
    fn finish(&mut self, channels: u64) -> Result<(), Error> {
        let start = cycle_count();
        let result = loop {
            for ch in 0..2 {
                if channels & (1 << ch) == 0 {
                    continue;
                }
                let status = self.regs.channel[ch].intstatus.read().bits();
                if status & 0x1fe0 != 0 {
                    self.reset();
                    return Err(Error::TransferFault {
                        channel: ch as u8,
                        status,
                    });
                }
            }
            if self.regs.chen.read().bits() & channels == 0 {
                break Ok(());
            }
            if cycle_count().wrapping_sub(start) >= self.deadline_ticks() {
                break Err(Error::Timeout);
            }
        };
        if result.is_err() {
            self.reset();
        } else {
            for ch in 0..2 {
                if channels & (1 << ch) != 0 {
                    // SAFETY: W1C completion/error bits for these private channels.
                    self.regs.channel[ch]
                        .intclear
                        .write(|w| unsafe { w.bits(0x1fe3) });
                }
            }
        }
        fence();
        result
    }
    pub(crate) fn write_lcd(
        &mut self,
        words: &[u32],
        start_spi: impl FnOnce(),
    ) -> Result<(), Error> {
        if !valid_lcd_length(words.len()) {
            return Err(Error::InvalidLength);
        }
        if !uncached_range(words.as_ptr() as usize, core::mem::size_of_val(words)) {
            return Err(Error::BufferNotUncached);
        }
        self.clocks.dma_requests(1, 23); // SPI0 TX; channel 1 idle.
        self.configure(0, words.as_ptr() as u64, 0x5200_0060, words.len(), 2, true);
        fence();
        // SAFETY: validated uncached input, fixed SPI0 TX FIFO, private channel 0.
        self.regs.chen.write(|w| unsafe { w.bits((1 << 8) | 1) });
        fence();
        start_spi();
        self.finish(1)
    }
    pub(crate) fn exchange_fft(&mut self, words: usize) -> Result<(), Error> {
        self.clocks.dma_requests(24, 23); // FFT TX and RX handshakes
        let input = self.workspace.input.as_ptr() as u64;
        let output = self.workspace.output.as_ptr() as u64;
        self.configure(0, input, 0x4200_0000, words, 3, true);
        self.configure(1, 0x4200_0038, output, words, 3, false);
        fence();
        // SAFETY: channel enable write-enable bits plus RX before TX.
        unsafe {
            self.regs.chen.write(|w| w.bits((1 << 9) | 2));
            self.regs.chen.write(|w| w.bits((1 << 8) | 1));
        }
        fence();
        self.finish(3)
    }
    pub(crate) fn read_apu(&mut self, voice: bool, words: usize) -> Result<(), Error> {
        self.clocks.dma_requests(24, if voice { 32 } else { 31 });
        let source = if voice { 0x5025_0324 } else { 0x5025_0320 };
        let output = self.workspace.output.as_ptr() as u64;
        self.configure(1, source, output, words, 2, false);
        fence();
        // SAFETY: RX channel configured for at most 512 32-bit words of scratch RAM.
        self.regs.chen.write(|w| unsafe { w.bits((1 << 9) | 2) });
        fence();
        self.finish(2)
    }
}
impl Drop for Dma<'_, '_> {
    fn drop(&mut self) {
        self.reset();
    }
}
fn valid_lcd_length(words: usize) -> bool {
    (1..=0x40_0000).contains(&words)
}
fn valid_copy_length(source: usize, destination: usize) -> bool {
    source == destination && (1..=0x40_0000).contains(&source)
}
fn dma_memory_range(address: usize, len: usize) -> bool {
    address >= 0x4000_0000
        && address
            .checked_add(len)
            .is_some_and(|end| end <= 0x4080_0000)
}
pub(crate) fn uncached_range(address: usize, len: usize) -> bool {
    address >= 0x4000_0000
        && address
            .checked_add(len)
            .is_some_and(|end| end <= 0x4060_0000)
}
#[cfg(test)]
fn channel_cfg(ch: u8, tx: bool) -> u64 {
    channel_cfg_flow(
        ch,
        if tx {
            Flow::MemoryToPeripheral
        } else {
            Flow::PeripheralToMemory
        },
    )
}
#[cfg(any(test, feature = "async"))]
fn channel_ctl(width: u8, tx: bool) -> u64 {
    channel_ctl_flow(
        width,
        if tx {
            Flow::MemoryToPeripheral
        } else {
            Flow::PeripheralToMemory
        },
    )
}
fn channel_cfg_flow(ch: u8, flow: Flow) -> u64 {
    (flow.bits() << 32)
        | match flow {
            Flow::MemoryToMemory => 0,
            Flow::MemoryToPeripheral => 1 << 35,
            Flow::PeripheralToMemory => 1 << 36,
        }
        | (u64::from(ch) << 39)
        | (u64::from(ch) << 44)
}
fn channel_ctl_flow(width: u8, flow: Flow) -> u64 {
    4 | match flow {
        Flow::MemoryToMemory => 0,
        Flow::MemoryToPeripheral => 1 << 6,
        Flow::PeripheralToMemory => 1 << 4,
    } | (u64::from(width) << 8)
        | (u64::from(width) << 11)
        | (1 << 14)
        | (1 << 18)
}
pub(crate) fn fence() {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: orders DMA-visible memory and MMIO; no cache operations are assumed.
    unsafe {
        core::arch::asm!("fence iorw, iorw", options(nostack));
    }
}
#[cfg(feature = "async")]
#[path = "dma/async_io.rs"]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{
    interrupt_count, AsyncDma, InterruptHandler, AES_DMA_BYTES, KPU_OUTPUT_BYTES, SHA_DMA_BYTES,
    SPI_BLOCK,
};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lcd_dma_length_covers_qvga_and_hardware_block_limit() {
        assert!(!valid_lcd_length(0));
        assert!(valid_lcd_length(320 * 240 / 2));
        assert!(valid_lcd_length(0x40_0000));
        assert!(!valid_lcd_length(0x40_0001));
        assert!(uncached_range(0x405c0000, 320 * 240 * 2));
        assert!(!uncached_range(0x805c0000, 320 * 240 * 2));
    }
    #[test]
    fn rejects_cached_and_wrapping_buffers() {
        assert!(uncached_range(0x405f0000, 4096));
        assert!(!uncached_range(0x805f0000, 4096));
        assert!(!uncached_range(0x405ffff0, 4096));
        assert!(!uncached_range(usize::MAX - 10, 4096));
    }
    #[test]
    fn dma_flow_and_width_match_handshake() {
        let tx = channel_cfg(0, true);
        assert_eq!((tx >> 32) & 7, 1);
        assert_eq!((tx >> 35) & 3, 1);
        let rx = channel_cfg(1, false);
        assert_eq!((rx >> 32) & 7, 2);
        assert_eq!((rx >> 35) & 3, 2);
        assert_eq!((rx >> 39) & 15, 1);
        assert_eq!((rx >> 44) & 15, 1);
        assert_eq!((channel_ctl(3, true) >> 8) & 7, 3);
        assert_eq!((channel_ctl(3, true) >> 6) & 1, 1);
        let memory = channel_cfg_flow(0, Flow::MemoryToMemory);
        assert_eq!((memory >> 32) & 7, 0);
        assert_eq!((memory >> 35) & 3, 0);
        let control = channel_ctl_flow(3, Flow::MemoryToMemory);
        assert_eq!((control >> 4) & 5, 0);
        assert_eq!((control >> 8) & 7, 3);
    }
    #[test]
    fn memory_transfer_bounds_and_aliases() {
        assert!(!valid_copy_length(0, 0));
        assert!(valid_copy_length(32, 32));
        assert!(!valid_copy_length(32, 31));
        assert!(!valid_copy_length(0x40_0001, 0x40_0001));
        assert!(dma_memory_range(0x4060_0000, 2 * 1024 * 1024));
        assert!(!dma_memory_range(0x4080_0000, 8));
        assert!(!dma_memory_range(0x8060_0000, 8));
    }
}
