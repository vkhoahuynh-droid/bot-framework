//! Unattended ad handling, the way a player does it: wait for the ad's own close or skip
//! control and tap it; if the ad jumps to a store (a normal ad feature, often triggered
//! by a tap), switch straight back to the game and never tap that spot again for this ad.
//!
//! Call [`handle_ad_focus`] at startup, before any tutorial/popup tap, on stuck streaks
//! and every ~10 s. The platform is behind [`AdHost`] so the state machine is host-tested
//! with a mock and a virtual clock, and runs unchanged on Android (adb / on-device shell)
//! or iOS (WDA, where [`AdHost::supports_back`] is `false`).

use crate::detectors::{
    fast_forward_ready, find_close_x, Candidate, DetectorKind, DetectorPipeline,
};
use crate::image::RgbImage;
use crate::rng::{jitter_tap, AdRng};
use crate::telemetry::AdEvidence;

/// Who has the foreground, as classified by the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdFocus {
    /// The game's own screen.
    Game,
    /// An ad (or other non-game screen) inside the game's process/task; the string is the
    /// activity/component name.
    GameAd(String),
    /// Another app (store, browser, billing); the string is its component name.
    External(String),
    /// Focus could not be determined; treated like `Game`.
    Unknown,
}

/// What the handler needs from the platform and runner.
pub trait AdHost {
    type Error;
    fn focus(&mut self) -> Result<AdFocus, Self::Error>;
    fn capture(&mut self) -> Result<RgbImage, Self::Error>;
    fn tap(&mut self, x: i32, y: i32) -> Result<(), Self::Error>;
    fn back(&mut self) -> Result<(), Self::Error>;
    /// `false` on platforms without a system Back (iOS): the handler then never calls
    /// [`AdHost::back`] and uses [`AdHost::return_to_game`] or waits instead.
    fn supports_back(&self) -> bool {
        true
    }
    /// Bring the game forward (launcher intent / app activation); relaunching cannot close
    /// an ad that lives inside the game's task, but it does leave a store redirect.
    fn return_to_game(&mut self) -> Result<(), Self::Error>;
    fn sleep_ms(&mut self, ms: u64);
    /// Monotonic milliseconds (virtual in tests).
    fn now_ms(&mut self) -> u64;
    /// Keep evidence of an ad no detector understands (e.g. `artifacts/unknown/`).
    /// `detail` is [`AdEvidence::to_detail_string`].
    fn record_unknown(&mut self, _frame: &RgbImage, _reason: &str, _detail: &str) {}
    /// Progress log line (without the `[ad]` prefix). Defaults to stderr.
    fn log(&mut self, msg: &str) {
        eprintln!("[ad] {msg}");
    }
}

#[derive(Debug, Clone)]
pub struct AdConfig {
    /// Give up (record + Back) when no control was found for this long.
    pub timeout_ms: u64,
    /// A tap followed by a store redirect within this window is blamed for it.
    pub redirect_blame_ms: u64,
    /// Reveal taps on a blank edge (some end cards show controls only after a touch).
    pub reveal_after_ms: u64,
    pub reveal_every_ms: u64,
    /// Start pressing Back (bounded) after this long without exiting the ad.
    pub back_after_ms: u64,
    /// Also allow Back escalation once this many control taps have not closed the ad
    /// (while still preferring a fresh visible control up to [`Self::max_control_taps`]).
    pub back_after_taps: usize,
    /// Hard cap on total control taps per ad before forcing Back escalation.
    pub max_control_taps: usize,
    /// Maximum elapsed time to wait on a counting-down (grey) Fyber "»" skip pill before
    /// allowing fallback detectors or Back escalation.
    pub pill_wait_max_ms: u64,
    /// Minimum gap between Back escalations so Back is not spammed every poll.
    pub back_cooldown_ms: u64,
    pub max_back_presses: usize,
    /// Tapping the same spot this many times without leaving the ad marks it dead and
    /// escalates to Back.
    pub max_taps_per_spot: usize,
    /// Dead spots expire after this long so carousel ads ("Ad 1 of 2" -> "Ad 2 of 2")
    /// that reuse the same skip position ~5 s later can still be tapped.
    pub dead_spot_ttl_ms: u64,
    /// Redirect-blamed spots expire after this long so multi-stage ads (AppLovin
    /// ">| Google Play" -> stage-2 ">|" in the same corner) are not locked out for the
    /// full ad timeout.
    pub bad_spot_ttl_ms: u64,
    /// Human reaction delay before tapping a found control.
    pub react_ms: (u64, u64),
    /// Poll interval while waiting for a control.
    pub poll_ms: u64,
    /// Blacklist radius around a spot that caused a redirect or went dead, at 540 px width.
    pub blacklist_radius_px: i32,
}

impl Default for AdConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 150_000,
            redirect_blame_ms: 5_000,
            reveal_after_ms: 3_000,
            reveal_every_ms: 6_000,
            back_after_ms: 20_000,
            back_after_taps: 3,
            max_control_taps: 5,
            pill_wait_max_ms: 20_000,
            back_cooldown_ms: 10_000,
            max_back_presses: 3,
            max_taps_per_spot: 2,
            dead_spot_ttl_ms: 4_000,
            bad_spot_ttl_ms: 15_000,
            react_ms: (300, 800),
            poll_ms: 1_500,
            blacklist_radius_px: 30,
        }
    }
}

/// Proximity radius in screen pixels for matching a previously tapped or blacklisted ad spot.
/// Scales with screen width (~5.5%: 30 px at 540w, 60 px at 1080w).
pub fn spot_tolerance(img_width: u32) -> i32 {
    (img_width as i32 / 18).max(30)
}

/// Whether an in-package ad activity is an ad SDK's in-app browser (e.g. Fyber
/// `InneractiveInternalBrowserActivity`). Matches `"browser"` case-insensitively without
/// matching normal fullscreen ad WebViews (`FullScreenWebViewDisplay`).
pub fn is_ad_browser(activity: &str) -> bool {
    activity.to_ascii_lowercase().contains("browser")
}

/// True when an Android `pkg/activity` (or activity name) looks like an in-app purchase /
/// Play Billing screen. Billing screens are hostile: press Back, never tap inside them.
pub fn is_billing_component(component: &str) -> bool {
    let lower = component.to_ascii_lowercase();
    if lower.contains("billing") {
        return true;
    }
    lower.contains("finsky")
        && (lower.contains("purchase") || lower.contains("iab") || lower.contains("payments"))
}

/// Action chosen by [`PurchaseGuard::choose_popup_dismiss`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupAction {
    Tap(i32, i32),
    Back,
}

/// Session-wide guard against accidentally tapping IAP price buttons (e.g. a $2.99
/// starter-pack button placed where a "Continue" button usually sits).
#[derive(Debug, Default, Clone)]
pub struct PurchaseGuard {
    /// `(x, y, frame_width)` of spots whose tap opened a billing activity.
    blocked: Vec<(i32, i32, u32)>,
    last_tap: Option<(i32, i32, u32, u64)>,
}

impl PurchaseGuard {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a game-screen tap so it can be blamed if a billing activity opens next.
    pub fn record_tap(&mut self, x: i32, y: i32, frame_width: u32, now_ms: u64) {
        self.last_tap = Some((x, y, frame_width.max(1), now_ms));
    }

    /// Call when `is_billing_component` triggers. Blames the recent tap (within `blame_ms`)
    /// so future taps near that spot are replaced with Back.
    pub fn on_billing_detected(&mut self, now_ms: u64, blame_ms: u64) -> Option<(i32, i32)> {
        let (x, y, w, at) = self.last_tap.take()?;
        if now_ms.saturating_sub(at) <= blame_ms {
            self.blocked.push((x, y, w));
            return Some((x, y));
        }
        None
    }

    /// True if `(x, y)` sits near a spot previously blamed for opening a billing screen.
    pub fn is_blocked(&self, x: i32, y: i32, frame_width: u32, radius_at_540: i32) -> bool {
        let fw = frame_width.max(1) as f32;
        let radius = (radius_at_540 as f32 * fw / 540.0).round() as i32;
        self.blocked.iter().any(|&(bx, by, bw)| {
            let scale = fw / bw.max(1) as f32;
            let sx = (bx as f32 * scale).round() as i32;
            let sy = (by as f32 * scale).round() as i32;
            (sx - x).abs() <= radius && (sy - y).abs() <= radius
        })
    }

    /// Dismisses a popup safely: prefers a shape-detected close "X" over a fallback button
    /// (which may be a price button), and replaces any blocked spot with `Back`.
    pub fn choose_popup_dismiss(
        &self,
        img: &RgbImage,
        fallback_tap: (i32, i32),
        radius_at_540: i32,
    ) -> PopupAction {
        if let Some((x, y, _)) = find_close_x(img) {
            if !self.is_blocked(x, y, img.width, radius_at_540) {
                return PopupAction::Tap(x, y);
            }
        }
        if self.is_blocked(fallback_tap.0, fallback_tap.1, img.width, radius_at_540) {
            PopupAction::Back
        } else {
            PopupAction::Tap(fallback_tap.0, fallback_tap.1)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdOutcome {
    /// The game had focus; nothing was done.
    NotInAd,
    /// Something else had focus and the game is back.
    Closed { elapsed_ms: u64 },
    /// No known control appeared before the timeout; evidence recorded, Back pressed
    /// (when the host supports Back). The runner calls the handler again if the ad stays.
    GaveUp { elapsed_ms: u64 },
}

struct LastTap {
    spot: (i32, i32),
    kind: Option<DetectorKind>,
    at_ms: u64,
    reveal: bool,
}

#[derive(Debug, Clone, Copy)]
enum ControlAction {
    Tap(Candidate),
    WaitPill(Candidate),
}

fn blame_redirect<H: AdHost>(
    host: &mut H,
    target: &str,
    now: u64,
    cfg: &AdConfig,
    last_tap: &mut Option<LastTap>,
    bad_spots: &mut Vec<((i32, i32), Option<DetectorKind>, u64)>,
    reveal_allowed: &mut bool,
) {
    let Some(tap) = last_tap.take() else {
        return;
    };
    if now.saturating_sub(tap.at_ms) > cfg.redirect_blame_ms {
        return;
    }
    if tap.reveal {
        *reveal_allowed = false;
    } else {
        let scope = match tap.kind {
            Some(
                k @ (DetectorKind::CornerChevron
                | DetectorKind::SkipGlyph
                | DetectorKind::HollowSkipGlyph
                | DetectorKind::FastForward),
            ) => Some(k),
            _ => None,
        };
        bad_spots.push((tap.spot, scope, now.saturating_add(cfg.bad_spot_ttl_ms)));
    }
    host.log(&format!(
        "tap at ({}, {}) opened {target}; not tapping there again",
        tap.spot.0, tap.spot.1
    ));
}

/// Deals with whatever non-game screen has focus, using the built-in detector pipeline.
/// See the module docs.
pub fn handle_ad_focus<H: AdHost, R: AdRng>(
    host: &mut H,
    cfg: &AdConfig,
    rng: &mut R,
) -> Result<AdOutcome, H::Error> {
    handle_ad_focus_with_pipeline(host, cfg, &DetectorPipeline::default_pipeline(), rng)
}

/// [`handle_ad_focus`] with a custom detector order, extra detectors or exclusion zones.
/// The first candidate (in pipeline order) that is not blacklisted is tapped (or waited on
/// while a Fyber "»" skip pill is still counting down).
pub fn handle_ad_focus_with_pipeline<H: AdHost, R: AdRng>(
    host: &mut H,
    cfg: &AdConfig,
    pipeline: &DetectorPipeline,
    rng: &mut R,
) -> Result<AdOutcome, H::Error> {
    let can_back = host.supports_back();
    let started = host.now_ms();
    let mut handled = false;
    let mut unknown_focus_streak = 0usize;
    let mut back_presses = 0usize;
    let mut last_back_ms: Option<u64> = None;
    let mut escalation_recorded = false;
    let mut store_returns = 0usize;
    let mut control_taps = 0usize;
    let mut last_reveal: Option<u64> = None;
    let mut last_tap: Option<LastTap> = None;
    // Per-spot recent tap counts `(spot, kind, count, last_tap_ms)`.
    let mut tapped_spots: Vec<((i32, i32), DetectorKind, usize, u64)> = Vec::new();
    // `(spot, only_kind, until_ms)`: `None` blocks every detector at `spot` (trap close
    // buttons); `Some(kind)` for pills/skip glyphs blocks only that kind so a real X
    // revealed in that corner after returning from Play Store / browser is tapped at once,
    // and expires at `until_ms` so stage-2 skip controls in the same corner are not locked
    // out for the full timeout.
    let mut bad_spots: Vec<((i32, i32), Option<DetectorKind>, u64)> = Vec::new();
    let mut dead_spots: Vec<((i32, i32), u64)> = Vec::new();
    let mut reveal_allowed = true;
    loop {
        let now = host.now_ms();
        let elapsed = now.saturating_sub(started);
        dead_spots.retain(|&(_, until)| now < until);
        bad_spots.retain(|&(_, _, until)| now < until);
        match host.focus()? {
            AdFocus::Game => {
                if !handled {
                    return Ok(AdOutcome::NotInAd);
                }
                host.log(&format!("back in game after {}s", elapsed / 1000));
                host.sleep_ms(800);
                return Ok(AdOutcome::Closed {
                    elapsed_ms: elapsed,
                });
            }
            AdFocus::Unknown => {
                // Brief activity transitions (skip -> end card, store -> game) can report
                // unreadable focus momentarily; debounce twice (500 ms apart) before leaving
                // the ad loop.
                if handled && unknown_focus_streak < 2 {
                    unknown_focus_streak += 1;
                    host.sleep_ms(500);
                    continue;
                }
                if !handled {
                    return Ok(AdOutcome::NotInAd);
                }
                host.log(&format!(
                    "focus unreadable after {}s; leaving ad loop",
                    elapsed / 1000
                ));
                host.sleep_ms(800);
                return Ok(AdOutcome::Closed {
                    elapsed_ms: elapsed,
                });
            }
            AdFocus::External(component) => {
                unknown_focus_streak = 0;
                handled = true;
                blame_redirect(
                    host,
                    &component,
                    now,
                    cfg,
                    &mut last_tap,
                    &mut bad_spots,
                    &mut reveal_allowed,
                );
                if elapsed > cfg.timeout_ms {
                    host.log(&format!(
                        "stuck in external screen {component} after {}s; giving up",
                        elapsed / 1000
                    ));
                    if let Ok(img) = host.capture() {
                        let detail = AdEvidence {
                            activity: component.clone(),
                            elapsed_ms: elapsed,
                            frame_width: img.width,
                            frame_height: img.height,
                            back_presses,
                            store_returns,
                            dead_control: false,
                            bad_spots: bad_spots.iter().map(|&(s, _, _)| s).collect(),
                            last_candidates: Vec::new(),
                        }
                        .to_detail_string();
                        host.record_unknown(&img, "ad_without_known_control", &detail);
                    }
                    if can_back {
                        host.back()?;
                    }
                    host.sleep_ms(1_500);
                    return Ok(AdOutcome::GaveUp {
                        elapsed_ms: elapsed,
                    });
                }
                if is_billing_component(&component) {
                    if can_back {
                        host.log(&format!(
                            "hostile billing screen {component}; pressing Back"
                        ));
                        host.back()?;
                    } else {
                        host.log(&format!(
                            "hostile billing screen {component}; no Back on this platform, switching back to the game"
                        ));
                        host.return_to_game()?;
                    }
                    host.sleep_ms(1_500);
                    continue;
                }
                store_returns += 1;
                if can_back && store_returns % 3 == 0 {
                    host.log(&format!("still in {component}; pressing Back"));
                    host.back()?;
                } else {
                    host.log(&format!(
                        "redirected to {component}; switching back to the game"
                    ));
                    host.return_to_game()?;
                }
                host.sleep_ms(1_500);
            }
            AdFocus::GameAd(activity) => {
                unknown_focus_streak = 0;
                if !handled {
                    host.log(&format!(
                        "{activity} on screen; waiting for its close control"
                    ));
                }
                handled = true;
                let hostile = is_billing_component(&activity);
                let browser = !hostile && is_ad_browser(&activity);
                if hostile || browser {
                    blame_redirect(
                        host,
                        &activity,
                        now,
                        cfg,
                        &mut last_tap,
                        &mut bad_spots,
                        &mut reveal_allowed,
                    );
                    if elapsed > cfg.timeout_ms {
                        let label = if hostile {
                            "hostile billing activity"
                        } else {
                            "ad browser activity"
                        };
                        host.log(&format!(
                            "stuck in {label} {activity} after {}s; giving up",
                            elapsed / 1000
                        ));
                        if let Ok(img) = host.capture() {
                            let detail = AdEvidence {
                                activity: activity.clone(),
                                elapsed_ms: elapsed,
                                frame_width: img.width,
                                frame_height: img.height,
                                back_presses,
                                store_returns,
                                dead_control: false,
                                bad_spots: bad_spots.iter().map(|&(s, _, _)| s).collect(),
                                last_candidates: Vec::new(),
                            }
                            .to_detail_string();
                            host.record_unknown(&img, "ad_without_known_control", &detail);
                        }
                        if can_back {
                            host.back()?;
                        }
                        host.sleep_ms(2_000);
                        return Ok(AdOutcome::GaveUp {
                            elapsed_ms: elapsed,
                        });
                    }
                    if hostile {
                        if can_back {
                            host.log(&format!(
                                "hostile billing activity {activity}; pressing Back"
                            ));
                            host.back()?;
                            host.sleep_ms(1_500);
                        } else {
                            // No Back: never tap inside a billing screen; wait (bounded by
                            // timeout_ms above) for it to go away.
                            host.sleep_ms(cfg.poll_ms);
                        }
                    } else if can_back {
                        host.log(&format!("{activity} is an ad's browser; pressing Back"));
                        host.back()?;
                        host.sleep_ms(1_500);
                    } else {
                        host.log(&format!(
                            "{activity} is an ad's browser; no Back on this platform, switching back to the game"
                        ));
                        host.return_to_game()?;
                        host.sleep_ms(1_500);
                    }
                    continue;
                }
                let img = host.capture()?;
                let radius = ((cfg.blacklist_radius_px as f32 * img.width as f32 / 540.0).round()
                    as i32)
                    .max(cfg.blacklist_radius_px);
                let near_spot = |a: (i32, i32), b: (i32, i32)| {
                    (a.0 - b.0).abs() < radius && (a.1 - b.1).abs() < radius
                };
                let blocked = |c: &Candidate| {
                    bad_spots.iter().any(|&(s, scope, _)| {
                        near_spot(s, (c.x, c.y)) && scope.is_none_or(|only| only == c.kind)
                    }) || dead_spots.iter().any(|&(s, _)| near_spot(s, (c.x, c.y)))
                };
                let allow_pill_wait = elapsed < cfg.pill_wait_max_ms;
                let (action, candidates) = pipeline.scan_until(&img, |c| {
                    if blocked(c) {
                        return None;
                    }
                    if c.kind == DetectorKind::FastForward {
                        if fast_forward_ready(&img, c.x, c.y) {
                            return Some(ControlAction::Tap(*c));
                        }
                        if allow_pill_wait {
                            return Some(ControlAction::WaitPill(*c));
                        }
                        return None;
                    }
                    Some(ControlAction::Tap(*c))
                });
                let evidence = |dead_control: bool, back_presses: usize| AdEvidence {
                    activity: activity.clone(),
                    elapsed_ms: elapsed,
                    frame_width: img.width,
                    frame_height: img.height,
                    back_presses,
                    store_returns,
                    dead_control,
                    bad_spots: bad_spots.iter().map(|&(s, _, _)| s).collect(),
                    last_candidates: candidates.clone(),
                };
                if elapsed > cfg.timeout_ms {
                    let detail = evidence(false, back_presses).to_detail_string();
                    if can_back {
                        host.log(&format!(
                            "no close control after {}s; pressing Back",
                            elapsed / 1000
                        ));
                    } else {
                        host.log(&format!(
                            "no close control after {}s; giving up (no Back on this platform)",
                            elapsed / 1000
                        ));
                    }
                    host.record_unknown(&img, "ad_without_known_control", &detail);
                    if can_back {
                        host.back()?;
                    }
                    host.sleep_ms(2_000);
                    return Ok(AdOutcome::GaveUp {
                        elapsed_ms: elapsed,
                    });
                }
                if let Some(ControlAction::WaitPill(c)) = action {
                    host.log(&format!(
                        "skip pill at ({}, {}) still counting down",
                        c.x, c.y
                    ));
                    host.sleep_ms(1_000);
                    continue;
                }
                let mut dead_control_hit = false;
                if let Some(ControlAction::Tap(c)) = action {
                    let (x, y, kind) = (c.x, c.y, c.kind);
                    let existing_idx = tapped_spots.iter().position(|&(prev, prev_kind, _, _)| {
                        near_spot(prev, (x, y)) && prev_kind == kind
                    });
                    let prev_count = match existing_idx {
                        Some(idx)
                            if now.saturating_sub(tapped_spots[idx].3) < cfg.dead_spot_ttl_ms =>
                        {
                            tapped_spots[idx].2
                        }
                        _ => 0,
                    };
                    if prev_count >= cfg.max_taps_per_spot {
                        // Already tapped max_taps_per_spot times with no effect: mark dead
                        // temporarily (expires for carousels) and escalate to Back.
                        host.log(&format!(
                            "{kind} at ({x}, {y}) had no effect after {} taps; marking dead for {}s",
                            cfg.max_taps_per_spot,
                            cfg.dead_spot_ttl_ms / 1000
                        ));
                        dead_spots.push(((x, y), now + cfg.dead_spot_ttl_ms));
                        if let Some(idx) = existing_idx {
                            tapped_spots.swap_remove(idx);
                        }
                        dead_control_hit = true;
                    } else if control_taps < cfg.max_control_taps {
                        // Prefer tapping a fresh visible control over blindly pressing Back at
                        // 20 s or after 3 taps, up to max_control_taps so runaway false hits
                        // still escalate.
                        control_taps += 1;
                        let new_count = prev_count + 1;
                        // A person notices the control and reaches for it (before it fades).
                        host.sleep_ms(rng.range_u64(cfg.react_ms.0, cfg.react_ms.1));
                        let (tx, ty) = jitter_tap(x, y, 3, rng);
                        host.log(&format!(
                            "tapping {kind} at ({tx}, {ty}) after {}s",
                            elapsed / 1000
                        ));
                        host.tap(tx, ty)?;
                        let tap_ms = host.now_ms();
                        match existing_idx {
                            Some(idx) => tapped_spots[idx] = ((x, y), kind, new_count, tap_ms),
                            None => tapped_spots.push(((x, y), kind, new_count, tap_ms)),
                        }
                        last_tap = Some(LastTap {
                            spot: (x, y),
                            kind: Some(kind),
                            at_ms: tap_ms,
                            reveal: false,
                        });
                        host.sleep_ms(1_500);
                        continue;
                    }
                }
                let escalate = dead_control_hit
                    || control_taps >= cfg.back_after_taps
                    || elapsed >= cfg.back_after_ms;
                let back_ready = can_back
                    && back_presses < cfg.max_back_presses
                    && last_back_ms.is_none_or(|t| now.saturating_sub(t) >= cfg.back_cooldown_ms);
                // Without Back the evidence is still recorded once; the handler keeps
                // tapping/revealing until the timeout instead of pretending Back worked.
                if escalate && (back_ready || !can_back) && !escalation_recorded {
                    escalation_recorded = true;
                    let detail = evidence(dead_control_hit, back_presses).to_detail_string();
                    host.record_unknown(&img, "ad_escalation", &detail);
                }
                if escalate && back_ready {
                    back_presses += 1;
                    last_back_ms = Some(now);
                    host.log(&format!(
                        "escalating to Back (#{back_presses}) after {}s",
                        elapsed / 1000
                    ));
                    host.back()?;
                    host.sleep_ms(cfg.poll_ms);
                    continue;
                }
                let reveal_due =
                    last_reveal.is_none_or(|t| now.saturating_sub(t) >= cfg.reveal_every_ms);
                if reveal_allowed && elapsed >= cfg.reveal_after_ms && reveal_due {
                    last_reveal = Some(now);
                    let x = (img.width as f32 * 0.05).round() as i32;
                    let y = (img.height as f32 * 0.45).round() as i32;
                    let (tx, ty) = jitter_tap(x, y, 6, rng);
                    host.log(&format!(
                        "tapping blank edge ({tx}, {ty}) to reveal controls"
                    ));
                    host.tap(tx.max(2), ty)?;
                    last_tap = Some(LastTap {
                        spot: (x, y),
                        kind: None,
                        at_ms: host.now_ms(),
                        reveal: true,
                    });
                    host.sleep_ms(400);
                    continue;
                }
                host.sleep_ms(cfg.poll_ms);
            }
        }
    }
}
