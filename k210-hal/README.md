# kendryte-k210

A `no_std`, allocation-free Rust HAL for the Kendryte K210, built on
[`k210-pac`](https://docs.rs/k210-pac/0.2.0/k210_pac/). This experimental release
provides GPIO, serial, SPI, I2C, interrupts/timers, LCD display, GC0328 camera capture, APU audio processing, hardware FFT, KPU convolution, and kmodel v3 inference.

| Module | Support |
| --- | --- |
| `interrupt` | Hart-0 PLIC priorities, thresholds, claim/complete; machine interrupt controls and local masking |
| `timer` | TIMER0–2, all 12 channels; periodic/acknowledged one-shot, polling or IRQ |
| `pwm` | All 12 timer-backed PWM outputs; independent channel duty/frequency, exact endpoints, embedded-hal SetDutyCycle |
| `watchdog` | WDT0/1 feed, reset or interrupt-then-reset, rounded timeouts, IRQ acknowledgement and reset-cause flags |
| `rtc` | Gregorian calendar, coherent reads, leap/century rollovers, tick interrupts and one-shot alarms |
| `clint` | CPU/50 counter, per-hart compare deadlines and software interrupt registers |
| `clock` | Read boot clocks; freeze SYSCTL ownership; optional pre-driver 390 MHz KPU PLL1 preset |
| `io` | Allocate any of 48 FPIOA pads; prevent duplicate pad and GPIOHS channel claims; pulls |
| `gpio` | All 32 GPIOHS channels; direction/mode type states; digital traits and async level/edge waits |
| `flash` | SPI3 CS0 NOR: JEDEC/SFDP, reads, verified page programming and 4 KiB erases; Blocking/async DMA |
| `mmc` | SPI SD v1/v2, SDHC/SDXC and legacy MMC; CRC-checked 512-byte block reads/writes |
| `spi` | SPI0/1 eight-bit masters; four modes, GPIO-CS devices, blocking and async DMA traits |
| `i2c` | I2C0/1/2 seven-bit masters, up to 400 kHz, repeated starts, Blocking or IRQ-driven Async |
| `wifi` | M1W ESP8285: station scan/join, IPv4/DNS, one TCP client; AT 1.6 active / 1.7 passive receive |
| `uart` | UART1/2/3 8N1, fractional baud, Blocking or buffered IRQ Async, split RX/TX |
| `serial` | UARTHS: default blocking/nb and formatted writes; optional interrupt-driven async I/O |
| `aes` | AES-128/192/256 ECB/CBC encrypt/decrypt; Blocking or async output DMA |
| `sha256` | One-shot hardware SHA-256; Blocking or native async input DMA |
| `fft` | 64/128/256/512-point signed complex FFT/IFFT; stage scaling; blocking or async DMA |
| `apu` | I2S0 input, delays, FIRs, gain, downsampling, internal FFT; blocking or async voice/direction DMA |
| `dma` | Exclusive DMAC channels 0/1; typed memory copies, DSP/LCD and async SPI; uncached staging, IRQ completion |
| `yolo` | Sipeed YOLOv2 face decoder; confidence filtering, box clipping and IoU NMS |
| `kmodel` | Validated 8-bit v3 model loading; KPU layers and supported CPU operators |
| `kpu` | 8-bit convolution, pooling, batchnorm/activation, AI SRAM tensors; blocking or IRQ-driven layers |
| `camera` | GC0328 QVGA, I2C2 control, blocking or async DVP frame DMA; LCD preview |
| `lcd` | ST7789 320×240; blocking or async DMA transport; RGB565 images, rotation, graphics canvas |
| `delay` | RV64 machine-cycle busy waits; `embedded-hal` 1.0 `DelayNs` |

SPI2 slave, quad/XIP flash, I2C target/10-bit modes, arbitrary DMA peripheral endpoints, ordinary GPIO, arbitrary PLL
reprogramming, other accelerators, and a general-purpose startup runtime are not implemented yet.
A minimal SRAM startup that can also be loaded by the flash boot ROM, and a direct
trap-entry example, are included for the Maix Dock.

## Blocking DMA memory copies

`dma::Dma::copy` copies equal-length `u8`, `u16`, `u32`, or `u64` slices in
uncached main or AI SRAM. It rejects overlap, invalid addresses, and transfers
larger than the DMAC block limit. The call completes before returning, so source
and destination borrows remain valid through the hardware transfer. LCD, FFT,
and APU transfers share the same flow/width configuration core. Blocking KPU
offers `upload_dma` and `download_dma` with caller-provided uncached staging for
its padded AI SRAM tensor layout. See
[hardware/dma-engine-validation.md](hardware/dma-engine-validation.md).

Application trap dispatch and synchronized ISR state remain runtime responsibilities.
The PAC is re-exported as `pac` for peripherals outside this HAL's coverage.

Version 0.1.0 is an experimental release. APIs may change between 0.x releases.
Hardware results below are observations from one Maix Dock, not guarantees for
all K210 boards. See [release notes](CHANGELOG.md), [contributing](https://github.com/boondocklabs/kendryte-k210/blob/main/CONTRIBUTING.md)
and [third-party notices](THIRD_PARTY.md).

## Use

Run the commands in this README from the workspace’s `k210-hal` directory.
Build output is shared at `../target`.

Until a crates.io release is available, clone this repository and add a path dependency:

```toml
[dependencies]
kendryte-k210 = { path = "/path/to/k210/k210-hal" }
embedded-hal = "1.0"
embedded-hal-nb = "1.0"
nb = "1.1"
```

From your runtime's entry function, after initializing memory and parking the
second hart:

```rust,no_run
use core::fmt::Write;
use embedded_hal::{delay::DelayNs, digital::{OutputPin, PinState}};
use kendryte_k210::{clock::{Clocks, Hertz}, delay::Delay, io::{Io, Pull}, pac, serial::Serial};

let p = pac::Peripherals::take().unwrap();
let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
    .unwrap_or_else(|_| panic!("clock configuration"));
let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);

// Physical IO12 -> GPIOHS0. Choose an LED pad from your board schematic.
let mut led = io.gpio::<0, 12>(Pull::Floating).unwrap()
    .into_output(PinState::Low);
let mut delay = Delay::new(&clocks);
led.set_high().unwrap();
delay.delay_ms(100);

// Physical IO5 -> TX, IO4 -> RX; verify these against your board's wiring.
let mut uart = Serial::new::<5, 4>(p.UARTHS, &io, &clocks, 115_200)
    .unwrap_or_else(|_| panic!("UART configuration"));
writeln!(uart, "Hello from K210!\r").unwrap();
nb::block!(embedded_hal_nb::serial::Write::flush(&mut uart)).unwrap();
```

The `blinky` example is a compilable application-body library. Call its `run`
function from a K210-compatible runtime; it is not a standalone flashable image.
The application supplies startup, stack, linker layout, panic handling, and
flashing. Build firmware for `riscv64imac-unknown-none-elf`. This workspace's
`.cargo/config.toml` enables the K210's F/D hardware instructions while keeping
the LP64 calling convention compatible with the PAC's legacy assembly.
Board startup enables `mstatus.FS` and clears `fcsr` before entering Rust.
The repository pins Rust 1.99.1 for reproducible firmware builds. Rust emits
target-feature stability notices for this configuration. Hardware validation
was originally performed with Rust 1.97.1; rebuilding with a newer compiler
is not a new hardware validation run. An external runtime using these flags
must also enable FP state. The K210's older privileged architecture requires care
when choosing a runtime. Do not assume a generic modern RISC-V
runtime handles its interrupt and hart initialization correctly.

## Blocking and async modes

`serial::Serial` defaults to `mode::Blocking`, preserving the existing
`embedded-hal-nb` and formatted-write APIs. The additive `async` feature enables
`mode::Async` and `embedded-io-async` 0.7 traits without changing those APIs.
Blocking-only builds retain Rust 1.75 support; enabling `async` requires Rust
1.81 or newer. The HAL has no dependency on Embassy.

Enable it in your dependency:

```toml
kendryte-k210 = { path = "/path/to/k210/k210-hal", features = ["async"] }
```

Construct the blocking owner as before, then consume it with
`serial.into_async(binding, delay)` to obtain `Serial<'a, 'c, Async, D>`.
The peripheral token and FPIOA claims transfer to the new owner. Polling traits
remain exclusive to Blocking mode; async traits are exclusive to Async mode.
`split()` lends receive/transmit halves for concurrent futures.

The binding token must implement unsafe
`interrupt::Binding<serial::InterruptHandler>`. That implementation promises
PLIC source `serial::INTERRUPT_ID` (33) reaches
`serial::InterruptHandler::on_interrupt()` before its claim is completed.
It does not install the trap vector or unmask interrupts. Configure those in
the application runtime, with handler state ready before delivery is enabled.

Supply any `embedded_hal_async::delay::DelayNs` implementation as `delay`.
It is owned by the async UART and borrowed by its TX half for the final
transmit-drain delay; Embassy applications can pass `embassy_time::Delay`.
The HAL uses standard task wakers and `critical-section`; the runtime must
supply a suitable critical-section backend. The HAL installs no executor,
global critical-section implementation or global time driver.

RX interrupts retain 1,024 bytes while the reader is suspended. New bytes are
discarded on overflow, `serial::stats().dropped` records them, and the next
nonempty read reports `serial::Error::Overflow` before retained data is read.
TX admits at most eight bytes per observed FIFO-empty interrupt, then waits
for a fresh empty credit before refilling. It does not repeatedly sample the
full bit to infer additional space. Watermark interrupts wake waiting writers. Flush waits for FIFO empty, then uses the supplied delay to allow
one frame plus margin for the shift register. UARTHS cannot report hardware
framing/parity/overrun errors; there is no flow control. The `enqueued`
diagnostic counts FIFO writes, not confirmed wire delivery.

Individual pending reads/writes are cancellation safe. `read_exact` and
`write_all` may have completed a prefix before cancellation. ISR state never
retains borrowed caller buffers. Flush before dropping to finish transmission;
drop masks UART interrupts, clears software state and releases both pads.
Hart 1 must remain parked under the current runtime/ownership model.

GPIOHS input waits, I2C0/1/2, UARTHS, UART1/2/3, SPI0/1, SPI SD/MMC, DVP,
KPU, APU, FFT and LCD offer Async modes. Remaining peripherals retain their blocking APIs. See the workspace's
[Embassy UART example](https://github.com/boondocklabs/kendryte-k210/blob/main/embassy-kendryte/examples/async_uart.rs)
and [board validation](hardware/async-uart-validation.md).

## Async SPI and DVP frame DMA

The `async` feature also enables `Spi<…, Async>` and `Camera<…, Async>`.
The default mode stays `Blocking`; HAL async drivers have no Embassy dependency.
Applications provide a critical-section implementation, typed interrupt bindings,
and a trap dispatcher. The current ownership model requires hart 1 to stay parked.

For SPI, permanently reserve `dma::Workspace` in uncached `.dma` SRAM, construct
`Dma` with its static mutable borrow, and call `dma.into_async(binding)`.
Bind both PLIC sources **27 and 28** to `dma::InterruptHandler::on_interrupt`,
unmask them, then convert an initialized SPI0/1 using `spi.into_async(&mut dma)`.
The async bus implements `embedded_hal_async::spi::SpiBus<u8>`; `spi::Device`
also implements the async `SpiDevice<u8>` trait when given an async delay provider.
It retains GPIO CS across operations and deasserts it on cancellation.

`AsyncDma` owns the whole controller and privately uses channels 0/1 for TX/RX.
Only one SPI bus can borrow it at a time. Transfers above 16 bytes use 1024-byte
staging blocks; short control transfers use bounded cooperative FIFO polling,
so arbitrary caller slices, including cached stack memory, work without exposing
borrowed caller memory to DMA. Read-only DMA reuses a fixed all-ones source word
instead of filling a TX block. Even-length reads use paired 16-bit hardware
frames, unpacked MSB-first to preserve the byte API and reduce DMA traffic.
Completion/error interrupts wake the task; the
brief final SSI wire-idle wait yields cooperatively. Four modes, in-place and
unequal-length transfers retain the blocking bus semantics. Use runtime timeout
wrappers for async operations; `set_timeout_us` belongs to Blocking mode.

Dropping a pending SPI future resets the exclusively owned DMA controller and
stops SPI before releasing the borrow. A deliberately forgotten future can only
leave DMA referencing its permanently reserved staging buffer; the next transfer,
configuration change or driver drop quiesces it before reuse. Cancellation can
have sent a prefix, and earlier completed blocks can have updated the RX slice.
`AsyncDma::into_blocking()` quiesces the controller and returns it for existing
LCD/DSP APIs after the async SPI borrow ends. This initial implementation provides
staged eight-bit SPI transfers, not a public arbitrary-address DMA API.

For the GC0328 camera, initialize the sensor through the existing blocking
constructor, then call `camera.into_async(binding)`. Bind PLIC source **24** to
`camera::InterruptHandler::on_interrupt` and unmask it. `capture().await` arms a
frame-start interrupt, starts the DVP writer and awaits frame-finish. DVP has its
own AXI frame DMA and does not use system DMAC channels. RGB565 and optional
planar RGB888 use the existing permanently reserved uncached framebuffers.
The returned `Frame` borrows the camera exclusively, preventing capture while
pixels are read or edited.

Cancelling or forgetting a pending capture leaves at most one capture targeting
the camera's retained static buffer. The next capture call claims its completion.
Dropping the camera disables capture interrupts and requests a stop; it never
returns its buffers for reuse based on an unproven hardware stop. Use a runtime
timeout for a disconnected sensor. Sensor setup and the current LCD blit remain
blocking; only frame acquisition becomes async.

See the complete [Embassy SPI/DVP example](https://github.com/boondocklabs/kendryte-k210/blob/main/embassy-kendryte/examples/async_peripherals.rs)
and [board validation](hardware/async-peripherals-validation.md).

The double-buffered camera `Pipeline` also supports `into_async(binding)` before
its first capture. `capture().await` swaps a completed RGB565/RGB888 pair and arms
the alternate pair without holding a DVP RefCell borrow across await. A returned
Frame excludes another buffer swap while inference/display use it. A cancelled
capture retains its pending DMA for the next call. See the
[Embassy face example](https://github.com/boondocklabs/kendryte-k210/blob/main/embassy-kendryte/examples/async_face.rs)
for full-resolution camera, model and display integration.

## Async LCD DMA

`Lcd<MaixDockBus, Async>` uses the `async` feature and the existing whole-controller
`AsyncDma` owner. Bind DMAC PLIC sources 27/28 before calling it. The default
Blocking display and its DrawTarget implementation remain available.

Permanently reserve `lcd::FrameBuffer::uninit()` in uncached `.dma` RAM. This
300 KiB buffer is DMA staging, distinct from a CPU graphics canvas. Construct
`Lcd::new_async(bus, staging, &mut dma, &mut async_delay).await` to use async
panel reset/sleep delays and DMA commands. Alternatively, convert an initialized
blocking display with `lcd.into_async(staging)?`. Both verify the whole staging
allocation lies in uncached SRAM. The linker must reserve it against cached aliases.

Async methods take `&mut AsyncDma` first: `clear`, `fill_rect`, `blit`, `blit_iter`,
`blit_words_dma`, rotation/inversion/display controls, and `present`. This lets the
spectrum share system DMA sequentially with APU/FFT. Each region sends its pixels
in one continuous DMA transfer, avoiding the Dock's previously observed image
banding with interrupted FIFO bursts. Even pixel counts use packed 32-bit pairs;
odd counts use 16-bit frames without sending an extra pixel. Cached/stack input
slices are copied into retained staging before hardware launch. Commands use the
DMA owner's private staging. Only the brief final SSI wire-idle tail yields by
self-waking; long transfers await a completion/error interrupt. No SPI0 IRQ is needed.

On cancellation, DMA resets synchronously and SSI/CS stop before returning the
borrow. The panel may contain part of the update; resend the region. A forgotten
future can only leave hardware reading retained uncached staging. Subsequent
operations quiesce DMA before modifying staging, and driver drop never returns
the permanent allocation. Wrap operations in the runtime's timeout when needed.
`into_blocking(&mut dma)` quiesces the transport and returns a blocking display;
the permanent staging allocation is not returned for reuse.

Async hardware cannot implement embedded-graphics' synchronous DrawTarget.
Instead, `lcd::Canvas::new(&mut pixels, width, height)` accepts initialized RGB565
RAM and implements DrawTarget on the CPU. It clips graphics, tracks changed pixels
in one bounding rectangle, and starts with the entire image dirty. Call
`lcd.present(&mut dma, &mut canvas).await` after drawing. A successful present
clears the dirty region; cancellation leaves it for a complete retry. Canvas RAM
may be cached and never becomes a hardware DMA source. Use `invalidate()` after
external panel changes or rotation, and match the canvas to display dimensions.

The [Embassy spectrum example](https://github.com/boondocklabs/kendryte-k210/blob/main/embassy-kendryte/examples/async_spectrum.rs)
uses this complete path, including async LCD initialization, DMA cancellation and
odd/packed source checks. See [async LCD validation](hardware/async-lcd-validation.md).

## Async KPU, APU and FFT

The same `async` feature enables `Kpu<Async>`, `Apu<Async>` and `Fft<Async>`.
Initialize each through its existing Blocking constructor and configuration,
then consume it with `into_async`. No Embassy dependency is introduced in the HAL.
Hart 1 must remain parked with the current interrupt/ownership model.

| Driver | Conversion | Required PLIC dispatch | Async operations |
| --- | --- | --- | --- |
| KPU | `kpu.into_async(binding)?` | 25 → `kpu::InterruptHandler::on_interrupt()` | `convolve`, unsafe `run_layer_unchecked`, `finish_pending` |
| APU | `apu.into_async(binding)` | 5 → `apu::InterruptHandler::on_interrupt()`; DMA 27/28 | `read_voice`, `read_directions` |
| FFT | `fft.into_async()` | DMA 27/28 → `dma::InterruptHandler::on_interrupt()` | `transform` |

APU and FFT take `&mut AsyncDma` per operation, allowing sequential sharing with
async SPI after its bus borrow ends. The whole-controller DMA owner requires a
permanently reserved uncached `Workspace`; only private staging addresses reach
hardware. Caller input/output slices may live in ordinary cached RAM. Only one
system-DMA operation can run at a time. KPU uses its own parameter fetcher and
AI SRAM writer, independently of system DMAC.

FFT awaits both RX and TX DMA completion, then unpacks output into caller memory.
Cancellation quiesces DMA and resets FFT, leaving an incomplete output untouched.
The next valid transform also quiesces any deliberately forgotten operation
before accessing staging. Reset/setup uses bounded 10 µs hardware delays.

APU awaits the voice/direction ready event through I2S0 PLIC source 5, then DMA
completion for each block. I2S FIFO interrupts must stay masked because the APU
handler owns this shared source. A voice read returns exactly 512 samples; a
direction read returns sixteen 512-sample blocks. On cancellation/error, call
`apu.recover(&mut dma)` to stop/reset paths and discard partial hardware blocks,
then restart the chosen voice/search path. Until recovery, another read returns
`Error::Faulted`. An incomplete voice read leaves caller output unchanged;
direction reads can have copied a prefix of complete blocks. A forgotten future
cannot expose caller buffers to DMA; recovery quiesces its retained staging.

KPU validates/copies convolution parameters into its permanently reserved
uncached workspace before launching a layer. Calculation completion wakes the
task through IRQ 25. If a layer await is cancelled or forgotten, AI SRAM and
parameter access stay blocked (`Error::Faulted`) until
`kpu.finish_pending().await` collects its completion. This avoids assuming that
cancellation stopped the accelerator. If hardware stalls, wrap that wait in a
runtime timeout; no unproven reset releases or reuses its storage. Expert layer
pointers retain the unsafe API's permanent-storage requirements.

Initialization and parameter copies remain CPU work. Blocking KPU tensor
upload/download can use DMA with uncached staging; async KPU uses its existing
CPU tensor path.
`kmodel::Runtime::run` targets Blocking KPU. With the async feature,
`run_async(&mut kpu, &mut dma, input).await` uses calculation interrupts for
SRAM layers and native output FIFO DMA for CPU-bound tensors (maximum 16 KiB).
For CPU convolution results, use `convolve_to_memory`; FIFO DMA completion is the
CPU transfer boundary. A cancelled FIFO transfer poisons the KPU owner until
restart; SRAM-layer cancellation can still be collected with finish_pending.
Enabling async grows `dma::Workspace` from 4 KiB to 20 KiB for retained KPU output
and SPI staging. SPI supports 1024-byte DMA chunks, including a sector plus CRC; APU/FFT reuse that owner. Use runtime
timeout wrappers for async deadlines. See the complete
[Embassy accelerator example](https://github.com/boondocklabs/kendryte-k210/blob/main/embassy-kendryte/examples/async_accelerators.rs)
and [hardware validation](hardware/async-accelerators-validation.md).

## MicroSD / MMC block storage

`mmc::Card` implements SPI-mode block storage for SD v1/v2 standard-capacity,
SDHC/SDXC, and legacy byte-addressed MMC cards. The Dock's microSD slot uses
**SPI1**, IO27=SCK, IO28=MOSI, IO26=MISO, and IO29=GPIOHS9 chip select.
It can coexist with the SPI0 LCD/camera and UART2 Wi-Fi on separate pads.
The K210 has no native SD/MMC host in this interface: native 4/8-bit MMC,
eMMC, SDIO functions, SDUC and high-capacity MMC/EXT_CSD are not implemented.
A legacy MMC card would need an appropriate adapter to the physical microSD slot.

```rust,no_run
use kendryte_k210::{clock::{Clocks, Hertz}, io::Io, mmc, pac};
let p = pac::Peripherals::take().unwrap();
let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
let mut card = mmc::maix_dock(p.SPI1, &io, &clocks, mmc::Config::default()).unwrap();
let info = card.initialize().unwrap();
let mut block: mmc::Block = [0; 512];
card.read_block(0, &mut block).unwrap();
let mut blocks = [[0u8; 512]; 2];
card.read_blocks(0, &mut blocks).unwrap();
assert_eq!(block, blocks[0]);
// CID contains a unique card serial number; keep it out of public logs.
let _ = (info.kind, info.blocks, info.capacity_bytes());
```

`mmc::Block` is `[u8; 512]`. `read_block`/`write_block` take a `u32` logical
block address; `read_blocks`/`write_blocks` take consecutive arrays of blocks.
Card capacity uses `u64` block counts so a CSD v2 card can report all 2^32
sectors. SDSC/legacy MMC addresses are converted to byte addresses with checked
arithmetic; SDHC/SDXC commands use sector addresses. Entire ranges are checked
before any I/O, including consecutive transfers.

Initialization supplies at least 80 clocks with CS high at <=400 kHz, negotiates
CMD8/ACMD41 (or legacy MMC CMD1), validates OCR voltage/readiness and CSD capacity,
sets 512-byte blocks on byte-addressed cards, and enables card CRC checking with
CMD59. Command CRC7, read/register CRC16, register CRC7, write CRC16/data response,
programming busy completion and CMD13 write status are checked. The default
requested data clock is 10 MHz (9.75 MHz at the recorded Dock boot clocks);
configuration allows up to 25 MHz, clamped to CSD `TRAN_SPEED`, without
high-speed/UHS switching.

Writes require an explicit `write_block(lba, &block)` or
`write_blocks(start_lba, &blocks)` call and overwrite the addressed sectors.
There is no filesystem, partition manager, FAT/exFAT formatter or erase API.
Choose writable sectors deliberately; overwriting partition/filesystem metadata
can destroy files. Writes are not atomic under power loss, and a failed write
can have partially committed. Consecutive operations use single-block commands;
earlier writes may have completed when a later one fails.

The default card-ready/token/programming waits are 500 ms; initialization polling
has a separate 2 s deadline. SPI operations have their own bounded timeout.
Timeout/transport/CS failures and failed writes fault the session. A fully
consumed read block with a CRC mismatch can be retried. `initialize()` explicitly
resets/re-discovers the card after a fault or replacement. Hot removal is not
automatically detected; do not swap cards during use. CSD write-protect bits are
honored, but no physical write-protect switch is sensed by the microSD adapter.

`Card<B, CS, D>` also accepts a custom `mmc::Bus`, GPIO `OutputPin` and `DelayNs`.
The bus must provide mode-0, frequency selection, a monotonic clock and bounded
SPI operations. CS is flushed/deasserted on every transaction error, followed by
trailing clocks to release the card's MISO line. `release()` returns the owned
bus, pin and delay. Bank voltages are unchanged; the Dock slot requires 3.3 V.

```sh
cargo build --locked --release --features hardware-examples --example maix_dock_mmc \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_mmc --mmc
```

The diagnostic initializes the card and checks repeated/consecutive/final-sector
reads, CRC, bounds and pad ownership. **It never writes sectors, erases, formats,
or prints card contents/CID.** The inserted 8 GB SDHC card passed these checks.
See [storage validation](hardware/mmc-validation.md).

## Maix Dock M1W Wi-Fi

With the `async` feature, `wifi::AsyncMaixDockWifi` provides cooperative AT
sockets with buffered UART2 reception, injected async delays and
`embedded-io-async` Read/Write. The stock ESP firmware stays installed.
See the [Embassy Wi-Fi example](../embassy-kendryte/README.md#esp8285-at-sockets)
for typed interrupt binding, private Cargo settings and live TCP testing.


The M1W variant has an ESP8285 radio controlled through UART2. The M1 version
without the radio cannot use this adapter. `wifi::MaixDockWifi` reserves UART2,
IO7=K210 TX, IO6=K210 RX, IO8=enable/GPIOHS0 and IO0=boot strap/GPIOHS1.
It pulses enable with the strap low, drains boot noise, and uses 115200 baud.
These pads must not be used for another peripheral while Wi-Fi is active.
Use a connected antenna and a 2.4 GHz network supported by the ESP8285.

```rust,no_run
use kendryte_k210::{clock::{Clocks, Hertz}, io::Io, pac, wifi::MaixDockWifi};
let p = pac::Peripherals::take().unwrap();
let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
let mut wifi = MaixDockWifi::new(p.UART2, &io, &clocks).unwrap();
wifi.initialize().unwrap();
let count = wifi.scan(|ap| {
    // Copy results if needed; callbacks must promptly return to UART draining.
    let _ = (ap.ssid(), ap.rssi, ap.channel, ap.authentication);
}).unwrap();
// Supply your credentials at runtime; do not commit them in source or logs.
wifi.join("YOUR_2_4_GHZ_SSID", "YOUR_PASSWORD").unwrap();
let info = wifi.station_info().unwrap();
let address = wifi.resolve("example.com").unwrap();
wifi.tcp_connect("example.com", 80).unwrap();
let sent = wifi.tcp_send(b"GET / HTTP/1.0\r\nHost: example.com\r\n\r\n").unwrap();
let mut received = [0u8; 512];
match wifi.tcp_receive(&mut received) {
    Ok(n) => { /* consume received[..n]; zero means EOF */ }
    Err(kendryte_k210::wifi::Error::WouldBlock) => { /* poll again later */ }
    Err(error) => { /* handle the error, resetting a faulted module */ }
}
wifi.tcp_close().unwrap();
```

The driver is allocation-free and synchronous, with one TCP client at a time.
`tcp_send` accepts at most 2048 bytes per call and reports the accepted count;
loop over longer buffers. `tcp_receive` returns available bytes, `WouldBlock`
when open without data, or zero at observed EOF for a nonempty destination. AT exchanges poll under bounded
timeouts, even when the TCP result is `WouldBlock`. Applications must impose
their own overall request deadline. No TLS, UDP, SoftAP/server API, DHCP-server
configuration, socket trait adapter or async network runtime is supplied.

Compatible AT 1.7 firmware can keep TCP data on the ESP using passive receive
commands. This driver targets the AT 1.6/1.7 `*_CUR` command family; newer
firmware that removes those commands is not covered by this interface.
The adapter probes that capability and falls back to a **4096-byte active receive
queue** for the stock AT 1.6.2 firmware found on the tested board.
`uses_passive_receive()` reports the selected mode. Binary `+IPD` frames are
parsed by length, including those interleaved with command replies. The passive
parser accepts both `+CIPRECVDATA:<length>,` and `+CIPRECVDATA,<length>:` headers.
Network payloads are never searched for `OK`, `ERROR`, or other command tokens.

With legacy active receive, poll often and avoid long camera/FFT/LCD operations
while network data can arrive. The 4 KiB queue only holds frames the driver has
already drained from UART; it is not an interrupt-driven UART ring buffer.
Slow callbacks or long gaps between calls can overflow the hardware FIFO.
Overflow, UART errors, malformed framing, modem reboot, busy responses and
command timeouts fault the AT session instead of silently dropping data.
Call `reset()` and then `initialize()` to recover; existing connections are lost.
An explicit modem `ERROR`/`FAIL` is reported separately as `Error::At`.

Commands use volatile `*_CUR` configuration and do not update either chip's
firmware or store credentials in flash. The adapter does not retain credentials
in its state. The module's own previously saved boot settings remain its firmware's
responsibility. `wifi::EspAt<T>` exposes the same protocol over a custom
`wifi::Transport`, useful for host testing or another board's byte transport.

```sh
cargo build --locked --release --features hardware-examples --example maix_dock_wifi \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_wifi --wifi
```

This diagnostic queries firmware, configures station/single-client mode, scans
without joining a network, redacts SSIDs/MACs, and verifies exclusive pad claims
and UART echo. See [Wi-Fi validation](hardware/wifi-validation.md).

## Async SD/MMC over SPI

`mmc::AsyncCard<B, C, D>` / `Card<B, C, D, Async>` provides awaitable card
initialization and CRC-checked sector reads/writes over `mmc::AsyncBus`.
`Spi<…, Async>` implements that bus trait. The default `Card::new(...)` remains
Blocking; use `Card::new_async(...)` for an async bus and delay. The Dock helper
`mmc::maix_dock_async(...)` claims SPI1 and the usual slot pins, borrowing
whole-controller AsyncDma. DMA staging stays in reserved uncached SRAM.

On cancellation, CS is deasserted and SPI DMA is aborted; cancelled/forgotten
operations and any returned I/O/protocol error require reinitialization.
Initialization attempts CMD12 and drains an incomplete card frame before CMD0.
SD batches stream with CMD18/CMD12 and copy each sector after CRC validation;
single reads copy after transaction cleanup too. Multi-block operations can leave
a checked prefix. Legacy MMC batches retain single-sector commands. Sector writes are not atomic and can commit before failure.
SPI waits are bounded with an injected async-delay timeout. No heap, filesystem,
native SDIO/eMMC or CMD25 streaming writes are added.

See the [Embassy guide](../embassy-kendryte/README.md#async-spi-sdmmc) for setup,
limits and cancellation semantics, and the
[read-only hardware validation](hardware/async-mmc-validation.md).

## Async DW UART1/2/3

`uart::Uart` defaults to Blocking mode. With the `async` feature, call
`uart.into_async(delay, Irqs)` and bind `uart::InterruptHandler<pac::UART1>`
(or UART2/3) to PLIC source 11 (or 12/13). The result implements
`embedded_io_async::Read/Write`; `split()` lends RX/TX halves for concurrent I/O.
Each controller has retained 1024-byte RX and 512-byte TX rings. Only ISR code
moves bytes to/from hardware; caller buffers are copied during future polling
and are never retained. Cancellation removes waiter wakers; accepted TX prefixes
continue. RX ring overflow reports BufferOverflow, counts/discards new bytes and
preserves the oldest bytes. Line errors are latched even on TX status reads.

TX interrupts are masked while idle. Flush awaits queued/FIFO drain and checks
TEMT after async frame delays to include the final stop bit. No heap or DMA is
used. `into_blocking().await` drains TX and discards software RX/errors; mode
conversion enables baud reconfiguration. Drop masks IRQs and discards queues.
UART2 ownership is exclusive with the M1W AT adapter. Current format is 8N1
without flow control. See the
[Embassy guide](../embassy-kendryte/README.md#general-purpose-async-uart123) and
[hardware validation](hardware/async-dw-uart-validation.md).

## Async GPIO and I2C

With the `async` feature, GPIOHS inputs implement
`embedded_hal_async::digital::Wait` after `pin.into_async::<CHANNEL>(Irqs)`.
Bind `gpio::InterruptHandler<CHANNEL>` to PLIC source 34+CHANNEL. Waits support
high/low levels and rising/falling/any edge; dropping a wait masks and clears its
source. `into_blocking()` releases async state. Direction type parameters remain
separate from Blocking/Async modes, and default-mode source code stays compatible.

`I2c::new(...)` remains Blocking. Convert with
`bus.into_async(delay, Irqs)` and bind `i2c::InterruptHandler<pac::I2C0>` (or 1/2)
to PLIC source 8 (or 9/10). The driver implements
`embedded_hal_async::i2c::I2c` with ISR FIFO service and injected async-delay
transaction deadlines. The sum of write and requested read bytes must fit the
512-command retained staging buffer. Oversized requests fail before I/O. Failed,
cancelled or forgotten transactions leave `is_faulted()` true until `recover()`
acknowledges disable with a separate bounded 100 ms cleanup interval. ISR state
never contains caller buffer pointers. Read buffers change only on success.

Keep I2C interrupt latency short: FIFO starvation produces an automatic STOP on
K210 and is reported as PrematureStop. Async target mode, 10-bit addresses and
physical GPIO bus-clear are not implemented. The
[Embassy integration guide](../embassy-kendryte/README.md#async-gpio-waits-and-i2c)
and [hardware record](hardware/async-gpio-i2c-validation.md) cover bindings,
cancellation and on-board tests. HAL code adds no Embassy dependency.

## General-purpose SPI and I2C

Both drivers own their PAC instance and borrow physical-pad routes from `Io`.
They are blocking polling masters with a configurable 100 ms default transfer
timeout (`set_timeout_us`). Dropping a driver disables it and releases its pads.
The drivers do not change IO-bank voltages; match the connected device and use
appropriate pull-ups on I2C.

```rust,no_run
use embedded_hal::{i2c::I2c as _, spi::{SpiBus, MODE_0}};
use kendryte_k210::{clock::{Clocks, Hertz}, io::Io, pac, spi::{Spi, Config, Pins}, i2c::I2c};
let p = pac::Peripherals::take().unwrap();
let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000)).unwrap();
let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
// Example header pads; choose unused pads for your board and wiring.
let mut spi = Spi::new(p.SPI1, &io, &clocks,
    Pins { sck: 10, mosi: 11, miso: 15 },
    Config { frequency: 1_000_000, mode: MODE_0 }).unwrap();
let mut received = [0; 3];
spi.transfer(&mut received, &[0x01, 0x02, 0x03]).unwrap();
let mut i2c = I2c::new(p.I2C0, &io, &clocks, 12, 13, 100_000).unwrap(); // SCL, SDA
let mut register = [0];
i2c.write_read(0x48, &[0x00], &mut register).unwrap(); // unshifted 7-bit address
// Own the SPI bus and a GPIO chip select as one embedded-hal device.
use embedded_hal::{digital::PinState, spi::SpiDevice};
let cs = io.gpio::<0, 16>(kendryte_k210::io::Pull::Floating).unwrap()
    .into_output(PinState::High);
let mut device = kendryte_k210::spi::Device::new(spi, cs,
    kendryte_k210::delay::Delay::new(&clocks)).unwrap();
device.write(&[0x9f]).unwrap();
```

`Spi` implements `embedded_hal::spi::SpiBus<u8>`, MSB first, modes 0–3.
`configure` changes mode/frequency between transfers; `frequency` reports the
rounded clock, never above the requested maximum. Reads transmit `0xff`.
Unequal transfer buffers clock the longer length, padding TX with `0xff` and
discarding excess RX. Writes drain RX to prevent FIFO overflow.

The bus does not route a hardware chip-select pad. Wrap it in `spi::Device`
with a GPIO output and `delay::Delay` to implement `SpiDevice<u8>`. The wrapper
asserts CS across all operations, flushes before delays and CS deassertion,
and attempts to deassert CS even after a bus error.

SPI1 can coexist with the Dock camera/LCD. SPI0 shares their fixed data bus:
`Spi::new_with_dvp` therefore requires ownership of both SPI0 and DVP, disables
inherited capture, and switches SPI0 to routed serial pads. It cannot coexist
with `MaixDockBus` or `Camera`. `release` returns the SPI instance and optional
DVP owner. SPI2 is slave-only; SPI3 uses the separate `flash::Spi3` transport.
SPI0/1 support async DMA as described above. This general-purpose API exposes
eight-bit words; the LCD retains its separate transport.

`I2c` implements `embedded_hal::i2c::I2c<SevenBitAddress>` on all three banks.
Adjacent operations in the same direction are joined; changes of direction
use repeated START, and the final command ends with STOP. K210 has nine-bit
DATA_CMD registers without explicit STOP/RESTART command bits. The polling
engine keeps its eight-entry TX FIFO supplied while draining RX and limiting
outstanding reads. It masks local interrupts for the transaction to prevent
FIFO starvation and reports `PrematureStop` rather than silently accepting a
split transaction. Keep transactions short when interrupt latency matters.
Hart 1 must remain parked; local masking is not a multicore lock.

I2C reports address/data NACK, arbitration loss, abort details, overflow and
timeout. It disables the controller and clears abort state after errors; failure
to acknowledge disable marks it faulted. Disabling has its own bounded timeout.
It does not bit-bang recovery clocks for a target holding SDA low. Empty
operations are ignored; address-only probing is not supported. The camera owns
I2C2 and IO40/41, so use another bank and other pads while that driver is active.

The [bus hardware example](examples/maix_dock_buses.rs) exercises both SPI banks
using internal loopback and all three I2C banks using the connected GC0328.
It temporarily replaces the live display and runs entirely from SRAM:

```sh
cargo build --release --features hardware-examples --example maix_dock_buses \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_buses --buses
```

See [bus validation and limits](hardware/buses-validation.md).

## Ownership and hardware behavior

`Io` takes over GPIOHS, disables its interrupts and hardware alternate functions,
and disconnects inherited GPIOHS/UARTHS FPIOA routes. It preserves unrelated
FPIOA routes until the corresponding pad is explicitly claimed. Claiming a pad
overwrites its previous function; use pads appropriate to the board.
Input pull resistors are configured in FPIOA. GPIO operations leave bank voltage
unchanged; the Dock LCD transport explicitly selects 1.8 V on banks 6/7.

Pins borrow `Io`, and neither the pins nor UART can cross harts. Shared register
updates are serialized through `RefCell`; the HAL does not install a global
critical-section implementation. Keep the second hart parked and do not access
these registers from foreign code or interrupt handlers. Other peripherals can
be used independently. As with any PAC HAL, unsafe raw register access can
invalidate the ownership guarantees.

Dropping a GPIO pin disables its input/output and releases its pad and channel.
Direction changes retain the claims and preload the output latch before enabling
it. Dropping the UART disables TX/RX and releases its pads; flush first if queued
output must finish. Leaking a driver retains its allocations.

Serial reads consume the RX FIFO exactly once per attempt. Reads and writes
return `WouldBlock` when empty/full. `write_all` and formatted writes block until
data enters the FIFO. `flush` polls for an empty FIFO, then waits an additional
11 bit periods for the shift register to drain. It requires an advancing machine
cycle counter. The actual rounded baud rate is available through `baud()`;
applications should check it if baud tolerance matters. UART setup leaves any
inherited FIFO contents intact.

Delays round up to whole CPU cycles; interrupts and call overhead can extend
them. Timing and UART flushing require RV64 machine mode with `mcycle` running;
these operations panic on a host. The oscillator frequency passed to `Clocks`
must match the board, and clocks must remain stable after discovery.

## Run on a Sipeed Maix Dock

The `maix_dock` example is a complete SRAM-bootable test image with a small
machine-mode startup, hart parking, stack, BSS initialization, and linker script.
It uses IO12 for the onboard LED and IO4/IO5 for the USB serial console.
The same startup works when the K210 boot ROM copies a firmware image from SPI3
flash into SRAM. The interrupt example adds its own trap adapter.

```sh
rustup show # installs the pinned toolchain, components and RISC-V target
cargo build --release --features hardware-examples --example maix_dock \
  --target riscv64imac-unknown-none-elf
python3 -m venv .venv
.venv/bin/python -m pip install -r tools/requirements.txt
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock
```

The runner always selects SRAM mode, captures the same serial connection used
by the loader, checks the smoke-test results, and verifies a UART echo. It does
not write SPI flash. Opening or closing this board's CH340 serial port can reset
it; reset or power-cycle restores the installed MaixPy firmware.
The Rust `kprog` can also upload an ELF to SRAM and wait for its ready message,
without invoking the flash writer. These examples assume the published `kprog`
binary is installed on `PATH` (`cargo install --locked kprog`):

```sh
kprog sram \
  --port /dev/cu.usbserial-YOUR-PORT \
  --firmware ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock \
  --echo K210
```

Cargo can build and run a board example through the same SRAM uploader. On
first use, `kprog` prompts for a serial port and saves the selection:

```sh
cargo run --locked --release \
  --features hardware-examples --example maix_dock_spectrum \
  --target riscv64imac-unknown-none-elf
```

Use `kprog port set DEVICE`, `port show`, or `port clear` to manage that choice.
`--port` or `KPROG_PORT` overrides it. Set `KPROG_EXPECT` and `KPROG_ECHO` to
customize the UART readiness and echo checks. This target runner is configured
in `.cargo/config.toml`.

The test temporarily takes over GPIOHS and the LED; run it with external GPIO
loads disconnected. No jumper wires are needed for the onboard tests.

### Boot from SPI flash

The commands below assume `kprog` is installed and on your `PATH`; see its
[CLI guide](../kprog/README.md).

The Rust host tool loads a temporary Rust flasher into SRAM using the K210 ROM
UART protocol. That flasher uses `flash::Spi3` to erase, program and read back
the boot image. The host tool converts the application ELF, adds the K210 ROM
header and SHA-256 trailer, and checks the final flash CRC. Neither part uses
Python or `kflash`.

```sh
cargo build --locked --release --features hardware-examples \
  --example maix_dock \
  --target riscv64imac-unknown-none-elf
kprog flash \
  --port /dev/cu.usbserial-YOUR-PORT \
  --firmware ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock \
  --expect 'READY echo:'
```

`kprog` bundles the validated SRAM flash loader. Pass `--loader PATH` to test a
newly built loader ELF instead.

The Maix Dock USB bridge's DTR/RTS lines select ISP mode automatically. Add
`--manual-isp` after the loader path if your wiring requires you to enter ISP
mode yourself. The tool writes only the sectors covering this image, starting
at flash offset zero. This replaces installed firmware, including
MaixPy on a stock board. Save anything needed from that firmware or its
filesystem first. The example then starts after reset or power-on with IO16
in its normal flash-boot state. It still executes entirely from SRAM, so the
HAL's `flash::Spi3` ownership rule remains valid. This path has been checked
with a flash read-back CRC and a successful reset into the live LCD spectrum
example on one Maix Dock. See the [flash validation record](hardware/flash-validation.md).

To reset a running Maix Dock through its USB bridge without uploading anything:

```sh
kprog reset --port /dev/cu.usbserial-YOUR-PORT
```

This pulses the board reset line and leaves IO16 in flash-boot mode. A board
without the Maix Dock DTR/RTS wiring needs its own reset method.

The attached Maix Dock passed GPIO allocation/latch/direction/reclamation,
cycle-delay comparison against CLINT, UART flush, and RX/TX echo. The ROM loader
left the CPU at 390 MHz; MaixPy runs it at 403 MHz. MaixPy boot was confirmed
afterward. See [hardware validation](hardware/validation.md) and the captured
[SRAM transcript](hardware/sram-test.log). These tests do not measure external
pin voltages, drive current, or timing with a scope.

To inspect an installed MaixPy without uploading firmware:

```sh
python3 tools/maixpy_probe.py /dev/cu.usbserial-YOUR-PORT \
  --code-file hardware/inspect_maixpy.py
```

This probe uses only Python's standard library. It interrupts a running Python
script, reads the clock/routing configuration, and returns to the friendly REPL.
It does not change files or flash; opening the port may reset the board.

## Maix Dock LCD

The standard 24-pin ribbon panel is an ST7789, 320×240 in landscape. `Lcd`
implements `embedded-graphics-core`'s `DrawTarget<Color = Rgb565>`; add
`embedded-graphics = "0.8"` to your application to use fonts, shapes, and images.
`clear`, `fill_rect`, and `blit` also work directly without the drawing library.

```rust,no_run
use embedded_graphics::{mono_font::{ascii::FONT_10X20, MonoTextStyle}, prelude::*, text::Text};
use kendryte_k210::{clock::{Clocks, Hertz}, delay::Delay, io::Io,
    lcd::{Color, Lcd, MaixDockBus}, pac};

let p = pac::Peripherals::take().unwrap();
let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
    .unwrap_or_else(|_| panic!("clocks"));
let io = Io::new(p.GPIOHS, p.FPIOA, &clocks);
let mut delay = Delay::new(&clocks);
let bus = MaixDockBus::new(p.SPI0, p.DVP, &io, &clocks, 10_000_000).unwrap();
let mut lcd = Lcd::new(bus, &mut delay).unwrap();
lcd.clear(Color::BLACK).unwrap();
lcd.fill_rect(10, 50, 100, 40, Color::RED).unwrap();
Text::new("Hello K210", Point::new(10, 25),
    MonoTextStyle::new(&FONT_10X20, Color::WHITE)).draw(&mut lcd).unwrap();
```

The bus reserves SPI0 and DVP (their fixed eight-bit data lines are shared),
GPIOHS30/31, and IO36=CS3, IO37=reset, IO38=DC, IO39=WR. It enables the SPI0
clock, selects PLL0/2, and sets banks 6/7 to 1.8 V, as required by the Dock.
Do not use those banks for incompatible external hardware. PLL0 must already be
active; this driver does not reprogram it. CPU timing remains unchanged.
Dropping the bus disables SPI0 and releases its control pad/channel claims;
the clock gates, shared-bus selection, and bank voltage remain configured.

Transfers use a 128-byte stack buffer, fully preloaded FIFO-sized bursts,
explicit GPIO/SPI ordering, and a 200 ms per-burst timeout. No framebuffer or
DMA is allocated. Colors are standard numeric RGB565 and sent high byte first.
Explicit rectangles/images reject invalid bounds or pixel counts; drawing-trait
operations clip to the screen. Four orientations, display on/off, and inversion
are supported. The default is the standard non-IPS Dock panel; this is not a
driver for arbitrary panel sizes or a general SPI bus implementation.

Build and run the complete color-bar and text demo without changing MaixPy:

```sh
cargo build --release --features hardware-examples --example maix_dock_lcd \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_lcd --lcd \
  --log hardware/lcd-sram-test.log
```

This demo was run on the connected Maix Dock at a 9.75 MHz WR clock. The user
confirmed clean color bars and readable text after the FIFO transfer fix.
See [LCD hardware validation](hardware/lcd-validation.md) for details.

## E8 lattice animation

`maix_dock_e8` shows the standard E8 Coxeter-plane projection on the 320×240
LCD: eight concentric rings, each containing thirty roots. The basis is derived
from the order-30 Coxeter element, and all 240 roots and 6,720 nearest-neighbour
edges are retained. In-plane rotation preserves the circles. Eight fixed,
contrasting ring colors make connections easier to trace as they cross the
rings. Every line and root marker is one pixel wide, with no vertex halos or
blending, over a true-black background. Circle guides are faint and lie behind
the connections. A 36-second loop has three twelve-second chapters: the full
classic diagram, a traveling wave through the eight orbits, and one root's
56-neighbour star with outward pulses along its actual connections. Emphasis
fades between chapters; small labels, a timeline and orbit indicators show
what is happening. Twelve subdued sparks and gentle breathing continue.

RGB565 frames are rendered in cached RAM with direct halfword pixel stores.
After an initial full-screen transfer, only the 200×200 moving region is copied
to uncached staging and sent through blocking LCD DMA; no heap is needed.
The animation is paced at 30 FPS with the original 390 MHz CPU and 9.75 MHz
LCD write clock. The infinite lattice is represented by its finite root shell.

From the workspace root:

```sh
cargo build --locked -p kendryte-k210 --release --features hardware-examples \
  --example maix_dock_e8 --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  target/riscv64imac-unknown-none-elf/release/examples/maix_dock_e8 \
  --e8 --log k210-hal/hardware/e8-sram-test.log
```

The runner checks root/edge counts, first DMA presentation, UART echo and
continued frame updates, measured 30 FPS and the 33.3 ms frame-work budget.
Add `--observe-seconds 120` for a two-minute performance check. It leaves the
animation running from SRAM; reset or power-cycle restores the firmware in SPI flash. See [hardware results](hardware/e8-validation.md).

Host geometry/framebuffer tests and a PPM preview use the same renderer. The
optional final argument selects preview time in seconds (default 3):

```sh
cargo test --locked -p kendryte-k210 --features hardware-examples --example maix_dock_e8
cargo run --locked -p kendryte-k210 --features hardware-examples \
  --example maix_dock_e8 -- /tmp/e8.ppm 8
```

## GC0328 camera and live LCD preview

The attached Maix Dock kit camera identifies as **GC0328** (`0x9d`).
`camera::Camera::new_gc0328` initializes it through I2C2 and captures
320×240 frames with DVP's own AXI writer. The sensor supplies YUV422;
DVP produces RGB565. Automatic exposure and white balance use the sensor's
reference settings. Other camera sensors are not supported by this driver.

Camera control reserves IO40–47 and I2C2. To use the LCD at the same time,
construct `lcd::SharedDataBus::new(p.DVP)`, then pass a reference to both
`MaixDockBus::new_shared` and `Camera::new_gc0328`. Transfers run synchronously
on one hart: finish capture before streaming its frame to the LCD.
The original `MaixDockBus::new` remains available for LCD-only programs.

Place a static `camera::FrameBuffer::uninit()` in `.dma` and hand it to the
camera once. The constructor rejects cached or misaligned buffers. Capture
returns a borrowed `Frame` whose `pixels()` iterator yields numeric RGB565 in
raster order. For display, pass `Frame::packed_words()` directly to
`Lcd::blit_words_dma` with a `Dma` instance; no image conversion or extra
framebuffer is required. `Frame` also implements the embedded-graphics
`DrawTarget<Rgb565>` trait: draw text and shapes into the captured frame before
the DMA transfer to avoid camera pixels flashing through UI overlays.
A frame borrow prevents another
capture from overwriting it. The framebuffer remains permanently reserved;
a capture timeout poisons the camera rather than exposing possibly unfinished
memory. Restart the program to recover. Capture timeout is two seconds;
I2C transactions use 100 ms timeouts and report bus aborts.

For overlapped capture, `Camera::into_pipeline(second_framebuffer)` reserves a
second static buffer and arms the next exposure before returning a completed
frame. `into_rgb_pipeline(second_framebuffer, rgb1, rgb2)` also captures native
planar RGB888 into paired `camera::RgbBuffer` allocations. `Frame::rgb888()`
then provides full-resolution KPU input from the same exposure as the display
frame. The frame borrow protects both completed buffers while DVP fills the
other pair. All buffers stay permanently reserved on timeout or drop.

```sh
cargo build --release --features hardware-examples --example maix_dock_camera \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_camera --camera
```

The example displays live frames using one continuous SPI0 DMA transaction
per frame at about 15 FPS and a requested 10 MHz LCD clock (9.75 MHz actual with the SRAM
loader's clocks). It logs frame hashes/FPS and echoes UART input. The static
side-by-side diagnostic confirmed that DMA displays both the grid and camera
image cleanly while the polling burst path produces banding/skew. The user
also confirmed that the final full-screen DMA preview is clean. Use
`blit_words_dma` for nonuniform images; polling fills and font drawing remain
available. DMA input must be packed RGB565 pairs in reserved uncached SRAM,
with the first pixel in each word's high half. DMAC channel 0 feeds SPI0 TX;
DMA errors reset the controller before returning access to the source buffer.
Panel scanout synchronization is not implemented.

To reproduce the frozen diagnostic (DMA on the left, polling rows on the right):

```sh
cargo build --release --features hardware-examples --example maix_dock_camera_layout \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_camera_layout --camera-layout
```

See [camera validation](hardware/camera-validation.md) for board evidence.
The SRAM runner preserves MaixPy in SPI flash.

## KPU layer driver

`kpu::Kpu` owns the accelerator and its 2 MiB AI SRAM. The allocation-free
8-bit layer API supports regular 1×1/3×3 convolutions, depthwise 3×3,
2×2/4×4 max or average pooling, signed quantization correction terms,
per-channel batch normalization, and a configurable sixteen-segment activation
table. `Activation::relu()` clamps results to 0..255. Layers can chain directly
through AI SRAM tensors without downloading intermediate outputs.

`Tensor::new(offset, width, height, channels)` validates a byte offset aligned
to 64 and the entire padded SRAM footprint. `upload`/`download` use contiguous
planar CHW bytes and handle the hardware's groups of four channels for widths
up to 16, two up to 32, and 64-byte row blocks for larger widths. `Conv2d`
rejects overlapping input/output regions and parameter sets larger than one
64 KiB weights per layer, fetched in loads of at most 30 KiB. Input width and height must be at least four; both input
and output widths above 64 must be multiples of eight. Pooling requires exact
divisibility. Output spatial area is limited to 65,536 pixels per channel.

```rust,no_run
use kendryte_k210::kpu::{Kpu, Tensor, Conv2d, Kernel, Pool, BatchNorm,
                    Activation, Quantization, Error};

fn identity(kpu: &mut Kpu<'_>) -> Result<[u8; 64], Error> {
    let input = Tensor::new(0, 8, 8, 1)?;
    let layer = Conv2d::new(input, 0x10000, 1, Kernel::Pointwise, Pool::None)?;
    kpu.upload(input, &[42; 64])?;
    kpu.convolve(layer, &[1], &[BatchNorm::identity()],
                 &Activation::relu(), Quantization::default())?;
    let mut output = [0; 64];
    kpu.download(layer.output(), &mut output)?;
    Ok(output)
}
```

Initialize `Kpu::new(p.KPU, workspace, &clocks, &mut delay)` with a **static**
`kpu::Workspace::new()` placed in `.dma`. It reserves 73,984 bytes with 256-byte
alignment; construction rejects cached SRAM. Weights, batchnorm and activation
parameters are copied there from ordinary application slices, with aligned,
initialized burst tails. The driver uses CPU upload/readback and KPU SRAM
output, so it does not reserve a DMAC channel. Do not access AI SRAM through
cached aliases, another peripheral, or another hart while this owner exists.

PLL1 must be active before initialization. The driver reads the existing PLL1
and AI divider, enables/resets the KPU and preserves PLL settings. The SRAM test
explicitly selects 26 MHz PLL1 bypass before freezing clocks. That test setup
is not a PLL tuning API. For faster inference with a 26 MHz crystal, consume the
clock owner with `Clocks::with_kpu_pll_390mhz()` before creating any drivers.
This uses Kendryte's 390 MHz PLL1 preset and AI divider 1, preserves CPU/PLL0
and camera/LCD clocks, refuses a live PLL2 sourced from PLL1, and bounds the
PLL lock wait to 10 ms. The face demo uses this preset. A one-second execution timeout is configurable;
a timeout permanently poisons the driver and prevents subsequent SRAM or
parameter reuse. Its static workspace remains reserved. Restart to recover.

`run_layer_unchecked` accepts expert-provided twelve-word hardware descriptors
in 8-bit/SRAM-output mode. It is unsafe: the caller must guarantee every
parameter pointer, alignment, range and lifetime, including after a timeout.
Use the `kmodel` runtime below to load model files and execute their CPU layers.

```sh
cargo build --release --features hardware-examples --example maix_dock_kpu \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_kpu --kpu
```

See [KPU hardware validation](hardware/kpu-validation.md) for numerical test
coverage and limits. The tests use generated weights and tensors, without a
model file, host inference substitute or SPI-flash writes.

### Workspace vision integrations

The [Burn routing crate](../k210-burn/README.md) provides Burn Flex and KPU
convolution routing. The [UltraFace model in Burn](../k210-burn/models/ultraface/README.md) contains
the trained model, inference runtime, camera examples, and board validation.

## kmodel loading and camera inference

`kmodel::Model::load(bytes)` validates a borrowed model before hardware access.
`kmodel::Runtime::new(model, &mut workspace)` uses caller-provided CPU memory;
`model.memory_required()` gives its required size. Model bytes may be in normal
application memory; the KPU driver relocates hardware parameters into its
uncached workspace. No allocator is required.

For resident parameters, `Model::load_static_uncached(&'static [u8])` accepts
permanently immutable, 256-byte-aligned model storage in reserved uncached SRAM.
It validates parameter alignment and initialized hardware burst tails, then lets
the KPU read those parameters directly without per-frame copies. Include a
zero-padded final activation burst through a 256-byte boundary. Ordinary
`Model::load` continues to relocate parameters through the KPU workspace.

```rust,no_run
use kendryte_k210::{kmodel::{Model, Runtime}, kpu::Kpu};
fn infer(kpu: &mut Kpu<'_>, model_bytes: &[u8], workspace: &mut [u8],
         input_chw: &[u8], output: &mut [f32]) {
    let model = Model::load(model_bytes).unwrap();
    let mut runtime = Runtime::new(model, workspace).unwrap();
    runtime.run(kpu, input_chw).unwrap();
    runtime.output_f32(0, output).unwrap();
}
```

Supported files are **kmodel v3, architecture 0, 8-bit weights**, with a KPU
convolution as their first layer. Operators supported are K210 convolution,
quantize/dequantize, float fully connected (linear/ReLU/ReLU6), TensorFlow
flatten, softmax, K210 add/remove padding and upload. Convolutions support up to 64 KiB
of weights per layer, fetched in loads of at most 30 KiB, and the shape limits of `kpu::Conv2d`. Unsupported
versions, operators, register modes and out-of-range memory/parameters are
rejected. v4 models and 16-bit weights are not supported.

The `maix_dock_kmodel` example bundles Sipeed's trained MNIST model. It passes
8/8 labeled test images on the K210 at startup, then recognizes digits from the
GC0328 camera at roughly 10 FPS. This small fixture is a runtime check, not a
measurement of general recognition accuracy. Hold a **single black handwritten
digit on white paper inside the yellow box**. The example normalizes contrast,
inverts, crops and centers the input; the small thumbnail shows the resulting
28×28 image. The header shows the predicted digit and model confidence.
All overlays are composed in the camera framebuffer before one LCD DMA transfer.

```sh
cargo build --release --features hardware-examples --example maix_dock_kmodel \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_kmodel --kmodel
```

The loader uses SRAM only and preserves MaixPy in flash. See
[kmodel hardware validation](hardware/kmodel-validation.md),
[model provenance](models/README.md) and [test image provenance](tests/data/README.md).

## YOLOv2 face detection

`maix_dock_face` embeds Sipeed's 320×240 RGB YOLOv2 face detector and runs its
23 KPU convolutions plus dequantization on each captured frame. The
`yolo::FaceDetector` decoder consumes the 20×15×30 CHW logits, applies sigmoid
objectness and box offsets, scales the five model anchors, sorts all candidates
by confidence and performs greedy IoU non-maximum suppression. It is specialized
to this single-class face model. It detects faces without identifying people.

Release builds optimize for execution speed (`opt-level = 3`). The face demo
uses the standard 390 MHz KPU clock and logs per-stage timings over UART.
The connected Dock now measures **28.5 FPS at full 320×240 detection resolution**.
It overlaps paired RGB565/RGB888 captures with inference/display, uses resident
uncached model parameters, and transfers LCD images at 15 MHz. The original
Sipeed model, anchors and detection thresholds are retained; no input downscaling
is used. Earlier versions measured 2.3 FPS, then 9–10 FPS.

The example uses confidence threshold 0.5 and NMS threshold 0.3, displays up to
16 yellow bounding boxes with confidence labels, and keeps the live camera feed
visible. Frame conversion and inference happen before any overlays are drawn.
All boxes, labels and the header are composed into the captured framebuffer,
then sent to the LCD in one continuous DMA transfer.

```sh
cargo build --release --features hardware-examples --example maix_dock_face \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_face --face
```

The program boots from SRAM and preserves MaixPy in flash. Startup checks all
9,000 output floats against the parameter-copy runtime bit for bit, verifies
multi-load numerical results, and checks framebuffer isolation. See
[face detector validation](hardware/face-validation.md) and
[model source and license](models/README.md).

## Interrupts and timers

`interrupt::Plic` owns the controller for **hart 0**, with hart 1 parked. Sources
are checked IDs 1–65, priority/threshold values are 0–7, and priority 0 disables
eligibility. Delivery requires a source priority strictly greater than the
threshold. Construction masks both hart contexts and resets source priorities.
`claim()` returns a borrowed claim token: clear the peripheral first, then call
`complete()` or let the token drop to complete the claim automatically.

`timer::Timer` accepts `pac::TIMER0`, `TIMER1` or `TIMER2`, with four channels per
bank. Each bank uses the crystal / 2 clock (13 MHz on the Dock). Intervals round
up to a tick, use a 32-bit reload and reject zero/overflow. Hardware counts the
reload down through zero; the driver programs ticks minus one. Channels 0/1
share the bank's A IRQ and channels 2/3 share its B IRQ. Check and acknowledge
each pending channel in that pair. `OneShot` stops when acknowledged or polled;
if handling is delayed, hardware reloads until that acknowledgement occurs.

```rust,no_run
use core::time::Duration;
use kendryte_k210::{interrupt::Plic, pac, timer::{Timer, Channel, Mode}};
fn arm(timer: &mut Timer<pac::TIMER0>, plic: &mut Plic) {
    let irq = Timer::<pac::TIMER0>::source(Channel::C0);
    plic.set_priority(irq, 3).unwrap();
    plic.enable(irq);
    timer.start(Channel::C0, Duration::from_millis(10), Mode::Periodic, true).unwrap();
}
fn dispatch(timer: &mut Timer<pac::TIMER0>, plic: &mut Plic) {
    while let Some(claim) = plic.claim().unwrap() {
        if claim.source() == Timer::<pac::TIMER0>::source(Channel::C0) {
            for channel in [Channel::C0, Channel::C1] {
                timer.poll(channel); // acknowledge only pending channels
            }
        }
        claim.complete();
    }
}
```

`clint::Clint` provides `now()`, absolute `set_deadline`, checked relative
`after`, `disarm`, and software interrupt send/clear for either hart. The counter
runs at CPU / 50 (7.8 MHz at 390 MHz CPU). It does not start a second-hart runtime.
A machine-timer handler must disarm or advance its comparator; a software handler
must clear MSIP. CLINT interrupts bypass the PLIC.

Peripheral configuration does **not** implicitly enable CPU interrupt delivery.
`interrupt::set_vector`, `enable(Machine::...)` and `enable_global` are unsafe:
the application must provide a valid state-preserving trap entry and initialize
and synchronize all ISR-accessed state before enabling delivery. `free` masks
local MIE and restores its prior value, including nested calls; it is not a
multicore lock or permission to alias mutable references.

The [interrupt hardware example](examples/maix_dock_interrupts.rs) includes a
[direct trap adapter](examples/support/trap.rs) that saves caller-saved integer
registers, all 32 FP registers, FCSR, MEPC and MSTATUS, keeps stack alignment and
returns via `mret`. It requires enabled F/D state, supplied by board startup.
The Rust handler obeys the integer C ABI, and interrupts remain non-nested.
Exceptions fail visibly instead of blindly retrying the faulting instruction.
Foreground accesses to the static handler state mask interrupts and never return
references that could race the ISR.

```sh
cargo build --release --features hardware-examples --example maix_dock_interrupts \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_interrupts --interrupts
```

See [interrupt/timer hardware validation](hardware/interrupts-validation.md).
The test uses SRAM and preserves MaixPy in SPI flash.

## APU audio and hardware FFT

`fft::Fft` transforms signed complex `i16` samples in blocks of 64, 128, 256,
or 512 points. Forward FFTs use the conventional negative exponential and
are unscaled by default. `Config::inverse()` applies a right shift at each
active butterfly stage for inverse 1/N normalization. Set `shift_mask` to
control the nine hardware stages and keep intermediate results within i16
range. Input and output are ordinary slices; packing into the hardware's
`I1,R1,I2,R2` word order is handled internally.

`apu::Apu` owns APU and I2S0. It supports gain (unsigned Q1.10), seventeen-tap
signed FIR banks, per-channel delays for sixteen directions, precision
reduction, 1..16 downsampling, saturation counters/limits, target-direction
selection, and the APU's own FFT. That internal FFT is separate from the
standalone `fft::Fft` peripheral. The default FIR banks have a center tap of
`0x7fff` and all other taps zero. Configure the signal path for your application.

`configure_receiver(rate, pairs)` sets standard I2S with 32-bit stereo slots
and returns the rounded sample rate. Pair mask bits 0..3 select RX0..RX3;
APU channel-mask bits 0..7 select each left/right channel individually.
`MaixDockMic::new(&io)` claims the onboard microphone routes on IO20, IO30,
and IO32. Keep that guard alive while capturing. Other arrays can be routed
with PAC setup before constructing `Io`, or use an application-specific route
implementation. Sixteen-direction hardware blocks can be read with one mic,
but meaningful direction finding requires a calibrated microphone array.

PLL2 must be configured by startup. The DSP example explicitly selects its
26 MHz oscillator bypass before creating `Clocks`, giving a measured 15,625 Hz
sample rate for a 16,000 Hz request. This avoids changing CPU clocks or PLL0.
The HAL itself only changes I2S0's divider, not the shared PLL2 source.

DSP transfers use `dma::Dma`, which owns all of DMAC and channels 0/1. They
cannot run concurrently with another DMA driver. Transfers are synchronous,
with a configurable positive timeout (100 ms by default). On a transfer error
or timeout, the controller is reset before scratch memory becomes accessible.
If hardware cannot acknowledge reset, the reset loop waits indefinitely rather
than returning memory that DMA might still write. APU reads should be stopped
and reset after a DMA failure; direction output may contain completed blocks.
Interrupt delivery remains masked; this does not install PLIC handlers.

### Uncached DMA workspace

The K210's caches are not coherent with DMA. `Workspace` must be placed in a
reserved uncached SRAM section. `Dma::new` rejects cached addresses; it does
not reinterpret or silently alias cached memory. The board linker script
reserves the upper 1.5 MiB of SRAM at `0x40480000` and shortens the cached RAM
region to exclude the corresponding physical memory. Its `.dma` section is
`NOLOAD`, and `MaybeUninit` storage does not require startup zeroing.
Copy this reservation into another runtime's linker script before using DSP.
See [the DSP example](examples/maix_dock_dsp.rs) for the single exclusive
reference to the workspace; no heap allocator is needed.

```rust,no_run
use kendryte_k210::{clock::{Clocks, Hertz}, dma::{Dma, Workspace},
    fft::{Complex, Config, Fft}, pac};

// The caller supplies a Workspace located in reserved uncached SRAM.
fn fft_impulse(p: pac::Peripherals, workspace: &mut Workspace) {
    let clocks = Clocks::from_boot(p.SYSCTL, Hertz(26_000_000))
        .unwrap_or_else(|_| panic!("clocks"));
    let mut dma = Dma::new(p.DMAC, workspace, &clocks).unwrap();
    let mut fft = Fft::new(p.FFT, &clocks);
    let mut input = [Complex::default(); 64];
    let mut output = [Complex::default(); 64];
    input[0] = Complex::new(1024, 0);
    fft.transform(&mut dma, &input, &mut output, Config::forward()).unwrap();
}
```

### Run the audio/FFT hardware test

```sh
cargo build --release --features hardware-examples --example maix_dock_dsp \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_dsp --dsp
```

This SRAM-only test passed all four FFT sizes, inverse scaling, signed tone
bin ordering, APU configuration readback, three microphone voice blocks,
a 512-point FFT of captured audio, and all sixteen direction output blocks.
MaixPy in SPI flash is unchanged. See [DSP validation](hardware/dsp-validation.md)
and [captured UART results](hardware/dsp-sram-test.log).

## Live microphone spectrum on the LCD

An Embassy port is available as
[`embassy-kendryte/examples/async_spectrum.rs`](https://github.com/boondocklabs/kendryte-k210/blob/main/embassy-kendryte/examples/async_spectrum.rs),
using async APU/FFT completion and a concurrent timer/LED task. See its
[board validation](hardware/embassy-spectrum-validation.md) and the workspace's
Embassy README for build/run commands. The HAL-only example below remains available.

The `maix_dock_spectrum` example combines the onboard microphone, APU voice
capture, the standalone hardware FFT, and the LCD. It continuously draws 32
frequency bars with falling white peak markers, the strongest-bin frequency,
relative level, frame rate, and an input-clipping indicator.

```sh
cargo build --release --features hardware-examples --example maix_dock_spectrum \
  --target riscv64imac-unknown-none-elf
.venv/bin/python tools/run_sram.py /dev/cu.usbserial-YOUR-PORT \
  ../target/riscv64imac-unknown-none-elf/release/examples/maix_dock_spectrum --spectrum
```

The SRAM runner verifies startup and echo, observes continued frame updates,
and leaves the program running. Reset/power-cycle returns to MaixPy.

Each 512-sample block has its mean removed, then receives a Hann window and
fixed x8 display gain. The hardware FFT applies all-stage scaling to prevent
butterfly overflow. Bins 1..256 (excluding DC, including Nyquist) cover 0..7.8125
kHz at the actual 15,625 Hz sample rate. Each bar shows the largest magnitude
squared among eight bins (about 244 Hz per bar); the peak readout uses individual
bins at about 30.5 Hz resolution. Levels use an approximate logarithmic scale
relative to a fixed FFT magnitude, with a -72 dB display floor. They are not
calibrated sound-pressure measurements or integrated band-energy readings.
The label shows the applied gain, and `CLIP` appears when preprocessing clips.

Rendering updates only changed bar regions; static labels stay in place. The
APU pauses between fresh blocks while FFT and LCD work complete, so this is a
live block-spectrum viewer rather than a gap-free audio recorder. On the
attached Dock the UART observation measured about 30 updates/second, with
changing microphone input and FFT peaks. See
[live spectrum validation](hardware/spectrum-validation.md) and the
[example](examples/maix_dock_spectrum.rs).

## Development

The checked-in `rust-toolchain.toml` pins the firmware toolchain and installs
the required components/target. Blocking-only builds have MSRV Rust 1.75.0;
the optional `async` feature requires Rust 1.81.0;
firmware examples use the pinned compiler and workspace target flags.
From the `k210-hal` directory in a repository checkout:

```sh
rustup show
cargo fmt --check
cargo test --locked --all-features
cargo test --locked --all-features --examples
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo build --locked --release --all-features --examples --target riscv64imac-unknown-none-elf
cargo clippy --locked --release --all-features --examples --target riscv64imac-unknown-none-elf -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
python3 tools/check_release.py
cargo package --locked
```

CI runs host checks, the RISC-V builds, the MSRV check, asset integrity checks,
and package verification without a board. Physical smoke tests are separate
and use `tools/run_sram.py`; CI never opens a serial port. The uploader is
optional for library development. Set up `.venv` once as shown above before
using any SRAM runner command. On Linux, replace the macOS example port with
your actual serial device, such as `/dev/ttyUSB0`.

Host tests cover LCD initialization, pixel byte order, window endpoints, clipping,
rotation, error handling, clock-divider boundaries, the captured Maix Dock clock configuration, clock decoding, baud limits/rounding, UART drain timing across
counter rollover, and FPIOA bit encodings. Compilation does not validate physical
hardware beyond the smoke-test coverage described above; check external GPIO
levels and application-specific timing before relying on them.

Register behavior was checked against Kendryte's standalone SDK:
[system controller](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/sysctl.c),
[FPIOA](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/fpioa.c),
[GPIOHS](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/gpiohs.c),
and [UARTHS](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/uarths.c).

Original HAL code is licensed under MIT OR Apache-2.0. The GC0328 register table
retains its Apache-2.0 attribution; bundled Sipeed models retain their MIT
license, and the MNIST fixtures carry a separate CC BY-SA 3.0 notice.
See [THIRD_PARTY.md](THIRD_PARTY.md) and the license files for scope.

## Speaker amplifier hardware diagnostic

`maix_dock_speaker` tests the Dock's PT8211 DAC / PAM8403 amplifier with quiet,
left-only, right-only and stereo sine tones, followed by continuous digital
silence. Connect a passive speaker
to J7 or J8. It uses right-justified 16-bit PCM on IO33/34/35 and configures
I2S1 directly; it is a standalone polling board test. See the
[speaker validation and SRAM commands](hardware/speaker-validation.md).


## Watchdog, RTC and PWM

`watchdog::Watchdog::new(p.WDT0, &clocks)` (or WDT1) enables the crystal/2
clock and resets/disarms inherited watchdog configuration. `start(Duration,
Mode::Reset)` or `Mode::InterruptThenReset` returns a supported timeout rounded
up to a power-of-two clock interval. InterruptThenReset has two stages: IRQ,
then reset if not serviced. Bind/unmask `Watchdog::<pac::WDT0>::source()` in the
PLIC and feed/acknowledge in the handler. `stop()` uses peripheral reset;
**dropping or releasing the driver leaves an armed watchdog running**.
`clocks.reset_cause()` reads the reset flags without clearing them.

`rtc::Rtc::new(p.RTC, &clocks)` calibrates the divider to the declared crystal,
disables inherited interrupts and preserves calendar registers. Set a validated
`DateTime::new(year, month, day, hour, minute, second)` before using a previously
uninitialized calendar. Years 1–3199 and Gregorian leap rules are supported.
`now()` takes a bounded coherent snapshot. `set_tick(Some(Tick::Second))`
(or Minute/Hour/Day) enables ticks; `set_alarm(datetime)` arms a future one-shot
alarm. Call `on_interrupt()` on PLIC source 20 and use its `Events { tick, alarm }`.
Alarm service internally selects second ticks and filters user tick boundaries;
late service fires a due alarm once. `cancel_alarm()` and `disable_interrupts()`
mask delivery. Drop masks interrupts and leaves the calendar running. Interrupt
configuration commits disable/configure/enable phases across the RTC clock.
RTC constructors/configuration return `Result`: each write window is read back
and retried up to 16 times, reporting `SynchronizationTimeout` if it cannot
commit. MMIO fences and at least one microsecond/eight crystal clocks separate
mode changes. Handle errors explicitly rather than assuming a write latched.
Power-off retention and external backup power have not been validated.

`pwm::Pwm::new(p.TIMER0, &clocks)` owns an entire bank, so the same timer token
cannot also back `timer::Timer`. TIMER0/1/2 each provide four independently
claimed channels. Channels borrow their bank and an exclusively claimed FPIOA
pad; other channels can be used concurrently. For example:

```rust,ignore
use embedded_hal::pwm::SetDutyCycle;
use kendryte_k210::{clock::Hertz, pwm::Pwm, timer::Channel};
let pwm = Pwm::new(p.TIMER0, &clocks);
let mut led = pwm.channel::<12>(Channel::C0, &io, Hertz(1000))?;
led.set_duty_cycle_percent(25)?;
led.enable();
```

The PWM scale is 0–65535. Exact 0%/100% levels use the FPIOA constant function;
intermediate duties use timer low/high counters, rounded to clock ticks with
at least one tick per phase. Frequency is rounded down to
an achievable value and the actual integer Hertz is returned. Changes restart
the channel, so they are not glitch-free. `disable()` drives low; Drop stops the
channel and releases its pad. This is the output's electrical duty; the Dock LED
is active-low. These are synchronous configuration/IRQ-service APIs and can be
used from an Embassy application without consuming CLINT or its time driver.

```sh
cargo build --locked -p kendryte-k210 --release --features hardware-examples --example maix_dock_system --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/maix_dock_system --system --log k210-hal/hardware/system-sram-test.log
# Deliberate reset tests rerun the checks, then expire one watchdog:
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/maix_dock_system --system --system-reset 0 --log k210-hal/hardware/system-watchdog0-reset-sram-test.log
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/maix_dock_system --system --system-reset 1 --log k210-hal/hardware/system-watchdog1-reset-sram-test.log
```

The ordinary diagnostic does not reset the board and finishes as a console echo
server. Reset modes reboot into the existing flash firmware, using the same
serial handle throughout. No flash or SD sectors are programmed. See the
[hardware validation](hardware/system-validation.md).

## AES and SHA-256

`aes::Aes` and `sha256::Sha256` default to `mode::Blocking`. Enable the
`async` feature and call `into_async()` for runtime-independent async methods.
They borrow the same exclusive `dma::AsyncDma` owner used by LCD and DSP
transfers, so operations sharing it are serialized by Rust borrows. No Embassy
types are required in the HAL. Convert back using `into_blocking(&mut dma)`.

AES accepts 16/24/32-byte keys, whole 16-byte blocks and an equal-length output
slice. `CipherMode::Ecb` and `CipherMode::Cbc { iv }` support both directions.
There is no padding, GCM, authentication or streaming context API. ECB/CBC are
low-level primitives; this driver does not provide an authenticated protocol.
SHA-256 pads arbitrary byte slices internally and returns a 32-byte digest;
the one-shot maximum is 4,194,231 input bytes (65,535 padded blocks).

Async AES uses native output DMA request 20 with channel-1 IRQ completion,
while bounded cooperative CPU service feeds its input FIFO. AES services at
most 1 KiB of input per future poll, uses aligned word loads when possible,
and unrolls aligned output copies. Unaligned slices retain a safe fallback.
The DMA completion waker is installed before input feeding begins. See the
[AES optimization record](hardware/aes-fast-validation.md) for measured rates
and alignment/cancellation checks. SHA uses native
input request 21 with channel-0 IRQ completion and 4 KiB staging chunks.
Its DMA bursts contain sixteen 32-bit words (one complete SHA block); smaller
bursts stall on the tested board. Hardware handshakes pace the blocks within
an entire chunk, without CPU block-counter polling. Only final digest readiness
needs a brief cooperative poll after input DMA. DMA addresses refer only to
the permanently retained uncached workspace; ordinary, unaligned caller slices
are staged. The existing async workspace remains 20 KiB.

Blocking calls have a configurable deadline (two seconds by default).
Async callers wrap operations in their runtime's timeout, for example
`embassy_time::with_timeout`. Dropping a pending future quiesces DMA and resets
the crypto peripheral. Native SHA cancellation first drains the current 4 KiB
chunk without requiring an IRQ; resetting mid-burst can hang the bus. This adds
a chunk tail to cancellation latency and retains staging until hardware stops. AES also clears its key and IV registers. Completed
output chunks can remain after cancellation or failure; a SHA digest is
returned only after success. Invalid lengths are rejected before starting.

The [Embassy crypto dashboard](../embassy-kendryte/examples/async_crypto.rs)
shows known-answer tests, complete example digest/ciphertext values and live
throughput. See the [board validation record](hardware/sha-native-validation.md)
for vectors, cancellation checks and measured performance.

## SPI3 NOR flash

`flash::Flash<B, D, Blocking>` provides JEDEC identification, raw SFDP reads,
bounded status polling, byte reads, page-split programming and verified 4 KiB
sector erases. It supports Winbond W25Q and GigaDevice GD25Q/GD25LQ IDs with
1–16 MiB density, 256-byte pages and 24-bit addressing. Other IDs are rejected;
there is no automatic geometry guess, quad program mode, XIP, four-byte addressing,
chip erase or automatic protection removal. SFDP is exposed as raw bytes and
does not configure geometry. The board tested as C8 60 18, 16 MiB GD25LQ family.

`flash::Spi3` owns SPI3 and fixed CS0 without FPIOA claims or DVP/SPI0 ownership.
Its register layout differs from SPI0/1. Construction is unsafe because both
harts must execute from SRAM or be parked, with no active XIP access or borrowed
flash-mapped memory. Release/Drop stops the controller but does not restore its
inherited XIP configuration. CPU and other peripheral clocks remain unchanged.

The blocking `Spi3::read_quad(offset, out)` method uses `0x6B` quad-output
reads at a default requested clock of **65 MHz**. It checks the flash Quad
Enable bit, splits longer reads into 16-byte chunks to stay within the RX
FIFO, and restores the ordinary SPI configuration afterward. The default
produced 65 MHz on the tested Maix Dock. The ordinary `Flash` methods and
async transport remain single-line.

The read-only `maix_dock_qspi` SRAM example compares quad-output reads against
ordinary `0x03` reads at three offsets. It also sweeps SPI3 clock dividers
directly. On the tested Maix Dock, 768 repeated 16-byte comparisons passed at **97.5 MHz**
with receiver sample delays 1–3. Delay 0 and 4–8 produced mismatches at that
rate. The short reads fit the RX FIFO; longer polling reads overran it above
9.75 MHz, so sustained high-speed reads need DMA. A 256-byte read through
`Spi3::read_quad` passed at its 65 MHz default. This does not test XIP.

```sh
cargo build --locked -p kendryte-k210 --release --features hardware-examples \
  --example maix_dock_qspi --target riscv64imac-unknown-none-elf
kprog sram --port /dev/cu.usbserial-YOUR-PORT \
  --firmware target/riscv64imac-unknown-none-elf/release/examples/maix_dock_qspi \
  --expect 'READY echo:' --echo K210
```

```rust,no_run
use kendryte_k210::{clock::{Clocks,Hertz},delay::Delay,flash::{Flash,Spi3},pac};
let p=pac::Peripherals::take().unwrap();
let clocks=Clocks::from_boot(p.SYSCTL,Hertz(26_000_000)).unwrap();
// SAFETY: the application's SRAM startup parks hart 1 and no XIP access exists.
let bus=unsafe { Spi3::new(p.SPI3,&clocks,10_000_000) }.unwrap();
let mut flash=Flash::new(bus,Delay::new(&clocks));
let info=flash.init().unwrap();
let mut header=[0;64];
flash.read(0,&mut header).unwrap();
assert!(info.capacity>=64);
```

With the `async` feature, convert the transport with
`bus.into_async(&mut dma)` and construct `Flash::new_async(bus, delay)` with an
async delay provider. Bind PLIC sources 27/28 to `dma::InterruptHandler`.
The transport borrows the exclusive `AsyncDma` owner and uses native SPI3 request
7 for TX and 6 for RX, with IRQ completion and permanently retained staging.
Command and data share native CS0 for each transaction. EEPROM receive mode
preloads the command and automatically clocks reads; complete TX commands and
payloads are staged together before DMA starts. Cancellation stops DMA/SSI and
deasserts CS. No caller pointer is retained by hardware. Other DMA users need
that same owner back before starting; `flash.release()` returns the transport,
and `bus.into_blocking()` stops DMA and releases its borrow. Reconstruct and
initialize the protocol wrapper after conversion.

Blocking transport commands mask local interrupts for their duration to prevent
native-CS gaps caused by FIFO starvation. At low SPI speeds this can noticeably
delay interrupt service; use async DMA in concurrent applications. Configured
SPI rates are rounded down and capped at 25 MHz. Blocking transfer deadlines
are adjustable; async applications should use an overall runtime deadline.

Programming preflights the complete input for forbidden 0-to-1 transitions
before issuing write-enable, splits at page boundaries and reads back every
page. Erase validates the entire aligned range and verifies every erased byte.
Neither operation implicitly unlocks protection or erases other data. A failed
or cancelled mutation latches `Faulted`; `recover()` waits for idle and sends
write-disable before allowing more operations. Recovery cannot undo a partial
write/erase. Busy polling has a configurable millisecond budget plus bus time;
an async runtime timeout can also cancel the wait. Release does not itself
recover a pending mutation. The blocking and async types implement their
respective `embedded-storage` ReadNorFlash/NorFlash traits with read/write size
1 and erase size 4096; initialize before use (capacity is zero beforehand).

The examples below are **flash-array read-only**: no WREN, page program, erase
or protection changes. They clock read-status commands to test TX and the
async example uses WRDI to clear only the volatile write-enable latch.
These diagnostics preserve whatever firmware and filesystem is installed.
Program/erase logic was also tested with a host NOR model, and a separate
`kprog flash` run programmed a boot image on the board.
Commands below run from the workspace root:

```sh
cargo build --locked -p kendryte-k210 --features hardware-examples --release --example maix_dock_flash --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/maix_dock_flash --flash --log k210-hal/hardware/flash-blocking-sram-test.log
cargo build --locked -p embassy-kendryte --features hardware-examples --release --example async_flash --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_flash --async-flash --log k210-hal/hardware/flash-async-sram-test.log
```

See the [flash validation record](hardware/flash-validation.md) for tested
commands, observed clock rates, throughput, cancellation and firmware scope.
