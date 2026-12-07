//! Self-diagnosis without an operator: the bot records every "don't understand" moment
//! itself and notices when the game's server config changes.
//!
//! - [`UnknownRecorder`]: saves the frame plus one context line to
//!   `<artifacts>/unknown/<ts>_<reason>.png` and `index.log`, throttled per reason, so the
//!   run continues and the files alone explain what happened. Typical reasons:
//!   `unknown_screen`, `low_ocr_confidence`, `board_not_in_oracle`, `unsolvable_board`,
//!   `no_progress`, `ad_without_known_control`. [`UnknownRecorder::record_screen`]
//!   captures the frame through any [`DeviceTransport`]; [`UnknownRecorder::take_recorded`]
//!   hands the new files to the runner for `unknown_recorded` events.
//! - [`config_changes`]: key-level diff of two config snapshots (e.g. Firebase remote
//!   config read as root from `/data/data/<pkg>/files/frc_*_activate.json` with
//!   [`read_device_text`], parsed in the bot). Log the diff each run and warn when a gated
//!   mechanic turns on.

use crate::transport::{DeviceTransport, RootShell, TransportError};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

/// One file written by [`UnknownRecorder`] (for the `unknown_recorded` event).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedUnknown {
    pub ts_ms: u64,
    pub reason: String,
    pub path: PathBuf,
    pub detail: String,
}

#[derive(Debug)]
pub struct UnknownRecorder {
    dir: PathBuf,
    min_interval_ms: u64,
    last: HashMap<String, u64>,
    recorded: Vec<RecordedUnknown>,
}

impl UnknownRecorder {
    /// Records into `<artifacts>/unknown/`, at most one file per reason per interval.
    pub fn new(artifacts: &Path, min_interval_ms: u64) -> Self {
        Self {
            dir: artifacts.join("unknown"),
            min_interval_ms,
            last: HashMap::new(),
            recorded: Vec::new(),
        }
    }

    fn throttled(&self, reason: &str, now_ms: u64) -> bool {
        self.last
            .get(reason)
            .is_some_and(|&prev| now_ms.saturating_sub(prev) < self.min_interval_ms)
    }

    /// Files recorded since the last call, oldest first. Emit one `unknown_recorded`
    /// event per entry.
    pub fn take_recorded(&mut self) -> Vec<RecordedUnknown> {
        std::mem::take(&mut self.recorded)
    }

    /// Like [`Self::record`], but captures the current screen through `transport` (only
    /// when the reason is not throttled). A failed capture is logged and returns `None`.
    pub fn record_screen<T: DeviceTransport + ?Sized>(
        &mut self,
        transport: &T,
        now_ms: u64,
        reason: &str,
        detail: &str,
    ) -> Option<PathBuf> {
        if self.throttled(&sanitize(reason), now_ms) {
            return None;
        }
        match transport.screencap_png() {
            Ok(png) => self.record(now_ms, &png, reason, detail),
            Err(e) => {
                eprintln!("[record] {reason}: screencap failed ({e}); nothing saved");
                None
            }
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
        if self.throttled(&reason, now_ms) {
            return None;
        }
        std::fs::create_dir_all(&self.dir).ok()?;
        let path = self.dir.join(format!("{now_ms}_{reason}.png"));
        std::fs::write(&path, png).ok()?;
        self.last.insert(reason.clone(), now_ms);
        let detail = detail.replace(['\n', '\t'], " ");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join("index.log"))
        {
            let _ = writeln!(f, "{now_ms}\t{reason}\t{detail}");
        }
        eprintln!("[record] {reason}: saved {}", path.display());
        self.recorded.push(RecordedUnknown {
            ts_ms: now_ms,
            reason,
            path: path.clone(),
            detail,
        });
        Some(path)
    }
}

/// Reads a device text file (config snapshot) through any transport; as root when `root`
/// is given (app-private files under `/data/data/<pkg>/`).
pub fn read_device_text<T: DeviceTransport + ?Sized>(
    transport: &T,
    root: Option<&RootShell>,
    remote: &str,
) -> Result<String, TransportError> {
    let bytes = match root {
        Some(root) => transport.root_read_file(root, remote)?,
        None => transport.read_file(remote)?,
    };
    Ok(String::from_utf8_lossy(&bytes)
        .trim_start_matches('\u{feff}')
        .to_string())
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
    use crate::transport::mock::{MockTransport, PNG};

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
        let taken = rec.take_recorded();
        assert_eq!(
            taken.iter().map(|r| r.reason.as_str()).collect::<Vec<_>>(),
            ["unknown_screen", "low_ocr_confidence", "unknown_screen"]
        );
        assert_eq!(taken[0].detail, "state=Other focus=Game");
        assert!(rec.take_recorded().is_empty());
        let _ = std::fs::remove_dir_all(&artifacts);
    }

    #[test]
    fn records_screen_through_transport_only_when_not_throttled() {
        let artifacts = temp_dir("screen");
        let mock = MockTransport::new().on("screencap -p", vec![Ok(PNG.to_vec())]);
        let mut rec = UnknownRecorder::new(&artifacts, 10_000);
        let path = rec.record_screen(&mock, 1_000, "unknown_screen", "x");
        assert!(path.as_deref().is_some_and(Path::is_file));
        assert_eq!(
            path.and_then(|p| std::fs::read(p).ok()).as_deref(),
            Some(PNG)
        );
        // Throttled: no second capture at all.
        assert!(rec
            .record_screen(&mock, 2_000, "unknown_screen", "y")
            .is_none());
        assert_eq!(mock.calls().len(), 1);
        // Failed capture saves nothing and does not fail the run.
        let broken = MockTransport::new().text("screencap -p", "not a png");
        assert!(rec.record_screen(&broken, 3_000, "other", "z").is_none());
        assert_eq!(rec.take_recorded().len(), 1);
        let _ = std::fs::remove_dir_all(&artifacts);
    }

    #[test]
    fn reads_config_text_as_root_or_shell_user() {
        let root = RootShell {
            su: Some("su".into()),
        };
        let mock = MockTransport::new().text("cat", "\u{feff}{\"flag\":true}");
        assert_eq!(
            read_device_text(&mock, Some(&root), "/data/data/p/files/frc.json").ok(),
            Some("{\"flag\":true}".to_string())
        );
        assert_eq!(
            read_device_text(&mock, None, "/sdcard/x.json").ok(),
            Some("{\"flag\":true}".to_string())
        );
        assert_eq!(
            mock.calls(),
            [
                "exec_out:su -c 'cat /data/data/p/files/frc.json 2>/dev/null'",
                "exec_out:cat /sdcard/x.json",
            ]
        );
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
