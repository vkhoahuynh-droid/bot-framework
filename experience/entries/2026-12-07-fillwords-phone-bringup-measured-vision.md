# Experience entry: fillwords-phone-bringup-measured-vision

- Date: 2026-12-07
- Bot/game: Fillwords
- Stack/platform: Rust (fillwords-core/fillwords-bot), Android via Orbit manager and windows-adb; rooted KernelSU phone + MuMu
- Mode: Repair / Stabilization
- Kit version/commit: 426c258
- Summary: Real-phone bring-up fixed root data access, game auto-launch, purchase taps, slow ads, and replaced fixed-threshold board vision with measured detection (non-square 6x7/7x8 boards); beta.4-beta.8.

## What worked well
- Root level-pack oracle as a cross-check for vision: every live board matched with 0/25 misreads, so vision bugs showed up as mismatches rather than wrong swipes.
- Driving the real phone from Windows (`--platform windows-adb --su su`) for short `--max-levels 2-3` runs after every change.
- Bot-saved evidence frames (`record_unknown`) diagnosed the ad problems without asking the user for screenshots; each frame became a regression fixture.
- Reading the level data for the real grid-size distribution before designing the detector (2000 levels: up to 8x8, non-square 6x7 and 7x8).
- Synthesising larger and non-square boards from real tile crops of unsolved captures; this exposed real detector bugs (anti-aliased board edge taken as tile area, fixed px margins hitting letters).

## Friction, gaps & failures
- [root-namespace] On KernelSU ("Inherited" mount namespace) plus Android 11+ app-data isolation, a root shell started from the manager app cannot see the game's /data/data; the bot exited bad_args. MuMu's su runs in the global namespace and hid the bug. (target: protocols/android-rea.md)
- [vision-thresholds] The fixed luminance board detector (frame lum<75, tile >105) read a 3x3 board as 4x4 and a 5x5 as 6x6 on maroon/purple pages on a 20:9 phone; each patch fixed one theme and broke on the next. (target: templates/rust-android-driver/src/vision.rs)
- [grid-size-range] Vision assumed square grids no larger than about 6x6; the level data has 6x7 and 7x8 boards and goes up to 8x8. (target: protocols/solver.md)
- [vision-harness] No test of vision across phone widths and aspect ratios, or on boards bigger than the captured ones; 7x7+ letter reading was broken (8/12 px minimum margins, C/O blur at 540 px) before the game reached those levels. (target: protocols/solver.md)
- [ad-handling] Ad handling waited 30+ s although the skip appears at about 5 s. A spot tapped twice was blocked for the whole ad, so the next carousel ad's skip (same place) was never tapped, and big banner text matched the skip glyph. The template ad.rs has none of these fixes. (target: templates/rust-android-driver/src/ad.rs)
- [purchase-guard] The bot tapped a $2.99 starter-pack price button and opened Google Play billing, then looped on it. (target: templates/rust-android-driver/src/ad.rs)
- [self-diagnosis] Ad escalations saved no frame, so the first ad failures could not be diagnosed from the run. (target: protocols/solver.md)
- [ci-debug-timing] A `took < 2s` assertion passed locally in release but failed the release workflow, which runs `cargo test` in debug; the beta.6 tag had to be moved. (target: protocols/validation.md)
- [windows-host] PowerShell 5.1: a commit message with quotes broke `git commit -m`, and the chained command still pushed a release tag on the previous commit. `Get-Content -Raw | Set-Content -Encoding utf8` turned UTF-8 source into mojibake and added a BOM. (target: protocols/windows-host.md)

## Workarounds used
- The bot retries root reads via `nsenter -t 1 -m`; Orbit starts root bots with `exec nsenter -t 1 -m -- sh .launch.sh`.
- Commit messages are written to a file and passed with `git commit -F`; each follow-up step is guarded with `if ($?)`; source edits are done only with the Edit tool.
- The CI timing assertion is applied only when `!cfg!(debug_assertions)`.
- The fixed-threshold board detector is kept as a logged fallback (`grid=measured|fallback`) for dimmed tutorial screens and almost fully solved boards.

## Proposed framework improvements
- [root-namespace] Document the KernelSU/Magisk mount-namespace trap in android-rea.md root section, and give the template's root exec a `nsenter -t 1 -m` fallback when a game path reads empty (append `2>/dev/null` so su wrappers that merge stderr do not look like data). (target: protocols/android-rea.md) (status: proposed)
- [vision-thresholds] Port the measured grid detector (edge-sampled page colour, frame mode and spread, per-axis fit tied by square tiles, bottom-anchored rows, "not confident" result) into the driver template as a generic `measure_grid`. (target: templates/rust-android-driver/src/vision.rs) (status: proposed)
- [grid-size-range] Check the level data for the real size range before designing vision (done in solver.md "Measure, don't assume"). (target: protocols/solver.md) (status: proposed)
- [vision-harness] Multi-width × aspect harness plus synthetic larger/non-square boards from unsolved captures (done in solver.md "Vision test harness"). (target: protocols/solver.md) (status: proposed)
- [ad-handling] Template ad.rs: Back escalation after a dead control or about 20 s, dead spots that expire after about 4 s, skip glyph only inside the screen edge and on a uniform patch. (target: templates/rust-android-driver/src/ad.rs) (status: proposed)
- [purchase-guard] Template: classify billing activities as hostile (Back, never tap, record the opening spot, replace later taps near it with Back) and prefer a popup's shape-detected close X over its price button. (target: templates/rust-android-driver/src/ad.rs) (status: proposed)
- [self-diagnosis] Save a frame at the first escalation of any recovery path (done in solver.md ads bullet). (target: protocols/solver.md) (status: proposed)
- [ci-debug-timing] validation.md: tests run in debug on CI, so performance assertions must be release-only (`cfg!(debug_assertions)`) or have debug-sized budgets; run `cargo test --locked` in debug locally before tagging. (target: protocols/validation.md) (status: proposed)
- [windows-host] windows-host.md: commit messages via `git commit -F <file>`; guard each chained release step with `if ($?)`; never rewrite source with Get-Content/Set-Content (use the Edit tool or [IO.File] with UTF8Encoding($false)). (target: protocols/windows-host.md) (status: proposed)
