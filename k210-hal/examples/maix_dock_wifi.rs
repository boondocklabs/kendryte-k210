//! SRAM-only ESP8285 firmware/scan validation, no credentials or flash updates.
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
        io::Io,
        pac,
        wifi::MaixDockWifi,
    };
    let p = pac::Peripherals::take().unwrap();
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
    let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
    let mut console = kendryte_k210::serial::Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200)
        .unwrap_or_else(|_| panic!("console"));
    writeln!(console, "\r\nK210 M1W ESP8285 cpu={}\r", clocks.cpu().0).unwrap();
    let mut wifi = MaixDockWifi::new(p.UART2, &io, &clocks).unwrap();
    // Buffer version lines while draining UART2. Printing each line on the
    // slower console inside the callback can overrun the ESP receive FIFO.
    let mut version = [0u8; 768];
    let mut used = 0;
    let mut overflow = false;
    wifi.firmware(|line| {
        if used + line.len() < version.len() {
            version[used..used + line.len()].copy_from_slice(line);
            used += line.len();
            version[used] = b'\n';
            used += 1;
        } else {
            overflow = true;
        }
    })
    .unwrap_or_else(|e| {
        writeln!(console, "FAIL: WIFI firmware {:?}\r", e).unwrap();
        panic!("wifi");
    });
    assert!(!overflow);
    for line in version[..used].split(|&b| b == b'\n') {
        if !line.is_empty() {
            writeln!(
                console,
                "ESP {}\r",
                core::str::from_utf8(line).unwrap_or("non-UTF8")
            )
            .unwrap();
        }
    }
    writeln!(console, "PASS WIFI firmware\r").unwrap();
    wifi.initialize().unwrap_or_else(|e| {
        writeln!(console, "FAIL: WIFI init {:?}\r", e).unwrap();
        panic!("wifi");
    });
    writeln!(
        console,
        "PASS WIFI station/TCP setup passive={}\r",
        wifi.uses_passive_receive()
    )
    .unwrap();
    // Keep surrounding networks' SSIDs/MAC addresses out of public test logs.
    let count = wifi.scan(|_| {}).unwrap_or_else(|e| {
        writeln!(console, "FAIL: WIFI scan {:?}\r", e).unwrap();
        panic!("wifi");
    });
    writeln!(
        console,
        "PASS WIFI scan networks={} (identifiers redacted)\r",
        count
    )
    .unwrap();
    wifi.reset();
    assert!(!wifi.is_faulted());
    wifi.initialize().unwrap();
    wifi.firmware(|_| {}).unwrap();
    writeln!(console, "PASS WIFI hardware reset and reinitialize\r").unwrap();
    assert!(io.gpio::<2, 0>(kendryte_k210::io::Pull::Floating).is_err());
    assert!(io.gpio::<2, 6>(kendryte_k210::io::Pull::Floating).is_err());
    assert!(io.gpio::<2, 7>(kendryte_k210::io::Pull::Floating).is_err());
    assert!(io.gpio::<2, 8>(kendryte_k210::io::Pull::Floating).is_err());
    writeln!(
        console,
        "PASS WIFI exclusive UART/pad ownership\r\nREADY echo: ESP8285 initialized\r"
    )
    .unwrap();
    loop {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut console) {
            nb::block!(embedded_hal_nb::serial::Write::write(&mut console, b)).unwrap();
        }
    }
}
