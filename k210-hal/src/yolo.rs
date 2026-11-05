//! Allocation-free YOLOv2 decoding for Sipeed's 320x240 single-class face model.
//!
//! Input is the dequantized 20x15x30 CHW tensor, before sigmoid/softmax.
//! All 1,500 anchors are considered; score sorting precedes greedy IoU NMS.
use core::cmp::Ordering;

pub const OUTPUT_ELEMENTS: usize = 20 * 15 * 30;
pub const CANDIDATES: usize = 20 * 15 * 5;
const GRID_W: usize = 20;
const GRID_H: usize = 15;
const AREA: usize = GRID_W * GRID_H;
const ANCHORS: [(f32, f32); 5] = [
    (1.889, 2.5245),
    (2.9465, 3.94056),
    (3.99987, 5.3658),
    (5.155437, 6.92275),
    (6.718375, 9.01025),
];

/// Normalized center/size coordinates, before clipping to the image edges.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Detection {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub confidence: f32,
}
impl Detection {
    pub const EMPTY: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
        confidence: 0.0,
    };
    /// Clipped half-open rectangle (x, y, width, height) for a display image.
    pub fn rectangle(self, width: u32, height: u32) -> (u32, u32, u32, u32) {
        let left = libm::floorf((self.x - self.width / 2.0).clamp(0.0, 1.0) * width as f32) as u32;
        let top = libm::floorf((self.y - self.height / 2.0).clamp(0.0, 1.0) * height as f32) as u32;
        let right = libm::ceilf((self.x + self.width / 2.0).clamp(0.0, 1.0) * width as f32) as u32;
        let bottom =
            libm::ceilf((self.y + self.height / 2.0).clamp(0.0, 1.0) * height as f32) as u32;
        (
            left,
            top,
            right.saturating_sub(left),
            bottom.saturating_sub(top),
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Length,
    Threshold,
    Numerical,
}

/// Decoder specialized to the anchors and single face class of `models/face.kmodel`.
/// This is detection only; it does not recognize a person's identity.
pub struct FaceDetector {
    threshold: f32,
    nms: f32,
}
impl FaceDetector {
    pub fn new(threshold: f32, nms: f32) -> Result<Self, Error> {
        if !threshold.is_finite()
            || !nms.is_finite()
            || !(0.0..=1.0).contains(&threshold)
            || !(0.0..=1.0).contains(&nms)
        {
            return Err(Error::Threshold);
        }
        Ok(Self { threshold, nms })
    }
    /// Scratch must hold all 1,500 grid anchors.
    /// Results are returned in decreasing
    /// confidence, limited to `detections.len()`. A one-class softmax is exactly 1,
    /// so confidence is sigmoid(objectness). Non-finite logits are rejected.
    pub fn decode(
        &self,
        logits: &[f32],
        scratch: &mut [Detection],
        detections: &mut [Detection],
    ) -> Result<usize, Error> {
        if logits.len() != OUTPUT_ELEMENTS || scratch.len() < CANDIDATES {
            return Err(Error::Length);
        }
        if logits.iter().any(|x| !x.is_finite()) {
            return Err(Error::Numerical);
        }
        let mut count = 0;
        for (anchor, &(aw, ah)) in ANCHORS.iter().enumerate() {
            let base = anchor * 6 * AREA;
            for cell in 0..AREA {
                let objectness = logits[base + 4 * AREA + cell];
                // sigmoid(x) <= 0.5 for x <= 0; avoid expf for background
                // anchors without changing the configured confidence threshold.
                if objectness <= 0.0 && self.threshold >= 0.5 {
                    continue;
                }
                let confidence = sigmoid(objectness);
                if confidence <= self.threshold {
                    continue;
                }
                let width = libm::expf(logits[base + 2 * AREA + cell]) * aw / GRID_W as f32;
                let height = libm::expf(logits[base + 3 * AREA + cell]) * ah / GRID_H as f32;
                if !width.is_finite() || !height.is_finite() || !(width * height).is_finite() {
                    return Err(Error::Numerical);
                }
                if width <= 0.0 || height <= 0.0 {
                    continue;
                }
                scratch[count] = Detection {
                    x: ((cell % GRID_W) as f32 + sigmoid(logits[base + cell])) / GRID_W as f32,
                    y: ((cell / GRID_W) as f32 + sigmoid(logits[base + AREA + cell]))
                        / GRID_H as f32,
                    width,
                    height,
                    confidence,
                };
                count += 1;
            }
        }
        scratch[..count].sort_unstable_by(|a, b| {
            b.confidence
                .partial_cmp(&a.confidence)
                .unwrap_or(Ordering::Equal)
        });
        let mut kept = 0;
        for &candidate in &scratch[..count] {
            if kept == detections.len() {
                break;
            }
            if detections[..kept]
                .iter()
                .any(|&selected| iou(candidate, selected) > self.nms)
            {
                continue;
            }
            detections[kept] = candidate;
            kept += 1;
        }
        Ok(kept)
    }
}
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + libm::expf(-x))
}
fn iou(a: Detection, b: Detection) -> f32 {
    let w = (a.x + a.width / 2.0).min(b.x + b.width / 2.0)
        - (a.x - a.width / 2.0).max(b.x - b.width / 2.0);
    let h = (a.y + a.height / 2.0).min(b.y + b.height / 2.0)
        - (a.y - a.height / 2.0).max(b.y - b.height / 2.0);
    let intersection = w.max(0.0) * h.max(0.0);
    let union = a.width * a.height + b.width * b.height - intersection;
    if union > 0.0 {
        intersection / union
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn blank() -> [f32; OUTPUT_ELEMENTS] {
        let mut x = [0.0; OUTPUT_ELEMENTS];
        for a in 0..5 {
            x[a * 6 * AREA + 4 * AREA..a * 6 * AREA + 5 * AREA].fill(-20.0);
        }
        x
    }
    #[test]
    fn chw_decode_matches_reference_anchor_equations() {
        let mut x = blank();
        let cell = 7 * GRID_W + 10;
        x[4 * AREA + cell] = 8.0;
        let mut scratch = [Detection::EMPTY; CANDIDATES];
        let mut out = [Detection::EMPTY; 16];
        let n = FaceDetector::new(0.5, 0.3)
            .unwrap()
            .decode(&x, &mut scratch, &mut out)
            .unwrap();
        assert_eq!(n, 1);
        assert!((out[0].x - 0.525).abs() < 1e-6);
        assert!((out[0].y - 0.5).abs() < 1e-6);
        assert!((out[0].width - 1.889 / 20.0).abs() < 1e-6);
        assert!((out[0].height - 2.5245 / 15.0).abs() < 1e-6);
        assert!(out[0].confidence > 0.999);
    }
    #[test]
    fn nms_keeps_highest_score_and_separate_faces() {
        let mut x = blank();
        let cell = 7 * GRID_W + 10;
        x[4 * AREA + cell] = 7.0;
        let b = 6 * AREA;
        x[b + 4 * AREA + cell] = 8.0;
        x[b + 2 * AREA + cell] = libm::logf(ANCHORS[0].0 / ANCHORS[1].0);
        x[b + 3 * AREA + cell] = libm::logf(ANCHORS[0].1 / ANCHORS[1].1);
        x[4 * AREA + 1] = 6.0;
        let mut scratch = [Detection::EMPTY; CANDIDATES];
        let mut out = [Detection::EMPTY; 16];
        let n = FaceDetector::new(0.5, 0.3)
            .unwrap()
            .decode(&x, &mut scratch, &mut out)
            .unwrap();
        assert_eq!(n, 2);
        assert!(out[0].confidence > out[1].confidence);
        assert_eq!(
            FaceDetector::new(0.5, 0.3)
                .unwrap()
                .decode(&x, &mut scratch, &mut out[..1])
                .unwrap(),
            1
        );
    }
    #[test]
    fn negative_objectness_still_works_below_half_threshold() {
        let mut x = blank();
        x[4 * AREA] = -1.0;
        let mut scratch = [Detection::EMPTY; CANDIDATES];
        let mut out = [Detection::EMPTY; 1];
        assert_eq!(
            FaceDetector::new(0.2, 0.3)
                .unwrap()
                .decode(&x, &mut scratch, &mut out),
            Ok(1)
        );
        assert!((out[0].confidence - 0.26894143).abs() < 1e-6);
        assert_eq!(
            FaceDetector::new(0.5, 0.3)
                .unwrap()
                .decode(&x, &mut scratch, &mut out),
            Ok(0)
        );
    }
    #[test]
    fn rejects_invalid_inputs_and_clips_rectangles() {
        assert!(FaceDetector::new(f32::NAN, 0.3).is_err());
        let d = FaceDetector::new(0.5, 0.3).unwrap();
        let mut x = blank();
        let mut s = [Detection::EMPTY; CANDIDATES];
        let mut o = [Detection::EMPTY; 1];
        assert_eq!(d.decode(&x, &mut s[..10], &mut o), Err(Error::Length));
        assert_eq!(d.decode(&x[..10], &mut s, &mut o), Err(Error::Length));
        assert_eq!(d.decode(&x, &mut s, &mut o), Ok(0));
        x[0] = f32::NAN;
        assert_eq!(d.decode(&x, &mut s, &mut o), Err(Error::Numerical));
        let box_ = Detection {
            x: 0.0,
            y: 1.0,
            width: 0.5,
            height: 0.5,
            confidence: 1.0,
        };
        assert_eq!(box_.rectangle(320, 240), (0, 180, 80, 60));
    }
}
