# Micro Speech on Maix Dock

The `k210_burn::micro_speech` module contains the pretrained TensorFlow Lite Micro **Micro Speech**
classifier. It takes 49 frames of 40 int8 audio features and returns scores for
`silence`, `unknown`, `yes`, and `no`. The checked-in model is 18,800 bytes.
`../../tools/micro-speech/export_model.py` extracts its weights and quantization parameters into a
fixed Rust inference kernel. That kernel runs on the K210 CPU because the model's
10×8 depthwise convolution does not fit the KPU's 1×1/3×3 convolution hardware.

`../../examples/maix_dock_micro_speech.rs` exercises microphone DMA, resampling from
the measured 15,625 Hz APU rate to 16 kHz, the hardware FFT, classifier inference,
serial scores, and the LCD. The frontend uses the reference model's integer window,
filter bank, spectral subtraction, PCAN, and log scaling. Its one-unit FFT energy
floor compensates for quiet bins where the K210 hardware FFT returns zero and
the reference fixed-point FFT retains a rounding residue. LCD labels require
at least 180/255 confidence.

On the connected Maix Dock, the official 30 ms `yes` and `no` audio fixtures
matched the reference features within 3 and 4 quantized units respectively.
The complete official one-second `yes`, `no`, `silence`, and `noise` fixtures
all classified as expected on the K210. The live microphone path also produced
scores. Recognition accuracy from live speech has not yet been measured;
microphone gain and the 15,625-to-16,000 Hz resampler may affect it.

The model, reference preprocessor model, and audio fixture come from
[TensorFlow Lite Micro's Micro Speech example](https://github.com/tensorflow/tflite-micro/tree/main/tensorflow/lite/micro/examples/micro_speech)
and are distributed under Apache 2.0. `weights.bin` and
`../../src/models/micro_speech/model_params.rs` are derived from that model. `../../src/models/micro_speech/frontend_params.rs`
is exported from the reference preprocessor; `../../tools/micro-speech/reference_log.cc` is
from the upstream Signal Library.

Host inference tests compare the Rust kernel with LiteRT 2.4.1 outputs:

```sh
cargo test -p k210-burn --offline
```

Build the SRAM example:

```sh
cargo build --locked --offline -p k210-burn --release \
  --features hardware-examples --example maix_dock_micro_speech \
  --target riscv64imac-unknown-none-elf
```

`maix_dock_micro_speech_fixture` runs the upstream feature and model fixtures
on the K210 without needing microphone input.
