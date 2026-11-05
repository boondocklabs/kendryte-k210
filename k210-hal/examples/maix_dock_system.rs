//! SRAM-only watchdog/RTC/PWM diagnostics. RESET0/RESET1 deliberately reboot.
#![cfg_attr(target_arch = "riscv64", no_std)]
#![cfg_attr(target_arch = "riscv64", no_main)]
#[cfg(not(target_arch = "riscv64"))]
fn main() {
    panic!("build for K210");
}
#[cfg(target_arch = "riscv64")]
#[path = "support/startup.rs"]
mod startup;
#[cfg(target_arch = "riscv64")]
#[path = "support/trap.rs"]
mod trap;
#[cfg(target_arch = "riscv64")]
mod hardware {
    use core::{fmt::Write, mem::MaybeUninit, time::Duration};
    use embedded_hal::{digital::InputPin, pwm::SetDutyCycle};
    use embedded_hal_nb::serial::{Read, Write as SerialWrite};
    use kendryte_k210::{
        clock::{Clocks, Hertz},
        interrupt::{self, Cause, Machine, Plic},
        io::{Io, Pull},
        pac,
        pwm::Pwm,
        rtc::{DateTime, Rtc, Tick},
        serial::Serial,
        timer::{Channel, Instance},
        watchdog::{Mode, Watchdog},
    };
    static mut CLOCKS: MaybeUninit<Clocks> = MaybeUninit::uninit();
    struct State {
        plic: Plic,
        rtc: Rtc,
        w0: Watchdog<'static, pac::WDT0>,
        w1: Watchdog<'static, pac::WDT1>,
        wd: [u32; 2],
        first: [u64; 2],
        ticks: u32,
        alarms: u32,
        rtc_irqs: u32,
    }
    static mut STATE: Option<State> = None;
    extern "C" {
        fn hal_trap_entry();
    }
    fn state<R>(f: impl FnOnce(&mut State) -> R) -> R {
        interrupt::free(|| unsafe { f((&mut *core::ptr::addr_of_mut!(STATE)).as_mut().unwrap()) })
    }
    fn cycles() -> u64 {
        let x;
        unsafe {
            core::arch::asm!("rdcycle {}",out(reg)x,options(nomem,nostack));
        }
        x
    }
    fn delay(hz: u32, ms: u64) {
        let t = cycles();
        while cycles().wrapping_sub(t) < u64::from(hz) * ms / 1000 {
            core::hint::spin_loop();
        }
    }
    #[no_mangle]
    extern "C" fn hal_machine_trap(cause: usize, _: usize, _: usize) {
        assert_eq!(interrupt::decode_cause(cause), Cause::External);
        unsafe {
            let s = (&mut *core::ptr::addr_of_mut!(STATE)).as_mut().unwrap();
            let mut budget = 64;
            while let Some(c) = s.plic.claim().unwrap() {
                assert!(budget > 0);
                budget -= 1;
                match c.source().id() {
                    20 => {
                        let e = s.rtc.on_interrupt().unwrap();
                        s.rtc_irqs += 1;
                        s.ticks += u32::from(e.tick);
                        s.alarms += u32::from(e.alarm);
                    }
                    21 => {
                        assert!(s.w0.interrupt_pending());
                        s.w0.feed();
                        s.w0.acknowledge();
                        if s.wd[0] == 0 {
                            s.first[0] = cycles();
                        }
                        s.wd[0] += 1;
                    }
                    22 => {
                        assert!(s.w1.interrupt_pending());
                        s.w1.feed();
                        s.w1.acknowledge();
                        if s.wd[1] == 0 {
                            s.first[1] = cycles();
                        }
                        s.wd[1] += 1;
                    }
                    _ => panic!("IRQ"),
                };
                c.complete();
            }
        }
    }
    fn bank_regs<T: Instance>(ch: Channel, which: u8) -> u32 {
        let ptr = match T::INDEX {
            0 => pac::TIMER0::ptr(),
            1 => pac::TIMER1::ptr(),
            _ => pac::TIMER2::ptr(),
        };
        let r = unsafe { &*ptr };
        match which {
            0 => r.channel[ch as usize].control.read().bits(),
            1 => r.channel[ch as usize].current_value.read().bits(),
            2 => r.channel[ch as usize].load_count.read().bits(),
            _ => r.load_count2[ch as usize].read().bits(),
        }
    }
    fn pwm_test<T: Instance>(bank: Pwm<T>, io: &Io<'_>, hz: u32, uart: &mut Serial<'_, '_>) {
        for ch in [Channel::C0, Channel::C1, Channel::C2, Channel::C3] {
            let mut pwm = bank.channel::<12>(ch, io, Hertz(1000)).unwrap();
            assert!(bank.channel::<12>(ch, io, Hertz(1000)).is_err());
            assert!(pwm.set_frequency(Hertz(0)).is_err());
            pwm.enable();
            for target_hz in [100, 1000] {
                pwm.set_frequency(Hertz(target_hz)).unwrap();
                for duty in [0, 16384, 32768, 49151, 65535] {
                    pwm.set_duty_cycle(duty).unwrap();
                    // Diagnostic only: enable pad sensing without changing the owned output route.
                    let f = unsafe { &*pac::FPIOA::ptr() };
                    f.io[12].modify(|r, w| unsafe {
                        w.bits(r.bits() | (1 << 20) | (1 << 21) | (1 << 23))
                    });
                    let start = cycles();
                    let stop = u64::from(hz) / 20;
                    let (mut prev, mut last, mut first, mut edge, mut rises, mut high) =
                        (false, start, 0, 0, 0u32, 0u64);
                    while cycles().wrapping_sub(start) < stop {
                        let now = cycles();
                        let level = f.io[12].read().bits() & (1 << 31) != 0;
                        if level {
                            high += now - last;
                        }
                        if level && !prev {
                            if rises == 0 {
                                first = now;
                            }
                            edge = now;
                            rises += 1;
                        }
                        prev = level;
                        last = now;
                    }
                    let elapsed = last - start;
                    let measured = high * 65535 / elapsed.max(1);
                    let freq = if rises > 1 {
                        u64::from(hz) * u64::from(rises - 1) / (edge - first).max(1)
                    } else {
                        0
                    };
                    // Duty integration is independent of initial waveform phase (50 periods).
                    writeln!(
                    uart,
                    "PWM bank={} ch={} target_hz={} duty={} measured={} rises={} sample_hz={}\r",
                    T::INDEX,
                    ch as u8,
                    target_hz,
                    duty,
                    measured,
                    rises,
                    freq
                )
                    .unwrap();
                    writeln!(
                        uart,
                        "PWM registers ctrl={} current={} load={} load2={} pad={:08x}\r",
                        bank_regs::<T>(ch, 0),
                        bank_regs::<T>(ch, 1),
                        bank_regs::<T>(ch, 2),
                        bank_regs::<T>(ch, 3),
                        f.io[12].read().bits()
                    )
                    .unwrap();
                    assert!(measured.abs_diff(u64::from(duty)) < 1800);
                    if duty != 0 && duty != 65535 {
                        assert!(freq.abs_diff(u64::from(target_hz)) < u64::from(target_hz) / 20);
                        assert!((target_hz / 20 - 1..=target_hz / 20 + 1).contains(&rises));
                    }
                }
            }
            pwm.disable();
            let f = unsafe { &*pac::FPIOA::ptr() };
            f.io[12].modify(|r, w| unsafe { w.bits(r.bits() | (1 << 20) | (1 << 21) | (1 << 23)) });
            delay(hz, 1);
            assert_eq!(f.io[12].read().bits() >> 31, 0);
            pwm.set_frequency(Hertz(100)).unwrap();
            pwm.set_duty_cycle(32768).unwrap();
            pwm.enable();
            assert_eq!(pwm.frequency(), Hertz(100));
        }
    }
    #[no_mangle]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        let clocks = unsafe {
            let ptr = core::ptr::addr_of_mut!(CLOCKS).cast::<Clocks>();
            ptr.write(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
            &*ptr
        };
        let hz = clocks.cpu().0;
        let io = Io::new(p.GPIOHS, p.FPIOA, clocks);
        let mut uart = Serial::new::<5, 4>(p.UARTHS, &io, clocks, 115200)
            .unwrap_or_else(|_| panic!("console"));
        writeln!(
            uart,
            "\r\nK210 WATCHDOG RTC PWM TEST reset={:?}\r",
            clocks.reset_cause()
        )
        .unwrap();
        pwm_test(Pwm::new(p.TIMER0, clocks), &io, hz, &mut uart);
        pwm_test(Pwm::new(p.TIMER1, clocks), &io, hz, &mut uart);
        pwm_test(Pwm::new(p.TIMER2, clocks), &io, hz, &mut uart);
        let mut pad = io.gpio::<0, 12>(Pull::Up).unwrap();
        let _ = pad.is_high().unwrap();
        drop(pad);
        writeln!(
            uart,
            "PASS PWM all12 frequency/duty/endpoints/disable/pad-reclaim\r"
        )
        .unwrap();
        let mut rtc = Rtc::new(p.RTC, clocks).unwrap();
        for (set, expected) in [
            (
                DateTime::new(2024, 2, 28, 23, 59, 59).unwrap(),
                DateTime::new(2024, 2, 29, 0, 0, 0).unwrap(),
            ),
            (
                DateTime::new(1900, 2, 28, 23, 59, 59).unwrap(),
                DateTime::new(1900, 3, 1, 0, 0, 0).unwrap(),
            ),
            (
                DateTime::new(1999, 12, 31, 23, 59, 59).unwrap(),
                DateTime::new(2000, 1, 1, 0, 0, 0).unwrap(),
            ),
            (
                DateTime::new(2099, 12, 31, 23, 59, 59).unwrap(),
                DateTime::new(2100, 1, 1, 0, 0, 0).unwrap(),
            ),
            (
                DateTime::new(2000, 12, 31, 23, 59, 59).unwrap(),
                DateTime::new(2001, 1, 1, 0, 0, 0).unwrap(),
            ),
        ] {
            rtc.set_datetime(set).unwrap();
            assert_eq!(rtc.now().unwrap(), set);
            delay(hz, 1100);
            let now = rtc.now().unwrap();
            writeln!(uart, "RTC rollover {:?} -> {:?}\r", set, now).unwrap();
            assert_eq!(now, expected);
        }
        writeln!(uart, "PASS RTC read/write/leap/nonleap/year-rollover\r").unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        plic.set_threshold(0).unwrap();
        for source in [
            Rtc::source(),
            Watchdog::<pac::WDT0>::source(),
            Watchdog::<pac::WDT1>::source(),
        ] {
            plic.set_priority(source, 1).unwrap();
            plic.enable(source);
        }
        unsafe {
            (*core::ptr::addr_of_mut!(STATE)) = Some(State {
                plic,
                rtc,
                w0: Watchdog::new(p.WDT0, clocks),
                w1: Watchdog::new(p.WDT1, clocks),
                wd: [0; 2],
                first: [0; 2],
                ticks: 0,
                alarms: 0,
                rtc_irqs: 0,
            });
            interrupt::set_vector(hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        let timeout = state(|s| {
            let a =
                s.w0.start(Duration::from_millis(100), Mode::InterruptThenReset)
                    .unwrap();
            assert_eq!(
                s.w1.start(Duration::from_millis(100), Mode::InterruptThenReset)
                    .unwrap(),
                a
            );
            a
        });
        for _ in 0..20 {
            state(|s| {
                s.w0.feed();
                s.w1.feed();
            });
            delay(hz, 20);
        }
        assert_eq!(state(|s| s.wd), [0; 2]);
        state(|s| {
            s.w0.feed();
            s.w1.feed();
        });
        let start = cycles();
        delay(hz, timeout.as_millis() as u64 * 3 + 20);
        let (count, first) = state(|s| {
            s.w0.stop();
            s.w1.stop();
            (s.wd, s.first)
        });
        for i in 0..2 {
            let us = (first[i] - start) * 1_000_000 / u64::from(hz);
            writeln!(
                uart,
                "WDT{} irq={} first_us={} stage_us={}\r",
                i,
                count[i],
                us,
                timeout.as_micros()
            )
            .unwrap();
            assert!((2..=4).contains(&count[i]));
            assert!(us.abs_diff(timeout.as_micros() as u64) < 5000);
        }
        delay(hz, timeout.as_millis() as u64 * 2 + 20);
        assert_eq!(state(|s| s.wd), count);
        state(|s| s.w0.start(Duration::from_millis(50), Mode::Reset).unwrap());
        for _ in 0..10 {
            state(|s| s.w0.feed());
            delay(hz, 20);
        }
        state(|s| s.w0.stop());
        writeln!(
            uart,
            "PASS WATCHDOG both feed/IRQ/timing/stop/reset-mode-feed\r"
        )
        .unwrap();
        // Exercise clock-domain latching repeatedly before the timed IRQ test.
        state(|s| {
            for _ in 0..64 {
                for (tick, expected) in
                    [(Some(Tick::Second), 1), (Some(Tick::Minute), 5), (None, 0)]
                {
                    s.rtc.set_tick(tick).unwrap();
                    assert_eq!(
                        unsafe { (&*pac::RTC::ptr()).interrupt_ctrl.read().bits() } & 15,
                        expected
                    );
                }
            }
        });
        writeln!(uart, "PASS RTC mode-switch64 readback\r").unwrap();
        state(|s| {
            s.rtc
                .set_datetime(DateTime::new(2026, 10, 31, 12, 0, 58).unwrap())
                .unwrap();
            s.rtc.set_tick(Some(Tick::Minute)).unwrap();
            s.rtc
                .set_alarm(DateTime::new(2026, 10, 31, 12, 1, 1).unwrap())
                .unwrap();
        });
        writeln!(
            uart,
            "RTC IRQ configured ctrl={:08x} reg={:08x}\r",
            unsafe { (&*pac::RTC::ptr()).interrupt_ctrl.read().bits() },
            unsafe { (&*pac::RTC::ptr()).register_ctrl.read().bits() }
        )
        .unwrap();
        delay(hz, 3500);
        let (t, a, r) = state(|s| (s.ticks, s.alarms, s.rtc_irqs));
        writeln!(uart, "RTC ticks={} alarms={} irq={}\r", t, a, r).unwrap();
        assert_eq!((t, a), (1, 1));
        state(|s| {
            s.rtc
                .set_alarm(DateTime::new(2026, 10, 31, 12, 1, 10).unwrap())
                .unwrap();
            s.rtc.cancel_alarm().unwrap();
            s.rtc.set_tick(Some(Tick::Second)).unwrap();
        });
        let old = state(|s| s.ticks);
        delay(hz, 2100);
        writeln!(
            uart,
            "RTC second ticks delta={} irqs={} now={:?} ctrl={:08x}\r",
            state(|s| s.ticks) - old,
            state(|s| s.rtc_irqs),
            state(|s| s.rtc.now()),
            unsafe { (&*pac::RTC::ptr()).interrupt_ctrl.read().bits() }
        )
        .unwrap();
        assert!((2..=3).contains(&(state(|s| s.ticks) - old)));
        assert_eq!(state(|s| s.alarms), 1);
        state(|s| s.rtc.disable_interrupts().unwrap());
        let before = state(|s| s.rtc_irqs);
        delay(hz, 1100);
        assert_eq!(state(|s| s.rtc_irqs), before);
        writeln!(uart,"PASS RTC IRQ minute/second/alarm/cancel/mask\r\nREADY echo: system drivers tested; RESET0 or RESET1 deliberately reboots\r").unwrap();
        let mut line = [0u8; 32];
        let mut len = 0;
        loop {
            if let Ok(b) = uart.read() {
                nb::block!(uart.write(b)).unwrap();
                if b == b'\r' || b == b'\n' {
                    if &line[..len] == b"RESET0" || &line[..len] == b"RESET1" {
                        let id = line[5] - b'0';
                        interrupt::disable_global();
                        let actual = state(|s| {
                            if id == 0 {
                                s.w0.start(Duration::from_millis(100), Mode::Reset).unwrap()
                            } else {
                                s.w1.start(Duration::from_millis(100), Mode::InterruptThenReset)
                                    .unwrap()
                            }
                        });
                        writeln!(
                            uart,
                            "ARM WATCHDOG{} stage_us={} expected_reset_stages={}\r",
                            id,
                            actual.as_micros(),
                            if id == 0 { 1 } else { 2 }
                        )
                        .unwrap();
                        nb::block!(uart.flush()).unwrap();
                        delay(hz, 2000);
                        panic!("watchdog did not reset");
                    }
                    len = 0;
                } else if len < line.len() {
                    line[len] = b;
                    len += 1;
                }
            }
        }
    }
}
