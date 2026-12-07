//! Unattended ad handling, the way a player does it: wait for the ad's own close or skip
//! control and tap it; if the ad jumps to a store (a normal ad feature, often triggered
//! by a tap), switch straight back to the game and never tap that spot again for this ad.
//!
//! The detectors and the state machine ([`handle_ad_focus`]) live in the platform-neutral
//! `bot-ad-closer` crate and are re-exported here; this module only adapts devices to its
//! [`AdHost`] trait (also exported as [`AdDevice`] for older code):
//!
//! - [`DeviceAd`]: any Android [`Device<T>`] (adb from the PC or a local shell on the
//!   phone). Focus comes from `dumpsys window`, Back is `KEYCODE_BACK`.
//! - [`GameDeviceAd`]: any [`GameDevice`], including [`crate::ios::IosWdaDevice`]
//!   (`windows-ios`). iOS has no Back and only reports the foreground bundle id, so a
//!   game-screen check on the captured frame tells the game from an in-app ad.
//!
//! Call [`handle_ad_focus`] at startup, before any tutorial/popup tap, on stuck streaks
//! and every ~10 s.

use crate::adb::{Device, Focus};
use crate::contract::epoch_ms;
use crate::game_device::GameDevice;
use crate::transport::{DeviceTransport, TransportError};
use crate::vision::RgbImage;
use crate::watch::UnknownRecorder;
use std::time::{Duration, Instant};

pub use bot_ad_closer::AdHost as AdDevice;
pub use bot_ad_closer::{
    handle_ad_focus, handle_ad_focus_with_pipeline, is_billing_component, AdConfig, AdEvidence,
    AdFocus, AdHost, AdOutcome, DetectorPipeline, ExclusionZone, PopupAction, PurchaseGuard,
};

/// Maps the Android focus classification 1-to-1 onto the platform-neutral [`AdFocus`].
pub fn focus_to_ad_focus(focus: Focus) -> AdFocus {
    match focus {
        Focus::Game => AdFocus::Game,
        Focus::GameAd(activity) => AdFocus::GameAd(activity),
        Focus::External(component) => AdFocus::External(component),
        Focus::Unknown => AdFocus::Unknown,
    }
}

impl From<Focus> for AdFocus {
    fn from(focus: Focus) -> Self {
        focus_to_ad_focus(focus)
    }
}

/// Real or virtual (dry runs, tests) monotonic clock shared by the adapters.
struct AdClock {
    started: Instant,
    virtual_ms: Option<u64>,
}

impl AdClock {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            virtual_ms: None,
        }
    }

    fn sleep_ms(&mut self, ms: u64) {
        match &mut self.virtual_ms {
            Some(now) => *now += ms,
            None => std::thread::sleep(Duration::from_millis(ms)),
        }
    }

    fn now_ms(&self) -> u64 {
        self.virtual_ms
            .unwrap_or_else(|| self.started.elapsed().as_millis() as u64)
    }
}

fn record_png(recorder: &mut Option<&mut UnknownRecorder>, png: &[u8], reason: &str, detail: &str) {
    if let Some(rec) = recorder.as_deref_mut() {
        rec.record(epoch_ms(), png, reason, detail);
    }
}

/// [`AdHost`] over a real Android [`Device<T>`] on any transport. The crate has no PNG
/// decoder, so the bot passes its own (`decode_png`). With a recorder, ads nobody
/// understands are saved (the last captured PNG) to `artifacts/unknown/`.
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
    clock: AdClock,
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
            clock: AdClock::new(),
        }
    }

    pub fn with_recorder(mut self, recorder: &'a mut UnknownRecorder) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// Sleeps advance a counter instead of blocking (dry runs and tests).
    pub fn with_virtual_clock(mut self) -> Self {
        self.clock.virtual_ms = Some(0);
        self
    }
}

impl<T, F> AdHost for DeviceAd<'_, T, F>
where
    T: DeviceTransport,
    F: FnMut(&[u8]) -> Option<RgbImage>,
{
    type Error = TransportError;

    fn focus(&mut self) -> Result<AdFocus, TransportError> {
        self.device
            .focus(self.package, self.game_activities)
            .map(AdFocus::from)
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

    fn supports_back(&self) -> bool {
        true
    }

    fn return_to_game(&mut self) -> Result<(), TransportError> {
        self.device.launch(self.package)
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.clock.sleep_ms(ms);
    }

    fn now_ms(&mut self) -> u64 {
        self.clock.now_ms()
    }

    fn record_unknown(&mut self, _frame: &RgbImage, reason: &str, detail: &str) {
        record_png(&mut self.recorder, &self.last_png, reason, detail);
    }
}

/// Frame classifier: `true` when the frame is the game's own screen.
type GameCheck<'a> = Box<dyn FnMut(&RgbImage) -> bool + 'a>;

/// [`AdHost`] over any [`GameDevice`] — the adapter for `windows-ios`
/// ([`crate::ios::IosWdaDevice`]), and usable on Android when only the narrow trait is
/// available.
///
/// Focus contract (the platform reports only the foreground app id, not an activity):
/// - `foreground_app()` is another app → [`AdFocus::External`] (store, browser...).
/// - `foreground_app()` is unknown → [`AdFocus::Unknown`] (treated as the game).
/// - The game is in front and a [`Self::with_game_check`] closure is set → one frame is
///   captured and checked: `true` → [`AdFocus::Game`], `false` →
///   [`AdFocus::GameAd`]`(app_id)`. That frame is kept and returned by the next
///   [`AdHost::capture`] (no second screenshot); any tap, sleep or relaunch in between
///   discards it.
/// - The game is in front and no check is set → [`AdFocus::Game`]: without a frame
///   classifier only store redirects can be handled.
///
/// There is no system Back: [`AdHost::supports_back`] is `false`, [`AdHost::back`] does
/// nothing, and [`AdHost::return_to_game`] relaunches `app_id`.
pub struct GameDeviceAd<'a, D, F>
where
    D: GameDevice + ?Sized,
    F: FnMut(&[u8]) -> Option<RgbImage>,
{
    device: &'a mut D,
    app_id: &'a str,
    decode_png: F,
    game_check: Option<GameCheck<'a>>,
    recorder: Option<&'a mut UnknownRecorder>,
    last_png: Vec<u8>,
    pending_frame: Option<RgbImage>,
    clock: AdClock,
}

impl<'a, D, F> GameDeviceAd<'a, D, F>
where
    D: GameDevice + ?Sized,
    F: FnMut(&[u8]) -> Option<RgbImage>,
{
    pub fn new(device: &'a mut D, app_id: &'a str, decode_png: F) -> Self {
        Self {
            device,
            app_id,
            decode_png,
            game_check: None,
            recorder: None,
            last_png: Vec::new(),
            pending_frame: None,
            clock: AdClock::new(),
        }
    }

    pub fn with_recorder(mut self, recorder: &'a mut UnknownRecorder) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// Sleeps advance a counter instead of blocking (dry runs and tests).
    pub fn with_virtual_clock(mut self) -> Self {
        self.clock.virtual_ms = Some(0);
        self
    }

    /// Recognises the game's own screen (HUD, board, menu) on a captured frame; anything
    /// else while the game is in front is treated as an in-app ad.
    pub fn with_game_check<G: FnMut(&RgbImage) -> bool + 'a>(mut self, check: G) -> Self {
        self.game_check = Some(Box::new(check));
        self
    }

    fn screenshot(&mut self) -> Result<RgbImage, TransportError> {
        let png = self.device.screenshot_png()?;
        let img =
            (self.decode_png)(&png).ok_or(TransportError::InvalidScreencap { len: png.len() })?;
        self.last_png = png;
        Ok(img)
    }
}

impl<D, F> AdHost for GameDeviceAd<'_, D, F>
where
    D: GameDevice + ?Sized,
    F: FnMut(&[u8]) -> Option<RgbImage>,
{
    type Error = TransportError;

    fn focus(&mut self) -> Result<AdFocus, TransportError> {
        self.pending_frame = None;
        let Some(fg) = self.device.foreground_app()? else {
            return Ok(AdFocus::Unknown);
        };
        if fg != self.app_id {
            return Ok(AdFocus::External(fg));
        }
        if self.game_check.is_none() {
            return Ok(AdFocus::Game);
        }
        let frame = self.screenshot()?;
        let is_game = self.game_check.as_mut().is_some_and(|check| check(&frame));
        if is_game {
            Ok(AdFocus::Game)
        } else {
            self.pending_frame = Some(frame);
            Ok(AdFocus::GameAd(self.app_id.to_string()))
        }
    }

    fn capture(&mut self) -> Result<RgbImage, TransportError> {
        match self.pending_frame.take() {
            Some(frame) => Ok(frame),
            None => self.screenshot(),
        }
    }

    fn tap(&mut self, x: i32, y: i32) -> Result<(), TransportError> {
        self.pending_frame = None;
        GameDevice::tap(&mut *self.device, x, y)
    }

    fn back(&mut self) -> Result<(), TransportError> {
        Ok(())
    }

    fn supports_back(&self) -> bool {
        false
    }

    fn return_to_game(&mut self) -> Result<(), TransportError> {
        self.pending_frame = None;
        self.device.launch_app(self.app_id)
    }

    fn sleep_ms(&mut self, ms: u64) {
        self.pending_frame = None;
        self.clock.sleep_ms(ms);
    }

    fn now_ms(&mut self) -> u64 {
        self.clock.now_ms()
    }

    fn record_unknown(&mut self, _frame: &RgbImage, reason: &str, detail: &str) {
        record_png(&mut self.recorder, &self.last_png, reason, detail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::humanizer::{SeededRng, TimedPoint};
    use crate::transport::mock::{MockTransport, PNG};
    use crate::vision::fixtures::{draw_disc, draw_x, WHITE};
    use std::collections::VecDeque;

    fn near(p: (i32, i32), x: i32, y: i32) -> bool {
        (p.0 - x).abs() <= 6 && (p.1 - y).abs() <= 6
    }

    #[test]
    fn android_focus_maps_one_to_one() {
        assert_eq!(AdFocus::from(Focus::Game), AdFocus::Game);
        assert_eq!(
            focus_to_ad_focus(Focus::GameAd("a".into())),
            AdFocus::GameAd("a".into())
        );
        assert_eq!(
            focus_to_ad_focus(Focus::External("b".into())),
            AdFocus::External("b".into())
        );
        assert_eq!(focus_to_ad_focus(Focus::Unknown), AdFocus::Unknown);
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

    const APP: &str = "com.example.game";
    const GAME_GREEN: (u8, u8, u8) = (20, 200, 40);

    /// Scripted [`GameDevice`]: foreground ids and screenshots are consumed per call (the
    /// last one repeats). Screenshots are tags that the test's decoder maps to frames.
    struct MockGame {
        foreground: VecDeque<Option<String>>,
        shots: VecDeque<&'static [u8]>,
        screenshots: usize,
        taps: Vec<(i32, i32)>,
        launches: Vec<String>,
    }

    impl MockGame {
        fn new(foreground: &[&str], shots: &[&'static [u8]]) -> Self {
            Self {
                foreground: foreground.iter().map(|f| Some(f.to_string())).collect(),
                shots: shots.iter().copied().collect(),
                screenshots: 0,
                taps: Vec::new(),
                launches: Vec::new(),
            }
        }
    }

    fn pop_or_last<T: Clone>(q: &mut VecDeque<T>) -> Option<T> {
        if q.len() > 1 {
            q.pop_front()
        } else {
            q.front().cloned()
        }
    }

    impl GameDevice for MockGame {
        fn screenshot_png(&mut self) -> Result<Vec<u8>, TransportError> {
            self.screenshots += 1;
            Ok(pop_or_last(&mut self.shots).unwrap_or_default().to_vec())
        }
        fn tap(&mut self, x: i32, y: i32) -> Result<(), TransportError> {
            self.taps.push((x, y));
            Ok(())
        }
        fn drag(&mut self, _points: &[TimedPoint]) -> Result<(), TransportError> {
            Ok(())
        }
        fn foreground_app(&mut self) -> Result<Option<String>, TransportError> {
            Ok(pop_or_last(&mut self.foreground).flatten())
        }
        fn launch_app(&mut self, app_id: &str) -> Result<(), TransportError> {
            self.launches.push(app_id.to_string());
            Ok(())
        }
        fn installed_version(&mut self, _app_id: &str) -> Result<Option<String>, TransportError> {
            Ok(None)
        }
    }

    /// `b"game"` is the game's own (green) screen; `b"x"` an ad with a close X; `b"trap"`
    /// an ad whose X opens the store while the faded corner disc is the real control.
    fn decode(png: &[u8]) -> Option<RgbImage> {
        match png {
            b"game" => Some(RgbImage::new(540, 960, GAME_GREEN)),
            b"x" => {
                let mut frame = RgbImage::new(540, 960, WHITE);
                draw_x(&mut frame, 500, 50, 10);
                Some(frame)
            }
            b"trap" => {
                let mut frame = RgbImage::new(540, 960, WHITE);
                draw_x(&mut frame, 500, 50, 10);
                draw_disc(&mut frame, 60, 60, 15);
                Some(frame)
            }
            _ => None,
        }
    }

    fn is_game(frame: &RgbImage) -> bool {
        frame.pixel(0, 0) == GAME_GREEN
    }

    #[test]
    fn game_device_ad_closes_an_ad_via_close_x_without_back() {
        let mut dev = MockGame::new(&[APP], &[b"x", b"game"]);
        let out = {
            let mut ad = GameDeviceAd::new(&mut dev, APP, decode)
                .with_game_check(is_game)
                .with_virtual_clock();
            assert!(!ad.supports_back());
            handle_ad_focus(&mut ad, &AdConfig::default(), &mut SeededRng::new(2))
        };
        assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
        assert_eq!(dev.taps.len(), 1, "{:?}", dev.taps);
        assert!(near(dev.taps[0], 500, 50), "{:?}", dev.taps);
        // focus() captured the ad frame and capture() reused it: one shot per focus check.
        assert_eq!(dev.screenshots, 2);
        assert!(dev.launches.is_empty());
    }

    #[test]
    fn game_device_ad_leaves_store_redirect_and_blacklists_the_trap() {
        let mut dev = MockGame::new(
            &[APP, "com.apple.AppStore", APP],
            &[b"trap", b"trap", b"game"],
        );
        let out = {
            let mut ad = GameDeviceAd::new(&mut dev, APP, decode)
                .with_game_check(is_game)
                .with_virtual_clock();
            handle_ad_focus(&mut ad, &AdConfig::default(), &mut SeededRng::new(3))
        };
        assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
        assert_eq!(dev.launches, vec![APP.to_string()]);
        assert_eq!(dev.taps.len(), 2, "{:?}", dev.taps);
        assert!(near(dev.taps[0], 500, 50), "{:?}", dev.taps);
        assert!(near(dev.taps[1], 60, 60), "{:?}", dev.taps);
    }

    #[test]
    fn game_device_ad_without_game_check_only_sees_redirects() {
        let mut dev = MockGame::new(&[APP], &[b"x"]);
        let out = {
            let mut ad = GameDeviceAd::new(&mut dev, APP, decode).with_virtual_clock();
            handle_ad_focus(&mut ad, &AdConfig::default(), &mut SeededRng::new(1))
        };
        assert!(matches!(out, Ok(AdOutcome::NotInAd)), "{out:?}");
        assert_eq!(dev.screenshots, 0);
        assert!(dev.taps.is_empty());
    }
}
