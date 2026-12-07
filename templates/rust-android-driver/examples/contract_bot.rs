//! Skeleton of a bot that follows `protocols/bot-contract.md` on every platform:
//! standard CLI, JSON-line events on stdout, logs on stderr, fixed exit codes and an
//! atomically written `report.json`. Replace `play_one_level` / `play_one_ios_level`
//! with the game logic.
//!
//! ```sh
//! cargo run --example contract_bot -- --device 127.0.0.1:16384 --max-levels 1
//! cargo run --example contract_bot -- --platform windows-ios --device <udid> \
//!     --wda-url http://127.0.0.1:8100 --ios-tool C:\tools\go-ios\ios.exe --max-levels 1
//! ```

use android_driver_starter::adb::{DeviceTransport, DynDevice};
use android_driver_starter::contract::*;
use android_driver_starter::ios::{png_dimensions, IosWdaDevice};
use android_driver_starter::GameDevice;
use std::process::ExitCode;
use std::time::Instant;

const BOT: &str = "contract-bot";
const PACKAGE: &str = "com.example.game";
/// Mirrors `versionCodes` in `bot.json`.
const VERSION_CODES: &[u64] = &[300_871];
const ROOT: RootRequirement = RootRequirement::Optional;
/// Mirrors `ios.bundleId` in `bot.json`.
const BUNDLE_ID: &str = "com.example.game";
/// Mirrors `ios.bundleVersions` in `bot.json` (exact `CFBundleVersion` strings).
const BUNDLE_VERSIONS: &[&str] = &["412"];

struct Run {
    args: RunArgs,
    sink: EventSink<std::io::Stdout>,
    report: RunReport,
}

impl Run {
    fn emit(&mut self, event: &Event<'_>) {
        self.report.observe(event);
        if let Err(e) = self.sink.emit(event) {
            eprintln!("[contract] cannot write event: {e}");
        }
    }

    /// Writes the report, emits `finished` and returns the process exit code.
    fn finish(mut self, exit: RunExit) -> ExitCode {
        self.report.finish(exit, epoch_ms());
        let path = self.args.report.to_string_lossy().into_owned();
        let written = match self.report.write_atomic(&self.args.report) {
            Ok(()) => true,
            Err(e) => {
                eprintln!("[contract] cannot write {path}: {e}");
                false
            }
        };
        let event = self.report.finished_event(written.then_some(path.as_str()));
        if let Err(e) = self.sink.emit(&event) {
            eprintln!("[contract] cannot write event: {e}");
        }
        exit.into()
    }

    fn fail(mut self, exit: RunExit, message: &str) -> ExitCode {
        eprintln!("[{BOT}] {message}");
        self.emit(&Event::Error {
            code: exit.name(),
            message,
            fatal: true,
        });
        self.finish(exit)
    }
}

fn play_one_level(_device: &DynDevice) -> Result<(), String> {
    Err("play_one_level is a placeholder".to_string())
}

/// Placeholder iOS "level": one tap at the centre of the last screenshot (pixels; the
/// device converts them to points with the measured scale).
fn play_one_ios_level(device: &mut IosWdaDevice, screen: (u32, u32)) -> Result<(), String> {
    let (w, h) = screen;
    device
        .tap((w / 2) as i32, (h / 2) as i32)
        .map_err(|e| e.to_string())
}

/// `windows-ios`: WDA status, session + screenshot (measures the scale), foreground app,
/// version gate, `started`, levels, report.
fn run_ios(mut run: Run) -> ExitCode {
    let mut device = match run.args.open_ios_device() {
        Ok(d) => d,
        Err(e) => return run.fail(RunExit::BadArgs, &e.to_string()),
    };
    if let Err(e) = device.status() {
        let url = run.args.wda_url.clone().unwrap_or_default();
        return run.fail(RunExit::Device, &format!("WDA unreachable at {url}: {e}"));
    }
    let screen = match device.screenshot_png() {
        Ok(png) => png_dimensions(&png).unwrap_or((0, 0)),
        Err(e) => return run.fail(RunExit::for_transport_error(&e), &e.to_string()),
    };
    if let Some(s) = device.scale() {
        eprintln!(
            "[{BOT}] screen {}x{} px = {}x{} pt (scale {:.2})",
            s.png_w, s.png_h, s.win_w, s.win_h, s.x
        );
    }
    match device.foreground_app() {
        Ok(app) => eprintln!("[{BOT}] foreground app: {}", app.as_deref().unwrap_or("?")),
        Err(e) => return run.fail(RunExit::for_transport_error(&e), &e.to_string()),
    }
    // CFBundleVersion through `--ios-tool`; unknown (null) without it.
    let version = match device.installed_version(BUNDLE_ID) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[{BOT}] cannot read the installed version: {e}");
            None
        }
    };
    match &version {
        None if run.args.ios_tool.is_some() => {
            return run.fail(
                RunExit::UnsupportedGame,
                &format!("{BUNDLE_ID} not installed"),
            )
        }
        None => eprintln!("[{BOT}] no --ios-tool: installed version unknown"),
        Some(v) if !BUNDLE_VERSIONS.contains(&v.as_str()) && !run.args.allow_untested_version => {
            return run.fail(
                RunExit::UnsupportedGame,
                &format!("{BUNDLE_ID} CFBundleVersion {v} is not supported"),
            );
        }
        Some(_) => {}
    }

    let transport = run.args.transport_label();
    let device_id = run.args.device.clone();
    let max_levels = run.args.max_levels;
    run.emit(&Event::Started {
        bot: BOT,
        version: env!("CARGO_PKG_VERSION"),
        platform: Platform::WindowsIos,
        device: &device_id,
        transport: &transport,
        package: BUNDLE_ID,
        version_code: version.map(VersionCode::from),
        input_mode: run.args.input_mode,
        root: false,
        max_levels,
    });

    // The skeleton plays only when --max-levels is set (no endless placeholder taps).
    let mut done = 0u64;
    while max_levels.is_some() && !run.args.levels_exhausted(done) {
        let started = Instant::now();
        if let Err(e) = play_one_ios_level(&mut device, screen) {
            return run.fail(RunExit::Device, &e);
        }
        done += 1;
        run.emit(&Event::LevelDone {
            level: done,
            label: None,
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }
    if let Err(e) = device.close() {
        eprintln!("[{BOT}] closing the WDA session failed: {e}");
    }
    run.finish(RunExit::Ok)
}

fn main() -> ExitCode {
    let args = match RunArgs::from_env() {
        Ok(Invocation::Run(a)) => *a,
        Ok(Invocation::Help) => {
            eprintln!("{}", RunArgs::usage(BOT));
            return RunExit::Ok.into();
        }
        Ok(Invocation::Version) => {
            eprintln!("{BOT} {}", env!("CARGO_PKG_VERSION"));
            return RunExit::Ok.into();
        }
        Err(e) => {
            eprintln!("[{BOT}] {e}");
            return RunExit::BadArgs.into();
        }
    };
    let report = RunReport::new(BOT, env!("CARGO_PKG_VERSION"), &args, epoch_ms());
    let mut run = Run {
        args,
        sink: EventSink::stdout(),
        report,
    };
    if let Err(e) = run.args.reject_extra() {
        return run.fail(RunExit::BadArgs, &e.to_string());
    }
    if run.args.platform == Platform::WindowsIos {
        return run_ios(run);
    }

    let mut device = run.args.open_device();
    if let Err(e) = device.shell("true") {
        return run.fail(RunExit::Device, &format!("device unreachable: {e}"));
    }
    let root = device.detect_root();
    if ROOT == RootRequirement::Required && root.is_none() {
        return run.fail(RunExit::RootRequired, "root required but not found");
    }
    let version_code = device
        .version_code(PACKAGE)
        .and_then(|v| v.trim().parse::<u64>().ok());
    match version_code {
        None => {
            return run.fail(
                RunExit::UnsupportedGame,
                &format!("{PACKAGE} not installed"),
            )
        }
        Some(v) if !VERSION_CODES.contains(&v) && !run.args.allow_untested_version => {
            return run.fail(
                RunExit::UnsupportedGame,
                &format!("{PACKAGE} versionCode {v} is not supported"),
            );
        }
        Some(_) => {}
    }
    if let Err(e) = device.configure_input_mode(run.args.input_mode) {
        return run.fail(RunExit::for_transport_error(&e), &e.to_string());
    }

    let transport = device.describe();
    let device_id = run.args.device.clone();
    let (platform, max_levels) = (run.args.platform, run.args.max_levels);
    run.emit(&Event::Started {
        bot: BOT,
        version: env!("CARGO_PKG_VERSION"),
        platform,
        device: &device_id,
        transport: &transport,
        package: PACKAGE,
        version_code: version_code.map(VersionCode::from),
        input_mode: device.active_input_mode(),
        root: root.is_some(),
        max_levels,
    });

    let mut done = 0u64;
    while !run.args.levels_exhausted(done) {
        let started = Instant::now();
        if let Err(e) = play_one_level(&device) {
            return run.fail(RunExit::Error, &e);
        }
        done += 1;
        run.emit(&Event::LevelDone {
            level: done,
            label: None,
            duration_ms: started.elapsed().as_millis() as u64,
        });
    }
    run.finish(RunExit::Ok)
}
