# SPI3 NOR flash validation — Maix Dock M1W

The read-only diagnostics were tested 2026-10-31 on the existing USB connection,
at the boot 390 MHz CPU setting. All diagnostic firmware was loaded into SRAM.
Those runs preserved the installed MaixPy and flash filesystem: neither
diagnostic issued an array write, program, or erase command. A separate flash
boot write was tested on 2026-11-27, as recorded below.

## Driver scope

`flash::Flash` defaults to Blocking and adds an Async mode with the HAL `async`
feature. Both implement their corresponding embedded-storage ReadNorFlash and
NorFlash traits. The supported JEDEC table covers W25Q/GD25Q/GD25LQ-style IDs
with 1–16 MiB density, 256-byte pages, 4 KiB erase and 24-bit addresses. Unknown
IDs and larger densities are rejected. SFDP is available for raw inspection;
geometry is not guessed from incomplete SFDP tables. No quad writes, XIP, chip erase,
4-byte addressing, suspend/resume or automatic protection removal is provided.

`Spi3` owns the fixed flash bus and CS0, separate from FPIOA/SPI0/DVP. Its
DFS/TMOD fields differ from SPI0/1. Construction is unsafe: both harts must
execute from SRAM or be parked and no XIP access or mapped-flash references
may remain. Drop does not restore inherited XIP settings.

Blocking commands mask local interrupts until CS is released to prevent FIFO
starvation gaps. Async commands use native TX request 7 / RX request 6 and
private DMA channels 0/1 with PLIC 27/28. Read commands are preloaded before
native EEPROM receive mode automatically clocks the requested bytes. Complete
TX commands/payloads are staged in uncached memory before starting DMA. RX uses
retained u32 staging and copies out only after a completed transfer. The shared
async workspace remains 20 KiB. Caller slices are never hardware DMA pointers.

## Board observations

The chip returned JEDEC **C8 60 18**, a **16 MiB GD25LQ128-family** device;
the exact revision suffix was not determined. SFDP returned its expected
`SFDP` signature. Initial status was 00. No unique-ID command or raw flash
contents were printed or saved.

## Quad-output read — 2026-11-27

The `maix_dock_qspi` diagnostic was uploaded to SRAM with `kprog sram` and
ran entirely from SRAM. It read status registers 1 and 2 as `00` and `02`,
respectively, so the flash Quad Enable bit was already set. The SPI3 source
was 390 MHz, and its highest even-divider rate below the K210's stated 100 MHz
limit was **97.5 MHz** (divider 4). At that rate, the read-only `0x6B` 1-1-4
Quad Output Fast Read matched ordinary `0x03` reads for 768 repeated 16-byte
samples across offsets 0, `0xf0` and `0x1000` with receiver sample delays
1, 2 and 3. Delays 0 and 4–8 mismatched at 97.5 MHz. Every tested rate from
9.75 through 65 MHz passed with delay 0. The host verified a UART echo.

An earlier 256-byte polling test passed at 9.75 MHz but overran SPI3's RX FIFO
at 13 MHz and above. Thus 97.5 MHz is the highest verified *clock rate for
short reads* on this board, not a verified sustained-read throughput. Longer
high-speed reads need DMA. The blocking `Spi3::read_quad` method uses a 65 MHz
default with 16-byte chunks: its 256-byte read matched the single-line
reference, and a normal SPI read still worked afterward. No XIP or quad
program operation was tested. No flash data or status registers were written
by this diagnostic.

The [blocking transcript](flash-blocking-sram-test.log) passes:

- JEDEC, density, page/erase geometry, status and raw SFDP reads.
- A non-blank/non-zero 4 KiB boot reference and exact comparisons for unaligned
  starts and lengths crossing word/FIFO/page boundaries, with output guards.
- Repeated reads of the final 4 KiB and bounds checks, including empty-at-end.
- Reads at requested 1 and 10 MHz, and forced 1 microsecond transfer timeout
  followed by controller reconfiguration and a successful reference read.
- A 260-byte TX transaction beginning with Read Status, followed only by FF
  dummy clocks. This exercises FIFO refilling without changing stored data.
- UART echo after the tests.

The [Embassy transcript](flash-async-sram-test.log) passes:

- DMA reads compared byte-for-byte with the blocking 4 KiB reference, at
  requested 1/10/25 MHz. Computed actual rates were 1/9.75/24.375 MHz; these are
  clock/divider readings, not oscilloscope measurements.
- RX sizes 1, 3, 7, 17, 33, 513, 1025 and 4096 with unaligned starts and guards;
  raw SFDP equality; repeated final-area fingerprints and end bounds.
- Native TX DMA at lengths around FIFO/page boundaries (4, 5, 19, 35, 36, 37,
  259 and 260 bytes), using Read Status plus FF dummy clocks only.
- 100 microsecond cancellation of a 4 KiB read: output remains untouched,
  DMAC channel enables, SSI enable, DMA enable and CS are clear, and recovery
  reads match the reference. Read cancellation does not poison the protocol.
- Completion IRQ 28 masked during a read, a 5 ms runtime timeout, clean teardown,
  IRQ restoration and successful recovery. Recovery uses WRDI (04), which
  clears only the volatile write-enable latch; status WIP/WEL then reads zero.
- Blocking/Async transport reuse at each speed, DMA IRQ service counts and a
  concurrent 2 ms timer task.
- A 1 MiB reference fingerprint using 1024-byte reads, followed by repeating
  4096-byte reads with matching FNV-1a fingerprints. Checksums stay in RAM;
  the log records only sizes, timings, clocks, heartbeat and IRQ counts.
- UART echo and at least three further live integrity passes after readiness.

At 24.375 MHz, sustained 1 MiB passes measured approximately **2370 KiB/s
(2.3 MiB/s)**. The interval includes status commands, driver setup, DMA staging,
copying and the CPU checksum. It excludes the 100 ms delay between passes.
This is an application observation from one board, not a guaranteed maximum.
The example reports over UART and does not update the LCD.

Blocking ELF SHA-256:
`2ca4a233ff28b7276ea796da618f994b8e7286421d5c728b35b81736b23f2593`.
Single-hart Embassy ELF SHA-256:
`48ec347934bd193dcfeb638af6a1b990bce4660bd41948b673caed7b738421df`.

## Flash boot write — 2026-11-27

The Rust `kprog flash` host tool loaded `maix_dock_flash_loader` into SRAM over
ROM UART, then programmed the live LCD spectrum example to SPI3 flash offset
zero. The application payload was 39,960 bytes; the K210 ROM image was 39,997
bytes including its header and SHA-256 trailer. The SRAM loader erased and
verified the ten 4 KiB sectors covering the image, programmed pages through the
blocking `flash::Flash` driver, and read the full image back for a host-matched
CRC32. The host reset the board into flash boot and observed
`PASS LIVE spectrum: microphone + APU + hardware FFT + LCD` and
`READY echo: live spectrum running` over UART. This replaced the previous
MaixPy boot firmware in those sectors. No backup was made.

Three initial attempts stopped before erase because a stray `0xff` byte preceded
the SRAM loader's `KFL1` image header. A read-only flash diagnostic after the
first failure still passed its nonblank boot reference and reported status 00.
The loader now synchronizes on the header magic and reports stage-specific
errors. The subsequent write, read-back verification and flash boot succeeded.
This validates one board and one image; power-cycle boot and async mutation
were not tested in this run.

## SPI3 execute in place — 2026-11-28

With SYSCTL PERI bit 15 set (register 0x50440058), the SPI3 window at
0x54000000 maps flash offset zero. Clearing the bit restores register access.
The earlier 0x55000000 probe ran with this bit clear and read CTRLR0.
The mux bit is defined in the [Kendryte SDK SYSCTL header](https://raw.githubusercontent.com/kendryte/kendryte-standalone-sdk/develop/lib/drivers/include/sysctl.h),
and the [U-Boot direct map proposal](https://lists.denx.de/pipermail/u-boot/2021-February/440104.html)
uses the controller base as the flash window.

On the Maix Dock, 32 bytes read as aligned 32-bit XIP words matched ordinary
SPI reads after reversing the bytes within each word. This was tested at
9.75 MHz with the 0x6B quad-output read opcode and eight dummy cycles.
The existing flash bytes at offset 0x1cc appeared as word 0x06008082 in the
XIP window. A jump to 0x540001cc fetched and executed the compressed RISC-V
return instruction (0x8082), returned to SRAM, and passed the UART echo.
The test used existing flash contents and performed no erase or program.
This verifies a direct instruction fetch on this board. An entire application
linked for XIP has yet to be tested.

Reproduce with `cargo run -p kendryte-k210 --release --features hardware-examples --example maix_dock_xip --target riscv64imac-unknown-none-elf`.
The instruction step requires suitable existing flash bytes and a set Quad
Enable bit.

### Boot the LCD spectrum from XIP

The ROM loads `maix_dock_xip_boot` into SRAM at `0x80000000`. The first stage
enables the SPI3 XIP mapping, copies the spectrum's initialized data into SRAM
at `0x80010000`, and jumps to the spectrum entry at `0x54000310`. The spectrum
startup clears BSS and sets up its stack. Its code stays in flash and DMA buffers
stay in uncached SRAM.

From the workspace root, build and flash with the workspace version of kprog:

```sh
cargo build -p kendryte-k210 --release --features hardware-examples \
  --example maix_dock_xip_boot --target riscv64imac-unknown-none-elf
K210_XIP_SPECTRUM=1 cargo build -p kendryte-k210 --release --features hardware-examples \
  --example maix_dock_spectrum --target riscv64imac-unknown-none-elf
cargo run -p kprog --release -- flash \
  --firmware target/riscv64imac-unknown-none-elf/release/examples/maix_dock_xip_boot \
  --xip-app target/riscv64imac-unknown-none-elf/release/examples/maix_dock_spectrum \
  --expect 'PASS LIVE spectrum'
```

This replaces the existing boot image at flash offset zero. The first stage
requires the NOR flash Quad Enable bit to be set. Keep the build variable unset
for the normal SRAM-linked spectrum build.

On the connected Maix Dock, the first stage was 420 bytes, the XIP code was
31,984 bytes, and the initialized data copied into SRAM was 7,976 bytes. The
40,744-byte combined image fit in the same ten 4 KiB sectors as the previous
spectrum image. kprog verified the flash readback, reset into flash boot, and
received `PASS LIVE spectrum` after the third microphone, FFT, and LCD frame.

## Mutation validation and limits

The blocking path's erase and program operations were exercised on the board as
described above. The host NOR model additionally checks page splitting, WREN/WEL sequencing,
complete-input 0-to-1 preflight, protection/CMP rejection, sector alignment,
read-back verification, busy polling, bounds and storage-trait operation.
Injected bus errors, denied WREN, failed verification, busy timeouts and
cancellation before/after accepted page programming latch a fault. Recovery
waits for idle, disables writing, retains already-changed bytes and does not
automatically retry or erase. Cancelled reads remain usable.

The driver never erases implicitly. A failed/cancelled mutation may have changed
a prefix; `recover()` cannot undo it. Storage layout and reserved firmware /
filesystem ranges are application responsibilities. There is no assumed spare
sector on this board, so the earlier diagnostic examples remain read-only.

## Software checks and reproduction

108 workspace unit tests (105 HAL and three runtime), 17 doctests (one ignored),
nine Python transport tests, all RV64 release example builds, host/RV64 Clippy,
warning-denied docs, formatting, source packaging and release hygiene pass.
The isolated HAL package checks on RV64 with Rust 1.75 Blocking and Rust 1.81
async. Storage trait crates are pinned to 0.3.1 / 0.4.1 because their newer patch
releases require Rust 1.87. Existing F/D target-feature notices remain.

Use the commands in [the HAL guide](../README.md#spi3-nor-flash) or
[Embassy example guide](../../embassy-kendryte/README.md#read-only-flash-dma-example).
Both diagnostic runner modes force `sram=True`; neither invokes a flash uploader.
The separate boot write used `kprog flash`.

Primary references: [Kendryte SPI driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/spi.c)
for SPI3 layout/EEPROM receive/DMA routing,
[Sipeed Maix Dock description](https://github.com/sipeed/sipeed_wiki/blob/main/docs/hardware/en/maix/maixpy_develop_kit_board/Maix_dock.md)
for the 128-Mbit onboard flash, and
[GigaDevice GD25LQ128 family](https://www.gigadevice.com/product/flash/spi-nor-flash/gd25lq128e).
The JEDEC ID and measured behavior above come from the connected board.
