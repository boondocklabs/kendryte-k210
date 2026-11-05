# Async KPU/APU/FFT validation — Maix Dock M1W

Tested 2026-10-29 on the connected board through its existing USB connection.
The program was loaded into SRAM. Flash and SD were not written.

Firmware: `embassy-kendryte/examples/async_accelerators.rs`, release RV64IMAC
with the workspace F/D features and parked hart 1. The diagnostic uses PLL1 and
PLL2 oscillator bypass presets before freezing clock ownership; it preserves CPU
clocks. The rounded microphone rate is 15,625 samples/s for requested 16 kHz.

Tested ELF SHA-256: `078676058a58843ff2a86fc786349fa07c28cab924d0050710d86c9fc2a2fc1e`.

## Hardware checks

- FFT sizes 64, 128, 256 and 512: impulse amplitudes, scaled inverse recovery,
  and complex quarter-rate tone peak/amplitude, all checked numerically.
- FFT cancellation with DMA completion IRQs masked: a runtime timeout dropped
  the pending future, DMA channel enables were clear before any recovery call,
  caller output stayed untouched, and the next transform passed numerically.
- KPU pointwise identity, spatial 3×3 center tap, two output-channel multiplies,
  and max pooling. Four calculation interrupts completed those checks.
- KPU cancellation with source 25 masked: upload/download returned Faulted until
  source 25 was restored and finish_pending collected completion. Output matched
  the expected two-channel multiplication; another layer ran successfully.
- APU read cancellation while waiting for readiness and while DMA completion
  IRQs were masked: output remained unchanged, DMA was stopped, and another read
  returned Faulted until recover/reset and explicit path restart.
- Eight microphone blocks with nonconstant samples, APU readiness interrupts and
  concurrent 2 ms timer progress; sixteen direction-search blocks via DMA.
- A continuous microphone → 512-point hardware FFT loop reached 152 blocks with concurrent KPU identity layers, checked numerically
  on every iteration. The transcript records 162 APU IRQs, 505 DMA handler
  services, 158 KPU IRQs and 2,641 timer beats, plus successful UART echo.

Captured results: [async-accelerators-sram-test.log](async-accelerators-sram-test.log).
This diagnostic reports numerical/serial results; it does not update the LCD.

## API and cancellation boundaries

Blocking is still the default. The optional async feature adds initialized-owner
conversions, KPU calculation IRQ 25, APU readiness through shared I2S0 IRQ 5,
and FFT/APU completion through the existing AsyncDma IRQs 27/28. FFT does not
need peripheral IRQ 26. Keep I2S FIFO IRQs masked when the APU handler owns IRQ 5.

APU/FFT share the exclusive system DMA owner sequentially; KPU has its own
parameter fetcher/AI SRAM writer. DMA uses only permanently reserved uncached
staging, so cached caller slices never become hardware buffers. FFT cancellation
resets DMA/FFT. APU cancellation/error requires recover followed by restarting
voice/search; direction output may already contain completed blocks. KPU keeps
in-flight parameters/AI SRAM inaccessible until finish_pending completes. A stalled
KPU can be timed out again without assuming reset or releasing its permanent
storage. Dropping its owner masks interrupts but never returns the workspace.

Initialization/reset delays, KPU parameter copies, AI upload/download, and CPU
model operators remain synchronous. The existing kmodel Runtime still targets
Blocking KPU. This change adds the async accelerator driver operations.

## Software checks

78 Rust library/example tests and nine Python transport tests passed. Host and
RV64 Clippy, documentation, all release firmware examples, source package and
repository hygiene checks passed. The isolated HAL checked on RV64 with Rust
1.75 for Blocking and Rust 1.81 for Async. The compiler still emits the existing
unstable F/D target-feature warnings; the firmware ABI flags were retained.

All-feature builds exposed an existing Blocking SPI teardown reference to async
critical-section symbols. Gating DMA teardown on the sealed mode constant fixed
that dependency; all firmware examples now link in an all-workspace build.
