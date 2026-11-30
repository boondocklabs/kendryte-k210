//! Standard 1-1-1 SPI NOR flash, with a separate blocking 1-1-4 SPI3 read.
//! No implicit erase, unlock, chip erase or XIP.
//! Winbond W25Q / GigaDevice GD25Q/GD25LQ, 1–16 MiB, 24-bit addressing.
//! Mutations are verified and latch a fault until recovery on error/cancellation.
use crate::mode::{Blocking, Mode};
use core::marker::PhantomData;
use embedded_hal::delay::DelayNs;
#[cfg(feature = "async")]
use {crate::mode::Async, embedded_hal_async::delay::DelayNs as AsyncDelay};
mod spi3;
pub use spi3::{Spi3, Spi3Error, DEFAULT_QUAD_READ_HZ};
pub const PAGE_SIZE: usize = 256;
pub const ERASE_SIZE: usize = 4096;
pub(crate) const READ_CHUNK: usize = 4096;

/// One native-CS command, followed by either transmit or receive data.
/// Implementations must release CS on every error and preserve CS throughout
/// the command/data phases. Empty command, or simultaneous TX/RX, is invalid.
pub trait Bus {
    type Error;
    fn command(&mut self, command: &[u8], write: &[u8], read: &mut [u8])
        -> Result<(), Self::Error>;
}
#[cfg(feature = "async")]
#[allow(async_fn_in_trait)]
pub trait AsyncBus {
    type Error;
    /// As for Bus, including on cancellation. No hardware caller pointers may
    /// survive cancellation or a forgotten future unless permanently retained.
    async fn command(
        &mut self,
        command: &[u8],
        write: &[u8],
        read: &mut [u8],
    ) -> Result<(), Self::Error>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Info {
    pub jedec_id: [u8; 3],
    pub capacity: u32,
    pub page_size: u32,
    pub erase_size: u32,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Bus(E),
    NotInitialized,
    UnsupportedDevice([u8; 3]),
    OutOfBounds,
    NotAligned,
    Faulted,
    Timeout,
    Protected,
    WriteEnable,
    NeedsErase(u32),
    Verify(u32),
    InvalidConfig,
}
impl<E: core::fmt::Debug> embedded_storage::nor_flash::NorFlashError for Error<E> {
    fn kind(&self) -> embedded_storage::nor_flash::NorFlashErrorKind {
        use embedded_storage::nor_flash::NorFlashErrorKind as K;
        match self {
            Self::OutOfBounds => K::OutOfBounds,
            Self::NotAligned => K::NotAligned,
            _ => K::Other,
        }
    }
}
/// The bus owns CS. Data writes split at page boundaries and never erase
/// implicitly. A failed/cancelled mutation may have changed a prefix; recover
/// waits for WIP to clear and disables writes, but cannot undo those changes.
pub struct Flash<B, D, M: Mode = Blocking> {
    bus: B,
    delay: D,
    info: Option<Info>,
    dirty: bool,
    poll_limit: u32,
    _mode: PhantomData<M>,
}
impl<B, D, M: Mode> Flash<B, D, M> {
    fn construct(bus: B, delay: D) -> Self {
        Self {
            bus,
            delay,
            info: None,
            dirty: false,
            poll_limit: 3000,
            _mode: PhantomData,
        }
    }
    pub fn info(&self) -> Option<Info> {
        self.info
    }
    pub fn is_faulted(&self) -> bool {
        self.dirty
    }
    /// Millisecond busy-poll budget; command transfer time is additional.
    /// Async callers should also apply an overall runtime deadline.
    pub fn set_poll_limit(
        &mut self,
        milliseconds: u32,
    ) -> Result<(), Error<core::convert::Infallible>> {
        if milliseconds == 0 {
            return Err(Error::InvalidConfig);
        }
        self.poll_limit = milliseconds;
        Ok(())
    }
    pub fn release(self) -> (B, D) {
        (self.bus, self.delay)
    }
    fn ready<E>(&self) -> Result<Info, Error<E>> {
        if self.dirty {
            return Err(Error::Faulted);
        }
        self.info.ok_or(Error::NotInitialized)
    }
}
impl<B: Bus, D: DelayNs> Flash<B, D> {
    pub fn new(bus: B, delay: D) -> Self {
        Self::construct(bus, delay)
    }
}
#[cfg(feature = "async")]
impl<B: AsyncBus, D: AsyncDelay> Flash<B, D, Async> {
    pub fn new_async(bus: B, delay: D) -> Self {
        Self::construct(bus, delay)
    }
}

macro_rules! call {
    (Blocking,$e:expr) => {
        $e
    };
    (Async,$e:expr) => {
        $e.await
    };
}
macro_rules! methods {
    ($mode:ident,$bus:ident,$delay:ident,$($asyn:tt)?) => {
        impl<B: $bus, D: $delay> Flash<B, D, $mode> {
            pub $($asyn)? fn jedec_id(&mut self) -> Result<[u8; 3], Error<B::Error>> {
                let mut id = [0; 3];
                call!(
                    $mode,
                    self.bus.command(&[0x9f], &[], &mut id)
                )
                .map_err(Error::Bus)?;
                Ok(id)
            }
            pub $($asyn)? fn status(&mut self) -> Result<u8, Error<B::Error>> {
                let mut s = [0];
                call!($mode, self.bus.command(&[0x05], &[], &mut s)).map_err(Error::Bus)?;
                Ok(s[0])
            }
            $($asyn)? fn wait_ready(&mut self) -> Result<(), Error<B::Error>> {
                for n in 0..=self.poll_limit {
                    if call!($mode, self.status())? & 1 == 0 {
                        return Ok(());
                    }
                    if n == self.poll_limit {
                        return Err(Error::Timeout);
                    }
                    call!($mode, self.delay.delay_ms(1));
                }
                unreachable!()
            }
            pub $($asyn)? fn init(&mut self) -> Result<Info, Error<B::Error>> {
                if self.dirty {
                    return Err(Error::Faulted);
                }
                self.info = None;
                call!($mode, self.wait_ready())?;
                let info = identify(call!($mode, self.jedec_id())?)
                    .map_err(Error::UnsupportedDevice)?;
                self.info = Some(info);
                Ok(info)
            }
            /// Read the SFDP address space without modifying chip configuration.
            pub $($asyn)? fn read_sfdp(
                &mut self,
                address: u32,
                output: &mut [u8],
            ) -> Result<(), Error<B::Error>> {
                bounds(address, output.len(), 1 << 24)?;
                for (i, chunk) in output.chunks_mut(READ_CHUNK).enumerate() {
                    let a = address + i as u32 * READ_CHUNK as u32;
                    let cmd = [0x5a, (a >> 16) as u8, (a >> 8) as u8, a as u8, 0];
                    call!($mode, self.bus.command(&cmd, &[], chunk)).map_err(Error::Bus)?;
                }
                Ok(())
            }
            $($asyn)? fn read_raw(&mut self, address: u32, output: &mut [u8]) -> Result<(), Error<B::Error>> {
                for (i, chunk) in output.chunks_mut(READ_CHUNK).enumerate() {
                    let cmd = address_command(0x03, address + i as u32 * READ_CHUNK as u32);
                    call!($mode, self.bus.command(&cmd, &[], chunk)).map_err(Error::Bus)?;
                }
                Ok(())
            }
            pub $($asyn)? fn read(&mut self, address: u32, output: &mut [u8]) -> Result<(), Error<B::Error>> {
                let info = self.ready()?;
                bounds(address, output.len(), info.capacity)?;
                if output.is_empty() {
                    return Ok(());
                }
                call!($mode, self.wait_ready())?;
                call!($mode, self.read_raw(address, output))
            }
            /// Clear the mutation fault only after the chip is idle and WEL is
            /// cleared. Does not undo or automatically retry a partial mutation.
            pub $($asyn)? fn recover(&mut self) -> Result<(), Error<B::Error>> {
                call!($mode, self.wait_ready())?;
                call!(
                    $mode,
                    self.bus.command(&[0x04], &[], &mut [])
                )
                .map_err(Error::Bus)?;
                if call!($mode, self.status())? & 3 != 0 {
                    return Err(Error::WriteEnable);
                }
                self.dirty = false;
                Ok(())
            }
            $($asyn)? fn writable(&mut self) -> Result<(), Error<B::Error>> {
                call!($mode, self.wait_ready())?;
                let s1 = call!($mode, self.status())?;
                let mut s2 = [0];
                call!(
                    $mode,
                    self.bus.command(&[0x35], &[], &mut s2)
                )
                .map_err(Error::Bus)?;
                // Never clear protection automatically. CMP inverts BP protection.
                if s1 & 0x1c != 0 || s2[0] & 0x40 != 0 {
                    return Err(Error::Protected);
                }
                Ok(())
            }
            $($asyn)? fn write_enable(&mut self) -> Result<(), Error<B::Error>> {
                call!(
                    $mode,
                    self.bus.command(&[0x06], &[], &mut [])
                )
                .map_err(Error::Bus)?;
                if call!($mode, self.status())? & 3 != 2 {
                    return Err(Error::WriteEnable);
                }
                Ok(())
            }
            /// Program whole byte ranges, splitting at 256-byte page boundaries.
            /// Preflight rejects all attempted 0-to-1 transitions before WREN.
            pub $($asyn)? fn program(&mut self, address: u32, input: &[u8]) -> Result<(), Error<B::Error>> {
                let info = self.ready()?;
                bounds(address, input.len(), info.capacity)?;
                if input.is_empty() {
                    return Ok(());
                }
                call!($mode, self.writable())?;
                let mut scratch = [0; PAGE_SIZE];
                for (i, chunk) in input.chunks(PAGE_SIZE).enumerate() {
                    let a = address + (i * PAGE_SIZE) as u32;
                    call!(
                        $mode,
                        self.read_raw(a, &mut scratch[..chunk.len()])
                    )?;
                    for (j, (&old, &new)) in scratch.iter().zip(chunk).enumerate() {
                        if old & new != new {
                            return Err(Error::NeedsErase(a + j as u32));
                        }
                    }
                }
                self.dirty = true;
                let mut sent = 0;
                while sent < input.len() {
                    let a = address + sent as u32;
                    let n = (PAGE_SIZE - (a as usize % PAGE_SIZE)).min(input.len() - sent);
                    call!($mode, self.write_enable())?;
                    call!(
                        $mode,
                        self.bus
                            .command(&address_command(0x02, a), &input[sent..sent + n], &mut [])
                    )
                    .map_err(Error::Bus)?;
                    call!($mode, self.wait_ready())?;
                    call!($mode, self.read_raw(a, &mut scratch[..n]))?;
                    if let Some(i) = scratch[..n]
                        .iter()
                        .zip(&input[sent..sent + n])
                        .position(|(a, b)| a != b)
                    {
                        return Err(Error::Verify(a + i as u32));
                    }
                    sent += n;
                }
                call!($mode, self.recover())
            }
            /// Erase [from,to), both 4 KiB aligned. No chip-erase command exists.
            pub $($asyn)? fn erase(&mut self, from: u32, to: u32) -> Result<(), Error<B::Error>> {
                let info = self.ready()?;
                if to < from {
                    return Err(Error::OutOfBounds);
                }
                bounds(from, (to - from) as usize, info.capacity)?;
                if from % ERASE_SIZE as u32 != 0 || to % ERASE_SIZE as u32 != 0 {
                    return Err(Error::NotAligned);
                }
                if from == to {
                    return Ok(());
                }
                call!($mode, self.writable())?;
                self.dirty = true;
                let mut scratch = [0; PAGE_SIZE];
                for a in (from..to).step_by(ERASE_SIZE) {
                    call!($mode, self.write_enable())?;
                    call!(
                        $mode,
                        self.bus.command(&address_command(0x20, a), &[], &mut [])
                    )
                    .map_err(Error::Bus)?;
                    call!($mode, self.wait_ready())?;
                    for offset in (0..ERASE_SIZE).step_by(PAGE_SIZE) {
                        call!(
                            $mode,
                            self.read_raw(a + offset as u32, &mut scratch)
                        )?;
                        if let Some(i) = scratch.iter().position(|&x| x != 0xff) {
                            return Err(Error::Verify(a + offset as u32 + i as u32));
                        }
                    }
                }
                call!($mode, self.recover())
            }
        }
    }
}
methods!(Blocking, Bus, DelayNs,);
#[cfg(feature = "async")]
methods!(Async, AsyncBus, AsyncDelay, async);

fn identify(id: [u8; 3]) -> Result<Info, [u8; 3]> {
    if !matches!((id[0], id[1]), (0xef, 0x40 | 0x60) | (0xc8, 0x40 | 0x60))
        || !(0x14..=0x18).contains(&id[2])
    {
        return Err(id);
    }
    Ok(Info {
        jedec_id: id,
        capacity: 1u32 << id[2],
        page_size: PAGE_SIZE as u32,
        erase_size: ERASE_SIZE as u32,
    })
}
fn bounds<E>(address: u32, len: usize, capacity: u32) -> Result<(), Error<E>> {
    if address > capacity || len > (capacity - address) as usize {
        Err(Error::OutOfBounds)
    } else {
        Ok(())
    }
}
fn address_command(op: u8, a: u32) -> [u8; 4] {
    [op, (a >> 16) as u8, (a >> 8) as u8, a as u8]
}

impl<B: Bus, D: DelayNs> embedded_storage::nor_flash::ErrorType for Flash<B, D>
where
    B::Error: core::fmt::Debug,
{
    type Error = Error<B::Error>;
}
impl<B: Bus, D: DelayNs> embedded_storage::nor_flash::ReadNorFlash for Flash<B, D>
where
    B::Error: core::fmt::Debug,
{
    const READ_SIZE: usize = 1;
    fn capacity(&self) -> usize {
        self.info.map_or(0, |i| i.capacity as usize)
    }
    fn read(&mut self, o: u32, b: &mut [u8]) -> Result<(), Self::Error> {
        Flash::<B, D>::read(self, o, b)
    }
}
impl<B: Bus, D: DelayNs> embedded_storage::nor_flash::NorFlash for Flash<B, D>
where
    B::Error: core::fmt::Debug,
{
    const WRITE_SIZE: usize = 1;
    const ERASE_SIZE: usize = ERASE_SIZE;
    fn write(&mut self, o: u32, b: &[u8]) -> Result<(), Self::Error> {
        self.program(o, b)
    }
    fn erase(&mut self, f: u32, t: u32) -> Result<(), Self::Error> {
        Flash::<B, D>::erase(self, f, t)
    }
}
#[cfg(feature = "async")]
impl<B: AsyncBus, D: AsyncDelay> embedded_storage::nor_flash::ErrorType for Flash<B, D, Async>
where
    B::Error: core::fmt::Debug,
{
    type Error = Error<B::Error>;
}
#[cfg(feature = "async")]
impl<B: AsyncBus, D: AsyncDelay> embedded_storage_async::nor_flash::ReadNorFlash
    for Flash<B, D, Async>
where
    B::Error: core::fmt::Debug,
{
    const READ_SIZE: usize = 1;
    fn capacity(&self) -> usize {
        self.info.map_or(0, |i| i.capacity as usize)
    }
    async fn read(&mut self, o: u32, b: &mut [u8]) -> Result<(), Self::Error> {
        Flash::<B, D, Async>::read(self, o, b).await
    }
}
#[cfg(feature = "async")]
impl<B: AsyncBus, D: AsyncDelay> embedded_storage_async::nor_flash::NorFlash for Flash<B, D, Async>
where
    B::Error: core::fmt::Debug,
{
    const WRITE_SIZE: usize = 1;
    const ERASE_SIZE: usize = ERASE_SIZE;
    async fn write(&mut self, o: u32, b: &[u8]) -> Result<(), Self::Error> {
        self.program(o, b).await
    }
    async fn erase(&mut self, f: u32, t: u32) -> Result<(), Self::Error> {
        Flash::<B, D, Async>::erase(self, f, t).await
    }
}
#[cfg(test)]
mod tests;
