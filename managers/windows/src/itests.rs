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
