//! Unattended ad handling, the way a player does it: wait for the ad's own close or skip
//! control and tap it; if the ad jumps to a store (a normal ad feature, often triggered
//! by a tap), switch straight back to the game and never tap that spot again for this ad.
//!
//! Call [`handle_ad_focus`] at startup, before any tutorial/popup tap, on stuck streaks
//! and every ~10 s. The device is behind [`AdDevice`] so the state machine is host-tested
//! with a mock and a virtual clock. [`DeviceAd`] implements [`AdDevice`] for any
//! [`Device<T>`] (adb from the PC or a local shell on the phone).

use crate::adb::{Device, Focus};
use crate::contract::epoch_ms;
use crate::humanizer::{jitter_tap, SeededRng};
use crate::transport::{DeviceTransport, TransportError};
use crate::vision::{find_close_x, find_corner_disc_button, find_skip_glyph, RgbImage};
use crate::watch::UnknownRecorder;
use std::time::{Duration, Instant};

/// What the handler needs from the device and runner.
pub trait AdDevice {
    type Error;
    fn focus(&mut self) -> Result<Focus, Self::Error>;
    fn capture(&mut self) -> Result<RgbImage, Self::Error>;
    fn tap(&mut self, x: i32, y: i32) -> Result<(), Self::Error>;
    fn back(&mut self) -> Result<(), Self::Error>;
    /// Bring the game's task forward (launcher intent); relaunching cannot close an ad
    /// that lives inside the game's task, but it does leave a store redirect.
    fn return_to_game(&mut self) -> Result<(), Self::Error>;
    fn sleep_ms(&mut self, ms: u64);
    /// Monotonic milliseconds (virtual in tests).
    fn now_ms(&mut self) -> u64;
    /// Keep evidence of an ad no detector understands (e.g. `artifacts/unknown/`).
    fn record_unknown(&mut self, _frame: &RgbImage, _reason: &str, _detail: &str) {}
}

/// [`AdDevice`] over a real [`Device<T>`] on any transport. The crate has no PNG decoder,
/// so the bot passes its own (`decode_png`). With a recorder, ads nobody understands are
/// saved (the last captured PNG) to `artifacts/unknown/`.
pub struct DeviceAd<'a, T, F>
where
    T: DeviceTransport,
    F: FnMut(&[u8]) -> Option<RgbImage>,
{
    device: &'a Device<T>,
    package: &'a str,
    game_activities: &'a [&'a str],
    decode_png: F,
    recorder: Option<&'a mut UnknownRecorder>,
    last_png: Vec<u8>,
    started: Instant,
    virtual_ms: Option<u64>,
}

impl<'a, T, F> DeviceAd<'a, T, F>
where
    T: DeviceTransport,
    F: FnMut(&[u8]) -> Option<RgbImage>,
{
    pub fn new(
        device: &'a Device<T>,
        package: &'a str,
        game_activities: &'a [&'a str],
        decode_png: F,
    ) -> Self {
        Self {
            device,
            package,
            game_activities,
            decode_png,
            recorder: None,
            last_png: Vec::new(),
            started: Instant::now(),
            virtual_ms: None,
        }
    }

    pub fn with_recorder(mut self, recorder: &'a mut UnknownRecorder) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// Sleeps advance a counter instead of blocking (dry runs and tests).
    pub fn with_virtual_clock(mut self) -> Self {
        self.virtual_ms = Some(0);
        self
    }
}

impl<T, F> AdDevice for DeviceAd<'_, T, F>
where
    T: DeviceTransport,
    F: FnMut(&[u8]) -> Option<RgbImage>,
{
    type Error = TransportError;

    fn focus(&mut self) -> Result<Focus, TransportError> {
        self.device.focus(self.package, self.game_activities)
    }

    fn capture(&mut self) -> Result<RgbImage, TransportError> {
        let png = self.device.screencap_png()?;
        let img =
            (self.decode_png)(&png).ok_or(TransportError::InvalidScreencap { len: png.len() })?;
        self.last_png = png;
        Ok(img)
    }

    fn tap(&mut self, x: i32, y: i32) -> Result<(), TransportError> {
        self.device.tap(x, y)
    }

    fn back(&mut self) -> Result<(), TransportError> {
        self.device.keyevent_back()
    }

    fn return_to_game(&mut self) -> Result<(), TransportError> {
        self.device.launch(self.package)
    }

    fn sleep_ms(&mut self, ms: u64) {
        match &mut self.virtual_ms {
            Some(now) => *now += ms,
            None => std::thread::sleep(Duration::from_millis(ms)),
        }
    }

    fn now_ms(&mut self) -> u64 {
        self.virtual_ms
            .unwrap_or_else(|| self.started.elapsed().as_millis() as u64)
    }

    fn record_unknown(&mut self, _frame: &RgbImage, reason: &str, detail: &str) {
        if let Some(rec) = self.recorder.as_deref_mut() {
            rec.record(epoch_ms(), &self.last_png, reason, detail);
        }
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
    /// Minimum gap between Back escalations so Back is not spammed every poll.
    pub back_cooldown_ms: u64,
    pub max_back_presses: usize,
    /// Tapping the same spot this many times without leaving the ad marks it dead and
    /// escalates to Back.
    pub max_taps_per_spot: usize,
    /// Dead spots expire after this long so carousel ads ("Ad 1 of 2" -> "Ad 2 of 2")
    /// that reuse the same skip position ~5 s later can still be tapped.
    pub dead_spot_ttl_ms: u64,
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
            back_cooldown_ms: 10_000,
            max_back_presses: 3,
            max_taps_per_spot: 2,
            dead_spot_ttl_ms: 4_000,
            react_ms: (300, 800),
            poll_ms: 1_500,
            blacklist_radius_px: 30,
        }
    }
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
    /// No known control appeared before the timeout; evidence recorded, Back pressed.
    /// The runner calls the handler again if the ad stays.
    GaveUp { elapsed_ms: u64 },
}

struct LastTap {
    spot: (i32, i32),
    at_ms: u64,
    reveal: bool,
}

/// Deals with whatever non-game activity has focus. See the module docs.
pub fn handle_ad_focus<D: AdDevice>(
    dev: &mut D,
    cfg: &AdConfig,
    rng: &mut SeededRng,
) -> Result<AdOutcome, D::Error> {
    let started = dev.now_ms();
    let mut handled = false;
    let mut back_presses = 0usize;
    let mut last_back_ms: Option<u64> = None;
    let mut escalation_recorded = false;
    let mut store_returns = 0usize;
    let mut last_reveal: Option<u64> = None;
    let mut last_tap: Option<LastTap> = None;
    let mut last_control_spot: Option<((i32, i32), usize)> = None;
    let mut bad_spots: Vec<(i32, i32)> = Vec::new();
    let mut dead_spots: Vec<((i32, i32), u64)> = Vec::new();
    let mut reveal_allowed = true;
    loop {
        let now = dev.now_ms();
        let elapsed = now.saturating_sub(started);
        dead_spots.retain(|&(_, until)| now < until);
        match dev.focus()? {
            Focus::Game | Focus::Unknown => {
                if !handled {
                    return Ok(AdOutcome::NotInAd);
                }
                eprintln!("[ad] back in game after {}s", elapsed / 1000);
                dev.sleep_ms(800);
                return Ok(AdOutcome::Closed {
                    elapsed_ms: elapsed,
                });
            }
            Focus::External(component) => {
                handled = true;
                if let Some(tap) = last_tap.take() {
                    if now.saturating_sub(tap.at_ms) <= cfg.redirect_blame_ms {
                        if tap.reveal {
                            reveal_allowed = false;
                        } else {
                            bad_spots.push(tap.spot);
                        }
                        eprintln!(
                            "[ad] tap at ({}, {}) opened {component}; not tapping there again",
                            tap.spot.0, tap.spot.1
                        );
                    }
                }
                if is_billing_component(&component) {
                    eprintln!("[ad] hostile billing screen {component}; pressing Back");
                    dev.back()?;
                    dev.sleep_ms(1_500);
                    continue;
                }
                store_returns += 1;
                if store_returns.is_multiple_of(3) {
                    eprintln!("[ad] still in {component}; pressing Back");
                    dev.back()?;
                } else {
                    eprintln!("[ad] redirected to {component}; switching back to the game");
                    dev.return_to_game()?;
                }
                dev.sleep_ms(1_500);
            }
            Focus::GameAd(activity) => {
                if !handled {
                    eprintln!("[ad] {activity} on screen; waiting for its close control");
                }
                handled = true;
                if is_billing_component(&activity) {
                    if let Some(tap) = last_tap.take() {
                        if now.saturating_sub(tap.at_ms) <= cfg.redirect_blame_ms && !tap.reveal {
                            bad_spots.push(tap.spot);
                        }
                    }
                    eprintln!("[ad] hostile billing activity {activity}; pressing Back");
                    dev.back()?;
                    dev.sleep_ms(1_500);
                    continue;
                }
                let img = dev.capture()?;
                if elapsed > cfg.timeout_ms {
                    eprintln!(
                        "[ad] no close control after {}s; pressing Back",
                        elapsed / 1000
                    );
                    let detail = format!("activity={activity} waited={}s", elapsed / 1000);
                    dev.record_unknown(&img, "ad_without_known_control", &detail);
                    dev.back()?;
                    dev.sleep_ms(2_000);
                    return Ok(AdOutcome::GaveUp {
                        elapsed_ms: elapsed,
                    });
                }
                let radius = (cfg.blacklist_radius_px as f32 * img.width as f32 / 540.0) as i32;
                let near_spot = |a: (i32, i32), b: (i32, i32)| {
                    (a.0 - b.0).abs() < radius && (a.1 - b.1).abs() < radius
                };
                let blocked = |x: i32, y: i32| {
                    bad_spots.iter().any(|&s| near_spot(s, (x, y)))
                        || dead_spots.iter().any(|&(s, _)| near_spot(s, (x, y)))
                };
                let button = [
                    find_close_x(&img).map(|(x, y, _)| (x, y, "close X")),
                    find_skip_glyph(&img).map(|(x, y, _)| (x, y, "skip")),
                    find_corner_disc_button(&img).map(|(x, y, _)| (x, y, "round button")),
                ]
                .into_iter()
                .flatten()
                .find(|&(x, y, _)| !blocked(x, y));

                let mut dead_control_hit = false;
                if let Some((x, y, kind)) = button {
                    let count = match last_control_spot {
                        Some((prev, n)) if near_spot(prev, (x, y)) => n + 1,
                        _ => 1,
                    };
                    if count > cfg.max_taps_per_spot {
                        // Already tapped max_taps_per_spot times with no effect: mark dead
                        // temporarily (expires for carousels) and escalate to Back.
                        eprintln!(
                            "[ad] {kind} at ({x}, {y}) had no effect after {} taps; marking dead for {}s",
                            cfg.max_taps_per_spot,
                            cfg.dead_spot_ttl_ms / 1000
                        );
                        dead_spots.push(((x, y), now + cfg.dead_spot_ttl_ms));
                        last_control_spot = None;
                        dead_control_hit = true;
                    } else {
                        last_control_spot = Some(((x, y), count));
                        // A person notices the control and reaches for it (before it fades).
                        dev.sleep_ms(rng.range_u64(cfg.react_ms.0, cfg.react_ms.1));
                        let (tx, ty) = jitter_tap(x, y, 3, rng);
                        eprintln!(
                            "[ad] tapping {kind} at ({tx}, {ty}) after {}s",
                            elapsed / 1000
                        );
                        dev.tap(tx, ty)?;
                        last_tap = Some(LastTap {
                            spot: (x, y),
                            at_ms: dev.now_ms(),
                            reveal: false,
                        });
                        dev.sleep_ms(1_500);
                        continue;
                    }
                }
                let back_ready = back_presses < cfg.max_back_presses
                    && last_back_ms.is_none_or(|t| now.saturating_sub(t) >= cfg.back_cooldown_ms);
                if back_ready && (dead_control_hit || elapsed >= cfg.back_after_ms) {
                    if !escalation_recorded {
                        escalation_recorded = true;
                        let detail = format!(
                            "activity={activity} waited={}s dead_control={dead_control_hit}",
                            elapsed / 1000
                        );
                        dev.record_unknown(&img, "ad_escalation", &detail);
                    }
                    back_presses += 1;
                    last_back_ms = Some(now);
                    eprintln!(
                        "[ad] escalating to Back (#{back_presses}) after {}s",
                        elapsed / 1000
                    );
                    dev.back()?;
                    dev.sleep_ms(cfg.poll_ms);
                    continue;
                }
                let reveal_due =
                    last_reveal.is_none_or(|t| now.saturating_sub(t) >= cfg.reveal_every_ms);
                if reveal_allowed && elapsed >= cfg.reveal_after_ms && reveal_due {
                    last_reveal = Some(now);
                    let x = (img.width as f32 * 0.05).round() as i32;
                    let y = (img.height as f32 * 0.45).round() as i32;
                    let (tx, ty) = jitter_tap(x, y, 6, rng);
                    eprintln!("[ad] tapping blank edge ({tx}, {ty}) to reveal controls");
                    dev.tap(tx.max(2), ty)?;
                    last_tap = Some(LastTap {
                        spot: (x, y),
                        at_ms: dev.now_ms(),
                        reveal: true,
                    });
                    dev.sleep_ms(400);
                    continue;
                }
                dev.sleep_ms(cfg.poll_ms);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::{MockTransport, PNG};
    use crate::vision::fixtures::{draw_disc, draw_x, WHITE};
    use std::collections::VecDeque;

    /// Scripted device: focus and frames are consumed per call (the last one repeats).
    struct Mock {
        focus: VecDeque<Focus>,
        frames: VecDeque<RgbImage>,
        clock: u64,
        taps: Vec<(i32, i32)>,
        backs: usize,
        returns: usize,
        recorded: Vec<String>,
    }

    impl Mock {
        fn new(focus: Vec<Focus>, frames: Vec<RgbImage>) -> Self {
            Self {
                focus: focus.into(),
                frames: frames.into(),
                clock: 0,
                taps: Vec::new(),
                backs: 0,
                returns: 0,
                recorded: Vec::new(),
            }
        }
    }

    fn pop_or_last<T: Clone>(q: &mut VecDeque<T>) -> T {
        if q.len() > 1 {
            q.pop_front().unwrap_or_else(|| unreachable!())
        } else {
            q.front().cloned().unwrap_or_else(|| unreachable!())
        }
    }

    impl AdDevice for Mock {
        type Error = String;
        fn focus(&mut self) -> Result<Focus, String> {
            Ok(pop_or_last(&mut self.focus))
        }
        fn capture(&mut self) -> Result<RgbImage, String> {
            Ok(pop_or_last(&mut self.frames))
        }
        fn tap(&mut self, x: i32, y: i32) -> Result<(), String> {
            self.taps.push((x, y));
            Ok(())
        }
        fn back(&mut self) -> Result<(), String> {
            self.backs += 1;
            Ok(())
        }
        fn return_to_game(&mut self) -> Result<(), String> {
            self.returns += 1;
            Ok(())
        }
        fn sleep_ms(&mut self, ms: u64) {
            self.clock += ms;
        }
        fn now_ms(&mut self) -> u64 {
            self.clock
        }
        fn record_unknown(&mut self, _frame: &RgbImage, reason: &str, _detail: &str) {
            self.recorded.push(reason.to_string());
        }
    }

    fn ad() -> Focus {
        Focus::GameAd("com.applovin.adview.AppLovinFullscreenActivity".into())
    }

    fn near(p: (i32, i32), x: i32, y: i32) -> bool {
        (p.0 - x).abs() <= 6 && (p.1 - y).abs() <= 6
    }

    #[test]
    fn does_nothing_when_game_has_focus() {
        let mut dev = Mock::new(vec![Focus::Game], vec![RgbImage::new(120, 200, WHITE)]);
        let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SeededRng::new(1));
        assert_eq!(out, Ok(AdOutcome::NotInAd));
        assert!(dev.taps.is_empty() && dev.backs == 0);
    }

    #[test]
    fn taps_close_x_then_returns() {
        let mut frame = RgbImage::new(540, 960, WHITE);
        draw_x(&mut frame, 500, 50, 10);
        let mut dev = Mock::new(vec![ad(), Focus::Game], vec![frame]);
        let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SeededRng::new(2));
        assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
        assert_eq!(dev.taps.len(), 1);
        assert!(near(dev.taps[0], 500, 50), "{:?}", dev.taps);
    }

    #[test]
    fn store_redirect_blacklists_spot_and_switches_back() {
        // The X is a trap that opens the store; the faded disc is the real control.
        let mut frame = RgbImage::new(540, 960, WHITE);
        draw_x(&mut frame, 500, 50, 10);
        draw_disc(&mut frame, 60, 60, 15);
        let store = Focus::External("com.android.vending/.AssetBrowserActivity".into());
        let mut dev = Mock::new(
            vec![ad(), store, ad(), Focus::Game],
            vec![frame.clone(), frame],
        );
        let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SeededRng::new(3));
        assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
        assert_eq!(dev.returns, 1);
        assert_eq!(dev.taps.len(), 2, "{:?}", dev.taps);
        assert!(near(dev.taps[0], 500, 50), "{:?}", dev.taps);
        assert!(near(dev.taps[1], 60, 60), "{:?}", dev.taps);
    }

    #[test]
    fn unknown_ad_gets_reveal_taps_bounded_back_and_evidence() {
        let mut dev = Mock::new(vec![ad()], vec![RgbImage::new(120, 200, WHITE)]);
        let cfg = AdConfig::default();
        let out = handle_ad_focus(&mut dev, &cfg, &mut SeededRng::new(4));
        assert!(matches!(out, Ok(AdOutcome::GaveUp { elapsed_ms }) if elapsed_ms > cfg.timeout_ms));
        assert_eq!(
            dev.recorded,
            vec![
                "ad_escalation".to_string(),
                "ad_without_known_control".to_string(),
            ]
        );
        // Reveal taps hit the left edge only.
        assert!(
            dev.taps.len() >= 10 && dev.taps.iter().all(|&(x, _)| x <= 15),
            "{:?}",
            dev.taps
        );
        assert_eq!(dev.backs, cfg.max_back_presses + 1);
    }

    #[test]
    fn dead_control_escalates_to_back_and_expires_for_carousel() {
        let mut frame = RgbImage::new(540, 960, WHITE);
        draw_x(&mut frame, 500, 50, 10);
        // Control stays unresponsive for 2 taps -> 3rd loop marks dead + presses Back + saves
        // escalation frame; after dead_spot_ttl_ms (~4 s), the carousel's next skip at the
        // same spot is tapped again and closes the ad.
        let mut dev = Mock::new(
            vec![ad(), ad(), ad(), ad(), ad(), ad(), Focus::Game],
            vec![frame],
        );
        let cfg = AdConfig {
            reveal_after_ms: 60_000, // isolate dead-spot expiry without reveal taps
            ..AdConfig::default()
        };
        let out = handle_ad_focus(&mut dev, &cfg, &mut SeededRng::new(5));
        assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
        assert_eq!(dev.backs, 1);
        assert_eq!(dev.recorded, vec!["ad_escalation".to_string()]);
        // Two initial taps + one tap after the dead spot expired.
        assert_eq!(dev.taps.len(), 3, "{:?}", dev.taps);
        assert!(dev.taps.iter().all(|&p| near(p, 500, 50)));
    }

    #[test]
    fn billing_activity_is_hostile_and_purchase_guard_replaces_spot_with_back() {
        assert!(is_billing_component(
            "com.android.vending/com.google.android.finsky.billing.lightpurchase.IabV3Activity"
        ));
        assert!(is_billing_component(
            "com.android.billingclient.api.ProxyBillingActivity"
        ));
        assert!(!is_billing_component(
            "com.android.vending/.AssetBrowserActivity"
        ));

        // Billing screen in handle_ad_focus gets Back immediately, never return_to_game or tap.
        let billing = Focus::External(
            "com.android.vending/com.google.android.finsky.billing.lightpurchase.IabV3Activity"
                .into(),
        );
        let mut dev = Mock::new(
            vec![billing, Focus::Game],
            vec![RgbImage::new(540, 960, WHITE)],
        );
        let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SeededRng::new(6));
        assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
        assert_eq!(dev.backs, 1);
        assert_eq!(dev.returns, 0);
        assert!(dev.taps.is_empty());

        // PurchaseGuard prefers close X over fallback price button, and replaces blamed spots
        // with Back.
        let mut guard = PurchaseGuard::new();
        guard.record_tap(270, 720, 540, 1_000);
        assert_eq!(guard.on_billing_detected(2_500, 5_000), Some((270, 720)));
        assert!(guard.is_blocked(275, 722, 540, 30));

        let plain = RgbImage::new(540, 960, WHITE);
        assert_eq!(
            guard.choose_popup_dismiss(&plain, (272, 718), 30),
            PopupAction::Back
        );

        let mut with_x = RgbImage::new(540, 960, WHITE);
        draw_x(&mut with_x, 500, 50, 10);
        assert!(matches!(
            guard.choose_popup_dismiss(&with_x, (272, 718), 30),
            PopupAction::Tap(x, y) if (x - 500).abs() <= 2 && (y - 50).abs() <= 2
        ));
    }

    const AD_FOCUS: &str = "  mFocusedApp=ActivityRecord{495 u0 com.example.game/com.applovin.adview.AppLovinFullscreenActivity t19}";
    const GAME_FOCUS: &str =
        "  mFocusedApp=ActivityRecord{2 u0 com.example.game/com.unity3d.player.UnityPlayerActivity t19}";

    fn tapped(calls: &[String]) -> Vec<(i32, i32)> {
        calls
            .iter()
            .filter_map(|c| c.strip_prefix("shell:input tap "))
            .filter_map(|xy| {
                let (x, y) = xy.split_once(' ')?;
                Some((x.parse().ok()?, y.parse().ok()?))
            })
            .collect()
    }

    #[test]
    fn device_ad_closes_an_ad_through_a_transport() {
        let mock = MockTransport::new()
            .on(
                "dumpsys window",
                vec![
                    Ok(AD_FOCUS.as_bytes().to_vec()),
                    Ok(GAME_FOCUS.as_bytes().to_vec()),
                ],
            )
            .on("screencap -p", vec![Ok(PNG.to_vec())])
            .text("input tap", "");
        let device = Device::from_transport(mock);
        let mut frame = RgbImage::new(540, 960, WHITE);
        draw_x(&mut frame, 500, 50, 10);
        let acts = ["UnityPlayer"];
        let mut ad = DeviceAd::new(&device, "com.example.game", &acts, |png: &[u8]| {
            (png == PNG).then(|| frame.clone())
        })
        .with_virtual_clock();
        let out = handle_ad_focus(&mut ad, &AdConfig::default(), &mut SeededRng::new(2));
        assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
        let taps = tapped(&device.transport.calls());
        assert_eq!(taps.len(), 1);
        assert!(near(taps[0], 500, 50), "{taps:?}");
    }

    #[test]
    fn device_ad_records_unknown_ads_with_the_captured_png() {
        let artifacts = std::env::temp_dir().join(format!("adds-devad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&artifacts);
        let mock = MockTransport::new()
            .text("dumpsys window", AD_FOCUS)
            .on("screencap -p", vec![Ok(PNG.to_vec())])
            .text("input", "");
        let device = Device::from_transport(mock);
        let mut rec = UnknownRecorder::new(&artifacts, 60_000);
        let acts = ["UnityPlayer"];
        let mut ad = DeviceAd::new(&device, "com.example.game", &acts, |_: &[u8]| {
            Some(RgbImage::new(120, 200, WHITE))
        })
        .with_recorder(&mut rec)
        .with_virtual_clock();
        let out = handle_ad_focus(&mut ad, &AdConfig::default(), &mut SeededRng::new(4));
        assert!(matches!(out, Ok(AdOutcome::GaveUp { .. })), "{out:?}");
        let recorded = rec.take_recorded();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].reason, "ad_escalation");
        assert_eq!(recorded[1].reason, "ad_without_known_control");
        assert_eq!(std::fs::read(&recorded[1].path).ok().as_deref(), Some(PNG));
        assert!(device
            .transport
            .calls()
            .contains(&"shell:input keyevent 4".to_string()));
        let _ = std::fs::remove_dir_all(&artifacts);
    }
}
