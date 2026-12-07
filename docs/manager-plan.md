# Bot Manager plan

Status: Phases 0–4 completed 2026-12-06. Phase 5 (iOS support) completed 2026-12-07 (Windows-side ready; live iPhone 16e check pending). Phase 6 (first iOS bot) not started. Decisions recorded 2026-12-06, and the iOS decision changed 2026-12-07.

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
   - Protocol: `protocols/fix-loop.md` covers the architecture, token scopes, issue metadata schema 1, dedup, the label lifecycle (`bot-failure`, `fix-in-progress`, `beta-published`, `needs-human`), untrusted-input rules and the beta-only deployment gate. The ready-to-paste scheduled-task prompt is `docs/fix-loop-prompt.txt`. No live task is scheduled yet.
   - Manager (`managers/windows`, 68 tests):
     - New `bundle` module: a deterministic stored zip, size-capped and token-scrubbed, with no new dependency.
     - New `triage` module: fingerprint dedup through `collected/reported.json` and open-issue markers, a draft-release upload, labels, and a `bot-failure` issue with a metadata JSON block.
     - GitHub write calls in `release`. The token goes only to the API host and the upload host.
     - Health gate in `store`: `pending` or `healthy` per channel, auto-rollback and quarantine. `device` and `cancelled` outcomes are neutral.
     - New commands `report-triage [--dry-run]` and `unquarantine`. `status` shows health and quarantine. Reporting is wired into `run-once` and `daemon`. Config gets `fix_loop` (off by default) and `health_check` (on).
   - Not yet verified live: the GitHub write path has been tested only against a local HTTP stub and an in-memory fake. The first live use needs a private diagnostics repo, a fine-grained token with the documented scopes, and one `report-triage` run. A hand-run of the fix-loop prompt must be reviewed before it is scheduled.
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
   - Not yet verified live:
     - A bot run through root or Shizuku on a device.
     - The Shizuku `UserService`.
     - Exec of a bundled bot from `nativeLibraryDir`.
     - The GitHub write path.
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

## Risks
- Unattended play on real accounts can break a game's terms of service and get accounts banned. Human-like timing reduces this risk but does not remove it.
- An agent-written fix reaching devices without review is the largest operational risk. The stable-promotion gate is the mitigation.
