# embassy-kendryte

Experimental, unpublished Embassy integration for the Kendryte K210. Provides
a default hart-0 executor, optional dual-core executors, nested interrupt critical
sections, and a CLINT-backed
Embassy time driver. Async UART, SPI, DVP, KPU, APU, FFT and LCD hardware support lives in
`k210-hal`. The examples have run on a Sipeed Maix Dock M1W.

## Runtime

The default `single-hart` feature installs the global executor pender,
`critical-section` implementation and Embassy time-driver symbols on RV64.
Do not combine it with another provider of these symbols or an Embassy platform
backend. Host builds provide re-exports and numerical tests, not a simulated
K210 runtime. Disable both `single-hart` and `dual-hart` to omit runtime symbols.
Enabling `dual-hart` selects the dual-core backend even when `single-hart` is
also enabled (including `--all-features`); only one provider is compiled.

The default single-hart executor wraps `embassy-executor` 0.10.0's architecture-independent raw
executor. Futures are polled in thread mode on hart 0; interrupts only queue
wakeups. The idle path masks global interrupts around the work check and WFI,
then restores their previous state. Pending enabled interrupts wake the K210
from WFI even while global MIE is masked; this path was exercised on the board.

The time driver owns CLINT for the program lifetime. It converts the native
CPU/50 counter into 1 MHz Embassy ticks, relative to initialization. Absolute
compare deadlines round up to avoid early expiry. Expired deadlines are drained
and the earliest remaining alarm is rearmed under the same critical section;
programming races are rechecked. An empty queue disarms the compare register.
The default integrated timer queue accepts Embassy task wakers only.

Single-hart applications must:

1. Initialize memory, enable floating-point state, park hart 1 and keep global
   interrupts disabled. Preserve the HAL/PAC's LP64 ABI and fixed CPU clock.
2. Construct `hal::clint::Clint` and pass it to unsafe `init`, along with a valid
   direct trap entry. The entry must preserve integer/FP state and dispatch
   machine timer interrupts to `on_timer_interrupt`.
3. Enable global machine interrupts after installing all handler state. Store
   an `Executor` in static memory and call `run` to spawn initial tasks. Do not
   enter `run` from an ISR or a critical section.

See `examples/async_blinky.rs` for the complete startup and ownership pattern.
It reuses the HAL's SRAM startup, linker script and FP-preserving trap adapter.

## Dual-core executors

Enable `dual-hart` for one pinned thread-mode executor per hart. Tasks remain on
that executor; there is no migration or work stealing. Each core constructs its
own Executor and local Spawner; use SendSpawner for cross-core spawning of Send
tasks, or bounded `embassy_sync::channel::Channel<CriticalSectionRawMutex, T, N>`
for messages. Cross-core state must be Send/Sync as appropriate. NoopRawMutex
and a local interrupt-only mutex are not suitable for cross-core channels.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples,dual-hart --example dual_core --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/dual_core --dual-core --log k210-hal/hardware/embassy-dual-core-sram-test.log
```

The example's `support/startup_dual.rs` directs hart 1 to the runtime's assembly
release gate before it touches BSS or uses a stack. The loader must initialize
.data before entering the image. Hart 0 clears BSS, initializes clocks and CLINT,
then calls unsafe `start_core1` with a permanently retained aligned Stack and a
`fn() -> !` entry. The release publishes stack/entry state and sends an IPI;
the tested SRAM loader needs that IPI to wake hart 1. The secondary entry calls
unsafe `init_secondary`, installs the FP-preserving trap adapter, enables global
interrupts, and constructs its local executor. This is a one-shot launch without
restart or stack reclamation. The diagnostic reserves a separate 32 KiB stack;
applications must budget stack and task storage in their linker memory map.

Both trap dispatchers handle machine Software via `on_software_interrupt`.
Hart 0 additionally handles Timer via `on_timer_interrupt`. CLINT software
interrupt registers belong to the dual-core runtime; the single time driver owns
mtime/compare and one integrated queue. Either core can schedule a timer. Hart 0
services its comparator and notifies expired tasks on the appropriate executor.
Hart 1's timer and peripheral interrupt classes remain disabled.

The global critical-section provider masks local interrupts and acquires a
reentrant atomic lock shared by both harts. Keep critical sections short: never
await, block on the peer, or sleep while holding one. Executor idle paths hold
only a local interrupt mask, clear the old MSIP before checking their atomic work
flag, and sleep without the shared lock. A wake from any hart/ISR publishes the
work flag and asserts the destination MSIP, closing the check/sleep race.

Keep all shared CPU objects on one consistent SRAM alias. The hardware diagnostic
uses cached SRAM for channels, task state, stacks and shared-lock probes, checks
32-word payload patterns in both directions, and repeatedly exchanges data while
both cores service timers. This does not make cached/uncached alias mixing or
DMA accesses to arbitrary CPU objects safe. Existing peripheral owners, PLIC and
DMA allocation stay on hart 0; peripheral sharing or hart-1 driver ownership is
outside this initial integration. Initialize PLIC and all global peripheral
configuration before releasing hart 1; never reconstruct CLINT afterward.

The test continually exchanges packets through capacity-one channels, checks
sequence and payload integrity, exercises nested critical sections with a live
shared RefCell borrow on both cores, and asserts per-core timer/IPI progress.
Timers request 3 ms on hart 0 and 7 ms on hart 1 and assert no early expiry.
Startup PASS requires at least 20,000 round trips; traffic and progress checks
continue during the runner's observation period. See the
[hardware record](../k210-hal/hardware/embassy-dual-core-validation.md).

## Run async blinky

Run from the workspace root with the pinned Rust 1.99.1 toolchain:

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_blinky --target riscv64imac-unknown-none-elf
python3 -m venv .venv
.venv/bin/python -m pip install -r k210-hal/tools/requirements.txt
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_blinky --embassy --log k210-hal/hardware/embassy-sram-test.log
```

The onboard active-low IO12 LED changes state every 250 ms (two full cycles per
second). A separate 37 ms heartbeat task runs concurrently. A console task yields
every 10 ms, echoes input and reports progress once per second. It checks timer
elapsed time against CPU cycles, self-wake scheduling, nested critical sections
and WFI/timer interrupt progress. The runner captures these checks and UART echo,
then verifies continued updates. It loads SRAM only; reset returns to MaixPy.
See the [hardware record](../k210-hal/hardware/embassy-validation.md).

## Interrupt-driven async UART

`k210-hal` owns the UART implementation, enabled through its `async` feature.
The `hardware-examples` feature forwards that feature for these examples;
applications can enable it directly on their `kendryte-k210` dependency.
A blocking `hal::serial::Serial` consumes itself through
`into_async(binding, embassy_time::Delay)`, retaining its exclusive UARTHS
peripheral and FPIOA pad ownership as `Serial<Async, embassy_time::Delay>`. It implements
`embedded-io-async` 0.7 `Read` and `Write`, and can lend separate `Rx`/`Tx` halves
for simultaneous receive/transmit futures. No heap or DMA is used.

Configure PLIC source `hal::serial::INTERRUPT_ID` (33), dispatch claims to
`hal::serial::InterruptHandler::on_interrupt`, complete the claims, and enable machine external interrupts
with a valid trap handler. See `examples/async_uart.rs` for the complete pattern.
The example's typed `interrupt::Binding` token promises that route. The HAL
requires an injected `embedded_hal_async::delay::DelayNs` provider for final
TX drain; the example supplies `embassy_time::Delay`. Its time driver must be
initialized before flush. Other runtimes can supply their own delay and
critical-section providers without depending on this crate.

RX interrupts drain the hardware FIFO into a 1,024-byte software ring, even while
the reader task is suspended. A nonempty read waits on an ISR waker when that
ring is empty. If full, new bytes are dropped, `hal::serial::Stats::dropped` counts them, and
the next nonempty read reports `hal::serial::Error::Overflow` before returning retained data.
UARTHS has no hardware framing/parity/overrun status; such errors cannot be
reported. There is no hardware flow control, so callers must drain RX in time.

TX admits a bounded prefix into the eight-entry hardware FIFO using one
credit per observed FIFO-empty interrupt. It waits for a new empty event before
refilling; full-bit samples do not grant extra space. The ISR masks the TX
watermark interrupt when reclaiming credit, avoiding idle interrupt storms.
Async flush waits for the empty credit and uses the injected delay for one
frame plus margin to finish the shift register.

Individual `read`/`write` calls do not consume or transmit data while returning
Pending, so cancelling a pending call is safe. The ISR never holds references
to caller buffers. `read_exact` and `write_all` can already have completed a
prefix when cancelled. Flush before dropping the UART to finish transmission;
drop masks UART interrupts, clears software state and releases the HAL owner.

Run the SRAM-only binary validation from the workspace root using the same
Python environment as blinky:

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_uart --target riscv64imac-unknown-none-elf
.venv/bin/python embassy-kendryte/tools/run_uart.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_uart --echo-rounds 32
```

The runner uses a single background serial reader and a bounded 1 MiB host
capture buffer, so protocol handling and logging cannot compete for UART reads.
All startup and protocol reads use the same transport interface. Partial host
writes are completed without duplicating accepted bytes; capture errors and
overflows fail the test explicitly. `--direct-reader` retains the previous
synchronous path for comparisons. `--vary-pattern` exercises random bytes and
constant 0x00/0xff/0x55/0xaa frames; `--receive-pause-ms` delays the protocol
consumer to exercise buffering. No failed frame is silently retried.

The runner checks binary echo through 4 KiB, RX buffering during a sleeping
reader, pending read/write cancellation, full-duplex traffic while the LED task
continues, overflow recovery, and idle IRQ behavior. The example remains running
as a framed test server; it does not echo arbitrary terminal text. See the
[UART hardware record](../k210-hal/hardware/async-uart-validation.md).

## Async SPI SD/MMC

The HAL `async` feature adds `mmc::AsyncCard<B, C, D>`, an alias for
`Card<B, C, D, Async>`, alongside the unchanged default Blocking card. Use
`Card::new_async(bus, cs, delay, config)` with an `mmc::AsyncBus`; the HAL's
`Spi<…, Async>` implements that trait. The bus remains exclusively owned and
must be mode 0. Inject an async DelayNs for response backoff and deadlines.
No Embassy dependency is introduced into the HAL.

For the Dock slot, `mmc::maix_dock_async(p.SPI1, io, clocks, &mut dma,
embassy_time::Delay, Config::default())` sets up IO29 CS, IO27 SCK, IO28 MOSI and
IO26 MISO. `dma` is the whole-controller AsyncDma with IRQs 27/28 bound and
enabled, using the reserved uncached workspace. The SPI borrow serializes this
card's transfers with other DMA users; concurrent sharing of the same AsyncDma
is not provided.

Await `initialize()`, `read_block()`, `read_blocks()`, `write_block()` and
`write_blocks()`. Initialization supports SPI-mode SD v1/v2, SDHC/SDXC and legacy
byte-addressed MMC; it checks OCR/CSD/CID, enables CRC, and selects <=400 kHz
until ready, then the configured rate capped by CSD (25 MHz API maximum).
Sector addressing, full-range checks, write-protection, data CRC16 and write
acceptance/busy/CMD13 status use the same pure helpers as Blocking mode.
SD batches use CMD18 streaming reads with a CRC check per sector and CMD12 stop.
Single-sector reads and legacy MMC batches retain CMD17; writes retain CMD24.
There is no filesystem, native SDIO/eMMC, erase or formatting API.

Read data is staged in a 512-byte local block. Single reads copy after CRC and
transaction cleanup; streamed reads copy each CRC-checked sector before the final
stop/cleanup. A checked prefix can remain filled on a later error or cancellation. Bus calls, including stalled DMA futures,
have injected-delay deadlines; card token/busy polling also checks monotonic
time and yields. `Config::timeout_ms` bounds each bus call/card wait, rather
than the entire multi-block request. Use an outer timeout for an overall budget.

Dropping a selected operation attempts to raise CS; the SPI transport aborts its
DMA. A stored busy flag also poisons a deliberately forgotten operation. Any
completed protocol/transport error faults Async mode; unlike the Blocking CRC
retry path, call `initialize().await` again before reuse. Initialization aborts
retained transport activity, sends startup clocks, attempts CMD12 to stop a
retained stream, drains 1024 dummy bytes with CS selected to clear a partial card
frame, then sends CMD0. The tested card
needed this drain after cancellation. This recovery does not undo writes or
replace a card power cycle in every fault condition. `release()` synchronously
aborts/reconfigures the bus and raises CS before returning the owned parts.

Writes can partially program or commit a sector before cancellation/error;
application-level verification is required. The board diagnostic is strictly
read-only: writes and legacy card-family branches are covered by host fixtures.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_mmc --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_mmc --async-mmc --log k210-hal/hardware/async-mmc-sram-test.log
```

See the [hardware record](../k210-hal/hardware/async-mmc-validation.md).

## SD-card progress and rate on the LCD

`examples/async_sd_lcd.rs` runs a read-only benchmark on the Dock. The LCD shows
card capacity/type, percentage/progress bar, MiB read, average KiB/s, elapsed
time and pass status. It reads successive 8 MiB windows of consecutive sectors
(or the remaining tail), checks every sector CRC, holds completion for three
seconds, then advances to the next window and wraps at the card's end.
No CID, serial number or sector contents are displayed or logged.

Reads use AsyncCard over SPI1 DMA with a 64-sector application buffer and a
requested 25 MHz card clock (capped by CSD). A 2 ms
heartbeat continues during I/O. Small display updates use blocking SPI0 at
10 MHz: the card retains the exclusive AsyncDma borrow, so LCD drawing does not
attempt to take that same DMA controller. Updates target 30 Hz on an absolute
schedule; actual frequency depends on transfer and drawing time. Serial progress
is limited to once per second. Changed glyphs are composed in
small RAM tiles and only changed pixels are sent; the progress bar draws only
its newly completed columns. There is no clear-before-redraw phase or long
polling color burst in these live updates. The rate is total bytes divided
by elapsed time since that pass started, including prior rendering, CRC and task
scheduling; it is not a raw bus benchmark. Card initialization and the three-second
completion hold are outside the pass timing. Read/init errors show a message and
retry initialization after five seconds. Missing/removed cards cannot corrupt
sectors because this example never calls a write API.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_sd_lcd --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_sd_lcd --sd-lcd --log k210-hal/hardware/sd-lcd-sram-test.log
```

The runner checks live updates and one complete read pass while also exercising
console echo. The demo continues after the runner exits. Completion logs include
measured UI frequency and separate read/draw times. See the
[performance validation](../k210-hal/hardware/sd-lcd-performance-validation.md):
The 25 MHz/64-sector version with optimized SPI control and paired receive
reads 8 MiB in about 4.2–4.4 seconds, versus about 5 seconds before the SPI
optimizations, 6.6–7.5 seconds with 20 MHz/16 sectors and 27.6 seconds with
the original single-sector implementation. LCD updates remain near 30 Hz.

## General-purpose async UART1/2/3

The HAL `async` feature supports `uart::Uart<…, P, Async, D>` for all three DW
UARTs, in addition to the independent UARTHS `serial::Serial` driver. Construct
`Uart::new(...)` in Blocking mode, then call
`uart.into_async(embassy_time::Delay, Irqs)`. Bind
`uart::InterruptHandler<pac::UART1>` (or UART2/3) to PLIC source 11 (or 12/13).
Enable its PLIC source after the handler and owner are installed. IRQs must
continue running while the UART is active.

Import `embedded_io_async::{Read, Write}` for byte-stream I/O. `split()` provides
borrowed RX/TX halves for simultaneous futures; both retain the owner and cannot
move to another hart. Each UART has a private 1024-byte RX ring and 512-byte TX
ring. No heap, DMA, user buffer pointers or background parser task is involved.
The ISR drains receive bytes and transmits at most eight bytes for each actual
FIFO-empty interrupt; idle TX interrupts are masked. Individual writes return
an accepted prefix. The RX/TX futures suspend on wakers, rather than timed FIFO
polling. `flush()` waits for queued TX/FIFO drain and then uses the injected delay
only for the last shift-register interval, checking TEMT for the final stop bit.

Cancellation of an empty read or queue-full write removes its waker without
consuming data or an unaccepted suffix. Bytes already accepted by earlier
writes continue transmitting. Cancelling a multi-call read_exact/write_all can
leave an accepted prefix; apply framing/recovery at the application level.
Line errors are retained even when a TX/flush status read observes them. A full
RX ring retains the oldest bytes, counts/discards new ones and reports
Error::BufferOverflow on the next nonempty read. That report clears the error;
retained data remains readable. This does not reconstruct a damaged protocol.
Check `uart::stats::<P>()` for received/transmitted bytes, drops and line errors.

`into_blocking().await` drains accepted TX, discards retained software RX/errors,
and releases IRQ state. Baud changes and internal loopback selection are
Blocking-mode operations. Dropping an Async owner masks IRQs, discards queued
RX/TX and resets FIFOs; flush first when delivery matters. Eight data bits, no
parity, one stop bit, no flow control are currently supported. The M1W Wi-Fi
adapter retains its specialized UART2 transport; the two owners are mutually
exclusive. UARTHS console support is unchanged.

The hardware diagnostic uses each UART's internal modem loopback on neutral
IO10/11. It verifies binary data at 115200/460800/921600, split RX/TX, partial
writes, pending-read/write cancellation, overflow retention/recovery, mode/pin
reuse, idle IRQ masking and concurrent timers. It does not test external UART
wiring or a remote peer's clock tolerance.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_dw_uart --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_dw_uart --async-dw-uart --log k210-hal/hardware/async-dw-uart-sram-test.log
```

See the [hardware record](../k210-hal/hardware/async-dw-uart-validation.md).

## Async GPIO waits and I2C

The HAL `async` feature provides `Pin<Input, Async>` (with the two lifetimes
preceding these parameters) and `I2c<P, Async, D>`. Existing constructors still
produce Blocking mode. Neither driver depends on Embassy; the I2C timeout uses
an injected `embedded_hal_async::delay::DelayNs`.

For GPIO, convert an allocated input with
`pin.into_async::<CHANNEL>(Irqs)` and bind `gpio::InterruptHandler<CHANNEL>` to
PLIC source `34 + CHANNEL`. The conversion verifies that CHANNEL matches the
allocated GPIOHS channel. Import `embedded_hal_async::digital::Wait` for high,
low, rising, falling and any-edge waits. High/low return immediately when the
level already matches. Edge waits require a subsequent edge. There is one
waiter per pin; the handler masks and acknowledges the event and wakes its task.
Dropping a wait clears its interrupt enables, pending bits and waker. Pin drop
and `into_blocking()` also release async state. Fast multiple edges can coalesce;
this is an event wait API, not a pulse counter or debounce filter.

Convert I2C with `bus.into_async(embassy_time::Delay, Irqs)` and bind
`i2c::InterruptHandler<pac::I2C0>` (or I2C1/2) to PLIC source 8 (or 9/10).
Import `embedded_hal_async::i2c::I2c` to use its standard transaction methods.
The ISR drains RX, refills TX, handles STOP/abort/error events and wakes the
caller at completion. The task awaits IRQ completion or its configured timeout;
it does not poll FIFO status on a timer. A fixed 512-command staging buffer per
controller bounds the sum of write bytes and requested read bytes. Oversized
transactions fail with TooLong before bus activity. Only successful transactions
copy retained RX data into caller buffers; ISR state never borrows those buffers.

A failed, cancelled or forgotten I2C transaction leaves the owner faulted. Call
`recover()` before reuse; it masks IRQs, requests disable, discards pending state
and polls disable acknowledgement for at most 100 ms with interrupts enabled.
That cleanup budget is independent of a deliberately short transfer timeout.
The target may need its own protocol recovery; there is no GPIO bus-clear routine.
K210 issues STOP when its command FIFO empties. Keep critical sections and other
interrupt handlers short and give I2C adequate PLIC priority: starvation is
reported as PrematureStop. Target/slave mode and 10-bit addressing are absent.

The board test requires the standard camera and no GPIO jumper. GPIO uses
FPIOA input-tie injection into channel 2 on the allocated IO10 input, exercising
GPIOHS pending/enables, PLIC dispatch and task wakeups. This validates the IRQ
path, not the pad's external electrical connection. I2C0/1/2 are routed in turn
to the camera's real SCL/SDA pads 41/40. Sensor clock/reset setup uses the same
board sequence as the Blocking bus diagnostic.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_gpio_i2c --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_gpio_i2c --async-gpio-i2c --log k210-hal/hardware/async-gpio-i2c-sram-test.log
```

See the [hardware record](../k210-hal/hardware/async-gpio-i2c-validation.md).

## Async SPI and camera DMA

`examples/async_peripherals.rs` supplies the runtime glue for the HAL's async
SPI0/1 buses and GC0328 frame acquisition. It binds DMAC IRQs 27/28 and DVP IRQ 24
through the HAL's typed binding traits, dispatches them through PLIC, and runs a
2 ms heartbeat task alongside transfers. The HAL owns all peripheral state.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_peripherals --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_peripherals --async-peripherals
```

The example checks SPI0/1 internal loopback across modes, rates, block tails,
in-place/unequal buffers, cancellation and recovery; it checks device CS release
on cancellation. It then converts the controller back to blocking mode for LCD
output while camera frame DMA awaits DVP interrupts. Sensor/LCD initialization
and LCD blitting still block. A cancelled camera capture completes into its
retained buffer and is claimed by the next call. See the HAL README for static
uncached storage and whole-controller ownership requirements, and the
[hardware record](../k210-hal/hardware/async-peripherals-validation.md).

## Async accelerators

`examples/async_accelerators.rs` binds KPU calculation IRQ 25, APU readiness IRQ 5
(shared with I2S0), and system DMAC IRQs 27/28. A 2 ms timer task runs alongside
FFT impulse/inverse/tone tests, KPU convolution/pooling tests, microphone and
sixteen-direction sample capture. Masked completion IRQs force pending-future
cancellation to test cleanup and recovery. It then runs a live microphone-to-FFT
loop with concurrent KPU identity layers checked numerically, logging audio blocks,
peak bins, IRQ counts and timer progress.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_accelerators --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_accelerators --async-accelerators
```

The HAL owns all peripheral state. APU/FFT use the same exclusive AsyncDma owner
as SPI, so these transfers serialize. KPU runs independently. A cancelled KPU
layer must be collected with `finish_pending().await`; a cancelled APU read needs
`recover(&mut dma)` and a path restart. FFT cancellation resets DMA/FFT. Caller
buffers never become live DMA targets. Sensor setup, KPU parameter/upload copies
and CPU model operators remain synchronous. The kmodel runtime has a separate run_async path for KPU IRQ/FIFO-DMA execution. See the [hardware record](../k210-hal/hardware/async-accelerators-validation.md).

## Embassy LCD audio spectrum

`examples/async_spectrum.rs` ports the original Maix Dock spectrum display to
Embassy. The spectrum task awaits async APU microphone capture and 512-point
hardware FFT DMA, then presents the LCD bars and white peak markers through async DMA.
It reuses the HAL example's DC removal, Q15 Hann window, gain, frequency/level
analysis and smoothing. A separate 2 ms timer/LED task runs alongside it.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_spectrum --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_spectrum --embassy-spectrum --log k210-hal/hardware/embassy-spectrum-sram-test.log
```

PLIC 5 handles APU readiness; 27/28 handle DMA completion. Embassy Instant/timeouts
replace direct CLINT polling. Each capture has a 500 ms deadline; cancelled/failed
reads recover the APU and retry after an async delay. FFT has a 100 ms deadline.
The task stops capture during drawing to keep independent blocks fresh. LCD reset
and initialization use async delays/commands. Text and shapes draw to a cached
Canvas; one bounding rectangle of changed pixels is staged and sent by DMA at
`present().await`. The separate 300 KiB uncached LCD staging is permanently retained.
All LCD pixel data uses a continuous transfer, including odd-size regions. The
example tests dropping an active pixel DMA and recovery before starting the viewer.
The diagnostic console remains synchronous. This is a block-spectrum viewer with
gaps during drawing/display, rather than a continuous audio recorder.

The original port measured about 29.6 FPS with polling LCD output; the async DMA
LCD version runs at a similar rate with timer and idle/IRQ progress. See the
[async LCD record](../k210-hal/hardware/async-lcd-validation.md) and original
[spectrum port record](../k210-hal/hardware/embassy-spectrum-validation.md).
Keep APU PLIC source 5 masked until its new HAL owner is initialized; an inherited
APU event must not dispatch through an unowned handler during LCD setup.

## Embassy face detection

The [UltraFace model in k210-burn](../k210-burn/models/ultraface/README.md) contains the
interrupt driven UltraFace camera and LCD example and its board results.

`examples/async_face.rs` ports the full 320×240 YOLOv2 face demo to async camera,
KPU model execution and LCD DMA. The paired RGB565/RGB888 camera pipeline arms the
alternate pair before returning a completed frame, overlapping capture with
inference and display. All yellow boxes, FACE confidence labels and the top status
bar are composed into the completed frame before one full LCD transfer.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_face --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_face --embassy-face --log k210-hal/hardware/embassy-face-sram-test.log
```

The example keeps full-resolution input, the resident uncached face model and
390 MHz KPU preset. The Maix Dock run measured about 28 FPS using a 15 MHz
maximum LCD pixel clock, while panel commands and register arguments remain
capped at 10 MHz. FPS uses CLINT wall time and the runner independently measures
serial frame-counter progress. A separate 2 ms timer/LED task runs throughout
inference and LCD transfers. KPU and DVP PLIC sources 25/24 are unmasked only after their HAL
owners exist; DMAC uses 27/28. Sensor configuration and CPU model operators,
uploads, decoding and overlays remain synchronous. Long capture/inference/display
waits use runtime deadlines.

`Runtime::run_async(&mut kpu, &mut dma, input)` awaits KPU calculation interrupts
between SRAM layers and uses native KPU output FIFO DMA for CPU-bound tensors.
The latter has a 16 KiB bound and uses retained DMA staging, not caller pointers.
The async DMA workspace is now 20 KiB (default Blocking-only stays 4 KiB). FIFO
output cancellation poisons KPU until restart; SRAM-layer cancellation can be
collected with finish_pending. Startup tests compare async with a blocking golden,
check multi-load arithmetic, verify resident/copied parameters, and exercise
capture/inference cancellation and paired-frame isolation. See the
[hardware record](../k210-hal/hardware/embassy-face-validation.md).

## ESP8285 AT sockets

`examples/async_wifi.rs` uses the onboard M1W ESP8285's existing AT firmware;
it does not use ESP-Hosted or replace ESP firmware. The HAL's `async` feature
exports `wifi::AsyncMaixDockWifi` and generic `wifi::AsyncEspAt<T, D>`. They
provide async scan/join/IPv4/DNS/connect/send/receive/close and standard
`embedded-io-async` Read/Write on the one open TCP connection. These are offloaded
sockets, not an `embassy-net` Ethernet/IP device. Blocking APIs stay available.

The board adapter owns UART2 and IO0/6/7/8. Install typed `wifi::InterruptHandler`
for PLIC **12**, unmask after constructing the owner, and call reset().await
then initialize().await. UART2 RX interrupts drain into a retained 8 KiB ring,
including while other tasks run. AT framing reuses the blocking driver's pure
parsers and event/state logic with the same length bounds. Empty byte RX/full TX waits yield with
an injected async DelayNs in 100 us steps; TCP Read retries empty/open receives
after 1 ms. This is cooperative timed waiting, not UART-ready-waker suspension.
No Embassy dependency is added to the HAL. Keep hardware/PLIC ownership on hart 0.

The AT parser retains a separate 4 KiB active payload queue. The stock AT 1.6.2
firmware uses active receive; passive mode is negotiated where supported. There
is no background AT parser task: keep calling the socket API while traffic can
arrive, and apply application backpressure. The interrupt ring protects bounded
gaps, not an unbounded remote stream. UART errors, overflow, malformed framing
and command timeout fault the session. Cancelling or forgetting an operation
also leaves a stored poison flag, preventing a new command on a partial stream.
Complete reset().await to recover; the old socket is lost. Close before opening
the next connection; one mutable owner serializes all AT operations.

For the hardware echo test, copy `.cargo/wifi.example.toml` to the Git-ignored
`.cargo/wifi.local.toml`, fill its `[env]` entries locally, and use:

```sh
cargo --config .cargo/wifi.local.toml build --locked -p embassy-kendryte --release --features hardware-examples --example async_wifi --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_wifi --async-wifi --log k210-hal/hardware/embassy-wifi-sram-test.log
```

Settings: K210_WIFI_SSID, K210_WIFI_PASSWORD, K210_TCP_ECHO_HOST and
K210_TCP_ECHO_PORT. The optional Cargo config is never loaded automatically.
Credentials are compiled into this local test image; keep the ELF private.
The example sends no credentials, SSIDs, addresses or MACs to its console.
It joins with volatile CWJAP_CUR, tests binary echo over three connections,
checks heartbeat progress and requires no UART drops. The echo server must be
reachable from the Wi-Fi network, including any host firewall. Missing settings
skip network tests; the runner requires real socket PASS markers to succeed.
The board passed three binary echo connections with concurrent timers and zero
UART drops against a same-subnet listener; see the
[hardware record](../k210-hal/hardware/embassy-wifi-validation.md).

## Volatile ESP AT baud switching

After initialization and before opening a socket, call
`let actual = wifi.set_baud(921600).await?;`. This coordinates ESP8285
`AT+UART_CUR` and UART2, then verifies the new rate with AT and UART_CUR?.
`wifi.baud()` reports the actual K210 divisor rate. The USB console stays at
115200. Rates must be representable within 2%; the adapter accepts 9600 through
4500000, with **460800 and 921600 tested on stock AT 1.6.2**. There is no hardware
flow control. Keep draining received data; a higher baud does not remove buffer
limits or the need to yield to the RX interrupt.

Close the socket before switching. Invalid rates and an allocated socket are
rejected before changing the link. A failed or cancelled handoff requires
`wifi.reset().await` followed by initialization and joining again. Reset also
restores UART2 to the board's saved 115200 boot rate. This uses volatile settings;
UART_DEF and ESP flash are never written. UART2 is reset and reinitialized while
the peer is quiet, and its RX interrupt is restored before verification.

The dedicated example tests three binary echo connections per rate, checks all
16,899 echoed payload bytes at each rate, asserts no UART ring drops and timer
progress, and tests cancellation and high-speed reset recovery:

```sh
cargo --config .cargo/wifi.local.toml build --locked -p embassy-kendryte --release --features hardware-examples --example async_wifi_baud --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_wifi_baud --wifi-baud --log k210-hal/hardware/embassy-wifi-baud-sram-test.log
```

See the [baud validation record](../k210-hal/hardware/embassy-wifi-baud-validation.md).

## Weather API on the LCD

`examples/async_weather.rs` joins Wi-Fi using the same private Cargo settings,
fetches current conditions directly from Open-Meteo, and renders a 320×240
weather dashboard using async LCD DMA. It needs no API key or local relay.
Vancouver is the default example location. To change it, add these string values
to the `[env]` section of `.cargo/wifi.local.toml`:

```toml
K210_WEATHER_LOCATION = "Vancouver"
K210_WEATHER_LATITUDE = "49.2827"
K210_WEATHER_LONGITUDE = "-123.1207"
```

```sh
cargo --config .cargo/wifi.local.toml build --locked -p embassy-kendryte --release --features hardware-examples --example async_weather --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_weather --weather --log k210-hal/hardware/embassy-weather-sram-test.log
```

Only K210_WIFI_SSID/password and the optional weather location are used; the
TCP echo endpoint is ignored. The display shows Celsius temperature, feels-like
temperature, relative humidity, wind in km/h, WMO conditions, the API's local
measurement timestamp, provider attribution and a refresh countdown. A separate
2 ms timer task runs during networking and LCD DMA. Updates occur every ten
minutes; failed requests retain the previous reading with a STALE label and
retry in 30 seconds, resetting the Wi-Fi session before reconnecting.

The example uses **plain HTTP on port 80** with the current socket driver;
weather responses are not TLS-authenticated. It requests identity encoding and
connection close, bounds the complete response to 4096 bytes, and accepts
Content-Length, EOF-delimited and chunked bodies. Unsupported encodings,
non-200 status, invalid/truncated framing and invalid/missing weather fields
produce an error screen/retry rather than fabricated readings. Location labels
are bounded ASCII, and coordinates are range-checked. An overall 90-second
network deadline also covers reset/join. Credentials are never logged, but the
locally built test ELF contains them and must remain private.

Open-Meteo's free API is intended for non-commercial use. See the
[API documentation](https://open-meteo.com/en/docs) for fields and usage terms,
and the [hardware record](../k210-hal/hardware/embassy-weather-validation.md)
for observed results and test coverage.

## Limits and next steps

Hart 1 must remain parked with the default single-hart backend. The optional
dual-hart backend supports two pinned executors with software-interrupt wakeups;
it does not provide task migration, interrupt-mode executors or peripheral
interrupt routing to hart 1. The camera/audio demos still run their tasks on
hart 0, even when the dual-hart backend is selected.

GPIOHS input waits, I2C0/1/2, UARTHS, UART1/2/3, SPI0/1, SPI SD/MMC, DVP,
KPU, APU, FFT, LCD, AES, SHA-256 and SPI3 NOR flash have async modes. Other peripheral APIs still block.
The Wi-Fi adapter adds its own interrupt-buffered UART2 transport. `async_blinky`
retains its polling console.

The core HAL retains its Rust 1.75 requirement. This crate requires the workspace's
pinned Rust 1.99.1 toolchain; lower versions have not been validated.

## Checks

```sh
cargo fmt --all --check
cargo test --locked --workspace --all-features --all-targets
cargo clippy --locked -p embassy-kendryte --release --all-features --lib --examples --target riscv64imac-unknown-none-elf -- -D warnings
```

RISC-V tests run through the SRAM example; the bare-metal target has no standard
Rust test harness. Host unit tests cover tick conversion, rounding, origin
handling and long-uptime arithmetic. HAL tests cover ring wrap/full behavior,
replacing a cancelled reader’s waker, and compile-time mode/binding separation.

The HAL also provides synchronous watchdog, RTC and PWM configuration/IRQ-service
APIs usable inside Embassy applications. PWM owns a TIMER bank; RTC uses source
20 and watchdogs sources 21/22. They do not consume the CLINT time driver. See
the [HAL guide](../k210-hal/README.md#watchdog-rtc-and-pwm).

## Crypto LCD dashboard

`async_crypto` exercises the HAL's Blocking and Async AES/SHA drivers, then
shows hash/cipher known-answer results and repeating throughput measurements
on the Maix Dock LCD. It also runs a separate 2 ms timer task throughout DMA.
No network, SD card or external wiring is needed beyond the standard LCD.

Run from the workspace root:

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_crypto --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_crypto --crypto --log k210-hal/hardware/async-crypto-sram-test.log
```

The runner loads SRAM only, checks serial test markers/echo and observes several
live updates. Tests include AES-128/192/256 ECB/CBC encryption and decryption,
SHA padding boundaries, 64 KiB multi-chunk operations, unaligned slices,
invalid input, masked-DMA-interrupt timeout recovery and Blocking/Async reuse.
AES also checks 3,072 operations across all input/output alignments modulo eight
and 16/32/48/64-byte tails, 72 operations around service/chunk boundaries, and
96 cancellation/recovery cycles across key sizes, modes and directions.
Fixtures use public NIST SP 800-38A vectors plus independently generated
OpenSSL/hashlib results. Regenerate them with
`python3 embassy-kendryte/tools/generate_crypto_vectors.py`, then `cargo fmt --all`.

On the tested 390 MHz board, optimized AES measures about 19.5–20.3 MiB/s
and native SHA DMA about 30 MiB/s in the latest build. Each rate covers repeated whole 64 KiB calls for at least 500 ms,
including staging, peripheral setup/reset and async overhead, excluding LCD
rendering. AES output comparisons run outside the timed interval; SHA digest
comparison is inside it. These are application throughput observations.
The footer also shows the previous complete round's duration in milliseconds
(zero for the first round). Serial `interval_us` measures the same start-to-start
interval, including LCD drawing/DMA, validation and UART. It is independent of
the per-operation throughput intervals and cumulative heartbeat/IRQ counters.
Add `--observe-seconds 180` to the runner for a three-minute soak.
AES uses native output DMA; SHA uses native input DMA with sixteen-beat
32-bit bursts and 4 KiB chunks. Smaller bursts stalled in the initial driver. See the
[HAL API guide](../k210-hal/README.md#aes-and-sha-256) and
[SHA validation](../k210-hal/hardware/sha-native-validation.md) and
[AES optimization record](../k210-hal/hardware/aes-fast-validation.md).

## Read-only flash DMA example

`async_flash` uses the HAL's SPI3 CS0 transport and `Flash<_,_,Async>` protocol,
with Embassy only supplying the executor, timers and delay. It compares DMA
reads to a blocking reference, checks 1/10/25 MHz requested clocks, TX FIFO and
page-command lengths, boundary reads, SFDP, cancellation, masked-IRQ recovery,
mode conversion and repeated 1 MiB integrity passes. A 2 ms heartbeat runs
throughout async operations. Results are printed over UART, with no LCD UI.

```sh
cargo build --locked -p embassy-kendryte --features hardware-examples --release --example async_flash --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_flash --async-flash --log k210-hal/hardware/flash-async-sram-test.log
```

The example is loaded into SRAM and never sends WREN, program, erase or unlock.
TX tests use continuous read-status clocks; recovery sends WRDI, which only
clears the volatile write-enable latch. Neither changes flash-array bytes.
The installed MaixPy/filesystem is preserved. The observed C8 60 18 part has
16 MiB capacity; reads measured about 2.3 MiB/s at 24.375 MHz actual SPI clock.
See the [HAL guide](../k210-hal/README.md#spi3-nor-flash) and
[board record](../k210-hal/hardware/flash-validation.md).
