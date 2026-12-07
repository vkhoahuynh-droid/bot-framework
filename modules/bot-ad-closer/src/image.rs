//! Plain row-major RGB frame shared by every detector. Decode PNGs (or any capture format)
//! in the bot and hand the pixels over as an [`RgbImage`].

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
