# Bundled MNIST model

`mnist.kmodel` is Sipeed's trained MNIST digit classifier, distributed in
[MaixPy-v1_scripts](https://github.com/sipeed/MaixPy-v1_scripts/blob/bf622c9cd1f83c85f3832dfaa7348094422b3419/machine_vision/models/mnist.kmodel)
at revision `bf622c9cd1f83c85f3832dfaa7348094422b3419`.
The upstream MIT license is reproduced in [LICENSE-sipeed](LICENSE-sipeed).

- Size: 208,072 bytes.
- SHA-256: `5ddbc5b623d5e41f0332bea0661885231483cfd8e97983ac3b5c338341a97020`.
- Format: kmodel v3, architecture 0, 8-bit weights, 11 operators.
- Input: 28×28×1 unsigned grayscale, white digit on black, planar CHW.
- Output: ten float probabilities, digit classes 0–9.
- CPU workspace: 14,112 bytes; three KPU convolutions and eight CPU/transfer operators.

The camera example embeds this file in the SRAM image. It demonstrates real
model loading and inference; it is not a general object detector.

# YOLOv2 face model

`face.kmodel` is the `facedetect.kmodel` file extracted unchanged from Sipeed's
[face_model_at_0x300000.kfpkg](https://github.com/sipeed/MaixPy-v1_scripts/blob/bf622c9cd1f83c85f3832dfaa7348094422b3419/machine_vision/models/face_model_at_0x300000.kfpkg)
at revision `bf622c9cd1f83c85f3832dfaa7348094422b3419`. The repository's MIT
license is reproduced in [LICENSE-sipeed](LICENSE-sipeed).

- Size: 388,776 bytes.
- SHA-256: `e3c6669f96761e697de71f8f33116747025bc185c5238f7760e4bddc0be23a03`.
- Format: kmodel v3, architecture 0, 8-bit; 23 KPU convolutions plus dequantization.
- Input: 320×240×3 unsigned RGB888, planar CHW, no letterboxing or normalization.
- Output: 20×15×30 float logits, CHW (five anchors × six entries: x, y, w, h, objectness, face).
- CPU model workspace: 45,000 bytes. Largest weight tensor: 65,536 bytes,
  fetched in three loads with at most 30,720 bytes per load.
- Anchors: (1.889, 2.5245), (2.9465, 3.94056), (3.99987, 5.3658),
  (5.155437, 6.92275), (6.718375, 9.01025).

The anchors and decoding convention match Kendryte's
[face detector example](https://github.com/kendryte/kendryte-standalone-demo/tree/develop/face_detect).
The model detects a face class; it does not recognize identity.
