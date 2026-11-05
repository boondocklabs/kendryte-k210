# Async DW UART1/2/3 — Maix Dock M1W

Tested 2026-10-31 using SRAM-only firmware on the existing USB/hub connection.
No K210 flash, ESP flash or SD writes. Test uses the DW UARTs' internal modem
loopback, with neutral pads IO10 TX / IO11 RX allocated sequentially. The M1W
ESP AT firmware is not involved. External wiring, a remote peer and independent
clock tolerance are outside this diagnostic.

## Implementation

The HAL async feature adds `Uart<P, Async, D>` (after its two lifetimes) with
injected async DelayNs, typed InterruptHandler<P> bindings and per-controller
retained 1024-byte RX / 512-byte TX rings. UART1/2/3 use PLIC 11/12/13. Runtime
PLIC dispatch/critical sections remain in Embassy. UARTHS and the specialized
M1W AT transport retain their existing implementations; UART2 owners are exclusive.

ISR reads the interrupt ID, drains RX/line errors and sends at most eight bytes
on a genuine TX-empty event. It masks idle TX interrupts. Reads/writes wait on
wakers; only final TEMT drain during flush uses frame-sized async delays because
THRE precedes the final stop bit. No DMA, heap or caller pointers are retained.
Split halves borrow the owner and remain on its hart. Queued TX continues after
cancellation; an individual Pending call consumes no unaccepted data. Waiter
wakers are removed on cancellation. read_exact/write_all can leave a prefix.

Overflow retains the oldest RX bytes, counts/discards new bytes and reports
BufferOverflow on the next nonempty read before returning retained data.
Line-status errors are latched even when observed from TX/flush. Conversion back
to Blocking awaits TX drain and discards software RX/errors. Ordinary drop masks
IRQs, discards software queues and resets FIFOs. 8N1/no flow control only.

## Hardware result

[Final transcript](async-dw-uart-sram-test.log): every UART passed these rates:

| Requested baud | Actual baud | Checked bytes per UART/rate | Unexpected drops | Line errors |
| --- | --- | --- | --- | --- |
| 115200 | 115180 | 16900 | 0 | 0 |
| 460800 | 460992 | 16900 | 0 | 0 |
| 921600 | 919811 | 16900 | 0 | 0 |

Total: **152100 bytes**, compared exactly. Four 4097-byte patterns include a
complete byte-value ramp, varied binary data, all zero and all 0xff. Concurrent
split RX/TX futures cover multiple software-ring wraps and partial writes. An
additional 512-byte accepted write is checked byte-for-byte after cancelling a
queue-full one-byte write. Each rate deliberately cancels an empty read and
checks empty read/write behavior. A 2 ms heartbeat advances throughout. After
flush, a 5 ms observation requires no further UART interrupts (no idle TX storm).

Each UART also sends 1281 bytes while no reader runs. Exactly **257 bytes are
intentionally dropped**, oldest **1024** retained in order, and the next read
reports BufferOverflow. Following that report and drain, a fresh binary message
is received correctly. No hardware line error occurred. Framing/parity/break
fault injection with an external peer was not performed. Async-to-Blocking
conversion then passes an NB byte echo; dropping releases pads for the next UART.
Console UARTHS RX/TX echo passes after all controller tests.

## Reproduction

```sh
cargo build --locked -p embassy-kendryte --release --features hardware-examples --example async_dw_uart --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_dw_uart --async-dw-uart --log k210-hal/hardware/async-dw-uart-sram-test.log
```

The runner requires all nine rate/controller PASS markers, all three controlled
overflow results and independent console echo. Firmware remains running its
console/timer loop afterward; UART1/2/3 have been dropped.

## Software checks

80 workspace library tests and 16 HAL doctests passed, including compile-fail
checks for wrong-UART interrupt binding and Blocking/Async trait separation.
Host all-target/all-feature Clippy and RV64 diagnostic Clippy passed. All RV64
workspace examples build with all features, including the existing AT Wi-Fi
examples. Documentation with warnings denied, package verification, formatting,
release hygiene and nine Python protocol/transport tests passed. Isolated HAL
RV64 checks passed on Rust 1.75 Blocking and 1.81 async. Existing unstable +f/+d
compiler notices remain unchanged.
