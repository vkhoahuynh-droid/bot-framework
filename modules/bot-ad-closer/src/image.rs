//! Plain row-major RGB frame shared by every detector. Decode PNGs (or any capture format)
//! in the bot and hand the pixels over as an [`RgbImage`].

/// Canonical frame width (in pixels) at which built-in detector kernels and thresholds are tuned.
pub const CANONICAL_WIDTH: u32 = 540;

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

    /// Panics if `(x, y)` is outside the frame (detectors only read in-bounds pixels).
    pub fn pixel(&self, x: u32, y: u32) -> (u8, u8, u8) {
        let idx = ((y * self.width + x) * 3) as usize;
        (self.data[idx], self.data[idx + 1], self.data[idx + 2])
    }

    /// Out-of-bounds writes are ignored, so drawing helpers may overrun the frame.
    pub fn set_pixel(&mut self, x: u32, y: u32, rgb: (u8, u8, u8)) {
        if x < self.width && y < self.height {
            let idx = ((y * self.width + x) * 3) as usize;
            self.data[idx..idx + 3].copy_from_slice(&[rgb.0, rgb.1, rgb.2]);
        }
    }

    /// ITU-R BT.601 luma.
    pub fn lum(&self, x: u32, y: u32) -> f32 {
        let (r, g, b) = self.pixel(x, y);
        0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32
    }

    /// Resize image to `target_w` preserving aspect ratio (bilinear sampling).
    pub fn resize_to_width(&self, target_w: u32) -> RgbImage {
        if self.width == 0 || self.height == 0 || target_w == 0 || self.width == target_w {
            return self.clone();
        }
        let target_h = ((self.height as f64 * target_w as f64) / self.width as f64)
            .round()
            .max(1.0) as u32;
        let mut out = Vec::with_capacity((target_w * target_h * 3) as usize);
        let sx = self.width as f32 / target_w as f32;
        let sy = self.height as f32 / target_h as f32;

        for y in 0..target_h {
            let src_y = ((y as f32 + 0.5) * sy - 0.5).clamp(0.0, (self.height - 1) as f32);
            let y0 = src_y.floor() as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let wy = src_y - y0 as f32;

            for x in 0..target_w {
                let src_x = ((x as f32 + 0.5) * sx - 0.5).clamp(0.0, (self.width - 1) as f32);
                let x0 = src_x.floor() as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let wx = src_x - x0 as f32;

                let p00 = self.pixel(x0, y0);
                let p10 = self.pixel(x1, y0);
                let p01 = self.pixel(x0, y1);
                let p11 = self.pixel(x1, y1);

                let interp = |c00: u8, c10: u8, c01: u8, c11: u8| -> u8 {
                    let top = c00 as f32 * (1.0 - wx) + c10 as f32 * wx;
                    let bot = c01 as f32 * (1.0 - wx) + c11 as f32 * wx;
                    (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8
                };
                out.push(interp(p00.0, p10.0, p01.0, p11.0));
                out.push(interp(p00.1, p10.1, p01.1, p11.1));
                out.push(interp(p00.2, p10.2, p01.2, p11.2));
            }
        }

        RgbImage {
            width: target_w,
            height: target_h,
            data: out,
        }
    }
}

/// Synthetic drawing helpers for tests in this crate and downstream bots: the shapes the
/// detectors were tuned on (thin "X", "▶|" skip glyph, faded corner disc, busy texture).
pub mod fixtures {
    use super::RgbImage;
    use crate::rng::SplitMixRng;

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

    /// Thin ring of radius `r` with an "X" inside (arms reach 0.6 r), both in `ink`
    /// (Mintegral-style end-card close button).
    pub fn draw_ring_x(img: &mut RgbImage, cx: i32, cy: i32, r: i32, ink: (u8, u8, u8)) {
        for i in 0..360 {
            let a = (i as f32).to_radians();
            for d in [-0.5f32, 0.0, 0.5] {
                let rr = r as f32 + d;
                let x = (cx as f32 + rr * a.cos()).round() as i32;
                let y = (cy as f32 + rr * a.sin()).round() as i32;
                if x >= 0 && y >= 0 {
                    img.set_pixel(x as u32, y as u32, ink);
                }
            }
        }
        let arm = (0.6 * r as f32) as i32;
        for d in -arm..=arm {
            for t in 0..2 {
                for (x, y) in [(cx + d + t, cy + d), (cx + d + t, cy - d)] {
                    if x >= 0 && y >= 0 {
                        img.set_pixel(x as u32, y as u32, ink);
                    }
                }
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

    /// Downward chevron ("⌄") of width `s` with its box centred at (cx, cy).
    pub fn draw_chevron(img: &mut RgbImage, cx: i32, cy: i32, s: i32, ink: (u8, u8, u8)) {
        for y in 0..s {
            for x in 0..s {
                let fx = (x as f32 + 0.5) / s as f32;
                let fy = (y as f32 + 0.5) / s as f32;
                if (0.10..=0.90).contains(&fx) {
                    let expected_y = 0.68 - (fx - 0.50).abs() * (0.40 / 0.38);
                    if (fy - expected_y).abs() <= 0.11 {
                        img.set_pixel((cx - s / 2 + x) as u32, (cy - s / 2 + y) as u32, ink);
                    }
                }
            }
        }
    }

    fn point_seg_dist(px: f32, py: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)) -> f32 {
        let (dx, dy) = (bx - ax, by - ay);
        let k = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        ((px - ax - k * dx).powi(2) + (py - ay - k * dy).powi(2)).sqrt()
    }

    /// Double chevron ("»") of size `s` with its box centred at (cx, cy).
    pub fn draw_fast_forward(img: &mut RgbImage, cx: i32, cy: i32, s: i32, ink: (u8, u8, u8)) {
        for y in 0..s {
            for x in 0..s {
                let fx = (x as f32 + 0.5) / s as f32;
                let fy = (y as f32 + 0.5) / s as f32;
                let on = [0.0f32, 0.47].iter().any(|&ox| {
                    let tip = (ox + 0.46, 0.5);
                    point_seg_dist(fx, fy, (ox + 0.08, 0.14), tip) <= 0.08
                        || point_seg_dist(fx, fy, (ox + 0.08, 0.86), tip) <= 0.08
                });
                if on {
                    img.set_pixel((cx - s / 2 + x) as u32, (cy - s / 2 + y) as u32, ink);
                }
            }
        }
    }

    /// Outlined/hollow skip glyph ("▷|") of size `s` with its box centred at (cx, cy).
    pub fn draw_hollow_skip(img: &mut RgbImage, cx: i32, cy: i32, s: i32, ink: (u8, u8, u8)) {
        let half_th = 0.09f32;
        for y in 0..s {
            for x in 0..s {
                let fx = (x as f32 + 0.5) / s as f32;
                let fy = (y as f32 + 0.5) / s as f32;
                let tri_edge = point_seg_dist(fx, fy, (0.08, 0.08), (0.08, 0.92)) <= half_th
                    || point_seg_dist(fx, fy, (0.08, 0.08), (0.58, 0.50)) <= half_th
                    || point_seg_dist(fx, fy, (0.08, 0.92), (0.58, 0.50)) <= half_th;
                let bar = point_seg_dist(fx, fy, (0.90, 0.08), (0.90, 0.92)) <= half_th;
                if tri_edge || bar {
                    img.set_pixel((cx - s / 2 + x) as u32, (cy - s / 2 + y) as u32, ink);
                }
            }
        }
    }

    /// Deterministic busy texture (stands in for game art) in the top band.
    pub fn noisy(w: u32, h: u32, seed: u64) -> RgbImage {
        let mut rng = SplitMixRng::new(seed);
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
