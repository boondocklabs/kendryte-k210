//! Embassy microphone -> async APU -> async hardware FFT -> live LCD spectrum.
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
#[unsafe(link_section = ".dma.lcd")]
static mut LCD_STAGING: kendryte_k210::lcd::FrameBuffer = kendryte_k210::lcd::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
static mut PIXELS: [kendryte_k210::lcd::Color; 320 * 240] =
    [kendryte_k210::lcd::Color::new(0, 0, 0); 320 * 240];
#[cfg(any(target_arch = "riscv64", test))]
#[path = "../../k210-hal/examples/support/spectrum.rs"]
mod spectrum;
#[cfg(target_arch = "riscv64")]
mod hardware {
    use super::{Line, spectrum};
    use core::{
        fmt::Write as _,
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_kendryte::{
        Executor,
        hal::{
            self,
            apu::{Apu, MaixDockMic},
            clock::{Clocks, Hertz},
            dma::Dma,
            fft::{Complex, Config, Fft},
            gpio::{Output, Pin},
            interrupt::{self, Cause, Machine, Plic, Source},
            io::{Io, Pull},
            lcd::{Canvas, Color, Lcd, MaixDockBus},
            pac,
            serial::Serial,
        },
    };
    use embassy_time::{Duration, Timer, with_timeout};
    use embedded_graphics::{
        mono_font::{
            MonoTextStyle,
            ascii::{FONT_6X10, FONT_10X20},
        },
        prelude::*,
        text::Text,
    };
    use embedded_hal::digital::{OutputPin, PinState};
    use spectrum::{BARS, HEIGHT, POINTS};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    struct Irqs;
    // SAFETY: the installed dispatcher services sources 5,27,28 on hart 0.
    unsafe impl interrupt::Binding<hal::dma::InterruptHandler> for Irqs {}
    unsafe impl interrupt::Binding<hal::apu::InterruptHandler> for Irqs {}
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
                    match claim.source().id() {
                        5 => hal::apu::InterruptHandler::on_interrupt(),
                        27 | 28 => hal::dma::InterruptHandler::on_interrupt(),
                        _ => panic!("unexpected PLIC source"),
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
    #[embassy_kendryte::task]
    async fn run(
        peripherals: (pac::SPI0, pac::DVP, pac::FFT, pac::APU, pac::I2S0),
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        mut uart: Serial<'static, 'static>,
        dma: Dma<'static, 'static>,
    ) {
        let (spi0, dvp, fft, apu, i2s) = peripherals;
        let mut dma = dma.into_async(Irqs);
        let mut delay = embassy_time::Delay;
        writeln!(uart, "\r\nK210 EMBASSY SPECTRUM cpu={}\r", clocks.cpu().0).unwrap();
        let bus = MaixDockBus::new(spi0, dvp, io, clocks, 10_000_000).unwrap();
        let staging = unsafe { &mut *core::ptr::addr_of_mut!(super::LCD_STAGING) };
        let init = embassy_futures::select::select(
            Lcd::new_async(bus, staging, &mut dma, &mut delay),
            async {
                Timer::after_secs(2).await;
                let d = unsafe { &*pac::DMAC::ptr() };
                let s = unsafe { &*pac::SPI0::ptr() };
                (
                    d.chen.read().bits(),
                    d.channel[0].intstatus.read().bits(),
                    d.channel[0].sar.read().bits(),
                    d.channel[0].block_ts.read().bits(),
                    s.sr.read().bits(),
                    s.txflr.read().bits(),
                    s.ctrlr0.read().bits(),
                    s.spi_ctrlr0.read().bits(),
                    hal::dma::interrupt_count(),
                )
            },
        )
        .await;
        let mut display = match init {
            embassy_futures::select::Either::First(result) => result.unwrap(),
            embassy_futures::select::Either::Second(snapshot) => {
                writeln!(uart, "FAIL: LCD init snapshot {:?}\r", snapshot).unwrap();
                panic!("LCD init timeout");
            }
        };
        writeln!(uart, "ASYNC LCD initialized\r").unwrap();
        // Cancel after the large pixel DMA has started, before any recovery can
        // hide a missing destructor. Commands use blocks of at most four words.
        let selected = with_timeout(
            Duration::from_millis(500),
            embassy_futures::select::select(
                display.clear(&mut dma, Color::CYAN),
                core::future::poll_fn(|cx| {
                    let d = unsafe { &*pac::DMAC::ptr() };
                    if d.chen.read().bits() & 1 != 0 && d.channel[0].block_ts.read().bits() >= 1024
                    {
                        core::task::Poll::Ready(())
                    } else {
                        cx.waker().wake_by_ref();
                        core::task::Poll::Pending
                    }
                }),
            ),
        )
        .await
        .unwrap();
        assert!(matches!(
            selected,
            embassy_futures::select::Either::Second(())
        ));
        let d = unsafe { &*pac::DMAC::ptr() };
        let spi = unsafe { &*pac::SPI0::ptr() };
        assert_eq!(d.chen.read().bits() & 1, 0);
        assert_eq!(
            spi.ser.read().bits() | spi.ssienr.read().bits() | spi.dmacr.read().bits(),
            0
        );
        // Cached/stack inputs, odd counts (16-bit DMA) and packed pairs (32-bit).
        display
            .blit(
                &mut dma,
                0,
                0,
                3,
                1,
                &[Color::RED, Color::GREEN, Color::BLUE],
            )
            .await
            .unwrap();
        display
            .blit_words_dma(&mut dma, 0, 2, 4, 1, &[0xf800_07e0, 0x001f_ffff])
            .await
            .unwrap();
        writeln!(
            uart,
            "PASS ASYNC LCD pixel DMA cancellation/recovery and odd/packed sources\r"
        )
        .unwrap();
        let pixels = unsafe { &mut *core::ptr::addr_of_mut!(super::PIXELS) };
        let mut lcd = Canvas::new(pixels, 320, 240).unwrap();
        lcd.clear(Color::BLACK).unwrap();
        let white = MonoTextStyle::new(&FONT_6X10, Color::WHITE);
        Text::new(
            "EMBASSY AUDIO",
            Point::new(12, 22),
            MonoTextStyle::new(&FONT_10X20, Color::CYAN),
        )
        .draw(&mut lcd)
        .unwrap();
        Text::new("ASYNC MIC > APU > HARDWARE FFT", Point::new(12, 37), white)
            .draw(&mut lcd)
            .unwrap();
        Text::new("512 POINTS / HANN / GAIN x8", Point::new(12, 49), white)
            .draw(&mut lcd)
            .unwrap();
        for (y, label) in [(64, "  0"), (107, "-24"), (150, "-48"), (193, "-72")] {
            Text::new(label, Point::new(0, y), white)
                .draw(&mut lcd)
                .unwrap();
        }
        lcd.fill_rect(23, 60, 1, 131, Color::new(9, 18, 9)).unwrap();
        lcd.fill_rect(23, 190, 289, 1, Color::new(9, 18, 9))
            .unwrap();
        for (x, label) in [
            (24, "0"),
            (93, "2k"),
            (167, "4k"),
            (240, "6k"),
            (286, "7.8k"),
        ] {
            Text::new(label, Point::new(x, 204), white)
                .draw(&mut lcd)
                .unwrap();
        }
        with_timeout(
            Duration::from_millis(500),
            display.present(&mut dma, &mut lcd),
        )
        .await
        .unwrap()
        .unwrap();
        let mut fft = Fft::new(fft, clocks).into_async();
        let mut apu = Apu::new(apu, i2s, clocks).into_async(Irqs);
        critical_section::with(|_| {
            let plic = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
            plic.set_priority(Source::new(5).unwrap(), 3).unwrap();
            plic.enable(Source::new(5).unwrap());
        });
        let _mic = MaixDockMic::new(io).unwrap();
        let rate = apu.configure_receiver(16_000, 1).unwrap();
        apu.select_direction(0).unwrap();
        apu.set_decimation(1, 1, 16).unwrap();
        apu.set_gain(1024).unwrap();
        let mut samples = [0i16; POINTS];
        let mut input = [Complex::default(); POINTS];
        let mut output = [Complex::default(); POINTS];
        let mut heights = [0u16; BARS];
        let mut peaks = [0u16; BARS];
        let mut frames = 0u32;
        let mut clip_count = 0u32;
        let mut progress = (0u32, 0u32, 0u32, 0u32);
        let start = embassy_time::Instant::now();
        loop {
            // Capture fresh independent blocks between async LCD updates.
            apu.recover(&mut dma);
            apu.start_voice(1);
            match with_timeout(
                Duration::from_millis(500),
                apu.read_voice(&mut dma, &mut samples),
            )
            .await
            {
                Ok(Ok(())) => {}
                error => {
                    apu.recover(&mut dma);
                    writeln!(uart, "SPECTRUM capture retry {:?}\r", error).unwrap();
                    Timer::after_millis(50).await;
                    continue;
                }
            }
            apu.stop();
            let clipped = spectrum::prepare(&samples, &mut input);
            clip_count += u32::from(clipped);
            with_timeout(
                Duration::from_millis(100),
                fft.transform(
                    &mut dma,
                    &input,
                    &mut output,
                    Config {
                        shift_mask: 0x1ff,
                        ..Config::forward()
                    },
                ),
            )
            .await
            .unwrap()
            .unwrap();
            let frame = spectrum::analyze(&output, rate.0);
            let old_heights = heights;
            let old_peaks = peaks;
            spectrum::smooth(&frame, &mut heights, &mut peaks);
            for index in 0..BARS {
                let x = 24 + index as u16 * 9;
                let color = Color::new((index as u8).min(31), 48, 31 - index as u8);
                if heights[index] > old_heights[index] {
                    lcd.fill_rect(
                        x,
                        190 - heights[index],
                        7,
                        heights[index] - old_heights[index],
                        color,
                    )
                    .unwrap();
                } else if heights[index] < old_heights[index] {
                    lcd.fill_rect(
                        x,
                        190 - old_heights[index],
                        7,
                        old_heights[index] - heights[index],
                        Color::BLACK,
                    )
                    .unwrap();
                }
                if old_peaks[index] > 0 && old_peaks[index] != peaks[index] {
                    let background = if old_peaks[index] <= heights[index] {
                        color
                    } else {
                        Color::BLACK
                    };
                    lcd.fill_rect(x, 190 - old_peaks[index], 7, 1, background)
                        .unwrap();
                }
                if peaks[index] > 0 {
                    lcd.fill_rect(x, 190 - peaks[index], 7, 1, Color::WHITE)
                        .unwrap();
                }
                embassy_futures::yield_now().await;
            }
            frames = frames.wrapping_add(1);
            if frames == 1 || frames.is_multiple_of(16) {
                let now = (
                    hal::apu::interrupt_count(),
                    hal::dma::interrupt_count(),
                    BEATS.load(Ordering::Relaxed),
                    embassy_kendryte::idle_count(),
                );
                assert!(now.0.wrapping_sub(progress.0) > 0 && now.1.wrapping_sub(progress.1) > 0);
                assert!(now.2.wrapping_sub(progress.2) > 0 && now.3.wrapping_sub(progress.3) > 0);
                progress = now;
                let fps10 = (u64::from(frames) * 10_000_000)
                    .checked_div(start.elapsed().as_micros())
                    .unwrap_or(0);
                let mut line = Line::new();
                write!(
                    line,
                    "PEAK {:4} Hz  REL {:3} dB",
                    frame.peak_hz,
                    frame.level_db10 / 10
                )
                .unwrap();
                lcd.fill_rect(0, 210, 320, 12, Color::BLACK).unwrap();
                Text::new(line.as_str(), Point::new(12, 220), white)
                    .draw(&mut lcd)
                    .unwrap();
                line.clear();
                write!(
                    line,
                    "{}.{:01} FPS  {} Hz  {}",
                    fps10 / 10,
                    fps10 % 10,
                    rate.0,
                    if clipped { "CLIP" } else { "    " }
                )
                .unwrap();
                lcd.fill_rect(0, 225, 320, 15, Color::BLACK).unwrap();
                Text::new(line.as_str(), Point::new(12, 237), white)
                    .draw(&mut lcd)
                    .unwrap();
                writeln!(
                uart,
                "ASYNC SPECTRUM frame={} peak_hz={} level_db10={} fps10={} clips={} range={}..{} apu_irq={} dma_irq={} beats={} idle={}\r",
                frames,
                frame.peak_hz,
                frame.level_db10,
                fps10,
                clip_count,
                samples.iter().min().unwrap(),
                samples.iter().max().unwrap(),
                hal::apu::interrupt_count(),
                hal::dma::interrupt_count(),
                BEATS.load(Ordering::Relaxed),
                embassy_kendryte::idle_count()
            )
            .unwrap();
            }
            with_timeout(
                Duration::from_millis(500),
                display.present(&mut dma, &mut lcd),
            )
            .await
            .unwrap()
            .unwrap();
            if frames == 3 {
                assert!(hal::apu::interrupt_count() > 0 && hal::dma::interrupt_count() > 0);
                assert!(BEATS.load(Ordering::Relaxed) > 0 && embassy_kendryte::idle_count() > 0);
                writeln!(uart,"PASS EMBASSY spectrum: async microphone + APU + FFT + DMA LCD\r\nREADY echo: Embassy spectrum running\r").unwrap();
            }
            while let Ok(byte) = embedded_hal_nb::serial::Read::read(&mut uart) {
                while embedded_hal_nb::serial::Write::write(&mut uart, byte).is_err() {
                    embassy_futures::yield_now().await;
                }
            }
            debug_assert!(heights.iter().all(|height| *height <= HEIGHT));
        }
    }
    #[unsafe(no_mangle)]
    extern "C" fn rust_main() -> ! {
        let p = pac::Peripherals::take().unwrap();
        // SRAM-loader test presets only, before freezing ownership. Preserve CPU.
        p.SYSCTL.pll2.modify(|_, w| unsafe {
            w.ckin_sel()
                .bits(0)
                .bypass()
                .set_bit()
                .out_en()
                .set_bit()
                .pwrd()
                .set_bit()
                .reset()
                .clear_bit()
        });
        let clocks = CLOCKS.init(Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap());
        let io = IO.init(Io::new(p.GPIOHS, p.FPIOA, clocks));
        let mut uart =
            Serial::new::<5, 4>(p.UARTHS, io, clocks, 115200).unwrap_or_else(|_| panic!("uart"));
        writeln!(uart, "\r\nK210 EMBASSY SPECTRUM BOOT\r").unwrap();
        let led = io
            .gpio::<0, 12>(Pull::Floating)
            .unwrap()
            .into_output(PinState::High);
        let workspace = unsafe { &mut *core::ptr::addr_of_mut!(super::WORKSPACE) };
        let dma = Dma::new(p.DMAC, workspace, clocks).unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        // APU may still be generating events from the SRAM-loaded predecessor.
        // Keep source 5 masked until the new APU owner has masked/cleared it.
        for id in [27, 28] {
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
            s.spawn(run((p.SPI0, p.DVP, p.FFT, p.APU, p.I2S0), clocks, io, uart, dma).unwrap());
        })
    }
}

#[cfg(target_arch = "riscv64")]
struct Line {
    bytes: [u8; 64],
    len: usize,
}
#[cfg(target_arch = "riscv64")]
impl Line {
    fn new() -> Self {
        Self {
            bytes: [0; 64],
            len: 0,
        }
    }
    fn clear(&mut self) {
        self.len = 0;
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap()
    }
}
#[cfg(target_arch = "riscv64")]
impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        if self.len + s.len() > self.bytes.len() {
            return Err(core::fmt::Error);
        }
        self.bytes[self.len..self.len + s.len()].copy_from_slice(s.as_bytes());
        self.len += s.len();
        Ok(())
    }
}
