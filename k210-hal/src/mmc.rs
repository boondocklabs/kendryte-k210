//! SPI-mode SD/SDSC/SDHC/SDXC and legacy byte-addressed MMC block storage.
//!
//! No native SD/MMC/eMMC controller, filesystem, erase or formatting API.
//! Reads and writes use CRC-checked 512-byte sectors. Blocking operations use
//! single-block commands; async SD batches use CMD18/CMD12 streaming reads.
use crate::{
    clock::Clocks,
    delay::Delay,
    gpio::{Output, Pin},
    io::{Io, PinError, Pull},
    mode::{Blocking, Mode},
    pac,
    spi::{self, Config as SpiConfig, Pins, Spi},
};
use embedded_hal::{
    delay::DelayNs,
    digital::{OutputPin, PinState},
    spi::{SpiBus, MODE_0},
};

pub type Block = [u8; 512];
/// A mode-0 SPI bus with adjustable clock and a monotonic millisecond clock.
/// `set_frequency` must choose a rate no higher than the requested maximum.
pub trait Bus: SpiBus<u8> {
    fn set_frequency(&mut self, hz: u32) -> Result<(), Self::Error>;
    fn now_ms(&self) -> u64;
}
impl<P: spi::Instance> Bus for Spi<'_, '_, P> {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    SdV1,
    SdV2,
    SdHc,
    Mmc,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardInfo {
    pub kind: Kind,
    /// Number of 512-byte blocks; u64 permits an SDXC CSD's full 2^32 blocks.
    pub blocks: u64,
    pub ocr: u32,
    pub csd: [u8; 16],
    /// Contains a manufacturer serial number; avoid publishing it in logs.
    pub cid: [u8; 16],
    /// CSD temporary/permanent protection; no external switch sensing.
    pub write_protected: bool,
}
impl CardInfo {
    pub fn capacity_bytes(&self) -> u64 {
        self.blocks * 512
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub frequency: u32,
    pub timeout_ms: u32,
    pub init_timeout_ms: u32,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            frequency: 10_000_000,
            timeout_ms: 500,
            init_timeout_ms: 2000,
        }
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error<B, C> {
    Bus(B),
    ChipSelect(C),
    InvalidConfig,
    NotInitialized,
    Faulted,
    Timeout,
    ResponseTimeout(u8),
    Response { command: u8, status: u8 },
    Voltage,
    UnsupportedCard,
    InvalidCsd,
    Crc,
    ReadToken(u8),
    WriteRejected(u8),
    WriteStatus(u8),
    WriteProtected,
    OutOfRange,
}
/// Owns the entire SPI bus and GPIO chip select. Transactions always attempt
/// to flush and deassert CS, even on failure. No hardware access in new().
pub struct Card<B, C: OutputPin, D, M: Mode = Blocking> {
    _mode: core::marker::PhantomData<M>,
    busy: bool,
    streaming: bool,
    bus: B,
    cs: C,
    delay: D,
    config: Config,
    info: Option<CardInfo>,
    faulted: bool,
}
impl<B: Bus, C: OutputPin, D: DelayNs> Card<B, C, D> {
    pub fn new(bus: B, cs: C, delay: D, config: Config) -> Self {
        Self {
            _mode: core::marker::PhantomData,
            busy: false,
            streaming: false,
            bus,
            cs,
            delay,
            config,
            info: None,
            faulted: false,
        }
    }
    pub fn release(self) -> (B, C, D) {
        (self.bus, self.cs, self.delay)
    }
    fn ready(&self) -> Result<CardInfo, Error<B::Error, C::Error>> {
        if self.faulted {
            return Err(Error::Faulted);
        }
        self.info.ok_or(Error::NotInitialized)
    }
    fn deadline(&self, start: u64, timeout: u32) -> Result<(), Error<B::Error, C::Error>> {
        if self.bus.now_ms().wrapping_sub(start) >= u64::from(timeout) {
            Err(Error::Timeout)
        } else {
            Ok(())
        }
    }
    fn byte(&mut self) -> Result<u8, Error<B::Error, C::Error>> {
        let mut byte = [0];
        self.bus.read(&mut byte).map_err(Error::Bus)?;
        Ok(byte[0])
    }
    fn wait_ready(&mut self) -> Result<(), Error<B::Error, C::Error>> {
        let start = self.bus.now_ms();
        loop {
            self.deadline(start, self.config.timeout_ms)?;
            if self.byte()? == 0xff {
                return Ok(());
            }
        }
    }
    fn selected<R>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<R, Error<B::Error, C::Error>>,
    ) -> Result<R, Error<B::Error, C::Error>> {
        if let Err(e) = self.cs.set_low() {
            let _ = self.cs.set_high();
            self.faulted = true;
            return Err(Error::ChipSelect(e));
        }
        let result = f(self);
        let flush = self.bus.flush().map_err(Error::Bus);
        let high = self.cs.set_high().map_err(Error::ChipSelect);
        // Eight trailing clocks with CS high release the card's DO line.
        let clocks = self
            .bus
            .write(&[0xff])
            .and_then(|()| self.bus.flush())
            .map_err(Error::Bus);
        let cleanup = flush.and(high).and(clocks);
        if cleanup.is_err()
            || matches!(
                result,
                Err(Error::Bus(_)
                    | Error::ChipSelect(_)
                    | Error::Timeout
                    | Error::ResponseTimeout(_))
            )
        {
            self.faulted = true;
        }
        result.and_then(|v| cleanup.map(|()| v))
    }
    fn command(&mut self, index: u8, argument: u32) -> Result<u8, Error<B::Error, C::Error>> {
        self.wait_ready()?;
        self.bus
            .write(&packet(index, argument))
            .map_err(Error::Bus)?;
        for _ in 0..10 {
            let r = self.byte()?;
            if r & 0x80 == 0 {
                return Ok(r);
            }
        }
        Err(Error::ResponseTimeout(index))
    }
    fn expect(
        &mut self,
        index: u8,
        arg: u32,
        expected: u8,
    ) -> Result<(), Error<B::Error, C::Error>> {
        let status = self.command(index, arg)?;
        if status == expected {
            Ok(())
        } else {
            Err(Error::Response {
                command: index,
                status,
            })
        }
    }
    fn cmd(&mut self, index: u8, arg: u32) -> Result<u8, Error<B::Error, C::Error>> {
        self.selected(|s| s.command(index, arg))
    }
    fn data(&mut self, out: &mut [u8]) -> Result<(), Error<B::Error, C::Error>> {
        let start = self.bus.now_ms();
        loop {
            self.deadline(start, self.config.timeout_ms)?;
            let token = self.byte()?;
            if token == 0xfe {
                break;
            }
            if token != 0xff {
                return Err(Error::ReadToken(token));
            }
        }
        self.bus.read(out).map_err(Error::Bus)?;
        let mut wire = [0; 2];
        self.bus.read(&mut wire).map_err(Error::Bus)?;
        if u16::from_be_bytes(wire) != crc16(out) {
            return Err(Error::Crc);
        }
        Ok(())
    }
    /// Initializes or explicitly reinitializes a card, including after faults.
    /// Uses <=400 kHz until ready, then the configured rate (max 25 MHz).
    /// Does not modify user sectors. Do not reinitialize during another user's
    /// transaction; this object exclusively owns its bus and chip select.
    pub fn initialize(&mut self) -> Result<CardInfo, Error<B::Error, C::Error>> {
        if self.config.frequency == 0
            || self.config.frequency > 25_000_000
            || self.config.timeout_ms == 0
            || self.config.init_timeout_ms == 0
        {
            return Err(Error::InvalidConfig);
        }
        self.info = None;
        self.faulted = false;
        let result = self.initialize_inner();
        match result {
            Ok(info) => {
                self.info = Some(info);
                Ok(info)
            }
            Err(e) => {
                self.faulted = true;
                let _ = self.cs.set_high();
                Err(e)
            }
        }
    }
    fn initialize_inner(&mut self) -> Result<CardInfo, Error<B::Error, C::Error>> {
        self.cs.set_high().map_err(Error::ChipSelect)?;
        self.bus.set_frequency(400_000).map_err(Error::Bus)?;
        self.delay.delay_ms(1);
        self.bus.write(&[0xff; 10]).map_err(Error::Bus)?;
        self.bus.flush().map_err(Error::Bus)?;
        let r = self.cmd(0, 0)?;
        if r != 1 {
            return Err(Error::Response {
                command: 0,
                status: r,
            });
        }
        let v2 = self.selected(|s| {
            let r = s.command(8, 0x1aa)?;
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
            s.bus.read(&mut r7).map_err(Error::Bus)?;
            if r7 != [0, 0, 1, 0xaa] {
                return Err(Error::Voltage);
            }
            Ok(true)
        })?;
        let start = self.bus.now_ms();
        let mut mmc = false;
        loop {
            self.deadline(start, self.config.init_timeout_ms)?;
            let prefix = self.cmd(55, 0)?;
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
            let status = self.cmd(41, if v2 { 1 << 30 } else { 0 })?;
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
            self.delay.delay_ms(1);
        }
        if mmc {
            loop {
                self.deadline(start, self.config.init_timeout_ms)?;
                let status = self.cmd(1, 0x00ff_8000)?;
                if status == 0 {
                    break;
                }
                if status != 1 {
                    return Err(Error::Response { command: 1, status });
                }
                self.delay.delay_ms(1);
            }
        }
        let ocr = self.selected(|s| {
            s.expect(58, 0, 0)?;
            let mut ocr = [0; 4];
            s.bus.read(&mut ocr).map_err(Error::Bus)?;
            Ok(u32::from_be_bytes(ocr))
        })?;
        if ocr & (1 << 31) == 0 || ocr & 0x0030_0000 == 0 {
            return Err(Error::Voltage);
        }
        let kind = if mmc {
            if ocr & 0x6000_0000 != 0 {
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
            self.selected(|s| s.expect(16, 512, 0))?;
        }
        self.selected(|s| s.expect(59, 1, 0))?;
        let mut csd = [0; 16];
        let mut cid = [0; 16];
        self.selected(|s| {
            s.expect(9, 0, 0)?;
            s.data(&mut csd)
        })?;
        self.selected(|s| {
            s.expect(10, 0, 0)?;
            s.data(&mut cid)
        })?;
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
            write_protected: csd[14] & 0x30 != 0,
            csd,
            cid,
        })
    }
    pub fn read_block(
        &mut self,
        lba: u32,
        out: &mut Block,
    ) -> Result<(), Error<B::Error, C::Error>> {
        let info = self.ready()?;
        let arg = address(info, lba).ok_or(Error::OutOfRange)?;
        self.selected(|s| {
            s.expect(17, arg, 0)?;
            s.data(out)
        })
    }
    /// Overwrites one user sector. Call only with an intentionally chosen LBA.
    /// CRC acceptance, programming busy release and CMD13 status are checked.
    /// An error can leave a partially written sector and faults the session;
    /// reinitialize before retrying. This is not a power-fail-atomic operation.
    pub fn write_block(&mut self, lba: u32, data: &Block) -> Result<(), Error<B::Error, C::Error>> {
        let info = self.ready()?;
        if info.write_protected {
            return Err(Error::WriteProtected);
        }
        let arg = address(info, lba).ok_or(Error::OutOfRange)?;
        let result = self.selected(|s| {
            s.expect(24, arg, 0)?;
            s.bus.write(&[0xff, 0xfe]).map_err(Error::Bus)?;
            s.bus.write(data).map_err(Error::Bus)?;
            s.bus
                .write(&crc16(data).to_be_bytes())
                .map_err(Error::Bus)?;
            let start = s.bus.now_ms();
            let response = loop {
                s.deadline(start, s.config.timeout_ms)?;
                let r = s.byte()?;
                if r != 0xff {
                    break r;
                }
            };
            s.wait_ready()?;
            if response & 0x1f != 5 {
                return Err(Error::WriteRejected(response));
            }
            s.expect(13, 0, 0)?;
            let status = s.byte()?;
            if status != 0 {
                return Err(Error::WriteStatus(status));
            }
            Ok(())
        });
        if result.is_err() {
            self.faulted = true;
        }
        result
    }
    /// Multiple sectors via checked single-block commands. On error earlier
    /// buffers may already be filled; no multi-block stop-command state is kept.
    pub fn read_blocks(
        &mut self,
        start: u32,
        out: &mut [Block],
    ) -> Result<(), Error<B::Error, C::Error>> {
        range(self.ready()?, start, out.len()).ok_or(Error::OutOfRange)?;
        for (i, b) in out.iter_mut().enumerate() {
            self.read_block(start + i as u32, b)?;
        }
        Ok(())
    }
    /// Multiple sectors via single-block writes; earlier sectors can have been
    /// committed when a later write fails. The whole range is validated first.
    pub fn write_blocks(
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
            self.write_block(start + i as u32, b)?;
        }
        Ok(())
    }
}
impl<B, C: OutputPin, D, M: Mode> Card<B, C, D, M> {
    pub fn info(&self) -> Option<&CardInfo> {
        self.info.as_ref()
    }
    pub fn is_faulted(&self) -> bool {
        self.faulted || self.busy || self.streaming
    }
}
#[cfg(feature = "async")]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{maix_dock_async, AsyncBus, AsyncCard, AsyncResult, MaixDockAsyncMmc};
fn packet(index: u8, arg: u32) -> [u8; 6] {
    let a = arg.to_be_bytes();
    let mut p = [0x40 | index, a[0], a[1], a[2], a[3], 0];
    p[5] = (crc7(&p[..5]) << 1) | 1;
    p
}
fn crc7(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in bytes {
        let mut b = byte;
        for _ in 0..8 {
            crc <<= 1;
            if (crc ^ b) & 0x80 != 0 {
                crc ^= 9;
            }
            b <<= 1;
        }
    }
    crc & 0x7f
}
const CRC16_TABLE: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = (n as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 0x8000 != 0 {
                (c << 1) ^ 0x1021
            } else {
                c << 1
            };
            bit += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};
fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in bytes {
        crc = (crc << 8) ^ CRC16_TABLE[usize::from((crc >> 8) as u8 ^ b)];
    }
    crc
}
fn transfer_speed(code: u8) -> Option<u32> {
    if code & 0x80 != 0 {
        return None;
    }
    let unit = *[100_000u32, 1_000_000, 10_000_000, 100_000_000].get(usize::from(code & 7))?;
    let value = [
        0, 10, 12, 13, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 70, 80,
    ][usize::from((code >> 3) & 15)];
    if value == 0 {
        None
    } else {
        Some(unit / 10 * value)
    }
}
fn capacity(c: &[u8; 16], kind: Kind) -> Option<u64> {
    let structure = c[0] >> 6;
    if kind == Kind::SdHc {
        if structure != 1 {
            return None;
        }
        let size = (u64::from(c[7] & 63) << 16) | (u64::from(c[8]) << 8) | u64::from(c[9]);
        return Some((size + 1) * 1024);
    }
    if kind == Kind::Mmc {
        if structure > 1 || (c[0] >> 2) & 15 > 3 {
            return None;
        }
    } else if structure != 0 {
        return None;
    }
    let read = c[5] & 15;
    if !(9..=11).contains(&read) {
        return None;
    }
    let size = (u64::from(c[6] & 3) << 10) | (u64::from(c[7]) << 2) | u64::from(c[8] >> 6);
    let mult = ((c[9] & 3) << 1) | (c[10] >> 7);
    let blocks = ((size + 1) << (mult + 2 + read)) / 512;
    if blocks == 0 || blocks > 0x80_0000 {
        None
    } else {
        Some(blocks)
    }
}
fn address(info: CardInfo, lba: u32) -> Option<u32> {
    if u64::from(lba) >= info.blocks {
        return None;
    }
    if info.kind == Kind::SdHc {
        Some(lba)
    } else {
        lba.checked_mul(512)
    }
}
fn range(info: CardInfo, start: u32, count: usize) -> Option<()> {
    let end = u64::from(start).checked_add(u64::try_from(count).ok()?)?;
    if end > info.blocks || end > (1u64 << 32) {
        return None;
    }
    if count != 0 {
        address(info, start)?;
        address(info, u32::try_from(end - 1).ok()?)?;
    }
    Some(())
}
pub type MaixDockMmc<'a, 'c> = Card<Spi<'a, 'c, pac::SPI1>, Pin<'a, 'c, Output>, Delay<'c>>;
#[derive(Debug)]
pub enum BoardError {
    Pins(PinError),
    Spi(spi::Error),
}
/// Dock slot: IO29=GPIOHS9 CS, IO26=MISO, IO27=SCK, IO28=MOSI, SPI1.
/// Does not initialize or write a card; call initialize() to discover it.
pub fn maix_dock<'a, 'c>(
    regs: pac::SPI1,
    io: &'a Io<'c>,
    clocks: &'c Clocks,
    config: Config,
) -> Result<MaixDockMmc<'a, 'c>, BoardError> {
    let cs = io
        .gpio::<9, 29>(Pull::Up)
        .map_err(BoardError::Pins)?
        .into_output(PinState::High);
    let mut bus = Spi::new(
        regs,
        io,
        clocks,
        Pins {
            sck: 27,
            mosi: 28,
            miso: 26,
        },
        SpiConfig {
            frequency: 400_000,
            mode: MODE_0,
        },
    )
    .map_err(BoardError::Spi)?;
    bus.set_timeout_us(config.timeout_ms.saturating_mul(1000).max(1))
        .map_err(BoardError::Spi)?;
    Ok(Card::new(bus, cs, Delay::new(clocks), config))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::convert::Infallible;
    use std::{cell::RefCell, collections::VecDeque, rc::Rc, vec::Vec};
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum IoError {
        Fail,
    }
    impl embedded_hal::spi::Error for IoError {
        fn kind(&self) -> embedded_hal::spi::ErrorKind {
            embedded_hal::spi::ErrorKind::Other
        }
    }
    struct Wire {
        high: bool,
        ticks: u64,
        clocks_high: usize,
        command: Vec<u8>,
        reply: VecDeque<u8>,
        commands: Vec<(u8, u32)>,
        kind: Kind,
        tries: usize,
        frequencies: Vec<u32>,
        crc_on: bool,
        write: Option<Vec<u8>>,
        saved: Option<(u32, Block)>,
        write_lba: u32,
        corrupt: bool,
        reject: bool,
        status: u8,
        protect: bool,
        fail: bool,
        stall_data: bool,
        stall_busy: bool,
        busy_after_write: bool,
        remaining_read: usize,
        stream: Option<u32>,
        stop_status: u8,
        corrupt_lba: Option<u32>,
    }
    impl Wire {
        fn new(kind: Kind) -> Self {
            Self {
                high: true,
                ticks: 0,
                clocks_high: 0,
                command: Vec::new(),
                reply: VecDeque::new(),
                commands: Vec::new(),
                kind,
                tries: 0,
                frequencies: Vec::new(),
                crc_on: false,
                write: None,
                saved: None,
                write_lba: 0,
                corrupt: false,
                reject: false,
                status: 0,
                protect: false,
                fail: false,
                stall_data: false,
                stall_busy: false,
                busy_after_write: false,
                remaining_read: 0,
                stream: None,
                stop_status: 0,
                corrupt_lba: None,
            }
        }
        fn data(&mut self, bytes: &[u8]) {
            if self.stall_data {
                return;
            }
            self.reply.push_back(0xfe);
            self.reply.extend(bytes);
            let c = crc16(bytes) ^ u16::from(self.corrupt);
            self.reply.extend(c.to_be_bytes());
        }
        fn block(&mut self, lba: u32) {
            let mut b = [0; 512];
            for (i, v) in b.iter_mut().enumerate() {
                *v = (i as u8).wrapping_add(lba as u8);
            }
            if let Some((saved, data)) = &self.saved {
                if *saved == lba {
                    b = *data;
                }
            }
            self.data(&b);
            if self.corrupt_lba == Some(lba) {
                *self.reply.back_mut().unwrap() ^= 1;
            }
        }
        fn process(&mut self, index: u8, arg: u32) {
            self.commands.push((index, arg));
            match index {
                0 => {
                    self.stream = None;
                    assert!(self.clocks_high >= 80);
                    self.reply.push_back(1);
                    self.tries = 0;
                    self.crc_on = false;
                }
                8 => {
                    if matches!(self.kind, Kind::SdHc | Kind::SdV2) {
                        self.reply.extend([1, 0, 0, 1, 0xaa]);
                    } else {
                        self.reply.push_back(5);
                    }
                }
                55 => self
                    .reply
                    .push_back(if self.kind == Kind::Mmc { 5 } else { 1 }),
                41 | 1 => {
                    assert_eq!(index == 1, self.kind == Kind::Mmc);
                    self.tries += 1;
                    self.reply.push_back(u8::from(self.tries < 2));
                }
                58 => {
                    let ocr = 0x80ff_8000u32 | if self.kind == Kind::SdHc { 1 << 30 } else { 0 };
                    self.reply.push_back(0);
                    self.reply.extend(ocr.to_be_bytes());
                }
                16 => {
                    assert_eq!(arg, 512);
                    assert_ne!(self.kind, Kind::SdHc);
                    self.reply.push_back(0);
                }
                59 => {
                    assert_eq!(arg, 1);
                    self.crc_on = true;
                    self.reply.push_back(0);
                }
                9 => {
                    let mut c = [0u8; 16];
                    c[3] = if self.kind == Kind::Mmc { 0x2a } else { 0x32 };
                    if self.kind == Kind::SdHc {
                        c[0] = 0x40;
                    } else {
                        c[5] = 9;
                        c[7] = 63;
                        c[8] = 0xc0;
                        if self.kind == Kind::Mmc {
                            c[0] = 0x0c;
                        }
                    }
                    if self.protect {
                        c[14] |= 0x20;
                    }
                    c[15] = (crc7(&c[..15]) << 1) | 1;
                    self.reply.push_back(0);
                    self.data(&c);
                }
                10 => {
                    let mut c = [0u8; 16];
                    c[0] = 0x12;
                    c[15] = (crc7(&c[..15]) << 1) | 1;
                    self.reply.push_back(0);
                    self.data(&c);
                }
                17 | 18 => {
                    assert!(self.crc_on);
                    let lba = if self.kind == Kind::SdHc {
                        arg
                    } else {
                        assert_eq!(arg % 512, 0);
                        arg / 512
                    };
                    self.reply.push_back(0);
                    if index == 18 {
                        self.stream = Some(lba);
                    } else {
                        self.block(lba);
                    }
                }
                12 => {
                    self.reply.clear();
                    if self.stop_status == 0 {
                        self.stream = None;
                    }
                    // A valid-looking stuff byte catches missing CMD12 skips.
                    self.reply.extend([1, self.stop_status, 0, 255]);
                }
                24 => {
                    self.write_lba = if self.kind == Kind::SdHc {
                        arg
                    } else {
                        assert_eq!(arg % 512, 0);
                        arg / 512
                    };
                    self.reply.push_back(0);
                    self.write = Some(Vec::new());
                }
                13 => {
                    self.reply.extend([0, self.status]);
                }
                _ => panic!("unexpected command {}", index),
            }
        }
        fn clock(&mut self, b: u8) -> u8 {
            self.ticks += 1;
            if self.high {
                self.clocks_high += 8;
                return 0xff;
            }
            // A deselected/reselected card may still shift a partial data
            // frame. Payload 0xff bytes are not proof of command readiness.
            if self.remaining_read != 0 {
                self.remaining_read -= 1;
                return if self.remaining_read % 13 == 0 {
                    255
                } else {
                    0
                };
            }
            if self.reply.is_empty() && self.command.is_empty() {
                if let Some(lba) = self.stream {
                    self.block(lba);
                    self.stream = Some(lba.wrapping_add(1));
                }
            }
            let out = self
                .reply
                .pop_front()
                .unwrap_or(if self.stall_busy { 0 } else { 0xff });
            if let Some(data) = &mut self.write {
                if data.is_empty() && b != 0xfe {
                    return out;
                }
                data.push(b);
                if data.len() == 515 {
                    assert_eq!(
                        u16::from_be_bytes([data[513], data[514]]),
                        crc16(&data[1..513])
                    );
                    let mut block = [0; 512];
                    block.copy_from_slice(&data[1..513]);
                    if !self.reject {
                        self.saved = Some((self.write_lba, block));
                    }
                    self.write = None;
                    self.reply
                        .extend([if self.reject { 0x0b } else { 5 }, 0, 0]);
                    if self.busy_after_write {
                        self.stall_busy = true;
                    } else {
                        self.reply.push_back(0xff);
                    }
                }
                return out;
            }
            if self.command.is_empty() && b & 0xc0 != 0x40 {
                return out;
            }
            self.command.push(b);
            if self.command.len() == 6 {
                let p: [u8; 6] = self.command.as_slice().try_into().unwrap();
                self.command.clear();
                assert_eq!(p[5], (crc7(&p[..5]) << 1) | 1);
                self.process(p[0] & 63, u32::from_be_bytes([p[1], p[2], p[3], p[4]]));
            }
            out
        }
    }
    struct MockBus(Rc<RefCell<Wire>>);
    impl embedded_hal::spi::ErrorType for MockBus {
        type Error = IoError;
    }
    impl SpiBus for MockBus {
        fn read(&mut self, words: &mut [u8]) -> Result<(), IoError> {
            let mut w = self.0.borrow_mut();
            if w.fail {
                return Err(IoError::Fail);
            }
            for b in words {
                *b = w.clock(0xff);
            }
            Ok(())
        }
        fn write(&mut self, words: &[u8]) -> Result<(), IoError> {
            let mut w = self.0.borrow_mut();
            if w.fail {
                return Err(IoError::Fail);
            }
            for &b in words {
                w.clock(b);
            }
            Ok(())
        }
        fn transfer(&mut self, r: &mut [u8], t: &[u8]) -> Result<(), IoError> {
            for i in 0..r.len().max(t.len()) {
                let v = self.0.borrow_mut().clock(t.get(i).copied().unwrap_or(0xff));
                if let Some(b) = r.get_mut(i) {
                    *b = v;
                }
            }
            Ok(())
        }
        fn transfer_in_place(&mut self, w: &mut [u8]) -> Result<(), IoError> {
            for b in w {
                *b = self.0.borrow_mut().clock(*b);
            }
            Ok(())
        }
        fn flush(&mut self) -> Result<(), IoError> {
            if self.0.borrow().fail {
                Err(IoError::Fail)
            } else {
                Ok(())
            }
        }
    }
    impl Bus for MockBus {
        fn set_frequency(&mut self, hz: u32) -> Result<(), IoError> {
            self.0.borrow_mut().frequencies.push(hz);
            Ok(())
        }
        fn now_ms(&self) -> u64 {
            self.0.borrow().ticks / 10
        }
    }
    struct Cs(Rc<RefCell<Wire>>);
    impl embedded_hal::digital::ErrorType for Cs {
        type Error = Infallible;
    }
    impl OutputPin for Cs {
        fn set_low(&mut self) -> Result<(), Infallible> {
            self.0.borrow_mut().high = false;
            Ok(())
        }
        fn set_high(&mut self) -> Result<(), Infallible> {
            let mut w = self.0.borrow_mut();
            w.high = true;
            w.reply.clear();
            w.command.clear();
            w.write = None;
            Ok(())
        }
    }
    struct Delay;
    impl DelayNs for Delay {
        fn delay_ns(&mut self, _: u32) {}
    }
    type TestCard = Card<MockBus, Cs, Delay>;
    fn card(kind: Kind) -> (TestCard, Rc<RefCell<Wire>>) {
        let w = Rc::new(RefCell::new(Wire::new(kind)));
        (
            Card::new(MockBus(w.clone()), Cs(w.clone()), Delay, Config::default()),
            w,
        )
    }
    #[cfg(feature = "async")]
    mod async_tests {
        include!("mmc/async_tests.rs");
    }
    #[test]
    fn published_crc_vectors_and_capacity_boundaries() {
        assert_eq!(packet(0, 0), [0x40, 0, 0, 0, 0, 0x95]);
        assert_eq!(packet(8, 0x1aa), [0x48, 0, 0, 1, 0xaa, 0x87]);
        assert_eq!(crc16(b"123456789"), 0x31c3);
        assert_eq!(transfer_speed(0x32), Some(25_000_000));
        assert_eq!(transfer_speed(0x2a), Some(20_000_000));
        assert_eq!(transfer_speed(0x11), Some(1_200_000));
        assert_eq!(transfer_speed(0), None);
        assert_eq!(transfer_speed(0x37), None);
        let mut c = [0; 16];
        c[0] = 0x40;
        c[7] = 63;
        c[8] = 255;
        c[9] = 255;
        assert_eq!(capacity(&c, Kind::SdHc), Some(1u64 << 32));
        assert_eq!(capacity(&c, Kind::SdV1), None);
        let info = CardInfo {
            kind: Kind::SdHc,
            blocks: 1u64 << 32,
            ocr: 0,
            csd: c,
            cid: [0; 16],
            write_protected: false,
        };
        assert_eq!(address(info, u32::MAX), Some(u32::MAX));
        assert!(range(info, u32::MAX, 2).is_none());
    }
    #[test]
    fn crc_table_matches_bitwise_reference() {
        for seed in 0..256u16 {
            let mut bytes = [0; 512];
            for (i, b) in bytes.iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(73).wrapping_add(seed as u8);
            }
            let mut expected = 0u16;
            for &b in &bytes {
                expected ^= u16::from(b) << 8;
                for _ in 0..8 {
                    expected = if expected & 0x8000 != 0 {
                        (expected << 1) ^ 0x1021
                    } else {
                        expected << 1
                    };
                }
            }
            assert_eq!(crc16(&bytes), expected);
        }
    }
    #[test]
    fn init_all_card_families_and_address_modes() {
        for kind in [Kind::SdHc, Kind::SdV2, Kind::SdV1, Kind::Mmc] {
            let (mut card, w) = card(kind);
            let info = card.initialize().unwrap();
            assert_eq!(info.kind, kind);
            assert_eq!(info.blocks, 1024);
            assert_eq!(w.borrow().frequencies, [400_000, 10_000_000]);
            let mut block = [0; 512];
            card.read_block(2, &mut block).unwrap();
            assert_eq!(block[0], 2);
            assert_eq!(block[511], 1);
            assert!(w
                .borrow()
                .commands
                .contains(&(17, if kind == Kind::SdHc { 2 } else { 1024 })));
            assert!(w.borrow().high);
        }
    }
    #[test]
    fn sector_writes_validate_crc_busy_status_and_read_back() {
        for kind in [Kind::SdHc, Kind::SdV1, Kind::Mmc] {
            let (mut card, w) = card(kind);
            card.initialize().unwrap();
            let mut data = [0; 512];
            for (i, b) in data.iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(73).wrapping_add(19);
            }
            card.write_block(7, &data).unwrap();
            let mut result = [0; 512];
            card.read_block(7, &mut result).unwrap();
            assert_eq!(result, data);
            assert!(w.borrow().commands.contains(&(13, 0)));
            assert!(w.borrow().high);
        }
    }
    #[test]
    fn crc_failure_is_retryable_and_bus_failure_faults_with_cs_released() {
        let (mut card, w) = card(Kind::SdHc);
        card.initialize().unwrap();
        w.borrow_mut().corrupt = true;
        assert_eq!(card.read_block(0, &mut [0; 512]), Err(Error::Crc));
        assert!(!card.is_faulted());
        assert!(w.borrow().high);
        w.borrow_mut().corrupt = false;
        card.read_block(0, &mut [0; 512]).unwrap();
        w.borrow_mut().fail = true;
        assert_eq!(
            card.read_block(0, &mut [0; 512]),
            Err(Error::Bus(IoError::Fail))
        );
        assert!(card.is_faulted());
        assert!(w.borrow().high);
        assert_eq!(card.read_block(0, &mut [0; 512]), Err(Error::Faulted));
    }
    #[test]
    fn writes_reject_crc_programming_errors_and_protection() {
        for programming in [false, true] {
            let (mut card, w) = card(Kind::SdHc);
            card.initialize().unwrap();
            if programming {
                w.borrow_mut().status = 4;
            } else {
                w.borrow_mut().reject = true;
            }
            let result = card.write_block(3, &[0; 512]);
            if programming {
                assert_eq!(result, Err(Error::WriteStatus(4)));
            } else {
                assert_eq!(result, Err(Error::WriteRejected(0x0b)));
            }
            assert!(card.is_faulted());
            assert!(w.borrow().high);
        }
        let (mut card, w) = card(Kind::SdHc);
        w.borrow_mut().protect = true;
        card.initialize().unwrap();
        let n = w.borrow().commands.len();
        assert_eq!(card.write_block(0, &[0; 512]), Err(Error::WriteProtected));
        assert_eq!(w.borrow().commands.len(), n);
    }
    #[test]
    fn programming_busy_timeout_faults_the_session() {
        let (mut card, w) = card(Kind::SdHc);
        card.initialize().unwrap();
        w.borrow_mut().busy_after_write = true;
        assert_eq!(card.write_block(2, &[0x5a; 512]), Err(Error::Timeout));
        assert!(card.is_faulted());
        assert!(w.borrow().high);
        assert_eq!(card.read_block(0, &mut [0; 512]), Err(Error::Faulted));
        w.borrow_mut().busy_after_write = false;
        w.borrow_mut().stall_busy = false;
        card.initialize().unwrap();
        assert!(!card.is_faulted());
    }
    #[test]
    fn range_checks_precede_io_and_timeouts_allow_explicit_reinitialize() {
        let (mut card, w) = card(Kind::SdHc);
        card.initialize().unwrap();
        let n = w.borrow().commands.len();
        assert_eq!(
            card.read_blocks(1023, &mut [[0; 512]; 2]),
            Err(Error::OutOfRange)
        );
        assert_eq!(
            card.write_blocks(1023, &[[0; 512]; 2]),
            Err(Error::OutOfRange)
        );
        assert_eq!(w.borrow().commands.len(), n);
        w.borrow_mut().stall_data = true;
        assert_eq!(card.read_block(0, &mut [0; 512]), Err(Error::Timeout));
        assert!(card.is_faulted());
        assert!(w.borrow().high);
        w.borrow_mut().stall_data = false;
        card.initialize().unwrap();
        assert!(!card.is_faulted());
        card.read_block(0, &mut [0; 512]).unwrap();
    }
}
