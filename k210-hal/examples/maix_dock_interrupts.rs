//! SRAM hardware tests for all timer banks, PLIC, CLINT and FP-safe trap entry.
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
#[path = "support/trap.rs"]
mod trap;
#[cfg(target_arch = "riscv64")]
mod hardware {
    use core::{
        fmt::Write,
        sync::atomic::{AtomicU32, Ordering},
        time::Duration,
    };
    use kendryte_k210::{
        clint::{Clint, Hart},
        clock::{Clocks, Hertz},
        interrupt::{self, Cause, Machine, Plic},
        pac,
        timer::{Channel, Instance, Mode, Timer},
    };
    const CHANNELS: [Channel; 4] = [Channel::C0, Channel::C1, Channel::C2, Channel::C3];
    static TRAPS: AtomicU32 = AtomicU32::new(0);
    struct State {
        plic: Plic,
        t0: Timer<pac::TIMER0>,
        t1: Timer<pac::TIMER1>,
        t2: Timer<pac::TIMER2>,
        clint: Clint,
        counts: [u32; 12],
        software: u32,
        machine_timer: u32,
        periodic_clint: bool,
        clobber_fp: bool,
        first: u64,
        last: u64,
    }
    static mut STATE: Option<State> = None;
    extern "C" {
        fn hal_trap_entry();
        fn hal_test_clobber_fp();
        fn hal_test_fp_context(count: *const u32, deadline: u64) -> usize;
    }
    // Every foreground access masks MIE, returns values only and never leaks an
    // ISR-state reference. Hart 1 stays parked and handlers do not nest.
    fn state<R>(f: impl FnOnce(&mut State) -> R) -> R {
        interrupt::free(|| unsafe { f((&mut *core::ptr::addr_of_mut!(STATE)).as_mut().unwrap()) })
    }
    fn cycles() -> u64 {
        let n;
        unsafe {
            core::arch::asm!("rdcycle {}",out(reg)n,options(nomem,nostack));
        }
        n
    }
    fn delay(hz: u32, ms: u64) {
        let start = cycles();
        while cycles().wrapping_sub(start) < u64::from(hz) * ms / 1000 {
            core::hint::spin_loop();
        }
    }
    fn service<T: Instance>(
        timer: &mut Timer<T>,
        pair: usize,
        counts: &mut [u32],
        first: &mut u64,
        last: &mut u64,
    ) {
        let pending = timer.pending_mask();
        for ch in pair * 2..pair * 2 + 2 {
            if pending & (1 << ch) != 0 {
                timer.acknowledge(CHANNELS[ch]);
                counts[ch] += 1;
                if T::INDEX == 0 && ch == 0 {
                    let now = cycles();
                    if counts[ch] == 1 {
                        *first = now;
                    }
                    *last = now;
                }
            }
        }
    }
    #[no_mangle]
    extern "C" fn hal_machine_trap(cause: usize, epc: usize, value: usize) {
        // SAFETY: only this handler accesses STATE while MIE is masked on entry;
        // foreground follows state(), and never enables nested interrupts.
        let s = unsafe { (&mut *core::ptr::addr_of_mut!(STATE)).as_mut().unwrap() };
        match interrupt::decode_cause(cause) {
            Cause::External => {
                while let Some(claim) = s.plic.claim().unwrap() {
                    let id = claim.source().id();
                    match id {
                        14..=15 => service(
                            &mut s.t0,
                            (id - 14) as usize,
                            &mut s.counts[..4],
                            &mut s.first,
                            &mut s.last,
                        ),
                        16..=17 => service(
                            &mut s.t1,
                            (id - 16) as usize,
                            &mut s.counts[4..8],
                            &mut s.first,
                            &mut s.last,
                        ),
                        18..=19 => service(
                            &mut s.t2,
                            (id - 18) as usize,
                            &mut s.counts[8..],
                            &mut s.first,
                            &mut s.last,
                        ),
                        _ => panic!("unexpected PLIC source"),
                    }
                    claim.complete();
                }
            }
            Cause::Software => {
                s.clint.clear_software(Hart::H0);
                s.software += 1;
            }
            Cause::Timer => {
                s.clint.disarm(Hart::H0);
                s.machine_timer += 1;
                if s.periodic_clint {
                    s.clint.after(Hart::H0, Duration::from_millis(5)).unwrap();
                }
            }
            _ => {
                let _ = (epc, value);
                panic!("exception or unhandled interrupt");
            }
        }
        if s.clobber_fp {
            unsafe {
                hal_test_clobber_fp();
            }
        }
        TRAPS.fetch_add(1, Ordering::Release);
    }
    fn configure<T: Instance>(timer: &mut Timer<T>, counts: &mut [u32]) {
        counts.fill(0);
        for (i, &ch) in CHANNELS.iter().enumerate() {
            timer
                .start(
                    ch,
                    Duration::from_millis(u64::from(T::INDEX) * 4 + i as u64 + 1),
                    Mode::Periodic,
                    true,
                )
                .unwrap();
        }
    }
    fn stop(s: &mut State) {
        for c in CHANNELS {
            s.t0.stop(c);
            s.t1.stop(c);
            s.t2.stop(c);
        }
    }
    #[no_mangle]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
        let io = kendryte_k210::io::Io::new(p.GPIOHS, p.FPIOA, &clocks);
        let mut uart = kendryte_k210::serial::Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115200)
            .unwrap_or_else(|_| panic!("uart"));
        writeln!(uart, "\r\nK210 INTERRUPTS/TIMERS cpu={}\r", clocks.cpu().0).unwrap();
        let mut s = State {
            plic: Plic::new(p.PLIC).unwrap(),
            t0: Timer::new(p.TIMER0, &clocks),
            t1: Timer::new(p.TIMER1, &clocks),
            t2: Timer::new(p.TIMER2, &clocks),
            clint: Clint::new(p.CLINT, &clocks),
            counts: [0; 12],
            software: 0,
            machine_timer: 0,
            periodic_clint: false,
            clobber_fp: false,
            first: 0,
            last: 0,
        };
        for id in 14..=19 {
            let src = interrupt::Source::new(id).unwrap();
            s.plic.set_priority(src, 3).unwrap();
            s.plic.enable(src);
        }
        writeln!(
            uart,
            "CLOCK timer={} clint={}\r",
            s.t0.frequency().0,
            s.clint.frequency().0
        )
        .unwrap();
        // SAFETY: global state initialized before enabling interrupts, static for
        // program lifetime. Assembly adapter saves integer/FP state, hart 1 is
        // parked, handlers acknowledge sources and all foreground access masks MIE.
        unsafe {
            *core::ptr::addr_of_mut!(STATE) = Some(s);
            interrupt::set_vector(hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable(Machine::Timer);
            interrupt::enable(Machine::Software);
            interrupt::enable_global();
        }
        state(|s| {
            configure(&mut s.t0, &mut s.counts[..4]);
            configure(&mut s.t1, &mut s.counts[4..8]);
            configure(&mut s.t2, &mut s.counts[8..]);
        });
        let start = cycles();
        delay(clocks.cpu().0, 240);
        let (counts, first, last) = state(|s| {
            stop(s);
            (s.counts, s.first, s.last)
        });
        let elapsed = cycles().wrapping_sub(start) * 1000 / u64::from(clocks.cpu().0);
        for (i, &count) in counts.iter().enumerate() {
            let expected = elapsed / (i as u64 + 1);
            writeln!(
                uart,
                "TIMER channel={} count={} expected~{}\r",
                i, count, expected
            )
            .unwrap();
            assert!(count >= expected.saturating_sub(3) as u32 && count <= expected as u32 + 3);
        }
        let mean = (last - first) / u64::from(counts[0] - 1);
        let target = u64::from(clocks.cpu().0) / 1000;
        writeln!(uart, "TIMER mean_cycles={} expected={}\r", mean, target).unwrap();
        assert!(mean.abs_diff(target) < target / 100);
        writeln!(
            uart,
            "PASS TIMER all 12 channels and PLIC shared IRQ pairs\r"
        )
        .unwrap();
        // Masked polling sees raw expiry but never reaches the PLIC/CPU.
        let before_traps = TRAPS.load(Ordering::Acquire);
        state(|s| {
            s.t2.start(Channel::C3, Duration::from_millis(4), Mode::OneShot, false)
                .unwrap()
        });
        delay(clocks.cpu().0, 6);
        assert_eq!(TRAPS.load(Ordering::Acquire), before_traps);
        assert!(state(|s| s.t2.poll(Channel::C3)));
        assert!(!state(|s| s.t2.poll(Channel::C3)));
        delay(clocks.cpu().0, 6);
        assert!(!state(|s| s.t2.poll(Channel::C3)));
        writeln!(uart, "PASS TIMER masked polling and one-shot stop\r").unwrap();
        fn enabled() -> bool {
            let status: usize;
            unsafe {
                core::arch::asm!("csrr {}, mstatus",out(reg)status,options(nomem,nostack));
            }
            status & 8 != 0
        }
        assert!(enabled());
        interrupt::free(|| {
            assert!(!enabled());
            interrupt::free(|| assert!(!enabled()));
            assert!(!enabled());
        });
        assert!(enabled());
        interrupt::disable_global();
        interrupt::free(|| assert!(!enabled()));
        assert!(!enabled());
        // SAFETY: original initialized trap/state invariants still hold.
        unsafe {
            interrupt::enable_global();
        }
        writeln!(
            uart,
            "PASS IRQ nested mask and previous-state restoration\r"
        )
        .unwrap();
        // Equal priority/threshold blocks delivery while preserving pending status.
        state(|s| {
            s.counts.fill(0);
            s.plic.set_threshold(3).unwrap();
            s.t0.start(Channel::C0, Duration::from_millis(2), Mode::Periodic, true)
                .unwrap();
        });
        delay(clocks.cpu().0, 20);
        assert_eq!(state(|s| s.counts[0]), 0);
        assert!(state(|s| s.t0.pending_mask() & 1 != 0));
        state(|s| s.plic.set_threshold(0).unwrap());
        delay(clocks.cpu().0, 10);
        assert!(
            state(|s| {
                s.t0.stop(Channel::C0);
                s.counts[0]
            }) >= 3
        );
        writeln!(uart, "PASS PLIC priority threshold and pending delivery\r").unwrap();
        state(|s| {
            s.counts.fill(0);
            s.t0.start(Channel::C0, Duration::from_millis(5), Mode::OneShot, true)
                .unwrap();
            s.t0.start(Channel::C1, Duration::from_millis(3), Mode::Periodic, true)
                .unwrap();
        });
        delay(clocks.cpu().0, 35);
        let counts = state(|s| {
            stop(s);
            s.counts
        });
        assert_eq!(counts[0], 1);
        assert!(counts[1] >= 10);
        writeln!(uart, "PASS TIMER one-shot and periodic sibling\r").unwrap();
        state(|s| s.clint.send_software(Hart::H0));
        delay(clocks.cpu().0, 5);
        assert_eq!(state(|s| s.software), 1);
        writeln!(uart, "PASS CLINT software interrupt and clear\r").unwrap();
        let before = state(|s| s.clint.now());
        delay(clocks.cpu().0, 10);
        let after = state(|s| s.clint.now());
        let ticks = after - before;
        let expected = u64::from(clocks.cpu().0 / 50) / 100;
        assert!(ticks.abs_diff(expected) < expected / 50);
        state(|s| {
            s.clint.after(Hart::H0, Duration::from_millis(5)).unwrap();
        });
        delay(clocks.cpu().0, 20);
        assert_eq!(state(|s| s.machine_timer), 1);
        state(|s| {
            s.periodic_clint = true;
            s.clint.after(Hart::H0, Duration::from_millis(5)).unwrap();
        });
        delay(clocks.cpu().0, 32);
        let count = state(|s| {
            s.periodic_clint = false;
            s.clint.disarm(Hart::H0);
            s.machine_timer
        });
        assert!((6..=8).contains(&count));
        writeln!(uart, "PASS CLINT counter frequency and timer deadlines\r").unwrap();
        state(|s| {
            s.clobber_fp = true;
            s.t0.start(Channel::C0, Duration::from_millis(1), Mode::Periodic, true)
                .unwrap();
        });
        // SAFETY: helper waits at most two seconds for an interrupt, then checks
        // all 32 FP registers. Handler deliberately overwrites each FP register.
        let fp = unsafe {
            hal_test_fp_context(TRAPS.as_ptr(), cycles() + u64::from(clocks.cpu().0) * 2)
        };
        state(|s| {
            stop(s);
            s.clobber_fp = false;
        });
        assert_eq!(fp, 1);
        writeln!(uart, "PASS IRQ all 32 floating-point registers preserved\r").unwrap();
        interrupt::disable_global();
        for kind in [Machine::External, Machine::Timer, Machine::Software] {
            interrupt::disable(kind);
        }
        writeln!(uart, "READY echo: interrupt tests complete\r").unwrap();
        loop {
            if let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
                nb::block!(embedded_hal_nb::serial::Write::write(&mut uart, b)).unwrap();
            }
        }
    }
}
