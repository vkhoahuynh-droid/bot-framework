//! adb device discovery, root detection, game versionCode and the manifest gates.

use crate::config::is_safe_su;
use crate::manifest::Manifest;
use crate::util::{run_with_timeout, CmdOutput};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Root candidates tried after `id -u` (adbd root) and the device's configured `su`.
pub const SU_CANDIDATES: &[&str] = &["su", "/system/xbin/mu_bak", "/system/xbin/su", "/sbin/su"];

const QUERY_TIMEOUT: Duration = Duration::from_secs(15);
/// su may pop a grant dialog on the phone; do not wait for it forever.
const SU_TIMEOUT: Duration = Duration::from_secs(10);

/// Runs adb. Abstracted so tests can script device answers.
pub trait Adb: Send + Sync {
    fn run(&self, args: &[String], timeout: Duration) -> std::io::Result<CmdOutput>;
    /// Absolute adb path handed to bots as `--adb`.
    fn path(&self) -> &Path;
}

pub struct AdbExe {
    path: PathBuf,
}

impl AdbExe {
    pub fn new(path: PathBuf) -> Self {
        AdbExe { path }
    }
}

impl Adb for AdbExe {
    fn run(&self, args: &[String], timeout: Duration) -> std::io::Result<CmdOutput> {
        run_with_timeout(&self.path, args, timeout)
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceEntry {
    pub serial: String,
    /// `device` (online), `offline`, `unauthorized`, `no permissions`, ...
    pub state: String,
    pub model: Option<String>,
    pub product: Option<String>,
    pub transport_id: Option<String>,
}

impl DeviceEntry {
    pub fn online(&self) -> bool {
        self.state == "device"
    }
}

/// Parses `adb devices -l`.
pub fn parse_devices(text: &str) -> Vec<DeviceEntry> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('*') || line.starts_with("List of devices") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(serial) = parts.next() else { continue };
        let rest: Vec<&str> = parts.collect();
        // The state is every word before the first `key:value` property ("no permissions" has two).
        let split = rest
            .iter()
            .position(|p| p.contains(':'))
            .unwrap_or(rest.len());
        let state = rest[..split].join(" ");
        if state.is_empty() {
            continue;
        }
        let prop = |key: &str| {
            rest[split..]
                .iter()
                .find_map(|p| p.strip_prefix(key).and_then(|v| v.strip_prefix(':')))
                .map(str::to_string)
        };
        out.push(DeviceEntry {
            serial: serial.to_string(),
            state,
            model: prop("model"),
            product: prop("product"),
            transport_id: prop("transport_id"),
        });
    }
    out
}

pub fn list_devices(adb: &dyn Adb) -> Result<Vec<DeviceEntry>, String> {
    let out = adb
        .run(&["devices".into(), "-l".into()], QUERY_TIMEOUT)
        .map_err(|e| format!("cannot run adb ({}): {e}", adb.path().display()))?;
    if !out.success() {
        return Err(format!("adb devices failed: {}", out.stderr.trim()));
    }
    Ok(parse_devices(&out.stdout))
}

/// `host:port` targets (emulators such as MuMu, adb over Wi-Fi).
pub fn is_tcp_serial(serial: &str) -> bool {
    matches!(serial.rsplit_once(':'), Some((host, port))
        if !host.is_empty() && !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()))
}

/// `adb connect`; true when adb reports the target connected.
pub fn connect(adb: &dyn Adb, serial: &str) -> bool {
    match adb.run(&["connect".into(), serial.into()], QUERY_TIMEOUT) {
        Ok(out) => {
            let text = out.stdout.to_ascii_lowercase();
            out.success() && (text.contains("connected to") || text.contains("already connected"))
        }
        Err(_) => false,
    }
}

fn shell(adb: &dyn Adb, serial: &str, cmd: &str, timeout: Duration) -> Option<CmdOutput> {
    adb.run(
        &["-s".into(), serial.into(), "shell".into(), cmd.into()],
        timeout,
    )
    .ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RootInfo {
    pub root: bool,
    /// su binary that worked; `None` when adbd itself runs as root or there is no root.
    pub su: Option<String>,
}

fn last_line_is_zero(out: &CmdOutput) -> bool {
    out.success()
        && out
            .stdout
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .is_some_and(|l| l.trim() == "0")
}

/// Root if `adb shell id -u` is 0, or any su candidate (configured first) runs `id -u` as 0.
pub fn detect_root(adb: &dyn Adb, serial: &str, preferred_su: Option<&str>) -> RootInfo {
    if shell(adb, serial, "id -u", QUERY_TIMEOUT).is_some_and(|o| last_line_is_zero(&o)) {
        return RootInfo {
            root: true,
            su: None,
        };
    }
    let mut candidates: Vec<&str> = Vec::new();
    for c in preferred_su
        .into_iter()
        .chain(SU_CANDIDATES.iter().copied())
    {
        if is_safe_su(c) && !candidates.contains(&c) {
            candidates.push(c);
        }
    }
    for su in candidates {
        let cmd = format!("{su} -c 'id -u'");
        if shell(adb, serial, &cmd, SU_TIMEOUT).is_some_and(|o| last_line_is_zero(&o)) {
            return RootInfo {
                root: true,
                su: Some(su.to_string()),
            };
        }
    }
    RootInfo::default()
}

/// First `versionCode=N` in `dumpsys package <pkg>` output.
pub fn parse_version_code(dumpsys: &str) -> Option<u64> {
    let idx = dumpsys.find("versionCode=")?;
    let digits: String = dumpsys[idx + "versionCode=".len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

pub fn version_code(adb: &dyn Adb, serial: &str, package: &str) -> Option<u64> {
    if !package
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
    {
        return None;
    }
    let out = shell(
        adb,
        serial,
        &format!("dumpsys package {package}"),
        QUERY_TIMEOUT,
    )?;
    parse_version_code(&out.stdout)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    /// Run; `allow_untested` means pass `--allow-untested-version`.
    Run {
        allow_untested: bool,
    },
    Skip(String),
}

/// The manifest rules from the contract: root-required bots skip devices without root, and
/// unsupported game versions are skipped unless the device opted in to untested versions.
pub fn check_gates(
    manifest: &Manifest,
    root: &RootInfo,
    version_code: Option<u64>,
    allow_untested: bool,
) -> Gate {
    if !manifest.platforms.contains_key(crate::manifest::PLATFORM) {
        return Gate::Skip(format!(
            "no {} build in this release",
            crate::manifest::PLATFORM
        ));
    }
    if manifest.root_required() && !root.root {
        return Gate::Skip(format!(
            "{} requires root and the device has none",
            manifest.name
        ));
    }
    let pkg = manifest.package.as_deref().unwrap_or("<missing package>");
    match version_code {
        None => Gate::Skip(format!("{pkg} is not installed")),
        Some(code) if manifest.supports_version_code(code) => Gate::Run {
            allow_untested: false,
        },
        Some(_) if allow_untested => Gate::Run {
            allow_untested: true,
        },
        Some(code) => Gate::Skip(format!(
            "game versionCode {code} is not in {:?} (set allow_untested_version to try it)",
            manifest.version_codes.as_deref().unwrap_or(&[])
        )),
    }
}

/// Manifest gate for `windows-ios`: `root` is ignored, and `CFBundleVersion` is checked as an
/// exact string against `ios.bundleVersions` unless `allow_untested` is set.
pub fn check_ios_gates(
    manifest: &Manifest,
    bundle_version: Option<&str>,
    allow_untested: bool,
) -> Gate {
    if !manifest
        .platforms
        .contains_key(crate::manifest::PLATFORM_IOS)
    {
        return Gate::Skip(format!(
            "no {} build in this release",
            crate::manifest::PLATFORM_IOS
        ));
    }
    let Some(ios) = &manifest.ios else {
        return Gate::Skip("manifest has no ios section".into());
    };
    match bundle_version {
        None => Gate::Skip(format!("{} is not installed", ios.bundle_id)),
        Some(v) if manifest.supports_ios_bundle_version(v) => Gate::Run {
            allow_untested: false,
        },
        Some(_) if allow_untested => Gate::Run {
            allow_untested: true,
        },
        Some(v) => Gate::Skip(format!(
            "game CFBundleVersion {v:?} is not in {:?} (set allow_untested_version to try it)",
            ios.bundle_versions
        )),
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::Mutex;

    /// Scripted adb: the first rule whose key is a substring of the joined args answers.
    pub struct FakeAdb {
        pub rules: Vec<(String, CmdOutput)>,
        pub calls: Mutex<Vec<String>>,
        pub path: PathBuf,
    }

    impl FakeAdb {
        pub fn new(rules: &[(&str, i32, &str)]) -> Self {
            FakeAdb {
                rules: rules
                    .iter()
                    .map(|(k, code, out)| {
                        (
                            k.to_string(),
                            CmdOutput {
                                status: Some(*code),
                                stdout: out.to_string(),
                                ..CmdOutput::default()
                            },
                        )
                    })
                    .collect(),
                calls: Mutex::new(Vec::new()),
                path: PathBuf::from(r"C:\fake\adb.exe"),
            }
        }

        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    impl Adb for FakeAdb {
        fn run(&self, args: &[String], _timeout: Duration) -> std::io::Result<CmdOutput> {
            let joined = args.join(" ");
            if let Ok(mut c) = self.calls.lock() {
                c.push(joined.clone());
            }
            Ok(self
                .rules
                .iter()
                .find(|(k, _)| joined.contains(k.as_str()))
                .map(|(_, o)| o.clone())
                .unwrap_or(CmdOutput {
                    status: Some(1),
                    stderr: "not scripted".into(),
                    ..CmdOutput::default()
                }))
        }
        fn path(&self) -> &Path {
            &self.path
        }
    }

    /// Shared, so a test can read the calls of the adb a `Manager` owns.
    impl Adb for std::sync::Arc<FakeAdb> {
        fn run(&self, args: &[String], timeout: Duration) -> std::io::Result<CmdOutput> {
            self.as_ref().run(args, timeout)
        }
        fn path(&self) -> &Path {
            self.as_ref().path()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeAdb;
    use super::*;
    use crate::manifest::tests::sample;

    const DEVICES: &str = "* daemon not running; starting now at tcp:5037\n\
        * daemon started successfully\n\
        List of devices attached\n\
        127.0.0.1:16480        device product:SM-S9110 model:SM_S9110 device:star2qltechn transport_id:3\n\
        R58M12ABCDE            unauthorized usb:1-1 transport_id:4\n\
        emulator-5554          offline transport_id:5\n\
        0123456789ABCDEF       no permissions (user in plugdev group) usb:2-1 transport_id:6\n\n";

    #[test]
    fn parses_adb_devices_l() {
        let d = parse_devices(DEVICES);
        assert_eq!(d.len(), 4);
        assert_eq!(d[0].serial, "127.0.0.1:16480");
        assert!(d[0].online());
        assert_eq!(d[0].model.as_deref(), Some("SM_S9110"));
        assert_eq!(d[0].transport_id.as_deref(), Some("3"));
        assert_eq!(d[1].state, "unauthorized");
        assert!(!d[1].online());
        assert_eq!(d[2].state, "offline");
        assert_eq!(d[3].state, "no permissions (user in plugdev group)");
        assert!(parse_devices("List of devices attached\n\n").is_empty());
    }

    #[test]
    fn tcp_serials_and_connect() {
        assert!(is_tcp_serial("127.0.0.1:16480"));
        assert!(is_tcp_serial("192.168.1.5:5555"));
        assert!(!is_tcp_serial("R58M12ABCDE"));
        assert!(!is_tcp_serial("emulator-5554"));
        let adb = FakeAdb::new(&[(
            "connect 127.0.0.1:16480",
            0,
            "already connected to 127.0.0.1:16480\n",
        )]);
        assert!(connect(&adb, "127.0.0.1:16480"));
        let adb = FakeAdb::new(&[("connect", 1, "cannot connect to 127.0.0.1:16480: refused\n")]);
        assert!(!connect(&adb, "127.0.0.1:16480"));
    }

    #[test]
    fn root_detection_order() {
        let adbd_root = FakeAdb::new(&[("shell id -u", 0, "0\n")]);
        assert_eq!(
            detect_root(&adbd_root, "X", None),
            RootInfo {
                root: true,
                su: None
            }
        );

        let mumu = FakeAdb::new(&[
            ("shell id -u", 0, "2000\n"),
            ("/system/xbin/mu_bak -c 'id -u'", 0, "0\n"),
        ]);
        let r = detect_root(&mumu, "127.0.0.1:16480", None);
        assert_eq!(r.su.as_deref(), Some("/system/xbin/mu_bak"));
        assert!(mumu
            .calls()
            .iter()
            .any(|c| c == "-s 127.0.0.1:16480 shell su -c 'id -u'"));

        let preferred = FakeAdb::new(&[
            ("shell id -u", 0, "2000\n"),
            ("/data/local/su -c", 0, "warning: x\n0\n"),
            ("shell su -c", 0, "0\n"),
        ]);
        let r = detect_root(&preferred, "X", Some("/data/local/su"));
        assert_eq!(r.su.as_deref(), Some("/data/local/su"));
        assert_eq!(preferred.calls().len(), 2);

        let none = FakeAdb::new(&[("shell id -u", 0, "2000\n"), ("-c 'id -u'", 0, "2000\n")]);
        assert_eq!(
            detect_root(&none, "X", Some("bad; rm -rf /")),
            RootInfo::default()
        );
        assert!(none.calls().iter().all(|c| !c.contains("rm -rf")));
    }

    #[test]
    fn version_code_from_dumpsys() {
        let dump = "Packages:\n  Package [com.x] (1a2b):\n    versionCode=300871 minSdk=23 targetSdk=34\n    versionName=3.0.871\n";
        assert_eq!(parse_version_code(dump), Some(300871));
        assert_eq!(parse_version_code("Unable to find package"), None);
        let adb = FakeAdb::new(&[("dumpsys package com.x", 0, dump)]);
        assert_eq!(version_code(&adb, "X", "com.x"), Some(300871));
        assert_eq!(version_code(&adb, "X", "com.x; reboot"), None);
    }

    #[test]
    fn manifest_gates() {
        let m = sample();
        let rooted = RootInfo {
            root: true,
            su: None,
        };
        let plain = RootInfo::default();
        assert_eq!(
            check_gates(&m, &plain, Some(300871), false),
            Gate::Run {
                allow_untested: false
            }
        );
        assert!(
            matches!(check_gates(&m, &plain, Some(1), false), Gate::Skip(s) if s.contains("allow_untested_version"))
        );
        assert_eq!(
            check_gates(&m, &plain, Some(1), true),
            Gate::Run {
                allow_untested: true
            }
        );
        assert!(
            matches!(check_gates(&m, &plain, None, true), Gate::Skip(s) if s.contains("not installed"))
        );
        let mut req = sample();
        req.root = "required".into();
        assert!(
            matches!(check_gates(&req, &plain, Some(300871), false), Gate::Skip(s) if s.contains("requires root"))
        );
        assert_eq!(
            check_gates(&req, &rooted, Some(300871), false),
            Gate::Run {
                allow_untested: false
            }
        );
    }
}
