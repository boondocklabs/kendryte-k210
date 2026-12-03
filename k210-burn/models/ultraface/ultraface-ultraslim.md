# UltraFace UltraSlim evaluation

Source: [NXP's pretrained UltraFace UltraSlim INT8 TFLite release](https://huggingface.co/nxp/ultraface-ultraslim-imx), based on [Linzaer's Ultra-Light-Fast-Generic-Face-Detector-1MB](https://github.com/Linzaer/Ultra-Light-Fast-Generic-Face-Detector-1MB). The bundled upstream license is `LICENSE-ultraface`. This is an ordinary `.tflite` source model, not a Kendryte `.kmodel`.

- Model SHA-256: `3b0c65420e73d86edbfe426e59b6d321a5318ecc2cadb7731df04d9c1d8dff0a`; 383,288 bytes.
- Input: INT8 NHWC `[1,128,128,3]`, scale `1/128`, zero point `-1`. From RGB bytes, the quantized input is `RGB - 128`.
- Output: INT8 `[172,6]`, scale `1/255`, zero point `-128`; each row has background probability, face probability, and normalized `x1,y1,x2,y2` box coordinates. CPU nonmaximum suppression is needed.
- Convolution backbone: 21 ordinary convolutions (18 pointwise and three 3×3), 17 depthwise 3×3. No 5×5 layers.

`reference_ultraface.py` runs the original model with LiteRT. The bundled
[`couple.bmp`](fixtures/couple.bmp) comes from
[Arm's Apache-2.0 sample set](https://github.com/alifsemi/alif_ml-embedded-evaluation-kit/tree/main/resources/object_detection/samples).
On that image, it finds two faces at normalized boxes approximately
`(.451,.102,.690,.408)` and `(.153,.412,.384,.678)`. It saves the raw 172×6
INT8 output in `fixtures/ultraface_couple_output_i8.bin` for eventual board
comparison.

The `generate_ultraface_stride_probe.py` fixture generator uses LiteRT intermediate tensors from `fixtures/couple.bmp`. The `maix_dock_ultraface_stride_probe` example runs operation 6, a trained 64×64×32 depthwise layer, on the K210 at a measured 390 MHz KPU clock. The KPU does not apply pooling in depthwise mode: a descriptor claiming a pooled 32×32 output gave only 6,997/32,768 values within one INT8 level. Running the full 64×64 KPU convolution and selecting even rows and columns on the CPU gave **32,767/32,768 exact values**, with one value differing by one level. The HAL now rejects depthwise convolutions with a KPU pooling mode to prevent a misleading output shape.

`export_ultraface.py` produces an ahead-of-time Rust convolution schedule and
parameter blob from the original TFLite model. `k210_burn::ultraface::Runtime` routes all
38 convolutions to the KPU, lowering the three 2×2-input layers as 4×4
pad, KPU convolution, and crop. It
decodes the six prediction heads using the model's priors and CPU NMS. The
result is the trained model's detections without parsing a FlatBuffer on the
K210. The reference-image board run found both faces near the LiteRT boxes;
all six raw prediction heads were within two INT8 levels. See
[`ultraface-live-validation.md`](../../hardware/ultraface-live-validation.md).

`k210-burn` now abstracts the quantized KPU convolution path, while Burn Flex
computes sigmoid face probabilities from all 172 detector anchors. A subsequent
Burn-backed 128-frame board run retained **28.1 FPS**; the original results
below predate that decoder change.

The interrupt driven camera/LCD example measured **28.1 FPS** over steady
16-frame windows during a 128-frame run on the Maix Dock, compared with 14.8
FPS before interrupt driven capture and the 4×4 lowering, and 5.9 FPS before KPU
chaining. The runner keeps 25
consecutive layer pairs in AI SRAM; it transfers to CPU memory for branches,
detector heads, small-layer crops, and stride-two depthwise sampling. The
reference-image probe retained its LiteRT agreement after these changes.
