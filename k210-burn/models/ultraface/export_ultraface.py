"""Export UltraFace convolutions and priors for the K210 ahead-of-time runner.

Requires numpy and tflite. The source remains the original trained TFLite model.
"""

from hashlib import sha256
from pathlib import Path
import struct

import numpy as np
import tflite

ROOT = Path(__file__).parent
source = (ROOT / "ultraface-ultraslim-128-int8.tflite").read_bytes()
assert sha256(source).hexdigest() == "3b0c65420e73d86edbfe426e59b6d321a5318ecc2cadb7731df04d9c1d8dff0a"
model = tflite.Model.GetRootAsModel(source, 0)
graph = model.Subgraphs(0)
names = {value: name for name, value in vars(tflite.BuiltinOperator).items() if isinstance(value, int)}
parameters = bytearray()


def tensor(index):
    return graph.Tensors(index)


def shape(index):
    return tuple(int(x) for x in tensor(index).ShapeAsNumpy())


def constant(index, dtype):
    return np.frombuffer(model.Buffers(tensor(index).Buffer()).DataAsNumpy(), dtype=dtype).copy().reshape(shape(index))


def quant(index):
    q = tensor(index).Quantization()
    assert q and q.ScaleLength() == q.ZeroPointLength() == 1, index
    return float(q.Scale(0)), int(q.ZeroPoint(0))


def append(payload):
    while len(parameters) % 4:
        parameters.append(0)
    position = len(parameters)
    parameters.extend(payload)
    return position


def opts(op, kind):
    result = kind()
    table = op.BuiltinOptions()
    result.Init(table.Bytes, table.Pos)
    return result


# Every convolution output gets a stable activation slot. Skipped PAD and
# RESHAPE nodes are aliases: KPU same-padding implements each symmetric pad.
descs = {0: (0, 128, 128, 3, *quant(0))}
offset = 128 * 128 * 3
pad_sources = {}
for op_index in range(61):
    op = graph.Operators(op_index)
    name = names[model.OperatorCodes(op.OpcodeIndex()).BuiltinCode()]
    if name == "PAD":
        assert constant(op.Inputs(1), "<i4").tolist() == [[0, 0], [1, 1], [1, 1], [0, 0]]
        pad_sources[op.Outputs(0)] = op.Inputs(0)
    if name in ("CONV_2D", "DEPTHWISE_CONV_2D"):
        out = op.Outputs(0)
        dims = shape(out)
        assert dims[0] == 1
        offset = (offset + 63) & ~63
        descs[out] = (offset, dims[1], dims[2], dims[3], *quant(out))
        offset += dims[1] * dims[2] * dims[3]

records = []
for op_index in range(61):
    op = graph.Operators(op_index)
    name = names[model.OperatorCodes(op.OpcodeIndex()).BuiltinCode()]
    if name not in ("CONV_2D", "DEPTHWISE_CONV_2D"):
        assert name in ("PAD", "RESHAPE", "CONCATENATION", "SOFTMAX", "QUANTIZE"), (op_index, name)
        continue
    depthwise = name == "DEPTHWISE_CONV_2D"
    config = opts(op, tflite.DepthwiseConv2DOptions if depthwise else tflite.Conv2DOptions)
    source_id = int(op.Inputs(0))
    original_input = source_id
    source_id = int(pad_sources.get(source_id, source_id))
    output_id = int(op.Outputs(0))
    weight_id, bias_id = int(op.Inputs(1)), int(op.Inputs(2))
    weights = constant(weight_id, np.int8)
    bias = constant(bias_id, "<i4").reshape(-1)
    kernel = int(weights.shape[1])
    assert kernel in (1, 3) and weights.shape[2] == kernel
    assert config.StrideH() == config.StrideW() in (1, 2)
    assert config.FusedActivationFunction() in (0, 1)
    assert source_id in descs and output_id in descs
    assert source_id != original_input or kernel == 1 or config.Padding() == 0
    if depthwise:
        assert weights.shape[0] == 1
        packed = weights[0].transpose(2, 0, 1)
    elif kernel == 3:
        packed = weights.transpose(0, 3, 1, 2)
    else:
        packed = weights
    # KPU requires at least a 4x4 source. The runner expands the three 2x2
    # tail inputs with quantized zero, executes KPU convolution, then crops.
    use_cpu = False
    weight_offset = append((packed.astype(np.int16) + 128).astype(np.uint8).tobytes())
    scales = np.array([tensor(weight_id).Quantization().Scale(c) for c in range(len(bias))], dtype="<f4")
    bias_offset = append(bias.astype("<i4").tobytes()) if use_cpu else 0
    scale_offset = append(scales.tobytes()) if use_cpu else 0
    batchnorm_offset = 0
    if not use_cpu:
        bn = bytearray()
        in_scale = quant(source_id)[0]
        out_scale = quant(output_id)[0]
        for channel, value in enumerate(bias):
            multiplier = in_scale * float(scales[channel]) / out_scale
            add = round(int(value) * multiplier * (1 << 16))
            shift = 15
            while shift and round(multiplier * (1 << (16 + shift))) >= 1 << 23:
                shift -= 1
            scaled = round(multiplier * (1 << (16 + shift)))
            assert 0 <= scaled < 1 << 23 and -(1 << 31) <= add < 1 << 31
            bn.extend(struct.pack("<iiBxxx", scaled, add, shift))
        batchnorm_offset = append(bn)
    records.append((op_index, source_id, output_id, int(depthwise), kernel, config.StrideH(),
                    config.FusedActivationFunction(), int(use_cpu), weight_offset, len(packed.tobytes()),
                    batchnorm_offset, bias_offset, scale_offset))

# Decode the six raw prediction tensors on CPU with the model's own priors.
for index in (13, 14):
    append(constant(index, np.int8).tobytes())
prior_center_offset = len(parameters) - 688
prior_size_offset = len(parameters) - 344

(ROOT / "ultraface-params.bin").write_bytes(parameters)
rust = ROOT.parent.parent / "src/models/ultraface/ultraface_generated.rs"
lines = ["// Generated by models/export_ultraface.py.",
         f"pub const ARENA_BYTES: usize = {((offset + 63) & ~63)};",
         f"pub const PRIOR_CENTER_OFFSET: usize = {prior_center_offset};",
         f"pub const PRIOR_SIZE_OFFSET: usize = {prior_size_offset};",
         "pub const TENSORS: [Option<TensorDesc>; 171] = ["]
for index in range(171):
    if index not in descs:
        lines.append("    None,")
    else:
        at, height, width, channels, scale, zero = descs[index]
        lines.append(f"    Some(TensorDesc {{ offset: {at}, height: {height}, width: {width}, channels: {channels}, scale: {scale:.17g}, zero: {zero} }}),")
lines += ["];", f"pub const OPERATIONS: [Op; {len(records)}] = ["]
for record in records:
    lines.append("    Op { " + ", ".join(f"{key}: {value}" for key, value in zip(
        ("index", "input", "output", "depthwise", "kernel", "stride", "activation", "cpu", "weight", "weight_len", "batchnorm", "bias", "scales"), record)) + " },")
lines.append("];")
rust.write_text("\n".join(lines) + "\n")
print("convolutions", len(records), "arena", offset, "parameters", len(parameters))
