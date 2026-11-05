//! GPIOHS input-tie IRQ loopback and interrupt-driven I2C camera-register tests.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}
#[cfg(target_arch = "riscv64")]
#[path = "support/startup_wifi.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/trap.rs"]
mod trap;
#[cfg(target_arch = "riscv64")]
mod hardware {
    use core::{
        fmt::Write,
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_futures::join::join;
    use embassy_kendryte::{
        Executor,
        hal::{
            self,
            clint::Clint,
            clock::{Clocks, Hertz},
            gpio::{Input, Pin},
            i2c::{I2c, Instance},
            interrupt::{self, Cause, Machine, Plic, Source},
            io::{Io, Pull},
            mode::Async,
            pac,
            serial::Serial,
        },
    };
    use embassy_time::{Duration, Timer, with_timeout};
    use embedded_hal_async::{digital::Wait, i2c::I2c as _};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    unsafe impl interrupt::Binding<hal::gpio::InterruptHandler<2>> for Irqs {}
    unsafe impl interrupt::Binding<hal::i2c::InterruptHandler<pac::I2C0>> for Irqs {}
    unsafe impl interrupt::Binding<hal::i2c::InterruptHandler<pac::I2C1>> for Irqs {}
    unsafe impl interrupt::Binding<hal::i2c::InterruptHandler<pac::I2C2>> for Irqs {}
    unsafe extern "C" {
        fn hal_trap_entry();
    }
    #[unsafe(no_mangle)]
    extern "C" fn hal_machine_trap(cause: usize, _: usize, _: usize) {
        match interrupt::decode_cause(cause) {
            #[cfg(feature = "dual-hart")]
            Cause::Software => embassy_kendryte::on_software_interrupt(),
            Cause::Timer => embassy_kendryte::on_timer_interrupt(),
            Cause::External => {
                let p = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
                while let Some(claim) = p.claim().unwrap() {
                    match claim.source().id() {
                        36 => hal::gpio::InterruptHandler::<2>::on_interrupt(),
                        8 => hal::i2c::InterruptHandler::<pac::I2C0>::on_interrupt(),
                        9 => hal::i2c::InterruptHandler::<pac::I2C1>::on_interrupt(),
                        10 => hal::i2c::InterruptHandler::<pac::I2C2>::on_interrupt(),
                        _ => panic!("unexpected IRQ"),
                    }
                    claim.complete();
                }
            }
            _ => panic!("trap"),
        }
    }
    #[embassy_kendryte::task]
    async fn heartbeat() {
        loop {
            Timer::after_millis(2).await;
            BEATS.fetch_add(1, Ordering::Relaxed);
        }
    }
    // Test-only FPIOA input injection into the owned GPIOHS2 function. This
    // exercises real GPIO pending flags/PLIC/WFI, without a physical jumper.
    // It does not test the external pad's electrical behavior.
    fn drive(high: bool) {
        critical_section::with(|_| unsafe {
            let r = &*pac::FPIOA::ptr();
            let m = 1 << 26;
            r.tie_val[0].modify(|v, w| w.bits(if high { v.bits() | m } else { v.bits() & !m }));
            r.tie_en[0].modify(|v, w| w.bits(v.bits() | m));
            core::arch::asm!("fence iorw,iorw", options(nostack));
        });
    }
    async fn edge(pin: &mut Pin<'_, '_, Input, Async>, high: bool) {
        let (_, ()) = join(
            async {
                with_timeout(Duration::from_millis(50), async {
                    if high {
                        pin.wait_for_rising_edge().await.unwrap();
                    } else {
                        pin.wait_for_falling_edge().await.unwrap();
                    }
                })
                .await
                .unwrap();
            },
            async {
                Timer::after_micros(100).await;
                drive(high);
            },
        )
        .await;
    }
    async fn gpio_test(io: &'static Io<'static>, uart: &mut Serial<'_, '_>) {
        let mut p = io.gpio::<2, 10>(Pull::Down).unwrap().into_async::<2>(Irqs);
        drive(false);
        Timer::after_millis(1).await;
        with_timeout(Duration::from_millis(10), p.wait_for_low())
            .await
            .unwrap()
            .unwrap();
        let before = BEATS.load(Ordering::Relaxed);
        for _ in 0..200 {
            edge(&mut p, true).await;
            edge(&mut p, false).await;
        }
        join(
            async {
                with_timeout(Duration::from_millis(50), p.wait_for_high())
                    .await
                    .unwrap()
                    .unwrap();
            },
            async {
                Timer::after_millis(2).await;
                drive(true);
            },
        )
        .await;
        join(
            async {
                with_timeout(Duration::from_millis(50), p.wait_for_low())
                    .await
                    .unwrap()
                    .unwrap();
            },
            async {
                Timer::after_millis(2).await;
                drive(false);
            },
        )
        .await;
        join(
            async {
                with_timeout(Duration::from_millis(50), p.wait_for_any_edge())
                    .await
                    .unwrap()
                    .unwrap();
            },
            async {
                Timer::after_millis(2).await;
                drive(true);
            },
        )
        .await;
        assert!(
            with_timeout(Duration::from_millis(2), p.wait_for_rising_edge())
                .await
                .is_err()
        );
        // A cancelled edge wait must mask/clear all sources, allowing reuse.
        let r = unsafe { &*pac::GPIOHS::ptr() };
        let m = 1 << 2;
        assert_eq!(
            (r.rise_ie.read().bits()
                | r.fall_ie.read().bits()
                | r.high_ie.read().bits()
                | r.low_ie.read().bits())
                & m,
            0
        );
        drive(false);
        Timer::after_millis(1).await;
        edge(&mut p, true).await;
        assert!(BEATS.load(Ordering::Relaxed) > before);
        let irq = hal::gpio::interrupt_count(2);
        assert!(irq >= 404);
        drop(p.into_blocking());
        let p = io.gpio::<2, 10>(Pull::Down).unwrap().into_async::<2>(Irqs);
        drop(p);
        assert_eq!(r.input_en.read().bits() & m, 0);
        writeln!(
            uart,
            "PASS ASYNC GPIO levels/edges/400 IRQ transitions/cancel/reclaim irq={} beats={}\r",
            irq,
            BEATS.load(Ordering::Relaxed)
        )
        .unwrap();
    }
    async fn i2c_test<P: Instance>(
        mut bus: I2c<'static, 'static, P, Async, embassy_time::Delay>,
        uart: &mut Serial<'_, '_>,
    ) {
        bus.write(0x21, &[0xfe, 0]).await.unwrap();
        let mut id = [0];
        bus.write(0x21, &[0xf0]).await.unwrap();
        bus.read(0x21, &mut id).await.unwrap();
        assert_eq!(id, [0x9d]);
        let before = BEATS.load(Ordering::Relaxed);
        for n in 0..500 {
            bus.write_read(0x21, &[0xf0], &mut id).await.unwrap();
            assert_eq!(id, [0x9d]);
            if n % 50 == 0 {
                let mut block = [0; 33];
                bus.write_read(0x21, &[0xf0], &mut block).await.unwrap();
                assert_eq!(block[0], 0x9d);
            }
        }
        assert!(BEATS.load(Ordering::Relaxed) > before);
        assert_eq!(
            bus.read(0x7f, &mut id).await,
            Err(hal::i2c::Error::AddressNack)
        );
        assert_eq!(bus.read(0x21, &mut id).await, Err(hal::i2c::Error::Faulted));
        bus.recover().unwrap();
        bus.write_read(0x21, &[0xf0], &mut id).await.unwrap();
        assert_eq!(id, [0x9d]);
        let mut long = [0xcc; 511];
        bus.write_read(0x21, &[0xf0], &mut long).await.unwrap();
        assert_eq!(long[0], 0x9d);
        long.fill(0xcc);
        assert!(
            with_timeout(
                Duration::from_micros(1),
                bus.write_read(0x21, &[0xf0], &mut long)
            )
            .await
            .is_err()
        );
        assert!(long.iter().all(|&v| v == 0xcc));
        assert_eq!(
            bus.write(0x21, &[0xf0]).await,
            Err(hal::i2c::Error::Faulted)
        );
        bus.recover().unwrap();
        bus.set_timeout_us(1).unwrap();
        assert_eq!(
            bus.write_read(0x21, &[0xf0], &mut long).await,
            Err(hal::i2c::Error::Timeout)
        );
        bus.recover().unwrap();
        bus.set_timeout_us(100000).unwrap();
        bus.write_read(0x21, &[0xf0], &mut id).await.unwrap();
        assert_eq!(id, [0x9d]);
        let mut too_long = [0; 513];
        assert_eq!(
            bus.read(0x21, &mut too_long).await,
            Err(hal::i2c::Error::TooLong)
        );
        bus.write_read(0x21, &[0xf0], &mut id).await.unwrap();
        assert_eq!(id, [0x9d]);
        let irq = hal::i2c::interrupt_count::<P>();
        assert!(irq > 500);
        writeln!(uart,"PASS ASYNC I2C{} hz={} sensor=9d repeat=500 FIFO33/MAX512 NACK/cancel/timeout/recovery irq={} beats={}\r",P::INDEX,bus.frequency(),irq,BEATS.load(Ordering::Relaxed)).unwrap();
    }
    #[embassy_kendryte::task]
    async fn run(
        peripherals: (pac::I2C0, pac::I2C1, pac::I2C2),
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        mut uart: Serial<'static, 'static>,
    ) {
        gpio_test(io, &mut uart).await;
        let (a, b, c) = peripherals;
        i2c_test(
            I2c::new(a, io, clocks, 41, 40, 100000)
                .unwrap()
                .into_async(embassy_time::Delay, Irqs),
            &mut uart,
        )
        .await;
        i2c_test(
            I2c::new(b, io, clocks, 41, 40, 400000)
                .unwrap()
                .into_async(embassy_time::Delay, Irqs),
            &mut uart,
        )
        .await;
        i2c_test(
            I2c::new(c, io, clocks, 41, 40, 100000)
                .unwrap()
                .into_async(embassy_time::Delay, Irqs),
            &mut uart,
        )
        .await;
        writeln!(uart, "READY echo: async GPIO/I2C tests complete\r").unwrap();
        loop {
            Timer::after_millis(1).await;
            for _ in 0..32 {
                match embedded_hal_nb::serial::Read::read(&mut uart) {
                    Ok(b) => uart.write_all(&[b]),
                    Err(_) => break,
                }
            }
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let apb_div = u32::from(p.SYSCTL.clk_sel0.read().apb1_clk_sel().bits()) + 1;
        unsafe {
            p.SYSCTL
                .clk_en_cent
                .modify(|_, w| w.apb1_clk_en().set_bit());
            p.SYSCTL.clk_en_peri.modify(|_, w| w.dvp_clk_en().set_bit());
            p.SYSCTL
                .power_sel
                .modify(|_, w| w.power_mode_sel6().set_bit().power_mode_sel7().set_bit());
            for (pad, f) in [(42, 133), (44, 134), (46, 132)] {
                p.FPIOA.io[pad].write(|w| w.bits(0x1f00 | f));
            }
        }
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26000000)).unwrap());
        // Same board-specific camera power/reset sequence as the blocking bus test.
        let divider = ((clocks.cpu().0 / apb_div) / 48000000).clamp(1, 256);
        unsafe {
            p.DVP.cmos_cfg.write(|w| w.bits((divider - 1) | 0x01010100));
        }
        let mut d = hal::delay::Delay::new(clocks);
        use embedded_hal::delay::DelayNs;
        d.delay_ms(20);
        unsafe {
            p.DVP.cmos_cfg.modify(|r, w| w.bits(r.bits() & !(1 << 24)));
        }
        d.delay_ms(20);
        unsafe {
            p.DVP.cmos_cfg.modify(|r, w| w.bits(r.bits() & !(1 << 16)));
        }
        d.delay_ms(30);
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("console"));
        writeln!(uart, "\r\nK210 ASYNC GPIO/I2C\r").unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        for n in [8, 9, 10, 36] {
            let s = Source::new(n).unwrap();
            plic.set_priority(s, 3).unwrap();
            plic.enable(s);
        }
        unsafe {
            PLIC = Some(plic);
            embassy_kendryte::init(Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|s| {
            s.spawn(heartbeat().unwrap());
            s.spawn(run((p.I2C0, p.I2C1, p.I2C2), clocks, io, uart).unwrap());
        });
    }
}
