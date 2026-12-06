//! Game-agnostic ad-control detectors on a plain RGB frame (decode PNGs in the bot with
//! the `png` crate or similar). All three search only the top corners, scale with the
//! frame width (tuned at 540 px) and return `(x, y, score)` in frame pixels.
//!
//! Thresholds were measured on real AppLovin/AdMob/Unity frames. Every new ad frame the
//! bot captures (positive or negative) belongs in the bot's own fixture tests.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbImage {
    pub width: u32,
    pub height: u32,
    /// Row-major RGB, 3 bytes per pixel.
    pub data: Vec<u8>,
}

impl RgbImage {
    pub fn new(width: u32, height: u32, fill: (u8, u8, u8)) -> Self {
        let mut data = Vec::with_capacity((width * height * 3) as usize);
        for _ in 0..width * height {
            data.extend_from_slice(&[fill.0, fill.1, fill.2]);
        }
        Self {
            width,
            height,
            data,
        }
    }

    pub fn pixel(&self, x: u32, y: u32) -> (u8, u8, u8) {
        let idx = ((y * self.width + x) * 3) as usize;
        (self.data[idx], self.data[idx + 1], self.data[idx + 2])
    }

    pub fn set_pixel(&mut self, x: u32, y: u32, rgb: (u8, u8, u8)) {
        if x < self.width && y < self.height {
            let idx = ((y * self.width + x) * 3) as usize;
            self.data[idx..idx + 3].copy_from_slice(&[rgb.0, rgb.1, rgb.2]);
        }
    }

    pub fn lum(&self, x: u32, y: u32) -> f32 {
        let (r, g, b) = self.pixel(x, y);
        0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32
    }
}

/// Minimum score for an ad close "X". Real buttons score ~180; game screens score 0.
pub const CLOSE_X_MIN_SCORE: f32 = 60.0;
/// Minimum normalised correlation for the skip glyph. Real skip icons score 0.82-0.93;
/// game screens and other ad frames stay at or below ~0.55.
pub const SKIP_GLYPH_MIN_SCORE: f32 = 0.72;
/// Real skip discs score 27 (dark) to 60 (light); game screens stay at or below ~16.
pub const CORNER_DISC_MIN_SCORE: f32 = 22.0;

/// Finds a close "X" in the top corners: two thin diagonal strokes whose colour differs
/// sharply from the pixels on the horizontal/vertical axes.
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

/// Finds a "skip to end" glyph (right-pointing triangle followed by a bar, ▶|) in the top
/// corners. Shape-only (zero-mean normalised correlation), so contrast level does not
/// matter: it works over light, dark or moving video and on near-black-on-black icons.
/// The glyph must be brighter than its immediate surround (white on a grey disc, grey on
/// black); add an inverted template if a game's ads draw dark glyphs.
pub fn find_skip_glyph(img: &RgbImage) -> Option<(i32, i32, f32)> {
    let w = img.width as i32;
    let h = img.height as i32;
    if w < 60 || h < 60 {
        return None;
    }
    let scale = (w as f32 / 540.0).max(0.5);
    let ymax = ((h as f32 * 0.1) as i32).min(h);
    let lum: Vec<f32> = (0..ymax * w)
        .map(|i| img.lum((i % w) as u32, (i / w) as u32))
        .collect();
    let corners = [(0, (w as f32 * 0.2) as i32), ((w as f32 * 0.8) as i32, w)];
    let mut best: Option<(i32, i32, f32)> = None;
    let (s_min, s_max) = ((7.0 * scale).round() as i32, (16.0 * scale).round() as i32);
    for s in s_min..=s_max {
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
        for &(cx0, cx1) in &corners {
            for y0 in 0..(ymax - p).max(0) {
                for x0 in cx0..(cx1 - p).max(cx0) {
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
                    if best.is_none_or(|b| score > b.2) {
                        best = Some((x0 + s, y0 + s, score));
                    }
                }
            }
        }
    }
    best.filter(|b| b.2 >= SKIP_GLYPH_MIN_SCORE)
}

/// Finds a small round control in the top corners (skip or close), including faded ones
/// such as a light-grey disc on a white end card: a uniform disc, a uniform but different
/// surround, and a contrasting glyph inside. Pill-shaped chips ("▶| Open Store") fail the
/// uniform-surround test, which keeps the detector off store-redirect traps.
pub fn find_corner_disc_button(img: &RgbImage) -> Option<(i32, i32, f32)> {
    let w = img.width as i32;
    let h = img.height as i32;
    if w < 60 || h < 60 {
        return None;
    }
    let scale = (w as f32 / 540.0).max(0.5);
    let ymax = (h as f32 * 0.14) as i32;
    let lum = |x: i32, y: i32| img.lum(x.clamp(0, w - 1) as u32, y.clamp(0, h - 1) as u32);
    let ring = |cx: i32, cy: i32, r0: f32, r1: f32| -> (f32, f32) {
        let mut vals = [0.0f32; 96];
        for (k, r) in [r0, (r0 + r1) / 2.0, r1].into_iter().enumerate() {
            for i in 0..32 {
                let a = std::f32::consts::TAU * i as f32 / 32.0;
                let x = (cx as f32 + r * a.cos()).round() as i32;
                let y = (cy as f32 + r * a.sin()).round() as i32;
                vals[k * 32 + i] = lum(x, y);
            }
        }
        let m = vals.iter().sum::<f32>() / vals.len() as f32;
        let sd = (vals.iter().map(|v| (v - m).powi(2)).sum::<f32>() / vals.len() as f32).sqrt();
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

#[cfg(test)]
pub(crate) mod fixtures {
    use super::RgbImage;

    pub const WHITE: (u8, u8, u8) = (255, 255, 255);

    /// Thin dark "X" of half-size `r` centred at (cx, cy).
    pub fn draw_x(img: &mut RgbImage, cx: i32, cy: i32, r: i32) {
        for d in -r..=r {
            for t in 0..2 {
                img.set_pixel((cx + d + t) as u32, (cy + d) as u32, (30, 30, 30));
                img.set_pixel((cx + d + t) as u32, (cy - d) as u32, (30, 30, 30));
            }
        }
    }

    /// "▶|" glyph of size `s` with its box centred at (cx, cy).
    pub fn draw_skip(img: &mut RgbImage, cx: i32, cy: i32, s: i32, ink: (u8, u8, u8)) {
        for y in 0..s {
            for x in 0..s {
                let fx = (x as f32 + 0.5) / s as f32;
                let fy = (y as f32 + 0.5) / s as f32;
                let tri = fx <= 0.62 && (fy - 0.5).abs() <= 0.5 * (1.0 - fx / 0.62);
                let bar = (0.74..=0.92).contains(&fx);
                if tri || bar {
                    img.set_pixel((cx - s / 2 + x) as u32, (cy - s / 2 + y) as u32, ink);
                }
            }
        }
    }

    /// Light-grey disc of radius `r` with a dark glyph inside (faded skip control).
    pub fn draw_disc(img: &mut RgbImage, cx: i32, cy: i32, r: i32) {
        for y in -r..=r {
            for x in -r..=r {
                if x * x + y * y <= r * r {
                    img.set_pixel((cx + x) as u32, (cy + y) as u32, (200, 200, 200));
                }
            }
        }
        draw_skip(img, cx, cy, r * 2 / 3, (40, 40, 40));
    }

    /// Deterministic busy texture (stands in for game art) in the top band.
    pub fn noisy(w: u32, h: u32, seed: u64) -> RgbImage {
        let mut rng = crate::humanizer::SeededRng::new(seed);
        let mut img = RgbImage::new(w, h, (90, 120, 160));
        for y in 0..h / 6 {
            for x in 0..w {
                let v = rng.range_u64(60, 200) as u8;
                img.set_pixel(x, y, (v, v / 2 + 40, 255 - v));
            }
        }
        img
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    fn near(found: Option<(i32, i32, f32)>, x: i32, y: i32, tol: i32) -> bool {
        found.is_some_and(|(fx, fy, _)| (fx - x).abs() <= tol && (fy - y).abs() <= tol)
    }

    #[test]
    fn detectors_ignore_plain_and_textured_frames() {
        for img in [RgbImage::new(540, 960, WHITE), noisy(540, 960, 3)] {
            assert_eq!(find_close_x(&img), None);
            assert_eq!(find_skip_glyph(&img), None);
            assert_eq!(find_corner_disc_button(&img), None);
        }
    }

    #[test]
    fn finds_close_x_in_top_right() {
        let mut img = RgbImage::new(540, 960, WHITE);
        draw_x(&mut img, 500, 50, 10);
        assert!(
            near(find_close_x(&img), 500, 50, 2),
            "{:?}",
            find_close_x(&img)
        );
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
    fn finds_faded_corner_disc() {
        let mut img = RgbImage::new(540, 960, WHITE);
        draw_disc(&mut img, 60, 60, 15);
        let found = find_corner_disc_button(&img);
        assert!(near(found, 60, 60, 3), "{found:?}");
    }
}
