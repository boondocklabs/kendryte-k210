# Changelog

## Unreleased

- Added complete round-duration telemetry to the crypto LCD dashboard and
  serial output, plus configurable live observation time in the SRAM runner,
  to distinguish crypto throughput drift from display/update delays.

- Added fixed-pin SPI3 NOR flash with blocking and async DMA transports,
  JEDEC/SFDP reads, verified page programming and sector erase, fault recovery
  and embedded-storage traits. Added host mutation/cancellation tests and
  flash-array read-only board diagnostics that preserve installed firmware.


- Optimized Async AES input word loads, bounded 1 KiB FIFO service and
  completion polling, plus aligned output staging copies. Added exhaustive
  alignment/short-tail, chunk-boundary and repeated cancellation board tests.


- Added mode-typed AES-128/192/256 ECB/CBC and one-shot SHA-256 drivers,
  with optional async DMA, cancellation cleanup and Blocking/Async conversion.
  Added an Embassy LCD dashboard with known-answer tests, forced timeout
  recovery, concurrent timers and live throughput. AES uses native output DMA;
  SHA uses native input DMA with sixteen-beat 32-bit bursts; corrected the
  smaller-burst handshake stall and added a board regression diagnostic.


- Expanded SPI0/SPI1 board diagnostics for FIFO/DMA boundaries, read-only DMA,
  25 MHz loopback and short-transfer cancellation/recovery.

- SD LCD benchmark requests 25 MHz and uses 64-sector batches. The read-only
  diagnostic adds an 8 MiB byte-for-byte stress test and checks the live divider.

- SD LCD benchmark now uses streamed reads at a requested 20 MHz, targets
  30 Hz incremental display updates and logs measured read/draw times.

- Added a read-only SD LCD benchmark showing progress, throughput and elapsed
  time for repeating 8 MiB windows, using async card reads and CRC checks.

- Added a read-only async SD/MMC board diagnostic with SPI DMA, concurrent
  timers, cancellation, CS cleanup and forced transfer-timeout recovery.

- Added UART1/2/3 binary-loopback board tests at 115200/460800/921600 with
  concurrent timers, cancellation, overflow and mode reuse checks.

- Added a GPIO/I2C Embassy board diagnostic: real GPIOHS/PLIC input-tie events,
  camera reads on all I2C controllers, concurrent timers and fault recovery.

- Added an async ESP AT baud example and SRAM validation mode exercising
  460800/921600 binary TCP echo, UART drop checks and reset recovery.

- Added a single-hart K210 Embassy executor with interrupt-safe WFI idle checks.
- Added nested machine-interrupt critical sections and a CLINT time driver with
  a 1 MHz timebase, rounded compare deadlines and timer queue rearming.
- Added the SRAM async blinky example with concurrent LED, heartbeat and UART
  tasks, and recorded its Maix Dock hardware validation.
- Added interrupt-driven buffered UARTHS with embedded-io-async 0.7 traits,
  split RX/TX handles, cancellation-safe individual reads/writes, receive overflow
  reporting and asynchronous transmit drain.
- Added the SRAM async UART example and binary hardware validation runner.
- Moved async UART hardware support into `kendryte-k210`'s `async` feature;
  updated the example to consume `Serial<Blocking>` into `Serial<Async, Delay>`.
  This crate retains executor/time-driver/critical-section runtime integration.
- Added per-echo device checksums/enqueue traces, varied-data stress modes,
  single-consumer background serial capture and partial host-write handling.
