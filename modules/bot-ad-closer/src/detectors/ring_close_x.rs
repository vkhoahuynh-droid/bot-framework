//! Ring close-X detector: a round close button drawn as a thin bright ring with a bright
//! "X" inside, on any darker background (Mintegral `MBRewardVideoActivity` end card: white
//! ring X on grey, top-right). `CloseXDetector` looks for a dark X on a light patch and
//! misses it.

use super::{AdFrame, Candidate, Detector, DetectorKind};
use crate::image::RgbImage;

/// Every accepted match scores `ring * arms` >= 0.85 * 0.7; the Mintegral end card scores
/// 1.0 (ring 1.0, arms 1.0, gaps 1.0, outside 1.0). No candidate passes all four tests on
/// the captured game-UI negatives (HoleStars event map / missions popup with red close X),
/// the other captured ad frames, or the synthetic plain / textured frames.
pub const RING_CLOSE_X_MIN_SCORE: f32 = 0.85 * 0.7;

/// Corner search area (fraction of the frame width / height).
const CORNER_W: f32 = 0.2;
const CORNER_H: f32 = 0.08;
/// Ring radius range at 540 px width (Mintegral: ~13 px).
const RADIUS_AT_540: (f32, f32) = (8.0, 20.0);
const ANGLES: usize = 48;
/// Ring / X ink: near white.
const INK_LUM: f32 = 215.0;
/// Bright within +-1 px of the radius on this fraction of the circle.
const RING_MIN: f32 = 0.85;
/// Both diagonals bright between 0.15 r and 0.45 r.
const ARMS_MIN: f32 = 0.7;
/// The four axis directions at 0.55 r (between the X arms) are not ink.
const GAPS_MIN: f32 = 0.75;
/// Just outside the ring (r + 4 px at 540) is not ink: a ring, not a bright blob or text.
const OUTSIDE_MIN: f32 = 0.75;

/// Finds a ring close-X in the top corners; `(x, y, score)` in frame pixels.
pub fn find_ring_close_x(img: &RgbImage) -> Option<(i32, i32, f32)> {
    AdFrame::new(img).run_normalized(find_ring_close_x_raw)
}

pub(super) fn find_ring_close_x_raw(img: &RgbImage) -> Option<(i32, i32, f32)> {
    let (w, h) = (img.width as i32, img.height as i32);
    if w < 60 || h < 60 {
        return None;
    }
    let scale = (w as f32 / 540.0).max(0.5);
    let lum = |x: f32, y: f32| -> f32 {
        let (xi, yi) = (x.round() as i32, y.round() as i32);
        if xi < 0 || yi < 0 || xi >= w || yi >= h {
            0.0
        } else {
            img.lum(xi as u32, yi as u32)
        }
    };
    let mut unit = [(0.0f32, 0.0f32); ANGLES];
    for (i, u) in unit.iter_mut().enumerate() {
        let a = std::f32::consts::TAU * i as f32 / ANGLES as f32;
        *u = (a.cos(), a.sin());
    }
    let diag = std::f32::consts::FRAC_1_SQRT_2;
    let (r_min, r_max) = (
        (RADIUS_AT_540.0 * scale).round() as i32,
        (RADIUS_AT_540.1 * scale).round() as i32,
    );
    let pad = 4.0 * scale;
    let cw = (w as f32 * CORNER_W) as i32;
    let ch = (h as f32 * CORNER_H) as i32;
    let mut best: Option<(i32, i32, f32)> = None;
    for (x0, x1) in [(2, cw), (w - cw, w - 2)] {
        for cy in 2..ch {
            for cx in x0..x1 {
                let (fx, fy) = (cx as f32, cy as f32);
                // The X crossing is ink: cheap pre-filter.
                if lum(fx, fy) < INK_LUM {
                    continue;
                }
                for ri in r_min..=r_max {
                    let r = ri as f32;
                    let ring = unit
                        .iter()
                        .filter(|&&(c, s)| {
                            (-1..=1).any(|d| {
                                let rr = r + d as f32;
                                lum(fx + c * rr, fy + s * rr) >= INK_LUM
                            })
                        })
                        .count() as f32
                        / ANGLES as f32;
                    if ring < RING_MIN {
                        continue;
                    }
                    let mut arm_hits = 0;
                    for (sx, sy) in [(1.0, 1.0), (-1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)] {
                        for k in 0..4 {
                            let t = r * (0.15 + 0.1 * k as f32);
                            if lum(fx + sx * diag * t, fy + sy * diag * t) >= INK_LUM {
                                arm_hits += 1;
                            }
                        }
                    }
                    let arms = arm_hits as f32 / 16.0;
                    if arms < ARMS_MIN {
                        continue;
                    }
                    let gaps = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)]
                        .iter()
                        .filter(|&&(dx, dy)| lum(fx + dx * 0.55 * r, fy + dy * 0.55 * r) < INK_LUM)
                        .count() as f32
                        / 4.0;
                    if gaps < GAPS_MIN {
                        continue;
                    }
                    let outside = unit
                        .iter()
                        .filter(|&&(c, s)| lum(fx + c * (r + pad), fy + s * (r + pad)) < INK_LUM)
                        .count() as f32
                        / ANGLES as f32;
                    if outside < OUTSIDE_MIN {
                        continue;
                    }
                    let score = ring * arms;
                    if best.is_none_or(|b| score > b.2) {
                        best = Some((cx, cy, score));
                    }
                }
            }
        }
    }
    best.filter(|b| b.2 >= RING_CLOSE_X_MIN_SCORE)
}

/// [`Detector`] wrapper around [`find_ring_close_x`].
#[derive(Debug, Clone, Copy, Default)]
pub struct RingCloseXDetector;

impl Detector for RingCloseXDetector {
    fn id(&self) -> &'static str {
        "ring_close_x"
    }

    fn detect(&self, img: &RgbImage) -> Option<Candidate> {
        self.detect_in_frame(&AdFrame::new(img))
    }

    fn detect_in_frame(&self, frame: &AdFrame<'_>) -> Option<Candidate> {
        frame
            .run_normalized(find_ring_close_x_raw)
            .map(|(x, y, score)| Candidate {
                x,
                y,
                score,
                kind: DetectorKind::RingCloseX,
                detector_id: self.id(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::fixtures::{draw_ring_x, noisy, WHITE};

    #[test]
    fn finds_white_ring_x_on_grey() {
        let mut img = RgbImage::new(540, 960, (176, 176, 176));
        draw_ring_x(&mut img, 506, 34, 13, WHITE);
        let found = find_ring_close_x(&img);
        assert!(
            found.is_some_and(|(x, y, _)| (x - 506).abs() <= 2 && (y - 34).abs() <= 2),
            "{found:?}"
        );
    }

    #[test]
    fn ignores_plain_textured_and_filled_frames() {
        let mut filled = RgbImage::new(540, 960, (176, 176, 176));
        for y in 20..50 {
            for x in 490..520 {
                filled.set_pixel(x, y, WHITE);
            }
        }
        for img in [RgbImage::new(540, 960, WHITE), noisy(540, 960, 3), filled] {
            assert_eq!(find_ring_close_x(&img), None);
        }
    }
}
