//! SPI SD/MMC protocol over async DMA-capable buses, with cancellation poison.
use super::*;
use crate::{dma::AsyncDma, mode::Async};
use core::{
    future::{poll_fn, Future},
    marker::PhantomData,
    pin::pin,
    task::Poll,
};
use embedded_hal_async::{delay::DelayNs as AsyncDelay, spi::SpiBus as AsyncSpi};
/// Async mode-0 SPI plus synchronous abort/reconfiguration and monotonic time.
/// set_frequency must stop any previously cancelled/forgotten transfer before
/// returning and select a frequency no higher than the requested maximum.
pub trait AsyncBus: AsyncSpi<u8> {
    fn set_frequency(&mut self, hz: u32) -> Result<(), Self::Error>;
    fn now_ms(&self) -> u64;
}
impl<P: spi::Instance> AsyncBus for Spi<'_, '_, P, Async> {
    fn set_frequency(&mut self, hz: u32) -> Result<(), Self::Error> {
        self.configure(SpiConfig {
            frequency: hz,
            mode: MODE_0,
        })
    }
    fn now_ms(&self) -> u64 {
        self.milliseconds()
    }
}
pub type AsyncCard<B, C, D> = Card<B, C, D, Async>;
/// Protocol result retaining the async bus and chip-select error types.
pub type AsyncResult<T, B, C> = Result<
    T,
    Error<
        <B as embedded_hal::spi::ErrorType>::Error,
        <C as embedded_hal::digital::ErrorType>::Error,
    >,
>;
struct Selected<'a, C: OutputPin> {
    cs: &'a mut C,
    armed: bool,
}
impl<C: OutputPin> Selected<'_, C> {
    fn high(&mut self) -> Result<(), C::Error> {
        let r = self.cs.set_high();
        if r.is_ok() {
            self.armed = false;
        }
        r
    }
}
impl<C: OutputPin> Drop for Selected<'_, C> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.cs.set_high();
        }
    }
}
// A timer also bounds a stalled SPI future, not just card response polling.
async fn io<T, E, D: AsyncDelay>(
    operation: impl Future<Output = Result<T, E>>,
    delay: &mut D,
    ms: u32,
) -> Result<T, Error<E, core::convert::Infallible>> {
    let mut operation = pin!(operation);
    let mut timeout = pin!(delay.delay_ms(ms));
    poll_fn(|cx| {
        if let Poll::Ready(v) = operation.as_mut().poll(cx) {
            return Poll::Ready(v.map_err(Error::Bus));
        }
        if timeout.as_mut().poll(cx).is_ready() {
            Poll::Ready(Err(Error::Timeout))
        } else {
            Poll::Pending
        }
    })
    .await
}
fn bus_error<B, C>(e: Error<B, core::convert::Infallible>) -> Error<B, C> {
    match e {
        Error::Bus(e) => Error::Bus(e),
        Error::Timeout => Error::Timeout,
        _ => unreachable!(),
    }
}
struct Session<'a, B: AsyncBus, C: OutputPin, D: AsyncDelay> {
    bus: &'a mut B,
    selected: Selected<'a, C>,
    delay: &'a mut D,
    config: Config,
}
impl<B: AsyncBus, C: OutputPin, D: AsyncDelay> Session<'_, B, C, D> {
    async fn read(&mut self, out: &mut [u8]) -> Result<(), Error<B::Error, C::Error>> {
        io(self.bus.read(out), self.delay, self.config.timeout_ms)
            .await
            .map_err(bus_error)
    }
    async fn write(&mut self, data: &[u8]) -> Result<(), Error<B::Error, C::Error>> {
        io(self.bus.write(data), self.delay, self.config.timeout_ms)
            .await
            .map_err(bus_error)
    }
    async fn byte(&mut self) -> Result<u8, Error<B::Error, C::Error>> {
        let mut b = [0];
        self.read(&mut b).await?;
        Ok(b[0])
    }
    fn deadline(&self, start: u64, ms: u32) -> Result<(), Error<B::Error, C::Error>> {
        if self.bus.now_ms().wrapping_sub(start) >= u64::from(ms) {
            Err(Error::Timeout)
        } else {
            Ok(())
        }
    }
    async fn wait_ready(&mut self) -> Result<(), Error<B::Error, C::Error>> {
        let start = self.bus.now_ms();
        loop {
            self.deadline(start, self.config.timeout_ms)?;
            if self.byte().await? == 255 {
                return Ok(());
            }
            self.delay.delay_us(100).await;
        }
    }
    async fn command(&mut self, index: u8, arg: u32) -> Result<u8, Error<B::Error, C::Error>> {
        self.wait_ready().await?;
        self.write(&packet(index, arg)).await?;
        for _ in 0..10 {
            let b = self.byte().await?;
            if b & 128 == 0 {
                return Ok(b);
            }
        }
        Err(Error::ResponseTimeout(index))
    }
    async fn expect(
        &mut self,
        index: u8,
        arg: u32,
        expected: u8,
    ) -> Result<(), Error<B::Error, C::Error>> {
        let status = self.command(index, arg).await?;
        if status == expected {
            Ok(())
        } else {
            Err(Error::Response {
                command: index,
                status,
            })
        }
    }
    async fn data(&mut self, out: &mut [u8]) -> Result<(), Error<B::Error, C::Error>> {
        let start = self.bus.now_ms();
        let mut polls = 0;
        loop {
            self.deadline(start, self.config.timeout_ms)?;
            let token = self.byte().await?;
            if token == 0xfe {
                break;
            }
            if token != 255 {
                return Err(Error::ReadToken(token));
            }
            polls += 1;
            if polls >= 16 {
                self.delay.delay_us(100).await;
            }
        }
        // All callers read either a 16-byte register or a 512-byte sector.
        // Read payload and CRC together to avoid a second DMA setup/wakeup.
        assert!(out.len() <= 512);
        let mut frame = [0; 514];
        let n = out.len();
        self.read(&mut frame[..n + 2]).await?;
        if u16::from_be_bytes([frame[n], frame[n + 1]]) != crc16(&frame[..n]) {
            Err(Error::Crc)
        } else {
            out.copy_from_slice(&frame[..n]);
            Ok(())
        }
    }
    // CMD12 is legal during incoming data: no pre-command wait_ready. SPI
    // returns a stuff byte before R1b, followed by an optional busy interval.
    async fn stop_read(&mut self) -> Result<(), Error<B::Error, C::Error>> {
        self.write(&packet(12, 0)).await?;
        let _ = self.byte().await?;
        for _ in 0..10 {
            let status = self.byte().await?;
            if status & 128 == 0 {
                if status != 0 {
                    return Err(Error::Response {
                        command: 12,
                        status,
                    });
                }
                return self.wait_ready().await;
            }
        }
        Err(Error::ResponseTimeout(12))
    }
    async fn finish<T>(
        mut self,
        result: Result<T, Error<B::Error, C::Error>>,
    ) -> Result<T, Error<B::Error, C::Error>> {
        let flush = io(self.bus.flush(), self.delay, self.config.timeout_ms)
            .await
            .map_err(bus_error);
        let high = self.selected.high().map_err(Error::ChipSelect);
        // On an I/O timeout a custom bus may still be unusable; bounded writes
        // still attempt trailing clocks. The K210 bus aborts dropped DMA futures.
        let clocks = io(self.bus.write(&[255]), self.delay, self.config.timeout_ms)
            .await
            .map_err(bus_error);
        let drain = io(self.bus.flush(), self.delay, self.config.timeout_ms)
            .await
            .map_err(bus_error);
        result.and_then(|v| flush.and(high).and(clocks).and(drain).map(|()| v))
    }
}
impl<B: AsyncBus, C: OutputPin, D: AsyncDelay> Card<B, C, D, Async> {
    /// Construct without hardware access; explicit async initialize is required.
    pub fn new_async(bus: B, cs: C, delay: D, config: Config) -> Self {
        Self {
            bus,
            cs,
            delay,
            config,
            info: None,
            faulted: false,
            busy: false,
            streaming: false,
            _mode: PhantomData,
        }
    }
    /// Abort retained transport activity and deassert CS before returning owners.
    /// Reinitialize the card before constructing another protocol session.
    pub fn release(mut self) -> AsyncResult<(B, C, D), B, C> {
        self.bus.set_frequency(400000).map_err(Error::Bus)?;
        self.cs.set_high().map_err(Error::ChipSelect)?;
        Ok((self.bus, self.cs, self.delay))
    }
    fn ready(&self) -> Result<CardInfo, Error<B::Error, C::Error>> {
        if self.is_faulted() {
            Err(Error::Faulted)
        } else {
            self.info.ok_or(Error::NotInitialized)
        }
    }
    fn select(&mut self) -> AsyncResult<Session<'_, B, C, D>, B, C> {
        if let Err(e) = self.cs.set_low() {
            let _ = self.cs.set_high();
            return Err(Error::ChipSelect(e));
        }
        Ok(Session {
            bus: &mut self.bus,
            selected: Selected {
                cs: &mut self.cs,
                armed: true,
            },
            delay: &mut self.delay,
            config: self.config,
        })
    }
    fn complete<T>(
        &mut self,
        result: Result<T, Error<B::Error, C::Error>>,
    ) -> Result<T, Error<B::Error, C::Error>> {
        self.busy = false;
        if result.is_err() {
            self.faulted = true;
        }
        result
    }
    async fn cmd(&mut self, index: u8, arg: u32) -> Result<u8, Error<B::Error, C::Error>> {
        let mut s = self.select()?;
        let result = s.command(index, arg).await;
        s.finish(result).await
    }
    /// Initialize/reinitialize after errors or cancellation. Uses <=400 kHz until
    /// ready, CRC7/CRC16 validation, then configured clock (max 25 MHz).
    /// Does not modify user sectors. Cancellation leaves the session faulted.
    pub async fn initialize(&mut self) -> Result<CardInfo, Error<B::Error, C::Error>> {
        if self.config.frequency == 0
            || self.config.frequency > 25_000_000
            || self.config.timeout_ms == 0
            || self.config.init_timeout_ms == 0
        {
            return Err(Error::InvalidConfig);
        }
        self.busy = true;
        self.info = None;
        self.faulted = true;
        let result = self.initialize_inner().await;
        self.busy = false;
        match result {
            Ok(info) => {
                self.info = Some(info);
                self.faulted = false;
                Ok(info)
            }
            Err(e) => {
                let _ = self.cs.set_high();
                Err(e)
            }
        }
    }
    async fn initialize_inner(&mut self) -> Result<CardInfo, Error<B::Error, C::Error>> {
        // configure() cancels forgotten DMA before we touch CS or await again.
        self.bus.set_frequency(400000).map_err(Error::Bus)?;
        self.cs.set_high().map_err(Error::ChipSelect)?;
        self.delay.delay_ms(1).await;
        io(
            self.bus.write(&[255; 10]),
            &mut self.delay,
            self.config.timeout_ms,
        )
        .await
        .map_err(bus_error)?;
        io(self.bus.flush(), &mut self.delay, self.config.timeout_ms)
            .await
            .map_err(bus_error)?;
        // Stop an old CMD18 stream even after the prior Card was released or
        // the MCU restarted. Native/idle cards can reject/ignore this command;
        // a successful CMD0 below is still required before clearing poison.
        {
            let mut s = self.select()?;
            let stopped = s.stop_read().await;
            let recovered = match stopped {
                Err(Error::ResponseTimeout(12) | Error::Response { command: 12, .. }) => Ok(()),
                other => other,
            };
            s.finish(recovered).await?;
        }
        self.streaming = false;
        // A reset MCU can meet a card still shifting a partial CMD17 frame.
        // CS-high clocks alone did not recover the tested card. Drain at least
        // one full data frame with CS low before sending a fresh CMD0. Only
        // all-one dummy bytes are emitted, never a write token or command.
        {
            let mut s = self.select()?;
            let result = async {
                for _ in 0..32 {
                    s.write(&[255; 32]).await?;
                }
                Ok(())
            }
            .await;
            s.finish(result).await?;
        }
        let r = self.cmd(0, 0).await?;
        if r != 1 {
            return Err(Error::Response {
                command: 0,
                status: r,
            });
        }
        let v2 = {
            let mut s = self.select()?;
            let result = async {
                let r = s.command(8, 0x1aa).await?;
                if r == 5 {
                    return Ok(false);
                }
                if r != 1 {
                    return Err(Error::Response {
                        command: 8,
                        status: r,
                    });
                }
                let mut r7 = [0; 4];
                s.read(&mut r7).await?;
                if r7 != [0, 0, 1, 0xaa] {
                    return Err(Error::Voltage);
                }
                Ok(true)
            }
            .await;
            s.finish(result).await?
        };
        let start = self.bus.now_ms();
        let mut mmc = false;
        loop {
            if self.bus.now_ms().wrapping_sub(start) >= u64::from(self.config.init_timeout_ms) {
                return Err(Error::Timeout);
            }
            let prefix = self.cmd(55, 0).await?;
            if prefix & 4 != 0 && !v2 {
                mmc = true;
                break;
            }
            if prefix > 1 {
                return Err(Error::Response {
                    command: 55,
                    status: prefix,
                });
            }
            let status = self.cmd(41, if v2 { 1 << 30 } else { 0 }).await?;
            if status == 0 {
                break;
            }
            if status & 4 != 0 && !v2 {
                mmc = true;
                break;
            }
            if status != 1 {
                return Err(Error::Response {
                    command: 41,
                    status,
                });
            }
            self.delay.delay_ms(1).await;
        }
        if mmc {
            loop {
                if self.bus.now_ms().wrapping_sub(start) >= u64::from(self.config.init_timeout_ms) {
                    return Err(Error::Timeout);
                }
                let status = self.cmd(1, 0x00ff8000).await?;
                if status == 0 {
                    break;
                }
                if status != 1 {
                    return Err(Error::Response { command: 1, status });
                }
                self.delay.delay_ms(1).await;
            }
        }
        let ocr = {
            let mut s = self.select()?;
            let result = async {
                s.expect(58, 0, 0).await?;
                let mut o = [0; 4];
                s.read(&mut o).await?;
                Ok(u32::from_be_bytes(o))
            }
            .await;
            s.finish(result).await?
        };
        if ocr & (1 << 31) == 0 || ocr & 0x00300000 == 0 {
            return Err(Error::Voltage);
        }
        let kind = if mmc {
            if ocr & 0x60000000 != 0 {
                return Err(Error::UnsupportedCard);
            }
            Kind::Mmc
        } else if v2 && ocr & (1 << 30) != 0 {
            Kind::SdHc
        } else if v2 {
            Kind::SdV2
        } else {
            Kind::SdV1
        };
        if kind != Kind::SdHc {
            let mut s = self.select()?;
            let r = s.expect(16, 512, 0).await;
            s.finish(r).await?;
        }
        {
            let mut s = self.select()?;
            let r = s.expect(59, 1, 0).await;
            s.finish(r).await?;
        }
        let mut csd = [0; 16];
        let mut cid = [0; 16];
        for (index, out) in [(9, &mut csd), (10, &mut cid)] {
            let mut s = self.select()?;
            let result = async {
                s.expect(index, 0, 0).await?;
                s.data(out).await
            }
            .await;
            s.finish(result).await?;
        }
        let blocks = capacity(&csd, kind).ok_or(Error::InvalidCsd)?;
        if csd[15] != ((crc7(&csd[..15]) << 1) | 1) || cid[15] != ((crc7(&cid[..15]) << 1) | 1) {
            return Err(Error::Crc);
        }
        self.bus
            .set_frequency(
                self.config
                    .frequency
                    .min(transfer_speed(csd[3]).ok_or(Error::InvalidCsd)?),
            )
            .map_err(Error::Bus)?;
        Ok(CardInfo {
            kind,
            blocks,
            ocr,
            csd,
            cid,
            write_protected: csd[14] & 0x30 != 0,
        })
    }
    /// Caller block is changed only after successful data CRC and CS cleanup.
    pub async fn read_block(
        &mut self,
        lba: u32,
        out: &mut Block,
    ) -> Result<(), Error<B::Error, C::Error>> {
        let info = self.ready()?;
        let arg = address(info, lba).ok_or(Error::OutOfRange)?;
        self.busy = true;
        let mut block = [0; 512];
        let result = async {
            let mut s = self.select()?;
            let r = async {
                s.expect(17, arg, 0).await?;
                s.data(&mut block).await
            }
            .await;
            s.finish(r).await
        }
        .await;
        self.complete(result)?;
        *out = block;
        Ok(())
    }
    /// Overwrites a deliberately chosen sector. Cancellation or failure can
    /// leave a partial/committed sector: reinitialize and verify at application
    /// level. This is not a power-fail-atomic operation.
    pub async fn write_block(
        &mut self,
        lba: u32,
        data: &Block,
    ) -> Result<(), Error<B::Error, C::Error>> {
        let info = self.ready()?;
        if info.write_protected {
            return Err(Error::WriteProtected);
        }
        let arg = address(info, lba).ok_or(Error::OutOfRange)?;
        self.busy = true;
        let result = async {
            let mut s = self.select()?;
            let r = async {
                s.expect(24, arg, 0).await?;
                s.write(&[255, 0xfe]).await?;
                s.write(data).await?;
                s.write(&crc16(data).to_be_bytes()).await?;
                let start = s.bus.now_ms();
                let response = loop {
                    s.deadline(start, s.config.timeout_ms)?;
                    let b = s.byte().await?;
                    if b != 255 {
                        break b;
                    }
                };
                s.wait_ready().await?;
                if response & 31 != 5 {
                    return Err(Error::WriteRejected(response));
                }
                s.expect(13, 0, 0).await?;
                let status = s.byte().await?;
                if status != 0 {
                    return Err(Error::WriteStatus(status));
                }
                Ok(())
            }
            .await;
            s.finish(r).await
        }
        .await;
        self.complete(result)
    }
    /// SD batches use CMD18/CMD12 with per-sector CRC. Legacy MMC retains
    /// single-block commands. CRC-checked blocks can be visible before a later
    /// CRC/stop failure or cancellation; reinitialize before another operation.
    pub async fn read_blocks(
        &mut self,
        start: u32,
        out: &mut [Block],
    ) -> Result<(), Error<B::Error, C::Error>> {
        let info = self.ready()?;
        range(info, start, out.len()).ok_or(Error::OutOfRange)?;
        if out.len() < 2 || info.kind == Kind::Mmc {
            for (i, b) in out.iter_mut().enumerate() {
                self.read_block(start + i as u32, b).await?;
            }
            return Ok(());
        }
        let arg = address(info, start).ok_or(Error::OutOfRange)?;
        self.busy = true;
        self.streaming = true;
        let mut stopped = false;
        let result = async {
            let mut s = self.select()?;
            let data = async {
                s.expect(18, arg, 0).await?;
                let mut block = [0; 512];
                for out in out.iter_mut() {
                    s.data(&mut block).await?;
                    *out = block;
                }
                Ok(())
            }
            .await;
            let stop = s.stop_read().await;
            stopped = stop.is_ok();
            s.finish(data.and(stop)).await
        }
        .await;
        if stopped {
            self.streaming = false;
        }
        self.complete(result)
    }
    /// Earlier sectors can be committed before a later error. Validate full range
    /// before sending any command; write-protection is checked first.
    pub async fn write_blocks(
        &mut self,
        start: u32,
        data: &[Block],
    ) -> Result<(), Error<B::Error, C::Error>> {
        let info = self.ready()?;
        if info.write_protected {
            return Err(Error::WriteProtected);
        }
        range(info, start, data.len()).ok_or(Error::OutOfRange)?;
        for (i, b) in data.iter().enumerate() {
            self.write_block(start + i as u32, b).await?;
        }
        Ok(())
    }
}
pub type MaixDockAsyncMmc<'a, 'c, D> =
    AsyncCard<Spi<'a, 'c, pac::SPI1, Async>, Pin<'a, 'c, Output>, D>;
/// Dock slot pin mapping; borrows whole-controller AsyncDma through SPI1.
/// Does not initialize or write the card. Delay must yield to the runtime.
pub fn maix_dock_async<'a, 'c, 'd, D: AsyncDelay>(
    regs: pac::SPI1,
    io: &'a Io<'c>,
    clocks: &'c Clocks,
    dma: &'d mut AsyncDma<'c>,
    delay: D,
    config: Config,
) -> Result<MaixDockAsyncMmc<'d, 'c, D>, BoardError>
where
    'a: 'd,
{
    let cs = io
        .gpio::<9, 29>(Pull::Up)
        .map_err(BoardError::Pins)?
        .into_output(PinState::High);
    let bus = Spi::new(
        regs,
        io,
        clocks,
        Pins {
            sck: 27,
            mosi: 28,
            miso: 26,
        },
        SpiConfig {
            frequency: 400000,
            mode: MODE_0,
        },
    )
    .map_err(BoardError::Spi)?
    .into_async(dma);
    Ok(Card::new_async(bus, cs, delay, config))
}
