# Async GPIOHS waits and IRQ I2C — Maix Dock M1W

Tested 2026-10-31 using K210 SRAM only on the existing USB/hub connection.
K210 flash, ESP flash and SD were not written. The standard GC0328 camera was
attached. No additional GPIO jumper or external I2C device was used.

## Hardware results

[Transcript](async-gpio-i2c-sram-test.log):

- GPIOHS2 / PLIC36: 200 rising/falling pairs, high/low level waits, any-edge,
  cancellation and reuse, Blocking conversion, drop and channel/pad reclaim.
  404 handled GPIO interrupts, with the concurrent 2 ms task at 27 iterations.
  Pending enables were read back as masked after cancelling an edge wait.
- GPIO stimulus is FPIOA internal input-tie injection into GPIOHS2's input,
  associated with owned pad IO10. Real GPIOHS event latches, PLIC and executor
  wakeups are tested. External voltage thresholds, pull resistors and physical
  jumper continuity were not tested.
- I2C0 / PLIC8 at 100000 Hz: 500 repeated-start camera ID reads, ten 33-byte
  reads crossing FIFO boundaries, a successful full 512-command transfer,
  separate write/read transactions, address NACK,
  cancellation, timeout and recovery. 1863 interrupts; heartbeat at 64.
- I2C1 / PLIC9 at 399590 Hz: same checks, 1348 interrupts; heartbeat at 75.
- I2C2 / PLIC10 at 100000 Hz: same checks, 1863 interrupts; heartbeat at 112.
- Every camera ID check returned 0x9d at address 0x21. Controllers are routed
  sequentially onto IO41 SCL / IO40 SDA; pin claims are released between owners.
- An absent address returned AddressNack, then Faulted until recover().
- Cancelling a 512-command transaction left caller output unchanged; another
  command was rejected until recovery. A 1 us driver timeout returned Timeout.
  Recovery then permitted a correct ID read. 513-command reads returned TooLong
  without faulting the session. UART RX/TX echo passed afterward.

The first run exposed recovery incorrectly inheriting the 1 us transfer timeout.
The final driver gives disable acknowledgement a separate 100 ms budget. The
completed rerun passed all three controllers. Normal transfer progress is IRQ
driven; only explicit/controller-preparation recovery polls disable status,
with interrupts enabled. A successful result requires STOP and an idle bus.

## Structure and limits

HAL default Blocking modes and existing APIs are preserved; async is feature
gated. GPIO implements embedded-hal-async Wait, I2C implements its I2c trait.
Typed handler bindings cover every GPIOHS channel and I2C controller separately.
The runtime still owns PLIC dispatch and supplies a global critical section.
All peripheral ownership in this diagnostic remains on hart 0.

I2C uses retained 512-entry commands/RX staging per controller, never live caller
pointers. Write bytes plus requested read bytes must fit 512. Read commands in
flight are bounded by RX FIFO capacity. On errors, caller RX remains unchanged;
failed/cancelled/forgotten operations poison the owner until recover(). Physical
bus-clear and target/slave/10-bit modes are not implemented. Long interrupt
latencies can drain K210's TX FIFO and cause premature STOP; it is detected and
reported rather than silently splitting a transaction. Multi-byte camera reads
validate the first chip-ID byte; subsequent sensor register values vary and are
not treated as a known binary echo pattern.

GPIO waits are single-consumer one-shot events, with immediate matching levels,
latched edges and cancellation cleanup. They do not count coalesced pulses or
provide debounce. GPIO handles still cannot be sent to the other hart.

## Reproduction

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_gpio_i2c --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_gpio_i2c --async-gpio-i2c --log k210-hal/hardware/async-gpio-i2c-sram-test.log
```

## Software verification

80 workspace library tests and 14 doctests passed. Host all-target/all-feature
Clippy, RV64 diagnostic Clippy, documentation with warnings denied, HAL package
verification, and RV64 HAL checks on Rust 1.75 Blocking / 1.81 async passed.
Existing unstable +f/+d compiler notices are unchanged.
