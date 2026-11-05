# Maix Dock camera validation

Board: attached Sipeed Maix Dock, standard camera and 320×240 ST7789 LCD.
MaixPy reported GC0328, sensor ID `0x9d`; Rust independently read the same
ID over I2C2 before applying the sensor initialization table.

Camera control wiring matches the MaixPy defaults and live FPIOA readback:
IO40=SDA/I2C2, IO41=SCL/I2C2, IO42=reset (active high), IO43=VSYNC,
IO44=power-down, IO45=HREF, IO46=XCLK, IO47=PCLK. The fixed eight-bit DVP
bus shares its interface with SPI0 LCD output. SharedDataBus owns the DVP
PAC token; camera and LCD operations are synchronous and cannot run on
separate harts through safe API references.

The Rust SRAM example initialized the GC0328 with a 24,375,000 Hz XCLK,
captured QVGA YUV422 through DVP's RGB565 display output, and streamed it to
the LCD. DVP uses its own AXI writer, not a system DMAC channel. AI planar
output and automatic capture are disabled. A static 153,600-byte framebuffer
lives in the uncached `.dma` region. That version reserved 256 KiB beginning at `0x405c0000`. The current linker
reserves 1.5 MiB at `0x40480000` for paired native RGB/display capture and
resident face-model parameters, excluding the cached alias from RAM and stack.

## Image-transfer validation

A full-resolution camera frame read over UART was coherent, but the live LCD
preview showed banding resembling an incorrect stride. A frozen diagnostic
separated capture from display: a generated grid and the same captured image
were shown using both a full-window stream and explicitly addressed rows.
The user observed a skewed grid in the stream, a correctly aligned white grid
with banded contents in the row-addressed version, and perfect font rendering.
This demonstrates corruption in the polling bulk LCD path independently of
camera capture or motion. Increasing completion hold time and halving FIFO
burst depth did not resolve the fault. The TX FIFO overflow guard did not fire.

The diagnostic was changed to continuous DMA on the left and polling rows on
the right. The user confirmed **the DMA grid and camera image were clean while
the polling side remained banded**. The exact controller-level failure within
the polling burst path has not been established; this is not a confirmed
camera stride or panel-tearing fault.

The final live preview uses `Frame::packed_words()` directly with
`Lcd::blit_words_dma`, one continuous SPI0 transaction for all 38,400 packed
RGB565 words. The user confirmed **a clean live image with the banding gone**.
The WR clock request remains 10 MHz (actual 9.75 MHz). UART telemetry measured
approximately 14.7 FPS. Polling fills/font drawing remain available; use the
DMA image API for nonuniform image data.

`camera-layout-test.log` records the static DMA comparison. Reproduce it using
the `maix_dock_camera_layout` example and `tools/run_sram.py --camera-layout`.
The left side displays DMA; the right side deliberately retains polling rows
as a regression comparison and can show the known corruption.

`camera-sram-test.log` records successful GC0328 ID detection, capture and
DMA display setup, UART echo and changing frame hashes through frame 80.
No capture timeouts, I2C aborts or DMA errors occurred in that run. A frame
hash is not an image-quality measurement; the visual confirmation above is
separate evidence. MaixPy in flash was preserved.

Host tests cover buffer alignment/range rejection (including cached aliases
and address overflow), packed pixel order, frame bounds and LCD DMA block-size/range limits. The earlier LCD
and audio examples remain buildable with the new SRAM layout. Fault paths,
other sensors, external camera modules, long-duration reliability and
calibrated color/exposure have not been hardware validated.

References: Kendryte standalone SDK [DVP](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/dvp.c)
and [I2C](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/i2c.c),
Sipeed MaixPy-v1 [sensor integration](https://github.com/sipeed/MaixPy-v1/blob/master/components/micropython/port/src/omv/sensor.c)
and [GC0328 initialization](https://github.com/sipeed/MaixPy-v1/blob/master/components/micropython/port/src/omv/gc0328.c).
Register initialization data retains the upstream Canaan Apache-2.0 notice
in `src/camera_gc0328.rs`.
