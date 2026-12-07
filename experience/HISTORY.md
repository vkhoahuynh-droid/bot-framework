<!-- Managed by tools/bot-kit/experience.py from experience/index.json. Do not edit by hand; use the CLI, then `python tools/bot-kit/experience.py render`. -->
# Experience history

Read this before changing the framework (`protocols/framework-improvement.md`). Rules: one item per distinct friction; `bump` a matching open item instead of adding a duplicate; `merge` duplicates (same tag or target); after the fix lands, `resolve` the item and `prune` it into `ARCHIVE.md`.

## Active / Open Friction & Proposals

| ID | Count | Tag | Summary | Proposed target | Status | First seen | Last seen | Seen in |
| --- | ---: | --- | --- | --- | --- | --- | --- | --- |
| EXP-001 | 1 | root-namespace | On KernelSU ("Inherited" mount namespace) plus Android 11+ app-data isolation, a root shell started from the manager app cannot see the game's /data/data; the bot exited bad_args. MuMu's su runs in the global namespace and hid the bug | `protocols/android-rea.md` | open | 2026-12-07 | 2026-12-07 | fillwords-phone-bringup-measured-vision |
| EXP-002 | 1 | vision-thresholds | The fixed luminance board detector (frame lum<75, tile >105) read a 3x3 board as 4x4 and a 5x5 as 6x6 on maroon/purple pages on a 20:9 phone; each patch fixed one theme and broke on the next | `templates/rust-android-driver/src/vision.rs` | open | 2026-12-07 | 2026-12-07 | fillwords-phone-bringup-measured-vision |
| EXP-003 | 1 | grid-size-range | Vision assumed square grids no larger than about 6x6; the level data has 6x7 and 7x8 boards and goes up to 8x8 | `protocols/solver.md` | applied | 2026-12-07 | 2026-12-07 | fillwords-phone-bringup-measured-vision |
| EXP-004 | 1 | vision-harness | No test of vision across phone widths and aspect ratios, or on boards bigger than the captured ones; 7x7+ letter reading was broken (8/12 px minimum margins, C/O blur at 540 px) before the game reached those levels | `protocols/solver.md` | applied | 2026-12-07 | 2026-12-07 | fillwords-phone-bringup-measured-vision |
| EXP-005 | 1 | ad-handling | Ad handling waited 30+ s although the skip appears at about 5 s. A spot tapped twice was blocked for the whole ad, so the next carousel ad's skip (same place) was never tapped, and big banner text matched the skip glyph. The template ad.rs has none of these fixes | `templates/rust-android-driver/src/ad.rs` | open | 2026-12-07 | 2026-12-07 | fillwords-phone-bringup-measured-vision |
| EXP-006 | 1 | purchase-guard | The bot tapped a $2.99 starter-pack price button and opened Google Play billing, then looped on it | `templates/rust-android-driver/src/ad.rs` | open | 2026-12-07 | 2026-12-07 | fillwords-phone-bringup-measured-vision |
| EXP-007 | 1 | self-diagnosis | Ad escalations saved no frame, so the first ad failures could not be diagnosed from the run | `protocols/solver.md` | applied | 2026-12-07 | 2026-12-07 | fillwords-phone-bringup-measured-vision |
| EXP-008 | 1 | ci-debug-timing | A `took < 2s` assertion passed locally in release but failed the release workflow, which runs `cargo test` in debug; the beta.6 tag had to be moved | `protocols/validation.md` | open | 2026-12-07 | 2026-12-07 | fillwords-phone-bringup-measured-vision |
| EXP-009 | 1 | windows-host | PowerShell 5.1: a commit message with quotes broke `git commit -m`, and the chained command still pushed a release tag on the previous commit. `Get-Content -Raw \| Set-Content -Encoding utf8` turned UTF-8 source into mojibake and added a BOM | `protocols/windows-host.md` | open | 2026-12-07 | 2026-12-07 | fillwords-phone-bringup-measured-vision |

## Recent Sessions

| Date | Session | Bot | Stack | Mode | Status | Items | Entry |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 2026-12-07 | fillwords-phone-bringup-measured-vision | Fillwords | Rust (fillwords-core/fillwords-bot), Android via Orbit manager and windows-adb; rooted KernelSU phone + MuMu | Repair / Stabilization | imported | EXP-001, EXP-002, EXP-003, EXP-004, EXP-005, EXP-006, EXP-007, EXP-008, EXP-009 | `experience/entries/2026-12-07-fillwords-phone-bringup-measured-vision.md` |
