//! End-to-end tests: a fake bot (batch script) published as a release, installed through the
//! store, run on two scripted adb devices, collected into history.

use crate::devices::fake::FakeAdb;
use crate::manager::tests::manager;
use crate::manager::Manager;
use crate::release::fake::FakeSource;
use crate::scheduler::{daemon, run_once, PassResult};
use crate::util::sha256_hex;
use crate::util::testutil::TempDir;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const QUICK_BOT: &str = "@echo off\r\n\
echo [fake] args: %* 1>&2\r\n\
echo {\"event\":\"started\",\"ts\":1,\"seq\":0,\"protocol\":1,\"bot\":\"fakebot\",\"version\":\"1.0.0\"}\r\n\
ping -n 3 127.0.0.1 >nul\r\n\
mkdir unknown 2>nul\r\n\
echo png> unknown\\1765000090000_unknown_screen.png\r\n\
echo {\"event\":\"unknown_recorded\",\"ts\":2,\"seq\":1,\"reason\":\"unknown_screen\",\"path\":\"x\",\"detail\":\"d\"}\r\n\
echo {\"event\":\"level_done\",\"ts\":3,\"seq\":2,\"level\":1,\"label\":\"5\",\"duration_ms\":2000}\r\n\
echo {\"outcome\":\"ok\",\"levels_done\":1,\"errors_total\":0,\"unknowns\":{\"unknown_screen\":1}}> report.json\r\n\
echo {\"event\":\"finished\",\"ts\":4,\"seq\":3,\"exit_code\":0,\"outcome\":\"ok\",\"levels\":1,\"duration_ms\":2000,\"report\":\"report.json\"}\r\n\
exit /b 0\r\n";

const LONG_BOT: &str = "@echo off\r\n\
echo {\"event\":\"started\",\"ts\":1,\"seq\":0}\r\n\
ping -n 120 127.0.0.1 >nul\r\n\
exit /b 0\r\n";

fn publish_script(src: &FakeSource, script: &str) {
    publish_version(src, "1.0.0", "2026-12-06T00:00:00Z", script);
}

fn publish_version(src: &FakeSource, version: &str, published: &str, script: &str) {
    let exe = format!("fakebot-{version}-windows-x86_64.cmd");
    let jar_name = format!("fakebot-inject-{version}.jar");
    let jar = b"jar".to_vec();
    let manifest = serde_json::json!({
        "schema": 1, "name": "fakebot", "version": version, "protocol": 1,
        "minManagerVersion": "0.1.0", "package": "com.example.game", "versionCodes": [300871],
        "root": "optional",
        "platforms": {"windows-adb": {"file": exe, "sha256": sha256_hex(script.as_bytes()),
                                       "size": script.len(), "arch": "x86_64"}},
        "assets": [{"name": "injector", "file": jar_name, "sha256": sha256_hex(&jar),
                    "size": jar.len(), "platforms": ["windows-adb"], "arg": "--injector-jar"}]
    });
    src.add(
        &format!("v{version}"),
        false,
        published,
        &[
            ("bot.json", serde_json::to_vec(&manifest).expect("json")),
            (&exe, script.as_bytes().to_vec()),
            (&jar_name, jar),
        ],
    );
}

const OK_BOT: &str = "@echo off\r\n\
echo {\"event\":\"started\",\"ts\":1,\"seq\":0}\r\n\
echo {\"event\":\"level_done\",\"ts\":2,\"seq\":1,\"level\":1,\"label\":\"1\",\"duration_ms\":1}\r\n\
echo {\"event\":\"finished\",\"ts\":3,\"seq\":2,\"exit_code\":0,\"outcome\":\"ok\",\"levels\":1,\"duration_ms\":1,\"report\":null}\r\n\
exit /b 0\r\n";

const ERROR_BOT: &str = "@echo off\r\n\
echo [bot] crashing 1>&2\r\n\
echo {\"event\":\"started\",\"ts\":1,\"seq\":0}\r\n\
echo {\"event\":\"error\",\"ts\":2,\"seq\":1,\"code\":\"panic\",\"message\":\"boom\",\"fatal\":true}\r\n\
echo {\"event\":\"finished\",\"ts\":3,\"seq\":2,\"exit_code\":1,\"outcome\":\"error\",\"levels\":0,\"duration_ms\":1,\"report\":null}\r\n\
exit /b 1\r\n";

const DEVICE_BOT: &str = "@echo off\r\n\
echo {\"event\":\"error\",\"ts\":1,\"seq\":0,\"code\":\"device\",\"message\":\"offline\",\"fatal\":true}\r\n\
echo {\"event\":\"finished\",\"ts\":2,\"seq\":1,\"exit_code\":3,\"outcome\":\"device\",\"levels\":0,\"duration_ms\":1,\"report\":null}\r\n\
exit /b 3\r\n";

/// Exits 0 without a single event: a protocol violation.
const SILENT_BOT: &str = "@echo off\r\nexit /b 0\r\n";

fn two_device_adb() -> FakeAdb {
    FakeAdb::new(&[
        (
            "devices -l",
            0,
            "List of devices attached\n127.0.0.1:16480 device model:MuMu\nR58M device model:Phone\n",
        ),
        ("shell id -u", 0, "0\n"),
        ("shell dumpsys package", 0, "versionCode=300871\n"),
    ])
}

fn setup(t: &TempDir, script: &str, cfg: &str) -> Manager {
    let src = FakeSource::default();
    publish_script(&src, script);
    let m = manager(t, cfg, two_device_adb(), src);
    assert!(m.sync(None));
    m
}

#[test]
fn run_once_runs_devices_in_parallel_and_collects_everything() {
    let t = TempDir::new("itest-once");
    let m = setup(
        &t,
        QUICK_BOT,
        r#"{"bots":[{"name":"fakebot","repo":"o/fakebot","max_levels":1,"stall_timeout_secs":30}]}"#,
    );
    let cancel = Arc::new(AtomicBool::new(false));
    let results = run_once(&m, None, None, &cancel).expect("run once");
    let records: Vec<_> = results
        .iter()
        .map(|r| match r {
            PassResult::Ran(rec) => rec.as_ref().clone(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(records.len(), 2);
    for r in &records {
        assert_eq!(
            (r.outcome.as_str(), r.exit_code, r.levels_done),
            ("ok", Some(0), 1),
            "{r:?}"
        );
        assert!(r.report_present);
        assert!(r.protocol_warnings.is_empty(), "{:?}", r.protocol_warnings);
        // The run that saw the reason first is triaged, so its report and logs are copied too.
        let expected: Vec<&str> = if r.needs_triage {
            vec![
                "unknown/1765000090000_unknown_screen.png",
                "report.json",
                "events.jsonl",
                "stderr.log",
            ]
        } else {
            vec!["unknown/1765000090000_unknown_screen.png"]
        };
        assert_eq!(r.collected_files, expected);
        let stderr = fs::read_to_string(std::path::Path::new(&r.run_dir).join("stderr.log"))
            .expect("stderr");
        assert!(
            stderr.contains(&format!("--device {}", r.device)),
            "{stderr}"
        );
        assert!(
            stderr.contains("--platform windows-adb") && stderr.contains("--injector-jar"),
            "{stderr}"
        );
    }
    // Two devices overlapped in time.
    let (a, b) = (&records[0], &records[1]);
    assert!(a.device != b.device);
    assert!(
        a.started_ts < b.finished_ts && b.started_ts < a.finished_ts,
        "{a:?} {b:?}"
    );
    // The unknown reason is new only once.
    assert_eq!(
        records
            .iter()
            .filter(|r| !r.new_unknown_reasons.is_empty())
            .count(),
        1
    );
    assert_eq!(m.collector.history(10).len(), 2);

    // A single device, by serial.
    let one = run_once(&m, Some("fakebot"), Some("R58M"), &cancel).expect("one device");
    assert_eq!(one.len(), 1);
    assert!(run_once(&m, None, Some("missing"), &cancel)
        .expect_err("missing")
        .contains("not available"));
}

#[test]
fn daemon_runs_in_parallel_and_cancels_on_stop() {
    let t = TempDir::new("itest-daemon");
    let m = setup(
        &t,
        LONG_BOT,
        r#"{"bots":[{"name":"fakebot","repo":"o/fakebot"}]}"#,
    );
    let stop = Arc::new(AtomicBool::new(false));
    let runs_dir = t.path().join("data").join("runs").join("fakebot");
    let begin = Instant::now();
    std::thread::scope(|s| {
        let handle = s.spawn(|| daemon(&m, &stop, Duration::from_millis(100)));
        // Wait until both devices have a running bot (each writes events.jsonl at start).
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let started = ["127.0.0.1_16480", "R58M"].iter().all(|d| {
                fs::read_dir(runs_dir.join(d))
                    .map(|r| r.flatten().any(|e| e.path().join("events.jsonl").is_file()))
                    .unwrap_or(false)
            });
            if started || Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(500));
        stop.store(true, Ordering::SeqCst);
        handle.join().expect("daemon thread");
    });
    assert!(
        begin.elapsed() < Duration::from_secs(40),
        "{:?}",
        begin.elapsed()
    );
    let history = m.collector.history(10);
    assert_eq!(history.len(), 2, "{history:?}");
    let mut devices: Vec<&str> = history.iter().map(|r| r.device.as_str()).collect();
    devices.sort();
    assert_eq!(devices, vec!["127.0.0.1:16480", "R58M"]);
    for r in &history {
        assert_eq!(r.outcome, "cancelled", "{r:?}");
        assert!(!r.needs_triage);
    }
}

/// One run of `fakebot` on R58M; returns its record.
fn run_on_r58m(m: &Manager) -> crate::collect::RunRecord {
    let cancel = Arc::new(AtomicBool::new(false));
    let results = run_once(m, Some("fakebot"), Some("R58M"), &cancel).expect("run once");
    match results.into_iter().next() {
        Some(PassResult::Ran(rec)) => *rec,
        other => panic!("{other:?}"),
    }
}

fn stable(m: &Manager) -> crate::store::ChannelState {
    m.store.load_state("fakebot").channels["stable"].clone()
}

#[test]
fn health_gate_rolls_back_bad_versions_and_reports_them() {
    use crate::config::Config;
    use crate::release::fake::FakeGitHub;
    use crate::store::Health;
    use crate::triage::tests::Shared;
    use crate::triage::{report_pending, Action};

    let t = TempDir::new("itest-health");
    let src = Arc::new(FakeSource::default());
    let gh = Arc::new(FakeGitHub::new());
    let mut cfg = Config::parse(
        r#"{"bots":[{"name":"fakebot","repo":"o/fakebot","stall_timeout_secs":30}],
            "fix_loop":{"enabled":true}}"#,
    )
    .expect("cfg");
    cfg.data_dir = Some(t.path().join("data"));
    let m = Manager::new(cfg, Box::new(two_device_adb()), Box::new(src.clone()))
        .with_github(Box::new(Shared(gh.clone())), vec![]);

    // 1.0.0 is good: one clean run makes it healthy.
    publish_version(&src, "1.0.0", "2026-12-01T00:00:00Z", OK_BOT);
    assert!(m.sync(None));
    assert!(matches!(stable(&m).health, Health::Pending { .. }));
    assert_eq!(run_on_r58m(&m).outcome, "ok");
    assert_eq!(stable(&m).health, Health::Healthy);

    // 1.1.0 crashes: the second failure in a row rolls back to 1.0.0.
    publish_version(&src, "1.1.0", "2026-12-02T00:00:00Z", ERROR_BOT);
    assert!(m.sync(None));
    assert_eq!(stable(&m).current.as_deref(), Some("1.1.0"));
    let first = run_on_r58m(&m);
    assert_eq!(first.outcome, "error");
    assert!(!first.auto_rolled_back);
    assert_eq!(stable(&m).current.as_deref(), Some("1.1.0"));
    let second = run_on_r58m(&m);
    assert!(second.auto_rolled_back, "{second:?}");
    assert_eq!(second.rolled_back_from.as_deref(), Some("1.1.0"));
    assert_eq!(second.rolled_back_to.as_deref(), Some("1.0.0"));
    assert!(second.needs_triage);
    assert!(second
        .triage_reasons
        .iter()
        .any(|r| r == "auto-rolled back 1.1.0 -> 1.0.0"));
    assert!(second.collected_files.contains(&"stderr.log".to_string()));
    let ch = stable(&m);
    assert_eq!(ch.current.as_deref(), Some("1.0.0"));
    assert_eq!(ch.health, Health::Healthy);
    assert_eq!(ch.quarantined[0].version, "1.1.0");
    // The history line carries the rollback too.
    let last = m.collector.history(1).pop().expect("history");
    assert!(last.auto_rolled_back);

    // sync keeps the quarantined release out; the next run uses 1.0.0 again.
    assert!(m.sync(None));
    assert_eq!(stable(&m).current.as_deref(), Some("1.0.0"));
    assert_eq!(run_on_r58m(&m).version, "1.0.0");

    // The fix loop: one issue for the failure, the rollback announced as a comment.
    let out = report_pending(&m, false).expect("report");
    assert_eq!(out.len(), 2, "{out:?}");
    assert!(
        matches!(out[0].action, Action::Opened { issue: 1, .. }),
        "{out:?}"
    );
    assert_eq!(out[1].action, Action::Commented { issue: 1 });
    assert_eq!(gh.issue_count(), 1);
    let comments = gh.comments.lock().expect("lock").clone();
    assert!(comments[0].2.contains("Auto-rollback"));

    // 1.2.0 hits a device error three times: transient, never a rollback.
    publish_version(&src, "1.2.0", "2026-12-03T00:00:00Z", DEVICE_BOT);
    assert!(m.sync(None));
    assert!(
        stable(&m).quarantined.is_empty(),
        "older entries are dropped"
    );
    for _ in 0..3 {
        let r = run_on_r58m(&m);
        assert_eq!(r.outcome, "device");
        assert!(!r.auto_rolled_back);
    }
    let ch = stable(&m);
    assert_eq!(ch.current.as_deref(), Some("1.2.0"));
    assert!(
        matches!(
            ch.health,
            Health::Pending {
                consecutive_ok: 0,
                consecutive_fail: 0,
                ..
            }
        ),
        "{:?}",
        ch.health
    );

    // 1.3.0 breaks the protocol (exit 0, no events): rolled back like a crash.
    publish_version(&src, "1.3.0", "2026-12-04T00:00:00Z", SILENT_BOT);
    assert!(m.sync(None));
    let a = run_on_r58m(&m);
    assert_eq!(a.outcome, "ok");
    assert!(!a.protocol_warnings.is_empty());
    let b = run_on_r58m(&m);
    assert!(b.auto_rolled_back, "{b:?}");
    let ch = stable(&m);
    assert_eq!(ch.current.as_deref(), Some("1.2.0"));
    assert_eq!(ch.quarantined[0].version, "1.3.0");

    // unquarantine lets sync install it again.
    assert_eq!(
        m.store
            .unquarantine("fakebot", crate::config::Channel::Stable, Some("1.3.0")),
        Ok(vec!["1.3.0".to_string()])
    );
    assert!(m.sync(None));
    assert_eq!(stable(&m).current.as_deref(), Some("1.3.0"));
}

// ---------------------------------------------------------------------------------------------
// Phase 7b: daily sessions in the daemon, live config reload.

/// Prints the `--max-levels` it got to stderr and plays that many levels (one fewer with
/// `--short`, like a session cut short by the game).
const DAILY_BOT: &str = "@echo off\r\n\
set ML=0\r\n\
set SHORT=0\r\n\
:args\r\n\
if \"%~1\"==\"\" goto run\r\n\
if \"%~1\"==\"--max-levels\" set ML=%~2\r\n\
if \"%~1\"==\"--short\" set SHORT=1\r\n\
shift\r\n\
goto args\r\n\
:run\r\n\
echo [fake] max-levels %ML% 1>&2\r\n\
set LV=%ML%\r\n\
if %SHORT%==1 if %ML% GTR 1 set /a LV=ML-1\r\n\
echo {\"event\":\"started\",\"ts\":1,\"seq\":0}\r\n\
echo {\"event\":\"level_done\",\"ts\":2,\"seq\":1,\"level\":%LV%,\"label\":\"x\",\"duration_ms\":1}\r\n\
echo {\"event\":\"finished\",\"ts\":3,\"seq\":2,\"exit_code\":0,\"outcome\":\"ok\",\"levels\":%LV%,\"duration_ms\":1,\"report\":null}\r\n\
exit /b 0\r\n";

/// Releases per repository (`FakeSource` alone serves the same releases to every repo).
struct ByRepo(std::collections::HashMap<String, FakeSource>);

impl crate::release::ReleaseSource for ByRepo {
    fn list_releases(&self, repo: &str) -> Result<Vec<crate::release::Release>, String> {
        self.0
            .get(repo)
            .ok_or_else(|| format!("no repo {repo}"))?
            .list_releases(repo)
    }

    fn download(
        &self,
        repo: &str,
        asset: &crate::release::ReleaseAsset,
        out: &mut dyn std::io::Write,
        max_bytes: u64,
    ) -> Result<u64, String> {
        self.0
            .get(repo)
            .ok_or_else(|| format!("no repo {repo}"))?
            .download(repo, asset, out, max_bytes)
    }
}

/// One `DAILY_BOT` release per bot name, each in `o/<name>`.
fn daily_source(names: &[&str]) -> ByRepo {
    let mut repos = std::collections::HashMap::new();
    for name in names {
        let src = FakeSource::default();
        let exe = format!("{name}-1.0.0-windows-x86_64.cmd");
        let manifest = serde_json::json!({
            "schema": 1, "name": name, "version": "1.0.0", "protocol": 1,
            "minManagerVersion": "0.1.0", "package": "com.example.game", "versionCodes": [300871],
            "root": "optional",
            "platforms": {"windows-adb": {"file": exe, "sha256": sha256_hex(DAILY_BOT.as_bytes()),
                                           "size": DAILY_BOT.len(), "arch": "x86_64"}}
        });
        src.add(
            "v1.0.0",
            false,
            "2026-12-06T00:00:00Z",
            &[
                ("bot.json", serde_json::to_vec(&manifest).expect("json")),
                (&exe, DAILY_BOT.as_bytes().to_vec()),
            ],
        );
        repos.insert(format!("o/{name}"), src);
    }
    ByRepo(repos)
}

/// A fixed UTC offset that puts local time at about noon now, so no test crosses midnight.
struct NoonZone(i64);

impl NoonZone {
    fn new(now: i64) -> Self {
        const DAY: i64 = 86_400_000;
        NoonZone(DAY / 2 - now.rem_euclid(DAY))
    }
}

impl crate::daily::Zone for NoonZone {
    fn local(&self, utc_ms: i64) -> Option<chrono::NaiveDateTime> {
        chrono::DateTime::from_timestamp_millis(utc_ms + self.0).map(|d| d.naive_utc())
    }

    fn instants(&self, local: chrono::NaiveDateTime) -> chrono::MappedLocalTime<i64> {
        chrono::MappedLocalTime::Single(local.and_utc().timestamp_millis() - self.0)
    }
}

/// Polls `f` until it returns `Some` or the deadline passes.
fn wait_for<T>(what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The `--max-levels` a `DAILY_BOT` run reported on stderr.
fn max_levels_of(rec: &crate::collect::RunRecord) -> u64 {
    let stderr = fs::read_to_string(std::path::Path::new(&rec.run_dir).join("stderr.log"))
        .expect("stderr.log");
    stderr
        .lines()
        .find_map(|l| l.trim().strip_prefix("[fake] max-levels "))
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or_else(|| panic!("no max-levels in {stderr}"))
}

fn session(id: u32, bot: &str, start_ms: i64, end_ms: i64, share: u64) -> crate::daily::Session {
    crate::daily::Session {
        id,
        bot: bot.into(),
        start_ms,
        start_local: String::new(),
        window_end_ms: end_ms,
        share,
        started_ms: None,
        dropped: None,
        note: None,
    }
}

#[test]
fn daemon_runs_daily_sessions_in_order_with_max_levels_until_the_quota() {
    use crate::config::Config;
    use crate::daily::{self, BotDay, DayPlan, PlanFile, Reason, Zone};
    use crate::scheduler::{daemon_with, DaemonOptions};

    let t = TempDir::new("itest-daily");
    // alpha plays one level short each session; bot max_levels is overridden per session.
    let mut cfg = Config::parse(
        r#"{"bots":[
            {"name":"alpha","repo":"o/alpha","max_levels":50,"extra_args":["--short"],
             "stall_timeout_secs":30,
             "schedule":{"windows":["00:00-23:59"],"daily":{"levels":3,"sessions":2,"min_gap_minutes":1}}},
            {"name":"beta","repo":"o/beta","stall_timeout_secs":30,
             "schedule":{"windows":["00:00-23:59"],"daily":{"levels":3,"sessions":3,"min_gap_minutes":1}}}],
           "devices":[{"serial":"R58M"}]}"#,
    )
    .expect("cfg");
    cfg.data_dir = Some(t.path().join("data"));
    let m = Manager::new(
        cfg,
        Box::new(two_device_adb()),
        Box::new(daily_source(&["alpha", "beta"])),
    );
    assert!(m.sync(None));

    // The injected plan: five sessions due now in this order; shares deliberately sum above
    // beta's target so the quota, not the plan, ends the day.
    let now = daily::now();
    let zone = NoonZone::new(now);
    let date = zone.local(now).expect("local").date();
    let end = now + 3_600_000;
    let start = |i: i64| now - 600_000 + i * 1000;
    let plan = PlanFile {
        version: 1,
        days: vec![DayPlan {
            device: "R58M".into(),
            date: date.format("%Y-%m-%d").to_string(),
            bots: ["alpha", "beta"]
                .iter()
                .map(|b| BotDay {
                    bot: b.to_string(),
                    target: Some(3),
                    min_gap_minutes: 1,
                    skip: None,
                })
                .collect(),
            sessions: vec![
                session(1, "alpha", start(1), end, 2),
                session(2, "beta", start(2), end, 2),
                session(3, "alpha", start(3), end, 1),
                session(4, "beta", start(4), end, 1),
                session(5, "beta", start(5), end, 1),
            ],
            next_id: 6,
        }],
        rest: Vec::new(),
    };
    let plan_path = daily::plan_path(&m.data_dir);
    daily::save(&plan_path, &plan).expect("save plan");

    let stop = Arc::new(AtomicBool::new(false));
    let mut opts = DaemonOptions::new(Duration::from_millis(50));
    opts.zone = Box::new(NoonZone::new(now));
    opts.seed = Some(7);
    std::thread::scope(|s| {
        let handle = s.spawn(|| daemon_with(&m, &stop, opts));
        let day = wait_for("quota met and session 5 dropped", 90, || {
            let p = daily::load(&plan_path).ok()?;
            let d = p.days.first()?.clone();
            (d.sessions.iter().find(|x| x.id == 5)?.dropped == Some(Reason::QuotaMet)).then_some(d)
        });
        // A few more passes: nothing else may start.
        std::thread::sleep(Duration::from_millis(600));
        stop.store(true, Ordering::SeqCst);
        handle.join().expect("daemon thread");

        for id in 1..=4 {
            let x = day.sessions.iter().find(|x| x.id == id).expect("session");
            assert!(x.started_ms.is_some() && x.dropped.is_none(), "{x:?}");
        }
    });

    let history = m.collector.all_records();
    let runs: Vec<(&str, u64, u64)> = history
        .iter()
        .map(|r| (r.bot.as_str(), max_levels_of(r), r.levels_done))
        .collect();
    // alpha: 2 asked, 1 played; beta: 2; alpha: share 1 + 1 carried = 2 asked, 1 played;
    // beta: 1 left of 3 (share 1) -> quota met, session 5 dropped.
    assert_eq!(
        runs,
        vec![
            ("alpha", 2, 1),
            ("beta", 2, 2),
            ("alpha", 2, 1),
            ("beta", 1, 1)
        ],
        "{history:?}"
    );
    assert!(history
        .iter()
        .all(|r| r.device == "R58M" && r.outcome == "ok"));
    let progress = daily::progress_on(&history, "R58M", date, &zone);
    assert_eq!(progress.get("alpha"), Some(&2));
    assert_eq!(progress.get("beta"), Some(&3));
}

#[test]
fn a_skipped_daily_session_stays_pending_and_does_not_block_later_ones() {
    use crate::config::Config;
    use crate::daily::{self, BotDay, DayPlan, PlanFile, Zone};
    use crate::scheduler::{daemon_with, DaemonOptions};

    let t = TempDir::new("itest-daily-skip");
    // alpha is never installed (its repo has no releases): its session is skipped, not lost.
    let mut cfg = Config::parse(
        r#"{"bots":[
            {"name":"alpha","repo":"o/alpha",
             "schedule":{"windows":["00:00-23:59"],"daily":{"levels":2,"sessions":1}}},
            {"name":"beta","repo":"o/beta","stall_timeout_secs":30,
             "schedule":{"windows":["00:00-23:59"],"daily":{"levels":2,"sessions":1}}}],
           "devices":[{"serial":"R58M"}]}"#,
    )
    .expect("cfg");
    cfg.data_dir = Some(t.path().join("data"));
    let m = Manager::new(
        cfg,
        Box::new(two_device_adb()),
        Box::new(daily_source(&["beta"])),
    );
    assert!(!m.sync(None), "alpha has no release");
    let now = daily::now();
    let zone = NoonZone::new(now);
    let end = now + 3_600_000;
    let plan = PlanFile {
        version: 1,
        days: vec![DayPlan {
            device: "R58M".into(),
            date: zone
                .local(now)
                .expect("local")
                .date()
                .format("%Y-%m-%d")
                .to_string(),
            bots: ["alpha", "beta"]
                .iter()
                .map(|b| BotDay {
                    bot: b.to_string(),
                    target: Some(2),
                    min_gap_minutes: 20,
                    skip: None,
                })
                .collect(),
            sessions: vec![
                session(1, "alpha", now - 2000, end, 2),
                session(2, "beta", now - 1000, end, 2),
            ],
            next_id: 3,
        }],
        rest: Vec::new(),
    };
    let plan_path = daily::plan_path(&m.data_dir);
    daily::save(&plan_path, &plan).expect("save plan");

    let stop = Arc::new(AtomicBool::new(false));
    let mut opts = DaemonOptions::new(Duration::from_millis(50));
    opts.zone = Box::new(NoonZone::new(now));
    std::thread::scope(|s| {
        let handle = s.spawn(|| daemon_with(&m, &stop, opts));
        wait_for("beta's run", 60, || {
            m.collector.all_records().into_iter().next()
        });
        std::thread::sleep(Duration::from_millis(500));
        stop.store(true, Ordering::SeqCst);
        handle.join().expect("daemon thread");
    });
    let history = m.collector.all_records();
    assert_eq!(history.len(), 1, "{history:?}");
    assert_eq!(
        (history[0].bot.as_str(), max_levels_of(&history[0])),
        ("beta", 2)
    );
    let day = daily::load(&plan_path).expect("plan").days.remove(0);
    let alpha = day.sessions.iter().find(|x| x.id == 1).expect("alpha");
    assert!(
        alpha.pending(),
        "retried later, missed at window close: {alpha:?}"
    );
}

#[test]
fn daemon_reloads_config_edits_and_rejects_invalid_ones() {
    use crate::config::{set_daily_enabled, Config};
    use crate::daily::{self, Reason};
    use crate::scheduler::{daemon_with, DaemonOptions};
    use std::sync::atomic::AtomicI64;

    let t = TempDir::new("itest-reload");
    let cfg_path = t.path().join("manager.json");
    let valid = r#"{"bots":[{"name":"alpha","repo":"o/alpha","stall_timeout_secs":30,
        "schedule":{"windows":["00:00-23:59"],"daily":{"levels":2,"sessions":1}}}],
        "devices":[{"serial":"R58M"}]}"#;
    // Retries: on Windows a rename fails while the daemon has the file open for a read.
    let write_cfg = |text: &str| {
        wait_for("config write", 10, || {
            crate::util::write_atomic(&cfg_path, text.as_bytes()).ok()
        })
    };
    let set_daily = |on: bool| {
        wait_for("schedule switch", 10, || {
            set_daily_enabled(&cfg_path, "alpha", on).ok()
        })
    };
    write_cfg(valid);
    let cfg = Config::load(&cfg_path).expect("cfg");
    let m = Manager::new(
        cfg,
        Box::new(two_device_adb()),
        Box::new(daily_source(&["alpha"])),
    );
    assert!(m.sync(None));
    let plan_path = daily::plan_path(&m.data_dir);
    assert_eq!(plan_path, t.path().join("data").join(daily::PLAN_FILE));

    let base = daily::now();
    let clock = Arc::new(AtomicI64::new(base));
    let stop = Arc::new(AtomicBool::new(false));
    let mut opts = DaemonOptions::new(Duration::from_millis(50));
    opts.config_path = Some(cfg_path.clone());
    opts.reload_every = Duration::from_millis(100);
    opts.zone = Box::new(NoonZone::new(base));
    opts.seed = Some(11);
    let c = clock.clone();
    opts.clock = Box::new(move || c.load(Ordering::SeqCst));
    let status = opts.status.clone();
    let alpha_day = || {
        let p = daily::load(&plan_path).ok()?;
        p.days.into_iter().find(|d| d.device == "R58M")
    };

    std::thread::scope(|s| {
        let handle = s.spawn(|| daemon_with(&m, &stop, opts));

        // Planned at start: one pending session later today (the clock stands still).
        let day = wait_for("first plan", 30, || {
            alpha_day().filter(|d| d.sessions.iter().any(|x| x.pending()))
        });
        assert_eq!(day.sessions.len(), 1);
        assert!(day.sessions[0].start_ms > base, "{day:?}");

        // schedule off: picked up without a restart.
        set_daily(false);
        wait_for("daily off applied", 30, || {
            let d = alpha_day()?;
            (d.bot("alpha")?.skip == Some(Reason::Disabled)
                && d.sessions[0].dropped == Some(Reason::Disabled))
            .then_some(())
        });
        assert!(status.reloads.load(Ordering::SeqCst) >= 1);
        let off_text = fs::read_to_string(&cfg_path).expect("read");

        // Broken JSON, then a config that fails validation (and would switch daily on):
        // both rejected, the daemon keeps running with daily off.
        write_cfg("{ broken");
        wait_for("bad JSON rejected", 30, || {
            (status.rejected.load(Ordering::SeqCst) >= 1).then_some(())
        });
        write_cfg(
            &off_text
                .replace("\"enabled\": false", "\"enabled\": true")
                .replace("\"levels\": 2", "\"levels\": [9, 3]"),
        );
        wait_for("invalid config rejected", 30, || {
            let e = status.last_error.lock().ok()?.clone()?;
            (status.rejected.load(Ordering::SeqCst) >= 2 && e.contains("min 9 is above max 3"))
                .then_some(())
        });
        std::thread::sleep(Duration::from_millis(400));
        let d = alpha_day().expect("plan");
        assert_eq!(d.bot("alpha").and_then(|b| b.skip), Some(Reason::Disabled));
        assert!(!d.sessions.iter().any(|x| x.pending()));

        // Restore the valid file, then schedule on: re-planned mid-day.
        write_cfg(&off_text);
        set_daily(true);
        let session = wait_for("daily on applied", 30, || {
            let d = alpha_day()?;
            let pending = d.sessions.iter().find(|x| x.pending())?.clone();
            (d.bot("alpha")?.skip.is_none()).then_some(pending)
        });
        assert_eq!(session.share, 2);
        assert!(status.last_error.lock().expect("lock").is_none());
        assert!(m.collector.all_records().is_empty(), "nothing ran yet");

        // Its start time comes: it runs with the session's --max-levels.
        clock.store(session.start_ms, Ordering::SeqCst);
        let rec = wait_for("the session's run", 60, || {
            m.collector.all_records().into_iter().next()
        });
        assert_eq!((rec.bot.as_str(), max_levels_of(&rec)), ("alpha", 2));
        wait_for("session marked started", 30, || {
            let d = alpha_day()?;
            d.sessions
                .iter()
                .any(|x| x.id == session.id && x.started_ms == Some(session.start_ms))
                .then_some(())
        });
        stop.store(true, Ordering::SeqCst);
        handle.join().expect("daemon thread");
    });
}

// ---------------------------------------------------------------------------------------------
// Phase 7c: wake, lock check, restore, battery and in-use checks, PC idle-sleep block.

const BATTERY_OK: &str = "Current Battery Service state:\n  AC powered: false\n  \
    USB powered: false\n  Wireless powered: false\n  Dock powered: false\n  status: 3\n  \
    level: 80\n  scale: 100\n";
const BATTERY_LOW: &str = "Current Battery Service state:\n  AC powered: false\n  \
    USB powered: false\n  Wireless powered: false\n  Dock powered: false\n  status: 3\n  \
    level: 12\n  scale: 100\n";
const BATTERY_LOW_USB: &str = "Current Battery Service state:\n  AC powered: false\n  \
    USB powered: true\n  Wireless powered: false\n  status: 2\n  level: 12\n  scale: 100\n";
/// Android 11-style screen off.
const POWER_OFF: &str = "Power Manager State:\n  mWakefulness=Asleep\n  \
    mWakefulnessChanging=false\nDisplay Power: state=OFF\n";
/// Android 15-style screen on.
const POWER_ON: &str = "Power Manager State:\n  mWakefulness=Awake\n  \
    mWakefulnessChanging=false\nPowerGroup 0:\n  mWakefulness=Awake\nDisplay Power: state=ON\n";
/// Android 11-style keyguard gone.
const POLICY_OPEN_A11: &str = "WINDOW MANAGER POLICY STATE (dumpsys window policy)\n    \
    mShowingLockscreen=false mShowingDream=false mDreamingLockscreen=false\n    \
    isStatusBarKeyguard=false\n";
/// Android 15-style keyguard gone (KeyguardServiceDelegate / KeyguardStateMonitor).
const POLICY_OPEN_A15: &str = "WINDOW MANAGER POLICY STATE (dumpsys window policy)\n  \
    KeyguardServiceDelegate\n    showing=false\n    occluded=false\n    secure=false\n    \
    KeyguardStateMonitor\n      mIsShowing=false\n      mSimSecure=false\n";
/// Android 15-style secure (PIN) keyguard still up after `wm dismiss-keyguard`.
const POLICY_LOCKED_A15: &str = "WINDOW MANAGER POLICY STATE (dumpsys window policy)\n  \
    KeyguardServiceDelegate\n    showing=true\n    occluded=false\n    secure=true\n    \
    KeyguardStateMonitor\n      mIsShowing=true\n      mSimSecure=false\n";
const LAUNCHER_IN_FRONT: &str = "ACTIVITY MANAGER ACTIVITIES (dumpsys activity activities)\n  \
    topResumedActivity=ActivityRecord{1d7b u0 com.motorola.launcher3/com.android.launcher3.uioverrides.QuickstepLauncher t5}\n";
const CHROME_IN_FRONT: &str = "ACTIVITY MANAGER ACTIVITIES (dumpsys activity activities)\n  \
    ResumedActivity: ActivityRecord{2c5b u0 com.android.chrome/org.chromium.chrome.browser.ChromeTabbedActivity t15}\n  \
    topResumedActivity=ActivityRecord{2c5b u0 com.android.chrome/org.chromium.chrome.browser.ChromeTabbedActivity t15}\n";

/// One phone (R58M) answering `scenario` first; wake and restore commands succeed.
fn phone_adb(scenario: &[(&str, &str)]) -> Arc<FakeAdb> {
    let mut rules: Vec<(&str, i32, &str)> = scenario.iter().map(|(k, o)| (*k, 0, *o)).collect();
    rules.extend([
        (
            "devices -l",
            0,
            "List of devices attached\nR58M device model:Phone\n",
        ),
        ("shell id -u", 0, "0\n"),
        ("shell dumpsys package", 0, "versionCode=300871\n"),
        (
            "shell settings get global stay_on_while_plugged_in",
            0,
            "0\n",
        ),
        ("shell input keyevent", 0, ""),
        ("shell wm dismiss-keyguard", 0, ""),
        ("shell svc power stayon", 0, ""),
    ]);
    Arc::new(FakeAdb::new(&rules))
}

/// A manager with one daily bot `alpha` (2 levels, min_battery 30, defer_if_in_use) on R58M
/// and one session due now in today's plan.
fn daily_phone(t: &TempDir, adb: Arc<FakeAdb>, now: i64) -> Manager {
    use crate::config::Config;
    use crate::daily::{self, BotDay, DayPlan, PlanFile, Zone};
    let mut cfg = Config::parse(
        r#"{"bots":[{"name":"alpha","repo":"o/alpha","stall_timeout_secs":30,
            "schedule":{"windows":["00:00-23:59"],"daily":{"levels":2,"sessions":1,
                "min_battery":30,"defer_if_in_use":true}}}],
           "devices":[{"serial":"R58M"}]}"#,
    )
    .expect("cfg");
    cfg.data_dir = Some(t.path().join("data"));
    let m = Manager::new(cfg, Box::new(adb), Box::new(daily_source(&["alpha"])));
    assert!(m.sync(None));
    let zone = NoonZone::new(now);
    let plan = PlanFile {
        version: 1,
        days: vec![DayPlan {
            device: "R58M".into(),
            date: zone
                .local(now)
                .expect("local")
                .date()
                .format("%Y-%m-%d")
                .to_string(),
            bots: vec![BotDay {
                bot: "alpha".into(),
                target: Some(2),
                min_gap_minutes: 20,
                skip: None,
            }],
            sessions: vec![session(1, "alpha", now - 1000, now + 3_600_000, 2)],
            next_id: 2,
        }],
        rest: Vec::new(),
    };
    daily::save(&daily::plan_path(&m.data_dir), &plan).expect("save plan");
    m
}

/// Runs the daemon (clock fixed at `now`, no wake settle, fake PC power) until `until` holds.
fn run_daily_daemon<T>(
    m: &Manager,
    now: i64,
    exec: &crate::power::fake::FakeExecState,
    what: &str,
    mut until: impl FnMut() -> Option<T>,
) -> T {
    use crate::scheduler::{daemon_with, DaemonOptions};
    let stop = Arc::new(AtomicBool::new(false));
    let mut opts = DaemonOptions::new(Duration::from_millis(50));
    opts.zone = Box::new(NoonZone::new(now));
    opts.clock = Box::new(move || now);
    opts.seed = Some(5);
    opts.wake_settle = Duration::ZERO;
    opts.exec_state = Box::new(exec.clone());
    std::thread::scope(|s| {
        let handle = s.spawn(|| daemon_with(m, &stop, opts));
        let out = wait_for(what, 60, &mut until);
        // A few more passes: nothing else may happen.
        std::thread::sleep(Duration::from_millis(400));
        stop.store(true, Ordering::SeqCst);
        handle.join().expect("daemon thread");
        out
    })
}

fn day_session(m: &Manager) -> Option<crate::daily::Session> {
    let p = crate::daily::load(&crate::daily::plan_path(&m.data_dir)).ok()?;
    p.days.first()?.sessions.first().cloned()
}

/// Index of the first adb call containing `needle` (panics when missing).
fn pos(calls: &[String], needle: &str) -> usize {
    calls
        .iter()
        .position(|c| c.contains(needle))
        .unwrap_or_else(|| panic!("no `{needle}` in {calls:#?}"))
}

fn count(calls: &[String], needle: &str) -> usize {
    calls.iter().filter(|c| c.contains(needle)).count()
}

#[test]
fn daily_session_wakes_a_sleeping_phone_runs_and_puts_it_back_to_sleep() {
    use crate::power::{fake::FakeExecState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
    let t = TempDir::new("itest-wake-off");
    let now = crate::daily::now();
    let adb = phone_adb(&[
        ("dumpsys battery", BATTERY_OK),
        ("dumpsys power", POWER_OFF),
        ("dumpsys window policy", POLICY_OPEN_A11),
    ]);
    let m = daily_phone(&t, adb.clone(), now);
    let exec = FakeExecState::default();
    let rec = run_daily_daemon(&m, now, &exec, "the session ran and was restored", || {
        let calls = adb.calls();
        let rec = m.collector.all_records().into_iter().next()?;
        calls
            .iter()
            .any(|c| c.contains("KEYCODE_SLEEP"))
            .then_some(rec)
    });
    assert_eq!(
        (rec.outcome.as_str(), max_levels_of(&rec), rec.levels_done),
        ("ok", 2, 2)
    );
    let calls = adb.calls();
    let order = [
        pos(&calls, "dumpsys battery"),
        pos(&calls, "dumpsys power"),
        pos(&calls, "settings get global stay_on_while_plugged_in"),
        pos(&calls, "-s R58M shell input keyevent KEYCODE_WAKEUP"),
        pos(&calls, "-s R58M shell wm dismiss-keyguard"),
        pos(&calls, "-s R58M shell svc power stayon usb"),
        pos(&calls, "dumpsys window policy"),
        pos(&calls, "-s R58M shell svc power stayon false"),
        pos(&calls, "-s R58M shell input keyevent KEYCODE_SLEEP"),
    ];
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "{order:?} {calls:#?}"
    );
    assert_eq!(count(&calls, "dismiss-keyguard"), 1, "unlocked at once");
    assert_eq!(
        count(&calls, "dumpsys activity"),
        0,
        "screen off: nobody uses it"
    );
    assert_eq!(count(&calls, "KEYCODE_SLEEP"), 1);
    let s = day_session(&m).expect("session");
    assert!(
        s.started_ms.is_some() && s.dropped.is_none() && s.note.is_none(),
        "{s:?}"
    );
    // The PC was kept awake while the window was open and released when the daemon stopped.
    assert_eq!(
        exec.calls(),
        vec![ES_CONTINUOUS | ES_SYSTEM_REQUIRED, ES_CONTINUOUS]
    );
}

#[test]
fn daily_session_on_an_idle_phone_with_the_screen_on_never_sleeps_it() {
    let t = TempDir::new("itest-wake-on");
    let now = crate::daily::now();
    // Low battery, but charging: runs normally.
    let adb = phone_adb(&[
        ("dumpsys battery", BATTERY_LOW_USB),
        ("dumpsys power", POWER_ON),
        ("dumpsys activity activities", LAUNCHER_IN_FRONT),
        ("dumpsys window policy", POLICY_OPEN_A15),
    ]);
    let m = daily_phone(&t, adb.clone(), now);
    let exec = crate::power::fake::FakeExecState::default();
    let rec = run_daily_daemon(&m, now, &exec, "the session ran and was restored", || {
        let rec = m.collector.all_records().into_iter().next()?;
        adb.calls()
            .iter()
            .any(|c| c.contains("svc power stayon false"))
            .then_some(rec)
    });
    assert_eq!((rec.outcome.as_str(), max_levels_of(&rec)), ("ok", 2));
    let calls = adb.calls();
    assert!(pos(&calls, "dumpsys activity activities") < pos(&calls, "KEYCODE_WAKEUP"));
    assert!(pos(&calls, "svc power stayon usb") < pos(&calls, "svc power stayon false"));
    assert_eq!(count(&calls, "KEYCODE_SLEEP"), 0, "{calls:#?}");
}

#[test]
fn locked_phone_gives_a_neutral_device_locked_record_and_is_restored() {
    use crate::daily::Reason;
    use crate::store::Health;
    let t = TempDir::new("itest-locked");
    let now = crate::daily::now();
    let adb = phone_adb(&[
        ("dumpsys battery", BATTERY_OK),
        ("dumpsys power", POWER_OFF),
        ("dumpsys window policy", POLICY_LOCKED_A15),
    ]);
    let m = daily_phone(&t, adb.clone(), now);
    let exec = crate::power::fake::FakeExecState::default();
    let s = run_daily_daemon(&m, now, &exec, "device_locked on the plan", || {
        day_session(&m).filter(|s| s.dropped == Some(Reason::DeviceLocked))
    });
    assert!(s.started_ms.is_some());
    assert_eq!(
        s.note.as_ref().map(|n| n.reason.as_str()),
        Some("device_locked")
    );

    let history = m.collector.all_records();
    assert_eq!(history.len(), 1, "{history:?}");
    let rec = &history[0];
    assert_eq!(
        (
            rec.outcome.as_str(),
            rec.levels_done,
            rec.needs_triage,
            rec.exit_code
        ),
        ("device_locked", 0, false, None)
    );
    assert!(rec.triage_reasons.is_empty() && rec.collected_dir.is_none());
    // The bot never started: no run folder, no stderr.
    assert!(!std::path::Path::new(&rec.run_dir).exists());

    let calls = adb.calls();
    assert_eq!(
        count(&calls, "wm dismiss-keyguard"),
        2,
        "asked twice, then gave up"
    );
    assert!(pos(&calls, "svc power stayon usb") < pos(&calls, "svc power stayon false"));
    assert!(pos(&calls, "svc power stayon false") < pos(&calls, "KEYCODE_SLEEP"));
    // Neutral for the health gate: the new version is neither promoted nor failed.
    let health = m.store.load_state("alpha").channels["stable"]
        .health
        .clone();
    assert!(
        matches!(
            health,
            Health::Pending {
                consecutive_ok: 0,
                consecutive_fail: 0,
                ..
            }
        ),
        "{health:?}"
    );
}

#[test]
fn low_battery_skips_the_session_without_waking_the_phone() {
    use crate::daily::Reason;
    let t = TempDir::new("itest-low-battery");
    let now = crate::daily::now();
    let adb = phone_adb(&[
        ("dumpsys battery", BATTERY_LOW),
        ("dumpsys power", POWER_OFF),
        ("dumpsys window policy", POLICY_OPEN_A11),
    ]);
    let m = daily_phone(&t, adb.clone(), now);
    let exec = crate::power::fake::FakeExecState::default();
    let s = run_daily_daemon(&m, now, &exec, "low_battery note", || {
        day_session(&m).filter(|s| s.note.is_some())
    });
    assert!(s.pending(), "retried later, missed at window close: {s:?}");
    let note = s.note.expect("note");
    assert_eq!(note.reason, Reason::LowBattery);
    assert!(note.detail.contains("12%"), "{}", note.detail);
    assert!(m.collector.all_records().is_empty());
    let calls = adb.calls();
    assert_eq!(count(&calls, "dumpsys battery"), 1, "no tight retry loop");
    for never in [
        "KEYCODE_WAKEUP",
        "dismiss-keyguard",
        "svc power",
        "KEYCODE_SLEEP",
    ] {
        assert_eq!(count(&calls, never), 0, "{never}: {calls:#?}");
    }
}

#[test]
fn a_phone_in_use_defers_the_session_10_to_15_minutes() {
    use crate::daily::Reason;
    let t = TempDir::new("itest-in-use");
    let now = crate::daily::now();
    let adb = phone_adb(&[
        ("dumpsys battery", BATTERY_OK),
        ("dumpsys power", POWER_ON),
        ("dumpsys activity activities", CHROME_IN_FRONT),
        ("dumpsys window policy", POLICY_OPEN_A15),
    ]);
    let m = daily_phone(&t, adb.clone(), now);
    let exec = crate::power::fake::FakeExecState::default();
    let s = run_daily_daemon(&m, now, &exec, "in_use deferral", || {
        day_session(&m).filter(|s| s.note.is_some())
    });
    assert!(s.pending(), "{s:?}");
    let delay = s.start_ms - now;
    assert!(
        (10 * 60_000..=15 * 60_000).contains(&delay),
        "deferred {delay} ms"
    );
    let note = s.note.expect("note");
    assert_eq!((note.reason, note.count), (Reason::InUse, 1));
    assert!(
        note.detail.contains("com.android.chrome"),
        "{}",
        note.detail
    );
    assert!(m.collector.all_records().is_empty());
    let calls = adb.calls();
    for never in ["KEYCODE_WAKEUP", "svc power", "KEYCODE_SLEEP"] {
        assert_eq!(count(&calls, never), 0, "{never}: {calls:#?}");
    }
}

#[test]
fn the_pc_may_sleep_while_no_daily_window_is_open() {
    use crate::config::Config;
    use crate::scheduler::{daemon_with, DaemonOptions};
    let t = TempDir::new("itest-pc-sleep");
    let now = crate::daily::now();
    // Local time is about noon (NoonZone): the window is closed.
    let mut cfg = Config::parse(
        r#"{"bots":[{"name":"alpha","repo":"o/alpha",
            "schedule":{"windows":["01:00-02:00"],"daily":{"levels":2,"sessions":1}}}],
           "devices":[{"serial":"R58M"}]}"#,
    )
    .expect("cfg");
    cfg.data_dir = Some(t.path().join("data"));
    let m = Manager::new(
        cfg,
        Box::new(phone_adb(&[])),
        Box::new(daily_source(&["alpha"])),
    );
    let exec = crate::power::fake::FakeExecState::default();
    let stop = Arc::new(AtomicBool::new(false));
    let mut opts = DaemonOptions::new(Duration::from_millis(50));
    opts.zone = Box::new(NoonZone::new(now));
    opts.clock = Box::new(move || now);
    opts.exec_state = Box::new(exec.clone());
    std::thread::scope(|s| {
        let handle = s.spawn(|| daemon_with(&m, &stop, opts));
        std::thread::sleep(Duration::from_millis(600));
        stop.store(true, Ordering::SeqCst);
        handle.join().expect("daemon thread");
    });
    assert!(exec.calls().is_empty(), "{:?}", exec.calls());
}

// ---------------------------------------------------------------------------------------------
// Phase 7d: the local web dashboard against a running daemon.

#[test]
fn dashboard_timeline_pause_run_now_and_skip_today_against_the_daemon() {
    use crate::config::{Config, Weekday};
    use crate::daily::{self, BotDay, DayPlan, PlanFile, Reason, SessionNote, Zone};
    use crate::dashboard::testclient::{page, raw};
    use crate::dashboard::DashboardLaunch;
    use crate::scheduler::{daemon_with, DaemonOptions};
    use chrono::Datelike;
    use serde_json::{json, Value};

    let t = TempDir::new("itest-dashboard");
    let cfg_path = t.path().join("manager.json");
    let now = daily::now();
    let zone = NoonZone::new(now);
    let today = zone.local(now).expect("local").date();
    let today_s = today.format("%Y-%m-%d").to_string();
    let other_day = serde_json::to_value(Weekday::from_chrono(today.weekday().succ()))
        .expect("day")
        .as_str()
        .expect("day name")
        .to_string();
    // alpha: the daily bot under test (a manual run plays its max_levels 1). beta rests every
    // day, gamma skips today, delta does not run today.
    let text = format!(
        r#"{{"bots":[
            {{"name":"alpha","repo":"o/alpha","max_levels":1,"stall_timeout_secs":30,
             "schedule":{{"windows":["00:00-23:59"],"daily":{{"levels":4,"sessions":3}}}}}},
            {{"name":"beta","repo":"o/beta","schedule":{{"windows":["00:00-23:59"],
             "daily":{{"levels":2,"sessions":1,"rest_days_per_week":7}}}}}},
            {{"name":"gamma","repo":"o/gamma","schedule":{{"windows":["00:00-23:59"],
             "daily":{{"levels":2,"sessions":1,"skip_dates":["{today_s}"]}}}}}},
            {{"name":"delta","repo":"o/delta","schedule":{{"windows":["00:00-23:59"],
             "daily":{{"levels":2,"sessions":1,"days":["{other_day}"]}}}}}}],
           "devices":[{{"serial":"R58M"}}]}}"#
    );
    fs::write(&cfg_path, &text).expect("write cfg");
    let cfg = Config::load(&cfg_path).expect("cfg");
    let adb = phone_adb(&[
        ("dumpsys battery", BATTERY_OK),
        ("dumpsys power", POWER_OFF),
        ("dumpsys window policy", POLICY_OPEN_A11),
    ]);
    let m = Manager::new(
        cfg,
        Box::new(adb.clone()),
        Box::new(daily_source(&["alpha", "beta", "gamma", "delta"])),
    );
    assert!(m.sync(None));

    // alpha's plan: one session played, one stopped by a lock screen, one due now and one
    // later today that a low battery already put off once.
    let end = now + 3_600_000;
    let mut s1 = session(1, "alpha", now - 600_000, end, 1);
    s1.started_ms = Some(now - 600_000);
    let mut s2 = session(2, "alpha", now - 300_000, end, 1);
    s2.started_ms = Some(now - 300_000);
    s2.dropped = Some(Reason::DeviceLocked);
    s2.note = Some(SessionNote {
        reason: Reason::DeviceLocked,
        at_ms: now - 290_000,
        detail: "secure lock screen after waking".into(),
        count: 1,
    });
    let s4 = session(4, "alpha", now - 1000, end, 1);
    let mut s3 = session(3, "alpha", now + 1_800_000, end, 1);
    s3.note = Some(SessionNote {
        reason: Reason::LowBattery,
        at_ms: now - 60_000,
        detail: "battery 12%".into(),
        count: 1,
    });
    let plan = PlanFile {
        version: 1,
        days: vec![DayPlan {
            device: "R58M".into(),
            date: today_s.clone(),
            bots: vec![BotDay {
                bot: "alpha".into(),
                target: Some(4),
                min_gap_minutes: 20,
                skip: None,
            }],
            sessions: vec![s1, s2, s4, s3],
            next_id: 5,
        }],
        rest: Vec::new(),
    };
    let plan_path = daily::plan_path(&m.data_dir);
    daily::save(&plan_path, &plan).expect("save plan");

    let launch = DashboardLaunch::new(0);
    // Start paused so the due session cannot slip out before the first check.
    launch.shared.paused.store(true, Ordering::SeqCst);
    let bound = launch.bound.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let mut opts = DaemonOptions::new(Duration::from_millis(50));
    opts.config_path = Some(cfg_path.clone());
    // Manual edits would wait an hour: only the dashboard's reload request can apply them.
    opts.reload_every = Duration::from_secs(3600);
    opts.zone = Box::new(NoonZone::new(now));
    opts.clock = Box::new(move || now);
    opts.seed = Some(3);
    opts.wake_settle = Duration::ZERO;
    opts.exec_state = Box::new(crate::power::fake::FakeExecState::default());
    opts.dashboard = Some(launch);
    let status = opts.status.clone();

    std::thread::scope(|s| {
        let handle = s.spawn(|| daemon_with(&m, &stop, opts));
        let b = wait_for("dashboard bound", 30, || bound.lock().ok()?.clone());
        let (port, token) = (b.port, b.token.as_str());
        assert_ne!(port, 0);
        let state = || page(port, token, "GET", "/api/state", "").json();
        let post = |path: &str, body: &str| page(port, token, "POST", path, body);
        let r = raw(
            port,
            &format!("GET /api/state HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n"),
        );
        assert_eq!(r.status, 403, "DNS-rebinding style Host refused");

        // The timeline matches daily_plan.json, skip reasons included.
        let st = wait_for("all four bots on the timeline", 30, || {
            let st = state();
            (st["devices"][0]["timeline"]["bots"].as_array()?.len() == 4).then_some(st)
        });
        assert_eq!(st["paused"], true);
        assert_eq!(st["daemon"]["today"], today_s.as_str());
        let phone = &st["devices"][0];
        assert_eq!(
            (phone["serial"].clone(), phone["online"].clone()),
            (json!("R58M"), json!(true))
        );
        let tl = &phone["timeline"];
        let file = daily::load(&plan_path).expect("plan").days.remove(0);
        let sessions = tl["sessions"].as_array().expect("sessions");
        assert_eq!(sessions.len(), file.sessions.len());
        for (j, f) in sessions.iter().zip(&file.sessions) {
            assert_eq!(j["id"], f.id);
            assert_eq!(j["bot"], f.bot.as_str());
            assert_eq!(j["start_ms"], f.start_ms);
            assert_eq!(j["share"], f.share);
            assert_eq!(j["dropped_reason"], json!(f.dropped.map(Reason::as_str)));
            assert_eq!(
                j["note"]["reason"],
                json!(f.note.as_ref().map(|n| n.reason.as_str()))
            );
        }
        let status_of = |st: &Value, id: u64| {
            st["devices"][0]["timeline"]["sessions"]
                .as_array()
                .and_then(|a| a.iter().find(|x| x["id"] == id).cloned())
                .unwrap_or(Value::Null)
        };
        assert_eq!(status_of(&st, 1)["status"], "started");
        assert_eq!(status_of(&st, 2)["dropped_reason"], "device_locked");
        assert_eq!(status_of(&st, 3)["note"]["reason"], "low_battery");
        assert_eq!(status_of(&st, 4)["status"], "pending");
        assert_eq!(status_of(&st, 4)["max_levels"], 3, "share 1 + 2 carried");
        let skip_of = |st: &Value, bot: &str| {
            st["devices"][0]["timeline"]["bots"]
                .as_array()
                .and_then(|a| a.iter().find(|x| x["bot"] == bot).cloned())
                .map(|b| b["skip"].clone())
                .unwrap_or(Value::Null)
        };
        assert_eq!(skip_of(&st, "alpha"), Value::Null);
        assert_eq!(skip_of(&st, "beta"), "rest_day");
        assert_eq!(skip_of(&st, "gamma"), "skipped_date");
        assert_eq!(skip_of(&st, "delta"), "not_scheduled");
        for d in &file.bots {
            assert_eq!(
                skip_of(&st, &d.bot),
                json!(d.skip.map(Reason::as_str)),
                "{d:?}"
            );
        }

        // Pause all: the due session waits.
        std::thread::sleep(Duration::from_millis(600));
        assert!(m.collector.all_records().is_empty());
        assert_eq!(count(&adb.calls(), "KEYCODE_WAKEUP"), 0);
        let s4_file = daily::load(&plan_path).expect("plan").days[0]
            .sessions
            .iter()
            .find(|x| x.id == 4)
            .cloned()
            .expect("s4");
        assert!(s4_file.pending(), "{s4_file:?}");

        // Resume: it runs with its --max-levels.
        let r = post("/api/pause", r#"{"paused":false}"#);
        assert_eq!((r.status, r.json()["paused"].clone()), (200, json!(false)));
        let rec = wait_for("the due session's run", 60, || {
            m.collector.all_records().into_iter().next()
        });
        assert_eq!(
            (rec.bot.as_str(), max_levels_of(&rec), rec.levels_done),
            ("alpha", 3, 3)
        );
        let st = wait_for("progress on the dashboard", 30, || {
            let st = state();
            (st["bots"][0]["today"]["done"] == 3 && st["devices"][0]["busy"] == false).then_some(st)
        });
        assert_eq!(status_of(&st, 4)["status"], "started");
        assert_eq!(st["bots"][0]["today"]["target"], 4);
        assert_eq!(st["bots"][0]["next"]["session"], 3);
        assert_eq!(st["bots"][0]["next"]["max_levels"], 1);

        // Run now works while paused and counts toward the quota.
        assert_eq!(post("/api/pause", r#"{"paused":true}"#).status, 200);
        assert_eq!(
            post("/api/bots/alpha/run-now", r#"{"device":"NOPE"}"#).status,
            404
        );
        assert_eq!(post("/api/bots/nope/run-now", "{}").status, 404);
        let r = post("/api/bots/alpha/run-now", "{}");
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.json()["device"], "R58M");
        let manual = wait_for("the manual run", 60, || {
            m.collector.all_records().into_iter().nth(1)
        });
        assert_eq!(
            (
                manual.bot.as_str(),
                max_levels_of(&manual),
                manual.levels_done
            ),
            ("alpha", 1, 1)
        );
        let st = wait_for("quota met on the dashboard", 30, || {
            let st = state();
            (status_of(&st, 3)["dropped_reason"] == "quota_met").then_some(st)
        });
        assert_eq!(st["bots"][0]["today"], json!({"done": 4, "target": 4}));
        assert_eq!(st["bots"][0]["next"], Value::Null);
        let runs = st["devices"][0]["timeline"]["runs"]
            .as_array()
            .expect("runs")
            .len();
        assert_eq!(runs, 2);

        // Skip today: written to config.json and applied by the daemon at once.
        let r = post("/api/bots/alpha/skip-today", "");
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.json()["date"], today_s.as_str());
        let cfg = Config::load(&cfg_path).expect("valid config");
        assert_eq!(
            cfg.bot("alpha")
                .and_then(|b| b.schedule.daily.as_ref())
                .expect("daily")
                .skip_dates,
            vec![today_s.clone()]
        );
        let st = wait_for("skip today applied", 30, || {
            let st = state();
            (skip_of(&st, "alpha") == "skipped_date").then_some(st)
        });
        assert_eq!(st["bots"][0]["skip_dates"], json!([today_s]));
        assert!(status.reloads.load(Ordering::SeqCst) >= 1);
        // An invalid edit is refused without touching the file the daemon runs on.
        let before = fs::read(&cfg_path).expect("read");
        assert_eq!(
            post("/api/bots/alpha/settings", r#"{"levels":[40,20]}"#).status,
            400
        );
        assert_eq!(fs::read(&cfg_path).expect("read"), before);

        stop.store(true, Ordering::SeqCst);
        handle.join().expect("daemon thread");
    });
    assert_eq!(m.collector.all_records().len(), 2);
}

/// Minimal valid PNG header + IHDR chunk carrying exact `(w, h)` dimensions (enough for
/// `png_dimensions` and PNG signature checks in `IosWdaDevice`).
fn png_base64_for_dimensions(w: u32, h: u32) -> String {
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&w.to_be_bytes());
    png.extend_from_slice(&h.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in png.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Builds the template's `contract_bot` example once and returns its executable bytes.
fn build_contract_bot_exe() -> Vec<u8> {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../templates/rust-android-driver/Cargo.toml");
    let status = std::process::Command::new("cargo")
        .args([
            "build",
            "--quiet",
            "--manifest-path",
            &manifest.to_string_lossy(),
            "--example",
            "contract_bot",
        ])
        .status()
        .expect("run cargo build --example contract_bot");
    assert!(status.success(), "building contract_bot failed: {status}");
    let exe = manifest
        .parent()
        .expect("parent")
        .join("target/debug/examples/contract_bot.exe");
    fs::read(&exe).expect("read contract_bot.exe")
}

struct StubWda {
    port: u16,
    log: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

/// Starts a loopback stub WDA HTTP server with iPhone 16e geometry (1170x2532 px / 390x844 pt).
fn start_stub_wda_16e() -> StubWda {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub wda");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log_c = log.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    let png_b64 = png_base64_for_dimensions(1170, 2532);

    let handle = std::thread::spawn(move || {
        while !stop_c.load(Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            while let Ok(n) = stream.read(&mut tmp) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if header_end.is_none() {
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let hdr = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if buf.len() >= end + content_len {
                        break;
                    }
                }
            }
            let Some(end) = header_end else { continue };
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
            let first = head.lines().next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let body = String::from_utf8_lossy(&buf[end..end + content_len]).to_string();
            log_c
                .lock()
                .expect("lock")
                .push((method.clone(), path.clone(), body));

            let resp_body = match (method.as_str(), path.as_str()) {
                ("GET", "/status") => {
                    r#"{"value":{"ready":true,"state":"success"},"sessionId":null}"#.to_string()
                }
                ("POST", "/session") => {
                    r#"{"value":{"sessionId":"sid-16e","capabilities":{}}}"#.to_string()
                }
                ("GET", "/session/sid-16e/screenshot") | ("GET", "/screenshot") => {
                    format!(r#"{{"value":"{png_b64}","sessionId":"sid-16e"}}"#)
                }
                ("GET", "/session/sid-16e/window/size") => {
                    r#"{"value":{"width":390,"height":844},"sessionId":"sid-16e"}"#.to_string()
                }
                ("GET", "/wda/activeAppInfo") | ("GET", "/session/sid-16e/wda/activeAppInfo") => {
                    r#"{"value":{"bundleId":"com.example.game","pid":42},"sessionId":"sid-16e"}"#
                        .to_string()
                }
                ("POST", "/session/sid-16e/actions") => {
                    r#"{"value":null,"sessionId":"sid-16e"}"#.to_string()
                }
                ("DELETE", "/session/sid-16e") => r#"{"value":null,"sessionId":null}"#.to_string(),
                _ => r#"{"value":null}"#.to_string(),
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                resp_body.len(),
                resp_body
            );
            let _ = stream.write_all(resp.as_bytes());
        }
    });
    StubWda {
        port,
        log,
        stop,
        handle,
    }
}

fn publish_ios_release(src: &FakeSource, version: &str, published: &str, exe_bytes: &[u8]) {
    let exe = format!("contract-bot-{version}-windows-ios-x86_64.exe");
    let manifest = serde_json::json!({
        "schema": 1,
        "name": "contract-bot",
        "version": version,
        "protocol": 1,
        "minManagerVersion": "0.1.0",
        "root": "unused",
        "ios": {
            "bundleId": "com.example.game",
            "bundleVersions": ["412"]
        },
        "platforms": {
            "windows-ios": {
                "file": exe,
                "sha256": sha256_hex(exe_bytes),
                "size": exe_bytes.len(),
                "arch": "x86_64"
            }
        }
    });
    src.add(
        &format!("v{version}"),
        false,
        published,
        &[
            ("bot.json", serde_json::to_vec(&manifest).expect("json")),
            (&exe, exe_bytes.to_vec()),
        ],
    );
}

#[test]
fn ios_contract_bot_runs_end_to_end_against_stub_wda_16e() {
    use crate::config::{Channel, Config};
    use crate::ios::fake::{FakeHttp, FakeIosTool, FakeProvision};
    use crate::ios::{IosHost, Timing};
    use crate::store::Health;

    let udid = "00008140-001A2B3C4D5E6F70";
    let stub = start_stub_wda_16e();
    let wda_port = stub.port;
    let wda_log = stub.log;
    let stop = stub.stop;
    let handle = stub.handle;
    let exe_bytes = build_contract_bot_exe();

    let t = TempDir::new("itest-ios-e2e");
    let src = FakeSource::default();
    publish_ios_release(&src, "1.0.0", "2026-12-07T00:00:00Z", &exe_bytes);

    let cfg_json = format!(
        r#"{{
            "bots": [{{"name":"contract-bot","repo":"o/contract-bot","max_levels":1,"stall_timeout_secs":30}}],
            "ios": {{
                "enabled": true,
                "wda_port_range": [{wda_port}, {}],
                "tunnel_port_range": [61100, 61131],
                "wda_bundle_suffix": "AB12CD34EF"
            }}
        }}"#,
        wda_port + 5
    );
    let mut cfg = Config::parse(&cfg_json).expect("cfg");
    cfg.data_dir = Some(t.path().join("data"));

    let future = (chrono::Utc::now() + chrono::Duration::hours(120))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let prov_json = serde_json::json!([{
        "UUID": "p1",
        "ProvisionedDevices": [udid],
        "TeamIdentifier": ["AB12CD34EF"],
        "ExpirationDate": future,
        "Entitlements": {
            "application-identifier": "AB12CD34EF.com.facebook.WebDriverAgentRunner.xctrunner.AB12CD34EF"
        }
    }])
    .to_string();
    let fast = Timing {
        tunnel_ready: Duration::from_millis(200),
        wda_ready: Duration::from_millis(200),
        poll: Duration::from_millis(5),
    };
    let ios_host = IosHost::new(
        &cfg,
        Box::new(FakeIosTool::iphone(udid, "27.0.1")),
        Some(Box::new(FakeProvision::new(&prov_json))),
        Box::new(FakeHttp::healthy()),
    )
    .with_timing(fast);

    let mgr = Manager::new(
        cfg,
        Box::new(FakeAdb::new(&[("devices -l", 0, "")])),
        Box::new(src),
    )
    .with_ios(ios_host);
    assert!(mgr.sync(None));

    let cancel = Arc::new(AtomicBool::new(false));
    let results = run_once(&mgr, None, Some(udid), &cancel).expect("run_once ios");
    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();

    assert_eq!(results.len(), 1, "{results:?}");
    let PassResult::Ran(rec) = &results[0] else {
        panic!("expected Ran, got {:?}", results[0]);
    };
    assert_eq!(rec.outcome, "ok", "{rec:?}");
    assert_eq!(rec.levels_done, 1);
    assert!(
        rec.protocol_warnings.is_empty(),
        "{:?}",
        rec.protocol_warnings
    );

    // Check report.json written by contract_bot.
    let report: serde_json::Value = serde_json::from_slice(
        &fs::read(std::path::Path::new(&rec.run_dir).join("report.json")).expect("report.json"),
    )
    .expect("json");
    assert_eq!(report["platform"], "windows-ios");
    assert_eq!(report["transport"], format!("wda:{udid}"));
    assert_eq!(report["input_mode"], "wda");
    assert_eq!(report["root"], false);

    // Check WDA received iPhone 16e @3x scaled centre tap: (1170/2)/3 = 195, (2532/2)/3 = 422.
    let calls = wda_log.lock().expect("log").clone();
    assert!(calls.iter().any(|(m, p, _)| m == "GET" && p == "/status"));
    assert!(calls.iter().any(|(m, p, _)| m == "POST" && p == "/session"));
    assert!(calls
        .iter()
        .any(|(m, p, _)| m == "GET" && p == "/session/sid-16e/screenshot"));
    assert!(calls
        .iter()
        .any(|(m, p, _)| m == "GET" && p == "/session/sid-16e/window/size"));
    let action_body = calls
        .iter()
        .find(|(m, p, _)| m == "POST" && p == "/session/sid-16e/actions")
        .map(|(_, _, b)| b.clone())
        .expect("W3C actions request");
    let action_json: serde_json::Value = serde_json::from_str(&action_body).expect("actions json");
    let first_move = &action_json["actions"][0]["actions"][0];
    assert_eq!(first_move["x"], 195, "16e @3x scaled x: {action_body}");
    assert_eq!(first_move["y"], 422, "16e @3x scaled y: {action_body}");
    assert!(calls
        .iter()
        .any(|(m, p, _)| m == "DELETE" && p == "/session/sid-16e"));

    // Health gate promoted the windows-ios release to healthy.
    let st = mgr.store.load_state("contract-bot");
    assert_eq!(
        st.channels[Channel::Stable.as_str()].health,
        Health::Healthy
    );
}

#[test]
fn ios_signing_expiry_pauses_phone_and_opens_needs_human_only() {
    use crate::config::{Channel, Config};
    use crate::ios::fake::{FakeHttp, FakeIosTool, FakeProvision};
    use crate::ios::{IosHost, Timing};
    use crate::release::fake::FakeGitHub;
    use crate::store::Health;

    let udid = "00008140-001A2B3C4D5E6F70";
    let t = TempDir::new("itest-ios-expired");
    let src = FakeSource::default();
    publish_ios_release(&src, "1.0.0", "2026-12-07T00:00:00Z", b"fake-exe");

    let mut cfg = Config::parse(
        r#"{
            "bots": [{"name":"contract-bot","repo":"o/contract-bot","max_levels":1}],
            "fix_loop": {"enabled": true, "diagnostics_repo": "o/diag"},
            "ios": {"enabled": true, "wda_bundle_suffix": "AB12CD34EF"}
        }"#,
    )
    .expect("cfg");
    cfg.data_dir = Some(t.path().join("data"));

    let prov_json = serde_json::json!([{
        "UUID": "p-expired",
        "ProvisionedDevices": [udid],
        "TeamIdentifier": ["AB12CD34EF"],
        "ExpirationDate": "2020-01-01T00:00:00",
        "Entitlements": {
            "application-identifier": "AB12CD34EF.com.facebook.WebDriverAgentRunner.xctrunner.AB12CD34EF"
        }
    }])
    .to_string();
    let fast = Timing {
        tunnel_ready: Duration::from_millis(200),
        wda_ready: Duration::from_millis(200),
        poll: Duration::from_millis(5),
    };
    let ios_host = IosHost::new(
        &cfg,
        Box::new(FakeIosTool::iphone(udid, "27.0.1")),
        Some(Box::new(FakeProvision::new(&prov_json))),
        Box::new(FakeHttp::healthy()),
    )
    .with_timing(fast);

    let gh = Arc::new(FakeGitHub::new());
    let mgr = Manager::new(
        cfg,
        Box::new(FakeAdb::new(&[("devices -l", 0, "")])),
        Box::new(src),
    )
    .with_ios(ios_host)
    .with_github(
        Box::new(gh.clone()),
        vec!["ghp_secret_token_1234567890".into()],
    );
    assert!(mgr.sync(None));

    let cancel = Arc::new(AtomicBool::new(false));
    let first = run_once(&mgr, None, Some(udid), &cancel).expect("first pass");
    assert!(
        matches!(&first[0], PassResult::Skipped { reason, .. } if reason.contains("expired")),
        "{first:?}"
    );
    assert!(mgr.ios.as_ref().expect("ios").pauses.get(udid).is_some());

    // Exactly one `needs-human` issue, NEVER `bot-failure`.
    {
        let issues = gh.issues.lock().expect("gh");
        assert_eq!(issues.len(), 1, "{:?}", *issues);
        assert_eq!(issues[0].labels, vec!["needs-human".to_string()]);
        assert!(!issues[0].labels.contains(&"bot-failure".to_string()));
        assert!(issues[0].issue.body.as_deref().unwrap_or("").contains(udid));
    }

    // Health gate stayed Pending with 0 failures (neutral `device` outcome, no rollback/quarantine).
    let ch = &mgr.store.load_state("contract-bot").channels[Channel::Stable.as_str()];
    assert!(
        matches!(
            ch.health,
            Health::Pending {
                consecutive_ok: 0,
                consecutive_fail: 0,
                ..
            }
        ),
        "{:?}",
        ch.health
    );
    assert!(ch.quarantined.is_empty());

    // Second pass while still expired does not open a duplicate issue.
    let second = run_once(&mgr, None, Some(udid), &cancel).expect("second pass");
    assert!(matches!(&second[0], PassResult::Skipped { .. }));
    assert_eq!(gh.issues.lock().expect("gh").len(), 1);
}
