//! Top-right downward chevron ("⌄") detector for Meta Audience Network / similar ad pills
//! ("Open Store ⌄", "Open Website ⌄") that must be tapped to reveal the ad's close or skip
//! control.

use super::{AdFrame, Candidate, Detector, DetectorKind};
use crate::image::RgbImage;

/// Minimum normalised correlation for the top-right downward chevron inside a pill chip.
/// Real Meta "Open Website ⌄" / "Open Store ⌄" chevrons score ~0.78–0.90; plain/textured
/// frames and non-chevron ad frames stay below ~0.55.
pub const CORNER_CHEVRON_MIN_SCORE: f32 = 0.72;

/// Finds a bright downward chevron ("⌄") on a uniform dark/solid patch in the top-right
/// corner, such as Meta Audience Network's "Open Store ⌄" or "Open Website ⌄" pill chips.
///
/// Runs at lowest priority in [`super::DetectorPipeline::default_pipeline`] so a real close
/// "X", skip glyph or corner disc is always preferred when present.
pub fn find_corner_chevron(img: &RgbImage) -> Option<(i32, i32, f32)> {
    AdFrame::new(img).run_normalized(find_corner_chevron_raw)
}

pub(super) fn find_corner_chevron_raw(img: &RgbImage) -> Option<(i32, i32, f32)> {
    let w = img.width as i32;
    let h = img.height as i32;
    if w < 60 || h < 60 {
        return None;
    }
    let scale = (w as f32 / 540.0).max(0.5);
    let step = (scale.round() as i32).max(1);
    let ymax = ((h as f32 * 0.14) as i32).min(h);
    let lum: Vec<f64> = (0..ymax * w)
        .map(|i| img.lum((i % w) as u32, (i / w) as u32) as f64)
        .collect();
    let cx0 = (w as f32 * 0.78) as i32;
    let cx1 = w;
    let mut best: Option<(i32, i32, f32)> = None;
    let (s_min, s_max) = ((12.0 * scale).round() as i32, (24.0 * scale).round() as i32);
    for s in (s_min..=s_max).step_by((step * 2) as usize) {
        // Patch: 2s x 2s with a downward V-chevron of width s and height ~0.55s centred.
        let p = 2 * s;
        let o = s / 2;
        let mut t = vec![0.0f64; (p * p) as usize];
        for y in 0..s {
            for x in 0..s {
                let fx = (x as f32 + 0.5) / s as f32;
                let fy = (y as f32 + 0.5) / s as f32;
                // Downward chevron: V-shape from (0.12, 0.28) -> (0.50, 0.68) -> (0.88, 0.28).
                if (0.10..=0.90).contains(&fx) {
                    let expected_y = 0.68 - (fx - 0.50).abs() * (0.40 / 0.38);
                    if (fy - expected_y).abs() <= 0.11 {
                        t[((o + y) * p + o + x) as usize] = 1.0;
                    }
                }
            }
        }
        let n = t.len() as f64;
        let mt = t.iter().sum::<f64>() / n;
        let dt: Vec<f64> = t.iter().map(|v| v - mt).collect();
        let nt = dt.iter().map(|v| v * v).sum::<f64>().sqrt();
        if nt < 1e-6 {
            continue;
        }
        let edge = (w as f32 * 0.02).round() as i32;
        let (x_min, x_max) = (edge - o, w - edge - o - s);
        for y0 in (0..(ymax - p).max(0)).step_by(step as usize) {
            for x0 in (cx0.max(x_min)..(cx1 - p).max(cx0).min(x_max + 1)).step_by(step as usize) {
                let (mut sum, mut sum2, mut cross) = (0.0f64, 0.0f64, 0.0f64);
                for j in 0..p {
                    let row = ((y0 + j) * w + x0) as usize;
                    let trow = (j * p) as usize;
                    for i in 0..p as usize {
                        let a = lum[row + i];
                        sum += a;
                        sum2 += a * a;
                        cross += a * dt[trow + i];
                    }
                }
                let var = sum2 - sum * sum / n;
                if var < 1e-2 {
                    continue;
                }
                let score = (cross / (var.sqrt() * nt)) as f32;
                if score < CORNER_CHEVRON_MIN_SCORE || best.is_some_and(|b| score <= b.2) {
                    continue;
                }
                let (mut gs, mut gn, mut bs, mut bs2, mut bn) = (0.0f64, 0.0f64, 0.0, 0.0, 0.0);
                for j in 0..p {
                    let row = ((y0 + j) * w + x0) as usize;
                    for i in 0..p as usize {
                        let a = lum[row + i];
                        if t[(j * p) as usize + i] > 0.5 {
                            gs += a;
                            gn += 1.0;
                        } else {
                            bs += a;
                            bs2 += a * a;
                            bn += 1.0;
                        }
                    }
                }
                let bm = bs / bn;
                let bsd = (bs2 / bn - bm * bm).max(0.0).sqrt();
                let contrast = (gs / gn - bm).abs();
                if contrast < 40.0 || bsd > 0.35 * contrast {
                    continue;
                }
                best = Some((x0 + s, y0 + s, score));
            }
        }
    }
    best.filter(|b| b.2 >= CORNER_CHEVRON_MIN_SCORE)
}

/// [`Detector`] wrapper around [`find_corner_chevron`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CornerChevronDetector;

impl Detector for CornerChevronDetector {
    fn id(&self) -> &'static str {
        "corner_chevron"
    }

    fn detect(&self, img: &RgbImage) -> Option<Candidate> {
        self.detect_in_frame(&AdFrame::new(img))
    }

    fn detect_in_frame(&self, frame: &AdFrame<'_>) -> Option<Candidate> {
        frame
            .run_normalized(find_corner_chevron_raw)
            .map(|(x, y, score)| Candidate {
                x,
                y,
                score,
                kind: DetectorKind::CornerChevron,
                detector_id: self.id(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::fixtures::{draw_chevron, noisy, WHITE};

    #[test]
    fn finds_downward_chevron_in_top_right_pill() {
        let mut img = RgbImage::new(540, 960, WHITE);
        // Dark pill in top-right corner with a white downward chevron.
        for y in 44..88 {
            for x in 360..520 {
                img.set_pixel(x, y, (28, 36, 40));
            }
        }
        draw_chevron(&mut img, 490, 66, 18, (240, 240, 240));
        let found = find_corner_chevron(&img);
        assert!(
            found.is_some_and(|(x, y, _)| (x - 490).abs() <= 4 && (y - 66).abs() <= 4),
            "{found:?}"
        );
    }

    #[test]
    fn ignores_plain_and_textured_frames() {
        for img in [RgbImage::new(540, 960, WHITE), noisy(540, 960, 3)] {
            assert_eq!(find_corner_chevron(&img), None);
        }
    }
}
