//! USB UARTHS interrupt-driven async I/O validation; SRAM only.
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
        fmt::Write as _,
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_kendryte::{
        Executor,
        hal::{
            clint::Clint,
            clock::{Clocks, Hertz},
            gpio::{Output, Pin},
            interrupt::{self, Cause, Machine, Plic, Source},
            io::{Io, Pull},
            mode::Async,
            pac,
            serial::{self as uart, Serial},
        },
    };
    use embassy_time::{Delay, Duration, Timer, with_timeout};
    use embedded_hal::digital::{OutputPin, PinState};
    use embedded_io_async::{Read, Write};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BLINKS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    unsafe extern "C" {
        fn hal_trap_entry();
    }
    struct UartIrq;
    // SAFETY: hal_machine_trap routes source 33 to this handler, completes the
    // claim, and is installed before unmasking interrupts below. Hart 1 parks.
    unsafe impl interrupt::Binding<uart::InterruptHandler> for UartIrq {}

    #[unsafe(no_mangle)]
    extern "C" fn hal_machine_trap(cause: usize, _: usize, _: usize) {
        match interrupt::decode_cause(cause) {
            #[cfg(feature = "dual-hart")]
            Cause::Software => embassy_kendryte::on_software_interrupt(),
            Cause::Timer => embassy_kendryte::on_timer_interrupt(),
            Cause::External => {
                // SAFETY: initialized before MEIE/MIE; this ISR is the only
                // accessor thereafter, and traps do not nest.
                let plic = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
                while let Some(claim) = plic.claim().unwrap() {
                    assert_eq!(claim.source().id(), uart::INTERRUPT_ID);
                    uart::InterruptHandler::on_interrupt();
                    claim.complete();
                }
            }
            _ => panic!("unexpected trap"),
        }
    }
    #[embassy_kendryte::task]
    async fn blink(mut led: Pin<'static, 'static, Output>) {
        loop {
            Timer::after_millis(250).await;
            let n = BLINKS.fetch_add(1, Ordering::Relaxed);
            if n & 1 == 0 {
                led.set_low().unwrap();
            } else {
                led.set_high().unwrap();
            }
        }
    }
    #[embassy_kendryte::task]
    async fn server(mut uart: Serial<'static, 'static, Async, Delay>) {
        let (mut rx, mut tx) = uart.split();
        tx.write_all(b"READY ASYNC UART\n").await.unwrap();
        tx.flush().await.unwrap();
        assert_eq!(rx.read(&mut []).await, Ok(0));
        assert_eq!(tx.write(&[]).await, Ok(0));
        let mut buf = [0u8; 4096];
        let mut last_echo = [0u32; 5];
        loop {
            // Synchronize past any loader bytes. Every command starts KUA1.
            let mut matched = 0;
            while matched != 4 {
                let mut b = [0];
                rx.read_exact(&mut b).await.unwrap();
                matched = if b[0] == b"KUA1"[matched] {
                    matched + 1
                } else {
                    usize::from(b[0] == b'K')
                };
            }
            let mut command = [0];
            rx.read_exact(&mut command).await.unwrap();
            match command[0] {
                1 => {
                    let mut len = [0; 2];
                    rx.read_exact(&mut len).await.unwrap();
                    let n = usize::from(u16::from_le_bytes(len));
                    assert!(n <= buf.len());
                    last_echo[4] = 0;
                    let mut received = 0;
                    let result = with_timeout(Duration::from_secs(2), async {
                        while received < n {
                            received += rx.read(&mut buf[received..n]).await.unwrap();
                        }
                    })
                    .await;
                    if result.is_err() {
                        last_echo[4] |= 1;
                        // Diagnostic only: distinguish an unserviced hardware
                        // FIFO from bytes that never arrived. Normal tests fail
                        // if any manual service was needed.
                        uart::InterruptHandler::on_interrupt();
                        let retry = with_timeout(Duration::from_millis(100), async {
                            while received < n {
                                received += rx.read(&mut buf[received..n]).await.unwrap();
                            }
                        })
                        .await;
                        if retry.is_err() {
                            tx.write_all(b"RXER").await.unwrap();
                            for value in [
                                received as u32,
                                uart::stats().received,
                                uart::stats().dropped,
                            ] {
                                tx.write_all(&value.to_le_bytes()).await.unwrap();
                            }
                            continue;
                        }
                    }
                    last_echo[0] = last_echo[0].wrapping_add(1);
                    last_echo[1] = n as u32;
                    last_echo[2] = buf[..n].iter().fold(0x811c9dc5u32, |hash, b| {
                        (hash ^ u32::from(*b)).wrapping_mul(0x01000193)
                    });
                    let before = uart::stats().enqueued;
                    let mut response = [0u8; 4102];
                    response[..4].copy_from_slice(b"DATA");
                    response[4..6].copy_from_slice(&len);
                    response[6..6 + n].copy_from_slice(&buf[..n]);
                    let mut sent = 0;
                    let result = with_timeout(Duration::from_secs(2), async {
                        while sent < n + 6 {
                            sent += tx.write(&response[sent..n + 6]).await.unwrap();
                        }
                    })
                    .await;
                    if result.is_err() {
                        last_echo[4] |= 2;
                        uart::InterruptHandler::on_interrupt();
                        with_timeout(Duration::from_secs(2), async {
                            while sent < n + 6 {
                                sent += tx.write(&response[sent..n + 6]).await.unwrap();
                            }
                        })
                        .await
                        .unwrap();
                    }
                    last_echo[3] = uart::stats().enqueued.wrapping_sub(before);
                }
                2 => {
                    tx.write_all(b"PAUSE\n").await.unwrap();
                    tx.flush().await.unwrap();
                    let before = uart::stats().received;
                    Timer::after_millis(200).await;
                    assert!(uart::stats().received.wrapping_sub(before) >= 768);
                    rx.read_exact(&mut buf[..768]).await.unwrap();
                    tx.write_all(b"BUFFERED").await.unwrap();
                    tx.write_all(&buf[..768]).await.unwrap();
                }
                3 => {
                    tx.write_all(b"FLOOD\n").await.unwrap();
                    tx.flush().await.unwrap();
                    Timer::after_millis(250).await;
                    assert_eq!(rx.read(&mut buf[..1]).await, Err(uart::Error::Overflow));
                    rx.read_exact(&mut buf[..1024]).await.unwrap();
                    for (i, &b) in buf[..1024].iter().enumerate() {
                        assert_eq!(b, i as u8);
                    }
                    tx.write_all(b"OVERFLOW OK\n").await.unwrap();
                }
                4 => {
                    assert!(
                        with_timeout(Duration::from_millis(30), rx.read(&mut buf[..1]))
                            .await
                            .is_err()
                    );
                    tx.write_all(b"CANCEL OK\n").await.unwrap();
                }
                5 => {
                    let s = uart::stats();
                    tx.write_all(b"STATS").await.unwrap();
                    for value in [
                        s.interrupts,
                        s.received,
                        s.dropped,
                        s.tx_wakes,
                        BLINKS.load(Ordering::Relaxed),
                        embassy_kendryte::idle_count(),
                    ] {
                        tx.write_all(&value.to_le_bytes()).await.unwrap();
                    }
                }
                8 => {
                    tx.write_all(b"TRACE").await.unwrap();
                    for value in last_echo {
                        tx.write_all(&value.to_le_bytes()).await.unwrap();
                    }
                }
                6 => {
                    // Poll each write once. Completed prefixes are accounted
                    // for; drop the first pending future while TX FIFO is full.
                    let mut accepted = 0u16;
                    loop {
                        let cancelled = {
                            let data = [0xa5; 32];
                            let mut future = core::pin::pin!(tx.write(&data));
                            core::future::poll_fn(|cx| {
                                use core::future::Future;
                                use core::task::Poll;
                                match future.as_mut().poll(cx) {
                                    Poll::Pending => Poll::Ready(true),
                                    Poll::Ready(Ok(n)) => {
                                        accepted += n as u16;
                                        Poll::Ready(false)
                                    }
                                    Poll::Ready(Err(_)) => panic!("write error"),
                                }
                            })
                            .await
                        };
                        if cancelled {
                            break;
                        }
                        assert!(accepted < 64);
                    }
                    tx.flush().await.unwrap();
                    tx.write_all(b"CANCELTX").await.unwrap();
                    tx.write_all(&accepted.to_le_bytes()).await.unwrap();
                }
                7 => {
                    let mut out = [0; 4096];
                    for (i, b) in out.iter_mut().enumerate() {
                        *b = (i as u8).wrapping_mul(29).wrapping_add(7);
                    }
                    let before = BLINKS.load(Ordering::Relaxed);
                    let (r, w) =
                        embassy_futures::join::join(rx.read_exact(&mut buf), tx.write_all(&out))
                            .await;
                    r.unwrap();
                    w.unwrap();
                    for (i, &b) in buf.iter().enumerate() {
                        assert_eq!(b, (i as u8).wrapping_mul(13).wrapping_add(3));
                    }
                    assert!(BLINKS.load(Ordering::Relaxed) > before);
                    tx.write_all(b"FULLDUPLEX OK\n").await.unwrap();
                }
                _ => panic!("unknown command"),
            }
            tx.flush().await.unwrap();
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut serial =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("UART"));
        let baud = serial.baud();
        writeln!(serial, "\r\nK210 ASYNC UART IRQ TEST baud={}\r", baud).unwrap();
        let led = io
            .gpio::<0, 12>(Pull::Floating)
            .unwrap()
            .into_output(PinState::High);
        let mut plic = Plic::new(p.PLIC).unwrap();
        let src = Source::new(uart::INTERRUPT_ID).unwrap();
        plic.set_priority(src, 3).unwrap();
        plic.enable(src);
        let uart = serial.into_async(UartIrq, Delay);
        // SAFETY: hart 1 is parked, MIE is masked, handler preserves FP/integer
        // state and dispatches both MTIP and the exclusively owned PLIC source.
        unsafe {
            *core::ptr::addr_of_mut!(PLIC) = Some(plic);
            embassy_kendryte::init(Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|spawner| {
            spawner.spawn(blink(led).unwrap());
            spawner.spawn(server(uart).unwrap());
        })
    }
}
