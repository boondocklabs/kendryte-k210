//! ST7789 RGB565 display and Maix Dock's eight-bit SPI0 LCD transport.
//!
//! The standard Dock panel is 320×240. The bus owns SPI0, the shared DVP
//! data interface (or borrows SharedDataBus), IO36–39, and GPIOHS30/31.
//! It selects 1.8 V on banks 6/7.
//! Blocking transfers use polling or DMA. The optional Async mode uses DMA
//! completion interrupts and permanent uncached staging; Canvas renders in RAM.
use crate::{
    clock::{ClockError, Clocks},
    gpio::{Output, Pin},
    io::{Io, PinError, Pull, Route},
    mode::{Blocking, Mode},
    pac,
};
use embedded_graphics_core::{
    draw_target::DrawTarget,
    geometry::{OriginDimensions, Size},
    pixelcolor::{IntoStorage, Rgb565},
    primitives::Rectangle,
    Pixel,
};
use embedded_hal::{
    delay::DelayNs,
    digital::{OutputPin, PinState},
};

pub use embedded_graphics_core::pixelcolor::Rgb565 as Color;

/// Command/data interface for an ST7789; also permits testing without MMIO.
pub trait LcdBus {
    type Error;
    fn reset(&mut self, delay: &mut impl DelayNs) -> Result<(), Self::Error>;
    fn command(&mut self, command: u8) -> Result<(), Self::Error>;
    fn data(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusError {
    Pins(PinError),
    Clock(ClockError),
    InvalidFrequency,
    FifoOverflow,
    Dma(crate::dma::Error),
    Timeout,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error<E> {
    Bus(E),
    OutOfBounds,
    PixelCount,
    InvalidBuffer,
}

/// Clockwise display orientations, starting with the Dock's default landscape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotation {
    Landscape,
    Portrait,
    LandscapeFlipped,
    PortraitFlipped,
}
impl Rotation {
    fn madctl(self) -> u8 {
        match self {
            Self::Landscape => 0xa0,
            Self::Portrait => 0x00,
            Self::LandscapeFlipped => 0x60,
            Self::PortraitFlipped => 0xc0,
        }
    }
    pub fn size(self) -> Size {
        match self {
            Self::Landscape | Self::LandscapeFlipped => Size::new(320, 240),
            _ => Size::new(240, 320),
        }
    }
}

/// An allocation-free ST7789 display. Blocking mode implements embedded-graphics
/// DrawTarget. Async mode presents a CPU Canvas through DMA instead. Explicit
/// rectangles require valid bounds; graphics operations clip to the screen.
pub struct Lcd<B, M: Mode = Blocking> {
    _mode: core::marker::PhantomData<M>,
    #[cfg(feature = "async")]
    staging: Option<&'static mut FrameBuffer>,
    bus: B,
    rotation: Rotation,
}
impl<B: LcdBus> Lcd<B> {
    /// Reset and initialize the standard non-IPS Dock panel in RGB565 landscape.
    pub fn new(mut bus: B, delay: &mut impl DelayNs) -> Result<Self, Error<B::Error>> {
        bus.reset(delay).map_err(Error::Bus)?;
        let mut lcd = Self {
            _mode: core::marker::PhantomData,
            #[cfg(feature = "async")]
            staging: None,
            bus,
            rotation: Rotation::Landscape,
        };
        lcd.register(0x01, &[])?; // software reset
        delay.delay_ms(150);
        lcd.register(0x11, &[])?; // sleep out
        delay.delay_ms(120);
        lcd.register(0x3a, &[0x55])?; // 16-bit RGB565
        delay.delay_ms(10);
        lcd.set_rotation(Rotation::Landscape)?;
        lcd.register(0x20, &[])?; // normal panel inversion
        lcd.register(0x13, &[])?; // normal display mode
        lcd.register(0x29, &[])?; // display on
        delay.delay_ms(20);
        Ok(lcd)
    }
    pub fn release(self) -> B {
        self.bus
    }
    pub fn dimensions(&self) -> Size {
        self.rotation.size()
    }
    pub fn set_rotation(&mut self, rotation: Rotation) -> Result<(), Error<B::Error>> {
        self.register(0x36, &[rotation.madctl()])?;
        self.rotation = rotation;
        Ok(())
    }
    pub fn set_inverted(&mut self, inverted: bool) -> Result<(), Error<B::Error>> {
        self.register(if inverted { 0x21 } else { 0x20 }, &[])
    }
    pub fn set_display_on(&mut self, on: bool) -> Result<(), Error<B::Error>> {
        self.register(if on { 0x29 } else { 0x28 }, &[])
    }
    pub fn clear(&mut self, color: Rgb565) -> Result<(), Error<B::Error>> {
        let size = self.dimensions();
        self.fill_rect(0, 0, size.width as u16, size.height as u16, color)
    }
    pub fn fill_rect(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        color: Rgb565,
    ) -> Result<(), Error<B::Error>> {
        let count = self.check_rect(x, y, width, height)?;
        if count == 0 {
            return Ok(());
        }
        self.window(x, y, width, height)?;
        self.stream(core::iter::repeat(color).take(count))
    }
    /// Draw an exact row-major RGB565 image; rejects invalid bounds or length
    /// before sending any commands. Numeric colors are sent most-significant byte first.
    pub fn blit(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        pixels: &[Rgb565],
    ) -> Result<(), Error<B::Error>> {
        let count = self.check_rect(x, y, width, height)?;
        if pixels.len() != count {
            return Err(Error::PixelCount);
        }
        if count == 0 {
            return Ok(());
        }
        self.window(x, y, width, height)?;
        self.stream(pixels.iter().copied())
    }
    /// Stream an exact-size RGB565 iterator, e.g. a camera frame, without an
    /// intermediate image allocation. Bounds and length are checked first.
    pub fn blit_iter(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        pixels: impl ExactSizeIterator<Item = Rgb565>,
    ) -> Result<(), Error<B::Error>> {
        let count = self.check_rect(x, y, width, height)?;
        if pixels.len() != count {
            return Err(Error::PixelCount);
        }
        if count == 0 {
            return Ok(());
        }
        self.window(x, y, width, height)?;
        self.stream(pixels)
    }
    fn register(&mut self, command: u8, data: &[u8]) -> Result<(), Error<B::Error>> {
        self.bus.command(command).map_err(Error::Bus)?;
        if !data.is_empty() {
            self.bus.data(data).map_err(Error::Bus)?;
        }
        Ok(())
    }
    fn check_rect(&self, x: u16, y: u16, w: u16, h: u16) -> Result<usize, Error<B::Error>> {
        let size = self.dimensions();
        if u32::from(x) + u32::from(w) > size.width || u32::from(y) + u32::from(h) > size.height {
            return Err(Error::OutOfBounds);
        }
        Ok(usize::from(w) * usize::from(h))
    }
    fn window(&mut self, x: u16, y: u16, w: u16, h: u16) -> Result<(), Error<B::Error>> {
        let x1 = x + w - 1;
        let y1 = y + h - 1;
        self.register(0x2a, &[(x >> 8) as u8, x as u8, (x1 >> 8) as u8, x1 as u8])?;
        self.register(0x2b, &[(y >> 8) as u8, y as u8, (y1 >> 8) as u8, y1 as u8])?;
        self.register(0x2c, &[])
    }
    fn stream(&mut self, colors: impl IntoIterator<Item = Rgb565>) -> Result<(), Error<B::Error>> {
        let mut buffer = [0u8; 128];
        let mut used = 0;
        for color in colors {
            let bytes = color.into_storage().to_be_bytes();
            buffer[used..used + 2].copy_from_slice(&bytes);
            used += 2;
            if used == buffer.len() {
                self.bus.data(&buffer).map_err(Error::Bus)?;
                used = 0;
            }
        }
        if used != 0 {
            self.bus.data(&buffer[..used]).map_err(Error::Bus)?;
        }
        Ok(())
    }
}
impl<B: LcdBus> OriginDimensions for Lcd<B> {
    fn size(&self) -> Size {
        self.dimensions()
    }
}
impl<B: LcdBus> DrawTarget for Lcd<B> {
    type Color = Rgb565;
    type Error = Error<B::Error>;
    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Rgb565>>,
    {
        let size = self.dimensions();
        for Pixel(p, c) in pixels {
            if p.x >= 0 && p.y >= 0 && (p.x as u32) < size.width && (p.y as u32) < size.height {
                self.fill_rect(p.x as u16, p.y as u16, 1, 1, c)?;
            }
        }
        Ok(())
    }
    fn fill_solid(&mut self, area: &Rectangle, color: Rgb565) -> Result<(), Self::Error> {
        let bounds = Rectangle::new(
            embedded_graphics_core::geometry::Point::zero(),
            self.dimensions(),
        );
        let clipped = area.intersection(&bounds);
        if clipped.size.width == 0 || clipped.size.height == 0 {
            return Ok(());
        }
        self.fill_rect(
            clipped.top_left.x as u16,
            clipped.top_left.y as u16,
            clipped.size.width as u16,
            clipped.size.height as u16,
            color,
        )
    }
    fn clear(&mut self, color: Rgb565) -> Result<(), Self::Error> {
        Lcd::<B>::clear(self, color)
    }
}

impl Lcd<MaixDockBus<'_, '_>> {
    /// Stream packed RGB565 pairs (first pixel in high 16 bits) in one SPI
    /// transaction. Input must live in reserved uncached SRAM for DMA.
    pub fn blit_words_dma(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        words: &[u32],
        dma: &mut crate::dma::Dma<'_, '_>,
    ) -> Result<(), Error<BusError>> {
        let count = self.check_rect(x, y, width, height)?;
        if count % 2 != 0 || words.len().checked_mul(2) != Some(count) {
            return Err(Error::PixelCount);
        }
        if count == 0 {
            return Ok(());
        }
        self.window(x, y, width, height)?;
        self.bus.transfer_words_dma(words, dma).map_err(Error::Bus)
    }
}

/// Owns the fixed camera/SPI0 data interface. Borrow it for camera capture and
/// LCD output on one hart; RefCell prevents reentrant transfers.
pub struct SharedDataBus {
    pub(crate) dvp: core::cell::RefCell<pac::DVP>,
}
impl SharedDataBus {
    pub fn new(dvp: pac::DVP) -> Self {
        Self {
            dvp: core::cell::RefCell::new(dvp),
        }
    }
}
enum DataBus<'a> {
    Owned(pac::DVP),
    Shared(&'a SharedDataBus),
}

/// Dock-specific transport: IO36=CS3, IO37=reset, IO38=DC, IO39=WR.
/// Owns DVP because its fixed eight-bit data bus is shared with SPI0.
/// In Async mode the requested WR clock applies to pixel streams; panel
/// commands and their arguments are capped at 10 MHz.
/// Dropping disables SPI0 and disconnects all four control pads.
pub struct MaixDockBus<'a, 'c> {
    spi: pac::SPI0,
    _dvp: DataBus<'a>,
    _cs: Route<'a, 'c>,
    _wr: Route<'a, 'c>,
    reset: Pin<'a, 'c, Output>,
    dc: Pin<'a, 'c, Output>,
    clocks: &'c Clocks,
    frequency: u32,
    #[cfg(feature = "async")]
    pixel_divider: u16,
    #[cfg(feature = "async")]
    command_divider: u16,
}
impl<'a, 'c> MaixDockBus<'a, 'c> {
    /// Request a maximum WR clock frequency (10 MHz is a conservative default).
    /// GPIOHS30/31 must be free. Constructor errors consume the PAC tokens;
    /// partial pin allocations are automatically released.
    pub fn new(
        spi: pac::SPI0,
        dvp: pac::DVP,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        max_hz: u32,
    ) -> Result<Self, BusError> {
        Self::with_data_bus(spi, DataBus::Owned(dvp), io, clocks, max_hz)
    }
    /// Share the fixed data interface with a camera. Capture and display are
    /// synchronous; do not call either from an interrupt during the other.
    pub fn new_shared(
        spi: pac::SPI0,
        data: &'a SharedDataBus,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        max_hz: u32,
    ) -> Result<Self, BusError> {
        Self::with_data_bus(spi, DataBus::Shared(data), io, clocks, max_hz)
    }
    fn with_data_bus(
        spi: pac::SPI0,
        dvp: DataBus<'a>,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        max_hz: u32,
    ) -> Result<Self, BusError> {
        let source = clocks.lcd_source().map_err(BusError::Clock)?;
        let divider = clock_divider(source, max_hz).ok_or(BusError::InvalidFrequency)?;
        let reset = io
            .gpio::<30, 37>(Pull::Floating)
            .map_err(BusError::Pins)?
            .into_output(PinState::High);
        let dc = io
            .gpio::<31, 38>(Pull::Floating)
            .map_err(BusError::Pins)?
            .into_output(PinState::High);
        let cs = io.route(36, 15).map_err(BusError::Pins)?;
        let wr = io.route(39, 17).map_err(BusError::Pins)?;
        clocks.enable_lcd();
        // SAFETY: owned SPI0, documented register masks. Disable before configuration.
        unsafe {
            spi.ssienr.write(|w| w.bits(0));
            spi.ser.write(|w| w.bits(0));
            spi.imr.write(|w| w.bits(0));
            spi.dmacr.write(|w| w.bits(0));
            spi.baudr.write(|w| w.bits(u32::from(divider)));
            spi.endian.write(|w| w.bits(0));
        }
        Ok(Self {
            spi,
            _dvp: dvp,
            _cs: cs,
            _wr: wr,
            reset,
            dc,
            clocks,
            frequency: source / u32::from(divider),
            #[cfg(feature = "async")]
            pixel_divider: divider,
            #[cfg(feature = "async")]
            command_divider: divider.max(clock_divider(source, 10_000_000).unwrap()),
        })
    }
    pub fn frequency(&self) -> u32 {
        self.frequency
    }
    fn transfer(&mut self, command: bool, bytes: &[u8]) -> Result<(), BusError> {
        let _guard = match &self._dvp {
            DataBus::Shared(data) => Some(data.dvp.borrow()),
            DataBus::Owned(dvp) => {
                let _ = dvp;
                None
            }
        };
        if bytes.is_empty() {
            return Ok(());
        }
        if command {
            self.dc.set_low().unwrap();
        } else {
            self.dc.set_high().unwrap();
        }
        io_fence();
        // Preload complete FIFO-sized bursts before asserting CS, so bus
        // timing does not depend on CPU FIFO-refill latency. This fixes the
        // solid fills/fonts previously garbled by incremental polling writes.
        // This path is validated for graphics fills/fonts, but nonuniform image
        // bursts show banding on the Dock. Use blit_words_dma for full images.
        let packed = !command && bytes.len() % 4 == 0;
        for burst in bytes.chunks(if packed { 128 } else { 32 }) {
            let start = crate::delay::cycle_count();
            let timeout = u64::from(self.clocks.cpu().0) / 5;
            // SAFETY: owned SPI0, disabled between bursts, documented field masks.
            unsafe {
                self.spi.ctrlr0.write(|w| {
                    w.bits(((if packed { 31 } else { 7 }) << 16) | (3 << 21) | (1 << 8))
                });
                self.spi.spi_ctrlr0.write(|w| {
                    w.bits(if command {
                        0x202
                    } else if packed {
                        0x22
                    } else {
                        0x0a
                    })
                });
                self.spi.ssienr.write(|w| w.bits(1));
                if packed {
                    for word in burst.chunks_exact(4) {
                        self.spi.dr[0].write(|w| {
                            w.bits(u32::from_be_bytes([word[0], word[1], word[2], word[3]]))
                        });
                    }
                } else {
                    for &byte in burst {
                        self.spi.dr[0].write(|w| w.bits(u32::from(byte)));
                    }
                }
                io_fence();
                if self.spi.risr.read().bits() & 2 != 0 {
                    self.spi.ssienr.write(|w| w.bits(0));
                    self.spi.txoicr.read();
                    return Err(BusError::FifoOverflow);
                }
                self.spi.ser.write(|w| w.bits(1 << 3));
            }
            io_fence();
            let result = (|| {
                while self.spi.sr.read().bits() & 5 != 4 {
                    self.check_timeout(start, timeout)?;
                }
                Ok(())
            })();
            // SAFETY: stop on both success and timeout; next burst starts clean.
            unsafe {
                self.spi.ser.write(|w| w.bits(0));
                self.spi.ssienr.write(|w| w.bits(0));
            }
            io_fence();
            result?;
        }
        Ok(())
    }
    fn transfer_words_dma(
        &mut self,
        words: &[u32],
        dma: &mut crate::dma::Dma<'_, '_>,
    ) -> Result<(), BusError> {
        let _guard = match &self._dvp {
            DataBus::Shared(data) => Some(data.dvp.borrow()),
            DataBus::Owned(_) => None,
        };
        self.dc.set_high().unwrap();
        io_fence();
        // SAFETY: owned SPI0, SDK octal 32-bit transmit configuration.
        unsafe {
            self.spi
                .ctrlr0
                .write(|w| w.bits((31 << 16) | (3 << 21) | (1 << 8)));
            self.spi.spi_ctrlr0.write(|w| w.bits(0x22));
            self.spi.dmatdlr.write(|w| w.bits(16));
            self.spi.dmacr.write(|w| w.bits(2));
            self.spi.ssienr.write(|w| w.bits(1));
        }
        let result = dma
            .write_lcd(words, || {
                // SAFETY: DMA is armed for the same SPI0 FIFO before asserting CS3.
                unsafe {
                    self.spi.ser.write(|w| w.bits(1 << 3));
                }
            })
            .map_err(BusError::Dma)
            .and_then(|()| {
                let start = crate::delay::cycle_count();
                let timeout = u64::from(self.clocks.cpu().0) / 5;
                while self.spi.sr.read().bits() & 5 != 4 {
                    self.check_timeout(start, timeout)?;
                }
                Ok(())
            });
        // SAFETY: DMA completed or reset before returning its input borrow.
        unsafe {
            self.spi.ser.write(|w| w.bits(0));
            self.spi.ssienr.write(|w| w.bits(0));
            self.spi.dmacr.write(|w| w.bits(0));
        }
        io_fence();
        result
    }
    fn check_timeout(&self, start: u64, timeout: u64) -> Result<(), BusError> {
        if crate::delay::cycle_count().wrapping_sub(start) >= timeout {
            Err(BusError::Timeout)
        } else {
            Ok(())
        }
    }
}
impl LcdBus for MaixDockBus<'_, '_> {
    type Error = BusError;
    fn reset(&mut self, delay: &mut impl DelayNs) -> Result<(), BusError> {
        self.reset.set_low().unwrap();
        delay.delay_ms(50);
        self.reset.set_high().unwrap();
        delay.delay_ms(50);
        Ok(())
    }
    fn command(&mut self, command: u8) -> Result<(), BusError> {
        self.transfer(true, &[command])
    }
    fn data(&mut self, bytes: &[u8]) -> Result<(), BusError> {
        self.transfer(false, bytes)
    }
}
impl Drop for MaixDockBus<'_, '_> {
    fn drop(&mut self) {
        // SAFETY: exclusively owned peripheral. RAII fields release the pads next.
        unsafe {
            self.spi.ser.write(|w| w.bits(0));
            self.spi.ssienr.write(|w| w.bits(0));
        }
    }
}
fn io_fence() {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: order GPIO and SPI accesses across the two peripheral buses.
    unsafe {
        core::arch::asm!("fence iorw, iorw", options(nostack));
    }
}

fn clock_divider(source: u32, max_hz: u32) -> Option<u16> {
    if source == 0 || max_hz == 0 {
        return None;
    }
    let divisor = u64::from(source)
        .div_ceil(u64::from(max_hz))
        .max(2)
        .next_multiple_of(2);
    u16::try_from(divisor).ok().filter(|d| *d <= 65534)
}

#[cfg(feature = "async")]
#[path = "lcd/async_io.rs"]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{Canvas, FrameBuffer};

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use embedded_graphics_core::{geometry::Point, pixelcolor::RgbColor};
    use std::{vec, vec::Vec};

    #[derive(Debug, PartialEq)]
    enum Event {
        Reset,
        Command(u8),
        Data(Vec<u8>),
    }
    #[derive(Default)]
    struct Mock {
        events: Vec<Event>,
        fail: bool,
    }
    impl LcdBus for Mock {
        type Error = &'static str;
        fn reset(&mut self, _: &mut impl DelayNs) -> Result<(), Self::Error> {
            self.events.push(Event::Reset);
            Ok(())
        }
        fn command(&mut self, c: u8) -> Result<(), Self::Error> {
            if self.fail {
                return Err("bus failed");
            }
            self.events.push(Event::Command(c));
            Ok(())
        }
        fn data(&mut self, b: &[u8]) -> Result<(), Self::Error> {
            self.events.push(Event::Data(b.into()));
            Ok(())
        }
    }
    #[derive(Default)]
    struct Delay(u64);
    impl DelayNs for Delay {
        fn delay_ns(&mut self, ns: u32) {
            self.0 += u64::from(ns);
        }
    }
    fn display() -> Lcd<Mock> {
        let mut lcd = Lcd::new(Mock::default(), &mut Delay::default()).unwrap();
        lcd.bus.events.clear();
        lcd
    }
    #[test]
    fn initializes_rgb565_sleep_and_orientation_in_order() {
        let mut delay = Delay::default();
        let lcd = Lcd::new(Mock::default(), &mut delay).unwrap();
        assert_eq!(
            lcd.bus.events,
            vec![
                Event::Reset,
                Event::Command(1),
                Event::Command(0x11),
                Event::Command(0x3a),
                Event::Data(vec![0x55]),
                Event::Command(0x36),
                Event::Data(vec![0xa0]),
                Event::Command(0x20),
                Event::Command(0x13),
                Event::Command(0x29)
            ]
        );
        assert!(delay.0 >= 300_000_000);
    }
    #[test]
    fn window_endpoints_and_rgb565_are_big_endian() {
        let mut lcd = display();
        lcd.blit(317, 239, 3, 1, &[Rgb565::RED, Rgb565::GREEN, Rgb565::BLUE])
            .unwrap();
        assert_eq!(
            lcd.bus.events,
            vec![
                Event::Command(0x2a),
                Event::Data(vec![1, 61, 1, 63]),
                Event::Command(0x2b),
                Event::Data(vec![0, 239, 0, 239]),
                Event::Command(0x2c),
                Event::Data(vec![0xf8, 0, 7, 0xe0, 0, 0x1f])
            ]
        );
    }
    #[test]
    fn invalid_rectangles_and_images_never_touch_bus() {
        let mut lcd = display();
        assert_eq!(
            lcd.fill_rect(319, 0, 2, 1, Rgb565::RED),
            Err(Error::OutOfBounds)
        );
        assert_eq!(
            lcd.fill_rect(u16::MAX, 0, 2, 1, Rgb565::RED),
            Err(Error::OutOfBounds)
        );
        assert_eq!(lcd.blit(0, 0, 2, 2, &[Rgb565::RED]), Err(Error::PixelCount));
        lcd.fill_rect(320, 240, 0, 0, Rgb565::RED).unwrap();
        assert!(lcd.bus.events.is_empty());
    }
    #[test]
    fn graphics_clips_and_streams_without_losing_pixel_alignment() {
        let mut lcd = display();
        lcd.fill_solid(
            &Rectangle::new(Point::new(-5, -5), Size::new(10, 10)),
            Rgb565::RED,
        )
        .unwrap();
        assert_eq!(
            lcd.bus.events.last(),
            Some(&Event::Data([0xf8, 0].repeat(25)))
        );
        lcd.bus.events.clear();
        lcd.draw_iter([
            Pixel(Point::new(-1, 0), Rgb565::RED),
            Pixel(Point::new(319, 239), Rgb565::BLUE),
            Pixel(Point::new(320, 239), Rgb565::GREEN),
        ])
        .unwrap();
        assert_eq!(lcd.bus.events.last(), Some(&Event::Data(vec![0, 0x1f])));
        assert_eq!(lcd.bus.events.len(), 6);
        lcd.bus.events.clear();
        lcd.fill_rect(0, 0, 65, 1, Rgb565::WHITE).unwrap();
        assert_eq!(
            lcd.bus.events[lcd.bus.events.len() - 2],
            Event::Data(vec![255; 128])
        );
        assert_eq!(lcd.bus.events.last(), Some(&Event::Data(vec![255; 2])));
    }
    #[test]
    fn rotation_changes_bounds_and_bus_errors_propagate() {
        let mut lcd = display();
        lcd.set_rotation(Rotation::Portrait).unwrap();
        assert_eq!(lcd.dimensions(), Size::new(240, 320));
        assert_eq!(lcd.bus.events.last(), Some(&Event::Data(vec![0])));
        assert_eq!(
            lcd.fill_rect(240, 0, 1, 1, Rgb565::RED),
            Err(Error::OutOfBounds)
        );
        lcd.bus.fail = true;
        assert_eq!(
            lcd.set_rotation(Rotation::Landscape),
            Err(Error::Bus("bus failed"))
        );
        assert_eq!(lcd.dimensions(), Size::new(240, 320));
    }
    #[test]
    fn even_clock_divider_never_exceeds_requested_rate_or_overflows() {
        assert_eq!(clock_divider(390_000_000, 10_000_000), Some(40));
        assert_eq!(clock_divider(403_000_000, 10_000_000), Some(42));
        assert_eq!(clock_divider(26_000_000, 100_000_000), Some(2));
        assert_eq!(clock_divider(u32::MAX, 1), None);
        assert_eq!(clock_divider(1, 0), None);
        assert_eq!(clock_divider(0, 1), None);
    }
}
