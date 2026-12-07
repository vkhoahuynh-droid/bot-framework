//! Runs one bot process: contract arguments, JSON-line events from stdout, stderr to a log,
//! and a watchdog for the overall time limit and for stalls (no progress event).

use crate::util::{hide_and_detach, kill_tree, now_ms};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

/// Events that show the bot is moving. `stuck` and `error` are not progress.
pub const PROGRESS_EVENTS: &[&str] = &["started", "level_done", "ad_closed", "unknown_recorded"];
pub const EVENTS_FILE: &str = "events.jsonl";
pub const STDERR_FILE: &str = "stderr.log";
pub const REPORT_FILE: &str = "report.json";

/// After the process exits (or is killed), how long to wait for its pipes to close.
const DRAIN_GRACE: Duration = Duration::from_secs(3);
const TICK: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct RunSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The run's `--artifacts` folder; also the bot's working directory.
    pub run_dir: PathBuf,
    pub max_run: Duration,
    pub stall_timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    Exited,
    WallTimeout,
    StallTimeout,
    Cancelled,
    SpawnFailed(String),
}

#[derive(Debug, Clone)]
pub struct RunResult {
    pub stop: Stop,
    pub exit_code: Option<i32>,
    /// Contract exit name (`ok`, `stuck`...), or `timeout`, `cancelled`, `spawn_error`.
    pub outcome: String,
    pub started_ms: u64,
    pub ended_ms: u64,
    pub event_counts: BTreeMap<String, u64>,
    /// stdout lines that were not contract events.
    pub invalid_lines: u64,
    /// Highest `level_done.level` seen.
    pub levels: u64,
    pub started: Option<Value>,
    pub finished: Option<Value>,
    pub protocol_warnings: Vec<String>,
}

/// Contract exit name; unknown non-zero codes (panics: 101) count as `error`.
pub fn exit_name(code: i32) -> &'static str {
    match code {
        0 => "ok",
        2 => "bad_args",
        3 => "device",
        4 => "stuck",
        5 => "unsupported_game",
        6 => "root_required",
        _ => "error",
    }
}

enum Msg {
    Line(Vec<u8>),
    Eof,
}

/// Runs the bot to completion or until the watchdog or `cancel` stops it.
pub fn run_bot(spec: &RunSpec, cancel: &Arc<AtomicBool>) -> RunResult {
    let started_ms = now_ms();
    let mut result = RunResult {
        stop: Stop::Exited,
        exit_code: None,
        outcome: String::new(),
        started_ms,
        ended_ms: started_ms,
        event_counts: BTreeMap::new(),
        invalid_lines: 0,
        levels: 0,
        started: None,
        finished: None,
        protocol_warnings: Vec::new(),
    };
    let fail = |mut r: RunResult, msg: String| {
        r.stop = Stop::SpawnFailed(msg.clone());
        r.outcome = "spawn_error".into();
        r.protocol_warnings.push(msg);
        r.ended_ms = now_ms();
        r
    };
    if let Err(e) = fs::create_dir_all(&spec.run_dir) {
        return fail(
            result,
            format!("cannot create {}: {e}", spec.run_dir.display()),
        );
    }
    let (events_file, stderr_file) = match (
        fs::File::create(spec.run_dir.join(EVENTS_FILE)),
        fs::File::create(spec.run_dir.join(STDERR_FILE)),
    ) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return fail(result, format!("cannot create run logs: {e}")),
    };

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .current_dir(&spec.run_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_and_detach(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return fail(
                result,
                format!("cannot start {}: {e}", spec.program.display()),
            )
        }
    };

    // stderr goes straight to the log file; the manager never parses it.
    let stderr_done = {
        let (tx, rx) = mpsc::channel::<()>();
        let pipe = child.stderr.take();
        thread::spawn(move || {
            if let Some(mut p) = pipe {
                let mut w = BufWriter::new(stderr_file);
                let _ = std::io::copy(&mut p, &mut w);
                let _ = w.flush();
            }
            let _ = tx.send(());
        });
        rx
    };
    let (tx, rx) = mpsc::channel::<Msg>();
    if let Some(out) = child.stdout.take() {
        thread::spawn(move || {
            let mut reader = BufReader::new(out);
            loop {
                let mut line = Vec::new();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(Msg::Line(line)).is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = tx.send(Msg::Eof);
        });
    }

    let mut events = BufWriter::new(events_file);
    let start = Instant::now();
    let mut last_progress = start;
    let mut exited_at: Option<Instant> = None;
    let mut eof = false;
    let mut stop: Option<Stop> = None;
    let mut first_event: Option<String> = None;

    loop {
        match rx.recv_timeout(TICK) {
            Ok(Msg::Line(raw)) => {
                let text = String::from_utf8_lossy(&raw);
                let line = text.trim_end_matches(['\r', '\n']);
                let _ = writeln!(events, "{line}");
                match serde_json::from_str::<Value>(line) {
                    Ok(v) if v.get("event").and_then(Value::as_str).is_some() => {
                        let name = v["event"].as_str().unwrap_or_default().to_string();
                        if first_event.is_none() {
                            first_event = Some(name.clone());
                        }
                        *result.event_counts.entry(name.clone()).or_default() += 1;
                        if PROGRESS_EVENTS.contains(&name.as_str()) {
                            last_progress = Instant::now();
                        }
                        match name.as_str() {
                            "started" => result.started = Some(v),
                            "finished" => result.finished = Some(v),
                            "level_done" => {
                                let level = v.get("level").and_then(Value::as_u64).unwrap_or(0);
                                result.levels = result.levels.max(level);
                            }
                            _ => {}
                        }
                    }
                    _ if line.trim().is_empty() => {}
                    _ => result.invalid_lines += 1,
                }
            }
            Ok(Msg::Eof) => eof = true,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => eof = true,
        }

        if exited_at.is_none() {
            if let Ok(Some(status)) = child.try_wait() {
                result.exit_code = status.code();
                exited_at = Some(Instant::now());
            }
        }
        if exited_at.is_none() && stop.is_none() {
            let now = Instant::now();
            let reason = if cancel.load(Ordering::SeqCst) {
                Some(Stop::Cancelled)
            } else if now.duration_since(start) >= spec.max_run {
                Some(Stop::WallTimeout)
            } else if now.duration_since(last_progress) >= spec.stall_timeout {
                Some(Stop::StallTimeout)
            } else {
                None
            };
            if let Some(reason) = reason {
                kill_tree(&mut child);
                result.exit_code = child.wait().ok().and_then(|s| s.code());
                exited_at = Some(Instant::now());
                stop = Some(reason);
            }
        }
        if let Some(t) = exited_at {
            if eof || t.elapsed() >= DRAIN_GRACE {
                break;
            }
        }
    }
    let _ = events.flush();
    let _ = stderr_done.recv_timeout(DRAIN_GRACE);

    result.stop = stop.unwrap_or(Stop::Exited);
    result.outcome = match &result.stop {
        Stop::Exited => result
            .exit_code
            .map(exit_name)
            .unwrap_or("error")
            .to_string(),
        Stop::WallTimeout | Stop::StallTimeout => "timeout".into(),
        Stop::Cancelled => "cancelled".into(),
        Stop::SpawnFailed(_) => "spawn_error".into(),
    };
    if result.stop == Stop::Exited {
        check_protocol(&mut result, first_event.as_deref());
    }
    result.ended_ms = now_ms();
    result
}

/// Contract ordering rules for a run that ended on its own.
fn check_protocol(r: &mut RunResult, first_event: Option<&str>) {
    match first_event {
        None => r.protocol_warnings.push("no events on stdout".into()),
        Some("started") | Some("error") => {}
        Some(other) => r
            .protocol_warnings
            .push(format!("first event is {other}, expected started or error")),
    }
    match &r.finished {
        None => r.protocol_warnings.push("no finished event".into()),
        Some(f) => {
            let code = f.get("exit_code").and_then(Value::as_i64);
            if code != r.exit_code.map(i64::from) {
                r.protocol_warnings.push(format!(
                    "finished.exit_code {code:?} differs from the process exit code {:?}",
                    r.exit_code
                ));
            }
        }
    }
    if r.event_counts.get("finished").copied().unwrap_or(0) > 1 {
        r.protocol_warnings
            .push("more than one finished event".into());
    }
    if r.invalid_lines > 0 {
        r.protocol_warnings.push(format!(
            "{} stdout lines were not JSON events",
            r.invalid_lines
        ));
    }
}

#[cfg(all(test, windows))]
pub mod tests {
    use super::*;
    use crate::util::testutil::TempDir;

    /// Writes a batch file that plays a fake bot (it runs in the run folder).
    pub fn fake_bot(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(
            &path,
            format!("@echo off\r\n{}\r\n", body.replace('\n', "\r\n")),
        )
        .expect("write bot");
        path
    }

    fn spec(t: &TempDir, program: PathBuf, max_run: u64, stall: u64) -> RunSpec {
        RunSpec {
            program,
            args: vec!["--device".into(), "X".into()],
            run_dir: t.path().join("run"),
            max_run: Duration::from_secs(max_run),
            stall_timeout: Duration::from_secs(stall),
        }
    }

    fn no_cancel() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    #[test]
    fn parses_events_and_captures_stderr() {
        let t = TempDir::new("runner-ok");
        let bot = fake_bot(
            t.path(),
            "bot.cmd",
            r#"echo [bot] starting %2 1>&2
echo {"event":"started","ts":1,"seq":0,"protocol":1,"bot":"fake","version":"1.0.0"}
echo {"event":"level_done","ts":2,"seq":1,"level":1,"label":"7","duration_ms":10}
echo {"event":"level_done","ts":3,"seq":2,"level":2,"label":"8","duration_ms":10}
echo {"event":"ad_closed","ts":4,"seq":3,"activity":"x","elapsed_ms":5}
echo {"event":"some_future_event","ts":5,"seq":4}
echo {"event":"finished","ts":6,"seq":5,"exit_code":0,"outcome":"ok","levels":2,"duration_ms":5,"report":null}
exit /b 0"#,
        );
        let r = run_bot(&spec(&t, bot, 30, 30), &no_cancel());
        assert_eq!(r.stop, Stop::Exited);
        assert_eq!((r.exit_code, r.outcome.as_str()), (Some(0), "ok"));
        assert_eq!(r.levels, 2);
        assert_eq!(r.event_counts.get("level_done"), Some(&2));
        assert_eq!(r.event_counts.get("some_future_event"), Some(&1));
        assert!(r.protocol_warnings.is_empty(), "{:?}", r.protocol_warnings);
        assert_eq!(
            r.started.as_ref().and_then(|s| s["bot"].as_str()),
            Some("fake")
        );
        let events = fs::read_to_string(t.path().join("run").join(EVENTS_FILE)).expect("events");
        assert_eq!(events.lines().count(), 6);
        let stderr = fs::read_to_string(t.path().join("run").join(STDERR_FILE)).expect("stderr");
        assert!(stderr.contains("[bot] starting X"), "{stderr}");
    }

    #[test]
    fn exit_codes_map_to_contract_names() {
        let t = TempDir::new("runner-codes");
        for (code, name) in [
            (4, "stuck"),
            (5, "unsupported_game"),
            (101, "error"),
            (3, "device"),
        ] {
            let bot = fake_bot(t.path(), &format!("bot{code}.cmd"), &format!(
                "echo {{\"event\":\"error\",\"ts\":1,\"seq\":0,\"code\":\"x\",\"message\":\"m\",\"fatal\":true}}\n\
                 echo {{\"event\":\"finished\",\"ts\":2,\"seq\":1,\"exit_code\":{code},\"outcome\":\"{name}\",\"levels\":0,\"duration_ms\":1,\"report\":null}}\n\
                 exit /b {code}"
            ));
            let r = run_bot(&spec(&t, bot, 30, 30), &no_cancel());
            assert_eq!((r.exit_code, r.outcome.as_str()), (Some(code), name));
            assert!(
                r.protocol_warnings.is_empty(),
                "{code}: {:?}",
                r.protocol_warnings
            );
        }
    }

    #[test]
    fn protocol_violations_are_reported() {
        let t = TempDir::new("runner-proto");
        let bot = fake_bot(t.path(), "bot.cmd", "echo hello from a println\necho {\"event\":\"finished\",\"ts\":1,\"seq\":0,\"exit_code\":0}\nexit /b 1");
        let r = run_bot(&spec(&t, bot, 30, 30), &no_cancel());
        assert_eq!(r.outcome, "error");
        assert_eq!(r.invalid_lines, 1);
        let w = r.protocol_warnings.join(" | ");
        assert!(w.contains("first event is finished"), "{w}");
        assert!(w.contains("differs from the process exit code"), "{w}");
        assert!(w.contains("not JSON events"), "{w}");
    }

    #[test]
    fn stall_watchdog_kills_the_process_tree() {
        let t = TempDir::new("runner-stall");
        let bot = fake_bot(
            t.path(),
            "bot.cmd",
            "echo {\"event\":\"started\",\"ts\":1,\"seq\":0}\nping -n 60 127.0.0.1 >nul\nexit /b 0",
        );
        let begin = Instant::now();
        let r = run_bot(&spec(&t, bot, 120, 2), &no_cancel());
        assert_eq!(r.stop, Stop::StallTimeout);
        assert_eq!(r.outcome, "timeout");
        assert!(
            begin.elapsed() < Duration::from_secs(15),
            "{:?}",
            begin.elapsed()
        );
    }

    #[test]
    fn wall_watchdog_stops_a_bot_that_keeps_progressing() {
        let t = TempDir::new("runner-wall");
        let bot = fake_bot(t.path(), "bot.cmd", ":loop\necho {\"event\":\"level_done\",\"ts\":1,\"seq\":0,\"level\":1}\nping -n 2 127.0.0.1 >nul\ngoto loop");
        let begin = Instant::now();
        let r = run_bot(&spec(&t, bot, 3, 2), &no_cancel());
        assert_eq!(r.stop, Stop::WallTimeout);
        assert_eq!(r.outcome, "timeout");
        assert!(r.event_counts.get("level_done").copied().unwrap_or(0) >= 2);
        assert!(
            begin.elapsed() < Duration::from_secs(15),
            "{:?}",
            begin.elapsed()
        );
    }

    #[test]
    fn cancel_and_spawn_failure() {
        let t = TempDir::new("runner-cancel");
        let bot = fake_bot(t.path(), "bot.cmd", "ping -n 60 127.0.0.1 >nul");
        let cancel = Arc::new(AtomicBool::new(true));
        let r = run_bot(&spec(&t, bot, 120, 120), &cancel);
        assert_eq!((r.stop, r.outcome.as_str()), (Stop::Cancelled, "cancelled"));

        let r = run_bot(&spec(&t, t.path().join("missing.exe"), 5, 5), &no_cancel());
        assert!(matches!(r.stop, Stop::SpawnFailed(_)));
        assert_eq!(r.outcome, "spawn_error");
    }
}
