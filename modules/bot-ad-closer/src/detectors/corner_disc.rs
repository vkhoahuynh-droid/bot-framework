//! Small round corner control detector (faded skip/close discs on end cards).

use super::{AdFrame, Candidate, Detector, DetectorKind};
use crate::image::RgbImage;

/// Real skip discs score 27 (dark) to 60 (light); game screens stay at or below ~16.
pub const CORNER_DISC_MIN_SCORE: f32 = 22.0;

/// Finds a small round control in the top corners (skip or close), including faded ones
/// such as a light-grey disc on a white end card: a uniform disc, a uniform but different
/// surround, and a contrasting glyph inside. Pill-shaped chips ("Open Store ⌄" /
/// "Open Website ⌄") fail the uniform-surround test and are handled at lower priority by
/// [`super::CornerChevronDetector`].
pub fn find_corner_disc_button(img: &RgbImage) -> Option<(i32, i32, f32)> {
    AdFrame::new(img).run_normalized(find_corner_disc_button_raw)
}

pub(super) fn find_corner_disc_button_raw(img: &RgbImage) -> Option<(i32, i32, f32)> {
    let w = img.width as i32;
    let h = img.height as i32;
    if w < 60 || h < 60 {
        return None;
    }
    let scale = (w as f32 / 540.0).max(0.5);
    let ymax = (h as f32 * 0.14) as i32;
    let lum = |x: i32, y: i32| img.lum(x.clamp(0, w - 1) as u32, y.clamp(0, h - 1) as u32);
    let mut unit = [(0.0f32, 0.0f32); 32];
    for (i, u) in unit.iter_mut().enumerate() {
        let a = std::f32::consts::TAU * i as f32 / 32.0;
        *u = (a.cos(), a.sin());
    }
    let ring = |cx: i32, cy: i32, r0: f32, r1: f32| -> (f32, f32) {
        let (mut sum, mut sum2) = (0.0f32, 0.0f32);
        for r in [r0, (r0 + r1) * 0.5, r1] {
            for &(ca, sa) in &unit {
                let x = (cx as f32 + r * ca).round() as i32;
                let y = (cy as f32 + r * sa).round() as i32;
                let v = lum(x, y);
                sum += v;
                sum2 += v * v;
            }
        }
        let m = sum / 96.0;
        let sd = (sum2 / 96.0 - m * m).max(0.0).sqrt();
        (m, sd)
    };
    let mut best: Option<(i32, i32, f32)> = None;
    for base_r in [9.0f32, 11.0, 13.0, 15.0, 17.0, 19.0, 21.0] {
        let r = base_r * scale;
        let margin = (1.5 * r).ceil() as i32 + 1;
        let left = margin..(w as f32 * 0.2) as i32;
        let right = (w as f32 * 0.8) as i32..w - margin;
        for cy in (margin..ymax).step_by(2) {
            for cx in left.clone().chain(right.clone()).step_by(2) {
                let (md, sd) = ring(cx, cy, 0.62 * r, 0.85 * r);
                if sd > 6.0 {
                    continue;
                }
                let (mo, so) = ring(cx, cy, 1.2 * r, 1.45 * r);
                let edge = (md - mo).abs();
                // Dark-theme skip discs sit only ~7 levels above a black background.
                if edge < 5.0 || so > 8.0 {
                    continue;
                }
                let k = (0.45 * r) as i32;
                let (mut glyph, mut total) = (0usize, 0usize);
                for dy in -k..=k {
                    for dx in -k..=k {
                        total += 1;
                        if (lum(cx + dx, cy + dy) - md).abs() > (0.6 * edge).max(18.0) {
                            glyph += 1;
                        }
                    }
                }
                let frac = glyph as f32 / total as f32;
                if !(0.08..=0.6).contains(&frac) {
                    continue;
                }
                let score = edge.min(40.0) + 20.0 * (frac * 4.0).min(1.0) - 2.0 * (sd + so);
                if best.is_none_or(|b| score > b.2) {
                    best = Some((cx, cy, score));
                }
            }
        }
    }
    best.filter(|b| b.2 >= CORNER_DISC_MIN_SCORE)
}

/// [`Detector`] wrapper around [`find_corner_disc_button`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CornerDiscDetector;

impl Detector for CornerDiscDetector {
    fn id(&self) -> &'static str {
        "corner_disc"
    }

    fn detect(&self, img: &RgbImage) -> Option<Candidate> {
        self.detect_in_frame(&AdFrame::new(img))
    }

    fn detect_in_frame(&self, frame: &AdFrame<'_>) -> Option<Candidate> {
        frame
            .run_normalized(find_corner_disc_button_raw)
            .map(|(x, y, score)| Candidate {
                x,
                y,
                score,
                kind: DetectorKind::CornerDisc,
                detector_id: self.id(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::fixtures::{draw_disc, noisy, WHITE};

    #[test]
    fn finds_faded_corner_disc() {
        let mut img = RgbImage::new(540, 960, WHITE);
        draw_disc(&mut img, 60, 60, 15);
        let found = find_corner_disc_button(&img);
        assert!(
            found.is_some_and(|(x, y, _)| (x - 60).abs() <= 3 && (y - 60).abs() <= 3),
            "{found:?}"
        );
    }

    #[test]
    fn ignores_plain_and_textured_frames() {
        for img in [RgbImage::new(540, 960, WHITE), noisy(540, 960, 3)] {
            assert_eq!(find_corner_disc_button(&img), None);
        }
    }
}
