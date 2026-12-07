# Bot contract: `bot.json` and the run protocol (v1)

Load when you build, release or run a bot under a bot manager. Every bot ships the same manifest and speaks the same run protocol, so one Windows manager and one Android manager can run them all. Rust helpers live in `templates/rust-android-driver` (`contract`, `transport`, `adb` modules).

## Platforms

| Id | Bot runs on | Reaches the game through |
| --- | --- | --- |
| `windows-adb` | Windows PC | `adb -s <serial>` (USB phone, TCP device or emulator) |
| `android-local` | The phone itself | A local shell: plain `sh`, root `su`, or Shizuku `rish` |

**iOS is unsupported.** Managers reject any other platform id.

## `bot.json` manifest

One manifest per release, published next to the release files. Keys are camelCase. Managers ignore unknown keys, so new optional keys do not change `schema`.

| Key | Type | Rule |
| --- | --- | --- |
| `schema` | int | Manifest format version. Currently `1`. |
| `name` | string | Bot id, `[a-z0-9-]+`, the same as the repo and release name. |
| `version` | string | SemVer `MAJOR.MINOR.PATCH`. Beta builds add a pre-release tag (`1.4.1-beta.2`). The beta or stable channel is a property of the GitHub Release, not of the manifest. |
| `protocol` | int | Run protocol version this bot speaks. Currently `1`. |
| `minManagerVersion` | string | Oldest manager version (SemVer) that may run this bot. |
| `package` | string | Android package of the game. |
| `versionCodes` | int[] | Game `versionCode`s this bot version was validated on. Not empty, ascending. |
| `root` | string | `optional`: uses root features when present and works without them. `required`: cannot run without root. `unused`: never uses root. |
| `platforms` | object | At least one key from the platform table above. Each value describes one executable (below). |
| `assets` | object[] | Optional companion files such as the injector jar (below). |

Each `platforms.<id>` entry:

| Key | Type | Rule |
| --- | --- | --- |
| `file` | string | Release asset name. A bare file name with no `/`, `\` or `..`. |
| `sha256` | string | 64 lowercase hex characters of the file's SHA-256. |
| `size` | int | File size in bytes. |
| `arch` | string | `x86_64` or `aarch64`. |
| `shells` | string[] | `android-local` only: the `--shell` values this build supports (`su`, `shizuku`, `direct`). |

Each `assets[]` entry:

| Key | Type | Rule |
| --- | --- | --- |
| `name` | string | Asset id, e.g. `injector`. |
| `file`, `sha256`, `size` | | Same rules as a platform file. |
| `platforms` | string[] | Platforms that need this asset. |
| `arg` | string | Standard flag through which the manager passes the asset's local absolute path, e.g. `--injector-jar`. |

Example (the checksums are placeholders; release CI computes the real ones):

```json
{
  "schema": 1,
  "name": "fillwords",
  "version": "1.4.0",
  "protocol": 1,
  "minManagerVersion": "0.1.0",
  "package": "com.example.fillwords",
  "versionCodes": [300871, 300872],
  "root": "optional",
  "platforms": {
    "windows-adb": {
      "file": "fillwords-1.4.0-windows-x86_64.exe",
      "sha256": "9f2c4e1b7a0d3c5e8f6a1b2c3d4e5f60718293a4b5c6d7e8f9012a3b4c5d6e7f",
      "size": 2183168,
      "arch": "x86_64"
    },
    "android-local": {
      "file": "fillwords-1.4.0-android-aarch64",
      "sha256": "0a1b2c3d4e5f60718293a4b5c6d7e8f9012a3b4c5d6e7f8091a2b3c4d5e6f708",
      "size": 1835008,
      "arch": "aarch64",
      "shells": ["su", "shizuku"]
    }
  },
  "assets": [
    {
      "name": "injector",
      "file": "bot-inject-1.4.0.jar",
      "sha256": "5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d",
      "size": 9216,
      "platforms": ["windows-adb", "android-local"],
      "arg": "--injector-jar"
    }
  ]
}
```

Manager rules:
- Refuse a manifest whose `schema` or `protocol` is newer than the manager supports, or whose `minManagerVersion` is newer than the manager itself.
- Download only the files for its own platform and the assets that list it. Before switching to a version, check every file's `size` and `sha256`.
- Do not start a bot when the installed game's `versionCode` is not in `versionCodes`, unless the device opted in to untested versions. In that case the manager passes `--allow-untested-version`.
- On a `root: required` bot, skip devices without root.

Release tooling: keep a template `bot.json` in the bot repo, using the source version in file names and zero `sha256`/`size`. Check it with `python tools/bot-kit/release_manifest.py validate --template bot.json`. Release CI copies the built files into `dist/` and runs `release_manifest.py build --manifest bot.json --version <tag version> --dist dist`. That sets `version` and versions the file names, fills in the real `sha256` and `size`, and writes `dist/bot.json` plus `dist/SHA256SUMS.txt` in `sha256sum` format. CI then runs `release_manifest.py validate dist/bot.json --dist dist` before publishing. A SemVer pre-release version (`-beta.N`) is published as a GitHub pre-release, which is the beta channel. A plain `X.Y.Z` is stable, and only the user promotes to stable.

## Run protocol

### Invocation

The manager runs `<platform file> [standard args] [asset args]`. Paths are absolute, and the bot must not depend on its working directory. Values can be given as `--flag value` or `--flag=value`.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--platform windows-adb\|android-local` | From the build target | Which transport to use. |
| `--device <serial>` | Required on `windows-adb`; `local` on `android-local` | adb serial: `host:port` for emulators and TCP devices, or the USB serial. |
| `--adb <path>` | `adb` | adb executable (`windows-adb`). |
| `--shell direct\|su\|shizuku` | `direct` | How `android-local` reaches a shell. |
| `--su <path>` | Auto | su binary to try first: `su`, `/system/xbin/mu_bak`... With `--shell su` and no `--su`, the first su candidate that exists on the device is used. |
| `--rish <path>` | `rish` | Shizuku wrapper for `--shell shizuku`. |
| `--input-mode auto\|inject\|root-evdev\|adb` | `auto` | `auto` tries the injector, then root evdev, then shell `input`. `adb` means shell `input` on either platform. |
| `--injector-jar <path>` | None | Local `bot-inject.jar` (the manifest asset `injector`). |
| `--artifacts <dir>` | `artifacts` | Evidence directory (see Artifacts). |
| `--max-levels <n>` | No limit | Stop after `n` levels. `0` also means no limit. |
| `--target-level <n>` | No target | Stop once the game's in-game level reaches `n` (see below). `0` also means no target. |
| `--report <path>` | `<artifacts>/report.json` | Where to write the report. |
| `--allow-untested-version` | Off | Run on a `versionCode` that is not in the manifest. |
| `--help`, `--version` | | Print to stderr and exit 0. |

Bots may accept extra flags of their own. Managers only pass the flags above.

`--target-level <n>` (template: `RunArgs::target_level`, `RunArgs::target_reached`):
- **Meaning.** The "current level" is the level number the game shows for the level it would play next. The target is reached when the current level is `>= n`. So `--target-level 331` plays up to and including level 330 and stops with level 331 on screen, unplayed.
- **When to check.** Once before playing the first level, and again after every completed level. If the game is already at or past `n`, the bot plays nothing and exits right away.
- **How to stop.** Log the reason on stderr, write the report and exit `0` (`ok`). It is a normal completion, like `--max-levels`. If both flags are given, whichever is reached first stops the run.
- **`level_done.label`.** A bot that supports the flag puts the in-game number of the level it just completed in `label` (for example `"330"`).
- **No level number.** A bot that cannot read the in-game level must not play blind. Before playing, it emits an `error` event with code `target_level_unavailable`. It then exits `6` (`root_required`) if reading the level needs root that is missing, and `2` (`bad_args`) otherwise.
- **Older bots.** Bots built before this flag existed treat it as an unknown option. Managers pass it only when it is set (`> 0`).

### stdout: JSON-line events

stdout carries only events: one compact JSON object per line, UTF-8, flushed after each line. Strings are escaped, including control characters and U+2028/U+2029, so an event never spans two lines. Every event has these fields:

| Field | Type | Meaning |
| --- | --- | --- |
| `event` | string | Event name (table below). |
| `ts` | int | Unix epoch milliseconds, UTC. |
| `seq` | int | Counter that starts at 0 and goes up by 1 for each event in the run. |

| Event | Extra fields | When |
| --- | --- | --- |
| `started` | `protocol`, `bot`, `version`, `platform`, `device`, `transport` (`adb:<serial>`, `local:su`...), `package`, `version_code` (int or null), `input_mode` (the mode actually in use, never `auto`), `root` (bool), `max_levels` (int or null), `pid` | Once, after the device is reachable and the input mode is chosen. |
| `level_done` | `level` (count of levels done in this run, starting at 1), `label` (in-game number of the level just completed, as a string, or null if unknown), `duration_ms` | After each completed level or round. |
| `ad_closed` | `activity`, `elapsed_ms` | An ad or store redirect was handled and the game has focus again. |
| `unknown_recorded` | `reason`, `path`, `detail` | The bot saved evidence of something it did not understand. |
| `stuck` | `stage`, `reason`, `elapsed_ms`, `attempts` | No progress was detected. The run may still recover. |
| `error` | `code`, `message`, `fatal` (bool) | A failure. `fatal: true` comes right before a non-zero exit. |
| `finished` | `exit_code`, `outcome` (exit name), `levels`, `duration_ms`, `report` (path, or null if writing failed) | Last line, exactly once, after `report.json` is written. |

Ordering:
- `started` is the first event.
- If a run fails before the device is reachable, the stream holds only `error` and `finished`.
- `finished.exit_code` equals the process exit code.
- Managers ignore unknown events and unknown fields. Adding events or fields does not change `protocol`. Removing or redefining them does.

Example stream:

```json
{"event":"started","ts":1765000000000,"seq":0,"protocol":1,"bot":"fillwords","version":"1.4.0","platform":"windows-adb","device":"R58M12ABCDE","transport":"adb:R58M12ABCDE","package":"com.example.fillwords","version_code":300871,"input_mode":"inject","root":true,"max_levels":25,"pid":4120}
{"event":"level_done","ts":1765000041000,"seq":1,"level":1,"label":"412","duration_ms":41000}
{"event":"ad_closed","ts":1765000075500,"seq":2,"activity":"com.applovin.adview.AppLovinFullscreenActivity","elapsed_ms":31500}
{"event":"unknown_recorded","ts":1765000090000,"seq":3,"reason":"unknown_screen","path":"C:\\bots\\runs\\r1\\unknown\\1765000090000_unknown_screen.png","detail":"state=Other focus=Game"}
{"event":"finished","ts":1765003600000,"seq":4,"exit_code":0,"outcome":"ok","levels":25,"duration_ms":3600000,"report":"C:\\bots\\runs\\r1\\report.json"}
```

### stderr: human logs

All human-readable logging goes to stderr, unbuffered or flushed (`eprintln!`), in `[tag] message` style. The manager saves stderr to a log file and never parses it. Nothing else may write to stdout.

### Exit codes

| Code | Name | Meaning |
| --- | --- | --- |
| 0 | `ok` | Run completed: `--max-levels` or `--target-level` reached, or the game has no more levels. |
| 1 | `error` | Unexpected runtime failure: a bug, an I/O error, the report could not be written. |
| 2 | `bad_args` | Bad CLI arguments or bot configuration. |
| 3 | `device` | Device or transport unusable: adb missing, device offline, screencap still failing after the reconnect retry, su or rish cannot start. |
| 4 | `stuck` | No progress: a watchdog or a stuck or failure streak limit stopped the run. |
| 5 | `unsupported_game` | The game is not installed, or its `versionCode` is not supported and `--allow-untested-version` was not given. |
| 6 | `root_required` | The bot needs root and none was found. |

Codes 7–63 are reserved for later protocol versions. Managers treat any other non-zero code, including Rust's panic code 101, as `error`. When the manager's own watchdog kills a bot, the manager records the timeout itself.

### `report.json`

Written to `--report` before `finished`, also on failure exits whenever the arguments were parsed. It is written to `<path>.tmp` first and then renamed, so readers never see a partial file. Keys are snake_case, like event fields.

```json
{
  "protocol": 1,
  "bot": "fillwords",
  "version": "1.4.0",
  "platform": "windows-adb",
  "device": "R58M12ABCDE",
  "transport": "adb:R58M12ABCDE",
  "package": "com.example.fillwords",
  "version_code": 300871,
  "input_mode": "inject",
  "root": true,
  "started_ts": 1765000000000,
  "finished_ts": 1765003600000,
  "duration_ms": 3600000,
  "exit_code": 0,
  "outcome": "ok",
  "levels_done": 25,
  "max_levels": 25,
  "ads_closed": 6,
  "stuck_events": 0,
  "unknowns": { "unknown_screen": 1 },
  "errors": [],
  "errors_total": 0,
  "metrics": { "gesture_median_wall_ms": 484, "gesture_worst_ratio": 1.12, "levels_per_hour": 25 },
  "artifacts": "C:\\bots\\runs\\r1"
}
```

`transport`, `package`, `version_code` and `input_mode` are `null` when the run failed before `started`. `errors` keeps the first 50 entries (`code`, `message`, `fatal`), and `errors_total` counts all of them. `metrics` holds free-form numbers. The validation numbers (gesture timing, miss rate, throughput) belong there.

### Artifacts

The `--artifacts` directory belongs to the run, and the manager collects it whole for diagnostic bundles:
- `unknown/<ts>_<reason>.png` and `unknown/index.log`: self-recorded unknowns (`watch::UnknownRecorder`).
- `last_stuck.png`, `last_unsolvable.png`, `last_error.png`: the screen at a terminal failure.
- `report.json` (default location).

## Transports

The same bot code runs on both platforms through `DeviceTransport`.

| Transport | Screencap | Shell `input` | Injector (`app_process`) | Root evdev / heap oracle / private config |
| --- | --- | --- | --- | --- |
| `windows-adb` (`AdbTransport`) | yes | yes | yes (shell uid) | when adb shell is root or su works |
| `android-local --shell su` | yes | yes | yes | yes (every command runs as root) |
| `android-local --shell shizuku` | yes | yes | yes (shell uid) | only if a su binary also works |
| `android-local --shell direct` | only if the bot already runs as shell or root | as left | as left | as left |

Root is first-class on rooted phones (and on MuMu through `/system/xbin/mu_bak`). Shizuku is the non-root path. A bot started directly as a normal app uid cannot capture the screen or inject input, so the Android manager starts bots through `su` or `rish`.

## Rust helpers (`templates/rust-android-driver`)

| Need | API |
| --- | --- |
| Standard CLI | `contract::RunArgs::from_env()` → `Invocation::{Run, Help, Version}`; `args.open_device()` → `DynDevice` on the selected transport |
| Events | `contract::EventSink::stdout()`, `contract::Event::*`, `sink.emit(&event)` |
| Exit codes | `contract::RunExit` (`code()`, `name()`, `for_transport_error`, `From<RunExit> for std::process::ExitCode`) |
| Report | `contract::RunReport::new`, `observe(&event)`, `set_metric`, `finish`, `write_atomic`, `finished_event` |
| Transports | `transport::DeviceTransport`, `adb::AdbTransport`, `transport::LocalShellTransport` (`direct`, `su`, `shizuku`, `Custom`) |
| Input on any transport | `adb::Device<T>` (`AdbClient`, `LocalDevice`, `DynDevice`) |
