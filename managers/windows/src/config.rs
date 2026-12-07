//! `manager.json`: manager settings, bots to install and run, optional device targets.

use crate::manifest::MANAGER_FLAGS;
use chrono::NaiveTime;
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
        let mut cfg = Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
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

    fn validate(&self) -> Result<(), String> {
        let mut errors = Vec::new();
        if self.adb_path.trim().is_empty() {
            errors.push("adb_path is empty".to_string());
        }
        if self.github_token_env.is_empty()
            || !self
                .github_token_env
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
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
        assert_eq!(cfg.health_check, HealthCheckConfig::default());
        assert_eq!(fw.target_level, Some(0), "0 in the example means no target");
        assert!(!cfg.ios.enabled, "the example ships with iOS off");
        assert_eq!(cfg.ios.tool_path, "ios");
        assert_eq!(cfg.ios.wda_port_range, [8100, 8199]);
        assert_eq!(cfg.ios.tunnel_port_range, [61100, 61900]);
        assert_eq!(cfg.ios.wda_bundle_id, DEFAULT_WDA_BUNDLE_ID);
        assert_eq!(cfg.ios.provision_tool_path, None);
        assert_eq!(cfg.ios.expiry_warn_hours, 24);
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
        assert_eq!(cfg.fix_loop.issue_labels, vec!["bot-failure"]);
        assert_eq!(cfg.health_check.max_failures_before_rollback, 3);
        assert_eq!(cfg.health_check.min_success_runs, 1);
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
        };
        let w = s.parsed().expect("parse");
        assert_eq!(w[0].start, NaiveTime::from_hms_opt(22, 0, 0).expect("t"));
        assert_eq!(w[0].end, NaiveTime::from_hms_opt(6, 30, 0).expect("t"));
    }
}
