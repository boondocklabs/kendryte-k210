//! Live Open-Meteo weather over stock ESP8285 AT sockets, async LCD DMA.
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
#[cfg(any(target_arch = "riscv64", test))]
#[cfg_attr(not(target_arch = "riscv64"), allow(dead_code))]
#[path = "support/weather.rs"]
mod weather;
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.workspace")]
static mut WORKSPACE: kendryte_k210::dma::Workspace = kendryte_k210::dma::Workspace::new();
#[cfg(target_arch = "riscv64")]
#[unsafe(link_section = ".dma.lcd")]
static mut LCD_STAGING: kendryte_k210::lcd::FrameBuffer = kendryte_k210::lcd::FrameBuffer::uninit();
#[cfg(target_arch = "riscv64")]
static mut PIXELS: [kendryte_k210::lcd::Color; 320 * 240] =
    [kendryte_k210::lcd::Color::new(0, 0, 0); 320 * 240];
#[cfg(target_arch = "riscv64")]
mod hardware {
    use super::weather::{self, Weather};
    use core::{
        fmt::{self, Write},
        sync::atomic::{AtomicU32, Ordering},
    };
    use embassy_kendryte::{
        Executor,
        hal::{
            self,
            clint::Clint,
            clock::{Clocks, Hertz},
            dma::{AsyncDma, Dma},
            interrupt::{self, Cause, Machine, Plic, Source},
            io::Io,
            lcd::{Canvas, Color, Lcd, MaixDockBus},
            pac,
            serial::Serial,
            wifi::AsyncMaixDockWifi,
        },
    };
    use embassy_time::{Duration, Instant, Timer, with_timeout};
    use embedded_graphics::{
        mono_font::{
            MonoTextStyle,
            ascii::{FONT_6X10, FONT_10X20},
        },
        prelude::*,
        primitives::{Circle, Line, PrimitiveStyle, Rectangle},
        text::Text,
    };
    use embedded_io_async::{Read as _, Write as _};
    use static_cell::StaticCell;
    static CLOCKS: StaticCell<Clocks> = StaticCell::new();
    static IO: StaticCell<Io<'static>> = StaticCell::new();
    static EXECUTOR: StaticCell<Executor> = StaticCell::new();
    static BEATS: AtomicU32 = AtomicU32::new(0);
    static mut PLIC: Option<Plic> = None;
    const HOST: &str = "api.open-meteo.com";
    const SSID: &str = match option_env!("K210_WIFI_SSID") {
        Some(v) => v,
        None => "",
    };
    const PASSWORD: &str = match option_env!("K210_WIFI_PASSWORD") {
        Some(v) => v,
        None => "",
    };
    const LAT: &str = match option_env!("K210_WEATHER_LATITUDE") {
        Some(v) => v,
        None => "49.2827",
    };
    const LON: &str = match option_env!("K210_WEATHER_LONGITUDE") {
        Some(v) => v,
        None => "-123.1207",
    };
    const CITY: &str = match option_env!("K210_WEATHER_LOCATION") {
        Some(v) => v,
        None => "Vancouver",
    };
    const BG: Color = Color::new(1, 4, 8);
    struct Irqs;
    unsafe impl interrupt::Binding<hal::wifi::InterruptHandler> for Irqs {}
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
                let plic = unsafe { (&mut *core::ptr::addr_of_mut!(PLIC)).as_mut().unwrap() };
                while let Some(claim) = plic.claim().unwrap() {
                    match claim.source().id() {
                        12 => hal::wifi::InterruptHandler::on_interrupt(),
                        27 | 28 => hal::dma::InterruptHandler::on_interrupt(),
                        _ => panic!("unexpected source"),
                    }
                    claim.complete();
                }
            }
            _ => panic!("unexpected trap"),
        }
    }
    struct Buffer<const N: usize> {
        bytes: [u8; N],
        used: usize,
    }
    impl<const N: usize> Buffer<N> {
        fn new() -> Self {
            Self {
                bytes: [0; N],
                used: 0,
            }
        }
        fn as_str(&self) -> &str {
            core::str::from_utf8(&self.bytes[..self.used]).unwrap()
        }
    }
    impl<const N: usize> fmt::Write for Buffer<N> {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            let end = self
                .used
                .checked_add(s.len())
                .filter(|&n| n <= N)
                .ok_or(fmt::Error)?;
            self.bytes[self.used..end].copy_from_slice(s.as_bytes());
            self.used = end;
            Ok(())
        }
    }
    fn text(canvas: &mut Canvas<'_>, s: &str, x: i32, y: i32, big: bool, color: Color) {
        Text::new(
            s,
            Point::new(x, y),
            MonoTextStyle::new(if big { &FONT_10X20 } else { &FONT_6X10 }, color),
        )
        .draw(canvas)
        .unwrap();
    }
    fn render(canvas: &mut Canvas<'_>, value: Option<Weather>, status: &str) {
        canvas.clear(BG).unwrap();
        canvas
            .fill_rect(0, 0, 320, 37, Color::new(2, 13, 18))
            .unwrap();
        text(canvas, "WEATHER", 14, 25, true, Color::CYAN);
        text(canvas, CITY, 14, 59, false, Color::WHITE);
        if let Some(w) = value {
            let mut line = Buffer::<80>::new();
            write!(line, "{:.1} C", w.temperature).unwrap();
            text(canvas, line.as_str(), 14, 103, true, Color::WHITE);
            text(canvas, w.description(), 14, 128, false, Color::CYAN);
            line = Buffer::new();
            write!(line, "Feels {:.1} C", w.feels_like).unwrap();
            text(canvas, line.as_str(), 14, 155, false, Color::WHITE);
            line = Buffer::new();
            write!(line, "Humidity {}%   Wind {:.1} km/h", w.humidity, w.wind).unwrap();
            text(canvas, line.as_str(), 14, 177, false, Color::WHITE);
            text(canvas, w.time(), 14, 198, false, Color::WHITE);
            // Simple weather icon drawn in the same completed CPU canvas.
            let sunny = w.code <= 1;
            Circle::new(Point::new(248, 60), 42)
                .into_styled(PrimitiveStyle::with_fill(if sunny {
                    Color::YELLOW
                } else {
                    Color::new(16, 35, 20)
                }))
                .draw(canvas)
                .unwrap();
            if !sunny {
                Rectangle::new(Point::new(227, 86), Size::new(66, 18))
                    .into_styled(PrimitiveStyle::with_fill(Color::WHITE))
                    .draw(canvas)
                    .unwrap();
                Circle::new(Point::new(227, 72), 32)
                    .into_styled(PrimitiveStyle::with_fill(Color::WHITE))
                    .draw(canvas)
                    .unwrap();
                if w.code >= 51 {
                    for x in [237, 256, 275] {
                        Line::new(Point::new(x, 113), Point::new(x - 5, 124))
                            .into_styled(PrimitiveStyle::with_stroke(Color::CYAN, 2))
                            .draw(canvas)
                            .unwrap();
                    }
                }
            }
        } else {
            text(
                canvas,
                "Connecting to Wi-Fi...",
                14,
                102,
                false,
                Color::WHITE,
            );
            text(
                canvas,
                "Waiting for live weather",
                14,
                128,
                false,
                Color::CYAN,
            );
        }
        text(
            canvas,
            "Weather data: Open-Meteo.com",
            14,
            215,
            false,
            Color::WHITE,
        );
        footer(canvas, status);
    }
    fn footer(canvas: &mut Canvas<'_>, status: &str) {
        canvas
            .fill_rect(0, 223, 320, 17, Color::new(2, 13, 18))
            .unwrap();
        text(canvas, status, 10, 235, false, Color::CYAN);
    }
    #[derive(Debug)]
    enum FetchError {
        Network,
        Timeout,
        Full,
        Config,
        Decode(weather::Error),
    }
    impl From<weather::Error> for FetchError {
        fn from(e: weather::Error) -> Self {
            Self::Decode(e)
        }
    }
    async fn fetch(
        wifi: &mut AsyncMaixDockWifi<'_, '_, embassy_time::Delay>,
        response: &mut [u8; 4096],
    ) -> Result<Weather, FetchError> {
        let latitude: f32 = LAT.parse().map_err(|_| FetchError::Config)?;
        let longitude: f32 = LON.parse().map_err(|_| FetchError::Config)?;
        if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
            return Err(FetchError::Config);
        }
        let mut request = Buffer::<512>::new();
        write!(request,"GET /v1/forecast?latitude={latitude:.4}&longitude={longitude:.4}&current=temperature_2m,relative_humidity_2m,apparent_temperature,weather_code,wind_speed_10m&timezone=auto HTTP/1.0\r\nHost: {HOST}\r\nAccept: application/json\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n").map_err(|_|FetchError::Config)?;
        wifi.tcp_connect(HOST, 80)
            .await
            .map_err(|_| FetchError::Network)?;
        wifi.write_all(&request.bytes[..request.used])
            .await
            .map_err(|_| FetchError::Network)?;
        let mut used = 0;
        loop {
            if used == response.len() {
                return Err(FetchError::Full);
            }
            let end = (used + 512).min(response.len());
            let n = wifi
                .read(&mut response[used..end])
                .await
                .map_err(|_| FetchError::Network)?;
            if n == 0 {
                break;
            }
            used += n;
        }
        wifi.tcp_close().await.map_err(|_| FetchError::Network)?;
        Ok(weather::parse_json(weather::http_body(
            &mut response[..used],
        )?)?)
    }
    async fn present(
        lcd: &mut Lcd<MaixDockBus<'static, 'static>, hal::mode::Async>,
        dma: &mut AsyncDma<'static>,
        canvas: &mut Canvas<'_>,
    ) {
        with_timeout(Duration::from_secs(2), lcd.present(dma, canvas))
            .await
            .unwrap()
            .unwrap();
    }
    #[embassy_kendryte::task]
    async fn heartbeat() {
        loop {
            Timer::after_millis(2).await;
            BEATS.fetch_add(1, Ordering::Relaxed);
        }
    }
    #[embassy_kendryte::task]
    async fn run(
        spi: pac::SPI0,
        dvp: pac::DVP,
        clocks: &'static Clocks,
        io: &'static Io<'static>,
        dma: Dma<'static, 'static>,
        mut wifi: AsyncMaixDockWifi<'static, 'static, embassy_time::Delay>,
        mut uart: Serial<'static, 'static>,
    ) {
        assert!(CITY.len() <= 30 && CITY.is_ascii() && !CITY.bytes().any(|b| b.is_ascii_control()));
        let mut dma = dma.into_async(Irqs);
        let mut delay = embassy_time::Delay;
        let bus = MaixDockBus::new(spi, dvp, io, clocks, 10_000_000).unwrap();
        let staging = unsafe { &mut *core::ptr::addr_of_mut!(super::LCD_STAGING) };
        let mut lcd = Lcd::new_async(bus, staging, &mut dma, &mut delay)
            .await
            .unwrap();
        let pixels = unsafe { &mut *core::ptr::addr_of_mut!(super::PIXELS) };
        let mut canvas = Canvas::new(pixels, 320, 240).unwrap();
        let mut latest = None;
        let mut connected = false;
        let mut updates = 0u32;
        let mut response = [0; 4096];
        render(&mut canvas, latest, "Connecting...");
        present(&mut lcd, &mut dma, &mut canvas).await;
        loop {
            footer(
                &mut canvas,
                if connected {
                    "Updating weather..."
                } else {
                    "Connecting to Wi-Fi..."
                },
            );
            present(&mut lcd, &mut dma, &mut canvas).await;
            let before = BEATS.load(Ordering::Relaxed);
            let result = with_timeout(Duration::from_secs(90), async {
                if !connected {
                    if SSID.is_empty() {
                        return Err(FetchError::Config);
                    }
                    wifi.reset().await;
                    wifi.initialize().await.map_err(|_| FetchError::Network)?;
                    wifi.join(SSID, PASSWORD)
                        .await
                        .map_err(|_| FetchError::Network)?;
                    connected = true;
                }
                fetch(&mut wifi, &mut response).await
            })
            .await
            .unwrap_or(Err(FetchError::Timeout));
            let ok = result.is_ok();
            match result {
                Ok(value) => {
                    latest = Some(value);
                    updates += 1;
                    render(&mut canvas, latest, "Live weather received");
                    present(&mut lcd, &mut dma, &mut canvas).await;
                    assert!(BEATS.load(Ordering::Relaxed).wrapping_sub(before) > 0);
                    let stats = wifi.rx_stats();
                    assert_eq!(stats.dropped, 0);
                    writeln!(uart,"PASS WEATHER API HTTP/JSON update={} temp_c={:.1} code={} beats={} rx={} dropped={}\r",updates,value.temperature,value.code,BEATS.load(Ordering::Relaxed),stats.received,stats.dropped).unwrap();
                    writeln!(
                        uart,
                        "PASS WEATHER LCD async DMA\r\nREADY echo: live weather on LCD\r"
                    )
                    .unwrap();
                }
                Err(error) => {
                    connected = false;
                    let detail = match &error {
                        FetchError::Decode(e) => Some(e),
                        _ => None,
                    };
                    writeln!(
                        uart,
                        "WEATHER retry error={:?} decode={:?}\r",
                        error, detail
                    )
                    .unwrap();
                    render(
                        &mut canvas,
                        latest,
                        if latest.is_some() {
                            "STALE - retrying in 30s"
                        } else {
                            "Network/API error - retry in 30s"
                        },
                    );
                    present(&mut lcd, &mut dma, &mut canvas).await;
                }
            }
            let next = Instant::now() + Duration::from_secs(if ok { 600 } else { 30 });
            while Instant::now() < next {
                let remaining = next.as_millis().saturating_sub(Instant::now().as_millis()) / 1000;
                if ok {
                    let mut status = Buffer::<64>::new();
                    write!(
                        status,
                        "Next update in {}:{:02}",
                        remaining / 60,
                        remaining % 60
                    )
                    .unwrap();
                    footer(&mut canvas, status.as_str());
                    present(&mut lcd, &mut dma, &mut canvas).await;
                }
                while let Ok(b) = embedded_hal_nb::serial::Read::read(&mut uart) {
                    uart.write_all(&[b]);
                }
                writeln!(
                    uart,
                    "WEATHER live updates={} beats={} next_s={}\r",
                    updates,
                    BEATS.load(Ordering::Relaxed),
                    remaining
                )
                .unwrap();
                Timer::after_secs(1).await;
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
        writeln!(uart, "\r\nK210 EMBASSY WEATHER\r").unwrap();
        let workspace = unsafe { &mut *core::ptr::addr_of_mut!(super::WORKSPACE) };
        let dma = Dma::new(p.DMAC, workspace, clocks).unwrap();
        let mut plic = Plic::new(p.PLIC).unwrap();
        let wifi = AsyncMaixDockWifi::new(p.UART2, io, clocks, embassy_time::Delay, Irqs).unwrap();
        for id in [12, 27, 28] {
            let source = Source::new(id).unwrap();
            plic.set_priority(source, 2).unwrap();
            plic.enable(source);
        }
        unsafe {
            PLIC = Some(plic);
            embassy_kendryte::init(Clint::new(p.CLINT, clocks), hal_trap_entry);
            interrupt::enable(Machine::External);
            interrupt::enable_global();
        }
        EXECUTOR.init(Executor::new()).run(|s| {
            s.spawn(heartbeat().unwrap());
            s.spawn(run(p.SPI0, p.DVP, clocks, io, dma, wifi, uart).unwrap());
        })
    }
}
