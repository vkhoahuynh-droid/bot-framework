# bot-ad-closer

Zero-dependency (pure `std`) ad closer for game bots, extracted from
`templates/rust-android-driver` (`vision.rs` detectors + `ad.rs` state machine). It finds an
ad's own close/skip control, taps it like a player, survives store redirects and billing
traps, escalates with bounded Back presses, and records structured evidence when it fails.

## Usage

```rust
use bot_ad_closer::{handle_ad_focus, AdConfig, AdFocus, AdHost, AdOutcome, RgbImage, SplitMixRng};

struct MyHost { /* adb device, WDA client, … */ }

impl AdHost for MyHost {
    type Error = String;
    fn focus(&mut self) -> Result<AdFocus, String> { todo!("Game / GameAd(act) / External(pkg)") }
    fn capture(&mut self) -> Result<RgbImage, String> { todo!("decode screenshot") }
    fn tap(&mut self, x: i32, y: i32) -> Result<(), String> { todo!() }
    fn back(&mut self) -> Result<(), String> { todo!("KEYCODE_BACK") }
    fn supports_back(&self) -> bool { true } // false on iOS
    fn return_to_game(&mut self) -> Result<(), String> { todo!("launch / activate app") }
    fn sleep_ms(&mut self, ms: u64) { std::thread::sleep(std::time::Duration::from_millis(ms)) }
    fn now_ms(&mut self) -> u64 { todo!("monotonic ms") }
    fn record_unknown(&mut self, frame: &RgbImage, reason: &str, detail: &str) { /* save */ }
}

// Call at startup, before tutorial/popup taps, on stuck streaks and every ~10 s.
// let outcome = handle_ad_focus(&mut host, &AdConfig::default(), &mut SplitMixRng::new(seed))?;
```

Use `handle_ad_focus_with_pipeline` to change detector order, add detectors or exclude
game HUD areas:

```rust
use bot_ad_closer::{DetectorPipeline, ExclusionZone};
let pipeline = DetectorPipeline::default_pipeline()
    .with_exclusion(ExclusionZone::new(0.85, 0.0, 1.0, 0.08)); // game's own top-right "X"
```

## Architecture

| Module | Role |
| --- | --- |
| `image` | `RgbImage` (row-major RGB) + `image::fixtures` drawing helpers (`draw_x`, `draw_skip`, `draw_disc`, `noisy`) for tests here and downstream |
| `detectors` | `Detector` trait, `Candidate`, `DetectorKind`, `ExclusionZone`, `DetectorPipeline`; built-ins `CloseXDetector`, `SkipGlyphDetector`, `CornerDiscDetector` (algorithms/thresholds unchanged from `vision.rs`; free functions `find_*` kept) |
| `state_machine` | `AdHost`, `AdFocus`, `AdConfig`, `AdOutcome`, `handle_ad_focus[_with_pipeline]`, `is_billing_component`, `PurchaseGuard` |
| `telemetry` | `AdEvidence::to_detail_string()` — one grep-friendly line passed to `record_unknown` |
| `rng` | `AdRng` trait, `SplitMixRng` (bit-identical to the driver's `SeededRng`), `jitter_tap` |

State machine (unchanged from `ad.rs`): tap the first non-blacklisted candidate after a
human reaction delay; a store redirect within `redirect_blame_ms` blacklists the tapped
spot (or disables reveal taps); billing screens get Back, never taps; a spot tapped more
than `max_taps_per_spot` times goes dead for `dead_spot_ttl_ms` (carousels reuse it) and
escalates to Back; Back is bounded (`max_back_presses`, `back_cooldown_ms`); reveal taps
hit a blank left edge; after `timeout_ms` the frame is recorded and the handler gives up.

When `supports_back()` is `false` (iOS) the handler never calls `back()`: store and
billing redirects use `return_to_game()`, in-app billing screens are waited out without
taps, escalation evidence is still recorded once, and timeouts give up without Back.

## Adding a detector

1. Write a `struct` implementing `Detector` (`id()` + `detect()` returning one best
   `Candidate` with `kind: DetectorKind::Custom("my_name")` or a new built-in variant).
2. Search only where controls live, scale with `img.width / 540`, and pick the threshold
   from measured scores on real positives **and** negatives (document both in comments).
3. Register it: `DetectorPipeline::default_pipeline().with_detector(MyDetector)` (lowest
   priority), or build an ordered pipeline from `DetectorPipeline::empty()`.
4. Add positive and negative fixtures (below) and unit tests next to the detector.

## Regression fixtures

Synthetic positive/negative cases are generated in memory in `tests/fixture_suite.rs`.
Drop real captured frames (PNG at original resolution) under `fixtures/captured/` and add a
row to `fixtures/manifest.tsv`; `tests/fixture_suite.rs` decodes them with `png` (a
`[dev-dependencies]`-only crate, keeping the library pure `std`) and checks positives are
tapped within tolerance with the expected kind and negatives produce no candidates. See
[`fixtures/README.md`](fixtures/README.md).

## Validation

```sh
cargo fmt --all -- --check
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo test --doc
```
