//! Async LED, heartbeat and UART tasks; SRAM boot only.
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
mod hardware {
    use core::{
        fmt::Write,
        sync::atomic::{AtomicU32, Ordering},
        task::Poll,
    };
    use embassy_kendryte::{
        Executor,
        hal::{
            clint::Clint,
            clock::{Clocks, Hertz},
            gpio::{Output, Pin},
            interrupt::{self, Cause},
            io::{Io, Pull},
            pac,
            serial::Serial,
        },
    };
    use embassy_time::{Duration, Instant, Ticker, Timer};
    use embedded_hal::digital::{OutputPin, PinState};
    use static_cell::StaticCell;
    static BLINKS: AtomicU32 = AtomicU32::new(0);
    static BEATS: AtomicU32 = AtomicU32::new(0);
    // Non-Sync HAL owners remain on hart 0. StaticCell publishes them once to
    // rust_main; only exclusive task ownership or immutable pin borrows escape.
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    unsafe extern "C" {
        fn hal_trap_entry();
    }

    #[unsafe(no_mangle)]
    extern "C" fn hal_machine_trap(cause: usize, _epc: usize, _value: usize) {
        match interrupt::decode_cause(cause) {
            #[cfg(feature = "dual-hart")]
            Cause::Software => embassy_kendryte::on_software_interrupt(),
            Cause::Timer => embassy_kendryte::on_timer_interrupt(),
            _ => panic!("unhandled trap"),
        }
    }
    #[embassy_kendryte::task]
    async fn blink(mut led: Pin<'static, 'static, Output>) {
        let mut ticker = Ticker::every(Duration::from_millis(250));
        let mut on = false;
        loop {
            ticker.next().await;
            on = !on;
            if on {
                led.set_low().unwrap();
            } else {
                led.set_high().unwrap();
            }
            BLINKS.fetch_add(1, Ordering::Relaxed);
        }
    }
    #[embassy_kendryte::task]
    async fn heartbeat() {
        let mut ticker = Ticker::every(Duration::from_millis(37));
        loop {
            ticker.next().await;
            BEATS.fetch_add(1, Ordering::Relaxed);
        }
    }
    fn cycles() -> u64 {
        let n;
        unsafe {
            core::arch::asm!("rdcycle {}", out(reg) n, options(nomem, nostack));
        }
        n
    }
    #[embassy_kendryte::task]
    async fn console(mut uart: Serial<'static, 'static>, cpu_hz: u32) {
        let mut polls = 0;
        core::future::poll_fn(|cx| {
            polls += 1;
            if polls < 4 {
                cx.waker().wake_by_ref();
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await;
        writeln!(uart, "PASS EMBASSY self-wake polls={}\r", polls).unwrap();
        Timer::at(Instant::from_ticks(0)).await;
        let start = Instant::now();
        let start_cycles = cycles();
        let mut reports = 0u64;
        loop {
            Timer::after_millis(10).await;
            // The console driver is still polling; the surrounding task yields
            // on an Embassy timer rather than blocking the entire executor.
            for _ in 0..64 {
                match embedded_hal_nb::serial::Read::read(&mut uart) {
                    Ok(b) => uart.write_all(&[b]),
                    Err(_) => break,
                }
            }
            let elapsed = Instant::now() - start;
            if elapsed.as_millis() >= (reports + 1) * 1000 {
                reports += 1;
                let ms = elapsed.as_millis();
                let cycle_ms = (cycles() - start_cycles) * 1000 / u64::from(cpu_hz);
                assert!(cycle_ms.abs_diff(ms) <= 20 + ms / 100);
                let blinks = BLINKS.load(Ordering::Relaxed);
                let beats = BEATS.load(Ordering::Relaxed);
                let irqs = embassy_kendryte::timer_interrupt_count();
                let idle = embassy_kendryte::idle_count();
                assert!(blinks >= (reports * 4).saturating_sub(1) as u32);
                assert!(beats >= (reports * 26) as u32);
                assert!(irqs > 0 && idle > 0);
                writeln!(
                    uart,
                    "ASYNC ms={} cycle_ms={} led={} heartbeat={} timer_irq={} idle={}\r",
                    ms, cycle_ms, blinks, beats, irqs, idle
                )
                .unwrap();
                if reports == 3 {
                    writeln!(
                        uart,
                        "PASS EMBASSY concurrent LED/heartbeat/console timers\r"
                    )
                    .unwrap();
                    writeln!(uart, "PASS EMBASSY CLINT clock and WFI wakeups\r").unwrap();
                    writeln!(uart, "READY echo: async blinky continues\r").unwrap();
                }
            }
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("UART"));
        let led = io
            .gpio::<0, 12>(Pull::Floating)
            .unwrap()
            .into_output(PinState::High);
        let clint = Clint::new(p.CLINT, clocks);
        writeln!(
            uart,
            "\r\nK210 EMBASSY ASYNC BLINKY cpu={} clint={} tick_hz=1000000\r",
            clocks.cpu().0,
            clint.frequency().0
        )
        .unwrap();
        // SAFETY: startup parks hart 1, masks MIE and enables FP. The shared
        // adapter preserves integer/FP state and dispatches MTIP above. No
        // other interrupts are enabled and CLINT ownership is transferred.
        unsafe {
            embassy_kendryte::init(clint, hal_trap_entry);
            interrupt::enable_global();
        }
        fn enabled() -> bool {
            let status: usize;
            unsafe {
                core::arch::asm!("csrr {}, mstatus", out(reg) status, options(nomem, nostack));
            }
            status & 8 != 0
        }
        assert!(enabled());
        critical_section::with(|_| {
            assert!(!enabled());
            critical_section::with(|_| assert!(!enabled()));
            assert!(!enabled());
        });
        assert!(enabled());
        writeln!(uart, "PASS EMBASSY nested critical sections\r").unwrap();
        EXECUTOR.init(Executor::new()).run(|spawner| {
            spawner.spawn(blink(led).unwrap());
            spawner.spawn(heartbeat().unwrap());
            spawner.spawn(console(uart, clocks.cpu().0).unwrap());
        })
    }
}
