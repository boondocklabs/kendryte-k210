# Embassy LCD spectrum — Maix Dock M1W

Tested 2026-10-29 with the onboard microphone and standard ST7789 LCD. The
existing USB connection was retained. SRAM loading did not write flash or SD.

Firmware: `embassy-kendryte/examples/async_spectrum.rs`, release RV64IMAC with
the pinned F/D target features and parked hart 1.

ELF SHA-256: `8a812d6ddce2a9734400e1053de6f75d40f3a1989f3b067683e09c4122073276`.

The user confirmed: **clean and responsive** bars and white peak markers when
speaking/clapping near the microphone.

The [serial record](embassy-spectrum-sram-test.log) captured 144 display frames,
about 29.6 FPS after settling, actual sample rate 15,625 Hz, and successful UART
echo. At frame 144 it reported 144 APU readiness IRQs, 432 DMA handler services,
2,350 timer beats and 2,896 executor idle entries. No capture retries occurred.
The first settling block clipped after the example's x8 gain; subsequent recorded
blocks did not add clipping events.

The demo reuses the original spectrum processing: per-block DC removal, Q15 Hann
window, x8 gain, scaled 512-point hardware FFT, 32 frequency bars and peak hold.
The spectrum task awaits APU data-ready IRQ 5 and DMA IRQs 27/28. A separate 2 ms
Embassy timer task controls the LED. Embassy Instant measures FPS; runtime timeout
wrappers bound capture/FFT waits. Per-interval assertions verify advancing audio,
DMA, timer and idle counters. The host checks continued spectrum updates and fails
if a capture retry appears during the observation.

LCD initialization/rendering and console output remain synchronous. Rendering
yields between bars, and the APU stops while drawing so each iteration gets a fresh
independent block. This is a live spectrum viewer, not gap-free audio acquisition.

The Embassy example's five reused spectrum-processing regression tests passed,
as did RV64 Clippy. The existing unstable F/D target-feature warnings remain.
