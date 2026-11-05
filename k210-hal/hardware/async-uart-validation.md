# Interrupt-driven async UARTHS validation

Observed on 2026-10-29 on the connected Sipeed Maix Dock M1W, using its USB
console through UARTHS on IO5 TX / IO4 RX at a requested 115200 baud (actual
115214). Hart 1 stayed parked. Firmware was loaded into SRAM; SPI flash and SD
were not written. The UART test server and LED task were left running.

The current driver lives in `k210-hal`, enabled with its additive `async`
feature. `Serial` defaults to `Blocking`; the example consumes it into
`Serial<Async, embassy_time::Delay>` with an explicit interrupt-binding token.
The HAL owns all UART state and interrupt handling, and has no Embassy
dependency. The example supplies runtime setup, a critical-section provider and
an async delay implementation for final transmit drain.

Build uses Rust 1.99.1, RV64IMAC LP64 with the workspace F/D flags. The example
shares the existing SRAM startup, linker script and FP-preserving trap adapter.
The PLIC dispatcher services source 33 and completes claims after UART service.

ELF SHA256: `c5c41943b789520017bd5728e8919df0148552b762744228023cd128c4e66275`.
Captured result: [async-uart-sram-test.log](async-uart-sram-test.log).

## Reproduce

From the workspace root, with kflash installed in the Python environment:

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_uart --target riscv64imac-unknown-none-elf
.venv/bin/python embassy-kendryte/tools/run_uart.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_uart --echo-rounds 32
```

The runner keeps the uploader's serial connection open for all tests. It checks
binary payloads byte for byte and logs their lengths/hashes, rather than writing
binary payloads into the text record. It never requests flash mode.

## Results

- Empty driver reads/writes returned zero without waiting.
- Binary echo passed lengths 0, 1, 7, 8, 9, 255 and 1024, plus 32 consecutive
  4096-byte echoes (128 KiB each direction), covering FIFO boundaries and
  transfers larger than the RX software ring. Four bounded host CPU workers
  ran concurrently for 30 seconds during this final stress run.
- RX interrupts buffered 768 bytes while the consumer task slept for 200 ms.
  The firmware checked ISR reception counters before resuming its read.
- A pending read was cancelled by a 30 ms timeout; the next read succeeded.
- A write future was deliberately dropped on its first Pending result with
  the TX FIFO full. Exactly 9 bytes from earlier completed writes reached the
  host; the cancelled call added no bytes. Flush and later writes succeeded.
- Separate RX/TX futures simultaneously transferred 4096 bytes each way.
  The independent 250 ms LED timer task advanced during that transfer.
- Normal transfers had zero software RX drops and nonzero TX interrupt wakeups.
- A 1536-byte flood while the reader slept reported Overflow, retained the
  oldest 1024 bytes, counted exactly 512 discarded new bytes, and recovered for
  a subsequent echo command.
- The final recorded counters were 155,814 UART handler calls, 139,108 received
  bytes, 512 deliberate drops, 16,706 TX wakeups, 101 LED transitions and 155,966
  executor idle entries. Counts include test framing and diagnostic responses.
- A quiet interval showed no TX interrupt storm, and the LED task continued
  while the UART reader awaited input without a periodic read-poll timer.

## Refactor checks and intermittent short-read investigation

Blocking-only HAL builds passed Rust 1.75 checks on host and RV64. The async
feature passed isolated-package Rust 1.81 checks on both targets. The async
HAL's normal dependency graph contains no Embassy crates. Host checks passed
77 unit/example tests and 14 doctests, including three compile-fail checks for
mode/trait separation and a required interrupt binding. All existing blocking
firmware examples also built with async enabled.

One early repeated run received only 4094 of 4096 echo bytes while host builds
were running. That failed capture is retained in
[async-uart-refactor-initial-failure.log](async-uart-refactor-initial-failure.log).
It was not reproduced by 16 baseline long echoes without heavy host activity;
see [async-uart-refactor-baseline.log](async-uart-refactor-baseline.log).

Explicit RISC-V I/O fences were then added between TX FIFO writes and subsequent
full-status checks, and after interrupt-enable writes. The final 32-echo run
with bounded host CPU load passed, along with all cancellation/overflow checks.
This establishes the final test result, not a proven root cause for the earlier
short read; host/USB transport loss versus peripheral behavior remains
unresolved. The runner now supports `--echo-rounds` and records probable missing
byte offsets and device counters if another echo short read occurs.

## Scope

This validates UARTHS, not the DW UART1/2/3 peripherals. RX uses a fixed 1 KiB
software ring; TX uses its eight-entry hardware FIFO. There is no DMA or flow
control. Hardware framing/parity/overrun status is unavailable on UARTHS; only
software ring overflow is reported. Individual pending reads/writes are tested
for cancellation; multi-call read_exact/write_all can commit a prefix before
cancellation. Drop/reattach and electrical fault injection were not exercised.
The test is not a long-duration soak or maximum-baud benchmark.

## Later investigation

See [the investigation record](async-uart-investigation.md) for FIFO-credit
hardening, host capture changes and a 256-frame delayed-consumer stress pass.
The original short read remains unconfirmed; earlier fencing was not proven
to be its root-cause fix.
