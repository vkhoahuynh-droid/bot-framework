//! After each run: read `report.json`, copy `unknown/` evidence and terminal failure screens to
//! `<data_dir>/collected/unknowns/<bot>/<run_id>/`, and append a `RunRecord` to
//! `<data_dir>/collected/history.jsonl`. `needs_triage` marks runs for the Phase 3 fix loop.

use crate::runner::{RunResult, Stop, EVENTS_FILE, REPORT_FILE, STDERR_FILE};
use crate::util::write_atomic;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const FAILURE_SCREENS: &[&str] = &["last_stuck.png", "last_error.png", "last_unsolvable.png"];
const HISTORY_FILE: &str = "history.jsonl";
const KNOWN_REASONS_FILE: &str = "known_unknown_reasons.json";

#[derive(Debug, Clone)]
pub struct RunContext {
    pub run_id: String,
    pub bot: String,
    pub version: String,
    pub channel: String,
    pub device: String,
    pub run_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunRecord {
    pub run_id: String,
    pub bot: String,
    pub version: String,
    pub channel: String,
    pub device: String,
    pub started_ts: u64,
    pub finished_ts: u64,
    pub duration_ms: u64,
    pub exit_code: Option<i32>,
    pub outcome: String,
    /// `wall` or `stall` when the manager's watchdog stopped the run.
    pub timeout: Option<String>,
    pub levels_done: u64,
    pub events: BTreeMap<String, u64>,
    pub invalid_lines: u64,
    pub protocol_warnings: Vec<String>,
    pub report_present: bool,
    pub report_outcome: Option<String>,
    pub errors_total: u64,
    /// First fatal error from the report (`code: message`).
    pub fatal_error: Option<String>,
    pub unknowns: BTreeMap<String, u64>,
    pub new_unknown_reasons: Vec<String>,
    pub collected_files: Vec<String>,
    pub run_dir: String,
    pub collected_dir: Option<String>,
    pub needs_triage: bool,
    pub triage_reasons: Vec<String>,
    /// The health gate rolled this run's version back right after the run.
    #[serde(default)]
    pub auto_rolled_back: bool,
    #[serde(default)]
    pub rolled_back_from: Option<String>,
    #[serde(default)]
    pub rolled_back_to: Option<String>,
}

impl RunRecord {
    /// Marks the run for the fix loop after the fact (for example after an auto-rollback).
    pub fn add_triage_reason(&mut self, reason: String) {
        self.needs_triage = true;
        if !self.triage_reasons.contains(&reason) {
            self.triage_reasons.push(reason);
        }
    }
}

/// A run's record before its evidence is copied: the caller may still add triage reasons.
#[derive(Debug, Clone)]
pub struct Analyzed {
    pub record: RunRecord,
    files: Vec<(PathBuf, String)>,
}

pub struct Collector {
    root: PathBuf,
    lock: Mutex<()>,
}

impl Collector {
    pub fn new(data_dir: &Path) -> Self {
        Collector {
            root: data_dir.join("collected"),
            lock: Mutex::new(()),
        }
    }

    pub fn history_path(&self) -> PathBuf {
        self.root.join(HISTORY_FILE)
    }

    /// `analyze` then `finish`, with nothing in between (the manager adds health results).
    #[cfg(test)]
    pub fn collect(&self, ctx: &RunContext, result: &RunResult) -> Result<RunRecord, String> {
        let analyzed = self.analyze(ctx, result)?;
        self.finish(ctx, analyzed)
    }

    /// Reads the run's report and evidence list and decides `needs_triage`. Nothing is copied
    /// or appended yet (see `finish`).
    pub fn analyze(&self, ctx: &RunContext, result: &RunResult) -> Result<Analyzed, String> {
        let report: Option<Value> = fs::read(ctx.run_dir.join(REPORT_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        let mut unknowns: BTreeMap<String, u64> = BTreeMap::new();
        if let Some(map) = report
            .as_ref()
            .and_then(|r| r.get("unknowns"))
            .and_then(Value::as_object)
        {
            for (k, v) in map {
                unknowns.insert(k.clone(), v.as_u64().unwrap_or(1));
            }
        }

        // Evidence files: unknown/*.png + index.log, and terminal failure screens.
        let mut files: Vec<(PathBuf, String)> = Vec::new();
        if let Ok(entries) = fs::read_dir(ctx.run_dir.join("unknown")) {
            let mut names: Vec<String> = entries
                .flatten()
                .filter(|e| e.path().is_file())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            names.sort();
            for name in names {
                if let Some(reason) = reason_from_file_name(&name) {
                    unknowns.entry(reason).or_insert(1);
                }
                files.push((
                    ctx.run_dir.join("unknown").join(&name),
                    format!("unknown/{name}"),
                ));
            }
        }
        for screen in FAILURE_SCREENS {
            let p = ctx.run_dir.join(screen);
            if p.is_file() {
                files.push((p, screen.to_string()));
            }
        }

        let _guard = self
            .lock
            .lock()
            .map_err(|_| "collector lock poisoned".to_string())?;
        let new_unknown_reasons = self.update_known_reasons(&ctx.bot, unknowns.keys())?;

        let levels_done = report
            .as_ref()
            .and_then(|r| r.get("levels_done"))
            .and_then(Value::as_u64)
            .unwrap_or(result.levels)
            .max(result.levels);
        let fatal_error = report
            .as_ref()
            .and_then(|r| r.get("errors"))
            .and_then(Value::as_array)
            .and_then(|errs| {
                errs.iter()
                    .find(|e| e.get("fatal").and_then(Value::as_bool) == Some(true))
            })
            .map(|e| {
                format!(
                    "{}: {}",
                    e.get("code").and_then(Value::as_str).unwrap_or("?"),
                    e.get("message").and_then(Value::as_str).unwrap_or("")
                )
            });
        let timeout = match result.stop {
            Stop::WallTimeout => Some("wall".to_string()),
            Stop::StallTimeout => Some("stall".to_string()),
            _ => None,
        };

        let mut triage = Vec::new();
        match result.outcome.as_str() {
            "error" | "bad_args" | "stuck" | "spawn_error" => {
                triage.push(format!("outcome {}", result.outcome))
            }
            "unsupported_game" => {
                triage.push("game version not supported by this bot version".into())
            }
            _ => {}
        }
        if result.stop == Stop::StallTimeout {
            triage.push("stalled: no progress events".into());
        }
        if result.stop == Stop::WallTimeout && levels_done == 0 {
            triage.push("hit max_run_secs without completing a level".into());
        }
        if !result.protocol_warnings.is_empty() && !matches!(result.stop, Stop::SpawnFailed(_)) {
            triage.push("protocol violations".into());
        }
        if !new_unknown_reasons.is_empty() {
            triage.push(format!(
                "new unknown reasons: {}",
                new_unknown_reasons.join(", ")
            ));
        }
        let needs_triage = !triage.is_empty();

        let record = RunRecord {
            run_id: ctx.run_id.clone(),
            bot: ctx.bot.clone(),
            version: ctx.version.clone(),
            channel: ctx.channel.clone(),
            device: ctx.device.clone(),
            started_ts: result.started_ms,
            finished_ts: result.ended_ms,
            duration_ms: result.ended_ms.saturating_sub(result.started_ms),
            exit_code: result.exit_code,
            outcome: result.outcome.clone(),
            timeout,
            levels_done,
            events: result.event_counts.clone(),
            invalid_lines: result.invalid_lines,
            protocol_warnings: result.protocol_warnings.clone(),
            report_present: report.is_some(),
            report_outcome: report
                .as_ref()
                .and_then(|r| r.get("outcome"))
                .and_then(Value::as_str)
                .map(str::to_string),
            errors_total: report
                .as_ref()
                .and_then(|r| r.get("errors_total"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
            fatal_error,
            unknowns,
            new_unknown_reasons,
            collected_files: Vec::new(),
            run_dir: ctx.run_dir.to_string_lossy().to_string(),
            collected_dir: None,
            needs_triage,
            triage_reasons: triage,
            auto_rolled_back: false,
            rolled_back_from: None,
            rolled_back_to: None,
        };
        Ok(Analyzed { record, files })
    }

    /// Copies the evidence to `collected/unknowns/<bot>/<run_id>/` (with the run's report and
    /// logs when it needs triage) and appends the record to `history.jsonl`.
    pub fn finish(&self, ctx: &RunContext, analyzed: Analyzed) -> Result<RunRecord, String> {
        let Analyzed {
            mut record,
            mut files,
        } = analyzed;
        if record.needs_triage {
            for extra in [REPORT_FILE, EVENTS_FILE, STDERR_FILE] {
                let p = ctx.run_dir.join(extra);
                if p.is_file() {
                    files.push((p, extra.to_string()));
                }
            }
        }
        if !files.is_empty() {
            let dest = self.root.join("unknowns").join(&ctx.bot).join(&ctx.run_id);
            for (src, rel) in &files {
                let to = dest.join(rel);
                if let Some(parent) = to.parent() {
                    fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
                }
                if fs::copy(src, &to).is_ok() {
                    record.collected_files.push(rel.clone());
                }
            }
            let index = serde_json::json!({
                "run_id": ctx.run_id, "bot": ctx.bot, "version": ctx.version, "device": ctx.device,
                "outcome": record.outcome, "unknowns": record.unknowns,
                "files": record.collected_files, "triage_reasons": record.triage_reasons,
            });
            write_atomic(
                &dest.join("index.json"),
                &serde_json::to_vec_pretty(&index).unwrap_or_default(),
            )
            .map_err(|e| e.to_string())?;
            record.collected_dir = Some(dest.to_string_lossy().to_string());
        }
        let _guard = self
            .lock
            .lock()
            .map_err(|_| "collector lock poisoned".to_string())?;
        fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let mut line = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        line.push('\n');
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.history_path())
            .and_then(|mut f| f.write_all(line.as_bytes()).and_then(|_| f.sync_data()))
            .map_err(|e| format!("cannot append {}: {e}", self.history_path().display()))?;
        Ok(record)
    }

    /// Records reasons seen for a bot; returns the ones never seen before.
    fn update_known_reasons<'a>(
        &self,
        bot: &str,
        reasons: impl Iterator<Item = &'a String>,
    ) -> Result<Vec<String>, String> {
        let path = self.root.join(KNOWN_REASONS_FILE);
        let mut known: BTreeMap<String, BTreeSet<String>> = fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let set = known.entry(bot.to_string()).or_default();
        let new: Vec<String> = reasons
            .filter(|r| set.insert((*r).clone()))
            .cloned()
            .collect();
        if !new.is_empty() {
            write_atomic(
                &path,
                &serde_json::to_vec_pretty(&known).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(new)
    }

    /// Last `limit` records, oldest first.
    pub fn history(&self, limit: usize) -> Vec<RunRecord> {
        let all = self.all_records();
        let skip = all.len().saturating_sub(limit);
        all.into_iter().skip(skip).collect()
    }

    /// Every record in `history.jsonl`, oldest first (unreadable lines are skipped).
    pub fn all_records(&self) -> Vec<RunRecord> {
        let text = fs::read_to_string(self.history_path()).unwrap_or_default();
        text.lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// `1765000090000_unknown_screen.png` -> `unknown_screen`.
pub fn reason_from_file_name(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".png")?;
    let (ts, reason) = stem.split_once('_')?;
    (ts.chars().all(|c| c.is_ascii_digit()) && !reason.is_empty()).then(|| reason.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testutil::TempDir;

    fn result(outcome: &str, stop: Stop, levels: u64) -> RunResult {
        RunResult {
            stop,
            exit_code: Some(0),
            outcome: outcome.into(),
            started_ms: 1000,
            ended_ms: 5000,
            event_counts: BTreeMap::new(),
            invalid_lines: 0,
            levels,
            started: None,
            finished: None,
            protocol_warnings: Vec::new(),
        }
    }

    fn ctx(t: &TempDir, run_id: &str) -> RunContext {
        RunContext {
            run_id: run_id.into(),
            bot: "fillwords".into(),
            version: "0.2.0-beta.1".into(),
            channel: "beta".into(),
            device: "127.0.0.1:16480".into(),
            run_dir: t.path().join("runs").join(run_id),
        }
    }

    #[test]
    fn collects_unknowns_failure_screens_and_history() {
        let t = TempDir::new("collect");
        let c = Collector::new(&t.path().join("data"));
        let cx = ctx(&t, "r1");
        fs::create_dir_all(cx.run_dir.join("unknown")).expect("mkdir");
        fs::write(
            cx.run_dir
                .join("unknown")
                .join("1765000090000_unknown_screen.png"),
            b"png",
        )
        .expect("w");
        fs::write(cx.run_dir.join("unknown").join("index.log"), b"log").expect("w");
        fs::write(cx.run_dir.join("last_stuck.png"), b"png").expect("w");
        fs::write(
            cx.run_dir.join("report.json"),
            br#"{"outcome":"stuck","levels_done":3,"errors_total":2,"unknowns":{"unknown_screen":1,"board_not_in_pack":2},
                "errors":[{"code":"w","message":"warn","fatal":false},{"code":"stuck","message":"no progress","fatal":true}]}"#,
        )
        .expect("w");
        fs::write(cx.run_dir.join("events.jsonl"), b"{}\n").expect("w");

        let rec = c
            .collect(&cx, &result("stuck", Stop::Exited, 2))
            .expect("collect");
        assert!(rec.report_present);
        assert_eq!(rec.report_outcome.as_deref(), Some("stuck"));
        assert_eq!(rec.levels_done, 3);
        assert_eq!(rec.errors_total, 2);
        assert_eq!(rec.fatal_error.as_deref(), Some("stuck: no progress"));
        assert_eq!(rec.unknowns.get("board_not_in_pack"), Some(&2));
        assert_eq!(
            rec.new_unknown_reasons,
            vec!["board_not_in_pack", "unknown_screen"]
        );
        assert!(rec.needs_triage);
        assert!(rec.triage_reasons.iter().any(|r| r == "outcome stuck"));
        let dest = PathBuf::from(rec.collected_dir.clone().expect("dir"));
        assert!(dest.ends_with(Path::new("collected/unknowns/fillwords/r1")));
        for f in [
            "unknown/1765000090000_unknown_screen.png",
            "unknown/index.log",
            "last_stuck.png",
            "report.json",
            "events.jsonl",
            "index.json",
        ] {
            assert!(dest.join(f).is_file(), "{f}");
        }

        // Same reasons in a clean run: not new, no triage, nothing extra copied.
        let cx2 = ctx(&t, "r2");
        fs::create_dir_all(cx2.run_dir.join("unknown")).expect("mkdir");
        fs::write(
            cx2.run_dir
                .join("unknown")
                .join("1765000099999_unknown_screen.png"),
            b"png",
        )
        .expect("w");
        let rec2 = c
            .collect(&cx2, &result("ok", Stop::Exited, 5))
            .expect("collect");
        assert!(!rec2.report_present);
        assert!(rec2.new_unknown_reasons.is_empty());
        assert!(!rec2.needs_triage, "{:?}", rec2.triage_reasons);
        assert_eq!(
            rec2.collected_files,
            vec!["unknown/1765000099999_unknown_screen.png"]
        );

        let cx3 = ctx(&t, "r3");
        let rec3 = c
            .collect(&cx3, &result("ok", Stop::Exited, 1))
            .expect("collect");
        assert!(rec3.collected_dir.is_none());

        let hist = c.history(10);
        assert_eq!(
            hist.iter().map(|r| r.run_id.as_str()).collect::<Vec<_>>(),
            vec!["r1", "r2", "r3"]
        );
        assert_eq!(hist[0], rec);
        assert_eq!(c.history(1).len(), 1);
    }

    #[test]
    fn triage_rules() {
        let t = TempDir::new("triage");
        let c = Collector::new(&t.path().join("data"));
        let cases = [
            (result("ok", Stop::Exited, 3), false),
            (result("device", Stop::Exited, 0), false),
            (result("root_required", Stop::Exited, 0), false),
            (result("cancelled", Stop::Cancelled, 0), false),
            (result("timeout", Stop::WallTimeout, 4), false),
            (result("timeout", Stop::WallTimeout, 0), true),
            (result("timeout", Stop::StallTimeout, 4), true),
            (result("error", Stop::Exited, 0), true),
            (result("unsupported_game", Stop::Exited, 0), true),
        ];
        for (i, (r, expected)) in cases.into_iter().enumerate() {
            let rec = c.collect(&ctx(&t, &format!("t{i}")), &r).expect("collect");
            assert_eq!(
                rec.needs_triage, expected,
                "{} {:?}: {:?}",
                r.outcome, r.stop, rec.triage_reasons
            );
        }
        let mut bad = result("ok", Stop::Exited, 1);
        bad.protocol_warnings.push("no finished event".into());
        assert!(
            c.collect(&ctx(&t, "p"), &bad)
                .expect("collect")
                .needs_triage
        );
    }

    #[test]
    fn reason_names() {
        assert_eq!(
            reason_from_file_name("1765000090000_unknown_screen.png").as_deref(),
            Some("unknown_screen")
        );
        assert_eq!(reason_from_file_name("index.log"), None);
        assert_eq!(reason_from_file_name("abc_x.png"), None);
    }
}
