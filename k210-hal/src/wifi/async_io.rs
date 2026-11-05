//! Cooperative AT sockets. Protocol state is shared with the blocking parser.
use super::*;
use embedded_hal_async::delay::DelayNs;

/// Async AT driver over a nonblocking byte transport and injected async delay.
/// Empty RX/full TX waits yield in 100 us intervals. For active receive, the
/// transport must keep receiving while tasks are suspended (the board adapter
/// uses a UART2 ISR ring). One socket, no TLS/UDP/server or raw packet interface.
/// Cancelling/forgetting an in-flight operation poisons the session until reset.
pub struct AsyncEspAt<T: Transport, D> {
    at: EspAt<T>,
    delay: D,
    busy: bool,
}
impl<T: Transport, D: DelayNs> AsyncEspAt<T, D> {
    /// Wrap a fresh exclusive byte stream. The caller owns reset/recovery.
    pub fn new(io: T, delay: D) -> Self {
        Self {
            at: EspAt::new(io),
            delay,
            busy: false,
        }
    }
    /// Whether cancellation or protocol/transport failure requires a reset.
    pub fn is_faulted(&self) -> bool {
        self.busy || self.at.is_faulted()
    }
    /// Whether passive receive was negotiated.
    pub fn uses_passive_receive(&self) -> bool {
        self.at.passive
    }
    /// Recover the byte transport. Reset hardware before constructing a new session.
    pub fn release(self) -> T {
        self.at.release()
    }
    async fn byte(&mut self, start: u64, timeout: u32) -> Result<u8, Error<T::Error>> {
        if let Some(b) = self.at.pending.take() {
            return Ok(b);
        }
        loop {
            self.at.deadline(start, timeout)?;
            match self.at.io.read() {
                Ok(b) => return Ok(b),
                Err(nb::Error::WouldBlock) => self.delay.delay_us(100).await,
                Err(nb::Error::Other(e)) => return Err(Error::Transport(e)),
            }
        }
    }
    async fn put(&mut self, data: &[u8], start: u64, timeout: u32) -> Result<(), Error<T::Error>> {
        for &b in data {
            loop {
                self.at.deadline(start, timeout)?;
                match self.at.io.write(b) {
                    Ok(()) => break,
                    Err(nb::Error::WouldBlock) => self.delay.delay_us(100).await,
                    Err(nb::Error::Other(e)) => return Err(Error::Transport(e)),
                }
            }
        }
        Ok(())
    }
    async fn line(
        &mut self,
        buf: &mut [u8; 256],
        start: u64,
        timeout: u32,
    ) -> Result<usize, Error<T::Error>> {
        let mut n = 0;
        loop {
            match self.byte(start, timeout).await? {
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
                        self.active_frame(trim(&buf[..n]), start, timeout).await?;
                        return Ok(0);
                    }
                }
            }
        }
    }
    async fn active_frame(
        &mut self,
        header: &[u8],
        start: u64,
        timeout: u32,
    ) -> Result<(), Error<T::Error>> {
        if self.at.passive {
            return Err(Error::Malformed);
        }
        let n = number(&header[5..header.len() - 1]).ok_or(Error::Malformed)?;
        if n > self.at.received.len() - self.at.rx_len {
            return Err(Error::Overflow);
        }
        for _ in 0..n {
            let b = self.byte(start, timeout).await?;
            self.at.received[(self.at.rx_head + self.at.rx_len) % self.at.received.len()] = b;
            self.at.rx_len += 1;
        }
        Ok(())
    }
    async fn active_receive(&mut self, out: &mut [u8]) -> Result<usize, Error<T::Error>> {
        while self.at.rx_len == 0 {
            // Consume one queued unsolicited line/frame if a byte is available.
            // Once a header starts, finish it under the normal bounded timeout.
            match self.at.io.read() {
                Ok(b) => self.at.pending = Some(b),
                Err(nb::Error::WouldBlock) => {
                    return if self.at.open {
                        Err(Error::WouldBlock)
                    } else {
                        Ok(0)
                    }
                }
                Err(nb::Error::Other(e)) => return Err(Error::Transport(e)),
            }
            let start = self.at.io.now_ms();
            let mut line = [0; 256];
            let n = self.line(&mut line, start, 3000).await?;
            self.at.event(trim(&line[..n]))?;
        }
        let n = out.len().min(self.at.rx_len);
        for b in &mut out[..n] {
            *b = self.at.received[self.at.rx_head];
            self.at.rx_head = (self.at.rx_head + 1) % self.at.received.len();
            self.at.rx_len -= 1;
        }
        Ok(n)
    }
    async fn response(
        &mut self,
        start: u64,
        timeout: u32,
        end: &[u8],
        mut f: impl FnMut(&[u8]) -> Result<(), Error<T::Error>>,
    ) -> Result<(), Error<T::Error>> {
        let mut buf = [0; 256];
        loop {
            let n = self.line(&mut buf, start, timeout).await?;
            let line = trim(&buf[..n]);
            self.at.event(line)?;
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
    async fn command(
        &mut self,
        cmd: &[u8],
        timeout: u32,
        f: impl FnMut(&[u8]) -> Result<(), Error<T::Error>>,
    ) -> Result<(), Error<T::Error>> {
        if self.at.faulted {
            return Err(Error::Faulted);
        }
        let start = self.at.io.now_ms();
        let result = async {
            self.put(cmd, start, timeout).await?;
            self.put(b"\r\n", start, timeout).await?;
            self.response(start, timeout, b"OK", f).await
        }
        .await;
        self.at.finish(result)
    }
    /// Initialize station mode, echo off and a single TCP client. Negotiate
    /// passive RX, falling back to bounded active RX on AT firmware 1.6.
    pub async fn initialize(&mut self) -> Result<(), Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            if self.at.initialized {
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
                self.command(cmd, 2000, |_| Ok(())).await?;
            }
            match self.command(b"AT+CIPRECVMODE=1", 2000, |_| Ok(())).await {
                Ok(()) => self.at.passive = true,
                Err(Error::At) => self.at.passive = false,
                Err(e) => return Err(e),
            }
            self.at.initialized = true;
            Ok(())
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    /// Firmware information is delivered as bounded lines; callback must return
    /// promptly to avoid overflowing an unflow-controlled hardware UART.
    pub async fn firmware(&mut self, mut f: impl FnMut(&[u8])) -> Result<(), Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.command(b"AT+GMR", 2000, |line| {
                f(line);
                Ok(())
            })
            .await
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    pub async fn scan(&mut self, mut f: impl FnMut(AccessPoint)) -> Result<usize, Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.at.ready()?;
            self.command(b"AT+CWLAPOPT=1,31", 2000, |_| Ok(())).await?;
            let mut count = 0;
            self.command(b"AT+CWLAP", 20_000, |line| {
                if line.starts_with(b"+CWLAP:") {
                    f(parse_ap(line).ok_or(Error::Malformed)?);
                    count += 1;
                }
                Ok(())
            })
            .await?;
            Ok(count)
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    /// Credentials are escaped in a stack buffer and sent with CWJAP_CUR,
    /// never *_DEF. They are not logged or retained in the driver.
    pub async fn join(&mut self, ssid: &str, password: &str) -> Result<(), Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.at.ready()?;
            if self.at.socket || ssid.is_empty() || ssid.len() > 32 || password.len() > 64 {
                return Err(Error::InvalidInput);
            }
            let mut cmd = Command::new(b"AT+CWJAP_CUR=");
            cmd.quote(ssid.as_bytes())
                .map_err(|_| Error::InvalidInput)?;
            cmd.add(b",").map_err(|_| Error::InvalidInput)?;
            cmd.quote(password.as_bytes())
                .map_err(|_| Error::InvalidInput)?;
            self.command(cmd.bytes(), 60_000, |_| Ok(())).await
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    pub async fn disconnect(&mut self) -> Result<(), Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.at.ready()?;
            if self.at.socket {
                return Err(Error::SocketOpen);
            }
            self.command(b"AT+CWQAP", 3000, |_| Ok(())).await
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    pub async fn station_info(&mut self) -> Result<StationInfo, Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.at.ready()?;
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
            })
            .await?;
            if fields != 7 {
                return self.at.finish(Err(Error::Malformed));
            }
            Ok(info)
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    pub async fn resolve(&mut self, host: &str) -> Result<[u8; 4], Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.at.ready()?;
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
            })
            .await?;
            match address {
                Some(a) => Ok(a),
                None => self.at.finish(Err(Error::Malformed)),
            }
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    pub async fn tcp_connect(&mut self, host: &str, port: u16) -> Result<(), Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.at.ready()?;
            if self.at.socket {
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
            self.at.open = false;
            let mut connected = false;
            self.command(cmd.bytes(), 20_000, |line| {
                if line == b"CONNECT" {
                    connected = true;
                }
                Ok(())
            })
            .await?;
            if !connected {
                return self.at.finish(Err(Error::Malformed));
            }
            self.at.socket = true;
            Ok(())
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    /// Send one chunk, at most 2048 bytes. Returns bytes accepted by ESP AT,
    /// not a peer acknowledgement. Loop over a longer application buffer.
    pub async fn tcp_send(&mut self, data: &[u8]) -> Result<usize, Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.at.ready()?;
            if !self.at.socket || !self.at.open {
                return Err(Error::NoSocket);
            }
            let n = data.len().min(2048);
            if n == 0 {
                return Ok(0);
            }
            let mut cmd = Command::new(b"AT+CIPSEND=");
            write!(cmd, "{n}").map_err(|_| Error::InvalidInput)?;
            let start = self.at.io.now_ms();
            let result = async {
                self.put(cmd.bytes(), start, 10_000).await?;
                self.put(b"\r\n", start, 10_000).await?;
                let mut line = [0; 256];
                let mut len = 0;
                loop {
                    let b = self.byte(start, 10_000).await?;
                    if b == b'>' && len == 0 {
                        break;
                    }
                    if b == b'\r' {
                        continue;
                    }
                    if b == b'\n' {
                        let v = trim(&line[..len]);
                        self.at.event(v)?;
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
                            self.active_frame(trim(&line[..len]), start, 10_000).await?;
                            len = 0;
                        }
                    }
                }
                self.put(&data[..n], start, 10_000).await?;
                self.response(start, 10_000, b"SEND OK", |_| Ok(())).await?;
                Ok(n)
            }
            .await;
            self.at.finish(result)
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    /// Nonblocking at the TCP level: WouldBlock if open with no buffered data;
    /// zero means EOF once CLOSED has been observed and the buffer is drained.
    /// AT command exchanges yield while waiting, with bounded timeouts.
    pub async fn tcp_receive(&mut self, out: &mut [u8]) -> Result<usize, Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.at.ready()?;
            if !self.at.socket {
                return Err(Error::NoSocket);
            }
            if out.is_empty() {
                return Ok(0);
            }
            if !self.at.passive {
                let result = self.active_receive(out).await;
                return self.at.finish(result);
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
            })
            .await?;
            let Some(available) = available else {
                return self.at.finish(Err(Error::Malformed));
            };
            if available == 0 {
                return if self.at.open {
                    Err(Error::WouldBlock)
                } else {
                    Ok(0)
                };
            }
            let n = available.min(out.len()).min(2048);
            let mut cmd = Command::new(b"AT+CIPRECVDATA=");
            write!(cmd, "{n}").map_err(|_| Error::InvalidInput)?;
            let start = self.at.io.now_ms();
            let result = async {
                self.put(cmd.bytes(), start, 3000).await?;
                self.put(b"\r\n", start, 3000).await?;
                // Header ends before binary data; never scan payload for tokens.
                let mut line = [0; 256];
                let mut len = 0;
                loop {
                    let b = self.byte(start, 3000).await?;
                    if b == b'\r' {
                        continue;
                    }
                    if b == b'\n' {
                        let v = trim(&line[..len]);
                        self.at.event(v)?;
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
                        let separator = self.byte(start, 3000).await?;
                        if separator != b':' && separator != b',' {
                            return Err(Error::Malformed);
                        }
                        let end = if separator == b':' { b',' } else { b':' };
                        let mut digits = [0; 10];
                        let mut count = 0;
                        loop {
                            let b = self.byte(start, 3000).await?;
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
                            *dest = self.byte(start, 3000).await?;
                        }
                        self.response(start, 3000, b"OK", |_| Ok(())).await?;
                        return Ok(actual);
                    }
                }
            }
            .await;
            self.at.finish(result)
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
    pub async fn tcp_close(&mut self) -> Result<(), Error<T::Error>> {
        if self.busy {
            return Err(Error::Faulted);
        }
        self.busy = true;
        let result = async {
            self.at.ready()?;
            if !self.at.socket {
                return Err(Error::NoSocket);
            }
            if self.at.open {
                self.command(b"AT+CIPCLOSE", 3000, |_| Ok(())).await?;
            }
            self.at.socket = false;
            self.at.open = false;
            self.at.rx_len = 0;
            self.at.rx_head = 0;
            Ok(())
        }
        .await;
        self.busy = false;
        self.at.finish(result)
    }
}

/// UART2 receive interrupt diagnostics. Counters wrap; dropped bytes fault AT.
#[derive(Clone, Copy, Debug, Default)]
pub struct RxStats {
    /// UART2 ISR invocations.
    pub interrupts: u32,
    /// Bytes drained from the hardware FIFO.
    pub received: u32,
    /// Bytes discarded when the 8 KiB ring is full.
    pub dropped: u32,
}
struct RxState {
    active: bool,
    ring: crate::serial::buffer::Ring<8192>,
    error: Option<uart::Error>,
    stats: RxStats,
}
static RX: critical_section::Mutex<core::cell::RefCell<RxState>> =
    critical_section::Mutex::new(core::cell::RefCell::new(RxState {
        active: false,
        ring: crate::serial::buffer::Ring::new(),
        error: None,
        stats: RxStats {
            interrupts: 0,
            received: 0,
            dropped: 0,
        },
    }));
fn regs() -> &'static pac::uart1::RegisterBlock {
    // SAFETY: only the UART2 owner and its bound ISR use this register block.
    unsafe { &*pac::UART2::ptr() }
}
fn fence() {
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!("fence iorw, iorw", options(nostack));
    }
}
/// Typed UART2 binding for the Maix Dock Wi-Fi adapter, PLIC source 12.
/// The application dispatches this handler and completes its PLIC claim.
pub struct InterruptHandler;
impl InterruptHandler {
    /// Physical PLIC source number, not a PAC enum discriminant.
    pub const INTERRUPT_ID: u8 = 12;
    /// Drain receive bytes/errors into the private retained ring. No AT parsing.
    pub fn on_interrupt() {
        critical_section::with(|cs| {
            let mut state = RX.borrow(cs).borrow_mut();
            if !state.active {
                return;
            }
            state.stats.interrupts = state.stats.interrupts.wrapping_add(1);
            // Read IIR for timeout acknowledgement; data/line interrupts clear
            // as their FIFO/status is drained. Bound work if RX is continuous.
            let _ = regs().fcr_iir.read().bits();
            for _ in 0..512 {
                let status = regs().lsr.read().bits();
                if let Some(e) = uart::line_error(status) {
                    state.error = Some(e);
                }
                if status & 1 == 0 {
                    break;
                }
                let byte = regs().rbr_dll_thr.read().bits() as u8;
                state.stats.received = state.stats.received.wrapping_add(1);
                if !state.ring.push(byte) {
                    state.stats.dropped = state.stats.dropped.wrapping_add(1);
                    state.error = Some(uart::Error::Overrun);
                }
            }
        });
    }
}
struct Buffered<'a, 'c> {
    uart: Uart<'a, 'c, pac::UART2>,
}
impl<'a, 'c> Buffered<'a, 'c> {
    fn new(
        uart: Uart<'a, 'c, pac::UART2>,
        _irq: impl crate::interrupt::Binding<InterruptHandler>,
    ) -> Self {
        critical_section::with(|cs| {
            let mut state = RX.borrow(cs).borrow_mut();
            assert!(!state.active, "UART2 receive owner already active");
            state.active = true;
            state.ring = crate::serial::buffer::Ring::new();
            state.error = None;
            state.stats = RxStats::default();
            unsafe {
                regs().dlh_ier.write(|w| w.bits(5));
            }
            fence();
        });
        Self { uart }
    }
    fn pause_rx(&mut self) {
        critical_section::with(|_| {
            unsafe {
                regs().dlh_ier.write(|w| w.bits(0));
            }
            fence();
        });
    }
    fn tx_idle(&self) -> bool {
        // RX decoding during the unacknowledged baud handoff is deliberately
        // discarded. No socket may be open during this protocol boundary.
        critical_section::with(|_| regs().lsr.read().bits() & (1 << 6) != 0)
    }
    fn switch_baud(&mut self, baud: u32) -> nb::Result<u32, uart::Error> {
        critical_section::with(|cs| {
            let mut state = RX.borrow(cs).borrow_mut();
            // Discard only transition/boot bytes, never application TCP data.
            unsafe {
                regs().fcr_iir.write(|w| w.bits(7));
            }
            let _ = regs().lsr.read().bits();
            state.ring = crate::serial::buffer::Ring::new();
            state.error = None;
            let result = self.uart.set_baud(baud);
            if result.is_ok() {
                unsafe {
                    regs().dlh_ier.write(|w| w.bits(5));
                }
            }
            fence();
            result
        })
    }
    fn discard(&mut self) {
        critical_section::with(|cs| {
            let mut state = RX.borrow(cs).borrow_mut();
            unsafe {
                regs().fcr_iir.write(|w| w.bits(7));
            }
            let _ = regs().lsr.read().bits();
            state.ring = crate::serial::buffer::Ring::new();
            state.error = None;
            fence();
        });
    }
}
impl Transport for Buffered<'_, '_> {
    type Error = uart::Error;
    fn now_ms(&self) -> u64 {
        self.uart.milliseconds()
    }
    fn read(&mut self) -> nb::Result<u8, Self::Error> {
        critical_section::with(|cs| {
            let mut state = RX.borrow(cs).borrow_mut();
            if let Some(e) = state.error {
                return Err(nb::Error::Other(e));
            }
            state.ring.pop().ok_or(nb::Error::WouldBlock)
        })
    }
    fn write(&mut self, byte: u8) -> nb::Result<(), Self::Error> {
        critical_section::with(|cs| {
            let mut state = RX.borrow(cs).borrow_mut();
            if let Some(e) = state.error {
                return Err(nb::Error::Other(e));
            }
            // LSR reads can clear hardware error flags. Serialize TX with RX ISR
            // and latch every observed error before returning it to the caller.
            let result = Write::write(&mut self.uart, byte);
            if let Err(nb::Error::Other(e)) = result {
                state.error = Some(e);
            }
            result
        })
    }
}
impl Drop for Buffered<'_, '_> {
    fn drop(&mut self) {
        critical_section::with(|cs| {
            unsafe {
                regs().dlh_ier.write(|w| w.bits(0));
            }
            fence();
            RX.borrow(cs).borrow_mut().active = false;
        });
    }
}

/// Maix Dock M1W async AT sockets, owning UART2 and IO0/6/7/8.
/// RX is interrupt-buffered; command waits use the injected async delay.
/// One operation/socket owner at a time. Keep PLIC source 12 on hart 0.
pub struct AsyncMaixDockWifi<'a, 'c, D> {
    at: AsyncEspAt<Buffered<'a, 'c>, D>,
    enable: Pin<'a, 'c, Output>,
    _boot: Pin<'a, 'c, Output>,
}
impl<'a, 'c, D: DelayNs> AsyncMaixDockWifi<'a, 'c, D> {
    /// Claim pins and initialize buffered UART2. Call reset().await then
    /// initialize().await before using sockets. Install/unmask source 12 after
    /// constructing this owner, before reset or any async operation.
    pub fn new(
        regs: pac::UART2,
        io: &'a Io<'c>,
        clocks: &'c Clocks,
        delay: D,
        irq: impl crate::interrupt::Binding<InterruptHandler>,
    ) -> Result<Self, BoardError> {
        let enable = io
            .gpio::<0, 8>(Pull::Floating)
            .map_err(BoardError::Pins)?
            .into_output(PinState::Low);
        let boot = io
            .gpio::<1, 0>(Pull::Floating)
            .map_err(BoardError::Pins)?
            .into_output(PinState::Low);
        let uart = Uart::new(regs, io, clocks, 7, 6, 115200).map_err(BoardError::Uart)?;
        Ok(Self {
            at: AsyncEspAt::new(Buffered::new(uart, irq), delay),
            enable,
            _boot: boot,
        })
    }
    /// Reset hardware and all parser/cancellation poison. Existing socket is lost.
    /// Cancellation leaves the adapter faulted until a complete reset succeeds.
    pub async fn reset(&mut self) {
        self.at.busy = true;
        self.enable.set_low().unwrap();
        self.at.at.io.pause_rx();
        self.at.delay.delay_ms(50).await;
        // UART_CUR is volatile: after physical reset the module returns to its
        // saved boot rate (115200 on this board). Restore the host as well.
        loop {
            match self.at.at.io.switch_baud(115200) {
                Ok(_) => break,
                Err(nb::Error::WouldBlock) => self.at.delay.delay_us(100).await,
                Err(nb::Error::Other(_)) => return, // remain poisoned / EN low
            }
        }
        self.enable.set_high().unwrap();
        self.at.delay.delay_ms(1000).await;
        self.at.at.io.discard();
        self.at.at.initialized = false;
        self.at.at.faulted = false;
        self.at.at.socket = false;
        self.at.at.open = false;
        self.at.at.passive = false;
        self.at.at.pending = None;
        self.at.at.rx_len = 0;
        self.at.at.rx_head = 0;
        self.at.busy = false;
    }
    /// Actual UART2 baud rate. The USB console remains independent.
    pub fn baud(&self) -> u32 {
        self.at.at.io.uart.baud()
    }
    /// Switch ESP AT and UART2 together, using volatile UART_CUR with 8N1 and
    /// no hardware flow control. Supports 9600..=4500000 if UART2 can represent
    /// the rate within 2%. Close TCP first. Returns actual K210 baud.
    ///
    /// Replies during the rate transition are discarded; a fresh AT and
    /// UART_CUR? exchange at the new rate verifies the handoff. A failed or
    /// cancelled handoff poisons the session; complete reset().await to recover.
    /// Does not write UART_DEF or persist settings to either chip's flash.
    pub async fn set_baud(&mut self, baud: u32) -> Result<u32, Error<uart::Error>> {
        if self.at.is_faulted() {
            return Err(Error::Faulted);
        }
        self.at.at.ready()?;
        if self.at.at.socket {
            return Err(Error::SocketOpen);
        }
        if !(9600..=4_500_000).contains(&baud) || self.at.at.io.uart.validate_baud(baud).is_err() {
            return Err(Error::InvalidInput);
        }
        self.at.busy = true;
        let result = async {
            let mut cmd = Command::new(b"AT+UART_CUR=");
            write!(cmd, "{baud},8,1,0,0").map_err(|_| Error::InvalidInput)?;
            self.at.at.io.pause_rx();
            let start = self.at.at.io.now_ms();
            self.at.put(cmd.bytes(), start, 2000).await?;
            self.at.put(b"\r\n", start, 2000).await?;
            while !self.at.at.io.tx_idle() {
                self.at.at.deadline(start, 2000)?;
                self.at.delay.delay_us(100).await;
            }
            // Firmware revisions may emit OK before or after changing baud.
            // No payload is live here; discard either and probe the new rate.
            self.at.delay.delay_ms(100).await;
            let actual = loop {
                match self.at.at.io.switch_baud(baud) {
                    Ok(actual) => break actual,
                    Err(nb::Error::WouldBlock) => {
                        self.at.at.deadline(start, 2000)?;
                        self.at.delay.delay_us(100).await;
                    }
                    Err(nb::Error::Other(e)) => return Err(Error::Transport(e)),
                }
            };
            self.at.at.pending = None;
            self.at.command(b"AT", 2000, |_| Ok(())).await?;
            let mut verified = false;
            self.at
                .command(b"AT+UART_CUR?", 2000, |line| {
                    if let Some(fields) = line.strip_prefix(b"+UART_CUR:") {
                        let mut parts = fields.split(|&b| b == b',');
                        let reported = parts.next().and_then(number).ok_or(Error::Malformed)?;
                        let reported = u32::try_from(reported).map_err(|_| Error::Malformed)?;
                        if u64::from(reported.abs_diff(baud)) * 100 > u64::from(baud) * 2
                            || parts.next() != Some(b"8".as_slice())
                            || parts.next() != Some(b"1".as_slice())
                            || parts.next() != Some(b"0".as_slice())
                            || parts.next() != Some(b"0".as_slice())
                            || parts.next().is_some()
                        {
                            return Err(Error::Malformed);
                        }
                        verified = true;
                    }
                    Ok(())
                })
                .await?;
            if !verified {
                return Err(Error::Malformed);
            }
            Ok(actual)
        }
        .await;
        // Every failure after transmission leaves the link configuration
        // uncertain, including an explicit AT ERROR during verification.
        if result.is_err() {
            self.at.at.faulted = true;
            self.at.at.initialized = false;
        }
        self.at.busy = false;
        result
    }
    /// Receiver counters, captured under the global critical section.
    pub fn rx_stats(&self) -> RxStats {
        critical_section::with(|cs| RX.borrow(cs).borrow().stats)
    }
    /// Whether protocol/transport error or cancellation requires reset.
    pub fn is_faulted(&self) -> bool {
        self.at.is_faulted()
    }
    /// True if passive receive was negotiated; false on stock AT 1.6.2.
    pub fn uses_passive_receive(&self) -> bool {
        self.at.uses_passive_receive()
    }
}
// Keep the private transport private. Forward only cooperative public operations.
impl<D: DelayNs> AsyncMaixDockWifi<'_, '_, D> {
    /// Configure volatile station/single-socket settings.
    pub async fn initialize(&mut self) -> Result<(), Error<uart::Error>> {
        self.at.initialize().await
    }
    /// Report firmware lines; callback must remain short.
    pub async fn firmware(&mut self, f: impl FnMut(&[u8])) -> Result<(), Error<uart::Error>> {
        self.at.firmware(f).await
    }
    /// Scan 2.4 GHz access points without retaining identifiers.
    pub async fn scan(&mut self, f: impl FnMut(AccessPoint)) -> Result<usize, Error<uart::Error>> {
        self.at.scan(f).await
    }
    /// Join without saving credentials to ESP flash.
    pub async fn join(&mut self, ssid: &str, password: &str) -> Result<(), Error<uart::Error>> {
        self.at.join(ssid, password).await
    }
    /// Disconnect Wi-Fi. Close the TCP socket first.
    pub async fn disconnect(&mut self) -> Result<(), Error<uart::Error>> {
        self.at.disconnect().await
    }
    /// Query current IPv4 station configuration.
    pub async fn station_info(&mut self) -> Result<StationInfo, Error<uart::Error>> {
        self.at.station_info().await
    }
    /// Resolve an IPv4 host via the ESP.
    pub async fn resolve(&mut self, host: &str) -> Result<[u8; 4], Error<uart::Error>> {
        self.at.resolve(host).await
    }
    /// Open the one offloaded TCP connection.
    pub async fn tcp_connect(&mut self, host: &str, port: u16) -> Result<(), Error<uart::Error>> {
        self.at.tcp_connect(host, port).await
    }
    /// Send at most 2048 bytes, returning the accepted byte count.
    pub async fn tcp_send(&mut self, data: &[u8]) -> Result<usize, Error<uart::Error>> {
        self.at.tcp_send(data).await
    }
    /// Receive available data, WouldBlock if empty/open, zero on drained EOF.
    pub async fn tcp_receive(&mut self, out: &mut [u8]) -> Result<usize, Error<uart::Error>> {
        self.at.tcp_receive(out).await
    }
    /// Close and discard buffered payload.
    pub async fn tcp_close(&mut self) -> Result<(), Error<uart::Error>> {
        self.at.tcp_close().await
    }
}
impl<D> Drop for AsyncMaixDockWifi<'_, '_, D> {
    fn drop(&mut self) {
        let _ = self.enable.set_low();
    }
}

impl<E: fmt::Debug> fmt::Display for Error<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ESP AT socket: {self:?}")
    }
}
impl<E: fmt::Debug> core::error::Error for Error<E> {}
impl<E: fmt::Debug> embedded_io_async::Error for Error<E> {
    fn kind(&self) -> embedded_io_async::ErrorKind {
        use embedded_io_async::ErrorKind;
        match self {
            Self::Timeout => ErrorKind::TimedOut,
            Self::InvalidInput => ErrorKind::InvalidInput,
            Self::NoSocket => ErrorKind::NotConnected,
            _ => ErrorKind::Other,
        }
    }
}
impl<T: Transport, D> embedded_io_async::ErrorType for AsyncEspAt<T, D>
where
    T::Error: fmt::Debug,
{
    type Error = Error<T::Error>;
}
impl<T: Transport, D: DelayNs> embedded_io_async::Read for AsyncEspAt<T, D>
where
    T::Error: fmt::Debug,
{
    async fn read(&mut self, out: &mut [u8]) -> Result<usize, Self::Error> {
        loop {
            match self.tcp_receive(out).await {
                Err(Error::WouldBlock) => self.delay.delay_ms(1).await,
                result => return result,
            }
        }
    }
}
impl<T: Transport, D: DelayNs> embedded_io_async::Write for AsyncEspAt<T, D>
where
    T::Error: fmt::Debug,
{
    async fn write(&mut self, data: &[u8]) -> Result<usize, Self::Error> {
        self.tcp_send(data).await
    }
    async fn flush(&mut self) -> Result<(), Self::Error> {
        // SEND OK has already completed before write returns. This is not a
        // peer acknowledgement, and there is no additional local staging.
        if self.is_faulted() {
            Err(Error::Faulted)
        } else {
            Ok(())
        }
    }
}
impl<D> embedded_io_async::ErrorType for AsyncMaixDockWifi<'_, '_, D> {
    type Error = Error<uart::Error>;
}
impl<D: DelayNs> embedded_io_async::Read for AsyncMaixDockWifi<'_, '_, D> {
    async fn read(&mut self, out: &mut [u8]) -> Result<usize, Self::Error> {
        embedded_io_async::Read::read(&mut self.at, out).await
    }
}
impl<D: DelayNs> embedded_io_async::Write for AsyncMaixDockWifi<'_, '_, D> {
    async fn write(&mut self, data: &[u8]) -> Result<usize, Self::Error> {
        embedded_io_async::Write::write(&mut self.at, data).await
    }
    async fn flush(&mut self) -> Result<(), Self::Error> {
        embedded_io_async::Write::flush(&mut self.at).await
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };
    use std::{collections::VecDeque, sync::Arc, task::Wake, vec::Vec};
    struct Noop;
    impl Wake for Noop {
        fn wake(self: Arc<Self>) {}
    }
    fn run<F: Future>(f: F) -> F::Output {
        let w = Waker::from(Arc::new(Noop));
        let mut cx = Context::from_waker(&w);
        let mut f = pin!(f);
        for _ in 0..100_000 {
            if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
        panic!("future did not complete");
    }
    struct Delay;
    impl DelayNs for Delay {
        async fn delay_ns(&mut self, _: u32) {
            let mut yielded = false;
            core::future::poll_fn(|cx| {
                if yielded {
                    Poll::Ready(())
                } else {
                    yielded = true;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            })
            .await
        }
    }
    struct Mock {
        rx: VecDeque<u8>,
        tx: Vec<u8>,
        ticks: u64,
        slow: bool,
        error: bool,
    }
    impl Mock {
        fn new(bytes: &[u8]) -> Self {
            Self {
                rx: bytes.iter().copied().collect(),
                tx: Vec::new(),
                ticks: 0,
                slow: false,
                error: false,
            }
        }
    }
    impl Transport for Mock {
        type Error = u8;
        fn now_ms(&self) -> u64 {
            self.ticks
        }
        fn read(&mut self) -> nb::Result<u8, u8> {
            self.ticks += 1;
            if self.error {
                return Err(nb::Error::Other(7));
            }
            if self.slow && self.ticks % 3 == 0 {
                return Err(nb::Error::WouldBlock);
            }
            self.rx.pop_front().ok_or(nb::Error::WouldBlock)
        }
        fn write(&mut self, b: u8) -> nb::Result<(), u8> {
            self.ticks += 1;
            if self.slow && self.ticks % 4 == 0 {
                return Err(nb::Error::WouldBlock);
            }
            self.tx.push(b);
            Ok(())
        }
    }
    fn connected(bytes: &[u8], passive: bool) -> AsyncEspAt<Mock, Delay> {
        let mut at = AsyncEspAt::new(Mock::new(bytes), Delay);
        at.at.initialized = true;
        at.at.socket = true;
        at.at.open = true;
        at.at.passive = passive;
        at
    }
    #[test]
    fn active_binary_frames_interleave_with_send_and_close_without_tokens() {
        let payload = b"\r\nOK\r\nERROR\0>";
        let mut response = std::format!("OK\r\n>\r\n+IPD,{}:", payload.len()).into_bytes();
        response.extend(payload);
        response.extend(b"\r\nSEND OK\r\nCLOSED\r\n");
        let mut at = connected(&response, false);
        at.at.io.slow = true;
        assert_eq!(run(at.tcp_send(b"abc")), Ok(3));
        let mut out = [0; 64];
        let n = run(at.tcp_receive(&mut out)).unwrap();
        assert_eq!(&out[..n], payload);
        assert_eq!(run(embedded_io_async::Read::read(&mut at, &mut out)), Ok(0));
        assert!(!at.is_faulted());
        assert_eq!(at.at.io.tx, b"AT+CIPSEND=3\r\nabc");
    }
    #[test]
    fn passive_headers_payload_eof_and_delayed_bytes() {
        for (separator, end) in [(b':', b','), (b',', b':')] {
            let payload = b"\0ERROR\r\n>";
            let mut response =
                std::format!("+CIPRECVLEN:{}\r\nOK\r\n+CIPRECVDATA", payload.len()).into_bytes();
            response.push(separator);
            response.extend(std::format!("{}", payload.len()).bytes());
            response.push(end);
            response.extend(payload);
            response.extend(b"\r\nCLOSED\r\nOK\r\n+CIPRECVLEN:0\r\nOK\r\n");
            let mut at = connected(&response, true);
            at.at.io.slow = true;
            let mut out = [0; 32];
            let n = run(at.tcp_receive(&mut out)).unwrap();
            assert_eq!(&out[..n], payload);
            assert_eq!(run(at.tcp_receive(&mut out)), Ok(0));
        }
    }
    #[test]
    fn initialization_fallback_and_escaped_volatile_credentials() {
        let mut at = AsyncEspAt::new(
            Mock::new(b"OK\r\nOK\r\nOK\r\nOK\r\nOK\r\nOK\r\nOK\r\nERROR\r\nOK\r\n"),
            Delay,
        );
        run(at.initialize()).unwrap();
        assert!(!at.uses_passive_receive());
        run(at.join("a\"b", "c\\d")).unwrap();
        let tx = std::string::String::from_utf8(at.at.io.tx.clone()).unwrap();
        assert!(tx.contains("AT+CWJAP_CUR=\"a\\\"b\",\"c\\\\d\"\r\n"));
        assert!(!tx.contains("_DEF"));
        assert_eq!(run(at.join("bad\nAT", "pw")), Err(Error::InvalidInput));
    }
    #[test]
    fn cancellation_and_forgetting_poison_before_any_new_command() {
        for forget in [false, true] {
            let mut at = AsyncEspAt::new(Mock::new(b"partial"), Delay);
            let w = Waker::from(Arc::new(Noop));
            let mut cx = Context::from_waker(&w);
            let mut operation = std::boxed::Box::pin(at.firmware(|_| {}));
            assert!(operation.as_mut().poll(&mut cx).is_pending());
            if forget {
                core::mem::forget(operation);
            } else {
                drop(operation);
            }
            assert!(at.is_faulted());
            let sent = at.at.io.tx.len();
            assert_eq!(run(at.initialize()), Err(Error::Faulted));
            assert_eq!(at.at.io.tx.len(), sent);
        }
    }
    #[test]
    fn timeout_malformed_transport_and_overflow_poison_sessions() {
        let mut at = AsyncEspAt::new(Mock::new(b""), Delay);
        assert_eq!(run(at.firmware(|_| {})), Err(Error::Timeout));
        assert!(at.is_faulted());
        let mut at = connected(b"+IPD,99999:", false);
        let mut out = [0; 8];
        assert_eq!(run(at.tcp_receive(&mut out)), Err(Error::Overflow));
        assert!(at.is_faulted());
        let mut at = connected(b"+IPD,x:", false);
        assert_eq!(run(at.tcp_receive(&mut out)), Err(Error::Malformed));
        assert!(at.is_faulted());
        let mut at = connected(b"", false);
        at.at.io.error = true;
        assert_eq!(run(at.tcp_receive(&mut out)), Err(Error::Transport(7)));
        assert!(at.is_faulted());
    }
    #[test]
    fn embedded_io_write_handles_partial_chunks_and_empty_read_is_immediate() {
        let mut at = connected(b"OK\r\n>\r\nSEND OK\r\nOK\r\n>\r\nSEND OK\r\n", false);
        run(embedded_io_async::Write::write_all(&mut at, &[0x5a; 2051])).unwrap();
        assert!(at.at.io.tx.starts_with(b"AT+CIPSEND=2048\r\n"));
        assert!(at.at.io.tx.ends_with(b"AT+CIPSEND=3\r\nZZZ"));
        assert_eq!(run(embedded_io_async::Read::read(&mut at, &mut [])), Ok(0));
    }
}
