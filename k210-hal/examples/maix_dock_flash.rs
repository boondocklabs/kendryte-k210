//! Read-only SRAM flash diagnostic. Never sends WREN, program or erase.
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
#[no_mangle]
extern "C" fn rust_main() -> ! {
    use core::fmt::Write;
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        delay::Delay,
        flash::{Bus, Flash, Spi3},
        io::Io,
        pac,
        serial::Serial,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut uart =
        Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200).unwrap_or_else(|_| panic!("uart"));
    // SAFETY: startup executes from SRAM and parks hart 1, with no XIP references.
    let mut bus = unsafe { Spi3::new(p.SPI3, &clocks, 1_000_000) }.unwrap();
    // Only clocks Read Status; no program/erase or write-enable operation.
    bus.command(&[0x05, 0xff, 0xff, 0xff], &[0xff; 256], &mut [])
        .unwrap();
    let mut flash = Flash::new(bus, Delay::new(&clocks));
    writeln!(
        uart,
        "\r\nK210 READ ONLY FLASH jedec={:02x?}\r",
        flash.jedec_id().unwrap()
    )
    .unwrap();
    let info = flash.init().unwrap();
    let status = flash.status().unwrap();
    writeln!(
        uart,
        "PASS FLASH identify capacity={} page={} erase={} status={:02x}\r",
        info.capacity, info.page_size, info.erase_size, status
    )
    .unwrap();
    let mut sfdp = [0; 16];
    flash.read_sfdp(0, &mut sfdp).unwrap();
    writeln!(uart, "FLASH SFDP signature={:02x?}\r", &sfdp[..4]).unwrap();
    let mut reference = [0; 4096];
    let mut sample = [0; 4096];
    flash.read(0, &mut reference).unwrap();
    assert!(reference.iter().any(|&b| b != 0xff));
    assert!(reference.iter().any(|&b| b != 0));
    for &(address, n) in &[
        (0, 1),
        (1, 3),
        (253, 7),
        (255, 33),
        (511, 513),
        (1023, 1025),
        (0, 4096),
    ] {
        sample.fill(0xcc);
        flash.read(address, &mut sample[..n]).unwrap();
        assert_eq!(
            &sample[..n],
            &reference[address as usize..address as usize + n]
        );
        assert!(sample[n..].iter().all(|&x| x == 0xcc));
    }
    let (mut bus, delay) = flash.release();
    bus.configure(10_000_000).unwrap();
    let mut flash = Flash::new(bus, delay);
    assert_eq!(flash.init().unwrap(), info);
    flash.read(0, &mut sample).unwrap();
    assert_eq!(reference, sample);
    flash.read(info.capacity - 4096, &mut sample).unwrap();
    let mut again = [0; 4096];
    flash.read(info.capacity - 4096, &mut again).unwrap();
    assert_eq!(sample, again);
    assert!(flash.read(info.capacity, &mut sample[..1]).is_err());
    flash.read(info.capacity, &mut []).unwrap();
    let (mut bus, delay) = flash.release();
    assert!(bus.command(&[], &[], &mut []).is_err());
    bus.set_timeout_us(1).unwrap();
    let mut flash = Flash::new(bus, delay);
    assert!(flash.init().is_err());
    let (mut bus, delay) = flash.release();
    bus.set_timeout_us(100_000).unwrap();
    let mut flash = Flash::new(bus, delay);
    assert_eq!(flash.init().unwrap(), info);
    flash.read(0, &mut sample).unwrap();
    assert_eq!(sample, reference);
    writeln!(uart,"PASS FLASH blocking boundaries/clock/timeout/recovery\r\nREADY echo: read-only flash diagnostic complete\r").unwrap();
    loop {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
        }
    }
}
