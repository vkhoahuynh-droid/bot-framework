//! Skeleton of a bot that follows `protocols/bot-contract.md` on both platforms:
//! standard CLI, JSON-line events on stdout, logs on stderr, fixed exit codes and an
//! atomically written `report.json`. Replace `play_one_level` with the game logic.
//!
//! ```sh
//! cargo run --example contract_bot -- --device 127.0.0.1:16384 --max-levels 1
//! ```

use android_driver_starter::adb::{DeviceTransport, DynDevice};
use android_driver_starter::contract::*;
use std::process::ExitCode;
use std::time::Instant;

const BOT: &str = "contract-bot";
const PACKAGE: &str = "com.example.game";
/// Mirrors `versionCodes` in `bot.json`.
const VERSION_CODES: &[u64] = &[300_871];
const ROOT: RootRequirement = RootRequirement::Optional;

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
        version_code,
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
