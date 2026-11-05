# Native SHA-256 DMA — Maix Dock M1W

Tested 2026-10-31 with the existing USB connection, 390 MHz CPU and standard
ST7789 LCD. All firmware loads used SRAM only. K210/ESP flash and SD were not
written. The earlier software-paced SHA implementation is superseded.

## Cause and fix

The initial native path inherited the shared DMAC's four-beat burst setting.
SHA input requires a complete 512-bit block per request. On this board,
four-beat 32-bit transfers leave SHA/DMA waiting, while sixteen-beat 32-bit
transfers complete the block and produce the correct digest. DMAC MSIZE=1
means four beats; MSIZE=3 means sixteen. The production path now sets both
source and destination MSIZE=3, 32-bit widths, incrementing source and fixed
destination `0x502c0020`, with SYSCTL request 21 routed to DMA channel 0.
SHA's DMA enable is bit 0 at offset `0x34`; no alternate input/control
registers are needed.

The [controlled regression log](sha-native-burst-sram-test.log) holds everything
else constant: disabled SHA DMA with sixteen-beat bursts stalls; enabled SHA
DMA with four-beat bursts stalls; enabled SHA DMA with sixteen-beat bursts
computes the known `abc` digest. SHA's completed-block counter changes from
zero to one only in the last case. The exploratory
[matrix log](sha-native-matrix-sram-test.log) also tried other widths, burst
lengths and input ports. Its SAR delta alone is not proof of delivery: DMAC
can prefetch source bytes while destination writes remain stalled.

Cancellation stress exposed a second failure. Resetting or aborting DMAC
mid-burst could leave the next SHA MMIO access hung: the reset returned, but
the subsequent SHA control-register write did not complete. This is consistent
with an abandoned bus transaction; the internal bus state cannot be inspected
from this UART diagnostic. Merely withdrawing SHA requests or making teardown
atomic did not solve it.

`AsyncDma` now tracks an active native SHA transfer and drains its current
4 KiB chunk before withdrawing requests and resetting DMAC/SHA. Draining uses
the hardware channel-enable bit and needs neither CPU FIFO service nor DMA
interrupt delivery. Hardware teardown and waiter cleanup occur in one critical
section. This also covers reuse after a deliberately forgotten transfer.
Cancellation can take the remainder of a chunk; it is not an instantaneous
hardware abort. As with DMAC reset, memory remains reserved until hardware
acknowledges quiescence, even if hardware itself has failed.

The async SHA driver stages up to 4 KiB per operation and awaits DMA IRQ 27.
Hardware handshakes pace all 64-byte blocks inside that chunk. The CPU no
longer polls the SHA block counter between blocks. It prepares padding/copies
staging and briefly polls final digest readiness after input DMA. Static DMA
workspace size stays 20 KiB. The public `hash` API is unchanged; an outer
runtime timeout can bound stalled IRQ waits; cancellation must still drain
hardware before releasing staging.

## Reproduce

From the workspace root:

```sh
cargo build --locked -p kendryte-k210 --features hardware-examples --release --example maix_dock_sha_dma --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/maix_dock_sha_dma --sha-dma --log k210-hal/hardware/sha-native-burst-sram-test.log
cargo build --locked -p embassy-kendryte --features hardware-examples --release --example async_crypto --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_crypto --crypto --log k210-hal/hardware/sha-native-crypto-sram-test.log
```

The diagnostic owns SHA/DMAC and uses bounded raw MMIO tests; interrupts remain
disabled there to isolate the hardware handshake. The Embassy dashboard uses
the production HAL and IRQ-driven DMA. Hart 1 stays parked in both.

## Expanded crypto validation

The [native crypto transcript](sha-native-crypto-sram-test.log) records:

- Twenty-one SHA hashes: `abc` plus pattern lengths 0, 1, 3, 55, 56, 63, 64,
  65, 127, 128, 129, 1024, 4032, 4087, 4088, 4095, 4096, 4097, 16384 and 65536.
  Reference digests come from Python hashlib; `abc` also checks Blocking reuse.
- Exactly seventeen DMA IRQ services for a 65,536-byte message: sixteen full
  4 KiB chunks and the 64-byte padding block. No fallback to per-block CPU pacing.
- All twelve AES-128/192/256 ECB/CBC direction tests, 64 KiB multi-chunk
  ciphertext/OpenSSL digest checks, complete decryption equality and unaligned
  input/output guards. Native SHA hashes the AES ciphertexts too.
- Masked-DMA-IRQ timeout recovery, early cancellation and 96 additional SHA
  cancellation/recovery cycles: sixteen repetitions at 1, 5, 20, 100, 500 and
  1000 microseconds. After each, DMAC enables are clear, SHA DMA is disabled,
  AES key registers are clear, and a fresh `abc` hash succeeds.
- Blocking/Async conversion, empty AES, UART echo, a concurrent 2 ms timer task
  and repeated LCD updates during sustained 64 KiB throughput tests.

Crypto firmware ELF SHA-256:
`6bd08c6e27ac3d9f6596b4a6955508d9e6ad5232550835ae86df6211a165dc1d`.
Burst diagnostic ELF SHA-256:
`132230dc9b2c13059744d82c72079115777ba57873ed9c0ac2cb2933384ef7ee`.

## Final measurements and regression checks

Both fresh SRAM boots passed, including 192 additional cancellation/recovery
cycles in total. The [repeat transcript](sha-native-crypto-repeat-sram-test.log)
confirms the same tests and nine benchmark rounds again. Each run reaches
9,084 concurrent heartbeat ticks and 53,581 DMA handler services by round nine.
The LCD dashboard is left running. Its appearance was confirmed by the user
before this transport change; no new visual confirmation was requested.

| Operation | Observed KiB/s across both runs | Approximate MiB/s |
| --- | ---: | ---: |
| SHA-256 | 33091–33098 | 32.3 |
| AES-128 ECB encrypt | 15440–15448 | 15.1 |
| AES-128 CBC encrypt | 15435–15447 | 15.1 |
| AES-256 CBC decrypt | 15284–15293 | 14.9 |

SHA-256 improves from approximately 7.0 to 32.3 MiB/s, about 4.6 times faster.
Each timed interval repeats whole 64 KiB calls for at least 500 ms, including
padding, staging, peripheral setup/reset and runtime overhead, excluding LCD
rendering. SHA digest comparison is inside the interval; AES output checks
are outside it. These are application measurements from one board.

The final source passes 99 workspace unit tests, 16 doctests (one ignored),
nine Python transport tests, all RV64 release example builds, host/RV64 Clippy,
warning-denied documentation, formatting and release hygiene checks. Source
packaging verifies successfully. The isolated HAL package checks on RV64 with
Rust 1.75 for Blocking and Rust 1.81 for async. Existing F/D target-feature
stability notices remain.

## References

The [Kendryte SDK SHA header](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/include/sha256.h)
defines the DMA enable and FIFO input. The
[SDK SYSCTL header](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/include/sysctl.h)
identifies request 21. These do not provide a working SHA DMA example; the burst
requirement and cancellation order above were established by board tests.
See [the initial crypto record](async-crypto-validation.md) for fixture provenance,
API scope and the historical software-paced rates.
