# Bot Manager plan

Status: Phases 0–4 completed 2026-12-06. Phase 5 (iOS support) completed 2026-12-07 (Windows-side ready; live iPhone 16e check pending). Phase 6 (first iOS bot) not started. Phase 7 (daily quota scheduler and web dashboard) completed 2026-12-08 (code, 154 tests, live Android 16 wake/play/sleep & locked checks, and live dashboard verified). The fix-loop rollout (`docs/fix-loop-rollout-plan.md`) was live-verified end to end on 2026-12-08 with real tokens, the hourly fix-loop task and no-manual-sync beta delivery to both managers. Decisions recorded 2026-12-06, and the iOS decision changed 2026-12-07.

## Goal
Managers run bots built with this framework. A Windows manager drives Android devices, rooted or not, over adb. An Android manager runs on the phone itself, rooted or not. Managers install and update bots from GitHub Releases, report failures to a T3 Code fix loop, and pick up fixed versions after they are promoted.

```
Bot repos (Fillwords, ...) ──CI──▶ GitHub Releases (beta / stable)
        ▲                                   │ poll, download, verify
        │ fix, PR, beta release             ▼
   T3 Code scheduled task ◀── GitHub Issue ◀── Manager (Windows / Android)
                            + diagnostic bundle
```

## Decisions
| Topic | Decision |
| --- | --- |
| Release location | Each bot has its own private repo and publishes its own GitHub Releases. Every bot uses the shared manifest format. |
| Deployment gate | Agent fixes publish **beta** pre-releases only. The user promotes to **stable**. Managers run stable unless a device opts into beta. |
| Android non-root | Shizuku is acceptable (shell-level rights for the `app_process` injector and screencap). Accessibility service is only a fallback. |
| Manager credentials | A fine-grained GitHub token per manager: read releases and write issues on bot repos only. Nothing broader on devices. |
| iOS | **Supported on stock iPhones from the Windows manager (changed 2026-12-07).** <br>**Input:** stock iOS has no adb-like input service. The only signing-free routes are iPhone Mirroring, which needs a Mac, and a HID mouse board, which needs hardware, and the user has neither. So input goes through a **preinstalled WebDriverAgent (WDA)**. <br>**Build and signing:** a GitHub macOS runner builds WDA unsigned. The user signs it on Windows with a **free Apple ID**, which expires every 7 days. <br>**Re-signing:** handled by **SideStore** on the phone (decided 2026-12-07), so no PC is needed for refreshes. The manager never holds Apple credentials and only monitors the expiry. Re-signing built into the manager was declined. <br>**Host:** Windows only, with no Mac. Needs iOS 18+ and Developer Mode. <br>**Out of scope:** jailbreak, an on-device iOS manager, a macOS host and HID boards. iOS bots are vision-only: no injector, no memory oracle and no private config. |
| Fix-loop trigger | GitHub Issues labelled `bot-failure` act as the queue, and a T3 Code scheduled task handles them. There is no direct inbound call into T3 Code. |

## Phases
Run each phase in its own new session (T3 thread). That session reads this file first. When the phase is done, it updates its status line below and commits.

**Agent setup for every phase (user decision):**
- **Orchestrator:** a thread on **Gemini 4 Neon, Medium** (Antigravity provider, `gemini-4-neon`, thought_level `medium`), following the AGENTS.md orchestrator role. It plans, writes structured orders, reviews independently and owns the final report.
- **Executor:** exactly one `delegate_task` child on **Claude Opus, High** (`claudeAgent`, `claude-opus-5-5`, effort `high`), bootstrapped with EXECUTOR.md and ENGINEERING.md. The orchestrator reuses this one child for follow-up orders and starts no nested agents.

0. **Contract (framework).** Covers the `bot.json` manifest, the run protocol and a device transport trait in `templates/rust-android-driver`. The manifest holds the game package and versionCodes, platforms, whether root is needed, a file per platform, SHA-256 checksums and the minimum manager version. The run protocol defines standard arguments, JSON-line events on stdout, exit codes and `report.json`. The transport trait has an adb-from-PC implementation and an on-device local shell implementation. Fillwords is updated to the contract and becomes the first bot.
   **Status: completed 2026-12-06.** The spec is in `protocols/bot-contract.md`. The template has `contract` (`RunArgs`, `Event`/`EventSink`, `RunExit` 0–6, atomic `RunReport`), `transport` (`DeviceTransport`, `AdbTransport`, `LocalShellTransport` over su/Shizuku/direct), `InjectorSpec` and the `contract_bot` example. Fillwords `fillwords-bot` 0.2.0 runs on the contract with `bot/bot.json`, and its root oracle, config watch, injector, ad handling and non-root path all go through the trait. Carried into Phase 1: release CI fills the executable `sha256`/`size` placeholders in `bot.json`, and builds and tests the `aarch64-linux-android` target. Carried into Phase 2: managers pass a persistent `--level-pack-dir`. The contract build of Fillwords has not had a live device run yet.
1. **Release pipeline.** Give Fillwords its own private repo. GitHub Actions builds the Windows exe, the Android aarch64 binary, the injector jar, the manifest and checksums, and publishes a Release. Beta and stable channels.
   **Status: completed 2026-12-06.**
   - Framework: `tools/bot-kit/release_manifest.py` (`build` / `validate`, 14 unit tests) is referenced in `protocols/bot-contract.md` and `BOT-KIT-README.md`. The template is clippy-clean for `aarch64-linux-android`.
   - Fillwords (`vkhoahuynh-droid/fillwords`, private, `0320314`): `ci.yml`, `release.yml` (`v*` tags; `-beta.N` makes a pre-release; manual runs make betas only), user-only `promote.yml`, `bot/injector/build.sh`, and tracked vision fixtures.
   - Live verification: CI run `47734655994` and Release run `47734656194` both passed on first try. Beta pre-release `v0.2.0-beta.1` published with all 5 assets (`windows-x86_64.exe`, `android-aarch64`, `fillwords-inject-0.2.0-beta.1.jar`, `bot.json`, `SHA256SUMS.txt`) and verified end-to-end with `release_manifest.py validate --dist`.
   - Carried into Phase 2: managers must use `isPrerelease` (not the version string) to distinguish beta vs stable channels, and pass a persistent `--level-pack-dir`. Live device run of 0.2.0-beta.1 still pending.
2. **Windows manager MVP (Rust).** Finds devices and detects root. Downloads and verifies releases, switches versions atomically and keeps the previous one for rollback. Runs bots under a watchdog, several devices in parallel and on schedules, and collects reports and `artifacts/unknown/`.
   **Status: completed 2026-12-06.**
   - Code: `managers/windows` (`bot-manager` 0.1.0), with modules `config`, `devices`, `release`, `manifest`, `store`, `runner`, `scheduler`, `collect` and `manager`, and 46 tests. See `managers/windows/README.md`.
   - Releases: the channel comes from GitHub's `prerelease` flag. The token is sent only to the API host; the redirect to storage gets no token.
   - Install: SHA-256 and size are verified in staging before an atomic rename and an atomic `state.json` swap. `current` and `previous` are tracked per channel, with rollback.
   - Running: watchdog for wall time and stalls, with process-tree kill; one bot per device and up to `max_parallel_devices` devices at once; `run-once` and a scheduled `daemon` with Ctrl-C cancellation.
   - Evidence: `history.jsonl` records carry `needs_triage`.
   - Live checks: `bot-manager sync` against `vkhoahuynh-droid/fillwords` (beta) installed and verified `v0.2.0-beta.1`. On MuMu `127.0.0.1:16480`, `devices` found root via `/system/xbin/mu_bak` and versionCode 300871. `run-once` with `max_levels` 1 ended `ok` in 40 s; the bot used the inject mode, the level-pack oracle and a persistent `--level-pack-dir`. This was also the first live device run of Fillwords 0.2.0.
   - Carried into Phase 3:
     - Upload bundles from `collected/unknowns/<bot>/<run_id>/` and open `bot-failure` issues for records with `needs_triage`.
     - The live run flagged a new `unknown_screen` reason.
     - Fillwords reports leaving the launcher (`org.fossify.home`) as `ad_closed`.
3. **Fix loop.** On a failure or a new unknown reason, the manager uploads a bundle (to a draft release or a private diagnostics repo) and opens an issue. The T3 scheduled task diagnoses, fixes, opens a PR and builds a beta. A health check gates the new version, with automatic rollback.
   **Status: completed 2026-12-06.**
   - Protocol: `protocols/fix-loop.md` (agent runbook) and `docs/fix-loop-spec.md` cover the architecture, token scopes, issue metadata schema 1, dedup, the label lifecycle (`bot-failure`, `fix-in-progress`, `beta-published`, `needs-human`), untrusted-input rules and the beta-only deployment gate. The ready-to-paste scheduled-task prompt is `docs/fix-loop-prompt.txt`. It is scheduled hourly for `fillwords` (2026-12-08), and the weekly user routine is in `docs/fix-loop-spec.md` ("User runbook").
   - Manager (`managers/windows`, 68 tests):
     - New `bundle` module: a deterministic stored zip, size-capped and token-scrubbed, with no new dependency.
     - New `triage` module: fingerprint dedup through `collected/reported.json` and open-issue markers, a draft-release upload, labels, and a `bot-failure` issue with a metadata JSON block.
     - GitHub write calls in `release`. The token goes only to the API host and the upload host.
     - Health gate in `store`: `pending` or `healthy` per channel, auto-rollback and quarantine. `device` and `cancelled` outcomes are neutral.
     - New commands `report-triage [--dry-run]` and `unquarantine`. `status` shows health and quarantine. Reporting is wired into `run-once` and `daemon`. Config gets `fix_loop` (off by default) and `health_check` (on).
   - **Live-verified 2026-12-08** (`docs/fix-loop-rollout-plan.md`, Phases 1–5):
     - Infrastructure: the private `bot-diagnostics` repo, the four labels on `fillwords`, and three fine-grained tokens (manager, diagnostics and agent).
     - Decision B1 (`4500f62`): an optional separate diagnostics token, `fix_loop.diagnostics_token_env` on Windows and the Orbit **Diagnostics GitHub token**. It exists because a fine-grained PAT has one permission set for all its repos.
     - Reporting, scrubbing and dedup: issue `#1` from Windows and `#2` from Orbit.
     - The hourly scheduled fix-loop task in T3 Code: a hand-run was reviewed first.
     - No-manual-sync delivery of `v0.2.0-beta.12`: Orbit's `sync_before_run` on a manual **Run**, and the Windows daemon's first poll. Then the health gate reached `healthy` on both.
     - Still open: the stable-tag and branch rulesets, because a private repo on GitHub Free returns 403 for them (decision A(c), gap accepted).
   - Carried into Phase 4: the Android manager reuses the bundle format, the issue schema, `reported.json` dedup and the health-gate rules. Fillwords still reports leaving the launcher as `ad_closed`, and the `unknown_screen` reason from the Phase 2 live run is now a fix-loop candidate.
4. **Android manager (Kotlin plus bundled Rust binaries).** Rooted devices first: run the bot through `su`, which enables the injector, memory oracle and config watch. Then non-root through Shizuku.
   **Status: completed 2026-12-06.**
   - Code: `managers/android` (`com.botframework.manager` 0.1.0). Gradle 8.10.2 wrapper, AGP 8.7.3, Kotlin 2.0.21, minSdk 26, targetSdk 35. A pure-Kotlin `core` holds 53 JVM unit tests; `backend`, `shizuku` and `app` are the Android layers. See `managers/android/README.md`.
   - Backends:
     - Root probes the configured su, then `su`, `/system/xbin/mu_bak`, `/system/xbin/su` and `/sbin/su` (`id -u` = 0). The bot starts once through a launch script and runs as uid 0, so there is no nested su per command.
     - Shizuku uses `ShizukuProvider`, a permission request and a `UserService` that spawns at shell uid. It skips `root: required` bots.
     - Both apply the versionCode gate, with `--allow-untested-version`.
     - `--shell` is chosen from the manifest's `shells`, preferring `direct`.
   - W^X: release binaries are verified, then staged to `/data/local/tmp/bot-manager/<bot>/<version>/` (0755) and re-hashed on the device before every run. Bundled `jniLibs/arm64-v8a/libbot_<name>.so` runs from `nativeLibraryDir`.
   - Parity with Windows:
     - Releases: the channel comes from `prerelease`, and the token is never sent on redirects.
     - Store: the `state.json` format, health gate, auto-rollback and quarantine.
     - Runs: JSONL events with the wall and stall watchdog; collection of `report.json`, `unknown/` and `last_*.png`; `history.jsonl` triage rules.
     - Fix loop: the deterministic scrubbed bundle, the draft-release upload, and deduplicated `bot-failure` issues with schema 1 plus `"manager": "android"`. Fingerprints match Windows (the test vectors were computed independently in Python).
   - App:
     - `BotService` is a `specialUse` foreground service with a Stop action, a WakeLock and a scheduler.
     - The UI has three tabs: Dashboard, Logs & Runs, and Settings.
     - The token is kept with Keystore AES-GCM.
   - Live check: the debug APK installed and launched on MuMu `127.0.0.1:16480` (API 32). The Dashboard probe reached the in-emulator SuperUser prompt, which was denied, and the badge showed "not available". All three tabs rendered with no crash.
   - Verified live later (2026-12-08, fix-loop rollout):
     - Root runs on MuMu through `/system/xbin/mu_bak`.
     - The GitHub write path: bundle upload with the separate diagnostics token, and issues `#2` and `#3`.
     - `sync_before_run` (`01edcb4`, default `true`): a manual **Run** synced and installed `v0.2.0-beta.12` (`[sync] before run: fillwords`), then the health gate reached `healthy`.
   - Not yet verified live:
     - The Shizuku `UserService`.
     - Exec of a bundled bot from `nativeLibraryDir`.
   - Follow-up: Fillwords' `shells` should add `"direct"`, so root runs avoid `--shell su`.
5. **iOS support: contract, WDA transport and Windows manager.** Goal: a Windows PC runs vision-only bots on stock iPhones over USB, through a preinstalled WebDriverAgent signed with a free Apple ID. The user's reference was a third-party guide whose Windows route (Appium with a preinstalled WDA and a RemoteXPC tunnel) shows that the path is viable. Copy no code or links from it, and don't require Appium.
   **Status: completed 2026-12-07 (Windows-side ready; live iPhone 16e verification pending).**
   - **Host tooling (`protocols/ios-host.md`, routed from `AGENTS.md`):** pinned **go-ios v1.3.2** (MIT, single Windows exe, SHA-256 verified) with unelevated userspace tunnel (`ios tunnel start --userspace`, no admin/WinTun; kernel mode forbidden). Approved **pymobiledevice3 11.70.0** solely for `provision list --udid=<UDID>` (no admin, no tunnel, no Apple credentials) to read SideStore provisioning-profile expiry. Accepted `ios ui run wda` / `ios forward` with Windows Defender Firewall Cancel guidance (`127.0.0.1` works, LAN blocked). Documented Apple Root CA interim trust fix for DDI personalization (`go-ios` #847) and set the `ios doctor` verified iOS ceiling to **27.0.x** (min 18.0; warns above `(27, 0)`, covering current 27.2/27.2.1 until live-verified).
   - **WDA build & SideStore setup:** `.github/workflows/build-wda.yml` (`workflow_dispatch` only, actionlint-clean, never triggered) builds `appium/appium-ios` `packages/webdriveragent` at pinned tag `appium-webdriveragent@17.2.1` (`50c11099e425c5f8c08a09d99c706767333fb5f1`) on `macos-15` (Xcode 16.4), drops incompatible embedded XCTest frameworks, and packages `WebDriverAgentRunner-<version>-unsigned.ipa` + `SHA256SUMS.txt`. `docs/ios-setup.md` documents the current official SideStore flow (**iloader** + **LocalDevVPN**, Developer Mode & trust, sideloading WDA, daily Shortcuts "Refresh All Apps" automation, 3-app free-account limit with SideStore taking 1 slot, and zero Apple credentials in the manager).
   - **Contract & manifest (`protocols/bot-contract.md`, `tools/bot-kit/release_manifest.py`):** added `windows-ios` platform, `ios` object (`bundleId`, `bundleVersions`), `--wda-url`, `--ios-tool`, and `--input-mode wda` while keeping `schema` and `protocol` at 1 (backward-compatible with existing Windows/Android managers). `tools/bot-kit/tests`: 71 tests OK (1 skipped on Windows symlinks; 32 in `test_release_manifest.py`, +18 new).
   - **Template (`templates/rust-android-driver`):** stays zero-dependency (`std::net::TcpStream` HTTP/1.1 + base64 + JSON parser). Added `GameDevice` trait (implemented for Android `Device<T>` and `IosWdaDevice`), `IosWdaDevice` with dynamically measured pixel-to-point scaling (never assumed 1), `VersionCode` (int or string), `Platform::WindowsIos`, `InputMode::Wda`, `contract_bot` iOS path, and stub-WDA tests including the iPhone 16e portrait fixture (`1170×2532` px / `390×844` pt @3x). 83 unit tests + 3 doc tests passed; Clippy clean (`-D warnings`) on Windows and `aarch64-linux-android`.
   - **Windows manager (`managers/windows`, 93 tests, +25 new):** added `ios` module (`IosHost`, `GoIosExe`, `Pymobiledevice3Exe`, `PauseStore`, `ios doctor`), `ios` config section (`manager.example.json`), dual-platform and iOS-only manifest/store/rollback support, `devices` / `run-once` / `daemon` iOS discovery and supervision (per-device userspace tunnel + `ios ui run wda` with backoff and single WDA runner relaunch on `/status` failure after SideStore refreshes), 24 h missed-refresh warning, signing-expiry pause with deduplicated `needs-human` GitHub issues (never `bot-failure`) and neutral `device` health-gate outcome, and stub-WDA E2E integration tests running the real `contract_bot` against an iPhone 16e @3x stub WDA server. `managers/android/` is untouched.
   - **Not yet verified live (no iPhone 16e connected):** running `build-wda.yml` once to publish the unsigned IPA; installing SideStore + LocalDevVPN + WDA on the iPhone 16e; `bot-manager ios doctor` against the real phone (pairing, Developer Mode, DDI with Apple Root CA, iOS 27.x handshake, `pymobiledevice3 provision list` output, `ios ui run wda`, WDA `/status`, and Windows Firewall prompt).
   - **Carried into Phase 6:** run `build-wda.yml` once (user action), complete `docs/ios-setup.md` on the iPhone 16e, verify `bot-manager ios doctor` live (and raise the `27.0.x` ceiling once confirmed, or update pinned `go-ios` if iOS 27.2 needs `#847`/`#885`/`#886`), then build the `windows-ios` Fillwords bot and run the supervised live run + signing-expiry drill.
   - **Host tooling (spike first).** Choose and pin one Windows-capable device stack for: device list and pairing, iOS 17+/18 tunnel, port forwarding, launching the preinstalled WDA runner, app list and versions, app launch, developer disk image mount, and provisioning-profile expiry.
     - Default candidate: **go-ios**, a single MIT binary. Its userspace tunnel may avoid an admin prompt; verify that.
     - Fallback: pymobiledevice3, or Appium's `appium-ios-remotexpc`.
     - Record the choice and the evidence in `protocols/ios-host.md`.
     - If any step needs admin or WinTun, say so before running it. The UAC prompt only appears in the taskbar.
   - **WDA build.** Add a `workflow_dispatch`-only GitHub Actions workflow on a macOS runner in this repo.
     - Build appium/WebDriverAgent at a pinned tag with `build-for-testing` and code signing off.
     - Package `WebDriverAgentRunner-Runner.app` as an unsigned IPA. Follow the official "preinstalled WDA for real devices" rules, including removing the incompatible embedded XCTest frameworks.
     - Publish it with a SHA-256 to a private release.
     - Document the setup in `docs/ios-setup.md`. Check SideStore's current official docs for the steps:
       - The one-time SideStore install from Windows: pairing file and on-device VPN.
       - Sideloading the WDA IPA through SideStore.
       - An iOS Shortcuts automation that runs SideStore "Refresh All" every day, so WDA never reaches its 7-day expiry.
       - Developer Mode and trust.
       - Free-account limits: 7 days, 3 apps (SideStore uses one of them), 10 app IDs per week. Refreshes reuse the same ID.
     - Never handle Apple credentials.
   - **Contract.**
     - Add platform `windows-ios` to `protocols/bot-contract.md` and to `release_manifest.py` (with tests).
     - iOS games need an `ios` manifest object: `bundleId`, and the validated `bundleVersions` (`CFBundleVersion` strings), because `package` and `versionCodes` are Android-only.
     - Run args: `--device <udid>`, `--wda-url <http://127.0.0.1:port>`, and `--ios-tool <path>` where needed. `--input-mode` gains `wda`. On `windows-ios`, `root` is ignored, and `--allow-untested-version` applies to `bundleVersions`.
     - Keep `schema` and `protocol` at 1 if older managers stay safe: they must keep loading a manifest that also lists `windows-ios` and use their own platform. Otherwise bump them, and say why.
     - Events and `report.json` are unchanged. `transport` becomes `wda:<udid>`, and `version_code` carries the bundle version.
   - **Template (`templates/rust-android-driver`).** `DeviceTransport` is shell-based, so don't force iOS into it.
     - Add a narrow game-device trait (screenshot PNG, tap, held multi-point drag, foreground app, launch app, installed version) with implementations for the Android device and an `IosWdaDevice`.
     - `IosWdaDevice` is a minimal WDA HTTP client: a session, `/screenshot`, W3C actions, and pixel-to-point scaling from the measured screenshot and window size, never an assumed scale of 1. Prefer blocking `std` plus a small HTTP dependency the template already allows.
     - Add a `contract_bot` iOS path and unit tests against a stub WDA server.
   - **Windows manager (`managers/windows`).**
     - Discover iPhones next to adb devices, through the pinned tool.
     - `ios doctor` checks pairing, Developer Mode, the DDI, the tunnel, whether WDA is installed, WDA signing expiry, and the `/status` response.
     - Keep the tunnel and forwarding alive for each device, and restart them with backoff.
     - Before each run, check the bundle version against `bundleVersions`.
     - After a SideStore refresh, WDA may be reinstalled or stopped. When `/status` fails, relaunch the runner once before treating it as a `device` failure.
     - Signing expiry: warn 24 h ahead, which means the SideStore refresh was missed. On expiry, pause that phone and open a `needs-human` issue, never `bot-failure`, because expiry is not a bot bug. Treat expiry as the neutral `device` outcome in the health gate.
     - Download, verify and switch `windows-ios` releases with the existing store and rollback.
     - Config: an `ios` section with the tool path, a port range, and the WDA bundle id and suffix as installed.
   - **Verification.** Unit tests for everything. A stub-WDA integration test runs `contract_bot` end to end through the manager. A live check runs only if the user has a signed WDA on a phone. Otherwise, report it as pending, as earlier phases did. The Android manager is unchanged.
6. **First iOS bot (Fillwords) and live run.** Depends on Phase 5 and on the user having signed WDA on an iPhone.
   - First confirm that the game exists on iOS, and get its bundle id.
   - Add a `windows-ios` build to Fillwords. It uses vision only: no level-pack oracle unless the levels can be read without root. Add `bundleVersions` to `bot.json`, and extend release CI.
   - Do a supervised live run under the manager. Then do one deliberate signing-expiry drill to verify the pause and the `needs-human` path.
   **Status: not started.**
7. **Daily level quota scheduler and local web dashboard (Windows manager only).** Decided with the user on 2026-12-07. The scheduler plays a random number of levels per bot each day, in several short sessions at random times inside a window (for example 16:00–21:00). It wakes the phone over adb and puts it back to sleep afterwards. Everything is controlled from a local web page. The Android manager (Orbit Browser) is unchanged.
   - **Decisions (user, 2026-12-07):**
     - Lives in `managers/windows` only.
     - Random daily level total, split into several short sessions at random start times.
     - Manual runs (`run-once` and the dashboard's **Run now**) count toward the day's quota.
     - Multiple bots per phone. Their sessions are **mixed** on one shared timeline per phone: random order, never overlapping, and the same bot does not run twice in a row while another bot still has sessions left. A later `"order": "grouped"` option is possible; mixed is the default.
     - Each bot has its own daily on/off switch, separate from `enabled`. Turning it off stops scheduled sessions only; manual runs and release updates continue.
     - Each bot has run days (weekday toggles), optional random rest days per week, and one-off date skips from the dashboard. Different windows per weekday are deferred.
     - A phone with a secure lock screen (PIN, pattern) is skipped with reason `device_locked`; the manager never enters a PIN. The user can set bot phones to None or Swipe.
     - The UI is a local web page served by the daemon, not a native app or tray app. The command line keeps a thin `schedule` subcommand underneath it.
   - **Config:** a new `daily` object inside the existing per-bot `schedule`. It requires `schedule.windows`, cannot be combined with `every_minutes`, and bots without it keep today's behavior.
     ```json
     "schedule": {
       "windows": ["16:00-21:00"],
       "daily": {
         "enabled": true,
         "days": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"],
         "rest_days_per_week": [0, 1],
         "levels": [25, 35],
         "sessions": [3, 5],
         "min_gap_minutes": 20,
         "min_battery": 30,
         "defer_if_in_use": true
       }
     }
     ```
     A number or a `[min, max]` range is accepted for `levels`, `sessions` and `rest_days_per_week`. `config` validation and `tools/bot-kit/check_config.py` (if it covers this file) reject bad ranges, unknown days, `daily` without windows, and `daily` with `every_minutes`.
   - **Planner (new `daily` module, pure functions, injected clock and seeded RNG):**
     - Per phone, each day (or when the daemon starts mid-window) it rolls every eligible bot's total, session count, per-session level share and random start times inside the remaining window, at least `min_gap_minutes` apart, with no overlap across bots on that phone and the mixing rule above.
     - Rest days are rolled once per ISO week. Plans and rest days are saved atomically in the store (`daily_plan.json`), so a restart never re-rolls them.
     - Progress is the sum of `levels_done` in today's `history.jsonl` records for that device and bot, so manual runs count. Each session gets `--max-levels` set to `min(its share, levels left)`. When the quota is met, remaining sessions are dropped. Unplayed levels move to the next session and are dropped when the window closes; nothing carries into the next day.
     - A switch turned off mid-day drops that bot's remaining sessions; a session already running finishes. A switch turned on mid-day fits new sessions into the remaining window around the other bots, or starts tomorrow if there is not enough time.
     - Local-time scheduling stays correct across DST changes.
   - **Session lifecycle (Android over adb):**
     1. Pre-checks: `dumpsys battery` (skip below `min_battery` unless charging). With `defer_if_in_use`, if the screen is already on and another app is in front, defer 10–15 min within the window.
     2. Wake: `input keyevent KEYCODE_WAKEUP`, `wm dismiss-keyguard`, `svc power stayon usb`.
     3. Lock check: still locked means skip with `device_locked`, recorded in the log and history.
     4. Run through the existing `execute()` (watchdog, collection, health gate and fix loop unchanged).
     5. Restore on every exit path: `svc power stayon false`, then `KEYCODE_SLEEP` if the screen was off before.
     - The PC must be awake: while a window is active the daemon calls `SetThreadExecutionState` (direct FFI, no new crate) to stop idle sleep. Waking a sleeping PC is out of scope (user can add a Task Scheduler wake entry).
     - iOS targets are out of scope for daily mode in this phase.
   - **Local web dashboard (served by `daemon`):**
     - Binds to `127.0.0.1` only, on a configurable port. Rejects requests whose `Host` or `Origin` is not that address, and requires a per-launch token on every write, to block DNS-rebinding and cross-site requests from other browser tabs. No CORS. Prefer `std::net` or one small HTTP-server crate; no web framework, no C toolchain.
     - Shows, per bot: the daily switch, run-day toggles, window, level range, session range, battery threshold, today's progress and next session, with **Run now**, **Skip today** and **Skip date**. A **Pause all** switch. Per phone: today's timeline with completed levels and skip reasons (`device_locked`, low battery, in use, rest day, not scheduled).
     - Settings changes are validated, written to `config.json` atomically, and picked up by the daemon within about a minute with no restart.
     - A thin `bot-manager schedule list|on|off <bot>` subcommand shares the same code path.
   - **Sub-phases:**
     | # | Scope | Acceptance |
     | --- | --- | --- |
     | 7a | `daily` config, validation, planner, tests | Unit tests: times inside the window, gaps held, no cross-bot overlap, mixing rule, quota and carry-over, manual runs counted, run days and rest days, restart keeps the plan, DST days |
     | 7b | Planner wired into `daemon()`, `--max-levels` per session, `schedule` subcommand, live config reload | Integration test with fake bots runs the planned sessions in order and stops at the quota |
     | 7c | Wake, lock check, restore, battery and in-use checks, `SetThreadExecutionState` | Live on the user's phone: screen off, wakes, plays its share, sleeps, settings restored; locked phone gives `device_locked` |
     | 7d | Local web dashboard | Host/Origin/token checks tested; switches and settings round-trip through `config.json`; timeline matches the plan |
     | 7e | README and `manager.example.json` | Docs match the code |
   - Validation per `protocols/validation.md`: `cargo test`, Clippy with `-D warnings`, `cargo fmt --check`.
   - **Agent setup for Phase 7 (user decision, 2026-12-07; overrides the general setup above for this phase):**
     - **Orchestrator:** one thread on **Gemini 4 Neon, Medium** (`antigravity`, `gemini-4-neon`, thought_level `medium`). It oversees all of 7a–7e in order, writes one structured order per sub-phase, reviews each result independently, updates the status below, and reports to the user between sub-phases.
     - **Executor:** **Claude Opus 5.5, Medium** (`claudeAgent`, `claude-opus-5-5`, effort `medium`) through `delegate_task`, with a **new executor session for each sub-phase**. Within a sub-phase, corrections go to that same executor. Only one executor is active at a time, with no nested agents.
   **Status: completed 2026-12-08 (code, 154 tests, live Moto g power 2026 7c checks, and live 7d dashboard verified).**
   - **7a completed (2026-12-07):** `Schedule.daily` (`DailySchedule`, `Weekday`, `RangeSpec`) and validation in `managers/windows/src/config.rs`; pure `daily` planner (`Zone`/`LocalZone`, SplitMix64 `Rng`, ISO-week rest days, mixed/gapped timeline, quota & carry-over, mid-day toggles, DST handling, atomic `daily_plan.json` persistence) in `managers/windows/src/daily.rs`; daily summary in `status`. 111 tests (+18 new), `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` all pass.
   - **7b completed (2026-12-07):** `daily` planner wired into `daemon_with()` (`src/scheduler.rs`) for Android targets with per-session `--max-levels` override (`src/manager.rs`); `bot-manager schedule list|on|off <bot>` CLI (`src/main.rs`) using shared validated atomic config edits (`config::update_file`, `set_daily_enabled`); live config reload (`ConfigWatch`, `DaemonStatus`, restart-only change warnings); read-only `status`/`schedule list`. 120 tests (+9 new, including fake-bot daily session order/quota and live-reload integration tests); fmt, clippy, and test all pass.
   - **7c completed (code + fake-adb + live Moto g power 2026 verified 2026-12-08):** `managers/windows/src/power.rs` adds Android `dumpsys` parsers (Android 9–16, including `dumpsys trust` `deviceLocked=1`/`0` verified on Android 16), battery & `defer_if_in_use` pre-checks (10–15 min deferral within window), wake (`KEYCODE_WAKEUP`, `wm dismiss-keyguard`, `svc power stayon usb`), lock-screen check with neutral `device_locked` `history.jsonl` recording (`needs_triage: false`, no health-gate impact), RAII `WakeGuard` restore on every exit path, and direct-FFI Windows `SetThreadExecutionState` `KeepAwake` guard during open daily windows. Session skip/deferral notes persisted in `daily_plan.json`. Live verified on Motorola g power 2026 (`ZL832839WV`, Android 16): (1) locked phone → `device_locked` neutral skip + restore to `stay_on=0` / `Dozing`; (2) unlocked phone → wake from `Dozing`, run session (`--max-levels 1`, `outcome: ok`, `levels_done: 1`), restore to `stay_on=0` / `Dozing`. 154 tests; fmt, clippy, and test all pass.
   - **7d completed (2026-12-08):** `managers/windows/src/dashboard.rs` + `src/dashboard.html` add a zero-dependency `std::net` HTTP/1.1 dashboard served by `daemon` on `127.0.0.1:<port>` (configurable via `dashboard.enabled` / `dashboard.port`, default `17823`). Strict security: exact `Host: 127.0.0.1:<port>`, matching `Origin`, `Sec-Fetch-Site`, 32-byte `BCryptGenRandom` per-launch token (`X-Dashboard-Token`, constant-time compare), per-response nonce CSP, defensive headers, no CORS, bounded size/time/connections. Supports Pause all, Run now, Skip today, Skip date, validated atomic `config.json` round-trips (`update_bot_schedule`, `set_skip_date`) with immediate daemon reload, and per-phone timeline with completed levels and skip reasons. 154 tests (+11 new); fmt, clippy, and test all pass.
   - **7e completed (2026-12-08):** `managers/windows/README.md` and `managers/windows/manager.example.json` updated to match Phases 7a–7d (`schedule.daily`, `dashboard`, `schedule list|on|off`, live reload, phone power & PC keep-awake, `daily_plan.json`, security model); `example_config_parses_with_defaults` extended to assert `dashboard` and all `schedule.daily` fields. 154 tests; fmt, clippy, and test all pass.
   - **Live verification:** 7c locked (`device_locked`) and unlocked (wake → play → sleep + restore) checks passed on Motorola g power 2026 (`ZL832839WV`, Android 16); 7d dashboard served and opened live at `http://127.0.0.1:17823/` (`localhost` rejected with `403`). `managers/android/` untouched.

## Risks
- Unattended play on real accounts can break a game's terms of service and get accounts banned. Human-like timing reduces this risk but does not remove it.
- An agent-written fix reaching devices without review is the largest operational risk. The stable-promotion gate is the mitigation.
- The Phase 7 dashboard can change config and start runs. Any web page open in the same browser could try to call it, so the localhost binding, Host/Origin checks and per-launch token are required, not optional.
