# Maix Dock kmodel validation

Validated on the connected Sipeed Maix Dock, standard ST7789 LCD and GC0328
camera (sensor ID 0x9d), using `maix_dock_kmodel` and `tools/run_sram.py --kmodel`.
Firmware is loaded into SRAM; SPI flash and the existing MaixPy are preserved.
The UART transcript is [kmodel-sram-test.log](kmodel-sram-test.log).

## Model execution

The bundled Sipeed MNIST kmodel v3 contains 11 operators: three KPU convolutions
and eight CPU/transfer operators (dequantize, flatten, float fully connected,
quantize, add padding, remove padding, dequantize, softmax). Convolutions execute
on the K210 KPU; CPU layers use Rust and libm. No host inference is substituted.

At startup, the first eight labeled MNIST test images produced:

| Sample | Expected | Predicted | Confidence |
| --- | --- | --- | --- |
| 0 | 7 | 7 | 98.5% |
| 1 | 2 | 2 | 89.9% |
| 2 | 1 | 1 | 97.7% |
| 3 | 0 | 0 | 98.7% |
| 4 | 4 | 4 | 92.0% |
| 5 | 1 | 1 | 97.2% |
| 6 | 4 | 4 | 97.3% |
| 7 | 9 | 9 | 76.5% |

These eight samples validate the execution path, not general model accuracy.
Sources and hashes are recorded in [models/README.md](../models/README.md) and
[tests/data/README.md](../tests/data/README.md).

## Live camera demo

A central 168×168 camera crop is averaged to grayscale, contrast-normalized,
inverted, cropped around ink and centered into a 28×28 input. Hold a black digit
on white paper inside the yellow rectangle. A thumbnail displays the actual
normalized input. Model scores are shown as confidence, not calibrated accuracy.

The user confirmed that live recognition works. The initial display drew the
camera first, then UI bars, allowing camera pixels to flash through the bars.
The revised implementation draws the bars, text, crop box and thumbnail into
the captured framebuffer before sending the whole image in one continuous LCD
DMA transfer. The user confirmed that the revised display is clean and stable,
with no camera flashes through the top or bottom bars.

The revised firmware passed model loading, 8/8 labeled samples, live inference
and UART echo. Continued telemetry through frame 48 showed changing input
hashes and predictions; steady frames took about 101 ms (roughly 10 FPS),
including capture, preprocessing, inference, rendering and LCD transfer.
PLL1 is explicitly set to 26 MHz oscillator bypass before freezing clocks.

Memory:

- Model: 208,072 bytes in the application's SRAM image.
- CPU model workspace: 14,112 bytes, caller supplied.
- KPU parameter workspace: originally 39,168 bytes; now 73,984 bytes to support
  the face detector's multi-load weights. Static uncached SRAM.
- Camera framebuffer: 153,600 bytes, static uncached SRAM.
- DMA scratch workspace: 4,096 bytes, static uncached SRAM.
- No second display framebuffer or dynamic allocation.
- AI SRAM is exclusively owned by the KPU driver; hart 1 is parked.

## Supported scope and checks

The loader accepts v3, architecture 0, 8-bit files with a first KPU convolution.
Supported operators: K210 convolution, quantize/dequantize, float fully connected
(linear/ReLU/ReLU6), TensorFlow flatten, softmax, K210 add/remove padding and
upload. Convolution weights are now limited to 64 KiB per layer, fetched in
loads of at most 30 KiB; tensor and convolution limits follow `kpu::Conv2d`.
v4 and 16-bit models are rejected. See [face validation](face-validation.md)
for the subsequent multi-load extension. Model limits are 256 layers, 32 outputs, 4 MiB CPU workspace and a
16 MiB model file; actual board SRAM capacity can be lower than these caps.

Validation checks table/body bounds, offsets, CPU ranges and non-overlap,
parameter sizes, finite float parameters and supported hardware register fields
before execution. Hardware parameter pointers are relocated through the safe
KPU layer API. A failed run invalidates previously exposed output; a KPU timeout
poisons the device until restart, retaining its static parameter workspace.

Host tests cover the real model metadata, truncated/malformed models,
unsupported versions/operators, CPU numeric operations, digit preprocessing and
framebuffer clipping/pixel-pair preservation. All library/example tests,
host/RISC-V Clippy and release hardware example builds pass. Hardware coverage
is the bundled model plus the separate [KPU layer tests](kpu-validation.md);
compatibility with arbitrary v3 models is not claimed.
