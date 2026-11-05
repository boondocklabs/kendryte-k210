# Async LCD DMA — Maix Dock M1W

Tested 2026-10-29 with the standard ST7789 LCD, onboard microphone, existing USB
connection and parked hart 1. Firmware was loaded into SRAM; flash/SD were not
written. Program: `embassy-kendryte/examples/async_spectrum.rs`, release RV64IMAC
with the pinned F/D target features.

The user confirmed **clean and responsive** fonts, colored bars and white peak
markers, without skewed rows or banding, on the async DMA spectrum.

## Board checks

Three consecutive SRAM boots passed:

| Record | Last frame | FPS | APU IRQs | DMA services | Timer beats | Idle entries |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [Boot 1](async-lcd-boot-1.log) | 144 | 29.3 | 144 | 1616 | 2580 | 3253 |
| [Boot 2](async-lcd-boot-2.log) | 144 | 29.4 | 144 | 1616 | 2574 | 3245 |
| [Boot 3](async-lcd-boot-3.log) | 144 | 29.4 | 144 | 1616 | 2572 | 3243 |
| [Final compatible build](async-lcd-final.log) | 144 | 29.4 | 144 | 1616 | 2575 | 3244 |

Each run used async reset/sleep delays and DMA initialization commands, then:

- Started a full-screen pixel transfer and cancelled after observing its large
  DMAC block active. Immediately checked DMAC channel-enable, SSI enable, SER
  and DMA-request registers were zero, before any recovery operation.
- Sent cached/stack RGB565 data with an odd three-pixel count using 16-bit frames,
  and packed RGB565 pairs using 32-bit frames. These transfers completed; their
  transient test patches were replaced by the spectrum canvas.
- Presented the full initial canvas, then dirty bounding rectangles, including
  embedded-graphics fonts and the spectrum's bars/peak markers.
- Verified advancing APU/DMA/timer/idle counters, no capture retries, continued
  updates during the host observation, and UART echo.

## Startup investigation

The first uninstrumented run stopped after the startup banner and did not reach
its pass marker ([record](embassy-spectrum-async-lcd-test.log)). A subsequent
bounded initialization diagnostic passed the complete test
([record](async-lcd-init-diagnostic.log)). No failing register snapshot was captured,
so the original stall was not conclusively localized.

Review found that the example unmasked APU PLIC source 5 before constructing its
new owner, leaving a window for inherited audio events during async LCD setup.
The example now defers source 5 until Apu::new/into_async has masked/cleared it.
LCD initialization is also bounded by a two-second runtime diagnostic. The three
consecutive boots above passed after this ordering change. This is evidence of
successful repeated startup, not a claim that the uncaptured stall's root cause
was proved.

## Ownership and API

The optional async feature adds Lcd<MaixDockBus, Async>; existing blocking APIs
remain. Async initialization, commands, fills and images use the existing
AsyncDma owner/IRQs 27/28. Each image region uses one continuous pixel DMA;
even counts use packed pairs and odd counts use exact 16-bit frames. Short
commands also use DMA. A brief SSI wire-idle tail yields cooperatively.

The driver permanently retains 300 KiB of uncached staging; no caller image or
Canvas buffer is passed to hardware. Input may be cached/stack RAM. Cancellation
resets DMA and stops SSI/CS. A forgotten operation only references retained staging;
subsequent writes quiesce DMA before modifying it. Drop never returns that memory.

Canvas implements CPU DrawTarget with clipping and dirty tracking. present awaits
DMA and clears dirty state only after success, so cancellation retries the region.
The spectrum's cached 150 KiB pixel canvas is separate from uncached DMA staging.
It shares system DMAC sequentially with APU/FFT, and its independent 2 ms timer/LED
task runs throughout reset delays, capture, transforms and display transfers.

## Software checks

Host library tests (including clipping/dirty tracking, packed/odd RGB565 staging),
all firmware release builds, host/RV64 Clippy and documentation passed. The isolated
HAL package checks Rust 1.75 Blocking and Rust 1.81 Async compatibility. The existing
unstable F/D target-feature warnings remain; no ABI flags changed.

Final tested ELF SHA-256: `9b4a1b1ed240cadba54bb7db30d7208315940d9bd5a6f489e14a0546b6b93c79`.
The final build uses a range/map fill iterator compatible with Rust 1.81;
the preceding boots used an equivalent repeat/take iterator accepted by the
pinned compiler. The final compatible firmware passed the same board checks.
