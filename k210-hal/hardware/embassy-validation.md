# Embassy executor and CLINT validation

Observed on 2026-10-29 on the connected Sipeed Maix Dock M1W. SRAM boot only;
SPI flash and the inserted SD card were not written. Hart 1 remained parked.
The onboard LED was driven through GPIOHS0 / IO12, active low.

## Build and run

From the workspace root:

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_blinky --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_blinky --embassy --log k210-hal/hardware/embassy-sram-test.log
```

Compiler: pinned Rust 1.99.1, RV64IMAC LP64 with F/D enabled by workspace flags.
ELF SHA256: `2c0889fb2732c6833fa745ea1cbc16a6112a6424d99e63e661add3833a43f6b0`.
Captured UART evidence: [embassy-sram-test.log](embassy-sram-test.log).

## Observations

- Boot reported CPU 390 MHz, CLINT 7.8 MHz and Embassy ticks at 1 MHz.
- Nested `critical-section` calls masked MIE and restored its previous state.
- A future woke itself through four polls before completing.
- Three tasks ran concurrently: LED transitions every 250 ms, a heartbeat every
  37 ms, and a timer-yielding console with UART echo and progress reports.
- At 8,002 ms the LED task had made 32 transitions, heartbeat had advanced 216
  times, and the runtime recorded 1,043 machine timer interrupts and WFI entries.
- CLINT elapsed time and the CPU-cycle cross-check agreed at each report.
- The SRAM runner checked all startup markers, UART RX/TX echo and at least
  three further progress reports after the ready marker.
- The final program was left running. No physical LED observation was requested;
  the serial record verifies the task executed the GPIO transitions.

Host checks passed 3 new time-conversion tests, 65 HAL unit tests and 7 existing
example tests. RV64 library/example Clippy passed, retaining the existing
compiler warnings about F/D target features. Host tests cover fractional native
tick rounding, origin handling and 10,000-year conversion arithmetic.

## Limits

This exercises the single-hart runtime and several concurrent periodic timers;
it is not an exhaustive interrupt-race, power-consumption or long-duration
hardware test. Floating-point trap preservation uses the existing adapter,
previously tested by the HAL interrupt example; that dedicated FP-clobber test
was not repeated here. UART remains a bounded polling task. No new async DMA,
peripheral or multicore functionality is claimed.
