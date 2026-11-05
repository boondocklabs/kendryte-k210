# Maix Dock E8 animation validation

Tested 2026-11-04 and 2026-11-05 on the attached Sipeed Maix Dock M1W, standard 320×240
ST7789 LCD, 26 MHz crystal, boot CPU 390 MHz and LCD WR 9.75 MHz.
Firmware is loaded into SRAM; SPI flash is preserved.

## Current Coxeter-plane view

The animation generates the 240 shortest vectors of E8 in doubled integer
coordinates: 112 permutations of `(±2, ±2, 0, 0, 0, 0, 0, 0)` and 128
`(±1)^8` vectors with an even number of negative entries. Edges join pairs
with doubled-coordinate dot product 4: 6,720 edges and 56 neighbours per root.

The current projection uses a Coxeter plane, producing eight concentric rings
of thirty roots with 12-degree spacing. It constructs an order-30 Coxeter element
from eight simple reflections and extracts its frequency-one eigenplane with a
30-sample Fourier sum over an orbit of a coordinate vector. Gram–Schmidt
normalization gives an orthonormal basis. This happens once at initialization;
projected coordinates and ring membership are then retained.

References:

- [John Stembridge: Coxeter planes](https://websites.umich.edu/~jrs/coxplane.html)
  describes the Coxeter element and its primitive-eigenvalue plane.
- [David Vogan: the E8 picture](https://math.mit.edu/~dav/e8plane.html) explains
  the eight thirty-root circles and the coincident projected edges.

In-plane rotation and breathing retain the circular arrangement. The current
style uses eight fixed, separated ring colors so each connection retains its
color as it crosses other orbits. Edges are one-pixel Bresenham lines at 40%
of the ring palette intensity in the classic chapter, drawn without halos,
blending or bright additive intersections. Root markers are single pixels, with no surrounding glow. The
background is true black. Circle guides are drawn behind the web at 1/12 of
the ring palette intensity. Twelve sparks at half brightness travel along real
edges (previously 36 at full brightness). A 36-second sequence uses twelve-second
chapters: classic web, a traveling eight-orbit brightness wave, and a selected
root's actual 56-edge star. The star is drawn over a dimmer complete web, with
outward pulses and small open selection brackets; the selected root changes
every two seconds. All 6,720 connections remain in the background. Emphasis
fades at chapter boundaries, while labels, timeline and eight orbit indicators
stay within the DMA update region. Ring hues and geometry remain fixed.

## Rendering and memory

A 153,600-byte cached RGB565 canvas uses direct halfword stores instead of
packed-word read/modify/write operations. In-bounds Bresenham lines use
incremental linear indices and a single bounds check; clipped callers retain
a general path. A separate 153,600-byte uncached `.dma` buffer stages transfers.

The first DMA presents the complete screen. Subsequent frames copy and transfer
only the even-aligned 200×200 region at (60,24). The outer ring is at most 94
pixels in radius; all vertices and edges are one pixel wide. Open focus
brackets extend four pixels further, keeping the whole animation inside that
region. The first pixel occupies the high half of each packed word. Cached and
uncached buffers are disjoint and exclusively owned by hart 0; hart 1 is parked.
No heap, camera, microphone or network setup is needed.

## Verification

Five host tests cover root uniqueness/norm, edge distance/degree, finite bounded
projection, RGB565 packing/clipping, line rasterization against an independent
reference in all octants, and partial updates against complete frames. The
Coxeter-specific test verifies order 30 on every coordinate vector, root-system
closure, plane orthonormality, eight radii with exactly thirty roots each, and
12-degree angular spacing at multiple animation times. Host previews were
inspected for circular layout. Host/RISC-V Clippy, formatting and release
builds pass; the toolchain emits its existing unstable F/D feature warnings.

The `--e8` SRAM runner checks initialization, root/edge counts, UART echo,
continued updates, measured FPS and the 33.3 ms frame-work budget. Initial
full-screen setup is excluded from animation metrics. Compact UART reports
fit the idle interval; host arrival timestamps independently measure FPS.

The Coxeter view passed a 60-second run through frame 1,800. All sixty CLINT
windows reported 30.000 FPS, peak frame work was 28,189 microseconds, and no
work-budget overruns occurred. Host timing measured 1,770 frames over 59.004
seconds (30.00 FPS). Five host tests and package/release checks passed.

The stronger-connection styling passed another 60-second run through frame
1,800. CLINT reported 29.999–30.000 FPS, peak frame work was 27,444
microseconds, and no work-budget overruns occurred. Host timing measured
1,770 frames over 59.020 seconds (29.99 FPS). The same five tests, host/RISC-V
Clippy and package checks passed. See the [connection-style transcript](e8-connections-sram-test.log).

The final sharp, halo-free style passed a 60-second run through frame 1,800.
All sixty CLINT windows measured 30.000 FPS, peak frame work was 27,733
microseconds, and no work-budget overruns occurred. Host timing independently
measured 1,770 frames over 59.035 seconds (29.98 FPS). Five host tests,
host/RISC-V Clippy, formatting, release build and package checks passed.
See [sharp-style UART transcript](e8-sharp-sram-test.log).

On 2026-11-05, the three-chapter animation passed an 80-second run through
frame 2,400, covering two complete 36-second cycles. CLINT reported
29.999–30.000 FPS, peak frame work was 28,195 microseconds, and no work-budget
overruns occurred. Host timing measured 2,370 frames over 79.047 seconds
(29.98 FPS). All five host tests, host/RISC-V Clippy, formatting, the RISC-V
release build and package checks passed. Host previews were inspected at
seconds 3 (classic), 18 (orbit wave) and 29 (56-neighbour spotlight).
See [chapter-animation UART transcript](e8-chapters-sram-test.log).

See [Coxeter-view UART transcript](e8-coxeter-sram-test.log),
[firmware](../examples/maix_dock_e8.rs) and [renderer/tests](../examples/support/e8.rs).
The visualization is left running; reset/power-cycle restores installed firmware.
Physical screen appearance has not been independently visually confirmed.

## Earlier versions

- [Original baseline profile](e8-baseline-profile.log): 54.3–55.0 ms rendering
  plus 15.8 ms transfer, approximately 14 FPS, using a general 8D viewing plane.
- [Performance optimization](e8-sram-test.log): two minutes, 3,600 frames,
  CLINT 29.999–30.000 FPS, peak work 25,497 microseconds and zero work-budget
  overruns. Host measured 29.99 FPS. Cached drawing and partial transfers
  preserved the original PPM byte for byte before the visual redesign.
- [Perspective/depth-slice redesign](e8-style-sram-test.log): one minute,
  1,800 frames, peak work 26,138 microseconds, zero overruns and 30 FPS.
  The subsequent Coxeter-plane view replaces that general viewing angle to
  preserve the familiar concentric circles throughout the animation.
