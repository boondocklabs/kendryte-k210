# Maix Dock LCD validation

Tested 2026-10-24 on the attached Maix Dock with the user-confirmed standard
320×240 LCD plugged into its ribbon connector. MaixPy in SPI flash was preserved;
both driver iterations were loaded into SRAM with `sram=True`.

## Reference configuration

The installed MaixPy's `lcd.init()` reported 320×240. A read-only register
snapshot after initialization established:

| Register / route | Observed value |
| --- | --- |
| SPI0 clock threshold | 0 (PLL0/2) |
| SYSCTL misc | `0x500` (shared SPI0 data bus enabled) |
| IO power selection | `0xc0` (banks 6/7 at 1.8 V) |
| IO36 | SPI0 CS3, function 15 |
| IO37 | GPIOHS30, reset |
| IO38 | GPIOHS31, data/command |
| IO39 | SPI0 SCLK, write strobe |
| SPI0 endian | 0 |

See [reference probe](lcd_reference.py) and [captured output](lcd-reference.log).
That probe changes the live display, but does not write files or flash.

## Rust execution and visual check

The SRAM demo initialized the panel, exercised all four rotation settings,
cleared the screen, drew eight RGB565 color bars, a border, and text using
embedded-graphics. It ran with the ROM's 390 MHz CPU configuration and selected
a 9.75 MHz LCD write clock. Its UART RX/TX echo also passed.

The first version returned successful SPI status but the user reported garbled,
overlapping text over the prior MaixPy reference image. This showed that UART
status alone was insufficient to validate display output. The transport was
changed to preload complete FIFO-sized bursts before asserting chip select,
with fences between GPIO and SPI operations. The revised firmware completed
successfully, and the user confirmed a clean image: the reference text was gone,
color bars were clean, and the Rust demo labels were readable.

See [successful UART transcript](lcd-sram-test.log) and
[firmware source](../examples/maix_dock_lcd.rs). The working SRAM demo was left
on the board; reset/power-cycle returns to its installed MaixPy.

## Coverage

Host tests verify command ordering, initialization delays, RGB565 byte order,
inclusive address-window endpoints, invalid bounds and pixel-count rejection,
clipping, chunk-boundary pixel alignment, rotation dimensions, bus errors, and
clock-divider rounding/overflow. RV64 builds and Clippy cover the concrete bus
and complete demo.

The user visually confirmed the final landscape image. Other orientations were
executed but not individually inspected. No scope measurements, LCD register
readback, DMA, camera coexistence, or alternate panel variants were tested.

Reference implementations:

- [MaixPy ST7789 transport](https://github.com/sipeed/MaixPy-v1/blob/master/components/drivers/lcd/src/st7789.c)
- [MaixPy LCD controller](https://github.com/sipeed/MaixPy-v1/blob/master/components/drivers/lcd/src/lcd_mcu.c)
- [MaixPy pin mapping](https://github.com/sipeed/MaixPy-v1/blob/master/components/micropython/port/src/omv/py/py_lcd.c)
- [Kendryte SPI implementation](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/spi.c)
