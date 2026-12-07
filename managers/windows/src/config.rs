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
                if !matches!(m.as_str(), "auto" | "inject" | "root-evdev" | "adb") {
                    errors.push(format!(
                        "{p}: input_mode must be auto, inject, root-evdev or adb"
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
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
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
