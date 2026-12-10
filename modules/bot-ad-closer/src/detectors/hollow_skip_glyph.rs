//! Outlined/hollow skip glyph ("▷|") detector for AdMob video ads.

use super::{AdFrame, Candidate, Detector, DetectorKind};
use crate::image::RgbImage;

/// Minimum normalised correlation for an outlined/hollow skip glyph ("▷|").
/// Measured: AdMob hollow ▷| scores ~0.75; 30 negative fixtures (including filled
/// "▶| Open Store" chips) all reject below this threshold.
pub const HOLLOW_SKIP_GLYPH_MIN_SCORE: f32 = 0.65;

/// Finds an outlined/hollow "skip" glyph (`▷|`) on a translucent dark disc in the top
/// corners (e.g. AdMob video ads). Shape-only ZNCC over a tight circular patch mask so
/// busy video outside the disc cannot pollute the background, plus an explicit
/// hollow-interior check so filled `▶|` chips (such as `"▶| Open Store"`) never match.
pub fn find_hollow_skip_glyph(img: &RgbImage) -> Option<(i32, i32, f32)> {
    AdFrame::new(img).run_normalized(find_hollow_skip_glyph_raw)
}

pub(super) fn find_hollow_skip_glyph_raw(img: &RgbImage) -> Option<(i32, i32, f32)> {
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
    let corners = [(0, (w as f32 * 0.2) as i32), ((w as f32 * 0.8) as i32, w)];
    let seg = |px: f32, py: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)| -> f32 {
        let (dx, dy) = (bx - ax, by - ay);
        let k = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        ((px - ax - k * dx).powi(2) + (py - ay - k * dy).powi(2)).sqrt()
    };
    let edge = (w as f32 * 0.02).round() as i32;
    let mut best: Option<(i32, i32, f32)> = None;
    let (s_min, s_max) = ((9.0 * scale).round() as i32, (16.0 * scale).round() as i32);
    for s in s_min..=s_max {
        let m = (s / 4).max(2);
        let p = s + 2 * m;
        let center = (p as f32 - 1.0) * 0.5;
        let rad2 = (p as f32 * 0.5).powi(2);
        // Compact list of (dx, dy, is_glyph, is_interior) inside the circular patch mask.
        let mut mask: Vec<(usize, usize, bool, bool)> = Vec::with_capacity((p * p) as usize);
        let half_th = 0.09f32;
        for j in 0..p {
            for i in 0..p {
                let ddx = i as f32 - center;
                let ddy = j as f32 - center;
                if ddx * ddx + ddy * ddy > rad2 {
                    continue;
                }
                let in_box = i >= m && i < m + s && j >= m && j < m + s;
                let (mut is_glyph, mut is_interior) = (false, false);
                if in_box {
                    let fx = ((i - m) as f32 + 0.5) / s as f32;
                    let fy = ((j - m) as f32 + 0.5) / s as f32;
                    let tri_edge = seg(fx, fy, (0.08, 0.08), (0.08, 0.92)) <= half_th
                        || seg(fx, fy, (0.08, 0.08), (0.58, 0.50)) <= half_th
                        || seg(fx, fy, (0.08, 0.92), (0.58, 0.50)) <= half_th;
                    let bar = seg(fx, fy, (0.90, 0.08), (0.90, 0.92)) <= half_th;
                    is_glyph = tri_edge || bar;
                    // Strictly inside the hollow triangle (away from all three strokes).
                    let tri_max_y = 0.42 * (1.0 - (fx - 0.08) / 0.50);
                    is_interior = !is_glyph
                        && (0.20..=0.42).contains(&fx)
                        && (fy - 0.5).abs() <= (tri_max_y - 0.12).max(0.0);
                }
                mask.push((i as usize, j as usize, is_glyph, is_interior));
            }
        }
        let n = mask.len() as f32;
        let gn = mask.iter().filter(|e| e.2).count() as f32;
        if gn < 6.0 || n - gn < 6.0 || !mask.iter().any(|e| e.3) {
            continue;
        }
        let mt = gn / n;
        let dt_on = 1.0 - mt;
        let dt_off = -mt;
        let nt = (gn * dt_on * dt_on + (n - gn) * dt_off * dt_off).sqrt();
        let (x_min, x_max) = (edge - m, w - edge - m - s);
        for &(cx0, cx1) in &corners {
            for y0 in 0..(ymax - p).max(0) {
                for x0 in cx0.max(x_min)..(cx1 - p).max(cx0).min(x_max + 1) {
                    let (mut sum, mut sum2, mut gsum) = (0.0f32, 0.0f32, 0.0f32);
                    for &(i, j, is_glyph, _) in &mask {
                        let a = lum[((y0 + j as i32) * w + x0 + i as i32) as usize];
                        sum += a;
                        sum2 += a * a;
                        if is_glyph {
                            gsum += a;
                        }
                    }
                    let var = sum2 - sum * sum / n;
                    if var < 1e-3 {
                        continue;
                    }
                    // cross = sum(a * (t - mt)) = gsum - mt * sum
                    let cross = gsum - mt * sum;
                    let score = cross / (var.sqrt() * nt);
                    if score < HOLLOW_SKIP_GLYPH_MIN_SCORE || best.is_some_and(|b| score <= b.2) {
                        continue;
                    }
                    // Clean-patch + hollow-interior check.
                    let (mut bs, mut bs2, mut bn) = (0.0f32, 0.0f32, 0.0f32);
                    let (mut isum, mut inum) = (0.0f32, 0.0f32);
                    for &(i, j, is_glyph, is_interior) in &mask {
                        let a = lum[((y0 + j as i32) * w + x0 + i as i32) as usize];
                        if !is_glyph {
                            bs += a;
                            bs2 += a * a;
                            bn += 1.0;
                        }
                        if is_interior {
                            isum += a;
                            inum += 1.0;
                        }
                    }
                    let gm = gsum / gn;
                    let bm = bs / bn;
                    let bsd = (bs2 / bn - bm * bm).max(0.0).sqrt();
                    let contrast = gm - bm;
                    if contrast < 40.0 || bsd > 0.35 * contrast {
                        continue;
                    }
                    // Triangle interior must be dark (background-like), rejecting filled ▶|.
                    let im = isum / inum;
                    if (gm - im) < 0.55 * contrast {
                        continue;
                    }
                    best = Some((x0 + m + s / 2, y0 + m + s / 2, score));
                }
            }
        }
    }
    best
}

/// [`Detector`] wrapper around [`find_hollow_skip_glyph`].
#[derive(Debug, Clone, Copy, Default)]
pub struct HollowSkipGlyphDetector;

impl Detector for HollowSkipGlyphDetector {
    fn id(&self) -> &'static str {
        "hollow_skip_glyph"
    }

    fn detect(&self, img: &RgbImage) -> Option<Candidate> {
        self.detect_in_frame(&AdFrame::new(img))
    }

    fn detect_in_frame(&self, frame: &AdFrame<'_>) -> Option<Candidate> {
        frame
            .run_normalized(find_hollow_skip_glyph_raw)
            .map(|(x, y, score)| Candidate {
                x,
                y,
                score,
                kind: DetectorKind::HollowSkipGlyph,
                detector_id: self.id(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::fixtures::{draw_hollow_skip, draw_skip, noisy, WHITE};

    #[test]
    fn finds_hollow_skip_and_rejects_filled_skip() {
        let mut hollow = RgbImage::new(540, 960, (30, 30, 30));
        draw_hollow_skip(&mut hollow, 40, 60, 14, (240, 240, 240));
        let hit = find_hollow_skip_glyph(&hollow);
        assert!(
            hit.is_some_and(|(x, y, _)| (x - 40).abs() <= 3 && (y - 60).abs() <= 3),
            "{hit:?}"
        );

        // Filled "▶|" must be rejected by the hollow-interior check.
        let mut filled = RgbImage::new(540, 960, (30, 30, 30));
        draw_skip(&mut filled, 40, 60, 14, (240, 240, 240));
        assert_eq!(find_hollow_skip_glyph(&filled), None);
    }

    #[test]
    fn ignores_plain_and_textured_frames() {
        for img in [RgbImage::new(540, 960, WHITE), noisy(540, 960, 3)] {
            assert_eq!(find_hollow_skip_glyph(&img), None);
        }
        assert_eq!(find_hollow_skip_glyph(&RgbImage::new(59, 200, WHITE)), None);
    }
}
