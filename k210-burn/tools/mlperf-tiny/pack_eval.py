"""Pack the official 1000-input MLPerf Tiny KWS evaluation set.

Source: eembc/benchmark-runner-ml at
cf7c2f2634608a7c0ea7458ab7cb3379f2863424, datasets/kws01.
Requires Python's ai-edge-litert and numpy packages.
"""
from pathlib import Path
import csv
import hashlib
import sys

import numpy as np
from ai_edge_litert.interpreter import Interpreter

root = Path(sys.argv[1])
out = Path(__file__).resolve().parents[2] / "models/mlperf-tiny"
labels_csv = (root / "y_labels.csv").read_bytes()
assert hashlib.sha256(labels_csv).hexdigest() == "6cb3709762d53fe64eb00eaf4a75796248bb3c1386f1d1f93ccdb07b071e9698"
rows = list(csv.reader(labels_csv.decode().splitlines()))
assert len(rows) == 1000

model = Interpreter(model_path=str(out / "kws_ref_model.tflite"))
model.allocate_tensors()
input_id = model.get_input_details()[0]["index"]
output_id = model.get_output_details()[0]["index"]
data = bytearray()
labels = bytearray()
predictions = bytearray()
for name, count, label in rows:
    assert count == "12"
    sample = (root / name).read_bytes()
    assert len(sample) == 490
    data.extend(sample)
    labels.append(int(label))
    model.set_tensor(input_id, np.frombuffer(sample, dtype=np.int8).reshape(1, 49, 10, 1))
    model.invoke()
    predictions.append(int(model.get_tensor(output_id).argmax()))
assert sum(a == b for a, b in zip(predictions, labels)) == 902
(out / "kws-eval.bin").write_bytes(data)
(out / "kws-eval-labels.bin").write_bytes(labels)
(out / "kws-eval-litert-predictions.bin").write_bytes(predictions)
print("packed", len(rows), "samples; LiteRT correct", sum(a == b for a, b in zip(predictions, labels)))
