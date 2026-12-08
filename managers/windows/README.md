# Windows bot manager

`bot-manager` runs bots built on the framework against Android devices over adb (`windows-adb`) and stock iPhones over USB through WebDriverAgent (`windows-ios`, see the `ios` module below). It does six things:
- Installs bots from GitHub Releases. Files are verified before a version goes live, the switch is atomic, and rollback is supported.
- Finds adb and iOS devices, and detects root on each Android device.
- Runs bots under a watchdog, on several devices in parallel and on schedules, including a random daily level quota per Android phone.
- Collects reports and self-recorded unknowns.
- Feeds the fix loop: it uploads diagnostic bundles, opens `bot-failure` issues, and gates new versions with a health check that rolls back automatically.
- Serves a local web dashboard (`http://127.0.0.1:17823/`) while the daemon runs.

It follows `protocols/bot-contract.md` (manifest schema 1, run protocol 1) and `protocols/fix-loop.md`. Phases 2, 3 and 7 of `docs/manager-plan.md` built it. Fix-loop setup, the weekly review and promote routine, and how to onboard a new bot are in `docs/fix-loop-spec.md` ("User runbook").

Fix-loop delivery verified live on 2026-12-08:
- With `fix_loop` reporting through a separate `diagnostics_token_env`, the daemon's first release poll installed the new beta with no manual `sync`: `[sync] fillwords beta: installed 0.2.0-beta.12 (verified; previous 0.2.0-beta.11); health check pending`.
- After one clean run, it logged `[health] fillwords 0.2.0-beta.12 (beta): healthy`.
- Unlike Orbit's manual **Run**, `run-once` and the dashboard's **Run now** do not sync first. New releases arrive through `sync` or the daemon poll (`poll_interval_secs`, and once at daemon start).

## Build and test

```powershell
cd managers\windows
cargo build --release          # target\release\bot-manager.exe
cargo fmt --check; cargo clippy --all-targets -- -D warnings; cargo test
```

Dependencies are `ureq` with `native-tls` (Windows SChannel, so no OpenSSL and no C toolchain), `serde`, `serde_json`, `sha2`, `chrono` and `ctrlc`. The bundle `.zip` writer is built in, so it adds no dependency. Tests need Windows: the fake bots are `.cmd` scripts, and GitHub is played by an in-memory fake and a local HTTP stub.

## Configure

Copy `manager.example.json` to `manager.json` (gitignored) and edit it. Pass it with `--config <path>`, set `BOT_MANAGER_CONFIG`, or keep `manager.json` in the current folder.

| Key | Default | Meaning |
| --- | --- | --- |
| `adb_path` | `adb` | adb executable. Bots receive it as an absolute `--adb`. |
| `data_dir` | `<config dir>/data` | Store, runs, persistent data and collected evidence. A relative path is resolved against the config file's folder. |
| `github_token_env` | `BOT_MANAGER_GITHUB_TOKEN` | Name of the environment variable that holds the token. The token itself never goes in the file. |
| `poll_interval_secs` | `900` | How often the daemon checks for new releases (minimum 60). |
| `max_parallel_devices` | `4` | Devices running bots at the same time. |
| `bots[]` | | `name`, `repo` (`owner/repo`), `channel` (`stable` or `beta`), `enabled`, `extra_args`, `persistent_data_dir`, `max_levels`, `target_level` (in-game level to stop at; passed as `--target-level` when above 0), `input_mode`, `max_run_secs` (default 14400), `stall_timeout_secs` (default 600), `schedule` (`windows`, `every_minutes`, `daily`). |
| `devices[]` | empty | `serial`, `auto_connect` (runs `adb connect` for `host:port`), `su`, `channel_override`, `allow_untested_version` (default `false`), `enabled`, `bots` (a subset). |
| `fix_loop` | off | Reporting to the fix loop (all keys optional, below). |
| `health_check` | on | Post-update health gate with automatic rollback (all keys optional, below). |
| `dashboard` | on, port `17823` | Local web dashboard served by `daemon`: `enabled` (default `true`), `port` (default `17823`; 1024 or above, or `0` for any free port). |

`fix_loop` keys:

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `false` | Report triaged runs after `run-once`, during `daemon`, and through `report-triage`. |
| `diagnostics_repo` | bot repo | `owner/repo` whose draft release holds the bundles. Set it, so the token needs Contents: write only on this private repo and not on the bot repos. |
| `diagnostics_token_env` | unset (`null`) | Name of an environment variable (for example `BOT_MANAGER_DIAGNOSTICS_TOKEN`) holding a second token used **only** for the bundle calls on `diagnostics_repo`: draft-release lookup/create and asset upload/replace. Sync, discovery, labels and issues keep using `github_token_env`. Needed because a fine-grained PAT has one permission set for all its repos: give the main token the bot repos only (Contents: Read-only, Issues: Read and write) and this one the diagnostics repo only (Contents: Read and write). Unset: the main token does everything, as before. When set but the variable is empty or missing, the daemon logs it at start and a non-dry `report-triage` pass fails with an error naming the variable. Both tokens are scrubbed from bundles, issue text and logs. |
| `draft_release_tag` | `diagnostics` | Tag of that draft release. It is created on first use. |
| `issue_labels` | `["bot-failure"]` | Labels for new issues; missing ones are created. The first is the queue label used for dedup and by the fix-loop task. |
| `dedup_window_secs` | `86400` | Per fingerprint: no second issue, and at most one occurrence comment, within this window. |
| `max_bundle_bytes` | `10485760` | Bundle size cap (64 KiB to 1 GiB). |

`health_check` keys:

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Gate every newly installed version. |
| `min_success_runs` | `1` | Clean runs before the version counts as healthy. |
| `max_failures_before_rollback` | `2` | Failed runs in a row that roll back to `previous` and quarantine the version. |
| `rollback_on_outcomes` | `error`, `bad_args`, `stuck`, `timeout` | Outcomes that count as a failure. Protocol violations always count. `timeout` counts only for a stall, or for a wall timeout with no level done. Leave out `device` and `cancelled`, so an unplugged phone never rolls a version back. |

Notes:
- **Device list.** With no `devices`, every online device is used. Once any device is listed, only the listed, enabled devices are used, so an unlisted phone plugged in by accident is never driven.
- **`persistent_data_dir`.** This names a bot flag, for example `--level-pack-dir`. The manager passes `<data_dir>/persistent/<bot>/<device>/` through it, and that folder survives runs and version changes.
- **`extra_args`.** These cannot set flags the manager owns (`--device`, `--adb`, `--report`...).
- **`schedule.windows`.** Daily local-time windows written as `"HH:MM-HH:MM"`; a window can cross midnight. Runs start only inside a window.
- **`schedule.every_minutes`.** At most one start per interval, counted from the previous start.
- **Combinations.** Windows without an interval give one run per window. Neither key means continuous mode: the bot restarts 60 s after its last run ended.
- **`schedule.daily`.** Replaces the window/interval behavior with a daily level quota (next section).

### Daily level quota (`schedule.daily`)

Each day the manager picks a random level total and plays it in a few sessions at random times inside the bot's `windows`. It requires `windows` and cannot be combined with `every_minutes`. Ranges are a number (`5`) or an inclusive `[min, max]` (`[3, 5]`), rolled per day (rest days per ISO week).

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Daily switch, separate from the bot's `enabled`: off stops scheduled sessions only (manual runs still work). |
| `days` | all | Run days, `"mon"` ... `"sun"`, no duplicates. |
| `rest_days_per_week` | `0` | Random rest days per ISO week, picked from `days` (at most 7). |
| `levels` | required | Levels per day (at least 1). |
| `sessions` | required | Sessions per day (at least 1). |
| `min_gap_minutes` | `20` | Minimum time between session starts on one phone (1 to 1440). |
| `min_battery` | `30` | Battery percent below which a session waits unless charging (0 to 100). |
| `defer_if_in_use` | `true` | Defer a session while the screen is on with another app in front. |
| `skip_dates` | `[]` | One-off local dates (`YYYY-MM-DD`) with no scheduled sessions. |

- **Per-phone timeline.** Sessions of all daily bots on one phone are mixed into one timeline, spaced at least `min_gap_minutes` apart (the larger gap of the two neighbours); a phone still runs one bot at a time. Each session gets its share of the day's levels as `--max-levels`.
- **Quota.** Manual runs (`run-once`, dashboard **Run now**) count toward today's quota; once it is met, remaining sessions are dropped (`quota_met`). Levels a session did not play (missed, `in_use` drop, short run) carry over to the bot's later sessions the same day, never into the next day.
- **Plan file.** The plan is kept in `<data_dir>/daily_plan.json` (written atomically by the daemon) so a restart never re-rolls a day's targets, session times or the week's rest days. A window crossing midnight is cut at midnight; its tail belongs to the next date. Skip reasons (`rest_day`, `skipped_date`, `not_scheduled`, `no_time_left`, `quota_met`, `missed`, `low_battery`, `in_use`, `device_locked`, ...) are kept on the plan.
- **iOS.** Daily mode is Android only; iPhones keep the window/interval schedule.

### Phone power and PC awake (daily sessions)

- **Pre-checks.** `dumpsys battery`: below `min_battery` and not charging gives `low_battery`, retried after 5 minutes. With `defer_if_in_use`, the screen state and foreground app are checked; another app in front gives `in_use`, deferred 10–15 minutes, or dropped (levels carried) when the window closes first.
- **Wake.** The session wakes the phone with `KEYCODE_WAKEUP`, `wm dismiss-keyguard` and `svc power stayon usb`.
- **Secure lock screen.** If a PIN/pattern/password lock screen stays up, the session is skipped as `device_locked`: a neutral history record (no triage, no health-gate count). Set the phone's lock screen to **None** or **Swipe** for unattended runs.
- **Guaranteed restore.** On every exit path the phone gets back its previous stay-awake setting (`stay_on_while_plugged_in`; `svc power stayon false` when it was off), then `KEYCODE_SLEEP` if the screen was off before.
- **PC awake.** While a daily window is open (and not paused) or a daily session runs, the daemon holds `SetThreadExecutionState` so Windows does not idle-sleep. Waking a sleeping PC is out of scope; use a Windows Task Scheduler wake task if needed.

## Commands

```text
bot-manager [--config manager.json] devices        # adb and iOS devices, gates and signing state
bot-manager ios doctor [--device <udid>]           # check go-ios, usbmuxd, iOS version, DDI, tunnel, WDA, expiry
bot-manager sync [--bot fillwords]                 # install the newest release of each channel in use
bot-manager rollback fillwords [--channel beta]    # current <-> previous, after re-verifying previous
bot-manager run-once [--bot fillwords] [--device 127.0.0.1:16480]
bot-manager daemon                                 # poll releases + scheduled runs + dashboard; Ctrl-C stops cleanly
bot-manager status                                 # installed versions, health, quarantine, daily plans, recent runs
bot-manager schedule list                          # daily schedule settings and today's plan/progress
bot-manager schedule on|off fillwords              # switch schedule.daily.enabled in the config file
bot-manager report-triage [--dry-run]              # bundles + bot-failure issues for unreported triage runs
bot-manager unquarantine fillwords [1.1.0] [--channel beta]   # let sync install a rolled-back version again
```

The daemon re-reads its config file about every 30 s, and at once after a dashboard edit. A valid edit (bots, schedules, `daily` switches and `skip_dates`, devices, `poll_interval_secs`, `max_parallel_devices`) applies without a restart; an invalid one is logged and the last valid config keeps running. `adb_path`, `data_dir`, `github_token_env`, `api_base`, `fix_loop`, `health_check`, `ios` and `dashboard` still need a restart (the daemon logs when they change). `schedule on|off` validates the edited file before writing it atomically; it rewrites the JSON with keys in sorted order. `status` and `schedule list` never write `daily_plan.json` (the daemon owns it); a phone without a saved plan for today shows an unsaved preview.

`report-triage --dry-run` sends and writes nothing and needs no token. It lists each pending run with its fingerprint and what would happen, including the bundle size and any truncated or omitted files. Without `--dry-run` it needs `fix_loop.enabled`.

## Dashboard

With `dashboard.enabled` (default), `daemon` serves a page at `http://127.0.0.1:17823/` (or the configured `port`). Open exactly that address: `localhost` is rejected on purpose, because the server checks the `Host` header to block DNS rebinding.

- **Pause all**: no scheduled run starts while set; running ones finish and plans are kept. It lives in memory only and resets when the daemon restarts.
- **Run now**: starts a bot on a chosen phone (or the first free Android phone that runs it), even while paused. It counts toward today's quota.
- **Skip today** / **Skip date**: adds (or removes) a `skip_dates` entry.
- **Per-bot settings**: the daily switch, `windows` and every `schedule.daily` key. Edits are validated and written atomically to the config file (keys in sorted order), then reloaded at once.
- **Per-phone timeline**: today's sessions per phone with progress and skip reasons.

Security: the server binds to `127.0.0.1` only and requires `Host: 127.0.0.1:<port>`; an `Origin` header, when present, must be `http://127.0.0.1:<port>`. Every write (`POST`) needs the per-launch `X-Dashboard-Token` (random, embedded in the page) and is refused for a cross-site `Sec-Fetch-Site`. No CORS header is ever sent, so other sites can neither read the page nor write. If the port is busy, the daemon logs a warning and runs without the dashboard.

Exit codes:
- `0`: success.
- `1`: a sync failed, a `run-once` run did not end `ok`, or a `report-triage` report failed (it is retried later).
- `2`: a usage or config error.

## How it works

| Module | Role |
| --- | --- |
| `config` | Parses and validates `manager.json`. Unknown keys are refused, so typos fail loudly. |
| `devices` | Parses `adb devices -l` and runs `adb connect`. Root counts when `id -u` is 0 (adbd root), or the configured `su`, `su`, `/system/xbin/mu_bak`, `/system/xbin/su` or `/sbin/su` runs `id -u` as 0. It reads `versionCode` from `dumpsys package`. It also applies the gates: a `root: required` bot needs root, and the game's `versionCode` must be in `versionCodes` unless `allow_untested_version` is set, in which case the manager passes `--allow-untested-version`. |
| `release` | GitHub REST client: `/repos/{repo}/releases` and asset downloads. Redirects are followed by hand, so the token is sent only to the API host and never to the storage redirect. The channel comes from GitHub's `prerelease` flag, not from the version string: `stable` takes the newest non-draft non-pre-release, and `beta` the newest non-draft release. |
| `manifest` | Checks `bot.json`: schema and protocol 1, SemVer, `minManagerVersion` no newer than this manager, a `windows-adb` or `windows-ios` build, bare file names, lowercase SHA-256, positive sizes, and asset flags that do not collide with manager flags. |
| `store` | Downloads `bot.json`, the `windows-adb` and/or `windows-ios` executable and the assets that list those platforms (an asset shared by both is downloaded once) into `staging/`. It checks every file's size and SHA-256, then renames the folder to `store/<bot>/versions/<version>/` and swaps `state.json` atomically (`.tmp`, sync, rename). Each channel keeps `current` and `previous`; other versions are garbage-collected. `rollback` re-verifies `previous` and then swaps the two. |
| `runner` | Starts the bot with the contract flags. It saves stdout to `events.jsonl` and parses it, and saves stderr to `stderr.log`. The watchdog has two limits: `max_run_secs` (wall clock) and `stall_timeout_secs` (no `started`, `level_done`, `ad_closed` or `unknown_recorded` event). On a limit it kills the whole process tree, and the outcome is `timeout`. Bots run in their own process group, so Ctrl-C reaches the manager, which then stops them. It also flags protocol violations: a missing `finished` event, a mismatched exit code, or non-JSON lines on stdout. |
| `scheduler` | `run-once` runs one pass, and `daemon` keeps polling and scheduling. Within one device, bots run one at a time; across devices, up to `max_parallel_devices` run in parallel. On Ctrl-C the daemon stops scheduling and cancels running bots, which are recorded as `cancelled`. On Android phones, bots with `schedule.daily` run only the sessions of the daily plan (`data/daily_plan.json`), each with that session's `--max-levels`; a session is marked started (and the plan saved) before its run begins, and a gated session stays pending and is retried after 5 minutes until its window closes. iPhones keep the window/interval schedule. |
| `daily` | Plans the daily quota per phone: day target, rest days, session times and level shares on an injected clock, time zone and seeded PRNG (DST-safe), carry-over and quota from run history, and the atomic `daily_plan.json`. |
| `power` | Daily sessions on Android: `dumpsys battery` (below `min_battery` and not charging: `low_battery`, retried after 5 minutes), then with `defer_if_in_use` the screen state and foreground app (another app in front: `in_use`, deferred 10–15 minutes, or dropped when the window closes first). The session wakes the phone (`KEYCODE_WAKEUP`, `wm dismiss-keyguard`, `svc power stayon usb`); a secure lock screen gives a neutral `device_locked` history record (no triage, no health-gate count). The phone is restored on every exit path: the previous stay-awake setting (`svc power stayon false`), then `KEYCODE_SLEEP` if the screen was off. While a daily window is open the daemon holds `SetThreadExecutionState` so the PC does not idle-sleep. Skip reasons are kept on the session in `daily_plan.json` (`note`). |
| `dashboard` (+ `dashboard.html`) | The local web dashboard on `std::net` (no extra crate): state snapshot from the daemon, Pause all, Run now, and validated config edits. See the Dashboard section. |
| `collect` | Reads `report.json`. It copies `unknown/` and the `last_*.png` failure screens to `collected/unknowns/<bot>/<run_id>/`, along with an `index.json`, and appends a `RunRecord` to `collected/history.jsonl`. |
| `store` (health) | After a sync installs a new version, the channel's `health` is `pending`. Each finished run of that version counts as clean, failed or neutral. The gate promotes the version to `healthy`, or after repeated failures rolls back to `previous` and adds the failed version to the channel's `quarantined` list, which `sync` skips. Both live in `state.json`, and Phase 2 state files still load. |
| `bundle` | Builds a deterministic, stored `.zip` of one collected run with `record.json` and a `bundle.json` index. Files go in priority order under `max_bundle_bytes`: logs keep their tail, screens that do not fit are left out. The GitHub token, and anything shaped like a GitHub token in text, is scrubbed first. |
| `triage` | Reports each unreported `needs_triage` run. It checks dedup by fingerprint (local `collected/reported.json` first, then open issues with the queue label). For a new failure it ensures the labels, uploads the bundle to the draft release and opens the issue with a metadata JSON block. A known one gets at most one occurrence comment per window, and an auto-rollback always gets one. Failed reports are retried. For expired iOS WDA signing, opens a deduplicated `needs-human` issue (never `bot-failure`). |
| `ios` | Drives stock iPhones over USB via pinned `go-ios v1.3.2` (userspace tunnel, DDI mount, `ios ui run wda`, app/version query) and optional `pymobiledevice3 11.70.0` (`provision list` only). Implements `ios doctor` (with the verified iOS `27.0.x` ceiling warning), single WDA runner relaunch on `/status` failure (SideStore refresh recovery), 24 h signing-expiry warning, and expiry pause with neutral health-gate handling. See `docs/ios-setup.md` and `protocols/ios-host.md`. |

`needs_triage` (input for the fix loop) is true for any of these:
- outcome `error`, `bad_args`, `stuck`, `spawn_error` or `unsupported_game`;
- a stall timeout;
- a wall timeout before any level was completed;
- protocol violations;
- an unknown reason this bot has never reported before;
- an automatic rollback by the health gate (`auto_rolled_back`, `rolled_back_from`, `rolled_back_to` on the record).

Triaged runs also get `report.json`, `events.jsonl` and `stderr.log` copied next to their evidence.

Data layout:

```text
<data_dir>/store/<bot>/state.json
<data_dir>/store/<bot>/versions/<version>/{bot.json, <exe>, <assets>}
<data_dir>/runs/<bot>/<device>/<run_id>/{events.jsonl, stderr.log, report.json, unknown/...}   (last 30 kept)
<data_dir>/persistent/<bot>/<device>/
<data_dir>/collected/history.jsonl, known_unknown_reasons.json, reported.json, unknowns/<bot>/<run_id>/
<data_dir>/daily_plan.json                         (daily plans per phone; written only by the daemon)
```

## Security

- The token is read from the environment once and redacted from `Debug` output. It is never logged or written to disk, and it is sent only to the GitHub API host and its upload host (`uploads.github.com`). The redirect to release storage gets no token.
- Token scopes are in `protocols/fix-loop.md`. Bot repos need Contents: read and Issues: write. Only the diagnostics repo needs Contents: write; with `fix_loop.diagnostics_token_env` that write access lives in a separate token that never touches the bot repos.
- Bundles and issue text are scrubbed of every configured token (main and diagnostics). Bot-provided text in issues is sanitized: no mentions, HTML or code-fence breaks.
- A manifest whose file names contain `/`, `\`, `..` or a drive letter is rejected before anything is downloaded.
- Downloads are capped at the manifest size and hashed before they can run. A tampered or truncated file stops the sync, and the current version stays active.
