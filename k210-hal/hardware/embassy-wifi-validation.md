# Embassy ESP8285 AT sockets — Maix Dock M1W

Tested 2026-10-30 over the existing USB connection, with stock ESP8285 AT 1.6.2.
Firmware ran from K210 SRAM; neither K210 flash, ESP flash nor SD were written.
Network credentials and the TCP endpoint live in the Git-ignored
`.cargo/wifi.local.toml`, loaded explicitly with Cargo --config. They are not
printed in test transcripts. The local test ELF contains credentials and must
remain private.

## Implementation

The HAL async feature adds AsyncEspAt<T, D> and AsyncMaixDockWifi with async
scan/join/IPv4/DNS/TCP operations and embedded-io-async Read/Write. These are ESP
socket-offload operations, not an embassy-net raw-frame driver. The HAL has no
Embassy dependency: an async DelayNs is injected by the application.

UART2 PLIC source 12 drains hardware RX into a retained 8 KiB interrupt ring.
Line errors and software overflow latch until reset; TX status reads are
serialized with the ISR so they cannot silently clear an RX error. Empty RX/full
TX byte waits yield in 100 us timer steps; an idle socket Read retries after
1 ms. AT framing uses the same pure parsers/event state as the Blocking driver,
with a 4 KiB active payload queue and bounds checks. One exclusive owner/socket
is supported; no background AT parser, split reader/writer or unbounded stream
buffering is provided. Applications must keep draining arriving data.

Partial AT operations are cancellation-sensitive. A poison flag is stored before
any I/O, so dropping or forgetting an in-flight operation prevents another
command. A complete physical reset restores the UART/parser boundary. Reset
itself is also cancellation-sensitive. Framing errors, transport errors, overflow
and command timeouts fault the session. An explicit modem ERROR remains Error::At.

## Observed hardware results

The [recovery diagnostic](embassy-wifi-recovery-diagnostic.log) verified:

- A deliberately cancelled firmware query leaves the session faulted; attempted
  reinitialization is rejected until physical reset completes.
- Async reset, initialization, firmware query and station scan succeed. The
  firmware rejects passive mode, selecting active receive as expected.
- A concurrent 2 ms Embassy timer task reached 2,175 iterations during setup/scan.
- Wi-Fi join, IPv4 configuration query and DNS command succeed using private
  settings. Addresses and network identifiers are omitted from the log.
- The UART2 ISR serviced 2,098 receive interrupts / bytes with zero ring drops
  before the connection attempt returned Error::At.

## Live TCP echo result

The [same-subnet TCP echo test](embassy-wifi-tcp-local-echo.log) **passed** against
a temporary listener on the development computer's Wi-Fi address:

- Three independent TCP connect/close cycles.
- Every cycle checked binary application payloads of 1, 511, 2048 and 3073 bytes:
  **16,899 echoed payload bytes total**, including NUL and command-looking strings.
- Standard embedded-io-async write_all/read/flush paths were exercised. Writes and
  reads were interleaved in at most 512-byte chunks to bound active receive queues.
- The 2 ms timer task reached **6,404 iterations** at the end of socket tests and
  **8,899** during continuing observation. Heartbeat progress was asserted during
  socket work; UART echo afterward also passed.
- UART2 ISR: **21,056 interrupts / received bytes**, **zero ring drops**.
- Physical cancellation/reset recovery, station scan/join, IPv4/DNS and active
  receive fallback all passed in the same run. Flash and SD were not written.

Only the build-time echo-host value was overridden for this run. The user's
private Cargo configuration still points to Paddington. The same-subnet test
isolates and validates the AT socket path independently of routing/firewall rules
between the Wi-Fi and Paddington subnets. It does not verify concurrent camera
inference/networking, sustained unbounded receive, TLS or multiple sockets.

## Paddington network investigation

The original Paddington/port-8811 listener works over loopback, but connections
from the development computer to its configured IPv4 address time out. IPv4 SSH
also times out; the working SSH session uses IPv6. The initial suggested UFW rule
used Paddington's subnet rather than the Wi-Fi clients' subnet. A temporary private
board-address diagnostic established the correct client subnet and a corrected
source rule was provided. Address-printing instrumentation was then removed.
Remote sudo still requires interactive authentication, so no firewall change was
made by the agent. The user was asked for the installed-rule status. The user subsequently reported UFW inactive. A fresh listener still timed out
from the development computer. Read-only routing diagnostics then showed that
Paddington has only its connected Ethernet IPv4 subnet and Docker's disconnected
subnet, with no IPv4 default route. `ip -4 route get` for the client returned
Network is unreachable. The configured echo address is on a different IPv4 subnet
from both Wi-Fi clients. IPv6 has a working router, explaining why SSH works.
No host network configuration was changed; enabling/configuring an appropriate
IPv4 address and route requires the user's privileged access. Paddington IPv4
echo remains unverified; this is separate from the successful local echo.

Earlier records: [initial](embassy-wifi-sram-test.log),
[socket diagnostic](embassy-wifi-socket-diagnostic.log),
[Paddington rerun](embassy-wifi-tcp-echo.log),
[second Paddington rerun](embassy-wifi-tcp-echo-final.log).

## Software verification

Six new async tests pass: active binary frames interleaved with sends, both
passive header variants/EOF, volatile escaped credentials, cancellation and
forgotten futures, malformed/overflow/transport/timeout poisoning, and standard
async partial writes. Mock transports inject WouldBlock and the delay yields
Pending to exercise suspension across framing boundaries. An initial test
incorrectly expected a nonblocking receive to wait for a delayed CLOSED event;
it now uses the async Read interface, which has that waiting contract.

Workspace tests passed: 80 library unit tests and 14 doctests. Nine Python
transport/protocol tests passed. Host all-target and RV64 async-example Clippy,
RV64 all-example release build, documentation with warnings denied, packaging,
Rust 1.75 Blocking and Rust 1.81 async checks, formatting and release hygiene
passed. The existing unstable +f/+d compiler warnings remain unchanged.
