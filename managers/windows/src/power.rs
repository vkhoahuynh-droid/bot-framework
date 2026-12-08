//! Phase 7c (`docs/manager-plan.md` §7): phone power around daily sessions over adb, and the
//! PC's idle-sleep block while daily windows are open.
//!
//! - Pre-checks: `dumpsys battery` (skip below `min_battery` unless charging) and, with
//!   `defer_if_in_use`, `dumpsys power` + the foreground app (defer when someone uses the phone).
//! - Wake: `input keyevent KEYCODE_WAKEUP`, `wm dismiss-keyguard`, `svc power stayon usb`.
//! - Lock check: `dumpsys window policy`, then `dumpsys trust` when the first is not conclusive.
//! - Restore (`WakeGuard`, on every exit path including panics): the previous stay-awake setting
//!   (`svc power stayon false` when it was off or unknown), then `KEYCODE_SLEEP` if the screen
//!   was off before the session.
//! - `KeepAwake`: `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` while a window is
//!   open, `ES_CONTINUOUS` again when none is (and on drop).
//!
//! The parsers accept both older (Android 9–13) and current (Android 14–16) `dumpsys` layouts;
//! anything they cannot read is `None` / `Unknown`, and callers degrade safely.

use crate::config::DailySchedule;
use crate::devices::Adb;
use crate::log;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const QUERY_TIMEOUT: Duration = Duration::from_secs(15);
/// Production pause between waking the phone and checking its lock screen.
pub const WAKE_SETTLE: Duration = Duration::from_millis(500);

// ---------------------------------------------------------------------------------------------
// Parsers.

/// `key=value` pairs of one line, with surrounding punctuation (`{`, `,`, `}`...) removed.
fn kv_pairs(line: &str) -> impl Iterator<Item = (&str, &str)> {
    line.split_whitespace().filter_map(|tok| {
        let tok =
            tok.trim_matches(|c: char| matches!(c, ',' | ';' | '{' | '}' | '(' | ')' | '[' | ']'));
        let (k, v) = tok.split_once('=')?;
        (!k.is_empty()).then_some((k, v))
    })
}

/// The value of the first `key=value` token with exactly this key.
fn kv_first<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .flat_map(kv_pairs)
        .find_map(|(k, v)| (k == key).then_some(v))
}

/// Battery state from `dumpsys battery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Battery {
    /// Percent, `level * 100 / scale`.
    pub level: u8,
    /// On AC, USB, wireless or dock power, or `status` charging (2) / full (5).
    pub charging: bool,
}

/// Parses `dumpsys battery`; `None` without a readable `level`.
pub fn parse_battery(text: &str) -> Option<Battery> {
    let field = |key: &str| {
        text.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            (k.trim() == key).then(|| v.trim())
        })
    };
    let level: u64 = field("level")?.parse().ok()?;
    let scale: u64 = field("scale")
        .and_then(|s| s.parse().ok())
        .filter(|&s| s > 0)
        .unwrap_or(100);
    let pct = u8::try_from((level * 100 / scale).min(100)).ok()?;
    let powered = [
        "AC powered",
        "USB powered",
        "Wireless powered",
        "Dock powered",
    ]
    .iter()
    .any(|k| field(k) == Some("true"));
    let status_charging = matches!(field("status"), Some("2") | Some("5"));
    Some(Battery {
        level: pct,
        charging: powered || status_charging,
    })
}

/// Whether the screen is on (the phone is awake), from `dumpsys power`.
///
/// `mWakefulness` first (`Awake` is on; `Asleep`, `Dozing` and `Dreaming` count as off, since a
/// screensaver or always-on display is not someone using the phone), then the `Display Power:
/// state=` line (`ON`/`VR` on), then `mInteractive`. `None` when none is present.
pub fn parse_screen_on(text: &str) -> Option<bool> {
    if let Some(w) = kv_first(text, "mWakefulness") {
        return Some(w.eq_ignore_ascii_case("awake"));
    }
    let display = text.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("Display Power:")?;
        kv_pairs(rest).find_map(|(k, v)| (k == "state").then_some(v))
    });
    if let Some(state) = display {
        return Some(matches!(state.to_ascii_uppercase().as_str(), "ON" | "VR"));
    }
    match kv_first(text, "mInteractive") {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

/// The package of the first `package/Activity` token after `marker` on the first line with it.
fn package_after(text: &str, marker: &str) -> Option<String> {
    for line in text.lines() {
        let Some(i) = line.find(marker) else { continue };
        let found = line[i + marker.len()..].split_whitespace().find_map(|tok| {
            let tok = tok.trim_matches(|c: char| matches!(c, '{' | '}' | '(' | ')' | ','));
            let (pkg, cls) = tok.split_once('/')?;
            let valid = !cls.is_empty()
                && pkg.contains('.')
                && pkg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_');
            valid.then(|| pkg.to_string())
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

/// The foreground app from `dumpsys activity activities`: `topResumedActivity=` (Android 10+),
/// `mResumedActivity:` / `ResumedActivity:` (all versions), `mFocusedActivity:` (Android 7–8).
pub fn parse_resumed_package(text: &str) -> Option<String> {
    [
        "topResumedActivity=",
        "mResumedActivity:",
        "ResumedActivity:",
        "mFocusedActivity:",
    ]
    .iter()
    .find_map(|m| package_after(text, m))
}

/// The focused app from `dumpsys window windows`: `mCurrentFocus=Window{… pkg/Activity}`, then
/// `mFocusedApp=` (`ActivityRecord{…}` or the Android 9 `AppWindowToken{… ActivityRecord{…}}`).
pub fn parse_focus_package(text: &str) -> Option<String> {
    ["mCurrentFocus=", "mFocusedApp="]
        .iter()
        .find_map(|m| package_after(text, m))
}

/// Whether a foreground package means nobody is using the phone for something else: the bot's
/// own game, the home screen (any package with a `launcher` part or a `home` part, such as
/// `com.google.android.apps.nexuslauncher`, `com.motorola.launcher3`, `com.miui.home`,
/// `org.fossify.home`), System UI / the keyguard / `android` itself, or a screensaver (`dreams`).
pub fn is_idle_package(pkg: &str, game: Option<&str>) -> bool {
    if game == Some(pkg) {
        return true;
    }
    let lower = pkg.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "android" | "com.android.systemui" | "com.android.keyguard"
    ) {
        return true;
    }
    lower
        .split('.')
        .any(|part| part.contains("launcher") || part == "home" || part.contains("dreams"))
}

/// Lock-screen state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    Locked,
    Unlocked,
    Unknown,
}

/// Lock-screen state from `dumpsys window policy` (or `dumpsys window`).
///
/// Locked when any keyguard flag is `true`: `mShowingLockscreen`, `mDreamingLockscreen`,
/// `isStatusBarKeyguard` (Android ≤ 11), `showing` (KeyguardServiceDelegate), `mIsShowing`
/// (KeyguardStateMonitor), `mKeyguardShowing` (KeyguardController, Android 12+). Unlocked when
/// such flags are present and all `false`. Unknown otherwise.
pub fn parse_keyguard(text: &str) -> LockState {
    const KEYS: &[&str] = &[
        "mShowingLockscreen",
        "mDreamingLockscreen",
        "isStatusBarKeyguard",
        "showing",
        "mIsShowing",
        "mKeyguardShowing",
    ];
    let mut seen = false;
    for (k, v) in text.lines().flat_map(kv_pairs) {
        if KEYS.contains(&k) {
            match v {
                "true" => return LockState::Locked,
                "false" => seen = true,
                _ => {}
            }
        }
    }
    if seen {
        LockState::Unlocked
    } else {
        LockState::Unknown
    }
}

/// Lock state from `dumpsys trust`: `deviceLocked=` of the current user (the line marked
/// `(current)`, else the first line that has the flag).
pub fn parse_trust(text: &str) -> LockState {
    fn flag(line: &str) -> Option<&str> {
        kv_pairs(line).find_map(|(k, v)| (k == "deviceLocked").then_some(v))
    }
    let value = text
        .lines()
        .filter(|l| l.contains("(current)"))
        .find_map(flag)
        .or_else(|| text.lines().find_map(flag));
    match value {
        Some("true" | "1") => LockState::Locked,
        Some("false" | "0") => LockState::Unlocked,
        _ => LockState::Unknown,
    }
}

/// `settings get global stay_on_while_plugged_in`: a small bit mask (0 = off).
pub fn parse_stay_on(text: &str) -> Option<u8> {
    text.trim().parse::<u8>().ok().filter(|&v| v <= 15)
}

// ---------------------------------------------------------------------------------------------
// One phone over adb.

/// adb shell commands for one Android phone.
#[derive(Clone, Copy)]
pub struct Phone<'a> {
    adb: &'a dyn Adb,
    serial: &'a str,
}

impl<'a> Phone<'a> {
    pub fn new(adb: &'a dyn Adb, serial: &'a str) -> Self {
        Phone { adb, serial }
    }

    /// `adb -s <serial> shell <cmd>`; its stdout, or why it failed.
    pub fn shell(&self, cmd: &str) -> Result<String, String> {
        let args = [
            "-s".to_string(),
            self.serial.to_string(),
            "shell".to_string(),
            cmd.to_string(),
        ];
        let out = self
            .adb
            .run(&args, QUERY_TIMEOUT)
            .map_err(|e| format!("{cmd}: {e}"))?;
        if out.success() {
            Ok(out.stdout)
        } else {
            Err(format!(
                "{cmd}: exit {:?} {}",
                out.status,
                out.stderr.trim()
            ))
        }
    }

    pub fn battery(&self) -> Result<Battery, String> {
        let text = self.shell("dumpsys battery")?;
        parse_battery(&text).ok_or_else(|| "dumpsys battery: no battery level".to_string())
    }

    pub fn screen_on(&self) -> Option<bool> {
        self.shell("dumpsys power")
            .ok()
            .and_then(|t| parse_screen_on(&t))
    }

    /// The app in front: the resumed activity, else the focused window.
    pub fn foreground(&self) -> Option<String> {
        self.shell("dumpsys activity activities")
            .ok()
            .and_then(|t| parse_resumed_package(&t))
            .or_else(|| {
                self.shell("dumpsys window windows")
                    .ok()
                    .and_then(|t| parse_focus_package(&t))
            })
    }

    /// The keyguard flags, then the trust service when they are not conclusive.
    pub fn lock_state(&self) -> LockState {
        let policy = self
            .shell("dumpsys window policy")
            .map(|t| parse_keyguard(&t))
            .unwrap_or(LockState::Unknown);
        if policy != LockState::Unknown {
            return policy;
        }
        self.shell("dumpsys trust")
            .map(|t| parse_trust(&t))
            .unwrap_or(LockState::Unknown)
    }

    pub fn stay_on_setting(&self) -> Option<u8> {
        self.shell("settings get global stay_on_while_plugged_in")
            .ok()
            .and_then(|t| parse_stay_on(&t))
    }

    pub fn dismiss_keyguard(&self) -> Result<String, String> {
        self.shell("wm dismiss-keyguard")
    }

    /// Wakes the screen, dismisses a non-secure keyguard and keeps the screen on while powered
    /// over USB. Returns the commands that failed.
    pub fn wake(&self) -> Vec<String> {
        [
            "input keyevent KEYCODE_WAKEUP",
            "wm dismiss-keyguard",
            "svc power stayon usb",
        ]
        .iter()
        .filter_map(|c| self.shell(c).err())
        .collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Pre-checks.

/// What the pre-checks decided for a daily session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreCheck {
    /// Start it. `was_screen_off`: the screen is known to be off now (sleep it again after).
    Go { was_screen_off: bool },
    /// Battery below `min_battery` and not charging.
    LowBattery(String),
    /// The screen is on and another app is in front.
    InUse(String),
}

/// Battery, then (with `defer_if_in_use`) screen and foreground app. Unreadable answers never
/// block a session: they are logged and treated as "fine".
pub fn pre_check(phone: &Phone, daily: &DailySchedule, game: Option<&str>) -> PreCheck {
    match phone.battery() {
        Ok(b) if b.level < daily.min_battery && !b.charging => {
            return PreCheck::LowBattery(format!(
                "battery {}% is below min_battery {}% and not charging",
                b.level, daily.min_battery
            ));
        }
        Ok(_) => {}
        Err(e) => log!(
            "power",
            "WARN {}: cannot read the battery ({e}); not checking it",
            phone.serial
        ),
    }
    let screen = phone.screen_on();
    if screen.is_none() {
        log!(
            "power",
            "WARN {}: cannot read the screen state; assuming it is on",
            phone.serial
        );
    }
    if screen == Some(true) && daily.defer_if_in_use {
        if let Some(pkg) = phone.foreground() {
            // A user app "in front" behind the lock screen is not someone using the phone.
            if !is_idle_package(&pkg, game) && phone.lock_state() != LockState::Locked {
                return PreCheck::InUse(format!("screen on with {pkg} in front"));
            }
        }
    }
    PreCheck::Go {
        was_screen_off: screen == Some(false),
    }
}

// ---------------------------------------------------------------------------------------------
// Wake and restore.

/// Restores the phone when dropped: on a normal return, an error, a cancelled run, a locked
/// phone and during a panic's unwinding alike.
pub struct WakeGuard<'a> {
    phone: Phone<'a>,
    was_screen_off: bool,
    stay_on: Option<u8>,
}

impl<'a> WakeGuard<'a> {
    /// Arm before the first wake command. `stay_on` is the `stay_on_while_plugged_in` value
    /// read before waking (`None`/0: restore with `svc power stayon false`).
    pub fn new(phone: Phone<'a>, was_screen_off: bool, stay_on: Option<u8>) -> Self {
        WakeGuard {
            phone,
            was_screen_off,
            stay_on,
        }
    }

    /// The restore commands, in order.
    pub fn restore_commands(&self) -> Vec<String> {
        let mut cmds = vec![match self.stay_on {
            Some(v) if v > 0 => format!("settings put global stay_on_while_plugged_in {v}"),
            _ => "svc power stayon false".to_string(),
        }];
        if self.was_screen_off {
            cmds.push("input keyevent KEYCODE_SLEEP".to_string());
        }
        cmds
    }
}

impl Drop for WakeGuard<'_> {
    fn drop(&mut self) {
        for cmd in self.restore_commands() {
            if let Err(e) = self.phone.shell(&cmd) {
                log!("power", "WARN {}: restore failed: {e}", self.phone.serial);
            }
        }
    }
}

/// Sleeps up to `d`, returning early when `cancel` is set.
pub fn settle(d: Duration, cancel: &AtomicBool) {
    let until = Instant::now() + d;
    while Instant::now() < until && !cancel.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(20).min(until - Instant::now()));
    }
}

// ---------------------------------------------------------------------------------------------
// PC idle-sleep block.

pub const ES_CONTINUOUS: u32 = 0x8000_0000;
pub const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;

/// `SetThreadExecutionState`, injectable for tests. Returns the previous state, 0 on failure.
pub trait ExecutionState: Send {
    fn set(&self, flags: u32) -> u32;
}

/// The real Windows API (a no-op that reports success elsewhere).
pub struct OsExecutionState;

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn SetThreadExecutionState(es_flags: u32) -> u32;
}

impl ExecutionState for OsExecutionState {
    #[cfg(windows)]
    fn set(&self, flags: u32) -> u32 {
        // SAFETY: SetThreadExecutionState takes a plain flag word, touches no caller memory and
        // only changes the calling thread's power request; any flag value is accepted.
        unsafe { SetThreadExecutionState(flags) }
    }

    #[cfg(not(windows))]
    fn set(&self, _flags: u32) -> u32 {
        ES_CONTINUOUS
    }
}

/// Holds `ES_CONTINUOUS | ES_SYSTEM_REQUIRED` while `update(true)`, releases on `update(false)`
/// and on drop. The state belongs to the calling thread: use it from one thread only.
pub struct KeepAwake {
    backend: Box<dyn ExecutionState>,
    held: bool,
    warned: bool,
}

impl KeepAwake {
    pub fn new(backend: Box<dyn ExecutionState>) -> Self {
        KeepAwake {
            backend,
            held: false,
            warned: false,
        }
    }

    /// Whether the PC is being kept awake now (shown on the dashboard).
    pub fn held(&self) -> bool {
        self.held
    }

    /// Acquires or releases on a change only (no call while the state already matches).
    pub fn update(&mut self, active: bool) {
        if active == self.held {
            return;
        }
        if active {
            if self.backend.set(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) == 0 {
                if !self.warned {
                    log!(
                        "power",
                        "WARN SetThreadExecutionState failed; the PC may sleep"
                    );
                    self.warned = true;
                }
                return;
            }
            self.held = true;
            self.warned = false;
            log!("power", "daily window open: keeping the PC awake");
        } else {
            self.release();
            log!("power", "no daily window open: the PC may sleep again");
        }
    }

    fn release(&mut self) {
        if self.held {
            self.backend.set(ES_CONTINUOUS);
            self.held = false;
        }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
pub mod fake {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Records every `SetThreadExecutionState` call; `fail` makes them return 0.
    #[derive(Clone, Default)]
    pub struct FakeExecState {
        pub calls: Arc<Mutex<Vec<u32>>>,
        pub fail: Arc<AtomicBool>,
    }

    impl FakeExecState {
        pub fn calls(&self) -> Vec<u32> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    impl ExecutionState for FakeExecState {
        fn set(&self, flags: u32) -> u32 {
            if let Ok(mut c) = self.calls.lock() {
                c.push(flags);
            }
            if self.fail.load(Ordering::SeqCst) {
                0
            } else {
                ES_CONTINUOUS
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeExecState;
    use super::*;
    use crate::devices::fake::FakeAdb;

    // --- dumpsys battery -----------------------------------------------------------------

    const BATTERY_A11_USB: &str = "Current Battery Service state:\n  AC powered: false\n  \
        USB powered: true\n  Wireless powered: false\n  Max charging current: 500000\n  \
        Max charging voltage: 5000000\n  Charge counter: 1234567\n  status: 2\n  health: 2\n  \
        present: true\n  level: 18\n  scale: 100\n  voltage: 3812\n  temperature: 290\n  \
        technology: Li-ion\n";

    /// Android 14–16 (e.g. a Motorola g power 2026): adds `Dock powered`, charge counters and
    /// cycle/charging-state lines.
    const BATTERY_A15_UNPLUGGED: &str = "Current Battery Service state:\n  AC powered: false\n  \
        USB powered: false\n  Wireless powered: false\n  Dock powered: false\n  \
        Max charging current: 0\n  Max charging voltage: 0\n  Charge counter: 812000\n  \
        status: 3\n  health: 2\n  present: true\n  level: 22\n  scale: 100\n  voltage: 3700\n  \
        temperature: 251\n  technology: Li-poly\n  Charging state: 1\n  Charging policy: 1\n  \
        Capacity level: 3\n";

    #[test]
    fn battery_parsing() {
        assert_eq!(
            parse_battery(BATTERY_A11_USB),
            Some(Battery {
                level: 18,
                charging: true
            })
        );
        assert_eq!(
            parse_battery(BATTERY_A15_UNPLUGGED),
            Some(Battery {
                level: 22,
                charging: false
            })
        );
        let high = BATTERY_A15_UNPLUGGED.replace("level: 22", "level: 87");
        assert_eq!(
            parse_battery(&high).map(|b| (b.level, b.charging)),
            Some((87, false))
        );
        for (from, to) in [
            ("  AC powered: false", "  AC powered: true"),
            ("  Wireless powered: false", "  Wireless powered: true"),
            ("  Dock powered: false", "  Dock powered: true"),
            ("  status: 3", "  status: 2"),
            ("  status: 3", "  status: 5"),
        ] {
            let text = BATTERY_A15_UNPLUGGED.replace(from, to);
            assert!(parse_battery(&text).expect("battery").charging, "{to}");
        }
        // Status 4 (not charging) while unplugged stays discharging.
        let not_charging = BATTERY_A15_UNPLUGGED.replace("status: 3", "status: 4");
        assert!(!parse_battery(&not_charging).expect("battery").charging);
        // Scale other than 100; updates stopped banner.
        let scaled =
            "Current Battery Service state:\n(UPDATES STOPPED -- use 'reset' to restart)\n  \
            AC powered: false\n  level: 50\n  scale: 200\n";
        assert_eq!(parse_battery(scaled).map(|b| b.level), Some(25));
        // Malformed / missing.
        assert_eq!(parse_battery(""), None);
        assert_eq!(parse_battery("Can't find service: battery\n"), None);
        assert_eq!(parse_battery("  level: abc\n  scale: 100\n"), None);
        assert_eq!(
            parse_battery("  level: 30\n  scale: 0\n").map(|b| b.level),
            Some(30),
            "scale 0 falls back to 100"
        );
    }

    // --- dumpsys power -------------------------------------------------------------------

    const POWER_A11_OFF: &str = "POWER MANAGER (dumpsys power)\n\nPower Manager State:\n  \
        mDirty=0x0\n  mWakefulness=Asleep\n  mWakefulnessChanging=false\n  mIsPowered=false\n  \
        mPlugType=0\n  mBatteryLevel=80\n  mStayOn=false\n  mProximityPositive=false\n  \
        mBootCompleted=true\n  mDisplayPowerRequest=policy=OFF useProximitySensor=false\n\n\
        Display Power: state=OFF\n";

    const POWER_A15_AWAKE: &str = "POWER MANAGER (dumpsys power)\n\nPower Manager State:\n  \
        Settings power_manager_constants:\n    no_cached_wake_locks=true\n  mDirty=0x0\n  \
        mWakefulness=Awake\n  mWakefulnessChanging=false\n  mIsPowered=true\n  mPlugType=2\n  \
        mBatteryLevel=64\n  mDreamsEnabledSetting=false\n  mStayOn=false\n  \
        mWakeLockSummary=0x1\n  mUserActivitySummary=0x1\n  \
        mDisplayGroupPowerStateMapper.getWakefulness(0)=Awake\n\nPowerGroup 0:\n  \
        mWakefulness=Awake\n  mReady=true\n\nDisplay Power: state=ON\n";

    #[test]
    fn screen_state_parsing() {
        assert_eq!(parse_screen_on(POWER_A11_OFF), Some(false));
        assert_eq!(parse_screen_on(POWER_A15_AWAKE), Some(true));
        assert_eq!(
            parse_screen_on(&POWER_A15_AWAKE.replace("mWakefulness=Awake", "mWakefulness=Dozing")),
            Some(false),
            "always-on display is not awake"
        );
        assert_eq!(
            parse_screen_on("  mWakefulness=Dreaming\nDisplay Power: state=ON\n"),
            Some(false),
            "a screensaver is not someone using the phone"
        );
        // Without mWakefulness: the display state, then mInteractive.
        assert_eq!(parse_screen_on("Display Power: state=ON\n"), Some(true));
        assert_eq!(
            parse_screen_on("Display Power: state=DOZE_SUSPEND\n"),
            Some(false)
        );
        assert_eq!(parse_screen_on("  mInteractive=true\n"), Some(true));
        assert_eq!(parse_screen_on("  mInteractive=false\n"), Some(false));
        // Other `state=` tokens are not the display.
        assert_eq!(parse_screen_on("  Wake Lock state=ON\n"), None);
        assert_eq!(parse_screen_on(""), None);
    }

    // --- foreground app ------------------------------------------------------------------

    const ACTIVITIES_A9: &str = "ACTIVITY MANAGER ACTIVITIES (dumpsys activity activities)\n\
        Display #0 (activities from top to bottom):\n  Stack #1:\n    \
        mResumedActivity: ActivityRecord{a1b2c3 u0 com.whatsapp/.HomeActivity t42}\n  \
        mFocusedStack=ActivityStack{12ab stackId=1 type=standard mode=fullscreen visible=true}\n";

    const ACTIVITIES_A15: &str = "ACTIVITY MANAGER ACTIVITIES (dumpsys activity activities)\n\
        Display #0 (activities from top to bottom):\n  * Task{2f1 #15 type=standard \
        A=10234:com.android.chrome}\n    mLastPausedActivity: ActivityRecord{77 u0 \
        com.motorola.launcher3/com.android.launcher3.uioverrides.QuickstepLauncher t5}\n  \
        ResumedActivity: ActivityRecord{2c5b7e1 u0 com.android.chrome/org.chromium.chrome.browser.ChromeTabbedActivity t15}\n\
        \n  topResumedActivity=ActivityRecord{2c5b7e1 u0 com.android.chrome/org.chromium.chrome.browser.ChromeTabbedActivity t15}\n";

    const WINDOWS_A9: &str = "WINDOW MANAGER WINDOWS (dumpsys window windows)\n  \
        mCurrentFocus=Window{4f5e6d7 u0 StatusBar}\n  \
        mFocusedApp=AppWindowToken{3a4f token=Token{7b ActivityRecord{c2 u0 com.miui.home/.launcher.Launcher t3}}}\n";

    const WINDOWS_A16: &str = "WINDOW MANAGER WINDOWS (dumpsys window windows)\n  \
        mCurrentFocus=Window{4f5e6d7 u0 com.google.android.youtube/com.google.android.youtube.app.WatchWhileActivity}\n  \
        mFocusedApp=ActivityRecord{9a u0 com.google.android.youtube/.app.WatchWhileActivity t30}\n";

    #[test]
    fn foreground_parsing() {
        assert_eq!(
            parse_resumed_package(ACTIVITIES_A9).as_deref(),
            Some("com.whatsapp")
        );
        assert_eq!(
            parse_resumed_package(ACTIVITIES_A15).as_deref(),
            Some("com.android.chrome"),
            "topResumedActivity wins over the paused launcher"
        );
        assert_eq!(
            parse_resumed_package("  topResumedActivity=null\n").as_deref(),
            None
        );
        // Window focus fallback: a focus without a package falls through to mFocusedApp.
        assert_eq!(
            parse_focus_package(WINDOWS_A9).as_deref(),
            Some("com.miui.home")
        );
        assert_eq!(
            parse_focus_package(WINDOWS_A16).as_deref(),
            Some("com.google.android.youtube")
        );
        assert_eq!(parse_focus_package("  mCurrentFocus=null\n"), None);
        assert_eq!(parse_focus_package(""), None);
    }

    #[test]
    fn idle_packages() {
        let game = Some("com.openmygame.games.android.fillwordsoffline");
        for pkg in [
            "com.openmygame.games.android.fillwordsoffline",
            "com.google.android.apps.nexuslauncher",
            "com.motorola.launcher3",
            "com.sec.android.app.launcher",
            "com.android.launcher3",
            "com.miui.home",
            "org.fossify.home",
            "com.android.systemui",
            "android",
            "com.android.dreams.basic",
        ] {
            assert!(is_idle_package(pkg, game), "{pkg}");
        }
        for pkg in [
            "com.android.chrome",
            "com.whatsapp",
            "com.google.android.youtube",
            "com.android.settings",
            "com.homedepot.app",
        ] {
            assert!(!is_idle_package(pkg, game), "{pkg}");
        }
        assert!(!is_idle_package("com.other.game", None));
    }

    // --- lock screen ---------------------------------------------------------------------

    const POLICY_A9_LOCKED: &str = "WINDOW MANAGER POLICY STATE (dumpsys window policy)\n    \
        mShowingLockscreen=true mShowingDream=false mDreamingLockscreen=false\n    \
        isStatusBarKeyguard=true\n";

    const POLICY_A9_OPEN: &str = "WINDOW MANAGER POLICY STATE (dumpsys window policy)\n    \
        mShowingLockscreen=false mShowingDream=false mDreamingLockscreen=false\n    \
        isStatusBarKeyguard=false\n";

    /// Android 14–16: KeyguardServiceDelegate + KeyguardStateMonitor (secure PIN keyguard still
    /// showing after `wm dismiss-keyguard`).
    const POLICY_A15_LOCKED: &str = "WINDOW MANAGER POLICY STATE (dumpsys window policy)\n    \
        mSafeMode=false mSystemReady=true mSystemBooted=true\n    \
        mScreenOnEarly=true mScreenOnFully=true\n    mKeyguardDrawComplete=true\n  \
        KeyguardServiceDelegate\n    showing=true\n    inputRestricted=true\n    \
        occluded=false\n    secure=true\n    dreaming=false\n    systemIsReady=true\n    \
        deviceHasKeyguard=true\n    enabled=true\n    offReason=OFF_BECAUSE_OF_USER\n    \
        currentUser=0\n    bootCompleted=true\n    screenState=SCREEN_STATE_ON\n    \
        interactiveState=INTERACTIVE_STATE_AWAKE\n    KeyguardStateMonitor\n      \
        mIsShowing=true\n      mSimSecure=false\n      mInputRestricted=true\n      \
        mTrusted=false\n      mCurrentUserId=0\n";

    #[test]
    fn keyguard_parsing() {
        assert_eq!(parse_keyguard(POLICY_A9_LOCKED), LockState::Locked);
        assert_eq!(parse_keyguard(POLICY_A9_OPEN), LockState::Unlocked);
        assert_eq!(parse_keyguard(POLICY_A15_LOCKED), LockState::Locked);
        let open15 = POLICY_A15_LOCKED
            .replace("showing=true", "showing=false")
            .replace("mIsShowing=true", "mIsShowing=false")
            .replace("secure=true", "secure=false");
        assert_eq!(parse_keyguard(&open15), LockState::Unlocked);
        assert_eq!(
            parse_keyguard("    mShowingLockscreen=false mDreamingLockscreen=true\n"),
            LockState::Locked
        );
        assert_eq!(
            parse_keyguard("  KeyguardController:\n    mKeyguardShowing=true mAodShowing=false\n"),
            LockState::Locked
        );
        // Lookalike keys do not count.
        assert_eq!(
            parse_keyguard("  mAodShowing=true mShowingDream=true isShowing=true\n"),
            LockState::Unknown
        );
        assert_eq!(parse_keyguard(""), LockState::Unknown);
    }

    #[test]
    fn trust_parsing() {
        let a14 = "Trust manager state:\n User \"Owner\" (id=0, flags=0xc13) (current): \
            trusted=false, trustManaged=false, deviceLocked=true, isActiveUnlockRunning=false, \
            strongAuthRequired=0x0\n User \"Work\" (id=10, flags=0x1030) : trusted=false, \
            trustManaged=false, deviceLocked=false\n";
        assert_eq!(parse_trust(a14), LockState::Locked);
        let open = a14.replace("deviceLocked=true", "deviceLocked=false");
        assert_eq!(parse_trust(&open), LockState::Unlocked);
        let no_current = " User \"Owner\" (id=0, flags=0x13): trusted=false, deviceLocked=false\n";
        assert_eq!(parse_trust(no_current), LockState::Unlocked);
        let a16_moto = " User \"Owner\" (id=0, flags=0x4c13) (current): trustState=UNTRUSTED, \
            trustManaged=0, deviceLocked=1, isActiveUnlockRunning=0, strongAuthRequired=0x0\n";
        assert_eq!(parse_trust(a16_moto), LockState::Locked);
        assert_eq!(
            parse_trust(&a16_moto.replace("deviceLocked=1", "deviceLocked=0")),
            LockState::Unlocked
        );
        assert_eq!(
            parse_trust("Can't find service: trust\n"),
            LockState::Unknown
        );
    }

    #[test]
    fn stay_on_parsing() {
        assert_eq!(parse_stay_on("0\n"), Some(0));
        assert_eq!(parse_stay_on("7\n"), Some(7));
        assert_eq!(parse_stay_on("null\n"), None);
        assert_eq!(parse_stay_on("300"), None);
    }

    // --- phone commands ------------------------------------------------------------------

    fn daily(min_battery: u8, defer: bool) -> DailySchedule {
        let mut d: DailySchedule =
            serde_json::from_str(r#"{"levels":5,"sessions":2}"#).expect("daily");
        d.min_battery = min_battery;
        d.defer_if_in_use = defer;
        d
    }

    const GAME: Option<&str> = Some("com.example.game");

    #[test]
    fn pre_checks() {
        let battery = |level: u8, usb: bool| {
            BATTERY_A15_UNPLUGGED
                .replace("level: 22", &format!("level: {level}"))
                .replace(
                    "USB powered: false",
                    if usb {
                        "USB powered: true"
                    } else {
                        "USB powered: false"
                    },
                )
        };
        // Low and unplugged: skipped before anything else is asked.
        let adb = FakeAdb::new(&[("dumpsys battery", 0, &battery(10, false))]);
        let p = Phone::new(&adb, "X");
        assert!(
            matches!(pre_check(&p, &daily(30, true), GAME), PreCheck::LowBattery(s) if s.contains("10%"))
        );
        assert_eq!(adb.calls().len(), 1);

        // Low but charging, screen off: go, and sleep it again afterwards.
        let adb = FakeAdb::new(&[
            ("dumpsys battery", 0, &battery(10, true)),
            ("dumpsys power", 0, POWER_A11_OFF),
        ]);
        assert_eq!(
            pre_check(&Phone::new(&adb, "X"), &daily(30, true), GAME),
            PreCheck::Go {
                was_screen_off: true
            }
        );

        // Screen on, another app in front, unlocked: in use.
        let unlocked = POLICY_A15_LOCKED
            .replace("showing=true", "showing=false")
            .replace("mIsShowing=true", "mIsShowing=false");
        let busy = [
            ("dumpsys battery", 0, battery(80, false)),
            ("dumpsys power", 0, POWER_A15_AWAKE.to_string()),
            ("dumpsys activity activities", 0, ACTIVITIES_A15.to_string()),
            ("dumpsys window policy", 0, unlocked.clone()),
        ];
        let rules: Vec<(&str, i32, &str)> =
            busy.iter().map(|(k, c, o)| (*k, *c, o.as_str())).collect();
        let adb = FakeAdb::new(&rules);
        assert!(matches!(
            pre_check(&Phone::new(&adb, "X"), &daily(30, true), GAME),
            PreCheck::InUse(s) if s.contains("com.android.chrome")
        ));
        // Same phone with defer_if_in_use off: go, screen was on.
        assert_eq!(
            pre_check(&Phone::new(&adb, "X"), &daily(30, false), GAME),
            PreCheck::Go {
                was_screen_off: false
            }
        );

        // The app "in front" behind a lock screen does not count as in use.
        let adb = FakeAdb::new(&[
            ("dumpsys battery", 0, &battery(80, false)),
            ("dumpsys power", 0, POWER_A15_AWAKE),
            ("dumpsys activity activities", 0, ACTIVITIES_A15),
            ("dumpsys window policy", 0, POLICY_A15_LOCKED),
        ]);
        assert!(matches!(
            pre_check(&Phone::new(&adb, "X"), &daily(30, true), GAME),
            PreCheck::Go { .. }
        ));

        // Launcher in front (window fallback): go.
        let adb = FakeAdb::new(&[
            ("dumpsys battery", 0, &battery(80, false)),
            ("dumpsys power", 0, POWER_A15_AWAKE),
            ("dumpsys window windows", 0, WINDOWS_A9),
        ]);
        assert_eq!(
            pre_check(&Phone::new(&adb, "X"), &daily(30, true), GAME),
            PreCheck::Go {
                was_screen_off: false
            }
        );

        // Nothing readable: degrade to go without sleeping the screen afterwards.
        let adb = FakeAdb::new(&[]);
        assert_eq!(
            pre_check(&Phone::new(&adb, "X"), &daily(30, true), GAME),
            PreCheck::Go {
                was_screen_off: false
            }
        );
    }

    #[test]
    fn lock_state_falls_back_to_trust() {
        let adb = FakeAdb::new(&[
            ("dumpsys window policy", 0, "WINDOW MANAGER POLICY STATE\n"),
            (
                "dumpsys trust",
                0,
                " User \"Owner\" (id=0) (current): deviceLocked=true\n",
            ),
        ]);
        assert_eq!(Phone::new(&adb, "X").lock_state(), LockState::Locked);
        let adb = FakeAdb::new(&[("dumpsys window policy", 0, POLICY_A9_OPEN)]);
        assert_eq!(Phone::new(&adb, "X").lock_state(), LockState::Unlocked);
        assert!(!adb.calls().iter().any(|c| c.contains("trust")));
    }

    #[test]
    fn wake_guard_restores_on_every_exit_path() {
        let adb = FakeAdb::new(&[("shell", 0, "")]);
        let phone = Phone::new(&adb, "R1");
        {
            let _g = WakeGuard::new(phone, true, None);
            assert!(phone.wake().is_empty());
        }
        assert_eq!(
            adb.calls(),
            vec![
                "-s R1 shell input keyevent KEYCODE_WAKEUP",
                "-s R1 shell wm dismiss-keyguard",
                "-s R1 shell svc power stayon usb",
                "-s R1 shell svc power stayon false",
                "-s R1 shell input keyevent KEYCODE_SLEEP",
            ]
        );

        // Screen was on and the user had "stay awake" set: put the setting back, no sleep.
        let g = WakeGuard::new(phone, false, Some(3));
        assert_eq!(
            g.restore_commands(),
            vec!["settings put global stay_on_while_plugged_in 3"]
        );
        let g0 = WakeGuard::new(phone, false, Some(0));
        assert_eq!(g0.restore_commands(), vec!["svc power stayon false"]);
        drop((g, g0));

        // A panic while the guard is armed still restores.
        let adb = FakeAdb::new(&[("shell", 0, "")]);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = WakeGuard::new(Phone::new(&adb, "R2"), true, None);
            panic!("bot crashed the manager");
        }));
        assert!(result.is_err());
        assert_eq!(
            adb.calls(),
            vec![
                "-s R2 shell svc power stayon false",
                "-s R2 shell input keyevent KEYCODE_SLEEP"
            ]
        );

        // Failing restore commands are logged, not fatal.
        let adb = FakeAdb::new(&[]);
        drop(WakeGuard::new(Phone::new(&adb, "R3"), true, None));
        assert_eq!(adb.calls().len(), 2);
    }

    // --- KeepAwake -----------------------------------------------------------------------

    #[test]
    fn keep_awake_transitions() {
        let fake = FakeExecState::default();
        let mut k = KeepAwake::new(Box::new(fake.clone()));
        k.update(false);
        assert!(fake.calls().is_empty(), "nothing to release yet");
        k.update(true);
        k.update(true);
        k.update(true);
        assert!(k.held());
        assert_eq!(
            fake.calls(),
            vec![ES_CONTINUOUS | ES_SYSTEM_REQUIRED],
            "held without repeating the call"
        );
        k.update(false);
        k.update(false);
        assert!(!k.held());
        assert_eq!(
            fake.calls(),
            vec![ES_CONTINUOUS | ES_SYSTEM_REQUIRED, ES_CONTINUOUS]
        );
        k.update(true);
        drop(k);
        assert_eq!(
            fake.calls(),
            vec![
                ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
                ES_CONTINUOUS,
                ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
                ES_CONTINUOUS
            ],
            "released on drop"
        );

        // A failed acquire is retried and not counted as held (nothing to release on drop).
        let fake = FakeExecState::default();
        fake.fail.store(true, Ordering::SeqCst);
        let mut k = KeepAwake::new(Box::new(fake.clone()));
        k.update(true);
        assert!(!k.held());
        fake.fail.store(false, Ordering::SeqCst);
        k.update(true);
        assert!(k.held());
        drop(k);
        assert_eq!(fake.calls().len(), 3);
    }

    #[test]
    fn os_execution_state_round_trips() {
        // The real API on this thread: acquire, then release (both report the previous state).
        let os = OsExecutionState;
        assert_ne!(os.set(ES_CONTINUOUS | ES_SYSTEM_REQUIRED), 0);
        assert_ne!(os.set(ES_CONTINUOUS), 0);
    }

    #[test]
    fn settle_stops_on_cancel() {
        let cancel = AtomicBool::new(true);
        let t = Instant::now();
        settle(Duration::from_secs(5), &cancel);
        assert!(t.elapsed() < Duration::from_secs(1));
        settle(Duration::ZERO, &AtomicBool::new(false));
    }
}
