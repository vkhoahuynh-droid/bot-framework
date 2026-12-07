//! Structured evidence attached to ad escalations and give-ups, so an unclosed ad can be
//! triaged (and turned into a fixture) without screenshots from the user.

use crate::detectors::Candidate;
use std::fmt::Write as _;

/// Snapshot of the ad handler's state when it escalated or gave up.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AdEvidence {
    pub activity: String,
    pub elapsed_ms: u64,
    pub frame_width: u32,
    pub frame_height: u32,
    pub back_presses: usize,
    pub store_returns: usize,
    pub dead_control: bool,
    /// Spots blamed for store redirects (never tapped again during this ad).
    pub bad_spots: Vec<(i32, i32)>,
    /// Every non-excluded detection on the last frame, in priority order.
    pub last_candidates: Vec<Candidate>,
}

impl AdEvidence {
    /// One line of `key=value` pairs, e.g.
    /// `activity=Foo waited=150s elapsed_ms=150500 res=540x960 backs=3 redirects=0
    /// dead_control=false bad_spots=none candidates=close_x@500,50:182.4`.
    /// Starts with the legacy `activity=… waited=…s` prefix so old greps still match.
    pub fn to_detail_string(&self) -> String {
        let mut s = format!(
            "activity={} waited={}s elapsed_ms={} res={}x{} backs={} redirects={} dead_control={}",
            sanitize(&self.activity),
            self.elapsed_ms / 1000,
            self.elapsed_ms,
            self.frame_width,
            self.frame_height,
            self.back_presses,
            self.store_returns,
            self.dead_control,
        );
        s.push_str(" bad_spots=");
        if self.bad_spots.is_empty() {
            s.push_str("none");
        } else {
            for (i, (x, y)) in self.bad_spots.iter().enumerate() {
                if i > 0 {
                    s.push(';');
                }
                let _ = write!(s, "{x},{y}");
            }
        }
        s.push_str(" candidates=");
        if self.last_candidates.is_empty() {
            s.push_str("none");
        } else {
            for (i, c) in self.last_candidates.iter().enumerate() {
                if i > 0 {
                    s.push(';');
                }
                let _ = write!(
                    s,
                    "{}@{},{}:{:.2}",
                    sanitize(c.kind.as_str()),
                    c.x,
                    c.y,
                    c.score
                );
            }
        }
        s
    }
}

/// Keeps the detail on one line with space-free values.
fn sanitize(v: &str) -> String {
    if v.is_empty() {
        return "-".to_string();
    }
    v.chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .collect()
}
