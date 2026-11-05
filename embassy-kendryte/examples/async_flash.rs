//! Read-only SPI3 flash DMA diagnostic. No WREN, program, erase or unlock.
//! Recovery may send WRDI, which only clears the volatile write-enable latch.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for K210");
}
#[cfg(target_arch = "riscv64")]
#[path = "support/startup_wifi.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/trap.rs"]
mod trap;
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.workspace")]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
mod hardware {
    use core::{
        fmt::Write,
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_kendryte::{
        Executor,
        hal::{
            self,
            clint::Clint,
            clock::{Clocks, Hertz},
            delay::Delay,
            dma::Dma,
            flash::{Flash, Spi3},
            interrupt::{self, Cause, Machine, Plic, Source},
            io::Io,
            pac,
            serial::Serial,
        },
    };
    use embassy_time::{Duration, Instant, Timer, with_timeout};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    unsafe impl interrupt::Binding<hal::dma::InterruptHandler> for Irqs {}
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
                while let Some(c) = p.claim().unwrap() {
                    match c.source().id() {
                        27 | 28 => hal::dma::InterruptHandler::on_interrupt(),
                        _ => panic!("IRQ"),
                    };
                    c.complete();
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
    fn irq(on: bool) {
        interrupt::free(|| {
            let p = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
            if on {
                p.enable(Source::new(28).unwrap())
            } else {
                p.disable(Source::new(28).unwrap())
            }
        });
    }
    fn stopped() {
        assert_eq!(unsafe { (&*pac::DMAC::ptr()).chen.read().bits() } & 3, 0);
        let r = unsafe { &*pac::SPI3::ptr() };
        assert_eq!(r.ser.read().bits(), 0);
        assert_eq!(r.ssienr.read().bits(), 0);
        assert_eq!(r.dmacr.read().bits(), 0);
    }
    fn hash(mut h: u32, b: &[u8]) -> u32 {
        for &x in b {
            h = (h ^ u32::from(x)).wrapping_mul(16777619);
        }
        h
    }
    #[embassy_kendryte::task]
    async fn run(
        regs: pac::SPI3,
        clocks: &'static Clocks,
        dma: Dma<'static, 'static>,
        mut uart: Serial<'static, 'static>,
    ) {
        let mut dma = dma.into_async(Irqs);
        // SAFETY: SRAM startup and parked hart 1, with no XIP memory access.
        let mut bus = unsafe { Spi3::new(regs, clocks, 1_000_000) }.unwrap();
        let mut flash = Flash::new(bus, Delay::new(clocks));
        let info = flash.init().unwrap();
        let mut reference = [0; 4096];
        flash.read(0, &mut reference).unwrap();
        assert!(reference.iter().any(|&b| b != 0xff));
        assert!(reference.iter().any(|&b| b != 0));
        let mut sfdp_ref = [0; 16];
        flash.read_sfdp(0, &mut sfdp_ref).unwrap();
        writeln!(
            uart,
            "PASS ASYNC FLASH identify jedec={:02x?} capacity={} SFDP={}\r",
            info.jedec_id,
            info.capacity,
            &sfdp_ref[..4] == b"SFDP"
        )
        .unwrap();
        (bus, _) = flash.release();
        let mut sample = [0xcc; 4096];
        for hz in [1_000_000, 10_000_000, 25_000_000] {
            bus.configure(hz).unwrap();
            let actual = bus.frequency();
            let start_irq = hal::dma::interrupt_count();
            let before = BEATS.load(Ordering::Relaxed);
            let mut async_bus = bus.into_async(&mut dma);
            // Read-status clocks only: TX DMA up to a whole page command's
            // length, without any array-writing opcode or WREN.
            let dummy = [0xff; 256];
            for n in [0, 1, 15, 31, 32, 33, 255, 256] {
                with_timeout(
                    Duration::from_secs(2),
                    hal::flash::AsyncBus::command(
                        &mut async_bus,
                        &[0x05, 0xff, 0xff, 0xff],
                        &dummy[..n],
                        &mut [],
                    ),
                )
                .await
                .unwrap()
                .unwrap();
                stopped();
            }
            let mut flash = Flash::new_async(async_bus, embassy_time::Delay);
            assert_eq!(
                with_timeout(Duration::from_secs(2), flash.init())
                    .await
                    .unwrap()
                    .unwrap(),
                info
            );
            for &(a, n) in &[
                (0, 1),
                (1, 3),
                (15, 17),
                (31, 33),
                (253, 7),
                (511, 513),
                (1023, 1025),
                (0, 4096),
            ] {
                sample.fill(0xcc);
                with_timeout(Duration::from_secs(2), flash.read(a, &mut sample[..n]))
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(&sample[..n], &reference[a as usize..a as usize + n]);
                assert!(sample[n..].iter().all(|&b| b == 0xcc));
            }
            let mut sf = [0; 16];
            with_timeout(Duration::from_secs(2), flash.read_sfdp(0, &mut sf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(sf, sfdp_ref);
            sample.fill(0xcc);
            assert!(
                with_timeout(Duration::from_micros(100), flash.read(0, &mut sample))
                    .await
                    .is_err()
            );
            assert_eq!(sample, [0xcc; 4096]);
            assert!(!flash.is_faulted());
            stopped();
            with_timeout(Duration::from_secs(2), flash.read(0, &mut sample))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(sample, reference);
            irq(false);
            assert!(
                with_timeout(Duration::from_millis(5), flash.read(0, &mut sample))
                    .await
                    .is_err()
            );
            stopped();
            irq(true);
            with_timeout(Duration::from_secs(2), flash.recover())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(flash.status().await.unwrap() & 3, 0);
            with_timeout(Duration::from_secs(2), flash.read(0, &mut sample))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(sample, reference);
            with_timeout(
                Duration::from_secs(2),
                flash.read(info.capacity - 4096, &mut sample),
            )
            .await
            .unwrap()
            .unwrap();
            let last = hash(2166136261, &sample);
            with_timeout(
                Duration::from_secs(2),
                flash.read(info.capacity - 4096, &mut sample),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(hash(2166136261, &sample), last);
            assert!(flash.read(info.capacity, &mut [0]).await.is_err());
            flash.read(info.capacity, &mut []).await.unwrap();
            assert!(hal::dma::interrupt_count() > start_irq);
            assert!(BEATS.load(Ordering::Relaxed) > before);
            writeln!(
                uart,
                "PASS ASYNC FLASH boundaries/cancel/IRQ recovery hz={} beats={} irq={}\r",
                actual,
                BEATS.load(Ordering::Relaxed),
                hal::dma::interrupt_count()
            )
            .unwrap();
            let (async_bus, _) = flash.release();
            bus = async_bus.into_blocking();
            stopped();
            let mut blocking = Flash::new(bus, Delay::new(clocks));
            assert_eq!(blocking.init().unwrap(), info);
            blocking.read(0, &mut sample).unwrap();
            assert_eq!(sample, reference);
            (bus, _) = blocking.release();
        }
        writeln!(uart, "PASS ASYNC FLASH Blocking/Async reuse\r").unwrap();
        let actual = bus.frequency();
        let mut flash = Flash::new_async(bus.into_async(&mut dma), embassy_time::Delay);
        flash.init().await.unwrap();
        let mut expected = 2166136261;
        for a in (0..1024 * 1024).step_by(1024) {
            flash.read(a, &mut sample[..1024]).await.unwrap();
            expected = hash(expected, &sample[..1024]);
        }
        let mut pass = 0;
        loop {
            let before = BEATS.load(Ordering::Relaxed);
            let start = Instant::now();
            let mut digest = 2166136261;
            for a in (0..1024 * 1024).step_by(4096) {
                with_timeout(Duration::from_secs(2), flash.read(a, &mut sample))
                    .await
                    .unwrap()
                    .unwrap();
                digest = hash(digest, &sample);
            }
            let us = start.elapsed().as_micros();
            assert_eq!(digest, expected);
            assert!(BEATS.load(Ordering::Relaxed) > before + 10);
            pass += 1;
            writeln!(
                uart,
                "FLASH live pass={} bytes={} kib_s={} us={} hz={} beats={} irq={}\r",
                pass,
                1024 * 1024,
                1024u64 * 1_000_000 / us,
                us,
                actual,
                BEATS.load(Ordering::Relaxed),
                hal::dma::interrupt_count()
            )
            .unwrap();
            if pass == 1 {
                writeln!(uart,"PASS ASYNC FLASH 1MiB integrity/timers\r\nREADY echo: read-only flash DMA running\r").unwrap();
            }
            for _ in 0..128 {
                if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
                    uart.write_all(&[b]);
                } else {
                    break;
                }
            }
            Timer::after_millis(100).await;
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("uart"));
        let dma = Dma::new(
            p.DMAC,
            unsafe { &mut *core::ptr::addr_of_mut!(super::WORKSPACE) },
            clocks,
        )
        .unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        for n in [27, 28] {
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
            s.spawn(run(p.SPI3, clocks, dma, uart).unwrap());
        });
    }
}
