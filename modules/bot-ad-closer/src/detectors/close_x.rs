//! Close "X" detector: two thin diagonal strokes in a top corner.

use super::{Candidate, Detector, DetectorKind};
use crate::image::RgbImage;

/// Minimum score for an ad close "X". Real buttons score ~180; game screens score 0.
pub const CLOSE_X_MIN_SCORE: f32 = 60.0;

/// Finds a close "X" in the top corners: two thin diagonal strokes whose colour differs
/// sharply from the pixels on the horizontal/vertical axes. Returns `(x, y, score)`.
pub fn find_close_x(img: &RgbImage) -> Option<(i32, i32, f32)> {
    let w = img.width as i32;
    let h = img.height as i32;
    if w < 60 || h < 60 {
        return None;
    }
    let ymax = (h as f32 * 0.16) as i32;
    let left = 14..(w as f32 * 0.22) as i32;
    let right = (w as f32 * 0.78) as i32..w - 14;
    let lum: Vec<i32> = (0..ymax.min(h) * w)
        .map(|i| {
            let (r, g, b) = img.pixel((i % w) as u32, (i / w) as u32);
            (299 * r as i32 + 587 * g as i32 + 114 * b as i32) / 1000
        })
        .collect();
    let at = |x: i32, y: i32| lum[(y * w + x) as usize] as f32;
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
    let sd = |v: &[f32], m: f32| {
        (v.iter().map(|x| (x - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
    };
    let scale = (w as f32 / 540.0).max(0.5);
    let mut best: Option<(i32, i32, f32)> = None;
    let (mut diag, mut axis) = (Vec::new(), Vec::new());
    for base_r in [6.0f32, 8.0, 10.0, 12.0] {
        let r = (base_r * scale).round() as i32;
        for cy in (r + 1)..(ymax - r - 1) {
            for cx in left.clone().chain(right.clone()) {
                if cx - r < 0 || cx + r >= w {
                    continue;
                }
                diag.clear();
                axis.clear();
                for d in 2..=r {
                    for (sx, sy) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
                        diag.push(at(cx + sx * d, cy + sy * d));
                    }
                    if d >= 3 {
                        for (sx, sy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                            axis.push(at(cx + sx * d, cy + sy * d));
                        }
                    }
                }
                let (md, ma) = (mean(&diag), mean(&axis));
                let contrast = (md - ma).abs();
                if (at(cx, cy) - md).abs() > contrast / 2.0 {
                    continue;
                }
                let score = contrast - 1.5 * (sd(&diag, md) + sd(&axis, ma));
                if best.is_none_or(|b| score > b.2) {
                    best = Some((cx, cy, score));
                }
            }
        }
    }
    best.filter(|b| b.2 >= CLOSE_X_MIN_SCORE)
}

/// [`Detector`] wrapper around [`find_close_x`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CloseXDetector;

impl Detector for CloseXDetector {
    fn id(&self) -> &'static str {
        "close_x"
    }

    fn detect(&self, img: &RgbImage) -> Option<Candidate> {
        find_close_x(img).map(|(x, y, score)| Candidate {
            x,
            y,
            score,
            kind: DetectorKind::CloseX,
            detector_id: self.id(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::fixtures::{draw_x, noisy, WHITE};

    #[test]
    fn finds_close_x_in_top_right() {
        let mut img = RgbImage::new(540, 960, WHITE);
        draw_x(&mut img, 500, 50, 10);
        let found = find_close_x(&img);
        assert!(
            found.is_some_and(|(x, y, _)| (x - 500).abs() <= 2 && (y - 50).abs() <= 2),
            "{found:?}"
        );
        let c = CloseXDetector.detect(&img);
        assert!(c.is_some_and(|c| c.kind == DetectorKind::CloseX && c.detector_id == "close_x"));
    }

    #[test]
    fn ignores_plain_and_textured_frames() {
        for img in [RgbImage::new(540, 960, WHITE), noisy(540, 960, 3)] {
            assert_eq!(find_close_x(&img), None);
        }
        assert_eq!(find_close_x(&RgbImage::new(59, 200, WHITE)), None);
    }
}
