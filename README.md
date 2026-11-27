# Kendryte K210 Rust workspace

Rust HAL and experimental Embassy integration for the Kendryte K210, developed
on a Sipeed Maix Dock M1W with its standard LCD, camera and microphone.
The HAL uses [`k210-pac`](https://docs.rs/k210-pac/0.2.0/k210_pac/) for
register-level access and adds peripheral drivers and board support on top.

| Crate | Purpose |
| --- | --- |
| [`kendryte-k210`](k210-hal/README.md) | HAL with blocking APIs, optional async peripherals and SPI3 NOR flash, board examples, assets and tools. The package/import name remains `kendryte-k210` / `kendryte_k210`. |
| [`embassy-kendryte`](embassy-kendryte/README.md) | Experimental single/dual-hart Embassy executors, CLINT time driver and runtime examples using the HAL. |
| [`kprog`](kprog/README.md) | Installable Rust host uploader for SRAM and flash boot, paired with a temporary Rust SRAM flasher. |

## HAL hardware support

The HAL covers these K210 peripherals and the listed devices on the Sipeed Maix
Dock M1W. Board-specific wiring and devices should be checked against your own
board before using the examples.

| Hardware | HAL support |
| --- | --- |
| Interrupts and CLINT | Hart-0 PLIC, machine interrupt controls, CPU/50 timer, per-hart compare and software interrupts |
| Timers, PWM and watchdogs | TIMER0–2 (12 channels), 12 timer-backed PWM outputs, WDT0/1 |
| Real-time clock and clocks | Gregorian RTC, tick interrupts and alarms; boot clock inspection and optional 390 MHz KPU PLL1 preset |
| FPIOA and GPIOHS | 48 assignable pads, pulls and all 32 GPIOHS channels; digital I/O and async input waits |
| Serial buses | UARTHS, UART1/2/3, SPI0/1 eight-bit masters and I2C0/1/2 seven-bit masters |
| Flash and removable storage | SPI3 CS0 NOR flash with JEDEC/SFDP, reads, page programming and 4 KiB erases; SPI SD v1/v2, SDHC/SDXC and legacy MMC block I/O |
| DMA and cryptography | DMAC channels 0/1, AES-128/192/256 ECB/CBC and hardware SHA-256 |
| Audio and DSP | I2S0 APU input, FIRs, gain and downsampling; 64/128/256/512-point hardware FFT/IFFT |
| Camera and display | DVP frame capture from the Maix Dock GC0328 QVGA camera; ST7789 320×240 LCD with RGB565 graphics |
| KPU and inference | 8-bit KPU convolution, pooling and activation; kmodel v3 loading and supported CPU operators; YOLOv2 face decoding |
| Maix Dock M1W Wi-Fi | ESP8285 station scan/join, IPv4/DNS and one TCP client |
| Delay | RISC-V machine-cycle busy waits |

Most drivers have blocking APIs; selected peripherals also have optional async
support. See the [HAL support table](k210-hal/README.md) for
per-module details and current limitations. Hardware validation reflects one
Maix Dock, not every K210 board.

The HAL is the default workspace member. Existing HAL-only Cargo commands can
run from the workspace root; add `--workspace` to check all crates. Build output
and the shared lockfile live at the workspace root. Release profiles and the
firmware toolchain/target flags also live here. The HAL includes matching
standalone build configuration for its source package.

```sh
cargo fmt --all --check
cargo test --locked --workspace --all-features
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo build --locked -p kendryte-k210 --release --all-features --examples --target riscv64imac-unknown-none-elf
cargo check --locked -p embassy-kendryte --target riscv64imac-unknown-none-elf
```

For board setup, flash boot and peripheral APIs, see the [HAL documentation](k210-hal/README.md).
After installing `kprog`, `cargo run --target riscv64imac-unknown-none-elf`
uses it to load examples into SRAM; first use prompts for and saves the serial port.
Its runner, asset and release tools now live in `k210-hal/tools`.
The [Embassy integration notes](embassy-kendryte/README.md) describe the current
limits and next steps. See [contributing](CONTRIBUTING.md) and
[release preparation](RELEASING.md) for repository checks and packaging.

Original code is licensed under MIT OR Apache-2.0. Third-party models and data
retain their own notices; see [THIRD_PARTY.md](k210-hal/THIRD_PARTY.md).
