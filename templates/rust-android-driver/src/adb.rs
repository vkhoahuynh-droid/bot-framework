//! Input driver over any [`DeviceTransport`] plus the `windows-adb` transport.
//!
//! [`Device<T>`] owns the input state (injector session, root evdev, shell `input`) and
//! works on any transport: [`AdbClient`] (`Device<AdbTransport>`, PC over adb) and
//! [`LocalDevice`] (`Device<LocalShellTransport>`, on the phone). `Device<T>` itself
//! implements [`DeviceTransport`], so it can be passed wherever a transport is expected.
//! Bring the trait into scope (`use android_driver_starter::adb::DeviceTransport`) to call
//! `shell`, `screencap_png`, `focus`, `detect_root`... on a device.

use crate::contract::Platform;
use crate::humanizer::TimedPoint;
use crate::inject::{decimate, GestureReport, Injector, InjectorSpec};
use crate::transport::{run_checked, LocalShellTransport};
pub use crate::transport::{
    shell_quote, DeviceTransport, RootShell, TransportError, SU_CANDIDATES,
};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Instant;

/// Former name of [`TransportError`]; kept so existing bots compile unchanged.
pub type AdbError = TransportError;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const BTN_TOUCH: u16 = 330;
const ABS_MT_SLOT: u16 = 47;
const ABS_MT_POSITION_X: u16 = 53;
const ABS_MT_POSITION_Y: u16 = 54;
const ABS_MT_TRACKING_ID: u16 = 57;

/// Slow transports (one process per sample) keep at most one sample per this many ms.
const LEGACY_SAMPLE_GAP_MS: u32 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMode {
    /// Persistent `app_process` injector first, then root evdev, then shell `input`.
    #[default]
    Auto,
    /// Persistent `app_process` injector (no root; exact gesture timing).
    Inject,
    /// Root `/dev/input/eventX` MT Protocol B injection via `sendevent`.
    RootEvdev,
    /// Shell `input` commands (no root; ~30-40 ms per sample). Named after its origin;
    /// on `android-local` it runs the same `input` commands through the local shell.
    Adb,
    /// W3C actions through WebDriverAgent (`windows-ios` only; see [`crate::ios`]).
    Wda,
}

impl FromStr for InputMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "inject" => Ok(Self::Inject),
            "root-evdev" | "evdev" => Ok(Self::RootEvdev),
            "adb" => Ok(Self::Adb),
            "wda" => Ok(Self::Wda),
            other => Err(format!(
                "invalid input mode {other:?} (expected auto, inject, root-evdev, adb, or wda)"
            )),
        }
    }
}

impl InputMode {
    /// The CLI spelling (`--input-mode`), also used in events and `report.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Inject => "inject",
            Self::RootEvdev => "root-evdev",
            Self::Adb => "adb",
            Self::Wda => "wda",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TouchscreenInfo {
    pub device: String,
    pub min_x: i32,
    pub max_x: i32,
    pub min_y: i32,
    pub max_y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvdevTouch {
    pub root: RootShell,
    pub device: String,
    pub min_x: i32,
    pub max_x: i32,
    pub min_y: i32,
    pub max_y: i32,
    pub screen_w: u32,
    pub screen_h: u32,
}

impl EvdevTouch {
    pub fn map_x(&self, x: i32) -> i32 {
        map_axis(x, self.screen_w, self.min_x, self.max_x)
    }

    pub fn map_y(&self, y: i32) -> i32 {
        map_axis(y, self.screen_h, self.min_y, self.max_y)
    }
}

fn map_axis(pixel: i32, screen_extent: u32, axis_min: i32, axis_max: i32) -> i32 {
    if screen_extent <= 1 || axis_max <= axis_min {
        return pixel.clamp(axis_min, axis_max.max(axis_min));
    }
    let max_px = (screen_extent - 1) as i64;
    let clamped = (pixel as i64).clamp(0, max_px);
    let span = (axis_max as i64) - (axis_min as i64);
    let scaled = (clamped * span + (max_px / 2)) / max_px;
    (axis_min as i64 + scaled) as i32
}

/// Which activity has input focus. Ad SDKs (Unity Ads, AppLovin, AdMob, Mintegral...) run
/// as extra activities inside the game's own package, so a package check cannot see them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Focus {
    /// One of the game's own activities.
    Game,
    /// Another activity inside the game package: almost always an ad.
    GameAd(String),
    /// A different app (Play Store, browser, launcher...), e.g. after an ad redirect.
    External(String),
    Unknown,
}

/// Ad SDK activities that are rendered by *another* app's process yet are still the game's
/// ad: Facebook Audience Network can show its full-screen (rewarded) ads inside the Facebook
/// app (`com.facebook.katana/com.facebook.ads.internal.ipc.AudienceNetworkRemoteActivity`).
/// They are [`Focus::GameAd`] (wait for the ad's own close control), not a store/browser
/// redirect: switching back to the game ends the ad early and forfeits a reward.
const REMOTE_AD_ACTIVITIES: &[&str] = &["com.facebook.ads."];

/// Classifies `dumpsys window` output. `game_activities` are substrings that identify the
/// game's own activities (e.g. `"UnityPlayer"`); record them at bring-up.
pub fn parse_focus(dumpsys: &str, package: &str, game_activities: &[&str]) -> Focus {
    let Some(component) = focused_component(dumpsys) else {
        return Focus::Unknown;
    };
    let (pkg, activity) = component.split_once('/').unwrap_or((&component, ""));
    if pkg != package {
        if REMOTE_AD_ACTIVITIES.iter().any(|a| activity.contains(a)) {
            Focus::GameAd(component.clone())
        } else {
            Focus::External(component.clone())
        }
    } else if game_activities.iter().any(|a| activity.contains(a)) {
        Focus::Game
    } else {
        Focus::GameAd(activity.to_string())
    }
}

/// `pkg/activity` of the focused app, or of the focused window when no app line exists.
fn focused_component(dumpsys: &str) -> Option<String> {
    // Prefer the focused app (stable during window transitions), then the focused window.
    // With more than one display (a screen recording or cast adds a virtual one) each key
    // appears once per display, and the extra display reports `null`: take the first line
    // that names a component instead of the first line.
    ["mFocusedApp=", "mCurrentFocus="].iter().find_map(|key| {
        dumpsys
            .lines()
            .filter(|l| l.contains(key))
            .find_map(|line| {
                line.split_whitespace()
                    .find(|tok| tok.contains('/'))
                    .map(|tok| tok.trim_end_matches('}').to_string())
            })
    })
}

/// Package name of the focused app in `dumpsys window` output (`None` when unknown).
pub fn parse_focused_package(dumpsys: &str) -> Option<String> {
    let component = focused_component(dumpsys)?;
    let pkg = component
        .split_once('/')
        .map_or(component.as_str(), |(p, _)| p);
    (!pkg.is_empty()).then(|| pkg.to_string())
}

/// `windows-adb` transport: every command goes through `adb -s <target>` from the PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbTransport {
    pub adb_path: String,
    /// adb serial: `host:port` for emulators/TCP devices, the USB serial for phones.
    pub target: String,
    pub preferred_su: Option<String>,
}

impl AdbTransport {
    pub fn new(adb_path: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            adb_path: adb_path.into(),
            target: target.into(),
            preferred_su: None,
        }
    }

    /// `adb` arguments for one device command (`shell`, `exec-out`).
    pub fn device_args(&self, verb: &str, cmd: &str) -> Vec<String> {
        vec![
            "-s".to_string(),
            self.target.clone(),
            verb.to_string(),
            cmd.to_string(),
        ]
    }

    pub fn push_args(&self, local: &Path, remote: &str) -> Vec<OsString> {
        vec![
            "-s".into(),
            self.target.as_str().into(),
            "push".into(),
            local.as_os_str().to_owned(),
            remote.into(),
        ]
    }

    /// True for `host:port` targets, which `adb connect` can re-establish. USB serials
    /// reattach by themselves, so reconnecting them is a no-op.
    pub fn is_network_target(&self) -> bool {
        self.target
            .rsplit_once(':')
            .is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok())
    }

    fn adb(&self) -> Command {
        Command::new(&self.adb_path)
    }

    /// `adb connect <target>` (network targets only; see [`Self::is_network_target`]).
    pub fn connect(&self) -> Result<(), TransportError> {
        if !self.is_network_target() {
            return Ok(());
        }
        let mut cmd = self.adb();
        cmd.args(["connect", &self.target]);
        run_checked(cmd, &self.adb_path).map(|_| ())
    }
}

impl DeviceTransport for AdbTransport {
    fn platform(&self) -> Platform {
        Platform::WindowsAdb
    }

    fn describe(&self) -> String {
        format!("adb:{}", self.target)
    }

    fn shell(&self, cmd: &str) -> Result<String, TransportError> {
        let mut c = self.adb();
        c.args(self.device_args("shell", cmd));
        let out = run_checked(c, &self.adb_path)?;
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// Binary-safe `exec-out` bytes (never redirect them through a PowerShell pipe, which
    /// corrupts PNGs).
    fn exec_out(&self, cmd: &str) -> Result<Vec<u8>, TransportError> {
        let mut c = self.adb();
        c.args(self.device_args("exec-out", cmd));
        Ok(run_checked(c, &self.adb_path)?.stdout)
    }

    fn spawn_shell(&self, cmd: &str) -> Result<Child, TransportError> {
        self.adb()
            .args(self.device_args("shell", cmd))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|source| TransportError::Spawn {
                path: self.adb_path.clone(),
                source,
            })
    }

    fn push(&self, local: &Path, remote: &str) -> Result<(), TransportError> {
        let mut c = self.adb();
        c.args(self.push_args(local, remote)).stdout(Stdio::null());
        run_checked(c, &self.adb_path).map(|_| ())
    }

    fn reconnect(&self) -> Result<(), TransportError> {
        self.connect()
    }

    fn preferred_su(&self) -> Option<&str> {
        self.preferred_su.as_deref()
    }
}

/// Input driver plus transport. See the module docs.
#[derive(Debug)]
pub struct Device<T: DeviceTransport> {
    pub transport: T,
    injector_jar: Option<PathBuf>,
    injector_spec: InjectorSpec,
    injector: Mutex<Option<Injector>>,
    use_injector: bool,
    evdev: Option<EvdevTouch>,
    next_tracking_id: AtomicU32,
}

/// PC-side device over adb (`windows-adb`).
pub type AdbClient = Device<AdbTransport>;
/// On-device bot (`android-local`).
pub type LocalDevice = Device<LocalShellTransport>;
/// Transport chosen at runtime (e.g. from `--platform`).
pub type DynDevice = Device<Box<dyn DeviceTransport>>;

impl Device<AdbTransport> {
    pub fn new(adb_path: impl Into<String>, target: impl Into<String>) -> Self {
        Self::from_transport(AdbTransport::new(adb_path, target))
    }

    pub fn connect(&self) -> Result<(), TransportError> {
        self.transport.connect()
    }
}

impl<T: DeviceTransport> Device<T> {
    pub fn from_transport(transport: T) -> Self {
        Self {
            transport,
            injector_jar: None,
            injector_spec: InjectorSpec::default(),
            injector: Mutex::new(None),
            use_injector: false,
            evdev: None,
            next_tracking_id: AtomicU32::new(100),
        }
    }

    /// Local path of the helper jar built by `injector/build.ps1` / `build.sh`. Required
    /// for `InputMode::Inject`; `Auto` skips the injector without it.
    pub fn with_injector_jar(mut self, jar: impl Into<PathBuf>) -> Self {
        self.injector_jar = Some(jar.into());
        self
    }

    /// Device jar path and main class of a bot's own helper jar (same stdin protocol).
    pub fn with_injector_spec(mut self, spec: InjectorSpec) -> Self {
        self.injector_spec = spec;
        self
    }

    pub fn injector_spec(&self) -> &InjectorSpec {
        &self.injector_spec
    }

    pub fn active_evdev(&self) -> Option<&EvdevTouch> {
        self.evdev.as_ref()
    }

    pub fn uses_injector(&self) -> bool {
        self.use_injector
    }

    /// The input mode actually in use after [`Self::configure_input_mode`] (never `Auto`).
    pub fn active_input_mode(&self) -> InputMode {
        if self.use_injector {
            InputMode::Inject
        } else if self.evdev.is_some() {
            InputMode::RootEvdev
        } else {
            InputMode::Adb
        }
    }

    fn start_injector(&self) -> Result<(), TransportError> {
        let jar = self
            .injector_jar
            .as_deref()
            .ok_or_else(|| TransportError::Injector("no injector jar configured".to_string()))?;
        let inj = Injector::start_with(&self.transport, jar, &self.injector_spec)
            .map_err(TransportError::Injector)?;
        eprintln!("[input] injector ready ({})", inj.touch_device);
        *self.injector.lock().unwrap_or_else(|e| e.into_inner()) = Some(inj);
        Ok(())
    }

    /// Runs a gesture on the injector, restarting it once if the session dropped.
    fn inject_gesture(&self, pts: &[TimedPoint]) -> Result<GestureReport, TransportError> {
        let mut last_err = String::new();
        for attempt in 0..2 {
            if attempt > 0 {
                eprintln!("[input] injector error ({last_err}); restarting");
                let _ = self.transport.reconnect();
                self.start_injector()?;
            }
            let mut guard = self.injector.lock().unwrap_or_else(|e| e.into_inner());
            let Some(inj) = guard.as_mut() else {
                last_err = "not running".to_string();
                continue;
            };
            match inj.gesture(pts) {
                Ok(report) => return Ok(report),
                Err(e) => {
                    last_err = e;
                    *guard = None;
                }
            }
        }
        Err(TransportError::Injector(last_err))
    }

    /// Selects the input transport and logs the choice. Measure it before trusting it
    /// (see `protocols/validation.md`, "Measure real input timing").
    pub fn configure_input_mode(&mut self, mode: InputMode) -> Result<(), TransportError> {
        self.use_injector = false;
        self.evdev = None;
        match mode {
            InputMode::Inject => {
                self.start_injector()?;
                self.use_injector = true;
                eprintln!("[input] mode=inject (app_process, non-root)");
            }
            InputMode::Adb => eprintln!("[input] mode=adb (shell input, non-root)"),
            InputMode::Wda => {
                return Err(TransportError::Unsupported(
                    "input mode wda requires --platform windows-ios (IosWdaDevice)".to_string(),
                ))
            }
            InputMode::RootEvdev => {
                let ev = self
                    .detect_root_evdev()
                    .ok_or(TransportError::RootUnavailable)?;
                eprintln!("[input] mode=root-evdev {}", describe_evdev(&ev));
                self.evdev = Some(ev);
            }
            InputMode::Auto => {
                if self.injector_jar.is_some() {
                    match self.start_injector() {
                        Ok(()) => {
                            self.use_injector = true;
                            eprintln!("[input] mode=auto -> inject (app_process, non-root)");
                            return Ok(());
                        }
                        Err(e) => eprintln!("[input] injector unavailable ({e}); trying root"),
                    }
                }
                if let Some(ev) = self.detect_root_evdev() {
                    eprintln!("[input] mode=auto -> root-evdev {}", describe_evdev(&ev));
                    self.evdev = Some(ev);
                } else {
                    eprintln!("[input] mode=auto -> adb (no injector, no root)");
                }
            }
        }
        Ok(())
    }

    fn detect_root_evdev(&self) -> Option<EvdevTouch> {
        let root = self.detect_root()?;
        let getevent_out = self.root_shell(&root, "getevent -lp").ok()?;
        let touch = parse_getevent_touchscreen(&getevent_out)?;
        let (screen_w, screen_h) = self
            .shell("wm size")
            .ok()
            .and_then(|s| parse_wm_size(&s))
            .unwrap_or_else(|| {
                let w = (touch.max_x - touch.min_x + 1).max(1) as u32;
                let h = (touch.max_y - touch.min_y + 1).max(1) as u32;
                (w, h)
            });
        Some(EvdevTouch {
            root,
            device: touch.device,
            min_x: touch.min_x,
            max_x: touch.max_x,
            min_y: touch.min_y,
            max_y: touch.max_y,
            screen_w,
            screen_h,
        })
    }

    /// Plays a timed gesture (first point = down, last = up). The injector honours the
    /// timeline exactly; slower transports get a time-decimated path. Log the report.
    pub fn swipe_gesture(&self, pts: &[TimedPoint]) -> Result<GestureReport, TransportError> {
        let planned_ms = pts.last().map_or(0, |p| u64::from(p.t_ms));
        if pts.len() >= 2 && self.use_injector {
            return self.inject_gesture(pts);
        }
        let started = Instant::now();
        self.swipe_points(&decimate(pts, LEGACY_SAMPLE_GAP_MS))?;
        let wall_ms = started.elapsed().as_millis() as u64;
        Ok(GestureReport {
            planned_ms,
            device_ms: wall_ms,
            wall_ms,
        })
    }

    pub fn tap(&self, x: i32, y: i32) -> Result<(), TransportError> {
        if self.use_injector {
            // Deterministic 50-89 ms press so taps are not all identical.
            let hold = 50 + (x.wrapping_mul(7).wrapping_add(y.wrapping_mul(13))).rem_euclid(40);
            let p = TimedPoint { x, y, t_ms: 0 };
            let up = TimedPoint {
                t_ms: hold as u32,
                ..p
            };
            return self.inject_gesture(&[p, up]).map(|_| ());
        }
        if let Some(ev) = &self.evdev {
            return self.evdev_swipe(ev, &[(x, y)]);
        }
        self.shell(&format!("input tap {x} {y}"))?;
        Ok(())
    }

    pub fn swipe_points(&self, points: &[(i32, i32)]) -> Result<(), TransportError> {
        if points.is_empty() {
            return Ok(());
        }
        if points.len() == 1 {
            return self.tap(points[0].0, points[0].1);
        }
        if self.use_injector {
            let timed: Vec<TimedPoint> = points
                .iter()
                .enumerate()
                .map(|(i, &(x, y))| TimedPoint {
                    x,
                    y,
                    t_ms: i as u32 * 16,
                })
                .collect();
            return self.inject_gesture(&timed).map(|_| ());
        }
        if let Some(ev) = &self.evdev {
            return self.evdev_swipe(ev, points);
        }
        self.shell(&build_input_swipe_command(points))?;
        Ok(())
    }

    fn evdev_swipe(&self, ev: &EvdevTouch, points: &[(i32, i32)]) -> Result<(), TransportError> {
        let tid = self.next_tracking_id.fetch_add(1, Ordering::Relaxed) % 60_000 + 1;
        let script = build_evdev_swipe_script(ev, tid, points);
        self.root_shell(&ev.root, &script)?;
        Ok(())
    }
}

/// A device is a transport too: oracle scans, recorders and injector helpers accept it.
impl<T: DeviceTransport> DeviceTransport for Device<T> {
    fn platform(&self) -> Platform {
        self.transport.platform()
    }
    fn describe(&self) -> String {
        self.transport.describe()
    }
    fn shell(&self, cmd: &str) -> Result<String, TransportError> {
        self.transport.shell(cmd)
    }
    fn exec_out(&self, cmd: &str) -> Result<Vec<u8>, TransportError> {
        self.transport.exec_out(cmd)
    }
    fn spawn_shell(&self, cmd: &str) -> Result<Child, TransportError> {
        self.transport.spawn_shell(cmd)
    }
    fn push(&self, local: &Path, remote: &str) -> Result<(), TransportError> {
        self.transport.push(local, remote)
    }
    fn reconnect(&self) -> Result<(), TransportError> {
        self.transport.reconnect()
    }
    fn preferred_su(&self) -> Option<&str> {
        self.transport.preferred_su()
    }
}

fn describe_evdev(ev: &EvdevTouch) -> String {
    format!(
        "su={:?} dev={} x=[{}..{}] y=[{}..{}] screen={}x{}",
        ev.root.su, ev.device, ev.min_x, ev.max_x, ev.min_y, ev.max_y, ev.screen_w, ev.screen_h
    )
}

/// One shell line of `input motionevent` DOWN/MOVE/UP for at least two points.
pub fn build_input_swipe_command(points: &[(i32, i32)]) -> String {
    let Some((&(x0, y0), rest)) = points.split_first() else {
        return String::new();
    };
    let mut parts = Vec::with_capacity(points.len() + 1);
    parts.push(format!("input motionevent DOWN {x0} {y0}"));
    for &(x, y) in rest {
        parts.push(format!("input motionevent MOVE {x} {y}"));
    }
    let (xn, yn) = points[points.len() - 1];
    parts.push(format!("input motionevent UP {xn} {yn}"));
    parts.join(" && ")
}

pub fn build_evdev_swipe_script(
    ev: &EvdevTouch,
    tracking_id: u32,
    points: &[(i32, i32)],
) -> String {
    if points.is_empty() {
        return String::new();
    }
    let dev = shell_quote(&ev.device);
    let mut cmds = Vec::with_capacity(points.len() * 4 + 10);

    let x0 = ev.map_x(points[0].0);
    let y0 = ev.map_y(points[0].1);
    cmds.push(format!("sendevent {dev} {EV_ABS} {ABS_MT_SLOT} 0"));
    cmds.push(format!(
        "sendevent {dev} {EV_ABS} {ABS_MT_TRACKING_ID} {tracking_id}"
    ));
    cmds.push(format!("sendevent {dev} {EV_KEY} {BTN_TOUCH} 1"));
    cmds.push(format!("sendevent {dev} {EV_ABS} {ABS_MT_POSITION_X} {x0}"));
    cmds.push(format!("sendevent {dev} {EV_ABS} {ABS_MT_POSITION_Y} {y0}"));
    cmds.push(format!("sendevent {dev} {EV_SYN} {SYN_REPORT} 0"));

    for &(px, py) in &points[1..] {
        let mx = ev.map_x(px);
        let my = ev.map_y(py);
        cmds.push("sleep 0.012".to_string());
        cmds.push(format!("sendevent {dev} {EV_ABS} {ABS_MT_POSITION_X} {mx}"));
        cmds.push(format!("sendevent {dev} {EV_ABS} {ABS_MT_POSITION_Y} {my}"));
        cmds.push(format!("sendevent {dev} {EV_SYN} {SYN_REPORT} 0"));
    }

    let release_delay = if points.len() == 1 { "0.035" } else { "0.018" };
    cmds.push(format!("sleep {release_delay}"));
    cmds.push(format!("sendevent {dev} {EV_ABS} {ABS_MT_TRACKING_ID} -1"));
    cmds.push(format!("sendevent {dev} {EV_KEY} {BTN_TOUCH} 0"));
    cmds.push(format!("sendevent {dev} {EV_SYN} {SYN_REPORT} 0"));
    cmds.join("; ")
}

pub fn save_failure_artifact(
    artifacts_dir: &Path,
    filename: &str,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(artifacts_dir)?;
    let path = artifacts_dir.join(filename);
    fs::write(&path, bytes)?;
    eprintln!("[debug] saved failure artifact to {}", path.display());
    Ok(path)
}

pub fn parse_version_code(dumpsys_package: &str) -> Option<String> {
    dumpsys_package
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("versionCode="))
        .map(str::to_string)
}

pub fn parse_getevent_touchscreen(output: &str) -> Option<TouchscreenInfo> {
    let mut current_dev: Option<String> = None;
    let mut axis_x: Option<(i32, i32)> = None;
    let mut axis_y: Option<(i32, i32)> = None;

    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("add device ") {
            if let (Some(dev), Some((min_x, max_x)), Some((min_y, max_y))) =
                (&current_dev, axis_x, axis_y)
            {
                return Some(TouchscreenInfo {
                    device: dev.clone(),
                    min_x,
                    max_x,
                    min_y,
                    max_y,
                });
            }
            current_dev = rest.split(':').nth(1).map(|s| s.trim().to_string());
            axis_x = None;
            axis_y = None;
        } else if trimmed.contains("ABS_MT_POSITION_X") {
            axis_x = parse_axis_bounds(trimmed);
        } else if trimmed.contains("ABS_MT_POSITION_Y") {
            axis_y = parse_axis_bounds(trimmed);
        }
    }

    if let (Some(dev), Some((min_x, max_x)), Some((min_y, max_y))) = (current_dev, axis_x, axis_y) {
        return Some(TouchscreenInfo {
            device: dev,
            min_x,
            max_x,
            min_y,
            max_y,
        });
    }
    None
}

fn parse_axis_bounds(line: &str) -> Option<(i32, i32)> {
    let min_val = line
        .split("min ")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .and_then(|s| s.trim().parse::<i32>().ok())
        .unwrap_or(0);
    let max_val = line
        .split("max ")
        .nth(1)?
        .split(',')
        .next()?
        .trim()
        .parse::<i32>()
        .ok()?;
    Some((min_val, max_val))
}

pub fn parse_wm_size(output: &str) -> Option<(u32, u32)> {
    let mut physical = None;
    let mut override_size = None;
    for line in output.lines() {
        let Some((label, size_part)) = line.split_once(':') else {
            continue;
        };
        let mut parts = size_part.trim().split('x');
        if let (Some(w), Some(h)) = (parts.next(), parts.next()) {
            if let (Ok(w), Ok(h)) = (w.trim().parse::<u32>(), h.trim().parse::<u32>()) {
                if label.to_ascii_lowercase().contains("override") {
                    override_size = Some((w, h));
                } else if physical.is_none() {
                    physical = Some((w, h));
                }
            }
        }
    }
    override_size.or(physical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::MockTransport;

    #[test]
    fn default_input_mode_is_auto_and_modes_parse() {
        assert_eq!(InputMode::default(), InputMode::Auto);
        assert_eq!("adb".parse::<InputMode>(), Ok(InputMode::Adb));
        assert_eq!("inject".parse::<InputMode>(), Ok(InputMode::Inject));
        assert_eq!("root-evdev".parse::<InputMode>(), Ok(InputMode::RootEvdev));
        assert_eq!("auto".parse::<InputMode>(), Ok(InputMode::Auto));
        assert_eq!("wda".parse::<InputMode>(), Ok(InputMode::Wda));
        assert!("unknown".parse::<InputMode>().is_err());
        for m in [
            InputMode::Auto,
            InputMode::Inject,
            InputMode::RootEvdev,
            InputMode::Adb,
            InputMode::Wda,
        ] {
            assert_eq!(m.as_str().parse::<InputMode>(), Ok(m));
        }
    }

    #[test]
    fn wda_input_mode_is_rejected_on_android() {
        let mut dev = Device::from_transport(MockTransport::new());
        assert!(matches!(
            dev.configure_input_mode(InputMode::Wda),
            Err(TransportError::Unsupported(_))
        ));
    }

    #[test]
    fn parses_focused_package() {
        let out = "  mCurrentFocus=Window{1 u0 com.example.game/com.unity3d.player.UnityPlayerActivity}\n  mFocusedApp=ActivityRecord{2 u0 com.android.vending/.AssetBrowserActivity t19}";
        assert_eq!(
            parse_focused_package(out).as_deref(),
            Some("com.android.vending")
        );
        assert_eq!(
            parse_focused_package("  mCurrentFocus=Window{1 u0 com.example.game/x.Main}")
                .as_deref(),
            Some("com.example.game")
        );
        assert_eq!(parse_focused_package("mCurrentFocus=null"), None);
    }

    #[test]
    fn classifies_focus_game_ad_and_external() {
        let pkg = "com.example.game";
        let acts = ["UnityPlayer"];
        let game = "  mCurrentFocus=Window{1 u0 com.example.game/com.google.firebase.MessagingUnityPlayerActivity}\n  mFocusedApp=ActivityRecord{2 u0 com.example.game/com.google.firebase.MessagingUnityPlayerActivity t19}";
        assert_eq!(parse_focus(game, pkg, &acts), Focus::Game);
        let ad = "  mCurrentFocus=Window{9fa u0 com.example.game/com.unity3d.ads.adplayer.FullScreenWebViewDisplay}\n  mFocusedApp=ActivityRecord{495 u0 com.example.game/com.unity3d.ads.adplayer.FullScreenWebViewDisplay t19}";
        assert_eq!(
            parse_focus(ad, pkg, &acts),
            Focus::GameAd("com.unity3d.ads.adplayer.FullScreenWebViewDisplay".into())
        );
        let store = "  mCurrentFocus=Window{add u0 com.android.vending/com.google.android.finsky.unauthenticated.activity.UnauthenticatedMainActivity}";
        assert!(
            matches!(parse_focus(store, pkg, &acts), Focus::External(c) if c.starts_with("com.android.vending/"))
        );
        assert_eq!(
            parse_focus("  mCurrentFocus=null", pkg, &acts),
            Focus::Unknown
        );
        // Screen recording adds a display whose focus is null and is listed first (Moto,
        // HoleStars beta.4): the game on the main display must still be found.
        let recording = "  mCurrentFocus=null\n  mFocusedApp=null\n  mCurrentFocus=Window{e00e711 u0 com.example.game/com.unity3d.player.UnityPlayerActivity}\n  mFocusedApp=ActivityRecord{121 u0 com.example.game/com.unity3d.player.UnityPlayerActivity t2147}";
        assert_eq!(parse_focus(recording, pkg, &acts), Focus::Game);
        // Facebook Audience Network rewarded ad rendered by the Facebook app (HoleStars
        // beta.8): an ad to close with its X, not a redirect to leave.
        let fb = "  mCurrentFocus=Window{f1 u0 com.facebook.katana/com.facebook.ads.internal.ipc.AudienceNetworkRemoteActivity}\n  mFocusedApp=ActivityRecord{f2 u0 com.facebook.katana/com.facebook.ads.internal.ipc.AudienceNetworkRemoteActivity t31}";
        assert_eq!(
            parse_focus(fb, pkg, &acts),
            Focus::GameAd(
                "com.facebook.katana/com.facebook.ads.internal.ipc.AudienceNetworkRemoteActivity"
                    .into()
            )
        );
        // The Facebook app itself (e.g. a "Learn more" redirect) is still external.
        let fb_app = "  mCurrentFocus=Window{f3 u0 com.facebook.katana/com.facebook.katana.LoginActivity}";
        assert!(matches!(parse_focus(fb_app, pkg, &acts), Focus::External(_)));
    }

    #[test]
    fn parses_version_code() {
        let out = "    versionCode=300871 minSdk=23 targetSdk=34\n    versionName=3.0.8";
        assert_eq!(parse_version_code(out).as_deref(), Some("300871"));
        assert_eq!(parse_version_code("nothing"), None);
    }

    #[test]
    fn parses_getevent_with_min_max_and_prefers_override_wm_size() {
        let sample = "\
add device 1: /dev/input/event5
  name:     \"nemuVM Virtual Joystick\"
add device 2: /dev/input/event4
  name:     \"nemuVM Virtual Input\"
  events:
    ABS (0003): ABS_MT_SLOT           : value 1, min 0, max 31, fuzz 0, flat 0, resolution 0
                ABS_MT_POSITION_X     : value 0, min 10, max 549, fuzz 0, flat 0, resolution 0
                ABS_MT_POSITION_Y     : value 0, min 0, max 959, fuzz 0, flat 0, resolution 0
";
        assert_eq!(
            parse_getevent_touchscreen(sample),
            Some(TouchscreenInfo {
                device: "/dev/input/event4".to_string(),
                min_x: 10,
                max_x: 549,
                min_y: 0,
                max_y: 959,
            })
        );
        assert_eq!(
            parse_wm_size("Physical size: 1080x1920\nOverride size: 540x960\n"),
            Some((540, 960))
        );
    }

    #[test]
    fn maps_axis_with_clamping_and_edge_precision() {
        let ev = EvdevTouch {
            root: RootShell {
                su: Some("/system/xbin/mu_bak".to_string()),
            },
            device: "/dev/input/event4".to_string(),
            min_x: 0,
            max_x: 32767,
            min_y: 100,
            max_y: 1100,
            screen_w: 540,
            screen_h: 960,
        };
        assert_eq!(ev.map_x(-20), 0);
        assert_eq!(ev.map_x(0), 0);
        assert_eq!(ev.map_x(539), 32767);
        assert_eq!(ev.map_x(999), 32767);
        assert_eq!(ev.map_y(0), 100);
        assert_eq!(ev.map_y(959), 1100);
    }

    #[test]
    fn builds_mt_protocol_b_script() {
        let ev = EvdevTouch {
            root: RootShell { su: None },
            device: "/dev/input/event4".to_string(),
            min_x: 0,
            max_x: 539,
            min_y: 0,
            max_y: 959,
            screen_w: 540,
            screen_h: 960,
        };
        let script = build_evdev_swipe_script(&ev, 101, &[(10, 20), (50, 80)]);
        assert!(script.contains("sendevent /dev/input/event4 3 47 0"));
        assert!(script.contains("sendevent /dev/input/event4 3 57 101"));
        assert!(script.contains("sendevent /dev/input/event4 1 330 1"));
        assert!(script.contains("sendevent /dev/input/event4 3 53 10"));
        assert!(script.contains("sendevent /dev/input/event4 3 54 80"));
        assert!(script.contains("sendevent /dev/input/event4 3 57 -1"));
        assert!(script.contains("sendevent /dev/input/event4 1 330 0"));
    }

    #[test]
    fn adb_transport_builds_commands() {
        let t = AdbTransport::new("adb", "127.0.0.1:16384");
        assert_eq!(
            t.device_args("shell", "dumpsys window"),
            ["-s", "127.0.0.1:16384", "shell", "dumpsys window"]
        );
        assert_eq!(
            t.device_args("exec-out", "screencap -p"),
            ["-s", "127.0.0.1:16384", "exec-out", "screencap -p"]
        );
        let push = t.push_args(Path::new("build/bot-inject.jar"), "/data/local/tmp/x.jar");
        assert_eq!(push[2], "push");
        assert_eq!(push[3], "build/bot-inject.jar");
        assert_eq!(push[4], "/data/local/tmp/x.jar");
        assert_eq!(t.platform(), Platform::WindowsAdb);
        assert_eq!(t.describe(), "adb:127.0.0.1:16384");
        assert!(t.is_network_target());
        assert!(!AdbTransport::new("adb", "R58M12ABCDE").is_network_target());
        assert!(!AdbTransport::new("adb", "emulator-5554").is_network_target());
        // USB serials have nothing to reconnect: no adb process is started.
        assert!(AdbTransport::new("no-such-adb-binary", "R58M12ABCDE")
            .reconnect()
            .is_ok());
        assert!(matches!(
            AdbTransport::new("no-such-adb-binary", "127.0.0.1:5555").shell("id"),
            Err(TransportError::Spawn { .. })
        ));
    }

    #[test]
    fn adb_client_keeps_its_constructor_and_reports_input_mode() {
        let client = AdbClient::new("adb", "127.0.0.1:16384").with_injector_jar("bot-inject.jar");
        assert_eq!(client.transport.adb_path, "adb");
        assert_eq!(client.transport.target, "127.0.0.1:16384");
        assert!(!client.uses_injector());
        assert_eq!(client.active_input_mode(), InputMode::Adb);
        assert_eq!(client.describe(), "adb:127.0.0.1:16384");
    }

    #[test]
    fn device_sends_shell_input_through_any_transport() {
        let mock = MockTransport::new().text("input", "");
        let mut dev = Device::from_transport(mock);
        assert!(dev.configure_input_mode(InputMode::Adb).is_ok());
        assert!(dev.tap(10, 20).is_ok());
        assert!(dev.swipe_points(&[(1, 2), (3, 4), (5, 6)]).is_ok());
        assert!(dev.keyevent_back().is_ok());
        assert_eq!(
            dev.transport.calls(),
            [
                "shell:input tap 10 20",
                "shell:input motionevent DOWN 1 2 && input motionevent MOVE 3 4 && input motionevent MOVE 5 6 && input motionevent UP 5 6",
                "shell:input keyevent 4",
            ]
        );
    }

    #[test]
    fn device_uses_root_evdev_when_root_is_found() {
        let getevent = "add device 2: /dev/input/event4\n  ABS_MT_POSITION_X : value 0, min 0, max 539\n  ABS_MT_POSITION_Y : value 0, min 0, max 959\n";
        let mock = MockTransport::new()
            .text("getevent -lp", getevent)
            .text("wm size", "Physical size: 540x960")
            .text("sendevent", "")
            .text("id", "uid=0(root)");
        let mut dev = Device::from_transport(mock);
        assert!(dev.configure_input_mode(InputMode::RootEvdev).is_ok());
        assert_eq!(dev.active_input_mode(), InputMode::RootEvdev);
        assert!(dev.tap(10, 20).is_ok());
        let calls = dev.transport.calls();
        let last = calls.last().cloned().unwrap_or_default();
        assert!(
            last.starts_with("shell:sh -c 'sendevent /dev/input/event4 3 47 0;"),
            "{last}"
        );
    }

    #[test]
    fn root_evdev_without_root_fails_cleanly() {
        let mock = MockTransport::new().text("id", "uid=2000(shell)");
        let mut dev = Device::from_transport(mock);
        assert!(matches!(
            dev.configure_input_mode(InputMode::RootEvdev),
            Err(TransportError::RootUnavailable)
        ));
        // Auto without an injector jar and without root falls back to shell input.
        assert!(dev.configure_input_mode(InputMode::Auto).is_ok());
        assert_eq!(dev.active_input_mode(), InputMode::Adb);
    }

    #[test]
    fn inject_mode_pushes_jar_and_starts_helper_via_transport() {
        let mut dev =
            Device::from_transport(MockTransport::new()).with_injector_jar("build/bot-inject.jar");
        assert!(matches!(
            dev.configure_input_mode(InputMode::Inject),
            Err(TransportError::Injector(_))
        ));
        let calls = dev.transport.calls();
        assert_eq!(
            calls,
            [
                format!(
                    "push:{}->/data/local/tmp/bot-inject.jar",
                    Path::new("build/bot-inject.jar").display()
                ),
                "spawn:CLASSPATH=/data/local/tmp/bot-inject.jar exec app_process / bot.inject.Main"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn dyn_device_runs_on_a_runtime_chosen_transport() {
        let boxed: Box<dyn DeviceTransport> = Box::new(MockTransport::new().text("input", ""));
        let dev: DynDevice = Device::from_transport(boxed);
        assert!(dev.tap(1, 1).is_ok());
        assert_eq!(dev.platform(), Platform::WindowsAdb);
    }
}
