# Live audio spectrum validation

Loaded `maix_dock_spectrum` into SRAM on the attached Sipeed Maix Dock on
2026-10-24. The standard 320×240 ST7789 ribbon LCD and onboard microphone
were used together. SPI flash and installed MaixPy were not written.

The path is microphone I2S0 -> APU voice block -> uncached DMA scratch ->
CPU DC removal/Hann window -> standalone hardware FFT -> LCD bars.
The APU's optional internal FFT is disabled. No software FFT is used.

## Observed operation

The sample clock was 15,625 Hz, the FFT length 512, and the LCD WR clock
9.75 MHz. The runner observed startup, successful UART echo, and continuing
frame updates for five seconds on the same serial connection.

| Frame | Peak frequency | Relative level | Average update rate |
| --- | --- | --- | --- |
| 16 | 31 Hz | -52.4 dB | 29.3 FPS |
| 48 | 61 Hz | -62.7 dB | 29.7 FPS |
| 96 | 5402 Hz | -50.9 dB | 29.8 FPS |
| 144 | 31 Hz | -65.4 dB | 29.8 FPS |

Microphone sample ranges changed throughout the run. The cumulative clipping
count stayed zero during the captured interval. The first block had a larger
startup transient; the later observations above show the steady loop.
[UART transcript](spectrum-sram-test.log) preserves the received bytes, including
a partial final line when the observation interval ended.

## Display and signal processing

The plot shows 32 linear-frequency bars, each spanning eight positive FFT bins,
with fast attack, slower release, and decaying white peak markers. DC is omitted.
The maximum plotted frequency is Nyquist, 7.8125 kHz; individual FFT bins are
about 30.5 Hz apart. The bottom readout reports the strongest individual bin.

A symmetric 512-point Hann window and x8 gain are applied before the scaled
hardware FFT. The level axis is a relative logarithmic visualization with a
-72 dB floor. It is not calibrated SPL, absolute spectral density, or summed
band energy. Clipping is detected before saturating the FFT input.

The APU is paused between fresh capture blocks to keep the polling display
path from leaving stale capture data. This produces a responsive live spectrum
with gaps between blocks; it is not a continuous audio recording interface.

Five host tests check DC rejection/window symmetry, clipping without signed
wraparound, positive-bin/bar mapping, exclusion of DC/negative bins, relative
level limits, and release/peak decay. CI runs these example tests explicitly
in addition to the HAL tests and RV64 build/lint checks.
