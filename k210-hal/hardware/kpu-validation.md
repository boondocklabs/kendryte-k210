# Maix Dock KPU validation

Tested on the attached Sipeed Maix Dock with Rust firmware loaded into SRAM.
SPI flash/MaixPy was preserved. CPU clock: 390 MHz. The example explicitly
selects PLL1 oscillator bypass before freezing clocks; KPU/AI SRAM clock is
26 MHz. The HAL itself preserves PLL1 and the AI divider.

The driver owns the KPU and 2 MiB uncached AI SRAM at `0x40600000`.
A permanently reserved, 256-byte-aligned parameter workspace (originally
39,168 bytes, now 73,984 bytes for multi-load weights) is
placed in the existing `.dma` linker region. Safe operations copy weights,
batchnorm and activation data into this workspace, relocate the three layer
addresses, submit twelve 64-bit commands, poll calculation completion with
external KPU interrupts masked, and read padded AI SRAM back as planar CHW.
No DMAC channel or trained model is needed for this SRAM-output driver.

## Numerical hardware coverage

The example compares results with explicit expected values, reporting the
first mismatch and stopping. `kpu-sram-test.log` records all checks and UART
echo succeeding:

- Upload/readback at widths 8, 16, 17, 32, 33 and 65, four rows, five channels,
  with nonconstant byte patterns across every logical pixel.
- 8×8 pointwise identity and separate output channels multiplied by two/three.
- Two-input/two-output pointwise channel isolation at widths 8, 17, 33 and 72.
  This exercises four-channel, two-channel and multi-block row layouts.
- Spatial 3×3 center-tap identity, then an all-ones 3×3 kernel checked against
  scalar neighborhood sums including zero-padded edges.
- Two-channel depthwise 3×3: one neighborhood sum and one doubled center tap.
- Negative batchnorm multiplier/bias behavior with ReLU, signed convolution
  correction terms, and positive output saturation at 255.
- 2×2 max/average and 4×4 max/average pooling. Average test inputs yield half
  values and verify the observed round-up results for these cases.
- A deliberately one-microsecond deadline forces timeout on a 32×32 spatial
  layer. Subsequent upload/readback return `Faulted`, preserving workspace
  ownership and preventing CPU access while a calculation could still run.

A 65-wide convolution failed to complete during expanded testing, although
upload/readback at width 65 succeeded. Width 72 convolution passed. The safe
layer API conservatively requires input/output widths above 64 to be divisible
by eight. This is a driver restriction based on observed hardware behavior,
not proof of the exact underlying hardware cause. Smaller odd widths 17 and
33 were checked numerically. Host tests lock down the rejection and packed
register fields, signed parameters, activation ordering and SRAM bounds.

## Scope

This is an 8-bit layer driver. It now supports up to 64 KiB weights per layer in loads of at most 30 KiB,
up to 1,024 channels within the workspace and AI SRAM limits, same-padding
convolution and non-overlapping pooling. Input and output SRAM regions must
not overlap. Output spatial area is limited to 65,536 pixels per channel.
Tensor storage allocation and layer construction validate these bounds before
hardware access. The full allowed shape/parameter range is not exhaustively
hardware tested, and no inference accuracy or maximum throughput is claimed.

A timeout permanently poisons the driver. It does not claim cancellation or
return the parameter workspace. Reboot to recover. Expert raw descriptors
have a documented unsafe contract, including parameter lifetimes after a
stalled fetch. Model parsing and CPU operators are provided by the separate
[`kmodel` runtime](kmodel-validation.md). 16-bit weights, interrupt scheduling, output FIFO/DMA and full-add mode are outside
this implementation.

References used for register behavior and parameter layout:

- [Kendryte KPU definitions](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/include/kpu.h)
- [Kendryte KPU driver](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/kpu.c)
- [nncase K210 register/parameter generation](https://github.com/kendryte/nncase/blob/v0.1.0-rc5/src/NnCase.Converter.K210/Converters/Layers/K210Conv2d.cs)
- [nncase K210 tensor upload/download layout](https://github.com/kendryte/nncase/blob/v0.1.0-rc5/src/NnCase.Converter.K210/Converters/Layers/K210Helper.cs)
