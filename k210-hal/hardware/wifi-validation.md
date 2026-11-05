# Maix Dock M1W Wi-Fi validation

Test date: 2026-10-29. Board: Sipeed Maix Dock M1W with ESP8285, CPU 390 MHz
under the SRAM loader. Rust 1.99.1, target riscv64imac-unknown-none-elf with the
workspace F/D flags. Neither K210 MaixPy flash nor ESP firmware was updated.
The final transcript is [wifi-sram-test.log](wifi-sram-test.log).

## Observed on hardware

- UART2 routes K210 TX to IO7 and RX to IO6 at 115200 baud. IO8/GPIOHS0 controls
  ESP enable; IO0/GPIOHS1 holds the ESP boot strap low during reset.
- AT+GMR identifies AT 1.6.2.0, SDK 2.2.1 and Wroom 02 bin version 1.6.2.
- Station-only volatile mode, disconnect, single connection, normal transmission
  and IPD-info settings succeed. CIPRECVMODE=1 returns ERROR on this firmware;
  initialization selects the 4096-byte active receive fallback automatically.
- A credential-free station scan finds 7 networks in the final run (8 in an
  earlier run). Only the count is printed;
  surrounding network identifiers are deliberately omitted from public logs.
- Reclaiming IO0/6/7/8 while the adapter owns them is rejected.
- Hardware reset followed by reinitialization and another firmware query succeeds.
- Console UART RX/TX echo succeeds after the Wi-Fi checks.

The first Rust probe could not transmit because USR returned zero. The driver
now uses the implemented LSR.THRE status with programmable THRE mode disabled.
A subsequent version query exposed receive overflow caused by printing each
line to the console inside the receive callback. The final diagnostic buffers
all version lines first and prints only after completing the response. UART
status reads report receive errors even during TX polling, so they cannot clear
an overrun unnoticed.

Software verification passes 75 checks: 58 library tests, 10 documentation
tests and seven example tests. Host/RISC-V Clippy, release example builds, Rust
1.75 library checks on host/RISC-V, Cargo package verification and release
asset/privacy checks pass.

## Coverage and limits

No SSID/password was supplied and the diagnostic does not join an access point.
DHCP, DNS resolution, network TCP connect/send/receive and throughput therefore
remain unverified on a live network. No TLS or server behavior is claimed.
The observed AT 1.6.2 hardware uses active receive; passive mode is covered by
host fixtures and has not been tested on a newer physical ESP firmware here.

Host tests cover volatile initialization and capability fallback, escaped
credentials and command-injection rejection, scan parsing, IPv4 parsing, DNS and
connect/close sequencing, send prompts/chunk limits, both passive data headers,
binary payloads containing command-like text, interleaved active frames, partial
reads/EOF, timeouts, receive overflow and poisoned-session behavior. A model
transport checks protocol behavior; it does not simulate RF, UART electrical
properties or a real network peer. UART1/3 compile against the same register
block; UART2 is the instance exercised on the M1W.

The active receive queue is a bounded software queue fed by foreground polling,
not an ISR/DMA receive buffer. Applications must poll promptly while incoming
traffic is possible; a camera/FFT loop can otherwise overrun the hardware FIFO.
Every framing/transport overflow faults the session; reset and reinitialize to
recover. Pins, bank voltage, antenna and external UART timing remain board
requirements. The M1 variant without an ESP8285 is unsupported by this adapter.

References:

- [Sipeed M1W network wiring/example](https://wiki.sipeed.com/soft/maixpy/en/course/network/network_config.html)
- [Sipeed Dock variants](https://wiki.sipeed.com/soft/maixpy/en/develop_kit_board/maix_dock.html)
- [Kendryte UART register setup](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/uart.c)
- [Espressif ESP8266 AT instruction set](https://www.espressif.com/sites/default/files/documentation/4a-esp8266_at_instruction_set_en.pdf)
- [Espressif TCP receive commands](https://docs.espressif.com/projects/esp-at/en/release-v2.1.0.0_esp8266/AT_Command_Set/TCP-IP_AT_Commands.html)
