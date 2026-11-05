# Embassy face detection — Maix Dock M1W

Tested 2026-10-29 with GC0328 camera and standard ST7789 LCD. Firmware was loaded
into SRAM through the existing USB connection; flash and SD were not written.
Hart 1 remains parked. Program: `embassy-kendryte/examples/async_face.rs`.

## Final configuration and observations

- Full 320×240 detection, native planar RGB888 input, paired with RGB565 display.
- Double-buffered async DVP capture, IRQ-driven KPU SRAM layers, native KPU output
  FIFO DMA for CPU-bound tensors, async LCD initialization and pixel DMA.
- 390 MHz CPU/KPU preset. LCD pixel streams request a 15 MHz maximum (13.93 MHz
  actual); commands and register arguments remain capped at 10 MHz (9.75 MHz
  actual). Clock changes occur with SSI disabled between complete transfers.
- Yellow boxes, FACE confidence labels and the black status bar are composed in
  the completed frame before a single LCD image transfer.
- A separate 2 ms timer/LED task progresses while device futures wait.

The [wall-clock baseline](embassy-face-wall-baseline.log) measured **19.24 FPS**
on the host, with board CLINT windows reporting 19.3 FPS. Its LCD stage took
17.7 ms. The [faster pixel-clock run](embassy-face-fast-lcd.log) measured
**28.17 FPS** on the host over 240 frames / 8.518 seconds; board CLINT windows
reported 28.0 FPS. LCD transfer fell to 12.2 ms; inference remained about 18.9 ms.
Detection resolution, model, CPU/KPU clocks and buffer allocation are unchanged.
The throughput improvement is about 46%. These are complete processed-frame
rates including capture, inference, drawing, display, scheduling and serial logs.

The fast run reached 270 frames with 5,986 KPU IRQs, 2,457 DMA services, 4,875
timer beats and 11,130 idle entries. Startup correctness checks and UART echo
passed. The user confirmed the faster LCD preview and face tracking are
**smooth and clean**.

FPS and stage timings now use Embassy Instant (CLINT wall time); the runner also
independently timestamps serial frame counters. Earlier cycle-counter records
remain available: the [10 MHz display diagnostic](embassy-face-display-diagnostic.log)
was confirmed visible by the user; the [earlier 15 MHz run](embassy-face-fifo-diagnostic.log)
reported about 28 FPS but lacked visual confirmation. The new split clock keeps
initialization and short commands conservative while speeding large pixel bursts.
Startup blue/green fills distinguish LCD initialization from camera/inference
setup. Model upload takes about a minute at the runner's conservative serial
rate; the panel can be blank during that upload.

## Correctness and cancellation checks

The baseline and faster pixel-clock runs verified:

- A synthetic full-model async result equals an independent Blocking KPU result.
- RGB upload/readback: 3,840 exact bytes; multi-load convolution: 65,536 weights,
  three hardware loads and 76,800 exact output values.
- Cancellation of a pending camera capture, then collection through the next call.
- Cancellation during an SRAM inference layer, finish_pending collection, and a
  complete successful rerun. No runtime output is exposed from the partial run.
- Resident immutable parameters equal the relocated parameter path for all
  9,000 output floats on the same captured frame. Sampled RGB input and complete
  RGB565 frame hashes remain stable while the alternate pair captures.
- Continuing live updates and UART echo through the existing loader connection.

Native FIFO output uses request 22 and 64-bit DMAC channel 1 transfers into retained
16 KiB uncached staging, then a CPU copy. It follows the CPU-output path in
[Kendryte's SDK](https://github.com/kendryte/kendryte-standalone-sdk/blob/develop/lib/drivers/kpu.c).
The total DMA workspace is 18 KiB when async is enabled; Blocking-only remains
4 KiB. SPI's input bound remains 512 bytes despite the larger RX area.

## Investigation records

The initial SRAM-read output path produced differing resident/relocated CPU
results, despite stable captured input. Records: [initial](embassy-face-sram-test.log),
[output comparison](embassy-face-output-diagnostic.log),
[10 us guard](embassy-face-drain-diagnostic.log), and
[IRQ ordering](embassy-face-irq-order-diagnostic.log). Neither a short time guard
nor interrupt-clear ordering alone resolved the comparison. The time guard was
removed. Heavy per-layer reads made outputs agree but slowed inference to about
4 FPS and failed the runner's continuing-update requirement
([record](embassy-face-layer-diagnostic.log)); that instrumentation was removed.

The final implementation uses output FIFO DMA for CPU-bound layers, and the
untraced comparisons pass. This establishes the validated transfer/completion path;
it does not conclusively identify the silicon-level cause of the earlier
SRAM-read discrepancy. KPU calculation interrupts remain appropriate for chaining
SRAM layers; CPU model outputs use their own DMA completion boundary.

## Limits

Sensor configuration, CPU copies/operators, decoding and overlay drawing remain
synchronous. Long capture/inference/display waits are async and runtime-bounded.
FIFO CPU output is limited to 16 KiB per tensor. Cancelling or failing that FIFO
transfer leaves KPU Faulted until device restart, since partial FIFO consumption
cannot safely be resumed. SRAM-layer cancellation still supports finish_pending.
All hardware parameters, camera pairs and LCD/DMA staging remain permanently
reserved even on cancellation/drop; caller CPU memory is never a DMA target.

The complete buffer set fits the existing 1.5 MiB uncached linker region with
about 16 KiB remaining. Additional buffers need an explicit memory-layout review.
