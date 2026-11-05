//! Read-only SPI SD/MMC slot diagnostic. Never sends write/erase commands.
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
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        io::{Io, Pull},
        mmc::{self, Config},
        pac,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart = kendryte_k210::serial::Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200)
        .unwrap_or_else(|_| panic!("console"));
    writeln!(
        uart,
        "\r\nK210 SPI SD/MMC read-only diagnostic cpu={}\r",
        clocks.cpu().0
    )
    .unwrap();
    let mut card = mmc::maix_dock(p.SPI1, &io, &clocks, Config::default()).unwrap();
    let info = card.initialize().unwrap_or_else(|e| {
        writeln!(uart, "FAIL: MMC init {:?}\r", e).unwrap();
        panic!("card");
    });
    writeln!(
        uart,
        "PASS MMC init kind={:?} blocks={} bytes={} protected={}\r",
        info.kind,
        info.blocks,
        info.capacity_bytes(),
        info.write_protected
    )
    .unwrap();
    let mut first = [0; 512];
    let mut repeated = [0; 512];
    card.read_block(0, &mut first).unwrap_or_else(|e| {
        writeln!(uart, "FAIL: MMC read {:?}\r", e).unwrap();
        panic!("read");
    });
    card.read_block(0, &mut repeated).unwrap();
    assert_eq!(first, repeated);
    writeln!(uart, "PASS MMC repeated sector zero and CRC\r").unwrap();
    let mut pair = [[0; 512]; 2];
    card.read_blocks(0, &mut pair).unwrap();
    assert_eq!(pair[0], first);
    let last = u32::try_from(info.blocks - 1).unwrap();
    card.read_block(last, &mut repeated).unwrap();
    writeln!(uart, "PASS MMC consecutive sectors and final sector CRC\r").unwrap();
    for pad in [29, 26, 27, 28] {
        let claimed = match pad {
            29 => io.gpio::<8, 29>(Pull::Floating),
            26 => io.gpio::<8, 26>(Pull::Floating),
            27 => io.gpio::<8, 27>(Pull::Floating),
            _ => io.gpio::<8, 28>(Pull::Floating),
        };
        assert!(claimed.is_err());
    }
    if info.blocks <= u64::from(u32::MAX) {
        assert!(matches!(
            card.read_block(info.blocks as u32, &mut repeated),
            Err(mmc::Error::OutOfRange)
        ));
    }
    // No CID, sector contents, filesystem metadata or card serial is printed.
    writeln!(
        uart,
        "PASS MMC pad ownership and bounds\r\nREADY echo: card contents unchanged\r"
    )
    .unwrap();
    loop {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
}
