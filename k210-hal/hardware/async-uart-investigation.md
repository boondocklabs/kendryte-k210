# UART short-read investigation (2026-10-29)

The historical 4094/4096-byte echo failure has not been reproduced conclusively.
No claim of a confirmed root-cause fix is made. Tests used the existing USB-hub
connection at the user's request. SPI flash and SD were not written.

## Valid comparisons

- Instrumented pre-fence variant: 256 original cycling-pattern 4 KiB echoes
  passed (`async-uart-unordered-diagnostic.log`).
- Preserved original ELF: 256 cycling-pattern echoes passed
  (`async-uart-original-elf-diagnostic.log`).
- Preserved original ELF: 64 corrected varied-data echoes passed
  (`async-uart-original-varied-valid.log`).
- Deliberate one-second host pauses before and after the response header each
  passed (`async-uart-host-before-header.log`, `async-uart-host-stall-diagnostic.log`).
- Final hardened driver: 256 varied 4 KiB echoes (1 MiB each way), with 800 ms
  consumer pauses per echo, passed (`async-uart-final-stress.log`). Device input
  checksums and FIFO enqueue counts matched; no timeout/manual-IRQ recovery was
  needed. RX buffering, pending read/write cancellation, full duplex, deliberate
  overflow recovery, and idle interrupt checks also passed. Capture high-water
  was 4102 bytes; no normal-transfer drops were reported.

## Changes

TX now admits at most eight bytes per FIFO-empty interrupt instead of repeatedly
inferring additional space from the full bit. MMIO ordering fences remain. This
is defensive admission control, not evidence of a proven silicon status bug.
The driver records FIFO enqueue counts, which do not prove on-wire delivery.
The example records per-echo length, checksum, enqueue count and timeout-recovery
flags. A needed manual IRQ service fails the test rather than hiding a stall.
The host uses one continuously draining reader, checks partial writes and payload
lengths, and reports buffer overflow/errors explicitly.

## Excluded diagnostic failures

Two errors introduced during investigation were fixed and regression-tested:
startup initially bypassed the new capture reader, creating competing readers;
and `bytes(value)` generated malformed constant-byte test frames. Those records
(`async-uart-capture-startup-failure.log`, `async-uart-credit-stress.log`,
`async-uart-original-pattern-diagnostic.log`, `async-uart-deadline-diagnostic.log`)
are test-harness failures, not evidence of the historical UART fault.

An actual recurrence with the new device/capture accounting, or an independent
TX wire capture, is still needed to localize the original two-byte loss.
