//! Windows bot manager (Bot Manager plan, Phases 2 and 3).
//!
//! Installs bots from GitHub Releases (verified, atomic, with rollback), discovers adb devices,
//! runs bots under a watchdog on several devices in parallel, and collects reports and unknowns.
//! Phase 3 adds the fix loop: diagnostic bundles and `bot-failure` issues for triaged runs,
//! and a post-update health gate with automatic rollback.

mod bundle;
mod collect;
mod config;
mod daily;
mod dashboard;
mod devices;
mod ios;
mod manager;
mod manifest;
mod power;
mod release;
mod runner;
mod scheduler;
mod store;
mod triage;
mod util;

#[cfg(all(test, windows))]
mod itests;

use config::{Channel, Config};
use devices::{AdbExe, Gate};
use manager::{Manager, MANAGER_VERSION};
use release::GitHubClient;
use scheduler::PassResult;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "\
usage: bot-manager [--config <manager.json>] <command>

commands:
  devices                                  list adb and iOS devices, gates and signing state
  ios doctor [--device <udid>]             check go-ios, usbmuxd, pairing, iOS version, DDI,
                                           tunnel, WDA install, signing expiry and /status
  sync [--bot <name>]                      install the newest release of each bot channel
  rollback <bot> [--channel stable|beta]   switch a channel back to its previous version
  run-once [--bot <name>] [--device <serial>]
                                           run eligible bots now (devices in parallel)
  daemon                                   poll releases and run on schedule until Ctrl-C
                                           (re-reads the config file while it runs)
  status                                   installed versions, health, daily plans and
                                           recent runs
  schedule list                            daily schedule settings and today's progress
  schedule on|off <bot>                    switch a bot's schedule.daily on or off in the
                                           config file (a running daemon picks it up)
  report-triage [--dry-run]                upload bundles and open bot-failure issues for
                                           runs that need triage and are not reported yet
  unquarantine <bot> [<version>] [--channel stable|beta]
                                           let sync install an auto-rolled-back version again

options:
  --config <path>   config file (default: $BOT_MANAGER_CONFIG or .\\manager.json)
  --dry-run         report-triage: show what would be sent; send and write nothing
  --help, --version

The GitHub token is read from the environment variable named by github_token_env
(default BOT_MANAGER_GITHUB_TOKEN). It is never written to disk or logs.";

struct Cli {
    config: PathBuf,
    command: String,
    positional: Vec<String>,
    bot: Option<String>,
    device: Option<String>,
    channel: Option<String>,
    dry_run: bool,
}

fn parse_cli(args: Vec<String>) -> Result<Option<Cli>, String> {
    let mut cli = Cli {
        config: std::env::var_os("BOT_MANAGER_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("manager.json")),
        command: String::new(),
        positional: Vec::new(),
        bot: None,
        device: None,
        channel: None,
        dry_run: false,
    };
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
            _ => (a.clone(), None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| it.next())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag.as_str() {
            "--help" | "-h" => return Ok(None),
            "--version" | "-V" => {
                println!("bot-manager {MANAGER_VERSION}");
                std::process::exit(0);
            }
            "--config" => cli.config = PathBuf::from(value("--config")?),
            "--bot" => cli.bot = Some(value("--bot")?),
            "--device" => cli.device = Some(value("--device")?),
            "--channel" => cli.channel = Some(value("--channel")?),
            "--dry-run" if inline.is_none() => cli.dry_run = true,
            f if f.starts_with('-') => return Err(format!("unknown option {f}")),
            _ if cli.command.is_empty() => cli.command = a,
            _ => cli.positional.push(a),
        }
    }
    if cli.command.is_empty() {
        return Ok(None);
    }
    Ok(Some(cli))
}

fn main() -> ExitCode {
    let cli = match parse_cli(std::env::args().skip(1).collect()) {
        Ok(Some(c)) => c,
        Ok(None) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("bot-manager: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(cli) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("bot-manager: {e}");
            ExitCode::from(2)
        }
    }
}

fn build_manager(cfg: Config) -> Result<Manager, String> {
    let token = std::env::var(&cfg.github_token_env)
        .ok()
        .filter(|t| !t.trim().is_empty());
    if token.is_none() {
        log!(
            "github",
            "{} is not set; only public repositories are reachable",
            cfg.github_token_env
        );
    }
    let secrets: Vec<String> = token.iter().cloned().collect();
    let client = GitHubClient::new(&cfg.api_base, token)?;
    let diagnostics = match &cfg.fix_loop.diagnostics_token_env {
        None => None,
        Some(env) => {
            let t = std::env::var(env).ok().filter(|t| !t.trim().is_empty());
            if t.is_none() && cfg.fix_loop.enabled {
                log!(
                    "github",
                    "{env} (fix_loop.diagnostics_token_env) is not set; diagnostic bundles \
                     cannot be uploaded and reporting will fail until it is"
                );
            }
            t
        }
    };
    let adb = AdbExe::new(util::resolve_program(&cfg.adb_path));
    let mut mgr = Manager::new(cfg, Box::new(adb), Box::new(client.clone()))
        .with_github(Box::new(client), secrets);
    if let Some(t) = diagnostics {
        let diag = GitHubClient::new(&mgr.cfg.api_base, Some(t.clone()))?;
        mgr = mgr.with_diagnostics_github(Box::new(diag), vec![t]);
    }
    Ok(mgr)
}

/// Channel from `--channel`, or the bot's configured channel.
fn channel_arg(mgr: &Manager, cli: &Cli, bot: &str) -> Result<Channel, String> {
    let bot_cfg = mgr
        .cfg
        .bot(bot)
        .ok_or_else(|| format!("no bot named {bot}"))?;
    match &cli.channel {
        Some(c) => Channel::parse(c).ok_or_else(|| "--channel must be stable or beta".into()),
        None => Ok(bot_cfg.channel),
    }
}

fn report_triage(mgr: &Manager, dry_run: bool) -> Result<bool, String> {
    let outcomes = triage::report_pending(mgr, dry_run)?;
    if outcomes.is_empty() {
        println!("nothing to report: no unreported runs need triage");
        return Ok(true);
    }
    let mut ok = true;
    for o in &outcomes {
        let what = match &o.action {
            triage::Action::Opened { issue, url } => format!("opened #{issue} {url}"),
            triage::Action::Commented { issue } => format!("commented on #{issue}"),
            triage::Action::Counted { issue } => format!("duplicate of #{issue}"),
            triage::Action::Skipped(r) => format!("skipped: {r}"),
            triage::Action::DryRun(d) => format!("dry run: {d}"),
            triage::Action::Failed(e) => {
                ok = false;
                format!("FAILED (will retry): {e}")
            }
        };
        println!("{} {} [{}]: {what}", o.bot, o.run_id, o.fingerprint);
    }
    Ok(ok)
}

fn run(cli: Cli) -> Result<bool, String> {
    let cfg = Config::load(&cli.config)?;
    if let Some(b) = &cli.bot {
        if cfg.bot(b).is_none() {
            return Err(format!("no bot named {b} in {}", cli.config.display()));
        }
    }
    let mgr = build_manager(cfg)?;
    match cli.command.as_str() {
        "sync" => Ok(mgr.sync(cli.bot.as_deref())),
        "rollback" => {
            let bot = cli.positional.first().ok_or("rollback needs a bot name")?;
            let channel = channel_arg(&mgr, &cli, bot)?;
            let (from, to) = mgr.store.rollback(bot, channel)?;
            log!("rollback", "{bot} {}: {from} -> {to}", channel.as_str());
            Ok(true)
        }
        "unquarantine" => {
            let bot = cli
                .positional
                .first()
                .ok_or("unquarantine needs a bot name")?;
            let channel = channel_arg(&mgr, &cli, bot)?;
            let version = cli.positional.get(1).map(String::as_str);
            let removed = mgr.store.unquarantine(bot, channel, version)?;
            if removed.is_empty() {
                println!(
                    "{bot} {}: nothing quarantined{}",
                    channel.as_str(),
                    version.map(|v| format!(" for {v}")).unwrap_or_default()
                );
            } else {
                println!(
                    "{bot} {}: released {} from quarantine; the next sync may install it",
                    channel.as_str(),
                    removed.join(", ")
                );
            }
            Ok(true)
        }
        "report-triage" => {
            if !mgr.cfg.fix_loop.enabled && !cli.dry_run {
                return Err(
                    "fix_loop.enabled is false in the config; enable it or use --dry-run".into(),
                );
            }
            report_triage(&mgr, cli.dry_run)
        }
        "devices" => cmd_devices(&mgr),
        "ios" => match cli.positional.first().map(String::as_str) {
            Some("doctor") => cmd_ios_doctor(&mgr, cli.device.as_deref()),
            Some(sub) => Err(format!("unknown ios subcommand {sub} (expected doctor)")),
            None => Err("ios needs a subcommand (expected doctor)".into()),
        },
        "run-once" => {
            let cancel = Arc::new(AtomicBool::new(false));
            let c = cancel.clone();
            let _ = ctrlc::set_handler(move || c.store(true, Ordering::SeqCst));
            let results =
                scheduler::run_once(&mgr, cli.bot.as_deref(), cli.device.as_deref(), &cancel)?;
            let ok = summarize(&results);
            if mgr.cfg.fix_loop.enabled {
                // A failed report is retried by the next run-once, daemon or report-triage.
                if let Err(e) = report_triage(&mgr, false) {
                    log!("triage", "report pass failed: {e}");
                }
            }
            Ok(ok)
        }
        "daemon" => {
            let stop = Arc::new(AtomicBool::new(false));
            let s = stop.clone();
            ctrlc::set_handler(move || {
                s.store(true, Ordering::SeqCst);
            })
            .map_err(|e| format!("cannot install the Ctrl-C handler: {e}"))?;
            let mut opts = scheduler::DaemonOptions::new(Duration::from_secs(1));
            opts.config_path = Some(cli.config.clone());
            if mgr.cfg.dashboard.enabled {
                opts.dashboard = Some(dashboard::DashboardLaunch::new(mgr.cfg.dashboard.port));
            }
            scheduler::daemon_with(&mgr, &stop, opts);
            Ok(true)
        }
        "status" => {
            cmd_status(&mgr);
            Ok(true)
        }
        "schedule" => cmd_schedule(&mgr, &cli),
        other => Err(format!("unknown command {other}")),
    }
}

fn cmd_ios_doctor(mgr: &Manager, only: Option<&str>) -> Result<bool, String> {
    let owned;
    let host = match &mgr.ios {
        Some(h) => h,
        None => {
            owned = ios::IosHost::from_config(&mgr.cfg);
            &owned
        }
    };
    let lines = host.doctor(only);
    let mut ok = true;
    for l in &lines {
        if l.level == ios::Level::Fail {
            ok = false;
        }
        let dev = l
            .device
            .as_deref()
            .map(|d| format!("[{d}] "))
            .unwrap_or_default();
        println!("[{}] {dev}{}: {}", l.level.label(), l.check, l.detail);
    }
    Ok(ok)
}

fn cmd_devices(mgr: &Manager) -> Result<bool, String> {
    let found = match mgr.discover() {
        Ok(f) => f,
        Err(e) if mgr.ios.is_some() => {
            eprintln!("adb discovery failed (continuing with iOS): {e}");
            Vec::new()
        }
        Err(e) => return Err(e),
    };
    if found.is_empty() {
        println!("no adb devices");
    } else {
        let targets = mgr.targets(&found);
        for d in &found {
            let managed = if targets.contains(&d.serial) {
                "managed"
            } else {
                "ignored"
            };
            println!(
                "{}  {}  {}  {}",
                d.serial,
                d.state,
                d.model.as_deref().unwrap_or("-"),
                if d.online() { managed } else { "-" }
            );
            if !d.online() {
                continue;
            }
            let su = mgr.cfg.device(&d.serial).and_then(|c| c.su.as_deref());
            let root = devices::detect_root(mgr.adb.as_ref(), &d.serial, su);
            println!(
                "    root: {}",
                match (root.root, &root.su) {
                    (false, _) => "no".to_string(),
                    (true, None) => "yes (adbd)".to_string(),
                    (true, Some(s)) => format!("yes ({s})"),
                }
            );
            for bot in mgr.bots_for(&d.serial, None) {
                let channel = mgr.channel_for(&d.serial, bot);
                let line = match mgr.store.installed(&bot.name, channel) {
                    Err(e) => e,
                    Ok(inst) => match inst.manifest.package.as_deref() {
                        None => "skip: no Android package in manifest".into(),
                        Some(pkg) => {
                            let code = devices::version_code(mgr.adb.as_ref(), &d.serial, pkg);
                            let allow = mgr
                                .cfg
                                .device(&d.serial)
                                .is_some_and(|c| c.allow_untested_version);
                            let gate =
                                match devices::check_gates(&inst.manifest, &root, code, allow) {
                                    Gate::Run {
                                        allow_untested: false,
                                    } => "ready".to_string(),
                                    Gate::Run {
                                        allow_untested: true,
                                    } => "ready (untested game version)".to_string(),
                                    Gate::Skip(r) => format!("skip: {r}"),
                                };
                            format!(
                                "{} {} [{pkg}], game versionCode {}: {gate}",
                                inst.version,
                                channel.as_str(),
                                code.map(|c| c.to_string()).unwrap_or_else(|| "-".into())
                            )
                        }
                    },
                };
                println!("    {}: {line}", bot.name);
            }
        }
    }
    if let Some(ios) = &mgr.ios {
        match mgr.discover_ios() {
            Ok(iphones) if iphones.is_empty() => println!("no iOS devices"),
            Ok(iphones) => {
                let targets = mgr.ios_targets(&iphones);
                for d in &iphones {
                    let managed = if targets.contains(&d.udid) {
                        "managed"
                    } else {
                        "ignored"
                    };
                    let state = if d.paired { "paired" } else { "unpaired" };
                    println!(
                        "{}  ios/{state}  {}  {}",
                        d.udid,
                        d.describe(),
                        if d.paired { managed } else { "-" }
                    );
                    if !d.paired {
                        if let Some(e) = &d.error {
                            println!("    error: {e}");
                        }
                        continue;
                    }
                    if let Some(v) = d.version() {
                        if let Some(w) = ios::version_warning(v) {
                            println!("    iOS version warning: {w}");
                        }
                    }
                    if let Some(p) = ios.pauses.get(&d.udid) {
                        println!("    PAUSED: {}", p.reason);
                    }
                    let apps = ios.apps(&d.udid).unwrap_or_default();
                    for bot in mgr.bots_for(&d.udid, None) {
                        let channel = mgr.channel_for(&d.udid, bot);
                        let line = match mgr.store.installed(&bot.name, channel) {
                            Err(e) => e,
                            Ok(inst) => match &inst.manifest.ios {
                                None => "skip: no ios section in manifest".into(),
                                Some(ios_m) => {
                                    let ver = apps
                                        .iter()
                                        .find(|a| a.bundle_id == ios_m.bundle_id)
                                        .and_then(|a| a.bundle_version.as_deref());
                                    let allow = mgr
                                        .cfg
                                        .device(&d.udid)
                                        .is_some_and(|c| c.allow_untested_version);
                                    let gate = match devices::check_ios_gates(
                                        &inst.manifest,
                                        ver,
                                        allow,
                                    ) {
                                        Gate::Run {
                                            allow_untested: false,
                                        } => "ready".to_string(),
                                        Gate::Run {
                                            allow_untested: true,
                                        } => "ready (untested game version)".to_string(),
                                        Gate::Skip(r) => format!("skip: {r}"),
                                    };
                                    format!(
                                        "{} {} [{}], game CFBundleVersion {}: {gate}",
                                        inst.version,
                                        channel.as_str(),
                                        ios_m.bundle_id,
                                        ver.unwrap_or("-")
                                    )
                                }
                            },
                        };
                        println!("    {}: {line}", bot.name);
                    }
                }
            }
            Err(e) => eprintln!("iOS discovery failed: {e}"),
        }
    }
    Ok(true)
}

fn cmd_status(mgr: &Manager) {
    println!(
        "bot-manager {MANAGER_VERSION}, data {}",
        mgr.data_dir.display()
    );
    for bot in &mgr.cfg.bots {
        println!(
            "{} ({}){}",
            bot.name,
            bot.repo,
            if bot.enabled { "" } else { " [disabled]" }
        );
        let state = mgr.store.load_state(&bot.name);
        if state.channels.is_empty() {
            println!("    not installed (run sync)");
        } else {
            println!(
                "    on disk: {}",
                mgr.store.versions_on_disk(&bot.name).join(", ")
            );
        }
        for (ch, s) in &state.channels {
            let current = s.current.as_deref().unwrap_or("-");
            let ok = s
                .current
                .as_deref()
                .map(|v| match mgr.store.verify_version(&bot.name, v) {
                    Ok(_) => "verified".to_string(),
                    Err(e) => format!("BROKEN: {e}"),
                })
                .unwrap_or_default();
            println!(
                "    {ch}: current {current} ({ok}), previous {}",
                s.previous.as_deref().unwrap_or("-")
            );
            if s.current.is_some() {
                let health = match &s.health {
                    store::Health::Healthy => "healthy".to_string(),
                    store::Health::Pending {
                        consecutive_ok,
                        consecutive_fail,
                        ..
                    } => format!(
                        "pending ({consecutive_ok}/{} clean runs, {consecutive_fail}/{} failures before rollback)",
                        mgr.cfg.health_check.min_success_runs,
                        mgr.cfg.health_check.max_failures_before_rollback
                    ),
                };
                println!(
                    "        health: {health}{}",
                    if mgr.cfg.health_check.enabled {
                        ""
                    } else {
                        " (health_check disabled)"
                    }
                );
            }
            for q in &s.quarantined {
                println!("        quarantined: {} ({})", q.version, q.reason);
            }
        }
    }
    println!(
        "fix loop: {}, {} run(s) waiting to be reported",
        if mgr.cfg.fix_loop.enabled {
            "enabled"
        } else {
            "disabled"
        },
        triage::pending_count(mgr)
    );
    cmd_daily_status(mgr);
    let history = mgr.collector.history(10);
    if !history.is_empty() {
        println!("recent runs:");
        for r in history {
            println!(
                "    {} {} {} on {}: {} ({} levels){}{}",
                r.run_id,
                r.bot,
                r.version,
                r.device,
                r.outcome,
                r.levels_done,
                if r.needs_triage { " needs triage" } else { "" },
                if r.auto_rolled_back {
                    " [auto-rolled back]"
                } else {
                    ""
                }
            );
        }
    }
}

fn cmd_daily_status(mgr: &Manager) {
    print!("{}", daily_report(mgr, daily::now(), &daily::LocalZone));
}

/// Today's daily plan for each phone, read-only: the running daemon owns `daily_plan.json`.
/// A phone without a saved plan for today gets an in-memory preview (never saved, so the
/// daemon's real plan may differ).
fn daily_report(mgr: &Manager, now: i64, zone: &dyn daily::Zone) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if !mgr.cfg.bots.iter().any(|b| b.schedule.daily.is_some()) {
        return out;
    }
    let _ = writeln!(out, "daily plans:");
    let path = daily::plan_path(&mgr.data_dir);
    let plans = match daily::load(&path) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(out, "    cannot read the plan: {e}");
            return out;
        }
    };
    // Phones listed in the config plus phones the daemon planned today.
    let mut devices: Vec<String> = mgr
        .cfg
        .devices
        .iter()
        .filter(|d| d.enabled)
        .map(|d| d.serial.clone())
        .collect();
    let today = zone
        .local(now)
        .map(|t| t.date().format("%Y-%m-%d").to_string());
    for d in &plans.days {
        if Some(&d.date) == today.as_ref() && !devices.contains(&d.device) {
            devices.push(d.device.clone());
        }
    }
    if devices.is_empty() {
        let _ = writeln!(
            out,
            "    no plan yet: the daemon plans each phone it finds (or list phones under devices)"
        );
        return out;
    }
    let records = mgr.collector.all_records();
    for serial in &devices {
        let mut preview = None;
        let day = match plans.today(serial, now, zone) {
            Some(day) => day.clone(),
            None => {
                let bots: Vec<daily::DailyBot> = mgr
                    .cfg
                    .bots_for(serial, None)
                    .into_iter()
                    .filter_map(daily::DailyBot::from_config)
                    .collect();
                if bots.is_empty() {
                    continue;
                }
                let mut scratch = plans.clone();
                let mut rng = daily::Rng::from_clock();
                if let Err(e) =
                    daily::refresh(&mut scratch, serial, &bots, &records, now, zone, &mut rng)
                {
                    let _ = writeln!(out, "    {serial}: cannot plan: {e}");
                    continue;
                }
                let Some(day) = scratch.today(serial, now, zone) else {
                    continue;
                };
                preview = Some(" (preview, not saved: the daemon makes the real plan)");
                day.clone()
            }
        };
        let date = chrono::NaiveDate::parse_from_str(&day.date, "%Y-%m-%d").ok();
        let progress = date
            .map(|d| daily::progress_on(&records, serial, d, zone))
            .unwrap_or_default();
        let _ = writeln!(out, "    {serial} {}{}:", day.date, preview.unwrap_or(""));
        for b in &day.bots {
            let done = progress.get(&b.bot).copied().unwrap_or(0);
            let target = b
                .target
                .map(|t| t.to_string())
                .unwrap_or_else(|| "-".into());
            let skip = b
                .skip
                .map(|r| format!(" ({})", r.as_str()))
                .unwrap_or_default();
            let _ = writeln!(out, "        {}: {done}/{target} levels{skip}", b.bot);
        }
        for s in &day.sessions {
            let state = match (s.dropped, s.started_ms) {
                (Some(r), _) => format!("dropped: {}", r.as_str()),
                (None, Some(_)) => "started".into(),
                (None, None) => format!(
                    "up to {} levels",
                    daily::session_levels(&day, s, progress.get(&s.bot).copied().unwrap_or(0))
                ),
            };
            // Pre-check skips and deferrals of a session still pending (Phase 7c).
            let state = match (&s.note, s.dropped) {
                (Some(n), None) => format!("{state}; last {}: {}", n.reason.as_str(), n.detail),
                _ => state,
            };
            let _ = writeln!(
                out,
                "        {} {} (share {}): {state}",
                s.start_local, s.bot, s.share
            );
        }
        if let Some(d) = daily::due(&day, &progress, now) {
            let _ = writeln!(
                out,
                "        due now: {} up to {} levels",
                d.bot, d.max_levels
            );
        }
    }
    out
}

/// `schedule list|on|off <bot>`.
fn cmd_schedule(mgr: &Manager, cli: &Cli) -> Result<bool, String> {
    let sub = cli
        .positional
        .first()
        .map(String::as_str)
        .ok_or("schedule needs a subcommand (expected list, on or off)")?;
    match sub {
        "list" => {
            print!("{}", schedule_list(mgr, daily::now(), &daily::LocalZone));
            Ok(true)
        }
        "on" | "off" => {
            let bot = cli
                .positional
                .get(1)
                .ok_or_else(|| format!("schedule {sub} needs a bot name"))?;
            let enabled = sub == "on";
            let changed = config::set_daily_enabled(&cli.config, bot, enabled)?;
            println!(
                "{bot}: schedule.daily {} in {}{}",
                if enabled { "on" } else { "off" },
                cli.config.display(),
                if changed {
                    "; a running daemon applies it within a minute"
                } else {
                    " (no change)"
                }
            );
            Ok(true)
        }
        other => Err(format!(
            "unknown schedule subcommand {other} (expected list, on or off)"
        )),
    }
}

fn schedule_list(mgr: &Manager, now: i64, zone: &dyn daily::Zone) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for bot in &mgr.cfg.bots {
        let Some(d) = &bot.schedule.daily else {
            let _ = writeln!(
                out,
                "{}: no daily schedule{}",
                bot.name,
                if bot.enabled { "" } else { " [bot disabled]" }
            );
            continue;
        };
        let range = |r: config::RangeSpec| {
            if r.min == r.max {
                r.min.to_string()
            } else {
                format!("{}-{}", r.min, r.max)
            }
        };
        let days: Vec<String> = d
            .days
            .iter()
            .map(|w| format!("{w:?}").to_lowercase())
            .collect();
        let _ = writeln!(
            out,
            "{}: daily {}{}",
            bot.name,
            if d.enabled { "on" } else { "off" },
            if bot.enabled { "" } else { " [bot disabled]" }
        );
        let _ = writeln!(
            out,
            "    days {}; windows {}; levels {}; sessions {}; rest days/week {}",
            days.join(","),
            bot.schedule.windows.join(", "),
            range(d.levels),
            range(d.sessions),
            range(d.rest_days_per_week)
        );
        let _ = writeln!(
            out,
            "    min gap {} min; min battery {}%; defer if in use {}; skip dates {}",
            d.min_gap_minutes,
            d.min_battery,
            if d.defer_if_in_use { "yes" } else { "no" },
            if d.skip_dates.is_empty() {
                "-".to_string()
            } else {
                d.skip_dates.join(", ")
            }
        );
    }
    out.push_str(&daily_report(mgr, now, zone));
    out
}

fn summarize(results: &[PassResult]) -> bool {
    let mut ok = true;
    for r in results {
        match r {
            PassResult::Ran(rec) => {
                println!(
                    "{} on {}: {} ({} levels){}",
                    rec.bot,
                    rec.device,
                    rec.outcome,
                    rec.levels_done,
                    if rec.needs_triage {
                        " needs triage"
                    } else {
                        ""
                    }
                );
                ok &= rec.outcome == "ok";
            }
            PassResult::Skipped {
                device,
                bot,
                reason,
            } => println!("{bot} on {device}: skipped ({reason})"),
            PassResult::Failed { device, bot, error } => {
                ok = false;
                println!("{bot} on {device}: failed ({error})");
            }
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Option<Cli>, String> {
        parse_cli(args.iter().map(|s| s.to_string()).collect())
    }

    #[test]
    fn cli_parsing() {
        let c = parse(&[
            "--config",
            "x.json",
            "run-once",
            "--bot=fillwords",
            "--device",
            "127.0.0.1:16480",
        ])
        .expect("ok")
        .expect("cli");
        assert_eq!(c.config, PathBuf::from("x.json"));
        assert_eq!(c.command, "run-once");
        assert_eq!(c.bot.as_deref(), Some("fillwords"));
        assert_eq!(c.device.as_deref(), Some("127.0.0.1:16480"));
        let c = parse(&["rollback", "fillwords", "--channel", "beta"])
            .expect("ok")
            .expect("cli");
        assert_eq!(c.positional, vec!["fillwords"]);
        assert_eq!(c.channel.as_deref(), Some("beta"));
        assert!(parse(&[]).expect("ok").is_none());
        assert!(parse(&["--help"]).expect("ok").is_none());
        let c = parse(&["report-triage", "--dry-run"])
            .expect("ok")
            .expect("cli");
        assert!(c.dry_run);
        let c = parse(&["unquarantine", "fillwords", "1.1.0", "--channel=beta"])
            .expect("ok")
            .expect("cli");
        assert_eq!(c.positional, vec!["fillwords", "1.1.0"]);
        assert_eq!(c.channel.as_deref(), Some("beta"));
        assert!(!c.dry_run);
        assert!(parse(&["report-triage", "--dry-run=yes"]).is_err());
        assert!(parse(&["sync", "--bogus"]).is_err());
        assert!(parse(&["sync", "--bot"]).is_err());
    }

    #[test]
    fn report_triage_command_dry_run_and_gate() {
        let t = util::testutil::TempDir::new("cli-triage");
        let cfg_path = t.path().join("manager.json");
        // No token variable is set: the dry run needs none and must not touch the network.
        std::fs::write(
            &cfg_path,
            r#"{"github_token_env":"BOT_MANAGER_TEST_UNSET_TOKEN","api_base":"http://127.0.0.1:9",
                "bots":[{"name":"fillwords","repo":"o/fillwords"}]}"#,
        )
        .expect("write");
        let collected = t.path().join("data").join("collected");
        std::fs::create_dir_all(&collected).expect("mkdir");
        let mut rec = store::tests::run_record("1.0.0", "error");
        rec.needs_triage = true;
        rec.triage_reasons = vec!["outcome error".into()];
        std::fs::write(
            collected.join("history.jsonl"),
            format!("{}\n", serde_json::to_string(&rec).expect("json")),
        )
        .expect("write");
        let cli = |args: &[&str]| {
            let mut a = vec!["--config", cfg_path.to_str().expect("utf8")];
            a.extend_from_slice(args);
            parse(&a).expect("ok").expect("cli")
        };
        assert_eq!(run(cli(&["report-triage", "--dry-run"])), Ok(true));
        assert!(!collected.join(triage::REPORTED_FILE).exists());
        let err = run(cli(&["report-triage"])).expect_err("disabled");
        assert!(err.contains("fix_loop.enabled is false"), "{err}");
        assert_eq!(run(cli(&["status"])), Ok(true));
        assert_eq!(run(cli(&["unquarantine", "fillwords"])), Ok(true));
        assert!(run(cli(&["unquarantine"])).is_err());
    }

    const SCHEDULE_CFG: &str = r#"{"github_token_env":"BOT_MANAGER_TEST_UNSET_TOKEN",
        "api_base":"http://127.0.0.1:9",
        "bots":[{"name":"alpha","repo":"o/alpha","schedule":{"windows":["16:00-21:00"],
                  "daily":{"levels":[25,35],"sessions":[3,5],"days":["mon","sat"],
                           "min_gap_minutes":25,"skip_dates":["2026-12-25"]}}},
                {"name":"beta","repo":"o/beta"}],
        "devices":[{"serial":"R58M"}]}"#;

    #[test]
    fn schedule_command_lists_and_switches_daily() {
        let t = util::testutil::TempDir::new("cli-schedule");
        let cfg_path = t.path().join("manager.json");
        std::fs::write(&cfg_path, SCHEDULE_CFG).expect("write");
        let cli = |args: &[&str]| {
            let mut a = vec!["--config", cfg_path.to_str().expect("utf8")];
            a.extend_from_slice(args);
            parse(&a).expect("ok").expect("cli")
        };
        let daily_on = || {
            Config::load(&cfg_path).expect("valid").bots[0]
                .schedule
                .daily
                .as_ref()
                .expect("daily")
                .enabled
        };

        assert_eq!(run(cli(&["schedule", "list"])), Ok(true));
        assert_eq!(run(cli(&["schedule", "off", "alpha"])), Ok(true));
        assert!(!daily_on());
        assert_eq!(
            run(cli(&["schedule", "off", "alpha"])),
            Ok(true),
            "idempotent"
        );
        assert_eq!(run(cli(&["schedule", "on", "alpha"])), Ok(true));
        assert!(daily_on());
        let before = std::fs::read_to_string(&cfg_path).expect("read");
        let err = run(cli(&["schedule", "on", "beta"])).expect_err("no daily");
        assert!(err.contains("beta has no schedule.daily"), "{err}");
        let err = run(cli(&["schedule", "off", "nobody"])).expect_err("no bot");
        assert!(err.contains("no bot named nobody"), "{err}");
        assert!(run(cli(&["schedule", "on"]))
            .expect_err("no name")
            .contains("needs a bot name"));
        assert!(run(cli(&["schedule"])).is_err());
        assert!(run(cli(&["schedule", "toggle", "alpha"]))
            .expect_err("bad sub")
            .contains("unknown schedule subcommand"));
        assert_eq!(std::fs::read_to_string(&cfg_path).expect("read"), before);
        // Neither status nor schedule list writes the daily plan (the daemon owns it).
        assert_eq!(run(cli(&["status"])), Ok(true));
        assert!(!t.path().join("data").join(daily::PLAN_FILE).exists());
    }

    #[test]
    fn schedule_list_shows_settings_and_the_saved_plan() {
        let t = util::testutil::TempDir::new("cli-schedule-list");
        let cfg_path = t.path().join("manager.json");
        std::fs::write(&cfg_path, SCHEDULE_CFG).expect("write");
        let mgr = build_manager(Config::load(&cfg_path).expect("cfg")).expect("manager");
        let zone = daily::LocalZone;
        let now = daily::now();

        // No plan saved yet: a preview, and nothing is written.
        let text = schedule_list(&mgr, now, &zone);
        assert!(text.contains("alpha: daily on"), "{text}");
        assert!(
            text.contains("days mon,sat; windows 16:00-21:00; levels 25-35; sessions 3-5"),
            "{text}"
        );
        assert!(text.contains("min gap 25 min; min battery 30%"), "{text}");
        assert!(text.contains("skip dates 2026-12-25"), "{text}");
        assert!(text.contains("beta: no daily schedule"), "{text}");
        assert!(text.contains("R58M"), "{text}");
        assert!(text.contains("preview, not saved"), "{text}");
        let plan_path = daily::plan_path(&mgr.data_dir);
        assert!(!plan_path.exists());

        // A saved plan is shown as saved, unchanged, with progress from history.
        let mut file = daily::PlanFile::default();
        let bots: Vec<daily::DailyBot> = mgr
            .cfg
            .bots
            .iter()
            .filter_map(daily::DailyBot::from_config)
            .collect();
        let mut rng = daily::Rng::new(3);
        daily::refresh(&mut file, "R58M", &bots, &[], now, &zone, &mut rng).expect("plan");
        daily::save(&plan_path, &file).expect("save");
        let saved = std::fs::read(&plan_path).expect("read");
        let text = schedule_list(&mgr, now, &zone);
        assert!(!text.contains("preview"), "{text}");
        assert!(text.contains("R58M"), "{text}");
        assert!(text.contains("alpha: 0/"), "{text}");
        assert_eq!(std::fs::read(&plan_path).expect("read"), saved, "read-only");
    }
}
