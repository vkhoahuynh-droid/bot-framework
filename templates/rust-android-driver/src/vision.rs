//! Frame vision helpers on a plain [`RgbImage`] (decode PNGs in the bot with the `png`
//! crate or similar).
//!
//! The ad-control detectors (`find_close_x`, `find_skip_glyph`, `find_corner_disc_button`,
//! the pluggable [`DetectorPipeline`]) and [`RgbImage`] itself live in the `bot-ad-closer`
//! crate and are re-exported here unchanged, so `vision::find_close_x` etc. keep working.
//! [`fixtures`] holds the synthetic drawing helpers for tests. Game-agnostic board
//! measurement ([`measure_grid`]) stays in this module.

pub use bot_ad_closer::image::fixtures;
pub use bot_ad_closer::{
    find_close_x, find_corner_disc_button, find_skip_glyph, Candidate, CloseXDetector,
    CornerDiscDetector, Detector, DetectorKind, DetectorPipeline, ExclusionZone, RgbImage,
    SkipGlyphDetector, CLOSE_X_MIN_SCORE, CORNER_DISC_MIN_SCORE, SKIP_GLYPH_MIN_SCORE,
};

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
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn ad_detectors_are_re_exported_from_bot_ad_closer() {
        let mut img = RgbImage::new(540, 960, WHITE);
        draw_x(&mut img, 500, 50, 10);
        assert!(
            find_close_x(&img).is_some_and(|(x, y, _)| (x - 500).abs() <= 2 && (y - 50).abs() <= 2)
        );
        assert_eq!(find_skip_glyph(&noisy(540, 960, 3)), None);
        assert_eq!(
            find_corner_disc_button(&RgbImage::new(540, 960, WHITE)),
            None
        );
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
