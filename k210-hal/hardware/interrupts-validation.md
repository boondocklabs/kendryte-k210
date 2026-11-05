# K210 interrupt and timer validation

Board: connected Sipeed Maix Dock, 26 MHz crystal, 390 MHz CPU, hart 1 parked.
`maix_dock_interrupts` boots in SRAM and preserves MaixPy in flash. The transcript
is [interrupts-sram-test.log](interrupts-sram-test.log).

## Hardware coverage

- All twelve channels across TIMER0, TIMER1 and TIMER2 run at once, with periods
  1..12 ms over a 240 ms observation. Every channel's count is checked against
  its expected rate, with allowance for interval boundaries and ISR latency.
- All six timer PLIC sources (14..19) are exercised, including simultaneous
  sibling channels sharing an IRQ. Per-channel EOI avoids clearing a sibling.
- Source priority 3 is blocked by threshold 3 while peripheral status becomes
  pending. Lowering threshold to zero resumes delivery.
- One-shot channel 0 fires once and stops on acknowledgement while periodic
  channel 1 continues on the same PLIC source.
- Masked one-shot polling detects and clears raw expiry without CPU interrupts;
  a second poll stays clear and the timer remains stopped.
- Nested local interrupt masking preserves disabled state inside both scopes and
  restores the original enabled state afterward. A previously disabled outer
  state remains disabled.
- A CLINT software interrupt is delivered once and cleared. CLINT counter rate
  is checked against CPU/50, and one-shot plus rearmed deadlines are exercised.
- The FP context test loads every FP register with an exact bit pattern and
  sets non-default FCSR flags/rounding. An interrupt handler deliberately clears
  all 32 FP registers and FCSR; trap return must restore every value exactly.
- UART RX/TX echo confirms that the application reaches the end of every test.

The first timing measurement with reload=13000 gave about 390028 CPU cycles
per nominal 1 ms period (390000 expected). This demonstrated the DW timer's
inclusive countdown. The final driver uses reload=ticks-1; the repeated
hardware run measured **389999 cycles versus 390000 expected**, and every
masked-polling, mask-restoration, timer, PLIC, CLINT and FP-context check passed.

## API and runtime limits

`interrupt::Plic` exclusively owns the hart-0 controller and is not Send/Sync.
Hart 1 stays parked. Source IDs 1..65 and priority/threshold 0..7 are checked.
Claim tokens complete automatically on drop; the peripheral must be acknowledged
first to prevent immediate reassertion. CPU MIE/MEIE are enabled separately.

Timer banks are sealed PAC instances with four channels each. They select
crystal/2 with divider 1 and stop/mask all channels during initialization/drop.
Positive intervals round upward, fit 32-bit ticks and report the rounded period.
OneShot is software-assisted: hardware reloads until the ISR/poller acknowledges
and stops it. No PWM/pin routing, async runtime or generic callback registry is
provided. CPU interrupts can be kept masked for polling applications.

CLINT owns both hart comparator/MSIP registers, exposes a read-only counter and
checked relative deadlines, and rejects zero periods or deadline overflow.
Counter wrap scheduling is not supported. Register access is RV64; no RV32
split-register protocol is claimed. CLINT does not implement a multicore runtime.

The application installs its own direct trap entry and handler. The test's
adapter saves sixteen caller-saved integer registers, all FP registers, FCSR,
MEPC and MSTATUS on a 416-byte aligned frame. The C ABI handler preserves the
remaining integer callee-saved registers. Startup enables FP state first.
Interrupts do not nest. Exceptions enter a visible panic path instead of
retrying the instruction. The handler does not print on successful interrupts.

Static ISR state is initialized before enabling delivery. Foreground access
masks MIE and returns only values, never references into shared handler state.
This discipline is an example runtime contract, not a general shared-state
abstraction supplied by the HAL. Local masking is not a multicore lock.

All 59 library, documentation and example tests pass, along with host/RISC-V
Clippy, release hardware example builds, documentation and Python syntax checks.

Host tests cover timer tick rounding/overflow, shared IRQ mapping, source bounds,
PLIC word boundaries, interrupt/exception cause decoding and CLINT deadline
rounding/overflow. The hardware checks above cover MMIO and real trap delivery.

References:

- [Kendryte timer driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/timer.c)
- [Kendryte timer definitions](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/include/timer.h)
- [Kendryte PLIC driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/plic.c)
- [Kendryte CLINT driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/clint.c)
