use super::{BusError, Color, Error, Lcd, MaixDockBus, Rotation};
use crate::{
    dma::{self, AsyncDma},
    mode::Async,
};
use core::{convert::Infallible, marker::PhantomData, mem::MaybeUninit};
use embedded_graphics_core::{
    draw_target::DrawTarget,
    geometry::{Dimensions, OriginDimensions, Point, Size},
    pixelcolor::IntoStorage,
    primitives::{PointsIter, Rectangle},
    Pixel,
};
use embedded_hal::digital::OutputPin;
use embedded_hal_async::delay::DelayNs;

const PIXELS: usize = 320 * 240;
/// Permanent LCD DMA staging, 300 KiB. Reserve a static uninit instance in
/// uncached `.dma` RAM. Never access a cached alias. The driver retains this
/// lease even on cancellation/drop; no caller image pointer reaches hardware.
#[repr(C, align(64))]
pub struct FrameBuffer {
    words: [MaybeUninit<u32>; PIXELS],
}
impl FrameBuffer {
    pub const fn uninit() -> Self {
        Self {
            words: [MaybeUninit::uninit(); PIXELS],
        }
    }
}

/// CPU rendering surface for embedded-graphics. Caller storage can be cached.
/// Changed pixels accumulate one dirty bounding rectangle; successful present
/// clears it. A cancelled present leaves it dirty so the complete region retries.
pub struct Canvas<'a> {
    pixels: &'a mut [Color],
    size: Size,
    dirty: Option<Rectangle>,
}
impl<'a> Canvas<'a> {
    /// The slice must contain exactly width*height initialized RGB565 pixels.
    /// A new canvas marks the whole image dirty, including its background.
    pub fn new(pixels: &'a mut [Color], width: u16, height: u16) -> Option<Self> {
        if width == 0 || height == 0 || pixels.len() != usize::from(width) * usize::from(height) {
            return None;
        }
        let size = Size::new(u32::from(width), u32::from(height));
        Some(Self {
            pixels,
            size,
            dirty: Some(Rectangle::new(Point::zero(), size)),
        })
    }
    /// Fill a clipped rectangle in CPU memory; present performs the DMA update.
    pub fn fill_rect(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        color: Color,
    ) -> Result<(), Infallible> {
        self.fill_solid(
            &Rectangle::new(
                Point::new(i32::from(x), i32::from(y)),
                Size::new(u32::from(width), u32::from(height)),
            ),
            color,
        )
    }
    pub fn dirty(&self) -> Option<Rectangle> {
        self.dirty
    }
    /// Force a full redraw, e.g. after panel reset or rotation.
    pub fn invalidate(&mut self) {
        self.dirty = Some(self.bounding_box());
    }
    fn pixel(&mut self, p: Point, color: Color) {
        if p.x < 0 || p.y < 0 || p.x as u32 >= self.size.width || p.y as u32 >= self.size.height {
            return;
        }
        let i = p.y as usize * self.size.width as usize + p.x as usize;
        if self.pixels[i] == color {
            return;
        }
        self.pixels[i] = color;
        self.dirty = Some(match self.dirty {
            None => Rectangle::new(p, Size::new(1, 1)),
            Some(r) => {
                let end = r.bottom_right().unwrap();
                let lo = Point::new(p.x.min(r.top_left.x), p.y.min(r.top_left.y));
                let hi = Point::new(p.x.max(end.x), p.y.max(end.y));
                Rectangle::with_corners(lo, hi)
            }
        });
    }
}
impl OriginDimensions for Canvas<'_> {
    fn size(&self) -> Size {
        self.size
    }
}
impl DrawTarget for Canvas<'_> {
    type Color = Color;
    type Error = Infallible;
    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Infallible>
    where
        I: IntoIterator<Item = Pixel<Color>>,
    {
        for Pixel(p, c) in pixels {
            self.pixel(p, c);
        }
        Ok(())
    }
    fn fill_solid(&mut self, area: &Rectangle, color: Color) -> Result<(), Infallible> {
        for p in area.intersection(&self.bounding_box()).points() {
            self.pixel(p, color);
        }
        Ok(())
    }
}
fn valid_buffer(buffer: &FrameBuffer) -> bool {
    dma::uncached_range(
        buffer as *const _ as usize,
        core::mem::size_of::<FrameBuffer>(),
    )
}
impl<'a, 'c> Lcd<MaixDockBus<'a, 'c>> {
    /// Convert an initialized blocking display, retaining permanent DMA staging.
    pub fn into_async(
        self,
        buffer: &'static mut FrameBuffer,
    ) -> Result<Lcd<MaixDockBus<'a, 'c>, Async>, Error<BusError>> {
        if !valid_buffer(buffer) {
            return Err(Error::InvalidBuffer);
        }
        Ok(Lcd {
            bus: self.bus,
            rotation: self.rotation,
            staging: Some(buffer),
            _mode: PhantomData,
        })
    }
}
impl<'a, 'c> Lcd<MaixDockBus<'a, 'c>, Async> {
    /// Initialize using async reset/sleep delays and DMA commands. Bind and
    /// unmask AsyncDma's IRQs 27/28 first. Bus construction only configures MMIO.
    pub async fn new_async(
        bus: MaixDockBus<'a, 'c>,
        buffer: &'static mut FrameBuffer,
        dma: &mut AsyncDma<'_>,
        delay: &mut impl DelayNs,
    ) -> Result<Self, Error<BusError>> {
        if !valid_buffer(buffer) {
            return Err(Error::InvalidBuffer);
        }
        let mut lcd = Self {
            bus,
            rotation: Rotation::Landscape,
            staging: Some(buffer),
            _mode: PhantomData,
        };
        dma.cancel();
        lcd.stop();
        lcd.bus.reset.set_low().unwrap();
        delay.delay_ms(50).await;
        lcd.bus.reset.set_high().unwrap();
        delay.delay_ms(50).await;
        lcd.register(dma, 0x01, &[]).await?;
        delay.delay_ms(150).await;
        lcd.register(dma, 0x11, &[]).await?;
        delay.delay_ms(120).await;
        lcd.register(dma, 0x3a, &[0x55]).await?;
        delay.delay_ms(10).await;
        lcd.set_rotation(dma, Rotation::Landscape).await?;
        for command in [0x20, 0x13, 0x29] {
            lcd.register(dma, command, &[]).await?;
        }
        delay.delay_ms(20).await;
        Ok(lcd)
    }
    pub fn dimensions(&self) -> Size {
        self.rotation.size()
    }
    fn stop(&self) {
        unsafe {
            self.bus.spi.ser.write(|w| w.bits(0));
            self.bus.spi.ssienr.write(|w| w.bits(0));
            self.bus.spi.dmacr.write(|w| w.bits(0));
        }
        super::io_fence();
    }
    async fn register(
        &mut self,
        dma: &mut AsyncDma<'_>,
        command: u8,
        bytes: &[u8],
    ) -> Result<(), Error<BusError>> {
        dma.cancel();
        self.stop();
        // Keep short panel commands/data at a conservative WR clock. Long
        // pixel streams use the requested transport clock after the window.
        self.bus
            .spi
            .baudr
            .write(|w| unsafe { w.bits(u32::from(self.bus.command_divider)) });
        self.bus.dc.set_low().unwrap();
        super::io_fence();
        dma.lcd_bytes(&self.bus.spi, true, &[command])
            .await
            .map_err(|e| Error::Bus(BusError::Dma(e)))?;
        if !bytes.is_empty() {
            self.bus.dc.set_high().unwrap();
            super::io_fence();
            dma.lcd_bytes(&self.bus.spi, false, bytes)
                .await
                .map_err(|e| Error::Bus(BusError::Dma(e)))?;
        }
        Ok(())
    }
    pub async fn set_rotation(
        &mut self,
        dma: &mut AsyncDma<'_>,
        rotation: Rotation,
    ) -> Result<(), Error<BusError>> {
        self.rotation = rotation;
        self.register(dma, 0x36, &[rotation.madctl()]).await
    }
    pub async fn set_inverted(
        &mut self,
        dma: &mut AsyncDma<'_>,
        inverted: bool,
    ) -> Result<(), Error<BusError>> {
        self.register(dma, if inverted { 0x21 } else { 0x20 }, &[])
            .await
    }
    pub async fn set_display_on(
        &mut self,
        dma: &mut AsyncDma<'_>,
        on: bool,
    ) -> Result<(), Error<BusError>> {
        self.register(dma, if on { 0x29 } else { 0x28 }, &[]).await
    }
    fn check_rect(&self, x: u16, y: u16, w: u16, h: u16) -> Result<usize, Error<BusError>> {
        let size = self.dimensions();
        if u32::from(x) + u32::from(w) > size.width || u32::from(y) + u32::from(h) > size.height {
            return Err(Error::OutOfBounds);
        }
        Ok(usize::from(w) * usize::from(h))
    }
    async fn window(
        &mut self,
        dma: &mut AsyncDma<'_>,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
    ) -> Result<(), Error<BusError>> {
        // Reapply desired orientation after any previously cancelled register write.
        self.register(dma, 0x36, &[self.rotation.madctl()]).await?;
        let x1 = x + w - 1;
        let y1 = y + h - 1;
        self.register(
            dma,
            0x2a,
            &[(x >> 8) as u8, x as u8, (x1 >> 8) as u8, x1 as u8],
        )
        .await?;
        self.register(
            dma,
            0x2b,
            &[(y >> 8) as u8, y as u8, (y1 >> 8) as u8, y1 as u8],
        )
        .await?;
        self.register(dma, 0x2c, &[]).await
    }
    pub async fn clear(
        &mut self,
        dma: &mut AsyncDma<'_>,
        color: Color,
    ) -> Result<(), Error<BusError>> {
        let size = self.dimensions();
        self.fill_rect(dma, 0, 0, size.width as u16, size.height as u16, color)
            .await
    }
    pub async fn fill_rect(
        &mut self,
        dma: &mut AsyncDma<'_>,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        color: Color,
    ) -> Result<(), Error<BusError>> {
        let count = self.check_rect(x, y, w, h)?;
        self.blit_iter(dma, x, y, w, h, (0..count).map(|_| color))
            .await
    }
    pub async fn blit(
        &mut self,
        dma: &mut AsyncDma<'_>,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        pixels: &[Color],
    ) -> Result<(), Error<BusError>> {
        self.blit_iter(dma, x, y, w, h, pixels.iter().copied())
            .await
    }
    /// Accept any cached/stack RGB565 source. The complete image is staged before
    /// starting one uninterrupted pixel DMA, including odd rectangles (16-bit).
    /// On cancellation the panel may be partially updated; resend the region.
    pub async fn blit_iter(
        &mut self,
        dma: &mut AsyncDma<'_>,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        pixels: impl ExactSizeIterator<Item = Color>,
    ) -> Result<(), Error<BusError>> {
        let count = self.check_rect(x, y, w, h)?;
        if pixels.len() != count {
            return Err(Error::PixelCount);
        }
        if count == 0 {
            return Ok(());
        }
        dma.cancel();
        self.stop();
        let packed = count % 2 == 0;
        let buffer = self.staging.as_mut().unwrap();
        let frames = stage(&mut buffer.words, pixels, count, packed);
        self.window(dma, x, y, w, h).await?;
        self.bus
            .spi
            .baudr
            .write(|w| unsafe { w.bits(u32::from(self.bus.pixel_divider)) });
        self.bus.dc.set_high().unwrap();
        super::io_fence();
        let source = self.staging.as_ref().unwrap().words.as_ptr() as u64;
        // SAFETY: all source words initialized above, entire static buffer is
        // permanently retained. Every subsequent staging access cancels DMA.
        unsafe {
            dma.lcd_transfer(
                &self.bus.spi,
                source,
                frames,
                if packed { 32 } else { 16 },
                false,
            )
            .await
        }
        .map_err(|e| Error::Bus(BusError::Dma(e)))
    }
    /// Packed RGB565 pairs, first pixel high. Cached sources are safely staged.
    pub async fn blit_words_dma(
        &mut self,
        dma: &mut AsyncDma<'_>,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        words: &[u32],
    ) -> Result<(), Error<BusError>> {
        let count = self.check_rect(x, y, w, h)?;
        if count % 2 != 0 || words.len().checked_mul(2) != Some(count) {
            return Err(Error::PixelCount);
        }
        if count == 0 {
            return Ok(());
        }
        dma.cancel();
        self.stop();
        let target = self
            .staging
            .as_mut()
            .unwrap()
            .words
            .as_mut_ptr()
            .cast::<u32>();
        // SAFETY: both ranges hold words.len() aligned u32s and cannot overlap:
        // the destination is the private retained LCD allocation. Source may be
        // cached or a completed camera frame in uncached SRAM.
        unsafe {
            core::ptr::copy_nonoverlapping(words.as_ptr(), target, words.len());
        }
        self.window(dma, x, y, w, h).await?;
        self.bus
            .spi
            .baudr
            .write(|w| unsafe { w.bits(u32::from(self.bus.pixel_divider)) });
        self.bus.dc.set_high().unwrap();
        super::io_fence();
        // SAFETY: exact initialized prefix in permanently retained staging;
        // every later access quiesces DMA first, including after forgetting.
        unsafe {
            dma.lcd_transfer(&self.bus.spi, target as u64, words.len(), 32, false)
                .await
        }
        .map_err(|e| Error::Bus(BusError::Dma(e)))
    }

    /// Present only the canvas's changed bounding rectangle. Drawing stays in
    /// RAM; no synchronous DrawTarget implementation is offered for Async LCD.
    pub async fn present(
        &mut self,
        dma: &mut AsyncDma<'_>,
        canvas: &mut Canvas<'_>,
    ) -> Result<(), Error<BusError>> {
        if canvas.size != self.dimensions() {
            return Err(Error::OutOfBounds);
        }
        let Some(r) = canvas.dirty else {
            return Ok(());
        };
        let w = r.size.width as usize;
        let h = r.size.height as usize;
        let stride = canvas.size.width as usize;
        let x = r.top_left.x as usize;
        let y = r.top_left.y as usize;
        self.blit_iter(
            dma,
            x as u16,
            y as u16,
            w as u16,
            h as u16,
            (0..w * h).map(|i| canvas.pixels[(y + i / w) * stride + x + i % w]),
        )
        .await?;
        canvas.dirty = None;
        Ok(())
    }
    /// Quiesce a possibly forgotten transfer and return a blocking display.
    /// The permanent staging buffer is retained, never returned to the caller.
    pub fn into_blocking(self, dma: &mut AsyncDma<'_>) -> Lcd<MaixDockBus<'a, 'c>> {
        dma.cancel();
        self.stop();
        self.bus
            .spi
            .baudr
            .write(|w| unsafe { w.bits(u32::from(self.bus.pixel_divider)) });
        Lcd {
            bus: self.bus,
            rotation: self.rotation,
            staging: None,
            _mode: PhantomData,
        }
    }
}
fn stage(
    words: &mut [MaybeUninit<u32>],
    mut pixels: impl Iterator<Item = Color>,
    count: usize,
    packed: bool,
) -> usize {
    let frames = if packed { count / 2 } else { count };
    for dest in &mut words[..frames] {
        let first = u32::from(pixels.next().unwrap().into_storage());
        dest.write(if packed {
            (first << 16) | u32::from(pixels.next().unwrap().into_storage())
        } else {
            first
        });
    }
    frames
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dirty_region_clips_and_tracks_only_changed_pixels() {
        let mut pixels = [Color::new(0, 0, 0); 12];
        let mut c = Canvas::new(&mut pixels, 4, 3).unwrap();
        assert_eq!(c.dirty().unwrap().size, Size::new(4, 3));
        c.dirty = None;
        c.draw_iter([
            Pixel(Point::new(-1, 0), Color::new(31, 0, 0)),
            Pixel(Point::new(2, 1), Color::new(31, 0, 0)),
            Pixel(Point::new(3, 2), Color::new(0, 0, 31)),
        ])
        .unwrap();
        assert_eq!(
            c.dirty(),
            Some(Rectangle::new(Point::new(2, 1), Size::new(2, 2)))
        );
        c.dirty = None;
        c.draw_iter([Pixel(Point::new(2, 1), Color::new(31, 0, 0))])
            .unwrap();
        assert_eq!(c.dirty(), None);
        assert!(Canvas::new(&mut [], 0, 3).is_none());
    }
    #[test]
    fn dma_staging_preserves_pairs_and_odd_pixel_tail() {
        let colors = [
            Color::new(31, 0, 0),
            Color::new(0, 63, 0),
            Color::new(0, 0, 31),
        ];
        let mut words = [MaybeUninit::uninit(); 4];
        assert_eq!(stage(&mut words, colors[..2].iter().copied(), 2, true), 1);
        assert_eq!(unsafe { words[0].assume_init() }, 0xf800_07e0);
        assert_eq!(stage(&mut words, colors.into_iter(), 3, false), 3);
        assert_eq!(unsafe { words[2].assume_init() }, 0x001f);
    }
}
