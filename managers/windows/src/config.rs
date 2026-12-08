//! `manager.json`: manager settings, bots to install and run, optional device targets.

use crate::manifest::MANAGER_FLAGS;
use chrono::{NaiveDate, NaiveTime};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const DEFAULT_API_BASE: &str = "https://api.github.com";

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default, PartialOrd, Ord,
)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    #[default]
    Stable,
    Beta,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Beta => "beta",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "stable" => Some(Channel::Stable),
            "beta" => Some(Channel::Beta),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_adb")]
    pub adb_path: String,
    /// Relative paths resolve against the config file's folder. Default: `<config dir>/data`.
    #[serde(default)]
    pub data_dir: Option<PathBuf>,
    /// Name of the environment variable that holds the GitHub token (never the token itself).
    #[serde(default = "default_token_env")]
    pub github_token_env: String,
    #[serde(default = "default_poll")]
    pub poll_interval_secs: u64,
    #[serde(default = "default_parallel")]
    pub max_parallel_devices: usize,
    /// GitHub API base URL (tests and GitHub Enterprise).
    #[serde(default = "default_api_base")]
    pub api_base: String,
    pub bots: Vec<BotConfig>,
    #[serde(default)]
    pub devices: Vec<DeviceConfig>,
    /// Phase 3: upload diagnostic bundles and open `bot-failure` issues (off by default).
    #[serde(default)]
    pub fix_loop: FixLoopConfig,
    /// Phase 3: post-update health gate with automatic rollback (on by default).
    #[serde(default)]
    pub health_check: HealthCheckConfig,
    /// Phase 5: iPhones through go-ios and a preinstalled WebDriverAgent (off by default).
    #[serde(default)]
    pub ios: IosConfig,
    /// Phase 7d: local web dashboard served by `daemon` on `127.0.0.1` (on by default).
    #[serde(default)]
    pub dashboard: DashboardConfig,
}

/// Default dashboard port (`http://127.0.0.1:17823/`).
pub const DEFAULT_DASHBOARD_PORT: u16 = 17823;

/// `dashboard` in `manager.json`. The page binds to `127.0.0.1` only; `port: 0` asks the OS
/// for a free port (tests).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct DashboardConfig {
    pub enabled: bool,
    pub port: u16,
}

impl Default for DashboardConfig {
    fn default() -> Self {
        DashboardConfig {
            enabled: true,
            port: DEFAULT_DASHBOARD_PORT,
        }
    }
}

impl DashboardConfig {
    fn validate(&self, errors: &mut Vec<String>) {
        if self.enabled && self.port != 0 && self.port < 1024 {
            errors.push("dashboard.port must be 1024 or above (or 0 for any free port)".into());
        }
    }
}

/// The installed WDA runner's default bundle id before SideStore appends its team id.
pub const DEFAULT_WDA_BUNDLE_ID: &str = "com.facebook.WebDriverAgentRunner.xctrunner";
/// Ports the go-ios tunnel agent may use per device: the info port plus its userspace
/// listeners (`protocols/ios-host.md` §4.4).
pub const TUNNEL_BLOCK: u16 = 16;

/// `ios` in `manager.json` (`protocols/ios-host.md`, `docs/ios-setup.md`). The manager never
/// handles Apple credentials and never signs anything.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct IosConfig {
    pub enabled: bool,
    /// Pinned go-ios v1.3.2 `ios.exe` (a bare name is looked up on PATH).
    pub tool_path: String,
    /// Optional pinned pymobiledevice3 11.70.0, used only for `provision list` (signing expiry).
    pub provision_tool_path: Option<String>,
    /// Host ports for WDA forwards, one per iPhone.
    pub wda_port_range: [u16; 2],
    /// Tunnel-agent ports: a block of 16 per iPhone (info port plus userspace listeners).
    pub tunnel_port_range: [u16; 2],
    /// Runner bundle id as built (SideStore usually appends `.<TEAMID>`).
    pub wda_bundle_id: String,
    /// SideStore's team-id suffix, if known: the runner is then `<wda_bundle_id>.<suffix>`.
    pub wda_bundle_suffix: Option<String>,
    /// Developer disk image cache. Default `<data_dir>/ios/devimages`; a relative path is
    /// resolved against `data_dir`.
    pub ddi_cache_dir: Option<PathBuf>,
    /// Warn when WDA's signature expires within this many hours.
    pub expiry_warn_hours: u64,
}

impl Default for IosConfig {
    fn default() -> Self {
        IosConfig {
            enabled: false,
            tool_path: "ios".into(),
            provision_tool_path: None,
            wda_port_range: [8100, 8199],
            tunnel_port_range: [61100, 61900],
            wda_bundle_id: DEFAULT_WDA_BUNDLE_ID.into(),
            wda_bundle_suffix: None,
            ddi_cache_dir: None,
            expiry_warn_hours: 24,
        }
    }
}

impl IosConfig {
    /// Runner ids to prefer, most specific first: `<id>.<suffix>` (when set), then `<id>`.
    pub fn preferred_runner_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(s) = &self.wda_bundle_suffix {
            out.push(format!("{}.{s}", self.wda_bundle_id));
        }
        out.push(self.wda_bundle_id.clone());
        out
    }

    /// How many iPhones the port ranges have room for.
    pub fn device_slots(&self) -> usize {
        let len = |r: [u16; 2]| usize::from(r[1].saturating_sub(r[0])) + 1;
        let wda = len(self.wda_port_range);
        let tunnel = len(self.tunnel_port_range) / usize::from(TUNNEL_BLOCK);
        wda.min(tunnel)
    }

    fn validate(&self, errors: &mut Vec<String>) {
        if self.tool_path.trim().is_empty() {
            errors.push("ios.tool_path is empty".into());
        }
        if self
            .provision_tool_path
            .as_ref()
            .is_some_and(|p| p.trim().is_empty())
        {
            errors.push("ios.provision_tool_path is empty (leave it out to disable)".into());
        }
        let range = |name: &str, r: [u16; 2], min_len: u32, errors: &mut Vec<String>| {
            if r[0] > r[1] {
                errors.push(format!("ios.{name} start must not be above its end"));
            } else if r[0] < 1024 {
                errors.push(format!("ios.{name} must start at 1024 or above"));
            } else if u32::from(r[1] - r[0]) + 1 < min_len {
                errors.push(format!("ios.{name} must hold at least {min_len} ports"));
            }
        };
        range("wda_port_range", self.wda_port_range, 1, errors);
        range(
            "tunnel_port_range",
            self.tunnel_port_range,
            u32::from(TUNNEL_BLOCK),
            errors,
        );
        let (w, t) = (self.wda_port_range, self.tunnel_port_range);
        if w[0] <= t[1] && t[0] <= w[1] {
            errors.push("ios.wda_port_range and ios.tunnel_port_range overlap".into());
        }
        if !crate::manifest::is_bundle_id(&self.wda_bundle_id) {
            errors.push("ios.wda_bundle_id must be a bundle identifier".into());
        }
        if let Some(s) = &self.wda_bundle_suffix {
            if s.is_empty() || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                errors.push(
                    "ios.wda_bundle_suffix must be letters, digits or '-' (a team id)".into(),
                );
            }
        }
        if self.expiry_warn_hours == 0 || self.expiry_warn_hours > 24 * 7 {
            errors.push("ios.expiry_warn_hours must be between 1 and 168".into());
        }
    }
}

/// Outcomes a run can end with (contract exit names plus the manager's own).
pub const RUN_OUTCOMES: &[&str] = &[
    "ok",
    "error",
    "bad_args",
    "device",
    "stuck",
    "unsupported_game",
    "root_required",
    "timeout",
    "cancelled",
    "spawn_error",
];

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct FixLoopConfig {
    pub enabled: bool,
    /// `owner/repo` that receives the bundles in a draft release. When unset, the bot's own
    /// repo is used (that needs `contents: write` on the bot repo; see `protocols/fix-loop.md`).
    pub diagnostics_repo: Option<String>,
    /// Name of the environment variable holding a separate token used only for the bundle
    /// calls on the diagnostics repo (draft release lookup/create, asset upload/delete). Lets
    /// the main token stay read-only on code. Unset: the main `github_token_env` token is used.
    pub diagnostics_token_env: Option<String>,
    pub draft_release_tag: String,
    /// Labels for new issues. The first one is the queue label the fix loop polls.
    pub issue_labels: Vec<String>,
    /// No second issue (and at most one occurrence comment) per fingerprint within this window.
    pub dedup_window_secs: u64,
    pub max_bundle_bytes: u64,
}

impl Default for FixLoopConfig {
    fn default() -> Self {
        FixLoopConfig {
            enabled: false,
            diagnostics_repo: None,
            diagnostics_token_env: None,
            draft_release_tag: "diagnostics".into(),
            issue_labels: vec!["bot-failure".into()],
            dedup_window_secs: 86_400,
            max_bundle_bytes: 10 * 1024 * 1024,
        }
    }
}

impl FixLoopConfig {
    /// The label that marks the fix-loop queue (`bot-failure` by default).
    pub fn queue_label(&self) -> &str {
        self.issue_labels
            .first()
            .map(String::as_str)
            .unwrap_or("bot-failure")
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct HealthCheckConfig {
    pub enabled: bool,
    /// Clean runs a newly installed version needs before it counts as healthy.
    pub min_success_runs: u32,
    /// Consecutive failed runs that roll a new version back (when a previous one exists).
    pub max_failures_before_rollback: u32,
    /// Outcomes that count as a failure. `device` and `cancelled` are left out on purpose: an
    /// unplugged phone or a Ctrl-C says nothing about the bot version.
    pub rollback_on_outcomes: Vec<String>,
}

impl Default for HealthCheckConfig {
    fn default() -> Self {
        HealthCheckConfig {
            enabled: true,
            min_success_runs: 1,
            max_failures_before_rollback: 2,
            rollback_on_outcomes: ["error", "bad_args", "stuck", "timeout"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotConfig {
    pub name: String,
    /// `owner/repo` on GitHub.
    pub repo: String,
    #[serde(default)]
    pub channel: Channel,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Extra bot flags, appended after the contract flags.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Bot flag that receives a persistent per-bot, per-device folder under
    /// `<data_dir>/persistent/` (for example `--level-pack-dir`), kept across runs and versions.
    #[serde(default)]
    pub persistent_data_dir: Option<String>,
    #[serde(default)]
    pub max_levels: Option<u64>,
    /// In-game level to reach and stop at (`--target-level`); `0` or absent means none.
    #[serde(default)]
    pub target_level: Option<u32>,
    #[serde(default)]
    pub input_mode: Option<String>,
    #[serde(default = "default_max_run")]
    pub max_run_secs: u64,
    #[serde(default = "default_stall")]
    pub stall_timeout_secs: u64,
    #[serde(default)]
    pub schedule: Schedule,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// Start a run at most once every N minutes (counted from the previous start).
    #[serde(default)]
    pub every_minutes: Option<u64>,
    /// Daily local-time windows `"HH:MM-HH:MM"` (may cross midnight). Runs start only inside
    /// a window. Without `every_minutes`, one run per window.
    #[serde(default)]
    pub windows: Vec<String>,
    /// Phase 7: daily level quota in random sessions inside `windows` (see `daily.rs`).
    /// Requires `windows`, excludes `every_minutes`. Absent means the behavior above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daily: Option<DailySchedule>,
}

/// Day of the week in `daily.days`: `mon` ... `sun`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl Weekday {
    pub const ALL: [Weekday; 7] = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];

    pub fn from_chrono(d: chrono::Weekday) -> Self {
        match d {
            chrono::Weekday::Mon => Weekday::Mon,
            chrono::Weekday::Tue => Weekday::Tue,
            chrono::Weekday::Wed => Weekday::Wed,
            chrono::Weekday::Thu => Weekday::Thu,
            chrono::Weekday::Fri => Weekday::Fri,
            chrono::Weekday::Sat => Weekday::Sat,
            chrono::Weekday::Sun => Weekday::Sun,
        }
    }
}

/// A number (`5`) or an inclusive `[min, max]` range (`[3, 5]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RangeRepr", into = "RangeRepr")]
pub struct RangeSpec {
    pub min: u32,
    pub max: u32,
}

impl RangeSpec {
    pub const fn exactly(n: u32) -> Self {
        RangeSpec { min: n, max: n }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum RangeRepr {
    One(u32),
    Two([u32; 2]),
}

impl From<RangeRepr> for RangeSpec {
    fn from(r: RangeRepr) -> Self {
        match r {
            RangeRepr::One(n) => RangeSpec::exactly(n),
            RangeRepr::Two([min, max]) => RangeSpec { min, max },
        }
    }
}

impl From<RangeSpec> for RangeRepr {
    fn from(r: RangeSpec) -> Self {
        if r.min == r.max {
            RangeRepr::One(r.min)
        } else {
            RangeRepr::Two([r.min, r.max])
        }
    }
}

/// `schedule.daily`: a random level total per day, played in several sessions at random
/// times inside the bot's windows (`docs/manager-plan.md` Phase 7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailySchedule {
    /// Daily switch, separate from the bot's `enabled`: off stops scheduled sessions only.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Run days.
    #[serde(default = "all_weekdays")]
    pub days: Vec<Weekday>,
    /// Random rest days per ISO week, picked from `days`.
    #[serde(default = "zero_range")]
    pub rest_days_per_week: RangeSpec,
    /// Levels per day.
    pub levels: RangeSpec,
    /// Sessions per day.
    pub sessions: RangeSpec,
    #[serde(default = "default_min_gap")]
    pub min_gap_minutes: u32,
    #[serde(default = "default_min_battery")]
    pub min_battery: u8,
    #[serde(default = "yes")]
    pub defer_if_in_use: bool,
    /// One-off local dates (`YYYY-MM-DD`) with no scheduled sessions.
    #[serde(default)]
    pub skip_dates: Vec<String>,
}

impl DailySchedule {
    /// Parses one `skip_dates` entry; only the canonical `YYYY-MM-DD` form is accepted.
    pub fn parse_date(s: &str) -> Option<NaiveDate> {
        NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .ok()
            .filter(|d| d.format("%Y-%m-%d").to_string() == s)
    }

    pub fn skips(&self, date: NaiveDate) -> bool {
        self.skip_dates
            .iter()
            .any(|s| Self::parse_date(s) == Some(date))
    }

    fn validate(&self, schedule: &Schedule, p: &str, errors: &mut Vec<String>) {
        let p = format!("{p}: schedule.daily");
        if schedule.windows.is_empty() {
            errors.push(format!("{p} needs schedule.windows"));
        }
        if schedule.every_minutes.is_some() {
            errors.push(format!(
                "{p} cannot be combined with schedule.every_minutes"
            ));
        }
        for (name, r) in [
            ("levels", self.levels),
            ("sessions", self.sessions),
            ("rest_days_per_week", self.rest_days_per_week),
        ] {
            if r.min > r.max {
                errors.push(format!("{p}.{name}: min {} is above max {}", r.min, r.max));
            }
        }
        if self.levels.min == 0 {
            errors.push(format!("{p}.levels must be at least 1"));
        }
        if self.sessions.min == 0 {
            errors.push(format!("{p}.sessions must be at least 1"));
        }
        if self.rest_days_per_week.max > 7 {
            errors.push(format!("{p}.rest_days_per_week must be at most 7"));
        }
        if self.days.is_empty() {
            errors.push(format!("{p}.days is empty"));
        }
        let mut seen = HashSet::new();
        for d in &self.days {
            if !seen.insert(*d) {
                errors.push(format!("{p}.days: duplicate day {d:?}"));
            }
        }
        if self.min_gap_minutes == 0 || self.min_gap_minutes > 24 * 60 {
            errors.push(format!("{p}.min_gap_minutes must be between 1 and 1440"));
        }
        if self.min_battery > 100 {
            errors.push(format!("{p}.min_battery must be at most 100"));
        }
        for s in &self.skip_dates {
            if Self::parse_date(s).is_none() {
                errors.push(format!("{p}.skip_dates: {s:?} must be YYYY-MM-DD"));
            }
        }
    }
}

fn all_weekdays() -> Vec<Weekday> {
    Weekday::ALL.to_vec()
}
fn zero_range() -> RangeSpec {
    RangeSpec::exactly(0)
}
fn default_min_gap() -> u32 {
    20
}
fn default_min_battery() -> u8 {
    30
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    pub serial: String,
    /// `adb connect <serial>` before discovery (TCP targets such as `127.0.0.1:16480`).
    #[serde(default)]
    pub auto_connect: bool,
    /// su binary to try first (for example `/system/xbin/mu_bak` on MuMu).
    #[serde(default)]
    pub su: Option<String>,
    #[serde(default)]
    pub channel_override: Option<Channel>,
    #[serde(default)]
    pub allow_untested_version: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Only these bots run on this device (default: all bots).
    #[serde(default)]
    pub bots: Option<Vec<String>>,
}

fn default_adb() -> String {
    "adb".into()
}
fn default_token_env() -> String {
    "BOT_MANAGER_GITHUB_TOKEN".into()
}
fn default_poll() -> u64 {
    900
}
fn default_parallel() -> usize {
    4
}
fn default_api_base() -> String {
    DEFAULT_API_BASE.into()
}
fn default_max_run() -> u64 {
    4 * 3600
}
fn default_stall() -> u64 {
    600
}
fn yes() -> bool {
    true
}

impl Config {
    /// Reads, validates and resolves `data_dir` against the config file's folder.
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        Self::load_text(path, &text)
    }

    /// `load` for text already read from `path`.
    pub fn load_text(path: &Path, text: &str) -> Result<Self, String> {
        let mut cfg = Self::parse(text).map_err(|e| format!("{}: {e}", path.display()))?;
        let base = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let data = match cfg.data_dir.take() {
            Some(d) if d.is_absolute() => d,
            Some(d) => base.join(d),
            None => base.join("data"),
        };
        cfg.data_dir = Some(std::path::absolute(&data).unwrap_or(data));
        Ok(cfg)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let cfg: Config =
            serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn data_dir(&self) -> PathBuf {
        self.data_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("data"))
    }

    /// Developer disk image cache (`ios.ddi_cache_dir`, default `<data_dir>/ios/devimages`).
    pub fn ios_ddi_dir(&self) -> PathBuf {
        match &self.ios.ddi_cache_dir {
            Some(d) if d.is_absolute() => d.clone(),
            Some(d) => self.data_dir().join(d),
            None => self.data_dir().join("ios").join("devimages"),
        }
    }

    pub fn bot(&self, name: &str) -> Option<&BotConfig> {
        self.bots.iter().find(|b| b.name == name)
    }

    pub fn device(&self, serial: &str) -> Option<&DeviceConfig> {
        self.devices.iter().find(|d| d.serial == serial)
    }

    /// Channels in use for a bot: its own plus any device `channel_override` that runs it.
    pub fn channels_for(&self, bot: &BotConfig) -> Vec<Channel> {
        let mut out = vec![bot.channel];
        for d in &self.devices {
            if let Some(c) = d.channel_override {
                if d.enabled && d.runs_bot(&bot.name) && !out.contains(&c) {
                    out.push(c);
                }
            }
        }
        out.sort();
        out
    }

    /// Whether the manager may use a device: every device when `devices` is empty, otherwise
    /// only the listed, enabled ones.
    pub fn uses_device(&self, serial: &str) -> bool {
        self.devices.is_empty() || self.device(serial).is_some_and(|c| c.enabled)
    }

    /// Enabled bots configured to run on a device (optionally only one by name).
    pub fn bots_for(&self, serial: &str, only: Option<&str>) -> Vec<&BotConfig> {
        let dev = self.device(serial);
        self.bots
            .iter()
            .filter(|b| b.enabled && only.is_none_or(|o| o == b.name))
            .filter(|b| dev.is_none_or(|d| d.runs_bot(&b.name)))
            .collect()
    }

    /// The bot's channel on a device (`channel_override` wins).
    pub fn channel_for(&self, serial: &str, bot: &BotConfig) -> Channel {
        self.device(serial)
            .and_then(|d| d.channel_override)
            .unwrap_or(bot.channel)
    }

    fn validate(&self) -> Result<(), String> {
        let mut errors = Vec::new();
        if self.adb_path.trim().is_empty() {
            errors.push("adb_path is empty".to_string());
        }
        if !is_env_name(&self.github_token_env) {
            errors.push("github_token_env must be an environment variable name".into());
        }
        if self.max_parallel_devices == 0 {
            errors.push("max_parallel_devices must be at least 1".into());
        }
        if self.poll_interval_secs < 60 {
            errors.push("poll_interval_secs must be at least 60".into());
        }
        if !(self.api_base.starts_with("https://") || self.api_base.starts_with("http://")) {
            errors.push("api_base must be an http(s) URL".into());
        }
        if self.bots.is_empty() {
            errors.push("bots is empty".into());
        }
        let mut names = HashSet::new();
        for b in &self.bots {
            let p = format!("bots[{}]", b.name);
            if b.name.is_empty()
                || !b
                    .name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            {
                errors.push(format!("{p}: name must match [a-z0-9-]+"));
            }
            if !names.insert(b.name.clone()) {
                errors.push(format!("{p}: duplicate bot name"));
            }
            if !is_repo(&b.repo) {
                errors.push(format!("{p}: repo must be owner/repo"));
            }
            if let Some(m) = &b.input_mode {
                if !matches!(m.as_str(), "auto" | "inject" | "root-evdev" | "adb" | "wda") {
                    errors.push(format!(
                        "{p}: input_mode must be auto, inject, root-evdev, adb or wda"
                    ));
                }
            }
            for a in &b.extra_args {
                let flag = a.split('=').next().unwrap_or_default();
                if MANAGER_FLAGS.contains(&flag) {
                    errors.push(format!(
                        "{p}: extra_args may not set {flag} (the manager sets it)"
                    ));
                }
            }
            if let Some(flag) = &b.persistent_data_dir {
                if !flag.starts_with("--") || MANAGER_FLAGS.contains(&flag.as_str()) {
                    errors.push(format!(
                        "{p}: persistent_data_dir must be a bot flag such as --level-pack-dir"
                    ));
                }
            }
            if b.max_run_secs == 0 || b.stall_timeout_secs == 0 {
                errors.push(format!(
                    "{p}: max_run_secs and stall_timeout_secs must be positive"
                ));
            }
            if let Err(e) = b.schedule.parsed() {
                errors.push(format!("{p}: schedule: {e}"));
            }
            if b.schedule.every_minutes == Some(0) {
                errors.push(format!("{p}: schedule.every_minutes must be positive"));
            }
            if let Some(d) = &b.schedule.daily {
                d.validate(&b.schedule, &p, &mut errors);
            }
        }
        let mut serials = HashSet::new();
        for d in &self.devices {
            let p = format!("devices[{}]", d.serial);
            if d.serial.trim().is_empty() || d.serial.contains(char::is_whitespace) {
                errors.push(format!("{p}: serial is empty or has spaces"));
            }
            if !serials.insert(d.serial.clone()) {
                errors.push(format!("{p}: duplicate serial"));
            }
            if let Some(su) = &d.su {
                if !is_safe_su(su) {
                    errors.push(format!(
                        "{p}: su must be a plain path such as /system/xbin/mu_bak"
                    ));
                }
            }
            for b in d.bots.iter().flatten() {
                if !names.contains(b) {
                    errors.push(format!("{p}: unknown bot {b}"));
                }
            }
        }
        self.fix_loop.validate(&mut errors);
        self.health_check.validate(&mut errors);
        self.ios.validate(&mut errors);
        self.dashboard.validate(&mut errors);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

impl FixLoopConfig {
    fn validate(&self, errors: &mut Vec<String>) {
        if let Some(r) = &self.diagnostics_repo {
            if !is_repo(r) {
                errors.push("fix_loop.diagnostics_repo must be owner/repo".into());
            }
        }
        if let Some(e) = &self.diagnostics_token_env {
            if !is_env_name(e) {
                errors.push(
                    "fix_loop.diagnostics_token_env must be an environment variable name".into(),
                );
            }
        }
        let t = &self.draft_release_tag;
        if t.is_empty()
            || t.len() > 100
            || t.starts_with(['.', '-'])
            || !t
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        {
            errors.push("fix_loop.draft_release_tag must match [A-Za-z0-9._-]+".into());
        }
        if self.issue_labels.is_empty() {
            errors.push("fix_loop.issue_labels is empty".into());
        }
        for l in &self.issue_labels {
            if l.trim().is_empty()
                || l.trim() != l
                || l.chars().count() > 50
                || l.contains(',')
                || l.chars().any(char::is_control)
            {
                errors.push(format!(
                    "fix_loop.issue_labels: {l:?} must be 1-50 characters, no commas"
                ));
            }
        }
        if !(64 * 1024..=1 << 30).contains(&self.max_bundle_bytes) {
            errors.push("fix_loop.max_bundle_bytes must be between 65536 and 1073741824".into());
        }
    }
}

impl HealthCheckConfig {
    fn validate(&self, errors: &mut Vec<String>) {
        if self.min_success_runs == 0 {
            errors.push("health_check.min_success_runs must be at least 1".into());
        }
        if self.max_failures_before_rollback == 0 {
            errors.push("health_check.max_failures_before_rollback must be at least 1".into());
        }
        for o in &self.rollback_on_outcomes {
            if o == "ok" || !RUN_OUTCOMES.contains(&o.as_str()) {
                errors.push(format!(
                    "health_check.rollback_on_outcomes: {o:?} is not a failure outcome"
                ));
            }
        }
    }
}

impl DeviceConfig {
    pub fn runs_bot(&self, bot: &str) -> bool {
        self.bots
            .as_ref()
            .is_none_or(|b| b.iter().any(|x| x == bot))
    }
}

/// Parsed daily window in local time; `start > end` crosses midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub start: NaiveTime,
    pub end: NaiveTime,
}

impl Schedule {
    pub fn parsed(&self) -> Result<Vec<Window>, String> {
        self.windows
            .iter()
            .map(|w| {
                let (a, b) = w
                    .split_once('-')
                    .ok_or_else(|| format!("window {w:?} must be HH:MM-HH:MM"))?;
                let t = |s: &str| {
                    NaiveTime::parse_from_str(s.trim(), "%H:%M")
                        .map_err(|_| format!("window {w:?} must be HH:MM-HH:MM"))
                };
                let (start, end) = (t(a)?, t(b)?);
                if start == end {
                    return Err(format!("window {w:?} is empty"));
                }
                Ok(Window { start, end })
            })
            .collect()
    }
}

pub fn is_safe_su(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '.'))
}

/// An environment variable name (never a token value): `[A-Za-z0-9_]+`.
fn is_env_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_repo(s: &str) -> bool {
    let ok = |p: &str| {
        !p.is_empty()
            && p != "."
            && p != ".."
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    matches!(s.split_once('/'), Some((o, r)) if ok(o) && ok(r))
}

// ---------------------------------------------------------------------------------------------
// Validated config edits (the `schedule` command; the Phase 7d dashboard reuses them).

/// Top-level settings the daemon reads only at start: a live reload logs that they need a
/// restart instead of applying them.
pub const RESTART_KEYS: &[&str] = &[
    "adb_path",
    "data_dir",
    "github_token_env",
    "api_base",
    "fix_loop",
    "health_check",
    "ios",
    "dashboard",
];

fn parse_value(text: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())
}

/// `RESTART_KEYS` whose value differs between two config texts (both assumed valid).
pub fn restart_only_changes(old: &str, new: &str) -> Vec<&'static str> {
    let (Ok(a), Ok(b)) = (parse_value(old), parse_value(new)) else {
        return Vec::new();
    };
    RESTART_KEYS
        .iter()
        .copied()
        .filter(|k| a.get(k) != b.get(k))
        .collect()
}

/// Reads the raw config file, applies `mutate` to its JSON, validates the result with
/// `Config::parse` and writes it atomically (temp file and rename). Nothing is written when
/// the mutation fails or changes nothing, the result is invalid, or the file changed while it
/// was being edited. Fields the edit does not touch are kept; keys are written in sorted
/// order. Returns the validated config (its `data_dir` is not resolved; use `Config::load`).
pub fn update_file<F>(path: &Path, mutate: F) -> Result<Config, String>
where
    F: FnOnce(&mut serde_json::Value) -> Result<(), String>,
{
    let before = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let text = String::from_utf8(before.clone())
        .map_err(|_| format!("{}: not UTF-8 text", path.display()))?;
    let original = parse_value(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut value = original.clone();
    mutate(&mut value)?;
    if value == original {
        return Config::parse(&text).map_err(|e| format!("{}: {e}", path.display()));
    }
    let mut out = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
    out.push('\n');
    let cfg =
        Config::parse(&out).map_err(|e| format!("the edit would make the config invalid: {e}"))?;
    let now = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    if now != before {
        return Err(format!(
            "{} changed while it was being edited; try again",
            path.display()
        ));
    }
    crate::util::write_atomic(path, out.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(cfg)
}

type JsonMap = serde_json::Map<String, serde_json::Value>;

/// The raw JSON object of bot `bot` in a config value.
fn bot_entry<'a>(
    v: &'a mut serde_json::Value,
    bot: &str,
    path: &Path,
) -> Result<&'a mut serde_json::Value, String> {
    v.get_mut("bots")
        .and_then(serde_json::Value::as_array_mut)
        .and_then(|bots| {
            bots.iter_mut()
                .find(|b| b.get("name").and_then(serde_json::Value::as_str) == Some(bot))
        })
        .ok_or_else(|| format!("no bot named {bot} in {}", path.display()))
}

/// The bot's existing `schedule.daily` object.
fn daily_entry<'a>(entry: &'a mut serde_json::Value, bot: &str) -> Result<&'a mut JsonMap, String> {
    entry
        .get_mut("schedule")
        .and_then(|s| s.get_mut("daily"))
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| format!("bot {bot} has no schedule.daily"))
}

/// `schedule.daily` fields the dashboard may edit (`update_bot_schedule`).
pub const DAILY_SETTING_KEYS: &[&str] = &[
    "enabled",
    "days",
    "levels",
    "sessions",
    "rest_days_per_week",
    "min_gap_minutes",
    "min_battery",
    "defer_if_in_use",
    "skip_dates",
];

/// Replaces a bot's `schedule.windows` (when given) and the `schedule.daily` fields in `daily`
/// (keys from `DAILY_SETTING_KEYS`; a missing `daily` object is created). The result is
/// validated by `Config::parse` before the atomic write; nothing is written when it is invalid.
pub fn update_bot_schedule(
    path: &Path,
    bot: &str,
    windows: Option<&[String]>,
    daily: &JsonMap,
) -> Result<Config, String> {
    if let Some(k) = daily
        .keys()
        .find(|k| !DAILY_SETTING_KEYS.contains(&k.as_str()))
    {
        return Err(format!("unknown daily setting {k:?}"));
    }
    update_file(path, |v| {
        let entry = bot_entry(v, bot, path)?;
        let obj = entry
            .as_object_mut()
            .ok_or_else(|| format!("bot {bot} is not an object"))?;
        let schedule = obj
            .entry("schedule")
            .or_insert_with(|| serde_json::Value::Object(JsonMap::new()))
            .as_object_mut()
            .ok_or_else(|| format!("bot {bot}: schedule is not an object"))?;
        if let Some(w) = windows {
            schedule.insert("windows".into(), serde_json::json!(w));
        }
        if !daily.is_empty() {
            let d = schedule
                .entry("daily")
                .or_insert_with(|| serde_json::Value::Object(JsonMap::new()))
                .as_object_mut()
                .ok_or_else(|| format!("bot {bot}: schedule.daily is not an object"))?;
            for (k, val) in daily {
                d.insert(k.clone(), val.clone());
            }
        }
        Ok(())
    })
}

/// Adds (`skip: true`) or removes a local date (`YYYY-MM-DD`) in a bot's
/// `schedule.daily.skip_dates`. Returns whether the file changed.
pub fn set_skip_date(path: &Path, bot: &str, date: &str, skip: bool) -> Result<bool, String> {
    if DailySchedule::parse_date(date).is_none() {
        return Err(format!("date {date:?} must be YYYY-MM-DD"));
    }
    let mut changed = false;
    update_file(path, |v| {
        let daily = daily_entry(bot_entry(v, bot, path)?, bot)?;
        let list = daily
            .entry("skip_dates")
            .or_insert_with(|| serde_json::Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or_else(|| format!("bot {bot}: skip_dates is not a list"))?;
        let has = list.iter().any(|d| d.as_str() == Some(date));
        if skip && !has {
            list.push(serde_json::Value::String(date.into()));
            list.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            changed = true;
        } else if !skip && has {
            list.retain(|d| d.as_str() != Some(date));
            changed = true;
        }
        Ok(())
    })?;
    Ok(changed)
}

/// Sets `schedule.daily.enabled` of one bot in the config file. Returns whether it changed.
pub fn set_daily_enabled(path: &Path, bot: &str, enabled: bool) -> Result<bool, String> {
    let mut changed = false;
    update_file(path, |v| {
        let daily = daily_entry(bot_entry(v, bot, path)?, bot)?;
        let was = daily
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        changed = was != enabled;
        if changed {
            daily.insert("enabled".into(), serde_json::Value::Bool(enabled));
        }
        Ok(())
    })?;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const EXAMPLE: &str = include_str!("../manager.example.json");

    #[test]
    fn example_config_parses_with_defaults() {
        let cfg = Config::parse(EXAMPLE).expect("example");
        let fw = cfg.bot("fillwords").expect("fillwords");
        assert_eq!(fw.repo, "vkhoahuynh-droid/fillwords");
        assert_eq!(cfg.github_token_env, "BOT_MANAGER_GITHUB_TOKEN");
        assert!(cfg.device("127.0.0.1:16480").expect("mumu").auto_connect);
        assert!(!fw.schedule.parsed().expect("windows").is_empty());
        assert!(
            !cfg.fix_loop.enabled,
            "the example ships with the fix loop off"
        );
        assert!(cfg.fix_loop.diagnostics_repo.is_some());
        assert_eq!(
            cfg.fix_loop.diagnostics_token_env, None,
            "the example falls back to the main token"
        );
        assert_eq!(cfg.health_check, HealthCheckConfig::default());
        assert_eq!(fw.target_level, Some(0), "0 in the example means no target");
        assert!(!cfg.ios.enabled, "the example ships with iOS off");
        assert_eq!(cfg.ios.tool_path, "ios");
        assert_eq!(cfg.ios.wda_port_range, [8100, 8199]);
        assert_eq!(cfg.ios.tunnel_port_range, [61100, 61900]);
        assert_eq!(cfg.ios.wda_bundle_id, DEFAULT_WDA_BUNDLE_ID);
        assert_eq!(cfg.ios.provision_tool_path, None);
        assert_eq!(cfg.ios.expiry_warn_hours, 24);
        assert_eq!(cfg.dashboard, DashboardConfig::default());
        assert_eq!(cfg.dashboard.port, DEFAULT_DASHBOARD_PORT);
        assert_eq!(
            fw.schedule.every_minutes, None,
            "daily excludes every_minutes"
        );
        let daily = fw.schedule.daily.as_ref().expect("example schedule.daily");
        assert!(daily.enabled);
        assert_eq!(daily.days, Weekday::ALL.to_vec());
        assert_eq!(daily.rest_days_per_week, RangeSpec { min: 0, max: 1 });
        assert_eq!(daily.levels, RangeSpec { min: 20, max: 30 });
        assert_eq!(daily.sessions, RangeSpec { min: 2, max: 4 });
        assert_eq!(daily.min_gap_minutes, 45);
        assert_eq!(daily.min_battery, 30);
        assert!(daily.defer_if_in_use);
        assert!(daily.skip_dates.is_empty());
    }

    #[test]
    fn ios_section_defaults_and_overrides() {
        let cfg = Config::parse(r#"{"bots":[{"name":"a","repo":"o/a"}]}"#).expect("cfg");
        assert_eq!(cfg.ios, IosConfig::default());
        assert!(!cfg.ios.enabled);
        assert_eq!(
            cfg.ios.device_slots(),
            50,
            "100 WDA ports, 801/16 tunnel blocks"
        );
        assert_eq!(
            cfg.ios.preferred_runner_ids(),
            vec!["com.facebook.WebDriverAgentRunner.xctrunner"]
        );
        let mut c = cfg.clone();
        c.data_dir = Some(PathBuf::from(r"C:\m\data"));
        assert_eq!(c.ios_ddi_dir(), PathBuf::from(r"C:\m\data\ios\devimages"));

        let cfg = Config::parse(
            r#"{"bots":[{"name":"a","repo":"o/a","input_mode":"wda"}],
                "ios":{"enabled":true,"tool_path":"C:\\tools\\go-ios\\1.3.2\\ios.exe",
                       "provision_tool_path":"C:\\venv\\Scripts\\pymobiledevice3.exe",
                       "wda_port_range":[8100,8101],"tunnel_port_range":[61100,61131],
                       "wda_bundle_suffix":"AB12CD34EF","ddi_cache_dir":"ddi","expiry_warn_hours":48}}"#,
        )
        .expect("ios cfg");
        assert!(cfg.ios.enabled);
        assert_eq!(cfg.bots[0].input_mode.as_deref(), Some("wda"));
        assert_eq!(cfg.ios.device_slots(), 2);
        assert_eq!(
            cfg.ios.preferred_runner_ids(),
            vec![
                "com.facebook.WebDriverAgentRunner.xctrunner.AB12CD34EF",
                "com.facebook.WebDriverAgentRunner.xctrunner"
            ]
        );
        assert_eq!(cfg.ios_ddi_dir(), PathBuf::from("data").join("ddi"));
    }

    #[test]
    fn rejects_bad_ios_sections() {
        let cases = [
            (
                r#"{"wda_port_range":[8200,8100]}"#,
                "start must not be above",
            ),
            (r#"{"wda_port_range":[80,90]}"#, "1024"),
            (
                r#"{"tunnel_port_range":[61100,61110]}"#,
                "at least 16 ports",
            ),
            (
                r#"{"wda_port_range":[61100,61101],"tunnel_port_range":[61100,61200]}"#,
                "overlap",
            ),
            (r#"{"tool_path":" "}"#, "tool_path is empty"),
            (r#"{"provision_tool_path":""}"#, "provision_tool_path"),
            (r#"{"wda_bundle_id":"wda"}"#, "wda_bundle_id"),
            (r#"{"wda_bundle_suffix":"AB.CD"}"#, "wda_bundle_suffix"),
            (r#"{"expiry_warn_hours":0}"#, "expiry_warn_hours"),
            (r#"{"apple_id":"x"}"#, "unknown field"),
            (r#"{"wda_port_range":[8100]}"#, "invalid length"),
        ];
        for (ios, expected) in cases {
            let text = format!(r#"{{"bots":[{{"name":"a","repo":"o/a"}}],"ios":{ios}}}"#);
            let err = Config::parse(&text).expect_err(&text);
            assert!(err.contains(expected), "{text}: {err}");
        }
    }

    #[test]
    fn target_level_parses_and_is_manager_owned() {
        let cfg = Config::parse(r#"{"bots":[{"name":"a","repo":"o/a","target_level":331}]}"#)
            .expect("cfg");
        assert_eq!(cfg.bots[0].target_level, Some(331));
        let none = Config::parse(r#"{"bots":[{"name":"a","repo":"o/a"}]}"#).expect("cfg");
        assert_eq!(none.bots[0].target_level, None);
        for bad in [
            r#"{"bots":[{"name":"a","repo":"o/a","target_level":-1}]}"#,
            r#"{"bots":[{"name":"a","repo":"o/a","target_level":"331"}]}"#,
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
        let err = Config::parse(
            r#"{"bots":[{"name":"a","repo":"o/a","extra_args":["--target-level=5"]}]}"#,
        )
        .expect_err("extra_args may not set --target-level");
        assert!(err.contains("--target-level"), "{err}");
    }

    #[test]
    fn minimal_config_defaults() {
        let cfg = Config::parse(r#"{"bots":[{"name":"fillwords","repo":"o/fillwords"}]}"#)
            .expect("minimal");
        assert_eq!(cfg.adb_path, "adb");
        assert_eq!(cfg.max_parallel_devices, 4);
        assert_eq!(cfg.api_base, DEFAULT_API_BASE);
        let b = &cfg.bots[0];
        assert_eq!(b.channel, Channel::Stable);
        assert!(b.enabled);
        assert_eq!((b.max_run_secs, b.stall_timeout_secs), (14400, 600));
        assert_eq!(cfg.channels_for(b), vec![Channel::Stable]);
        assert_eq!(cfg.fix_loop, FixLoopConfig::default());
        assert!(!cfg.fix_loop.enabled);
        assert_eq!(cfg.fix_loop.queue_label(), "bot-failure");
        assert_eq!(cfg.fix_loop.draft_release_tag, "diagnostics");
        assert_eq!(cfg.fix_loop.dedup_window_secs, 86_400);
        assert_eq!(cfg.fix_loop.max_bundle_bytes, 10_485_760);
        let h = &cfg.health_check;
        assert!(h.enabled);
        assert_eq!((h.min_success_runs, h.max_failures_before_rollback), (1, 2));
        assert_eq!(
            h.rollback_on_outcomes,
            vec!["error", "bad_args", "stuck", "timeout"]
        );
    }

    #[test]
    fn fix_loop_and_health_check_parse_partially() {
        let cfg = Config::parse(
            r#"{"bots":[{"name":"a","repo":"o/a"}],
                "fix_loop":{"enabled":true,"diagnostics_repo":"o/diag"},
                "health_check":{"max_failures_before_rollback":3}}"#,
        )
        .expect("cfg");
        assert!(cfg.fix_loop.enabled);
        assert_eq!(cfg.fix_loop.diagnostics_repo.as_deref(), Some("o/diag"));
        assert_eq!(
            cfg.fix_loop.diagnostics_token_env, None,
            "no separate token by default"
        );
        assert_eq!(cfg.fix_loop.issue_labels, vec!["bot-failure"]);
        assert_eq!(cfg.health_check.max_failures_before_rollback, 3);
        assert_eq!(cfg.health_check.min_success_runs, 1);
    }

    #[test]
    fn diagnostics_token_env_parses_and_is_validated() {
        let base = r#"{"bots":[{"name":"a","repo":"o/a"}],"fix_loop":"#;
        let cfg = Config::parse(&format!(
            r#"{base}{{"enabled":true,"diagnostics_repo":"o/diag","diagnostics_token_env":"BOT_MANAGER_DIAGNOSTICS_TOKEN"}}}}"#
        ))
        .expect("cfg");
        assert_eq!(
            cfg.fix_loop.diagnostics_token_env.as_deref(),
            Some("BOT_MANAGER_DIAGNOSTICS_TOKEN")
        );
        let null = Config::parse(&format!(r#"{base}{{"diagnostics_token_env":null}}}}"#))
            .expect("null means unset");
        assert_eq!(null.fix_loop.diagnostics_token_env, None);
        for bad in [r#""""#, r#""ghp_x y""#, r#""A-B""#] {
            let text = format!(r#"{base}{{"diagnostics_token_env":{bad}}}}}"#);
            let err = Config::parse(&text).expect_err(&text);
            assert!(err.contains("diagnostics_token_env"), "{text}: {err}");
        }
    }

    #[test]
    fn channel_overrides_add_channels() {
        let cfg = Config::parse(
            r#"{"bots":[{"name":"a","repo":"o/a"},{"name":"b","repo":"o/b"}],
                "devices":[{"serial":"X","channel_override":"beta","bots":["a"]}]}"#,
        )
        .expect("cfg");
        assert_eq!(
            cfg.channels_for(&cfg.bots[0]),
            vec![Channel::Stable, Channel::Beta]
        );
        assert_eq!(cfg.channels_for(&cfg.bots[1]), vec![Channel::Stable]);
    }

    #[test]
    fn rejects_bad_configs() {
        let cases = [
            (r#"{"bots":[]}"#, "bots is empty"),
            (r#"{"bots":[{"name":"A","repo":"o/a"}]}"#, "name must match"),
            (r#"{"bots":[{"name":"a","repo":"nope"}]}"#, "owner/repo"),
            (
                r#"{"bots":[{"name":"a","repo":"o/a","channel":"nightly"}]}"#,
                "unknown variant",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a","input_mode":"tap"}]}"#,
                "input_mode",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a","extra_args":["--device=x"]}]}"#,
                "--device",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a","persistent_data_dir":"/tmp"}]}"#,
                "persistent_data_dir",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a","schedule":{"windows":["9-10"]}}]}"#,
                "HH:MM",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a","schedule":{"every_minutes":0}}]}"#,
                "every_minutes",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"},{"name":"a","repo":"o/b"}]}"#,
                "duplicate bot",
            ),
            (
                r#"{"max_parallel_devices":0,"bots":[{"name":"a","repo":"o/a"}]}"#,
                "max_parallel",
            ),
            (
                r#"{"github_token_env":"ghp_x y","bots":[{"name":"a","repo":"o/a"}]}"#,
                "github_token_env",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"devices":[{"serial":"X","su":"su; rm -rf /"}]}"#,
                "su must",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"devices":[{"serial":"X","bots":["zz"]}]}"#,
                "unknown bot",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"devices":[{"serial":"X"},{"serial":"X"}]}"#,
                "duplicate serial",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"typo":1}"#,
                "unknown field",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"fix_loop":{"diagnostics_repo":"x"}}"#,
                "diagnostics_repo",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"fix_loop":{"draft_release_tag":"a b"}}"#,
                "draft_release_tag",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"fix_loop":{"issue_labels":[]}}"#,
                "issue_labels is empty",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"fix_loop":{"issue_labels":["a,b"]}}"#,
                "no commas",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"fix_loop":{"max_bundle_bytes":10}}"#,
                "max_bundle_bytes",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"fix_loop":{"token":"x"}}"#,
                "unknown field",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"health_check":{"min_success_runs":0}}"#,
                "min_success_runs",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"health_check":{"max_failures_before_rollback":0}}"#,
                "max_failures_before_rollback",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"health_check":{"rollback_on_outcomes":["ok"]}}"#,
                "not a failure outcome",
            ),
            (
                r#"{"bots":[{"name":"a","repo":"o/a"}],"health_check":{"rollback_on_outcomes":["crash"]}}"#,
                "not a failure outcome",
            ),
        ];
        for (text, expected) in cases {
            let err = Config::parse(text).expect_err(text);
            assert!(err.contains(expected), "{text}: {err}");
        }
    }

    #[test]
    fn load_resolves_data_dir_next_to_the_config() {
        let t = crate::util::testutil::TempDir::new("config");
        let p = t.path().join("manager.json");
        std::fs::write(&p, r#"{"bots":[{"name":"a","repo":"o/a"}]}"#).expect("write");
        let cfg = Config::load(&p).expect("load");
        assert_eq!(cfg.data_dir(), t.path().join("data"));
        std::fs::write(
            &p,
            r#"{"data_dir":"state","bots":[{"name":"a","repo":"o/a"}]}"#,
        )
        .expect("write");
        assert_eq!(
            Config::load(&p).expect("load").data_dir(),
            t.path().join("state")
        );
    }

    #[test]
    fn windows_parse() {
        let s = Schedule {
            every_minutes: None,
            windows: vec!["22:00-06:30".into()],
            daily: None,
        };
        let w = s.parsed().expect("parse");
        assert_eq!(w[0].start, NaiveTime::from_hms_opt(22, 0, 0).expect("t"));
        assert_eq!(w[0].end, NaiveTime::from_hms_opt(6, 30, 0).expect("t"));
    }

    fn with_schedule(schedule: &str) -> String {
        format!(r#"{{"bots":[{{"name":"a","repo":"o/a","schedule":{schedule}}}]}}"#)
    }

    #[test]
    fn daily_parses_numbers_ranges_and_defaults() {
        let cfg = Config::parse(&with_schedule(
            r#"{"windows":["16:00-21:00"],"daily":{"levels":30,"sessions":[3,5]}}"#,
        ))
        .expect("daily");
        let d = cfg.bots[0].schedule.daily.clone().expect("daily set");
        assert!(d.enabled);
        assert_eq!(d.days, Weekday::ALL.to_vec());
        assert_eq!(d.rest_days_per_week, RangeSpec::exactly(0));
        assert_eq!(d.levels, RangeSpec { min: 30, max: 30 });
        assert_eq!(d.sessions, RangeSpec { min: 3, max: 5 });
        assert_eq!((d.min_gap_minutes, d.min_battery), (20, 30));
        assert!(d.defer_if_in_use);
        assert!(d.skip_dates.is_empty());

        let cfg = Config::parse(&with_schedule(
            r#"{"windows":["16:00-21:00"],"daily":{"enabled":false,"days":["sat","sun"],
                "rest_days_per_week":[0,1],"levels":[25,35],"sessions":4,"min_gap_minutes":30,
                "min_battery":50,"defer_if_in_use":false,"skip_dates":["2026-12-25"]}}"#,
        ))
        .expect("daily");
        let d = cfg.bots[0].schedule.daily.clone().expect("daily set");
        assert!(!d.enabled && !d.defer_if_in_use);
        assert_eq!(d.days, vec![Weekday::Sat, Weekday::Sun]);
        assert_eq!(d.rest_days_per_week, RangeSpec { min: 0, max: 1 });
        assert_eq!(d.sessions, RangeSpec::exactly(4));
        assert!(d.skips(NaiveDate::from_ymd_opt(2026, 12, 25).expect("date")));
        assert!(!d.skips(NaiveDate::from_ymd_opt(2026, 12, 24).expect("date")));

        // Round trip (Phase 7d writes config back): a single number stays a number.
        let json = serde_json::to_value(&cfg.bots[0].schedule).expect("ser");
        assert_eq!(json["daily"]["sessions"], serde_json::json!(4));
        assert_eq!(json["daily"]["levels"], serde_json::json!([25, 35]));
        assert_eq!(json["daily"]["days"], serde_json::json!(["sat", "sun"]));
        let back: Schedule = serde_json::from_value(json).expect("de");
        assert_eq!(back, cfg.bots[0].schedule);

        // Bots without `daily` keep the old shape.
        let plain = Config::parse(&with_schedule(r#"{"windows":["16:00-21:00"]}"#)).expect("p");
        assert_eq!(plain.bots[0].schedule.daily, None);
        let json = serde_json::to_value(&plain.bots[0].schedule).expect("ser");
        assert!(json.get("daily").is_none());
    }

    #[test]
    fn rejects_bad_daily_sections() {
        let w = r#""windows":["16:00-21:00"]"#;
        let cases = [
            (
                r#"{"daily":{"levels":5,"sessions":2}}"#.to_string(),
                "needs schedule.windows",
            ),
            (
                format!(r#"{{{w},"every_minutes":30,"daily":{{"levels":5,"sessions":2}}}}"#),
                "every_minutes",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":[9,3],"sessions":2}}}}"#),
                "levels: min 9 is above max 3",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":[4,2]}}}}"#),
                "sessions: min 4 is above max 2",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":[0,5],"sessions":2}}}}"#),
                "levels must be at least 1",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":0}}}}"#),
                "sessions must be at least 1",
            ),
            (
                format!(
                    r#"{{{w},"daily":{{"levels":5,"sessions":2,"rest_days_per_week":[1,8]}}}}"#
                ),
                "at most 7",
            ),
            (
                format!(
                    r#"{{{w},"daily":{{"levels":5,"sessions":2,"rest_days_per_week":[3,1]}}}}"#
                ),
                "rest_days_per_week: min 3",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":2,"days":["mon","funday"]}}}}"#),
                "unknown variant",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":2,"days":["Monday"]}}}}"#),
                "unknown variant",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":2,"days":[]}}}}"#),
                "days is empty",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":2,"days":["mon","mon"]}}}}"#),
                "duplicate day",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":2,"min_battery":101}}}}"#),
                "min_battery",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":2,"min_gap_minutes":0}}}}"#),
                "min_gap_minutes",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":2,"skip_dates":["2026-1-5"]}}}}"#),
                "YYYY-MM-DD",
            ),
            (
                format!(
                    r#"{{{w},"daily":{{"levels":5,"sessions":2,"skip_dates":["2026-02-30"]}}}}"#
                ),
                "YYYY-MM-DD",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5}}}}"#),
                "missing field `sessions`",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":"5","sessions":2}}}}"#),
                "did not match any variant",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":[1,2,3],"sessions":2}}}}"#),
                "did not match any variant",
            ),
            (
                format!(r#"{{{w},"daily":{{"levels":5,"sessions":2,"order":"grouped"}}}}"#),
                "unknown field",
            ),
        ];
        for (schedule, expected) in cases {
            let text = with_schedule(&schedule);
            let err = Config::parse(&text).expect_err(&text);
            assert!(err.contains(expected), "{text}: {err}");
        }
    }

    const DAILY_CFG: &str = r#"{
  "poll_interval_secs": 600,
  "bots": [
    {"name": "alpha", "repo": "o/alpha", "max_levels": 9, "extra_args": ["--seed", "7"],
     "schedule": {"windows": ["16:00-21:00"],
                  "daily": {"levels": [25, 35], "sessions": [3, 5], "skip_dates": ["2026-12-25"]}}},
    {"name": "beta", "repo": "o/beta", "schedule": {"every_minutes": 60}}
  ],
  "devices": [{"serial": "R58M", "su": "/system/xbin/su"}],
  "fix_loop": {"enabled": false, "issue_labels": ["bot-failure", "x"]}
}"#;

    #[test]
    fn set_daily_enabled_round_trips_the_file_atomically() {
        let t = crate::util::testutil::TempDir::new("cfg-edit");
        let path = t.path().join("manager.json");
        std::fs::write(&path, format!("\u{feff}{DAILY_CFG}")).expect("write");
        let before: serde_json::Value = serde_json::from_str(DAILY_CFG).expect("json");

        assert_eq!(set_daily_enabled(&path, "alpha", false), Ok(true));
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(
            !t.path().join("manager.json.tmp").exists(),
            "temp file renamed"
        );
        let after: serde_json::Value = serde_json::from_str(&text).expect("json");
        let mut expected = before.clone();
        expected["bots"][0]["schedule"]["daily"]["enabled"] = serde_json::Value::Bool(false);
        assert_eq!(after, expected, "only daily.enabled changed");
        let cfg = Config::load(&path).expect("still valid");
        let daily = cfg.bots[0].schedule.daily.clone().expect("daily");
        assert!(!daily.enabled);
        assert_eq!(daily.skip_dates, vec!["2026-12-25"]);
        assert_eq!(cfg.bots[0].max_levels, Some(9));

        // Unchanged: nothing is written.
        let mtime = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .expect("mtime");
        assert_eq!(set_daily_enabled(&path, "alpha", false), Ok(false));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), text);
        assert_eq!(
            std::fs::metadata(&path)
                .and_then(|m| m.modified())
                .expect("mtime"),
            mtime
        );
        assert_eq!(set_daily_enabled(&path, "alpha", true), Ok(true));
        let on = Config::load(&path).expect("valid");
        assert!(on.bots[0].schedule.daily.as_ref().expect("daily").enabled);

        // Errors leave the file alone.
        let text = std::fs::read_to_string(&path).expect("read");
        let err = set_daily_enabled(&path, "gamma", true).expect_err("no such bot");
        assert!(err.contains("no bot named gamma"), "{err}");
        let err = set_daily_enabled(&path, "beta", true).expect_err("no daily");
        assert!(err.contains("beta has no schedule.daily"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), text);
    }

    #[test]
    fn update_file_validates_before_writing() {
        let t = crate::util::testutil::TempDir::new("cfg-update");
        let path = t.path().join("manager.json");
        std::fs::write(&path, DAILY_CFG).expect("write");
        let err = update_file(&path, |v| {
            v["bots"][0]["schedule"]["daily"]["levels"] = serde_json::json!([9, 3]);
            Ok(())
        })
        .expect_err("invalid");
        assert!(err.contains("would make the config invalid"), "{err}");
        assert!(err.contains("min 9 is above max 3"), "{err}");
        let err = update_file(&path, |_| Err("refused".into())).expect_err("mutation error");
        assert_eq!(err, "refused");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), DAILY_CFG);

        let cfg = update_file(&path, |v| {
            v["max_parallel_devices"] = serde_json::json!(2);
            Ok(())
        })
        .expect("valid edit");
        assert_eq!(cfg.max_parallel_devices, 2);
        assert_eq!(Config::load(&path).expect("load").max_parallel_devices, 2);

        std::fs::write(&path, "{not json").expect("write");
        assert!(update_file(&path, |_| Ok(())).is_err());
        assert!(update_file(&t.path().join("missing.json"), |_| Ok(()))
            .expect_err("missing")
            .contains("cannot read"));
    }

    #[test]
    fn restart_only_keys_are_detected() {
        let a = r#"{"bots":[],"poll_interval_secs":600,"api_base":"https://a","ios":{"enabled":false}}"#;
        let b = r#"{"bots":[1],"poll_interval_secs":900,"api_base":"https://a","ios":{"enabled":false}}"#;
        assert!(restart_only_changes(a, b).is_empty());
        let c = r#"{"bots":[],"api_base":"https://b","ios":{"enabled":true},"data_dir":"x"}"#;
        assert_eq!(
            restart_only_changes(a, c),
            vec!["data_dir", "api_base", "ios"]
        );
        assert!(restart_only_changes(a, "{bad").is_empty());
    }

    #[test]
    fn dashboard_section_defaults_and_validation() {
        let cfg = Config::parse(r#"{"bots":[{"name":"a","repo":"o/a"}]}"#).expect("cfg");
        assert_eq!(
            cfg.dashboard,
            DashboardConfig {
                enabled: true,
                port: DEFAULT_DASHBOARD_PORT
            }
        );
        for ok in [
            r#"{"port":0}"#,
            r#"{"port":8787}"#,
            r#"{"enabled":false,"port":80}"#,
        ] {
            let text = format!(r#"{{"bots":[{{"name":"a","repo":"o/a"}}],"dashboard":{ok}}}"#);
            Config::parse(&text).expect(&text);
        }
        for (bad, expected) in [
            (r#"{"port":80}"#, "dashboard.port"),
            (r#"{"port":70000}"#, "invalid value"),
            (r#"{"host":"0.0.0.0"}"#, "unknown field"),
        ] {
            let text = format!(r#"{{"bots":[{{"name":"a","repo":"o/a"}}],"dashboard":{bad}}}"#);
            let err = Config::parse(&text).expect_err(&text);
            assert!(err.contains(expected), "{text}: {err}");
        }
        let a = r#"{"bots":[],"dashboard":{"port":1}}"#;
        let b = r#"{"bots":[],"dashboard":{"port":2}}"#;
        assert_eq!(restart_only_changes(a, b), vec!["dashboard"]);
    }

    #[test]
    fn update_bot_schedule_and_skip_dates_round_trip() {
        let t = crate::util::testutil::TempDir::new("cfg-sched");
        let path = t.path().join("manager.json");
        std::fs::write(&path, DAILY_CFG).expect("write");
        let settings: JsonMap = serde_json::from_str(
            r#"{"days":["mon","fri"],"levels":[10,12],"sessions":2,"min_battery":55,
                "min_gap_minutes":15,"rest_days_per_week":[0,2],"defer_if_in_use":false}"#,
        )
        .expect("json");
        let windows = vec!["17:00-22:00".to_string()];
        update_bot_schedule(&path, "alpha", Some(&windows), &settings).expect("edit");
        let cfg = Config::load(&path).expect("load");
        let alpha = cfg.bot("alpha").expect("alpha");
        assert_eq!(alpha.schedule.windows, windows);
        let d = alpha.schedule.daily.clone().expect("daily");
        assert_eq!(d.days, vec![Weekday::Mon, Weekday::Fri]);
        assert_eq!(d.levels, RangeSpec { min: 10, max: 12 });
        assert_eq!(d.sessions, RangeSpec::exactly(2));
        assert_eq!((d.min_battery, d.min_gap_minutes), (55, 15));
        assert_eq!(d.rest_days_per_week, RangeSpec { min: 0, max: 2 });
        assert!(!d.defer_if_in_use);
        assert_eq!(d.skip_dates, vec!["2026-12-25"], "untouched fields kept");
        assert_eq!(alpha.extra_args, vec!["--seed", "7"]);

        // A bot without daily gets one (validated: levels and sessions are required).
        let partial: JsonMap = serde_json::from_str(r#"{"levels":3}"#).expect("json");
        let err = update_bot_schedule(&path, "beta", None, &partial).expect_err("invalid");
        assert!(err.contains("would make the config invalid"), "{err}");

        // Invalid edits and unknown keys leave the file alone.
        let text = std::fs::read_to_string(&path).expect("read");
        for bad in [
            r#"{"levels":[40,20]}"#,
            r#"{"min_battery":150}"#,
            r#"{"days":["funday"]}"#,
            r#"{"order":"grouped"}"#,
        ] {
            let m: JsonMap = serde_json::from_str(bad).expect("json");
            assert!(
                update_bot_schedule(&path, "alpha", None, &m).is_err(),
                "{bad}"
            );
        }
        let bad_window = vec!["25:00-26:00".to_string()];
        assert!(update_bot_schedule(&path, "alpha", Some(&bad_window), &JsonMap::new()).is_err());
        assert!(update_bot_schedule(&path, "nope", None, &JsonMap::new())
            .expect_err("no bot")
            .contains("no bot named nope"));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), text);

        // Skip dates: add (sorted, once), remove, reject bad dates.
        assert_eq!(set_skip_date(&path, "alpha", "2026-12-08", true), Ok(true));
        assert_eq!(set_skip_date(&path, "alpha", "2026-12-08", true), Ok(false));
        let d = Config::load(&path).expect("load").bots[0]
            .schedule
            .daily
            .clone()
            .expect("daily");
        assert_eq!(d.skip_dates, vec!["2026-12-08", "2026-12-25"]);
        assert_eq!(set_skip_date(&path, "alpha", "2026-12-25", false), Ok(true));
        assert_eq!(
            set_skip_date(&path, "alpha", "2026-12-25", false),
            Ok(false)
        );
        let d = Config::load(&path).expect("load").bots[0]
            .schedule
            .daily
            .clone()
            .expect("daily");
        assert_eq!(d.skip_dates, vec!["2026-12-08"]);
        let text = std::fs::read_to_string(&path).expect("read");
        for bad in ["2026-2-1", "2026-02-30", "tomorrow"] {
            assert!(set_skip_date(&path, "alpha", bad, true).is_err(), "{bad}");
        }
        assert!(set_skip_date(&path, "beta", "2026-12-08", true)
            .expect_err("no daily")
            .contains("no schedule.daily"));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), text);
    }

    #[test]
    fn device_and_bot_selection_helpers() {
        let cfg = Config::parse(DAILY_CFG).expect("cfg");
        assert!(cfg.uses_device("R58M"));
        assert!(!cfg.uses_device("other"));
        let names: Vec<&str> = cfg
            .bots_for("R58M", None)
            .iter()
            .map(|b| b.name.as_str())
            .collect();
        assert_eq!(names, vec!["alpha", "beta"]);
        assert_eq!(cfg.bots_for("R58M", Some("beta")).len(), 1);
        let alpha = cfg.bot("alpha").expect("alpha");
        assert_eq!(cfg.channel_for("R58M", alpha), Channel::Stable);
    }
}
