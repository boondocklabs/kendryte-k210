//! Volatile ESP8285 baud switching and checked binary TCP stress at both rates.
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
            wifi::{AsyncMaixDockWifi, InterruptHandler},
        },
    };
    use embassy_time::{Duration, Instant, Timer, with_timeout};
    use embedded_io_async::{Read as _, Write as _};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    // SAFETY: source 12 is dispatched below, masked until the owner exists.
    unsafe impl interrupt::Binding<InterruptHandler> for Irqs {}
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
                let plic = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
                while let Some(claim) = plic.claim().unwrap() {
                    assert_eq!(claim.source().id(), 12);
                    InterruptHandler::on_interrupt();
                    claim.complete();
                }
            }
            _ => panic!("unexpected trap"),
        }
    }
    #[embassy_kendryte::task]
    async fn heartbeat() {
        loop {
            Timer::after_millis(2).await;
            BEATS.fetch_add(1, Ordering::Relaxed);
        }
    }
    // Private local Cargo env is compiled only into this test image. Never log
    // credentials or retain the image in public release artifacts.
    const SSID: &str = match option_env!("K210_WIFI_SSID") {
        Some(v) => v,
        None => "",
    };
    const PASSWORD: &str = match option_env!("K210_WIFI_PASSWORD") {
        Some(v) => v,
        None => "",
    };
    const HOST: &str = match option_env!("K210_TCP_ECHO_HOST") {
        Some(v) => v,
        None => "",
    };
    const PORT: &str = match option_env!("K210_TCP_ECHO_PORT") {
        Some(v) => v,
        None => "",
    };
    #[embassy_kendryte::task]
    async fn test(
        mut wifi: AsyncMaixDockWifi<'static, 'static, embassy_time::Delay>,
        mut uart: Serial<'static, 'static>,
    ) {
        let start = BEATS.load(Ordering::Relaxed);
        wifi.reset().await;
        // Cancel during an AT command, reject reuse of that partial stream,
        // then prove a physical reset restores a clean command boundary.
        assert!(
            with_timeout(Duration::from_micros(50), wifi.firmware(|_| {}))
                .await
                .is_err()
        );
        assert!(wifi.is_faulted());
        assert!(matches!(
            wifi.initialize().await,
            Err(hal::wifi::Error::Faulted)
        ));
        wifi.reset().await;
        writeln!(uart, "PASS ASYNC WIFI cancellation/reset recovery\r").unwrap();
        wifi.initialize().await.unwrap_or_else(|e| {
            writeln!(
                uart,
                "FAIL: ASYNC WIFI init {:?} stats={:?}\r",
                e,
                wifi.rx_stats()
            )
            .unwrap();
            panic!("init");
        });
        wifi.firmware(|_| {}).await.unwrap();
        let count = wifi.scan(|_| {}).await.unwrap();
        assert!(BEATS.load(Ordering::Relaxed).wrapping_sub(start) > 100);
        writeln!(
            uart,
            "PASS ASYNC WIFI initialize/scan networks={} passive={} beats={}\r",
            count,
            wifi.uses_passive_receive(),
            BEATS.load(Ordering::Relaxed)
        )
        .unwrap();
        // The scan callback and output contain no SSIDs, MACs or credentials.
        if !SSID.is_empty() && !HOST.is_empty() && !PORT.is_empty() {
            wifi.join(SSID, PASSWORD)
                .await
                .unwrap_or_else(|_| panic!("Wi-Fi join failed"));
            let info = wifi.station_info().await.unwrap();
            assert_ne!(info.ip, [0; 4]);
            wifi.resolve(HOST).await.unwrap();
            writeln!(
                uart,
                "PASS ASYNC WIFI join/IPv4/DNS (identifiers redacted)\r"
            )
            .unwrap();
            let port: u16 = PORT.parse().unwrap();
            let mut sent = [0; 3073];
            let mut received = [0; 3073];
            for (i, b) in sent.iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(73).wrapping_add(19);
            }
            // Include command-looking bytes and delimiters inside binary payload.
            sent[31..46].copy_from_slice(b"\r\nOK\r\nERROR\r\n\0>");
            assert!(matches!(
                wifi.set_baud(0).await,
                Err(hal::wifi::Error::InvalidInput)
            ));
            assert!(wifi.baud().abs_diff(115200) < 2304);
            assert!(!wifi.is_faulted());
            for rate in [460800, 921600] {
                let actual = with_timeout(Duration::from_secs(5), wifi.set_baud(rate))
                    .await
                    .expect("baud handoff timeout")
                    .unwrap_or_else(|e| {
                        writeln!(
                            uart,
                            "FAIL: baud switch requested={} error={:?} stats={:?}\r",
                            rate,
                            e,
                            wifi.rx_stats()
                        )
                        .unwrap();
                        panic!("baud switch");
                    });
                writeln!(
                    uart,
                    "PASS BAUD handoff requested={} actual={}\r",
                    rate, actual
                )
                .unwrap();
                let stats_before = wifi.rx_stats();
                let begun_rate = Instant::now();
                for cycle in 0..3 {
                    wifi.tcp_connect(HOST, port).await.unwrap_or_else(|e| {
                        writeln!(
                            uart,
                            "FAIL: TCP connect {:?} stats={:?}\r",
                            e,
                            wifi.rx_stats()
                        )
                        .unwrap();
                        panic!("TCP connect failed")
                    });
                    writeln!(uart, "TCP connected cycle={}\r", cycle).unwrap();
                    let before = BEATS.load(Ordering::Relaxed);
                    assert!(matches!(
                        wifi.set_baud(115200).await,
                        Err(hal::wifi::Error::SocketOpen)
                    ));
                    assert!(!wifi.is_faulted());
                    for length in [1, 511, 2048, 3073] {
                        let begun = Instant::now();
                        // Interleave writes and reads in <=512-byte chunks so a
                        // loopback response cannot fill the legacy 4 KiB AT queue.
                        let mut offset = 0;
                        while offset < length {
                            let end = (offset + 512).min(length);
                            wifi.write_all(&sent[offset..end]).await.unwrap();
                            let mut got = offset;
                            while got < end {
                                let n = with_timeout(
                                    Duration::from_secs(10),
                                    wifi.read(&mut received[got..end]),
                                )
                                .await
                                .unwrap()
                                .unwrap();
                                assert_ne!(n, 0, "early TCP EOF");
                                got += n;
                            }
                            assert_eq!(sent[offset..end], received[offset..end]);
                            offset = end;
                        }
                        wifi.flush().await.unwrap();
                        assert!(begun.elapsed().as_micros() > 0);
                    }
                    // At least one timer tick even if a local echo is very fast.
                    assert!(BEATS.load(Ordering::Relaxed).wrapping_sub(before) > 0);
                    wifi.tcp_close().await.unwrap();
                    writeln!(
                        uart,
                        "PASS ASYNC WIFI binary TCP echo cycle={} sizes=1/511/2048/3073 beats={}\r",
                        cycle,
                        BEATS.load(Ordering::Relaxed)
                    )
                    .unwrap();
                }

                let stats_after = wifi.rx_stats();
                assert_eq!(stats_after.dropped, stats_before.dropped);
                assert!(stats_after.received.wrapping_sub(stats_before.received) >= 16899);
                writeln!(uart, "PASS BAUD echo requested={} actual={} payload_bytes=16899 elapsed_ms={} rx_bytes={} dropped={} beats={}\r",
                    rate, actual, begun_rate.elapsed().as_millis(),
                    stats_after.received.wrapping_sub(stats_before.received),
                    stats_after.dropped.wrapping_sub(stats_before.dropped),BEATS.load(Ordering::Relaxed)).unwrap();
            }
            // Return through another negotiated handoff, then cancel one and
            // prove the physical reset restores the host and modem boot baud.
            wifi.set_baud(115200).await.unwrap();
            assert!(
                with_timeout(Duration::from_micros(50), wifi.set_baud(460800))
                    .await
                    .is_err()
            );
            assert!(wifi.is_faulted());
            wifi.reset().await;
            assert!(wifi.baud().abs_diff(115200) < 2304);
            wifi.initialize().await.unwrap();
            wifi.firmware(|_| {}).await.unwrap();
            writeln!(uart, "PASS BAUD cancelled handoff and reset to 115200\r").unwrap();
            // Also prove reset from a fully completed high-speed handoff.
            wifi.set_baud(921600).await.unwrap();
            wifi.reset().await;
            wifi.initialize().await.unwrap();
            wifi.firmware(|_| {}).await.unwrap();
            assert!(wifi.baud().abs_diff(115200) < 2304);
            writeln!(uart, "PASS BAUD high-speed reset to 115200\r").unwrap();
            writeln!(uart, "PASS ASYNC WIFI sockets and concurrent timers\r").unwrap();
        } else {
            writeln!(
                uart,
                "SKIP ASYNC WIFI live TCP: configure private Cargo env\r"
            )
            .unwrap();
        }
        let stats = wifi.rx_stats();
        assert!(stats.interrupts > 0 && stats.received > 0 && stats.dropped == 0);
        writeln!(
            uart,
            "PASS ASYNC WIFI UART2 buffered RX irq={} bytes={} dropped={}\r",
            stats.interrupts, stats.received, stats.dropped
        )
        .unwrap();
        writeln!(uart, "READY echo: Embassy AT sockets tested\r").unwrap();
        let mut next_report = Instant::now() + Duration::from_secs(1);
        loop {
            Timer::after_millis(10).await;
            for _ in 0..64 {
                match embedded_hal_nb::serial::Read::read(&mut uart) {
                    Ok(b) => uart.write_all(&[b]),
                    Err(_) => break,
                }
            }
            // Drain unsolicited disconnect/status data while idle. With no TCP
            // owner left, no incoming application payload is expected.
            if Instant::now() >= next_report {
                next_report += Duration::from_secs(1);
                writeln!(
                    uart,
                    "ASYNC WIFI beats={} idle={}\r",
                    BEATS.load(Ordering::Relaxed),
                    embassy_kendryte::idle_count()
                )
                .unwrap();
            }
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("console"));
        writeln!(uart, "\r\nK210 EMBASSY AT BAUD TEST\r").unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        let source = Source::new(InterruptHandler::INTERRUPT_ID).unwrap();
        plic.set_priority(source, 1).unwrap();
        let wifi = AsyncMaixDockWifi::new(p.UART2, io, clocks, embassy_time::Delay, Irqs).unwrap();
        plic.enable(source);
        unsafe {
            PLIC = Some(plic);
            embassy_kendryte::init(Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|s| {
            s.spawn(heartbeat().unwrap());
            s.spawn(test(wifi, uart).unwrap());
        })
    }
}
