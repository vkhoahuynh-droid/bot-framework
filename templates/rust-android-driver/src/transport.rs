//! Device transport: the same bot code drives a phone from two places.
//!
//! - `windows-adb`: [`crate::adb::AdbTransport`] runs every command through
//!   `adb -s <serial> shell|exec-out|push` from the PC.
//! - `android-local`: [`LocalShellTransport`] runs on the phone itself and starts the
//!   commands directly: plain `sh`, a root shell through `su` (Magisk, KernelSU, MuMu
//!   `mu_bak`), or a Shizuku shell through `rish` (shell uid without root).
//!
//! Everything above this layer (input driver, injector, root oracle, self-recording,
//! focus and ad handling) only talks to [`DeviceTransport`]. Human logs go to stderr;
//! nothing here writes to stdout, which belongs to the run protocol's JSON events.

use crate::adb::{parse_focus, parse_version_code, Focus};
use crate::contract::Platform;
use std::fmt;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::Duration;

/// su binaries tried in order: MuMu (`mu_bak`), Magisk/KernelSU/SuperSU locations, PATH.
pub const SU_CANDIDATES: &[&str] = &[
    "/system/xbin/mu_bak",
    "/system/bin/su",
    "/system/xbin/su",
    "/sbin/su",
    "/debug_ramdisk/su",
    "su",
];

#[derive(Debug)]
pub enum TransportError {
    /// The transport program (adb, sh, su, rish...) could not be started.
    Spawn {
        path: String,
        source: io::Error,
    },
    CommandFailed {
        status: Option<i32>,
        stderr: String,
    },
    InvalidScreencap {
        len: usize,
    },
    RootUnavailable,
    Injector(String),
    /// A host-side file operation (reading a jar to push, writing a pulled file) failed.
    Io {
        context: String,
        source: io::Error,
    },
    /// A WebDriverAgent request failed (`windows-ios`): HTTP error status (`status`), a WDA
    /// error payload, or a malformed/unexpected response (`status: None`).
    Wda {
        status: Option<u16>,
        message: String,
    },
    /// The operation does not exist on this platform (e.g. a shell command on
    /// `windows-ios`, or input mode `wda` on Android).
    Unsupported(String),
    /// A caller-supplied value (e.g. a package name) is malformed; nothing was sent.
    InvalidArgument(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn { path, source } => write!(f, "failed to spawn {path}: {source}"),
            Self::CommandFailed { status, stderr } => {
                write!(f, "device command failed (status {status:?}): {stderr}")
            }
            Self::InvalidScreencap { len } => write!(f, "invalid screencap output ({len} bytes)"),
            Self::RootUnavailable => write!(f, "root requested but unavailable on target"),
            Self::Injector(e) => write!(f, "touch injector failed: {e}"),
            Self::Io { context, source } => write!(f, "{context}: {source}"),
            Self::Wda {
                status: Some(s),
                message,
            } => write!(f, "WDA request failed (HTTP {s}): {message}"),
            Self::Wda {
                status: None,
                message,
            } => write!(f, "WDA request failed: {message}"),
            Self::Unsupported(what) => write!(f, "unsupported on this platform: {what}"),
            Self::InvalidArgument(what) => write!(f, "invalid argument: {what}"),
        }
    }
}

impl std::error::Error for TransportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spawn { source, .. } | Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// How to run a command as root on the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootShell {
    /// `None` when the transport's shell is already `uid=0`; otherwise the su binary.
    pub su: Option<String>,
}

impl RootShell {
    /// Wraps `cmd` so it runs as root inside the transport's shell (quoting handled here).
    pub fn wrap(&self, cmd: &str) -> String {
        match &self.su {
            Some(su) => format!("{} -c {}", shell_quote(su), shell_quote(cmd)),
            None => format!("sh -c {}", shell_quote(cmd)),
        }
    }
}

/// Quotes `s` for a POSIX shell (device side). Safe tokens are left as they are.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b':' | b'=')
        })
    {
        return s.to_string();
    }
    let escaped = s.replace('\'', "'\"'\"'");
    format!("'{escaped}'")
}

/// True for a Java identifier made of ASCII letters, digits, `_` (and `$` when allowed),
/// not starting with a digit.
fn is_identifier(seg: &str, allow_dollar: bool) -> bool {
    let mut bytes = seg.bytes();
    matches!(bytes.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_' || (allow_dollar && b == b'$'))
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || (allow_dollar && b == b'$'))
}

/// Rejects anything that is not a plain Android package name (`com.example.game`), so a
/// bad manifest value can never reach a device shell command.
pub fn validate_package_name(package: &str) -> Result<(), TransportError> {
    if !package.is_empty() && package.split('.').all(|seg| is_identifier(seg, false)) {
        Ok(())
    } else {
        Err(TransportError::InvalidArgument(format!(
            "invalid Android package name {package:?}"
        )))
    }
}

/// Picks the `<package>/<activity>` component from `cmd package resolve-activity --brief`
/// output (`priority=0 preferredOrder=0 ...` then the component on the last line). Returns
/// `None` for "No activity found", a component of another package (e.g. the system
/// chooser) or anything that is not a well-formed class name.
pub fn parse_resolved_component(out: &str, package: &str) -> Option<String> {
    let line = out
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && l.contains('/'))?;
    let (pkg, activity) = line.split_once('/')?;
    let class = activity.strip_prefix('.').unwrap_or(activity);
    let valid_class = !class.is_empty() && class.split('.').all(|seg| is_identifier(seg, true));
    (pkg == package && valid_class).then(|| line.to_string())
}

/// `am start` can exit 0 while printing `Error: ...` (unknown component, no activity);
/// treat that as a failure. `Warning: Activity not started, its current task has been
/// brought to the front` is success.
fn check_am_start(out: &str) -> Result<(), TransportError> {
    match out.lines().map(str::trim).find(|l| l.starts_with("Error")) {
        Some(err) => Err(TransportError::CommandFailed {
            status: None,
            stderr: err.to_string(),
        }),
        None => Ok(()),
    }
}

/// Runs a prepared process and returns its output, failing on a non-zero exit status.
pub(crate) fn run_checked(mut cmd: Command, program: &str) -> Result<Output, TransportError> {
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|source| TransportError::Spawn {
            path: program.to_string(),
            source,
        })?;
    if !out.status.success() {
        return Err(TransportError::CommandFailed {
            status: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(out)
}

/// One way of reaching a device's shell. Required methods are the raw primitives; the
/// provided methods (screencap, root detection, focus, files...) build on them, so a
/// transport only implements the primitives.
pub trait DeviceTransport {
    /// Which manifest platform this transport serves.
    fn platform(&self) -> Platform;

    /// Short label for logs and events (`adb:127.0.0.1:16384`, `local:su`...).
    fn describe(&self) -> String;

    /// Runs `cmd` in the device shell and returns stdout as text; non-zero exit is an error.
    fn shell(&self, cmd: &str) -> Result<String, TransportError>;

    /// Runs `cmd` and returns raw stdout bytes (binary-safe, e.g. `screencap -p`).
    fn exec_out(&self, cmd: &str) -> Result<Vec<u8>, TransportError>;

    /// Starts a long-lived shell command with piped stdin/stdout and discarded stderr
    /// (the persistent injector).
    fn spawn_shell(&self, cmd: &str) -> Result<Child, TransportError>;

    /// Copies a host-local file to `remote` on the device.
    fn push(&self, local: &Path, remote: &str) -> Result<(), TransportError>;

    /// Recovers from a transient drop. A no-op where there is no connection.
    fn reconnect(&self) -> Result<(), TransportError> {
        Ok(())
    }

    /// su binary to try before [`SU_CANDIDATES`] (from `--su`).
    fn preferred_su(&self) -> Option<&str> {
        None
    }

    /// Reads a device file as the transport's user.
    fn read_file(&self, remote: &str) -> Result<Vec<u8>, TransportError> {
        self.exec_out(&format!("cat {}", shell_quote(remote)))
    }

    /// Copies a device file to `local` on the host (creating parent directories).
    fn pull(&self, remote: &str, local: &Path) -> Result<(), TransportError> {
        let bytes = self.read_file(remote)?;
        let io_err = |source| TransportError::Io {
            context: format!("write {}", local.display()),
            source,
        };
        if let Some(parent) = local.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(io_err)?;
        }
        std::fs::write(local, bytes).map_err(io_err)
    }

    /// PNG bytes of the current screen, validated by signature.
    fn screencap_png(&self) -> Result<Vec<u8>, TransportError> {
        let bytes = self.exec_out("screencap -p")?;
        if bytes.len() < 8 || &bytes[..4] != b"\x89PNG" {
            return Err(TransportError::InvalidScreencap { len: bytes.len() });
        }
        Ok(bytes)
    }

    /// Screencap with a single bounded reconnect retry on transient drops.
    fn screencap_png_with_reconnect(&self, backoff: Duration) -> Result<Vec<u8>, TransportError> {
        match self.screencap_png() {
            Ok(bytes) => Ok(bytes),
            Err(err) => {
                eprintln!(
                    "[transport] screencap failed on {} ({err}), reconnecting once...",
                    self.describe()
                );
                let _ = self.reconnect();
                thread::sleep(backoff);
                self.screencap_png()
            }
        }
    }

    /// Finds a way to run commands as root: the shell is already uid 0, or a working su
    /// ([`Self::preferred_su`] first, then [`SU_CANDIDATES`]).
    fn detect_root(&self) -> Option<RootShell> {
        let is_root = |out: Result<String, TransportError>| out.is_ok_and(|o| o.contains("uid=0("));
        if is_root(self.shell("id")) {
            return Some(RootShell { su: None });
        }
        let preferred = self.preferred_su().map(str::to_string);
        preferred
            .into_iter()
            .chain(SU_CANDIDATES.iter().map(|s| (*s).to_string()))
            .find(|su| is_root(self.shell(&format!("{} -c id", shell_quote(su)))))
            .map(|su| RootShell { su: Some(su) })
    }

    /// Runs `cmd` as root and returns stdout.
    fn root_shell(&self, root: &RootShell, cmd: &str) -> Result<String, TransportError> {
        self.shell(&root.wrap(cmd))
    }

    /// Reads a device file as root (e.g. `/data/data/<pkg>/files/...`).
    ///
    /// Redirects stderr (`2>/dev/null`) so `su` wrappers that merge stderr into stdout do
    /// not look like file data. When the first read fails or returns empty (e.g. KernelSU's
    /// "Inherited" mount namespace + Android 11+ app-data isolation hiding `/data/data/`),
    /// retries in PID 1's global mount namespace via `nsenter -t 1 -m --`.
    fn root_read_file(&self, root: &RootShell, remote: &str) -> Result<Vec<u8>, TransportError> {
        let cat_cmd = format!("cat {} 2>/dev/null", shell_quote(remote));
        match self.exec_out(&root.wrap(&cat_cmd)) {
            Ok(bytes) if !bytes.is_empty() => Ok(bytes),
            first => {
                let ns_cmd = format!("nsenter -t 1 -m -- {cat_cmd}");
                match self.exec_out(&root.wrap(&ns_cmd)) {
                    Ok(bytes) => Ok(bytes),
                    Err(_) => first,
                }
            }
        }
    }

    /// Current focus classified against the game's package and activities.
    fn focus(&self, package: &str, game_activities: &[&str]) -> Result<Focus, TransportError> {
        let out = self.shell("dumpsys window | grep -E 'mCurrentFocus|mFocusedApp'")?;
        Ok(parse_focus(&out, package, game_activities))
    }

    /// Brings the game's task to the front (also how to leave a store redirect).
    ///
    /// Never uses `monkey -p <pkg> ... 1`: the monkey tool calls
    /// `IWindowManager.thawRotation()` on startup, which writes
    /// `accelerometer_rotation=1` and turns the user's Auto-rotate ON every time a bot
    /// starts. Instead this resolves the launcher activity
    /// (`cmd package resolve-activity --brief`) and starts it with `am start -n`; if that
    /// cannot resolve a component of `package`, it falls back to an implicit
    /// `am start -a MAIN -c LAUNCHER -p <pkg>`. `am start` without `-W` returns as soon as
    /// the intent is delivered (an already running task is just brought to the front).
    fn launch(&self, package: &str) -> Result<(), TransportError> {
        validate_package_name(package)?;
        let pkg = shell_quote(package);
        let resolved = self
            .shell(&format!(
                "cmd package resolve-activity --brief -c android.intent.category.LAUNCHER {pkg}"
            ))
            .ok()
            .and_then(|out| parse_resolved_component(&out, package));
        let cmd = match resolved {
            Some(component) => format!("am start -n {}", shell_quote(&component)),
            None => format!(
                "am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -p {pkg}"
            ),
        };
        check_am_start(&self.shell(&cmd)?)
    }

    fn pidof(&self, package: &str) -> Option<u32> {
        self.shell(&format!("pidof {}", shell_quote(package)))
            .ok()?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    }

    /// Installed `versionCode`; key caches and oracle data by it.
    fn version_code(&self, package: &str) -> Option<String> {
        let out = self
            .shell(&format!("dumpsys package {}", shell_quote(package)))
            .ok()?;
        parse_version_code(&out)
    }

    fn keyevent_back(&self) -> Result<(), TransportError> {
        self.shell("input keyevent 4")?;
        Ok(())
    }
}

/// Lets bots pick the transport at runtime (`Device<Box<dyn DeviceTransport>>`).
impl<T: DeviceTransport + ?Sized> DeviceTransport for Box<T> {
    fn platform(&self) -> Platform {
        (**self).platform()
    }
    fn describe(&self) -> String {
        (**self).describe()
    }
    fn shell(&self, cmd: &str) -> Result<String, TransportError> {
        (**self).shell(cmd)
    }
    fn exec_out(&self, cmd: &str) -> Result<Vec<u8>, TransportError> {
        (**self).exec_out(cmd)
    }
    fn spawn_shell(&self, cmd: &str) -> Result<Child, TransportError> {
        (**self).spawn_shell(cmd)
    }
    fn push(&self, local: &Path, remote: &str) -> Result<(), TransportError> {
        (**self).push(local, remote)
    }
    fn reconnect(&self) -> Result<(), TransportError> {
        (**self).reconnect()
    }
    fn preferred_su(&self) -> Option<&str> {
        (**self).preferred_su()
    }
}

/// How an on-device bot reaches a shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalShell {
    /// `sh -c <cmd>` as the bot's own user (fine when the manager already runs it as
    /// shell or root; an app uid cannot screencap or inject).
    Direct { sh: String },
    /// `<su> -c <cmd>`: every command runs as root (`su`, `/system/xbin/mu_bak`...).
    Su { su: String },
    /// `<rish> -c <cmd>`: Shizuku shell (uid 2000, no root).
    Shizuku { rish: String },
    /// Any wrapper: `<program> <args...> <cmd>`.
    Custom { program: String, args: Vec<String> },
}

impl LocalShell {
    pub fn program(&self) -> &str {
        match self {
            Self::Direct { sh } => sh,
            Self::Su { su } => su,
            Self::Shizuku { rish } => rish,
            Self::Custom { program, .. } => program,
        }
    }

    /// Full argv (program first) that runs `cmd`.
    pub fn argv(&self, cmd: &str) -> Vec<String> {
        let mut argv = vec![self.program().to_string()];
        match self {
            Self::Custom { args, .. } => argv.extend(args.iter().cloned()),
            _ => argv.push("-c".to_string()),
        }
        argv.push(cmd.to_string());
        argv
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Direct { .. } => "sh",
            Self::Su { .. } => "su",
            Self::Shizuku { .. } => "shizuku",
            Self::Custom { .. } => "custom",
        }
    }
}

/// `android-local` transport: runs shell commands on the device the bot runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalShellTransport {
    pub shell: LocalShell,
    pub preferred_su: Option<String>,
}

impl LocalShellTransport {
    pub fn new(shell: LocalShell) -> Self {
        Self {
            shell,
            preferred_su: None,
        }
    }

    /// Plain `sh` (`/system/bin/sh` on Android is on PATH as `sh`).
    pub fn direct() -> Self {
        Self::new(LocalShell::Direct {
            sh: "sh".to_string(),
        })
    }

    /// Root shell through `su` (pass e.g. `su` or `/system/xbin/mu_bak`).
    pub fn su(su: impl Into<String>) -> Self {
        let su = su.into();
        Self {
            preferred_su: Some(su.clone()),
            shell: LocalShell::Su { su },
        }
    }

    /// Shizuku shell through `rish` (or any wrapper with the same `-c` contract).
    pub fn shizuku(rish: impl Into<String>) -> Self {
        Self::new(LocalShell::Shizuku { rish: rish.into() })
    }

    pub fn with_preferred_su(mut self, su: impl Into<String>) -> Self {
        self.preferred_su = Some(su.into());
        self
    }

    /// Builds the process that runs `cmd` (stdio not configured).
    pub fn command(&self, cmd: &str) -> Command {
        let argv = self.shell.argv(cmd);
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]);
        c
    }

    /// Device-side command that writes stdin to `remote` (used by [`DeviceTransport::push`]
    /// so the copy runs with the shell's rights, not the bot's).
    pub fn push_command(remote: &str) -> String {
        format!("cat > {}", shell_quote(remote))
    }
}

impl DeviceTransport for LocalShellTransport {
    fn platform(&self) -> Platform {
        Platform::AndroidLocal
    }

    fn describe(&self) -> String {
        format!("local:{}", self.shell.label())
    }

    fn shell(&self, cmd: &str) -> Result<String, TransportError> {
        let out = run_checked(self.command(cmd), self.shell.program())?;
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    }

    fn exec_out(&self, cmd: &str) -> Result<Vec<u8>, TransportError> {
        Ok(run_checked(self.command(cmd), self.shell.program())?.stdout)
    }

    fn spawn_shell(&self, cmd: &str) -> Result<Child, TransportError> {
        self.command(cmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|source| TransportError::Spawn {
                path: self.shell.program().to_string(),
                source,
            })
    }

    fn push(&self, local: &Path, remote: &str) -> Result<(), TransportError> {
        let bytes = std::fs::read(local).map_err(|source| TransportError::Io {
            context: format!("read {}", local.display()),
            source,
        })?;
        let mut child = self
            .command(&Self::push_command(remote))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| TransportError::Spawn {
                path: self.shell.program().to_string(),
                source,
            })?;
        let write_result = child
            .stdin
            .take()
            .map_or(Ok(()), |mut stdin| stdin.write_all(&bytes));
        let out = child
            .wait_with_output()
            .map_err(|source| TransportError::Io {
                context: format!("push {remote}"),
                source,
            })?;
        if !out.status.success() {
            return Err(TransportError::CommandFailed {
                status: out.status.code(),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
            });
        }
        write_result.map_err(|source| TransportError::Io {
            context: format!("push {remote}"),
            source,
        })
    }

    fn preferred_su(&self) -> Option<&str> {
        self.preferred_su.as_deref()
    }
}

/// Scripted transport for host tests (no device, no processes).
#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    /// Response for a matching command: stdout bytes or a failing exit status.
    pub type Reply = Result<Vec<u8>, i32>;

    #[derive(Default)]
    pub struct MockTransport {
        /// `(substring, replies)`; the first rule whose substring occurs in the command
        /// answers. Replies are consumed in order; the last one repeats.
        rules: RefCell<Vec<(String, VecDeque<Reply>)>>,
        /// Every call: `shell:<cmd>`, `exec_out:<cmd>`, `spawn:<cmd>`, `push:<local>-><remote>`.
        pub calls: RefCell<Vec<String>>,
        pub su: Option<String>,
    }

    impl MockTransport {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn on(self, pattern: &str, replies: Vec<Reply>) -> Self {
            self.rules
                .borrow_mut()
                .push((pattern.to_string(), replies.into()));
            self
        }

        pub fn text(self, pattern: &str, out: &str) -> Self {
            self.on(pattern, vec![Ok(out.as_bytes().to_vec())])
        }

        pub fn calls(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }

        fn answer(&self, kind: &str, cmd: &str) -> Result<Vec<u8>, TransportError> {
            self.calls.borrow_mut().push(format!("{kind}:{cmd}"));
            let mut rules = self.rules.borrow_mut();
            let Some((_, replies)) = rules.iter_mut().find(|(p, _)| cmd.contains(p.as_str()))
            else {
                return Err(TransportError::CommandFailed {
                    status: Some(127),
                    stderr: format!("mock: no rule for {cmd:?}"),
                });
            };
            let reply = if replies.len() > 1 {
                replies.pop_front()
            } else {
                replies.front().cloned()
            };
            match reply {
                Some(Ok(bytes)) => Ok(bytes),
                Some(Err(status)) => Err(TransportError::CommandFailed {
                    status: Some(status),
                    stderr: "mock failure".to_string(),
                }),
                None => Ok(Vec::new()),
            }
        }
    }

    impl DeviceTransport for MockTransport {
        fn platform(&self) -> Platform {
            Platform::WindowsAdb
        }
        fn describe(&self) -> String {
            "mock".to_string()
        }
        fn shell(&self, cmd: &str) -> Result<String, TransportError> {
            self.answer("shell", cmd)
                .map(|b| String::from_utf8_lossy(&b).to_string())
        }
        fn exec_out(&self, cmd: &str) -> Result<Vec<u8>, TransportError> {
            self.answer("exec_out", cmd)
        }
        fn spawn_shell(&self, cmd: &str) -> Result<Child, TransportError> {
            self.calls.borrow_mut().push(format!("spawn:{cmd}"));
            Err(TransportError::Spawn {
                path: "mock".to_string(),
                source: io::Error::new(io::ErrorKind::Unsupported, "mock cannot spawn"),
            })
        }
        fn push(&self, local: &Path, remote: &str) -> Result<(), TransportError> {
            self.calls
                .borrow_mut()
                .push(format!("push:{}->{remote}", local.display()));
            Ok(())
        }
        fn preferred_su(&self) -> Option<&str> {
            self.su.as_deref()
        }
    }

    pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\n-fake-";
}

#[cfg(test)]
mod tests {
    use super::mock::{MockTransport, PNG};
    use super::*;

    #[test]
    fn root_shell_wraps_and_quotes() {
        let su = RootShell {
            su: Some("/system/xbin/mu_bak".to_string()),
        };
        assert_eq!(su.wrap("id"), "/system/xbin/mu_bak -c id");
        assert_eq!(
            su.wrap("cat /data/data/x/files/a b"),
            "/system/xbin/mu_bak -c 'cat /data/data/x/files/a b'"
        );
        let shell_root = RootShell { su: None };
        assert_eq!(
            shell_root.wrap("echo 'hi'"),
            "sh -c 'echo '\"'\"'hi'\"'\"''"
        );
    }

    #[test]
    fn quotes_shell_strings_safely() {
        assert_eq!(shell_quote("/system/xbin/mu_bak"), "/system/xbin/mu_bak");
        assert_eq!(shell_quote("ls -la"), "'ls -la'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("echo 'hi'"), "'echo '\"'\"'hi'\"'\"''");
    }

    #[test]
    fn local_shell_builds_argv_per_mode() {
        let cmd = "screencap -p";
        assert_eq!(
            LocalShellTransport::direct().shell.argv(cmd),
            ["sh", "-c", cmd]
        );
        let su = LocalShellTransport::su("/system/xbin/mu_bak");
        assert_eq!(su.shell.argv(cmd), ["/system/xbin/mu_bak", "-c", cmd]);
        assert_eq!(su.preferred_su(), Some("/system/xbin/mu_bak"));
        assert_eq!(su.describe(), "local:su");
        assert_eq!(su.platform(), Platform::AndroidLocal);
        let rish = LocalShellTransport::shizuku("/data/local/tmp/rish");
        assert_eq!(rish.shell.argv(cmd), ["/data/local/tmp/rish", "-c", cmd]);
        assert_eq!(rish.preferred_su(), None);
        let custom = LocalShellTransport::new(LocalShell::Custom {
            program: "busybox".into(),
            args: vec!["sh".into(), "-c".into()],
        });
        assert_eq!(custom.shell.argv(cmd), ["busybox", "sh", "-c", cmd]);
        assert_eq!(
            LocalShellTransport::push_command("/data/local/tmp/a b.jar"),
            "cat > '/data/local/tmp/a b.jar'"
        );
    }

    #[test]
    fn local_shell_reports_spawn_failure() {
        let t = LocalShellTransport::new(LocalShell::Custom {
            program: "definitely-not-a-real-shell-binary".into(),
            args: vec![],
        });
        assert!(matches!(t.shell("id"), Err(TransportError::Spawn { .. })));
    }

    /// Runs real processes through the host's shell (cmd on Windows, sh elsewhere).
    fn host_shell() -> LocalShellTransport {
        if cfg!(windows) {
            LocalShellTransport::new(LocalShell::Custom {
                program: "cmd".into(),
                args: vec!["/C".into()],
            })
        } else {
            LocalShellTransport::direct()
        }
    }

    #[test]
    fn local_shell_runs_commands_and_checks_status() {
        let t = host_shell();
        assert_eq!(
            t.shell("echo hello").map(|s| s.trim().to_string()).ok(),
            Some("hello".into())
        );
        assert!(matches!(
            t.shell("exit 3"),
            Err(TransportError::CommandFailed {
                status: Some(3),
                ..
            })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn local_shell_pushes_and_pulls_files() {
        let dir = std::env::temp_dir().join(format!("adds-local-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let src = dir.join("src.bin");
        std::fs::write(&src, b"jar\x00bytes").unwrap_or_default();
        let remote = dir.join("remote copy.bin");
        let remote = remote.to_string_lossy().to_string();
        let t = LocalShellTransport::direct();
        assert!(t.push(&src, &remote).is_ok());
        let back = dir.join("back.bin");
        assert!(t.pull(&remote, &back).is_ok());
        assert_eq!(
            std::fs::read(&back).ok().as_deref(),
            Some(&b"jar\x00bytes"[..])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screencap_validates_png_signature() {
        let good = MockTransport::new().on("screencap -p", vec![Ok(PNG.to_vec())]);
        assert_eq!(good.screencap_png().ok().as_deref(), Some(PNG));
        assert_eq!(good.calls(), ["exec_out:screencap -p"]);
        let bad = MockTransport::new().text("screencap -p", "error: closed");
        assert!(matches!(
            bad.screencap_png(),
            Err(TransportError::InvalidScreencap { len: 13 })
        ));
    }

    #[test]
    fn detects_root_via_shell_uid_or_su() {
        let uid0 = MockTransport::new().text("id", "uid=0(root) gid=0(root)");
        assert_eq!(uid0.detect_root(), Some(RootShell { su: None }));

        let mut su = MockTransport::new()
            .text("/opt/su -c id", "uid=0(root)")
            .text("id", "uid=2000(shell)");
        su.su = Some("/opt/su".to_string());
        assert_eq!(
            su.detect_root(),
            Some(RootShell {
                su: Some("/opt/su".into())
            })
        );

        let mumu = MockTransport::new()
            .text("mu_bak -c id", "uid=0(root)")
            .text("id", "uid=2000(shell)");
        assert_eq!(
            mumu.detect_root(),
            Some(RootShell {
                su: Some("/system/xbin/mu_bak".into())
            })
        );

        let none = MockTransport::new().text("id", "uid=2000(shell)");
        assert_eq!(none.detect_root(), None);
        // Probes the shell uid, then every candidate su.
        assert_eq!(none.calls().len(), 1 + SU_CANDIDATES.len());
    }

    #[test]
    fn provided_helpers_build_expected_commands() {
        let t = MockTransport::new()
            .text("pidof", "4321\n")
            .text("dumpsys package", "    versionCode=300871 minSdk=23")
            .text("dumpsys window", "  mCurrentFocus=Window{1 u0 com.example.game/com.unity3d.player.UnityPlayerActivity}")
            .text(
                "resolve-activity",
                "priority=0 preferredOrder=0 match=0x108000 specificIndex=-1 isDefault=false\ncom.example.game/.MainActivity\n",
            )
            .text("am start", "Starting: Intent { cmp=com.example.game/.MainActivity }")
            .text("input keyevent", "")
            .text("cat", "{\"a\":1}");
        assert_eq!(t.pidof("com.example.game"), Some(4321));
        assert_eq!(
            t.version_code("com.example.game").as_deref(),
            Some("300871")
        );
        assert_eq!(
            t.focus("com.example.game", &["UnityPlayer"]).ok(),
            Some(Focus::Game)
        );
        assert!(t.launch("com.example.game").is_ok());
        assert!(t.keyevent_back().is_ok());
        let root = RootShell {
            su: Some("su".into()),
        };
        assert_eq!(
            t.root_read_file(&root, "/data/data/x/files/frc a.json")
                .ok(),
            Some(b"{\"a\":1}".to_vec())
        );
        assert_eq!(
            t.calls(),
            [
                "shell:pidof com.example.game",
                "shell:dumpsys package com.example.game",
                "shell:dumpsys window | grep -E 'mCurrentFocus|mFocusedApp'",
                "shell:cmd package resolve-activity --brief -c android.intent.category.LAUNCHER com.example.game",
                "shell:am start -n com.example.game/.MainActivity",
                "shell:input keyevent 4",
                "exec_out:su -c 'cat '\"'\"'/data/data/x/files/frc a.json'\"'\"' 2>/dev/null'",
            ]
        );
    }

    const LAUNCH_FALLBACK: &str = "shell:am start -a android.intent.action.MAIN -c android.intent.category.LAUNCHER -p com.example.game";
    const RESOLVE: &str = "shell:cmd package resolve-activity --brief -c android.intent.category.LAUNCHER com.example.game";

    #[test]
    fn parses_resolve_activity_output() {
        let pkg = "com.example.game";
        assert_eq!(
            parse_resolved_component(
                "priority=0 preferredOrder=0 match=0x108000\r\ncom.example.game/.MainActivity\r\n",
                pkg
            )
            .as_deref(),
            Some("com.example.game/.MainActivity")
        );
        assert_eq!(
            parse_resolved_component(
                "com.example.game/com.unity3d.player.UnityPlayerActivity",
                pkg
            )
            .as_deref(),
            Some("com.example.game/com.unity3d.player.UnityPlayerActivity")
        );
        assert_eq!(parse_resolved_component("No activity found", pkg), None);
        assert_eq!(parse_resolved_component("", pkg), None);
        // The system chooser or another package is never launched.
        assert_eq!(
            parse_resolved_component("android/com.android.internal.app.ResolverActivity", pkg),
            None
        );
        // Shell metacharacters in the activity are rejected.
        assert_eq!(
            parse_resolved_component("com.example.game/.Main;reboot", pkg),
            None
        );
    }

    #[test]
    fn validates_package_names() {
        assert!(validate_package_name("com.example.game").is_ok());
        assert!(validate_package_name("com.Example_2.game").is_ok());
        for bad in [
            "",
            "com..game",
            "com.1game",
            "com.game;reboot",
            "com game",
            ".com",
        ] {
            assert!(
                matches!(
                    validate_package_name(bad),
                    Err(TransportError::InvalidArgument(_))
                ),
                "{bad:?}"
            );
        }
        let t = MockTransport::new().text("", "");
        assert!(matches!(
            t.launch("com.game; reboot"),
            Err(TransportError::InvalidArgument(_))
        ));
        assert!(t.calls().is_empty());
    }

    #[test]
    fn launch_falls_back_to_implicit_am_start_and_never_uses_monkey() {
        // resolve-activity fails (old Android without `cmd package`).
        let err = MockTransport::new()
            .on("resolve-activity", vec![Err(255)])
            .text(
                "am start",
                "Starting: Intent { act=android.intent.action.MAIN }",
            );
        assert!(err.launch("com.example.game").is_ok());
        assert_eq!(err.calls(), [RESOLVE, LAUNCH_FALLBACK]);

        // resolve-activity finds nothing.
        let empty = MockTransport::new()
            .text("resolve-activity", "No activity found\n")
            .text(
                "am start",
                "Starting: Intent { act=android.intent.action.MAIN }",
            );
        assert!(empty.launch("com.example.game").is_ok());
        assert_eq!(empty.calls(), [RESOLVE, LAUNCH_FALLBACK]);

        // Already running: am start only warns, which is success.
        let running = MockTransport::new()
            .text("resolve-activity", "com.example.game/.MainActivity")
            .text(
                "am start",
                "Starting: Intent { cmp=com.example.game/.MainActivity }\nWarning: Activity not started, its current task has been brought to the front",
            );
        assert!(running.launch("com.example.game").is_ok());

        // `am start` reporting an error is a failure even with exit status 0.
        let broken = MockTransport::new().text("resolve-activity", "").text(
            "am start",
            "Error: Activity not started, unable to resolve Intent",
        );
        assert!(matches!(
            broken.launch("com.example.game"),
            Err(TransportError::CommandFailed { status: None, .. })
        ));

        for t in [&err, &empty, &running, &broken] {
            assert!(t.calls().iter().all(|c| !c.contains("monkey")));
        }
    }

    #[test]
    fn root_read_file_falls_back_to_nsenter_on_empty_or_error() {
        let root = RootShell {
            su: Some("su".into()),
        };
        let path = "/data/data/com.example.game/shared_prefs/p.xml";

        // Error in inherited namespace -> retries via nsenter -t 1 -m.
        let t_err = MockTransport::new()
            .text("nsenter -t 1 -m --", "<map/>")
            .on("cat ", vec![Err(1)]);
        assert_eq!(
            t_err.root_read_file(&root, path).ok(),
            Some(b"<map/>".to_vec())
        );
        assert_eq!(
            t_err.calls(),
            [
                "exec_out:su -c 'cat /data/data/com.example.game/shared_prefs/p.xml 2>/dev/null'",
                "exec_out:su -c 'nsenter -t 1 -m -- cat /data/data/com.example.game/shared_prefs/p.xml 2>/dev/null'",
            ]
        );

        // Empty output in inherited namespace -> retries via nsenter -t 1 -m.
        let t_empty = MockTransport::new()
            .text("nsenter -t 1 -m --", "<map/>")
            .text("cat ", "");
        assert_eq!(
            t_empty.root_read_file(&root, path).ok(),
            Some(b"<map/>".to_vec())
        );
        assert_eq!(t_empty.calls().len(), 2);

        // Non-empty first read does not invoke nsenter.
        let t_ok = MockTransport::new().text("cat ", "<map/>");
        assert_eq!(
            t_ok.root_read_file(&root, path).ok(),
            Some(b"<map/>".to_vec())
        );
        assert_eq!(t_ok.calls().len(), 1);
    }

    #[test]
    fn boxed_transport_delegates() {
        let boxed: Box<dyn DeviceTransport> =
            Box::new(LocalShellTransport::su("su").with_preferred_su("/sbin/su"));
        assert_eq!(boxed.platform(), Platform::AndroidLocal);
        assert_eq!(boxed.preferred_su(), Some("/sbin/su"));
        assert_eq!(boxed.describe(), "local:su");
    }
}
