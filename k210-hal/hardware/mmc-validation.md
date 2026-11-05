# SPI SD/MMC storage validation

Date: 2026-10-29. Board: connected Sipeed Maix Dock M1W, 390 MHz CPU under the
SRAM loader. Rust 1.99.1, riscv64imac-unknown-none-elf, workspace F/D flags.
The final transcript is [mmc-sram-test.log](mmc-sram-test.log).

## Hardware checks

The inserted card initializes as SDHC with **15,523,840 sectors**, each 512 bytes:
**7,948,206,080 bytes** (an 8 GB card). SPI1 uses IO27=SCK, IO28=MOSI,
IO26=MISO and IO29=GPIOHS9 CS. Initial requested clock is 400 kHz (399590 Hz
at these boot clocks), then 10 MHz (9.75 MHz). Divider rates are calculated,
not measured with a scope. The requested data clock is also capped by the
CSD transfer-speed limit.

The SRAM example checks:

- CMD0/CMD8/ACMD41 initialization, powered/compatible OCR, high-capacity block
  addressing, CMD59 CRC enable, CSD/CID data CRC16 and embedded register CRC7.
- Two sector-zero reads match exactly with valid data CRC16.
- Consecutive sectors 0/1 can be read, and sector zero matches the first read.
- The final sector (LBA 15,523,839) reads with valid CRC16.
- Out-of-range requests are rejected and all four slot pads remain exclusively
  claimed. UART echo confirms the diagnostic reaches completion.

No CMD24 write, erase, formatting or filesystem-write operation is called by
this diagnostic. No sector contents, filenames, CID or card serial number are
printed. Neither K210 flash nor ESP8285 firmware is changed.

An initial pin-map error selected IO25 instead of the actual CS at IO29. After
correcting that, comparison with vendor routing exposed a general SPI pad-enable
bug: the data pads need active-low OE/IE inversion. The driver now matches
Kendryte's SPI data-pad configuration (OE_INV/IE_INV), and external card data
passes both register/data CRC checks. Previous SPI loopback checked the internal
controller path and could not validate this physical pad routing. The dedicated
SPI regression example is rerun after this correction; external SD checks
exercise SPI1 in mode 0, not every SPI mode or SPI0 external device.

Software verification passes 83 checks: 65 library tests, 11 documentation
tests and seven example tests. Host/RISC-V Clippy, all release example builds,
Rust 1.75 library checks on both targets, documentation and release integrity
checks pass. Hardware write verification remains outside this result.

## Software coverage and limitations

A scripted SPI card model covers SD v1, SD v2 standard-capacity, SDHC and legacy
byte-addressed MMC initialization, command CRC vectors, CSD capacity boundaries
including 2^32 SDXC sectors, byte/block addressing, CRC read failure/retry,
sector-write/readback, programming busy waits/timeouts, write rejection and
CMD13 errors, CSD protection, range validation, CS cleanup and explicit
reinitialization after faults.

**Physical writes were not tested**, preserving the user's existing card data.
Write behavior is checked against the model rather than real flash programming.
Only the inserted SDHC card was physically tested; SDSC/legacy MMC and maximum
SDXC capacity are host-tested. No native SD/MMC/eMMC, EXT_CSD/high-capacity MMC,
SDUC, DMA, multi-block streaming, filesystem or FAT/exFAT implementation is
provided. Cards must support the SPI protocol; no UHS/high-speed switching is
attempted. The CSD's protection bits are checked, not an external mechanical
write-protect switch. Hot removal is not detected automatically.

Writes deliberately overwrite LBAs. They may partially complete on error/power
loss, and multi-sector calls can leave earlier sectors committed. Write errors
fault the session; explicitly reinitialize before recovery. Read CRC errors
consume the complete transfer and can be retried. Transport/CS/timeouts fault
it. Card ready/token/programming polls default to 500 ms and initialization
polling to 2 s; the SPI transport has its own bounded transfer timeout.

References:

- [SD Association simplified physical-layer specification](https://www.sdcard.org/cms/wp-content/themes/sdcard-org/dl.php?f=Part1_Physical_Layer_Simplified_Specification_Ver5.10.pdf)
- [Sipeed SD/FPIOA allocation](https://wiki.sipeed.com/soft/maixpy/en/api_reference/builtin_py/fm.html)
- [Kendryte SPI data-pad enable configuration](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/fpioa.c)
