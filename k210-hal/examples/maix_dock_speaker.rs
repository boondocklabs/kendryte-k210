//! Quiet stereo amplifier diagnostic. Owns I2S1 directly; SRAM boot only.
//! This is a board test, not a general audio-output HAL or async/DMA driver.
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
mod board {
    use core::fmt::Write;
    use embedded_hal::digital::PinState;
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        io::{Io, Pull},
        pac,
        serial::Serial,
    };
    const RATE: u32 = 15_625; // 26 MHz / (2 * 13 * 64)
    fn cycles() -> u64 {
        let n;
        unsafe {
            core::arch::asm!("rdcycle {}", out(reg) n, options(nomem, nostack));
        }
        n
    }
    fn echo(uart: &mut Serial<'_, '_>) {
        if let Ok(b) = embedded_hal_nb::serial::Read::read(uart) {
            uart.write_all(&[b]);
        }
    }
    fn play(
        i: &pac::I2S1,
        uart: &mut Serial<'_, '_>,
        hz: u32,
        channels: u8,
        frames: u32,
        cpu: u32,
        wave: &[i16; 256],
    ) -> u64 {
        let ch = &i.channel[0];
        let start = cycles();
        let mut phase = 0u32;
        let step = ((u64::from(hz) << 32) / u64::from(RATE)) as u32;
        for n in 0..frames {
            while ch.isr.read().bits() & 0x10 == 0 {
                assert!(
                    cycles().wrapping_sub(start) < u64::from(cpu) * 6,
                    "I2S TX timeout"
                );
                echo(uart);
            }
            // 10 ms fade-in/out avoids abrupt waveform discontinuities.
            let ramp = n.min(frames - 1 - n).min(156) as i32;
            let sample = (i32::from(wave[(phase >> 24) as usize]) * ramp / 156) as i16;
            phase = phase.wrapping_add(step);
            unsafe {
                ch.left_rxtx.write(|w| {
                    w.bits(if channels & 1 != 0 {
                        u32::from(sample as u16)
                    } else {
                        0
                    })
                });
                ch.right_rxtx.write(|w| {
                    w.bits(if channels & 2 != 0 {
                        u32::from(sample as u16)
                    } else {
                        0
                    })
                });
            }
            echo(uart);
        }
        assert_eq!(ch.tor.read().bits() & 1, 0, "TX FIFO overrun");
        let ms = cycles().wrapping_sub(start) * 1000 / u64::from(cpu);
        let expected = u64::from(frames) * 1000 / u64::from(RATE);
        assert!(ms.abs_diff(expected) < 100, "unexpected audio clock rate");
        ms
    }
    #[no_mangle]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        // Configure exclusively owned SYSCTL/FPIOA before handing them to HAL.
        // No audio clock sharing: I2S0/APU are unused in this diagnostic.
        unsafe {
            p.SYSCTL.pll2.modify(|_, w| {
                w.ckin_sel()
                    .bits(0)
                    .bypass()
                    .set_bit()
                    .out_en()
                    .set_bit()
                    .pwrd()
                    .set_bit()
                    .reset()
                    .clear_bit()
            });
            p.SYSCTL
                .clk_en_cent
                .modify(|_, w| w.apb0_clk_en().set_bit());
            p.SYSCTL
                .clk_en_peri
                .modify(|_, w| w.i2s1_clk_en().set_bit());
            p.SYSCTL.peri_reset.modify(|_, w| w.i2s1_reset().set_bit());
            for _ in 0..10000 {
                core::hint::spin_loop();
            }
            p.SYSCTL
                .peri_reset
                .modify(|_, w| w.i2s1_reset().clear_bit());
            p.SYSCTL.clk_th3.modify(|_, w| w.i2s1_clk().bits(12));
            p.SYSCTL.peri.modify(|_, w| w.i2s1_clk_bypass().clear_bit());
            // Dock: IO33 WS, IO34 DAC data, IO35 BCK. I2S1 channel 0.
            for (pad, function) in [(33, 100u32), (34, 105), (35, 99)] {
                for route in &p.FPIOA.io {
                    if route.read().bits() & 255 == function {
                        route.write(|w| w.bits(20));
                    }
                }
                p.FPIOA.tie_en[(function / 32) as usize]
                    .modify(|r, w| w.bits(r.bits() & !(1 << (function % 32))));
                p.FPIOA.io[pad].write(|w| w.bits(0x1f00 | function));
            }
        }
        let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
        let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
        let mut uart = Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200)
            .unwrap_or_else(|_| panic!("console"));
        let i = p.I2S1;
        unsafe {
            i.ier.write(|w| w.bits(0));
            i.iter.write(|w| w.bits(0));
            i.irer.write(|w| w.bits(0));
            i.cer.write(|w| w.bits(0));
            for ch in &i.channel {
                ch.rer.write(|w| w.bits(0));
                ch.ter.write(|w| w.bits(0));
                ch.imr.write(|w| w.bits(0x33));
                ch.tff.write(|w| w.bits(1));
                let _ = ch.tor.read();
            }
            i.txffr.write(|w| w.bits(1));
            i.channel[0].tcr.write(|w| w.bits(2)); // 16-bit PCM
            i.channel[0].tfcr.write(|w| w.bits(7));
            // PT8211 uses right-justified, not standard I2S. 32-bit slots.
            i.ccr.write(|w| w.bits((2 << 3) | (2 << 5)));
            i.channel[0].ter.write(|w| w.bits(1));
            i.ier.write(|w| w.bits(1));
            i.iter.write(|w| w.bits(1));
            i.cer.write(|w| w.bits(1));
        }
        let mut wave = [0i16; 256];
        for (n, v) in wave.iter_mut().enumerate() {
            *v = (libm::sinf(n as f32 * core::f32::consts::TAU / 256.0) * 2048.0) as i16;
        }
        writeln!(
            uart,
            "\r\nK210 SPEAKER PT8211/PAM8403 rate={} bits=16 right-justified amplitude=2048\r",
            RATE
        )
        .unwrap();
        {
            for (label, hz, channels) in [("LEFT", 440, 1), ("RIGHT", 880, 2), ("BOTH", 660, 3)] {
                let ms = play(&i, &mut uart, hz, channels, RATE, clocks.cpu().0, &wave);
                writeln!(
                    uart,
                    "PASS SPEAKER {} tone={} frames={} elapsed_ms={} tx_overrun=0\r",
                    label, hz, RATE, ms
                )
                .unwrap();
                play(&i, &mut uart, 0, 0, RATE / 4, clocks.cpu().0, &wave);
            }
            if option_env!("K210_SPEAKER_STOP_CLOCKS") == Some("1") {
                // Send zeros before stopping at this diagnostic boundary.
                play(&i, &mut uart, 0, 0, RATE, clocks.cpu().0, &wave);
                unsafe {
                    i.cer.write(|w| w.bits(0));
                    i.iter.write(|w| w.bits(0));
                    i.channel[0].ter.write(|w| w.bits(0));
                    i.ier.write(|w| w.bits(0));
                    core::arch::asm!("fence iorw, iorw", options(nostack));
                }
                // Replace the raw board-test routes with owned, static-low
                // GPIOs, so neither a floating line nor a stopped high clock
                // can obscure the comparison. Keep these handles alive.
                let _ws = io
                    .gpio::<20, 33>(Pull::Floating)
                    .unwrap()
                    .into_output(PinState::Low);
                let _data = io
                    .gpio::<21, 34>(Pull::Floating)
                    .unwrap()
                    .into_output(PinState::Low);
                let _bck = io
                    .gpio::<22, 35>(Pull::Floating)
                    .unwrap()
                    .into_output(PinState::Low);
                assert_eq!(i.cer.read().bits() & 1, 0);
                assert_eq!(i.iter.read().bits() & 1, 0);
                assert_eq!(i.ier.read().bits() & 1, 0);
                writeln!(
                    uart,
                    "PASS SPEAKER clocks stopped cer=0 iter=0 ier=0 IO33/34/35=GPIO_LOW\r"
                )
                .unwrap();
                writeln!(
                    uart,
                    "READY echo: DAC clocks stopped; DAC and amplifier still powered\r"
                )
                .unwrap();
                loop {
                    echo(&mut uart);
                    core::hint::spin_loop();
                }
            }
            writeln!(
                uart,
                "READY echo: speaker sequence complete; continuous digital silence\r"
            )
            .unwrap();
            loop {
                play(&i, &mut uart, 0, 0, RATE * 4, clocks.cpu().0, &wave);
            }
        }
    }
}
