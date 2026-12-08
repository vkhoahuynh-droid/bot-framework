# Rust Android Driver Starter (Opt-In)

Game-agnostic (only dependency: the in-repo `modules/bot-ad-closer` crate, which `install_kit.py --with-rust-android-template` pins to a git tag in the target repo) Rust modules for Android bots, extracted from a production bot (unattended runs with AppLovin, AdMob and Unity ads). Copy the modules you need into the bot's crates. Add game-specific vision, solver and runner code around them.

| Module | What it gives you |
| --- | --- |
| `contract` | The bot run protocol from `protocols/bot-contract.md`. `RunArgs` parses the standard CLI (`--platform`, `--device`, `--shell`/`--su`/`--rish`, `--input-mode`, `--injector-jar`, `--artifacts`, `--max-levels`, `--target-level`, `--report`...). `Event` and `EventSink` write JSON-line events (`started`, `level_done`, `ad_closed`, `unknown_recorded`, `stuck`, `error`, `finished`) to stdout. `RunExit` holds the fixed exit codes. `RunReport` writes `report.json` atomically. |
| `transport` | The `DeviceTransport` trait: `shell`, `exec_out`, `spawn_shell` and `push` as primitives, plus provided `screencap_png` (with reconnect), `detect_root`/`root_shell`/`root_read_file`, `read_file`/`pull`, `focus`, `launch`, `pidof`, `version_code` and `keyevent_back`. `LocalShellTransport` is the `android-local` implementation: `direct()` for `sh`, `su(path)` for root, `shizuku(rish)`, or `Custom`. Also `RootShell`, `shell_quote` and `SU_CANDIDATES`. |
| `adb` | `AdbTransport` is the `windows-adb` implementation (`adb -s <serial>`; it reconnects `host:port` targets only). `Device<T>` is the input driver on any transport: `AdbClient = Device<AdbTransport>`, `LocalDevice = Device<LocalShellTransport>`, `DynDevice = Device<Box<dyn DeviceTransport>>`. It has four input modes: `auto` (default) tries `inject`, then `root-evdev`, then `adb` (shell `input`). Also `parse_focus` returning Game / GameAd / External / Unknown, and the `getevent`/`wm size` parsers. |
| `inject` | A persistent `app_process` injector session started through any transport. No root is needed (shell uid), and timing is exact. Gestures use the `G t:x:y ...` protocol. `GestureReport` gives planned, device and wall ms, plus `too_slow(1.5)`. `decimate` thins gestures for slow transports. |
| `humanizer` | Seeded RNG, jitter, Bezier paths, and `build_swipe_gesture`, which produces `TimedPoint`s with press/hop/release timing. |
| `vision` | `measure_grid` (theme-agnostic square-tile board measurement). Re-exports `RgbImage`, the ad-control detectors (`find_close_x`, `find_skip_glyph`, `find_corner_disc_button`, `DetectorPipeline`, `ExclusionZone`) and test `fixtures` from `bot-ad-closer`. |
| `ad` | Thin adapters over the `bot-ad-closer` crate, which owns the detectors and the `handle_ad_focus` state machine (X, then skip, then disc; reveal taps; store-redirect blacklisting; bounded Back; evidence on give-up). Re-exports its API, with `AdDevice` kept as an alias of `AdHost`. `DeviceAd` adapts any Android `Device<T>` (`Focus` maps 1-to-1 to `AdFocus`). `GameDeviceAd` adapts any `GameDevice`, including `IosWdaDevice`: no Back (`return_to_game` relaunches the app), another foreground bundle id means a store redirect, and `with_game_check(|frame| ...)` tells the game screen from an in-app ad (without it, only redirects are handled). You pass the PNG decoder. |
| `watch` | `UnknownRecorder` writes throttled `artifacts/unknown/<ts>_<reason>.png` files plus `index.log`. `record_screen` captures through a transport. `take_recorded` feeds `unknown_recorded` events. `read_device_text` reads config snapshots (as root if needed). `config_changes` diffs config snapshots. |
| `oracle` | Root, read-only heap scan for decrypted JSON (`scan_heap_json`, on any transport), with an `OracleCache` per package and versionCode that merges and never shrinks. |
| `game_device` | `GameDevice`, the narrow platform-neutral trait for vision bots: `screenshot_png`, `tap`, `drag` (held, timed), `foreground_app`, `launch_app` and `installed_version`. Coordinates are screenshot pixels. It is implemented for every Android `Device<T>`, which delegates to the existing methods, and for `IosWdaDevice`. |
| `ios` | `IosWdaDevice` is the `windows-ios` client for a preinstalled WebDriverAgent. It uses zero-dependency blocking HTTP/1.1 (10 s connect and 30 s I/O timeouts; Content-Length, chunked and close-delimited bodies), plus `base64_decode` and `png_dimensions`. It opens one lazy WDA session and deletes it on `close`/drop, reopening once if WDA forgot it. The pixel-to-point `Scale` is measured from the PNG IHDR and `/window/size`, never assumed, and is re-measured when the screenshot size changes. Input is sent as W3C touch actions. `installed_version` runs `<ios-tool> apps --udid=<udid>` (go-ios). |

## One bot, three platforms

Write the bot against `Device<T>` / `DeviceTransport` and let the CLI choose the transport. `examples/contract_bot.rs` is a compiled skeleton of the whole flow: parse `RunArgs`, `open_device()`, check reachability, root and `versionCode`, choose the input mode, emit `started`/`level_done`, write `report.json`, emit `finished`, and exit with the matching `RunExit`. Every failure path goes through `error` → report → `finished`.

```sh
cargo run --example contract_bot -- --device 127.0.0.1:16384 --max-levels 1
```

| Platform | How the manager starts it | Rights |
| --- | --- | --- |
| `windows-adb` | `bot.exe --device R58M12ABCDE --injector-jar C:\...\bot-inject.jar ...` | adb shell (uid 2000), and root through `su`/`mu_bak` when available |
| `android-local` | `bot --platform android-local --shell su` (rooted phone) or `--shell shizuku --rish /data/local/tmp/rish` | Root, or the Shizuku shell uid |
| `windows-ios` | `bot.exe --platform windows-ios --device <udid> --wda-url http://127.0.0.1:8100 [--ios-tool C:\...\ios.exe]` | No shell and no root: vision plus WDA input only (`--input-mode auto` resolves to `wda`) |

With `--shell su`, every command goes through a fresh `su -c` call. Turn off Magisk's per-request toast/log for the bot's uid, or expect one per command.

On `windows-ios`, iOS is not forced into the shell-based `DeviceTransport`: call `args.open_ios_device()`, then `status()`, and drive the phone through `GameDevice`. `RunArgs::transport()` is Android-only; on iOS every command of the transport it returns fails with `TransportError::Unsupported`. `started.version_code` is the `CFBundleVersion` string (`VersionCode::Str`) when `--ios-tool` is given, and `null` otherwise. The example's iOS branch shows the whole flow, including exit 3 when WDA is unreachable. Host setup (tunnel, WDA, port forward) is in `protocols/ios-host.md`.

## On-device helper (`injector/`)

`bot.inject.Main` is the touch injector and runs as the shell user. `bot.inject.MemScan` is the heap scanner and runs as root. Build them into `injector/build/bot-inject.jar`. You need JDK 17+ and Android SDK `platforms/android-35` + `build-tools/35.0.0`:

```sh
pwsh injector/build.ps1      # Windows (or powershell -File injector/build.ps1)
sh injector/build.sh         # Linux/macOS
```

Pass the jar with `--injector-jar` (`RunArgs::open_device` applies it) or `Device::with_injector_jar(path)`. The jar is pushed to `/data/local/tmp/bot-inject.jar` through the transport: `adb push` on `windows-adb`, a `cat >` over the local shell on `android-local`. To ship one binary, `include_bytes!` the jar and write it to a temp file before starting. `MemScan` takes its arguments as hex so that adb, su and PowerShell quoting cannot corrupt them.

## Migrating from the pre-transport API

- `AdbClient::new(adb, serial)`, `with_injector_jar`, `configure_input_mode`, `tap`, `swipe_points` and `swipe_gesture` are unchanged.
- `shell`, `screencap_png`, `screencap_png_with_reconnect`, `detect_root`, `root_shell`, `focus`, `launch`, `pidof`, `version_code` and `keyevent_back` are now `DeviceTransport` methods. Add `use android_driver_starter::adb::DeviceTransport;`.
- The fields `client.adb_path` and `client.target` move to `client.transport.adb_path` and `client.transport.target`.
- `AdbError` is now an alias of `TransportError` (new variants: `Io`, and for iOS `Wda` and `Unsupported`).
- `Event::Started.version_code` and `RunReport.version_code` are now `Option<VersionCode>`. Write `Some(code.into())` for a `u64`, or `version_code.map(VersionCode::from)`.
- `inject::push_jar(transport, jar)`, `Injector::start(transport, jar)` and `oracle::scan_heap_json(transport, ...)` take a transport instead of `adb_path`/`target`.

## Validate standalone

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo test --doc
```

The ad-control detectors and their thresholds live in `bot-ad-closer`, which owns the fixture regression suite (`modules/bot-ad-closer/tests/fixture_suite.rs`: in-memory synthetic cases plus captured PNG frames listed in `fixtures/manifest.tsv`). The synthetic tests in this template only pin down adapter behaviour. Add every ad frame your bot captures (positives, and negatives for any game screen that caused a false tap) as fixtures following `modules/bot-ad-closer/fixtures/README.md` and `protocols/ad-closer.md`.
