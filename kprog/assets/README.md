# Bundled SRAM flash loader

`maix_dock_flash_loader.elf` is built from
`k210-hal/examples/maix_dock_flash_loader.rs` in this repository. It runs from
K210 SRAM and uses the HAL's SPI3 NOR driver. It is bundled so a crates.io
installation of `kprog` can program flash without a local K210 firmware build.

Rebuild it from the workspace root with the pinned Rust toolchain:

```sh
cargo build --locked -p kendryte-k210 --release --features hardware-examples \
  --example maix_dock_flash_loader --target riscv64imac-unknown-none-elf
cp target/riscv64imac-unknown-none-elf/release/examples/maix_dock_flash_loader \
  kprog/assets/maix_dock_flash_loader.elf
```

SHA-256 of the bundled ELF:
`8b24209024e49779dd08e0afce4def294f6e42c0ac8410ab1e57d28c9b64c0a3`.
Update the checksum in `build.rs` whenever the loader is rebuilt.
Original code uses MIT OR Apache-2.0, with both license texts in this crate.
