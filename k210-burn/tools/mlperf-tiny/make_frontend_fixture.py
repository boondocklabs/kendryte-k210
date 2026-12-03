"""Rebuild the MFCC fixture for the live KWS example from a 16 kHz WAV.

This mirrors the MFCC branch of MLCommons Tiny's get_dataset.py at
4addd0fa08d216e20637637874e084895f289da4. Requires NumPy.
"""

from pathlib import Path
import wave

import numpy as np


ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "models/micro-speech/yes_1000ms.wav"
OUTPUT = ROOT / "models/mlperf-tiny/fixtures/yes_mfcc_reference.bin"

with wave.open(str(SOURCE)) as wav:
    assert wav.getnchannels() == 1 and wav.getframerate() == 16000
    audio = np.frombuffer(wav.readframes(16000), dtype="<i2").astype(np.float64)
assert len(audio) == 16000
audio /= max(float(audio.max()), 1.0)

mel = lambda hz: 1127.0 * np.log1p(hz / 700.0)
frequencies = np.arange(257) * 16000 / 512
positions = (mel(frequencies) - mel(20.0)) * 41 / (mel(4000.0) - mel(20.0))
weights = np.maximum(0.0, 1.0 - np.abs(positions[:, None] - (np.arange(40) + 1)))
weights[0] = 0.0
window = np.hanning(481)[:-1]  # periodic 480-point Hann
frames = np.stack([audio[i * 320 : i * 320 + 480] * window for i in range(49)])
magnitude = np.abs(np.fft.rfft(frames, n=512, axis=1))
log_mel = np.log(magnitude @ weights + 1e-6)
dct = np.sqrt(2.0 / 40) * np.cos(
    np.pi * (np.arange(40)[:, None] + 0.5) * np.arange(10)[None, :] / 40
)
mfcc = log_mel @ dct
# The model's quantization parameters; make_bin_files.py casts by truncation.
quantized = np.clip(np.trunc(mfcc / 0.5847029089927673 + 83), -128, 127).astype(np.int8)
OUTPUT.write_bytes(quantized.tobytes())
print(f"wrote {OUTPUT} ({quantized.size} coefficients)")
