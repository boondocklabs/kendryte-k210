//! Read-only async SD-card benchmark with LCD progress and transfer rate.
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
            lcd::{Canvas, Color, Lcd, MaixDockBus},
            mmc::{self, Config},
            pac,
            serial::Serial,
        },
    };
    use embassy_time::{Duration, Instant, Timer, with_timeout};
    use embedded_graphics::{
        mono_font::{
            MonoFont, MonoTextStyle,
            ascii::{FONT_6X10, FONT_10X20},
        },
        prelude::*,
        text::{Baseline, Text},
    };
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
    struct Line {
        bytes: [u8; 64],
        len: usize,
    }
    impl Line {
        fn new() -> Self {
            Self {
                bytes: [0; 64],
                len: 0,
            }
        }
        fn text(&self) -> &str {
            core::str::from_utf8(&self.bytes[..self.len]).unwrap()
        }
    }
    impl core::fmt::Write for Line {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            if s.len() > self.bytes.len() - self.len {
                return Err(core::fmt::Error);
            }
            self.bytes[self.len..self.len + s.len()].copy_from_slice(s.as_bytes());
            self.len += s.len();
            Ok(())
        }
    }
    fn small(lcd: &mut Lcd<MaixDockBus<'_, '_>>, s: &str, x: i32, y: i32, color: Color) {
        Text::new(s, Point::new(x, y), MonoTextStyle::new(&FONT_6X10, color))
            .draw(lcd)
            .unwrap();
    }
    fn big(lcd: &mut Lcd<MaixDockBus<'_, '_>>, s: &str, x: i32, y: i32, color: Color) {
        Text::new(s, Point::new(x, y), MonoTextStyle::new(&FONT_10X20, color))
            .draw(lcd)
            .unwrap();
    }
    struct Label {
        old: [u8; 64],
        len: usize,
        color: Color,
    }
    impl Label {
        fn new() -> Self {
            Self {
                old: [b' '; 64],
                len: 0,
                color: Color::BLACK,
            }
        }
        fn update(
            &mut self,
            lcd: &mut Lcd<MaixDockBus<'_, '_>>,
            text: &str,
            x: u16,
            y: u16,
            font: &MonoFont<'_>,
            color: Color,
        ) {
            let w = font.character_size.width as usize;
            let h = font.character_size.height as usize;
            assert!(text.len() <= self.old.len() && w * h <= 200);
            for n in 0..self.len.max(text.len()) {
                let before = if n < self.len { self.old[n] } else { b' ' };
                let after = text.as_bytes().get(n).copied().unwrap_or(b' ');
                if before == after && self.color == color {
                    continue;
                }
                let mut old = [Color::BLACK; 200];
                let mut new = [Color::BLACK; 200];
                for (pixels, ch, c) in [(&mut old, before, self.color), (&mut new, after, color)] {
                    let mut canvas = Canvas::new(&mut pixels[..w * h], w as u16, h as u16).unwrap();
                    let b = [ch];
                    Text::with_baseline(
                        core::str::from_utf8(&b).unwrap(),
                        Point::zero(),
                        MonoTextStyle::new(font, c),
                        Baseline::Top,
                    )
                    .draw(&mut canvas)
                    .unwrap();
                }
                for i in 0..w * h {
                    if old[i] != new[i] {
                        lcd.fill_rect(x + (n * w + i % w) as u16, y + (i / w) as u16, 1, 1, new[i])
                            .unwrap();
                    }
                }
            }
            self.old[..text.len()].copy_from_slice(text.as_bytes());
            self.len = text.len();
            self.color = color;
        }
    }
    struct Hud {
        labels: [Label; 5],
        bar: u16,
        bar_ready: bool,
    }
    impl Hud {
        fn new() -> Self {
            Self {
                labels: core::array::from_fn(|_| Label::new()),
                bar: 0,
                bar_ready: false,
            }
        }
    }
    fn screen(
        lcd: &mut Lcd<MaixDockBus<'_, '_>>,
        hud: &mut Hud,
        done: u64,
        total: u64,
        ms: u64,
        pass: u32,
        complete: bool,
    ) {
        let pct = done * 1000 / total.max(1);
        let bytes = done * 512;
        let target = total * 512;
        let rate = bytes * 1000 / (ms.max(1) * 1024);
        // Compose changed glyphs offscreen, then write only changed pixels.
        // This avoids a visible black clear phase and long polling SPI bursts.
        let mut l = Line::new();
        write!(l, "{}.{:01}%", pct / 10, pct % 10).unwrap();
        hud.labels[0].update(lcd, l.text(), 12, 59, &FONT_10X20, Color::CYAN);
        let background = Color::new(6, 12, 6);
        if !hud.bar_ready {
            for y in 84..100 {
                for x in 12..308 {
                    lcd.fill_rect(x, y, 1, 1, background).unwrap();
                }
            }
            hud.bar_ready = true;
        }
        let width = (done * 292 / total.max(1)) as u16;
        for x in width.min(hud.bar)..width.max(hud.bar) {
            for y in 86..98 {
                lcd.fill_rect(
                    14 + x,
                    y,
                    1,
                    1,
                    if width > hud.bar {
                        Color::CYAN
                    } else {
                        background
                    },
                )
                .unwrap();
            }
        }
        hud.bar = width;
        let mut l = Line::new();
        write!(
            l,
            "{}.{:01} / {}.{:01} MiB",
            bytes / 1048576,
            (bytes % 1048576) * 10 / 1048576,
            target / 1048576,
            (target % 1048576) * 10 / 1048576
        )
        .unwrap();
        hud.labels[1].update(lcd, l.text(), 12, 110, &FONT_6X10, Color::WHITE);
        let mut l = Line::new();
        write!(l, "Rate: {} KiB/s", rate).unwrap();
        hud.labels[2].update(lcd, l.text(), 12, 134, &FONT_10X20, Color::WHITE);
        let mut l = Line::new();
        write!(l, "Elapsed: {}.{:01} s", ms / 1000, (ms % 1000) / 100).unwrap();
        hud.labels[3].update(lcd, l.text(), 12, 167, &FONT_6X10, Color::WHITE);
        let mut l = Line::new();
        write!(
            l,
            "Pass {} / {}",
            pass,
            if complete { "COMPLETE" } else { "READING" }
        )
        .unwrap();
        hud.labels[4].update(
            lcd,
            l.text(),
            12,
            185,
            &FONT_6X10,
            if complete { Color::GREEN } else { Color::WHITE },
        );
    }
    fn echo(uart: &mut Serial<'_, '_>) {
        for _ in 0..32 {
            match embedded_hal_nb::serial::Read::read(uart) {
                Ok(b) => uart.write_all(&[b]),
                Err(_) => break,
            }
        }
    }
    #[embassy_kendryte::task]
    async fn run(
        parts: (pac::SPI0, pac::DVP, pac::SPI1),
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        dma: Dma<'static, 'static>,
        mut uart: Serial<'static, 'static>,
    ) {
        let (spi0, dvp, spi1) = parts;
        let mut dma = dma.into_async(Irqs);
        // SD owns async DMA. Small LCD updates use the separate SPI0 polling
        // path, leaving DMA exclusively borrowed by the card's SPI1 bus.
        let bus = MaixDockBus::new(spi0, dvp, io, clocks, 10000000).unwrap();
        let mut delay = hal::delay::Delay::new(clocks);
        let mut lcd = Lcd::new(bus, &mut delay).unwrap();
        lcd.clear(Color::BLACK).unwrap();
        big(&mut lcd, "SD CARD READ TEST", 12, 25, Color::CYAN);
        small(&mut lcd, "INITIALIZING CARD...", 12, 42, Color::WHITE);
        small(&mut lcd, "READ ONLY / CRC CHECKED", 12, 224, Color::GREEN);
        let mut card = mmc::maix_dock_async(
            spi1,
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
        let mut buffer = [[0u8; 512]; 64];
        let mut pass = 0u32;
        let mut offset = 0u64;
        let mut ready = false;
        let mut hud = Hud::new();
        loop {
            let info = match with_timeout(Duration::from_secs(10), card.initialize()).await {
                Ok(Ok(i)) => i,
                _ => {
                    lcd.fill_rect(12, 52, 296, 150, Color::BLACK).unwrap();
                    big(&mut lcd, "CARD INIT ERROR", 12, 90, Color::RED);
                    small(&mut lcd, "CHECK CARD / RETRY IN 5S", 12, 116, Color::WHITE);
                    hud = Hud::new();
                    writeln!(uart, "SD LCD initialization retry\r").unwrap();
                    for _ in 0..50 {
                        Timer::after_millis(100).await;
                        echo(&mut uart);
                    }
                    continue;
                }
            };
            if offset >= info.blocks {
                offset = 0;
            }
            lcd.fill_rect(12, 29, 296, 18, Color::BLACK).unwrap();
            let mut cap = Line::new();
            write!(
                cap,
                "{} MiB {:?}",
                info.capacity_bytes() / 1048576,
                info.kind
            )
            .unwrap();
            small(&mut lcd, cap.text(), 12, 42, Color::WHITE);
            let target = (8 * 1024 * 1024 / 512u64).min(info.blocks - offset);
            let mut done = 0u64;
            pass = pass.wrapping_add(1);
            screen(&mut lcd, &mut hud, done, target, 0, pass, false);
            let started = Instant::now();
            let interval = Duration::from_micros(33_333);
            let mut next = started + interval;
            let mut next_log = started + Duration::from_secs(1);
            let mut frames = 0u64;
            let mut read_us = 0u64;
            let mut draw_us = 0u64;
            let mut failed = false;
            let before = BEATS.load(Ordering::Relaxed);
            let dma_before = hal::dma::interrupt_count();
            while done < target {
                let n = (target - done).min(buffer.len() as u64) as usize;
                let read_started = Instant::now();
                if !matches!(
                    with_timeout(
                        Duration::from_secs(5),
                        card.read_blocks((offset + done) as u32, &mut buffer[..n])
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    failed = true;
                    break;
                }
                read_us += read_started.elapsed().as_micros();
                done += n as u64;
                if Instant::now() >= next || done == target {
                    let ms = started.elapsed().as_millis();
                    let draw_started = Instant::now();
                    screen(&mut lcd, &mut hud, done, target, ms, pass, done == target);
                    draw_us += draw_started.elapsed().as_micros();
                    frames += 1;
                    if Instant::now() >= next_log || done == target {
                        writeln!(
                            uart,
                            "SD LCD pass={} blocks={}/{} rate_kib_s={} elapsed_ms={} beats={}\r",
                            pass,
                            done,
                            target,
                            done * 512 * 1000 / (ms.max(1) * 1024),
                            ms,
                            BEATS.load(Ordering::Relaxed)
                        )
                        .unwrap();
                        next_log = Instant::now() + Duration::from_secs(1);
                    }
                    next += interval;
                    if next < Instant::now() {
                        next = Instant::now() + interval;
                    }
                    echo(&mut uart);
                    if !ready {
                        assert!(BEATS.load(Ordering::Relaxed) > before);
                        assert!(hal::dma::interrupt_count() > dma_before);
                        writeln!(uart,"PASS SD LCD async CRC reads/progress/rate\r\nREADY echo: read-only SD LCD benchmark running\r").unwrap();
                        ready = true;
                    }
                }
            }
            if failed {
                lcd.fill_rect(12, 52, 296, 150, Color::BLACK).unwrap();
                big(&mut lcd, "CARD READ ERROR", 12, 90, Color::RED);
                small(&mut lcd, "REINITIALIZING IN 5S", 12, 116, Color::WHITE);
                hud = Hud::new();
                writeln!(uart, "SD LCD read retry\r").unwrap();
                for _ in 0..50 {
                    Timer::after_millis(100).await;
                    echo(&mut uart);
                }
                continue;
            }
            let ms = started.elapsed().as_millis();
            writeln!(
                uart,
                "PASS SD LCD complete pass={} bytes={} elapsed_ms={} rate_kib_s={} frames={} fps_x10={} read_us={} draw_us={}\r",
                pass,
                done * 512,
                ms,
                done * 512 * 1000 / (ms.max(1) * 1024),frames,frames*10000/ms.max(1),read_us,draw_us
            )
            .unwrap();
            offset += target;
            for _ in 0..30 {
                Timer::after_millis(100).await;
                echo(&mut uart);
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
        writeln!(uart, "\r\nK210 SD LCD READ ONLY BENCHMARK\r").unwrap();
        let workspace = unsafe { &mut *core::ptr::addr_of_mut!(super::WORKSPACE) };
        let dma = Dma::new(p.DMAC, workspace, clocks).unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        for id in [27, 28] {
            let src = Source::new(id).unwrap();
            plic.set_priority(src, 3).unwrap();
            plic.enable(src);
        }
        unsafe {
            PLIC = Some(plic);
            embassy_kendryte::init(Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|s| {
            s.spawn(heartbeat().unwrap());
            s.spawn(run((p.SPI0, p.DVP, p.SPI1), clocks, io, dma, uart).unwrap());
        });
    }
}
