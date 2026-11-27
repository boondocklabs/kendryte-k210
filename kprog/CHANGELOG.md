# Changelog

## 0.1.0 — initial release candidate

- Upload RV64 ELF examples to K210 SRAM through ROM UART ISP, including Cargo
  target-runner integration.
- Program and verify SPI3 NOR flash using a bundled SRAM loader; optionally
  check a UART boot marker after reset.
- Reset a running Maix Dock through its USB serial bridge.
- Save a selected serial port in the OS user configuration directory.

SRAM upload, UART echo, SPI flash program/read-back verification and flash boot
were exercised on one Sipeed Maix Dock M1W. Other boards and encrypted images
have not been validated.
