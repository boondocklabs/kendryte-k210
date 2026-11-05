# MNIST hardware validation fixtures

These are the first eight MNIST test images and labels, credited to Yann LeCun,
Corinna Cortes and Christopher J. C. Burges. Source IDX archives:

- [Test images](https://storage.googleapis.com/cvdf-datasets/mnist/t10k-images-idx3-ubyte.gz)
- [Test labels](https://storage.googleapis.com/cvdf-datasets/mnist/t10k-labels-idx1-ubyte.gz)

The gzip archives were decompressed, their 16-byte image and 8-byte label IDX
headers removed, then the first eight records copied without rescaling.
`mnist-images.bin` contains eight consecutive 28×28 unsigned grayscale images
(6,272 bytes). `mnist-labels.bin` contains eight bytes: 7, 2, 1, 0, 4, 1, 4, 9.
The SRAM demo runs these through the bundled model before camera inference.

SHA-256:

- Images: `66c532a3e0b7eda723be653dd98d511b10a78d7d3e5b29271469af530d53b641`
- Labels: `44d7d19f518a43a5fc79e772b8d9f90fa94834f3f767a38e1dd4d07e917ad6de`

These eight fixtures check execution against known labels; they do not measure
accuracy across the MNIST test set or live camera conditions.

## License and attribution

MNIST is credited to Yann LeCun, Corinna Cortes and Christopher J. C. Burges.
The dataset copyright is held by Yann LeCun and Corinna Cortes; the dataset is
distributed under **Creative Commons Attribution-ShareAlike 3.0 Unported**,
as recorded in the [TensorFlow MNIST documentation](https://www.tensorflow.org/api_docs/python/tf/keras/datasets/mnist/load_data).
The full license is [LICENSE-CC-BY-SA-3.0](LICENSE-CC-BY-SA-3.0), reproduced
from the [SPDX license text](https://github.com/spdx/license-list-data/blob/main/text/CC-BY-SA-3.0.txt).

These files select the first eight original test records and remove only the
archive headers, as described above; pixel values and labels are unchanged.
This data notice applies to the two `.bin` fixtures, separately from the HAL's
software licenses. Redistributing a firmware image containing these fixtures
must retain their attribution and license information.
