# Windows bot manager (MVP)

`bot-manager` runs bots built on the framework against Android devices over adb. It does four things:
- Installs bots from GitHub Releases. Files are verified before a version goes live, the switch is atomic, and rollback is supported.
- Finds devices and detects root on each one.
- Runs bots under a watchdog, on several devices in parallel and on schedules.
- Collects reports and self-recorded unknowns for the fix loop.

It follows `protocols/bot-contract.md` (manifest schema 1, run protocol 1). This is Phase 2 of `docs/manager-plan.md`.

## Build and test

```powershell
cd managers\windows
cargo build --release          # target\release\bot-manager.exe
cargo fmt --check; cargo clippy --all-targets -- -D warnings; cargo test
```

Dependencies are `ureq` with `native-tls` (Windows SChannel, so no OpenSSL and no C toolchain), `serde`, `serde_json`, `sha2`, `chrono` and `ctrlc`. Tests need Windows: the fake bots are `.cmd` scripts.

## Configure

Copy `manager.example.json` to `manager.json` (gitignored) and edit it. Pass it with `--config <path>`, set `BOT_MANAGER_CONFIG`, or keep `manager.json` in the current folder.

| Key | Default | Meaning |
| --- | --- | --- |
| `adb_path` | `adb` | adb executable. Bots receive it as an absolute `--adb`. |
| `data_dir` | `<config dir>/data` | Store, runs, persistent data and collected evidence. A relative path is resolved against the config file's folder. |
| `github_token_env` | `BOT_MANAGER_GITHUB_TOKEN` | Name of the environment variable that holds the token. The token itself never goes in the file. |
| `poll_interval_secs` | `900` | How often the daemon checks for new releases (minimum 60). |
| `max_parallel_devices` | `4` | Devices running bots at the same time. |
| `bots[]` | | `name`, `repo` (`owner/repo`), `channel` (`stable` or `beta`), `enabled`, `extra_args`, `persistent_data_dir`, `max_levels`, `input_mode`, `max_run_secs` (default 14400), `stall_timeout_secs` (default 600), `schedule`. |
| `devices[]` | empty | `serial`, `auto_connect` (runs `adb connect` for `host:port`), `su`, `channel_override`, `allow_untested_version` (default `false`), `enabled`, `bots` (a subset). |

Notes:
- **Device list.** With no `devices`, every online device is used. Once any device is listed, only the listed, enabled devices are used, so an unlisted phone plugged in by accident is never driven.
- **`persistent_data_dir`.** This names a bot flag, for example `--level-pack-dir`. The manager passes `<data_dir>/persistent/<bot>/<device>/` through it, and that folder survives runs and version changes.
- **`extra_args`.** These cannot set flags the manager owns (`--device`, `--adb`, `--report`...).
- **`schedule.windows`.** Daily local-time windows written as `"HH:MM-HH:MM"`; a window can cross midnight. Runs start only inside a window.
- **`schedule.every_minutes`.** At most one start per interval, counted from the previous start.
- **Combinations.** Windows without an interval give one run per window. Neither key means continuous mode: the bot restarts 60 s after its last run ended.

## Commands

```text
bot-manager [--config manager.json] devices        # adb devices, root, game versionCode, per-bot gate
bot-manager sync [--bot fillwords]                 # install the newest release of each channel in use
bot-manager rollback fillwords [--channel beta]    # current <-> previous, after re-verifying previous
bot-manager run-once [--bot fillwords] [--device 127.0.0.1:16480]
bot-manager daemon                                 # poll releases + scheduled runs; Ctrl-C stops cleanly
bot-manager status                                 # installed versions and recent runs
```

Exit codes:
- `0`: success.
- `1`: a sync failed, or a `run-once` run did not end `ok`.
- `2`: a usage or config error.

## How it works

| Module | Role |
| --- | --- |
| `config` | Parses and validates `manager.json`. Unknown keys are refused, so typos fail loudly. |
| `devices` | Parses `adb devices -l` and runs `adb connect`. Root counts when `id -u` is 0 (adbd root), or the configured `su`, `su`, `/system/xbin/mu_bak`, `/system/xbin/su` or `/sbin/su` runs `id -u` as 0. It reads `versionCode` from `dumpsys package`. It also applies the gates: a `root: required` bot needs root, and the game's `versionCode` must be in `versionCodes` unless `allow_untested_version` is set, in which case the manager passes `--allow-untested-version`. |
| `release` | GitHub REST client: `/repos/{repo}/releases` and asset downloads. Redirects are followed by hand, so the token is sent only to the API host and never to the storage redirect. The channel comes from GitHub's `prerelease` flag, not from the version string: `stable` takes the newest non-draft non-pre-release, and `beta` the newest non-draft release. |
| `manifest` | Checks `bot.json`: schema and protocol 1, SemVer, `minManagerVersion` no newer than this manager, a `windows-adb` build, bare file names, lowercase SHA-256, positive sizes, and asset flags that do not collide with manager flags. |
| `store` | Downloads `bot.json`, the `windows-adb` executable and its assets into `staging/`. It checks every file's size and SHA-256, then renames the folder to `store/<bot>/versions/<version>/` and swaps `state.json` atomically (`.tmp`, sync, rename). Each channel keeps `current` and `previous`; other versions are garbage-collected. `rollback` re-verifies `previous` and then swaps the two. |
| `runner` | Starts the bot with the contract flags. It saves stdout to `events.jsonl` and parses it, and saves stderr to `stderr.log`. The watchdog has two limits: `max_run_secs` (wall clock) and `stall_timeout_secs` (no `started`, `level_done`, `ad_closed` or `unknown_recorded` event). On a limit it kills the whole process tree, and the outcome is `timeout`. Bots run in their own process group, so Ctrl-C reaches the manager, which then stops them. It also flags protocol violations: a missing `finished` event, a mismatched exit code, or non-JSON lines on stdout. |
| `scheduler` | `run-once` runs one pass, and `daemon` keeps polling and scheduling. Within one device, bots run one at a time; across devices, up to `max_parallel_devices` run in parallel. On Ctrl-C the daemon stops scheduling and cancels running bots, which are recorded as `cancelled`. |
| `collect` | Reads `report.json`. It copies `unknown/` and the `last_*.png` failure screens to `collected/unknowns/<bot>/<run_id>/`, along with an `index.json`, and appends a `RunRecord` to `collected/history.jsonl`. |

`needs_triage` (input for the Phase 3 fix loop) is true for any of these:
- outcome `error`, `bad_args`, `stuck`, `spawn_error` or `unsupported_game`;
- a stall timeout;
- a wall timeout before any level was completed;
- protocol violations;
- an unknown reason this bot has never reported before.

Triaged runs also get `report.json`, `events.jsonl` and `stderr.log` copied next to their evidence.

Data layout:

```text
<data_dir>/store/<bot>/state.json
<data_dir>/store/<bot>/versions/<version>/{bot.json, <exe>, <assets>}
<data_dir>/runs/<bot>/<device>/<run_id>/{events.jsonl, stderr.log, report.json, unknown/...}   (last 30 kept)
<data_dir>/persistent/<bot>/<device>/
<data_dir>/collected/history.jsonl, known_unknown_reasons.json, unknowns/<bot>/<run_id>/
```

## Security

- The token is read from the environment once and redacted from `Debug` output. It is never logged or written to disk, and it is sent only to the API host.
- A manifest whose file names contain `/`, `\`, `..` or a drive letter is rejected before anything is downloaded.
- Downloads are capped at the manifest size and hashed before they can run. A tampered or truncated file stops the sync, and the current version stays active.
