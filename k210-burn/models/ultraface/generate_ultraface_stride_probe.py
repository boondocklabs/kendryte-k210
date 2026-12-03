"""Export one pretrained UltraFace stride-two layer for KPU validation.

Requires ai-edge-litert, pillow, numpy, and tflite. The sample is the existing
Apache-licensed couple.bmp fixture. Generated tensors use unsigned CHW bytes.
"""

from pathlib import Path
import struct

import numpy as np
import tflite
from ai_edge_litert.interpreter import Interpreter
from PIL import Image


ROOT = Path(__file__).parent
model_path = ROOT / "ultraface-ultraslim-128-int8.tflite"
data = model_path.read_bytes()
model = tflite.Model.GetRootAsModel(data, 0)
graph = model.Subgraphs(0)
op = graph.Operators(6)
source_id = int(graph.Operators(5).Inputs(0))
output_id = int(op.Outputs(0))
weight_id = int(op.Inputs(1))
bias_id = int(op.Inputs(2))

interpreter = Interpreter(model_path=str(model_path), experimental_preserve_all_tensors=True)
interpreter.allocate_tensors()
image = Image.open(ROOT / "fixtures/couple.bmp").convert("RGB").resize((128, 128))
pixels = np.asarray(image, dtype=np.int16)
interpreter.set_tensor(0, (pixels - 128).astype(np.int8)[None])
interpreter.invoke()


def unsigned_chw(index):
    value = interpreter.get_tensor(index)[0]
    return (value.transpose(2, 0, 1).astype(np.int16) + 128).astype(np.uint8).tobytes()


def constant(index, dtype):
    tensor = graph.Tensors(index)
    return np.frombuffer(model.Buffers(tensor.Buffer()).DataAsNumpy(), dtype=dtype).copy()


source = graph.Tensors(source_id)
output = graph.Tensors(output_id)
weight = graph.Tensors(weight_id)
bias = constant(bias_id, "<i4")
input_scale = source.Quantization().Scale(0)
output_scale = output.Quantization().Scale(0)
weights = constant(weight_id, np.int8).reshape(3, 3, 32)
packed_weights = (weights.transpose(2, 0, 1).astype(np.int16) + 128).astype(np.uint8)

bn = bytearray()
for channel in range(32):
    scale = input_scale * weight.Quantization().Scale(channel) / output_scale
    add = round(int(bias[channel]) * scale * (1 << 16))
    shift = 15
    while shift and round(scale * (1 << (16 + shift))) >= 1 << 23:
        shift -= 1
    multiplier = round(scale * (1 << (16 + shift)))
    assert -(1 << 31) <= add < (1 << 31)
    assert 0 <= multiplier < (1 << 23)
    bn.extend(struct.pack("<iiBxxx", multiplier, add, shift))

for name, payload in {
    "input": unsigned_chw(source_id),
    "output": unsigned_chw(output_id),
    "weights": packed_weights.tobytes(),
    "batchnorm": bn,
}.items():
    (ROOT / f"fixtures/ultraface_op6_{name}.bin").write_bytes(payload)

for index in (133, 136, 142, 148, 151, 153):
    value = interpreter.get_tensor(index)
    (ROOT / f"fixtures/ultraface_head_{index}.bin").write_bytes(
        (value.astype(np.int16) + 128).astype(np.uint8).tobytes()
    )

print("UltraFace op6", "input", len(unsigned_chw(source_id)), "output", len(unsigned_chw(output_id)))
