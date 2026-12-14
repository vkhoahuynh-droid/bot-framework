//! Pluggable ad-control detectors. Each [`Detector`] returns at most one best
//! [`Candidate`] for a frame; a [`DetectorPipeline`] runs them in priority order and drops
//! candidates inside game-specific [`ExclusionZone`]s.
//!
//! The built-in detectors search only the top corners, scale with the frame width (tuned
//! at 540 px) and use thresholds measured on real AppLovin/AdMob/Unity frames. Every new
//! ad frame a bot captures (positive or negative) belongs in `fixtures/`.

pub mod close_x;
pub mod corner_chevron;
pub mod corner_disc;
pub mod fast_forward;
pub mod hollow_skip_glyph;
pub mod ring_close_x;
pub mod skip_glyph;

pub use close_x::{find_close_x, CloseXDetector, CLOSE_X_MIN_SCORE};
pub use corner_chevron::{find_corner_chevron, CornerChevronDetector, CORNER_CHEVRON_MIN_SCORE};
pub use corner_disc::{find_corner_disc_button, CornerDiscDetector, CORNER_DISC_MIN_SCORE};
pub use fast_forward::{
    fast_forward_ready, find_fast_forward, FastForwardDetector, FAST_FORWARD_MIN_SCORE,
    FAST_FORWARD_READY_MIN_LUM,
};
pub use hollow_skip_glyph::{
    find_hollow_skip_glyph, HollowSkipGlyphDetector, HOLLOW_SKIP_GLYPH_MIN_SCORE,
};
pub use ring_close_x::{find_ring_close_x, RingCloseXDetector, RING_CLOSE_X_MIN_SCORE};
pub use skip_glyph::{find_skip_glyph, SkipGlyphDetector, SKIP_GLYPH_MIN_SCORE};

use crate::image::{RgbImage, CANONICAL_WIDTH};
use std::borrow::Cow;
use std::fmt;

/// Pre-scaled canonical-width frame for running multiple ad detectors without repeating the
/// full-image bilinear resize.
pub struct AdFrame<'a> {
    original: &'a RgbImage,
    norm: Cow<'a, RgbImage>,
    sx: f32,
    sy: f32,
}

impl<'a> AdFrame<'a> {
    /// Builds an [`AdFrame`] downscaled to [`CANONICAL_WIDTH`] when wider than canonical
    /// width, or borrowing `img` directly with no copy when `img.width <= CANONICAL_WIDTH`.
    pub fn new(img: &'a RgbImage) -> Self {
        if img.width == 0 || img.height == 0 || img.width <= CANONICAL_WIDTH {
            return Self {
                original: img,
                norm: Cow::Borrowed(img),
                sx: 1.0,
                sy: 1.0,
            };
        }
        let resized = img.resize_to_width(CANONICAL_WIDTH);
        let sx = img.width as f32 / resized.width as f32;
        let sy = img.height as f32 / resized.height as f32;
        Self {
            original: img,
            norm: Cow::Owned(resized),
            sx,
            sy,
        }
    }

    /// Original unscaled frame.
    pub fn original(&self) -> &'a RgbImage {
        self.original
    }

    /// Frame normalized to [`CANONICAL_WIDTH`].
    pub fn normalized(&self) -> &RgbImage {
        self.norm.as_ref()
    }

    /// Maps a point in normalized coordinates back to original frame pixels.
    pub fn scale_point(&self, x: i32, y: i32) -> (i32, i32) {
        (
            (x as f32 * self.sx).round() as i32,
            (y as f32 * self.sy).round() as i32,
        )
    }

    /// Runs a raw canonical-width detector and maps any hit back to original frame pixels.
    pub fn run_normalized(
        &self,
        detect: fn(&RgbImage) -> Option<(i32, i32, f32)>,
    ) -> Option<(i32, i32, f32)> {
        detect(self.norm.as_ref()).map(|(x, y, score)| {
            let (x, y) = self.scale_point(x, y);
            (x, y, score)
        })
    }
}

/// What kind of control a candidate is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DetectorKind {
    FastForward,
    CloseX,
    /// Thin bright ring with a bright X inside (Mintegral end card).
    RingCloseX,
    SkipGlyph,
    HollowSkipGlyph,
    CornerDisc,
    CornerChevron,
    /// A bot-specific detector; the string is a stable, grep-friendly name.
    Custom(&'static str),
}

impl DetectorKind {
    pub fn as_str(&self) -> &str {
        match self {
            DetectorKind::FastForward => "fast_forward",
            DetectorKind::CloseX => "close_x",
            DetectorKind::RingCloseX => "ring_close_x",
            DetectorKind::SkipGlyph => "skip_glyph",
            DetectorKind::HollowSkipGlyph => "hollow_skip_glyph",
            DetectorKind::CornerDisc => "corner_disc",
            DetectorKind::CornerChevron => "corner_chevron",
            DetectorKind::Custom(name) => name,
        }
    }
}

impl fmt::Display for DetectorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A tappable control found in a frame (frame pixel coordinates).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candidate {
    pub x: i32,
    pub y: i32,
    /// Detector-specific score (only comparable within one detector).
    pub score: f32,
    pub kind: DetectorKind,
    pub detector_id: &'static str,
}

/// One control detector. Implement this to teach the closer a new ad control.
pub trait Detector {
    /// Stable identifier used in logs and telemetry.
    fn id(&self) -> &'static str;
    /// Best match in `img`, or `None` when nothing clears the detector's threshold.
    fn detect(&self, img: &RgbImage) -> Option<Candidate>;
    /// Runs against a pre-scaled [`AdFrame`] so a [`DetectorPipeline`] performs at most one
    /// canonical-width resize per frame. Custom detectors inherit the default implementation
    /// (which delegates to [`Detector::detect`] on the original frame).
    fn detect_in_frame(&self, frame: &AdFrame<'_>) -> Option<Candidate> {
        self.detect(frame.original())
    }
}

/// Normalised rectangle (`0.0..=1.0` of frame width/height, inclusive) where candidates
/// are ignored, e.g. a game's own HUD button that looks like a close control.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExclusionZone {
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
}

impl ExclusionZone {
    /// Builds a zone, clamping to `0.0..=1.0` and ordering the corners.
    pub fn new(x_min: f32, y_min: f32, x_max: f32, y_max: f32) -> Self {
        let c = |v: f32| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
        let (x0, x1) = (c(x_min), c(x_max));
        let (y0, y1) = (c(y_min), c(y_max));
        Self {
            x_min: x0.min(x1),
            y_min: y0.min(y1),
            x_max: x0.max(x1),
            y_max: y0.max(y1),
        }
    }

    /// True when pixel `(x, y)` of a `width` x `height` frame lies inside the zone.
    pub fn contains(&self, x: i32, y: i32, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let nx = x as f32 / width as f32;
        let ny = y as f32 / height as f32;
        nx >= self.x_min && nx <= self.x_max && ny >= self.y_min && ny <= self.y_max
    }
}

/// Ordered detectors plus exclusion zones. Earlier detectors have higher priority.
pub struct DetectorPipeline {
    detectors: Vec<Box<dyn Detector>>,
    exclusions: Vec<ExclusionZone>,
}

impl DetectorPipeline {
    /// No detectors and no exclusions.
    pub fn empty() -> Self {
        Self {
            detectors: Vec::new(),
            exclusions: Vec::new(),
        }
    }

    /// Built-in order: Fyber "»" skip pill (highest priority since `CloseX` can fire on its
    /// rim), close X, ring close X (bright ring X on a dark/grey end card), filled ▶| skip
    /// glyph, hollow ▷| skip glyph (AdMob), corner disc, corner chevron (lowest priority so real close/skip controls are always preferred over
    /// "Open Store ⌄" / "Open Website ⌄").
    pub fn default_pipeline() -> Self {
        Self::empty()
            .with_detector(FastForwardDetector)
            .with_detector(CloseXDetector)
            .with_detector(RingCloseXDetector)
            .with_detector(SkipGlyphDetector)
            .with_detector(HollowSkipGlyphDetector)
            .with_detector(CornerDiscDetector)
            .with_detector(CornerChevronDetector)
    }

    /// Appends a detector at the lowest priority.
    pub fn with_detector<D: Detector + 'static>(mut self, detector: D) -> Self {
        self.detectors.push(Box::new(detector));
        self
    }

    pub fn with_exclusion(mut self, zone: ExclusionZone) -> Self {
        self.exclusions.push(zone);
        self
    }

    pub fn detector_ids(&self) -> Vec<&'static str> {
        self.detectors.iter().map(|d| d.id()).collect()
    }

    pub fn exclusions(&self) -> &[ExclusionZone] {
        &self.exclusions
    }

    /// True when `(x, y)` falls in any exclusion zone of this frame.
    pub fn is_excluded(&self, x: i32, y: i32, img: &RgbImage) -> bool {
        self.exclusions
            .iter()
            .any(|z| z.contains(x, y, img.width, img.height))
    }

    /// Every non-excluded detection, in detector priority order, sharing a single
    /// canonical-width resize of `img`.
    pub fn scan(&self, img: &RgbImage) -> Vec<Candidate> {
        let frame = AdFrame::new(img);
        self.detectors
            .iter()
            .filter_map(|d| d.detect_in_frame(&frame))
            .filter(|c| !self.is_excluded(c.x, c.y, img))
            .collect()
    }

    /// Lazily runs detectors in priority order on a single canonical-width resize, returning
    /// the first non-excluded candidate accepted by `accept`.
    pub fn scan_first<F>(&self, img: &RgbImage, mut accept: F) -> Option<Candidate>
    where
        F: FnMut(&Candidate) -> bool,
    {
        let frame = AdFrame::new(img);
        for d in &self.detectors {
            if let Some(c) = d.detect_in_frame(&frame) {
                if !self.is_excluded(c.x, c.y, img) && accept(&c) {
                    return Some(c);
                }
            }
        }
        None
    }

    /// Lazily evaluates detectors on a single canonical-width resize, short-circuiting as
    /// soon as `inspect` returns `Some`, while recording every non-excluded candidate visited
    /// so telemetry does not need a second scan.
    pub(crate) fn scan_until<T, F>(
        &self,
        img: &RgbImage,
        mut inspect: F,
    ) -> (Option<T>, Vec<Candidate>)
    where
        F: FnMut(&Candidate) -> Option<T>,
    {
        let frame = AdFrame::new(img);
        let mut seen = Vec::new();
        for d in &self.detectors {
            if let Some(c) = d.detect_in_frame(&frame) {
                if !self.is_excluded(c.x, c.y, img) {
                    seen.push(c);
                    if let Some(action) = inspect(&c) {
                        return (Some(action), seen);
                    }
                }
            }
        }
        (None, seen)
    }
}

impl Default for DetectorPipeline {
    fn default() -> Self {
        Self::default_pipeline()
    }
}

impl fmt::Debug for DetectorPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DetectorPipeline")
            .field("detectors", &self.detector_ids())
            .field("exclusions", &self.exclusions)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::fixtures::{noisy, WHITE};

    #[test]
    fn detectors_ignore_plain_and_textured_frames() {
        for img in [RgbImage::new(540, 960, WHITE), noisy(540, 960, 3)] {
            assert_eq!(find_fast_forward(&img), None);
            assert_eq!(find_close_x(&img), None);
            assert_eq!(find_skip_glyph(&img), None);
            assert_eq!(find_hollow_skip_glyph(&img), None);
            assert_eq!(find_corner_disc_button(&img), None);
            assert_eq!(find_corner_chevron(&img), None);
            assert_eq!(find_ring_close_x(&img), None);
            assert!(DetectorPipeline::default_pipeline().scan(&img).is_empty());
        }
    }

    #[test]
    fn default_pipeline_order_and_kind_names() {
        assert_eq!(
            DetectorPipeline::default().detector_ids(),
            vec![
                "fast_forward",
                "close_x",
                "ring_close_x",
                "skip_glyph",
                "hollow_skip_glyph",
                "corner_disc",
                "corner_chevron",
            ]
        );
        assert_eq!(DetectorKind::Custom("coin_x").as_str(), "coin_x");
        assert_eq!(DetectorKind::FastForward.to_string(), "fast_forward");
        assert_eq!(
            DetectorKind::HollowSkipGlyph.to_string(),
            "hollow_skip_glyph"
        );
        assert_eq!(DetectorKind::CornerDisc.to_string(), "corner_disc");
        assert_eq!(DetectorKind::CornerChevron.to_string(), "corner_chevron");
        assert_eq!(DetectorKind::RingCloseX.to_string(), "ring_close_x");
    }

    #[test]
    fn exclusion_zone_normalises_and_contains() {
        let z = ExclusionZone::new(1.2, 0.2, 0.8, -1.0);
        assert_eq!(z, ExclusionZone::new(0.8, 0.0, 1.0, 0.2));
        assert!(z.contains(500, 50, 540, 960));
        assert!(!z.contains(60, 50, 540, 960));
        assert!(!z.contains(500, 400, 540, 960));
        assert!(!z.contains(1, 1, 0, 960));
    }
}
