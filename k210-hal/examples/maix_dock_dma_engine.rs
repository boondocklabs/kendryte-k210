//! Exercise typed, uncached memory-to-memory DMA across transfer widths.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]

#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}

#[cfg(target_arch = "riscv64")]
#[path = "support/startup.rs"]
mod startup;

#[cfg(target_arch = "riscv64")]
#[repr(C, align(64))]
struct Buffer([u64; 8192]);
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.copy.source"]
static mut SOURCE: Buffer = Buffer([0; 8192]);
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.copy.destination"]
static mut DESTINATION: Buffer = Buffer([0; 8192]);
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.workspace"]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.kpu"]
static mut KPU_WORKSPACE: kendryte_k210::kpu::Workspace = kendryte_k210::kpu::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.copy.staging"]
static mut STAGING: Buffer = Buffer([0; 8192]);

#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        delay::Delay,
        dma::{Dma, Error},
        io::Io,
        kpu::{Kpu, Tensor},
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
        .unwrap()
        .with_kpu_pll_390mhz()
        .unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let mut dma = Dma::new(
        p.DMAC,
        unsafe { &mut *core::ptr::addr_of_mut!(WORKSPACE) },
        &clocks,
    )
    .unwrap();
    let mut delay = Delay::new(&clocks);
    let mut kpu = Kpu::new(
        p.KPU,
        unsafe { &mut *core::ptr::addr_of_mut!(KPU_WORKSPACE) },
        &clocks,
        &mut delay,
    )
    .unwrap();
    let source = unsafe { &mut *core::ptr::addr_of_mut!(SOURCE) };
    let destination = unsafe { &mut *core::ptr::addr_of_mut!(DESTINATION) };
    for (i, word) in source.0.iter_mut().enumerate() {
        *word = (i as u64).wrapping_mul(0x0102_0304_0506_0709) ^ 0xa5a5_5a5a_f00d_cafe;
    }
    let start = cycles();
    dma.copy(&source.0, &mut destination.0).unwrap();
    let elapsed = cycles().wrapping_sub(start) * 1_000_000 / u64::from(clocks.cpu().0);
    assert_eq!(source.0, destination.0);
    writeln!(uart, "DMA COPY u64 65536 bytes exact us={}\r", elapsed).unwrap();
    // SAFETY: both aligned buffers are initialized and remain borrowed for
    // this entire synchronous test; these views do not overlap each other.
    unsafe {
        let from = core::slice::from_raw_parts(source.0.as_ptr().cast::<u8>(), 8192 * 8);
        let to = core::slice::from_raw_parts_mut(destination.0.as_mut_ptr().cast::<u8>(), 8192 * 8);
        to[..1024].fill(0);
        dma.copy(&from[..1024], &mut to[..1024]).unwrap();
        assert_eq!(&from[..1024], &to[..1024]);
        let from16 = core::slice::from_raw_parts(source.0.as_ptr().cast::<u16>(), 8192 * 4);
        let to16 =
            core::slice::from_raw_parts_mut(destination.0.as_mut_ptr().cast::<u16>(), 8192 * 4);
        to16[..1024].fill(0);
        dma.copy(&from16[..1024], &mut to16[..1024]).unwrap();
        assert_eq!(&from16[..1024], &to16[..1024]);
        let from32 = core::slice::from_raw_parts(source.0.as_ptr().cast::<u32>(), 8192 * 2);
        let to32 =
            core::slice::from_raw_parts_mut(destination.0.as_mut_ptr().cast::<u32>(), 8192 * 2);
        to32[..1024].fill(0);
        dma.copy(&from32[..1024], &mut to32[..1024]).unwrap();
        assert_eq!(&from32[..1024], &to32[..1024]);
    }
    assert_eq!(dma.copy::<u64>(&[], &mut []), Err(Error::InvalidLength));
    writeln!(uart, "PASS DMA ENGINE widths=8,16,32,64 bounds\r").unwrap();

    let tensor = Tensor::new(0, 96, 32, 8).unwrap();
    let staging = unsafe { &mut *core::ptr::addr_of_mut!(STAGING) };
    // SAFETY: the entire source/destination buffers are initialized, and the
    // slices are held exclusively across each synchronous KPU/DMA transfer.
    let (input, output) = unsafe {
        (
            core::slice::from_raw_parts(source.0.as_ptr().cast::<u8>(), tensor.elements()),
            core::slice::from_raw_parts_mut(
                destination.0.as_mut_ptr().cast::<u8>(),
                tensor.elements(),
            ),
        )
    };
    let cpu_start = cycles();
    kpu.upload(tensor, input).unwrap();
    kpu.download(tensor, output).unwrap();
    let cpu_us = cycles().wrapping_sub(cpu_start) * 1_000_000 / u64::from(clocks.cpu().0);
    assert_eq!(input, output);
    output.fill(0);
    let dma_start = cycles();
    kpu.upload_dma(tensor, input, &mut dma, &mut staging.0)
        .unwrap();
    kpu.download_dma(tensor, output, &mut dma, &mut staging.0)
        .unwrap();
    let dma_us = cycles().wrapping_sub(dma_start) * 1_000_000 / u64::from(clocks.cpu().0);
    assert_eq!(input, output);
    writeln!(
        uart,
        "PASS DMA KPU 96x32x8 exact cpu_us={} dma_us={}\r",
        cpu_us, dma_us
    )
    .unwrap();
    writeln!(uart, "DMA KPU DONE\r").unwrap();
    loop {
        core::hint::spin_loop();
    }
}

#[cfg(target_arch = "riscv64")]
fn cycles() -> u64 {
    let value;
    unsafe {
        core::arch::asm!("rdcycle {}", out(reg) value, options(nomem, nostack));
    }
    value
}
