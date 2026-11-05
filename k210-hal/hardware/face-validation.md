# YOLOv2 face detection on Maix Dock

Target: connected Sipeed Maix Dock, GC0328 QVGA camera and standard 320×240
ST7789 LCD. `maix_dock_face` boots from SRAM; MaixPy in SPI flash is preserved.
See [UART transcript](face-sram-test.log) and [model provenance](../models/README.md).

## Current pipeline

Detection remains at the original **320×240** resolution with the unchanged
Sipeed face model, anchors, confidence >0.5 and IoU >0.3. No resized model is
retained. Up to 16 yellow face boxes and confidence labels are drawn on the LCD.

DVP writes paired RGB565 display and native planar RGB888 KPU buffers from the
same exposure. Once a pair completes, capture starts into the other pair while
CPU/KPU process and display the completed exposure. Rust frame borrows prevent
recycling either completed buffer before inference and synchronous LCD DMA end.

The model is copied once into permanently immutable uncached SRAM, including
initialized burst tails. `Model::load_static_uncached` checks the same model and
hardware descriptors as the ordinary loader, plus address/alignment/tail bounds.
The KPU then reads resident parameters directly, avoiding per-frame weight copies.
CPU dequantization yields 20×15×30 logits. The existing YOLOv2 decoder and NMS
are unchanged. Overlays are composed into the completed display framebuffer
before one continuous LCD DMA transfer, preserving the flicker fix.

## Full-resolution near-30-FPS validation

The measured steady rate is **28.5 FPS**, including continued frame processing,
LCD output and periodic telemetry. This is measured over 30-frame cycle-counter
windows, not inferred solely from individual stage timings. The original
bring-up demo ran at about 2.3 FPS; the previous optimized serial pipeline ran
at approximately 9–10 FPS. The user confirmed that the new 15 MHz LCD preview is smooth and clean,
and that face boxes still track correctly at full speed.

| Stage, representative steady frame | Time |
| --- | --- |
| Wait for completed capture and arm next | 1.77 ms |
| Input hash (no CPU RGB conversion) | 0.13 ms |
| Resident-model inference, including RGB upload | 20.32 ms |
| Output extraction / YOLO decode | 0.87 ms |
| Overlay rendering | 0.65 ms |
| LCD DMA at 15 MHz | 10.25 ms |

Capture overlaps processing; its sensor exposure is not an additional stage to
add to those times. Face count and camera cadence can affect throughput; this
is an observed board result, not a guarantee for every scene.

Current hardware checks pass:

- All **9,000 float outputs are bit-identical** between the resident-parameter
  path and ordinary relocated-parameter inference on the same first native RGB
  camera input. Both paths execute real KPU convolutions.
- All 76,800 expected outputs from the three-load 65,536-weight numerical test
  match exactly; all 3,840 RGB upload round-trip bytes match.
- Completed display-frame hashes remain unchanged during inference while DVP
  fills the other pair, across the first three frames.
- Continued live telemetry, changing camera input hashes and UART echo pass.

See [final full-resolution profile](face-native-rgb-profile.log). The detector
is left running from SRAM and MaixPy in flash is preserved.

Build uses the original `riscv64imac-unknown-none-elf` LP64 ABI plus hardware
F/D instructions from `.cargo/config.toml`; startup enables FP state and clears
`fcsr`. This avoids the old PAC dependency's incompatible prebuilt assembly ABI
on the hard-float GC target. Rust 1.97.1 emits target-feature stability notices;
these are compiler configuration notices, and Clippy with `-D warnings` passes.
CPU and KPU run at their standard 390 MHz settings. The LCD clock is 15 MHz;
PLL0/CPU and camera clocks are unchanged by this optimization.

All 54 library, documentation and example tests pass, as do host/RISC-V Clippy,
release hardware example builds and documentation checks. Current hardware
coverage is the connected board, original model and checks above.

## Earlier serial-pipeline optimization (historical)

The optimized demo runs at approximately 9–10 FPS, versus about 2.3 FPS in the
original bring-up build. The user confirmed that the faster preview is clean
and the boxes still track faces correctly. The model, 320×240 input, anchors,
confidence threshold and NMS threshold are unchanged.

| Build | KPU clock | Inference | Observed frame time |
| --- | --- | --- | --- |
| Original, size optimized | 26 MHz bypass | 368 ms | 441 ms |
| Standard KPU clock, size optimized | 390 MHz | 101 ms | 203 ms |
| Standard KPU clock, speed optimized | 390 MHz | 68 ms | 169–170 ms |
| Plus word upload, packed conversion and early background filtering | 390 MHz | 31 ms | 101–102 ms |

These are on-board cycle-counter measurements with a background scene, not a
maximum-throughput claim. A logged steady optimized frame spent approximately
44.3 ms capturing, 9.4 ms converting RGB565 to RGB888, 31.1 ms on inference,
0.9 ms decoding, 0.6 ms rendering and 15.8 ms on LCD DMA. UART telemetry adds
some overhead outside the timed frame; face count and camera cadence also affect
throughput. Current limiting stages are capture and inference, followed by LCD.

Changes:

- `Clocks::with_kpu_pll_390mhz()` configures Kendryte's standard PLL1 preset
  (26 MHz × 60 / 4) and AI divider 1 before drivers are constructed. It consumes
  the clock owner, refuses a live PLL2 sourced from PLL1, and bounds lock waiting
  to 10 ms. CPU stays at 390 MHz; PLL0, camera and 10 MHz LCD clocks are unchanged.
- Release optimization uses level 3 instead of size optimization.
- Input widths divisible by 64 already match physical planar AI SRAM layout.
  The KPU upload path writes 64-bit words, skipping redundant zeroing and
  per-byte division. Other tensor layouts retain their padding-aware path.
- Camera conversion reads each packed RGB565 pixel pair once.
- For thresholds at least 0.5, non-positive objectness logits can be rejected
  before sigmoid, preserving confidence-filter behavior while avoiding expf
  for background anchors.

Validation: all 3,840 bytes of a patterned 320×4×3 RGB upload round-trip exactly
on hardware at 390 MHz. All 76,800 values in the three-load numerical test also
match. Host tests cover upload guard words, unaligned sources, physical-layout
equivalence, and detection with a negative objectness logit at thresholds below
0.5. All 53 library, documentation and example tests pass; host/RISC-V Clippy,
release builds and documentation checks pass.

Profiles: [original](face-baseline-profile.log),
[clock change](face-390mhz-profile.log),
[speed compiler setting](face-fast-profile.log), and
[final optimized firmware](face-sram-test.log).
The final optimized firmware is left running from SRAM; MaixPy flash is preserved.

## Multi-load KPU support

The face model contains pointwise layers with 32,768 and 65,536 weight bytes.
The safe driver now derives channels per load, load count and load bytes from
the convolution shape using the nncase v0.1 convention: each 8-bit weight load
is at most 30,720 bytes. For 128→256 and 256→256 pointwise convolutions,
this gives 240 channels / two loads and 120 channels / three loads respectively.
The final load can contain fewer output channels.

The ordinary parameter-copy path uses a permanently reserved 73,984-byte uncached
parameter workspace (64 KiB weight capacity plus batchnorm/activation). Every
model descriptor is checked against the canonical safe-driver reconstruction;
model parameter addresses are never used as hardware pointers. Layers beyond
the 64 KiB capacity are rejected. The existing permanent poisoning behavior
on KPU timeout is preserved.

The final demo includes a startup numerical test: a 20×15×256 pointwise layer,
256 output channels, 65,536 deterministic weights, three hardware loads and
76,800 output bytes checked against exact channel sums 1..32. This covers every
pixel/channel, including both load transitions and the partial final load.
The hardware test passed: all 76,800 output bytes matched exactly.

Host tests cover multi-load descriptor fields, workspace size, face-model
parsing, CHW anchor decoding, confidence ordering, duplicate suppression,
separate faces, output capacity, non-finite inputs, lengths and rectangle clipping.

## Current memory and limits

- Cached SRAM: embedded model 388,776 bytes; model CPU and reference-check
  workspaces 45,000 bytes each; numerical test input 230,400 bytes; float output
  36,000 bytes; decoder scratch 30,000 bytes; startup weights 65,536 bytes.
- Reserved uncached SRAM: two display buffers (307,200 bytes), two native RGB
  input buffers (460,800 bytes), resident model including padding (388,864 bytes),
  KPU workspace (73,984 bytes) and DMA workspace (4,096 bytes), plus alignment.
  These fit the reserved 1.5 MiB at `0x40480000`. Its cached alias is excluded
  from application RAM and stack by the linker.
- Both camera buffer pairs and resident parameters remain permanently reserved
  after errors or drop. KPU timeouts still poison the owner until restart.
- KPU AI SRAM is exclusively owned; hart 1 remains parked.
- No allocator, flash writes, host inference or detector input downscaling.
- The decoder remains specialized to Sipeed's single-class face model, with no
  identity recognition or dataset-level accuracy claim.

References:

- [Sipeed pretrained face model](https://github.com/sipeed/MaixPy-v1_scripts/blob/bf622c9cd1f83c85f3832dfaa7348094422b3419/machine_vision/models/face_model_at_0x300000.kfpkg)
- [Kendryte face example and region decoding](https://github.com/kendryte/kendryte-standalone-demo/tree/develop/face_detect)
- [nncase K210 load configuration](https://github.com/kendryte/nncase/blob/v0.1.0-rc5/src/NnCase.Converter.K210/Converters/Layers/K210Conv2d.cs)

- [Kendryte standard PLL1 preset and lock sequence](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/sysctl.c)
