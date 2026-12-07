/// Lightweight deterministic SplitMix64 PRNG (zero external dependencies).
#[derive(Debug, Clone)]
pub struct SeededRng {
    state: u64,
}

impl SeededRng {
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

    /// Uniform float in `[0.0, 1.0)`.
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }

    pub fn range_f32(&mut self, low: f32, high: f32) -> f32 {
        if high <= low {
            return low;
        }
        low + self.next_f32() * (high - low)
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

/// Lets `bot_ad_closer::handle_ad_focus` draw reaction delays and tap jitter from the
/// bot's own seeded generator (same SplitMix64 sequence as `bot_ad_closer::SplitMixRng`).
impl bot_ad_closer::AdRng for SeededRng {
    fn range_u64(&mut self, low: u64, high_inclusive: u64) -> u64 {
        SeededRng::range_u64(self, low, high_inclusive)
    }

    fn range_i32(&mut self, low: i32, high_inclusive: i32) -> i32 {
        SeededRng::range_i32(self, low, high_inclusive)
    }
}

#[derive(Debug, Clone)]
pub struct HumanizerConfig {
    pub seed: u64,
    pub jitter_ratio: f32,
    pub step_px: f32,
    pub min_action_pause_ms: u64,
    pub max_action_pause_ms: u64,
    pub min_think_ms: u64,
    pub max_think_ms: u64,
}

impl Default for HumanizerConfig {
    fn default() -> Self {
        Self {
            seed: 42,
            jitter_ratio: 0.14,
            step_px: 28.0,
            min_action_pause_ms: 90,
            max_action_pause_ms: 240,
            min_think_ms: 160,
            max_think_ms: 380,
        }
    }
}

pub fn jitter_tap(x: i32, y: i32, radius_px: i32, rng: &mut SeededRng) -> (i32, i32) {
    if radius_px <= 0 {
        return (x, y);
    }
    let dx = rng.range_i32(-radius_px, radius_px);
    let dy = rng.range_i32(-radius_px, radius_px);
    (x + dx, y + dy)
}

/// Build a curved quadratic-Bezier smoothstep-eased swipe path through waypoints,
/// keeping waypoint jitter and arc deviation bounded inside `target_size`.
pub fn build_swipe_points(
    waypoints: &[(f32, f32)],
    target_size: f32,
    cfg: &HumanizerConfig,
    rng: &mut SeededRng,
) -> Vec<(i32, i32)> {
    if waypoints.is_empty() {
        return Vec::new();
    }
    let max_jitter = (target_size * cfg.jitter_ratio).max(0.0);
    let jittered: Vec<(f32, f32)> = waypoints
        .iter()
        .map(|&(cx, cy)| {
            let jx = rng.range_f32(-max_jitter, max_jitter);
            let jy = rng.range_f32(-max_jitter, max_jitter);
            (cx + jx, cy + jy)
        })
        .collect();

    let mut points = Vec::new();
    points.push((jittered[0].0.round() as i32, jittered[0].1.round() as i32));

    let step_px = cfg.step_px.max(8.0);
    for seg in jittered.windows(2) {
        let (x0, y0) = seg[0];
        let (x1, y1) = seg[1];
        let dx = x1 - x0;
        let dy = y1 - y0;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist < 1.0 {
            continue;
        }
        let max_arc = (dist * 0.08).min(target_size * 0.09).clamp(0.0, 10.0);
        let arc = rng.range_f32(-max_arc, max_arc);
        let nx = -dy / dist;
        let ny = dx / dist;
        let cx = (x0 + x1) * 0.5 + nx * arc;
        let cy = (y0 + y1) * 0.5 + ny * arc;

        let steps = (dist / step_px).ceil().max(1.0) as usize;
        for s in 1..=steps {
            let linear_t = s as f32 / steps as f32;
            let t = linear_t * linear_t * (3.0 - 2.0 * linear_t);
            let omt = 1.0 - t;
            let bx = omt * omt * x0 + 2.0 * omt * t * cx + t * t * x1;
            let by = omt * omt * y0 + 2.0 * omt * t * cy + t * t * y1;
            let px = bx.round() as i32;
            let py = by.round() as i32;
            if points.last().copied() != Some((px, py)) {
                points.push((px, py));
            }
        }
    }

    points
}

/// A touch sample: screen pixels and ms since finger-down. In a gesture the first point
/// is DOWN, the last is UP and the rest are MOVE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedPoint {
    pub x: i32,
    pub y: i32,
    pub t_ms: u32,
}

/// Real-time pacing for [`build_swipe_gesture`]. Only a transport that honours the
/// timeline (the persistent injector) reproduces it exactly; measure before trusting it.
#[derive(Debug, Clone)]
pub struct GestureTiming {
    /// Finger rests on the first target this long before moving.
    pub press_ms: (u32, u32),
    /// Drag time for one target-to-target hop of `target_size` length (picked per gesture).
    pub hop_ms: (u32, u32),
    /// Finger rests on the last target this long before lifting.
    pub release_ms: (u32, u32),
    /// Spacing between timed samples (about one display frame).
    pub sample_ms: u32,
}

impl Default for GestureTiming {
    fn default() -> Self {
        Self {
            press_ms: (30, 70),
            hop_ms: (85, 135),
            release_ms: (20, 50),
            sample_ms: 14,
        }
    }
}

fn range_u32(rng: &mut SeededRng, (low, high): (u32, u32)) -> u32 {
    rng.range_u64(u64::from(low), u64::from(high)) as u32
}

/// Builds a timed, human-paced drag through `waypoints`: bounded jitter inside each
/// target, a quadratic Bezier arc per hop with smoothstep easing (the finger slows near
/// each target), hop time scaled by distance, and press/release holds. A single waypoint
/// yields a press-and-release tap.
pub fn build_swipe_gesture(
    waypoints: &[(f32, f32)],
    target_size: f32,
    cfg: &HumanizerConfig,
    timing: &GestureTiming,
    rng: &mut SeededRng,
) -> Vec<TimedPoint> {
    if waypoints.is_empty() {
        return Vec::new();
    }
    let max_jitter = (target_size * cfg.jitter_ratio).max(0.0);
    let jittered: Vec<(f32, f32)> = waypoints
        .iter()
        .map(|&(cx, cy)| {
            (
                cx + rng.range_f32(-max_jitter, max_jitter),
                cy + rng.range_f32(-max_jitter, max_jitter),
            )
        })
        .collect();

    let (sx, sy) = jittered[0];
    let mut out = vec![TimedPoint {
        x: sx.round() as i32,
        y: sy.round() as i32,
        t_ms: 0,
    }];
    let mut t = range_u32(rng, timing.press_ms) as f32;
    let hop_ms = range_u32(rng, timing.hop_ms) as f32;
    let sample_ms = timing.sample_ms.max(4) as f32;
    let unit = target_size.max(1.0);
    for seg in jittered.windows(2) {
        let (x0, y0) = seg[0];
        let (x1, y1) = seg[1];
        let (dx, dy) = (x1 - x0, y1 - y0);
        let dist = (dx * dx + dy * dy).sqrt();
        if dist < 1.0 {
            continue;
        }
        let max_arc = (dist * 0.08).min(target_size * 0.09).clamp(0.0, 10.0);
        let arc = rng.range_f32(-max_arc, max_arc);
        let cx = (x0 + x1) * 0.5 + (-dy / dist) * arc;
        let cy = (y0 + y1) * 0.5 + (dx / dist) * arc;
        let seg_ms = hop_ms * (dist / unit).clamp(0.6, 2.5) * rng.range_f32(0.88, 1.12);
        let steps = (seg_ms / sample_ms).ceil().max(2.0) as usize;
        for s in 1..=steps {
            let lt = s as f32 / steps as f32;
            let e = lt * lt * (3.0 - 2.0 * lt);
            let omt = 1.0 - e;
            out.push(TimedPoint {
                x: (omt * omt * x0 + 2.0 * omt * e * cx + e * e * x1).round() as i32,
                y: (omt * omt * y0 + 2.0 * omt * e * cy + e * e * y1).round() as i32,
                t_ms: (t + seg_ms * lt).round() as u32,
            });
        }
        t += seg_ms;
    }

    let last = out[out.len() - 1];
    let release = range_u32(rng, timing.release_ms);
    out.push(TimedPoint {
        t_ms: last.t_ms.max(t.round() as u32) + release,
        ..last
    });
    out
}

/// Planned duration of a gesture (time of its last sample).
pub fn planned_ms(gesture: &[TimedPoint]) -> u32 {
    gesture.last().map_or(0, |p| p.t_ms)
}

pub fn action_pause_ms(cfg: &HumanizerConfig, rng: &mut SeededRng) -> u64 {
    rng.range_u64(cfg.min_action_pause_ms, cfg.max_action_pause_ms)
}

pub fn think_delay_ms(
    action_count: usize,
    complexity_units: usize,
    cfg: &HumanizerConfig,
    rng: &mut SeededRng,
) -> u64 {
    let base = rng.range_u64(cfg.min_think_ms, cfg.max_think_ms);
    let complexity_bonus = ((action_count as u64 * 25) + (complexity_units as u64 * 6)).min(350);
    base + complexity_bonus
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_humanizer_is_deterministic() {
        let cfg = HumanizerConfig::default();
        let mut r1 = SeededRng::new(cfg.seed);
        let mut r2 = SeededRng::new(cfg.seed);
        let path1 = build_swipe_points(
            &[(100.0, 200.0), (200.0, 200.0), (200.0, 320.0)],
            80.0,
            &cfg,
            &mut r1,
        );
        let path2 = build_swipe_points(
            &[(100.0, 200.0), (200.0, 200.0), (200.0, 320.0)],
            80.0,
            &cfg,
            &mut r2,
        );
        assert_eq!(path1, path2);
        assert!(path1.len() >= 4);
    }

    #[test]
    fn jitter_and_swipe_stay_within_hitbox_bounds() {
        let cfg = HumanizerConfig::default();
        let mut rng = SeededRng::new(12345);
        for _ in 0..500 {
            let (tx, ty) = jitter_tap(250, 400, 12, &mut rng);
            assert!((238..=262).contains(&tx));
            assert!((388..=412).contains(&ty));
        }
        let pts = build_swipe_points(&[(100.0, 100.0), (300.0, 100.0)], 60.0, &cfg, &mut rng);
        for &(x, y) in &pts {
            assert!((90..=310).contains(&x));
            assert!((85..=115).contains(&y));
        }
    }

    #[test]
    fn timed_gesture_is_monotonic_bounded_and_paced() {
        let cfg = HumanizerConfig::default();
        let timing = GestureTiming::default();
        let mut rng = SeededRng::new(7);
        let pts = [(100.0, 100.0), (160.0, 100.0), (160.0, 160.0)];
        for _ in 0..50 {
            let g = build_swipe_gesture(&pts, 60.0, &cfg, &timing, &mut rng);
            assert_eq!(g[0].t_ms, 0);
            assert!(g.windows(2).all(|w| w[1].t_ms >= w[0].t_ms), "{g:?}");
            for p in &g {
                assert!(
                    (85..=175).contains(&p.x) && (85..=175).contains(&p.y),
                    "{p:?}"
                );
            }
            // press + 2 hops (85..135 ms x distance ratio 0.6..1.4 x 0.88..1.12) + release.
            let total = planned_ms(&g);
            assert!((140..=545).contains(&total), "{total}");
            // Samples are roughly one frame apart, never one per pixel.
            assert!(g.len() < 40, "{}", g.len());
        }
        let tap = build_swipe_gesture(&[(50.0, 50.0)], 40.0, &cfg, &timing, &mut rng);
        assert_eq!(tap.len(), 2);
        assert!(tap[1].t_ms >= 50);
        assert!(build_swipe_gesture(&[], 40.0, &cfg, &timing, &mut rng).is_empty());
    }

    #[test]
    fn delays_respect_bounds_and_complexity_cap() {
        let cfg = HumanizerConfig::default();
        let mut rng = SeededRng::new(99);
        for _ in 0..100 {
            let pause = action_pause_ms(&cfg, &mut rng);
            assert!((cfg.min_action_pause_ms..=cfg.max_action_pause_ms).contains(&pause));
            let think = think_delay_ms(50, 1000, &cfg, &mut rng);
            assert!((cfg.min_think_ms + 350..=cfg.max_think_ms + 350).contains(&think));
        }
    }
}
