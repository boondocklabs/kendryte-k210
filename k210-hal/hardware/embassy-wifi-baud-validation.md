# ESP AT baud switching — Maix Dock M1W

Tested 2026-10-30 with stock ESP8285 AT 1.6.2, over the existing USB/hub
connection. K210 firmware ran from SRAM. K210 flash, ESP flash and SD were not
written. Credentials were loaded from ignored `.cargo/wifi.local.toml`; the
private ELF must not be published.

## API and recovery

`AsyncMaixDockWifi::set_baud(rate).await` negotiates volatile UART_CUR, drains
TX, discards the transition response, resets/reinitializes only UART2, restores
its RX interrupt, then verifies AT and UART_CUR? at the new rate. Both ends use
8N1 without flow control. It returns actual K210 baud; `baud()` reads that value.
Invalid/unrepresentable rates and an allocated socket are rejected before I/O.
No UART_DEF command is used. Cancelling or failing a handoff poisons the session;
a complete physical reset restores UART2 and the module's saved 115200 boot rate.
The USB console is independent and remains at 115200 throughout.

Initial live-divisor reprogramming stalled inside synchronous UART configuration.
Diagnostic stage markers isolated this boundary; acknowledging a possible DW busy
interrupt and adding an async watchdog did not resolve it. The final driver uses
the constructor's UART reset/configuration sequence. The exact silicon cause of
the live-divisor stall was not established. Temporary register reads, markers and
speculative interrupt changes were removed before the final run.

## Final hardware results

The [clean final transcript](embassy-wifi-baud-sram-test.log) passed:

| Requested baud | Actual K210 baud | Echoed payload bytes | TCP connections | Test time | UART ring drops |
| --- | --- | --- | --- | --- | --- |
| 460800 | 460992 | 16899 | 3 | 1688 ms | 0 |
| 921600 | 919811 | 16899 | 3 | 1382 ms | 0 |

Each connection checked payload sizes 1, 511, 2048 and 3073, including NUL,
command-looking text and delimiters. Every byte was compared. Reads/writes were
interleaved in chunks of at most 512 bytes to respect active receive queue bounds.
Each rate received 18834 UART bytes including AT framing. Transport errors latch
and would fail the test; none occurred. No FIFO overrun or ring overflow occurred.
The 2 ms heartbeat advanced during every connection. Full run RX diagnostics:
41643 interrupts/received bytes, zero dropped bytes. Console RX/TX echo and
continuing timer progress passed afterward.

Also passed: invalid-rate rejection without poisoning; socket-open rejection;
negotiation back to 115200; deliberately cancelled handoff followed by reset and
reinitialization; completed 921600 handoff followed by physical reset and AT
verification at 115200. A prior diagnostic build independently passed both rates.

A temporary binary-transparent listener on the development computer's Wi-Fi
address supplied echo. Only the build-time echo-host value was overridden; private
configuration remains unchanged. Paddington's separate IPv4 routing issue is
recorded in [the earlier socket validation](embassy-wifi-validation.md).

Times include connection setup, AT commands and cooperative waits, and are not
raw UART throughput measurements. These are bounded echo checks, not sustained
unbounded receive or concurrent camera/network stress tests. Higher baud still
requires timely draining of the finite buffers.

## Reproduction

Use the private Cargo configuration and a reachable TCP echo endpoint:

```sh
cargo --config .cargo/wifi.local.toml build --locked -p embassy-kendryte --release --features hardware-examples --example async_wifi_baud --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_wifi_baud --wifi-baud --log k210-hal/hardware/embassy-wifi-baud-sram-test.log
```

The runner requires successful echo at both rates, recovery markers, zero-drop
firmware assertions, continuing heartbeat and independent console echo.

Software checks passed: 80 workspace library tests, 14 doctests, host all-target
Clippy, RV64 baud-example Clippy, package verification, formatting, release
hygiene, Python syntax, and RV64 HAL checks on Rust 1.75 (Blocking) / 1.81
(async). Existing unstable +f/+d compiler warnings remain unchanged.

The [weather demo regression](embassy-weather-after-baud-test.log) then passed
HTTP/JSON, async LCD DMA, UART echo and timer progress at 115200, with zero UART
drops. The board was left running the weather display. The temporary echo
listener was stopped.
