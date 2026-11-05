# General-purpose SPI and I2C validation

Board: Sipeed Maix Dock, 26 MHz crystal, 390 MHz CPU, hart 1 parked, standard
GC0328 camera attached. Firmware executes in SRAM; MaixPy flash is preserved.
The final transcript is [buses-sram-test.log](buses-sram-test.log).
The bus checks were repeated on 2026-10-29 after moving SPI off the M1W Wi-Fi
pads (IO6/7/8); SPI now uses IO10/11/15 and GPIO CS uses IO16.

After adding storage support on 2026-10-29, SPI data-pad routing was corrected
for active-low OE/IE. The internal loopback checks below were repeated; external
mode-0 SPI1 operation is additionally validated by the SDHC card's CRC-checked
CSD/CID and sector reads. See [storage validation](mmc-validation.md).

## Hardware checks

- SPI0 and SPI1 internal serial loopback, with FPIOA SCK/MOSI/MISO on IO10/11/15.
  No external jumper is required. Both controllers pass all four clock modes
  at requested 100 kHz, 1 MHz and 10 MHz (configured rates 100 kHz, 1 MHz and
  9.75 MHz). Each case compares a 257-byte nonuniform pattern, checks in-place
  transfers, drains writes, verifies read dummy bytes, and tests unequal buffer
  lengths in both directions.
- A deliberately short 1 us timeout at 10 kHz returns Timeout. Restoring the
  normal timeout and 1 MHz clock produces exact loopback bytes again on both
  controllers. The controller is disabled on the error path.
- A GPIOHS0/IO16 chip select wraps SPI1 as an embedded-hal SpiDevice. A mixed
  write/delay/transfer transaction returns the expected loopback data. Host
  tests separately verify CS ordering, flush-before-delay and error cleanup.
- All three I2C controllers are routed in turn to camera IO41=SCL, IO40=SDA.
  I2C0 and I2C2 use configured 100 kHz; I2C1 uses configured 399590 Hz for a
  requested 400 kHz. These are calculated divider rates, not scope measurements.
  Each reads the GC0328 ID 0x9d at unshifted seven-bit address 0x21 using separate
  write/read transactions and a write-then-read repeated-start transaction.
- A 33-byte read after the ID-register pointer crosses multiple eight-entry
  FIFO loads and verifies the first byte is 0x9d. Other bytes depend on the
  sensor's register-read behavior and are not treated as a reference image.
- Reading unused address 0x7f returns AddressNack. A subsequent repeated-start
  camera-ID read succeeds on the same controller, proving abort cleanup.
- UART echo confirms every check completes.

An exploratory five-pair read/write transaction on GC0328 returned AddressNack
at the second write address, after the first ID read succeeded. This target
was therefore used to verify write-to-read repeated starts and long reads;
hardware support for arbitrary read-to-write target protocols is not claimed
from that sensor test. The generic engine's multi-operation ordering, merging,
read budgeting and repeated direction changes are covered by a host FIFO model.

Internal SPI loopback verifies the controllers and transfer logic, but does not
verify signal integrity on an external SPI device. No external logic analyzer,
I2C data-NACK/arbitration-loss injector or clock-stretching target was available.

## Implementation limits

SPI supports eight-bit MSB-first master transfers on SPI0/1, with GPIO chip
select through the Device wrapper. SPI0 exclusively owns DVP as well, because
it switches away from the fixed camera/LCD data path. SPI1 can coexist with
those peripherals on separate pads. SPI2 slave mode, SPI3 flash, DMA transfers,
other frame widths, dual/quad formats and asynchronous APIs are outside this
interface. Per-byte RX draining prevents receive overflow during writes.

I2C supports seven-bit master transfers up to 400 kHz on I2C0/1/2. K210's
DATA_CMD register has data bits 0..7 and a read-command bit 8, without the
explicit STOP/RESTART command bits found on newer DW controllers. Empty TX
FIFO ends the transfer; direction changes generate repeated START. The driver
masks local interrupts during FIFO pumping, limits outstanding reads to eight,
and reports premature STOP rather than silently splitting a transaction.
Adjacent operations of the same direction are merged. Empty operations do not
produce address-only probes. A long transaction can delay interrupt service;
there is no DMA, target/slave mode or ten-bit address implementation.

Both drivers use bounded cycle-counter timeouts and retain exclusive pad
claims. I2C disables and clears abort state after transfers, gives disable its
own bounded cleanup interval, and reports Faulted on subsequent calls if disable
could not be acknowledged. It does not generate GPIO recovery clocks for a
physically stuck bus. External pull-ups and correct bank voltage remain board
requirements; general-purpose bus constructors do not change bank voltage.

Host checks cover SPI divider/mode limits, device CS/delay/error ordering, I2C
clock/abort mapping, 147-command multi-operation FIFO pumping, starvation errors
and unexpected receive data. Library/docs/example regression checks and
host/RISC-V Clippy accompany release builds of all hardware examples. All
65 checks pass: 49 library tests, nine documentation tests and seven example
tests. Documentation builds with warnings denied, and Python syntax checks pass.

After bus validation, the full-resolution face detector was reloaded into SRAM
and confirmed running at 28.5 FPS. It remains the active application.

References:

- [Kendryte SPI driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/spi.c)
- [Kendryte I2C driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/i2c.c)
- [Kendryte FPIOA definitions](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/include/fpioa.h)
- [embedded-hal 1.0 I2C contract](https://docs.rs/embedded-hal/1.0.0/embedded_hal/i2c/trait.I2c.html)
