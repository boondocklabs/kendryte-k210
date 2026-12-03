# UltraFace on K210

The `k210_burn::ultraface` module runs the pretrained 128×128 INT8 UltraFace UltraSlim model
on the K210. Its ahead-of-time runtime calls `k210_burn::QuantizedKpu` for
convolution and tensor transfers, uses CPU code for unsupported convolutions,
and calls `k210_burn::sigmoid_f32` to calculate face probabilities from all 172
detector anchors through Burn Flex before box decoding and NMS.
The model code and assets live in `k210-burn`, outside the hardware abstraction layer.

The model, license, conversion scripts, generated parameters, and reference
fixtures are in [the model notes](ultraface-ultraslim.md). Board observations
are in [UltraFace validation](../../hardware/ultraface-live-validation.md).

```sh
cargo build --locked -p k210-burn --release --features hardware-examples \
  --example maix_dock_ultraface_live --target riscv64imac-unknown-none-elf
cargo build --locked -p k210-burn --release --features hardware-examples \
  --example async_ultraface --target riscv64imac-unknown-none-elf
```

The blocking example captures from the GC0328 and draws detections on the LCD.
The Embassy example overlaps interrupt driven capture, inference, and LCD DMA.
The Burn-backed async example measured **28.1 FPS** over seven steady 16-frame
windows on the Maix Dock. See the [board record](../../hardware/ultraface-live-validation.md).
