# Burn integration for K210

This workspace crate routes eligible Burn Conv2d operations to the K210 KPU and
executes other convolutions with Burn Flex. Call `Router::conv2d` in a model's
forward path. The KPU route currently supports unsigned integral operands,
batch size one, unit stride and dilation, no bias, and 1×1 or same padded 3×3
kernels. It excludes results that could saturate at 255. Other Burn operations
continue to use Flex.

`QuantizedKpu` is the KPU backend for trained INT8 model schedules. It owns
tensor uploads, downloads, and convolution setup, including batch normalization
and requantization. `sigmoid_f32` runs detector logits through Burn Flex.
The [UltraFace model](models/ultraface/README.md) uses both paths through this API.

Trained models, reference assets, and board examples are organized here:

| Model | Runtime | Board examples |
| --- | --- | --- |
| [UltraFace](models/ultraface/README.md) | `k210_burn::ultraface` | Live camera/LCD, async camera, graph and stride probes |
| [Micro Speech](models/micro-speech/README.md) | `k210_burn::micro_speech` | Live microphone/LCD and reference audio fixture |
| [MLPerf Tiny KWS](models/mlperf-tiny/README.md) | `k210_burn::mlperf_tiny` | Live microphone/MFCC/KPU/LCD example and 1,000-input accuracy benchmark |

The `maix_dock_burn_kpu` example exercises KPU routing, Flex fallback, and a
subsequent CPU add. `maix_dock_burn_vision` captures the camera, applies fixed
edge filters through Burn and the KPU, and displays results on the LCD. Its
filters are hand designed orientation features, not a trained classifier.

```sh
cargo build --locked -p k210-burn --release --features hardware-examples \
  --example maix_dock_burn_kpu --target riscv64imac-unknown-none-elf
cargo build --locked -p k210-burn --release --features hardware-examples \
  --example maix_dock_burn_vision --target riscv64imac-unknown-none-elf
cargo build --locked -p k210-burn --release --features hardware-examples \
  --examples --target riscv64imac-unknown-none-elf
```

See the [Maix Dock validation](hardware/burn-vision-validation.md).
