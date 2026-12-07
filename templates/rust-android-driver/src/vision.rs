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
        // Real controls sit inside the screen; text cut by the screen edge can look like ▶|.
        // Keep the glyph at least 2% of the width from both edges.
        let edge = (w as f32 * 0.02).round() as i32;
        let (x_min, x_max) = (edge - o, w - edge - o - s);
        for &(cx0, cx1) in &corners {
            for y0 in 0..(ymax - p).max(0) {
                for x0 in cx0.max(x_min)..(cx1 - p).max(cx0).min(x_max + 1) {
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
                    if bsd > 0.35 * contrast {
                        continue;
                    }
                    best = Some((x0 + s, y0 + s, score));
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

/// Square-tile board grid measured directly from the frame's own page and container colours
/// (no fixed luminance/theme cut-offs). Coordinates are in frame pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasuredGrid {
    /// Inner tile-area bounding box `[x0, x1) x [y0, y1)`.
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub cols: usize,
    pub rows: usize,
    pub pitch_x: f32,
    pub pitch_y: f32,
    /// Mean gap-to-interior frame contrast in `[0.0, 1.0]`.
    pub confidence: f32,
}

impl MeasuredGrid {
    /// Centre pixel `(x, y)` of cell `(row, col)` (0-based from top-left).
    pub fn cell_center(&self, row: usize, col: usize) -> (i32, i32) {
        let cx = self.x0 as f32 + (col as f32 + 0.5) * self.pitch_x;
        let cy = self.y0 as f32 + (row as f32 + 0.5) * self.pitch_y;
        (cx.round() as i32, cy.round() as i32)
    }
}

fn rgb_f(rgb: (u8, u8, u8)) -> (f32, f32, f32) {
    (rgb.0 as f32, rgb.1 as f32, rgb.2 as f32)
}

fn rgb_dist(a: (f32, f32, f32), b: (f32, f32, f32)) -> f32 {
    let dr = a.0 - b.0;
    let dg = a.1 - b.1;
    let db = a.2 - b.2;
    (dr * dr + dg * dg + db * db).sqrt()
}

fn percentile(vals: &mut [f32], frac: f32) -> f32 {
    if vals.is_empty() {
        return 0.0;
    }
    vals.sort_by(|a, b| a.total_cmp(b));
    let idx = ((vals.len() - 1) as f32 * frac.clamp(0.0, 1.0)).round() as usize;
    vals[idx]
}

/// Measures a square-tile board grid (2..=10 columns by 2..=10 rows, square or non-square)
/// without fixed theme or luminance thresholds:
/// 1. Sample the page colour and noise per row from the left/right screen edges to locate
///    the centred board container.
/// 2. Sample the container/frame colour mode and spread just inside the block's sides;
///    frame strips mark the true inner bounds.
/// 3. Fit columns and rows separately (N = 2..=10), tied by square tiles (`pitch_y ≈ pitch_x`)
///    and bottom-anchored rows; choose the largest N whose predicted gaps sit on frame lines
///    while tile interiors stay non-frame.
/// 4. Return `None` ("not confident") rather than guess on non-board or ambiguous screens.
pub fn measure_grid(img: &RgbImage) -> Option<MeasuredGrid> {
    let w = img.width as i32;
    let h = img.height as i32;
    if w < 120 || h < 120 {
        return None;
    }

    // 1. Per-row edge-sampled page colour & noise -> find centred board block.
    let edge_w = ((w as f32 * 0.025).round() as i32).clamp(3, 24);
    let band_y0 = (h as f32 * 0.10).round() as i32;
    let band_y1 = (h as f32 * 0.96).round() as i32;
    let mut row_spans: Vec<Option<(i32, i32)>> = vec![None; h as usize];
    let (mut rs, mut gs, mut bs, mut ds) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());

    for y in band_y0..band_y1 {
        rs.clear();
        gs.clear();
        bs.clear();
        for x in (0..edge_w).chain((w - edge_w)..w) {
            let (r, g, b) = img.pixel(x as u32, y as u32);
            rs.push(r as f32);
            gs.push(g as f32);
            bs.push(b as f32);
        }
        let page = (
            percentile(&mut rs, 0.5),
            percentile(&mut gs, 0.5),
            percentile(&mut bs, 0.5),
        );
        ds.clear();
        for x in (0..edge_w).chain((w - edge_w)..w) {
            ds.push(rgb_dist(rgb_f(img.pixel(x as u32, y as u32)), page));
        }
        let noise = percentile(&mut ds, 0.9);
        let diff_tol = (noise * 3.0).max(18.0);
        let differs = |x: i32| rgb_dist(rgb_f(img.pixel(x as u32, y as u32)), page) > diff_tol;

        let mut lx = None;
        let mut run = 0;
        for x in edge_w..(w - edge_w) {
            if differs(x) {
                run += 1;
                if run == 3 {
                    lx = Some(x - 2);
                    break;
                }
            } else {
                run = 0;
            }
        }
        let mut rx = None;
        run = 0;
        for x in (edge_w..(w - edge_w)).rev() {
            if differs(x) {
                run += 1;
                if run == 3 {
                    rx = Some(x + 3);
                    break;
                }
            } else {
                run = 0;
            }
        }
        if let (Some(l), Some(r)) = (lx, rx) {
            let span_w = r - l;
            let center_err = ((l + r) as f32 * 0.5 - w as f32 * 0.5).abs();
            if span_w >= (w as f32 * 0.45) as i32 && center_err <= w as f32 * 0.12 {
                row_spans[y as usize] = Some((l, r));
            }
        }
    }

    // Longest contiguous vertical run of board-like rows.
    let (mut best_run, mut cur_start) = ((0i32, 0i32), None);
    for y in band_y0..=band_y1 {
        let active = y < band_y1 && row_spans[y as usize].is_some();
        match (active, cur_start) {
            (true, None) => cur_start = Some(y),
            (false, Some(s)) => {
                if y - s > best_run.1 - best_run.0 {
                    best_run = (s, y);
                }
                cur_start = None;
            }
            _ => {}
        }
    }
    let (block_y0, block_y1) = best_run;
    if block_y1 - block_y0 < (w as f32 * 0.25) as i32 {
        return None;
    }

    let mid_y0 = block_y0 + (block_y1 - block_y0) / 5;
    let mid_y1 = block_y1 - (block_y1 - block_y0) / 5;
    let mut lefts: Vec<f32> = (mid_y0..mid_y1)
        .filter_map(|y| row_spans[y as usize].map(|(l, _)| l as f32))
        .collect();
    let mut rights: Vec<f32> = (mid_y0..mid_y1)
        .filter_map(|y| row_spans[y as usize].map(|(_, r)| r as f32))
        .collect();
    let block_x0 = percentile(&mut lefts, 0.5).round() as i32;
    let block_x1 = percentile(&mut rights, 0.5).round() as i32;
    let block_w = block_x1 - block_x0;
    if block_w < 60 {
        return None;
    }

    // 2. Frame colour mode and spread just inside the block's left and right sides.
    let side_w = ((block_w as f32 * 0.025).round() as i32).clamp(2, 10);
    let mut side_pixels: Vec<(f32, f32, f32)> = Vec::new();
    let mut hist: std::collections::HashMap<(u8, u8, u8), usize> = std::collections::HashMap::new();
    let y_trim = ((block_y1 - block_y0) / 10).max(1);
    for y in (block_y0 + y_trim)..(block_y1 - y_trim) {
        for x in (block_x0 + 1..(block_x0 + 1 + side_w).min(block_x1))
            .chain((block_x1 - 1 - side_w).max(block_x0)..block_x1 - 1)
        {
            let rgb = img.pixel(x as u32, y as u32);
            *hist
                .entry((rgb.0 >> 3, rgb.1 >> 3, rgb.2 >> 3))
                .or_insert(0) += 1;
            side_pixels.push(rgb_f(rgb));
        }
    }
    let (&mode_bin, _) = hist.iter().max_by_key(|&(_, c)| c)?;
    let bin_center = (
        mode_bin.0 as f32 * 8.0 + 4.0,
        mode_bin.1 as f32 * 8.0 + 4.0,
        mode_bin.2 as f32 * 8.0 + 4.0,
    );
    let (mut fr, mut fg, mut fb, mut fn_cnt) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for &p in &side_pixels {
        if rgb_dist(p, bin_center) <= 24.0 {
            fr += p.0;
            fg += p.1;
            fb += p.2;
            fn_cnt += 1.0;
        }
    }
    if fn_cnt < 4.0 {
        return None;
    }
    let frame_rgb = (fr / fn_cnt, fg / fn_cnt, fb / fn_cnt);
    let mut spreads: Vec<f32> = side_pixels
        .iter()
        .map(|&p| rgb_dist(p, frame_rgb))
        .filter(|&d| d <= 40.0)
        .collect();
    let frame_spread = percentile(&mut spreads, 0.9);
    let frame_tol = (frame_spread * 2.5).clamp(16.0, 48.0);
    let is_frame =
        |x: i32, y: i32| rgb_dist(rgb_f(img.pixel(x as u32, y as u32)), frame_rgb) <= frame_tol;

    // Trim outer frame border on left, right, top, bottom to locate the inner tile area.
    let inset_x = ((block_w as f32 * 0.04).round() as i32).max(2);
    let inset_y = (((block_y1 - block_y0) as f32 * 0.04).round() as i32).max(2);
    let row_frame_frac = |y: i32, x0: i32, x1: i32| -> f32 {
        let len = (x1 - x0).max(1);
        let hits = (x0..x1).filter(|&x| is_frame(x, y)).count();
        hits as f32 / len as f32
    };
    let col_frame_frac = |x: i32, y0: i32, y1: i32| -> f32 {
        let len = (y1 - y0).max(1);
        let hits = (y0..y1).filter(|&y| is_frame(x, y)).count();
        hits as f32 / len as f32
    };

    let ix0 = (block_x0..block_x1)
        .find(|&x| col_frame_frac(x, block_y0 + inset_y, block_y1 - inset_y) < 0.65)?;
    let ix1 = ((block_x0..block_x1)
        .rev()
        .find(|&x| col_frame_frac(x, block_y0 + inset_y, block_y1 - inset_y) < 0.65)?)
        + 1;
    let iy1 = ((block_y0..block_y1)
        .rev()
        .find(|&y| row_frame_frac(y, block_x0 + inset_x, block_x1 - inset_x) < 0.65)?)
        + 1;
    let iy0 = (block_y0..iy1)
        .find(|&y| row_frame_frac(y, block_x0 + inset_x, block_x1 - inset_x) < 0.65)?;

    let inner_w = ix1 - ix0;
    let inner_h = iy1 - iy0;
    if inner_w < 40 || inner_h < 40 {
        return None;
    }

    // Precompute frame-ness profiles across the inner tile area.
    let col_prof: Vec<f32> = (ix0..ix1).map(|x| col_frame_frac(x, iy0, iy1)).collect();
    let row_prof: Vec<f32> = (iy0..iy1).map(|y| row_frame_frac(y, ix0, ix1)).collect();

    // Scores an axis split into `n` cells across `prof[start..end]`.
    let score_axis = |prof: &[f32], start: usize, end: usize, n: usize| -> Option<f32> {
        let len = end.saturating_sub(start);
        if n < 2 || len < n * 12 {
            return None;
        }
        let pitch = len as f32 / n as f32;
        let gap_rad = ((pitch * 0.06).round() as isize).max(2);
        let (mut min_gap, mut sum_gap) = (1.0f32, 0.0f32);
        for k in 1..n {
            let center = start as isize + (k as f32 * pitch).round() as isize;
            let lo = (center - gap_rad).max(start as isize) as usize;
            let hi = (center + gap_rad + 1).min(end as isize) as usize;
            let g = prof[lo..hi].iter().copied().fold(0.0f32, f32::max);
            min_gap = min_gap.min(g);
            sum_gap += g;
        }
        let mean_gap = sum_gap / (n - 1) as f32;
        if min_gap < 0.45 || mean_gap < 0.55 {
            return None;
        }
        let (mut max_int, mut sum_int) = (0.0f32, 0.0f32);
        for k in 0..n {
            let lo = start + ((k as f32 + 0.25) * pitch).round() as usize;
            let hi = (start + ((k as f32 + 0.75) * pitch).round() as usize).min(end);
            if hi <= lo {
                return None;
            }
            let m = prof[lo..hi].iter().sum::<f32>() / (hi - lo) as f32;
            max_int = max_int.max(m);
            sum_int += m;
        }
        let mean_int = sum_int / n as f32;
        let contrast = mean_gap - mean_int;
        if max_int > 0.35 || mean_int > 0.25 || contrast < 0.35 {
            return None;
        }
        Some(contrast)
    };

    // 3. Fit columns and rows (2..=10 each), tied by square tiles and bottom-anchored rows.
    let mut best: Option<MeasuredGrid> = None;
    for cols in 2..=10usize {
        let Some(cx) = score_axis(&col_prof, 0, col_prof.len(), cols) else {
            continue;
        };
        let pitch_x = inner_w as f32 / cols as f32;
        for rows in 2..=10usize {
            let full_pitch_y = inner_h as f32 / rows as f32;
            let (row_start, grid_y0, pitch_y) = if (full_pitch_y - pitch_x).abs() <= 0.14 * pitch_x
            {
                (0usize, iy0, full_pitch_y)
            } else {
                // Bottom-anchored: tolerate a header inside the top of the container.
                let anchored_h = (rows as f32 * pitch_x).round() as i32;
                if anchored_h > inner_h || anchored_h < 24 {
                    continue;
                }
                let start = (inner_h - anchored_h) as usize;
                // Top edge of the bottom-anchored grid must sit on a frame strip.
                let top_strip = (start.saturating_sub(3)..=(start + 3).min(row_prof.len() - 1))
                    .map(|i| row_prof[i])
                    .fold(0.0f32, f32::max);
                if top_strip < 0.45 {
                    continue;
                }
                (start, iy1 - anchored_h, pitch_x)
            };
            let Some(cy) = score_axis(&row_prof, row_start, row_prof.len(), rows) else {
                continue;
            };
            let conf = 0.5 * (cx + cy);
            let candidate = MeasuredGrid {
                x0: ix0,
                y0: grid_y0,
                x1: ix1,
                y1: iy1,
                cols,
                rows,
                pitch_x,
                pitch_y,
                confidence: conf,
            };
            let better = best.as_ref().is_none_or(|b| {
                (cols + rows, (conf * 1000.0) as i32)
                    > (b.cols + b.rows, (b.confidence * 1000.0) as i32)
            });
            if better {
                best = Some(candidate);
            }
        }
    }
    best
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

    fn draw_board(
        size: (u32, u32),
        grid: (usize, usize),
        colors: [(u8, u8, u8); 3],
        top_header_px: u32,
    ) -> RgbImage {
        let (w, h) = size;
        let (cols, rows) = grid;
        let [page, frame, tile] = colors;
        let mut img = RgbImage::new(w, h, page);
        let border = (w as f32 * 0.025).round() as u32;
        let gap = (w as f32 * 0.012).round().max(3.0) as u32;
        let inner_w = (w as f32 * 0.80).round() as u32;
        let cell = (inner_w - gap * (cols as u32 - 1)) / cols as u32;
        let grid_w = cell * cols as u32 + gap * (cols as u32 - 1);
        let grid_h = cell * rows as u32 + gap * (rows as u32 - 1);
        let bx0 = (w - (grid_w + 2 * border)) / 2;
        let bx1 = bx0 + grid_w + 2 * border;
        let by1 = (h as f32 * 0.86).round() as u32;
        let by0 = by1 - grid_h - 2 * border - top_header_px;

        for y in by0..by1 {
            for x in bx0..bx1 {
                img.set_pixel(x, y, frame);
            }
        }
        let gx0 = bx0 + border;
        let gy0 = by1 - border - grid_h;
        for r in 0..rows as u32 {
            for c in 0..cols as u32 {
                let tx0 = gx0 + c * (cell + gap);
                let ty0 = gy0 + r * (cell + gap);
                for y in ty0..ty0 + cell {
                    for x in tx0..tx0 + cell {
                        img.set_pixel(x, y, tile);
                    }
                }
            }
        }
        img
    }

    #[test]
    fn measure_grid_handles_themes_tall_phones_and_non_square_boards() {
        // Maroon/purple theme on a 20:9 phone (previously misread by fixed luminance thresholds).
        let maroon_3x3 = draw_board(
            (540, 1200),
            (3, 3),
            [(62, 22, 48), (110, 38, 72), (215, 185, 225)],
            0,
        );
        let g = measure_grid(&maroon_3x3).expect("3x3 maroon board should measure");
        assert_eq!((g.cols, g.rows), (3, 3), "{g:?}");
        assert!(g.confidence >= 0.6, "{g:?}");

        // Non-square 6x7 and 7x8 boards, plus 8x8 at 720x1600.
        for &(w, h, cols, rows) in &[
            (540, 1200, 5, 5),
            (540, 1200, 6, 7),
            (720, 1440, 7, 8),
            (720, 1600, 8, 8),
        ] {
            let img = draw_board(
                (w, h),
                (cols, rows),
                [(240, 235, 225), (85, 115, 145), (250, 248, 240)],
                0,
            );
            let measured = measure_grid(&img)
                .unwrap_or_else(|| panic!("{cols}x{rows} at {w}x{h} should measure"));
            assert_eq!((measured.cols, measured.rows), (cols, rows), "{measured:?}");
        }

        // Bottom-anchored rows with a header strip inside the top of the container.
        let with_header = draw_board(
            (540, 1200),
            (4, 4),
            [(40, 40, 50), (90, 95, 110), (235, 230, 215)],
            48,
        );
        let g = measure_grid(&with_header).expect("headered 4x4 should measure");
        assert_eq!((g.cols, g.rows), (4, 4), "{g:?}");
    }

    #[test]
    fn measure_grid_returns_none_on_non_board_screens() {
        assert_eq!(measure_grid(&RgbImage::new(540, 960, WHITE)), None);
        assert_eq!(measure_grid(&noisy(540, 960, 7)), None);

        // Solid centred modal popup (no internal grid lines) -> None.
        let mut modal = RgbImage::new(540, 1200, (50, 50, 60));
        for y in 300..850 {
            for x in 60..480 {
                modal.set_pixel(x, y, (235, 235, 235));
            }
        }
        assert_eq!(measure_grid(&modal), None);
    }
}
