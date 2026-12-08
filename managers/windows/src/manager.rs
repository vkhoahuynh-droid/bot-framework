//! The manager's working parts: config, store, collector, adb and the release source, plus
//! device targeting and turning (device, bot) into a ready-to-run, gate-checked bot command.

use crate::collect::{Collector, RunContext, RunRecord};
use crate::config::{BotConfig, Channel, Config};
use crate::devices::{self, check_gates, check_ios_gates, Adb, DeviceEntry, Gate, RootInfo};
use crate::ios::{
    check_ios_version, expired_text, find_runner, fmt_utc, version_warning, IosDevice, IosHost,
    SigningStatus, VersionCheck,
};
use crate::log;
use crate::manifest::{PLATFORM, PLATFORM_IOS};
use crate::power::{self, LockState, Phone, WakeGuard};
use crate::release::{GitHubWrite, ReleaseSource};
use crate::runner::{run_bot, RunResult, RunSpec, Stop, REPORT_FILE};
use crate::store::{verdict, HealthEvent, Store, SyncOutcome, Verdict};
use crate::triage;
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
/// `history.jsonl` outcome of a daily session skipped at a secure lock screen.
pub const DEVICE_LOCKED: &str = "device_locked";

pub struct Manager {
    pub cfg: Config,
    pub data_dir: PathBuf,
    pub store: Store,
    pub collector: Collector,
    pub adb: Box<dyn Adb>,
    pub ios: Option<IosHost>,
    pub source: Box<dyn ReleaseSource>,
    /// GitHub writes for the fix loop (bundles and issues). `None` until `with_github`.
    pub github: Option<Box<dyn GitHubWrite>>,
    /// Separate client for the bundle calls on the diagnostics repo (draft release, asset
    /// upload), set when `fix_loop.diagnostics_token_env` holds a token. `None`: `github`.
    pub diagnostics_github: Option<Box<dyn GitHubWrite>>,
    /// Values scrubbed from diagnostic bundles and issue text (every GitHub token).
    pub secrets: Vec<String>,
    /// One fix-loop report pass at a time.
    pub report_lock: Mutex<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    Android,
    Ios,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
    pub serial: String,
    pub kind: DeviceKind,
}

/// A gate-checked bot command for one device.
#[derive(Debug, Clone)]
pub struct PreparedRun {
    pub run_id: String,
    pub bot: String,
    pub channel: Channel,
    pub version: String,
    pub serial: String,
    /// The game's Android package from the manifest (the in-use check ignores it).
    pub package: Option<String>,
    pub spec: RunSpec,
}

/// How `execute_daily` ended.
#[derive(Debug)]
pub enum DailyEnd {
    /// The bot ran (or `execute` failed).
    Ran(Result<RunRecord, String>),
    /// A secure lock screen stayed up: the bot did not start. Holds the neutral
    /// `device_locked` history record.
    DeviceLocked(Result<RunRecord, String>),
}

#[derive(Debug, Clone)]
pub enum Prepared {
    Run(Box<PreparedRun>),
    Skip { bot: String, reason: String },
}

/// Per-run settings that replace the bot's config for one run only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunOptions {
    /// `--max-levels` for this run instead of the bot's `max_levels` (daily sessions).
    pub max_levels: Option<u64>,
}

impl Manager {
    pub fn new(cfg: Config, adb: Box<dyn Adb>, source: Box<dyn ReleaseSource>) -> Self {
        let data_dir = cfg.data_dir();
        let ios = cfg.ios.enabled.then(|| IosHost::from_config(&cfg));
        Manager {
            store: Store::new(&data_dir, MANAGER_VERSION)
                .with_health_check(cfg.health_check.clone()),
            collector: Collector::new(&data_dir),
            data_dir,
            cfg,
            adb,
            ios,
            source,
            github: None,
            diagnostics_github: None,
            secrets: Vec::new(),
            report_lock: Mutex::new(()),
        }
    }

    #[cfg(test)]
    pub fn with_ios(mut self, ios: IosHost) -> Self {
        self.ios = Some(ios);
        self
    }

    pub fn with_github(mut self, github: Box<dyn GitHubWrite>, secrets: Vec<String>) -> Self {
        self.github = Some(github);
        self.add_secrets(secrets);
        self
    }

    /// The client for diagnostics-repo bundle calls only, and its token (always scrubbed).
    pub fn with_diagnostics_github(
        mut self,
        github: Box<dyn GitHubWrite>,
        secrets: Vec<String>,
    ) -> Self {
        self.diagnostics_github = Some(github);
        self.add_secrets(secrets);
        self
    }

    /// The client for bundle uploads: the diagnostics client when set, else the main one.
    pub fn bundle_github(&self) -> Option<&dyn GitHubWrite> {
        self.diagnostics_github
            .as_deref()
            .or(self.github.as_deref())
    }

    fn add_secrets(&mut self, secrets: Vec<String>) {
        for s in secrets {
            if !s.is_empty() && !self.secrets.contains(&s) {
                self.secrets.push(s);
            }
        }
    }

    /// Installs the newest release for every channel a bot uses. Returns false on any failure.
    pub fn sync(&self, only: Option<&str>) -> bool {
        self.sync_with(&self.cfg, only)
    }

    /// `sync` for the bots and devices of `cfg` (the daemon's live-reloaded config).
    pub fn sync_with(&self, cfg: &Config, only: Option<&str>) -> bool {
        let mut ok = true;
        for bot in cfg.bots.iter().filter(|b| b.enabled) {
            if only.is_some_and(|o| o != bot.name) {
                continue;
            }
            for channel in cfg.channels_for(bot) {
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
        self.discover_with(&self.cfg)
    }

    /// `discover` with the TCP targets of `cfg`.
    pub fn discover_with(&self, cfg: &Config) -> Result<Vec<DeviceEntry>, String> {
        for d in cfg.devices.iter().filter(|d| d.enabled && d.auto_connect) {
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
        targets_in(&self.cfg, found)
    }

    /// USB iPhones via `go-ios` (empty when `ios` is not enabled/configured).
    pub fn discover_ios(&self) -> Result<Vec<IosDevice>, String> {
        match &self.ios {
            Some(ios) => ios.discover(),
            None => Ok(Vec::new()),
        }
    }

    /// Paired USB iPhones the manager may use (respecting `devices` enablement in `manager.json`).
    pub fn ios_targets(&self, found: &[IosDevice]) -> Vec<String> {
        ios_targets_in(&self.cfg, found)
    }

    /// Bots configured to run on a device.
    pub fn bots_for(&self, serial: &str, only: Option<&str>) -> Vec<&BotConfig> {
        self.cfg.bots_for(serial, only)
    }

    pub fn channel_for(&self, serial: &str, bot: &BotConfig) -> Channel {
        self.cfg.channel_for(serial, bot)
    }

    #[cfg(test)]
    pub fn prepare(&self, serial: &str, bots: &[&BotConfig]) -> Vec<Prepared> {
        self.prepare_android(&self.cfg, serial, bots, RunOptions::default())
    }

    /// Checks gates and builds the bot command for each bot on an Android device.
    fn prepare_android(
        &self,
        cfg: &Config,
        serial: &str,
        bots: &[&BotConfig],
        opts: RunOptions,
    ) -> Vec<Prepared> {
        let dev_cfg = cfg.device(serial);
        let mut root: Option<RootInfo> = None;
        let mut codes: HashMap<String, Option<u64>> = HashMap::new();
        let mut out = Vec::new();
        for bot in bots {
            let channel = cfg.channel_for(serial, bot);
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
            let Some(plat) = installed.for_platform(PLATFORM) else {
                out.push(Prepared::Skip {
                    bot: bot.name.clone(),
                    reason: format!("no {PLATFORM} build in this release"),
                });
                continue;
            };
            let Some(package) = installed.manifest.package.as_deref() else {
                out.push(Prepared::Skip {
                    bot: bot.name.clone(),
                    reason: "manifest has no Android package".into(),
                });
                continue;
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
            let code = *codes
                .entry(package.to_string())
                .or_insert_with(|| devices::version_code(self.adb.as_ref(), serial, package));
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
            if let Some(n) = opts.max_levels.or(bot.max_levels) {
                args.extend(["--max-levels".into(), n.to_string()]);
            }
            // Only when set: bots built before the flag existed reject it as unknown.
            if let Some(n) = bot.target_level.filter(|&n| n > 0) {
                args.extend(["--target-level".into(), n.to_string()]);
            }
            if allow_untested {
                args.push("--allow-untested-version".into());
            }
            for (flag, path) in &plat.assets {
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
                package: Some(package.to_string()),
                spec: RunSpec {
                    program: plat.exe.clone(),
                    args,
                    run_dir,
                    max_run: Duration::from_secs(bot.max_run_secs),
                    stall_timeout: Duration::from_secs(bot.stall_timeout_secs),
                },
            })));
        }
        out
    }

    /// Checks iOS gates (pairing, iOS version, WDA signing expiry, game `CFBundleVersion`) and
    /// ensures the per-device tunnel + WDA runner are up before building each `windows-ios` run.
    fn prepare_ios(
        &self,
        cfg: &Config,
        udid: &str,
        bots: &[&BotConfig],
        opts: RunOptions,
    ) -> Vec<Prepared> {
        let skip_all = |reason: String| -> Vec<Prepared> {
            bots.iter()
                .map(|b| Prepared::Skip {
                    bot: b.name.clone(),
                    reason: reason.clone(),
                })
                .collect()
        };
        let Some(ios) = &self.ios else {
            return skip_all("iOS support is disabled".into());
        };
        let dev = ios.probe(udid);
        if !dev.paired {
            return skip_all(
                dev.error
                    .unwrap_or_else(|| "iPhone is not paired or trusted".into()),
            );
        }
        if let Some(v) = dev.version() {
            match check_ios_version(v) {
                VersionCheck::Verified => {}
                VersionCheck::AboveCeiling => {
                    if let Some(w) = version_warning(v) {
                        log!("ios", "{udid}: {w}");
                    }
                }
                VersionCheck::TooOld => {
                    return skip_all(
                        version_warning(v)
                            .unwrap_or_else(|| format!("iOS {v} is below the minimum")),
                    );
                }
            }
        }
        let apps = match ios.apps(udid) {
            Ok(a) => a,
            Err(e) => return skip_all(e),
        };
        let runner = match find_runner(&apps, &ios.config().preferred_runner_ids()) {
            Ok(r) => r,
            Err(e) => return skip_all(e),
        };
        match ios.signing(udid, &runner) {
            SigningStatus::Valid { .. } => {
                if let Ok(Some(_)) = ios.pauses.clear(udid) {
                    log!("ios", "{udid}: WDA signing valid again; unpaused");
                }
            }
            SigningStatus::ExpiringSoon {
                remaining_hours,
                expires_at,
            } => {
                if let Ok(Some(_)) = ios.pauses.clear(udid) {
                    log!("ios", "{udid}: WDA signing valid again; unpaused");
                }
                log!(
                    "ios",
                    "WARN {udid}: WDA signing expires {} ({remaining_hours} h left) — SideStore's \
                     daily refresh was missed; run Refresh All Apps on the iPhone",
                    fmt_utc(&expires_at)
                );
            }
            SigningStatus::Expired { expires_at } => {
                let detail = expired_text(&expires_at);
                let exp_str = fmt_utc(&expires_at);
                let _ = ios.pauses.pause(udid, &detail, &exp_str);
                // Neutral `device` outcome in the health gate: signing expiry is never a bot bug
                // and must never trigger auto-rollback or quarantine.
                if self.cfg.health_check.enabled {
                    for bot in bots {
                        let ch = cfg.channel_for(udid, bot);
                        if let Ok(inst) = self.store.installed(&bot.name, ch) {
                            let _ = self.store.record_run(
                                &bot.name,
                                ch,
                                &inst.version,
                                &Verdict::Neutral,
                            );
                        }
                    }
                }
                let already_reported = ios.pauses.get(udid).and_then(|p| p.issue).is_some();
                if !already_reported {
                    match triage::report_ios_signing_expired(
                        self,
                        udid,
                        &dev.describe(),
                        &runner,
                        &exp_str,
                        &detail,
                    ) {
                        Ok(Some((num, url))) => {
                            let repo = self
                                .cfg
                                .fix_loop
                                .diagnostics_repo
                                .as_deref()
                                .or_else(|| {
                                    self.cfg
                                        .bots
                                        .iter()
                                        .find(|b| b.enabled)
                                        .map(|b| b.repo.as_str())
                                })
                                .unwrap_or("");
                            let _ = ios.pauses.set_issue(udid, repo, num, &url);
                            log!(
                                "ios",
                                "{udid}: paused (WDA signing expired); opened needs-human #{num} {url}"
                            );
                        }
                        Ok(None) => log!("ios", "{udid}: paused ({detail})"),
                        Err(e) => log!(
                            "ios",
                            "{udid}: paused ({detail}); failed to open needs-human issue: {e}"
                        ),
                    }
                }
                return skip_all(format!("paused: {detail}"));
            }
            SigningStatus::Unavailable(msg) => {
                log!("ios", "{udid}: {msg}");
            }
        }

        let dev_cfg = cfg.device(udid);
        let allow = dev_cfg.is_some_and(|d| d.allow_untested_version);
        let mut wda_url: Option<String> = None;
        let mut out = Vec::new();
        for bot in bots {
            let channel = cfg.channel_for(udid, bot);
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
            let Some(plat) = installed.for_platform(PLATFORM_IOS) else {
                out.push(Prepared::Skip {
                    bot: bot.name.clone(),
                    reason: format!("no {PLATFORM_IOS} build in this release"),
                });
                continue;
            };
            let game_ver = installed.manifest.ios.as_ref().and_then(|m| {
                apps.iter()
                    .find(|a| a.bundle_id == m.bundle_id)
                    .and_then(|a| a.bundle_version.as_deref())
            });
            let allow_untested = match check_ios_gates(&installed.manifest, game_ver, allow) {
                Gate::Run { allow_untested } => allow_untested,
                Gate::Skip(reason) => {
                    out.push(Prepared::Skip {
                        bot: bot.name.clone(),
                        reason,
                    });
                    continue;
                }
            };
            let url = match &wda_url {
                Some(u) => u.clone(),
                None => match ios.ensure_wda(udid, &runner) {
                    Ok(u) => {
                        wda_url = Some(u.clone());
                        u
                    }
                    Err(e) => {
                        out.push(Prepared::Skip {
                            bot: bot.name.clone(),
                            reason: e,
                        });
                        continue;
                    }
                },
            };

            let run_id = new_run_id();
            let run_dir = self
                .data_dir
                .join("runs")
                .join(&bot.name)
                .join(safe_component(udid))
                .join(&run_id);
            let mut args: Vec<String> = vec![
                "--platform".into(),
                PLATFORM_IOS.into(),
                "--device".into(),
                udid.into(),
                "--wda-url".into(),
                url,
                "--input-mode".into(),
                "wda".into(),
            ];
            if let Some(exe) = ios.tool_exe() {
                args.extend(["--ios-tool".into(), exe.to_string_lossy().into_owned()]);
            }
            args.extend([
                "--artifacts".into(),
                run_dir.to_string_lossy().into_owned(),
                "--report".into(),
                run_dir.join(REPORT_FILE).to_string_lossy().into_owned(),
            ]);
            if let Some(n) = opts.max_levels.or(bot.max_levels) {
                args.extend(["--max-levels".into(), n.to_string()]);
            }
            if let Some(n) = bot.target_level.filter(|&n| n > 0) {
                args.extend(["--target-level".into(), n.to_string()]);
            }
            if allow_untested {
                args.push("--allow-untested-version".into());
            }
            for (flag, path) in &plat.assets {
                args.extend([flag.clone(), path.to_string_lossy().into_owned()]);
            }
            if let Some(flag) = &bot.persistent_data_dir {
                let dir = self
                    .data_dir
                    .join("persistent")
                    .join(&bot.name)
                    .join(safe_component(udid));
                let _ = fs::create_dir_all(&dir);
                args.extend([flag.clone(), dir.to_string_lossy().into_owned()]);
            }
            args.extend(bot.extra_args.iter().cloned());

            out.push(Prepared::Run(Box::new(PreparedRun {
                run_id,
                bot: bot.name.clone(),
                channel,
                version: installed.version.clone(),
                serial: udid.to_string(),
                package: None,
                spec: RunSpec {
                    program: plat.exe.clone(),
                    args,
                    run_dir,
                    max_run: Duration::from_secs(bot.max_run_secs),
                    stall_timeout: Duration::from_secs(bot.stall_timeout_secs),
                },
            })));
        }
        out
    }

    /// Prepares runs for either an Android serial or an iOS UDID.
    pub fn prepare_target(&self, target: &Target, bots: &[&BotConfig]) -> Vec<Prepared> {
        self.prepare_target_with(&self.cfg, target, bots, RunOptions::default())
    }

    /// `prepare_target` with the device settings of `cfg` (the daemon's live config) and
    /// per-run overrides. The bot configs are never changed.
    pub fn prepare_target_with(
        &self,
        cfg: &Config,
        target: &Target,
        bots: &[&BotConfig],
        opts: RunOptions,
    ) -> Vec<Prepared> {
        match target.kind {
            DeviceKind::Android => self.prepare_android(cfg, &target.serial, bots, opts),
            DeviceKind::Ios => self.prepare_ios(cfg, &target.serial, bots, opts),
        }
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

    /// A daily session on an Android phone (Phase 7c): wake it, check the lock screen, run it
    /// through `execute`, and restore the phone on every exit path (`WakeGuard`).
    ///
    /// `was_screen_off` comes from the pre-checks; `settle` is the pause before the lock check.
    /// A phone still locked after a second `wm dismiss-keyguard` is never unlocked by the
    /// manager: the session ends as `device_locked` (neutral: no health gate, no triage). An
    /// unreadable lock state does not block the run (the bot reports what it finds).
    pub fn execute_daily(
        &self,
        run: &PreparedRun,
        cancel: &Arc<AtomicBool>,
        was_screen_off: bool,
        settle: Duration,
    ) -> DailyEnd {
        let phone = Phone::new(self.adb.as_ref(), &run.serial);
        let stay_on = phone.stay_on_setting();
        let _restore = WakeGuard::new(phone, was_screen_off, stay_on);
        for e in phone.wake() {
            log!("power", "WARN {}: wake: {e}", run.serial);
        }
        power::settle(settle, cancel);
        let mut lock = phone.lock_state();
        if lock == LockState::Locked && !cancel.load(Ordering::SeqCst) {
            // A non-secure keyguard can take a moment to go: ask once more.
            if let Err(e) = phone.dismiss_keyguard() {
                log!("power", "WARN {}: {e}", run.serial);
            }
            power::settle(settle, cancel);
            lock = phone.lock_state();
        }
        match lock {
            LockState::Locked => {
                log!(
                    "daily",
                    "{}: device_locked: a secure lock screen is up; skipping {} (the manager \
                     never enters a PIN; set the screen lock to None or Swipe)",
                    run.serial,
                    run.bot
                );
                DailyEnd::DeviceLocked(self.record_device_locked(run))
            }
            LockState::Unknown => {
                log!(
                    "power",
                    "WARN {}: cannot read the lock screen state; running {} anyway",
                    run.serial,
                    run.bot
                );
                DailyEnd::Ran(self.execute(run, cancel))
            }
            LockState::Unlocked => DailyEnd::Ran(self.execute(run, cancel)),
        }
    }

    /// Appends a `device_locked` record to `history.jsonl`: no levels, no triage, and not
    /// counted by the health gate (the bot never started).
    fn record_device_locked(&self, run: &PreparedRun) -> Result<RunRecord, String> {
        let now = crate::util::now_ms();
        let result = RunResult {
            stop: Stop::Exited,
            exit_code: None,
            outcome: DEVICE_LOCKED.into(),
            started_ms: now,
            ended_ms: now,
            event_counts: Default::default(),
            invalid_lines: 0,
            levels: 0,
            started: None,
            finished: None,
            protocol_warnings: Vec::new(),
        };
        let ctx = RunContext {
            run_id: run.run_id.clone(),
            bot: run.bot.clone(),
            version: run.version.clone(),
            channel: run.channel.as_str().to_string(),
            device: run.serial.clone(),
            run_dir: run.spec.run_dir.clone(),
        };
        let analyzed = self.collector.analyze(&ctx, &result)?;
        self.collector.finish(&ctx, analyzed)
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

/// Online adb devices `cfg` lets the manager use.
pub fn targets_in(cfg: &Config, found: &[DeviceEntry]) -> Vec<String> {
    found
        .iter()
        .filter(|d| d.online() && cfg.uses_device(&d.serial))
        .map(|d| d.serial.clone())
        .collect()
}

/// Paired iPhones `cfg` lets the manager use.
pub fn ios_targets_in(cfg: &Config, found: &[IosDevice]) -> Vec<String> {
    found
        .iter()
        .filter(|d| d.online() && cfg.uses_device(&d.udid))
        .map(|d| d.udid.clone())
        .collect()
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
