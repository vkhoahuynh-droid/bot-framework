# Ad closer: shared ad handling, triage and patch rollout — on demand

Load when building or changing a bot's ad handling, when a bot fails to close an ad, when `artifacts/unknown/` holds `ad_without_known_control` or `ad_escalation` frames, or when you patch or release `bot-ad-closer`.

## Where it lives
- Crate: `modules/bot-ad-closer/` in the Bot Framework repo (pure `std`). It owns the close/skip detectors (`CloseXDetector`, `SkipGlyphDetector`, `CornerDiscDetector`, `CornerChevronDetector`, `DetectorPipeline`), the `handle_ad_focus` state machine (tap, store-redirect blacklisting, billing guard, bounded Back, evidence on give-up) and the fixture suite (`fixtures/manifest.tsv`, `tests/fixture_suite.rs`). See its `README.md`.
- Bots depend on it through a pinned `git` + `tag` (`ad-closer-vX.Y.Z`). `install_kit.py --with-rust-android-template` writes that pin into the copied template; `--ad-closer-path` uses a local checkout instead.
- Platform adapters (template `ad` module): `DeviceAd` adapts an Android `Device<T>` (Back supported). `GameDeviceAd` adapts any `GameDevice`, including iOS WDA: no Back, `return_to_game` relaunches, another foreground bundle id is a store redirect, and `with_game_check(|frame| ...)` tells the game screen from an in-app ad (without it only redirects are handled).
- Game-specific knowledge stays in the bot: add `ExclusionZone`s for the game's own HUD buttons (its top-right "X", settings gear) via `handle_ad_focus_with_pipeline`, never by changing shared detector thresholds.

## Ad behaviour rules (bots and crate)
- Ad SDKs run as activities *inside the game's package*, and playable or video ads can look like a board or a tutorial hint. Classify focus by activity (Game / GameAd / External / Unknown; template `parse_focus`). Check it at startup, before every tutorial or popup tap (an ad's "Install"/"GET" button looks like a game button), on stuck streaks, and every ~10 s.
- Some SDKs render the ad in *another* app's process: Facebook Audience Network can show full-screen/rewarded ads inside the Facebook app (`com.facebook.katana/com.facebook.ads.internal.ipc.AudienceNetworkRemoteActivity`). `parse_focus` reports these as GameAd (`REMOTE_AD_ACTIVITIES`), not External: treating them as a redirect and switching back ends the ad early and forfeits a rewarded-ad reward.
- Close controls vary: an X that appears after 5–30 s, a faint ▶| skip glyph, controls that appear only after a tap, and Meta-style top-right `"Open Store ⌄"` / `"Open Website ⌄"` pill chips that sometimes must be tapped to reveal the X or skip button. Try the X detector, then a shape-only skip-glyph matcher, then a round corner-button detector, then the top-right downward chevron (`CornerChevronDetector`, lowest priority so real close/skip buttons always win), then a reveal tap on a blank edge every ~6 s.
- A store redirect is normal ad behaviour. Switch straight back to the game with the launcher intent and blacklist the tapped spot for that ad. When a `CornerChevron` (`Open Store ⌄` / `Open Website ⌄`) tap redirects, blacklist only `CornerChevron` at that spot so a real X or skip button revealed in the same corner after returning can still be tapped. Back and relaunch do not close an ad that lives in the game's task (`handle_ad_focus`).
- Keep every captured ad frame, positive and negative, as a detector regression fixture.
- Escalate fast. A control tapped twice with no effect, or no exit after ~20 s, gets Back (at most every ~10 s); do not keep tapping. Save the frame at the first escalation as evidence. Let "dead" spots expire after a few seconds: carousels (Meta "Ad 1 of 2" / "Ad 2 of 2") put the next ad's skip in the same place ~5 s later. Only accept a glyph that sits inside the screen edge and on a uniform patch; big banner text otherwise matches ▶|.
- **Purchase guard:** treat a billing screen (e.g. `com.android.vending/…billing…`) as hostile. Press Back, never tap inside it, record the spot that opened it, and replace future taps near that spot with Back. Popups put the price button where a "continue" button usually is; prefer the popup's close X, found by shape.

## Triage: whose bug is it?

| Evidence on the unclosed screen | Owner | Fix |
| --- | --- | --- |
| Ad SDK activity/bundle (AppLovin, AdMob, Unity, IronSource, ...) or a generic close/skip/countdown control the detectors missed or mis-tapped | `bot-ad-closer` | Patch workflow below, then bump bots |
| Store or billing redirect loop, bad Back/escalation behaviour on any game | `bot-ad-closer` | Patch the state machine |
| Game's own popup, offer, dialog, rating prompt or tutorial overlay | Bot repo | Game vision/popup handling; add an `ExclusionZone` if the detectors tap game UI |
| Detector taps a game button that looks like an "X" | Bot repo | `ExclusionZone` for that area |

When unsure, check the foreground activity/bundle in the evidence: an ad SDK component points at the crate, the game's own activity with game art points at the bot.

## Patch workflow (crate)
1. Capture evidence: the `artifacts/unknown/` frame and its detail line (`AdEvidence`), from a run or a fix-loop bundle. Never ask the user for screenshots.
2. In `modules/bot-ad-closer/`, add the frame as a positive PNG fixture under `fixtures/captured/` (at original resolution; synthetic cases are generated in memory in `tests/fixture_suite.rs`) and at least one negative (game screen or near-miss), each with a `fixtures/manifest.tsv` row. Confirm the new positive fails first.
3. Patch the detector (thresholds from measured positive **and** negative scores, documented in comments) or the state machine. Keep changes platform-neutral.
4. Validate in the crate: `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all-targets`, `cargo test --doc` (`protocols/validation.md`).
5. Bump `version` in `modules/bot-ad-closer/Cargo.toml`, merge, and tag `ad-closer-vX.Y.Z` (user-approved; never move an existing tag).
6. In each affected bot repo: `python tools/bot-kit/bump_ad_closer.py --tag ad-closer-vX.Y.Z --validate` (`--dry-run` first to preview; `--path` for local testing only, never in a release).
7. Ship each bot as a beta, and let the manager health gate (`protocols/fix-loop.md`) confirm it before the user promotes to stable.
