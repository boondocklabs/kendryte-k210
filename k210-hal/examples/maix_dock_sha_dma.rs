//! SRAM-only SHA native DMA request diagnostic. Raw MMIO is confined to this example.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for K210");
}
#[cfg(target_arch = "riscv64")]
#[path = "support/startup.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[repr(C, align(64))]
struct Buffer([u32; 16]);
#[cfg(target_arch = "riscv64")]
#[link_section = ".dma.workspace"]
static mut INPUT: Buffer = Buffer([0; 16]);
#[cfg(target_arch = "riscv64")]
unsafe fn read(a: usize) -> u32 {
    core::ptr::read_volatile(a as *const u32)
}
#[cfg(target_arch = "riscv64")]
unsafe fn write(a: usize, v: u32) {
    core::ptr::write_volatile(a as *mut u32, v);
}
#[cfg(target_arch = "riscv64")]
fn fence() {
    unsafe {
        core::arch::asm!("fence iorw,iorw", options(nostack));
    }
}
#[cfg(target_arch = "riscv64")]
fn cycles() -> u64 {
    let n;
    unsafe {
        core::arch::asm!("rdcycle {}",out(reg)n,options(nomem,nostack));
    }
    n
}
#[cfg(target_arch = "riscv64")]
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use kendryte_k210::{
        aes::Aes,
        clock::{Clocks, Hertz},
        io::Io,
        pac,
        serial::Serial,
        sha256::Sha256,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    let _aes = Aes::new(p.AES, &clocks);
    let mut sha = Sha256::new(p.SHA256, &clocks);
    let expected = sha.hash(b"abc").unwrap();
    writeln!(
        uart,
        "\r\nSHA DMA PROBE cpu={} expected={:02x?}\r",
        clocks.cpu().0,
        expected
    )
    .unwrap();
    drop(sha); // Raw diagnostic owns SHA after releasing the safe driver.
    let d = p.DMAC;
    // SAFETY: single hart, interrupts disabled, exclusive DMAC/SHA ownership.
    // Fixed MMIO addresses and a permanent uncached staging buffer only.
    unsafe {
        write(0x5044002c, read(0x5044002c) | (1 << 1));
        let source = core::ptr::addr_of_mut!(INPUT.0).cast::<u32>();
        for i in 0..16 {
            source.add(i).write(0);
        }
        source.write(0x80636261);
        source.add(15).write(0x18000000);
        let mut pass = 0;
        for (en, burst, expected_ok) in [(0, 3, false), (1, 1, false), (1, 3, true)] {
            let width = 2;
            let port = 0x20;
            d.reset.write(|w| w.bits(1));
            while d.reset.read().bits() & 1 != 0 {}
            d.cfg.write(|w| w.bits(3));
            write(0x50440034, read(0x50440034) | (1 << 26));
            let t = cycles();
            while cycles() - t < u64::from(clocks.cpu().0) / 100_000 {}
            write(0x50440034, read(0x50440034) & !(1 << 26));
            write(0x502c0034, en);

            write(0x502c0028, 1);
            write(0x502c002c, 0x10001);
            write(0x50440064, (read(0x50440064) & !63) | 21);
            let c = &d.channel[0];
            c.cfg.write(|w| w.bits((1 << 32) | (1 << 35)));
            c.sar.write(|w| w.bits(source as u64));
            c.dar.write(|w| w.bits(0x502c0000 + port));
            c.ctl.write(|w| {
                w.bits(4 | (1 << 6) | (width << 8) | (width << 11) | (burst << 14) | (burst << 18))
            });
            c.block_ts.write(|w| w.bits(15));
            c.intclear.write(|w| w.bits(0x1fffff));
            c.intstatus_en.write(|w| w.bits(0x1fffff));
            fence();
            d.chen.write(|w| w.bits(0x101));
            let start = cycles();
            while cycles() - start < u64::from(clocks.cpu().0) / 500 {
                if d.chen.read().bits() & 1 == 0 {
                    break;
                }
            }
            let settle = cycles();
            while cycles() - settle < u64::from(clocks.cpu().0) / 500 {}
            let status = read(0x502c002c);
            let num = read(0x502c0028);
            let fn1 = read(0x502c0034);

            let moved = c.sar.read().bits() - (source as u64);
            let chstatus = c.status.read().bits();
            let ints = c.intstatus.read().bits();
            let mut result = [0u8; 32];
            for i in 0..8 {
                result[i * 4..i * 4 + 4]
                    .copy_from_slice(&read(0x502c0000 + (7 - i) * 4).to_le_bytes());
            }
            let ok = status & 1 != 0 && result == expected;
            assert_eq!(ok, expected_ok);
            if ok {
                pass += 1;
            }
            writeln!(uart,"en={} port={:x} w={} burst={} moved={} stat={:x} num={:x} fn={:x} irq={:x} ch={:x} ok={}\r",en,port,width,burst,moved,status,num,fn1,ints,chstatus,ok).unwrap();
        }
        assert_eq!(pass, 1);
        write(0x502c0034, 0);
        d.reset.write(|w| w.bits(1));
        while d.reset.read().bits() & 1 != 0 {}
        writeln!(
            uart,
            "PROBE DONE native SHA burst regression passes={}\r",
            pass
        )
        .unwrap();
    }
    writeln!(uart, "READY echo: SHA native DMA regression complete\r").unwrap();
    loop {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
}
