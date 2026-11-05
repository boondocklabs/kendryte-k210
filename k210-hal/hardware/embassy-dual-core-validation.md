# Dual-core Embassy — Maix Dock M1W

Tested 2026-10-30 over the existing USB hub connection with the pinned toolchain.
All firmware ran from SRAM; SPI flash and the inserted SD card were not written.
CPU clock: 390 MHz. Program: `embassy-kendryte/examples/dual_core.rs`.

## Implementation

The optional `dual-hart` feature selects one raw Embassy executor per hart,
including when `single-hart` is also enabled. The default backend remains
single-hart. Futures stay on their executor. Cross-core channels use Embassy
Sync's CriticalSectionRawMutex and a reentrant atomic lock plus local interrupt
masking. Per-hart executor contexts select the destination MSIP register.

The secondary assembly release gate does not use BSS or a stack before the
release entry is published. Hart 0 publishes a permanent 32 KiB aligned secondary
stack and entry, then sends an IPI. The loader needs that IPI to wake hart 1.
Both harts initialize their own trap vector/FP state and enable MSIE. Only hart 0
enables MTIE: one globally protected CLINT timer queue serves tasks on either
executor, waking hart 1 through MSIP when its timer expires. Neither executor
holds the global lock during WFI.

## Observed results

[Continuous stress run](embassy-dual-core-sram-test.log):

- **214,720 checked round trips** by 13.141 seconds, through two capacity-one
  channels. Each direction checks the sequence and all 32 payload words.
- Timer tasks on hart 0 and hart 1 requested 3 ms and 7 ms waits respectively,
  asserting no early completion and no task migration. Final observed counts:
  **4,328 / 1,875** timer iterations.
- **225,603 / 219,953** software interrupt services; **228,518 / 219,390** WFI
  entries. Per-report assertions require both cores' timer/IPI counters and
  checked round trips to continue advancing after the initial PASS.
- Both cores exercised nested critical sections while holding a shared RefCell
  borrow. Final protected counters: **219,049 / 216,596**. Payload, RefCell and
  sequence checks passed while timers and peer traffic ran concurrently.
- **16,250** hart-0 timer interrupts serviced the shared queue.
- UART echo passed on the uploader's existing serial handle. Live tasks and
  progress checks continued throughout the runner's observation window.

A [repeat of the final build](embassy-dual-core-repeat.log), after the single-hart
regression test, again completed 214,720 checked round trips by 13.141 seconds
with 4,328 / 1,875 timer iterations and successful UART echo. This is the firmware
left running on the board.

The [initial successful release run](embassy-dual-core-release-ipi.log) completed
20,000 round trips and continued timers afterward. The final diagnostic makes
channel traffic continuous as well as checking ongoing timer/IPI progress.

[Default single-hart regression](embassy-single-hart-regression.log) also passed:
nested critical sections, four self-wake polls, concurrent LED/heartbeat/console,
CLINT wall time against cycles, WFI wakeups and UART echo. At 8.002 seconds it
reported 32 LED transitions, 216 heartbeat iterations and 1,043 timer/idle entries.

## Startup investigation

The first release implementation published the stack and entry but did not send
an IPI. Hart 0 ran timers; hart 1 did not enter its executor. The diagnostic
[counters](embassy-dual-core-counters-diagnostic.log) showed zero rounds and zero
hart-1 beats/idle/IPIs. The [earlier assertion record](embassy-dual-core-startup-diagnostic.log)
identifies the same failed progress assertion.
Sending the release IPI resolved startup on this SRAM loader. No flash boot test
was performed.

## Scope and limits

This validates shared CPU state through the same cached SRAM addresses on both
harts. It does not validate mixing cached/uncached aliases or arbitrary DMA
buffers. Peripheral/PLIC ownership stays on hart 0; the second executor handles
software interrupts and application tasks. Its Embassy timer futures work through
the shared queue, rather than a separate hart-1 timer ISR. There is no task
migration, work stealing, secondary restart or stack reclamation. Keep critical
sections short; waiting for the peer while holding the global lock can deadlock.
The face/audio examples have not been partitioned between cores.

## Source checks

Workspace all-feature tests passed (74 unit tests and 14 doctests), as did nine
Python transport/protocol tests. Host all-target Clippy, RV64 all-example Clippy,
RV64 all-example release builds, dual-hart-only/no-default-feature compilation,
RV64 documentation with warnings denied, formatting and release hygiene checks
passed. The existing compiler warnings about unstable `+f,+d` target features
remain; the established K210 ABI/target configuration was not changed. CI now
builds both the default and dual-hart backends explicitly.
