//! Run protocol shared by every bot and the bot managers (`protocols/bot-contract.md`).
//!
//! - [`RunArgs`]: the standard CLI (`--device`, `--platform`, `--input-mode`,
//!   `--artifacts`, `--max-levels`, `--target-level`, `--report`, `--shell`/`--su`/`--rish`...).
//! - [`Event`] + [`EventSink`]: one JSON object per line on stdout. Human logs stay on
//!   stderr (`eprintln!`); nothing else may write to stdout.
//! - [`RunExit`]: the fixed exit codes.
//! - [`RunReport`]: the final `report.json`, written atomically.
//!
//! Typical runner:
//! ```no_run
//! use android_driver_starter::contract::*;
//! use android_driver_starter::adb::DeviceTransport;
//! let args = match RunArgs::from_env() {
//!     Ok(Invocation::Run(a)) => *a,
//!     Ok(Invocation::Help) => { eprintln!("{}", RunArgs::usage("mybot")); return; }
//!     Ok(Invocation::Version) => { eprintln!("mybot 1.0.0"); return; }
//!     Err(e) => { eprintln!("{e}"); std::process::exit(RunExit::BadArgs.code()); }
//! };
//! let device = args.open_device();
//! let mut sink = EventSink::stdout();
//! let mut report = RunReport::new("mybot", "1.0.0", &args, epoch_ms());
//! let ev = Event::LevelDone { level: 1, label: Some("12"), duration_ms: 41_000 };
//! report.observe(&ev);
//! let _ = sink.emit(&ev);
//! report.finish(RunExit::Ok, epoch_ms());
//! let written = report.write_atomic(&args.report).is_ok();
//! let _ = sink.emit(&report.finished_event(written.then(|| args.report.to_string_lossy()).as_deref()));
//! std::process::exit(report.exit.code());
//! ```

use crate::adb::{AdbTransport, Device, DynDevice, InputMode};
use crate::transport::{
    DeviceTransport, LocalShell, LocalShellTransport, TransportError, SU_CANDIDATES,
};
use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

/// Version of the run protocol (events, exit codes, report). Bumped only on breaking
/// changes; additions (new events, new fields) keep the number.
pub const PROTOCOL_VERSION: u32 = 1;

/// Milliseconds since the Unix epoch (UTC); the `ts` of every event.
pub fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

// ---------------------------------------------------------------------------------------
// Minimal JSON writer (zero dependencies).

#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    /// Non-finite values are written as `null`.
    Float(f64),
    Str(String),
    Array(Vec<JsonValue>),
    /// Keys keep insertion order.
    Object(Vec<(String, JsonValue)>),
}

impl From<&str> for JsonValue {
    fn from(s: &str) -> Self {
        Self::Str(s.to_string())
    }
}
impl From<String> for JsonValue {
    fn from(s: String) -> Self {
        Self::Str(s)
    }
}
impl From<bool> for JsonValue {
    fn from(b: bool) -> Self {
        Self::Bool(b)
    }
}
impl From<u64> for JsonValue {
    fn from(n: u64) -> Self {
        Self::UInt(n)
    }
}
impl From<u32> for JsonValue {
    fn from(n: u32) -> Self {
        Self::UInt(u64::from(n))
    }
}
impl From<i32> for JsonValue {
    fn from(n: i32) -> Self {
        Self::Int(i64::from(n))
    }
}
impl From<f64> for JsonValue {
    fn from(n: f64) -> Self {
        Self::Float(n)
    }
}
impl<T: Into<JsonValue>> From<Option<T>> for JsonValue {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Null, Into::into)
    }
}

/// Builds an object from `(key, value)` pairs.
pub fn json_object<const N: usize>(fields: [(&str, JsonValue); N]) -> JsonValue {
    JsonValue::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

/// Appends `s` as a quoted JSON string. Escapes `"`, `\`, all control characters and
/// U+2028/U+2029, so the result is always a single line.
pub fn write_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || c == '\u{7f}' || c == '\u{2028}' || c == '\u{2029}' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl JsonValue {
    /// Single-line JSON (events).
    pub fn to_compact(&self) -> String {
        let mut s = String::new();
        self.write(&mut s, None, 0);
        s
    }

    /// Two-space indented JSON (`report.json`).
    pub fn to_pretty(&self) -> String {
        let mut s = String::new();
        self.write(&mut s, Some(2), 0);
        s
    }

    fn write(&self, out: &mut String, indent: Option<usize>, depth: usize) {
        let newline = |out: &mut String, depth: usize| {
            if let Some(n) = indent {
                out.push('\n');
                out.push_str(&" ".repeat(n * depth));
            }
        };
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Int(n) => out.push_str(&n.to_string()),
            Self::UInt(n) => out.push_str(&n.to_string()),
            Self::Float(f) if f.is_finite() => out.push_str(&f.to_string()),
            Self::Float(_) => out.push_str("null"),
            Self::Str(s) => write_json_str(out, s),
            Self::Array(items) if items.is_empty() => out.push_str("[]"),
            Self::Array(items) => {
                out.push('[');
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    newline(out, depth + 1);
                    v.write(out, indent, depth + 1);
                }
                newline(out, depth);
                out.push(']');
            }
            Self::Object(fields) if fields.is_empty() => out.push_str("{}"),
            Self::Object(fields) => {
                out.push('{');
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    newline(out, depth + 1);
                    write_json_str(out, k);
                    out.push(':');
                    if indent.is_some() {
                        out.push(' ');
                    }
                    v.write(out, indent, depth + 1);
                }
                newline(out, depth);
                out.push('}');
            }
        }
    }
}

// ---------------------------------------------------------------------------------------
// Platforms and manifest enums.

/// Manifest platform ids. iOS is unsupported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Platform {
    /// Bot runs on a Windows PC and drives the phone over adb.
    WindowsAdb,
    /// Bot runs on the phone itself (sh, su or Shizuku shell).
    AndroidLocal,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WindowsAdb => "windows-adb",
            Self::AndroidLocal => "android-local",
        }
    }

    /// `android-local` for Android builds, `windows-adb` otherwise.
    pub fn for_this_build() -> Self {
        if cfg!(target_os = "android") {
            Self::AndroidLocal
        } else {
            Self::WindowsAdb
        }
    }
}

impl FromStr for Platform {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "windows-adb" => Ok(Self::WindowsAdb),
            "android-local" => Ok(Self::AndroidLocal),
            "ios" => Err("platform ios is unsupported".to_string()),
            other => Err(format!(
                "invalid platform {other:?} (expected windows-adb or android-local)"
            )),
        }
    }
}

/// `bot.json` `root` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootRequirement {
    /// Root features are used when present; the bot still works without root.
    Optional,
    /// The bot cannot run without root (exit [`RunExit::RootRequired`] otherwise).
    Required,
    /// The bot never uses root.
    Unused,
}

impl RootRequirement {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Optional => "optional",
            Self::Required => "required",
            Self::Unused => "unused",
        }
    }
}

impl FromStr for RootRequirement {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "optional" => Ok(Self::Optional),
            "required" => Ok(Self::Required),
            "unused" => Ok(Self::Unused),
            other => Err(format!(
                "invalid root requirement {other:?} (expected optional, required or unused)"
            )),
        }
    }
}

/// `--shell` for `android-local`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellKind {
    /// Plain `sh` as the bot's own user.
    #[default]
    Direct,
    /// Every command through `su -c` (root).
    Su,
    /// Every command through Shizuku `rish -c` (shell uid, no root).
    Shizuku,
}

impl ShellKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Su => "su",
            Self::Shizuku => "shizuku",
        }
    }
}

impl FromStr for ShellKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim() {
            "direct" | "sh" => Ok(Self::Direct),
            "su" | "root" => Ok(Self::Su),
            "shizuku" | "rish" => Ok(Self::Shizuku),
            other => Err(format!(
                "invalid shell {other:?} (expected direct, su or shizuku)"
            )),
        }
    }
}

// ---------------------------------------------------------------------------------------
// Exit codes.

/// Fixed process exit codes. Managers treat any other non-zero code (including Rust's
/// panic code 101) as [`RunExit::Error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RunExit {
    /// Run completed: `--max-levels` or `--target-level` reached, or the game has no more
    /// levels.
    Ok = 0,
    /// Unexpected runtime failure (bug, I/O error, report not writable...).
    Error = 1,
    /// Bad CLI arguments or bot configuration.
    BadArgs = 2,
    /// Device or transport unusable: adb missing, device offline, screencap failing after
    /// the reconnect retry, shell (su/rish) not startable.
    Device = 3,
    /// No progress: the watchdog or a stuck/failure streak limit stopped the run.
    Stuck = 4,
    /// Game not installed, or its versionCode is not supported by this bot version.
    UnsupportedGame = 5,
    /// The bot needs root (`root: required`) and none was found.
    RootRequired = 6,
}

impl RunExit {
    pub const ALL: [RunExit; 7] = [
        Self::Ok,
        Self::Error,
        Self::BadArgs,
        Self::Device,
        Self::Stuck,
        Self::UnsupportedGame,
        Self::RootRequired,
    ];

    pub fn code(self) -> i32 {
        self as u8 as i32
    }

    /// Stable name used as `outcome` in `finished` and `report.json`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::BadArgs => "bad_args",
            Self::Device => "device",
            Self::Stuck => "stuck",
            Self::UnsupportedGame => "unsupported_game",
            Self::RootRequired => "root_required",
        }
    }

    /// Exact code lookup; `None` for codes outside the table.
    pub fn from_code(code: i32) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.code() == code)
    }

    /// Manager-side interpretation: unknown non-zero codes count as `Error`.
    pub fn classify(code: i32) -> Self {
        Self::from_code(code).unwrap_or(Self::Error)
    }

    /// Exit code for a transport failure that ends the run.
    pub fn for_transport_error(err: &TransportError) -> Self {
        match err {
            TransportError::RootUnavailable => Self::RootRequired,
            _ => Self::Device,
        }
    }
}

impl From<RunExit> for std::process::ExitCode {
    fn from(e: RunExit) -> Self {
        std::process::ExitCode::from(e as u8)
    }
}

// ---------------------------------------------------------------------------------------
// CLI.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgError(pub String);

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "bad arguments: {}", self.0)
    }
}

impl std::error::Error for ArgError {}

/// Standard arguments every bot accepts. See `protocols/bot-contract.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunArgs {
    pub platform: Platform,
    /// adb serial on `windows-adb` (required); `local` on `android-local`.
    pub device: String,
    /// adb executable (`windows-adb`).
    pub adb: String,
    /// How `android-local` reaches a shell.
    pub shell: ShellKind,
    /// su binary to prefer (root detection, `--shell su`).
    pub su: Option<String>,
    /// Shizuku wrapper for `--shell shizuku`.
    pub rish: String,
    pub input_mode: InputMode,
    /// Local path of `bot-inject.jar` (manifest asset `injector`).
    pub injector_jar: Option<PathBuf>,
    pub artifacts: PathBuf,
    /// `None` = no limit (`--max-levels 0` or absent).
    pub max_levels: Option<u64>,
    /// In-game level to reach and stop at (`--target-level`). `None` = no target
    /// (`--target-level 0` or absent). See [`RunArgs::target_reached`].
    pub target_level: Option<u32>,
    /// Where to write `report.json` (default `<artifacts>/report.json`).
    pub report: PathBuf,
    /// Run even when the installed versionCode is not in the manifest's list.
    pub allow_untested_version: bool,
    /// Unrecognised `--flag[=value]` tokens, for bot-specific options. Call
    /// [`RunArgs::reject_extra`] when the bot has none.
    pub extra: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Run(Box<RunArgs>),
    /// `--help`: print [`RunArgs::usage`] to stderr and exit 0.
    Help,
    /// `--version`: print `<name> <version>` to stderr and exit 0.
    Version,
}

impl RunArgs {
    pub fn from_env() -> Result<Invocation, ArgError> {
        Self::parse_from(std::env::args().skip(1))
    }

    /// Parses arguments (without the program name). Values are given as `--flag value`
    /// or `--flag=value`.
    pub fn parse_from<I, S>(args: I) -> Result<Invocation, ArgError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let args: Vec<String> = args.into_iter().map(|a| a.as_ref().to_string()).collect();
        let mut platform = None;
        let mut device = None;
        let mut adb = None;
        let mut shell = None;
        let mut su = None;
        let mut rish = None;
        let mut input_mode = None;
        let mut injector_jar = None;
        let mut artifacts = None;
        let mut max_levels = None;
        let mut target_level = None;
        let mut report = None;
        let mut allow_untested_version = false;
        let mut extra = Vec::new();

        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            i += 1;
            match arg.as_str() {
                "-h" | "--help" => return Ok(Invocation::Help),
                "-V" | "--version" => return Ok(Invocation::Version),
                _ => {}
            }
            let Some(flag) = arg.strip_prefix("--") else {
                return Err(ArgError(format!("unexpected argument {arg:?}")));
            };
            let (name, inline) = match flag.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (flag, None),
            };
            const VALUED: &[&str] = &[
                "platform",
                "device",
                "adb",
                "shell",
                "su",
                "rish",
                "input-mode",
                "injector-jar",
                "artifacts",
                "max-levels",
                "target-level",
                "report",
            ];
            if name == "allow-untested-version" {
                if inline.is_some() {
                    return Err(ArgError(format!("--{name} takes no value")));
                }
                allow_untested_version = true;
                continue;
            }
            if !VALUED.contains(&name) {
                extra.push(arg.clone());
                if inline.is_none() && args.get(i).is_some_and(|n| !n.starts_with("--")) {
                    extra.push(args[i].clone());
                    i += 1;
                }
                continue;
            }
            let value = match inline {
                Some(v) => v,
                None => {
                    let v = args
                        .get(i)
                        .filter(|v| !v.starts_with("--"))
                        .ok_or_else(|| ArgError(format!("--{name} needs a value")))?;
                    i += 1;
                    v.clone()
                }
            };
            if value.trim().is_empty() {
                return Err(ArgError(format!("--{name} needs a non-empty value")));
            }
            match name {
                "platform" => platform = Some(value.parse::<Platform>().map_err(ArgError)?),
                "device" => device = Some(value),
                "adb" => adb = Some(value),
                "shell" => shell = Some(value.parse::<ShellKind>().map_err(ArgError)?),
                "su" => su = Some(value),
                "rish" => rish = Some(value),
                "input-mode" => input_mode = Some(value.parse::<InputMode>().map_err(ArgError)?),
                "injector-jar" => injector_jar = Some(PathBuf::from(value)),
                "artifacts" => artifacts = Some(PathBuf::from(value)),
                "max-levels" => {
                    let n = value.trim().parse::<u64>().map_err(|_| {
                        ArgError(format!(
                            "--max-levels expects a whole number, got {value:?}"
                        ))
                    })?;
                    max_levels = Some(n);
                }
                "target-level" => {
                    let n = value.trim().parse::<u32>().map_err(|_| {
                        ArgError(format!(
                            "--target-level expects a whole number (in-game level), got {value:?}"
                        ))
                    })?;
                    target_level = Some(n);
                }
                "report" => report = Some(PathBuf::from(value)),
                other => return Err(ArgError(format!("unhandled option --{other}"))),
            }
        }

        let platform = platform.unwrap_or_else(Platform::for_this_build);
        let device = match (platform, device) {
            (Platform::WindowsAdb, None) => {
                return Err(ArgError(
                    "--device <adb serial> is required for windows-adb".to_string(),
                ))
            }
            (_, Some(d)) => d,
            (Platform::AndroidLocal, None) => "local".to_string(),
        };
        let artifacts = artifacts.unwrap_or_else(|| PathBuf::from("artifacts"));
        let report = report.unwrap_or_else(|| artifacts.join("report.json"));
        Ok(Invocation::Run(Box::new(Self {
            platform,
            device,
            adb: adb.unwrap_or_else(|| "adb".to_string()),
            shell: shell.unwrap_or_default(),
            su,
            rish: rish.unwrap_or_else(|| "rish".to_string()),
            input_mode: input_mode.unwrap_or_default(),
            injector_jar,
            artifacts,
            max_levels: max_levels.filter(|&n| n > 0),
            target_level: target_level.filter(|&n| n > 0),
            report,
            allow_untested_version,
            extra,
        })))
    }

    /// Fails when unknown flags were given (for bots without their own options).
    pub fn reject_extra(&self) -> Result<(), ArgError> {
        match self.extra.first() {
            None => Ok(()),
            Some(f) => Err(ArgError(format!("unknown option {f:?}"))),
        }
    }

    /// True when `levels_done` reached `--max-levels`.
    pub fn levels_exhausted(&self, levels_done: u64) -> bool {
        self.max_levels.is_some_and(|m| levels_done >= m)
    }

    /// True when `--target-level` is set and the game's current in-game level is at or past
    /// it. Check before playing and after every completed level; when true, stop cleanly with
    /// [`RunExit::Ok`]. `current_level` is the level the game would play next (its displayed
    /// level number), so `--target-level 331` stops as soon as level 331 is on screen.
    pub fn target_reached(&self, current_level: u32) -> bool {
        self.target_level.is_some_and(|t| current_level >= t)
    }

    pub fn usage(bot: &str) -> String {
        format!(
            "usage: {bot} [options]\n\
             \x20 --platform windows-adb|android-local  (default: by build target)\n\
             \x20 --device <serial>        adb serial (required for windows-adb)\n\
             \x20 --adb <path>             adb executable (default adb)\n\
             \x20 --shell direct|su|shizuku  android-local shell (default direct)\n\
             \x20 --su <path>              su binary to prefer (e.g. /system/xbin/mu_bak)\n\
             \x20 --rish <path>            Shizuku rish wrapper (default rish)\n\
             \x20 --input-mode auto|inject|root-evdev|adb  (default auto)\n\
             \x20 --injector-jar <path>    bot-inject.jar for inject mode\n\
             \x20 --artifacts <dir>        evidence directory (default artifacts)\n\
             \x20 --max-levels <n>         stop after n levels (0 or absent: no limit)\n\
             \x20 --target-level <n>       stop once the in-game level reaches n (0 or absent: none)\n\
             \x20 --report <path>          report.json path (default <artifacts>/report.json)\n\
             \x20 --allow-untested-version run on a versionCode not listed in bot.json\n\
             \x20 --help, --version\n\
             JSON-line events go to stdout, human logs to stderr."
        )
    }

    /// The `--shell` for `android-local`, resolving `--shell su` without `--su` to the
    /// first su candidate present on this device.
    pub fn local_shell(&self) -> LocalShell {
        match self.shell {
            ShellKind::Direct => LocalShell::Direct {
                sh: "sh".to_string(),
            },
            ShellKind::Su => LocalShell::Su {
                su: self.su.clone().unwrap_or_else(|| {
                    SU_CANDIDATES
                        .iter()
                        .find(|c| !c.starts_with('/') || Path::new(c).exists())
                        .map_or_else(|| "su".to_string(), |c| (*c).to_string())
                }),
            },
            ShellKind::Shizuku => LocalShell::Shizuku {
                rish: self.rish.clone(),
            },
        }
    }

    /// The transport selected by `--platform` (and `--adb`/`--device` or `--shell`).
    pub fn transport(&self) -> Box<dyn DeviceTransport> {
        match self.platform {
            Platform::WindowsAdb => {
                let mut t = AdbTransport::new(&self.adb, &self.device);
                t.preferred_su = self.su.clone();
                Box::new(t)
            }
            Platform::AndroidLocal => {
                let mut t = LocalShellTransport::new(self.local_shell());
                t.preferred_su = self.su.clone();
                Box::new(t)
            }
        }
    }

    /// Input driver over [`Self::transport`], with `--injector-jar` applied. Call
    /// `configure_input_mode(args.input_mode)` next.
    pub fn open_device(&self) -> DynDevice {
        let device = Device::from_transport(self.transport());
        match &self.injector_jar {
            Some(jar) => device.with_injector_jar(jar),
            None => device,
        }
    }
}

// ---------------------------------------------------------------------------------------
// Events.

/// One JSON-line event on stdout. Every line carries `event`, `ts` (epoch ms) and `seq`
/// (0-based, per run); the fields below follow. Managers ignore unknown events/fields.
#[derive(Debug, Clone, PartialEq)]
pub enum Event<'a> {
    /// First event, after the device is reachable and the input mode is chosen.
    Started {
        bot: &'a str,
        version: &'a str,
        platform: Platform,
        device: &'a str,
        /// Transport label (`adb:<serial>`, `local:su`...).
        transport: &'a str,
        package: &'a str,
        version_code: Option<u64>,
        /// Active input mode (never `auto`).
        input_mode: InputMode,
        root: bool,
        max_levels: Option<u64>,
    },
    /// A level/round was completed. `level` counts levels done in this run (1-based).
    LevelDone {
        level: u64,
        /// In-game number of the level just completed (for example `"330"`), if the bot
        /// knows it. Bots that support `--target-level` fill it.
        label: Option<&'a str>,
        duration_ms: u64,
    },
    /// An ad (or store redirect) was dismissed and the game has focus again.
    AdClosed { activity: &'a str, elapsed_ms: u64 },
    /// The bot saved evidence of something it does not understand (`artifacts/unknown/`).
    UnknownRecorded {
        reason: &'a str,
        path: &'a str,
        detail: &'a str,
    },
    /// No progress detected. The run may recover; `finished` with exit 4 ends it.
    Stuck {
        stage: &'a str,
        reason: &'a str,
        elapsed_ms: u64,
        attempts: u32,
    },
    /// A failure. `fatal: true` precedes a non-zero exit.
    Error {
        code: &'a str,
        message: &'a str,
        fatal: bool,
    },
    /// Last event, after `report.json` was written (`report` is null if writing failed).
    Finished {
        exit: RunExit,
        levels: u64,
        duration_ms: u64,
        report: Option<&'a str>,
    },
}

impl Event<'_> {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
            Self::LevelDone { .. } => "level_done",
            Self::AdClosed { .. } => "ad_closed",
            Self::UnknownRecorded { .. } => "unknown_recorded",
            Self::Stuck { .. } => "stuck",
            Self::Error { .. } => "error",
            Self::Finished { .. } => "finished",
        }
    }

    /// The event as a JSON object with the common fields first.
    pub fn to_json(&self, seq: u64, ts_ms: u64) -> JsonValue {
        let mut fields: Vec<(String, JsonValue)> = vec![
            ("event".into(), self.name().into()),
            ("ts".into(), ts_ms.into()),
            ("seq".into(), seq.into()),
        ];
        let mut add = |k: &str, v: JsonValue| fields.push((k.to_string(), v));
        match *self {
            Self::Started {
                bot,
                version,
                platform,
                device,
                transport,
                package,
                version_code,
                input_mode,
                root,
                max_levels,
            } => {
                add("protocol", PROTOCOL_VERSION.into());
                add("bot", bot.into());
                add("version", version.into());
                add("platform", platform.as_str().into());
                add("device", device.into());
                add("transport", transport.into());
                add("package", package.into());
                add("version_code", version_code.into());
                add("input_mode", input_mode.as_str().into());
                add("root", root.into());
                add("max_levels", max_levels.into());
                add("pid", std::process::id().into());
            }
            Self::LevelDone {
                level,
                label,
                duration_ms,
            } => {
                add("level", level.into());
                add("label", label.into());
                add("duration_ms", duration_ms.into());
            }
            Self::AdClosed {
                activity,
                elapsed_ms,
            } => {
                add("activity", activity.into());
                add("elapsed_ms", elapsed_ms.into());
            }
            Self::UnknownRecorded {
                reason,
                path,
                detail,
            } => {
                add("reason", reason.into());
                add("path", path.into());
                add("detail", detail.into());
            }
            Self::Stuck {
                stage,
                reason,
                elapsed_ms,
                attempts,
            } => {
                add("stage", stage.into());
                add("reason", reason.into());
                add("elapsed_ms", elapsed_ms.into());
                add("attempts", attempts.into());
            }
            Self::Error {
                code,
                message,
                fatal,
            } => {
                add("code", code.into());
                add("message", message.into());
                add("fatal", fatal.into());
            }
            Self::Finished {
                exit,
                levels,
                duration_ms,
                report,
            } => {
                add("exit_code", exit.code().into());
                add("outcome", exit.name().into());
                add("levels", levels.into());
                add("duration_ms", duration_ms.into());
                add("report", report.into());
            }
        }
        JsonValue::Object(fields)
    }
}

/// Writes events as JSON lines, flushing after each so a manager sees them live.
pub struct EventSink<W: Write> {
    out: W,
    seq: u64,
    clock: fn() -> u64,
}

impl EventSink<io::Stdout> {
    pub fn stdout() -> Self {
        Self::new(io::stdout())
    }
}

impl<W: Write> EventSink<W> {
    pub fn new(out: W) -> Self {
        Self {
            out,
            seq: 0,
            clock: epoch_ms,
        }
    }

    /// Replaces the timestamp source (tests, replays).
    pub fn with_clock(mut self, clock: fn() -> u64) -> Self {
        self.clock = clock;
        self
    }

    /// Writes one line. A closed pipe is reported, never a panic.
    pub fn emit(&mut self, event: &Event<'_>) -> io::Result<()> {
        let mut line = event.to_json(self.seq, (self.clock)()).to_compact();
        line.push('\n');
        self.seq += 1;
        self.out.write_all(line.as_bytes())?;
        self.out.flush()
    }

    pub fn emitted(&self) -> u64 {
        self.seq
    }

    pub fn into_inner(self) -> W {
        self.out
    }
}

// ---------------------------------------------------------------------------------------
// report.json

#[derive(Debug, Clone, PartialEq)]
pub struct ReportError {
    pub code: String,
    pub message: String,
    pub fatal: bool,
}

/// Final run summary written to `--report`. Feed it every event with [`Self::observe`].
#[derive(Debug, Clone, PartialEq)]
pub struct RunReport {
    pub bot: String,
    pub version: String,
    pub platform: Platform,
    pub device: String,
    /// Set by started; None when the run failed before the device was reachable.
    pub transport: Option<String>,
    pub package: Option<String>,
    pub version_code: Option<u64>,
    pub input_mode: Option<InputMode>,
    pub root: bool,
    pub started_ts: u64,
    pub finished_ts: u64,
    pub exit: RunExit,
    pub levels_done: u64,
    pub max_levels: Option<u64>,
    pub ads_closed: u64,
    pub stuck_events: u64,
    /// Count of recorded unknowns per reason.
    pub unknowns: BTreeMap<String, u64>,
    /// First [`Self::MAX_ERRORS`] errors; `errors_total` counts all.
    pub errors: Vec<ReportError>,
    pub errors_total: u64,
    /// Free-form numbers (gesture timing, levels/h...).
    pub metrics: BTreeMap<String, f64>,
    pub artifacts: PathBuf,
}

impl RunReport {
    pub const MAX_ERRORS: usize = 50;

    pub fn new(bot: &str, version: &str, args: &RunArgs, started_ts: u64) -> Self {
        Self {
            bot: bot.to_string(),
            version: version.to_string(),
            platform: args.platform,
            device: args.device.clone(),
            transport: None,
            package: None,
            version_code: None,
            input_mode: None,
            root: false,
            started_ts,
            finished_ts: started_ts,
            exit: RunExit::Error,
            levels_done: 0,
            max_levels: args.max_levels,
            ads_closed: 0,
            stuck_events: 0,
            unknowns: BTreeMap::new(),
            errors: Vec::new(),
            errors_total: 0,
            metrics: BTreeMap::new(),
            artifacts: args.artifacts.clone(),
        }
    }

    /// Updates counters from an event (call for every emitted event).
    pub fn observe(&mut self, event: &Event<'_>) {
        match *event {
            Event::Started {
                transport,
                package,
                version_code,
                input_mode,
                root,
                ..
            } => {
                self.transport = Some(transport.to_string());
                self.package = Some(package.to_string());
                self.version_code = version_code;
                self.input_mode = Some(input_mode);
                self.root = root;
            }
            Event::LevelDone { .. } => self.levels_done += 1,
            Event::AdClosed { .. } => self.ads_closed += 1,
            Event::UnknownRecorded { reason, .. } => {
                *self.unknowns.entry(reason.to_string()).or_insert(0) += 1;
            }
            Event::Stuck { .. } => self.stuck_events += 1,
            Event::Error {
                code,
                message,
                fatal,
            } => {
                self.errors_total += 1;
                if self.errors.len() < Self::MAX_ERRORS {
                    self.errors.push(ReportError {
                        code: code.to_string(),
                        message: message.to_string(),
                        fatal,
                    });
                }
            }
            Event::Finished { .. } => {}
        }
    }

    pub fn set_metric(&mut self, key: &str, value: f64) {
        self.metrics.insert(key.to_string(), value);
    }

    pub fn finish(&mut self, exit: RunExit, finished_ts: u64) {
        self.exit = exit;
        self.finished_ts = finished_ts;
    }

    pub fn duration_ms(&self) -> u64 {
        self.finished_ts.saturating_sub(self.started_ts)
    }

    /// The `finished` event matching this report.
    pub fn finished_event<'a>(&self, report_path: Option<&'a str>) -> Event<'a> {
        Event::Finished {
            exit: self.exit,
            levels: self.levels_done,
            duration_ms: self.duration_ms(),
            report: report_path,
        }
    }

    pub fn to_json(&self) -> JsonValue {
        let map_obj = |m: &BTreeMap<String, u64>| {
            JsonValue::Object(m.iter().map(|(k, v)| (k.clone(), (*v).into())).collect())
        };
        json_object([
            ("protocol", PROTOCOL_VERSION.into()),
            ("bot", self.bot.as_str().into()),
            ("version", self.version.as_str().into()),
            ("platform", self.platform.as_str().into()),
            ("device", self.device.as_str().into()),
            ("transport", self.transport.as_deref().into()),
            ("package", self.package.as_deref().into()),
            ("version_code", self.version_code.into()),
            ("input_mode", self.input_mode.map(InputMode::as_str).into()),
            ("root", self.root.into()),
            ("started_ts", self.started_ts.into()),
            ("finished_ts", self.finished_ts.into()),
            ("duration_ms", self.duration_ms().into()),
            ("exit_code", self.exit.code().into()),
            ("outcome", self.exit.name().into()),
            ("levels_done", self.levels_done.into()),
            ("max_levels", self.max_levels.into()),
            ("ads_closed", self.ads_closed.into()),
            ("stuck_events", self.stuck_events.into()),
            ("unknowns", map_obj(&self.unknowns)),
            (
                "errors",
                JsonValue::Array(
                    self.errors
                        .iter()
                        .map(|e| {
                            json_object([
                                ("code", e.code.as_str().into()),
                                ("message", e.message.as_str().into()),
                                ("fatal", e.fatal.into()),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("errors_total", self.errors_total.into()),
            (
                "metrics",
                JsonValue::Object(
                    self.metrics
                        .iter()
                        .map(|(k, v)| (k.clone(), (*v).into()))
                        .collect(),
                ),
            ),
            (
                "artifacts",
                self.artifacts.to_string_lossy().into_owned().into(),
            ),
        ])
    }

    /// Writes `<path>.tmp`, syncs it and renames it over `path`, so a reader never sees a
    /// partial report. Creates the parent directory.
    pub fn write_atomic(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut tmp_name = path.file_name().map(|n| n.to_os_string()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "report path has no file name")
        })?;
        tmp_name.push(".tmp");
        let tmp = path.with_file_name(tmp_name);
        {
            let mut f = std::fs::File::create(&tmp)?;
            let mut text = self.to_json().to_pretty();
            text.push('\n');
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> RunArgs {
        match RunArgs::parse_from(args) {
            Ok(Invocation::Run(a)) => *a,
            other => panic!("expected Run, got {other:?}"),
        }
    }

    fn fixed_clock() -> u64 {
        1_700_000_000_123
    }

    #[test]
    fn escapes_json_strings() {
        let mut s = String::new();
        write_json_str(
            &mut s,
            "q\"b\\n\nr\rt\tc\u{1}d\u{7f}\u{8}\u{c} é ✓ \u{2028}\u{2029}",
        );
        assert_eq!(
            s,
            "\"q\\\"b\\\\n\\nr\\rt\\tc\\u0001d\\u007f\\b\\f é ✓ \\u2028\\u2029\""
        );
        assert!(!s.contains('\n'));
    }

    #[test]
    fn writes_compact_and_pretty_json() {
        let v = json_object([
            ("a", 1u64.into()),
            ("b", JsonValue::Array(vec![true.into(), JsonValue::Null])),
            ("c", json_object([])),
            ("d", f64::NAN.into()),
            ("e", 2.5f64.into()),
            ("f", (-3i32).into()),
            ("g", Option::<u64>::None.into()),
        ]);
        assert_eq!(
            v.to_compact(),
            r#"{"a":1,"b":[true,null],"c":{},"d":null,"e":2.5,"f":-3,"g":null}"#
        );
        assert_eq!(
            json_object([("k", JsonValue::Array(vec![1u64.into()]))]).to_pretty(),
            "{\n  \"k\": [\n    1\n  ]\n}"
        );
    }

    #[test]
    fn serializes_every_event_as_one_line() {
        let events = [
            Event::Started {
                bot: "fillwords",
                version: "1.4.0",
                platform: Platform::WindowsAdb,
                device: "127.0.0.1:16384",
                transport: "adb:127.0.0.1:16384",
                package: "com.example.game",
                version_code: Some(300_871),
                input_mode: InputMode::Inject,
                root: true,
                max_levels: Some(25),
            },
            Event::LevelDone {
                level: 1,
                label: Some("Level 12"),
                duration_ms: 41_000,
            },
            Event::AdClosed {
                activity: "com.applovin.adview.AppLovinFullscreenActivity",
                elapsed_ms: 31_500,
            },
            Event::UnknownRecorded {
                reason: "unknown_screen",
                path: "artifacts\\unknown\\1_unknown_screen.png",
                detail: "state=Other\nfocus=\"Game\"",
            },
            Event::Stuck {
                stage: "solve",
                reason: "no_progress",
                elapsed_ms: 90_000,
                attempts: 3,
            },
            Event::Error {
                code: "device",
                message: "adb offline",
                fatal: true,
            },
            Event::Finished {
                exit: RunExit::Ok,
                levels: 25,
                duration_ms: 3_600_000,
                report: Some("artifacts/report.json"),
            },
        ];
        let mut sink = EventSink::new(Vec::new()).with_clock(fixed_clock);
        for e in &events {
            assert!(sink.emit(e).is_ok());
        }
        assert_eq!(sink.emitted(), 7);
        let out = String::from_utf8(sink.into_inner()).unwrap_or_default();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 7);
        for (i, (line, e)) in lines.iter().zip(&events).enumerate() {
            let head = format!(
                "{{\"event\":\"{}\",\"ts\":1700000000123,\"seq\":{i},",
                e.name()
            );
            assert!(line.starts_with(&head), "{line}");
            assert!(line.ends_with('}'));
        }
        let pid = std::process::id();
        assert_eq!(
            lines[0],
            format!("{{\"event\":\"started\",\"ts\":1700000000123,\"seq\":0,\"protocol\":1,\"bot\":\"fillwords\",\"version\":\"1.4.0\",\"platform\":\"windows-adb\",\"device\":\"127.0.0.1:16384\",\"transport\":\"adb:127.0.0.1:16384\",\"package\":\"com.example.game\",\"version_code\":300871,\"input_mode\":\"inject\",\"root\":true,\"max_levels\":25,\"pid\":{pid}}}")
        );
        assert!(lines[1].ends_with("\"level\":1,\"label\":\"Level 12\",\"duration_ms\":41000}"));
        assert!(lines[3].ends_with(
            "\"reason\":\"unknown_screen\",\"path\":\"artifacts\\\\unknown\\\\1_unknown_screen.png\",\"detail\":\"state=Other\\nfocus=\\\"Game\\\"\"}"
        ));
        assert!(lines[4].ends_with(
            "\"stage\":\"solve\",\"reason\":\"no_progress\",\"elapsed_ms\":90000,\"attempts\":3}"
        ));
        assert!(
            lines[5].ends_with("\"code\":\"device\",\"message\":\"adb offline\",\"fatal\":true}")
        );
        assert!(lines[6].ends_with(
            "\"exit_code\":0,\"outcome\":\"ok\",\"levels\":25,\"duration_ms\":3600000,\"report\":\"artifacts/report.json\"}"
        ));
        let no_label = Event::LevelDone {
            level: 2,
            label: None,
            duration_ms: 1,
        };
        assert!(no_label
            .to_json(9, 5)
            .to_compact()
            .contains("\"label\":null"));
    }

    #[test]
    fn exit_codes_are_fixed() {
        let table: Vec<(i32, &str)> = RunExit::ALL.iter().map(|e| (e.code(), e.name())).collect();
        assert_eq!(
            table,
            [
                (0, "ok"),
                (1, "error"),
                (2, "bad_args"),
                (3, "device"),
                (4, "stuck"),
                (5, "unsupported_game"),
                (6, "root_required"),
            ]
        );
        for e in RunExit::ALL {
            assert_eq!(RunExit::from_code(e.code()), Some(e));
        }
        assert_eq!(RunExit::from_code(101), None);
        assert_eq!(RunExit::classify(101), RunExit::Error);
        assert_eq!(RunExit::classify(-1), RunExit::Error);
        assert_eq!(
            RunExit::for_transport_error(&TransportError::RootUnavailable),
            RunExit::RootRequired
        );
        assert_eq!(
            RunExit::for_transport_error(&TransportError::InvalidScreencap { len: 0 }),
            RunExit::Device
        );
    }

    #[test]
    fn parses_standard_cli() {
        let a = run(&[
            "--platform",
            "windows-adb",
            "--device",
            "127.0.0.1:16384",
            "--input-mode=inject",
            "--artifacts",
            "out/run1",
            "--max-levels",
            "25",
            "--injector-jar",
            "bot-inject.jar",
            "--su",
            "/system/xbin/mu_bak",
            "--allow-untested-version",
        ]);
        assert_eq!(a.platform, Platform::WindowsAdb);
        assert_eq!(a.device, "127.0.0.1:16384");
        assert_eq!(a.input_mode, InputMode::Inject);
        assert_eq!(a.artifacts, PathBuf::from("out/run1"));
        assert_eq!(a.report, PathBuf::from("out/run1").join("report.json"));
        assert_eq!(a.max_levels, Some(25));
        assert_eq!(a.injector_jar, Some(PathBuf::from("bot-inject.jar")));
        assert_eq!(a.su.as_deref(), Some("/system/xbin/mu_bak"));
        assert!(a.allow_untested_version);
        assert!(a.reject_extra().is_ok());
        assert!(a.levels_exhausted(25) && !a.levels_exhausted(24));
        assert_eq!(a.transport().describe(), "adb:127.0.0.1:16384");
        assert_eq!(a.transport().preferred_su(), Some("/system/xbin/mu_bak"));

        let local = run(&[
            "--platform=android-local",
            "--shell",
            "shizuku",
            "--rish",
            "/data/local/tmp/rish",
            "--max-levels",
            "0",
            "--report",
            "/sdcard/bot/report.json",
            "--words-file",
            "w.txt",
            "--fast",
        ]);
        assert_eq!(local.device, "local");
        assert_eq!(local.shell, ShellKind::Shizuku);
        assert_eq!(local.max_levels, None);
        assert_eq!(local.report, PathBuf::from("/sdcard/bot/report.json"));
        assert_eq!(local.extra, ["--words-file", "w.txt", "--fast"]);
        assert!(local.reject_extra().is_err());
        assert_eq!(
            local.local_shell(),
            LocalShell::Shizuku {
                rish: "/data/local/tmp/rish".into()
            }
        );
        assert_eq!(local.transport().platform(), Platform::AndroidLocal);
        assert_eq!(local.open_device().describe(), "local:shizuku");

        let su = run(&["--platform", "android-local", "--shell", "su", "--su", "su"]);
        assert_eq!(su.local_shell(), LocalShell::Su { su: "su".into() });
        let defaults = run(&["--platform", "android-local"]);
        assert_eq!(defaults.shell, ShellKind::Direct);
        assert_eq!(defaults.input_mode, InputMode::Auto);
        assert_eq!(defaults.adb, "adb");
        assert_eq!(defaults.artifacts, PathBuf::from("artifacts"));
        assert_eq!(defaults.target_level, None);
        assert!(!defaults.target_reached(u32::MAX));
    }

    #[test]
    fn parses_target_level() {
        let a = run(&["--device", "x", "--target-level", "331"]);
        assert_eq!(a.target_level, Some(331));
        assert!(a.extra.is_empty(), "--target-level is a standard flag");
        assert!(!a.target_reached(1));
        assert!(!a.target_reached(330));
        assert!(a.target_reached(331));
        assert!(a.target_reached(400));
        assert_eq!(
            run(&["--device", "x", "--target-level=12"]).target_level,
            Some(12)
        );
        // 0 means no target.
        let zero = run(&["--device", "x", "--target-level", "0"]);
        assert_eq!(zero.target_level, None);
        assert!(!zero.target_reached(999));

        let err = |args: &[&str]| match RunArgs::parse_from(args) {
            Err(ArgError(m)) => m,
            other => panic!("expected error, got {other:?}"),
        };
        assert!(err(&["--device", "x", "--target-level", "-3"]).contains("whole number"));
        assert!(err(&["--device", "x", "--target-level", "lvl"]).contains("whole number"));
        assert!(err(&["--device", "x", "--target-level", "4294967296"]).contains("whole number"));
        assert!(err(&["--device", "x", "--target-level"]).contains("needs a value"));
        assert!(RunArgs::usage("b").contains("--target-level <n>"));
    }

    #[test]
    fn rejects_bad_cli() {
        let err = |args: &[&str]| match RunArgs::parse_from(args) {
            Err(ArgError(m)) => m,
            other => panic!("expected error, got {other:?}"),
        };
        assert!(err(&["--platform", "windows-adb"]).contains("--device"));
        assert!(err(&["--platform", "ios", "--device", "x"]).contains("unsupported"));
        assert!(err(&[
            "--device",
            "x",
            "--platform",
            "windows-adb",
            "--input-mode",
            "fast"
        ])
        .contains("invalid input mode"));
        assert!(err(&["--device", "x", "--max-levels", "-1"]).contains("whole number"));
        assert!(err(&["--device", "--max-levels", "3"]).contains("needs a value"));
        assert!(err(&["--device", "x", "stray"]).contains("unexpected argument"));
        assert!(err(&["--device", "x", "--shell", "magic"]).contains("invalid shell"));
        assert!(err(&["--device="]).contains("non-empty"));
        assert!(err(&["--device", "x", "--allow-untested-version=yes"]).contains("no value"));
        assert_eq!(
            RunArgs::parse_from(["--device", "x", "--help"]),
            Ok(Invocation::Help)
        );
        assert_eq!(RunArgs::parse_from(["-V"]), Ok(Invocation::Version));
    }

    #[test]
    fn report_tracks_events_and_writes_atomically() {
        let args = run(&[
            "--platform",
            "windows-adb",
            "--device",
            "emulator-5554",
            "--max-levels",
            "3",
        ]);
        let mut report = RunReport::new("fillwords", "1.4.0", &args, 1_000);
        let events = [
            Event::Started {
                bot: "fillwords",
                version: "1.4.0",
                platform: Platform::WindowsAdb,
                device: "emulator-5554",
                transport: "adb:emulator-5554",
                package: "com.example.game",
                version_code: Some(300_871),
                input_mode: InputMode::RootEvdev,
                root: true,
                max_levels: Some(3),
            },
            Event::LevelDone {
                level: 1,
                label: None,
                duration_ms: 10,
            },
            Event::LevelDone {
                level: 2,
                label: None,
                duration_ms: 10,
            },
            Event::AdClosed {
                activity: "x",
                elapsed_ms: 5,
            },
            Event::UnknownRecorded {
                reason: "unknown_screen",
                path: "p",
                detail: "",
            },
            Event::UnknownRecorded {
                reason: "unknown_screen",
                path: "p2",
                detail: "",
            },
            Event::Stuck {
                stage: "menu",
                reason: "no_progress",
                elapsed_ms: 1,
                attempts: 1,
            },
            Event::Error {
                code: "stuck",
                message: "watchdog",
                fatal: true,
            },
        ];
        for e in &events {
            report.observe(e);
        }
        report.set_metric("gesture_median_wall_ms", 484.0);
        report.finish(RunExit::Stuck, 61_000);
        assert_eq!(report.levels_done, 2);
        assert_eq!(report.duration_ms(), 60_000);
        assert_eq!(
            report.finished_event(Some("r.json")),
            Event::Finished {
                exit: RunExit::Stuck,
                levels: 2,
                duration_ms: 60_000,
                report: Some("r.json")
            }
        );

        let dir = std::env::temp_dir().join(format!("adds-report-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("nested").join("report.json");
        assert!(report.write_atomic(&path).is_ok());
        // Overwrites an existing report, and leaves no temp file behind.
        assert!(report.write_atomic(&path).is_ok());
        assert!(!dir.join("nested").join("report.json.tmp").exists());
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let expected = r#"{
  "protocol": 1,
  "bot": "fillwords",
  "version": "1.4.0",
  "platform": "windows-adb",
  "device": "emulator-5554",
  "transport": "adb:emulator-5554",
  "package": "com.example.game",
  "version_code": 300871,
  "input_mode": "root-evdev",
  "root": true,
  "started_ts": 1000,
  "finished_ts": 61000,
  "duration_ms": 60000,
  "exit_code": 4,
  "outcome": "stuck",
  "levels_done": 2,
  "max_levels": 3,
  "ads_closed": 1,
  "stuck_events": 1,
  "unknowns": {
    "unknown_screen": 2
  },
  "errors": [
    {
      "code": "stuck",
      "message": "watchdog",
      "fatal": true
    }
  ],
  "errors_total": 1,
  "metrics": {
    "gesture_median_wall_ms": 484
  },
  "artifacts": "artifacts"
}
"#;
        assert_eq!(text, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn report_caps_error_list() {
        let args = run(&["--device", "x", "--platform", "windows-adb"]);
        let mut report = RunReport::new("b", "1", &args, 0);
        // Before `started`, device-derived fields are null rather than empty strings.
        assert!(report.to_json().to_compact().contains(
            "\"transport\":null,\"package\":null,\"version_code\":null,\"input_mode\":null"
        ));
        for _ in 0..(RunReport::MAX_ERRORS + 5) {
            report.observe(&Event::Error {
                code: "e",
                message: "m",
                fatal: false,
            });
        }
        assert_eq!(report.errors.len(), RunReport::MAX_ERRORS);
        assert_eq!(report.errors_total, (RunReport::MAX_ERRORS + 5) as u64);
    }

    #[test]
    fn platform_and_root_enums_round_trip() {
        for p in [Platform::WindowsAdb, Platform::AndroidLocal] {
            assert_eq!(p.as_str().parse::<Platform>(), Ok(p));
        }
        for r in [
            RootRequirement::Optional,
            RootRequirement::Required,
            RootRequirement::Unused,
        ] {
            assert_eq!(r.as_str().parse::<RootRequirement>(), Ok(r));
        }
        for s in [ShellKind::Direct, ShellKind::Su, ShellKind::Shizuku] {
            assert_eq!(s.as_str().parse::<ShellKind>(), Ok(s));
        }
        assert_eq!(
            Platform::for_this_build(),
            if cfg!(target_os = "android") {
                Platform::AndroidLocal
            } else {
                Platform::WindowsAdb
            }
        );
    }
}
