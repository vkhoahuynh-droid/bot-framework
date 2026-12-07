//! Root data oracle: read the running game's already-decrypted data from its heap
//! (read-only) instead of reconstructing it from pixels.
//!
//! `injector/src/bot/inject/MemScan.java` runs as root under `app_process`, scans the
//! game's anonymous rw-p mappings for balanced ASCII JSON objects with a given prefix,
//! prints one per line and finishes with `DONE objects=N scanned_mb=M ms=T`.
//! [`OracleCache`] keeps the results per app `versionCode`, merges new scans and never
//! shrinks. Rescan when a fresh on-screen state is missing from the cache (servers can
//! replace content without an app update).

use crate::inject::REMOTE_JAR;
use crate::transport::{DeviceTransport, RootShell, TransportError};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub const SCAN_CLASS: &str = "bot.inject.MemScan";

/// Result of one heap scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanResult {
    pub objects: Vec<String>,
    /// The `DONE ...` summary line (absent if the scanner was cut off).
    pub summary: Option<String>,
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Builds the root command for [`scan_heap_json`]. `prefix` must start with `{`.
pub fn scan_command(
    pid: u32,
    prefix: &str,
    contains: Option<&str>,
    max_object: usize,
) -> Option<String> {
    if !prefix.starts_with('{') || max_object < 16 {
        return None;
    }
    Some(format!(
        "CLASSPATH={REMOTE_JAR} app_process / {SCAN_CLASS} {pid} {} {} {max_object}",
        hex(prefix.as_bytes()),
        contains.map_or_else(|| "-".to_string(), |c| hex(c.as_bytes())),
    ))
}

pub fn parse_scan_output(out: &str) -> ScanResult {
    let mut objects = Vec::new();
    let mut summary = None;
    for line in out.lines().map(str::trim) {
        if line.starts_with("DONE ") {
            summary = Some(line.to_string());
        } else if line.starts_with('{') {
            objects.push(line.to_string());
        }
    }
    ScanResult { objects, summary }
}

/// Scans `pid`'s heap as root through any transport (`AdbClient` from the PC, or a
/// `LocalDevice` on the phone). The helper jar must already be on the device
/// (`inject::push_jar`). Typical cost: a few seconds for a Unity game.
pub fn scan_heap_json<T: DeviceTransport + ?Sized>(
    transport: &T,
    root: &RootShell,
    pid: u32,
    prefix: &str,
    contains: Option<&str>,
    max_object: usize,
) -> Result<ScanResult, TransportError> {
    let cmd = scan_command(pid, prefix, contains, max_object).ok_or_else(|| {
        TransportError::CommandFailed {
            status: None,
            stderr: format!("invalid scan prefix {prefix:?} or max_object {max_object}"),
        }
    })?;
    let out = transport.root_shell(root, &cmd)?;
    if let Some(err) = out.lines().find(|l| l.starts_with("ERR")) {
        return Err(TransportError::CommandFailed {
            status: None,
            stderr: err.to_string(),
        });
    }
    Ok(parse_scan_output(&out))
}

/// Line-per-object cache keyed by package and `versionCode`. Keep it out of git.
#[derive(Debug)]
pub struct OracleCache {
    path: PathBuf,
    entries: BTreeSet<String>,
}

impl OracleCache {
    pub fn path_for(dir: &Path, package: &str, version_code: &str) -> PathBuf {
        dir.join(format!("{package}-{version_code}.jsonl"))
    }

    /// Loads the cache (empty when missing).
    pub fn load(dir: &Path, package: &str, version_code: &str) -> Self {
        let path = Self::path_for(dir, package, version_code);
        let entries = std::fs::read_to_string(&path)
            .map(|s| {
                s.lines()
                    .map(|l| l.trim_start_matches('\u{feff}').trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self { path, entries }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(String::as_str)
    }

    /// Adds new objects (never removes) and saves when anything was added.
    /// Returns how many were new.
    pub fn merge(&mut self, objects: impl IntoIterator<Item = String>) -> std::io::Result<usize> {
        let before = self.entries.len();
        self.entries
            .extend(objects.into_iter().filter(|o| !o.trim().is_empty()));
        let added = self.entries.len() - before;
        if added > 0 {
            if let Some(parent) = self.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut text = String::new();
            for e in &self.entries {
                text.push_str(e);
                text.push('\n');
            }
            std::fs::write(&self.path, text)?;
        }
        Ok(added)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::MockTransport;

    #[test]
    fn builds_hex_scan_command() {
        let cmd = scan_command(1234, "{\"width\":", Some("\"words\":{"), 4096);
        assert_eq!(
            cmd.as_deref(),
            Some("CLASSPATH=/data/local/tmp/bot-inject.jar app_process / bot.inject.MemScan 1234 7b227769647468223a 22776f726473223a7b 4096")
        );
        assert!(scan_command(1, "width", None, 4096).is_none());
        assert!(scan_command(1, "{", None, 4096).is_some_and(|c| c.contains(" 7b - 4096")));
    }

    #[test]
    fn parses_scanner_output() {
        let out = "{\"width\":3}\r\nnoise\n{\"width\":4}\nDONE objects=2 scanned_mb=310 ms=3400\n";
        let r = parse_scan_output(out);
        assert_eq!(r.objects, vec!["{\"width\":3}", "{\"width\":4}"]);
        assert_eq!(
            r.summary.as_deref(),
            Some("DONE objects=2 scanned_mb=310 ms=3400")
        );
    }

    #[test]
    fn scans_heap_as_root_through_a_transport() {
        let root = RootShell {
            su: Some("su".into()),
        };
        let cmd = scan_command(77, "{\"w\":", None, 4096).unwrap_or_default();
        let mock = MockTransport::new().text(
            "MemScan",
            "{\"w\":1}\nDONE objects=1 scanned_mb=12 ms=900\n",
        );
        let r = scan_heap_json(&mock, &root, 77, "{\"w\":", None, 4096);
        assert_eq!(
            r.ok().map(|r| r.objects),
            Some(vec!["{\"w\":1}".to_string()])
        );
        assert_eq!(mock.calls(), [format!("shell:{}", root.wrap(&cmd))]);

        let failing = MockTransport::new().text("MemScan", "ERR no such pid\n");
        assert!(matches!(
            scan_heap_json(&failing, &root, 77, "{\"w\":", None, 4096),
            Err(TransportError::CommandFailed { stderr, .. }) if stderr == "ERR no such pid"
        ));
        // Invalid input never reaches the device.
        let untouched = MockTransport::new();
        assert!(scan_heap_json(&untouched, &root, 77, "w", None, 4096).is_err());
        assert!(untouched.calls().is_empty());
    }

    #[test]
    fn cache_merges_and_never_shrinks() {
        let dir = std::env::temp_dir().join(format!("adds-oracle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut c = OracleCache::load(&dir, "com.example.game", "300871");
        assert!(c.is_empty());
        assert_eq!(
            c.merge(["{\"a\":1}".to_string(), "{\"b\":2}".to_string()])
                .ok(),
            Some(2)
        );
        // A later partial scan adds what is new and keeps the rest.
        assert_eq!(
            c.merge(["{\"b\":2}".to_string(), "{\"c\":3}".to_string()])
                .ok(),
            Some(1)
        );
        let reloaded = OracleCache::load(&dir, "com.example.game", "300871");
        assert_eq!(reloaded.len(), 3);
        // Another versionCode is a separate cache.
        assert!(OracleCache::load(&dir, "com.example.game", "300872").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
