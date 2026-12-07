//! Randomness used by the ad handler (reaction delays and tap jitter). [`AdRng`] lets a
//! bot plug in its own seeded generator; [`SplitMixRng`] reproduces the driver's
//! `humanizer::SeededRng` bit for bit, so seeded runs stay identical after extraction.

/// Minimal random source the state machine needs.
pub trait AdRng {
    /// Uniform in `low..=high_inclusive`; returns `low` when the range is empty.
    fn range_u64(&mut self, low: u64, high_inclusive: u64) -> u64;
    /// Uniform in `low..=high_inclusive`; returns `low` when the range is empty.
    fn range_i32(&mut self, low: i32, high_inclusive: i32) -> i32;
}

/// Deterministic SplitMix64 PRNG (zero dependencies).
#[derive(Debug, Clone)]
pub struct SplitMixRng {
    state: u64,
}

impl SplitMixRng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn range_u64(&mut self, low: u64, high_inclusive: u64) -> u64 {
        if high_inclusive <= low {
            return low;
        }
        let span = high_inclusive - low + 1;
        low + (self.next_u64() % span)
    }

    pub fn range_i32(&mut self, low: i32, high_inclusive: i32) -> i32 {
        if high_inclusive <= low {
            return low;
        }
        let span = (high_inclusive as i64 - low as i64 + 1) as u64;
        (low as i64 + (self.next_u64() % span) as i64) as i32
    }
}

impl AdRng for SplitMixRng {
    fn range_u64(&mut self, low: u64, high_inclusive: u64) -> u64 {
        SplitMixRng::range_u64(self, low, high_inclusive)
    }

    fn range_i32(&mut self, low: i32, high_inclusive: i32) -> i32 {
        SplitMixRng::range_i32(self, low, high_inclusive)
    }
}

/// Offsets a tap by up to `radius_px` on each axis (no offset when `radius_px <= 0`).
pub fn jitter_tap<R: AdRng + ?Sized>(x: i32, y: i32, radius_px: i32, rng: &mut R) -> (i32, i32) {
    if radius_px <= 0 {
        return (x, y);
    }
    let dx = rng.range_i32(-radius_px, radius_px);
    let dy = rng.range_i32(-radius_px, radius_px);
    (x + dx, y + dy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitmix_matches_reference_sequence() {
        // SplitMix64 reference outputs for seed 0 (Vigna's splitmix64.c).
        let mut rng = SplitMixRng::new(0);
        assert_eq!(rng.next_u64(), 0xe220_a839_7b1d_cdaf);
        assert_eq!(rng.next_u64(), 0x6e78_9e6a_a1b9_65f4);
    }

    #[test]
    fn ranges_are_inclusive_and_degenerate_ranges_return_low() {
        let mut rng = SplitMixRng::new(9);
        for _ in 0..500 {
            let v = rng.range_i32(-3, 3);
            assert!((-3..=3).contains(&v));
            let u = AdRng::range_u64(&mut rng, 300, 800);
            assert!((300..=800).contains(&u));
        }
        assert_eq!(rng.range_u64(5, 5), 5);
        assert_eq!(rng.range_i32(7, 2), 7);
    }

    #[test]
    fn jitter_stays_in_radius_and_zero_radius_is_identity() {
        let mut rng = SplitMixRng::new(1);
        for _ in 0..200 {
            let (x, y) = jitter_tap(100, 200, 3, &mut rng);
            assert!((x - 100).abs() <= 3 && (y - 200).abs() <= 3);
        }
        assert_eq!(jitter_tap(10, 20, 0, &mut rng), (10, 20));
    }
}
