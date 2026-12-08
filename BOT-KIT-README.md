# Universal Bot Engineering Kit

Reusable, language-independent agent instructions and deterministic tooling for building, repairing, stabilizing, and migrating bots—with dedicated support for puzzle solvers, Android APK analysis (REA), and mandatory Rust Clippy validation.

## Quick start
1. **Install into a repo:**
   ```sh
   python tools/bot-kit/install_kit.py --target /path/to/your-bot-repo --dry-run
   python tools/bot-kit/install_kit.py --target /path/to/your-bot-repo
   ```
   This copies the kit non-destructively (preserving existing `context/` notes, bot code, and game data), creates `artifacts/`, `data/app/game/`, and `data/data/game/`, copies `tools/mumu_env.py`, merges `.gitignore`/`.ignore` rules, and runs `check_config.py`. Pass `--with-rust-android-template` to also copy the optional `templates/rust-android-driver/` starter crate.
2. **Choose one client & configure models:** Read `MODEL-SETUP.md` (supports Codex, Claude Code, and Antigravity). Verify static config with `python tools/bot-kit/check_config.py` (Python 3.11+).
3. **Run a workflow:** Use one of the root prompt templates (`START-PROMPT.txt`, `CURRENT-BOT-PROMPT.txt`, `MIGRATION-PROMPT.txt`, `RESET-PROMPT.txt`, `RESUME-PROMPT.txt`) or ask your agent directly while referencing `AGENTS.md`.
   * **In-place repair:** Run in your bot root (or name the bot subfolder).
   * **Legacy migration:** Keep the original bot read-only in `legacy-bot/` and target `bot/`.

## Example requests

| Goal | Prompt |
| --- | --- |
| New bot | Follow `AGENTS.md`. Activate Development Mode (`protocols/modes.md`). Build a bot that [requirements]. |
| Investigate | Activate Audit Mode (`protocols/modes.md`). Investigate [issue] without editing files. |
| Repair | Activate Root-cause repair (`protocols/modes.md`). Fix [failure] and add regression coverage. |
| Full maintenance | Use `CURRENT-BOT-PROMPT.txt` (freezes features; audits, repairs, simplifies, and validates). |
| Android analysis | Activate Android Analysis Mode (`protocols/android-rea.md`). Inspect `data/app/game/` and `data/data/game/` read-only. |

## Layout
- `AGENTS.md`, `EXECUTOR.md`, `ENGINEERING.md`: role router, sole-worker rules, and shared engineering standards.
- `.codex/`, `.claude/`: client-specific model and single-worker caps (Antigravity uses native Orchestrator mode).
- `.agents/skills/`: progressive-disclosure `SKILL.md` pointers for Antigravity/Codex (`android-rea`, `solver-verification`, `bot-maintenance`, `bot-migration`).
- `protocols/`: 15 on-demand workflows (`modes.md`, `orchestration.md`, `validation.md` (includes optional RTK), `solver.md`, `android-rea.md`, `android-e2e.md`, `windows-host.md`, `ios-host.md`, `bot-contract.md`, `fix-loop.md`, `ad-closer.md`, `framework-improvement.md`, `context-lifecycle.md`, `migration.md`, plus `executor.md` compatibility pointer). Deep reference material lives in `docs/` (`fix-loop-spec.md`, `ios-spike-reference.md`).
- `context/`: templates, `INDEX.md`, `task-ledger.md`, `orchestration-state.json`, and role-owned checkpoints (`orchestrator-checkpoint.md`, `executor-checkpoint.md`).
- `tools/bot-kit/`:
  - `install_kit.py`: non-destructive repo installer (`--dry-run`, `--with-rust-android-template` supported; the template's `bot-ad-closer` dependency is pinned to `git` + tag `ad-closer-v<version>`, overridable with `--ad-closer-git`, `--ad-closer-tag` or `--ad-closer-path`).
  - `bump_ad_closer.py`: rewrites the `bot-ad-closer` dependency in a bot repo's `Cargo.toml` files to a new `--tag`, `--rev` or local `--path` (`--dry-run`, `--validate` runs cargo check/clippy/test).
  - `check_config.py`: static config & cross-reference linter (`python tools/bot-kit/check_config.py`).
  - `apk_recon.py`: read-only stdlib upfront APK recon helper (engine/ABI, plaintext vs. packed assets, UI dialog/popup symbols, game mechanic/feature symbols, bundled ad SDKs).
  - `game_cache.py`: deterministic SHA-256 inventory/snapshot helper for `data/app/game/` and `data/data/game/` (Python 3.9+).
  - `release_manifest.py`: zero-dependency release manifest tool. `build` finalizes a template `bot.json` from the files in `dist/` (version, file names, SHA-256, size, and `SHA256SUMS.txt`). `validate` checks a manifest against `protocols/bot-contract.md` (`--template` accepts placeholders; `--dist` verifies the files).
  - `experience.py`: zero-dependency experience ledger (`init-entry`, `import`, `add-item`, `bump`, `merge`, `resolve`, `prune`, `list`, `render`) over `experience/index.json`; `--framework-root` points it at the Bot Framework checkout from a bot repo.
  - `run_check.py`: revision-linked validation runner with local log capture under `artifacts/validation/`.
  - `tests/`: helper unit tests (`python -m unittest discover -s tools/bot-kit/tests -v`).
- `tools/mumu_env.py`: optional Windows MuMu Player 12 helper (`status`, `start`, `stop`, `adb`, `screenshot`, `root-check`, `su`, `packages`, `evdev-info`, `pull-apk`) for live emulator E2E testing.
- `modules/bot-ad-closer/`: zero runtime-dependency (pure `std`; `png` is a test-only dev-dependency), platform-neutral Rust ad closer (close/skip detectors, ad state machine, failure telemetry, fixture regression suite). Bots pin it by git tag `ad-closer-vX.Y.Z`; triage and patch rollout follow `protocols/ad-closer.md`. The installer does not copy it.
- `templates/rust-android-driver/`: opt-in, game-agnostic Rust starter crate whose only dependency is `bot-ad-closer` (a path dependency in this repo; the installer pins it to a git tag). It contains the bot run protocol helpers (`contract`: standard CLI, JSON-line events, exit codes, `report.json`), the `DeviceTransport` trait with a `windows-adb` transport (adb from the PC) and an `android-local` transport (on-device `sh`, root `su` or Shizuku `rish`), the `auto` / `inject` / `root-evdev` / `adb` input driver over any transport, the persistent `app_process` injector (Java source and build scripts in `injector/`), focus classification and thin adapters over the `bot-ad-closer` ad handler and detectors, the platform-neutral `GameDevice` trait with the `windows-ios` `IosWdaDevice` WebDriverAgent client, `artifacts/unknown/` self-recording, the root read-only heap-scan data oracle, and a seeded humanizer with timed gestures.

## Bot managers
Bots that run under the Windows or Android bot manager follow `protocols/bot-contract.md`. Each release ships a `bot.json` manifest with the game package and supported `versionCode`s, the platforms (`windows-adb`, `android-local`, and `windows-ios` for stock iPhones driven through WebDriverAgent with the `ios` bundle id and `bundleVersions`; host setup in `protocols/ios-host.md`), the root requirement (ignored on `windows-ios`), one file per platform with SHA-256 checksums, companion assets such as the injector jar, and `minManagerVersion`. At run time a bot takes the standard CLI flags, writes JSON-line events to stdout and human logs to stderr, exits with a fixed code, and writes `report.json`. The Rust template implements all of this. See its README.

The Windows manager lives in `managers/windows` (`bot-manager`, Rust). It installs bots from GitHub Releases, verifies them and keeps the previous version for rollback. It finds adb devices and their root, runs bots under a watchdog on several devices and on schedules, and collects `report.json` and `artifacts/unknown/`. See `managers/windows/README.md`. The kit installer does not copy it into bot repos.

The Android manager lives in `managers/android` (Kotlin app `com.botframework.manager`). It runs bots on the phone itself: as root through `su` (including MuMu's `mu_bak`), or at shell uid through Shizuku. It uses the same release, verify and rollback store, the same health gate and the same fix-loop bundles and issues, all from a foreground service with a scheduler. Downloaded binaries are staged to `/data/local/tmp/bot-manager/` because of Android 10+ W^X; binaries bundled in the APK run from `jniLibs`. Build it with `gradlew assembleDebug`. See `managers/android/README.md`. The kit installer does not copy it either.

The fix loop (`protocols/fix-loop.md`) closes the circle. When a run needs triage, the manager uploads a size-capped, token-scrubbed diagnostic bundle to a draft release and opens a `bot-failure` issue, deduplicated by fingerprint. A T3 Code scheduled task (`docs/fix-loop-prompt.txt`) diagnoses the issue, opens a fix PR and publishes a **beta** pre-release only; the user promotes to stable. On the device side, a health check gates every newly installed version and rolls back automatically, quarantining the bad version, after repeated failures.

## Experience history & framework improvement
Substantive sessions (a new bot, a migration, a full maintenance cycle with real friction) end with a short experience entry (`protocols/framework-improvement.md`). Bot repos write `artifacts/experience-entry.md`, which `python tools/bot-kit/experience.py import artifacts/experience-entry.md --framework-root <path-to-bot-framework>` records in this repo's `experience/` ledger. Recurring items are bumped, not duplicated. `experience/HISTORY.md` ranks open friction by count, and `IMPROVE-FRAMEWORK-PROMPT.txt` runs an improvement session: read history first, fix evidenced and recurring items, then `resolve` and `prune` them into `experience/ARCHIVE.md`. `experience/` and that prompt stay in the template root; the installer does not copy them.

## Notes
- **Optional external tools:** REA CLI (`protocols/android-rea.md`) and RTK (`protocols/validation.md`, RTK section) are not bundled; install them separately only if needed. Never register REA MCP.
- **Upgrading an existing workspace:** `install_kit.py` preserves populated `context/` files, checkpoints, game data, and bot code—review `.codex/config.toml` and `.claude/settings.json` if you have custom overrides.
