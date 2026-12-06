# Rust Android Driver Starter (Opt-In)

Zero-dependency, game-agnostic Rust modules for Android bots, extracted from a production bot (unattended runs with AppLovin, AdMob and Unity ads). Copy the modules you need into the bot's crates. Add game-specific vision, solver and runner code around them.

| Module | What it gives you |
| --- | --- |
| `adb` | Four input modes: `auto` (default) tries `inject`, then `root-evdev`, then `adb`. Also `detect_root` (shell uid 0, `mu_bak`, Magisk/KernelSU su), `root_shell` with safe quoting, `focus()`/`parse_focus` returning Game / GameAd / External / Unknown, `launch`, `pidof`, `version_code`, PNG screencap with reconnect, and `getevent`/`wm size` parsers. |
| `inject` | A persistent `app_process` injector session. No root needed and timing is exact. Gestures use the `G t:x:y ...` protocol. `GestureReport` gives planned, device and wall ms, plus `too_slow(1.5)`. `decimate` thins gestures for slow transports. |
| `humanizer` | Seeded RNG, jitter, Bezier paths, and `build_swipe_gesture`, which produces `TimedPoint`s with press/hop/release timing. |
| `vision` | Ad-control detectors on a plain RGB frame: `find_close_x`, `find_skip_glyph` (▶|, shape-only ZNCC) and `find_corner_disc_button`. |
| `ad` | `handle_ad_focus` over an `AdDevice` trait. It taps X, then skip, then a disc; does a reveal tap every 6 s; on a store redirect it switches back and blacklists the spot; a bounded Back; and on timeout it records evidence and presses Back. Host-tested with a mock and a virtual clock. |
| `watch` | `UnknownRecorder` writes throttled `artifacts/unknown/<ts>_<reason>.png` files plus `index.log`. `config_changes` diffs config snapshots. |
| `oracle` | Root, read-only heap scan for decrypted JSON (`scan_heap_json`), with an `OracleCache` per package and versionCode that merges and never shrinks. |

## On-device helper (`injector/`)

`bot.inject.Main` is the touch injector and runs as the shell user. `bot.inject.MemScan` is the heap scanner and runs as root. Build them into `injector/build/bot-inject.jar`. You need JDK 17+ and Android SDK `platforms/android-35` + `build-tools/35.0.0`:

```sh
pwsh injector/build.ps1      # Windows (or powershell -File injector/build.ps1)
sh injector/build.sh         # Linux/macOS
```

Pass the jar with `AdbClient::new(adb, target).with_injector_jar(path)`. To ship one binary, `include_bytes!` the jar and write it to a temp file before starting. `MemScan` takes its arguments as hex so that adb, su and PowerShell quoting cannot corrupt them.

## Validate standalone

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

Detector thresholds come from real ad frames. The synthetic tests here only pin down basic behaviour, so add every frame your bot captures (positives and negatives) as fixtures in the bot itself.
