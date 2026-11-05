# Async AES/SHA validation — Maix Dock M1W

This record describes the initial software-paced SHA implementation. Native
SHA DMA now works: see [the diagnosis and new validation](sha-native-validation.md)
and [latest native crypto log](sha-native-crypto-sram-test.log). The cause was
the DMA burst length; the current driver uses sixteen 32-bit beats per burst.
The measurements and ELF below are historical.

Tested 2026-10-31 with the existing USB connection and standard ST7789 LCD.
Firmware was loaded into SRAM only. K210/ESP flash and SD were not written.
The user confirmed the dashboard was clean and readable with stable updates.
The final run adds mode-conversion assertions without changing the UI.

Firmware: `embassy-kendryte/examples/async_crypto.rs`, release RV64IMAC with
workspace F/D flags, 390 MHz CPU, single-hart Embassy executor and parked hart 1.
Final ELF SHA-256:
`95f4af6e61a74afea3de110b4419e2058e54b381064aba8e25646d053c55a70c`.
The [serial transcript](async-crypto-sram-test.log) records all test markers,
UART echo and nine throughput rounds.

## Board checks

- AES-128/192/256 ECB and CBC encryption/decryption against all four blocks
  of public NIST SP 800-38A fixtures. Blocking and Async paths both pass.
  The dashboard counts twelve async direction/key/mode tests.
- SHA-256 `abc` on Blocking and Async paths, plus fifteen async pattern vectors
  of length 0, 1, 3, 55, 56, 63, 64, 65, 127, 128, 129, 1024, 4096, 16384
  and 65536 bytes. These exercise padding and block/staging boundaries.
- 64 KiB encryption for all six AES key/mode combinations, checked by SHA-256
  against independent OpenSSL ciphertext/hashlib digest fixtures; complete
  plaintext equality after decryption. AES output DMA chunks are 16 KiB.
- Unaligned AES input/output with unchanged guard bytes; unaligned SHA input.
  Invalid key/block lengths leave the provided output unchanged. Empty AES
  and conversion back to Blocking, successful reuse and return to Async pass.
- DMA sources 27/28 masked separately: pending SHA/AES operations cancelled by
  a 5 ms Embassy timeout. Additional 1 microsecond timeouts exercise early
  cancellation. After each, channel-enable bits are clear, crypto enables are
  clear, AES key registers are zero, interrupts are restored and a known-answer
  operation succeeds. This checks cancellation with DMA genuinely pending.
- A separate 2 ms timer task advances during the benchmark. The final run
  reaches 9,313 heartbeat ticks and 536,866 DMA handler services by round nine.
  LCD updates share the same exclusive async DMA owner between crypto calls.
  UART RX/TX echo and continued dashboard updates pass the host runner.

Fixtures are text constants in `examples/support/crypto_vectors.rs` under
`embassy-kendryte`. Regenerate with its `tools/generate_crypto_vectors.py`
(OpenSSL plus Python hashlib), then run the workspace formatter.

## Final measured throughput

| Operation | Observed KiB/s, rounds 2–9 | Approximate MiB/s |
| --- | ---: | ---: |
| SHA-256 | 7148–7164 | 7.0 |
| AES-128 ECB encrypt | 14494–14501 | 14.2 |
| AES-128 CBC encrypt | 14491–14498 | 14.2 |
| AES-256 CBC decrypt | 14288–14303 | 14.0 |

Each metric repeats whole 64 KiB calls for at least 500 ms, including staging,
setup/reset, padding and runtime overhead. LCD drawing is outside the interval;
AES output comparisons are outside it and SHA digest checks are inside it.
These are application throughput observations from one board. An earlier
build measured about 8.7/15 MiB/s; the table reports the final ELF, which also
checks mode conversion and empty AES. The cause of the build-to-build rate
difference has not been isolated.

## DMA and cancellation details

AES uses native output DMA request 20 and channel-1 interrupt 28. CPU input
FIFO service is bounded per future poll. SHA's native request 21 did not
progress during board testing. The final SHA path uses software-flow DMA,
fixed destination CPU input port `0x502c0020`, and exactly 64 bytes per transfer.
It awaits channel-0 interrupt 27, then cooperatively checks the SHA block
counter before submitting another block. Final digest readiness is also
cooperatively polled. This is not a verified native SHA handshake implementation
or a fully CPU-independent crypto pipeline.

DMA uses permanently retained, uncached 20 KiB staging; caller slices are
never DMA addresses. Async operations require an outer runtime timeout to
bound stalled hardware. Drop aborts DMA before resetting the peripheral;
AES key/IV registers are cleared. A completed AES output prefix can remain
on error or cancellation. SHA exposes a digest only after completion.
There is no authenticated encryption, GCM, padding or streaming context API.

## Software validation

98 workspace unit tests, 16 doctests (one ignored), nine Python transport tests,
all RV64 release examples, host/RV64 Clippy, warning-denied documentation,
formatting and offline release hygiene checks pass. Source packaging and
verification pass. The isolated package checks on RV64 using Rust 1.75 for
Blocking and Rust 1.81 for async. Existing unstable F/D target-feature notices
remain; those flags preserve the K210 firmware ABI.

## Primary references

- [Kendryte standalone SDK AES](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/aes.c): register order, modes and output DMA.
- [Kendryte standalone SDK SHA-256](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/sha256.c): CPU input, padding and digest order.
- [K210 technical reference](https://download.kendryte.com/developer/k210/HDK/K210%E6%8A%80%E6%9C%AF%E5%8F%82%E8%80%83%E6%89%8B%E5%86%8C.pdf): SHA input/DMA register discussion. Its register descriptions differ from the older SDK/PAC; unverified alternate input/control registers are not used by this driver.
- [NIST SP 800-38A](https://csrc.nist.gov/pubs/sp/800/38/a/final): public AES ECB/CBC known-answer fixtures.
