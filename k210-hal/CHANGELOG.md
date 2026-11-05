# Changelog

## 0.1.0 — Initial release candidate

Experimental, allocation-free `no_std` HAL for the Kendryte K210. This release
is prepared for the `boondocklabs/kendryte-k210` GitHub repository; it has not been
published to crates.io. Public APIs may change during the 0.x series. The package was renamed from its
working name `k210-hal` to avoid the existing registry package.

### Included

- Added an SRAM E8 lattice LCD animation with 240 roots, 6,720 edges,
  eight-dimensional rotation, RGB565 DMA frames, a host preview and geometry tests.
  Optimized to 30 FPS with cached rendering, halfword rasterization and 200×200
  partial transfers; SRAM validation checks measured FPS and frame-work deadlines.
  Added glowing vertices, edge-travelling sparks and a cycling color palette.
  The final view uses a derived Coxeter-plane projection with eight concentric
  thirty-root rings, ring illumination, in-plane rotation and breathing zoom.
  Strengthened the classic inter-ring web with persistent bright edges colored
  by the inner orbit, and faint circle guides drawn behind the connections.
  Sharpened the final style with fixed contrasting ring colors, black background,
  single-pixel vertices without halos, and fewer, dimmer traveling sparks.
  Added a 36-second sequence of classic web, traveling orbit wave and a real
  56-neighbour root spotlight, with connection pulses and chapter indicators.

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


- Added WDT0/1 supervision, RTC calendar/ticks/one-shot alarms and all twelve
  timer-backed PWM channels with embedded-hal duty traits and exact endpoints.
  Added an SRAM diagnostic with pad waveform measurements, RTC rollovers/IRQs,
  watchdog feeding/timing and deliberate expiry reset tests.

- Async SPI uses bounded cooperative FIFO polling for control transfers up to
  16 bytes and fixed-source dummy TX DMA for reads, reducing SD transfer overhead.
  Even-length reads use paired 16-bit hardware frames with MSB-first unpacking.

- SD configuration now accepts up to 25 MHz (still CSD-capped; default 10 MHz).
  Async reads combine payload/CRC in one DMA operation. Async DMA staging grows
  from 18 to 20 KiB and SPI chunks from 512 to 1024 bytes; Blocking stays 4 KiB.

- Async SD multi-sector reads use CMD18/CMD12 with per-sector CRC checks,
  stream cancellation recovery and table-based CRC16. Legacy MMC retains CMD17.

- Added Async SD/MMC over async SPI, with CRC-checked sectors, bounded bus
  waits, cancellation poisoning and partial-frame recovery before card reset.

- Added general-purpose IRQ-driven Async UART1/2/3 with per-controller RX/TX
  rings, borrowed split halves, cancellation-safe waits, overflow/line-error
  reporting and drain-before-Blocking conversion.

- Added feature-gated GPIOHS async level/edge waits and I2C0/1/2 interrupt-driven
  transactions with retained buffers, typed bindings and cancellation recovery.

- Added an SRAM speaker diagnostic for the Dock PT8211/PAM8403 audio path,
  with quiet left/right/stereo tones and FIFO timing/overrun checks.

- Added volatile async M1W ESP AT baud switching with verified handoff, UART2
  reinitialization, cancellation poisoning and reset to the saved 115200 boot rate.
  Added polling UART baud validation/reconfiguration; 460800 and 921600 tested
  with binary TCP echo and zero UART ring drops.

- SPI SD/MMC block storage on the Dock's microSD slot: SD v1/v2, SDHC/SDXC and
  legacy byte-addressed MMC, CRC checking, sector addressing/bounds, read/write
  operations and a read-only SRAM diagnostic.
- Corrected SPI data-pad OE/IE inversion. External card reads now validate the
  physical bus in addition to the earlier controller-internal loopback tests.

- M1W ESP8285 Wi-Fi station scan/join, IPv4/DNS and single-client TCP; automatic
  legacy AT 1.6 active receive or newer passive receive, with binary framing,
  bounded buffers/timeouts and explicit fault recovery. UART1/2/3 polling backend.
- SPI bus example moved to IO10/11/15 with CS on IO16, avoiding the M1W's fixed
  Wi-Fi wiring on IO6/7/8.

- Exclusive FPIOA/GPIOHS pad allocation, digital pin type states, UARTHS serial
  and cycle-counter delays, using embedded-hal 1.0 / embedded-hal-nb 1.0 traits.
- SPI0/1 eight-bit masters with all four modes and GPIO-CS SpiDevice support;
  I2C0/1/2 seven-bit masters up to 400 kHz with repeated-start transactions.
- Hart-0 PLIC interrupt control, all twelve TIMER0–2 channels, CLINT deadlines
  and software interrupts, plus a floating-point-safe example trap adapter.
- ST7789 320×240 Dock LCD, GC0328 camera capture and DMA display transfers.
- I2S0 microphone/APU processing, hardware FFT, and a live LCD audio spectrum.
- KPU convolution, validated kmodel v3 loading and supported CPU operators;
  MNIST and full-resolution YOLOv2 face-detection examples.
- SRAM-only board runner preserving installed MaixPy flash, hardware validation
  transcripts, pinned firmware toolchain and host/RISC-V release checks.

### Validation and limits

The existing hardware records describe one Sipeed Maix Dock. The live spectrum
measured about 30 updates/s and full-resolution face detection about 28.5 FPS.
These are recorded observations, not performance guarantees for every board.
The Wi-Fi extension was checked on the M1W using SRAM-only firmware queries and
credential-free scans. Joining and TCP traffic have host protocol tests; a live
network connection was not tested. Other physical validation records remain
historical observations.

Hart 1 remains parked. Applications supply their runtime, trap dispatch and
synchronized interrupt state. The included loader/linker setup targets SRAM
boot, not flash deployment. SPI2 slave/SPI3 flash, I2C target/ten-bit modes,
general-purpose DMA/PWM and arbitrary PLL reconfiguration are not provided.
See README for peripheral-specific limits and third-party license notices.

## Workspace development

- Moved the HAL package, examples, assets and hardware/release tools into
  `k210-hal` without changing its package or import name.
- Added the unpublished `embassy-kendryte` experiment as a workspace member.
  No board runtime or asynchronous peripheral behavior has changed.

## Async HAL integration

- Added sealed Blocking/Async UART modes and an additive `async` feature. Moved
  interrupt-driven UARTHS into the HAL with typed interrupt-binding tokens and
  an injected standard async delay provider. Blocking builds retain Rust 1.75;
  the async feature requires Rust 1.81. No Embassy dependency is required.
- Ordered async UART FIFO/interrupt MMIO writes explicitly and added repeated
  long-echo diagnostics after an intermittent serial short read during testing.
- Hardened async UART TX admission with a FIFO-empty credit per eight-byte
  burst; added device FIFO-enqueue accounting for short-transfer diagnostics.
- Added async SPI0/1 DMA buses and GPIO-CS devices with standard async SPI
  traits, static uncached staging, completion IRQs and cancellation cleanup.
- Added async GC0328 DVP capture using native frame DMA and frame interrupts,
  retaining static buffers across cancelled captures. Added an Embassy example
  and SRAM hardware diagnostic for both peripheral paths.
- Added Async KPU layer execution/completion collection, APU readiness and
  voice/direction DMA reads, and FFT DMA transforms. Blocking APIs remain the
  default. Added cancellation/recovery tests and a live async audio example.
- Kept Blocking SPI teardown independent of an async critical-section provider
  even when the async feature is enabled, so all firmware examples link together.
- Ported the LCD microphone spectrum to an Embassy example with async APU/FFT,
  cooperative bar rendering, CLINT timeouts and a concurrent timer/LED task.
- Added Async LCD initialization, command/pixel DMA, permanent staging and a
  dirty-region embedded-graphics Canvas. The Embassy spectrum now uses DMA LCD
  output and tests cancellation while a full-screen transfer is active.
- Ported full-resolution face detection to Embassy with an async RGB camera
  pipeline, async kmodel execution and LCD DMA. CPU-bound KPU outputs now use
  native FIFO DMA with retained 16 KiB staging; async DMA workspace is 18 KiB,
  while Blocking-only retains 4 KiB. Added model/cancellation/isolation checks.
- Increased the Embassy face demo from 19.2 to 28.2 measured FPS at full
  320×240 detection by raising the LCD pixel clock maximum to 15 MHz. Async LCD
  commands/arguments remain capped at 10 MHz. Added CLINT wall-clock timing and
  independent host frame-counter measurements to the SRAM runner.
- Added optional dual-hart Embassy executors with reentrant cross-core critical
  sections, directed CLINT software-interrupt wakeups, secondary startup/stack
  publication, and shared timers for tasks on either core. Added a continuous
  checked channel ping-pong and timer/WFI SRAM hardware diagnostic.
- Added cooperative ESP8285 AT sockets with standard async Read/Write, an
  interrupt-buffered 8 KiB UART2 receive ring and cancellation poison/recovery.
  Added an Embassy Wi-Fi/TCP echo example with private Cargo environment settings,
  volatile credentials and concurrent heartbeat checks; ESP firmware is unchanged.
- Added an Embassy weather/LCD example using stock ESP8285 AT sockets and
  Open-Meteo HTTP JSON, configurable coordinates, bounded response parsing,
  async LCD DMA, periodic refresh and stale-data/retry status.
