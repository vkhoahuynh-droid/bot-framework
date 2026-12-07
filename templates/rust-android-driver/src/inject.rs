//! Persistent on-device touch injector session (no root needed).
//!
//! The Java helper in `injector/` (built into a dex jar by `injector/build.ps1` or
//! `injector/build.sh`) runs under `app_process` as the adb shell user and injects
//! `MotionEvent`s through `InputManager.injectInputEvent`. One long-lived shell (started
//! through any [`DeviceTransport`]: `adb shell` from the PC, or `su`/Shizuku `rish` on the
//! phone) receives a whole timed gesture per stdin line and plays it back on the device
//! clock, instead of paying one process spawn (~30-40 ms) per touch sample. The helper
//! needs shell (uid 2000) or root rights; a plain app uid cannot inject.
//!
//! Protocol: `PING` -> `OK`; `G t:x:y t:x:y ...` -> `OK <device_ms>`; `Q` quits;
//! failures reply `ERR <reason>` and the helper keeps running.

use crate::humanizer::TimedPoint;
use crate::transport::{shell_quote, DeviceTransport};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// Where the helper jar lives on the device (shell-writable, survives app restarts).
pub const REMOTE_JAR: &str = "/data/local/tmp/bot-inject.jar";
pub const MAIN_CLASS: &str = "bot.inject.Main";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const REPLY_SLACK: Duration = Duration::from_secs(3);

/// Planned vs. measured duration of one gesture; log it for every gesture in live runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GestureReport {
    pub planned_ms: u64,
    /// Duration measured on the device (injector only; equals `wall_ms` otherwise).
    pub device_ms: u64,
    /// Host wall time from sending the gesture until the transport returned.
    pub wall_ms: u64,
}

impl GestureReport {
    /// True when the gesture took longer than `max_ratio` times its plan (plus 50 ms
    /// slack for very short taps). Live E2E should fail on this (see validation.md).
    pub fn too_slow(&self, max_ratio: f32) -> bool {
        self.wall_ms as f32 > self.planned_ms as f32 * max_ratio + 50.0
    }
}

/// Where the helper jar goes on the device and which class is the injector. The default
/// is the template's own helper ([`REMOTE_JAR`], [`MAIN_CLASS`]); bots with their own
/// helper jar (same stdin protocol) set theirs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectorSpec {
    pub remote_jar: String,
    pub main_class: String,
}

impl Default for InjectorSpec {
    fn default() -> Self {
        Self {
            remote_jar: REMOTE_JAR.to_string(),
            main_class: MAIN_CLASS.to_string(),
        }
    }
}

impl InjectorSpec {
    /// Device-side command that starts the persistent injector.
    pub fn command(&self) -> String {
        format!(
            "CLASSPATH={} exec app_process / {}",
            shell_quote(&self.remote_jar),
            shell_quote(&self.main_class)
        )
    }

    /// Pushes a locally built helper jar to [`Self::remote_jar`].
    pub fn push_jar<T: DeviceTransport + ?Sized>(
        &self,
        transport: &T,
        local_jar: &Path,
    ) -> Result<(), String> {
        transport
            .push(local_jar, &self.remote_jar)
            .map_err(|e| format!("push {} to {}: {e}", local_jar.display(), self.remote_jar))
    }
}

/// Pushes a locally built helper jar to [`REMOTE_JAR`]. To ship a single binary, embed it
/// with `include_bytes!` and write it to a temp file before calling this.
pub fn push_jar<T: DeviceTransport + ?Sized>(
    transport: &T,
    local_jar: &Path,
) -> Result<(), String> {
    InjectorSpec::default().push_jar(transport, local_jar)
}

/// Device-side command that starts the default persistent injector.
pub fn injector_command() -> String {
    InjectorSpec::default().command()
}

pub struct Injector {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    /// `device=<id>` reported by the helper (the real touchscreen it impersonates).
    pub touch_device: String,
}

impl std::fmt::Debug for Injector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Injector")
            .field("pid", &self.child.id())
            .field("touch_device", &self.touch_device)
            .finish()
    }
}

impl Injector {
    /// Pushes `local_jar`, starts the default helper through `transport` and waits for
    /// `READY`.
    pub fn start<T: DeviceTransport + ?Sized>(
        transport: &T,
        local_jar: &Path,
    ) -> Result<Self, String> {
        Self::start_with(transport, local_jar, &InjectorSpec::default())
    }

    /// Like [`Self::start`] with a custom jar location and main class.
    pub fn start_with<T: DeviceTransport + ?Sized>(
        transport: &T,
        local_jar: &Path,
        spec: &InjectorSpec,
    ) -> Result<Self, String> {
        spec.push_jar(transport, local_jar)?;
        let mut child = transport
            .spawn_shell(&spec.command())
            .map_err(|e| format!("spawn injector: {e}"))?;
        let stdin = child.stdin.take().ok_or("injector stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("injector stdout unavailable")?;

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line.trim().to_string()).is_err() {
                    break;
                }
            }
        });

        let mut inj = Self {
            child,
            stdin,
            lines: rx,
            touch_device: String::new(),
        };
        let ready = inj.next_line(STARTUP_TIMEOUT)?;
        let Some(rest) = ready.strip_prefix("READY") else {
            return Err(format!("injector did not start: {ready}"));
        };
        inj.touch_device = rest.trim().to_string();
        inj.ping()
            .map_err(|e| format!("injector ping failed: {e}"))?;
        Ok(inj)
    }

    fn next_line(&mut self, timeout: Duration) -> Result<String, String> {
        loop {
            match self.lines.recv_timeout(timeout) {
                Ok(line) if line.is_empty() => continue,
                Ok(line) => return Ok(line),
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!("injector reply timeout after {timeout:?}"))
                }
                Err(RecvTimeoutError::Disconnected) => return Err("injector exited".to_string()),
            }
        }
    }

    fn request(&mut self, cmd: &str, timeout: Duration) -> Result<String, String> {
        self.stdin
            .write_all(cmd.as_bytes())
            .and_then(|()| self.stdin.write_all(b"\n"))
            .and_then(|()| self.stdin.flush())
            .map_err(|e| format!("injector write: {e}"))?;
        let reply = self.next_line(timeout)?;
        if reply.starts_with("OK") {
            Ok(reply)
        } else {
            Err(reply)
        }
    }

    /// Plays a timed gesture and blocks until the finger is lifted.
    pub fn gesture(&mut self, pts: &[TimedPoint]) -> Result<GestureReport, String> {
        let cmd = encode_gesture(pts).ok_or("gesture needs at least 2 points")?;
        let planned_ms = pts.last().map_or(0, |p| u64::from(p.t_ms));
        let started = Instant::now();
        let reply = self.request(&cmd, Duration::from_millis(planned_ms) + REPLY_SLACK)?;
        let wall_ms = started.elapsed().as_millis() as u64;
        let device_ms = reply
            .strip_prefix("OK")
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(wall_ms);
        Ok(GestureReport {
            planned_ms,
            device_ms,
            wall_ms,
        })
    }

    pub fn ping(&mut self) -> Result<(), String> {
        self.request("PING", REPLY_SLACK).map(|_| ())
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        let _ = self.stdin.write_all(b"Q\n");
        let _ = self.stdin.flush();
        thread::sleep(Duration::from_millis(50));
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Encodes `G t:x:y ...`; times are clamped non-decreasing and coordinates to >= 0.
pub fn encode_gesture(pts: &[TimedPoint]) -> Option<String> {
    if pts.len() < 2 {
        return None;
    }
    let mut cmd = String::with_capacity(pts.len() * 14 + 2);
    cmd.push('G');
    let mut last_t = 0u32;
    for p in pts {
        last_t = last_t.max(p.t_ms);
        let _ = write!(cmd, " {}:{}:{}", last_t, p.x.max(0), p.y.max(0));
    }
    Some(cmd)
}

/// Thins a timed gesture for slow per-sample transports (`input`, `sendevent`): keeps the
/// first and last samples and any sample at least `min_gap_ms` after the previously kept
/// one, dropping consecutive duplicates.
pub fn decimate(pts: &[TimedPoint], min_gap_ms: u32) -> Vec<(i32, i32)> {
    let mut out: Vec<(i32, i32)> = Vec::new();
    let mut last_t: Option<u32> = None;
    for (i, p) in pts.iter().enumerate() {
        let is_edge = i == 0 || i + 1 == pts.len();
        let due = last_t.is_none_or(|lt| p.t_ms >= lt + min_gap_ms);
        if (is_edge || due) && out.last() != Some(&(p.x, p.y)) {
            out.push((p.x, p.y));
            last_t = Some(p.t_ms);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::mock::MockTransport;

    fn tp(x: i32, y: i32, t_ms: u32) -> TimedPoint {
        TimedPoint { x, y, t_ms }
    }

    #[test]
    fn encodes_monotonic_gesture() {
        let g = [
            tp(10, 20, 0),
            tp(-3, 25, 40),
            tp(30, 25, 35),
            tp(30, 25, 80),
        ];
        assert_eq!(
            encode_gesture(&g).as_deref(),
            Some("G 0:10:20 40:0:25 40:30:25 80:30:25")
        );
        assert_eq!(encode_gesture(&g[..1]), None);
    }

    #[test]
    fn starts_helper_through_the_transport() {
        assert_eq!(
            injector_command(),
            "CLASSPATH=/data/local/tmp/bot-inject.jar exec app_process / bot.inject.Main"
        );
        let mock = MockTransport::new();
        let err = Injector::start(&mock, Path::new("bot-inject.jar")).err();
        assert!(err.is_some_and(|e| e.starts_with("spawn injector:")));
        assert_eq!(
            mock.calls(),
            [
                "push:bot-inject.jar->/data/local/tmp/bot-inject.jar".to_string(),
                format!("spawn:{}", injector_command()),
            ]
        );
    }

    #[test]
    fn custom_spec_changes_jar_and_class() {
        let spec = InjectorSpec {
            remote_jar: "/data/local/tmp/fw-inject.jar".into(),
            main_class: "com.fillwords.inject.Main".into(),
        };
        assert_eq!(
            spec.command(),
            "CLASSPATH=/data/local/tmp/fw-inject.jar exec app_process / com.fillwords.inject.Main"
        );
        let mock = MockTransport::new();
        assert!(Injector::start_with(&mock, Path::new("fw.jar"), &spec).is_err());
        assert_eq!(
            mock.calls(),
            [
                "push:fw.jar->/data/local/tmp/fw-inject.jar".to_string(),
                format!("spawn:{}", spec.command()),
            ]
        );
    }

    #[test]
    fn decimates_by_time_and_keeps_endpoints() {
        let g: Vec<TimedPoint> = (0..10).map(|i| tp(i * 10, 0, i as u32 * 14)).collect();
        let d = decimate(&g, 40);
        assert_eq!(d.first(), Some(&(0, 0)));
        assert_eq!(d.last(), Some(&(90, 0)));
        assert!(d.len() < g.len());
    }

    #[test]
    fn flags_slow_gestures() {
        let ok = GestureReport {
            planned_ms: 480,
            device_ms: 482,
            wall_ms: 484,
        };
        assert!(!ok.too_slow(1.5));
        let slow = GestureReport {
            wall_ms: 3700,
            ..ok
        };
        assert!(slow.too_slow(1.5));
    }
}
