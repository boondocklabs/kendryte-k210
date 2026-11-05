//! SRAM dual-core diagnostics: bounded channels, remote wakeups and shared time.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for riscv64imac-unknown-none-elf");
}
#[cfg(target_arch = "riscv64")]
#[path = "support/startup_dual.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[path = "../../k210-hal/examples/support/trap.rs"]
mod trap;

#[cfg(target_arch = "riscv64")]
mod hardware {
    use core::{
        cell::RefCell,
        fmt::Write,
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_kendryte::{
        Executor, Stack,
        hal::{
            clint::Clint,
            clock::{Clocks, Hertz},
            interrupt::{self, Cause},
            io::Io,
            pac,
            serial::Serial,
        },
    };
    use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
    use embassy_time::{Duration, Instant, Timer, with_timeout};
    use static_cell::StaticCell;
    // Every shared object uses its cached SRAM address on both harts; no DMA or
    // uncached alias touches these allocations. Payload checks exercise visibility.
    static REQUEST: Channel<CriticalSectionRawMutex, Packet, 1> = Channel::new();
    static REPLY: Channel<CriticalSectionRawMutex, Packet, 1> = Channel::new();
    static BEATS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    static DONE: AtomicU32 = AtomicU32::new(0);
    static SHARED: critical_section::Mutex<RefCell<[u32; 2]>> =
        critical_section::Mutex::new(RefCell::new([0; 2]));
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static STACK: StaticCell<Stack<32768>> = StaticCell::new();
    static EXEC0: StaticCell<Executor> = StaticCell::new();
    static EXEC1: StaticCell<Executor> = StaticCell::new();
    #[derive(Clone, Copy)]
    struct Packet {
        sequence: u32,
        words: [u32; 32],
    }
    impl Packet {
        fn new(sequence: u32) -> Self {
            Self {
                sequence,
                words: core::array::from_fn(|i| {
                    sequence.rotate_left(i as u32) ^ (i as u32).wrapping_mul(0x9e3779b9)
                }),
            }
        }
        fn check(&self) {
            assert_eq!(self.words, Self::new(self.sequence).words);
        }
    }
    unsafe extern "C" {
        fn hal_trap_entry();
    }
    #[unsafe(no_mangle)]
    extern "C" fn hal_machine_trap(cause: usize, _epc: usize, _value: usize) {
        match interrupt::decode_cause(cause) {
            Cause::Timer => embassy_kendryte::on_timer_interrupt(),
            Cause::Software => embassy_kendryte::on_software_interrupt(),
            _ => panic!("unexpected trap"),
        }
    }
    // Hold a RefCell borrow across a nested critical section. Both harts call
    // this during ping-pong; broken mutual exclusion/nesting panics or loses updates.
    fn lock_probe() {
        critical_section::with(|cs| {
            let mut shared = SHARED.borrow(cs).borrow_mut();
            critical_section::with(|_| {
                shared[interrupt::hart()] += 1;
            });
        });
    }
    #[embassy_kendryte::task(pool_size = 2)]
    async fn heartbeat(hart: usize) {
        assert_eq!(interrupt::hart(), hart);
        loop {
            let start = Instant::now();
            Timer::after_millis(if hart == 0 { 3 } else { 7 }).await;
            assert!(
                Instant::now().duration_since(start)
                    >= Duration::from_millis(if hart == 0 { 3 } else { 7 })
            );
            assert_eq!(interrupt::hart(), hart);
            BEATS[hart].fetch_add(1, Ordering::Relaxed);
            critical_section::with(|cs| {
                critical_section::with(|_| {
                    SHARED.borrow(cs).borrow_mut()[hart] += 1;
                });
            });
        }
    }
    #[embassy_kendryte::task]
    async fn responder() {
        assert_eq!(interrupt::hart(), 1);
        loop {
            let mut packet = REQUEST.receive().await;
            packet.check();
            lock_probe();
            if packet.sequence.is_multiple_of(64) {
                Timer::after_micros(200).await;
            }
            packet.sequence = packet.sequence.wrapping_add(1);
            REPLY.send(Packet::new(packet.sequence)).await;
        }
    }
    #[embassy_kendryte::task]
    async fn initiator() {
        assert_eq!(interrupt::hart(), 0);
        // Enough delayed exchanges to ensure both executors repeatedly sleep.
        let mut sequence = 0u32;
        loop {
            lock_probe();
            REQUEST.send(Packet::new(sequence)).await;
            let reply = with_timeout(Duration::from_secs(1), REPLY.receive())
                .await
                .unwrap();
            reply.check();
            assert_eq!(reply.sequence, sequence.wrapping_add(1));
            if sequence.is_multiple_of(32) {
                Timer::after_millis(1).await;
            }
            sequence = sequence.wrapping_add(1);
            DONE.store(sequence, Ordering::Release);
        }
    }
    #[embassy_kendryte::task]
    async fn console(mut uart: Serial<'static, 'static>) {
        let mut passed = false;
        let mut previous_beats = [0; 2];
        let mut previous_done = 0;
        let mut previous_ipi = [0; 2];
        loop {
            Timer::after_secs(1).await;
            let beats = [
                BEATS[0].load(Ordering::Relaxed),
                BEATS[1].load(Ordering::Relaxed),
            ];
            let idle = [
                embassy_kendryte::idle_count_for(0),
                embassy_kendryte::idle_count_for(1),
            ];
            let ipi = [
                embassy_kendryte::software_interrupt_count(0),
                embassy_kendryte::software_interrupt_count(1),
            ];
            let done = DONE.load(Ordering::Acquire);
            let shared = critical_section::with(|cs| *SHARED.borrow(cs).borrow());

            writeln!(
                uart,
                "DUAL ms={} rounds={} beats={:?} shared={:?} idle={:?} ipi={:?} timer_irq={}\r",
                Instant::now().as_millis(),
                done,
                beats,
                shared,
                idle,
                ipi,
                embassy_kendryte::timer_interrupt_count()
            )
            .unwrap();
            assert!(beats[0] > 0 && beats[1] > 0 && idle[0] > 0 && idle[1] > 0);
            // Every following report must show progress, even after startup PASS.
            assert!(beats[0] > previous_beats[0] && beats[1] > previous_beats[1]);
            assert!(done > previous_done && ipi[0] > previous_ipi[0] && ipi[1] > previous_ipi[1]);
            previous_beats = beats;
            previous_done = done;
            previous_ipi = ipi;
            if !passed && done >= 20_000 && beats[0] >= 200 && beats[1] >= 100 {
                assert!(ipi[0] > 100 && ipi[1] > 100);
                assert!(shared[0] >= 200 && shared[1] >= 100);
                writeln!(uart, "PASS DUAL channel ping-pong 20000 checked payloads\r\nPASS DUAL cross-core wakeups and WFI\r\nPASS DUAL timers on both cores\r\nPASS DUAL nested critical sections and shared memory\r\nREADY echo: dual-core timers continue\r").unwrap();
                passed = true;
            }
            for _ in 0..64 {
                match embedded_hal_nb::serial::Read::read(&mut uart) {
                    Ok(b) => uart.write_all(&[b]),
                    Err(_) => break,
                }
            }
        }
    }
    fn secondary() -> ! {
        unsafe {
            embassy_kendryte::init_secondary(hal_trap_entry);
            interrupt::enable_global();
        }
        EXEC1.init(Executor::new()).run(|s| {
            s.spawn(responder().unwrap());
            s.spawn(heartbeat(1).unwrap());
        })
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("UART"));
        writeln!(uart, "\r\nK210 EMBASSY DUAL CORE cpu={}\r", clocks.cpu().0).unwrap();
        unsafe {
            embassy_kendryte::init(Clint::new(p.CLINT, clocks), hal_trap_entry);
            embassy_kendryte::start_core1(STACK.init(Stack::new()), secondary);
            interrupt::enable_global();
        }
        EXEC0.init(Executor::new()).run(|s| {
            s.spawn(heartbeat(0).unwrap());
            s.spawn(initiator().unwrap());
            s.spawn(console(uart).unwrap());
        })
    }
}
