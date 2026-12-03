//! Maix Dock GC0328 camera: blocking, pipelined or async QVGA DVP capture.
//!
//! The sensor emits YUV422; DVP produces RGB565 and optional planar RGB888.
//! Capture owns a static framebuffer permanently, including on timeout, so a
//! stalled hardware writer can never outlive or race a returned RAM allocation.
use crate::{
    clock::{ClockError, Clocks},
    delay::cycle_count,
    io::{Io, PinError, Route},
    lcd::SharedDataBus,
    mode::{Blocking, Mode},
    pac,
};
use core::{
    marker::PhantomData,
    mem::MaybeUninit,
    sync::atomic::{compiler_fence, Ordering},
};
use embedded_hal::delay::DelayNs;

pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 240;
const WORDS: usize = WIDTH * HEIGHT / 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Pins(PinError),
    Clock(ClockError),
    InvalidBuffer,
    SensorId(u8),
    I2cAbort(u32),
    Timeout,
    Faulted,
}

/// Place a static instance in `.dma`. Constructor verifies uncached SRAM and
/// 64-byte alignment. No cached alias may be accessed while hardware owns it.
#[repr(C, align(64))]
pub struct FrameBuffer {
    words: [MaybeUninit<u32>; WORDS],
}
impl FrameBuffer {
    pub const fn uninit() -> Self {
        Self {
            words: [MaybeUninit::uninit(); WORDS],
        }
    }
}

/// Native DVP planar RGB888 output for KPU input. Permanently reserve in `.dma`.
#[repr(C, align(64))]
pub struct RgbBuffer {
    bytes: [MaybeUninit<u8>; WIDTH * HEIGHT * 3],
}
impl RgbBuffer {
    pub const fn uninit() -> Self {
        Self {
            bytes: [MaybeUninit::uninit(); WIDTH * HEIGHT * 3],
        }
    }
}

/// A completed frame borrowed until the next capture. RGB565 pixels are in
/// raster order; DVP stores the first pixel in the high half of each word.
pub struct Frame<'a> {
    words: &'a mut [u32],
    rgb: Option<&'a [u8]>,
}
impl Frame<'_> {
    /// Full-resolution, unquantized planar RGB888 from the same exposure as the
    /// display frame, if the camera was configured with RGB capture buffers.
    pub fn rgb888(&self) -> Option<&[u8]> {
        self.rgb
    }
    /// Packed RGB565 pairs in uncached SRAM, first pixel in the high half.
    pub fn packed_words(&self) -> &[u32] {
        self.words
    }
    /// Edit a completed frame before DMA display. The exclusive frame borrow
    /// prevents another capture or immutable DMA source borrow during editing.
    pub fn packed_words_mut(&mut self) -> &mut [u32] {
        self.words
    }
    pub fn pixels(&self) -> impl ExactSizeIterator<Item = u16> + '_ {
        (0..WIDTH * HEIGHT).map(|i| pixel(self.words[i / 2], i % 2))
    }
    pub fn pixel(&self, x: usize, y: usize) -> Option<u16> {
        if x >= WIDTH || y >= HEIGHT {
            return None;
        }
        let i = y * WIDTH + x;
        Some(pixel(self.words[i / 2], i % 2))
    }
}
impl embedded_graphics_core::geometry::OriginDimensions for Frame<'_> {
    fn size(&self) -> embedded_graphics_core::geometry::Size {
        embedded_graphics_core::geometry::Size::new(WIDTH as u32, HEIGHT as u32)
    }
}
impl embedded_graphics_core::draw_target::DrawTarget for Frame<'_> {
    type Color = embedded_graphics_core::pixelcolor::Rgb565;
    type Error = core::convert::Infallible;
    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = embedded_graphics_core::Pixel<Self::Color>>,
    {
        use embedded_graphics_core::pixelcolor::IntoStorage;
        for embedded_graphics_core::Pixel(point, color) in pixels {
            if point.x < 0 || point.y < 0 || point.x >= WIDTH as i32 || point.y >= HEIGHT as i32 {
                continue;
            }
            let index = point.y as usize * WIDTH + point.x as usize;
            let shift = 16 * (1 - index % 2);
            self.words[index / 2] = (self.words[index / 2] & !(0xffff << shift))
                | (u32::from(color.into_storage()) << shift);
        }
        Ok(())
    }
}
fn pixel(word: u32, lane: usize) -> u16 {
    (word >> (16 * (1 - lane))) as u16
}
fn valid_buffer(address: usize) -> bool {
    address % 64 == 0
        && address >= 0x4000_0000
        && address
            .checked_add(core::mem::size_of::<FrameBuffer>())
            .is_some_and(|end| end <= 0x4060_0000)
}

/// Fixed Dock pins: IO40 SDA, 41 SCL, 42 reset (active high), 43 VSYNC,
/// 44 power-down, 45 HREF, 46 XCLK, 47 PCLK. Owns I2C2 and borrows DVP.
/// Unsupported sensors return their ID rather than receiving GC0328 settings.
/// A capture timeout permanently poisons the driver; restart to recover.
pub struct Camera<'a, 'c, M: Mode = Blocking> {
    data: &'a SharedDataBus,
    i2c: pac::I2C2,
    _routes: [Route<'a, 'c>; 8],
    buffer: &'static mut FrameBuffer,
    rgb: Option<&'static mut RgbBuffer>,
    clocks: &'c Clocks,
    faulted: bool,
    xclk: u32,
    _mode: PhantomData<M>,
}
impl<'a, 'c> Camera<'a, 'c> {
    pub fn new_gc0328(
        data: &'a SharedDataBus,
        i2c: pac::I2C2,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        buffer: &'static mut FrameBuffer,
        delay: &mut impl DelayNs,
    ) -> Result<Self, Error> {
        if !valid_buffer(buffer as *mut _ as usize) {
            return Err(Error::InvalidBuffer);
        }
        let routes = [
            io.route_i2c(40, 131),
            io.route_i2c(41, 130),
            io.route(42, 133),
            io.route_input(43, 135),
            io.route(44, 134),
            io.route_input(45, 136),
            io.route(46, 132),
            io.route_input(47, 137),
        ];
        // Each Result owns its route, so partial failures release every claimed pad.
        let [a, b, c, d, e, f, g, h] = routes;
        let routes = [
            a.map_err(Error::Pins)?,
            b.map_err(Error::Pins)?,
            c.map_err(Error::Pins)?,
            d.map_err(Error::Pins)?,
            e.map_err(Error::Pins)?,
            f.map_err(Error::Pins)?,
            g.map_err(Error::Pins)?,
            h.map_err(Error::Pins)?,
        ];
        let (apb1, i2c_source) = clocks.enable_camera(delay).map_err(Error::Clock)?;
        let divider = (apb1 / 48_000_000).clamp(1, 256);
        {
            let dvp = data.dvp.borrow_mut();
            // SAFETY: exclusive DVP borrow, capture disabled after reset.
            unsafe {
                dvp.dvp_cfg.write(|w| w.bits(0));
                dvp.cmos_cfg.write(|w| w.bits((divider - 1) | 0x0101_0100));
                delay.delay_ms(20);
                dvp.cmos_cfg.modify(|r, w| w.bits(r.bits() & !(1 << 24)));
                delay.delay_ms(20);
                dvp.cmos_cfg.modify(|r, w| w.bits(r.bits() & !(1 << 16)));
                delay.delay_ms(30);
                dvp.axi.write(|w| w.bits(0));
                dvp.reverse.write(|w| w.bits(0));
            }
        }
        // SAFETY: owned I2C2, standard-speed 7-bit master, DMA/IRQs disabled.
        unsafe {
            i2c.enable.write(|w| w.bits(0));
            i2c.con.write(|w| w.bits(0x63));
            i2c.tar.write(|w| w.bits(0x21));
            i2c.ss_scl_hcnt
                .write(|w| w.bits((i2c_source / 200_000).max(8)));
            i2c.ss_scl_lcnt
                .write(|w| w.bits((i2c_source / 200_000).max(8)));
            i2c.intr_mask.write(|w| w.bits(0));
            i2c.dma_cr.write(|w| w.bits(0));
            i2c.enable.write(|w| w.bits(1));
        }
        let mut camera = Self {
            _mode: PhantomData,
            data,
            i2c,
            _routes: routes,
            buffer,
            rgb: None,
            clocks,
            faulted: false,
            xclk: apb1 / (2 * divider),
        };
        camera.write_reg(0xfe, 0)?;
        let id = camera.read_reg(0xf0)?;
        if id != 0x9d {
            return Err(Error::SensorId(id));
        }
        for &(reg, value) in gc0328::DEFAULT_REGS {
            camera.write_reg(reg, value)?;
            delay.delay_ms(2);
        }
        // QVGA: 1/2 subsampling, full 320x240 crop, YUV422 output.
        for &(reg, value) in &[
            (0xfe, 0),
            (0x44, 0),
            (0x50, 1),
            (0x51, 0),
            (0x52, 0),
            (0x53, 0),
            (0x54, 0),
            (0x55, 0),
            (0x56, 240),
            (0x57, 1),
            (0x58, 64),
            (0x59, 0x22),
            (0x5a, 0),
        ] {
            camera.write_reg(reg, value)?;
        }
        delay.delay_ms(100);
        Ok(camera)
    }
    pub fn xclk_hz(&self) -> u32 {
        self.xclk
    }
    /// Set the GC0328's horizontal mirror and vertical flip before capture.
    /// Both enabled rotate the sensor image by 180 degrees. Page 0 register
    /// 0x17 uses bit 0 for mirror and bit 1 for flip; retain its other bits.
    pub fn set_mirror_flip(&mut self, mirror: bool, flip: bool) -> Result<(), Error> {
        self.write_reg(0xfe, 0)?;
        let current = self.read_reg(0x17)?;
        let value = (current & !0x03) | u8::from(mirror) | (u8::from(flip) << 1);
        self.write_reg(0x17, value)
    }
    fn check(&self, start: u64, seconds_divisor: u64) -> Result<(), Error> {
        let abort = self.i2c.tx_abrt_source.read().bits();
        if abort != 0 {
            return Err(Error::I2cAbort(abort));
        }
        if cycle_count().wrapping_sub(start) >= u64::from(self.clocks.cpu().0) / seconds_divisor {
            return Err(Error::Timeout);
        }
        Ok(())
    }
    fn write_reg(&mut self, reg: u8, value: u8) -> Result<(), Error> {
        self.i2c.clr_tx_abrt.read();
        // SAFETY: at most two commands, idle FIFO, owned I2C2.
        unsafe {
            self.i2c.data_cmd.write(|w| w.bits(u32::from(reg)));
            self.i2c.data_cmd.write(|w| w.bits(u32::from(value)));
        }
        self.wait_i2c()
    }
    fn wait_i2c(&self) -> Result<(), Error> {
        let start = cycle_count();
        while self.i2c.status.read().bits() & 5 != 4 {
            self.check(start, 10)?;
        }
        self.check(start, 10)
    }
    fn read_reg(&mut self, reg: u8) -> Result<u8, Error> {
        self.i2c.clr_tx_abrt.read();
        // SCCB register selection ends before the separate read transaction.
        unsafe {
            self.i2c.data_cmd.write(|w| w.bits(u32::from(reg)));
        }
        self.wait_i2c()?;
        unsafe {
            self.i2c.data_cmd.write(|w| w.bits(1 << 8));
        }
        let start = cycle_count();
        while self.i2c.rxflr.read().bits() == 0 {
            self.check(start, 10)?;
        }
        let byte = self.i2c.data_cmd.read().bits() as u8;
        self.wait_i2c()?;
        Ok(byte)
    }
    /// Capture one fresh frame; timeout after two seconds. DVP has its own AXI
    /// writer and does not consume a system DMA channel. LCD output must be idle.
    pub fn capture(&mut self) -> Result<Frame<'_>, Error> {
        self.capture_begin()?;
        self.capture_finish()?;
        // SAFETY: successful frame-finish means the entire owned buffer is initialized.
        Ok(unsafe { completed_frame(self.buffer, self.rgb.as_deref_mut()) })
    }
    /// Reserve a second static uncached framebuffer to overlap the next capture
    /// with CPU inference and display of the completed frame. Both buffers stay
    /// permanently reserved even on timeout or drop; hart 1 must remain parked.
    pub fn into_pipeline(self, spare: &'static mut FrameBuffer) -> Result<Pipeline<'a, 'c>, Error> {
        if !valid_buffer(spare as *mut _ as usize) {
            return Err(Error::InvalidBuffer);
        }
        Ok(Pipeline {
            camera: self,
            spare,
            pending: false,
            spare_rgb: None,
        })
    }
    /// Capture both RGB565 display and planar RGB888 KPU input into paired,
    /// double-buffered static allocations. Each returned Frame contains both
    /// outputs from the same exposure; the next capture uses the other pair.
    pub fn into_rgb_pipeline(
        mut self,
        spare: &'static mut FrameBuffer,
        rgb: &'static mut RgbBuffer,
        spare_rgb: &'static mut RgbBuffer,
    ) -> Result<Pipeline<'a, 'c>, Error> {
        for address in [rgb as *mut _ as usize, spare_rgb as *mut _ as usize] {
            if address % 64 != 0
                || address < 0x4000_0000
                || address
                    .checked_add(core::mem::size_of::<RgbBuffer>())
                    .map_or(true, |end| end > 0x4060_0000)
            {
                return Err(Error::InvalidBuffer);
            }
        }
        if !valid_buffer(spare as *mut _ as usize) {
            return Err(Error::InvalidBuffer);
        }
        self.rgb = Some(rgb);
        Ok(Pipeline {
            camera: self,
            spare,
            spare_rgb: Some(spare_rgb),
            pending: false,
        })
    }
    fn capture_begin(&mut self) -> Result<(), Error> {
        if self.faulted {
            return Err(Error::Faulted);
        }
        let start = cycle_count();
        let result = {
            let dvp = self.data.dvp.borrow_mut();
            compiler_fence(Ordering::SeqCst);
            // SAFETY: owned static buffer, no capture active. Manual one-shot:
            // discard stale frame-start flags, then arm at the next VSYNC.
            unsafe {
                dvp.dvp_cfg.write(|w| {
                    w.bits(
                        8 | if self.rgb.is_some() { 4 } else { 0 }
                            | 0x200
                            | ((WIDTH as u32 / 8) << 12)
                            | ((HEIGHT as u32) << 20),
                    )
                });
                if let Some(rgb) = self.rgb.as_deref_mut() {
                    let base = rgb.bytes.as_mut_ptr() as usize as u32;
                    dvp.r_addr.write(|w| w.bits(base));
                    dvp.g_addr.write(|w| w.bits(base + (WIDTH * HEIGHT) as u32));
                    dvp.b_addr
                        .write(|w| w.bits(base + (2 * WIDTH * HEIGHT) as u32));
                }
                dvp.rgb_addr
                    .write(|w| w.bits(self.buffer.words.as_mut_ptr() as usize as u32));
                dvp.sts.write(|w| w.bits(0x303));
            }
            let timeout = u64::from(self.clocks.cpu().0) * 2;
            while dvp.sts.read().bits() & 1 == 0 {
                if cycle_count().wrapping_sub(start) >= timeout {
                    break;
                }
            }
            if dvp.sts.read().bits() & 1 == 0 {
                Err(Error::Timeout)
            } else {
                unsafe {
                    dvp.sts.write(|w| w.bits(0x303 | 0x30000));
                }
                Ok(())
            }
        };
        if result.is_err() {
            self.poison();
        }
        result
    }
    fn capture_finish(&mut self) -> Result<(), Error> {
        if self.faulted {
            return Err(Error::Faulted);
        }
        let start = cycle_count();
        let result = {
            let dvp = self.data.dvp.borrow_mut();
            let timeout = u64::from(self.clocks.cpu().0) * 2;
            while dvp.sts.read().bits() & 0x100 == 0 {
                if cycle_count().wrapping_sub(start) >= timeout {
                    break;
                }
            }
            if dvp.sts.read().bits() & 0x100 == 0 {
                Err(Error::Timeout)
            } else {
                unsafe {
                    dvp.sts.write(|w| w.bits(0x300));
                }
                crate::dma::fence();
                Ok(())
            }
        };
        if result.is_err() {
            self.poison();
        }
        result
    }
    fn poison(&mut self) {
        self.faulted = true;
        let dvp = self.data.dvp.borrow_mut();
        // SAFETY: static buffers remain owned even if the hardware cannot stop.
        unsafe {
            dvp.dvp_cfg.write(|w| w.bits(0));
            dvp.sts.write(|w| w.bits(0x20000));
        }
    }
}
/// Double-buffered one-shot capture. The returned Frame exclusively borrows
/// the completed buffer while DVP fills the other; another capture cannot swap
/// buffers until that Frame (including any synchronous LCD DMA borrow) is gone.
pub struct Pipeline<'a, 'c, M: Mode = Blocking> {
    camera: Camera<'a, 'c, M>,
    spare: &'static mut FrameBuffer,
    pending: bool,
    spare_rgb: Option<&'static mut RgbBuffer>,
}
impl Pipeline<'_, '_> {
    pub fn capture(&mut self) -> Result<Frame<'_>, Error> {
        if !self.pending {
            self.camera.capture_begin()?;
        }
        self.camera.capture_finish()?;
        core::mem::swap(&mut self.camera.buffer, &mut self.spare);
        core::mem::swap(&mut self.camera.rgb, &mut self.spare_rgb);
        // Arm the next frame as soon as possible after frame-finish, before
        // returning the completed buffer for processing. No DVP borrow is held.
        self.camera.capture_begin()?;
        self.pending = true;
        // SAFETY: finish completed the buffer now in spare. The next capture
        // targets camera.buffer, a distinct static allocation, exclusively.
        Ok(unsafe { completed_frame(self.spare, self.spare_rgb.as_deref_mut()) })
    }
}
// SAFETY: caller must establish frame-finish and ensure no writer targets this
// buffer until the returned exclusive Frame borrow has ended.
unsafe fn completed_frame<'a>(
    buffer: &'a mut FrameBuffer,
    rgb: Option<&'a mut RgbBuffer>,
) -> Frame<'a> {
    crate::dma::fence();
    let words =
        unsafe { core::slice::from_raw_parts_mut(buffer.words.as_mut_ptr().cast::<u32>(), WORDS) };
    let rgb = rgb.map(|buffer| unsafe {
        core::slice::from_raw_parts(buffer.bytes.as_ptr().cast::<u8>(), WIDTH * HEIGHT * 3)
    });
    Frame { words, rgb }
}
impl<M: Mode> Drop for Camera<'_, '_, M> {
    fn drop(&mut self) {
        #[cfg(feature = "async")]
        if M::ASYNC {
            async_io::shutdown();
        }
        let dvp = self.data.dvp.borrow_mut();
        // SAFETY: stop future captures/power down sensor. Static framebuffer
        // remains reserved even if a hardware transaction is stalled.
        unsafe {
            dvp.dvp_cfg.write(|w| w.bits(0));
            dvp.sts.write(|w| w.bits(0x20000));
            dvp.cmos_cfg.modify(|r, w| w.bits(r.bits() | (1 << 24)));
            self.i2c.enable.write(|w| w.bits(0));
        }
    }
}
#[path = "camera_gc0328.rs"]
mod gc0328;

#[cfg(feature = "async")]
#[path = "camera/async_io.rs"]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{interrupt_counts, InterruptHandler};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn framebuffer_rejects_cached_unaligned_and_overrunning_ranges() {
        assert!(valid_buffer(0x405c0000));
        assert!(!valid_buffer(0x805c0000));
        assert!(!valid_buffer(0x405c0004));
        assert!(!valid_buffer(0x405ffff0));
        assert!(!valid_buffer(usize::MAX - 63));
    }
    #[test]
    fn framebuffer_overlay_clips_and_preserves_neighbor_pixels() {
        use embedded_graphics_core::{
            draw_target::DrawTarget,
            geometry::Point,
            pixelcolor::{Rgb565, RgbColor},
            Pixel,
        };
        let mut words = [0x1234_5678u32; WORDS];
        let mut frame = Frame {
            words: &mut words,
            rgb: None,
        };
        frame
            .draw_iter([
                Pixel(Point::new(0, 0), Rgb565::RED),
                Pixel(Point::new(3, 0), Rgb565::BLUE),
                Pixel(Point::new(-1, 0), Rgb565::WHITE),
                Pixel(Point::new(320, 0), Rgb565::WHITE),
                Pixel(Point::new(0, 240), Rgb565::WHITE),
            ])
            .unwrap();
        assert_eq!(frame.packed_words()[0], 0xf800_5678);
        assert_eq!(frame.packed_words()[1], 0x1234_001f);
        assert_eq!(frame.packed_words()[2], 0x1234_5678);
    }
    #[test]
    fn dvp_pixel_pairs_have_correct_raster_order_and_bounds() {
        assert_eq!(pixel(0xf80007e0, 0), 0xf800);
        assert_eq!(pixel(0xf80007e0, 1), 0x07e0);
        let mut words = [0xf80007e0];
        let f = Frame {
            words: &mut words,
            rgb: None,
        };
        assert_eq!(f.pixel(0, 0), Some(0xf800));
        assert_eq!(f.pixel(1, 0), Some(0x07e0));
        assert_eq!(f.pixel(WIDTH, 0), None);
        assert_eq!(f.pixel(0, HEIGHT), None);
    }
}
