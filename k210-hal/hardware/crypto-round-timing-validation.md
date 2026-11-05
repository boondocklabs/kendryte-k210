# Crypto dashboard slowdown investigation

Tested 2026-11-01 on the Maix Dock at 390 MHz, using SRAM loads only.
The reported symptom was slowly falling MiB/s and increasing gaps between
LCD rounds. A cause or corrective driver change has not been established.

The dashboard now displays the previous complete start-to-start round interval
in milliseconds, and logs it as `interval_us`. This includes all four crypto
sections, validation, drawing, LCD DMA and UART output. The first interval is
zero. Per-operation throughput timing remains unchanged. The SRAM runner now
accepts `--observe-seconds` for longer observation without reopening/resetting
the serial connection.

An initial three-minute run of the existing firmware completed 90 rounds;
crypto section durations remained near 501–502 ms. A second three-minute run
of the instrumented single-hart example also completed 90 rounds and all
known-answer, bounds, cancellation/recovery and UART checks. See the
[instrumented transcript](crypto-round-timing-sram-test.log).

Excluding the first interval and round 2's startup/echo traffic, complete
rounds ranged from 2,043,390 to 2,044,429 microseconds. The first ten measured
intervals averaged 2,043,686 us and the last ten 2,044,254.8 us: an increase of
about 0.028%. First-ten to last-ten mean throughput changes were -0.006% SHA,
-0.021% AES128 ECB, -0.020% AES128 CBC and -0.021% AES256 decrypt. Thus a very
small drift was observed, but substantial progressive slowdown was not
reproduced during these observation windows. Longer uptime remains untested.
This is instrumentation, not a claimed fix.

Instrumented ELF SHA-256:
`52bc66b047c894d79d2e6e969a1de2fffda91c7257e6148a318bbf9954211c75`.
Throughput differs between firmware layouts; these runs should not be used
to claim a speed improvement over the prior AES validation build.

Reproduce from the workspace root:

```sh
cargo build --locked -p embassy-kendryte --features hardware-examples --release --example async_crypto --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/async_crypto --crypto --observe-seconds 180 --log k210-hal/hardware/crypto-round-timing-sram-test.log
```

The example remains running with the duration readout. Formatting, RV64 release
build and warning-denied Clippy pass (existing F/D target-feature notices
remain). Runner syntax/help and invalid observation-duration checks pass.
No crypto/DMA/runtime behavior was changed, and no flash or SD writes occurred.
