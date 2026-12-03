"""Run the bundled pretrained UltraFace model on the reference face image.

Requires ai-edge-litert, numpy, and Pillow. Writes the raw INT8 output for
future K210 end-to-end parity checks and prints boxes after simple CPU NMS.
"""

from pathlib import Path

import numpy as np
from ai_edge_litert.interpreter import Interpreter
from PIL import Image


ROOT = Path(__file__).parent
interpreter = Interpreter(model_path=str(ROOT / "ultraface-ultraslim-128-int8.tflite"))
interpreter.allocate_tensors()
image = Image.open(ROOT / "fixtures/couple.bmp").convert("RGB")
pixels = np.asarray(image.resize((128, 128)), dtype=np.int16)
(ROOT / "fixtures/ultraface_couple_rgb128.bin").write_bytes(pixels.astype(np.uint8).tobytes())
interpreter.set_tensor(0, (pixels - 128).astype(np.int8)[None])
interpreter.invoke()

output_info = interpreter.get_output_details()[0]
raw = interpreter.get_tensor(output_info["index"]).reshape(-1, 6)
(ROOT / "fixtures/ultraface_couple_output_i8.bin").write_bytes(raw.tobytes())
scale, zero = output_info["quantization"]
rows = (raw.astype(np.float32) - zero) * scale


def intersection_over_union(a, b):
    left = max(a[0], b[0])
    top = max(a[1], b[1])
    right = min(a[2], b[2])
    bottom = min(a[3], b[3])
    intersection = max(0, right - left) * max(0, bottom - top)
    area_a = max(0, a[2] - a[0]) * max(0, a[3] - a[1])
    area_b = max(0, b[2] - b[0]) * max(0, b[3] - b[1])
    return intersection / (area_a + area_b - intersection) if area_a + area_b > intersection else 0


chosen = []
for row in sorted(rows, key=lambda row: row[1], reverse=True):
    if row[1] < 0.5:
        break
    if all(intersection_over_union(row[2:], other[2:]) < 0.3 for other in chosen):
        chosen.append(row)

for row in chosen:
    print("face score", round(float(row[1]), 3), "box", np.round(row[2:], 3).tolist())
