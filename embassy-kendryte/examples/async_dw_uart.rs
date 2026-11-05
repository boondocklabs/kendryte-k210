//! Buffered DW UART1/2/3 binary internal-loopback tests. SRAM only.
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
            interrupt::{self, Cause, Machine, Plic, Source},
            io::Io,
            pac,
            serial::Serial,
            uart::{Instance, Uart},
        },
    };
    use embassy_time::{Duration, Timer, with_timeout};
    use embedded_hal_nb::nb;
    use embedded_io_async::{Read as _, Write as _};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    unsafe impl interrupt::Binding<hal::uart::InterruptHandler<pac::UART1>> for Irqs {}
    unsafe impl interrupt::Binding<hal::uart::InterruptHandler<pac::UART2>> for Irqs {}
    unsafe impl interrupt::Binding<hal::uart::InterruptHandler<pac::UART3>> for Irqs {}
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
                        11 => hal::uart::InterruptHandler::<pac::UART1>::on_interrupt(),
                        12 => hal::uart::InterruptHandler::<pac::UART2>::on_interrupt(),
                        13 => hal::uart::InterruptHandler::<pac::UART3>::on_interrupt(),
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
    async fn test<P: Instance>(mut uart: Uart<'static, 'static, P>, console: &mut Serial<'_, '_>)
    where
        Irqs: interrupt::Binding<hal::uart::InterruptHandler<P>>,
    {
        for rate in [115200, 460800, 921600] {
            let actual = nb::block!(uart.set_baud(rate)).unwrap();
            uart.set_loopback(true);
            let mut port = uart.into_async(embassy_time::Delay, Irqs);
            let before = BEATS.load(Ordering::Relaxed);
            let mut pattern = [0u8; 4097];
            let mut received = [0u8; 4097];
            {
                let (mut rx, mut tx) = port.split();
                assert_eq!(rx.read(&mut []).await.unwrap(), 0);
                assert_eq!(tx.write(&[]).await.unwrap(), 0);
                assert!(
                    with_timeout(Duration::from_millis(2), rx.read(&mut received[..1]))
                        .await
                        .is_err()
                );
                for cycle in 0..4 {
                    for (n, b) in pattern.iter_mut().enumerate() {
                        *b = match cycle {
                            0 => n as u8,
                            1 => (n.wrapping_mul(73) ^ (n >> 3)) as u8,
                            2 => 0,
                            _ => 255,
                        };
                    }
                    with_timeout(Duration::from_secs(5), async {
                        let (r, t) = join(rx.read_exact(&mut received), async {
                            tx.write_all(&pattern).await.unwrap();
                            tx.flush().await.unwrap();
                        })
                        .await;
                        r.unwrap();
                        t
                    })
                    .await
                    .unwrap();
                    assert_eq!(received, pattern);
                }
                // A single Write accepts a bounded prefix. Cancellation while
                // the queue is full must not consume the unaccepted suffix.
                // Mask IRQs only while priming and cancelling a Pending write.
                let mut small = [0u8; hal::uart::TX_CAPACITY];
                for (n, b) in small.iter_mut().enumerate() {
                    *b = n as u8;
                }
                core::future::poll_fn(|cx| {
                    critical_section::with(|_| {
                        {
                            let mut first = core::pin::pin!(tx.write(&small));
                            assert!(matches!(
                                core::future::Future::poll(first.as_mut(), cx),
                                core::task::Poll::Ready(Ok(hal::uart::TX_CAPACITY))
                            ));
                        }
                        let mut blocked = core::pin::pin!(tx.write(&[0xee]));
                        assert!(core::future::Future::poll(blocked.as_mut(), cx).is_pending());
                        // Drop the pending write before interrupts resume.
                    });
                    core::task::Poll::Ready(())
                })
                .await;

                // Drain accepted bytes after the isolated write test.
                with_timeout(Duration::from_secs(2), async {
                    join(rx.read_exact(&mut received[..small.len()]), tx.flush())
                        .await
                        .0
                        .unwrap();
                })
                .await
                .unwrap();
                assert_eq!(received[..small.len()], small);
            }
            let quiet = hal::uart::stats::<P>().interrupts;
            Timer::after_millis(5).await;
            assert_eq!(
                hal::uart::stats::<P>().interrupts,
                quiet,
                "idle TX IRQ storm"
            );
            let stats = hal::uart::stats::<P>();
            assert_eq!(stats.dropped, 0);
            assert_eq!(stats.line_errors, 0);
            assert!(stats.interrupts > 0);
            assert_eq!(stats.received, 16900u32);
            assert!(BEATS.load(Ordering::Relaxed) > before);
            uart = port.into_blocking().await.unwrap();
            writeln!(console,"PASS ASYNC DW UART{} baud={} actual={} binary_bytes=16900 irq={} dropped=0 line_errors=0 beats={}\r",P::INDEX+1,rate,actual,stats.interrupts,BEATS.load(Ordering::Relaxed)).unwrap();
        }
        // Overflow is deliberately induced with no reader. Oldest bytes must
        // survive, new bytes are counted/discarded, and next read reports it.
        nb::block!(uart.set_baud(115200)).unwrap();
        uart.set_loopback(true);
        let mut port = uart.into_async(embassy_time::Delay, Irqs);
        let mut pattern = [0; hal::uart::RX_CAPACITY + 257];
        for (n, b) in pattern.iter_mut().enumerate() {
            *b = n as u8;
        }
        port.write_all(&pattern).await.unwrap();
        port.flush().await.unwrap();
        let mut rx = [0u8; hal::uart::RX_CAPACITY];
        assert_eq!(
            port.read(&mut rx).await,
            Err(hal::uart::Error::BufferOverflow)
        );
        port.read_exact(&mut rx).await.unwrap();
        assert_eq!(rx, pattern[..rx.len()]);
        let stats = hal::uart::stats::<P>();
        assert_eq!(stats.dropped, 257);
        assert_eq!(stats.line_errors, 0);
        port.write_all(&[0x55, 0xaa, 0, 255]).await.unwrap();
        port.flush().await.unwrap();
        port.read_exact(&mut rx[..4]).await.unwrap();
        assert_eq!(rx[..4], [0x55, 0xaa, 0, 255]);
        uart = port.into_blocking().await.unwrap();
        let mut last = [0; 1];
        embedded_hal_nb::serial::Write::write(&mut uart, 0xa5).unwrap();
        last[0] = nb::block!(embedded_hal_nb::serial::Read::read(&mut uart)).unwrap();
        assert_eq!(last, [0xa5]);
        nb::block!(embedded_hal_nb::serial::Write::flush(&mut uart)).unwrap();
        drop(uart);
        writeln!(
            console,
            "PASS ASYNC DW UART{} overflow=257 retained=1024 recovery/mode/drop\r",
            P::INDEX + 1
        )
        .unwrap();
    }
    #[embassy_kendryte::task]
    async fn run(
        peripherals: (pac::UART1, pac::UART2, pac::UART3),
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        mut console: Serial<'static, 'static>,
    ) {
        let (a, b, c) = peripherals;
        // Reuse neutral IO10/11 after dropping each owner. Never touch the
        // M1W's fixed IO6/7/8 Wi-Fi wiring or console IO4/5.
        test(
            Uart::new(a, io, clocks, 10, 11, 115200).unwrap(),
            &mut console,
        )
        .await;
        test(
            Uart::new(b, io, clocks, 10, 11, 115200).unwrap(),
            &mut console,
        )
        .await;
        test(
            Uart::new(c, io, clocks, 10, 11, 115200).unwrap(),
            &mut console,
        )
        .await;
        writeln!(console, "READY echo: async UART1/2/3 tests complete\r").unwrap();
        loop {
            Timer::after_millis(1).await;
            for _ in 0..32 {
                match embedded_hal_nb::serial::Read::read(&mut console) {
                    Ok(b) => console.write_all(&[b]),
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
        let mut console =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("console"));
        writeln!(console, "\r\nK210 ASYNC DW UART\r").unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        for n in [11, 12, 13] {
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
            s.spawn(run((p.UART1, p.UART2, p.UART3), clocks, io, console).unwrap());
        });
    }
}
