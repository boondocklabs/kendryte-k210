//! Demo-only MNIST preprocessing: contrast, foreground crop, 20px fit and centering.
pub fn prepare(gray: &[u8; 784], out: &mut [u8; 784]) -> bool {
    let low = *gray.iter().min().unwrap();
    let high = *gray.iter().max().unwrap();
    out.fill(0);
    if high.saturating_sub(low) < 32 {
        return false;
    }
    let range = u32::from(high - low);
    let mut ink = [0u8; 784];
    let mut minx = 28usize;
    let mut miny = 28usize;
    let mut maxx = 0usize;
    let mut maxy = 0usize;
    let mut count = 0;
    for (i, &g) in gray.iter().enumerate() {
        let value = ((u32::from(high - g) * 255) / range) as u8;
        ink[i] = if value < 40 { 0 } else { value };
        if value >= 100 {
            minx = minx.min(i % 28);
            maxx = maxx.max(i % 28);
            miny = miny.min(i / 28);
            maxy = maxy.max(i / 28);
            count += 1;
        }
    }
    if !(8..=600).contains(&count) {
        return false;
    }
    let w = maxx - minx + 1;
    let h = maxy - miny + 1;
    let longest = w.max(h);
    let dw = (w * 20 / longest).max(1);
    let dh = (h * 20 / longest).max(1);
    let ox = (28 - dw) / 2;
    let oy = (28 - dh) / 2;
    for y in 0..dh {
        for x in 0..dw {
            let sx = minx + x * w / dw;
            let sy = miny + y * h / dh;
            out[(oy + y) * 28 + ox + x] = ink[sy * 28 + sx];
        }
    }
    true
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn blank_is_rejected_and_output_cleared() {
        let mut out = [255; 784];
        assert!(!prepare(&[230; 784], &mut out));
        assert_eq!(out, [0; 784]);
    }
    #[test]
    fn dark_stroke_is_centered_scaled_and_inverted() {
        let mut gray = [240; 784];
        for y in 2..14 {
            for x in 3..6 {
                gray[y * 28 + x] = 20;
            }
        }
        let mut out = [0; 784];
        assert!(prepare(&gray, &mut out));
        assert_eq!(out.iter().filter(|&&x| x > 100).count(), 100);
        assert!(out[..4 * 28].iter().all(|&x| x == 0));
        assert_eq!(out[14 * 28 + 14], 255);
    }
}
