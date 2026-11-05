# APU and FFT hardware validation

Tested on the attached Sipeed Maix Dock, 2026-10-24, with SRAM loading only.
MaixPy in SPI flash was not changed. The example used the onboard I2S microphone;
no external microphone array was attached or assumed.

## FFT

The initial CPU-FIFO probe completed but did not produce valid output. The
finished driver uses the supported two-channel DMA transfer path and an
explicitly reserved uncached workspace. No CPU cache flushing is assumed.

For each size, the driver transformed a real impulse of amplitude 1024,
verified all forward bins, then applied the normalized inverse and checked
reconstruction. A signed complex tone cycling through `(16,0), (0,16),
(-16,0), (0,-16)` verified the forward sign convention and natural bin order.

| Points | Tone peak bin | Complex peak value |
| --- | --- | --- |
| 64 | 16 | (1024, 0) |
| 128 | 32 | (2048, 0) |
| 256 | 64 | (4096, 0) |
| 512 | 128 | (8192, 0) |

All checks passed on the 390 MHz ROM configuration.

## APU

Readback verified Q1.10 gain, target direction, eight-channel delay packing,
decimation/precision reduction, and raw/internal-FFT source selection.
The example then configured I2S0 standard format, 32-bit stereo slots, and
onboard microphone routes IO20=data, IO30=word select, IO32=bit clock.
Startup explicitly bypassed PLL2 to the 26 MHz oscillator; requesting 16 kHz
produced an actual 15,625 Hz sample clock without modifying the CPU clock.

Three 512-sample voice blocks were captured through APU output DMA:

| Block | Minimum | Maximum |
| --- | --- | --- |
| 0 | -1886 | 1186 |
| 1 | 420 | 1174 |
| 2 | -80 | 420 |

The final audio block was transformed by the standalone 512-point FFT with
stage scaling enabled. The example also captured all sixteen direction output
blocks through APU DMA, using one microphone channel. UART RX/TX echo passed.

[Captured transcript](dsp-sram-test.log) and
[complete example](../examples/maix_dock_dsp.rs) provide the repeatable run.

## Limits

One onboard microphone establishes data flow through I2S0, the APU FIR/output
paths, DMA, and standalone FFT. It does not validate beamforming accuracy or
source localization; those require a microphone array and calibrated delays.
The APU's internal FFT configuration was checked, but its numeric FFT output
was not compared with a reference. No interrupt dispatch, simultaneous DMA
clients, injected bus faults, or hardware timeout/abort faults were tested.

The HAL masks interrupt delivery and polls status. The DMA workspace is 4096
bytes in a 64 KiB reserved uncached linker region; the cached stack and sections
exclude its physical memory. On DMA failure, reset is acknowledged before a
buffer is released. A hardware failure that prevents reset acknowledgement can
leave that reset loop waiting indefinitely.

Host tests cover signed sample packing, supported FFT sizes and direction/shift
controls, uncached range checks, DMA flow configuration, FIR/delay reserved-bit
packing, decimation limits, and sample-rate rounding. CI builds and lints all
three SRAM hardware examples, including DSP.

Reference register sequencing and layouts:

- [Kendryte FFT driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/fft.c)
- [Kendryte APU driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/apu.c)
- [Kendryte I2S driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/i2s.c)
- [Kendryte DMA driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/dmac.c)
