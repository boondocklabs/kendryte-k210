//! SPI0/1 DMA loopback and GC0328 DVP IRQ capture with a live LCD preview.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/startup.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/trap.rs"]
mod trap;
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.workspace")]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.camera")]
static mut FRAME: kendryte_k210::camera::FrameBuffer = kendryte_k210::camera::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
mod hardware {
    use core::{
        fmt::Write as _,
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_kendryte::{
        Executor,
        hal::{
            self,
            camera::Camera,
            clock::{Clocks, Hertz},
            delay::Delay,
            dma::Dma,
            gpio::{Output, Pin},
            interrupt::{self, Cause, Machine, Plic, Source},
            io::{Io, Pull},
            lcd::{Lcd, MaixDockBus, SharedDataBus},
            mode::Async,
            pac,
            serial::Serial,
            spi::{self, Config, Instance, Pins, Spi},
        },
    };
    use embassy_time::{Duration, Timer, with_timeout};
    use embedded_hal::digital::{OutputPin, PinState, StatefulOutputPin};
    use embedded_hal_async::spi::{SpiBus as _, SpiDevice as _};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    // SAFETY: the dispatcher below handles DVP24 and DMA27/28, installed before MIE.
    unsafe impl interrupt::Binding<hal::dma::InterruptHandler> for Irqs {}
    unsafe impl interrupt::Binding<hal::camera::InterruptHandler> for Irqs {}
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
                // SAFETY: only the non-nesting dispatcher accesses this owner.
                let plic = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
                while let Some(claim) = plic.claim().unwrap() {
                    match claim.source().id() {
                        24 => hal::camera::InterruptHandler::on_interrupt(),
                        27 | 28 => hal::dma::InterruptHandler::on_interrupt(),
                        _ => panic!("unexpected source"),
                    }
                    claim.complete();
                }
            }
            _ => panic!("unexpected trap"),
        }
    }
    #[embassy_kendryte::task]
    async fn heartbeat(mut led: Pin<'static, 'static, Output>) {
        loop {
            Timer::after_millis(2).await;
            let n = BEATS.fetch_add(1, Ordering::Relaxed);
            if n.is_multiple_of(250) {
                led.set_low().unwrap();
            }
            if n % 250 == 125 {
                led.set_high().unwrap();
            }
        }
    }
    async fn test_spi<P: Instance>(s: &mut Spi<'_, '_, P, Async>, uart: &mut Serial<'_, '_>) {
        s.set_loopback(true);
        let mut pattern = [0u8; 1025];
        for (i, b) in pattern.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(73).wrapping_add(19);
        }
        let mut rx = [0u8; 1025];
        for mode in [
            embedded_hal::spi::MODE_0,
            embedded_hal::spi::MODE_1,
            embedded_hal::spi::MODE_2,
            embedded_hal::spi::MODE_3,
        ] {
            for rate in [100_000, 1_000_000, 10_000_000, 25_000_000] {
                s.configure(Config {
                    frequency: rate,
                    mode,
                })
                .unwrap();
                for n in [
                    0, 1, 3, 15, 16, 17, 31, 32, 33, 511, 512, 513, 514, 1024, 1025,
                ] {
                    with_timeout(
                        Duration::from_secs(2),
                        s.transfer(&mut rx[..n], &pattern[..n]),
                    )
                    .await
                    .unwrap()
                    .unwrap();
                    assert_eq!(rx[..n], pattern[..n]);
                }
                s.transfer_in_place(&mut rx).await.unwrap();
                assert_eq!(rx, pattern);
            }
        }
        for n in [1, 7, 16, 17, 514, 1024, 1025] {
            s.read(&mut rx[..n]).await.unwrap();
            assert!(rx[..n].iter().all(|&b| b == 0xff));
            s.write(&pattern[..n]).await.unwrap();
        }
        s.transfer(&mut rx[..16], &pattern[..7]).await.unwrap();
        assert_eq!(rx[..7], pattern[..7]);
        assert!(rx[7..16].iter().all(|&b| b == 0xff));
        s.transfer(&mut rx[..7], &pattern[..16]).await.unwrap();
        assert_eq!(rx[..7], pattern[..7]);
        s.configure(Config {
            frequency: 10_000,
            mode: embedded_hal::spi::MODE_0,
        })
        .unwrap();
        assert!(
            with_timeout(
                Duration::from_millis(1),
                s.transfer(&mut rx[..16], &pattern[..16])
            )
            .await
            .is_err()
        );
        assert_eq!(unsafe { (&*pac::DMAC::ptr()).chen.read().bits() } & 3, 0);
        s.configure(Config {
            frequency: 10_000_000,
            mode: embedded_hal::spi::MODE_0,
        })
        .unwrap();
        s.transfer(&mut rx[..16], &pattern[..16]).await.unwrap();
        assert_eq!(rx[..16], pattern[..16]);
        s.read(&mut rx[..17]).await.unwrap();
        assert!(rx[..17].iter().all(|&b| b == 0xff));
        s.write(&pattern[..33]).await.unwrap();
        s.transfer(&mut rx[..33], &pattern[..7]).await.unwrap();
        assert_eq!(rx[..7], pattern[..7]);
        assert!(rx[7..33].iter().all(|&b| b == 0xff));
        s.transfer(&mut rx[..7], &pattern[..33]).await.unwrap();
        assert_eq!(rx[..7], pattern[..7]);
        s.configure(Config {
            frequency: 10_000,
            mode: embedded_hal::spi::MODE_0,
        })
        .unwrap();
        rx.fill(0xcc);
        let result = with_timeout(Duration::from_millis(1), s.transfer(&mut rx, &pattern)).await;
        assert!(result.is_err());
        assert!(rx.iter().all(|&b| b == 0xcc));
        // SAFETY: diagnostic read of the owned controller, before any operation
        // that could mask a missing cancellation cleanup. No register is written.
        assert_eq!(unsafe { (&*pac::DMAC::ptr()).chen.read().bits() } & 3, 0);
        s.configure(Config::default()).unwrap();
        s.transfer(&mut rx[..3], &[1, 2, 3]).await.unwrap();
        assert_eq!(rx[..3], [1, 2, 3]);
        writeln!(
            uart,
            "PASS ASYNC SPI{} DMA modes/rates/tails/cancel/recovery irq={}\r",
            P::INDEX,
            hal::dma::interrupt_count()
        )
        .unwrap();
    }
    #[embassy_kendryte::task]
    async fn run(
        peripherals: (pac::SPI0, pac::SPI1, pac::DVP, pac::I2C2),
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        mut uart: Serial<'static, 'static>,
        dma: Dma<'static, 'static>,
    ) {
        let (spi0, spi1, dvp, i2c) = peripherals;
        let mut dma = dma.into_async(Irqs);
        let pins = Pins {
            sck: 10,
            mosi: 11,
            miso: 15,
        };
        let blocking = Spi::new_with_dvp(spi0, dvp, io, clocks, pins, Config::default()).unwrap();
        let (spi0, dvp) = {
            let mut spi = blocking.into_async(&mut dma);
            let before = BEATS.load(Ordering::Relaxed);
            test_spi(&mut spi, &mut uart).await;
            assert!(BEATS.load(Ordering::Relaxed) > before);
            spi.release()
        };
        let blocking = Spi::new(spi1, io, clocks, pins, Config::default()).unwrap();
        {
            let mut spi = blocking.into_async(&mut dma);
            test_spi(&mut spi, &mut uart).await;
            let cs = io
                .gpio::<1, 16>(Pull::Floating)
                .unwrap()
                .into_output(PinState::High);
            spi.configure(Config {
                frequency: 10_000,
                mode: embedded_hal::spi::MODE_0,
            })
            .unwrap();
            let mut device = spi::Device::new(spi, cs, embassy_time::Delay).unwrap();
            let data = [0xa5; 1025];
            let mut ops = [embedded_hal_async::spi::Operation::Write(&data)];
            assert!(
                with_timeout(Duration::from_millis(1), device.transaction(&mut ops))
                    .await
                    .is_err()
            );
            let (mut spi, mut cs, _) = device.release();
            assert!(cs.is_set_high().unwrap());
            spi.configure(Config::default()).unwrap();
            let mut rx = [0; 3];
            spi.transfer(&mut rx, &[7, 8, 9]).await.unwrap();
            assert_eq!(rx, [7, 8, 9]);
            writeln!(uart, "PASS ASYNC SPI device CS cancellation\r").unwrap();
        }
        let mut dma = dma.into_blocking();
        // Sensor configuration is a blocking startup phase; frame acquisition
        // below is interrupt-driven. SPI0 is now reused by the known LCD bus.
        writeln!(uart, "ASYNC initializing GC0328 and LCD\r").unwrap();
        let data = SharedDataBus::new(dvp.unwrap());
        let bus = MaixDockBus::new_shared(spi0, &data, io, clocks, 10_000_000).unwrap();
        let mut delay = Delay::new(clocks);
        let mut lcd = Lcd::new(bus, &mut delay).unwrap();
        let frame = unsafe { &mut *core::ptr::addr_of_mut!(super::FRAME) };
        let mut camera = Camera::new_gc0328(&data, i2c, io, clocks, frame, &mut delay)
            .unwrap()
            .into_async(Irqs)
            .unwrap();
        assert!(
            with_timeout(Duration::from_millis(1), camera.capture())
                .await
                .is_err()
        );
        writeln!(uart, "PASS ASYNC DVP pending capture cancellation\r").unwrap();
        let mut frames = 0u32;
        loop {
            let before = BEATS.load(Ordering::Relaxed);
            let frame = with_timeout(Duration::from_secs(2), camera.capture())
                .await
                .unwrap()
                .unwrap();
            let mut hash = 2166136261u32;
            for pixel in frame.pixels().step_by(97) {
                hash = (hash ^ u32::from(pixel)).wrapping_mul(16777619);
            }
            assert_ne!(hash, 0);
            lcd.blit_words_dma(0, 0, 320, 240, frame.packed_words(), &mut dma)
                .unwrap();
            frames += 1;
            if frames.is_multiple_of(8) {
                writeln!(
                    uart,
                    "ASYNC CAMERA frame={} hash={:08x} dvp={:?} beats={}\r",
                    frames,
                    hash,
                    hal::camera::interrupt_counts(),
                    BEATS.load(Ordering::Relaxed)
                )
                .unwrap();
            }
            if frames == 8 {
                assert!(BEATS.load(Ordering::Relaxed) > before);
                writeln!(uart, "PASS ASYNC DVP frame DMA and LCD preview\r\nREADY echo: async SPI/DVP validated\r").unwrap();
            }
            while let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
                uart.write_all(&[b]);
            }
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("uart"));
        writeln!(uart, "\r\nK210 ASYNC SPI/DVP TEST\r").unwrap();
        let led = io
            .gpio::<0, 12>(Pull::Floating)
            .unwrap()
            .into_output(PinState::High);
        let workspace = unsafe { &mut *core::ptr::addr_of_mut!(super::WORKSPACE) };
        let dma = Dma::new(p.DMAC, workspace, clocks).unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        for id in [24, 27, 28] {
            let src = Source::new(id).unwrap();
            plic.set_priority(src, 3).unwrap();
            plic.enable(src);
        }
        unsafe {
            *core::ptr::addr_of_mut!(PLIC) = Some(plic);
            embassy_kendryte::init(hal::clint::Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|s| {
            s.spawn(heartbeat(led).unwrap());
            s.spawn(run((p.SPI0, p.SPI1, p.DVP, p.I2C2), clocks, io, uart, dma).unwrap());
        })
    }
}
