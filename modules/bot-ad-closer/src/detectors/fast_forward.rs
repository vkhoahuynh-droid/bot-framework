//! Fyber/Temu-style double-chevron ("»") skip pill detector and readiness check.

use super::{AdFrame, Candidate, Detector, DetectorKind};
use crate::image::RgbImage;

/// Minimum normalised correlation (either polarity) for the "»" of a skip pill.
/// Real Fyber skip pills score ~0.78–0.85 (both while grey/counting and white/ready);
/// other ad frames and game screens reject below this threshold.
pub const FAST_FORWARD_MIN_SCORE: f32 = 0.72;

/// Minimum peak luma inside the "»" glyph box for a skip pill to be considered ready.
/// While counting down the Fyber "»" is grey (peak luma ~190); once tappable it turns
/// white (peak luma >= 230).
pub const FAST_FORWARD_READY_MIN_LUM: f32 = 230.0;

/// Finds the double chevron "»" of a skip pill in the top-right corner (e.g. Fyber video
/// ads: an outlined pill whose ring fills as a countdown, grey "»" while waiting and white
/// once it skips to the end card). Shape-only ZNCC at multiple sizes and stroke widths,
/// either polarity, on a clean patch so text and video detail do not match.
pub fn find_fast_forward(img: &RgbImage) -> Option<(i32, i32, f32)> {
    AdFrame::new(img).run_normalized(find_fast_forward_raw)
}

pub(super) fn find_fast_forward_raw(img: &RgbImage) -> Option<(i32, i32, f32)> {
    let w = img.width as i32;
    let h = img.height as i32;
    if w < 60 || h < 60 {
        return None;
    }
    let scale = (w as f32 / 540.0).max(0.5);
    let ymax = ((h as f32 * 0.12) as i32).min(h);
    let lum: Vec<f32> = (0..ymax * w)
        .map(|i| img.lum((i % w) as u32, (i / w) as u32))
        .collect();
    let edge = (w as f32 * 0.02).round() as i32;
    let x_lo = (w as f32 * 0.7) as i32;
    let seg = |px: f32, py: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)| -> f32 {
        let (dx, dy) = (bx - ax, by - ay);
        let k = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        ((px - ax - k * dx).powi(2) + (py - ay - k * dy).powi(2)).sqrt()
    };
    let mut best: Option<(i32, i32, f32)> = None;
    let (s_min, s_max) = ((10.0 * scale).round() as i32, (22.0 * scale).round() as i32);
    for s in s_min..=s_max {
        for th in [0.14f32, 0.20] {
            // Patch: (s + 2m) square with the s x s glyph centred.
            let m = (s / 3).max(2);
            let p = s + 2 * m;
            let mut t = vec![0.0f32; (p * p) as usize];
            for y in 0..s {
                for x in 0..s {
                    let fx = (x as f32 + 0.5) / s as f32;
                    let fy = (y as f32 + 0.5) / s as f32;
                    let on = [0.0f32, 0.47].iter().any(|&ox| {
                        let tip = (ox + 0.46, 0.5);
                        seg(fx, fy, (ox + 0.08, 0.14), tip) <= th / 2.0
                            || seg(fx, fy, (ox + 0.08, 0.86), tip) <= th / 2.0
                    });
                    if on {
                        t[((m + y) * p + m + x) as usize] = 1.0;
                    }
                }
            }
            let n = t.len() as f32;
            let mt = t.iter().sum::<f32>() / n;
            let dt: Vec<f32> = t.iter().map(|v| v - mt).collect();
            let nt = dt.iter().map(|v| v * v).sum::<f32>().sqrt();
            if nt < 1e-6 {
                continue;
            }
            for y0 in 0..(ymax - p).max(0) {
                for x0 in x_lo.max(edge - m)..(w - edge - m - s + 1) {
                    let (mut sum, mut sum2, mut cross) = (0.0f32, 0.0f32, 0.0f32);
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
                    if var < 1e-3 {
                        continue;
                    }
                    let score = (cross / (var.sqrt() * nt)).abs();
                    if score < FAST_FORWARD_MIN_SCORE || best.is_some_and(|b| score <= b.2) {
                        continue;
                    }
                    let (mut gs, mut gn, mut bs, mut bs2, mut bn) = (0.0f32, 0.0f32, 0.0, 0.0, 0.0);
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
                    best = Some((x0 + m + s / 2, y0 + m + s / 2, score));
                }
            }
        }
    }
    best
}

/// Whether the skip pill found by [`find_fast_forward`] at `(x, y)` (original frame pixels)
/// is ready to tap: its "»" turns from grey (luma ~190) to white (luma >= 230) once the
/// countdown ends; taps before that do nothing.
pub fn fast_forward_ready(img: &RgbImage, x: i32, y: i32) -> bool {
    let r = ((img.width as f32 * 0.02).round() as i32).max(3);
    let mut max = 0.0f32;
    for yy in (y - r).max(0)..(y + r + 1).min(img.height as i32) {
        for xx in (x - r).max(0)..(x + r + 1).min(img.width as i32) {
            max = max.max(img.lum(xx as u32, yy as u32));
        }
    }
    max >= FAST_FORWARD_READY_MIN_LUM
}

/// [`Detector`] wrapper around [`find_fast_forward`].
#[derive(Debug, Clone, Copy, Default)]
pub struct FastForwardDetector;

impl Detector for FastForwardDetector {
    fn id(&self) -> &'static str {
        "fast_forward"
    }

    fn detect(&self, img: &RgbImage) -> Option<Candidate> {
        self.detect_in_frame(&AdFrame::new(img))
    }

    fn detect_in_frame(&self, frame: &AdFrame<'_>) -> Option<Candidate> {
        frame
            .run_normalized(find_fast_forward_raw)
            .map(|(x, y, score)| Candidate {
                x,
                y,
                score,
                kind: DetectorKind::FastForward,
                detector_id: self.id(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::fixtures::{draw_fast_forward, noisy, WHITE};

    #[test]
    fn finds_fast_forward_and_distinguishes_counting_vs_ready() {
        let mut counting = RgbImage::new(540, 960, (25, 25, 25));
        draw_fast_forward(&mut counting, 483, 60, 16, (180, 180, 180));
        let hit = find_fast_forward(&counting);
        assert!(
            hit.is_some_and(|(x, y, _)| (x - 483).abs() <= 3 && (y - 60).abs() <= 3),
            "{hit:?}"
        );
        let (x, y, _) = hit.unwrap_or_else(|| unreachable!());
        assert!(!fast_forward_ready(&counting, x, y));

        let mut ready = RgbImage::new(540, 960, (25, 25, 25));
        draw_fast_forward(&mut ready, 483, 60, 16, (250, 250, 250));
        let hit = find_fast_forward(&ready);
        assert!(
            hit.is_some_and(|(x, y, _)| (x - 483).abs() <= 3 && (y - 60).abs() <= 3),
            "{hit:?}"
        );
        let (x, y, _) = hit.unwrap_or_else(|| unreachable!());
        assert!(fast_forward_ready(&ready, x, y));
    }

    #[test]
    fn ignores_plain_and_textured_frames() {
        for img in [RgbImage::new(540, 960, WHITE), noisy(540, 960, 3)] {
            assert_eq!(find_fast_forward(&img), None);
        }
        assert_eq!(find_fast_forward(&RgbImage::new(59, 200, WHITE)), None);
    }
}
