# Streamed SD reads and smooth LCD progress

Tested 2026-10-31 on the connected Maix Dock M1W and its SDHC card, using
SRAM loading and the existing USB/hub connection. No flash programming or card
sector writes, erases or formatting were performed. Card contents, CID and card
serial number are not logged.

## Measured application performance

The benchmark reads successive 8 MiB windows with CRC checking, async SPI1 DMA,
concurrent 2 ms timer activity and incremental LCD rendering. Initialization,
initial screen setup and the three-second completion hold are excluded. LCD
updates, CRC and task scheduling during a pass are included. Different windows
can have different card latency; this is not a raw SPI throughput measurement.

| Configuration/pass | Bytes | Elapsed | Rate | Measured UI updates/s |
| --- | ---: | ---: | ---: | ---: |
| Previous single-sector, requested 10 MHz | 8,388,608 | 27.563 s | 297 KiB/s | about 3.7 |
| Streamed, requested 20 MHz, pass 1 | 8,388,608 | 7.510 s | 1090 KiB/s | 29.9 |
| Streamed, pass 2 | 8,388,608 | 6.772 s | 1209 KiB/s | 29.9 |
| Streamed, pass 3 | 8,388,608 | 6.626 s | 1236 KiB/s | 30.0 |
| Streamed, pass 4 | 8,388,608 | 6.652 s | 1231 KiB/s | 30.0 |

The first window improves by about 3.7×. Later windows reach about 4.2× the old
baseline. Pass 3 spent 6.328 s awaiting card reads and 0.256 s rendering updates.
All four complete passes and the observed fifth partial pass had no reported
read retries or CRC failures. The user confirmed the faster display is **clean
and smooth**. The runner also passed console UART echo and live-update checks.

Transcripts: [previous baseline](sd-lcd-sram-test.log),
[optimized benchmark](sd-lcd-fast-sram-test.log).

## Initial 20 MHz changes

- Async SD batches use CMD18 followed by CMD12, checking each sector's CRC16.
  Single-sector reads and legacy MMC batches retain CMD17. Writes retain CMD24.
- CMD12 skips its SPI stuff byte, validates the response and waits for busy
  release. Initialization attempts CMD12 before partial-frame draining and CMD0
  to recover a stream retained across cancellation or MCU restart.
- CRC16 uses a compile-time 256-entry table (512 bytes), checked against an
  independent bitwise reference. CRC checking remains enabled.
- Data-token polling makes a bounded short probe before delayed retries; it
  retains monotonic deadlines and timeout-bounded SPI operations.
- The example requests a 20 MHz card clock, capped by CSD and bus divider.
  The driver default remains 10 MHz. LCD SPI0 remains at its tested 10 MHz.
- LCD updates target 30 Hz using absolute deadlines. Serial progress is limited
  to once per second. The known-clean glyph-tile diff and single-pixel bar writes
  are retained. UI update counts measure application drawing, not panel refresh.

Protocol reference: [Elm-Chan SPI SD/MMC guide](https://elm-chan.org/docs/mmc/mmc_e.html)
for CMD18/CMD12 and the CMD12 stuff byte.

## Integrity and recovery checks

The expanded [read-only hardware diagnostic](async-mmc-stream-sram-test.log)
passed sixteen streamed sectors compared individually with CMD17, a sixteen-sector
batch ending at the card's final sector, live CMD18 cancellation followed by
reinitialization and repeat comparison, bounds checks, CS/DMA cleanup, forced
DMA timeout/recovery and concurrent timers. Each sector was CRC checked.

Host fixtures cover SD v1/v2/SDHC and legacy MMC addressing, stream CRC failure,
CMD12 rejection, checked-prefix preservation, and dropped/forgotten stream
recovery. A streamed read copies each checked sector before final CMD12/cleanup;
a prefix can be visible after a later error or cancellation. Reinitialization is
required before reuse after any async protocol/transport failure or cancellation.
Recovery of every card fault without a power cycle is not guaranteed.

89 workspace library tests, 16 doctests and nine Python transport tests passed.
Host all-target and changed RV64 example Clippy, all RV64 example builds,
warning-denied API docs, formatting, package verification and release hygiene
passed. Isolated package checks retain Rust 1.75 Blocking and 1.81 async support.
The existing RV64 unstable +f/+d notices remain.

## Follow-up: 25 MHz, larger batches and combined frames

The same board/card was retested with a requested 25 MHz clock, 64-sector
batches (32 KiB rather than 8 KiB) and a single SPI read for payload plus CRC.
The diagnostic observed the live SPI1 baud divider **16**, corresponding to
**24.375 MHz** from the Dock's 390 MHz SPI source. The CSD clock cap remains
in effect and the driver default remains 10 MHz. The API ceiling is now 25 MHz
for both Blocking and Async mode.

The async SPI staging chunk grows from 512 to 1024 bytes so a 514-byte sector
frame actually fits one DMA operation. This grows the retained async DMA workspace
from 18 to **20 KiB**; Blocking-only remains 4 KiB. Payload bytes are copied only
after CRC validation. Register payload/CRC reads are combined too. The benchmark
application buffer grows by 24 KiB. LCD rendering and its SPI clock are unchanged.

| 25 MHz pass | Elapsed for 8 MiB | Rate | UI updates/s |
| --- | ---: | ---: | ---: |
| 1 | 5.170 s | 1584 KiB/s | 29.9 |
| 2 | 4.989 s | 1642 KiB/s | 29.8 |
| 3 | 4.958 s | 1652 KiB/s | 29.8 |
| 4 | 4.961 s | 1651 KiB/s | 29.8 |
| 5 | 4.961 s | 1651 KiB/s | 29.8 |

First-window throughput improves another **45%** versus the 20 MHz result;
pass 3 improves **34%** versus its corresponding earlier window. These runs
measure the three changes together; they do not isolate each change's gain.
Five complete passes (40 MiB) plus a sixth partial pass had no reported read
retries or CRC failures; the runner passed live-update and UART echo checks.
The user confirmed the 25 MHz/64-sector benchmark display is **clean and smooth**.
Pass 3 spent 4.691 s awaiting reads and 0.236 s drawing. See the
[25 MHz benchmark transcript](sd-lcd-25mhz-sram-test.log).

The [25 MHz integrity diagnostic](async-mmc-25mhz-sram-test.log) passed:

- 64 streamed sectors compared with independent CMD17 reads, followed by
  256 repeated 64-sector batches: **8 MiB checked byte-for-byte**, with CRC.
- A 64-sector batch ending at the card's final sector.
- Stream cancellation/reinitialization, bounds, CS/DMA cleanup, forced timeout
  recovery, concurrent timers and UART echo.

An initial diagnostic assertion incorrectly observed the bus clock after
`release()`, which deliberately resets it to 400 kHz. The corrected test checks
the live divider before release; the full rerun passes.

90 workspace unit tests, 16 doctests and nine Python transport tests passed.
Host and changed RV64 example Clippy, all RV64 example builds, warning-denied
docs, package verification, formatting and release hygiene passed. Isolated
Rust 1.75 Blocking and 1.81 async checks passed. Protocol fixtures also check
64-sector batches, CRC failure preservation, combined payload/CRC bus calls,
and acceptance of 25 MHz/rejection above 25 MHz before card I/O.

## Follow-up: lower-overhead SPI transport

The clock remains 24.375 MHz and the benchmark retains 64-sector batches and
CRC checking. Three transport changes reduce software and memory traffic:

- Control transfers up to 16 bytes use a bounded FIFO poll instead of starting
  DMA and waiting for an interrupt. Each poll is bounded and yields if hardware
  is slow; cancellation stops SSI. Longer transfers retain IRQ-driven DMA.
- Read-only DMA uses one retained all-ones TX word with a fixed source address,
  avoiding the uncached per-sector dummy-TX fill.
- Even-length DMA reads use 16-bit SPI hardware frames and unpack each received
  word MSB first. This halves FIFO/DMA word traffic without changing the byte
  stream or the public byte-oriented SPI API. Odd reads remain eight-bit.

The FIFO/fixed-source intermediate version measured 1767–1856 KiB/s over six
complete 8 MiB passes, with 29.8–29.9 UI updates/s. See the
[intermediate benchmark](sd-lcd-fifo-sram-test.log).

Final measurements from the [paired-read benchmark](sd-lcd-paired-sram-test.log):

| Final pass | Elapsed for 8 MiB | Rate | UI updates/s |
| --- | ---: | ---: | ---: |
| 1 | 4.417 s | 1854 KiB/s | 29.8 |
| 2 | 4.238 s | 1932 KiB/s | 29.9 |
| 3 | 4.199 s | 1950 KiB/s | 30.0 |
| 4 | 4.204 s | 1948 KiB/s | 29.9 |
| 5 | 4.199 s | 1950 KiB/s | 30.0 |
| 6 | 4.198 s | 1951 KiB/s | 30.0 |

Six complete passes (48 MiB) and the observed seventh partial pass had no read
retries or CRC failures. The runner passed live-update and console echo checks.
The user confirmed the final paired-read benchmark display is **clean and smooth**
at approximately 1.9 MiB/s and 30 UI updates/s.
Throughput is 17–18% higher than the corresponding previous 25 MHz windows;
the best completed pass reaches 1951 KiB/s (about 1.91 MiB/s).

The raw 24.375 MHz one-bit SPI ceiling is 3,046,875 bytes/s, or about
2975 KiB/s. This ceiling excludes protocol, card latency, CRC, copies, scheduling
and drawing. The final application reaches about 65–66% of it, versus about 56%
before this follow-up. This is an integrated application measurement, not raw
bus utilization, and the changes were measured together rather than isolated.
There is no increase in clock or DMA workspace size in this follow-up.

The final [SD integrity test](async-mmc-paired-sram-test.log) passed 8 MiB of
CRC-checked byte-for-byte comparisons, repeated single reads, 64-sector batches,
end-of-card reads, stream cancellation/reinitialization, bounds, CS/DMA cleanup,
forced timeout recovery, concurrent timers and UART echo. The repeated-sector
phase took 136 DMA handler services, versus 1971 in the previous 25 MHz run;
counts vary with timing, but the byte-sized polling no longer uses DMA IRQs.

The final [SPI0/SPI1 board test](async-spi-paired-sram-test.log) passed all four
modes at requested 100 kHz, 1 MHz, 10 MHz and 25 MHz; lengths 0/1/3/15/16/17,
31/32/33, 511/512/513/514 and 1024/1025; read-only all-ones checks, in-place and
unequal-length transfers, short FIFO and long DMA cancellation/recovery, and
GPIO CS cleanup. Camera IRQ capture and UART echo also passed afterward.

90 workspace library tests, 16 doctests, nine Python transport tests, host
all-target and changed RV64 example Clippy, all RV64 example builds, API docs
with warnings denied, formatting, packaging and release hygiene passed. Isolated
Rust 1.75 Blocking and 1.81 async checks passed. Existing +f/+d compiler notices
remain. Firmware and all SD tests were loaded into SRAM; no sectors were written.

## Reproduce

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_mmc --example async_sd_lcd --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_mmc --async-mmc --log k210-hal/hardware/async-mmc-paired-sram-test.log
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_sd_lcd --sd-lcd --log k210-hal/hardware/sd-lcd-paired-sram-test.log
```

The benchmark continues running after the observer exits. Performance on other
cards is not established. Native SDIO/eMMC, filesystem integration and streamed
multi-sector writes are outside this change.
