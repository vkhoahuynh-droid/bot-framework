# Android bot manager

`Orbit Browser` (application id `com.orbit.browser`; Kotlin namespace `com.botframework.manager`) is the Android bot manager: it runs framework bots on the phone itself. It is the on-device counterpart of `managers/windows` and keeps the same contracts:
- Installs bots from GitHub Releases. Files are verified (SHA-256 and size) before a version goes live, the switch is atomic, and the previous version is kept for rollback.
- Runs bots as root through `su`, or at shell uid through Shizuku, under a wall-time and stall watchdog, from a foreground service with a scheduler.
- Collects `report.json`, `unknown/` and `last_*.png` failure screens.
- Feeds the fix loop: it builds token-scrubbed diagnostic bundles, uploads them to a draft release, opens deduplicated `bot-failure` issues (metadata schema 1), and gates new versions with a health check that rolls back and quarantines automatically.

It follows `protocols/bot-contract.md` (manifest schema 1, run protocol 1, platform `android-local`) and `protocols/fix-loop.md`. Phase 4 of `docs/manager-plan.md` built it. Fix-loop setup, the weekly review and promote routine, and how to onboard a new bot are in `docs/fix-loop-spec.md` ("User runbook").

## Build and test

```powershell
cd managers\android
$env:JAVA_HOME = "<JDK 17 or 21>"      # e.g. %LOCALAPPDATA%\BotFrameworkTools\jdk21
$env:ANDROID_HOME = "C:\Android\Sdk"   # needs platforms;android-35 and build-tools
.\gradlew.bat testDebugUnitTest        # JVM unit tests for the pure-Kotlin core
.\gradlew.bat assembleDebug            # app\build\outputs\apk\debug\app-debug.apk
adb install -r app\build\outputs\apk\debug\app-debug.apk   # installs as com.orbit.browser
```

Toolchain: Gradle 8.10.2 (wrapper), Android Gradle Plugin 8.7.3, Kotlin 2.0.21, compileSdk and targetSdk 35, minSdk 26 (Android 8.0), Java 17 bytecode. The only dependencies are `androidx.core` and Shizuku (`dev.rikka.shizuku:api` and `provider` 13.1.5). The JSON codec and the zip writer are built in.

The core (`core/`) has no Android dependencies, so manifest checks, release selection, the store, the runner and watchdog, collection, bundles, triage and the backend command layer are all tested on the JVM. Fake processes, a fake device and an in-memory GitHub stand in for the real things, and a small local HTTP server checks the token and redirect rules.

## Backends

The manager picks a backend per run. `backend` in the config can force one.

| Backend | How | Rights | Bots it can run |
| --- | --- | --- | --- |
| Root (`su`) | Tries `su_path`, then `su`, `/system/xbin/mu_bak` (MuMu), `/system/xbin/su` and `/sbin/su`. The first one where `id -u` prints `0` wins. Every manager command is `<su> -c <cmd>`. | uid 0 | All bots, including `root: required` (injector, memory oracle, config watch). |
| Shizuku | `ShizukuProvider` in the manifest. The app asks for the Shizuku permission (Dashboard button), then binds a `UserService` (`IShellService`) that runs in Shizuku's shell process and spawns commands with pipes. | uid 2000 (shell) | Bots whose manifest does not say `root: required`. |

The order is root first, then Shizuku (`backend: "auto"`).

The bot is started once through the backend by a small launch script. The script `cd`s into the run dir, writes its pid, then `exec`s the bot. The bot then runs with the backend's rights and needs no nested `su` per device command. The manager chooses the bot's `--shell` from the `shells` list of its `android-local` build:

| Backend | `direct` listed | Only `su` listed | Only `shizuku` listed |
| --- | --- | --- | --- |
| Root | `--shell direct` | `--shell su --su <probed su>` | `--shell shizuku --rish <shim>` |
| Shizuku | `--shell direct` | refused | `--shell shizuku --rish <shim>` |

The shim (`/data/local/tmp/bot-manager/bin/rish-shim`) is just `exec /system/bin/sh "$@"`, because the bot already runs with the right uid. **Bots should list `"direct"` in `shells`**, so they run commands in-process instead of through a shell per command.

Gates, as on Windows:
- A `root: required` bot is skipped without root.
- The game's `versionCode` must be in the manifest's `versionCodes` unless `allow_untested_version` is on. With it on, the manager passes `--allow-untested-version`.

Stop kills the bot's whole process tree, children first. The tree comes from `ps -A -o PID,PPID`, starting at the launch script's pid.

## Android 10+ W^X and where binaries run

Apps cannot execute files they wrote into their own data dir (W^X, Android 10+). The manager therefore runs bot binaries in one of two ways:
- **Downloaded releases** (`source: "release"`). The `android-local` executable and its asset files are verified in the app's store. They are then staged to `/data/local/tmp/bot-manager/<bot>/<version>/` through the backend. Each file is written with `cat > tmp`, `chmod 0755`, `mv`. Before every run, the device copy is re-checked with `sha256sum` and rewritten if it differs. Under root the tree is then `chown`ed to shell (2000) so a Shizuku run can use it too. Shell and root may execute there.
- **Bundled in the APK** (`source: "bundled"`). Put the executable at `app/src/main/jniLibs/arm64-v8a/libbot_<name>.so`, with its `bot.json` and asset files under `app/src/main/assets/bundled/<name>/`. Packaging uses `useLegacyPackaging`, so the `.so` is extracted to `nativeLibraryDir`, where exec is allowed. The executable and assets are still checked against the bundled `bot.json`. Root runs it straight from `nativeLibraryDir`; Shizuku gets a staged copy. Bundled bots have no channel, sync or health gate. Both paths are gitignored, so bundling is a local build choice.

Per run, the remote run dir `/data/local/tmp/bot-manager/runs/<bot>/<run_id>/` is passed as `--artifacts`. The bot's stdout and stderr stream straight into local files. Afterwards the manager pulls `report.json`, `unknown/` and `last_*.png` back with safe-name checks and removes the remote dir. `persistent_data_dir` points at `/data/local/tmp/bot-manager/persistent/<bot>/local/`, which survives runs and version changes.

## Configure

No JSON editing is needed for normal use:
1. Paste a GitHub token in **Settings** and tap **Save token**. Bot discovery starts by itself.
2. Discovery lists the repositories the token can read (`GET /user/repos`, newest 300) and keeps those whose releases carry a valid schema-1 `bot.json` with an `android-local` build. `stable` is chosen when a non-pre-release has one, otherwise `beta`. Other repos (for example `bot-framework` itself) are skipped. New bots are appended with `stall_timeout_secs` 180 and no `max_run_secs` of their own, so the global limit (default 14400) applies; both can be changed under Settings on the bot's Dashboard card; Fillwords also gets `persistent_data_dir: --level-pack-dir` (unknown bots get none, because an unknown flag would make them exit `bad_args`). Bots already in the config (same name or repo) keep every setting. Then the manager syncs, so the new bots are installed. The result shows as a toast, in the live log and on the Dashboard (`Discovered 1 bot: fillwords (beta)`).

The Settings tab holds:
- the GitHub token (masked; stored encrypted) and **Discover & Sync**;
- an optional **Diagnostics GitHub token** (masked; stored encrypted; **Save diagnostics token** / **Clear diagnostics token**). When saved, it is used only for the diagnostic-bundle calls on the diagnostics repo (draft release lookup/create, asset upload/replace); sync, discovery, labels and issues keep using the main token. Left empty, the main token does everything, as before. A fine-grained PAT has one permission set for all its repos, so this lets the main token cover the bot repos only (Contents: Read-only, Issues: Read and write) and the diagnostics token the diagnostics repo only (Contents: Read and write);
- one form per bot: **Enabled**, **Channel** (`stable`/`beta`), **Max levels**, **Target level (stop at)**, **Save** and **Remove**;
- **Add a bot by repository**, for a repo discovery does not see;
- the runner: su path, backend, allow-untested-version, sync before a manual run, default max levels, schedule interval, fix-loop switch and diagnostics repo;
- **Advanced: Raw JSON**, hidden until **Show raw JSON** is tapped, for the whole `config.json`.

Saving validates first. Unknown keys are refused, so typos fail loudly.

| Key | Default | Meaning |
| --- | --- | --- |
| `bots[]` | empty | `name` (`[a-z0-9-]+`), `repo` (`owner/repo`), `channel` (`stable` or `beta`), `enabled`, `source` (`release` or `bundled`), `max_levels`, `target_level` (in-game level to stop at; passed as `--target-level` when above 0), `input_mode`, `max_run_secs`, `stall_timeout_secs`, `persistent_data_dir`, `extra_args`. |
| `api_base` | `https://api.github.com` | GitHub API base. |
| `backend` | `auto` | `auto` (root, then Shizuku), `root` or `shizuku`. |
| `su_path` | none | su binary tried first, e.g. `/system/xbin/mu_bak` on MuMu. |
| `allow_untested_version` | `false` | Run on a game versionCode the manifest does not list (passes `--allow-untested-version`). |
| `max_levels` | none | Default `--max-levels` for bots that set none. |
| `max_run_secs` | `14400` | Wall-clock limit per run. |
| `stall_timeout_secs` | `600` | Limit without a progress event (`started`, `level_done`, `ad_closed`, `unknown_recorded`). |
| `schedule_interval_minutes` | `180` | When the scheduler is on: one pass over all enabled bots at most this often. |
| `poll_interval_secs` | `900` | How often the scheduler checks for new releases (minimum 60). |
| `sync_before_run` | `true` | A manual **Run** / **Run all now** first syncs the bots it is about to run, so a published fix reaches the phone without the scheduler. Best effort: no network, a GitHub error or a tampered release logs a `[sync]` line and the run goes ahead on the installed version. Quarantined versions are still skipped. Scheduled passes do not do this (they already sync every `poll_interval_secs`). |
| `fix_loop` | off | Same keys and defaults as Windows: `enabled`, `diagnostics_repo`, `draft_release_tag`, `issue_labels`, `dedup_window_secs`, `max_bundle_bytes`. |
| `health_check` | on | Same keys and defaults as Windows: `enabled`, `min_success_runs`, `max_failures_before_rollback`, `rollback_on_outcomes`. |

Example for Fillwords on a rooted MuMu instance:

```json
{
  "bots": [
    {
      "name": "fillwords",
      "repo": "vkhoahuynh-droid/fillwords",
      "channel": "beta",
      "persistent_data_dir": "--level-pack-dir",
      "max_levels": 5,
      "target_level": 331
    }
  ],
  "backend": "auto",
  "su_path": "/system/xbin/mu_bak",
  "schedule_interval_minutes": 180,
  "fix_loop": { "enabled": false, "diagnostics_repo": "owner/bot-diagnostics" }
}
```

## Using the app

- **Dashboard.** Shows the root and Shizuku badges with the **Check root & Shizuku** probe button. When Shizuku is running but not yet allowed, it also shows **Grant Shizuku permission**. Below that is the runner card: status, **Sync all**, **Run all now**, **Stop** and **Scheduler on/off**, plus the pending-triage count with **Report now** (needs the fix loop on) and **Dry run**. With no bots configured, a **Get started** card shows the two steps (token in Settings, then **Discover & Sync**); otherwise the runner card has **Discover bots**. Each bot gets a card with its channel, a `Target: Lv N` pill when a target level is set, the last completed in-game level, current and previous version, health, quarantined versions, and the buttons **Sync**, **Run**, **Stop**, **Rollback** and **Unquarantine**, plus **Settings**, which opens that bot's form (enabled, channel, levels, limits) in the card. With `sync_before_run` on (the default), **Run** and **Run all now** sync first; the log shows `[sync] before run: ...`.
- **Logs & Runs.** Recent runs (outcome, version, levels, last completed in-game level from `level_done.label`, triage reason, issue link) and the live log. Log lines are scrubbed of every saved token before they are kept.
- **Settings.** See above.

All work runs in `BotService`, a foreground service (type `specialUse`) on one worker thread. It shows a notification with a **Stop** action and holds a partial WakeLock while it works. With the scheduler on, it ticks every 30 s: it polls for releases every `poll_interval_secs` and runs a pass over the enabled bots every `schedule_interval_minutes`. A boot receiver restarts the scheduler if it was on.

Permissions: `INTERNET`, `FOREGROUND_SERVICE` and `FOREGROUND_SERVICE_SPECIAL_USE`, `POST_NOTIFICATIONS` (asked on Android 13+), `WAKE_LOCK`, `RECEIVE_BOOT_COMPLETED`, and `QUERY_ALL_PACKAGES` (to read the game's versionCode).

## Data layout

App-private (`/data/data/com.orbit.browser/files/data/`). The formats are the same as the Windows manager's, so `state.json`, `history.jsonl` and `reported.json` load on either side:

```text
store/<bot>/state.json                     current/previous per channel, health, quarantine
store/<bot>/versions/<version>/{bot.json, <exe>, <assets>}
runs/<bot>/local/<run_id>/{events.jsonl, stderr.log, report.json, unknown/..., last_*.png}   (last 30 kept)
collected/history.jsonl, known_unknown_reasons.json, reported.json, unknowns/<bot>/<run_id>/
```

Retention (automatic, no user action):

| What | Kept |
| --- | --- |
| Live log (Logs & Runs) | last 600 lines, in memory |
| `runs/<bot>/local/<run_id>/` | last 30 runs per bot, pruned after each run |
| `collected/unknowns/<bot>/<run_id>/` (evidence) | newest 20 per bot among runs that no longer wait for triage, pruned after each pass and after each non-dry **Report now** |
| Evidence of a `needs_triage` run not yet in `reported.json` `runs` | always, until it is reported (also while the fix loop is off) |
| `history.jsonl`, `reported.json`, `known_unknown_reasons.json` | never pruned by evidence retention |

An evidence directory with no history record yet (a run still being collected) is also kept. Run ids sort chronologically, so the oldest directories go first.

On the device, shared with shell: `/data/local/tmp/bot-manager/{<bot>/<version>/, runs/, persistent/<bot>/local/, bin/rish-shim}`.

Issue metadata has the same schema 1 fields as Windows, plus `"manager": "android"`. `device` is the phone's manufacturer and model.

## Security

- Both tokens (main and optional diagnostics) are stored with AES-GCM under an Android Keystore key and are never written to `config.json`. App backup is disabled (`allowBackup=false`). Every saved token is scrubbed from the live log, bundles and issue text.
- Tokens are sent only to `api_base` and its upload host; the diagnostics token only for requests on the diagnostics repo. Redirects are followed by hand, and the redirect to release storage gets no token.
- Manifest file names with `/`, `\`, `..`, `:` or control characters are rejected before anything is downloaded. Downloads are capped at the manifest size and hashed before they are staged. A tampered file stops the sync, and the current version stays active.
- Pulled artifacts must have safe names, and their size is capped.
- Everything under `/data/local/tmp/bot-manager/` is readable by shell. That is why the device copy is re-hashed before every run.
- Token scopes are in `protocols/fix-loop.md`: bot repos need Contents read and Issues write; only the diagnostics repo needs Contents write (held by the diagnostics token when one is saved).

## Verified live

On MuMu (Android 12) with real fine-grained tokens, 2026-12-08 (`docs/fix-loop-rollout-plan.md`):
- Root runs through `/system/xbin/mu_bak`.
- The per-bot Settings form and the `sync_before_run` checkbox.
- Bundle upload with the separate diagnostics token, scrubbed `bot-failure` issues, and dedup.
- A manual **Run** that synced and installed a new beta (`[sync] before run: fillwords`, then `installed 0.2.0-beta.12 (previous 0.2.0-beta.11), health pending`), followed by `[health] fillwords 0.2.0-beta.12 (beta): healthy` after one clean run.

## Not verified live yet

- A bot run through Shizuku on a device, and the Shizuku `UserService` path.
- Exec of a bundled bot from `nativeLibraryDir`.
- Bot discovery against the real GitHub API (tested against stubs only).

The debug APK has been installed and launched on MuMu (Android 12, API 32) under the old application id `com.botframework.manager`. There, the Dashboard probe, the in-emulator SuperUser prompt and the three tabs worked. The renamed `com.orbit.browser` build installs as a separate app.
