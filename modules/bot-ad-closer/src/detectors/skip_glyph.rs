//! "Skip to end" glyph (▶|) detector by zero-mean normalised correlation.

use super::{AdFrame, Candidate, Detector, DetectorKind};
use crate::image::RgbImage;

/// Minimum normalised correlation for the skip glyph. Real skip icons score 0.82-0.93;
/// game screens and other ad frames stay at or below ~0.55.
pub const SKIP_GLYPH_MIN_SCORE: f32 = 0.72;

/// Finds a "skip to end" glyph (right-pointing triangle followed by a bar, ▶|) in the top
/// corners. Shape-only (zero-mean normalised correlation), so contrast level does not
/// matter: it works over light, dark or moving video and on near-black-on-black icons.
/// The glyph must be brighter than its immediate surround (white on a grey disc, grey on
/// black); add an inverted template if a game's ads draw dark glyphs.
pub fn find_skip_glyph(img: &RgbImage) -> Option<(i32, i32, f32)> {
    AdFrame::new(img).run_normalized(find_skip_glyph_raw)
}

pub(super) fn find_skip_glyph_raw(img: &RgbImage) -> Option<(i32, i32, f32)> {
    let w = img.width as i32;
    let h = img.height as i32;
    if w < 60 || h < 60 {
        return None;
    }
    let scale = (w as f32 / 540.0).max(0.5);
    let step = (scale.round() as i32).max(1);
    let ymax = ((h as f32 * 0.1) as i32).min(h);
    let lum: Vec<f32> = (0..ymax * w)
        .map(|i| img.lum((i % w) as u32, (i / w) as u32))
        .collect();
    let corners = [(0, (w as f32 * 0.2) as i32), ((w as f32 * 0.8) as i32, w)];
    let mut best: Option<(i32, i32, f32)> = None;
    let (s_min, s_max) = ((7.0 * scale).round() as i32, (16.0 * scale).round() as i32);
    for s in (s_min..=s_max).step_by(step as usize) {
        // Template: 2s x 2s patch with the s x s glyph centred; 1 = glyph, 0 = background.
        let p = 2 * s;
        let o = s / 2;
        let mut t = vec![0.0f32; (p * p) as usize];
        for y in 0..s {
            for x in 0..s {
                let fx = (x as f32 + 0.5) / s as f32;
                let fy = (y as f32 + 0.5) / s as f32;
                let tri = fx <= 0.62 && (fy - 0.5).abs() <= 0.5 * (1.0 - fx / 0.62);
                let bar = (0.74..=0.92).contains(&fx);
                if tri || bar {
                    t[((o + y) * p + o + x) as usize] = 1.0;
                }
            }
        }
        let n = t.len() as f32;
        let mt = t.iter().sum::<f32>() / n;
        let dt: Vec<f32> = t.iter().map(|v| v - mt).collect();
        let nt = dt.iter().map(|v| v * v).sum::<f32>().sqrt();
        // Real controls sit inside the screen; text cut by the screen edge can look like ▶|.
        // Keep the glyph at least 2% of the width from both edges.
        let edge = (w as f32 * 0.02).round() as i32;
        let (x_min, x_max) = (edge - o, w - edge - o - s);
        for &(cx0, cx1) in &corners {
            for y0 in (0..(ymax - p).max(0)).step_by(step as usize) {
                for x0 in (cx0.max(x_min)..(cx1 - p).max(cx0).min(x_max + 1)).step_by(step as usize)
                {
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
                    let score = cross / (var.sqrt() * nt);
                    if score < SKIP_GLYPH_MIN_SCORE || best.is_some_and(|b| score <= b.2) {
                        continue;
                    }
                    // A control sits on a clean patch (disc or plain bar): the background part
                    // of the patch is uniform compared with the glyph's contrast. Strokes of
                    // large banner text have other strokes around them.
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
                    if contrast < 15.0 || bsd > 0.35 * contrast {
                        continue;
                    }
                    best = Some((x0 + s, y0 + s, score));
                }
            }
        }
    }
    best.filter(|b| b.2 >= SKIP_GLYPH_MIN_SCORE)
}

/// [`Detector`] wrapper around [`find_skip_glyph`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SkipGlyphDetector;

impl Detector for SkipGlyphDetector {
    fn id(&self) -> &'static str {
        "skip_glyph"
    }

    fn detect(&self, img: &RgbImage) -> Option<Candidate> {
        self.detect_in_frame(&AdFrame::new(img))
    }

    fn detect_in_frame(&self, frame: &AdFrame<'_>) -> Option<Candidate> {
        frame
            .run_normalized(find_skip_glyph_raw)
            .map(|(x, y, score)| Candidate {
                x,
                y,
                score,
                kind: DetectorKind::SkipGlyph,
                detector_id: self.id(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::fixtures::{draw_skip, noisy, WHITE};

    fn near(found: Option<(i32, i32, f32)>, x: i32, y: i32, tol: i32) -> bool {
        found.is_some_and(|(fx, fy, _)| (fx - x).abs() <= tol && (fy - y).abs() <= tol)
    }

    #[test]
    fn finds_faint_skip_glyph_by_shape_not_contrast() {
        // Near-black on black: only ~30 levels of contrast.
        let mut img = RgbImage::new(540, 960, (10, 10, 10));
        draw_skip(&mut img, 505, 40, 14, (40, 40, 40));
        let found = find_skip_glyph(&img);
        assert!(near(found, 505, 40, 3), "{found:?}");
        // Polarity matters: a darker glyph than its surround is not matched.
        let mut inverted = RgbImage::new(540, 960, WHITE);
        draw_skip(&mut inverted, 505, 40, 14, (225, 225, 225));
        assert_eq!(find_skip_glyph(&inverted), None);
    }

    #[test]
    fn skip_glyph_rejects_edge_clipped_and_banner_text() {
        // Right against the screen edge -> rejected.
        let mut edge_img = RgbImage::new(540, 960, (10, 10, 10));
        draw_skip(&mut edge_img, 534, 40, 12, (240, 240, 240));
        assert_eq!(find_skip_glyph(&edge_img), None);

        // Glyph surrounded by bright banner strokes in the 2s x 2s patch -> rejected.
        let mut banner = RgbImage::new(540, 960, (15, 15, 15));
        draw_skip(&mut banner, 490, 40, 12, (245, 245, 245));
        for y in 28..52 {
            for x in 478..483 {
                banner.set_pixel(x, y, (245, 245, 245));
            }
            for x in 497..502 {
                banner.set_pixel(x, y, (245, 245, 245));
            }
        }
        assert_eq!(find_skip_glyph(&banner), None);
    }

    #[test]
    fn ignores_plain_and_textured_frames() {
        for img in [RgbImage::new(540, 960, WHITE), noisy(540, 960, 3)] {
            assert_eq!(find_skip_glyph(&img), None);
        }
    }
}
