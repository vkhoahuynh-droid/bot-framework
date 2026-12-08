//! When runs start: `run-once` (one pass now) and `daemon` (release polling plus schedules).
//! At most one bot runs per device, and at most `max_parallel_devices` devices at a time.
//!
//! Phase 7b: on Android phones, bots with `schedule.daily` run the sessions of the daily plan
//! (`daily.rs`, `<data_dir>/daily_plan.json`) with each session's `--max-levels`; other bots
//! (and every bot on iPhones) keep `is_due`. The daemon re-reads `config.json` while it runs.
//!
//! Phase 7c: before a daily session starts, the phone's battery and use are checked
//! (`low_battery` retries after `SKIP_RETRY`, `in_use` defers 10–15 minutes); the session then
//! wakes the phone, checks its lock screen (`device_locked`) and restores it afterwards
//! (`Manager::execute_daily`). While a daily window is open the PC is kept from idle sleep.
//!
//! Phase 7d: with `DaemonOptions::dashboard` the daemon serves the local web dashboard
//! (`dashboard.rs`): it publishes a state snapshot every pass, honours **Pause all** (no
//! scheduled run starts; running ones finish; plans are kept), starts **Run now** requests
//! through `execute()` (recorded in `history.jsonl`, so they count toward today's quota) and
//! re-reads `config.json` at once after a dashboard edit.

use crate::collect::RunRecord;
use crate::config::{restart_only_changes, Config, Schedule, Weekday, Window};
use crate::daily::{self, Deferral, PlanFile, Reason, Rng, Zone};
use crate::dashboard::{self, Bound, Cmd, DaemonView, DashboardLaunch, DeviceView, Server, Shared};
use crate::log;
use crate::manager::{
    ios_targets_in, targets_in, DailyEnd, DeviceKind, Manager, Prepared, PreparedRun, RunOptions,
    Target,
};
use crate::power::{self, ExecutionState, KeepAwake, OsExecutionState, Phone, PreCheck};
use chrono::{Datelike, Duration as ChronoDuration, NaiveDateTime};
use serde_json::json;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Without `every_minutes` or windows, a bot restarts this long after its last run ended.
pub const CONTINUOUS_COOLDOWN_SECS: i64 = 60;
/// After a skipped (gated) start, wait this long before checking that device and bot again.
pub const SKIP_RETRY: Duration = Duration::from_secs(300);
const DISCOVER_EVERY: Duration = Duration::from_secs(30);
/// How often the daemon checks its config file for edits.
pub const RELOAD_EVERY: Duration = Duration::from_secs(30);
/// Re-read `history.jsonl` at least this often (manual `run-once` runs count toward quotas).
const HISTORY_EVERY: Duration = Duration::from_secs(60);

/// Start of the window containing `now`, if any (windows may cross midnight).
pub fn window_start(windows: &[Window], now: NaiveDateTime) -> Option<NaiveDateTime> {
    let t = now.time();
    let today = now.date();
    windows.iter().find_map(|w| {
        if w.start < w.end {
            (t >= w.start && t < w.end).then(|| today.and_time(w.start))
        } else if t >= w.start {
            Some(today.and_time(w.start))
        } else if t < w.end {
            today.pred_opt().map(|d| d.and_time(w.start))
        } else {
            None
        }
    })
}

/// Whether a (device, bot) pair should start now. The caller guarantees it is not running.
///
/// - Windows: only inside one. With `every_minutes`, at most once per interval from the last
///   start. Windows without an interval: once per window.
/// - Neither: continuous, restarting `CONTINUOUS_COOLDOWN_SECS` after the last run ended.
pub fn is_due(
    schedule: &Schedule,
    windows: &[Window],
    now: NaiveDateTime,
    last_start: Option<NaiveDateTime>,
    last_end: Option<NaiveDateTime>,
) -> bool {
    let in_window = if windows.is_empty() {
        None
    } else {
        match window_start(windows, now) {
            Some(start) => Some(start),
            None => return false,
        }
    };
    if let Some(minutes) = schedule.every_minutes {
        let gap = ChronoDuration::minutes(minutes as i64);
        return last_start.is_none_or(|s| now - s >= gap);
    }
    if let Some(start) = in_window {
        return last_start.is_none_or(|s| s < start);
    }
    match (last_start, last_end) {
        (None, _) => true,
        (Some(_), None) => false,
        (Some(_), Some(end)) => now - end >= ChronoDuration::seconds(CONTINUOUS_COOLDOWN_SECS),
    }
}

/// Runs groups of work in parallel, one worker per group at a time, at most `max_parallel`
/// groups at once. Items inside a group run in order (a group is one device).
pub fn run_parallel<T, R, F>(groups: Vec<(String, Vec<T>)>, max_parallel: usize, f: F) -> Vec<R>
where
    T: Send,
    R: Send,
    F: Fn(&str, T) -> R + Sync,
{
    let workers = max_parallel.max(1).min(groups.len());
    let queue = Mutex::new(groups.into_iter().collect::<VecDeque<_>>());
    let results = Mutex::new(Vec::new());
    thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                let Some((key, items)) = next else { break };
                for item in items {
                    let r = f(&key, item);
                    if let Ok(mut res) = results.lock() {
                        res.push(r);
                    }
                }
            });
        }
    });
    results.into_inner().unwrap_or_default()
}

#[derive(Debug)]
pub enum PassResult {
    Ran(Box<RunRecord>),
    Skipped {
        device: String,
        bot: String,
        reason: String,
    },
    Failed {
        device: String,
        bot: String,
        error: String,
    },
}

/// Discovers Android (`adb`) and iOS (`go-ios`) targets together. When iOS is enabled and
/// `adb` is missing or fails, iOS devices are still returned (and vice versa).
fn discover_targets(
    mgr: &Manager,
    cfg: &Config,
) -> Result<(Vec<Target>, HashMap<String, String>), String> {
    let mut targets = Vec::new();
    let mut states = HashMap::new();
    let mut adb_err = None;
    match mgr.discover_with(cfg) {
        Ok(found) => {
            for d in &found {
                states.insert(d.serial.clone(), d.state.clone());
            }
            for s in targets_in(cfg, &found) {
                targets.push(Target {
                    serial: s,
                    kind: DeviceKind::Android,
                });
            }
        }
        Err(e) => {
            if mgr.ios.is_some() {
                log!("devices", "adb discovery failed (continuing with iOS): {e}");
                adb_err = Some(e);
            } else {
                return Err(e);
            }
        }
    }
    if mgr.ios.is_some() {
        match mgr.discover_ios() {
            Ok(found) => {
                for d in &found {
                    let st = if d.paired {
                        "paired".to_string()
                    } else {
                        d.error.clone().unwrap_or_else(|| "unpaired".into())
                    };
                    states.insert(d.udid.clone(), st);
                }
                for u in ios_targets_in(cfg, &found) {
                    targets.push(Target {
                        serial: u,
                        kind: DeviceKind::Ios,
                    });
                }
            }
            Err(e) => {
                if let Some(ae) = adb_err {
                    return Err(format!("adb: {ae}; ios: {e}"));
                }
                log!("devices", "iOS discovery failed: {e}");
            }
        }
    }
    Ok((targets, states))
}

/// One pass now: every eligible device runs its eligible bots in turn, devices in parallel.
pub fn run_once(
    mgr: &Manager,
    bot: Option<&str>,
    device: Option<&str>,
    cancel: &Arc<AtomicBool>,
) -> Result<Vec<PassResult>, String> {
    let (mut targets, states) = discover_targets(mgr, &mgr.cfg)?;
    if let Some(d) = device {
        if !targets.iter().any(|t| t.serial == d) {
            let state = states
                .get(d)
                .cloned()
                .unwrap_or_else(|| "not connected".into());
            return Err(format!("device {d} is not available ({state})"));
        }
        targets.retain(|t| t.serial == d);
    }
    if targets.is_empty() {
        return Err("no online devices to run on".into());
    }
    let groups = targets
        .into_iter()
        .map(|t| (t.serial.clone(), vec![t]))
        .collect();
    let nested = run_parallel(groups, mgr.cfg.max_parallel_devices, |serial, target| {
        let bots = mgr.bots_for(serial, bot);
        let mut out = Vec::new();
        for p in mgr.prepare_target(&target, &bots) {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            out.push(match p {
                Prepared::Skip { bot, reason } => {
                    log!("run", "skip {bot} on {serial}: {reason}");
                    PassResult::Skipped {
                        device: serial.into(),
                        bot,
                        reason,
                    }
                }
                Prepared::Run(run) => match mgr.execute(&run, cancel) {
                    Ok(rec) => PassResult::Ran(Box::new(rec)),
                    Err(error) => PassResult::Failed {
                        device: serial.into(),
                        bot: run.bot.clone(),
                        error,
                    },
                },
            });
        }
        out
    });
    Ok(nested.into_iter().flatten().collect())
}

#[derive(Default)]
struct PairState {
    last_start: Option<NaiveDateTime>,
    last_end: Option<NaiveDateTime>,
    retry_after: Option<Instant>,
}

/// Milliseconds since the Unix epoch (injected so tests control the daily plan's clock).
pub type Clock = Box<dyn Fn() -> i64 + Send + Sync>;

/// What the daemon has done with config edits (for tests and the Phase 7d dashboard).
#[derive(Debug, Default)]
pub struct DaemonStatus {
    /// Valid edits applied without a restart.
    pub reloads: AtomicU64,
    /// Invalid edits rejected (the previous config kept running).
    pub rejected: AtomicU64,
    /// Why the newest rejected edit was rejected; cleared by the next applied one.
    pub last_error: Mutex<Option<String>>,
}

pub struct DaemonOptions {
    /// Pause between scheduling passes.
    pub tick: Duration,
    /// The config file to watch for edits (`None`: no live reload).
    pub config_path: Option<PathBuf>,
    pub reload_every: Duration,
    /// Clock and time zone of the daily planner.
    pub clock: Clock,
    pub zone: Box<dyn Zone + Send + Sync>,
    /// Daily plan random seed (`None`: seeded from the clock).
    pub seed: Option<u64>,
    pub status: Arc<DaemonStatus>,
    /// Pause between waking a phone and checking its lock screen.
    pub wake_settle: Duration,
    /// The PC's idle-sleep block (`SetThreadExecutionState`).
    pub exec_state: Box<dyn ExecutionState>,
    /// Serve the local web dashboard (`None`: off; `daemon` turns it on from `dashboard` in
    /// the config).
    pub dashboard: Option<DashboardLaunch>,
}

impl DaemonOptions {
    pub fn new(tick: Duration) -> Self {
        DaemonOptions {
            tick,
            config_path: None,
            reload_every: RELOAD_EVERY,
            clock: Box::new(daily::now),
            zone: Box::new(daily::LocalZone),
            seed: None,
            status: Arc::new(DaemonStatus::default()),
            wake_settle: power::WAKE_SETTLE,
            exec_state: Box::new(OsExecutionState),
            dashboard: None,
        }
    }
}

/// Starts runs on scoped worker threads; each reports `Done` when it ends.
struct Runner<'a> {
    mgr: &'a Manager,
    cancel: &'a Arc<AtomicBool>,
    wake_settle: Duration,
    tx: mpsc::Sender<Done>,
}

impl<'a> Runner<'a> {
    fn spawn<'scope, 'env>(
        &self,
        s: &'scope thread::Scope<'scope, 'env>,
        run: Box<PreparedRun>,
        session: Option<DailyStart>,
        now_ms: i64,
    ) where
        'a: 'scope,
    {
        let (mgr, cancel, wake_settle, tx) =
            (self.mgr, self.cancel, self.wake_settle, self.tx.clone());
        s.spawn(move || {
            let mut locked = false;
            let result = match session {
                // Daily sessions wake the phone and put it back (Android only here).
                Some(DailyStart { was_screen_off, .. }) => {
                    match mgr.execute_daily(&run, cancel, was_screen_off, wake_settle) {
                        DailyEnd::Ran(r) => r.map(|_| ()),
                        DailyEnd::DeviceLocked(r) => {
                            locked = true;
                            r.map(|_| ())
                        }
                    }
                }
                None => mgr.execute(&run, cancel).map(|_| ()),
            };
            if let Err(e) = result {
                log!("daemon", "{} on {}: {e}", run.bot, run.serial);
            }
            let _ = tx.send(Done {
                serial: run.serial.clone(),
                bot: run.bot.clone(),
                session: session.map(|d| (d.id, now_ms)),
                locked,
            });
        });
    }
}

/// Picks the phone and prepares the run for a dashboard **Run now**: the named Android phone,
/// or the first free online Android phone that runs the bot. Errors carry an HTTP status:
/// 404 unknown bot or offline phone, 400 not runnable there, 409 busy or gated.
fn pick_run_now(
    mgr: &Manager,
    live: &Config,
    targets: &[Target],
    busy: &HashSet<String>,
    bot: &str,
    device: Option<&str>,
) -> Result<Box<PreparedRun>, (u16, String)> {
    let Some(b) = live.bot(bot) else {
        return Err((404, format!("no bot named {bot}")));
    };
    if !b.enabled {
        return Err((400, format!("bot {bot} is disabled in the config")));
    }
    let runs_bot = |t: &Target| !live.bots_for(&t.serial, Some(bot)).is_empty();
    let target = match device {
        Some(d) => {
            let t = targets
                .iter()
                .find(|t| t.serial == d)
                .ok_or_else(|| (404, format!("device {d} is not online")))?;
            if t.kind != DeviceKind::Android {
                return Err((400, format!("Run now supports Android phones only ({d})")));
            }
            if !runs_bot(t) {
                return Err((400, format!("{bot} does not run on {d}")));
            }
            if busy.contains(d) {
                return Err((409, format!("{d} is busy; try again when its run ends")));
            }
            t
        }
        None => {
            let eligible: Vec<&Target> = targets
                .iter()
                .filter(|t| t.kind == DeviceKind::Android && runs_bot(t))
                .collect();
            if eligible.is_empty() {
                return Err((400, format!("no online Android phone runs {bot}")));
            }
            eligible
                .into_iter()
                .find(|t| !busy.contains(&t.serial))
                .ok_or_else(|| (409, format!("every phone that runs {bot} is busy")))?
        }
    };
    if busy.len() >= live.max_parallel_devices {
        return Err((
            409,
            format!(
                "{} device(s) already running (max_parallel_devices)",
                busy.len()
            ),
        ));
    }
    match mgr
        .prepare_target_with(live, target, &[b], RunOptions::default())
        .pop()
    {
        Some(Prepared::Run(run)) => Ok(run),
        Some(Prepared::Skip { reason, .. }) => Err((
            409,
            format!("cannot start {bot} on {}: {reason}", target.serial),
        )),
        None => Err((409, format!("cannot start {bot} on {}", target.serial))),
    }
}

/// Phones for the dashboard: online targets, then configured phones that are offline.
fn device_views(
    cfg: &Config,
    targets: &[Target],
    kinds: &HashMap<String, DeviceKind>,
    busy: &HashSet<String>,
    running: &HashMap<String, String>,
) -> Vec<DeviceView> {
    let view = |serial: &str, kind: DeviceKind, online: bool| DeviceView {
        serial: serial.to_string(),
        kind,
        online,
        busy: busy.contains(serial),
        running_bot: running.get(serial).cloned(),
    };
    let mut out: Vec<DeviceView> = targets
        .iter()
        .map(|t| view(&t.serial, t.kind, true))
        .collect();
    for d in cfg.devices.iter().filter(|d| d.enabled) {
        if !out.iter().any(|v| v.serial == d.serial) {
            let kind = kinds.get(&d.serial).copied().unwrap_or(DeviceKind::Android);
            out.push(view(&d.serial, kind, false));
        }
    }
    out
}

/// Whether any enabled bot with `daily` switched on is inside one of its windows on a run day
/// at local time `now` (the PC must stay awake then). A window past midnight counts for the
/// date it is in, as the planner cuts it.
pub fn daily_window_open(cfg: &Config, now: NaiveDateTime) -> bool {
    let today = now.date();
    cfg.bots.iter().filter(|b| b.enabled).any(|b| {
        let Some(d) = b.schedule.daily.as_ref().filter(|d| d.enabled) else {
            return false;
        };
        let windows = b.schedule.parsed().unwrap_or_default();
        window_start(&windows, now).is_some()
            && d.days.contains(&Weekday::from_chrono(today.weekday()))
            && !d.skips(today)
    })
}

/// A daily session picked to start on a phone.
#[derive(Debug, Clone, Copy)]
struct DailyStart {
    id: u32,
    /// The screen was off before the session (put it back to sleep afterwards).
    was_screen_off: bool,
}

/// A finished run, sent from its worker thread to the scheduling loop.
struct Done {
    serial: String,
    bot: String,
    /// The daily session id and when it started.
    session: Option<(u32, i64)>,
    /// A secure lock screen stopped the session (`device_locked`).
    locked: bool,
}

/// Watches the config file: a valid edit replaces the live config, an invalid one is logged
/// and ignored (the last valid config keeps running).
struct ConfigWatch {
    path: PathBuf,
    /// Bytes last seen (applied or rejected), so one edit is handled once.
    seen: Vec<u8>,
    /// Text of the config now in use.
    applied: String,
    next: Instant,
}

impl ConfigWatch {
    fn new(path: PathBuf, every: Duration) -> Self {
        let seen = std::fs::read(&path).unwrap_or_default();
        ConfigWatch {
            applied: String::from_utf8_lossy(&seen).into_owned(),
            seen,
            path,
            next: Instant::now() + every,
        }
    }

    /// Returns true when `live` was replaced.
    fn check(&mut self, live: &mut Config, status: &DaemonStatus) -> bool {
        let bytes = match std::fs::read(&self.path) {
            Ok(b) => b,
            Err(e) => {
                let msg = format!("cannot read {}: {e}", self.path.display());
                if self.seen != msg.as_bytes() {
                    log!("config", "{msg}; keeping the current config");
                    self.seen = msg.into_bytes();
                }
                return false;
            }
        };
        if bytes == self.seen {
            return false;
        }
        self.seen = bytes.clone();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        match Config::load_text(&self.path, &text) {
            Ok(cfg) => {
                let restart = restart_only_changes(&self.applied, &text);
                if !restart.is_empty() {
                    log!(
                        "config",
                        "{} changed; restart the daemon to apply {}",
                        restart.join(", "),
                        if restart.len() == 1 { "it" } else { "them" }
                    );
                }
                *live = cfg;
                self.applied = text;
                status.reloads.fetch_add(1, Ordering::SeqCst);
                if let Ok(mut e) = status.last_error.lock() {
                    *e = None;
                }
                log!(
                    "config",
                    "reloaded {} ({} bot(s), {} device(s))",
                    self.path.display(),
                    live.bots.len(),
                    live.devices.len()
                );
                true
            }
            Err(e) => {
                log!(
                    "config",
                    "WARN rejected the edit of {}; keeping the last valid config: {e}",
                    self.path.display()
                );
                status.rejected.fetch_add(1, Ordering::SeqCst);
                if let Ok(mut last) = status.last_error.lock() {
                    *last = Some(e);
                }
                false
            }
        }
    }
}

/// The daemon's daily plans: refreshed every pass, saved atomically when they change.
struct DailyState {
    path: PathBuf,
    plans: PlanFile,
    saved: PlanFile,
    rng: Rng,
    records: Vec<RunRecord>,
    next_history: Instant,
    last_error: Option<String>,
}

impl DailyState {
    fn load(mgr: &Manager, seed: Option<u64>) -> Self {
        let path = daily::plan_path(&mgr.data_dir);
        let plans = daily::load(&path).unwrap_or_else(|e| {
            log!(
                "daily",
                "WARN cannot use the saved plan ({e}); planning today again"
            );
            PlanFile::default()
        });
        DailyState {
            path,
            saved: plans.clone(),
            plans,
            rng: seed.map_or_else(Rng::from_clock, Rng::new),
            records: mgr.collector.all_records(),
            next_history: Instant::now() + HISTORY_EVERY,
            last_error: None,
        }
    }

    /// Re-reads `history.jsonl` when a run finished or every `HISTORY_EVERY`.
    fn reload_history(&mut self, mgr: &Manager, force: bool) {
        if force || Instant::now() >= self.next_history {
            self.records = mgr.collector.all_records();
            self.next_history = Instant::now() + HISTORY_EVERY;
        }
    }

    /// Brings every Android phone's plan for today up to date (its bots with `daily`).
    fn refresh(&mut self, cfg: &Config, targets: &[Target], now: i64, zone: &dyn Zone) {
        for t in targets.iter().filter(|t| t.kind == DeviceKind::Android) {
            let bots: Vec<daily::DailyBot> = cfg
                .bots_for(&t.serial, None)
                .into_iter()
                .filter_map(daily::DailyBot::from_config)
                .collect();
            if bots.is_empty() && self.plans.today(&t.serial, now, zone).is_none() {
                continue;
            }
            if let Err(e) = daily::refresh(
                &mut self.plans,
                &t.serial,
                &bots,
                &self.records,
                now,
                zone,
                &mut self.rng,
            ) {
                self.report(format!("{}: cannot plan: {e}", t.serial));
            }
        }
        self.save();
    }

    fn save(&mut self) {
        if self.plans == self.saved {
            return;
        }
        match daily::save(&self.path, &self.plans) {
            Ok(()) => {
                self.saved = self.plans.clone();
                self.last_error = None;
            }
            Err(e) => self.report(e),
        }
    }

    /// Logs an error once until it changes (the daemon retries every pass).
    fn report(&mut self, e: String) {
        if self.last_error.as_deref() != Some(e.as_str()) {
            log!("daily", "WARN {e}");
            self.last_error = Some(e);
        }
    }

    /// Daily sessions due now on a phone, earliest first.
    fn due(&self, serial: &str, now: i64, zone: &dyn Zone) -> Vec<daily::Due> {
        let Some(day) = self.plans.today(serial, now, zone) else {
            return Vec::new();
        };
        let Some(date) = zone.local(now).map(|t| t.date()) else {
            return Vec::new();
        };
        let progress = daily::progress_on(&self.records, serial, date, zone);
        daily::due_all(day, &progress, now)
    }
}

/// `daemon_with` defaults: no config file watch, the PC clock and time zone.
#[cfg(test)]
pub fn daemon(mgr: &Manager, stop: &Arc<AtomicBool>, tick: Duration) {
    daemon_with(mgr, stop, DaemonOptions::new(tick));
}

/// Polls releases every `poll_interval_secs` and starts due runs until `stop` is set. On stop,
/// running bots are cancelled (their process trees are killed) and recorded as `cancelled`.
/// With `config_path`, valid edits of the config file apply without a restart.
pub fn daemon_with(mgr: &Manager, stop: &Arc<AtomicBool>, opts: DaemonOptions) {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut live = mgr.cfg.clone();
    let mut watch = opts
        .config_path
        .clone()
        .map(|p| ConfigWatch::new(p, opts.reload_every));
    let zone: &dyn Zone = opts.zone.as_ref();
    let wake_settle = opts.wake_settle;
    // Used on this thread only: the execution state belongs to the thread that set it.
    let mut keep_awake = KeepAwake::new(opts.exec_state);
    let mut plans = DailyState::load(mgr, opts.seed);
    let mut next_poll = Instant::now();
    let mut next_discover = Instant::now();
    let mut targets: Vec<Target> = Vec::new();
    let mut prev_ios: HashSet<String> = HashSet::new();
    let mut busy: HashSet<String> = HashSet::new();
    // Phones running a daily session (the PC stays awake until they finish).
    let mut daily_busy: HashSet<String> = HashSet::new();
    let mut pairs: HashMap<(String, String), PairState> = HashMap::new();
    // The bot each busy phone runs, and every phone's kind as last discovered (dashboard).
    let mut running: HashMap<String, String> = HashMap::new();
    let mut kinds: HashMap<String, DeviceKind> = HashMap::new();
    let (done_tx, done_rx) = mpsc::channel::<Done>();
    let runner = Runner {
        mgr,
        cancel: &cancel,
        wake_settle,
        tx: done_tx,
    };
    // Phase 7d: the dashboard (state snapshot, Pause all, Run now, config edits).
    let shared: Arc<Shared> = opts
        .dashboard
        .as_ref()
        .map(|d| d.shared.clone())
        .unwrap_or_default();
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let server = opts.dashboard.as_ref().and_then(|d| {
        match Server::bind(d.port, shared.clone(), cmd_tx, opts.config_path.clone()) {
            Ok(srv) => {
                if let Ok(mut b) = d.bound.lock() {
                    *b = Some(Bound {
                        port: srv.port(),
                        token: srv.token().to_string(),
                    });
                }
                Some(srv)
            }
            Err(e) => {
                log!("dashboard", "WARN {e}; running without the dashboard");
                None
            }
        }
    });
    let serving = server.is_some();
    log!(
        "daemon",
        "started (poll every {}s, up to {} devices{})",
        live.poll_interval_secs,
        live.max_parallel_devices,
        watch
            .as_ref()
            .map(|w| format!(", watching {}", w.path.display()))
            .unwrap_or_default()
    );

    let reporting = AtomicBool::new(false);
    thread::scope(|s| {
        if let Some(srv) = server {
            s.spawn(move || srv.serve(stop));
        }
        while !stop.load(Ordering::SeqCst) {
            let now_local = chrono::Local::now().naive_local();
            let mut report_due = false;
            let mut finished = false;
            while let Ok(done) = done_rx.try_recv() {
                busy.remove(&done.serial);
                daily_busy.remove(&done.serial);
                running.remove(&done.serial);
                if let (Some((id, started)), true) = (done.session, done.locked) {
                    if plans.plans.mark_device_locked(
                        &done.serial,
                        id,
                        started,
                        (opts.clock)(),
                        zone,
                    ) {
                        plans.save();
                    }
                }
                pairs.entry((done.serial, done.bot)).or_default().last_end = Some(now_local);
                report_due = true;
                finished = true;
            }
            // A dashboard edit asks for the config to be read now, not at the next interval.
            let reload_now = shared.reload_now.swap(false, Ordering::SeqCst);
            if let Some(w) = watch
                .as_mut()
                .filter(|w| reload_now || Instant::now() >= w.next)
            {
                if w.check(&mut live, &opts.status) {
                    // New bots or devices: install and discover them now.
                    next_poll = Instant::now();
                    next_discover = Instant::now();
                }
                w.next = Instant::now() + opts.reload_every;
            }
            if Instant::now() >= next_poll {
                mgr.sync_with(&live, None);
                next_poll = Instant::now() + Duration::from_secs(live.poll_interval_secs);
                report_due = true; // also retries reports that failed earlier
            }
            // Fix-loop reports go to GitHub off the scheduling thread, one pass at a time.
            if report_due && mgr.cfg.fix_loop.enabled && !reporting.swap(true, Ordering::SeqCst) {
                let reporting = &reporting;
                s.spawn(move || {
                    if let Err(e) = crate::triage::report_pending(mgr, false) {
                        log!("triage", "report pass failed: {e}");
                    }
                    reporting.store(false, Ordering::SeqCst);
                });
            }
            if Instant::now() >= next_discover {
                match discover_targets(mgr, &live) {
                    Ok((found, _)) => {
                        let cur_ios: HashSet<String> = found
                            .iter()
                            .filter(|t| t.kind == DeviceKind::Ios)
                            .map(|t| t.serial.clone())
                            .collect();
                        if let Some(ios) = &mgr.ios {
                            for gone in prev_ios.difference(&cur_ios) {
                                log!(
                                    "ios",
                                    "{gone}: disconnected; stopping tunnel and WDA runner"
                                );
                                ios.stop_device(gone);
                            }
                        }
                        prev_ios = cur_ios;
                        for t in &found {
                            kinds.insert(t.serial.clone(), t.kind);
                        }
                        targets = found;
                    }
                    Err(e) => log!("daemon", "device discovery failed: {e}"),
                }
                next_discover = Instant::now() + DISCOVER_EVERY;
            }
            // Daily plans: finished runs count toward today's quotas before anything starts.
            plans.reload_history(mgr, finished);
            let now_ms = (opts.clock)();
            plans.refresh(&live, &targets, now_ms, zone);
            let window_open = zone
                .local(now_ms)
                .is_some_and(|t| daily_window_open(&live, t));
            let paused = shared.paused.load(Ordering::SeqCst);
            keep_awake.update((window_open && !paused) || !daily_busy.is_empty());

            // Dashboard Run now: a manual run through `execute()`, allowed while paused.
            while let Ok(cmd) = cmd_rx.try_recv() {
                let Cmd::RunNow { bot, device, reply } = cmd;
                match pick_run_now(mgr, &live, &targets, &busy, &bot, device.as_deref()) {
                    Ok(run) => {
                        log!("dashboard", "run now: {} on {}", run.bot, run.serial);
                        let _ = reply.send(Ok(json!({
                            "started": true,
                            "bot": run.bot,
                            "device": run.serial,
                            "run_id": run.run_id,
                        })));
                        let st = pairs
                            .entry((run.serial.clone(), run.bot.clone()))
                            .or_default();
                        st.last_start = Some(now_local);
                        st.last_end = None;
                        busy.insert(run.serial.clone());
                        running.insert(run.serial.clone(), run.bot.clone());
                        runner.spawn(s, run, None, now_ms);
                    }
                    Err(e) => {
                        log!("dashboard", "run now {bot}: refused: {}", e.1);
                        let _ = reply.send(Err(e));
                    }
                }
            }

            // Pause all: nothing scheduled starts (the plan is kept; due sessions wait).
            for target in targets.iter().filter(|_| !paused) {
                let serial = &target.serial;
                if busy.contains(serial) || busy.len() >= live.max_parallel_devices {
                    continue;
                }
                let bots = live.bots_for(serial, None);
                let android = target.kind == DeviceKind::Android;
                // On Android, `daily` bots run only their planned sessions (iPhones keep the
                // window schedule: daily mode is Android-only in Phase 7).
                let mut picked: Option<(Box<crate::manager::PreparedRun>, Option<DailyStart>)> =
                    None;
                if android {
                    for due in plans.due(serial, now_ms, zone) {
                        let Some((bot, daily_cfg)) = bots
                            .iter()
                            .filter(|b| b.name == due.bot)
                            .find_map(|b| b.schedule.daily.as_ref().map(|d| (b, d)))
                        else {
                            continue;
                        };
                        let st = pairs.entry((serial.clone(), bot.name.clone())).or_default();
                        if st.retry_after.is_some_and(|t| Instant::now() < t) {
                            continue;
                        }
                        let run_opts = RunOptions {
                            max_levels: Some(due.max_levels),
                        };
                        match mgr
                            .prepare_target_with(&live, target, &[*bot], run_opts)
                            .pop()
                        {
                            Some(Prepared::Run(run)) => {
                                let phone = Phone::new(mgr.adb.as_ref(), serial);
                                match power::pre_check(&phone, daily_cfg, run.package.as_deref()) {
                                    PreCheck::Go { was_screen_off } => {
                                        let start = DailyStart {
                                            id: due.id,
                                            was_screen_off,
                                        };
                                        picked = Some((run, Some(start)));
                                        break;
                                    }
                                    PreCheck::LowBattery(detail) => {
                                        log!(
                                            "daily",
                                            "{serial}: session {} of {} skipped: low_battery \
                                             ({detail}); retrying in {} min",
                                            due.id,
                                            bot.name,
                                            SKIP_RETRY.as_secs() / 60
                                        );
                                        plans.plans.note_skip(
                                            serial,
                                            due.id,
                                            now_ms,
                                            zone,
                                            Reason::LowBattery,
                                            &detail,
                                        );
                                        plans.save();
                                        st.retry_after = Some(Instant::now() + SKIP_RETRY);
                                    }
                                    PreCheck::InUse(detail) => {
                                        let delay = daily::in_use_delay(&mut plans.rng);
                                        match plans.plans.defer_in_use(
                                            serial, due.id, now_ms, delay, zone, &detail,
                                        ) {
                                            Deferral::Moved(_) => log!(
                                                "daily",
                                                "{serial}: session {} of {} deferred {} min: \
                                                 in_use ({detail})",
                                                due.id,
                                                bot.name,
                                                delay / 60_000
                                            ),
                                            Deferral::Dropped => log!(
                                                "daily",
                                                "{serial}: session {} of {} dropped: in_use \
                                                 ({detail}) and its window closes before a \
                                                 deferral",
                                                due.id,
                                                bot.name
                                            ),
                                            Deferral::NotFound => {}
                                        }
                                        plans.save();
                                    }
                                }
                            }
                            Some(Prepared::Skip { reason, .. }) => {
                                // The session stays pending: retried later, `missed` when its
                                // window closes.
                                log!(
                                    "daemon",
                                    "skip daily session {} of {} on {serial}: {reason}",
                                    due.id,
                                    bot.name
                                );
                                st.retry_after = Some(Instant::now() + SKIP_RETRY);
                            }
                            None => {}
                        }
                    }
                }
                if picked.is_none() {
                    for bot in &bots {
                        if android && bot.schedule.daily.is_some() {
                            continue;
                        }
                        let st = pairs.entry((serial.clone(), bot.name.clone())).or_default();
                        if st.retry_after.is_some_and(|t| Instant::now() < t) {
                            continue;
                        }
                        let windows = bot.schedule.parsed().unwrap_or_default();
                        if !is_due(
                            &bot.schedule,
                            &windows,
                            now_local,
                            st.last_start,
                            st.last_end,
                        ) {
                            continue;
                        }
                        match mgr
                            .prepare_target_with(&live, target, &[*bot], RunOptions::default())
                            .pop()
                        {
                            Some(Prepared::Run(run)) => {
                                picked = Some((run, None));
                                break; // one bot per device at a time
                            }
                            Some(Prepared::Skip { reason, .. }) => {
                                log!("daemon", "skip {} on {serial}: {reason}", bot.name);
                                st.retry_after = Some(Instant::now() + SKIP_RETRY);
                            }
                            None => {}
                        }
                    }
                }
                let Some((run, session)) = picked else {
                    continue;
                };
                if let Some(DailyStart { id, .. }) = session {
                    // Saved before the run starts so `due` never returns the session again,
                    // even after a restart.
                    plans.plans.mark_started(serial, id, now_ms, zone);
                    plans.save();
                    log!(
                        "daily",
                        "{serial}: session {id} of {} starts{}",
                        run.bot,
                        run.spec
                            .args
                            .iter()
                            .position(|a| a == "--max-levels")
                            .and_then(|i| run.spec.args.get(i + 1))
                            .map(|n| format!(" (up to {n} levels)"))
                            .unwrap_or_default()
                    );
                }
                let st = pairs.entry((serial.clone(), run.bot.clone())).or_default();
                st.last_start = Some(now_local);
                st.last_end = None;
                busy.insert(serial.clone());
                running.insert(serial.clone(), run.bot.clone());
                if session.is_some() {
                    daily_busy.insert(serial.clone());
                }
                runner.spawn(s, run, session, now_ms);
            }
            if serving {
                let devices = device_views(&live, &targets, &kinds, &busy, &running);
                let view = DaemonView {
                    paused: shared.paused.load(Ordering::SeqCst),
                    reloads: opts.status.reloads.load(Ordering::SeqCst),
                    rejected: opts.status.rejected.load(Ordering::SeqCst),
                    last_error: opts.status.last_error.lock().ok().and_then(|e| e.clone()),
                    keep_awake: keep_awake.held(),
                };
                let doc = dashboard::build_state(
                    &live,
                    &plans.plans,
                    &plans.records,
                    &devices,
                    &view,
                    now_ms,
                    zone,
                );
                if let Ok(mut st) = shared.state.lock() {
                    *st = doc;
                }
            }
            let until = Instant::now() + opts.tick;
            while Instant::now() < until && !stop.load(Ordering::SeqCst) {
                // A dashboard action ends the pause early.
                if shared.wake.swap(false, Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
        log!(
            "daemon",
            "stopping: cancelling {} running bot(s)",
            busy.len()
        );
        cancel.store(true, Ordering::SeqCst);
    });
    // Every run has ended (the scope joined them): let the PC sleep again.
    drop(keep_awake);
    if let Some(ios) = &mgr.ios {
        ios.stop_all();
    }
    log!("daemon", "stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(h: u32, m: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, 12, 6)
            .and_then(|d| d.and_hms_opt(h, m, 0))
            .expect("time")
    }

    fn sched(every: Option<u64>, windows: &[&str]) -> (Schedule, Vec<Window>) {
        let s = Schedule {
            every_minutes: every,
            windows: windows.iter().map(|w| w.to_string()).collect(),
            daily: None,
        };
        let w = s.parsed().expect("windows");
        (s, w)
    }

    #[test]
    fn continuous_schedule() {
        let (s, w) = sched(None, &[]);
        assert!(is_due(&s, &w, at(10, 0), None, None));
        assert!(
            !is_due(&s, &w, at(10, 0), Some(at(9, 0)), None),
            "still running"
        );
        assert!(!is_due(&s, &w, at(10, 0), Some(at(9, 0)), Some(at(10, 0))));
        assert!(
            is_due(&s, &w, at(10, 0), Some(at(9, 0)), Some(at(9, 59))),
            "cooldown is 60s"
        );
    }

    #[test]
    fn interval_schedule() {
        let (s, w) = sched(Some(90), &[]);
        assert!(is_due(&s, &w, at(10, 0), None, None));
        assert!(!is_due(&s, &w, at(10, 0), Some(at(9, 0)), Some(at(9, 10))));
        assert!(is_due(&s, &w, at(10, 30), Some(at(9, 0)), Some(at(9, 10))));
    }

    #[test]
    fn window_schedules() {
        let (s, w) = sched(None, &["08:00-12:00", "22:00-02:00"]);
        assert!(!is_due(&s, &w, at(7, 59), None, None));
        assert!(is_due(&s, &w, at(8, 0), None, None));
        assert!(!is_due(&s, &w, at(12, 0), None, None), "end is exclusive");
        // Once per window: a run that started this window blocks, yesterday's does not.
        assert!(!is_due(&s, &w, at(11, 0), Some(at(9, 0)), Some(at(9, 30))));
        assert!(is_due(&s, &w, at(11, 0), Some(at(7, 0)), Some(at(7, 30))));
        // Cross-midnight window: 01:00 belongs to the window that started yesterday 22:00.
        assert!(is_due(
            &s,
            &w,
            at(1, 0),
            Some(at(0, 0) - ChronoDuration::hours(3)),
            Some(at(0, 0))
        ));
        assert!(!is_due(
            &s,
            &w,
            at(1, 0),
            Some(at(0, 0) - ChronoDuration::hours(1)),
            None
        ));
        assert!(is_due(&s, &w, at(23, 0), None, None));

        let (s, w) = sched(Some(60), &["08:00-12:00"]);
        assert!(is_due(&s, &w, at(9, 0), Some(at(8, 0)), Some(at(8, 30))));
        assert!(!is_due(&s, &w, at(8, 59), Some(at(8, 0)), Some(at(8, 30))));
        assert!(!is_due(&s, &w, at(13, 0), Some(at(8, 0)), Some(at(8, 30))));
    }

    #[test]
    fn pc_stays_awake_only_inside_daily_windows_on_run_days() {
        let cfg = |extra: &str| {
            Config::parse(&format!(
                r#"{{"bots":[{{"name":"a","repo":"o/a","schedule":{{"windows":["16:00-21:00","23:00-01:00"],
                    "daily":{{"levels":5,"sessions":2{extra}}}}}}},
                    {{"name":"plain","repo":"o/p","schedule":{{"windows":["08:00-12:00"]}}}}]}}"#
            ))
            .expect("cfg")
        };
        let on = cfg("");
        // 2026-12-06 is a Sunday.
        assert!(daily_window_open(&on, at(16, 0)));
        assert!(daily_window_open(&on, at(20, 59)));
        assert!(!daily_window_open(&on, at(21, 0)), "end is exclusive");
        assert!(daily_window_open(&on, at(0, 30)), "past midnight");
        assert!(
            !daily_window_open(&on, at(9, 0)),
            "windows of bots without daily do not count"
        );
        assert!(!daily_window_open(&cfg(r#","enabled":false"#), at(17, 0)));
        assert!(!daily_window_open(&cfg(r#","days":["mon"]"#), at(17, 0)));
        assert!(daily_window_open(&cfg(r#","days":["sun"]"#), at(17, 0)));
        assert!(!daily_window_open(
            &cfg(r#","skip_dates":["2026-12-06"]"#),
            at(17, 0)
        ));
        let mut off = on.clone();
        off.bots[0].enabled = false;
        assert!(!daily_window_open(&off, at(17, 0)));
    }

    #[test]
    fn run_now_picks_a_free_android_phone_or_explains_why_not() {
        use crate::devices::fake::FakeAdb;
        use crate::release::fake::FakeSource;
        let t = crate::util::testutil::TempDir::new("run-now");
        let m = crate::manager::tests::manager(
            &t,
            r#"{"bots":[{"name":"a","repo":"o/a"},{"name":"off","repo":"o/off","enabled":false},
                        {"name":"b","repo":"o/b"}],
                "devices":[{"serial":"P1","bots":["a"]},{"serial":"P2","bots":["a"]},
                           {"serial":"I1"},{"serial":"P3","bots":["b"]}],
                "max_parallel_devices":2}"#,
            FakeAdb::new(&[]),
            FakeSource::default(),
        );
        let live = m.cfg.clone();
        let tg = |s: &str, kind| Target {
            serial: s.into(),
            kind,
        };
        let targets = vec![
            tg("P1", DeviceKind::Android),
            tg("P2", DeviceKind::Android),
            tg("I1", DeviceKind::Ios),
        ];
        let busy = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<HashSet<_>>();
        let err = |bot: &str, dev: Option<&str>, b: &HashSet<String>| {
            pick_run_now(&m, &live, &targets, b, bot, dev).map(|r| r.serial.clone())
        };
        let none = busy(&[]);
        assert_eq!(err("zz", None, &none).map_err(|e| e.0), Err(404));
        assert_eq!(err("off", None, &none).map_err(|e| e.0), Err(400));
        assert_eq!(err("a", Some("GONE"), &none).map_err(|e| e.0), Err(404));
        assert_eq!(err("a", Some("I1"), &none).map_err(|e| e.0), Err(400));
        assert_eq!(
            err("b", None, &none).map_err(|e| e.0),
            Err(400),
            "P3 offline"
        );
        assert_eq!(err("b", Some("P1"), &none).map_err(|e| e.0), Err(400));
        assert_eq!(
            err("a", Some("P1"), &busy(&["P1"])).map_err(|e| e.0),
            Err(409)
        );
        assert_eq!(
            err("a", None, &busy(&["P1", "P2"])).map_err(|e| e.0),
            Err(409)
        );
        // P1 busy: the free P2 is picked (not installed here, so the gate refuses with 409
        // naming P2); two phones busy hits max_parallel_devices.
        let e = err("a", None, &busy(&["P1"])).expect_err("not installed");
        assert_eq!(e.0, 409);
        assert!(e.1.contains("on P2"), "{}", e.1);
        let e = err("a", Some("P2"), &busy(&["P1", "X"])).expect_err("max parallel");
        assert!(e.1.contains("max_parallel_devices"), "{}", e.1);

        let mut kinds = HashMap::new();
        kinds.insert("I1".to_string(), DeviceKind::Ios);
        let mut running = HashMap::new();
        running.insert("P1".to_string(), "a".to_string());
        let views = device_views(&live, &targets[..2], &kinds, &busy(&["P1"]), &running);
        let got: Vec<(&str, DeviceKind, bool, bool, Option<&str>)> = views
            .iter()
            .map(|v| {
                (
                    v.serial.as_str(),
                    v.kind,
                    v.online,
                    v.busy,
                    v.running_bot.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("P1", DeviceKind::Android, true, true, Some("a")),
                ("P2", DeviceKind::Android, true, false, None),
                ("I1", DeviceKind::Ios, false, false, None),
                ("P3", DeviceKind::Android, false, false, None),
            ]
        );
    }

    #[test]
    fn parallel_groups_overlap_but_a_group_never_does() {
        type Span = (String, Instant, Instant);
        let groups = vec![
            ("dev-a".to_string(), vec![1, 2]),
            ("dev-b".to_string(), vec![3, 4]),
            ("dev-c".to_string(), vec![5]),
        ];
        let active = Mutex::new(HashSet::<String>::new());
        let max_seen = Mutex::new(0usize);
        let spans: Vec<Span> = run_parallel(groups, 2, |key, _item: i32| {
            {
                let mut a = active.lock().expect("lock");
                assert!(a.insert(key.to_string()), "{key} scheduled twice at once");
                let mut m = max_seen.lock().expect("lock");
                *m = (*m).max(a.len());
            }
            let start = Instant::now();
            thread::sleep(Duration::from_millis(150));
            active.lock().expect("lock").remove(key);
            (key.to_string(), start, Instant::now())
        });
        assert_eq!(spans.len(), 5);
        assert_eq!(
            *max_seen.lock().expect("lock"),
            2,
            "bounded by max_parallel"
        );
        let overlap = |a: &Span, b: &Span| a.1 < b.2 && b.1 < a.2;
        let same: Vec<&Span> = spans.iter().filter(|s| s.0 == "dev-a").collect();
        assert!(
            !overlap(same[0], same[1]),
            "one device runs one bot at a time"
        );
        assert!(
            spans
                .iter()
                .any(|a| spans.iter().any(|b| a.0 != b.0 && overlap(a, b))),
            "different devices run concurrently"
        );

        let serial = run_parallel(
            vec![("x".to_string(), vec![1]), ("y".to_string(), vec![2])],
            1,
            |k, _: i32| k.to_string(),
        );
        assert_eq!(serial.len(), 2);
        let empty: Vec<i32> = run_parallel(Vec::<(String, Vec<i32>)>::new(), 4, |_, i: i32| i);
        assert!(empty.is_empty());
    }
}
