//! SRAM bus validation: no SPI jumper, standard GC0328 camera connected.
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
mod hardware {
    use core::fmt::Write;
    use embedded_hal::{
        delay::DelayNs,
        digital::PinState,
        i2c::I2c as _,
        spi::{self, SpiBus, SpiDevice},
    };
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        delay::Delay,
        i2c::{I2c, Instance as I2cInstance},
        io::{Io, Pull},
        pac,
        spi::{Config, Instance, Pins, Spi},
    };
    fn test_spi<P: Instance>(s: &mut Spi<'_, '_, P>, uart: &mut impl Write) {
        s.set_loopback(true);
        let mut pattern = [0u8; 257];
        for (i, b) in pattern.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(73).wrapping_add(19);
        }
        for (mode_id, mode) in [spi::MODE_0, spi::MODE_1, spi::MODE_2, spi::MODE_3]
            .into_iter()
            .enumerate()
        {
            for rate in [100_000, 1_000_000, 10_000_000] {
                s.configure(Config {
                    frequency: rate,
                    mode,
                })
                .unwrap();
                let mut rx = [0u8; 257];
                s.transfer(&mut rx, &pattern).unwrap();
                assert_eq!(rx, pattern);
                s.transfer_in_place(&mut rx).unwrap();
                assert_eq!(rx, pattern);
                s.write(&pattern).unwrap();
                s.read(&mut rx).unwrap();
                assert!(rx.iter().all(|&b| b == 0xff));
                s.transfer(&mut rx, &pattern[..13]).unwrap();
                assert_eq!(&rx[..13], &pattern[..13]);
                assert!(rx[13..].iter().all(|&b| b == 0xff));
                s.transfer(&mut rx[..13], &pattern).unwrap();
                assert_eq!(&rx[..13], &pattern[..13]);
                writeln!(
                    uart,
                    "SPI{} mode={} hz={} bytes=257 PASS\r",
                    P::INDEX,
                    mode_id,
                    s.frequency()
                )
                .unwrap();
            }
        }
        s.configure(Config {
            frequency: 10_000,
            mode: spi::MODE_0,
        })
        .unwrap();
        s.set_timeout_us(1).unwrap();
        assert_eq!(s.write(&[0x55]), Err(kendryte_k210::spi::Error::Timeout));
        s.set_timeout_us(100_000).unwrap();
        s.configure(Config::default()).unwrap();
        let mut rx = [0u8; 3];
        s.transfer(&mut rx, &[1, 2, 3]).unwrap();
        assert_eq!(rx, [1, 2, 3]);
        writeln!(
            uart,
            "PASS SPI{} loopback all modes, unequal buffers, timeout recovery\r",
            P::INDEX
        )
        .unwrap();
    }
    fn test_i2c<P: I2cInstance>(mut bus: I2c<'_, '_, P>, uart: &mut impl Write) {
        bus.write(0x21, &[0xfe, 0]).unwrap();
        let mut id = [0];
        bus.write(0x21, &[0xf0]).unwrap();
        bus.read(0x21, &mut id).unwrap();
        writeln!(
            uart,
            "I2C{} hz={} sensor={:02x}\r",
            P::INDEX,
            bus.frequency(),
            id[0]
        )
        .unwrap();
        assert_eq!(id, [0x9d]);
        let result = bus.write_read(0x21, &[0xf0], &mut id);
        writeln!(
            uart,
            "I2C write_read result={:?} id={:02x}\r",
            result, id[0]
        )
        .unwrap();
        result.unwrap();
        assert_eq!(id, [0x9d]);
        let mut block = [0u8; 33];
        bus.write_read(0x21, &[0xf0], &mut block).unwrap();
        assert_eq!(block[0], 0x9d);
        writeln!(
            uart,
            "I2C{} 33-byte read first={:02x} last={:02x}\r",
            P::INDEX,
            block[0],
            block[32]
        )
        .unwrap();
        assert_eq!(
            bus.read(0x7f, &mut id),
            Err(kendryte_k210::i2c::Error::AddressNack)
        );
        let result = bus.write_read(0x21, &[0xf0], &mut id);
        writeln!(
            uart,
            "I2C write_read result={:?} id={:02x}\r",
            result, id[0]
        )
        .unwrap();
        result.unwrap();
        assert_eq!(id, [0x9d]);
        writeln!(
            uart,
            "PASS I2C{} camera ID, repeated starts, FIFO refill, NACK recovery\r",
            P::INDEX
        )
        .unwrap();
    }
    #[no_mangle]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let apb_div = u32::from(p.SYSCTL.clk_sel0.read().apb1_clk_sel().bits()) + 1;
        // SAFETY: board harness owns SYSCTL/FPIOA/DVP. These fixed camera-output
        // pads are never allocated to another driver in this program.
        unsafe {
            p.SYSCTL
                .clk_en_cent
                .modify(|_, w| w.apb1_clk_en().set_bit());
            p.SYSCTL.clk_en_peri.modify(|_, w| w.dvp_clk_en().set_bit());
            p.SYSCTL
                .power_sel
                .modify(|_, w| w.power_mode_sel6().set_bit().power_mode_sel7().set_bit());
            for (pad, function) in [(42, 133), (44, 134), (46, 132)] {
                p.FPIOA.io[pad].write(|w| w.bits(0x1f00 | function));
            }
        }
        let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
        let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
        let mut uart = kendryte_k210::serial::Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200)
            .unwrap_or_else(|_| panic!("uart"));
        writeln!(
            uart,
            "\r\nK210 GENERAL-PURPOSE BUSES cpu={}\r",
            clocks.cpu().0
        )
        .unwrap();
        let pins = Pins {
            sck: 10,
            mosi: 11,
            miso: 15,
        };
        let mut s =
            Spi::new_with_dvp(p.SPI0, p.DVP, &io, &clocks, pins, Config::default()).unwrap();
        test_spi(&mut s, &mut uart);
        let (_, dvp) = s.release();
        let dvp = dvp.unwrap();
        let mut s = Spi::new(p.SPI1, &io, &clocks, pins, Config::default()).unwrap();
        test_spi(&mut s, &mut uart);
        let cs = io
            .gpio::<0, 16>(Pull::Floating)
            .unwrap()
            .into_output(PinState::High);
        let mut device = kendryte_k210::spi::Device::new(s, cs, Delay::new(&clocks)).unwrap();
        let mut rx = [0u8; 2];
        device
            .transaction(&mut [
                spi::Operation::Write(&[0xaa]),
                spi::Operation::DelayNs(1000),
                spi::Operation::Transfer(&mut rx, &[0x12, 0x34]),
            ])
            .unwrap();
        assert_eq!(rx, [0x12, 0x34]);
        drop(device);
        writeln!(uart, "PASS SPI device GPIO-CS mixed transaction\r").unwrap();
        let mut delay = Delay::new(&clocks);
        let divider = (clocks.cpu().0 / apb_div / 48_000_000).clamp(1, 256);
        unsafe {
            dvp.cmos_cfg.write(|w| w.bits((divider - 1) | 0x0101_0100));
            delay.delay_ms(20);
            dvp.cmos_cfg.modify(|r, w| w.bits(r.bits() & !(1 << 24)));
            delay.delay_ms(20);
            dvp.cmos_cfg.modify(|r, w| w.bits(r.bits() & !(1 << 16)));
        }
        delay.delay_ms(30);
        test_i2c(
            I2c::new(p.I2C0, &io, &clocks, 41, 40, 100_000).unwrap(),
            &mut uart,
        );
        test_i2c(
            I2c::new(p.I2C1, &io, &clocks, 41, 40, 400_000).unwrap(),
            &mut uart,
        );
        test_i2c(
            I2c::new(p.I2C2, &io, &clocks, 41, 40, 100_000).unwrap(),
            &mut uart,
        );
        writeln!(uart, "READY echo: bus tests complete\r").unwrap();
        loop {
            if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
                nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
            }
        }
    }
}
