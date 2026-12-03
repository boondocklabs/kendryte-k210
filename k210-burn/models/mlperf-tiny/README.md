# MLPerf Tiny keyword spotting on K210

The `k210_burn::mlperf_tiny` module runs the official MLPerf Tiny keyword spotting (KWS)
DS-CNN on the K210 KPU. This is **not** the TensorFlow Micro Speech yes/no
model: KWS accepts a 49×10 INT8 MFCC tensor and predicts 12 classes. The model
is from [MLCommons Tiny](https://github.com/mlcommons/tiny/tree/master/benchmark/training/keyword_spotting)
revision `4addd0fa08d216e20637637874e084895f289da4`, SHA-256
`aeea436800704fce17b17292e4412630ad856e9d777c044c64ef748a880bd0ae`.
The upstream repository uses Apache 2.0.

The first layer is a 10×4 stride-two convolution, outside the KPU's supported
kernel sizes. `../../tools/mlperf-tiny/export_kws.py` lowers it to im2col over 40 channels and
a 1×1 pointwise KPU convolution. The patch extraction includes TFLite SAME
padding (top 4, left 1). The four 3×3 depthwise and four 1×1 pointwise layers
also use `k210-burn::QuantizedKpu`. The final average pool, fully connected
layer, and softmax run on the CPU.

## Measured result

Maix Dock, CPU and KPU at 390 MHz, SRAM loaded, release build. The official
1000-input `kws01` MFCC evaluation set produced **902/1000 correct (90.2%)**,
with **zero prediction mismatches** against LiteRT 2.4.1 on the same model and
inputs. That meets the MLPerf Tiny KWS 90% quality target.

The LCD status build measured model-only single-inference time (1000 evaluation
inputs): median **1,873 µs**, p90 **1,875 µs**, p99 **1,877 µs**. The timed section includes im2col,
KPU transfer and all layers, pooling, fully connected, and softmax. It excludes
MFCC generation, serial transfer, LCD drawing, and boot. The LCD shows progress
every 100 inputs and leaves accuracy, LiteRT mismatches, median, and p99 on
screen. The separate 20-run warm-up sample measured 1,872 µs median. These are
local measurements, **not an official
MLPerf submission**; the MLPerf runner protocol and submission validation have
not been performed.

The input order and labels come from
[EEMBC benchmark-runner-ml](https://github.com/eembc/benchmark-runner-ml/tree/cf7c2f2634608a7c0ea7458ab7cb3379f2863424/datasets/kws01).
`../../tools/mlperf-tiny/pack_eval.py` regenerates the packed input, label, and LiteRT prediction
files from that exact dataset revision. Labels are: down, go, left, no, off,
on, right, stop, up, yes, silence, unknown.

## Reproduce

```sh
./.venv/bin/python k210-burn/tools/mlperf-tiny/export_kws.py
./.venv/bin/python k210-burn/tools/mlperf-tiny/pack_eval.py /path/to/benchmark-runner-ml/datasets/kws01
cargo build --locked --offline -p k210-burn --release \
  --features hardware-examples --example maix_dock_kws_bench \
  --target riscv64imac-unknown-none-elf
target/debug/kprog sram --port /dev/cu.usbserial-YOUR-PORT \
  --firmware target/riscv64imac-unknown-none-elf/release/examples/maix_dock_kws_bench \
  --expect 'READY KWS bench complete'
```

The example runs entirely from SRAM and does not change flash. Its packed
evaluation set is embedded in the firmware to avoid serial input timing.

## Live microphone and LCD

`maix_dock_kws_live` captures the Dock microphone through the APU and DMA,
resamples its actual 15,625 Hz stream to 16 kHz, and scores a rolling one-second
clip five times per second. The frontend uses the [MLCommons training
pipeline](https://github.com/mlcommons/tiny/blob/4addd0fa08d216e20637637874e084895f289da4/benchmark/training/keyword_spotting/get_dataset.py)
MFCC settings: 30 ms periodic Hann, 20 ms hop, 512-point FFT, 40 mel bands from
20 to 4,000 Hz, and ten MFCC coefficients. It applies the reference model's
input scale and zero point. The LCD shows the recognized word and score;
silence, unknown, and lower-confidence predictions appear as “listening...”.
The changing status is rendered into a small offscreen buffer and sent in one
LCD DMA transfer only when the visible word or confidence band changes. This
avoids the large clear-then-text redraw that caused visible flicker. The boot
title still uses the blocking LCD path, and MFCC extraction remains on the CPU.
The header displays a 240×76 RGB565 version of Burn's
[`logo-burn-neutral.webp`](https://github.com/tracel-ai/burn/blob/f2d5ed457656637e5000e3429b7d2ac2b5b002d6/assets/logo-burn-neutral.webp)
wordmark, sent through LCD DMA at startup.

```sh
./.venv/bin/python k210-burn/tools/mlperf-tiny/make_frontend_fixture.py
cargo build --locked --offline -p k210-burn --release \
  --features hardware-examples --example maix_dock_kws_live \
  --target riscv64imac-unknown-none-elf
target/debug/kprog sram --port /dev/cu.usbserial-YOUR-PORT \
  --firmware target/riscv64imac-unknown-none-elf/release/examples/maix_dock_kws_live \
  --expect 'READY KWS live microphone'
```

On the Dock, the independent `yes_1000ms.wav` fixture matched all **490/490**
quantized MFCC bytes and produced a **255/255** “yes” score through the KPU.
The live microphone path ran for 20 predictions without capture errors; the
MFCC stage took about **23 ms**, and KPU inference about **2.05 ms** per score.
The live test was in ambient sound, so spoken-word recognition on this board
has not yet been measured.
