# Blocking DMA engine — Maix Dock M1W

The `maix_dock_dma_engine` SRAM probe exercises the shared DMAC transfer
configuration and the public typed memory-copy API. It checks exact bytes for
8-, 16-, 32-, and 64-bit copies, including invalid lengths, addresses, and
overlap. It also uploads and downloads a 96×32×8 KPU tensor through uncached
staging and compares the entire result with the CPU transfer path.

Observed on the connected board:

```text
DMA COPY u64 65536 bytes exact us=84
PASS DMA ENGINE widths=8,16,32,64 bounds
PASS DMA KPU 96x32x8 exact cpu_us=972 dma_us=842
DMA KPU DONE
SRAM upload verified; no flash commands sent.
```

The 131 µs difference covers one upload and one download. DMA does not remove
the CPU's CHW packing and unpacking work. The full graph's DMA path subsequently
matched both reference heads and both decoded face boxes on the board. The
double-buffered camera/KPU run and FPS are recorded in
[yolo-live-validation.md](yolo-live-validation.md).
