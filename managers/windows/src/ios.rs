//! iPhones on Windows (`protocols/ios-host.md`): the pinned go-ios v1.3.2 for discovery,
//! pairing, Developer Mode, the developer disk image, the userspace RemoteXPC tunnel and the
//! preinstalled WebDriverAgent runner; the optional pymobiledevice3 11.70.0 only for
//! `provision list` (signing expiry); WDA `/status` over loopback HTTP.
//!
//! Rules from the protocol that this module enforces:
//! - the tunnel is always `--userspace` (never kernel mode, never admin or WinTun);
//! - `ENABLE_GO_IOS_AGENT` is removed from every go-ios environment, and every go-ios command
//!   runs in a manager-owned working directory;
//! - `ios list --details` and `ios readpair` are never used, and `<data_dir>/ios/pair`
//!   (`selfIdentity.plist`) is never logged or bundled;
//! - the manager never handles Apple credentials and never signs or re-signs anything.

use crate::config::{Config, IosConfig, TUNNEL_BLOCK};
use crate::log;
use crate::util::{
    hide_and_detach, kill_tree, now_ms, resolve_program, run_command_with_timeout,
    run_with_timeout, write_atomic, CmdOutput,
};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The only go-ios version this manager drives (`protocols/ios-host.md` §1).
pub const GO_IOS_VERSION: &str = "1.3.2";
/// Newest iOS (major, minor) verified end to end (`protocols/ios-host.md` §8). Newer versions
/// get a warning, not a block.
pub const VERIFIED_MAX_IOS: (u32, u32) = (27, 0);
/// Oldest supported iOS (the userspace tunnel needs > 17.4.0; the plan targets 18+).
pub const MIN_IOS: (u32, u32) = (18, 0);
/// Apple Mobile Device Service (usbmuxd).
pub const USBMUXD_ADDR: &str = "127.0.0.1:27015";
/// Every WDA runner id contains this, with or without SideStore's `.<TEAMID>` suffix.
pub const RUNNER_MARKER: &str = "WebDriverAgentRunner.xctrunner";
/// Where `ios doctor` and run skips point a user whose DDI mount fails TLS.
pub const APPLE_ROOT_HINT: &str = "go-ios could not verify Apple's signing server \
     (x509: certificate signed by unknown authority). Import Apple Root CA into your user's \
     trust store as described in docs/ios-setup.md step 1.4";

const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const PROVISION_TIMEOUT: Duration = Duration::from_secs(60);
const DDI_TIMEOUT: Duration = Duration::from_secs(300);
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const BACKOFF_MIN: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------------------------
// External tools, behind traits so tests run without an iPhone.

/// A long-running child the manager supervises (a tunnel agent or a WDA runner).
pub trait Supervised: Send {
    fn is_running(&mut self) -> bool;
    /// Kills the process tree. Safe to call more than once.
    fn stop(&mut self);
}

/// go-ios. `run` is a short command with a timeout; `spawn` starts a supervised child whose
/// stdout and stderr go to `log`.
pub trait IosTool: Send + Sync {
    fn run(&self, args: &[String], timeout: Duration) -> io::Result<CmdOutput>;
    fn spawn(&self, args: &[String], log: &Path) -> io::Result<Box<dyn Supervised>>;
    /// The real `ios.exe`, handed to bots as `--ios-tool`; `None` for test fakes.
    fn exe(&self) -> Option<&Path>;
    /// Whether Apple Mobile Device Service listens on `127.0.0.1:27015`.
    fn usbmuxd_reachable(&self) -> bool {
        USBMUXD_ADDR
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2)).is_ok())
    }
}

/// pymobiledevice3, approved solely for `provision list --udid=U`.
pub trait ProvisionTool: Send + Sync {
    /// Stdout of `provision list --udid=<udid>` (a JSON array of profiles).
    fn list(&self, udid: &str) -> Result<String, String>;
}

/// Loopback HTTP GET (tunnel agent API and WDA `/status`): status and body. A non-2xx status
/// is `Ok`; `Err` means nothing answered.
pub trait LocalHttp: Send + Sync {
    fn get(&self, url: &str, timeout: Duration) -> Result<(u16, String), String>;
}

/// A child process killed (with its tree) on `stop` or drop.
pub struct ProcChild(Option<Child>);

impl Supervised for ProcChild {
    fn is_running(&mut self) -> bool {
        self.0
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }
    fn stop(&mut self) {
        if let Some(mut c) = self.0.take() {
            kill_tree(&mut c);
            let _ = c.wait();
        }
    }
}

impl Drop for ProcChild {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The pinned go-ios `ios.exe`, run in a manager-owned working directory with
/// `ENABLE_GO_IOS_AGENT` removed (it would spawn an unsupervised agent).
pub struct GoIosExe {
    path: PathBuf,
    cwd: PathBuf,
}

impl GoIosExe {
    pub fn new(path: PathBuf, cwd: PathBuf) -> Self {
        GoIosExe { path, cwd }
    }

    fn command(&self, args: &[String]) -> Command {
        let _ = fs::create_dir_all(&self.cwd);
        let mut cmd = Command::new(&self.path);
        cmd.args(args)
            .current_dir(&self.cwd)
            .env_remove("ENABLE_GO_IOS_AGENT");
        cmd
    }
}

impl IosTool for GoIosExe {
    fn run(&self, args: &[String], timeout: Duration) -> io::Result<CmdOutput> {
        run_command_with_timeout(self.command(args), timeout)
    }

    fn spawn(&self, args: &[String], log: &Path) -> io::Result<Box<dyn Supervised>> {
        if let Some(parent) = log.parent() {
            fs::create_dir_all(parent)?;
        }
        let out = fs::File::create(log)?;
        let err = out.try_clone()?;
        let mut cmd = self.command(args);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err));
        hide_and_detach(&mut cmd);
        Ok(Box::new(ProcChild(Some(cmd.spawn()?))))
    }

    fn exe(&self) -> Option<&Path> {
        Some(&self.path)
    }
}

/// `pymobiledevice3.exe` from the user's pinned 11.70.0 venv.
pub struct Pymobiledevice3Exe {
    path: PathBuf,
}

impl Pymobiledevice3Exe {
    pub fn new(path: PathBuf) -> Self {
        Pymobiledevice3Exe { path }
    }
}

impl ProvisionTool for Pymobiledevice3Exe {
    fn list(&self, udid: &str) -> Result<String, String> {
        let args = [
            "provision".to_string(),
            "list".to_string(),
            format!("--udid={udid}"),
        ];
        let out = run_with_timeout(&self.path, &args, PROVISION_TIMEOUT)
            .map_err(|e| format!("cannot run {}: {e}", self.path.display()))?;
        if out.success() {
            Ok(out.stdout)
        } else {
            Err(format!(
                "pymobiledevice3 provision list failed (exit {:?}{}): {}",
                out.status,
                if out.timed_out { ", timed out" } else { "" },
                last_line(&out.stderr)
            ))
        }
    }
}

/// `ureq` on loopback (plain HTTP, no redirects).
pub struct UreqHttp {
    agent: ureq::Agent,
}

impl UreqHttp {
    pub fn new() -> Self {
        UreqHttp {
            agent: ureq::AgentBuilder::new().redirects(0).build(),
        }
    }
}

impl LocalHttp for UreqHttp {
    fn get(&self, url: &str, timeout: Duration) -> Result<(u16, String), String> {
        match self.agent.get(url).timeout(timeout).call() {
            Ok(r) => {
                let status = r.status();
                Ok((status, r.into_string().unwrap_or_default()))
            }
            Err(ureq::Error::Status(code, r)) => Ok((code, r.into_string().unwrap_or_default())),
            Err(ureq::Error::Transport(t)) => Err(format!("{url}: {}", t.kind())),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Parsing (pure).

fn last_line(s: &str) -> String {
    s.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .chars()
        .take(300)
        .collect()
}

/// JSON documents in go-ios stdout: the whole text, or else each line that parses (log noise
/// and other non-JSON lines are skipped).
fn json_docs(text: &str) -> Vec<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(text.trim()) {
        return vec![v];
    }
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .collect()
}

/// go-ios slog lines on stderr: `{"time","level","msg",...}`.
fn log_records(stderr: &str) -> Vec<Value> {
    stderr
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
        .filter(|v| v.is_object())
        .collect()
}

/// `ios list` → `{"deviceList":["<udid>",...]}`.
pub fn parse_device_list(stdout: &str) -> Result<Vec<String>, String> {
    json_docs(stdout)
        .into_iter()
        .find_map(|v| {
            v.get("deviceList").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
        })
        .ok_or_else(|| format!("ios list: no deviceList in output {:?}", last_line(stdout)))
}

/// One iPhone as the manager sees it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IosDevice {
    pub udid: String,
    pub name: Option<String>,
    pub product_version: Option<String>,
    pub product_type: Option<String>,
    /// `ios lockdown get` worked: paired, trusted and the lockdown session is up.
    pub paired: bool,
    /// Why the pairing probe failed.
    pub error: Option<String>,
}

impl IosDevice {
    pub fn online(&self) -> bool {
        self.paired
    }

    pub fn version(&self) -> Option<IosVersion> {
        self.product_version.as_deref().and_then(IosVersion::parse)
    }

    /// `iPhone 16e (iPhone17,5) iOS 27.0.1` style description.
    pub fn describe(&self) -> String {
        format!(
            "{} ({}) iOS {}",
            self.name.as_deref().unwrap_or("iPhone"),
            self.product_type.as_deref().unwrap_or("?"),
            self.product_version.as_deref().unwrap_or("?")
        )
    }
}

/// `ios lockdown get --udid=U` → the lockdown values object.
pub fn parse_lockdown(udid: &str, stdout: &str) -> Result<IosDevice, String> {
    let doc = json_docs(stdout)
        .into_iter()
        .find(Value::is_object)
        .ok_or_else(|| format!("lockdown get: no JSON object ({})", last_line(stdout)))?;
    let s = |k: &str| doc.get(k).and_then(Value::as_str).map(str::to_string);
    Ok(IosDevice {
        udid: s("UniqueDeviceID").unwrap_or_else(|| udid.to_string()),
        name: s("DeviceName"),
        product_version: s("ProductVersion"),
        product_type: s("ProductType"),
        paired: true,
        error: None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct IosVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl IosVersion {
    /// `27`, `27.2` or `27.2.1`.
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.trim().split('.');
        let mut next = |required: bool| match parts.next() {
            Some(p) => p.parse::<u32>().ok(),
            None if required => None,
            None => Some(0),
        };
        let v = IosVersion {
            major: next(true)?,
            minor: next(false)?,
            patch: next(false)?,
        };
        parts.next().is_none().then_some(v)
    }
}

impl std::fmt::Display for IosVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionCheck {
    /// Below iOS 18.0: unsupported.
    TooOld,
    /// At or below the verified ceiling.
    Verified,
    /// Above `VERIFIED_MAX_IOS`: allowed with a warning.
    AboveCeiling,
}

pub fn check_ios_version(v: IosVersion) -> VersionCheck {
    let mm = (v.major, v.minor);
    if mm < MIN_IOS {
        VersionCheck::TooOld
    } else if mm > VERIFIED_MAX_IOS {
        VersionCheck::AboveCeiling
    } else {
        VersionCheck::Verified
    }
}

/// The verified ceiling as users read it: `27.0.x`.
pub fn ceiling_label() -> String {
    format!("{}.{}.x", VERIFIED_MAX_IOS.0, VERIFIED_MAX_IOS.1)
}

/// Warning text for an iOS version above the ceiling, or an error for one below 18.
pub fn version_warning(v: IosVersion) -> Option<String> {
    match check_ios_version(v) {
        VersionCheck::Verified => None,
        VersionCheck::AboveCeiling => Some(format!(
            "iOS {v} is above the verified ceiling {} (protocols/ios-host.md §8); runs are \
             allowed but unverified",
            ceiling_label()
        )),
        VersionCheck::TooOld => Some(format!(
            "iOS {v} is below the supported minimum {}.{}",
            MIN_IOS.0, MIN_IOS.1
        )),
    }
}

/// One user app from `ios apps`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub bundle_id: String,
    /// `CFBundleVersion`, compared as an exact string.
    pub bundle_version: Option<String>,
}

/// `ios apps --udid=U` → a JSON array of installation_proxy dictionaries. Every key is
/// optional; entries without `CFBundleIdentifier` are skipped.
pub fn parse_apps(stdout: &str) -> Result<Vec<AppInfo>, String> {
    let arr = json_docs(stdout)
        .into_iter()
        .find_map(|v| v.as_array().cloned())
        .ok_or_else(|| format!("ios apps: no JSON array ({})", last_line(stdout)))?;
    Ok(arr
        .iter()
        .filter_map(|a| {
            let id = a.get("CFBundleIdentifier").and_then(Value::as_str)?;
            Some(AppInfo {
                bundle_id: id.to_string(),
                bundle_version: a
                    .get("CFBundleVersion")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect())
}

/// The installed WDA runner id. An exact match on a preferred id wins (most specific first);
/// otherwise exactly one app containing `WebDriverAgentRunner.xctrunner` is accepted.
pub fn find_runner(apps: &[AppInfo], preferred: &[String]) -> Result<String, String> {
    for p in preferred {
        if apps.iter().any(|a| &a.bundle_id == p) {
            return Ok(p.clone());
        }
    }
    let found: Vec<&str> = apps
        .iter()
        .map(|a| a.bundle_id.as_str())
        .filter(|id| id.contains(RUNNER_MARKER))
        .collect();
    match found.as_slice() {
        [] => Err(format!(
            "no WebDriverAgent runner installed (no app id contains {RUNNER_MARKER}); \
             sideload it with SideStore (docs/ios-setup.md step 5)"
        )),
        [one] => Ok(one.to_string()),
        many => Err(format!(
            "several WDA runners installed ({}); set ios.wda_bundle_id / ios.wda_bundle_suffix \
             to the one to use",
            many.join(", ")
        )),
    }
}

/// `ios devmode get` → `{"DeveloperModeEnabled":bool}`. go-ios reports errors as `false`, so a
/// `false` counts only after the pairing probe succeeded.
pub fn parse_devmode(stdout: &str) -> Option<bool> {
    json_docs(stdout)
        .into_iter()
        .find_map(|v| v.get("DeveloperModeEnabled").and_then(Value::as_bool))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DdiState {
    Mounted,
    NotMounted,
    Unknown(String),
}

/// `ios image list` prints nothing on stdout: stderr has msg `none`, or one msg
/// `image signature` per mounted image.
pub fn parse_image_list(stderr: &str) -> DdiState {
    let records = log_records(stderr);
    let msg = |v: &Value| {
        v.get("msg")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    if records.iter().any(|r| msg(r) == "image signature") {
        DdiState::Mounted
    } else if records.iter().any(|r| msg(r) == "none") {
        DdiState::NotMounted
    } else {
        DdiState::Unknown(last_line(stderr))
    }
}

/// The parts of one provisioning profile the expiry check needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub uuid: Option<String>,
    pub team: Option<String>,
    pub app_id: Option<String>,
    pub devices: Vec<String>,
    pub expires: Option<DateTime<Utc>>,
}

/// A plist date as pymobiledevice3 prints it: ISO 8601 without an offset (plistlib naive
/// datetimes are UTC), or with `Z`/an offset.
pub fn parse_plist_date(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Some(d.with_timezone(&Utc));
    }
    ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
        .map(|n| n.and_utc())
}

/// `pymobiledevice3 provision list --udid=U` → profiles (every key optional).
pub fn parse_profiles(stdout: &str) -> Result<Vec<Profile>, String> {
    let arr = json_docs(stdout)
        .into_iter()
        .find_map(|v| v.as_array().cloned())
        .ok_or_else(|| format!("provision list: no JSON array ({})", last_line(stdout)))?;
    Ok(arr
        .iter()
        .map(|p| {
            let s = |k: &str| p.get(k).and_then(Value::as_str).map(str::to_string);
            Profile {
                uuid: s("UUID"),
                team: p
                    .get("TeamIdentifier")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .map(str::to_string),
                app_id: p
                    .get("Entitlements")
                    .and_then(|e| e.get("application-identifier"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                devices: p
                    .get("ProvisionedDevices")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default(),
                expires: s("ExpirationDate").as_deref().and_then(parse_plist_date),
            }
        })
        .collect())
}

/// `application-identifier` `<TEAM>.<id>` covers the runner exactly, or as a wildcard
/// (`<TEAM>.*`, `<TEAM>.com.facebook.*`). The team must match `TeamIdentifier[0]` when given.
fn app_id_covers(app_id: &str, team: Option<&str>, runner: &str) -> bool {
    let Some((t, id)) = app_id.split_once('.') else {
        return false;
    };
    if team.is_some_and(|team| team != t) {
        return false;
    }
    match id.strip_suffix('*') {
        Some(prefix) => runner.starts_with(prefix),
        None => id == runner,
    }
}

/// Latest `ExpirationDate` among profiles provisioned for `udid` that cover `runner`.
/// SideStore refreshes can rotate the profile UUID and leave old profiles behind, so profiles
/// are matched by device and app id, never by UUID or name.
pub fn runner_expiry(profiles: &[Profile], udid: &str, runner: &str) -> Option<DateTime<Utc>> {
    profiles
        .iter()
        .filter(|p| p.devices.iter().any(|d| d.eq_ignore_ascii_case(udid)))
        .filter(|p| {
            p.app_id
                .as_deref()
                .is_some_and(|a| app_id_covers(a, p.team.as_deref(), runner))
        })
        .filter_map(|p| p.expires)
        .max()
}

/// WDA's signing state on one iPhone.
#[derive(Debug, Clone, PartialEq)]
pub enum SigningStatus {
    Valid {
        remaining_hours: f64,
        expires_at: DateTime<Utc>,
    },
    /// Inside `expiry_warn_hours`: SideStore's daily refresh was missed.
    ExpiringSoon {
        remaining_hours: f64,
        expires_at: DateTime<Utc>,
    },
    Expired {
        expires_at: DateTime<Utc>,
    },
    /// Not monitored (`ios.provision_tool_path` unset) or the read failed.
    Unavailable(String),
}

pub fn classify_expiry(
    expires: DateTime<Utc>,
    now: DateTime<Utc>,
    warn_hours: u64,
) -> SigningStatus {
    let secs = (expires - now).num_seconds();
    let hours = (secs as f64 / 3600.0 * 10.0).round() / 10.0;
    if secs <= 0 {
        SigningStatus::Expired {
            expires_at: expires,
        }
    } else if secs <= warn_hours as i64 * 3600 {
        SigningStatus::ExpiringSoon {
            remaining_hours: hours,
            expires_at: expires,
        }
    } else {
        SigningStatus::Valid {
            remaining_hours: hours,
            expires_at: expires,
        }
    }
}

/// `2026-12-14 10:00 UTC`.
pub fn fmt_utc(t: &DateTime<Utc>) -> String {
    t.format("%Y-%m-%d %H:%M UTC").to_string()
}

// ---------------------------------------------------------------------------------------------
// Supervision state.

/// Exponential restart backoff: 2 s, 4 s, 8 s ... capped at 60 s.
#[derive(Debug, Clone, Default)]
pub struct Backoff {
    failures: u32,
    until: Option<Instant>,
}

impl Backoff {
    pub fn delay(failures: u32) -> Duration {
        if failures == 0 {
            return Duration::ZERO;
        }
        let factor = 1u64 << failures.saturating_sub(1).min(10);
        BACKOFF_MIN.saturating_mul(factor as u32).min(BACKOFF_MAX)
    }

    /// Time left before the next attempt, if any.
    pub fn waiting(&self, now: Instant) -> Option<Duration> {
        self.until
            .and_then(|u| u.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }

    /// Records a failure; returns the wait before the next attempt.
    pub fn fail(&mut self, now: Instant) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let d = Self::delay(self.failures);
        self.until = Some(now + d);
        d
    }

    pub fn reset(&mut self) {
        self.failures = 0;
        self.until = None;
    }
}

/// Phones paused because WDA's signature expired (`<data_dir>/ios/paused.json`). A pause
/// clears itself as soon as a fresh, unexpired profile is seen.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PauseEntry {
    pub udid: String,
    pub reason: String,
    /// Expiry that caused the pause (`fmt_utc`).
    pub expires_at: String,
    pub since_ts: u64,
    /// The `needs-human` issue opened for this pause, once one is.
    #[serde(default)]
    pub issue: Option<u64>,
    #[serde(default)]
    pub issue_url: Option<String>,
    #[serde(default)]
    pub repo: Option<String>,
}

pub struct PauseStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl PauseStore {
    pub fn new(ios_dir: &Path) -> Self {
        PauseStore {
            path: ios_dir.join("paused.json"),
            lock: Mutex::new(()),
        }
    }

    pub fn load(&self) -> BTreeMap<String, PauseEntry> {
        fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, all: &BTreeMap<String, PauseEntry>) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(all).map_err(|e| e.to_string())?;
        write_atomic(&self.path, &bytes)
            .map_err(|e| format!("cannot write {}: {e}", self.path.display()))
    }

    pub fn get(&self, udid: &str) -> Option<PauseEntry> {
        self.load().remove(udid)
    }

    /// Pauses a phone. Returns true when this is a new pause (or a pause for a newer expiry);
    /// an existing pause for the same expiry is left as it is (with its issue).
    pub fn pause(&self, udid: &str, reason: &str, expires_at: &str) -> Result<bool, String> {
        let _g = self.lock.lock().map_err(|_| "pause lock poisoned")?;
        let mut all = self.load();
        if all.get(udid).is_some_and(|e| e.expires_at == expires_at) {
            return Ok(false);
        }
        all.insert(
            udid.to_string(),
            PauseEntry {
                udid: udid.to_string(),
                reason: reason.to_string(),
                expires_at: expires_at.to_string(),
                since_ts: now_ms(),
                issue: None,
                issue_url: None,
                repo: None,
            },
        );
        self.save(&all)?;
        Ok(true)
    }

    /// Clears a pause; returns it if there was one.
    pub fn clear(&self, udid: &str) -> Result<Option<PauseEntry>, String> {
        let _g = self.lock.lock().map_err(|_| "pause lock poisoned")?;
        let mut all = self.load();
        let old = all.remove(udid);
        if old.is_some() {
            self.save(&all)?;
        }
        Ok(old)
    }

    pub fn set_issue(&self, udid: &str, repo: &str, issue: u64, url: &str) -> Result<(), String> {
        let _g = self.lock.lock().map_err(|_| "pause lock poisoned")?;
        let mut all = self.load();
        if let Some(e) = all.get_mut(udid) {
            e.issue = Some(issue);
            e.issue_url = Some(url.to_string());
            e.repo = Some(repo.to_string());
            self.save(&all)?;
        }
        Ok(())
    }
}

/// Polling limits. Production waits as long as go-ios does; tests shrink them.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub tunnel_ready: Duration,
    pub wda_ready: Duration,
    pub poll: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            tunnel_ready: Duration::from_secs(30),
            wda_ready: Duration::from_secs(120),
            poll: Duration::from_millis(500),
        }
    }
}

/// Per-iPhone children and their restart state.
struct Session {
    udid: String,
    wda_port: u16,
    tunnel_port: u16,
    tunnel: Option<Box<dyn Supervised>>,
    tunnel_backoff: Backoff,
    /// The agent's userspace listener ports are nearly used up; restart it before the next run.
    tunnel_restart_due: bool,
    wda: Option<Box<dyn Supervised>>,
    wda_backoff: Backoff,
}

impl Session {
    fn stop(&mut self) {
        if let Some(mut w) = self.wda.take() {
            w.stop();
        }
        if let Some(mut t) = self.tunnel.take() {
            t.stop();
        }
    }
}

/// `ios doctor` result levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Pass,
    Warn,
    Fail,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Pass => "PASS",
            Level::Warn => "WARN",
            Level::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorLine {
    pub device: Option<String>,
    pub check: &'static str,
    pub level: Level,
    pub detail: String,
}

// ---------------------------------------------------------------------------------------------
// The host: everything the manager does with iPhones.

pub struct IosHost {
    cfg: IosConfig,
    ios_dir: PathBuf,
    ddi_dir: PathBuf,
    tool: Box<dyn IosTool>,
    provision: Option<Box<dyn ProvisionTool>>,
    http: Box<dyn LocalHttp>,
    pub pauses: PauseStore,
    timing: Timing,
    sessions: Mutex<HashMap<String, Arc<Mutex<Session>>>>,
    /// Port slot per UDID (index = slot).
    slots: Mutex<Vec<String>>,
    tool_checked: Mutex<Option<Result<(), String>>>,
}

impl IosHost {
    pub fn new(
        cfg: &Config,
        tool: Box<dyn IosTool>,
        provision: Option<Box<dyn ProvisionTool>>,
        http: Box<dyn LocalHttp>,
    ) -> Self {
        let ios_dir = cfg.data_dir().join("ios");
        IosHost {
            cfg: cfg.ios.clone(),
            ddi_dir: cfg.ios_ddi_dir(),
            pauses: PauseStore::new(&ios_dir),
            ios_dir,
            tool,
            provision,
            http,
            timing: Timing::default(),
            sessions: Mutex::new(HashMap::new()),
            slots: Mutex::new(Vec::new()),
            tool_checked: Mutex::new(None),
        }
    }

    /// The real tools from `manager.json`.
    pub fn from_config(cfg: &Config) -> Self {
        let ios_dir = cfg.data_dir().join("ios");
        let tool = GoIosExe::new(resolve_program(&cfg.ios.tool_path), ios_dir.join("work"));
        let provision = cfg.ios.provision_tool_path.as_deref().map(|p| {
            Box::new(Pymobiledevice3Exe::new(resolve_program(p))) as Box<dyn ProvisionTool>
        });
        Self::new(cfg, Box::new(tool), provision, Box::new(UreqHttp::new()))
    }

    #[cfg(test)]
    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }

    pub fn config(&self) -> &IosConfig {
        &self.cfg
    }

    /// `ios.exe` for bots' `--ios-tool` (none with test fakes).
    pub fn tool_exe(&self) -> Option<PathBuf> {
        self.tool.exe().map(Path::to_path_buf)
    }

    fn ios(&self, args: &[String], timeout: Duration) -> Result<CmdOutput, String> {
        self.tool.run(args, timeout).map_err(|e| {
            format!(
                "cannot run go-ios ({}): {e}",
                self.tool
                    .exe()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "ios".into())
            )
        })
    }

    /// `ios version` must report exactly the pinned version (checked once per process).
    pub fn check_tool(&self) -> Result<(), String> {
        if let Ok(guard) = self.tool_checked.lock() {
            if let Some(r) = guard.as_ref() {
                return r.clone();
            }
        }
        let r = self
            .ios(&["version".into()], QUERY_TIMEOUT)
            .and_then(|out| {
                let v = json_docs(&out.stdout)
                    .into_iter()
                    .find_map(|v| v.get("version").and_then(Value::as_str).map(str::to_string));
                match v {
                    Some(v) if v == GO_IOS_VERSION => Ok(()),
                    Some(v) => Err(format!(
                        "go-ios {v} is not the pinned {GO_IOS_VERSION} (protocols/ios-host.md §1)"
                    )),
                    None => Err(format!(
                        "ios version printed no version ({})",
                        last_line(&out.stdout)
                    )),
                }
            });
        if let Ok(mut guard) = self.tool_checked.lock() {
            *guard = Some(r.clone());
        }
        r
    }

    /// `ios list`, then a lockdown probe per device (never `ios list --details`, which fails
    /// as a whole on one unpaired phone).
    pub fn discover(&self) -> Result<Vec<IosDevice>, String> {
        self.check_tool()?;
        let out = self.ios(&["list".into()], QUERY_TIMEOUT)?;
        if !out.success() {
            return Err(format!("ios list failed: {}", last_line(&out.stderr)));
        }
        let udids = parse_device_list(&out.stdout)?;
        Ok(udids.iter().map(|u| self.probe(u)).collect())
    }

    /// Pairing and trust probe: `ios lockdown get --udid=U`.
    pub fn probe(&self, udid: &str) -> IosDevice {
        let failed = |e: String| IosDevice {
            udid: udid.to_string(),
            error: Some(e),
            ..IosDevice::default()
        };
        match self.ios(
            &["lockdown".into(), "get".into(), udid_arg(udid)],
            QUERY_TIMEOUT,
        ) {
            Ok(out) if out.success() => parse_lockdown(udid, &out.stdout).unwrap_or_else(failed),
            Ok(out) => failed(format!(
                "not paired or not trusted (unlock the iPhone and tap Trust): {}",
                last_line(&out.stderr)
            )),
            Err(e) => failed(e),
        }
    }

    pub fn developer_mode(&self, udid: &str) -> Result<bool, String> {
        let out = self.ios(
            &["devmode".into(), "get".into(), udid_arg(udid)],
            QUERY_TIMEOUT,
        )?;
        parse_devmode(&out.stdout).ok_or_else(|| {
            format!(
                "devmode get: unexpected output {:?}",
                last_line(&out.stdout)
            )
        })
    }

    pub fn apps(&self, udid: &str) -> Result<Vec<AppInfo>, String> {
        let out = self.ios(&["apps".into(), udid_arg(udid)], QUERY_TIMEOUT)?;
        if !out.success() {
            return Err(format!("ios apps failed: {}", last_line(&out.stderr)));
        }
        parse_apps(&out.stdout)
    }

    /// WDA's signing state through `provision list` (when configured).
    pub fn signing(&self, udid: &str, runner: &str) -> SigningStatus {
        let Some(tool) = &self.provision else {
            return SigningStatus::Unavailable(
                "expiry not monitored (ios.provision_tool_path is not set)".into(),
            );
        };
        let profiles = match tool.list(udid).and_then(|s| parse_profiles(&s)) {
            Ok(p) => p,
            Err(e) => return SigningStatus::Unavailable(e),
        };
        match runner_expiry(&profiles, udid, runner) {
            Some(exp) => classify_expiry(exp, Utc::now(), self.cfg.expiry_warn_hours),
            None => SigningStatus::Expired {
                expires_at: DateTime::<Utc>::UNIX_EPOCH,
            },
        }
    }

    pub fn ddi_state(&self, udid: &str) -> DdiState {
        match self.ios(
            &["image".into(), "list".into(), udid_arg(udid)],
            QUERY_TIMEOUT,
        ) {
            Ok(out) => parse_image_list(&out.stderr),
            Err(e) => DdiState::Unknown(e),
        }
    }

    /// Mounts the developer disk image when needed (it unmounts on every reboot). `image auto`
    /// can exit 0 on failure, so the result is always confirmed with `image list`.
    pub fn ensure_ddi(&self, udid: &str) -> Result<(), String> {
        if self.ddi_state(udid) == DdiState::Mounted {
            return Ok(());
        }
        let _ = fs::create_dir_all(&self.ddi_dir);
        let out = self.ios(
            &[
                "image".into(),
                "auto".into(),
                udid_arg(udid),
                format!("--basedir={}", self.ddi_dir.display()),
            ],
            DDI_TIMEOUT,
        )?;
        let text = format!("{}\n{}", out.stdout, out.stderr);
        if text.contains("x509") {
            return Err(APPLE_ROOT_HINT.to_string());
        }
        match self.ddi_state(udid) {
            DdiState::Mounted => Ok(()),
            other => Err(format!(
                "developer disk image not mounted after image auto ({other:?}): {}",
                last_line(&out.stderr)
            )),
        }
    }

    /// The device's session, allocating its port slot on first use.
    fn session(&self, udid: &str) -> Result<Arc<Mutex<Session>>, String> {
        let mut sessions = self.sessions.lock().map_err(|_| "ios sessions poisoned")?;
        if let Some(s) = sessions.get(udid) {
            return Ok(s.clone());
        }
        let slot = {
            let mut slots = self.slots.lock().map_err(|_| "ios slots poisoned")?;
            match slots.iter().position(|u| u == udid) {
                Some(i) => i,
                None if slots.len() < self.cfg.device_slots() => {
                    slots.push(udid.to_string());
                    slots.len() - 1
                }
                None => {
                    return Err(format!(
                        "no free port slot for {udid}: widen ios.wda_port_range / \
                         ios.tunnel_port_range ({} iPhones fit)",
                        self.cfg.device_slots()
                    ))
                }
            }
        };
        let s = Arc::new(Mutex::new(Session {
            udid: udid.to_string(),
            wda_port: self.cfg.wda_port_range[0] + slot as u16,
            tunnel_port: self.cfg.tunnel_port_range[0] + TUNNEL_BLOCK * slot as u16,
            tunnel: None,
            tunnel_backoff: Backoff::default(),
            tunnel_restart_due: false,
            wda: None,
            wda_backoff: Backoff::default(),
        }));
        sessions.insert(udid.to_string(), s.clone());
        Ok(s)
    }

    /// `(wda host port, tunnel info port)` of a device.
    #[cfg(test)]
    pub fn ports(&self, udid: &str) -> Result<(u16, u16), String> {
        let s = self.session(udid)?;
        let s = s.lock().map_err(|_| "ios session poisoned")?;
        Ok((s.wda_port, s.tunnel_port))
    }

    fn log_path(&self, what: &str, udid: &str) -> PathBuf {
        self.ios_dir
            .join("logs")
            .join(format!("{what}-{}.log", crate::util::safe_component(udid)))
    }

    /// The agent's API: `/health`, `/ready`, then `/tunnel/<udid>` (200 with the tunnel).
    fn tunnel_status(&self, port: u16, udid: &str) -> Result<Value, String> {
        let base = format!("http://127.0.0.1:{port}");
        for path in ["/health", "/ready"] {
            match self.http.get(&format!("{base}{path}"), HTTP_TIMEOUT)? {
                (200, _) => {}
                (code, _) => return Err(format!("tunnel agent {path}: HTTP {code}")),
            }
        }
        match self
            .http
            .get(&format!("{base}/tunnel/{udid}"), HTTP_TIMEOUT)?
        {
            (200, body) => serde_json::from_str(&body)
                .map_err(|e| format!("tunnel agent /tunnel/{udid}: bad JSON: {e}")),
            (code, _) => Err(format!(
                "tunnel agent has no tunnel for {udid} (HTTP {code})"
            )),
        }
    }

    /// Starts (or restarts) the per-device userspace tunnel agent until `/tunnel/<udid>` is up.
    fn ensure_tunnel(&self, s: &mut Session) -> Result<(), String> {
        if s.tunnel_restart_due {
            log!(
                "ios",
                "{}: restarting the tunnel agent (port block nearly used)",
                s.udid
            );
            if let Some(mut t) = s.tunnel.take() {
                t.stop();
            }
            s.tunnel_restart_due = false;
        }
        let alive = s.tunnel.as_mut().is_some_and(|t| t.is_running());
        if alive && self.tunnel_status(s.tunnel_port, &s.udid).is_ok() {
            return Ok(());
        }
        if let Some(wait) = s.tunnel_backoff.waiting(Instant::now()) {
            return Err(format!(
                "tunnel agent for {} is backing off ({}s left)",
                s.udid,
                wait.as_secs().max(1)
            ));
        }
        if let Some(mut t) = s.tunnel.take() {
            t.stop();
        }
        let pair_dir = self.ios_dir.join("pair");
        let _ = fs::create_dir_all(&pair_dir);
        let args = vec![
            "tunnel".to_string(),
            "start".into(),
            "--userspace".into(),
            udid_arg(&s.udid),
            format!("--tunnel-info-port={}", s.tunnel_port),
            format!("--pair-record-path={}", pair_dir.display()),
        ];
        let result = self
            .tool
            .spawn(&args, &self.log_path("tunnel", &s.udid))
            .map_err(|e| format!("cannot start the tunnel agent: {e}"))
            .and_then(|mut child| {
                let deadline = Instant::now() + self.timing.tunnel_ready;
                loop {
                    match self.tunnel_status(s.tunnel_port, &s.udid) {
                        Ok(t) => return Ok((child, t)),
                        Err(e) if Instant::now() >= deadline || !child.is_running() => {
                            child.stop();
                            return Err(format!("tunnel for {} not up: {e}", s.udid));
                        }
                        Err(_) => std::thread::sleep(self.timing.poll),
                    }
                }
            });
        match result {
            Ok((child, tunnel)) => {
                s.tunnel = Some(child);
                s.tunnel_backoff.reset();
                // Each tunnel creation takes the next port of the block (protocols/ios-host.md
                // §4.4); restart the agent before the block runs out.
                let used = tunnel
                    .get("userspaceTunPort")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if used >= u64::from(s.tunnel_port) + u64::from(TUNNEL_BLOCK) - 2 {
                    s.tunnel_restart_due = true;
                }
                Ok(())
            }
            Err(e) => {
                let wait = s.tunnel_backoff.fail(Instant::now());
                Err(format!("{e} (next try in {}s)", wait.as_secs()))
            }
        }
    }

    /// `GET /status`: HTTP 200 and `value.ready == true`.
    fn wda_status(&self, url: &str) -> Result<(), String> {
        match self.http.get(&format!("{url}/status"), HTTP_TIMEOUT)? {
            (200, body) => {
                let ready = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|v| v.pointer("/value/ready").and_then(Value::as_bool));
                if ready == Some(true) {
                    Ok(())
                } else {
                    Err("WDA /status is not ready".into())
                }
            }
            (code, _) => Err(format!("WDA /status: HTTP {code}")),
        }
    }

    fn launch_runner(&self, s: &mut Session, runner: &str) -> Result<(), String> {
        if let Some(mut w) = s.wda.take() {
            w.stop();
        }
        let args = vec![
            "ui".to_string(),
            "run".into(),
            "wda".into(),
            udid_arg(&s.udid),
            format!("--tunnel-info-port={}", s.tunnel_port),
            format!("--bundleid={runner}"),
            format!("--host-port={}", s.wda_port),
        ];
        let child = self
            .tool
            .spawn(&args, &self.log_path("wda", &s.udid))
            .map_err(|e| format!("cannot start the WDA runner: {e}"))?;
        s.wda = Some(child);
        Ok(())
    }

    fn wait_wda(&self, s: &mut Session, url: &str) -> Result<(), String> {
        let deadline = Instant::now() + self.timing.wda_ready;
        loop {
            match self.wda_status(url) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    let alive = s.wda.as_mut().is_some_and(|w| w.is_running());
                    if !alive {
                        return Err(format!("the WDA runner exited ({e})"));
                    }
                    if Instant::now() >= deadline {
                        return Err(e);
                    }
                    std::thread::sleep(self.timing.poll);
                }
            }
        }
    }

    /// Makes WDA answer on `http://127.0.0.1:<port>` for this phone: tunnel agent, DDI, then the
    /// runner (`ios ui run wda`, which also forwards the port). When `/status` fails, the runner
    /// is relaunched once and checked again (a SideStore refresh may have replaced the app)
    /// before this counts as a device failure.
    pub fn ensure_wda(&self, udid: &str, runner: &str) -> Result<String, String> {
        let session = self.session(udid)?;
        let mut guard = session.lock().map_err(|_| "ios session poisoned")?;
        let s = &mut *guard;
        let url = format!("http://127.0.0.1:{}", s.wda_port);
        let alive = s.wda.as_mut().is_some_and(|w| w.is_running());
        if alive && self.wda_status(&url).is_ok() {
            return Ok(url);
        }
        if let Some(wait) = s.wda_backoff.waiting(Instant::now()) {
            return Err(format!(
                "WDA on {udid} is backing off after a failed start ({}s left)",
                wait.as_secs().max(1)
            ));
        }
        self.ensure_tunnel(s)?;
        self.ensure_ddi(udid)?;
        if !alive {
            self.launch_runner(s, runner)?;
            if self.wait_wda(s, &url).is_ok() {
                s.wda_backoff.reset();
                return Ok(url);
            }
        }
        log!(
            "ios",
            "{udid}: WDA /status failed; relaunching the runner once (a SideStore refresh may \
             have replaced it)"
        );
        self.launch_runner(s, runner)?;
        match self.wait_wda(s, &url) {
            Ok(()) => {
                s.wda_backoff.reset();
                Ok(url)
            }
            Err(e) => {
                if let Some(mut w) = s.wda.take() {
                    w.stop();
                }
                let wait = s.wda_backoff.fail(Instant::now());
                Err(format!(
                    "WDA not ready on {udid} after one relaunch: {e} (next try in {}s)",
                    wait.as_secs()
                ))
            }
        }
    }

    /// Stops a phone's runner and tunnel agent (USB disconnect, doctor cleanup).
    pub fn stop_device(&self, udid: &str) {
        let s = self.sessions.lock().ok().and_then(|mut m| m.remove(udid));
        if let Some(s) = s {
            if let Ok(mut s) = s.lock() {
                s.stop();
            }
        }
    }

    pub fn stop_all(&self) {
        let all: Vec<Arc<Mutex<Session>>> = self
            .sessions
            .lock()
            .map(|mut m| m.drain().map(|(_, s)| s).collect())
            .unwrap_or_default();
        for s in all {
            if let Ok(mut s) = s.lock() {
                s.stop();
            }
        }
    }

    /// `bot-manager ios doctor`: the recovery ladder of `protocols/ios-host.md` §5, one line per
    /// check. Children it starts are stopped at the end.
    pub fn doctor(&self, only: Option<&str>) -> Vec<DoctorLine> {
        let mut out = Vec::new();
        let mut line = |device: Option<&str>, check: &'static str, level: Level, detail: String| {
            out.push(DoctorLine {
                device: device.map(str::to_string),
                check,
                level,
                detail,
            })
        };
        if !self.cfg.enabled {
            line(
                None,
                "config",
                Level::Warn,
                "ios.enabled is false: the manager will not run bots on iPhones".into(),
            );
        }
        match self.check_tool() {
            Ok(()) => line(
                None,
                "go-ios",
                Level::Pass,
                format!("ios version {GO_IOS_VERSION}"),
            ),
            Err(e) => {
                line(None, "go-ios", Level::Fail, e);
                return out;
            }
        }
        if self.tool.usbmuxd_reachable() {
            line(
                None,
                "usbmuxd",
                Level::Pass,
                format!("listening on {USBMUXD_ADDR}"),
            );
        } else {
            line(
                None,
                "usbmuxd",
                Level::Fail,
                format!(
                    "nothing on {USBMUXD_ADDR}: install iTunes or Apple Devices and start Apple \
                     Mobile Device Service (admin, docs/ios-setup.md step 1)"
                ),
            );
            return out;
        }
        let devices = match self.discover() {
            Ok(d) => d,
            Err(e) => {
                line(None, "devices", Level::Fail, e);
                return out;
            }
        };
        let devices: Vec<IosDevice> = devices
            .into_iter()
            .filter(|d| only.is_none_or(|o| o == d.udid))
            .collect();
        if devices.is_empty() {
            let (level, detail) = match only {
                Some(o) => (Level::Fail, format!("{o} is not connected")),
                None => (Level::Warn, "no iPhone connected over USB".to_string()),
            };
            line(None, "devices", level, detail);
            return out;
        }
        line(
            None,
            "devices",
            Level::Pass,
            format!("{} iPhone(s) connected", devices.len()),
        );
        for d in &devices {
            let u = Some(d.udid.as_str());
            if !d.paired {
                line(
                    u,
                    "pairing",
                    Level::Fail,
                    d.error.clone().unwrap_or_default(),
                );
                continue;
            }
            match d.version() {
                Some(v) => match check_ios_version(v) {
                    VersionCheck::Verified => line(
                        u,
                        "pairing",
                        Level::Pass,
                        format!("{} (verified ceiling {})", d.describe(), ceiling_label()),
                    ),
                    VersionCheck::AboveCeiling => line(
                        u,
                        "pairing",
                        Level::Warn,
                        format!(
                            "{}: {}",
                            d.describe(),
                            version_warning(v).unwrap_or_default()
                        ),
                    ),
                    VersionCheck::TooOld => {
                        line(
                            u,
                            "pairing",
                            Level::Fail,
                            format!(
                                "{}: {}",
                                d.describe(),
                                version_warning(v).unwrap_or_default()
                            ),
                        );
                        continue;
                    }
                },
                None => line(
                    u,
                    "pairing",
                    Level::Warn,
                    format!("{}: ProductVersion unreadable", d.describe()),
                ),
            }
            match self.developer_mode(&d.udid) {
                Ok(true) => line(u, "developer mode", Level::Pass, "on".into()),
                Ok(false) => line(
                    u,
                    "developer mode",
                    Level::Fail,
                    "off: Settings > Privacy & Security > Developer Mode, then restart".into(),
                ),
                Err(e) => line(u, "developer mode", Level::Fail, e),
            }
            match self.ensure_ddi(&d.udid) {
                Ok(()) => line(
                    u,
                    "disk image",
                    Level::Pass,
                    "developer disk image mounted".into(),
                ),
                Err(e) => line(u, "disk image", Level::Fail, e),
            }
            let tunnel = self.session(&d.udid).and_then(|s| {
                let mut s = s.lock().map_err(|_| "ios session poisoned".to_string())?;
                self.ensure_tunnel(&mut s)?;
                Ok(s.tunnel_port)
            });
            match tunnel {
                Ok(p) => line(
                    u,
                    "tunnel",
                    Level::Pass,
                    format!("userspace agent on 127.0.0.1:{p}: /health, /ready, /tunnel ok"),
                ),
                Err(e) => line(u, "tunnel", Level::Fail, e),
            }
            let runner = self
                .apps(&d.udid)
                .and_then(|apps| find_runner(&apps, &self.cfg.preferred_runner_ids()));
            let runner = match runner {
                Ok(r) => {
                    let note = if self.cfg.preferred_runner_ids().contains(&r) {
                        String::new()
                    } else {
                        format!(" (set ios.wda_bundle_id or ios.wda_bundle_suffix to match {r})")
                    };
                    line(u, "WDA installed", Level::Pass, format!("{r}{note}"));
                    r
                }
                Err(e) => {
                    line(u, "WDA installed", Level::Fail, e);
                    continue;
                }
            };
            let expired = match self.signing(&d.udid, &runner) {
                SigningStatus::Valid {
                    remaining_hours,
                    expires_at,
                } => {
                    line(
                        u,
                        "WDA signing",
                        Level::Pass,
                        format!(
                            "expires {} ({remaining_hours} h left)",
                            fmt_utc(&expires_at)
                        ),
                    );
                    false
                }
                SigningStatus::ExpiringSoon {
                    remaining_hours,
                    expires_at,
                } => {
                    line(
                        u,
                        "WDA signing",
                        Level::Warn,
                        format!(
                            "expires {} ({remaining_hours} h left): SideStore's refresh was \
                             missed; run Refresh All Apps on the iPhone",
                            fmt_utc(&expires_at)
                        ),
                    );
                    false
                }
                SigningStatus::Expired { expires_at } => {
                    line(u, "WDA signing", Level::Fail, expired_text(&expires_at));
                    true
                }
                SigningStatus::Unavailable(e) => {
                    line(u, "WDA signing", Level::Warn, e);
                    false
                }
            };
            if expired {
                continue;
            }
            match self.ensure_wda(&d.udid, &runner) {
                Ok(url) => line(u, "WDA status", Level::Pass, format!("{url}/status ready")),
                Err(e) => line(u, "WDA status", Level::Fail, e),
            }
        }
        self.stop_all();
        out
    }
}

impl Drop for IosHost {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn udid_arg(udid: &str) -> String {
    format!("--udid={udid}")
}

/// What an expired (or missing) profile means for the user.
pub fn expired_text(expires_at: &DateTime<Utc>) -> String {
    if *expires_at == DateTime::<Utc>::UNIX_EPOCH {
        "no valid provisioning profile for the WDA runner: refresh WDA in SideStore (Refresh All \
         Apps) or reinstall it"
            .into()
    } else {
        format!(
            "WDA signing expired {}: SideStore's daily refresh was missed; open SideStore on the \
             iPhone and run Refresh All Apps",
            fmt_utc(expires_at)
        )
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// A supervised child that runs until stopped.
    pub struct FakeProc {
        pub running: Arc<AtomicBool>,
    }

    impl Supervised for FakeProc {
        fn is_running(&mut self) -> bool {
            self.running.load(Ordering::SeqCst)
        }
        fn stop(&mut self) {
            self.running.store(false, Ordering::SeqCst);
        }
    }

    /// Scripted go-ios: the first rule whose key is a substring of the joined args answers
    /// (`status`, stdout, stderr). Spawns are recorded and stay "running" until stopped.
    pub struct FakeIosTool {
        pub rules: Mutex<Vec<(String, CmdOutput)>>,
        pub calls: Mutex<Vec<String>>,
        pub spawns: Mutex<Vec<String>>,
        pub procs: Mutex<Vec<Arc<AtomicBool>>>,
        pub usbmuxd: AtomicBool,
        pub spawn_count: AtomicUsize,
    }

    pub fn out(status: i32, stdout: &str, stderr: &str) -> CmdOutput {
        CmdOutput {
            status: Some(status),
            stdout: stdout.into(),
            stderr: stderr.into(),
            timed_out: false,
        }
    }

    pub const IMAGE_MOUNTED: &str =
        r#"{"time":"t","level":"INFO","msg":"image signature","signature":"abcd"}"#;
    pub const IMAGE_NONE: &str = r#"{"time":"t","level":"INFO","msg":"none"}"#;

    impl FakeIosTool {
        pub fn new(rules: Vec<(&str, CmdOutput)>) -> Self {
            FakeIosTool {
                rules: Mutex::new(rules.into_iter().map(|(k, o)| (k.to_string(), o)).collect()),
                calls: Mutex::new(Vec::new()),
                spawns: Mutex::new(Vec::new()),
                procs: Mutex::new(Vec::new()),
                usbmuxd: AtomicBool::new(true),
                spawn_count: AtomicUsize::new(0),
            }
        }

        /// One healthy iPhone 16e (`udid`) on `ios_version`, with the game and a SideStore-signed
        /// runner installed.
        pub fn iphone(udid: &str, ios_version: &str) -> Self {
            let lockdown = format!(
                r#"{{"DeviceName":"Bot 16e","ProductVersion":"{ios_version}","ProductType":"iPhone17,5","UniqueDeviceID":"{udid}","ActivationState":"Activated"}}"#
            );
            let apps = r#"[{"CFBundleIdentifier":"com.example.game","CFBundleVersion":"412","CFBundleShortVersionString":"4.1"},
                {"CFBundleIdentifier":"com.facebook.WebDriverAgentRunner.xctrunner.AB12CD34EF","CFBundleVersion":"1"}]"#
                .replace('\n', "");
            Self::new(vec![
                ("version", out(0, r#"{"version":"1.3.2"}"#, "")),
                ("image list", out(0, "", IMAGE_MOUNTED)),
                ("image auto", out(0, "", "")),
                (
                    "list",
                    out(
                        0,
                        &format!(r#"{{"deviceList":["{udid}"]}}"#),
                        "WARN agent is not running\n",
                    ),
                ),
                ("lockdown get", out(0, &lockdown, "")),
                (
                    "devmode get",
                    out(0, r#"{"DeveloperModeEnabled":true}"#, ""),
                ),
                ("apps", out(0, &format!("noise line\n{apps}\n"), "")),
            ])
        }

        pub fn set(&self, key: &str, o: CmdOutput) {
            let mut r = self.rules.lock().expect("lock");
            r.retain(|(k, _)| k != key);
            r.insert(0, (key.to_string(), o));
        }

        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().expect("lock").clone()
        }

        pub fn spawned(&self) -> Vec<String> {
            self.spawns.lock().expect("lock").clone()
        }

        pub fn running(&self) -> usize {
            self.procs
                .lock()
                .expect("lock")
                .iter()
                .filter(|p| p.load(Ordering::SeqCst))
                .count()
        }
    }

    impl IosTool for FakeIosTool {
        fn run(&self, args: &[String], _timeout: Duration) -> io::Result<CmdOutput> {
            let joined = args.join(" ");
            self.calls.lock().expect("lock").push(joined.clone());
            Ok(self
                .rules
                .lock()
                .expect("lock")
                .iter()
                .find(|(k, _)| joined.starts_with(k.as_str()) || joined.contains(k.as_str()))
                .map(|(_, o)| o.clone())
                .unwrap_or_else(|| out(1, "", "not scripted")))
        }
        fn spawn(&self, args: &[String], _log: &Path) -> io::Result<Box<dyn Supervised>> {
            self.spawns.lock().expect("lock").push(args.join(" "));
            self.spawn_count.fetch_add(1, Ordering::SeqCst);
            let running = Arc::new(AtomicBool::new(true));
            self.procs.lock().expect("lock").push(running.clone());
            Ok(Box::new(FakeProc { running }))
        }
        fn exe(&self) -> Option<&Path> {
            None
        }
        fn usbmuxd_reachable(&self) -> bool {
            self.usbmuxd.load(Ordering::SeqCst)
        }
    }

    /// Lets a test keep scripting the tool after the host took it.
    impl IosTool for Arc<FakeIosTool> {
        fn run(&self, args: &[String], t: Duration) -> io::Result<CmdOutput> {
            self.as_ref().run(args, t)
        }
        fn spawn(&self, args: &[String], log: &Path) -> io::Result<Box<dyn Supervised>> {
            self.as_ref().spawn(args, log)
        }
        fn exe(&self) -> Option<&Path> {
            None
        }
        fn usbmuxd_reachable(&self) -> bool {
            self.as_ref().usbmuxd_reachable()
        }
    }

    pub struct FakeProvision(pub Mutex<Result<String, String>>);

    impl FakeProvision {
        pub fn new(json: &str) -> Self {
            FakeProvision(Mutex::new(Ok(json.to_string())))
        }
    }

    impl ProvisionTool for FakeProvision {
        fn list(&self, _udid: &str) -> Result<String, String> {
            self.0.lock().expect("lock").clone()
        }
    }

    impl ProvisionTool for Arc<FakeProvision> {
        fn list(&self, udid: &str) -> Result<String, String> {
            self.as_ref().list(udid)
        }
    }

    pub type HttpHandler = Box<dyn Fn(&str, usize) -> Result<(u16, String), String> + Send + Sync>;

    /// Scripted loopback HTTP: `handler(url, nth call for that path)`.
    pub struct FakeHttp {
        pub handler: HttpHandler,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakeHttp {
        pub fn new(handler: HttpHandler) -> Self {
            FakeHttp {
                handler,
                calls: Mutex::new(Vec::new()),
            }
        }

        /// Tunnel agent and WDA both healthy.
        pub fn healthy() -> Self {
            Self::new(Box::new(|url, _| Ok(healthy_answer(url))))
        }
    }

    pub fn healthy_answer(url: &str) -> (u16, String) {
        if url.ends_with("/status") {
            (
                200,
                r#"{"value":{"ready":true,"state":"success"},"sessionId":null}"#.into(),
            )
        } else if url.contains("/tunnel/") {
            let port: u64 = url
                .trim_start_matches("http://127.0.0.1:")
                .split('/')
                .next()
                .and_then(|p| p.parse().ok())
                .unwrap_or(0);
            (
                200,
                format!(
                    r#"{{"address":"fd00::1","rsdPort":58783,"udid":"U","userspaceTun":true,"userspaceTunPort":{}}}"#,
                    port + 1
                ),
            )
        } else {
            (200, String::new())
        }
    }

    impl LocalHttp for FakeHttp {
        fn get(&self, url: &str, _timeout: Duration) -> Result<(u16, String), String> {
            let n = {
                let mut c = self.calls.lock().expect("lock");
                c.push(url.to_string());
                c.iter().filter(|x| *x == url).count()
            };
            (self.handler)(url, n)
        }
    }

    impl LocalHttp for Arc<FakeHttp> {
        fn get(&self, url: &str, t: Duration) -> Result<(u16, String), String> {
            self.as_ref().get(url, t)
        }
    }

    pub fn fast() -> Timing {
        Timing {
            tunnel_ready: Duration::from_millis(150),
            wda_ready: Duration::from_millis(120),
            poll: Duration::from_millis(5),
        }
    }

    /// Profiles as `pymobiledevice3 provision list` prints them, one per (expiry, uuid, app id).
    pub fn profiles_json(udid: &str, entries: &[(&str, &str, &str)]) -> String {
        let items: Vec<Value> = entries
            .iter()
            .map(|(exp, uuid, app_id)| {
                serde_json::json!({
                    "UUID": uuid, "Name": "SideStore", "AppIDName": "WDA",
                    "TeamIdentifier": ["AB12CD34EF"], "TimeToLive": 7,
                    "CreationDate": "2026-12-01T00:00:00", "ExpirationDate": exp,
                    "ProvisionedDevices": [udid, "00008000-0000000000000000"],
                    "Entitlements": {"application-identifier": app_id, "get-task-allow": true},
                    "DeveloperCertificates": [{"$hex": "3082"}]
                })
            })
            .collect();
        serde_json::to_string_pretty(&items).expect("json")
    }
}

#[cfg(test)]
mod tests {
    use super::fake::*;
    use super::*;
    use crate::util::testutil::TempDir;
    use chrono::TimeZone;
    use std::sync::atomic::Ordering;

    const UDID: &str = "00008140-001A2B3C4D5E6F70";
    const RUNNER: &str = "com.facebook.WebDriverAgentRunner.xctrunner.AB12CD34EF";

    fn cfg(t: &TempDir, ios: &str) -> Config {
        let mut c = Config::parse(&format!(
            r#"{{"bots":[{{"name":"a","repo":"o/a"}}],"ios":{ios}}}"#
        ))
        .expect("cfg");
        c.data_dir = Some(t.path().join("data"));
        c
    }

    fn host(
        t: &TempDir,
        tool: Arc<FakeIosTool>,
        provision: Option<Arc<FakeProvision>>,
        http: Arc<FakeHttp>,
    ) -> IosHost {
        IosHost::new(
            &cfg(
                t,
                r#"{"enabled":true,"wda_port_range":[8100,8101],"tunnel_port_range":[61100,61131]}"#,
            ),
            Box::new(tool),
            provision.map(|p| Box::new(p) as Box<dyn ProvisionTool>),
            Box::new(http),
        )
        .with_timing(fast())
    }

    fn utc(y: i32, mo: u32, d: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, 0, 0)
            .single()
            .expect("date")
    }

    #[test]
    fn parses_list_lockdown_and_versions() {
        let list = "{\"level\":\"WARN\"}\nnot json\n{\"deviceList\":[\"A\",\"B\"]}\n";
        assert_eq!(parse_device_list(list), Ok(vec!["A".into(), "B".into()]));
        assert_eq!(parse_device_list(r#"{"deviceList":[]}"#), Ok(vec![]));
        assert!(parse_device_list("garbage").is_err());

        let d = parse_lockdown(
            "x",
            r#"{"DeviceName":"Bot 16e","ProductVersion":"27.0.1","ProductType":"iPhone17,5","UniqueDeviceID":"U1"}"#,
        )
        .expect("lockdown");
        assert_eq!(d.udid, "U1");
        assert!(d.online());
        assert_eq!(d.describe(), "Bot 16e (iPhone17,5) iOS 27.0.1");
        let v = |s: &str| IosVersion::parse(s).expect(s);
        assert_eq!(d.version(), Some(v("27.0.1")));
        assert_eq!(
            v("27"),
            IosVersion {
                major: 27,
                minor: 0,
                patch: 0
            }
        );
        assert!(IosVersion::parse("27.x").is_none() && IosVersion::parse("1.2.3.4").is_none());
        assert_eq!(v("26.4.1").to_string(), "26.4.1");
    }

    #[test]
    fn verified_ceiling_is_27_0_x() {
        let c = |s: &str| check_ios_version(IosVersion::parse(s).expect(s));
        assert_eq!(VERIFIED_MAX_IOS, (27, 0));
        assert_eq!(ceiling_label(), "27.0.x");
        for ok in ["18.0", "18.3", "26.4.1", "27.0", "27.0.1", "27.0.9"] {
            assert_eq!(c(ok), VersionCheck::Verified, "{ok}");
        }
        for above in ["27.1", "27.2", "27.2.1", "27.3", "28.0"] {
            assert_eq!(c(above), VersionCheck::AboveCeiling, "{above}");
        }
        for old in ["17.4.1", "17.0", "16.7"] {
            assert_eq!(c(old), VersionCheck::TooOld, "{old}");
        }
        let w = version_warning(IosVersion::parse("27.2.1").expect("v")).expect("warn");
        assert!(w.contains("27.2.1") && w.contains("27.0.x"), "{w}");
        assert_eq!(
            version_warning(IosVersion::parse("27.0.1").expect("v")),
            None
        );
    }

    #[test]
    fn parses_apps_and_finds_the_runner() {
        let apps = parse_apps(
            "WARN go-ios agent is not running\n[{\"CFBundleIdentifier\":\"com.example.game\",\"CFBundleVersion\":\"412\"},\
             {\"CFBundleIdentifier\":\"com.facebook.WebDriverAgentRunner.xctrunner.AB12CD34EF\"},{\"NoId\":1}]\n",
        )
        .expect("apps");
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].bundle_version.as_deref(), Some("412"));
        assert!(parse_apps("{}").is_err());

        let base = DEFAULT_RUNNER.to_string();
        let suffixed = format!("{base}.AB12CD34EF");
        // SideStore suffix discovered without configuration.
        assert_eq!(
            find_runner(&apps, std::slice::from_ref(&base)),
            Ok(suffixed.clone())
        );
        // Exact configured ids win, most specific first.
        let both = vec![
            AppInfo {
                bundle_id: base.clone(),
                bundle_version: None,
            },
            AppInfo {
                bundle_id: suffixed.clone(),
                bundle_version: None,
            },
        ];
        assert_eq!(
            find_runner(&both, &[suffixed.clone(), base.clone()]),
            Ok(suffixed.clone())
        );
        assert_eq!(
            find_runner(&both, std::slice::from_ref(&base)),
            Ok(base.clone())
        );
        let err = find_runner(&both, &["x.y".into()]).expect_err("ambiguous");
        assert!(err.contains("several"), "{err}");
        let err = find_runner(&apps[..1], std::slice::from_ref(&base)).expect_err("none");
        assert!(err.contains("SideStore"), "{err}");
    }

    const DEFAULT_RUNNER: &str = crate::config::DEFAULT_WDA_BUNDLE_ID;

    #[test]
    fn devmode_and_image_list() {
        assert_eq!(
            parse_devmode(r#"{"DeveloperModeEnabled":true}"#),
            Some(true)
        );
        assert_eq!(
            parse_devmode(r#"{"DeveloperModeEnabled":false}"#),
            Some(false)
        );
        assert_eq!(parse_devmode("x"), None);
        assert_eq!(
            parse_image_list(&format!("{IMAGE_MOUNTED}\n")),
            DdiState::Mounted
        );
        assert_eq!(parse_image_list(IMAGE_NONE), DdiState::NotMounted);
        assert!(matches!(parse_image_list("boom"), DdiState::Unknown(_)));
    }

    #[test]
    fn sidestore_profiles_pick_the_latest_matching_expiry() {
        // Three refreshes left three profiles with rotated UUIDs; one is for another app, one
        // is a wildcard, one is for another phone only.
        let mut json: Vec<Value> = serde_json::from_str(&profiles_json(
            UDID,
            &[
                (
                    "2026-12-08T09:00:00",
                    "UUID-OLD",
                    "AB12CD34EF.com.facebook.WebDriverAgentRunner.xctrunner.AB12CD34EF",
                ),
                (
                    "2026-12-14T09:30:00",
                    "UUID-NEW",
                    "AB12CD34EF.com.facebook.WebDriverAgentRunner.xctrunner.AB12CD34EF",
                ),
                (
                    "2026-12-20T00:00:00",
                    "UUID-SIDESTORE",
                    "AB12CD34EF.com.SideStore.SideStore.AB12CD34EF",
                ),
                ("2026-12-11T00:00:00", "UUID-WILD", "AB12CD34EF.*"),
            ],
        ))
        .expect("json");
        let mut other = json[0].clone();
        other["ProvisionedDevices"] = serde_json::json!(["00008000-OTHER"]);
        other["ExpirationDate"] = "2027-01-01T00:00:00".into();
        json.push(other);
        let mut wrong_team = json[1].clone();
        wrong_team["TeamIdentifier"] = serde_json::json!(["ZZZZZZZZZZ"]);
        wrong_team["ExpirationDate"] = "2027-02-01T00:00:00".into();
        json.push(wrong_team);
        let profiles = parse_profiles(&serde_json::to_string(&json).expect("s")).expect("parse");
        assert_eq!(profiles.len(), 6);
        assert_eq!(profiles[1].uuid.as_deref(), Some("UUID-NEW"));
        assert_eq!(
            runner_expiry(&profiles, UDID, RUNNER),
            Some(utc(2026, 12, 14, 9) + chrono::Duration::minutes(30)),
            "latest ExpirationDate of matching profiles, read as UTC"
        );
        // Case-insensitive UDID, no match for other runners or phones.
        assert!(runner_expiry(&profiles, &UDID.to_lowercase(), RUNNER).is_some());
        assert_eq!(
            runner_expiry(&profiles[2..3], UDID, RUNNER),
            None,
            "SideStore's own profile does not cover WDA"
        );
        assert_eq!(
            runner_expiry(&profiles[3..4], UDID, RUNNER),
            Some(utc(2026, 12, 11, 0)),
            "a wildcard profile covers the runner"
        );
        assert_eq!(runner_expiry(&profiles, "00008000-NOPE", RUNNER), None);
        assert!(parse_profiles("not json").is_err());
        assert_eq!(
            parse_plist_date("2026-12-14T09:30:00Z"),
            parse_plist_date("2026-12-14T09:30:00")
        );
        assert_eq!(
            parse_plist_date("2026-12-14T11:30:00+02:00"),
            parse_plist_date("2026-12-14 09:30:00")
        );
    }

    #[test]
    fn expiry_classification_warns_inside_24h_and_expires() {
        let now = utc(2026, 12, 7, 12);
        assert!(matches!(
            classify_expiry(utc(2026, 12, 12, 12), now, 24),
            SigningStatus::Valid { remaining_hours, .. } if remaining_hours == 120.0
        ));
        assert!(matches!(
            classify_expiry(utc(2026, 12, 8, 12), now, 24),
            SigningStatus::ExpiringSoon { remaining_hours, .. } if remaining_hours == 24.0
        ));
        assert!(matches!(
            classify_expiry(utc(2026, 12, 7, 18), now, 24),
            SigningStatus::ExpiringSoon { remaining_hours, .. } if remaining_hours == 6.0
        ));
        assert!(matches!(
            classify_expiry(utc(2026, 12, 8, 13), now, 24),
            SigningStatus::Valid { .. }
        ));
        assert_eq!(
            classify_expiry(now, now, 24),
            SigningStatus::Expired { expires_at: now }
        );
        assert!(matches!(
            classify_expiry(utc(2026, 12, 1, 0), now, 48),
            SigningStatus::Expired { .. }
        ));
    }

    #[test]
    fn signing_through_the_provision_tool() {
        let t = TempDir::new("ios-signing");
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        let later = (Utc::now() + chrono::Duration::days(5))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let soon = (Utc::now() + chrono::Duration::hours(3))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let prov = Arc::new(FakeProvision::new(&profiles_json(
            UDID,
            &[(&later, "U1", &format!("AB12CD34EF.{RUNNER}"))],
        )));
        let h = host(
            &t,
            tool.clone(),
            Some(prov.clone()),
            Arc::new(FakeHttp::healthy()),
        );
        assert!(matches!(
            h.signing(UDID, RUNNER),
            SigningStatus::Valid { .. }
        ));
        *prov.0.lock().expect("lock") = Ok(profiles_json(
            UDID,
            &[(&soon, "U2", &format!("AB12CD34EF.{RUNNER}"))],
        ));
        assert!(matches!(
            h.signing(UDID, RUNNER),
            SigningStatus::ExpiringSoon { .. }
        ));
        *prov.0.lock().expect("lock") = Ok("[]".into());
        assert!(
            matches!(h.signing(UDID, RUNNER), SigningStatus::Expired { .. }),
            "no profile"
        );
        *prov.0.lock().expect("lock") = Err("usbmux timeout".into());
        assert_eq!(
            h.signing(UDID, RUNNER),
            SigningStatus::Unavailable("usbmux timeout".into())
        );
        let none = host(&t, tool, None, Arc::new(FakeHttp::healthy()));
        assert!(
            matches!(none.signing(UDID, RUNNER), SigningStatus::Unavailable(e) if e.contains("provision_tool_path"))
        );
    }

    #[test]
    fn backoff_doubles_from_2s_to_a_60s_cap() {
        let secs: Vec<u64> = (1..=8).map(|n| Backoff::delay(n).as_secs()).collect();
        assert_eq!(secs, vec![2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(Backoff::delay(0), Duration::ZERO);
        let mut b = Backoff::default();
        let now = Instant::now();
        assert!(b.waiting(now).is_none());
        assert_eq!(b.fail(now), Duration::from_secs(2));
        assert!(b.waiting(now).is_some());
        assert!(b.waiting(now + Duration::from_secs(3)).is_none());
        assert_eq!(b.fail(now), Duration::from_secs(4));
        b.reset();
        assert!(b.waiting(now).is_none());
    }

    #[test]
    fn ensure_wda_starts_tunnel_ddi_and_runner_with_the_protocol_flags() {
        let t = TempDir::new("ios-wda");
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        tool.set("image list", out(0, "", IMAGE_NONE));
        let http = Arc::new(FakeHttp::healthy());
        let h = host(&t, tool.clone(), None, http.clone());
        // image auto mounts; image list then reports it.
        let t2 = tool.clone();
        std::thread::scope(|s| {
            s.spawn(|| {
                // Flip the image state once image auto ran.
                for _ in 0..200 {
                    if t2.calls().iter().any(|c| c.starts_with("image auto")) {
                        t2.set("image list", out(0, "", IMAGE_MOUNTED));
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            std::thread::sleep(Duration::from_millis(1));
        });
        tool.set("image list", out(0, "", IMAGE_MOUNTED));
        let url = h.ensure_wda(UDID, RUNNER).expect("wda");
        assert_eq!(url, "http://127.0.0.1:8100");
        let spawned = tool.spawned();
        assert_eq!(spawned.len(), 2, "{spawned:?}");
        let pair = t.path().join("data").join("ios").join("pair");
        assert_eq!(
            spawned[0],
            format!(
                "tunnel start --userspace --udid={UDID} --tunnel-info-port=61100 --pair-record-path={}",
                pair.display()
            )
        );
        assert_eq!(
            spawned[1],
            format!("ui run wda --udid={UDID} --tunnel-info-port=61100 --bundleid={RUNNER} --host-port=8100")
        );
        assert!(tool
            .calls()
            .iter()
            .all(|c| !c.contains("--details") && !c.contains("readpair")));
        // Up already: nothing new is started.
        assert_eq!(h.ensure_wda(UDID, RUNNER), Ok(url));
        assert_eq!(tool.spawn_count.load(Ordering::SeqCst), 2);
        assert_eq!(h.ports(UDID), Ok((8100, 61100)));
        // A second phone takes the next slot; a third has no room.
        assert_eq!(h.ports("PHONE2"), Ok((8101, 61116)));
        assert!(h.ports("PHONE3").expect_err("full").contains("port slot"));
        h.stop_all();
        assert_eq!(tool.running(), 0, "children are killed on stop");
    }

    #[test]
    fn ensure_wda_mounts_the_disk_image_and_flags_untrusted_tls() {
        let t = TempDir::new("ios-ddi");
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        tool.set("image list", out(0, "", IMAGE_NONE));
        tool.set(
            "image auto",
            out(0, "", r#"{"level":"ERROR","msg":"failed personalization","err":"Post \"https://gs.apple.com/TSS/controller?action=2\": tls: failed to verify certificate: x509: certificate signed by unknown authority"}"#),
        );
        let h = host(&t, tool.clone(), None, Arc::new(FakeHttp::healthy()));
        let err = h.ensure_wda(UDID, RUNNER).expect_err("x509");
        assert!(err.contains("Apple Root CA"), "{err}");
        assert!(tool
            .calls()
            .iter()
            .any(|c| c.starts_with(&format!("image auto --udid={UDID} --basedir="))));
        // image auto "succeeds" (exit 0) but nothing is mounted: still a failure.
        tool.set("image auto", out(0, "", ""));
        let err = h.ensure_ddi(UDID).expect_err("not mounted");
        assert!(err.contains("not mounted"), "{err}");
        tool.set("image list", out(0, "", IMAGE_MOUNTED));
        assert_eq!(h.ensure_ddi(UDID), Ok(()));
    }

    #[test]
    fn wda_status_failure_relaunches_the_runner_exactly_once() {
        let t = TempDir::new("ios-relaunch");
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        // /status fails until the second runner launch is up (SideStore replaced the app).
        let tool_for_http = tool.clone();
        let http = Arc::new(FakeHttp::new(Box::new(move |url, _| {
            if url.ends_with("/status") {
                let runners = tool_for_http
                    .spawned()
                    .iter()
                    .filter(|s| s.starts_with("ui run wda"))
                    .count();
                if runners >= 2 {
                    Ok(healthy_answer(url))
                } else {
                    Ok((200, r#"{"value":{"ready":false}}"#.into()))
                }
            } else {
                Ok(healthy_answer(url))
            }
        })));
        let h = host(&t, tool.clone(), None, http);
        assert_eq!(
            h.ensure_wda(UDID, RUNNER),
            Ok("http://127.0.0.1:8100".into())
        );
        let runners = |tool: &FakeIosTool| {
            tool.spawned()
                .iter()
                .filter(|s| s.starts_with("ui run wda"))
                .count()
        };
        assert_eq!(runners(&tool), 2, "one launch, one relaunch");

        // An already-running runner that stops answering is relaunched once, then the phone
        // is a device failure with a backoff.
        let t = TempDir::new("ios-relaunch-fail");
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let b = broken.clone();
        let http = Arc::new(FakeHttp::new(Box::new(move |url, _| {
            if url.ends_with("/status") && b.load(Ordering::SeqCst) {
                Err("connection refused".into())
            } else {
                Ok(healthy_answer(url))
            }
        })));
        let h = host(&t, tool.clone(), None, http);
        h.ensure_wda(UDID, RUNNER).expect("first start");
        assert_eq!(runners(&tool), 1);
        broken.store(true, Ordering::SeqCst);
        let err = h.ensure_wda(UDID, RUNNER).expect_err("still broken");
        assert!(err.contains("after one relaunch"), "{err}");
        assert_eq!(runners(&tool), 2, "exactly one relaunch");
        let err = h.ensure_wda(UDID, RUNNER).expect_err("backing off");
        assert!(err.contains("backing off"), "{err}");
        assert_eq!(runners(&tool), 2, "no launch while backing off");
    }

    #[test]
    fn tunnel_failures_back_off_and_port_blocks_restart_the_agent() {
        let t = TempDir::new("ios-tunnel");
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        let up = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tun_port = Arc::new(std::sync::atomic::AtomicU64::new(61101));
        let (u, p) = (up.clone(), tun_port.clone());
        let http = Arc::new(FakeHttp::new(Box::new(move |url, _| {
            if !u.load(Ordering::SeqCst) && url.contains(":61100/") {
                return Err("connection refused".into());
            }
            if url.contains("/tunnel/") {
                return Ok((
                    200,
                    format!(
                        r#"{{"udid":"{UDID}","userspaceTun":true,"userspaceTunPort":{}}}"#,
                        p.load(Ordering::SeqCst)
                    ),
                ));
            }
            Ok(healthy_answer(url))
        })));
        let h = host(&t, tool.clone(), None, http);
        let tunnels = |tool: &FakeIosTool| {
            tool.spawned()
                .iter()
                .filter(|s| s.starts_with("tunnel start"))
                .count()
        };
        let err = h.ensure_wda(UDID, RUNNER).expect_err("agent down");
        assert!(err.contains("next try in 2s"), "{err}");
        assert_eq!(tunnels(&tool), 1);
        assert_eq!(tool.running(), 0, "the failed agent was stopped");
        let err = h.ensure_wda(UDID, RUNNER).expect_err("backoff");
        assert!(err.contains("backing off"), "{err}");
        assert_eq!(tunnels(&tool), 1, "no restart inside the backoff");

        // Agent comes up, but its tunnel already used most of the port block.
        up.store(true, Ordering::SeqCst);
        let session = h.session(UDID).expect("session");
        session.lock().expect("lock").tunnel_backoff.reset();
        tun_port.store(61100 + 15, Ordering::SeqCst);
        h.ensure_wda(UDID, RUNNER).expect("up");
        assert_eq!(tunnels(&tool), 2);
        assert!(session.lock().expect("lock").tunnel_restart_due);
        // The next start restarts the agent first.
        tun_port.store(61101, Ordering::SeqCst);
        {
            let mut s = session.lock().expect("lock");
            h.ensure_tunnel(&mut s).expect("restart");
            assert!(!s.tunnel_restart_due);
        }
        assert_eq!(tunnels(&tool), 3);
    }

    #[test]
    fn pause_store_is_idempotent_and_clears() {
        let t = TempDir::new("ios-pause");
        let p = PauseStore::new(t.path());
        assert_eq!(p.get(UDID), None);
        assert_eq!(p.pause(UDID, "expired", "2026-12-07 09:00 UTC"), Ok(true));
        assert_eq!(p.pause(UDID, "expired", "2026-12-07 09:00 UTC"), Ok(false));
        p.set_issue(UDID, "o/diag", 7, "https://x/7")
            .expect("issue");
        let e = p.get(UDID).expect("paused");
        assert_eq!((e.issue, e.repo.as_deref()), (Some(7), Some("o/diag")));
        // A later expiry (refreshed, then missed again) is a new pause without the old issue.
        assert_eq!(p.pause(UDID, "expired", "2026-12-14 09:00 UTC"), Ok(true));
        assert_eq!(p.get(UDID).expect("paused").issue, None);
        assert_eq!(
            p.clear(UDID).expect("clear").map(|e| e.udid),
            Some(UDID.to_string())
        );
        assert_eq!(p.clear(UDID), Ok(None));
        assert!(p.load().is_empty());
    }

    fn lines_for<'a>(lines: &'a [DoctorLine], check: &str) -> Vec<&'a DoctorLine> {
        lines.iter().filter(|l| l.check == check).collect()
    }

    #[test]
    fn doctor_walks_the_ladder() {
        let t = TempDir::new("ios-doctor");
        let later = (Utc::now() + chrono::Duration::days(6))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let prov = Arc::new(FakeProvision::new(&profiles_json(
            UDID,
            &[(&later, "U1", &format!("AB12CD34EF.{RUNNER}"))],
        )));
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        let h = host(
            &t,
            tool.clone(),
            Some(prov.clone()),
            Arc::new(FakeHttp::healthy()),
        );
        let lines = h.doctor(None);
        let summary: Vec<(String, Level)> = lines
            .iter()
            .map(|l| (l.check.to_string(), l.level))
            .collect();
        assert_eq!(
            summary,
            [
                "go-ios",
                "usbmuxd",
                "devices",
                "pairing",
                "developer mode",
                "disk image",
                "tunnel",
                "WDA installed",
                "WDA signing",
                "WDA status"
            ]
            .iter()
            .map(|c| (c.to_string(), Level::Pass))
            .collect::<Vec<_>>(),
            "{lines:#?}"
        );
        assert!(lines_for(&lines, "pairing")[0]
            .detail
            .contains("iOS 27.0.1"));
        assert!(lines_for(&lines, "WDA installed")[0]
            .detail
            .contains("set ios.wda_bundle_id"));
        assert_eq!(tool.running(), 0, "doctor stops what it started");

        // 27.2.1 is above the verified ceiling: a warning, the rest still runs.
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.2.1"));
        let h = host(&t, tool, Some(prov.clone()), Arc::new(FakeHttp::healthy()));
        let lines = h.doctor(Some(UDID));
        let pairing = lines_for(&lines, "pairing")[0];
        assert_eq!(pairing.level, Level::Warn);
        assert!(pairing.detail.contains("27.0.x"), "{}", pairing.detail);
        assert_eq!(lines_for(&lines, "WDA status")[0].level, Level::Pass);

        // Expired signing: FAIL, and WDA is not started.
        *prov.0.lock().expect("lock") = Ok(profiles_json(
            UDID,
            &[("2026-01-01T00:00:00", "U1", &format!("AB12CD34EF.{RUNNER}"))],
        ));
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        let h = host(&t, tool.clone(), Some(prov), Arc::new(FakeHttp::healthy()));
        let lines = h.doctor(None);
        let signing = lines_for(&lines, "WDA signing")[0];
        assert_eq!(signing.level, Level::Fail);
        assert!(
            signing.detail.contains("Refresh All Apps"),
            "{}",
            signing.detail
        );
        assert!(lines_for(&lines, "WDA status").is_empty());
        assert!(!tool.spawned().iter().any(|s| s.starts_with("ui run wda")));

        // No provision tool: expiry is a warning. Unknown device and usbmuxd down fail.
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        let h = host(&t, tool.clone(), None, Arc::new(FakeHttp::healthy()));
        let lines = h.doctor(None);
        assert_eq!(lines_for(&lines, "WDA signing")[0].level, Level::Warn);
        let lines = h.doctor(Some("NOT-THERE"));
        assert_eq!(lines.last().map(|l| l.level), Some(Level::Fail));
        tool.usbmuxd.store(false, Ordering::SeqCst);
        let lines = h.doctor(None);
        assert_eq!(
            lines.last().map(|l| (l.check, l.level)),
            Some(("usbmuxd", Level::Fail))
        );

        // Wrong go-ios version stops everything.
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        tool.set("version", out(0, r#"{"version":"1.4.0"}"#, ""));
        let h = host(&t, tool, None, Arc::new(FakeHttp::healthy()));
        let lines = h.doctor(None);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].detail.contains("not the pinned 1.3.2"),
            "{}",
            lines[0].detail
        );
        assert!(h.discover().is_err());
    }

    #[test]
    fn discovery_probes_each_phone_and_reports_unpaired_ones() {
        let t = TempDir::new("ios-discover");
        let tool = Arc::new(FakeIosTool::iphone(UDID, "27.0.1"));
        tool.set(
            "list",
            out(0, &format!(r#"{{"deviceList":["{UDID}","UNPAIRED"]}}"#), ""),
        );
        tool.set(
            "lockdown get --udid=UNPAIRED",
            out(
                1,
                "",
                r#"{"level":"ERROR","msg":"failed connecting to lockdown"}"#,
            ),
        );
        let h = host(&t, tool.clone(), None, Arc::new(FakeHttp::healthy()));
        let found = h.discover().expect("discover");
        assert_eq!(found.len(), 2);
        assert!(found[0].online() && found[0].name.as_deref() == Some("Bot 16e"));
        assert!(!found[1].online());
        assert!(found[1].error.as_deref().unwrap_or("").contains("Trust"));
        assert!(h.developer_mode(UDID).expect("devmode"));
        assert_eq!(h.apps(UDID).expect("apps").len(), 2);
        // `ios version` runs once per process.
        h.discover().expect("again");
        assert_eq!(tool.calls().iter().filter(|c| *c == "version").count(), 1);
        assert!(h.tool_exe().is_none());
    }
}
