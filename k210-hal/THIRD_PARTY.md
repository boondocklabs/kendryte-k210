# Third-party material

The root MIT OR Apache-2.0 choice applies to original project software. The
following independently licensed material keeps its upstream terms. Dependency
licenses are also distributed by their respective Cargo packages; Cargo.lock
records the exact dependency versions used by this release.

| Material | Attribution and source | License |
| --- | --- | --- |
| `src/camera_gc0328.rs` register initialization table | Copyright 2018 Canaan Inc.; adapted from [Sipeed MaixPy-v1 GC0328 driver](https://github.com/sipeed/MaixPy-v1/blob/d4d6eb63203540106b17eb14f85ead7b06edc225/components/micropython/port/src/omv/gc0328.c) | Apache-2.0; header retained, full text in `LICENSE-APACHE` |
| `models/mnist.kmodel`, `models/face.kmodel` | Copyright 2019 Sipeed; MaixPy-v1_scripts revision `bf622c9cd1f83c85f3832dfaa7348094422b3419` | MIT; full upstream notice in `models/LICENSE-sipeed` |
| `tests/data/mnist-images.bin`, `tests/data/mnist-labels.bin` | MNIST by Yann LeCun, Corinna Cortes and Christopher J. C. Burges; dataset copyright Yann LeCun and Corinna Cortes | CC BY-SA 3.0 Unported; `tests/data/LICENSE-CC-BY-SA-3.0` and `tests/data/README.md` |

The camera table was converted to Rust `(register, value)` pairs with the
selected RGB/Y gamma branches; it retains the upstream Apache notice. Model
files are unchanged extractions/downloads. The MNIST fixtures select eight test
records without rescaling or relabeling. See [model provenance](models/README.md)
and [fixture provenance](tests/data/README.md) for sources, formats and hashes.

`assets.json` records each bundled binary's size and SHA-256. The release
checker verifies those values and the presence of each asset's license notice.
No proprietary SDK binary, board flash dump, captured camera frame or microphone
recording is bundled. Hardware logs contain test results and timing observations.

If distributing the MNIST example as a firmware image, ship the software license
files, this notice, the model license, and the MNIST fixture attribution/license
alongside it. Building the library alone does not embed the example models or
MNIST fixture bytes in the library: their library references are test-only.
