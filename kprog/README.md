# kprog

Rust command-line tool for a K210 Maix Dock. It uploads RV64 ELF firmware to
SRAM through the boot ROM, programs SPI flash through a temporary SRAM loader,
and resets a running board through the USB serial bridge.

Install the published binary:

```sh
cargo install --locked kprog
kprog --help
```

The executable is installed to Cargo's `bin` directory (normally `~/.cargo/bin`).
Use `--root DIR` with `cargo install` to choose another destination.
The example commands below assume `kprog` is on your `PATH`.

The workspace config also uses `kprog` as Cargo's K210 target runner. On first
use, it lists available serial ports, asks you to choose one, and saves the
choice in the OS user configuration directory. Then `cargo run` builds an
example and uploads its ELF to SRAM:

```sh
cargo run --locked --release \
  -p kendryte-k210 --features hardware-examples \
  --example maix_dock_spectrum --target riscv64imac-unknown-none-elf
```

Manage the saved port with `kprog port set DEVICE`, `kprog port show`, and
`kprog port clear`. An explicit `--port` takes precedence over `KPROG_PORT`,
which takes precedence over the saved choice. Set `KPROG_EXPECT` to another
UART marker, `KPROG_ECHO` to test an echo, or `KPROG_MANUAL_ISP=1` if the board
is already in ISP mode. The runner waits for `READY echo:` by default. Cargo
only invokes this runner for the K210 target. Noninteractive sessions require a
saved port or `KPROG_PORT`.

Run a firmware ELF from SRAM without writing flash:

```sh
kprog sram --port /dev/cu.usbserial-YOUR-PORT \
  --firmware target/riscv64imac-unknown-none-elf/release/examples/maix_dock_spectrum \
  --expect 'READY echo: live spectrum running' --echo K210
```

To program flash, build the application ELF and pass it to `kprog flash`. The
tested SRAM flash loader is bundled; `--loader PATH` overrides it with a local
loader ELF when developing the firmware.
See the [HAL flash boot guide](../k210-hal/README.md#boot-from-spi-flash).
Flashing replaces the installed firmware at offset zero. Add `--expect TEXT` to
verify that the newly flashed application prints a UART marker after reset.
The SPI flash path was validated on a Maix Dock with the LCD spectrum example.

For the Maix Dock XIP layout, pass the ROM first-stage ELF as `--firmware`
and the flash-linked application ELF as `--xip-app`.
See the [XIP spectrum build and flash commands](../k210-hal/hardware/flash-validation.md#boot-the-lcd-spectrum-from-xip).
