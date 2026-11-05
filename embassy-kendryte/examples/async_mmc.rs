//! Read-only async SPI-DMA SD/MMC card validation. No write/erase commands.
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
            dma::Dma,
            interrupt::{self, Cause, Machine, Plic, Source},
            io::Io,
            mmc::{self, Card, Config},
            pac,
            serial::Serial,
        },
    };
    use embassy_time::{Duration, Timer, with_timeout};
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
                while let Some(claim) = p.claim().unwrap() {
                    match claim.source().id() {
                        27 | 28 => hal::dma::InterruptHandler::on_interrupt(),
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
    fn quiescent() {
        // Test-only observations of the owned GPIO CS and private DMA channels.
        assert_ne!(
            unsafe { (&*pac::GPIOHS::ptr()).output_val.read().bits() } & (1 << 9),
            0
        );
        assert_eq!(unsafe { (&*pac::DMAC::ptr()).chen.read().bits() } & 3, 0);
    }
    #[embassy_kendryte::task]
    async fn run(
        spi: pac::SPI1,
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        dma: Dma<'static, 'static>,
        mut uart: Serial<'static, 'static>,
    ) {
        let mut dma = dma.into_async(Irqs);
        let mut card = mmc::maix_dock_async(
            spi,
            io,
            clocks,
            &mut dma,
            embassy_time::Delay,
            Config {
                frequency: 25_000_000,
                ..Config::default()
            },
        )
        .unwrap();
        assert!(
            with_timeout(Duration::from_micros(1), card.initialize())
                .await
                .is_err()
        );
        assert!(card.is_faulted());
        quiescent();
        let info = card.initialize().await.unwrap_or_else(|e| {
            writeln!(uart, "FAIL: async MMC init {:?}\r", e).unwrap();
            panic!("card");
        });
        writeln!(
            uart,
            "PASS ASYNC MMC init kind={:?} blocks={} bytes={} protected={}\r",
            info.kind,
            info.blocks,
            info.capacity_bytes(),
            info.write_protected
        )
        .unwrap();
        let mut first = [0; 512];
        let mut repeated = [0; 512];
        card.read_block(0, &mut first).await.unwrap();
        let before = BEATS.load(Ordering::Relaxed);
        let irqs = hal::dma::interrupt_count();
        for _ in 0..64 {
            card.read_block(0, &mut repeated).await.unwrap();
            assert_eq!(first, repeated);
        }
        let mut pair = [[0; 512]; 2];
        card.read_blocks(0, &mut pair).await.unwrap();
        assert_eq!(pair[0], first);
        card.read_block(1, &mut repeated).await.unwrap();
        assert_eq!(pair[1], repeated);
        card.read_block(u32::try_from(info.blocks - 1).unwrap(), &mut repeated)
            .await
            .unwrap();
        assert!(BEATS.load(Ordering::Relaxed) > before);
        assert!(hal::dma::interrupt_count() > irqs);
        quiescent();
        writeln!(
            uart,
            "PASS ASYNC MMC repeated64/consecutive/final-sector CRC DMA irq={} beats={}\r",
            hal::dma::interrupt_count() - irqs,
            BEATS.load(Ordering::Relaxed)
        )
        .unwrap();
        let mut batch = [[0; 512]; 64];
        card.read_blocks(0, &mut batch).await.unwrap();
        for (lba, b) in batch.iter().enumerate() {
            card.read_block(lba as u32, &mut repeated).await.unwrap();
            assert_eq!(b, &repeated);
        }
        // Repeated read-only stress: 8 MiB, every sector CRC checked and every
        // byte compared against independently read CMD17 baselines.
        let mut expected = [[0; 512]; 64];
        expected.copy_from_slice(&batch);
        for _ in 0..256 {
            card.read_blocks(0, &mut batch).await.unwrap();
            assert_eq!(batch, expected);
        }
        writeln!(uart, "PASS ASYNC MMC 25MHz batch64 stress8MiB CRC/exact\r").unwrap();
        let tail = u32::try_from(info.blocks - 64).unwrap();
        card.read_blocks(tail, &mut batch).await.unwrap();
        card.read_block(tail + 63, &mut repeated).await.unwrap();
        assert_eq!(batch[63], repeated);
        assert!(
            with_timeout(Duration::from_micros(200), card.read_blocks(0, &mut batch))
                .await
                .is_err()
        );
        assert!(card.is_faulted());
        quiescent();
        card.initialize().await.unwrap();
        card.read_blocks(0, &mut batch).await.unwrap();
        assert_eq!(batch[0], first);
        writeln!(
            uart,
            "PASS ASYNC MMC CMD18/CMD12 compare64/end/cancel/recovery\r"
        )
        .unwrap();
        if info.blocks <= u64::from(u32::MAX) {
            assert!(matches!(
                card.read_block(info.blocks as u32, &mut repeated).await,
                Err(mmc::Error::OutOfRange)
            ));
        }
        assert!(matches!(
            card.read_blocks(u32::try_from(info.blocks - 1).unwrap(), &mut pair)
                .await,
            Err(mmc::Error::OutOfRange)
        ));
        assert!(!card.is_faulted());
        repeated.fill(0xcc);
        assert!(
            with_timeout(Duration::from_micros(1), card.read_block(0, &mut repeated))
                .await
                .is_err()
        );
        assert!(card.is_faulted());
        assert!(repeated.iter().all(|&b| b == 0xcc));
        quiescent();
        assert!(matches!(
            card.read_block(0, &mut repeated).await,
            Err(mmc::Error::Faulted)
        ));
        card.initialize().await.unwrap();
        card.read_block(0, &mut repeated).await.unwrap();
        assert_eq!(first, repeated);
        writeln!(
            uart,
            "PASS ASYNC MMC cancellation/bounds/CS/DMA/reinitialize\r"
        )
        .unwrap();
        // Deliberately make one 512-byte DMA block slower than its own deadline.
        // No sectors are written in either configuration.
        // Observe the live divider before release(), which intentionally
        // reconfigures the SPI transport to its 400 kHz recovery clock.
        let divider = unsafe { (&*pac::SPI1::ptr()).baudr.read().bits() };
        writeln!(
            uart,
            "PASS ASYNC MMC data baud_divider={} requested_hz=25000000\r",
            divider
        )
        .unwrap();
        assert_eq!(divider, 16); // Dock's 390 MHz SPI source / 16 = 24.375 MHz.
        let (bus, cs, delay) = card.release().unwrap();
        let mut slow = Card::new_async(
            bus,
            cs,
            delay,
            Config {
                frequency: 100000,
                timeout_ms: 5,
                ..Config::default()
            },
        );
        slow.initialize().await.unwrap();
        repeated.fill(0xcc);
        assert!(matches!(
            slow.read_block(0, &mut repeated).await,
            Err(mmc::Error::Timeout)
        ));
        assert!(slow.is_faulted());
        assert!(repeated.iter().all(|&b| b == 0xcc));
        quiescent();
        let (bus, cs, delay) = slow.release().unwrap();
        let mut card = Card::new_async(bus, cs, delay, Config::default());
        card.initialize().await.unwrap();
        card.read_block(0, &mut repeated).await.unwrap();
        assert_eq!(first, repeated);
        quiescent();
        writeln!(uart, "PASS ASYNC MMC stalled-transfer timeout/recovery\r").unwrap();
        writeln!(
            uart,
            "READY echo: async SD/MMC read-only test complete; contents unchanged\r"
        )
        .unwrap();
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
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26000000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("console"));
        writeln!(uart, "\r\nK210 ASYNC MMC READ ONLY\r").unwrap();
        let workspace = unsafe { &mut *core::ptr::addr_of_mut!(super::WORKSPACE) };
        let dma = Dma::new(p.DMAC, workspace, clocks).unwrap();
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
            s.spawn(run(p.SPI1, clocks, io, dma, uart).unwrap());
        });
    }
}
