# Ad closer: shared ad handling, triage and patch rollout — on demand

Load when a bot fails to close an ad, when `artifacts/unknown/` holds `ad_without_known_control` or `ad_escalation` frames, or when you patch or release `bot-ad-closer`.

## Where it lives
- Crate: `modules/bot-ad-closer/` in the Bot Framework repo (pure `std`). It owns the close/skip detectors (`CloseXDetector`, `SkipGlyphDetector`, `CornerDiscDetector`, `DetectorPipeline`), the `handle_ad_focus` state machine (tap, store-redirect blacklisting, billing guard, bounded Back, evidence on give-up) and the fixture suite (`fixtures/manifest.tsv`, `tests/fixture_suite.rs`). See its `README.md`.
- Bots depend on it through a pinned `git` + `tag` (`ad-closer-vX.Y.Z`). `install_kit.py --with-rust-android-template` writes that pin into the copied template; `--ad-closer-path` uses a local checkout instead.
- Platform adapters (template `ad` module): `DeviceAd` adapts an Android `Device<T>` (Back supported). `GameDeviceAd` adapts any `GameDevice`, including iOS WDA: no Back, `return_to_game` relaunches, another foreground bundle id is a store redirect, and `with_game_check(|frame| ...)` tells the game screen from an in-app ad (without it only redirects are handled).
- Game-specific knowledge stays in the bot: add `ExclusionZone`s for the game's own HUD buttons (its top-right "X", settings gear) via `handle_ad_focus_with_pipeline`, never by changing shared detector thresholds.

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
2. In `modules/bot-ad-closer/`, add the frame as a positive fixture (PPM `P6`) and at least one negative (game screen or near-miss), each with a `fixtures/manifest.tsv` row. Confirm the new positive fails first.
3. Patch the detector (thresholds from measured positive **and** negative scores, documented in comments) or the state machine. Keep changes platform-neutral.
4. Validate in the crate: `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all-targets`, `cargo test --doc` (`protocols/validation.md`).
5. Bump `version` in `modules/bot-ad-closer/Cargo.toml`, merge, and tag `ad-closer-vX.Y.Z` (user-approved; never move an existing tag).
6. In each affected bot repo: `python tools/bot-kit/bump_ad_closer.py --tag ad-closer-vX.Y.Z --validate` (`--dry-run` first to preview; `--path` for local testing only, never in a release).
7. Ship each bot as a beta, and let the manager health gate (`protocols/fix-loop.md`) confirm it before the user promotes to stable.
