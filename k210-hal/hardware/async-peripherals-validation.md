# Async SPI/DVP validation — Maix Dock M1W

Tested 2026-10-29 with the existing USB connection and standard GC0328 camera
and ST7789 LCD. The example was loaded into SRAM; flash and SD were not written.

Firmware: `embassy-kendryte/examples/async_peripherals.rs`, release RV64IMAC
with the workspace's F/D target features and parked hart 1.

ELF SHA-256: `beac872a2e2895b9430849307aeb0016a3f2d4ea9407279805b7723e9d39e627`.

## Checks on the board

- SPI0 and SPI1 internal loopback, modes 0–3 at requested 100 kHz, 1 MHz and
  10 MHz, with lengths 1, 3, 31, 32, 33, 511, 512, 513 and 1025 bytes.
- In-place transfers, read padding, write-only drain and both unequal-length
  transfer directions. These exercise FIFO boundaries and 512-byte staging tails.
- A 10 kHz transfer cancelled after 1 ms: caller RX stayed untouched for the
  incomplete first block, DMAC channel-enable bits were clear before any recovery
  operation, and the following transfer succeeded.
- Async GPIO-CS device cancellation deasserted CS; its next transfer succeeded.
- A separate 2 ms Embassy timer task progressed during each SPI test sequence.
- DVP capture cancelled after 1 ms, then successfully collected through the next
  call. Continuous frame-start/frame-finish counts matched, frame hashes changed,
  and the heartbeat progressed while the live LCD loop continued.
- UART echo and continued camera updates passed the host runner.

The serial transcript is [async-peripherals-sram-test.log](async-peripherals-sram-test.log).
It records 370 DMA completion/error handler services after SPI0 and 740 after
SPI1; both tests passed. The test uses internal serial loopback, so external
SPI slave wiring/timing was not exercised. The LCD receives each completed
camera frame through the existing synchronous DMA blit. Image quality has not
been visually confirmed for this new async example.

## Ownership and interrupt setup

`AsyncDma` owns the whole system DMAC and statically reserved uncached workspace;
channels 0/1 are private. Caller slices are staged, never retained by hardware.
PLIC 27/28 route to `dma::InterruptHandler`. A cancelled SPI future resets DMAC
and stops SSI before releasing ownership. A forgotten future can only reference
its permanently reserved staging memory; the next operation quiesces it.

`Camera<Async>` owns permanent framebuffers and uses DVP's native AXI writer,
independent of system DMAC. PLIC 24 routes to `camera::InterruptHandler`.
Cancellation retains one pending capture for the next call to collect. The
returned Frame borrow excludes another capture. Sensor setup and LCD blits
remain blocking. Hart 1 must stay parked with the current runtime.

## Software checks

Host tests, host/RV64 Clippy, documentation and Python transport tests passed.
The isolated HAL source package checked on RV64 with Rust 1.75 in Blocking mode
and Rust 1.81 with the async feature. The pinned compiler emits the existing
unstable F/D target-feature warnings; those flags preserve the K210 firmware ABI.
