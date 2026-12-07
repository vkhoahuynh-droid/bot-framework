//! Windows bot manager (Bot Manager plan, Phase 2).
//!
//! Installs bots from GitHub Releases (verified, atomic, with rollback), discovers adb devices,
//! runs bots under a watchdog on several devices in parallel, and collects reports and unknowns.

mod collect;
mod config;
mod devices;
mod manager;
mod manifest;
mod release;
mod runner;
mod scheduler;
mod store;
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
  devices                                  list adb devices, root and per-bot gates
  sync [--bot <name>]                      install the newest release of each bot channel
  rollback <bot> [--channel stable|beta]   switch a channel back to its previous version
  run-once [--bot <name>] [--device <serial>]
                                           run eligible bots now (devices in parallel)
  daemon                                   poll releases and run on schedule until Ctrl-C
  status                                   installed versions and recent runs

options:
  --config <path>   config file (default: $BOT_MANAGER_CONFIG or .\\manager.json)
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
    let source = GitHubClient::new(&cfg.api_base, token)?;
    let adb = AdbExe::new(util::resolve_program(&cfg.adb_path));
    Ok(Manager::new(cfg, Box::new(adb), Box::new(source)))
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
            let bot_cfg = mgr
                .cfg
                .bot(bot)
                .ok_or_else(|| format!("no bot named {bot}"))?;
            let channel = match &cli.channel {
                Some(c) => Channel::parse(c).ok_or("--channel must be stable or beta")?,
                None => bot_cfg.channel,
            };
            let (from, to) = mgr.store.rollback(bot, channel)?;
            log!("rollback", "{bot} {}: {from} -> {to}", channel.as_str());
            Ok(true)
        }
        "devices" => cmd_devices(&mgr),
        "run-once" => {
            let cancel = Arc::new(AtomicBool::new(false));
            let c = cancel.clone();
            let _ = ctrlc::set_handler(move || c.store(true, Ordering::SeqCst));
            let results =
                scheduler::run_once(&mgr, cli.bot.as_deref(), cli.device.as_deref(), &cancel)?;
            Ok(summarize(&results))
        }
        "daemon" => {
            let stop = Arc::new(AtomicBool::new(false));
            let s = stop.clone();
            ctrlc::set_handler(move || {
                s.store(true, Ordering::SeqCst);
            })
            .map_err(|e| format!("cannot install the Ctrl-C handler: {e}"))?;
            scheduler::daemon(&mgr, &stop, Duration::from_secs(1));
            Ok(true)
        }
        "status" => {
            cmd_status(&mgr);
            Ok(true)
        }
        other => Err(format!("unknown command {other}")),
    }
}

fn cmd_devices(mgr: &Manager) -> Result<bool, String> {
    let found = mgr.discover()?;
    if found.is_empty() {
        println!("no adb devices");
        return Ok(true);
    }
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
                Ok(inst) => {
                    let code =
                        devices::version_code(mgr.adb.as_ref(), &d.serial, &inst.manifest.package);
                    let allow = mgr
                        .cfg
                        .device(&d.serial)
                        .is_some_and(|c| c.allow_untested_version);
                    let gate = match devices::check_gates(&inst.manifest, &root, code, allow) {
                        Gate::Run {
                            allow_untested: false,
                        } => "ready".to_string(),
                        Gate::Run {
                            allow_untested: true,
                        } => "ready (untested game version)".to_string(),
                        Gate::Skip(r) => format!("skip: {r}"),
                    };
                    format!(
                        "{} {} [{}], game versionCode {}: {gate}",
                        inst.version,
                        channel.as_str(),
                        inst.manifest.package,
                        code.map(|c| c.to_string()).unwrap_or_else(|| "-".into())
                    )
                }
            };
            println!("    {}: {line}", bot.name);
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
        }
    }
    let history = mgr.collector.history(10);
    if !history.is_empty() {
        println!("recent runs:");
        for r in history {
            println!(
                "    {} {} {} on {}: {} ({} levels){}",
                r.run_id,
                r.bot,
                r.version,
                r.device,
                r.outcome,
                r.levels_done,
                if r.needs_triage { " needs triage" } else { "" }
            );
        }
    }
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
        assert!(parse(&["sync", "--bogus"]).is_err());
        assert!(parse(&["sync", "--bot"]).is_err());
    }
}
