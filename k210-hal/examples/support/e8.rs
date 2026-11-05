//! Finite nearest-neighbour shell of the E8 lattice, in doubled coordinates.
//! 112 permutations of (+/-2,+/-2,0^6), and 128 even-parity (+/-1)^8.
use embedded_graphics::{
    mono_font::{ascii::FONT_6X10, MonoTextStyle},
    pixelcolor::{IntoStorage, Rgb565},
    prelude::*,
    text::Text,
};

pub const ROOTS: usize = 240;
pub const EDGES: usize = 6720;
pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 240;
// The outer Coxeter ring is at most 94 pixels in radius. Sharp focus brackets
// extend four pixels further; everything fits in this 200-pixel rectangle.
#[cfg(any(target_arch = "riscv64", test))]
pub const VIEW_X: usize = 60;
#[cfg(any(target_arch = "riscv64", test))]
pub const VIEW_Y: usize = 24;
#[cfg(any(target_arch = "riscv64", test))]
pub const VIEW_SIZE: usize = 200;
#[cfg(any(target_arch = "riscv64", test))]
pub const VIEW_WORDS: usize = VIEW_SIZE * VIEW_SIZE / 2;

pub struct Lattice {
    #[cfg(test)]
    pub roots: [[i8; 8]; ROOTS],
    pub edges: [(u8, u8); EDGES],
    projected: [[f32; 2]; ROOTS],
    pub rings: [u8; ROOTS],
    pub radii: [f32; 8],
}
impl Lattice {
    pub fn new() -> Self {
        let mut roots = [[0i8; 8]; ROOTS];
        let mut n = 0;
        for i in 0..8 {
            for j in i + 1..8 {
                for a in [-2, 2] {
                    for b in [-2, 2] {
                        roots[n][i] = a;
                        roots[n][j] = b;
                        n += 1;
                    }
                }
            }
        }
        for signs in 0u16..256 {
            if signs.count_ones() % 2 == 0 {
                for (i, coordinate) in roots[n].iter_mut().enumerate() {
                    *coordinate = if signs & (1 << i) == 0 { 1 } else { -1 };
                }
                n += 1;
            }
        }
        assert_eq!(n, ROOTS);
        let mut edges = [(0, 0); EDGES];
        n = 0;
        for i in 0..ROOTS {
            for j in i + 1..ROOTS {
                let dot: i32 = (0..8)
                    .map(|k| i32::from(roots[i][k]) * i32::from(roots[j][k]))
                    .sum();
                if dot == 4 {
                    edges[n] = (i as u8, j as u8);
                    n += 1;
                }
            }
        }
        assert_eq!(n, EDGES);
        let basis = coxeter_plane();
        let projected: [[f32; 2]; ROOTS] = core::array::from_fn(|i| {
            core::array::from_fn(|k| (0..8).map(|j| roots[i][j] as f32 * 0.5 * basis[k][j]).sum())
        });
        let lengths = projected.map(|p| libm::sqrtf(p[0] * p[0] + p[1] * p[1]));
        let mut sorted = lengths;
        sorted.sort_unstable_by(f32::total_cmp);
        let mut radii = [0.0; 8];
        let mut count = 0;
        for radius in sorted {
            if count == 0 || (radius - radii[count - 1]).abs() > 0.0001 {
                assert!(count < 8);
                radii[count] = radius;
                count += 1;
            }
        }
        assert_eq!(count, 8);
        let rings = lengths.map(|radius| {
            radii
                .iter()
                .position(|&r| (r - radius).abs() < 0.0001)
                .unwrap() as u8
        });
        Self {
            #[cfg(test)]
            roots,
            edges,
            projected,
            rings,
            radii,
        }
    }

    pub fn project(&self, time: f32) -> [[f32; 3]; ROOTS] {
        // In-plane rotation preserves the eight 30-point Coxeter orbits.
        let (s, c) = (libm::sinf(time * 0.12), libm::cosf(time * 0.12));
        self.projected
            .map(|p| [c * p[0] - s * p[1], s * p[0] + c * p[1], 0.0])
    }
}

// Product of eight E8 simple reflections. All roots have norm squared two.
// The first root is (1,-1,-1,-1,-1,-1,-1,1)/2, followed by e1+e2
// and the six differences e(i+1)-e(i). This matches our even-sign root system.
fn coxeter(mut v: [f32; 8]) -> [f32; 8] {
    let half = [0.5, -0.5, -0.5, -0.5, -0.5, -0.5, -0.5, 0.5];
    let dot: f32 = (0..8).map(|i| v[i] * half[i]).sum();
    for i in 0..8 {
        v[i] -= dot * half[i];
    }
    let dot = v[0] + v[1];
    v[0] -= dot;
    v[1] -= dot;
    for i in 0..6 {
        v.swap(i, i + 1);
    }
    v
}

fn coxeter_plane() -> [[f32; 8]; 2] {
    // Extract the real/imaginary eigenplane for exp(2*pi*i/30) by a
    // discrete Fourier sum over one complete Coxeter orbit of e1.
    // Reference: https://websites.umich.edu/~jrs/coxplane.html
    let mut basis = [[0.0; 8]; 2];
    let mut v = [0.0; 8];
    v[0] = 1.0;
    for n in 0..30 {
        let angle = core::f32::consts::TAU * n as f32 / 30.0;
        for i in 0..8 {
            basis[0][i] += v[i] * libm::cosf(angle);
            basis[1][i] += v[i] * libm::sinf(angle);
        }
        v = coxeter(v);
    }
    let length = libm::sqrtf(basis[0].iter().map(|x| x * x).sum());
    for x in &mut basis[0] {
        *x /= length;
    }
    let dot: f32 = (0..8).map(|i| basis[0][i] * basis[1][i]).sum();
    let x_axis = basis[0];
    for (y, x) in basis[1].iter_mut().zip(x_axis) {
        *y -= dot * x;
    }
    let length = libm::sqrtf(basis[1].iter().map(|x| x * x).sum());
    for y in &mut basis[1] {
        *y /= length;
    }
    basis
}

/// Cyclic violet -> cyan -> amber -> rose palette, in numeric RGB565.
fn neon(phase: f32, brightness: f32) -> Rgb565 {
    let p = (phase - libm::floorf(phase)) * 4.0;
    let stops = [
        [0.48, 0.16, 1.0],
        [0.05, 0.95, 1.0],
        [1.0, 0.64, 0.12],
        [1.0, 0.12, 0.48],
        [0.48, 0.16, 1.0],
    ];
    let i = (p as usize).min(3);
    let t = p - i as f32;
    let rgb: [f32; 3] =
        core::array::from_fn(|k| (stops[i][k] + (stops[i + 1][k] - stops[i][k]) * t) * brightness);
    Rgb565::new(
        (rgb[0] * 31.0) as u8,
        (rgb[1] * 63.0) as u8,
        (rgb[2] * 31.0) as u8,
    )
}

/// LCD DMA order: first RGB565 pixel in the high half of each word.
#[repr(C, align(64))]
pub struct Frame {
    pub words: [u32; WIDTH * HEIGHT / 2],
}
impl Frame {
    #[cfg(not(target_arch = "riscv64"))]
    pub const fn new() -> Self {
        Self {
            words: [0; WIDTH * HEIGHT / 2],
        }
    }
    fn pixel(&mut self, x: i32, y: i32, color: Rgb565) {
        if x < 0 || y < 0 || x >= WIDTH as i32 || y >= HEIGHT as i32 {
            return;
        }
        let index = y as usize * WIDTH + x as usize;
        self.pixel_at(index, color.into_storage());
    }
    #[inline(always)]
    fn pixel_at(&mut self, index: usize, color: u16) {
        debug_assert!(index < WIDTH * HEIGHT);
        // SAFETY: callers bound the index to this frame. A halfword store avoids
        // reading and masking a full word for every rasterized pixel. Packed
        // words send their HIGH half first, so swap adjacent native halfwords
        // on little-endian hosts/K210. The exclusive frame borrow prevents aliasing.
        let half = if cfg!(target_endian = "little") {
            index ^ 1
        } else {
            index
        };
        unsafe {
            self.words.as_mut_ptr().cast::<u16>().add(half).write(color);
        }
    }
    fn line(&mut self, a: (i32, i32), b: (i32, i32), color: Rgb565) {
        let (mut x, mut y) = a;
        let dx = (b.0 - x).abs();
        let dy = -(b.1 - y).abs();
        let sx = if x < b.0 { 1 } else { -1 };
        let sy = if y < b.1 { 1 } else { -1 };
        let mut error = dx + dy;
        let inside =
            |p: (i32, i32)| p.0 >= 0 && p.0 < WIDTH as i32 && p.1 >= 0 && p.1 < HEIGHT as i32;
        if inside(a) && inside(b) {
            // Bresenham stays in the bounding rectangle of its endpoints.
            // Validate once, then update the linear index with additions only.
            let mut index = a.1 * WIDTH as i32 + a.0;
            let end = b.1 * WIDTH as i32 + b.0;
            let row_step = sy * WIDTH as i32;
            let color = color.into_storage();
            loop {
                self.pixel_at(index as usize, color);
                if index == end {
                    break;
                }
                let e = 2 * error;
                if e >= dy {
                    error += dy;
                    index += sx;
                }
                if e <= dx {
                    error += dx;
                    index += row_step;
                }
            }
        } else {
            // General clipped path for callers outside the projection's bounds.
            loop {
                self.pixel(x, y, color);
                if (x, y) == b {
                    break;
                }
                let e = 2 * error;
                if e >= dy {
                    error += dy;
                    x += sx;
                }
                if e <= dx {
                    error += dx;
                    y += sy;
                }
            }
        }
    }
    #[cfg(any(target_arch = "riscv64", test))]
    pub fn copy_view(&self, output: &mut [u32]) {
        assert_eq!(output.len(), VIEW_WORDS);
        for (y, row) in output.chunks_exact_mut(VIEW_SIZE / 2).enumerate() {
            let start = ((VIEW_Y + y) * WIDTH + VIEW_X) / 2;
            row.copy_from_slice(&self.words[start..start + VIEW_SIZE / 2]);
        }
    }
    pub fn render(&mut self, lattice: &Lattice, time: f32) {
        self.words.fill(0);
        let points = lattice.project(time);
        let scale = (92.5 + 1.5 * libm::sinf(time * 0.27)) / lattice.radii[7];
        let screen = points.map(|p| (160 + (p[0] * scale) as i32, 124 + (p[1] * scale) as i32));
        // Stable, separated ring colours make individual crossings easier to
        // trace. Edges remain exactly one pixel wide, without halos or blending.
        let channels = [
            [3, 58, 31],
            [31, 30, 2],
            [23, 14, 31],
            [4, 56, 9],
            [31, 12, 18],
            [5, 28, 31],
            [31, 56, 4],
            [21, 49, 31],
        ];
        let palette: [Rgb565; 8] = channels.map(|c| Rgb565::new(c[0], c[1], c[2]));
        // Three twelve-second chapters: classic web, orbit wave, and the
        // actual 56-neighbour star of one root. Fade the emphasis at boundaries.
        let chapter = (time / 12.0) as usize % 3;
        let chapter_time = time % 12.0;
        let fade = (chapter_time.min(12.0 - chapter_time) / 1.2).min(1.0);
        let emphasis = fade * fade * (3.0 - 2.0 * fade);
        let edge_colors: [Rgb565; 8] = core::array::from_fn(|ring| {
            let gain = match chapter {
                1 => {
                    let wave = 0.5 + 0.5 * libm::cosf(time * 1.7 - ring as f32 * 0.9);
                    let wave = wave * wave;
                    let wave = wave * wave;
                    0.4 + emphasis * (0.16 + 0.58 * wave - 0.4)
                }
                2 => 0.4 - emphasis * 0.26,
                _ => 0.4,
            };
            let c = channels[ring];
            Rgb565::new(
                (c[0] as f32 * gain) as u8,
                (c[1] as f32 * gain) as u8,
                (c[2] as f32 * gain) as u8,
            )
        });
        let focus = (time * 0.7) as usize % 8;
        let focus_root = ((time / 2.0) as usize * 73) % ROOTS;
        // These guides trace the actual projected root radii, not decorative
        // circles. Every ring has exactly thirty roots at twelve-degree spacing.
        let unit: [(f32, f32); 96] = core::array::from_fn(|i| {
            let angle = core::f32::consts::TAU * i as f32 / 96.0;
            (libm::cosf(angle), libm::sinf(angle))
        });
        for (ring, &radius) in lattice.radii.iter().enumerate() {
            let radius = radius * scale;
            let c = channels[ring];
            let color = Rgb565::new(c[0] / 12, c[1] / 12, c[2] / 12);
            for i in 0..unit.len() {
                let a = unit[i];
                let b = unit[(i + 1) % unit.len()];
                self.line(
                    (160 + (a.0 * radius) as i32, 124 + (a.1 * radius) as i32),
                    (160 + (b.0 * radius) as i32, 124 + (b.1 * radius) as i32),
                    color,
                );
            }
        }
        // Colour connections by their inner orbit so long spokes crossing
        // several rings retain distinct colours rather than one outer-ring tint.
        for &(a, b) in &lattice.edges {
            let ring = lattice.rings[a as usize].min(lattice.rings[b as usize]) as usize;
            self.line(screen[a as usize], screen[b as usize], edge_colors[ring]);
        }
        let mut neighbours = [false; ROOTS];
        if chapter == 2 && emphasis > 0.0 {
            // Only genuine E8 edges are emphasized. Every root has 56 nearest
            // neighbours; the rest of the complete web stays visible behind it.
            let pulse = (time * 0.8) % 1.0;
            for &(a, b) in &lattice.edges {
                let other = if a as usize == focus_root {
                    b as usize
                } else if b as usize == focus_root {
                    a as usize
                } else {
                    continue;
                };
                neighbours[other] = true;
                let ring = lattice.rings[other] as usize;
                let c = channels[ring];
                let gain = 0.14 + emphasis * 0.66;
                let color = Rgb565::new(
                    (c[0] as f32 * gain) as u8,
                    (c[1] as f32 * gain) as u8,
                    (c[2] as f32 * gain) as u8,
                );
                let a = screen[focus_root];
                let b = screen[other];
                self.line(a, b, color);
                self.pixel(
                    a.0 + ((b.0 - a.0) as f32 * pulse) as i32,
                    a.1 + ((b.1 - a.1) as f32 * pulse) as i32,
                    Rgb565::new(24, 48, 23),
                );
            }
        }
        let spark = neon(time * 0.0125 + 0.13, 0.5);
        let phase = time * 0.65;
        for i in 0..12 {
            let (a, b) = lattice.edges[(i * 181 + 37) % EDGES];
            let t = phase + i as f32 * 0.618_034;
            let t = t - libm::floorf(t);
            let a = screen[a as usize];
            let b = screen[b as usize];
            self.pixel(
                a.0 + ((b.0 - a.0) as f32 * t) as i32,
                a.1 + ((b.1 - a.1) as f32 * t) as i32,
                spark,
            );
        }
        for (i, &(x, y)) in screen.iter().enumerate() {
            let ring = lattice.rings[i] as usize;
            self.pixel(
                x,
                y,
                if (chapter == 2 && neighbours[i]) || (chapter != 2 && ring == focus) {
                    Rgb565::new(24, 48, 23)
                } else {
                    palette[ring]
                },
            );
        }
        let label_style = MonoTextStyle::new(&FONT_6X10, Rgb565::new(16, 37, 25));
        let label = match chapter {
            1 => "ORBIT WAVE",
            2 => "56 NEIGHBORS",
            _ => "CLASSIC",
        };
        Text::new(label, Point::new(64, 34), label_style)
            .draw(self)
            .unwrap();
        // Timeline and eight orbit indicators stay inside the DMA update region.
        for x in 0..48 {
            self.pixel(
                64 + x,
                38,
                if x < (chapter_time * 4.0) as i32 {
                    Rgb565::new(11, 30, 21)
                } else {
                    Rgb565::new(2, 6, 5)
                },
            );
        }
        for (ring, &color) in palette.iter().enumerate() {
            for x in 0..3 {
                self.pixel(214 + ring as i32 * 5 + x, 29, color);
            }
        }
        if chapter == 2 {
            let (x, y) = screen[focus_root];
            let color = Rgb565::new(25, 53, 29);
            // Small open corners identify the selected root without a halo.
            for dx in [-4, 4] {
                let sx = if dx < 0 { 1 } else { -1 };
                self.line((x + dx, y - 4), (x + dx + sx, y - 4), color);
                self.line((x + dx, y + 4), (x + dx + sx, y + 4), color);
                self.line((x + dx, y - 4), (x + dx, y - 3), color);
                self.line((x + dx, y + 4), (x + dx, y + 3), color);
            }
        }
        let cyan = MonoTextStyle::new(&FONT_6X10, Rgb565::new(12, 50, 31));
        let muted = MonoTextStyle::new(&FONT_6X10, Rgb565::new(9, 25, 19));
        Text::new("E8", Point::new(12, 17), cyan)
            .draw(self)
            .unwrap();
        Text::new("8 RINGS / COXETER", Point::new(212, 17), muted)
            .draw(self)
            .unwrap();
        Text::new("240 ROOTS", Point::new(12, 231), cyan)
            .draw(self)
            .unwrap();
        Text::new("6720 EDGES", Point::new(248, 231), cyan)
            .draw(self)
            .unwrap();
    }
}
impl OriginDimensions for Frame {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}
impl DrawTarget for Frame {
    type Color = Rgb565;
    type Error = core::convert::Infallible;
    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb565>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Self::Error> {
        for Pixel(p, c) in pixels {
            self.pixel(p.x, p.y, c);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use embedded_graphics::pixelcolor::RgbColor;
    #[test]
    fn roots_and_neighbours() {
        let lattice = Lattice::new();
        let mut degree = [0; ROOTS];
        for (i, root) in lattice.roots.iter().enumerate() {
            assert_eq!(root.iter().map(|&x| i32::from(x).pow(2)).sum::<i32>(), 8);
            assert!(!lattice.roots[..i].contains(root));
        }
        for &(a, b) in &lattice.edges {
            degree[a as usize] += 1;
            degree[b as usize] += 1;
            let distance: i32 = (0..8)
                .map(|k| {
                    (i32::from(lattice.roots[a as usize][k])
                        - i32::from(lattice.roots[b as usize][k]))
                    .pow(2)
                })
                .sum();
            assert_eq!(distance, 8);
        }
        assert!(degree.iter().all(|&d| d == 56));
        for time in [0.0, 1.0, 20.0, 100.0] {
            for p in lattice.project(time) {
                assert!(p.iter().all(|v| v.is_finite()));
                assert!(p.iter().map(|v| v * v).sum::<f32>() <= 2.00001);
            }
        }
        assert_ne!(lattice.project(0.0), lattice.project(1.0));
    }
    #[test]
    fn coxeter_projection_has_eight_regular_thirty_point_rings() {
        let lattice = Lattice::new();
        let basis = coxeter_plane();
        for axis in 0..8 {
            let mut seed = [0.0; 8];
            seed[axis] = 1.0;
            let mut v = seed;
            for _ in 0..30 {
                v = coxeter(v);
            }
            assert!(v.iter().zip(seed).all(|(a, b)| (a - b).abs() < 0.00001));
        }
        for row in basis {
            assert!((row.iter().map(|x| x * x).sum::<f32>() - 1.0).abs() < 0.00001);
        }
        assert!((0..8).map(|i| basis[0][i] * basis[1][i]).sum::<f32>().abs() < 0.00001);
        for root in lattice.roots {
            let image = coxeter(root.map(|x| x as f32));
            assert!(lattice.roots.iter().any(|r| r
                .iter()
                .zip(image)
                .all(|(&a, b)| (a as f32 - b).abs() < 0.00001)));
        }
        for time in [0.0, 1.0, 8.0, 20.0, 100.0] {
            let points = lattice.project(time);
            for ring in 0..8 {
                let mut angles = Vec::new();
                for (i, p) in points.iter().enumerate() {
                    if lattice.rings[i] as usize == ring {
                        let radius = libm::sqrtf(p[0] * p[0] + p[1] * p[1]);
                        assert!((radius - lattice.radii[ring]).abs() < 0.00001);
                        angles.push(libm::atan2f(p[1], p[0]));
                    }
                }
                assert_eq!(angles.len(), 30);
                angles.sort_unstable_by(f32::total_cmp);
                for i in 0..30 {
                    let gap = if i == 29 {
                        angles[0] + core::f32::consts::TAU - angles[29]
                    } else {
                        angles[i + 1] - angles[i]
                    };
                    assert!((gap - core::f32::consts::TAU / 30.0).abs() < 0.0001);
                }
            }
        }
    }
    #[test]
    fn fast_lines_match_reference_in_all_octants() {
        let endpoints = [
            (-8, 4),
            (0, 0),
            (319, 0),
            (0, 239),
            (319, 239),
            (160, 120),
            (161, 120),
            (160, 121),
            (20, 80),
            (80, 20),
            (320, 240),
        ];
        let mut fast = Frame::new();
        let mut reference = Frame::new();
        for a in endpoints {
            for b in endpoints {
                fast.words.fill(0x1234_5678);
                reference.words.fill(0x1234_5678);
                fast.line(a, b, Rgb565::CYAN);
                let (mut x, mut y) = a;
                let dx = (b.0 - x).abs();
                let dy = -(b.1 - y).abs();
                let sx = if x < b.0 { 1 } else { -1 };
                let sy = if y < b.1 { 1 } else { -1 };
                let mut error = dx + dy;
                loop {
                    // Independent safe packed-word store verifies the fast
                    // halfword path's byte order and adjacent pixel preservation.
                    if x >= 0 && x < WIDTH as i32 && y >= 0 && y < HEIGHT as i32 {
                        let index = y as usize * WIDTH + x as usize;
                        let shift = if index % 2 == 0 { 16 } else { 0 };
                        reference.words[index / 2] = (reference.words[index / 2]
                            & !(0xffff << shift))
                            | (u32::from(Rgb565::CYAN.into_storage()) << shift);
                    }
                    if (x, y) == b {
                        break;
                    }
                    let e = 2 * error;
                    if e >= dy {
                        error += dy;
                        x += sx;
                    }
                    if e <= dx {
                        error += dx;
                        y += sy;
                    }
                }
                assert!(fast.words == reference.words, "line {a:?} -> {b:?}");
            }
        }
    }
    #[test]
    fn partial_updates_preserve_complete_frames() {
        let lattice = Lattice::new();
        let mut reference = Frame::new();
        reference.render(&lattice, 0.0);
        let mut display = reference.words;
        let mut staging = [0u32; VIEW_WORDS];
        for time in [0.1, 3.0, 20.0, 100.0, 1000.0] {
            reference.render(&lattice, time);
            reference.copy_view(&mut staging);
            for (y, row) in staging.chunks_exact(VIEW_SIZE / 2).enumerate() {
                let start = ((VIEW_Y + y) * WIDTH + VIEW_X) / 2;
                display[start..start + VIEW_SIZE / 2].copy_from_slice(row);
            }
            assert!(display == reference.words, "partial update at time={time}");
        }
    }
    #[test]
    fn packed_pixels_and_clipping() {
        let mut frame = Frame::new();
        frame.pixel(0, 0, Rgb565::RED);
        frame.pixel(1, 0, Rgb565::BLUE);
        assert_eq!(frame.words[0], 0xf800_001f);
        frame.pixel(-1, 0, Rgb565::WHITE);
        frame.pixel(320, 0, Rgb565::WHITE);
        assert_eq!(frame.words[0], 0xf800_001f);
        frame.render(&Lattice::new(), 3.0);
        assert!(frame.words.iter().any(|&v| v != 0));
    }
}
