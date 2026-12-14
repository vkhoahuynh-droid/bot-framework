//! Zero-dependency, platform-neutral ad closer for game bots.
//!
//! * [`image`] — plain RGB frame plus synthetic drawing helpers ([`image::fixtures`]).
//! * [`detectors`] — pluggable [`Detector`]s run by a [`DetectorPipeline`] with
//!   game-specific [`ExclusionZone`]s.
//! * [`state_machine`] — [`handle_ad_focus`] drives any [`AdHost`] (Android, iOS, mock).
//! * [`telemetry`] — [`AdEvidence`] for escalations and give-ups.
//! * [`rng`] — [`AdRng`], [`SplitMixRng`] and [`jitter_tap`].
//!
//! ```
//! use bot_ad_closer::image::fixtures::{draw_x, WHITE};
//! use bot_ad_closer::{DetectorKind, DetectorPipeline, ExclusionZone, RgbImage};
//!
//! let mut frame = RgbImage::new(540, 960, WHITE);
//! draw_x(&mut frame, 500, 50, 10);
//!
//! let found = DetectorPipeline::default_pipeline().scan(&frame);
//! assert_eq!(found[0].kind, DetectorKind::CloseX);
//!
//! // A game whose HUD has its own "X" in the top-right corner excludes that area.
//! let hud = ExclusionZone::new(0.8, 0.0, 1.0, 0.1);
//! let pipeline = DetectorPipeline::default_pipeline().with_exclusion(hud);
//! assert!(pipeline.scan(&frame).is_empty());
//! ```

#![forbid(unsafe_code)]

pub mod detectors;
pub mod image;
pub mod rng;
pub mod state_machine;
pub mod telemetry;

pub use detectors::{
    fast_forward_ready, find_close_x, find_corner_chevron, find_corner_disc_button,
    find_fast_forward, find_hollow_skip_glyph, find_ring_close_x, find_skip_glyph, AdFrame,
    Candidate, CloseXDetector, CornerChevronDetector, CornerDiscDetector, Detector, DetectorKind,
    DetectorPipeline, ExclusionZone, FastForwardDetector, HollowSkipGlyphDetector,
    RingCloseXDetector, SkipGlyphDetector, CLOSE_X_MIN_SCORE, CORNER_CHEVRON_MIN_SCORE,
    CORNER_DISC_MIN_SCORE, FAST_FORWARD_MIN_SCORE, FAST_FORWARD_READY_MIN_LUM,
    HOLLOW_SKIP_GLYPH_MIN_SCORE, RING_CLOSE_X_MIN_SCORE, SKIP_GLYPH_MIN_SCORE,
};
pub use image::{RgbImage, CANONICAL_WIDTH};
pub use rng::{jitter_tap, AdRng, SplitMixRng};
pub use state_machine::{
    handle_ad_focus, handle_ad_focus_with_pipeline, is_ad_browser, is_billing_component,
    spot_tolerance, AdConfig, AdFocus, AdHost, AdOutcome, PopupAction, PurchaseGuard,
};
pub use telemetry::AdEvidence;
