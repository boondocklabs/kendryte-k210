# Async SPI SD/MMC — Maix Dock M1W

Tested 2026-10-31 using K210 SRAM only, over the existing USB/hub connection.
No K210 flash, ESP flash, card sectors, erase or formatting writes were issued.
The card's CID, serial number and sector contents are not logged. The diagnostic
only invokes card initialization and reads; write APIs run in host fixtures.

## Hardware result

[Transcript](async-mmc-sram-test.log):

- SDHC, 15523840 sectors, 7948206080 bytes (nominal 8 GB), not CSD-write-protected.
- Cancelled initialization, checked poison/CS/DMA state, then successful init.
- Sector zero baseline followed by 64 exact repeat comparisons with CRC16 checks.
- Two consecutive sectors, compared individually, and the card's final sector.
- 2066 DMA handler events during the repeated/consecutive/final read phase;
  the concurrent 2 ms heartbeat reached 67. Counts can vary with response timing.
- Out-of-range single and multiple reads fail before I/O and leave the card usable.
- Cancelled read leaves the caller's block unchanged, CS high, DMA channels 0/1
  stopped, and the session faulted. A new read is rejected until reinitialization.
  After reinitialization, sector zero still equals the original baseline.
- A second configuration runs at 100 kHz with a 5 ms operation deadline. A
  512-byte SPI DMA read exceeds that deadline, returns Timeout, stops DMA,
  deasserts CS and preserves the caller block. Default-rate reinitialization
  restores a correct sector-zero read.
- Independent console UART RX/TX echo passed after all card tests.

The first cancellation run exposed CMD0 ResponseTimeout during reinitialization.
CS-high startup clocks alone did not recover the card. The final initialization
additionally sends 1024 all-one dummy bytes with CS low, in 32-byte chunks, to
finish a partial frame before CMD0. The complete rerun passes. A host regression
models retained data containing 0xff bytes, which cannot be used by themselves
as proof that the card is accepting commands. Recovery of every possible card
fault without power cycling is not guaranteed.

## Structure and limits

`Card<B,C,D>` remains Blocking. Feature-gated `AsyncCard` / `Card<B,C,D,Async>`
uses async SPI and delay traits without an Embassy dependency. The Dock helper
borrows AsyncDma through SPI1, using IRQs 27/28 and reserved uncached staging.
The card exclusively owns its bus and GPIO chip select. Read staging is 512
bytes on the task stack, with no heap. It validates CRC before copying to caller
memory. Selected-session guards deassert CS on Drop; a stored busy flag blocks
reuse after forgotten futures. initialize aborts retained transport activity.

All returned operation errors fault Async mode until reinitialization. Completed
multi-block prefixes can remain visible; writes may partially program/commit
before an error or cancellation. Timeouts bound individual SPI calls and card
response waits, not the full multi-block request. Application-level overall
timeouts are supported through cancellation. Native SDIO/eMMC, filesystems,
erase/format and card-detect/hotplug handling are absent. Streaming SD reads
were added in the subsequent [performance validation](sd-lcd-performance-validation.md);
this section records the original single-sector baseline. Physical validation covers this SDHC card's reads and recovery;
SDSC/SD v1/legacy MMC and all writes are tested with host protocol fixtures.

## Reproduction

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_mmc --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_mmc --async-mmc --log k210-hal/hardware/async-mmc-sram-test.log
```

## Software verification

85 workspace library tests and 16 doctests passed. Five new async protocol tests
cover card families/address modes, write CRC/status/busy/protection, cancellation
and forgetting, unchanged outputs/CS cleanup on faults, and partial-frame reset
recovery. Host all-target Clippy, RV64 diagnostic Clippy, all RV64 workspace
example builds, documentation with warnings denied, packaging, formatting,
release hygiene and nine Python transport tests passed. Isolated RV64 checks
retain Rust 1.75 Blocking and 1.81 async support. Existing unstable +f/+d
compiler notices are unchanged.

## LCD progress/rate benchmark

`embassy-kendryte/examples/async_sd_lcd.rs` runs sequential read-only 8 MiB
windows, advancing through the card and wrapping at the end. It shows capacity,
percentage, a progress bar, MiB transferred, average KiB/s, elapsed time and pass
status. Each sector has a data CRC check. Error messages retry initialization
after five seconds. A completed pass remains visible for three seconds.

The [LCD benchmark transcript](sd-lcd-sram-test.log) records a complete first
pass of **8388608 bytes in 27563 ms**, **297 KiB/s** with CRC, scheduling and
prior LCD updates included. It continued into a second window, with live timer
progress and UART echo. Initialization/initial screen setup and the three-second
hold are outside the transfer timing. This is an integrated application rate,
not raw SPI throughput. No sector data, CID or card serial is printed.

SD retains the exclusive AsyncDma loan for SPI1. The separate SPI0 LCD uses
small polling writes, avoiding concurrent ownership of the DMAC. The first UI
version cleared fields before repainting and sent long solid-color bursts;
the user reported update flicker and stripes in the bar. The revised UI composes
glyphs in small RAM tiles, compares old/new pixels and writes only differences.
The bar paints only changed columns with single-pixel writes. No full-screen
framebuffer or additional DMA ownership is introduced. The user confirmed the
revised text updates and bar are **clean and stable**.

RV64 build and Clippy passed for the LCD example; release hygiene and SRAM
runner live-update/full-pass checks passed. Firmware is left running the
benchmark. This example never calls the card's write methods.

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_sd_lcd --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_sd_lcd --sd-lcd --log k210-hal/hardware/sd-lcd-sram-test.log
```
