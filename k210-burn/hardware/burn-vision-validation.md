# Burn live vision validation

Validated on the attached Maix Dock by loading `maix_dock_burn_vision` into
SRAM with `kprog sram`; SPI flash was not written. Burn was pinned to Git
commit `f2d5ed457656637e5000e3429b7d2ac2b5b002d6`.

The GC0328 camera supplied a live 320×240 RGB565 frame. The example sampled
the central 128×128 crop into a 16×16 Burn tensor. Four fixed 3×3 filters ran
through `k210_burn::Router` on the 390 MHz KPU; Burn Flex calculated the two
edge scores. Each frame was annotated and submitted to the ST7789 LCD through
DMA. The SRAM loader observed frames 1, 2, 3, 16, 32, 48, and 64. Every logged
route was `Kpu`; frame processing took 56–69 ms in these observations.

The UART reported `PASS Burn live camera KPU vision and LCD` after frame 3 and
reached `VISION frame=64`. The LCD transfer returned success on each observed
frame. The screen's appearance was not independently photographed or measured.
The filters are hand-designed orientation features, not trained object weights.
