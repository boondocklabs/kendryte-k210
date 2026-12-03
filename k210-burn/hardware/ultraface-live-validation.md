# UltraFace on Maix Dock

The earlier measurements below predate the `k210-burn` KPU abstraction and
Burn Flex face scoring. A new Burn-backed FPS run is recorded at the end.

On 2026-11-29, the examples were built in release mode for
`riscv64imac-unknown-none-elf` and uploaded to the attached Maix Dock via
`kprog sram` on `/dev/cu.usbserial-1112410`. No flash commands were sent.
The KPU clock reported 390 MHz.

`maix_dock_ultraface_graph_probe` uses the original trained INT8 TFLite
model's input from `couple.bmp` and compares six prediction heads with
LiteRT. All 1,032 head values differed by at most two INT8 levels; 1,028
were within one level. The K210 decoded two faces, near normalized rectangles
`(.454,.105,.690,.406)` and `(.150,.414,.378,.680)`. LiteRT found
`(.451,.102,.690,.408)` and `(.153,.412,.384,.678)`.

```text
ULTRAFACE GRAPH START KPU=390000000
ULTRAFACE HEAD 133 within1=256 total=256 max=1
ULTRAFACE HEAD 136 within1=64 total=64 max=1
ULTRAFACE HEAD 142 within1=24 total=24 max=1
ULTRAFACE HEAD 148 within1=509 total=512 max=2
ULTRAFACE HEAD 151 within1=127 total=128 max=2
ULTRAFACE HEAD 153 within1=48 total=48 max=1
ULTRAFACE GRAPH infer_us=20327 faces=2
ULTRAFACE BOX x=454 y=105 w=236 h=301 score=992
ULTRAFACE BOX x=150 y=414 w=228 h=266 score=990
ULTRAFACE GRAPH END
```

`maix_dock_ultraface_live` captures 320×240 RGB565 frames, samples a central
240×240 square to 128×128 RGB, runs the trained model, draws detections, and
blits to the LCD using DMA. After a user reported the camera image upside
down, the example enabled both GC0328 mirror and flip bits to rotate sensor
output by 180 degrees. Its model input and LCD frame come from the same
rotated capture, so the detection boxes use the same coordinates. The rotated
baseline firmware ran for 48 frames; three later windows each measured **5.9 FPS**.
Inference was about 123 ms per live frame. The observed camera scene had no face, so
the live run reported zero detections; the reference-image probe above
validates detection and box decoding. Serial output confirms the firmware
ran but cannot visually confirm the LCD orientation.

```text
ULTRAFACE LIVE START KPU=390000000
ULTRAFACE LIVE frame=1 faces=0 fps_x10=51 capture=58017 convert=2668 infer=122758 decode=96 draw=558 lcd=10249 us
ULTRAFACE LIVE frame=2 faces=0 fps_x10=62 capture=24431 convert=2661 infer=122755 decode=95 draw=556 lcd=10248 us
ULTRAFACE LIVE frame=3 faces=0 fps_x10=62 capture=24443 convert=2661 infer=122737 decode=95 draw=556 lcd=10248 us
ULTRAFACE LIVE frame=16 faces=0 fps_x10=59 capture=33661 convert=2661 infer=122740 decode=95 draw=555 lcd=10248 us
ULTRAFACE LIVE frame=32 faces=0 fps_x10=59 capture=33638 convert=2661 infer=122753 decode=95 draw=555 lcd=10248 us
ULTRAFACE LIVE frame=48 faces=0 fps_x10=59 capture=33660 convert=2661 infer=122741 decode=95 draw=556 lcd=10248 us
ULTRAFACE LIVE END
```

The first optimized runner chained 25 adjacent KPU layer pairs through AI SRAM,
avoiding intermediate downloads and reuploads. It retained host copies for
branches, detector heads, CPU layers, and stride-two depthwise sampling. On
the same trained reference image, all six prediction heads retained the
agreement listed above and the two decoded boxes were unchanged. Inference
fell from 116 ms to **29.6 ms**.

The optimized live firmware ran for another 48 frames with the 180-degree
camera rotation. Three later 16-frame windows each measured **14.8 FPS**;
live inference was about **29.4 ms** per frame. This is about 2.5 times the
previous live rate. The camera scene again had no face, so the live run
reported zero detections.

```text
ULTRAFACE LIVE START KPU=390000000
ULTRAFACE LIVE frame=1 faces=0 fps_x10=99 capture=58018 convert=2623 infer=29438 decode=98 draw=557 lcd=10249 us
ULTRAFACE LIVE frame=2 faces=0 fps_x10=169 capture=15902 convert=2620 infer=29461 decode=98 draw=555 lcd=10248 us
ULTRAFACE LIVE frame=3 faces=0 fps_x10=170 capture=15799 convert=2620 infer=29439 decode=97 draw=556 lcd=10248 us
ULTRAFACE LIVE frame=16 faces=0 fps_x10=148 capture=25034 convert=2620 infer=29443 decode=97 draw=555 lcd=10248 us
ULTRAFACE LIVE frame=32 faces=0 fps_x10=148 capture=25010 convert=2620 infer=29406 decode=97 draw=555 lcd=10248 us
ULTRAFACE LIVE frame=48 faces=0 fps_x10=148 capture=24978 convert=2620 infer=29430 decode=97 draw=555 lcd=10248 us
ULTRAFACE LIVE END
```

The next optimization lowered all three remaining 2×2-input convolutions to
4×4 padded KPU convolutions, cropping their 2×2 outputs. The reference-image
probe still matched all six prediction heads within two INT8 levels and
decoded the same two face boxes. Inference fell to **20.3 ms** on that image.

`async_ultraface` then used the DVP interrupt handler to arm the next camera
frame without waiting at VSYNC in the processing loop. Capture overlaps KPU
inference and the LCD's DMA transfer. The LCD transfer itself remains a
blocking DMA call on the current frame. Direct RGB565 word sampling and bit
expansion reduced conversion from about 2.6 ms to 1.9 ms; each expanded
channel differs by at most one byte from the previous integer scaling.

The final 128-frame run had zero detections throughout the face-free scene.
Across seven steady 16-frame windows, it measured **28.1 FPS** (the first
window measured 27.8 FPS). Inference was about 20.4 ms, RGB conversion 1.9
ms, and LCD DMA 10.2 ms per frame. The DVP interrupt counts and changing
frame samples were checked in an earlier 128-frame diagnostic run. The
reference-image probe, rather than the face-free camera scene, establishes
detection accuracy.

```text
ULTRAFACE PIPELINE START KPU=390000000
ULTRAFACE PIPELINE frame=16 faces=0 fps_x10=278 capture=787 convert=1877 infer=20428 decode=92 draw=571 lcd=10248 us
ULTRAFACE PIPELINE frame=32 faces=0 fps_x10=281 capture=753 convert=1877 infer=20444 decode=92 draw=571 lcd=10248 us
ULTRAFACE PIPELINE frame=64 faces=0 fps_x10=281 capture=752 convert=1876 infer=20455 decode=92 draw=571 lcd=10248 us
ULTRAFACE PIPELINE frame=96 faces=0 fps_x10=281 capture=751 convert=1876 infer=20451 decode=92 draw=571 lcd=10248 us
ULTRAFACE PIPELINE frame=128 faces=0 fps_x10=281 capture=774 convert=1876 infer=20427 decode=92 draw=571 lcd=10248 us
ULTRAFACE PIPELINE END
```

## Burn-backed FPS run

On 2026-11-29, the `async_ultraface` example (now in `k210-burn`) was built in
release mode and loaded into Maix Dock SRAM with `kprog sram`. It routed the
quantized KPU layers and tensor transfers through `k210-burn` and used Burn Flex
for all 172 face probabilities. The face-free camera scene yielded zero
detections. Seven steady 16-frame windows measured **28.1 FPS**; the first
window measured 27.8 FPS. No SPI flash commands were sent.

```text
ULTRAFACE PIPELINE START KPU=390000000
ULTRAFACE PIPELINE frame=16 faces=0 fps_x10=278 capture=632 convert=1918 infer=20477 decode=136 draw=574 lcd=10248 us
ULTRAFACE PIPELINE frame=32 faces=0 fps_x10=281 capture=628 convert=1918 infer=20471 decode=137 draw=574 lcd=10248 us
ULTRAFACE PIPELINE frame=64 faces=0 fps_x10=281 capture=622 convert=1918 infer=20481 decode=137 draw=573 lcd=10248 us
ULTRAFACE PIPELINE frame=96 faces=0 fps_x10=281 capture=648 convert=1918 infer=20474 decode=137 draw=573 lcd=10248 us
ULTRAFACE PIPELINE frame=128 faces=0 fps_x10=281 capture=626 convert=1918 infer=20475 decode=137 draw=574 lcd=10248 us
ULTRAFACE PIPELINE END
SRAM upload verified; no flash commands sent.
```

The decode stage rose from about 0.092 ms to 0.137 ms per frame, while the
reported FPS stayed at 28.1. The saved detector-head test confirms Burn's
probabilities match the scalar reference and still produce two sample faces;
this live run did not include a face in the camera scene.
