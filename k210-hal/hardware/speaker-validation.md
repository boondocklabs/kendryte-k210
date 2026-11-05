# Maix Dock speaker output test

Tested 2026-10-31 on the connected M1W Dock, with a passive speaker attached
(user confirmed). Loaded only K210 SRAM; K210/ESP flash and SD were not written.

The [Sipeed Dock schematic](https://akizukidenshi.com/goodsaffix/Maix-Dock_11.27%28Schematic%29.pdf)
shows a PT8211 DAC feeding the PAM8403 stereo amplifier and two differential
speaker connectors, J7 left and J8 right. IO33 is WS, IO34 DAC data and IO35 BCK.
The amplifier mute/shutdown pins are board-wired, not controlled by this test.
Sipeed's [I2S example](https://wiki.sipeed.com/soft/maixpy/en/api_reference/Maix/i2s.html)
also specifies right-justified playback for this DAC family. Configuration is
based on the [Kendryte I2S driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/i2s.c).

## Diagnostic

`examples/maix_dock_speaker.rs` exclusively configures I2S1 channel 0 using the
owned PAC peripherals before handing SYSCTL/FPIOA to the HAL. It is a board
hardware diagnostic, not a new general-purpose or async audio-output driver.
I2S0/APU and other peripherals are unused. PLL2 bypass supplies 26 MHz; divider
13 and 32-bit stereo slots give 15625 frames/s. PCM is signed 16-bit,
right-justified, with peak amplitude 2048 (about -24 dBFS) and 10 ms fades.

The sequence is 440 Hz left only, 880 Hz right only, then 660 Hz on
both, each one second long with 250 ms silence after each, then continuous digital silence. A single attached speaker hears its channel-specific tone and the both
channels tone. Samples are FIFO-polled, with bounded timeout, FIFO-overrun checks
and continuing console echo. The output remains at zero during silence.

[Hardware transcript](speaker-sram-test.log): all three 15625-frame streams
completed in 999-1000 ms each, TX FIFO overrun flag zero; independent UART RX/TX echo
passed. This verifies peripheral transmission and timing, not analog power,
frequency response, distortion or acoustic output. Listening confirmation is
recorded separately below when available. The final firmware leaves the DAC streaming zeros after the tones.

## Reproduction

```sh
cargo build --locked -p kendryte-k210 --release --features hardware-examples --example maix_dock_speaker --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/maix_dock_speaker --speaker --log k210-hal/hardware/speaker-sram-test.log
```

The RV64 example build and Clippy with warnings denied pass, apart from the
existing compiler notices for unstable +f/+d target features.

## Listening result

The user confirmed the tones are clear, but reported substantial background noise
and clicking. They clarified that this noise was present before this diagnostic
firmware ran. Therefore the tone test verifies audible playback, while the
pre-existing noise remains unresolved; it cannot be attributed to this example's
FIFO polling. DMA playback was considered but was not added on that evidence.
The final test runs the tones once and leaves continuous zero PCM for a baseline.
The schematic wires PAM8403 MUTE and shutdown high, so this board example has no
software amplifier-mute pin. Noise source has not been measured or established.

## DAC clocks stopped comparison

The user confirmed noise persists during continuous zero PCM. Added a build-time
`K210_SPEAKER_STOP_CLOCKS=1` mode: after the tones and one second of zeros,
firmware clears I2S1 CER, ITER, channel TER and IER, then replaces the audio routes
on IO33/34/35 with owned GPIOHS outputs held low. GPIO handles remain alive.
This stops the external BCK/WS/data signals; it does not remove DAC power or
shut down its analog section or the PAM8403. The GPIO levels are commanded low;
no oscilloscope measurement is available.

```sh
cargo --config 'env.K210_SPEAKER_STOP_CLOCKS="1"' build --locked -p kendryte-k210 --release --features hardware-examples --example maix_dock_speaker --target riscv64imac-unknown-none-elf
.venv/bin/python k210-hal/tools/run_sram.py /dev/cu.usbserial-YOUR-PORT target/riscv64imac-unknown-none-elf/release/examples/maix_dock_speaker --speaker-clocks-off --log k210-hal/hardware/speaker-clocks-off-test.log
```

The [clock-stop transcript](speaker-clocks-off-test.log) records register readback
CER=0 / ITER=0 / IER=0 and subsequent UART echo. RV64 build and Clippy pass.
Firmware is left in the stopped-clock state. Acoustic comparison is pending.
