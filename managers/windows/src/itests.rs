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
