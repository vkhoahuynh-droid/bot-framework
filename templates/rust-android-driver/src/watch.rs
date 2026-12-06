//! Self-diagnosis without an operator: the bot records every "don't understand" moment
//! itself and notices when the game's server config changes.
//!
//! - [`UnknownRecorder`]: saves the frame plus one context line to
//!   `<artifacts>/unknown/<ts>_<reason>.png` and `index.log`, throttled per reason, so the
//!   run continues and the files alone explain what happened. Typical reasons:
//!   `unknown_screen`, `low_ocr_confidence`, `board_not_in_oracle`, `unsolvable_board`,
//!   `no_progress`, `ad_without_known_control`.
//! - [`config_changes`]: key-level diff of two config snapshots (e.g. Firebase remote
//!   config read as root from `/data/data/<pkg>/files/frc_*_activate.json`, parsed in the
//!   bot). Log the diff each run and warn when a gated mechanic turns on.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct UnknownRecorder {
    dir: PathBuf,
    min_interval_ms: u64,
    last: HashMap<String, u64>,
}

impl UnknownRecorder {
    /// Records into `<artifacts>/unknown/`, at most one file per reason per interval.
    pub fn new(artifacts: &Path, min_interval_ms: u64) -> Self {
        Self {
            dir: artifacts.join("unknown"),
            min_interval_ms,
            last: HashMap::new(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Saves `png` and appends `<ts>\t<reason>\t<detail>` to `index.log`. Returns the
    /// file path, or `None` when throttled or the write failed (never fails the run).
    /// `now_ms` is wall-clock ms (used in the file name, so pass epoch ms in live runs).
    pub fn record(
        &mut self,
        now_ms: u64,
        png: &[u8],
        reason: &str,
        detail: &str,
    ) -> Option<PathBuf> {
        let reason = sanitize(reason);
        if let Some(&prev) = self.last.get(&reason) {
            if now_ms.saturating_sub(prev) < self.min_interval_ms {
                return None;
            }
        }
        std::fs::create_dir_all(&self.dir).ok()?;
        let path = self.dir.join(format!("{now_ms}_{reason}.png"));
        std::fs::write(&path, png).ok()?;
        self.last.insert(reason.clone(), now_ms);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("index.log"))
        {
            let detail = detail.replace(['\n', '\t'], " ");
            let _ = writeln!(f, "{now_ms}\t{reason}\t{detail}");
        }
        eprintln!("[record] {reason}: saved {}", path.display());
        Some(path)
    }
}

fn sanitize(reason: &str) -> String {
    let s: String = reason
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() {
        "unknown".to_string()
    } else {
        s
    }
}

/// Keys added, changed or removed between two snapshots (values compared as text).
pub fn config_changes(
    old: &BTreeMap<String, String>,
    new: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in new {
        match old.get(k) {
            None => out.push(format!("new config key {k}")),
            Some(o) if o != v => out.push(format!("config changed: {k}")),
            _ => {}
        }
    }
    out.extend(
        old.keys()
            .filter(|k| !new.contains_key(*k))
            .map(|k| format!("config key removed: {k}")),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("adds-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn records_with_index_and_throttles_per_reason() {
        let artifacts = temp_dir("rec");
        let mut rec = UnknownRecorder::new(&artifacts, 10_000);
        assert!(rec
            .record(1_000, b"png1", "unknown_screen", "state=Other\tfocus=Game")
            .is_some());
        assert!(rec
            .record(5_000, b"png2", "unknown_screen", "again")
            .is_none());
        assert!(rec
            .record(5_000, b"png3", "low ocr/confidence", "x")
            .is_some());
        assert!(rec
            .record(11_000, b"png4", "unknown_screen", "later")
            .is_some());
        let index = std::fs::read_to_string(rec.dir().join("index.log")).unwrap_or_default();
        let lines: Vec<&str> = index.lines().collect();
        assert_eq!(lines.len(), 3, "{index}");
        assert_eq!(lines[0], "1000\tunknown_screen\tstate=Other focus=Game");
        assert!(lines[1].starts_with("5000\tlow_ocr_confidence\t"));
        assert!(rec.dir().join("11000_unknown_screen.png").is_file());
        let _ = std::fs::remove_dir_all(&artifacts);
    }

    #[test]
    fn reports_new_changed_and_removed_keys() {
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let old = map(&[("a", "1"), ("b", "2"), ("gone", "x")]);
        let new = map(&[("a", "1"), ("b", "3"), ("fresh", "y")]);
        assert_eq!(
            config_changes(&old, &new),
            vec![
                "config changed: b".to_string(),
                "new config key fresh".to_string(),
                "config key removed: gone".to_string()
            ]
        );
        assert!(config_changes(&old, &old).is_empty());
    }
}
