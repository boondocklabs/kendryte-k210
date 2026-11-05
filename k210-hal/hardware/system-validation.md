# Watchdog, RTC and PWM — Maix Dock M1W

Tested 2026-10-31 on the connected board with SRAM-loaded Rust firmware and the
existing USB/hub connection. No K210/ESP flash programming or SD sector writes,
erases or formatting were performed. The deliberate watchdog tests reboot the
board into its existing MaixPy flash image.

## Driver coverage

- `watchdog::Watchdog<WDT0/WDT1>` owns its peripheral and borrows frozen clocks.
  Crystal/2 clock, positive timeouts rounded up to 2^(16+TOP) cycles, feed,
  pending/acknowledge, current count, explicit stop by peripheral reset, direct
  reset or interrupt-then-reset. Drop/release leave an armed watchdog running.
  IRQs are PLIC 21/22; the driver does not install application handlers.
- `rtc::Rtc` owns RTC and calibrates from the declared crystal. Validated
  Gregorian calendar (years 1–3199), bounded coherent reads, weekday computation,
  leap-year/century fields, second/minute/hour/day ticks and future one-shot
  alarms. `on_interrupt()` on PLIC 20 returns tick/alarm events, deduplicates a
  repeated calendar second, and disables an expired alarm. Alarm service uses
  second ticks internally, filtering the requested user tick boundaries.
- `pwm::Pwm<TIMER0/1/2>` owns a whole timer bank and exclusively allocates four
  channels/pads per bank. It implements embedded-hal 1.0 SetDutyCycle on a
  0–65535 scale. Intermediate phases round to timer ticks, with at least one
  tick each. Exact endpoints use FPIOA's constant function. Channel changes
  restart the waveform; disable drives low and Drop releases the pad/channel.
  The same TIMER token cannot simultaneously back Timer and Pwm. CLINT is unused.

## Physical measurements

The diagnostic routes each of the 12 channels in turn to onboard LED IO12.
FPIOA PAD_DI senses the actual pad with its input path enabled/inverted for an
output-only function; no external jumper or oscilloscope was used. This checks
pad-level switching but does not characterize electrical edge quality.

All channels pass at **100 Hz and 1 kHz**, with **0%, 25%, 50%, 75% and 100%**
duties. Typical measured frequencies are 99–100 Hz and 999–1000 Hz using integer
edge-to-edge reporting. Sampled duty values agree within a few counts of the
65535-point scale. Exact 0%/100% levels, disabled-low output, duplicate channel
rejection, invalid frequency rejection and pad reclamation pass. The test's
50 ms duty sample includes 5 or 50 periods respectively.

Both watchdogs pass feeding longer than their timeout without interrupt/reset,
then deliver three serviced interrupts each. Requested 100 ms rounds upward to
**161319 microseconds**; measured first IRQ is about **161320 microseconds**.
Stopping them prevents further IRQs. Feeding WDT0 in direct-reset mode also
prevents reset.

RTC set/read and one-second physical rollovers pass for:

| Start | Result |
| --- | --- |
| 2024-02-28 23:59:59 | 2024-02-29 00:00:00 |
| 1900-02-28 23:59:59 | 1900-03-01 00:00:00 |
| 1999-12-31 23:59:59 | 2000-01-01 00:00:00 |
| 2099-12-31 23:59:59 | 2100-01-01 00:00:00 |
| 2000-12-31 23:59:59 | 2001-01-01 00:00:00 |

A minute tick at 12:01:00 and one-shot alarm at 12:01:01 both fire exactly once,
with three hardware second IRQs during the observation. Switching to second
ticks yields two more events in 2.1 seconds. Alarm cancellation and interrupt
masking pass. Each run also performs **64 cycles of second/minute/disabled
configuration changes**, checking the live register after every call.

## RTC write synchronization

Initial direct writes intermittently failed to latch even though some calendar
and IRQ tests passed. A settling delay alone was insufficient. The final driver
orders control/data MMIO with fences, allows at least one microsecond/eight
crystal clocks for mode transitions, and verifies each transaction after closing
its write window. It retries up to 16 times and returns SynchronizationTimeout
instead of silently accepting a missing write. Interrupt reconfiguration commits
separate disable/configure/enable phases. These APIs return Result, including
construction. The final hardware runs pass the repeated readback and timed IRQ
tests. Drop makes a bounded best-effort interrupt mask while leaving time running.

## Deliberate watchdog resets

`--system-reset 0` expires WDT0 in direct-reset mode. `--system-reset 1` leaves
WDT1's first IRQ unserviced and allows its second stage to reset the board. Both
commands print the arm marker and then produce a fresh MaixPy boot banner.
Observed arm-to-banner time includes flash firmware initialization and is not a
measurement of the hardware reset deadline.

The runner retains the uploader's open serial handle throughout. Reopening it
can toggle USB reset lines and confound the result. Before arming, it releases
only DTR/IO16 BOOT selection, leaving RTS/RESET deasserted; otherwise the watchdog
reset enters the ROM ISP loader. No control-line reset is requested after the
arm marker. The optional reset-status probe is read-only; older MaixPy lacks
machine.mem32, so the final runner uses uctypes with native aligned access.
An all-ones MMIO response is treated as unavailable, not as valid cause flags.
A boot image may clear flags
before this probe; a cleared flag is not treated as independent proof of cause.
In these runs WDT0 reached the MaixPy banner about 0.724 s after the arm marker
and WDT1 about 0.832 s afterward. WDT1's native reset-status read returned zero
after MaixPy startup; WDT0's earlier non-native probe returned all ones. Neither
probe is counted as independent reset-cause validation. The arm/boot transcripts
and unchanged RESET line establish the deliberate expiry tests.

Transcripts:

- [Normal diagnostic](system-sram-test.log)
- [WDT0 expiry](system-watchdog0-reset-sram-test.log)
- [WDT1 second-stage expiry](system-watchdog1-reset-sram-test.log)

## Software verification

95 workspace library tests and 16 doctests pass (one hardware-context README
snippet is ignored). Tests cover calendar/date validation, weekdays, register
packing, leap rules, tick boundaries, PWM quantization/limits, watchdog timeout
rounding/range and IRQ/reset flag mappings. Nine Python transport tests, host
all-target Clippy, RV64 diagnostic Clippy, all workspace RV64 example builds,
warning-denied docs, formatting, package verification and release hygiene pass.
Isolated package checks retain Rust 1.75 Blocking and 1.81 async support. Existing
unstable +f/+d compiler notices remain.

## Reproduction and references

See the [HAL guide](../README.md#watchdog-rtc-and-pwm) for build/run commands.
The normal diagnostic ends as an echo server with watchdogs stopped and RTC IRQs
masked. The reset variants boot MaixPy; reload the normal diagnostic afterward.
Higher PWM frequencies, RTC power-off retention and external backup power were
not characterized. No async wait/waker API is added for these peripherals;
configuration and IRQ-service methods can be used within an Embassy application.

Register/clock references: official Kendryte SDK
[watchdog](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/wdt.c),
[RTC](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/rtc.c),
[PWM](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/pwm.c),
[FPIOA](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/fpioa.c),
and the installed k210-pac 0.2.0 register definitions. New drivers implement
integer arithmetic, ownership, bounded transactions and error handling locally.
