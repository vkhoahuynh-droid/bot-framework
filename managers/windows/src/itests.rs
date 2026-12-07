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
    let exe = "fakebot-1.0.0-windows-x86_64.cmd";
    let jar = b"jar".to_vec();
    let manifest = serde_json::json!({
        "schema": 1, "name": "fakebot", "version": "1.0.0", "protocol": 1,
        "minManagerVersion": "0.1.0", "package": "com.example.game", "versionCodes": [300871],
        "root": "optional",
        "platforms": {"windows-adb": {"file": exe, "sha256": sha256_hex(script.as_bytes()),
                                       "size": script.len(), "arch": "x86_64"}},
        "assets": [{"name": "injector", "file": "fakebot-inject-1.0.0.jar", "sha256": sha256_hex(&jar),
                    "size": jar.len(), "platforms": ["windows-adb"], "arg": "--injector-jar"}]
    });
    src.add(
        "v1.0.0",
        false,
        "2026-12-06T00:00:00Z",
        &[
            ("bot.json", serde_json::to_vec(&manifest).expect("json")),
            (exe, script.as_bytes().to_vec()),
            ("fakebot-inject-1.0.0.jar", jar),
        ],
    );
}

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
