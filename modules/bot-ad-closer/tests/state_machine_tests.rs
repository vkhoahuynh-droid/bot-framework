//! State-machine tests ported from `rust-android-driver/src/ad.rs`, plus iOS (no Back),
//! exclusion-zone, custom-detector and telemetry coverage.

use bot_ad_closer::image::fixtures::{draw_chevron, draw_disc, draw_fast_forward, draw_x, WHITE};
use bot_ad_closer::{
    handle_ad_focus, handle_ad_focus_with_pipeline, is_ad_browser, is_billing_component,
    spot_tolerance, AdConfig, AdEvidence, AdFocus, AdHost, AdOutcome, Candidate, CloseXDetector,
    Detector, DetectorKind, DetectorPipeline, ExclusionZone, PopupAction, PurchaseGuard, RgbImage,
    SplitMixRng,
};
use std::cell::Cell;
use std::collections::VecDeque;
use std::rc::Rc;

/// Scripted host: focus and frames are consumed per call (the last one repeats).
struct Mock {
    focus: VecDeque<AdFocus>,
    frames: VecDeque<RgbImage>,
    clock: u64,
    taps: Vec<(i32, i32)>,
    backs: usize,
    returns: usize,
    recorded: Vec<String>,
    details: Vec<String>,
    back_supported: bool,
}

impl Mock {
    fn new(focus: Vec<AdFocus>, frames: Vec<RgbImage>) -> Self {
        Self {
            focus: focus.into(),
            frames: frames.into(),
            clock: 0,
            taps: Vec::new(),
            backs: 0,
            returns: 0,
            recorded: Vec::new(),
            details: Vec::new(),
            back_supported: true,
        }
    }

    fn ios(mut self) -> Self {
        self.back_supported = false;
        self
    }
}

fn pop_or_last<T: Clone>(q: &mut VecDeque<T>) -> T {
    if q.len() > 1 {
        q.pop_front().unwrap_or_else(|| unreachable!())
    } else {
        q.front().cloned().unwrap_or_else(|| unreachable!())
    }
}

impl AdHost for Mock {
    type Error = String;
    fn focus(&mut self) -> Result<AdFocus, String> {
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
        if !self.back_supported {
            return Err("back() called on a host without Back".to_string());
        }
        self.backs += 1;
        Ok(())
    }
    fn supports_back(&self) -> bool {
        self.back_supported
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
    fn record_unknown(&mut self, _frame: &RgbImage, reason: &str, detail: &str) {
        self.recorded.push(reason.to_string());
        self.details.push(detail.to_string());
    }
    fn log(&mut self, _msg: &str) {}
}

fn ad() -> AdFocus {
    AdFocus::GameAd("com.applovin.adview.AppLovinFullscreenActivity".into())
}

fn near(p: (i32, i32), x: i32, y: i32) -> bool {
    (p.0 - x).abs() <= 6 && (p.1 - y).abs() <= 6
}

fn x_frame() -> RgbImage {
    let mut frame = RgbImage::new(540, 960, WHITE);
    draw_x(&mut frame, 500, 50, 10);
    frame
}

#[test]
fn does_nothing_when_game_has_focus() {
    let mut dev = Mock::new(vec![AdFocus::Game], vec![RgbImage::new(120, 200, WHITE)]);
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(1));
    assert_eq!(out, Ok(AdOutcome::NotInAd));
    assert!(dev.taps.is_empty() && dev.backs == 0);
}

#[test]
fn taps_close_x_then_returns() {
    let mut dev = Mock::new(vec![ad(), AdFocus::Game], vec![x_frame()]);
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(2));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.taps.len(), 1);
    assert!(near(dev.taps[0], 500, 50), "{:?}", dev.taps);
}

#[test]
fn store_redirect_blacklists_spot_and_switches_back() {
    // The X is a trap that opens the store; the faded disc is the real control.
    let mut frame = x_frame();
    draw_disc(&mut frame, 60, 60, 15);
    let store = AdFocus::External("com.android.vending/.AssetBrowserActivity".into());
    let mut dev = Mock::new(
        vec![ad(), store, ad(), AdFocus::Game],
        vec![frame.clone(), frame],
    );
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(3));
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
    let out = handle_ad_focus(&mut dev, &cfg, &mut SplitMixRng::new(4));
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
    // Structured evidence keeps the legacy prefix and adds the new fields.
    let give_up = &dev.details[1];
    assert!(
        give_up.starts_with("activity=com.applovin.adview.AppLovinFullscreenActivity waited="),
        "{give_up}"
    );
    assert!(give_up.contains(" res=120x200 "), "{give_up}");
    assert!(
        give_up.contains(&format!(" backs={} ", cfg.max_back_presses)),
        "{give_up}"
    );
    assert!(give_up.ends_with(" candidates=none"), "{give_up}");
    assert!(
        dev.details[0].contains(" dead_control=false "),
        "{}",
        dev.details[0]
    );
}

#[test]
fn dead_control_escalates_to_back_and_expires_for_carousel() {
    // Control stays unresponsive for 2 taps -> 3rd loop marks dead + presses Back + saves
    // escalation frame; after dead_spot_ttl_ms (~4 s), the carousel's next skip at the
    // same spot is tapped again and closes the ad.
    let mut dev = Mock::new(
        vec![ad(), ad(), ad(), ad(), ad(), ad(), AdFocus::Game],
        vec![x_frame()],
    );
    let cfg = AdConfig {
        reveal_after_ms: 60_000, // isolate dead-spot expiry without reveal taps
        ..AdConfig::default()
    };
    let out = handle_ad_focus(&mut dev, &cfg, &mut SplitMixRng::new(5));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.backs, 1);
    assert_eq!(dev.recorded, vec!["ad_escalation".to_string()]);
    assert!(
        dev.details[0].contains(" dead_control=true "),
        "{}",
        dev.details[0]
    );
    assert!(
        dev.details[0].contains(" candidates=close_x@"),
        "{}",
        dev.details[0]
    );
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
    let billing = AdFocus::External(
        "com.android.vending/com.google.android.finsky.billing.lightpurchase.IabV3Activity".into(),
    );
    let mut dev = Mock::new(
        vec![billing, AdFocus::Game],
        vec![RgbImage::new(540, 960, WHITE)],
    );
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(6));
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

    assert!(matches!(
        guard.choose_popup_dismiss(&x_frame(), (272, 718), 30),
        PopupAction::Tap(x, y) if (x - 500).abs() <= 2 && (y - 50).abs() <= 2
    ));
}

#[test]
fn in_game_billing_activity_blames_last_tap_and_presses_back() {
    let billing = AdFocus::GameAd("com.android.billingclient.api.ProxyBillingActivity".into());
    let mut frame = x_frame();
    draw_disc(&mut frame, 60, 60, 15);
    // Tapping the X opens an in-process billing screen; the X must not be tapped again.
    let mut dev = Mock::new(
        vec![ad(), billing, ad(), AdFocus::Game],
        vec![frame.clone(), frame],
    );
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(7));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.backs, 1);
    assert_eq!(dev.taps.len(), 2, "{:?}", dev.taps);
    assert!(near(dev.taps[1], 60, 60), "{:?}", dev.taps);
}

#[test]
fn stuck_external_screen_times_out_and_gives_up_with_evidence() {
    let store = AdFocus::External("com.android.vending/.AssetBrowserActivity".into());
    let mut dev = Mock::new(vec![store], vec![RgbImage::new(120, 200, WHITE)]);
    let cfg = AdConfig {
        timeout_ms: 10_000,
        ..AdConfig::default()
    };
    let out = handle_ad_focus(&mut dev, &cfg, &mut SplitMixRng::new(12));
    assert!(
        matches!(out, Ok(AdOutcome::GaveUp { elapsed_ms }) if elapsed_ms > cfg.timeout_ms),
        "{out:?}"
    );
    assert!(dev.returns > 0);
    assert!(dev.backs > 0);
    assert!(dev.taps.is_empty());
    assert_eq!(dev.recorded, vec!["ad_without_known_control".to_string()]);
    assert!(
        dev.details[0].starts_with("activity=com.android.vending/.AssetBrowserActivity "),
        "{}",
        dev.details[0]
    );
    assert!(dev.details[0].contains(" redirects="), "{}", dev.details[0]);
}

#[test]
fn stuck_android_hostile_billing_activity_times_out_and_gives_up_with_evidence() {
    let billing = AdFocus::GameAd("com.android.billingclient.api.ProxyBillingActivity".into());
    let mut dev = Mock::new(vec![billing], vec![RgbImage::new(120, 200, WHITE)]);
    let cfg = AdConfig {
        timeout_ms: 10_000,
        ..AdConfig::default()
    };
    let out = handle_ad_focus(&mut dev, &cfg, &mut SplitMixRng::new(13));
    assert!(
        matches!(out, Ok(AdOutcome::GaveUp { elapsed_ms }) if elapsed_ms > cfg.timeout_ms),
        "{out:?}"
    );
    assert!(dev.backs > 0);
    assert!(dev.taps.is_empty());
    assert_eq!(dev.recorded, vec!["ad_without_known_control".to_string()]);
    assert!(
        dev.details[0].starts_with("activity=com.android.billingclient.api.ProxyBillingActivity "),
        "{}",
        dev.details[0]
    );
}

// ---- iOS mode (no system Back) ----

#[test]
fn ios_unknown_ad_never_presses_back_and_still_gives_up_with_evidence() {
    let mut dev = Mock::new(vec![ad()], vec![RgbImage::new(120, 200, WHITE)]).ios();
    let cfg = AdConfig::default();
    let out = handle_ad_focus(&mut dev, &cfg, &mut SplitMixRng::new(4));
    assert!(
        matches!(out, Ok(AdOutcome::GaveUp { elapsed_ms }) if elapsed_ms > cfg.timeout_ms),
        "{out:?}"
    );
    assert_eq!(dev.backs, 0);
    assert_eq!(
        dev.recorded,
        vec![
            "ad_escalation".to_string(),
            "ad_without_known_control".to_string(),
        ]
    );
    assert!(dev.details[1].contains(" backs=0 "), "{}", dev.details[1]);
    // Reveal taps keep going (they are not suppressed by the missing Back).
    assert!(dev.taps.len() >= 10, "{:?}", dev.taps);
}

#[test]
fn ios_store_redirects_always_return_to_game() {
    let store = || AdFocus::External("com.apple.AppStore".into());
    let mut dev = Mock::new(
        vec![store(), store(), store(), store(), AdFocus::Game],
        vec![RgbImage::new(540, 960, WHITE)],
    )
    .ios();
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(8));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.backs, 0);
    assert_eq!(dev.returns, 4);
}

#[test]
fn ios_billing_screens_are_left_without_back_or_taps() {
    let ext_billing = AdFocus::External("com.apple.StoreKit.billing".into());
    let in_game_billing = AdFocus::GameAd("ProxyBillingActivity".into());
    let mut dev = Mock::new(
        vec![
            ext_billing,
            in_game_billing.clone(),
            in_game_billing,
            AdFocus::Game,
        ],
        vec![x_frame()],
    )
    .ios();
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(9));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.backs, 0);
    assert_eq!(dev.returns, 1);
    assert!(dev.taps.is_empty(), "{:?}", dev.taps);
}

#[test]
fn ios_dead_control_records_escalation_without_back() {
    let mut dev = Mock::new(
        vec![ad(), ad(), ad(), ad(), ad(), ad(), AdFocus::Game],
        vec![x_frame()],
    )
    .ios();
    let cfg = AdConfig {
        reveal_after_ms: 60_000,
        ..AdConfig::default()
    };
    let out = handle_ad_focus(&mut dev, &cfg, &mut SplitMixRng::new(5));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.backs, 0);
    assert_eq!(dev.recorded, vec!["ad_escalation".to_string()]);
    assert!(dev.taps.iter().all(|&p| near(p, 500, 50)), "{:?}", dev.taps);
}

// ---- Pipeline: exclusion zones and custom detectors ----

#[test]
fn exclusion_zone_skips_hud_control_and_taps_the_real_one() {
    let mut frame = x_frame();
    draw_disc(&mut frame, 60, 60, 15);
    // The top-right "X" belongs to the game's HUD in this hypothetical game.
    let pipeline =
        DetectorPipeline::default_pipeline().with_exclusion(ExclusionZone::new(0.8, 0.0, 1.0, 0.1));
    let found = pipeline.scan(&frame);
    assert!(found.iter().all(|c| c.x < 270), "{found:?}");
    let mut dev = Mock::new(vec![ad(), AdFocus::Game], vec![frame]);
    let out = handle_ad_focus_with_pipeline(
        &mut dev,
        &AdConfig::default(),
        &pipeline,
        &mut SplitMixRng::new(10),
    );
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.taps.len(), 1);
    assert!(near(dev.taps[0], 60, 60), "{:?}", dev.taps);
}

/// Finds a solid magenta square (stands in for a game-specific close control).
struct MagentaSquare;

impl Detector for MagentaSquare {
    fn id(&self) -> &'static str {
        "magenta_square"
    }
    fn detect(&self, img: &RgbImage) -> Option<Candidate> {
        let (mut sx, mut sy, mut n) = (0i64, 0i64, 0i64);
        for y in 0..img.height {
            for x in 0..img.width {
                if img.pixel(x, y) == (255, 0, 255) {
                    sx += x as i64;
                    sy += y as i64;
                    n += 1;
                }
            }
        }
        (n >= 16).then(|| Candidate {
            x: (sx / n) as i32,
            y: (sy / n) as i32,
            score: n as f32,
            kind: DetectorKind::Custom("magenta_square"),
            detector_id: self.id(),
        })
    }
}

#[test]
fn custom_detector_is_registered_and_tapped_in_priority_order() {
    let mut frame = RgbImage::new(540, 960, WHITE);
    for y in 100..110 {
        for x in 260..270 {
            frame.set_pixel(x, y, (255, 0, 255));
        }
    }
    // Built-ins find nothing here; the custom detector does.
    assert!(DetectorPipeline::default_pipeline().scan(&frame).is_empty());
    let pipeline = DetectorPipeline::default_pipeline().with_detector(MagentaSquare);
    assert_eq!(
        pipeline.detector_ids(),
        vec![
            "fast_forward",
            "close_x",
            "ring_close_x",
            "skip_glyph",
            "hollow_skip_glyph",
            "corner_disc",
            "corner_chevron",
            "magenta_square"
        ]
    );
    let found = pipeline.scan(&frame);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind.as_str(), "magenta_square");

    // With a built-in control also present, the built-in (earlier) one is tapped first.
    let mut both = frame.clone();
    draw_x(&mut both, 500, 50, 10);
    let order: Vec<_> = pipeline.scan(&both).iter().map(|c| c.detector_id).collect();
    assert_eq!(order, vec!["close_x", "magenta_square"]);

    let mut dev = Mock::new(vec![ad(), AdFocus::Game], vec![frame]);
    let out = handle_ad_focus_with_pipeline(
        &mut dev,
        &AdConfig::default(),
        &pipeline,
        &mut SplitMixRng::new(11),
    );
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.taps.len(), 1);
    assert!(near(dev.taps[0], 264, 104), "{:?}", dev.taps);
}

#[test]
fn corner_chevron_redirect_allows_revealed_close_x_in_same_corner() {
    // Ad shows "Open Store ⌄" / "Open Website ⌄" pill in the top-right; tapping it opens the
    // store, we return to the ad, and now a real close "X" appears in that same corner.
    let mut pill = RgbImage::new(540, 960, WHITE);
    for y in 30..74 {
        for x in 360..520 {
            pill.set_pixel(x, y, (28, 36, 40));
        }
    }
    draw_chevron(&mut pill, 495, 52, 18, (240, 240, 240));

    let store = AdFocus::External("com.android.vending/.AssetBrowserActivity".into());
    let mut dev = Mock::new(
        vec![ad(), store, ad(), AdFocus::Game],
        vec![pill, x_frame()],
    );
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(14));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.returns, 1);
    assert_eq!(dev.taps.len(), 2, "{:?}", dev.taps);
    assert!(near(dev.taps[0], 495, 52), "{:?}", dev.taps);
    assert!(near(dev.taps[1], 500, 50), "{:?}", dev.taps);
}

#[test]
fn skip_glyph_redirect_allows_revealed_close_x_and_expires_for_stage2_skip() {
    // AppLovin ">| Google Play" in top-left redirects to Play Store; returning reveals a
    // real close "X" in the same corner (tapped immediately because redirect blame for
    // SkipGlyph is scoped to SkipGlyph).
    let mut skip_frame = RgbImage::new(540, 960, (25, 25, 25));
    draw_fast_forward(&mut skip_frame, 483, 60, 16, (250, 250, 250));
    let mut x_same_corner = RgbImage::new(540, 960, WHITE);
    draw_x(&mut x_same_corner, 483, 60, 10);

    let store = AdFocus::External("com.android.vending/.AssetBrowserActivity".into());
    let mut dev = Mock::new(
        vec![ad(), store.clone(), ad(), AdFocus::Game],
        vec![skip_frame.clone(), x_same_corner],
    );
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(15));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.returns, 1);
    assert_eq!(dev.taps.len(), 2, "{:?}", dev.taps);
    assert!(near(dev.taps[0], 483, 60), "{:?}", dev.taps);
    assert!(near(dev.taps[1], 483, 60), "{:?}", dev.taps);

    // Stage-2 skip glyph in the same corner: once bad_spot_ttl_ms expires, it can be tapped.
    let cfg = AdConfig {
        bad_spot_ttl_ms: 2_000,
        back_after_ms: 60_000,
        reveal_after_ms: 60_000,
        poll_ms: 1_500,
        ..AdConfig::default()
    };
    let mut dev2 = Mock::new(
        vec![ad(), store, ad(), ad(), AdFocus::Game],
        vec![skip_frame.clone(), skip_frame.clone(), skip_frame],
    );
    let out = handle_ad_focus(&mut dev2, &cfg, &mut SplitMixRng::new(16));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev2.taps.len(), 2, "{:?}", dev2.taps);
}

// ---- Hardening: Fyber pill wait, ad browser, Unknown debounce, cap, lazy scan ----

#[test]
fn fyber_skip_pill_waits_while_grey_then_taps_when_white_without_falling_through_to_close_x() {
    // Frame 1: grey (counting) "»" pill in top-right AND a decoy "X" in top-left.
    // The state machine must wait on the pill rather than tapping the X or reveal-tapping.
    let mut counting = RgbImage::new(540, 960, (25, 25, 25));
    draw_fast_forward(&mut counting, 483, 60, 16, (180, 180, 180));
    draw_x(&mut counting, 50, 50, 10);

    // Frame 2: white (ready) "»" pill in top-right.
    let mut ready = RgbImage::new(540, 960, (25, 25, 25));
    draw_fast_forward(&mut ready, 483, 60, 16, (250, 250, 250));

    let mut dev = Mock::new(vec![ad(), ad(), AdFocus::Game], vec![counting, ready]);
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(20));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.taps.len(), 1, "{:?}", dev.taps);
    assert!(near(dev.taps[0], 483, 60), "{:?}", dev.taps);
    assert_eq!(dev.backs, 0);
}

#[test]
fn fyber_skip_pill_stops_waiting_after_pill_wait_max_ms() {
    let mut counting = RgbImage::new(540, 960, (25, 25, 25));
    draw_fast_forward(&mut counting, 483, 60, 16, (180, 180, 180));

    let cfg = AdConfig {
        pill_wait_max_ms: 3_000,
        back_after_ms: 3_000,
        timeout_ms: 8_000,
        reveal_after_ms: 60_000,
        ..AdConfig::default()
    };
    let mut dev = Mock::new(vec![ad()], vec![counting]);
    let out = handle_ad_focus(&mut dev, &cfg, &mut SplitMixRng::new(21));
    assert!(
        matches!(out, Ok(AdOutcome::GaveUp { elapsed_ms }) if elapsed_ms > cfg.timeout_ms),
        "{out:?}"
    );
    assert!(dev.taps.is_empty(), "{:?}", dev.taps);
    assert!(dev.backs >= 1, "expected Back escalation after wait cap");
}

#[test]
fn in_package_ad_browser_blames_last_tap_presses_back_and_enforces_timeout() {
    assert!(is_ad_browser(
        "com.fyber.inneractive.sdk.activities.InneractiveInternalBrowserActivity"
    ));
    assert!(is_ad_browser("com.example.ad.InAppBrowserActivity"));
    assert!(!is_ad_browser(
        "com.unity3d.ads.adplayer.FullScreenWebViewDisplay"
    ));
    assert!(!is_ad_browser("com.unity3d.player.UnityPlayerActivity"));

    // Tapping X opens an in-package ad browser -> blame X, press Back, return to ad, tap disc.
    let browser = AdFocus::GameAd(
        "com.fyber.inneractive.sdk.activities.InneractiveInternalBrowserActivity".into(),
    );
    let mut frame = x_frame();
    draw_disc(&mut frame, 60, 60, 15);
    let mut dev = Mock::new(
        vec![ad(), browser.clone(), ad(), AdFocus::Game],
        vec![frame.clone(), frame],
    );
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(22));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.backs, 1);
    assert_eq!(dev.taps.len(), 2, "{:?}", dev.taps);
    assert!(near(dev.taps[0], 500, 50), "{:?}", dev.taps);
    assert!(near(dev.taps[1], 60, 60), "{:?}", dev.taps);

    // Stubborn ad browser that never exits must hit timeout_ms and give up.
    let mut stuck = Mock::new(vec![browser], vec![RgbImage::new(120, 200, WHITE)]);
    let cfg = AdConfig {
        timeout_ms: 5_000,
        ..AdConfig::default()
    };
    let out = handle_ad_focus(&mut stuck, &cfg, &mut SplitMixRng::new(23));
    assert!(
        matches!(out, Ok(AdOutcome::GaveUp { elapsed_ms }) if elapsed_ms > cfg.timeout_ms),
        "{out:?}"
    );
    assert!(stuck.backs >= 1);
    assert_eq!(stuck.recorded, vec!["ad_without_known_control".to_string()]);
}

#[test]
fn transient_unknown_focus_is_debounced_twice_before_exiting_ad_loop() {
    // Two transient Unknown polls during an ad transition must not exit prematurely.
    let mut dev = Mock::new(
        vec![
            ad(),
            AdFocus::Unknown,
            AdFocus::Unknown,
            ad(),
            AdFocus::Game,
        ],
        vec![RgbImage::new(120, 200, WHITE), x_frame()],
    );
    let out = handle_ad_focus(&mut dev, &AdConfig::default(), &mut SplitMixRng::new(24));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.taps.len(), 1, "{:?}", dev.taps);
    assert!(near(dev.taps[0], 500, 50), "{:?}", dev.taps);

    // Three consecutive Unknown polls after handling an ad leave cleanly.
    let mut persistent = Mock::new(
        vec![ad(), AdFocus::Unknown, AdFocus::Unknown, AdFocus::Unknown],
        vec![RgbImage::new(120, 200, WHITE)],
    );
    let out = handle_ad_focus(
        &mut persistent,
        &AdConfig::default(),
        &mut SplitMixRng::new(25),
    );
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert!(persistent.taps.is_empty());
}

#[test]
fn spot_tolerance_scales_with_resolution() {
    assert_eq!(spot_tolerance(270), 30);
    assert_eq!(spot_tolerance(540), 30);
    assert_eq!(spot_tolerance(1080), 60);
}

#[test]
fn fresh_visible_control_is_tapped_before_back_escalation_up_to_cap() {
    // 5 distinct control spots across frames (none repeating -> never hits per-spot dead limit),
    // with back_after_ms=0 and back_after_taps=3: all 5 fresh controls are tapped up to
    // max_control_taps=5, and on the 6th frame Back escalation fires instead of tapping a 6th time.
    let make_x_at = |cx: i32| {
        let mut f = RgbImage::new(540, 960, WHITE);
        draw_x(&mut f, cx, 50, 10);
        f
    };
    let frames = vec![
        make_x_at(450),
        make_x_at(500),
        make_x_at(40),
        make_x_at(90),
        make_x_at(450),
        make_x_at(500),
    ];
    let cfg = AdConfig {
        back_after_ms: 0,
        back_after_taps: 3,
        max_control_taps: 5,
        reveal_after_ms: 60_000,
        ..AdConfig::default()
    };
    let mut dev = Mock::new(
        vec![ad(), ad(), ad(), ad(), ad(), ad(), AdFocus::Game],
        frames,
    );
    let out = handle_ad_focus(&mut dev, &cfg, &mut SplitMixRng::new(26));
    assert!(matches!(out, Ok(AdOutcome::Closed { .. })), "{out:?}");
    assert_eq!(dev.taps.len(), 5, "{:?}", dev.taps);
    assert_eq!(dev.backs, 1);
    assert_eq!(dev.recorded, vec!["ad_escalation".to_string()]);
}

#[test]
fn lazy_pipeline_scan_first_short_circuits_on_first_usable_hit() {
    struct CountingDetector(Rc<Cell<usize>>);
    impl Detector for CountingDetector {
        fn id(&self) -> &'static str {
            "counting"
        }
        fn detect(&self, _img: &RgbImage) -> Option<Candidate> {
            self.0.set(self.0.get() + 1);
            None
        }
    }

    let calls = Rc::new(Cell::new(0));
    let pipeline = DetectorPipeline::empty()
        .with_detector(CloseXDetector)
        .with_detector(CountingDetector(Rc::clone(&calls)));

    // CloseX matches -> CountingDetector must never be invoked.
    let hit = pipeline.scan_first(&x_frame(), |_| true);
    assert!(hit.is_some_and(|c| c.kind == DetectorKind::CloseX));
    assert_eq!(calls.get(), 0);

    // If the predicate rejects CloseX -> CountingDetector IS invoked.
    let hit = pipeline.scan_first(&x_frame(), |_| false);
    assert!(hit.is_none());
    assert_eq!(calls.get(), 1);
}

// ---- Telemetry ----

#[test]
fn ad_evidence_detail_is_single_line_and_grep_friendly() {
    let ev = AdEvidence {
        activity: "com.example/Ad Activity".into(),
        elapsed_ms: 151_250,
        frame_width: 540,
        frame_height: 960,
        back_presses: 3,
        store_returns: 2,
        dead_control: true,
        bad_spots: vec![(500, 50), (60, 60)],
        last_candidates: vec![Candidate {
            x: 60,
            y: 61,
            score: 31.256,
            kind: DetectorKind::CornerDisc,
            detector_id: "corner_disc",
        }],
    };
    assert_eq!(
        ev.to_detail_string(),
        "activity=com.example/Ad_Activity waited=151s elapsed_ms=151250 res=540x960 backs=3 \
         redirects=2 dead_control=true bad_spots=500,50;60,60 candidates=corner_disc@60,61:31.26"
    );
    let empty = AdEvidence::default().to_detail_string();
    assert!(!empty.contains('\n'));
    assert!(empty.starts_with("activity=- waited=0s"), "{empty}");
    assert!(empty.ends_with("bad_spots=none candidates=none"), "{empty}");
}
