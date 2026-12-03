//! Rust-only K210 ROM UART uploader and SRAM flash writer client.
use clap::{Parser, Subcommand};
use directories::ProjectDirs;
use indicatif::{ProgressBar, ProgressStyle};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const SRAM: u64 = 0x8000_0000;
const SRAM_END: u64 = 0x8048_0000;
const BUNDLED_FLASH_LOADER: &[u8] = include_bytes!("../assets/maix_dock_flash_loader.elf");

#[derive(Parser)]
#[command(about = "K210 Maix Dock flash and reset tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage the saved serial port.
    Port {
        #[command(subcommand)]
        action: PortAction,
    },
    /// Cargo target runner: upload the ELF passed by `cargo run` to SRAM.
    CargoRunner { firmware: std::path::PathBuf },
    /// Upload an ELF to SRAM and run it without accessing SPI flash.
    Sram {
        #[arg(long)]
        port: Option<String>,
        #[arg(long)]
        firmware: std::path::PathBuf,
        /// UART text that confirms the uploaded application reached readiness.
        #[arg(long, default_value = "READY echo:")]
        expect: String,
        /// Send this text plus CR/LF after readiness and verify its echo.
        #[arg(long)]
        echo: Option<String>,
        /// The board is already in ROM ISP mode; do not drive reset lines.
        #[arg(long)]
        manual_isp: bool,
    },
    /// Upload an SRAM flasher and program a bootable ELF to SPI flash.
    Flash {
        #[arg(long)]
        port: Option<String>,
        #[arg(long)]
        firmware: std::path::PathBuf,
        /// Append a Maix Dock XIP ELF after the ROM-loaded first stage.
        #[arg(long)]
        xip_app: Option<std::path::PathBuf>,
        /// Override the bundled SRAM flash loader ELF.
        #[arg(long)]
        loader: Option<std::path::PathBuf>,
        /// UART marker expected after reset into the newly flashed firmware.
        #[arg(long)]
        expect: Option<String>,
        /// The board is already in ROM ISP mode; do not drive reset lines.
        #[arg(long)]
        manual_isp: bool,
    },
    /// Reset a running Maix Dock into its installed flash firmware.
    Reset {
        #[arg(long)]
        port: Option<String>,
    },
}

#[derive(Subcommand)]
enum PortAction {
    /// Save the default serial device.
    Set { port: String },
    /// Show the saved serial device.
    Show,
    /// Remove the saved serial device.
    Clear,
}

fn port_file() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let directory = match std::env::var_os("KPROG_CONFIG_DIR") {
        Some(path) => PathBuf::from(path),
        None => ProjectDirs::from("org", "boondocklabs", "kprog")
            .ok_or("could not locate the user config directory")?
            .config_dir()
            .to_path_buf(),
    };
    Ok(directory.join("port"))
}

fn valid_port(port: &str) -> bool {
    !port.is_empty() && !port.chars().any(char::is_whitespace)
}

fn saved_port(path: &Path) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let value = match fs::read_to_string(path) {
        Ok(value) => value,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value = value.trim_end_matches(['\r', '\n']);
    if !valid_port(value) {
        return Err(format!("invalid saved port in {}", path.display()).into());
    }
    Ok(Some(value.to_owned()))
}

fn select_port<'a>(
    explicit: Option<&'a str>,
    environment: Option<&'a str>,
    saved: Option<&'a str>,
) -> Option<&'a str> {
    explicit.or(environment).or(saved)
}

fn persist_port(path: &Path, port: &str) -> Result<(), Box<dyn std::error::Error>> {
    if !valid_port(port) {
        return Err("port must be a nonempty serial device without whitespace".into());
    }
    fs::create_dir_all(path.parent().ok_or("invalid config path")?)?;
    fs::write(path, format!("{port}\n"))?;
    Ok(())
}

fn port_number(choice: &str, count: usize) -> Option<usize> {
    let number = choice.trim().parse::<usize>().ok()?;
    (1..=count).contains(&number).then(|| number - 1)
}

fn prompt_port(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    if !io::stdin().is_terminal() {
        return Err("no port selected and stdin is not interactive; use --port, KPROG_PORT, or `kprog port set DEVICE`".into());
    }
    let mut ports = serialport::available_ports()?;
    let names: HashSet<_> = ports.iter().map(|item| item.port_name.clone()).collect();
    ports.retain(|item| match item.port_name.strip_prefix("/dev/tty.") {
        Some(suffix) => !names.contains(&format!("/dev/cu.{suffix}")),
        None => true,
    });
    ports.sort_by_key(|item| {
        (
            !matches!(item.port_type, serialport::SerialPortType::UsbPort(_)),
            item.port_name.clone(),
        )
    });
    if ports.is_empty() {
        return Err("no serial ports found; connect the board or use --port".into());
    }
    eprintln!("Select a serial port:");
    for (index, item) in ports.iter().enumerate() {
        let detail = match &item.port_type {
            serialport::SerialPortType::UsbPort(usb) => {
                format!(" (USB {:04x}:{:04x})", usb.vid, usb.pid)
            }
            _ => String::new(),
        };
        eprintln!("  {}) {}{}", index + 1, item.port_name, detail);
    }
    loop {
        eprint!("Port [1-{}]: ", ports.len());
        io::stderr().flush()?;
        let mut line = String::new();
        if io::stdin().read_line(&mut line)? == 0 {
            return Err("port selection cancelled".into());
        }
        if let Some(index) = port_number(&line, ports.len()) {
            let selected = ports[index].port_name.clone();
            persist_port(path, &selected)?;
            eprintln!("Saved port: {selected}");
            return Ok(selected);
        }
        eprintln!("Enter a number from 1 to {}.", ports.len());
    }
}

fn resolve_port(explicit: Option<&str>) -> Result<String, Box<dyn std::error::Error>> {
    let environment = std::env::var("KPROG_PORT").ok();
    if let Some(port) = select_port(explicit, environment.as_deref(), None) {
        if valid_port(port) {
            return Ok(port.to_owned());
        }
        return Err("port must be a nonempty serial device without whitespace".into());
    }
    let path = port_file()?;
    match saved_port(&path)? {
        Some(port) => Ok(port),
        None => prompt_port(&path),
    }
}

fn port_action(action: PortAction) -> Result<(), Box<dyn std::error::Error>> {
    let path = port_file()?;
    match action {
        PortAction::Set { port } => {
            persist_port(&path, &port)?;
            println!("Saved port: {port}");
        }
        PortAction::Show => match saved_port(&path)? {
            Some(port) => println!("{port}"),
            None => println!("No port saved"),
        },
        PortAction::Clear => {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            println!("Saved port cleared");
        }
    }
    Ok(())
}

fn bar(len: u64, message: &'static str) -> ProgressBar {
    let bar = ProgressBar::new(len);
    bar.set_style(
        ProgressStyle::with_template("{msg} [{bar:40.cyan/blue}] {bytes}/{total_bytes} ({eta})")
            .expect("fixed progress template")
            .progress_chars("=>-"),
    );
    bar.set_message(message);
    bar
}

fn get<const N: usize>(data: &[u8], offset: usize) -> Result<[u8; N], String> {
    data.get(offset..offset + N)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| "truncated ELF".into())
}
fn u16le(data: &[u8], offset: usize) -> Result<u16, String> {
    Ok(u16::from_le_bytes(get(data, offset)?))
}
fn u32le(data: &[u8], offset: usize) -> Result<u32, String> {
    Ok(u32::from_le_bytes(get(data, offset)?))
}
fn u64le(data: &[u8], offset: usize) -> Result<u64, String> {
    Ok(u64::from_le_bytes(get(data, offset)?))
}

struct LoadSegment<'a> {
    virtual_address: u64,
    physical_address: u64,
    memory_len: u64,
    flags: u32,
    data: &'a [u8],
}

fn load_segments(elf: &[u8], entry: u64) -> Result<Vec<LoadSegment<'_>>, String> {
    if elf.get(..7) != Some(&b"\x7fELF\x02\x01\x01"[..])
        || u16le(elf, 16)? != 2
        || u16le(elf, 18)? != 243
        || u64le(elf, 24)? != entry
    {
        return Err(format!(
            "expected little-endian RV64 executable with entry {entry:#x}"
        ));
    }
    let phoff = usize::try_from(u64le(elf, 32)?).map_err(|_| "invalid headers")?;
    let phsize = usize::from(u16le(elf, 54)?);
    let phnum = usize::from(u16le(elf, 56)?);
    if phsize != 56 || phnum == 0 {
        return Err("invalid program headers".into());
    }
    let mut segments = Vec::new();
    for i in 0..phnum {
        let base = phoff
            .checked_add(i * phsize)
            .ok_or("invalid program headers")?;
        if u32le(elf, base)? != 1 {
            continue;
        }
        let flags = u32le(elf, base + 4)?;
        let file_offset = usize::try_from(u64le(elf, base + 8)?).map_err(|_| "invalid segment")?;
        let vaddr = u64le(elf, base + 16)?;
        let paddr = u64le(elf, base + 24)?;
        let file_len = usize::try_from(u64le(elf, base + 32)?).map_err(|_| "invalid segment")?;
        let mem_len = u64le(elf, base + 40)?;
        if file_len == 0 {
            continue;
        }
        if file_len as u64 > mem_len {
            return Err("ELF segment file size exceeds its memory size".into());
        }
        let data = elf
            .get(file_offset..file_offset.checked_add(file_len).ok_or("invalid segment")?)
            .ok_or("truncated segment")?;
        segments.push(LoadSegment {
            virtual_address: vaddr,
            physical_address: paddr,
            memory_len: mem_len,
            flags,
            data,
        });
    }
    Ok(segments)
}

fn elf_payload(elf: &[u8]) -> Result<Vec<u8>, String> {
    let mut segments = Vec::new();
    for segment in load_segments(elf, SRAM)? {
        let paddr = segment.physical_address;
        if segment.virtual_address != paddr
            || paddr < SRAM
            || paddr
                .checked_add(segment.memory_len)
                .is_none_or(|end| end > SRAM_END)
        {
            return Err("file-backed segment outside main SRAM".into());
        }
        segments.push(((paddr - SRAM) as usize, segment.data, segment.flags));
    }
    if !segments
        .iter()
        .any(|(start, _, flags)| *start == 0 && flags & 1 != 0)
    {
        return Err("missing executable entry segment".into());
    }
    let len = segments
        .iter()
        .map(|(start, data, _)| start + data.len())
        .max()
        .ok_or("no load segments")?;
    let mut image = vec![0; len];
    let mut occupied = vec![false; len];
    for (start, data, _) in segments {
        if occupied[start..start + data.len()].iter().any(|&b| b) {
            return Err("overlapping load segments".into());
        }
        image[start..start + data.len()].copy_from_slice(data);
        occupied[start..start + data.len()].fill(true);
    }
    Ok(image)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut state = !0u32;
    for &byte in bytes {
        state ^= u32::from(byte);
        for _ in 0..8 {
            state = (state >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(state & 1));
        }
    }
    !state
}

fn boot_image(payload: &[u8]) -> Vec<u8> {
    let mut image = Vec::with_capacity(payload.len() + 37);
    image.push(2); // unencrypted DIO boot, as in Kendryte's ROM image format
    image.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    image.extend_from_slice(payload);
    image.extend_from_slice(&Sha256::digest(&image));
    image
}

fn append_xip_app(image: &mut Vec<u8>, elf: &[u8]) -> Result<(), String> {
    const FLASH_BASE: u64 = 0x5400_0000;
    const HEADER_OFFSET: usize = 0x300;
    const ENTRY: u64 = FLASH_BASE + HEADER_OFFSET as u64 + 16;
    const DATA_START: u64 = 0x8001_0000;
    const LIMIT: u64 = FLASH_BASE + 0x480000;

    if image.len() > HEADER_OFFSET {
        return Err("ROM boot image exceeds the XIP first-stage slot".into());
    }
    let segments = load_segments(elf, ENTRY)?;
    let [code, data] = segments.as_slice() else {
        return Err("expected one XIP code segment and one SRAM data segment".into());
    };
    let code_end = ENTRY
        .checked_add(code.data.len() as u64)
        .ok_or("XIP code overflow")?;
    let data_end = data
        .physical_address
        .checked_add(data.data.len() as u64)
        .ok_or("XIP data overflow")?;
    if code.virtual_address != ENTRY
        || code.physical_address != ENTRY
        || code.flags != 5
        || code.memory_len != code.data.len() as u64
        || data.virtual_address != DATA_START
        || data.flags != 6
        || data.physical_address < code_end
        || data.physical_address % 4 != 0
        || data_end > LIMIT
        || DATA_START
            .checked_add(data.memory_len)
            .is_none_or(|end| end > SRAM + 0x470000)
        || code.data.len() % 4 != 0
        || data.data.len() % 4 != 0
    {
        return Err("ELF does not match the Maix Dock XIP linker layout".into());
    }
    let data_offset = (data.physical_address - FLASH_BASE) as usize;
    image.resize(HEADER_OFFSET, 0xff);
    image.extend_from_slice(b"KXIP");
    image.extend_from_slice(&(data_offset as u32).to_le_bytes());
    image.extend_from_slice(&(data.data.len() as u32).to_le_bytes());
    image.extend_from_slice(&[0; 4]);
    for segment in [code, data] {
        image.resize((segment.physical_address - FLASH_BASE) as usize, 0xff);
        for word in segment.data.as_chunks::<4>().0 {
            image.extend(word.iter().rev().copied());
        }
    }
    Ok(())
}

fn read_exact_until(
    port: &mut dyn serialport::SerialPort,
    out: &mut [u8],
    timeout: Duration,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut done = 0;
    while done < out.len() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "serial reply timeout",
            ));
        }
        match port.read(&mut out[done..]) {
            Ok(0) => {}
            Err(ref e) if e.kind() == io::ErrorKind::TimedOut => {}
            Ok(n) => done += n,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_loader_reply(
    port: &mut dyn serialport::SerialPort,
    out: &mut [u8],
    timeout: Duration,
) -> io::Result<()> {
    read_exact_until(port, &mut out[..1], timeout)?;
    if out[0] == b'F' {
        let mut tail = [0; 3];
        read_exact_until(port, &mut tail, Duration::from_secs(2))?;
        if &tail == b"AIL" {
            let mut detail = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline && detail.len() < 128 {
                let mut byte = [0];
                match port.read(&mut byte) {
                    Ok(1) if byte[0] == b'\n' => break,
                    Ok(1) => detail.push(byte[0]),
                    Ok(_) => {}
                    Err(ref error) if error.kind() == io::ErrorKind::TimedOut => {}
                    Err(error) => return Err(error),
                }
            }
            return Err(io::Error::other(format!(
                "SRAM loader reported:{}",
                String::from_utf8_lossy(&detail)
            )));
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid loader reply",
        ));
    }
    read_exact_until(port, &mut out[1..], timeout)
}

fn slip_encode(payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() * 2 + 2);
    frame.push(0xc0);
    for &byte in payload {
        match byte {
            0xc0 => frame.extend_from_slice(&[0xdb, 0xdc]),
            0xdb => frame.extend_from_slice(&[0xdb, 0xdd]),
            _ => frame.push(byte),
        }
    }
    frame.push(0xc0);
    frame
}

fn slip_send(port: &mut dyn serialport::SerialPort, payload: &[u8]) -> io::Result<()> {
    port.write_all(&slip_encode(payload))?;
    port.flush()
}

fn slip_recv(port: &mut dyn serialport::SerialPort) -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    let mut started = false;
    let mut escape = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "ROM reply timeout"));
        }
        let mut byte = [0];
        match port.read(&mut byte) {
            Ok(0) => continue,
            Err(ref e) if e.kind() == io::ErrorKind::TimedOut => continue,
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        if byte[0] == 0xc0 {
            if started && !frame.is_empty() {
                return Ok(frame);
            }
            started = true;
            continue;
        }
        if !started {
            continue;
        }
        let value = if escape {
            escape = false;
            match byte[0] {
                0xdc => 0xc0,
                0xdd => 0xdb,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "bad SLIP escape",
                    ))
                }
            }
        } else if byte[0] == 0xdb {
            escape = true;
            continue;
        } else {
            byte[0]
        };
        frame.push(value);
        if frame.len() > 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversized ROM reply",
            ));
        }
    }
}

fn rom_command(port: &mut dyn serialport::SerialPort, opcode: u16, body: &[u8]) -> io::Result<()> {
    let mut packet = Vec::with_capacity(8 + body.len());
    packet.extend_from_slice(&opcode.to_le_bytes());
    packet.extend_from_slice(&0u16.to_le_bytes());
    packet.extend_from_slice(&crc32(body).to_le_bytes());
    packet.extend_from_slice(body);
    slip_send(port, &packet)?;
    let reply = slip_recv(port)?;
    if reply.get(..2) == Some(&[opcode as u8, 0xe0][..]) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ROM rejected {opcode:#x}: {reply:02x?}"),
        ))
    }
}

fn rom_greeting(port: &mut dyn serialport::SerialPort) -> io::Result<()> {
    // ROM ISP NOP uses a fixed 13-byte request with a zero checksum.
    let mut request = [0u8; 13];
    request[0] = 0xc2;
    slip_send(port, &request)?;
    let reply = slip_recv(port)?;
    if reply.get(..2) == Some(&[0xc2, 0xe0][..]) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ROM ISP greeting failed: {reply:02x?}"),
        ))
    }
}

fn dock_reset(port: &mut dyn serialport::SerialPort, isp: bool) -> io::Result<()> {
    port.write_data_terminal_ready(false)?;
    port.write_request_to_send(false)?;
    std::thread::sleep(Duration::from_millis(100));
    port.write_data_terminal_ready(false)?;
    port.write_request_to_send(true)?;
    std::thread::sleep(Duration::from_millis(100));
    port.write_request_to_send(false)?;
    port.write_data_terminal_ready(isp)?;
    std::thread::sleep(Duration::from_millis(100));
    Ok(())
}

fn wait_banner(port: &mut dyn serialport::SerialPort) -> io::Result<()> {
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let mut byte = [0];
        match port.read(&mut byte) {
            Ok(1) => {
                seen.push(byte[0]);
                if seen.ends_with(b"K210FL1\n") {
                    return Ok(());
                }
                if seen.len() > 128 {
                    seen.remove(0);
                }
            }
            Ok(_) => {}
            Err(ref e) if e.kind() == io::ErrorKind::TimedOut => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "SRAM loader did not start",
    ))
}

fn rom_upload(
    port: &mut dyn serialport::SerialPort,
    payload: &[u8],
    manual_isp: bool,
) -> io::Result<()> {
    let attempts = if manual_isp { 1 } else { 5 };
    let mut greeted = false;
    for _ in 0..attempts {
        if !manual_isp {
            dock_reset(port, true)?;
        }
        port.clear(serialport::ClearBuffer::Input)?;
        if rom_greeting(port).is_ok() {
            greeted = true;
            break;
        }
    }
    if !greeted {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "ROM ISP greeting failed after reset attempts",
        ));
    }
    let upload = bar(payload.len() as u64, "SRAM upload");
    for (i, chunk) in payload.chunks(1024).enumerate() {
        let mut body = Vec::with_capacity(8 + chunk.len());
        body.extend_from_slice(&(SRAM as u32 + (i * 1024) as u32).to_le_bytes());
        body.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
        body.extend_from_slice(chunk);
        rom_command(port, 0xc3, &body)?;
        upload.inc(chunk.len() as u64);
    }
    upload.finish_and_clear();
    let mut boot = Vec::from((SRAM as u32).to_le_bytes());
    boot.extend_from_slice(&0u32.to_le_bytes());
    let mut packet = Vec::new();
    packet.extend_from_slice(&0xc5u16.to_le_bytes());
    packet.extend_from_slice(&0u16.to_le_bytes());
    packet.extend_from_slice(&crc32(&boot).to_le_bytes());
    packet.extend_from_slice(&boot);
    slip_send(port, &packet)
}

fn run_sram(
    port_name: &str,
    firmware: &Path,
    expect: &str,
    echo: Option<&str>,
    manual_isp: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if expect.is_empty() {
        return Err("expected UART text must not be empty".into());
    }
    let payload = elf_payload(&fs::read(firmware)?)?;
    let mut port = serialport::new(port_name, 115_200)
        .timeout(Duration::from_millis(100))
        .open()?;
    rom_upload(&mut *port, &payload, manual_isp)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut transcript = Vec::new();
    while Instant::now() < deadline {
        let mut bytes = [0; 256];
        match port.read(&mut bytes) {
            Ok(0) => {}
            Ok(count) => {
                print!("{}", String::from_utf8_lossy(&bytes[..count]));
                io::stdout().flush()?;
                transcript.extend_from_slice(&bytes[..count]);
                if transcript
                    .windows(expect.len())
                    .any(|part| part == expect.as_bytes())
                {
                    if let Some(text) = echo {
                        let message = format!("{text}\r\n");
                        port.write_all(message.as_bytes())?;
                        let deadline = Instant::now() + Duration::from_secs(5);
                        let mut received = Vec::new();
                        let mut echoed = false;
                        while Instant::now() < deadline {
                            let mut chunk = [0; 64];
                            match port.read(&mut chunk) {
                                Ok(n) if n > 0 => {
                                    received.extend_from_slice(&chunk[..n]);
                                    if received
                                        .windows(message.len())
                                        .any(|part| part == message.as_bytes())
                                    {
                                        echoed = true;
                                        break;
                                    }
                                }
                                Ok(_) => {}
                                Err(ref error) if error.kind() == io::ErrorKind::TimedOut => {}
                                Err(error) => return Err(error.into()),
                            }
                        }
                        if !echoed {
                            return Err("SRAM application did not echo host data".into());
                        }
                        println!("\nUART echo verified: {text}");
                    }
                    println!("\nSRAM upload verified; no flash commands sent.");
                    return Ok(());
                }
                if transcript.len() > 16 * 1024 {
                    transcript.drain(..transcript.len() - 16 * 1024);
                }
            }
            Err(ref error) if error.kind() == io::ErrorKind::TimedOut => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(format!("uploaded firmware did not emit {expect:?} within 20 seconds").into())
}

fn run(
    port_name: &str,
    firmware: &Path,
    xip_app: Option<&Path>,
    loader: Option<&Path>,
    expect: Option<&str>,
    manual_isp: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    if manual_isp && expect.is_some() {
        return Err("--expect requires automatic reset into flash boot".into());
    }
    if expect == Some("") {
        return Err("--expect must not be empty".into());
    }
    let payload = elf_payload(&fs::read(firmware)?)?;
    let loader_bytes = match loader {
        Some(path) => fs::read(path)?,
        None => BUNDLED_FLASH_LOADER.to_vec(),
    };
    let stub = elf_payload(&loader_bytes)?;
    if stub.len() > 0x480000 - 0x10000 || payload.len() > 0x480000 - 37 {
        return Err("firmware or loader exceeds SRAM boot limit".into());
    }
    let mut image = boot_image(&payload);
    if let Some(path) = xip_app {
        append_xip_app(&mut image, &fs::read(path)?)?;
    }
    let checksum = crc32(&image);
    println!(
        "Firmware: {} bytes; flash image: {} bytes",
        payload.len(),
        image.len()
    );
    let mut port = serialport::new(port_name, 115_200)
        .timeout(Duration::from_millis(100))
        .open()?;
    rom_upload(&mut *port, &stub, manual_isp)?;
    wait_banner(&mut *port)?;
    let mut header = Vec::from(b"KFL1".as_slice());
    header.extend_from_slice(&(image.len() as u32).to_le_bytes());
    header.extend_from_slice(&checksum.to_le_bytes());
    header.extend_from_slice(&0u32.to_le_bytes());
    port.write_all(&header)?;
    let mut reply = [0; 6];
    read_loader_reply(&mut *port, &mut reply[..5], Duration::from_secs(3))?;
    if &reply[..5] != b"READY" {
        return Err("SRAM loader rejected image size".into());
    }
    let erase = ProgressBar::new_spinner();
    erase.set_message("Erasing flash sectors");
    erase.enable_steady_tick(Duration::from_millis(100));
    read_loader_reply(&mut *port, &mut reply, Duration::from_secs(180))?;
    erase.finish_and_clear();
    if &reply != b"ERASED" {
        return Err("flash erase failed".into());
    }
    let program = bar(image.len() as u64, "Programming");
    for (i, chunk) in image.chunks(1024).enumerate() {
        port.write_all(&(chunk.len() as u16).to_le_bytes())?;
        port.write_all(&crc32(chunk).to_le_bytes())?;
        port.write_all(chunk)?;
        read_loader_reply(&mut *port, &mut reply[..1], Duration::from_secs(10))?;
        if reply[0] != b'K' {
            return Err(format!("flash program failed at chunk {i}").into());
        }
        program.inc(chunk.len() as u64);
    }
    program.finish_and_clear();
    let mut final_reply = [0; 8];
    read_loader_reply(&mut *port, &mut final_reply, Duration::from_secs(30))?;
    if &final_reply[..4] != b"PASS" || u32::from_le_bytes(final_reply[4..].try_into()?) != checksum
    {
        return Err("flash read-back checksum failed".into());
    }
    println!("Flash programmed and read-back verified.");
    if !manual_isp {
        dock_reset(&mut *port, false)?;
        println!("Reset into flash boot.");
        if let Some(marker) = expect {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut transcript = Vec::new();
            while Instant::now() < deadline {
                let mut bytes = [0; 256];
                match port.read(&mut bytes) {
                    Ok(0) => {}
                    Ok(count) => {
                        print!("{}", String::from_utf8_lossy(&bytes[..count]));
                        io::stdout().flush()?;
                        transcript.extend_from_slice(&bytes[..count]);
                        if transcript
                            .windows(marker.len())
                            .any(|part| part == marker.as_bytes())
                        {
                            println!("\nFlash boot verified.");
                            return Ok(());
                        }
                        if transcript.len() > 16 * 1024 {
                            transcript.drain(..transcript.len() - 16 * 1024);
                        }
                    }
                    Err(ref error) if error.kind() == io::ErrorKind::TimedOut => {}
                    Err(error) => return Err(error.into()),
                }
            }
            return Err(
                format!("flash was verified, but boot marker {marker:?} was not seen").into(),
            );
        }
    }
    Ok(())
}

fn main() {
    let result = match Cli::parse().command {
        Command::Port { action } => port_action(action),
        Command::CargoRunner { firmware } => (|| -> Result<(), Box<dyn std::error::Error>> {
            let port = resolve_port(None)?;
            let expect = std::env::var("KPROG_EXPECT").unwrap_or_else(|_| "READY echo:".into());
            let echo = std::env::var("KPROG_ECHO").ok();
            let manual_isp = std::env::var("KPROG_MANUAL_ISP").is_ok_and(|value| value == "1");
            run_sram(&port, &firmware, &expect, echo.as_deref(), manual_isp)
        })(),
        Command::Sram {
            port,
            firmware,
            expect,
            echo,
            manual_isp,
        } => (|| -> Result<(), Box<dyn std::error::Error>> {
            let port = resolve_port(port.as_deref())?;
            run_sram(&port, &firmware, &expect, echo.as_deref(), manual_isp)
        })(),
        Command::Flash {
            port,
            firmware,
            xip_app,
            loader,
            expect,
            manual_isp,
        } => (|| -> Result<(), Box<dyn std::error::Error>> {
            let port = resolve_port(port.as_deref())?;
            run(
                &port,
                &firmware,
                xip_app.as_deref(),
                loader.as_deref(),
                expect.as_deref(),
                manual_isp,
            )
        })(),
        Command::Reset { port } => (|| -> Result<(), Box<dyn std::error::Error>> {
            let port = resolve_port(port.as_deref())?;
            let mut device = serialport::new(&port, 115_200)
                .timeout(Duration::from_millis(100))
                .open()?;
            dock_reset(&mut *device, false)?;
            println!("Reset target into flash boot.");
            Ok(())
        })(),
    };
    if let Err(error) = result {
        eprintln!("kprog failed: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn port_priority_and_choice() {
        assert_eq!(
            select_port(Some("explicit"), Some("env"), Some("saved")),
            Some("explicit")
        );
        assert_eq!(select_port(None, Some("env"), Some("saved")), Some("env"));
        assert_eq!(select_port(None, None, Some("saved")), Some("saved"));
        assert_eq!(port_number("2\n", 3), Some(1));
        assert_eq!(port_number("0", 3), None);
        assert_eq!(port_number("4", 3), None);
    }

    #[test]
    fn saved_port_round_trip() {
        let path = std::env::temp_dir()
            .join(format!(
                "kprog-port-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ))
            .join("port");
        assert_eq!(saved_port(&path).unwrap(), None);
        persist_port(&path, "/dev/cu.test").unwrap();
        assert_eq!(saved_port(&path).unwrap().as_deref(), Some("/dev/cu.test"));
        assert!(persist_port(&path, "bad\nport").is_err());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn crc_and_rom_image() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let image = boot_image(b"abc");
        assert_eq!(&image[..5], &[2, 3, 0, 0, 0]);
        assert_eq!(&image[5..8], b"abc");
        assert_eq!(&image[8..], &Sha256::digest(&image[..8])[..]);
    }

    #[test]
    fn bundled_flash_loader_is_valid_rv64_firmware() {
        let payload = elf_payload(BUNDLED_FLASH_LOADER).unwrap();
        assert!(payload.len() > 1024);
    }

    #[test]
    fn slip_escapes_delimiters_and_escape_bytes() {
        assert_eq!(
            slip_encode(&[0xc2, 0xc0, 0xdb]),
            [0xc0, 0xc2, 0xdb, 0xdc, 0xdb, 0xdd, 0xc0]
        );
    }

    #[test]
    fn elf_load_segments_and_entry_checks() {
        let mut elf = vec![0u8; 64 + 2 * 56];
        elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        elf[16..18].copy_from_slice(&2u16.to_le_bytes());
        elf[18..20].copy_from_slice(&243u16.to_le_bytes());
        elf[24..32].copy_from_slice(&SRAM.to_le_bytes());
        elf[32..40].copy_from_slice(&64u64.to_le_bytes());
        elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        elf[56..58].copy_from_slice(&2u16.to_le_bytes());
        for (i, (address, bytes, flags)) in [
            (SRAM, b"CODE".as_slice(), 5u32),
            (SRAM + 8, b"DATA".as_slice(), 6u32),
        ]
        .into_iter()
        .enumerate()
        {
            let ph = 64 + i * 56;
            let file_offset = elf.len() as u64;
            elf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes());
            elf[ph + 4..ph + 8].copy_from_slice(&flags.to_le_bytes());
            elf[ph + 8..ph + 16].copy_from_slice(&file_offset.to_le_bytes());
            elf[ph + 16..ph + 24].copy_from_slice(&address.to_le_bytes());
            elf[ph + 24..ph + 32].copy_from_slice(&address.to_le_bytes());
            elf[ph + 32..ph + 40].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            elf[ph + 40..ph + 48].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
            elf.extend_from_slice(bytes);
        }
        assert_eq!(elf_payload(&elf).unwrap(), b"CODE\0\0\0\0DATA");
        elf[24..32].copy_from_slice(&(SRAM + 4).to_le_bytes());
        assert!(elf_payload(&elf).is_err());
    }
}
