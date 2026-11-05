//! Allocation-free ESP8285 AT Wi-Fi, with a Maix Dock M1W UART2 adapter.
//!
//! Targets stock ESP8266/8285 AT 1.6/1.7 (`*_CUR`). Passive TCP receive
//! is used when supported; older firmware uses a bounded active receive queue.
//! One TCP client, no offloaded TLS/UDP/server. The `async` feature adds
//! cooperative AT sockets and an interrupt-buffered UART2 board adapter.
//! Timeout, UART error and malformed framing poison the session: reset the
//! module before retrying, rather than interpreting delayed bytes as a new reply.
use crate::{
    clock::Clocks,
    delay::Delay,
    gpio::{Output, Pin},
    io::{Io, PinError, Pull},
    pac,
    uart::{self, Uart},
};
use core::{
    fmt::{self, Write as _},
    ops::{Deref, DerefMut},
};
use embedded_hal::{
    delay::DelayNs,
    digital::{OutputPin, PinState},
};
use embedded_hal_nb::serial::{Read, Write};

/// Nonblocking byte transport and an advancing monotonic millisecond clock.
/// Implementations must preserve byte order and report receive overrun errors.
pub trait Transport {
    type Error;
    fn read(&mut self) -> nb::Result<u8, Self::Error>;
    fn write(&mut self, byte: u8) -> nb::Result<(), Self::Error>;
    fn now_ms(&self) -> u64;
}
impl<P: uart::Instance> Transport for Uart<'_, '_, P> {
    type Error = uart::Error;
    fn read(&mut self) -> nb::Result<u8, Self::Error> {
        Read::read(self)
    }
    fn write(&mut self, b: u8) -> nb::Result<(), Self::Error> {
        Write::write(self, b)
    }
    fn now_ms(&self) -> u64 {
        self.milliseconds()
    }
}
#[derive(Debug, PartialEq, Eq)]
pub enum Error<E> {
    Transport(E),
    Timeout,
    At,
    Busy,
    Malformed,
    Overflow,
    InvalidInput,
    NotInitialized,
    SocketOpen,
    NoSocket,
    WouldBlock,
    Faulted,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessPoint {
    ssid: [u8; 32],
    len: u8,
    pub rssi: i16,
    pub channel: u8,
    pub authentication: u8,
}
impl AccessPoint {
    pub fn ssid(&self) -> &[u8] {
        &self.ssid[..usize::from(self.len)]
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StationInfo {
    pub ip: [u8; 4],
    pub gateway: [u8; 4],
    pub netmask: [u8; 4],
}

/// Owns a fresh, exclusively used AT stream. All calls are bounded polling
/// operations. Does not retain SSIDs/passwords or persist settings to ESP flash.
pub struct EspAt<T: Transport> {
    io: T,
    initialized: bool,
    faulted: bool,
    socket: bool,
    open: bool,
    passive: bool,
    pending: Option<u8>,
    received: [u8; 4096],
    rx_head: usize,
    rx_len: usize,
}
impl<T: Transport> EspAt<T> {
    pub fn new(io: T) -> Self {
        Self {
            io,
            initialized: false,
            faulted: false,
            socket: false,
            open: false,
            passive: false,
            pending: None,
            received: [0; 4096],
            rx_head: 0,
            rx_len: 0,
        }
    }
    /// Returning the transport does not imply an AT session can be resumed.
    pub fn release(self) -> T {
        self.io
    }
    /// True when the module accepted passive TCP receive mode. Older AT 1.6
    /// uses a 4096-byte active receive queue; poll frequently in that mode.
    pub fn uses_passive_receive(&self) -> bool {
        self.passive
    }
    pub fn is_faulted(&self) -> bool {
        self.faulted
    }
    fn ready(&self) -> Result<(), Error<T::Error>> {
        if self.faulted {
            Err(Error::Faulted)
        } else if !self.initialized {
            Err(Error::NotInitialized)
        } else {
            Ok(())
        }
    }
    fn finish<R>(&mut self, result: Result<R, Error<T::Error>>) -> Result<R, Error<T::Error>> {
        if matches!(
            result,
            Err(Error::Transport(_)
                | Error::Timeout
                | Error::Malformed
                | Error::Overflow
                | Error::Busy)
        ) {
            self.faulted = true;
            self.initialized = false;
        }
        result
    }
    fn deadline(&self, start: u64, timeout: u32) -> Result<(), Error<T::Error>> {
        if self.io.now_ms().wrapping_sub(start) >= u64::from(timeout) {
            Err(Error::Timeout)
        } else {
            Ok(())
        }
    }
    fn byte(&mut self, start: u64, timeout: u32) -> Result<u8, Error<T::Error>> {
        if let Some(b) = self.pending.take() {
            return Ok(b);
        }
        loop {
            self.deadline(start, timeout)?;
            match self.io.read() {
                Ok(b) => return Ok(b),
                Err(nb::Error::WouldBlock) => {}
                Err(nb::Error::Other(e)) => return Err(Error::Transport(e)),
            }
        }
    }
    fn put(&mut self, data: &[u8], start: u64, timeout: u32) -> Result<(), Error<T::Error>> {
        for &b in data {
            loop {
                self.deadline(start, timeout)?;
                match self.io.write(b) {
                    Ok(()) => break,
                    Err(nb::Error::WouldBlock) => {}
                    Err(nb::Error::Other(e)) => return Err(Error::Transport(e)),
                }
            }
        }
        Ok(())
    }
    fn line(
        &mut self,
        buf: &mut [u8; 256],
        start: u64,
        timeout: u32,
    ) -> Result<usize, Error<T::Error>> {
        let mut n = 0;
        loop {
            match self.byte(start, timeout)? {
                b'\n' => {
                    if n != 0 {
                        return Ok(n);
                    }
                }
                b'\r' => {}
                b => {
                    if n == buf.len() {
                        return Err(Error::Overflow);
                    }
                    buf[n] = b;
                    n += 1;
                    if b == b':' && trim(&buf[..n]).starts_with(b"+IPD,") {
                        self.active_frame(trim(&buf[..n]), start, timeout)?;
                        return Ok(0);
                    }
                }
            }
        }
    }
    fn active_frame(
        &mut self,
        header: &[u8],
        start: u64,
        timeout: u32,
    ) -> Result<(), Error<T::Error>> {
        if self.passive {
            return Err(Error::Malformed);
        }
        let n = number(&header[5..header.len() - 1]).ok_or(Error::Malformed)?;
        if n > self.received.len() - self.rx_len {
            return Err(Error::Overflow);
        }
        for _ in 0..n {
            let b = self.byte(start, timeout)?;
            self.received[(self.rx_head + self.rx_len) % self.received.len()] = b;
            self.rx_len += 1;
        }
        Ok(())
    }
    fn active_receive(&mut self, out: &mut [u8]) -> Result<usize, Error<T::Error>> {
        while self.rx_len == 0 {
            // Consume one queued unsolicited line/frame if a byte is available.
            // Once a header starts, finish it under the normal bounded timeout.
            match self.io.read() {
                Ok(b) => self.pending = Some(b),
                Err(nb::Error::WouldBlock) => {
                    return if self.open {
                        Err(Error::WouldBlock)
                    } else {
                        Ok(0)
                    }
                }
                Err(nb::Error::Other(e)) => return Err(Error::Transport(e)),
            }
            let start = self.io.now_ms();
            let mut line = [0; 256];
            let n = self.line(&mut line, start, 3000)?;
            self.event(trim(&line[..n]))?;
        }
        let n = out.len().min(self.rx_len);
        for b in &mut out[..n] {
            *b = self.received[self.rx_head];
            self.rx_head = (self.rx_head + 1) % self.received.len();
            self.rx_len -= 1;
        }
        Ok(n)
    }
    fn event(&mut self, line: &[u8]) -> Result<(), Error<T::Error>> {
        if line == b"WIFI DISCONNECT" {
            self.open = false;
        }
        if line == b"CONNECT" {
            self.open = true;
        }
        if line == b"CLOSED" {
            self.open = false;
        }
        if line == b"ready" {
            return Err(Error::Malformed);
        }
        // Active-mode data is not a line protocol. Refuse rather than dropping
        // payload or mistaking a payload's OK/ERROR bytes for a command reply.
        if line.starts_with(b"+IPD,") && line.contains(&b':') {
            return Err(Error::Malformed);
        }
        Ok(())
    }
    fn response(
        &mut self,
        start: u64,
        timeout: u32,
        end: &[u8],
        mut f: impl FnMut(&[u8]) -> Result<(), Error<T::Error>>,
    ) -> Result<(), Error<T::Error>> {
        let mut buf = [0; 256];
        loop {
            let n = self.line(&mut buf, start, timeout)?;
            let line = trim(&buf[..n]);
            self.event(line)?;
            if line == end {
                return Ok(());
            }
            if line == b"ERROR" || line == b"FAIL" || line == b"SEND FAIL" {
                return Err(Error::At);
            }
            if line.starts_with(b"busy ") {
                return Err(Error::Busy);
            }
            f(line)?;
        }
    }
    fn command(
        &mut self,
        cmd: &[u8],
        timeout: u32,
        f: impl FnMut(&[u8]) -> Result<(), Error<T::Error>>,
    ) -> Result<(), Error<T::Error>> {
        if self.faulted {
            return Err(Error::Faulted);
        }
        let start = self.io.now_ms();
        let result = (|| {
            self.put(cmd, start, timeout)?;
            self.put(b"\r\n", start, timeout)?;
            self.response(start, timeout, b"OK", f)
        })();
        self.finish(result)
    }
    /// Initialize station mode, echo off and a single TCP client. Negotiate
    /// passive RX, falling back to bounded active RX on AT firmware 1.6.
    pub fn initialize(&mut self) -> Result<(), Error<T::Error>> {
        if self.initialized {
            return Err(Error::InvalidInput);
        }
        for cmd in [
            b"AT".as_slice(),
            b"ATE0",
            b"AT+CWMODE_CUR=1",
            b"AT+CWQAP",
            b"AT+CIPMUX=0",
            b"AT+CIPMODE=0",
            b"AT+CIPDINFO=0",
        ] {
            self.command(cmd, 2000, |_| Ok(()))?;
        }
        match self.command(b"AT+CIPRECVMODE=1", 2000, |_| Ok(())) {
            Ok(()) => self.passive = true,
            Err(Error::At) => self.passive = false,
            Err(e) => return Err(e),
        }
        self.initialized = true;
        Ok(())
    }
    /// Firmware information is delivered as bounded lines; callback must return
    /// promptly to avoid overflowing an unflow-controlled hardware UART.
    pub fn firmware(&mut self, mut f: impl FnMut(&[u8])) -> Result<(), Error<T::Error>> {
        self.command(b"AT+GMR", 2000, |line| {
            f(line);
            Ok(())
        })
    }
    pub fn scan(&mut self, mut f: impl FnMut(AccessPoint)) -> Result<usize, Error<T::Error>> {
        self.ready()?;
        self.command(b"AT+CWLAPOPT=1,31", 2000, |_| Ok(()))?;
        let mut count = 0;
        self.command(b"AT+CWLAP", 20_000, |line| {
            if line.starts_with(b"+CWLAP:") {
                f(parse_ap(line).ok_or(Error::Malformed)?);
                count += 1;
            }
            Ok(())
        })?;
        Ok(count)
    }
    /// Credentials are escaped in a stack buffer and sent with CWJAP_CUR,
    /// never *_DEF. They are not logged or retained in the driver.
    pub fn join(&mut self, ssid: &str, password: &str) -> Result<(), Error<T::Error>> {
        self.ready()?;
        if self.socket || ssid.is_empty() || ssid.len() > 32 || password.len() > 64 {
            return Err(Error::InvalidInput);
        }
        let mut cmd = Command::new(b"AT+CWJAP_CUR=");
        cmd.quote(ssid.as_bytes())
            .map_err(|_| Error::InvalidInput)?;
        cmd.add(b",").map_err(|_| Error::InvalidInput)?;
        cmd.quote(password.as_bytes())
            .map_err(|_| Error::InvalidInput)?;
        self.command(cmd.bytes(), 60_000, |_| Ok(()))
    }
    pub fn disconnect(&mut self) -> Result<(), Error<T::Error>> {
        self.ready()?;
        if self.socket {
            return Err(Error::SocketOpen);
        }
        self.command(b"AT+CWQAP", 3000, |_| Ok(()))
    }
    pub fn station_info(&mut self) -> Result<StationInfo, Error<T::Error>> {
        self.ready()?;
        let mut info = StationInfo::default();
        let mut fields = 0;
        self.command(b"AT+CIPSTA_CUR?", 2000, |line| {
            for (prefix, dest, bit) in [
                (b"+CIPSTA_CUR:ip:".as_slice(), &mut info.ip, 1),
                (b"+CIPSTA_CUR:gateway:", &mut info.gateway, 2),
                (b"+CIPSTA_CUR:netmask:", &mut info.netmask, 4),
            ] {
                if let Some(v) = line.strip_prefix(prefix) {
                    *dest = ipv4(v).ok_or(Error::Malformed)?;
                    fields |= bit;
                }
            }
            Ok(())
        })?;
        if fields != 7 {
            return self.finish(Err(Error::Malformed));
        }
        Ok(info)
    }
    pub fn resolve(&mut self, host: &str) -> Result<[u8; 4], Error<T::Error>> {
        self.ready()?;
        validate_host(host).map_err(|_| Error::InvalidInput)?;
        let mut cmd = Command::new(b"AT+CIPDOMAIN=");
        cmd.quote(host.as_bytes())
            .map_err(|_| Error::InvalidInput)?;
        let mut address = None;
        self.command(cmd.bytes(), 10_000, |line| {
            if let Some(v) = line.strip_prefix(b"+CIPDOMAIN:") {
                address = Some(ipv4(v).ok_or(Error::Malformed)?);
            }
            Ok(())
        })?;
        match address {
            Some(a) => Ok(a),
            None => self.finish(Err(Error::Malformed)),
        }
    }
    pub fn tcp_connect(&mut self, host: &str, port: u16) -> Result<(), Error<T::Error>> {
        self.ready()?;
        if self.socket {
            return Err(Error::SocketOpen);
        }
        if port == 0 {
            return Err(Error::InvalidInput);
        }
        validate_host(host).map_err(|_| Error::InvalidInput)?;
        let mut cmd = Command::new(b"AT+CIPSTART=\"TCP\",");
        cmd.quote(host.as_bytes())
            .map_err(|_| Error::InvalidInput)?;
        write!(cmd, ",{port}").map_err(|_| Error::InvalidInput)?;
        self.open = false;
        let mut connected = false;
        self.command(cmd.bytes(), 20_000, |line| {
            if line == b"CONNECT" {
                connected = true;
            }
            Ok(())
        })?;
        if !connected {
            return self.finish(Err(Error::Malformed));
        }
        self.socket = true;
        Ok(())
    }
    /// Send one chunk, at most 2048 bytes. Returns bytes accepted by ESP AT,
    /// not a peer acknowledgement. Loop over a longer application buffer.
    pub fn tcp_send(&mut self, data: &[u8]) -> Result<usize, Error<T::Error>> {
        self.ready()?;
        if !self.socket || !self.open {
            return Err(Error::NoSocket);
        }
        let n = data.len().min(2048);
        if n == 0 {
            return Ok(0);
        }
        let mut cmd = Command::new(b"AT+CIPSEND=");
        write!(cmd, "{n}").map_err(|_| Error::InvalidInput)?;
        let start = self.io.now_ms();
        let result = (|| {
            self.put(cmd.bytes(), start, 10_000)?;
            self.put(b"\r\n", start, 10_000)?;
            let mut line = [0; 256];
            let mut len = 0;
            loop {
                let b = self.byte(start, 10_000)?;
                if b == b'>' && len == 0 {
                    break;
                }
                if b == b'\r' {
                    continue;
                }
                if b == b'\n' {
                    let v = trim(&line[..len]);
                    self.event(v)?;
                    if v == b"ERROR" || v == b"FAIL" {
                        return Err(Error::At);
                    }
                    if v.starts_with(b"busy ") {
                        return Err(Error::Busy);
                    }
                    len = 0;
                } else {
                    if len == line.len() {
                        return Err(Error::Overflow);
                    }
                    line[len] = b;
                    len += 1;
                    if b == b':' && trim(&line[..len]).starts_with(b"+IPD,") {
                        self.active_frame(trim(&line[..len]), start, 10_000)?;
                        len = 0;
                    }
                }
            }
            self.put(&data[..n], start, 10_000)?;
            self.response(start, 10_000, b"SEND OK", |_| Ok(()))?;
            Ok(n)
        })();
        self.finish(result)
    }
    /// Nonblocking at the TCP level: WouldBlock if open with no buffered data;
    /// zero means EOF once CLOSED has been observed and the buffer is drained.
    /// The AT command exchanges still poll synchronously with bounded timeouts.
    pub fn tcp_receive(&mut self, out: &mut [u8]) -> Result<usize, Error<T::Error>> {
        self.ready()?;
        if !self.socket {
            return Err(Error::NoSocket);
        }
        if out.is_empty() {
            return Ok(0);
        }
        if !self.passive {
            let result = self.active_receive(out);
            return self.finish(result);
        }
        let mut available = None;
        self.command(b"AT+CIPRECVLEN?", 2000, |line| {
            if let Some(v) = line.strip_prefix(b"+CIPRECVLEN:") {
                available = Some(
                    number(v.split(|&b| b == b',').next().unwrap_or_default())
                        .ok_or(Error::Malformed)?,
                );
            }
            Ok(())
        })?;
        let Some(available) = available else {
            return self.finish(Err(Error::Malformed));
        };
        if available == 0 {
            return if self.open {
                Err(Error::WouldBlock)
            } else {
                Ok(0)
            };
        }
        let n = available.min(out.len()).min(2048);
        let mut cmd = Command::new(b"AT+CIPRECVDATA=");
        write!(cmd, "{n}").map_err(|_| Error::InvalidInput)?;
        let start = self.io.now_ms();
        let result = (|| {
            self.put(cmd.bytes(), start, 3000)?;
            self.put(b"\r\n", start, 3000)?;
            // Header ends before binary data; never scan payload for tokens.
            let mut line = [0; 256];
            let mut len = 0;
            loop {
                let b = self.byte(start, 3000)?;
                if b == b'\r' {
                    continue;
                }
                if b == b'\n' {
                    let v = trim(&line[..len]);
                    self.event(v)?;
                    if v == b"ERROR" || v == b"FAIL" {
                        return Err(Error::At);
                    }
                    len = 0;
                    continue;
                }
                if len == line.len() {
                    return Err(Error::Overflow);
                }
                line[len] = b;
                len += 1;
                if &line[..len] == b"+CIPRECVDATA" {
                    let separator = self.byte(start, 3000)?;
                    if separator != b':' && separator != b',' {
                        return Err(Error::Malformed);
                    }
                    let end = if separator == b':' { b',' } else { b':' };
                    let mut digits = [0; 10];
                    let mut count = 0;
                    loop {
                        let b = self.byte(start, 3000)?;
                        if b == end {
                            break;
                        }
                        if count == digits.len() || !b.is_ascii_digit() {
                            return Err(Error::Malformed);
                        }
                        digits[count] = b;
                        count += 1;
                    }
                    let actual = number(&digits[..count]).ok_or(Error::Malformed)?;
                    if actual > n {
                        return Err(Error::Malformed);
                    }
                    for dest in &mut out[..actual] {
                        *dest = self.byte(start, 3000)?;
                    }
                    self.response(start, 3000, b"OK", |_| Ok(()))?;
                    return Ok(actual);
                }
            }
        })();
        self.finish(result)
    }
    pub fn tcp_close(&mut self) -> Result<(), Error<T::Error>> {
        self.ready()?;
        if !self.socket {
            return Err(Error::NoSocket);
        }
        if self.open {
            self.command(b"AT+CIPCLOSE", 3000, |_| Ok(()))?;
        }
        self.socket = false;
        self.open = false;
        self.rx_len = 0;
        self.rx_head = 0;
        Ok(())
    }
}
fn trim(mut v: &[u8]) -> &[u8] {
    while v.first() == Some(&b' ') {
        v = &v[1..];
    }
    while v.last() == Some(&b' ') {
        v = &v[..v.len() - 1];
    }
    v
}
fn number(v: &[u8]) -> Option<usize> {
    if v.is_empty() {
        return None;
    }
    v.iter().try_fold(0usize, |a, &b| {
        if !b.is_ascii_digit() {
            return None;
        }
        a.checked_mul(10)?.checked_add(usize::from(b - b'0'))
    })
}
fn ipv4(v: &[u8]) -> Option<[u8; 4]> {
    let v = if v.first() == Some(&b'"') && v.last() == Some(&b'"') {
        &v[1..v.len() - 1]
    } else {
        v
    };
    let mut parts = v.split(|&b| b == b'.');
    let mut ip = [0; 4];
    for b in &mut ip {
        *b = u8::try_from(number(parts.next()?)?).ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(ip)
}
fn validate_host(host: &str) -> Result<(), ()> {
    if host.is_empty()
        || host.len() > 128
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    {
        Err(())
    } else {
        Ok(())
    }
}
struct Command {
    buf: [u8; 256],
    len: usize,
}
impl Command {
    fn new(prefix: &[u8]) -> Self {
        let mut c = Self {
            buf: [0; 256],
            len: 0,
        };
        c.add(prefix).unwrap();
        c
    }
    fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
    fn add(&mut self, v: &[u8]) -> Result<(), ()> {
        if self.len + v.len() > self.buf.len() {
            return Err(());
        }
        self.buf[self.len..self.len + v.len()].copy_from_slice(v);
        self.len += v.len();
        Ok(())
    }
    fn quote(&mut self, v: &[u8]) -> Result<(), ()> {
        if v.iter().any(|&b| b < 32 || b == 127) {
            return Err(());
        }
        self.add(b"\"")?;
        for &b in v {
            if matches!(b, b'"' | b'\\' | b',') {
                self.add(b"\\")?;
            }
            self.add(&[b])?;
        }
        self.add(b"\"")
    }
}
impl fmt::Write for Command {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.add(s.as_bytes()).map_err(|_| fmt::Error)
    }
}
fn quoted(v: &mut &[u8], out: &mut [u8]) -> Option<usize> {
    if v.first() != Some(&b'"') {
        return None;
    }
    *v = &v[1..];
    let mut n = 0;
    loop {
        let mut b = *v.first()?;
        *v = &v[1..];
        if b == b'"' {
            return Some(n);
        }
        if b == b'\\' {
            b = *v.first()?;
            *v = &v[1..];
        }
        if n == out.len() {
            return None;
        }
        out[n] = b;
        n += 1;
    }
}
fn field<'a>(v: &mut &'a [u8]) -> Option<&'a [u8]> {
    let n = v
        .iter()
        .position(|&b| b == b',' || b == b')')
        .unwrap_or(v.len());
    let out = &v[..n];
    *v = v.get(n + 1..).unwrap_or_default();
    Some(out)
}
fn parse_ap(line: &[u8]) -> Option<AccessPoint> {
    let mut v = line.strip_prefix(b"+CWLAP:(")?;
    let authentication = u8::try_from(number(field(&mut v)?)?).ok()?;
    let mut ssid = [0; 32];
    let len = quoted(&mut v, &mut ssid)?;
    v = v.strip_prefix(b",")?;
    let rssi = core::str::from_utf8(field(&mut v)?).ok()?.parse().ok()?;
    let mut mac = [0; 17];
    quoted(&mut v, &mut mac)?;
    v = v.strip_prefix(b",")?;
    let channel = u8::try_from(number(field(&mut v)?)?).ok()?;
    Some(AccessPoint {
        ssid,
        len: len as u8,
        rssi,
        channel,
        authentication,
    })
}

#[derive(Debug)]
pub enum BoardError {
    Pins(PinError),
    Uart(uart::Error),
}
/// M1W wiring: GPIOHS0/IO8=enable, GPIOHS1/IO0=ESP GPIO15 strap (low),
/// UART2 TX=IO7, RX=IO6. Owns all four pads; excludes their use by SPI/GPIO.
pub struct MaixDockWifi<'a, 'c> {
    at: Option<EspAt<Uart<'a, 'c, pac::UART2>>>,
    enable: Pin<'a, 'c, Output>,
    _boot: Pin<'a, 'c, Output>,
    clocks: &'c Clocks,
}
impl<'a, 'c> MaixDockWifi<'a, 'c> {
    pub fn new(regs: pac::UART2, io: &'a Io<'c>, clocks: &'c Clocks) -> Result<Self, BoardError> {
        let enable = io
            .gpio::<0, 8>(Pull::Floating)
            .map_err(BoardError::Pins)?
            .into_output(PinState::Low);
        let boot = io
            .gpio::<1, 0>(Pull::Floating)
            .map_err(BoardError::Pins)?
            .into_output(PinState::Low);
        let uart = Uart::new(regs, io, clocks, 7, 6, 115200).map_err(BoardError::Uart)?;
        let mut board = Self {
            at: Some(EspAt::new(uart)),
            enable,
            _boot: boot,
            clocks,
        };
        board.reset();
        Ok(board)
    }
    /// Power-cycle ESP, discard boot noise for one second, and clear poison.
    /// Call initialize() again afterward. Existing TCP/Wi-Fi state is lost.
    pub fn reset(&mut self) {
        let _ = self.enable.set_low();
        Delay::new(self.clocks).delay_ms(50);
        let _ = self.enable.set_high();
        let mut uart = self.at.take().unwrap().release();
        let start = uart.milliseconds();
        while uart.milliseconds().wrapping_sub(start) < 1000 {
            let _ = Read::read(&mut uart);
        }
        self.at = Some(EspAt::new(uart));
    }
}
impl<'a, 'c> Deref for MaixDockWifi<'a, 'c> {
    type Target = EspAt<Uart<'a, 'c, pac::UART2>>;
    fn deref(&self) -> &Self::Target {
        self.at.as_ref().unwrap()
    }
}
impl DerefMut for MaixDockWifi<'_, '_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.at.as_mut().unwrap()
    }
}
impl Drop for MaixDockWifi<'_, '_> {
    fn drop(&mut self) {
        let _ = self.enable.set_low();
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{collections::VecDeque, vec::Vec};
    struct Mock {
        rx: VecDeque<u8>,
        written: Vec<u8>,
        time: u64,
        rx_error: bool,
        stall_tx: bool,
    }
    impl Mock {
        fn new(response: &[u8]) -> Self {
            Self {
                rx: response.iter().copied().collect(),
                written: Vec::new(),
                time: 0,
                rx_error: false,
                stall_tx: false,
            }
        }
    }
    impl Transport for Mock {
        type Error = u8;
        fn read(&mut self) -> nb::Result<u8, u8> {
            self.time += 1;
            if self.rx_error {
                return Err(nb::Error::Other(7));
            }
            self.rx.pop_front().ok_or(nb::Error::WouldBlock)
        }
        fn write(&mut self, b: u8) -> nb::Result<(), u8> {
            self.time += 1;
            if self.stall_tx {
                return Err(nb::Error::WouldBlock);
            }
            self.written.push(b);
            Ok(())
        }
        fn now_ms(&self) -> u64 {
            self.time
        }
    }
    fn ready(response: &[u8]) -> EspAt<Mock> {
        let mut at = EspAt::new(Mock::new(response));
        at.initialized = true;
        at
    }
    fn connected(response: &[u8]) -> EspAt<Mock> {
        let mut at = ready(response);
        at.socket = true;
        at.open = true;
        at.passive = true;
        at
    }
    #[test]
    fn initialize_is_volatile_and_negotiates_receive_mode() {
        let mut at = EspAt::new(Mock::new(
            b"AT\r\nOK\r\nOK\r\nOK\r\nWIFI DISCONNECT\r\nOK\r\nOK\r\nOK\r\nOK\r\nOK\r\n",
        ));
        at.initialize().unwrap();
        assert_eq!(at.io.written,b"AT\r\nATE0\r\nAT+CWMODE_CUR=1\r\nAT+CWQAP\r\nAT+CIPMUX=0\r\nAT+CIPMODE=0\r\nAT+CIPDINFO=0\r\nAT+CIPRECVMODE=1\r\n");
        assert!(at.initialized);
        assert!(!at.is_faulted());
        let mut old = EspAt::new(Mock::new(
            b"OK\r\nOK\r\nOK\r\nOK\r\nOK\r\nOK\r\nOK\r\nERROR\r\n",
        ));
        old.initialize().unwrap();
        assert!(old.initialized);
        assert!(!old.uses_passive_receive());
    }
    #[test]
    fn credentials_escape_and_injection_rejection() {
        let mut at = ready(b"WIFI CONNECTED\r\nWIFI GOT IP\r\nOK\r\n");
        at.join("lab,\"\\", "secret").unwrap();
        assert_eq!(
            at.io.written,
            b"AT+CWJAP_CUR=\"lab\\,\\\"\\\\\",\"secret\"\r\n"
        );
        let before = at.io.written.len();
        assert_eq!(at.join("evil\r\nAT+RESTORE", "x"), Err(Error::InvalidInput));
        assert_eq!(at.join("fine", "bad\0pass"), Err(Error::InvalidInput));
        assert_eq!(at.io.written.len(), before);
    }
    #[test]
    fn scan_and_ipv4_preserve_escaped_ssid_and_hidden_network() {
        let response=b"OK\r\n+CWLAP:(3,\"lab\\,\\\"\\\\\",-42,\"aa:bb:cc:dd:ee:ff\",6)\r\n+CWLAP:(0,\"\",-90,\"11:22:33:44:55:66\",1)\r\nOK\r\n+CIPSTA_CUR:ip:\"192.168.1.8\"\r\n+CIPSTA_CUR:gateway:\"192.168.1.1\"\r\n+CIPSTA_CUR:netmask:\"255.255.255.0\"\r\nOK\r\n";
        let mut at = ready(response);
        let mut aps = Vec::new();
        assert_eq!(at.scan(|ap| aps.push(ap)), Ok(2));
        assert_eq!(aps[0].ssid(), b"lab,\"\\");
        assert_eq!(aps[0].rssi, -42);
        assert_eq!(aps[0].channel, 6);
        assert!(aps[1].ssid().is_empty());
        assert_eq!(at.station_info().unwrap().ip, [192, 168, 1, 8]);
        assert!(ipv4(b"256.1.1.1").is_none());
        assert!(ipv4(b"1.2.3").is_none());
    }
    #[test]
    fn tcp_read_is_binary_safe_for_both_esp_header_variants() {
        for (sep, end) in [(b':', b','), (b',', b':')] {
            let payload = b"\x00\xff\r\nOK\r\nERROR\r\n+IPD,4:data";
            let mut response = std::format!(
                "+IPD,{}\r\n+CIPRECVLEN:{},0,0,0,0\r\nOK\r\n+CIPRECVDATA",
                payload.len(),
                payload.len()
            )
            .into_bytes();
            response.push(sep);
            response.extend(std::format!("{}", payload.len()).bytes());
            response.push(end);
            response.extend(payload);
            response.extend(b"\r\nCLOSED\r\nOK\r\n+CIPRECVLEN:0,0,0,0,0\r\nOK\r\n");
            let mut at = connected(&response);
            let mut out = [0; 128];
            let n = at.tcp_receive(&mut out).unwrap();
            assert_eq!(&out[..n], payload);
            assert!(!at.open);
            assert_eq!(at.tcp_receive(&mut out), Ok(0));
            assert!(!at.is_faulted());
        }
    }
    #[test]
    fn tcp_prompt_send_chunking_and_would_block() {
        let mut at =
            connected(b"OK\r\n> \r\nRecv 2048 bytes\r\nSEND OK\r\n+CIPRECVLEN:0,0,0,0,0\r\nOK\r\n");
        let bytes = [0x55; 3000];
        assert_eq!(at.tcp_send(&bytes), Ok(2048));
        assert_eq!(&at.io.written[..17], b"AT+CIPSEND=2048\r\n");
        assert_eq!(at.io.written.len(), 17 + 2048);
        assert_eq!(at.tcp_receive(&mut [0; 1]), Err(Error::WouldBlock));
        assert!(!at.is_faulted());
    }
    #[test]
    fn fatal_errors_poison_and_never_send_another_command() {
        let mut at = ready(b"OK\r\n");
        at.io.stall_tx = true;
        assert_eq!(at.firmware(|_| {}), Err(Error::Timeout));
        assert!(at.is_faulted());
        let before = at.io.written.len();
        assert_eq!(at.scan(|_| {}), Err(Error::Faulted));
        assert_eq!(before, at.io.written.len());
        let mut at = ready(&[b'x'; 257]);
        assert_eq!(at.firmware(|_| {}), Err(Error::Overflow));
        assert!(at.is_faulted());
        let mut at = ready(b"");
        at.io.rx_error = true;
        assert_eq!(at.firmware(|_| {}), Err(Error::Transport(7)));
        assert!(at.is_faulted());
        let mut at = connected(b"+CIPRECVLEN:1\r\nOK\r\n+CIPRECVDATA:99,");
        assert_eq!(at.tcp_receive(&mut [0; 1]), Err(Error::Malformed));
        assert!(at.is_faulted());
    }
    #[test]
    fn legacy_active_frames_interleave_with_command_replies_and_partial_reads() {
        let mut at = connected(b"OK\r\n> +IPD,8:a\0\r\nOK\r\n+IPD,2:bc\r\nSEND OK\r\nCLOSED\r\n");
        at.passive = false;
        // Payload markers and CRLF must not be parsed as modem result lines.
        assert_eq!(at.tcp_send(b"hello"), Ok(5));
        let mut a = [0; 3];
        let mut b = [0; 7];
        assert_eq!(at.tcp_receive(&mut a), Ok(3));
        assert_eq!(&a, b"a\0\r");
        assert_eq!(at.tcp_receive(&mut b), Ok(7));
        assert_eq!(&b, b"\nOK\r\nbc");
        assert_eq!(at.tcp_receive(&mut a), Ok(0));
        let mut bad = connected(b"+IPD,4097:");
        bad.passive = false;
        assert_eq!(bad.tcp_receive(&mut a), Err(Error::Overflow));
        assert!(bad.is_faulted());
    }
    #[test]
    fn dns_connect_close_and_immediate_peer_close() {
        let mut at = ready(
            b"+CIPDOMAIN:192.168.1.2\r\nOK\r\nCONNECT\r\nCLOSED\r\nOK\r\n+CIPRECVLEN:0\r\nOK\r\n",
        );
        at.passive = true;
        assert_eq!(at.resolve("local.test"), Ok([192, 168, 1, 2]));
        at.tcp_connect("192.168.1.2", 80).unwrap();
        assert!(!at.open);
        assert_eq!(at.tcp_receive(&mut [0; 1]), Ok(0));
        at.tcp_close().unwrap();
        assert!(!at.socket);
        assert_eq!(at.tcp_connect("bad\"host", 80), Err(Error::InvalidInput));
    }
}

#[cfg(feature = "async")]
mod async_io;
#[cfg(feature = "async")]
pub use async_io::{AsyncEspAt, AsyncMaixDockWifi, InterruptHandler, RxStats};
