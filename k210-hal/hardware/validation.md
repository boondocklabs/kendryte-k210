# Maix Dock hardware validation

Validated on the user's attached Sipeed Maix Dock on 2026-10-24 through
a CH340/CH552 USB serial adapter. SPI flash was not written.
The temporary uploader environment used kflash 1.1.6 and pyserial 3.5.

## Installed firmware

The MaixPy probe identified:

- MicroPython/MaixPy `v0.6.2-29-g47432e308`, built 2021-02-22.
- Machine: `Sipeed_M1 with kendryte-k210`.
- Reported CPU/KPU frequencies: 403 MHz / 398 MHz.
- PLL0 register `0x026f47d0`, CLK_SEL0 `0x0000f249`.
- HAL clock-decoding formula gives exactly 403,000,000 Hz.
- UARTHS divisor: 3497; RX is IO4, TX is IO5.
- Board metadata places the RGB LEDs on IO12, IO13, and IO14. Color labels
  were not independently checked against this hardware revision.

The live register snapshot is now a Rust regression test.
[MaixPy inspection transcript](maixpy-inspection.log) includes the raw values
and confirms MaixPy boot after SRAM testing.

## Rust HAL execution

Built the `maix_dock` example in release mode for
`riscv64imac-unknown-none-elf`. The ELF entry is `0x80000000`.
`tools/run_sram.py` loads it with kflash's mandatory `sram=True` option and
captures UART data on the existing connection. The ROM loader left the CPU
at 390,000,000 Hz; the HAL selected a baud divisor yielding 115,214 baud.

The firmware exercised:

- Duplicate GPIO channel, duplicate pad, UART pad conflicts, and out-of-range
  channel/pad rejection.
- GPIOHS0 on IO12: output low/high latch state, input conversion and read.
- GPIO drop, route release, and reclamation of the same pad/channel.
- A 100 ms `DelayNs` delay measured by CLINT `mtime`: 780,002 ticks, compared
  with 780,000 expected using the K210's CPU/50 timer clock.
- UART text output and nonblocking flush completion.
- Host-to-board `K210\r\n` receive and exact echoed bytes.

All checks passed. See [captured UART output](sram-test.log).
After the uploader closed its serial connection, the MaixPy probe reopened
the port and confirmed the original MaixPy boot and clock configuration.

## Limits

GPIO latch state and an input read are software-observable checks. No scope,
logic analyzer, external loopback jumper, or visual LED confirmation was used.
LED color, output voltage/current, baud timing on the wire, and interrupt or
multi-hart behavior are not established by this run. The SRAM example disables
interrupts and parks any secondary hart that enters its startup code.

## Repeat

Use the commands in the repository README. The UART runner writes a fresh
`hardware/sram-test.log`. The MaixPy register probe is read-only and does not
consume UART RXDATA. Opening the serial port can reset the board; the probe
interrupts the current MaixPy program to reach its REPL.

The uploader's SRAM option is documented by the
[upstream kflash project](https://github.com/kendryte/kflash.py/blob/master/README.rst).
