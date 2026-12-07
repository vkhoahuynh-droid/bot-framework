//! The manager's working parts: config, store, collector, adb and the release source, plus
//! device targeting and turning (device, bot) into a ready-to-run, gate-checked bot command.

use crate::collect::{Collector, RunContext, RunRecord};
use crate::config::{BotConfig, Channel, Config};
use crate::devices::{self, check_gates, Adb, DeviceEntry, Gate, RootInfo};
use crate::log;
use crate::manifest::PLATFORM;
use crate::release::{GitHubWrite, ReleaseSource};
use crate::runner::{run_bot, RunSpec, REPORT_FILE};
use crate::store::{verdict, HealthEvent, Store, SyncOutcome};
use crate::util::safe_component;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const MANAGER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Run folders kept per bot and device (oldest are pruned; collected evidence stays).
pub const KEEP_RUNS: usize = 30;

pub struct Manager {
    pub cfg: Config,
    pub data_dir: PathBuf,
    pub store: Store,
    pub collector: Collector,
    pub adb: Box<dyn Adb>,
    pub source: Box<dyn ReleaseSource>,
    /// GitHub writes for the fix loop (bundles and issues). `None` until `with_github`.
    pub github: Option<Box<dyn GitHubWrite>>,
    /// Values scrubbed from diagnostic bundles and issue text (the GitHub token).
    pub secrets: Vec<String>,
    /// One fix-loop report pass at a time.
    pub report_lock: Mutex<()>,
}

/// A gate-checked bot command for one device.
#[derive(Debug, Clone)]
pub struct PreparedRun {
    pub run_id: String,
    pub bot: String,
    pub channel: Channel,
    pub version: String,
    pub serial: String,
    pub spec: RunSpec,
}

#[derive(Debug, Clone)]
pub enum Prepared {
    Run(Box<PreparedRun>),
    Skip { bot: String, reason: String },
}

impl Manager {
    pub fn new(cfg: Config, adb: Box<dyn Adb>, source: Box<dyn ReleaseSource>) -> Self {
        let data_dir = cfg.data_dir();
        Manager {
            store: Store::new(&data_dir, MANAGER_VERSION)
                .with_health_check(cfg.health_check.clone()),
            collector: Collector::new(&data_dir),
            data_dir,
            cfg,
            adb,
            source,
            github: None,
            secrets: Vec::new(),
            report_lock: Mutex::new(()),
        }
    }

    pub fn with_github(mut self, github: Box<dyn GitHubWrite>, secrets: Vec<String>) -> Self {
        self.github = Some(github);
        self.secrets = secrets.into_iter().filter(|s| !s.is_empty()).collect();
        self
    }

    /// Installs the newest release for every channel a bot uses. Returns false on any failure.
    pub fn sync(&self, only: Option<&str>) -> bool {
        let mut ok = true;
        for bot in self.cfg.bots.iter().filter(|b| b.enabled) {
            if only.is_some_and(|o| o != bot.name) {
                continue;
            }
            for channel in self.cfg.channels_for(bot) {
                let ch = channel.as_str();
                match self.store.sync(bot, channel, self.source.as_ref()) {
                    Ok(SyncOutcome::NoRelease) => {
                        log!("sync", "{} {ch}: no release on this channel yet", bot.name)
                    }
                    Ok(SyncOutcome::UpToDate(v)) => {
                        log!("sync", "{} {ch}: {v} is current", bot.name)
                    }
                    Ok(SyncOutcome::Installed { version, previous }) => log!(
                        "sync",
                        "{} {ch}: installed {version} (verified; previous {}){}",
                        bot.name,
                        previous.as_deref().unwrap_or("none"),
                        if self.cfg.health_check.enabled {
                            "; health check pending"
                        } else {
                            ""
                        }
                    ),
                    Ok(SyncOutcome::Quarantined(v)) => log!(
                        "sync",
                        "{} {ch}: newest release {v} was rolled back automatically and stays \
                         quarantined until a newer release is published (or run unquarantine)",
                        bot.name
                    ),
                    Err(e) => {
                        ok = false;
                        log!("sync", "{} {ch}: FAILED: {e}", bot.name);
                    }
                }
            }
        }
        ok
    }

    /// `adb connect` configured TCP targets, then `adb devices -l`.
    pub fn discover(&self) -> Result<Vec<DeviceEntry>, String> {
        for d in self
            .cfg
            .devices
            .iter()
            .filter(|d| d.enabled && d.auto_connect)
        {
            if devices::is_tcp_serial(&d.serial) && !devices::connect(self.adb.as_ref(), &d.serial)
            {
                log!("devices", "adb connect {} failed", d.serial);
            }
        }
        devices::list_devices(self.adb.as_ref())
    }

    /// Online devices the manager may use: all of them when `devices` is empty in the config,
    /// otherwise only the listed, enabled ones.
    pub fn targets(&self, found: &[DeviceEntry]) -> Vec<String> {
        found
            .iter()
            .filter(|d| d.online())
            .filter(|d| {
                self.cfg.devices.is_empty() || self.cfg.device(&d.serial).is_some_and(|c| c.enabled)
            })
            .map(|d| d.serial.clone())
            .collect()
    }

    /// Bots configured to run on a device.
    pub fn bots_for(&self, serial: &str, only: Option<&str>) -> Vec<&BotConfig> {
        let dev = self.cfg.device(serial);
        self.cfg
            .bots
            .iter()
            .filter(|b| b.enabled && only.is_none_or(|o| o == b.name))
            .filter(|b| dev.is_none_or(|d| d.runs_bot(&b.name)))
            .collect()
    }

    pub fn channel_for(&self, serial: &str, bot: &BotConfig) -> Channel {
        self.cfg
            .device(serial)
            .and_then(|d| d.channel_override)
            .unwrap_or(bot.channel)
    }

    /// Checks gates and builds the bot command for each bot on a device.
    pub fn prepare(&self, serial: &str, bots: &[&BotConfig]) -> Vec<Prepared> {
        let dev_cfg = self.cfg.device(serial);
        let mut root: Option<RootInfo> = None;
        let mut codes: HashMap<String, Option<u64>> = HashMap::new();
        let mut out = Vec::new();
        for bot in bots {
            let channel = self.channel_for(serial, bot);
            let installed = match self.store.installed(&bot.name, channel) {
                Ok(i) => i,
                Err(e) => {
                    out.push(Prepared::Skip {
                        bot: bot.name.clone(),
                        reason: e,
                    });
                    continue;
                }
            };
            let root = root
                .get_or_insert_with(|| {
                    devices::detect_root(
                        self.adb.as_ref(),
                        serial,
                        dev_cfg.and_then(|d| d.su.as_deref()),
                    )
                })
                .clone();
            let package = installed.manifest.package.clone();
            let code = *codes
                .entry(package.clone())
                .or_insert_with(|| devices::version_code(self.adb.as_ref(), serial, &package));
            let allow = dev_cfg.is_some_and(|d| d.allow_untested_version);
            let allow_untested = match check_gates(&installed.manifest, &root, code, allow) {
                Gate::Run { allow_untested } => allow_untested,
                Gate::Skip(reason) => {
                    out.push(Prepared::Skip {
                        bot: bot.name.clone(),
                        reason,
                    });
                    continue;
                }
            };

            let run_id = new_run_id();
            let run_dir = self
                .data_dir
                .join("runs")
                .join(&bot.name)
                .join(safe_component(serial))
                .join(&run_id);
            let mut args: Vec<String> = vec![
                "--platform".into(),
                PLATFORM.into(),
                "--device".into(),
                serial.into(),
                "--adb".into(),
                self.adb.path().to_string_lossy().into_owned(),
            ];
            if let Some(su) = &root.su {
                args.extend(["--su".into(), su.clone()]);
            }
            if let Some(mode) = &bot.input_mode {
                args.extend(["--input-mode".into(), mode.clone()]);
            }
            args.extend([
                "--artifacts".into(),
                run_dir.to_string_lossy().into_owned(),
                "--report".into(),
                run_dir.join(REPORT_FILE).to_string_lossy().into_owned(),
            ]);
            if let Some(n) = bot.max_levels {
                args.extend(["--max-levels".into(), n.to_string()]);
            }
            // Only when set: bots built before the flag existed reject it as unknown.
            if let Some(n) = bot.target_level.filter(|&n| n > 0) {
                args.extend(["--target-level".into(), n.to_string()]);
            }
            if allow_untested {
                args.push("--allow-untested-version".into());
            }
            for (flag, path) in &installed.assets {
                args.extend([flag.clone(), path.to_string_lossy().into_owned()]);
            }
            if let Some(flag) = &bot.persistent_data_dir {
                let dir = self
                    .data_dir
                    .join("persistent")
                    .join(&bot.name)
                    .join(safe_component(serial));
                let _ = fs::create_dir_all(&dir);
                args.extend([flag.clone(), dir.to_string_lossy().into_owned()]);
            }
            args.extend(bot.extra_args.iter().cloned());

            out.push(Prepared::Run(Box::new(PreparedRun {
                run_id,
                bot: bot.name.clone(),
                channel,
                version: installed.version.clone(),
                serial: serial.to_string(),
                spec: RunSpec {
                    program: installed.exe.clone(),
                    args,
                    run_dir,
                    max_run: Duration::from_secs(bot.max_run_secs),
                    stall_timeout: Duration::from_secs(bot.stall_timeout_secs),
                },
            })));
        }
        out
    }

    /// Runs a prepared bot under the watchdog and collects its evidence.
    pub fn execute(
        &self,
        run: &PreparedRun,
        cancel: &Arc<AtomicBool>,
    ) -> Result<RunRecord, String> {
        log!(
            "run",
            "{} {} on {} ({})",
            run.bot,
            run.version,
            run.serial,
            run.run_id
        );
        let result = run_bot(&run.spec, cancel);
        let ctx = RunContext {
            run_id: run.run_id.clone(),
            bot: run.bot.clone(),
            version: run.version.clone(),
            channel: run.channel.as_str().to_string(),
            device: run.serial.clone(),
            run_dir: run.spec.run_dir.clone(),
        };
        let mut analyzed = self.collector.analyze(&ctx, &result)?;
        self.apply_health(run, &mut analyzed.record);
        let record = self.collector.finish(&ctx, analyzed)?;
        log!(
            "run",
            "{} on {}: {} (exit {:?}, {} levels, {}s){}",
            run.bot,
            run.serial,
            record.outcome,
            record.exit_code,
            record.levels_done,
            record.duration_ms / 1000,
            if record.needs_triage {
                format!(" NEEDS TRIAGE: {}", record.triage_reasons.join("; "))
            } else {
                String::new()
            }
        );
        if let Some(parent) = run.spec.run_dir.parent() {
            prune_runs(parent, KEEP_RUNS);
        }
        Ok(record)
    }

    /// Counts the run toward the post-update health gate; on an automatic rollback the record
    /// says so and is marked for triage.
    fn apply_health(&self, run: &PreparedRun, rec: &mut RunRecord) {
        if !self.cfg.health_check.enabled {
            return;
        }
        let v = verdict(&self.cfg.health_check, rec);
        let ch = run.channel.as_str();
        match self.store.record_run(&run.bot, run.channel, &run.version, &v) {
            Ok(HealthEvent::NotTracked) => {}
            Ok(HealthEvent::Counted {
                consecutive_ok,
                consecutive_fail,
            }) => log!(
                "health",
                "{} {} ({ch}): pending, {consecutive_ok} clean / {consecutive_fail} failed run(s) in a row",
                run.bot,
                run.version
            ),
            Ok(HealthEvent::Promoted) => {
                log!("health", "{} {} ({ch}): healthy", run.bot, run.version)
            }
            Ok(HealthEvent::RolledBack { from, to }) => {
                log!(
                    "health",
                    "AUTO-ROLLBACK {} ({ch}): {from} -> {to} after {} failed run(s); {from} is \
                     quarantined until a newer release is published",
                    run.bot,
                    self.cfg.health_check.max_failures_before_rollback
                );
                rec.auto_rolled_back = true;
                rec.rolled_back_from = Some(from.clone());
                rec.rolled_back_to = Some(to.clone());
                rec.add_triage_reason(format!("auto-rolled back {from} -> {to}"));
            }
            Ok(HealthEvent::CannotRollBack(e)) => log!(
                "health",
                "{} {} ({ch}): failure limit reached but no rollback: {e}",
                run.bot,
                run.version
            ),
            Err(e) => log!("health", "{}: cannot update health state: {e}", run.bot),
        }
    }
}

/// Sortable, unique run id: `20261206-153012-123-000007`.
pub fn new_run_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{:06}",
        chrono::Local::now().format("%Y%m%d-%H%M%S-%3f"),
        SEQ.fetch_add(1, Ordering::SeqCst)
    )
}

fn prune_runs(dir: &std::path::Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut runs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if runs.len() <= keep {
        return;
    }
    runs.sort();
    for old in &runs[..runs.len() - keep] {
        let _ = fs::remove_dir_all(old);
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::devices::fake::FakeAdb;
    use crate::release::fake::FakeSource;
    use crate::store::tests::publish;
    use crate::util::testutil::TempDir;

    pub fn manager(t: &TempDir, cfg_json: &str, adb: FakeAdb, src: FakeSource) -> Manager {
        let mut cfg = Config::parse(cfg_json).expect("cfg");
        cfg.data_dir = Some(t.path().join("data"));
        Manager::new(cfg, Box::new(adb), Box::new(src))
    }

    const TWO_DEVICES: &str = "List of devices attached\n\
        127.0.0.1:16480 device product:p model:MuMu transport_id:1\n\
        R58M device model:Phone transport_id:2\n\
        Z1 unauthorized transport_id:3\n";

    fn fake_adb() -> FakeAdb {
        FakeAdb::new(&[
            ("devices -l", 0, TWO_DEVICES),
            ("connect", 0, "already connected to 127.0.0.1:16480\n"),
            ("-s 127.0.0.1:16480 shell id -u", 0, "2000\n"),
            ("-s 127.0.0.1:16480 shell /system/xbin/mu_bak -c", 0, "0\n"),
            ("-s R58M shell id -u", 0, "2000\n"),
            (
                "-s 127.0.0.1:16480 shell dumpsys package",
                0,
                "versionCode=300871 minSdk=21\n",
            ),
            (
                "-s R58M shell dumpsys package",
                0,
                "versionCode=300999 minSdk=21\n",
            ),
        ])
    }

    #[test]
    fn targets_respect_the_device_list() {
        let t = TempDir::new("targets");
        let all = manager(
            &t,
            r#"{"bots":[{"name":"fw","repo":"o/fw"}]}"#,
            fake_adb(),
            FakeSource::default(),
        );
        let found = all.discover().expect("discover");
        assert_eq!(all.targets(&found), vec!["127.0.0.1:16480", "R58M"]);

        let listed = manager(
            &t,
            r#"{"bots":[{"name":"fw","repo":"o/fw"}],"devices":[
                {"serial":"127.0.0.1:16480","auto_connect":true},{"serial":"R58M","enabled":false}]}"#,
            fake_adb(),
            FakeSource::default(),
        );
        let found = listed.discover().expect("discover");
        assert_eq!(listed.targets(&found), vec!["127.0.0.1:16480"]);
    }

    #[test]
    fn prepare_builds_contract_args_and_applies_gates() {
        let t = TempDir::new("prepare");
        let src = FakeSource::default();
        publish(&src, "fw", "1.0.0", false, "2026-12-01T00:00:00Z");
        publish(&src, "fw", "1.1.0-beta.1", true, "2026-12-02T00:00:00Z");
        let m = manager(
            &t,
            r#"{"bots":[{"name":"fw","repo":"o/fw","max_levels":5,"target_level":331,"input_mode":"inject",
                 "persistent_data_dir":"--level-pack-dir","extra_args":["--seed","7"]}],
                "devices":[{"serial":"127.0.0.1:16480","su":"/system/xbin/mu_bak","channel_override":"beta"},
                           {"serial":"R58M"}]}"#,
            fake_adb(),
            src,
        );
        assert!(m.sync(None));
        let bots = m.bots_for("127.0.0.1:16480", None);
        let prepared = m.prepare("127.0.0.1:16480", &bots);
        let Some(Prepared::Run(run)) = prepared.first() else {
            panic!("{prepared:?}")
        };
        assert_eq!(run.version, "1.1.0-beta.1");
        assert_eq!(run.channel, Channel::Beta);
        let a = &run.spec.args;
        let value = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].clone());
        assert_eq!(
            a[..2],
            ["--platform".to_string(), "windows-adb".to_string()]
        );
        assert_eq!(value("--device").as_deref(), Some("127.0.0.1:16480"));
        assert_eq!(value("--adb").as_deref(), Some(r"C:\fake\adb.exe"));
        assert_eq!(value("--su").as_deref(), Some("/system/xbin/mu_bak"));
        assert_eq!(value("--input-mode").as_deref(), Some("inject"));
        assert_eq!(value("--max-levels").as_deref(), Some("5"));
        assert_eq!(value("--target-level").as_deref(), Some("331"));
        assert_eq!(
            PathBuf::from(value("--artifacts").expect("artifacts")),
            run.spec.run_dir
        );
        assert!(value("--report").expect("report").ends_with("report.json"));
        assert!(value("--injector-jar")
            .expect("jar")
            .ends_with("fw-inject-1.1.0-beta.1.jar"));
        let persist = PathBuf::from(value("--level-pack-dir").expect("persist"));
        assert!(persist.ends_with("persistent/fw/127.0.0.1_16480") && persist.is_dir());
        assert_eq!(a[a.len() - 2..], ["--seed".to_string(), "7".to_string()]);
        assert!(!a.contains(&"--allow-untested-version".to_string()));
        assert!(run
            .spec
            .program
            .ends_with("fw-1.1.0-beta.1-windows-x86_64.exe"));

        // R58M runs stable and has an untested game version: skipped.
        let bots = m.bots_for("R58M", None);
        let prepared = m.prepare("R58M", &bots);
        assert!(
            matches!(&prepared[0], Prepared::Skip { reason, .. } if reason.contains("300999")),
            "{prepared:?}"
        );
    }

    #[test]
    fn untested_opt_in_and_missing_install() {
        let t = TempDir::new("prepare2");
        let src = FakeSource::default();
        publish(&src, "fw", "1.0.0", false, "2026-12-01T00:00:00Z");
        let m = manager(
            &t,
            r#"{"bots":[{"name":"fw","repo":"o/fw","target_level":0},{"name":"other","repo":"o/other"}],
                "devices":[{"serial":"R58M","allow_untested_version":true}]}"#,
            fake_adb(),
            src,
        );
        let bots = m.bots_for("R58M", None);
        let before = m.prepare("R58M", &bots);
        assert!(matches!(&before[0], Prepared::Skip { reason, .. } if reason.contains("run sync")));
        m.sync(Some("fw"));
        let after = m.prepare("R58M", &bots);
        let Prepared::Run(run) = &after[0] else {
            panic!("{after:?}")
        };
        assert!(run
            .spec
            .args
            .contains(&"--allow-untested-version".to_string()));
        assert!(!run.spec.args.contains(&"--su".to_string()));
        // target_level 0 means no target: the flag is not passed at all.
        assert!(!run.spec.args.contains(&"--target-level".to_string()));
        assert!(matches!(&after[1], Prepared::Skip { bot, .. } if bot == "other"));
    }

    #[test]
    fn prune_keeps_newest_runs() {
        let t = TempDir::new("prune");
        for i in 0..5 {
            fs::create_dir_all(t.path().join(format!("2026120{i}-000000-000-0"))).expect("mkdir");
        }
        prune_runs(t.path(), 2);
        let mut left: Vec<String> = fs::read_dir(t.path())
            .expect("dir")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        left.sort();
        assert_eq!(left, vec!["20261203-000000-000-0", "20261204-000000-000-0"]);
        assert!(new_run_id() < new_run_id());
    }
}
