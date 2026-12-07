//! Small shared helpers: hashing, atomic writes, child processes with timeouts, logging.

use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// `eprintln!` with a local timestamp and a `[tag]`. The manager never writes secrets here.
#[macro_export]
macro_rules! log {
    ($tag:expr, $($arg:tt)*) => {
        eprintln!("{} [{}] {}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"), $tag, format!($($arg)*))
    };
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes `path.tmp`, flushes it to disk, then renames it over `path` (replace is atomic on NTFS).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)
}

/// A bare release file name: no directories, traversal, drive letters or control characters.
pub fn is_safe_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':'])
        && !name.contains("..")
        && !name.chars().any(char::is_control)
        && name.trim() == name
}

/// Turns a device serial or other label into a safe directory name (`127.0.0.1:16480` ->
/// `127.0.0.1_16480`).
pub fn safe_component(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out.chars().all(|c| c == '.') {
        "_".into()
    } else {
        out
    }
}

/// Finds `name` on PATH (trying PATHEXT extensions) so bots get an absolute adb path.
pub fn resolve_program(name: &str) -> PathBuf {
    let candidate = Path::new(name);
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return candidate.to_path_buf();
    }
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
        .split(';')
        .filter(|e| !e.is_empty())
        .map(|e| e.to_ascii_lowercase())
        .collect();
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let direct = dir.join(name);
            if direct.is_file() && direct.extension().is_some() {
                return direct;
            }
            for ext in &exts {
                let with_ext = dir.join(format!("{name}{ext}"));
                if with_ext.is_file() {
                    return with_ext;
                }
            }
        }
    }
    candidate.to_path_buf()
}

/// Windows process creation flags: no console window, own process group (so the manager's
/// Ctrl-C does not reach bots directly; the manager stops them itself).
#[cfg(windows)]
pub fn hide_and_detach(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn hide_and_detach(_cmd: &mut Command) {}

/// Kills the child and everything it started (bots start adb, adb starts its server...).
pub fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let mut tk = Command::new("taskkill");
        tk.args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_and_detach(&mut tk);
        let _ = tk.status();
    }
    let _ = child.kill();
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdOutput {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

impl CmdOutput {
    pub fn success(&self) -> bool {
        self.status == Some(0) && !self.timed_out
    }
}

/// Runs a short command (adb queries) with a hard timeout; the process tree is killed on expiry.
pub fn run_with_timeout<S: AsRef<OsStr>>(
    program: &Path,
    args: &[S],
    timeout: Duration,
) -> io::Result<CmdOutput> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    run_command_with_timeout(cmd, timeout)
}

/// Like `run_with_timeout` for a prepared command (working directory, environment). Stdio is
/// set here: no stdin, both outputs captured.
pub fn run_command_with_timeout(mut cmd: Command, timeout: Duration) -> io::Result<CmdOutput> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_and_detach(&mut cmd);
    let mut child = cmd.spawn()?;
    let out_rx = drain(child.stdout.take());
    let err_rx = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        if Instant::now() >= deadline {
            timed_out = true;
            kill_tree(&mut child);
            break child.wait().ok().and_then(|s| s.code());
        }
        thread::sleep(Duration::from_millis(20));
    };
    let grace = Duration::from_secs(2);
    Ok(CmdOutput {
        status,
        stdout: out_rx.recv_timeout(grace).unwrap_or_default(),
        stderr: err_rx.recv_timeout(grace).unwrap_or_default(),
        timed_out,
    })
}

fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    rx
}

#[cfg(test)]
pub mod testutil {
    use std::path::PathBuf;

    /// A fresh scratch directory under the system temp dir, removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static N: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "bot-manager-test-{tag}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            TempDir(dir)
        }
        pub fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One request seen by `http_stub`. `head` is the request line and headers, lowercased.
    #[derive(Debug, Clone)]
    pub struct Req {
        pub method: String,
        pub path: String,
        pub head: String,
        pub body: Vec<u8>,
    }

    pub type Handler = Box<dyn Fn(&Req) -> (u16, String) + Send + Sync>;
    /// Like `Handler`, with a binary body (release asset downloads).
    pub type BytesHandler = Box<dyn Fn(&Req) -> (u16, Vec<u8>) + Send + Sync>;
    pub type Seen = std::sync::Arc<std::sync::Mutex<Vec<Req>>>;

    /// HTTP/1.1 stub server on 127.0.0.1: `handler` answers every request (status, JSON body).
    /// Returns its base URL and the requests it saw.
    pub fn http_stub(handler: Handler) -> (String, Seen) {
        http_stub_bytes(Box::new(move |r| {
            let (status, body) = handler(r);
            (status, body.into_bytes())
        }))
    }

    /// `http_stub` with binary response bodies.
    pub fn http_stub_bytes(handler: BytesHandler) -> (String, Seen) {
        use std::io::{BufRead, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone"));
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                let raw_path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let head = head.to_ascii_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let mut body = vec![0u8; len];
                let _ = reader.read_exact(&mut body);
                let req = Req {
                    method: head
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_ascii_uppercase(),
                    path: raw_path,
                    head: head.clone(),
                    body,
                };
                let (status, resp_body) = handler(&req);
                log.lock().expect("lock").push(req);
                let mut resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_body.len()
                )
                .into_bytes();
                resp.extend_from_slice(&resp_body);
                let _ = stream.write_all(&resp);
            }
        });
        (base, seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashing_and_atomic_write() {
        let t = testutil::TempDir::new("util");
        let p = t.path().join("a").join("f.txt");
        write_atomic(&p, b"abc").expect("write");
        assert_eq!(
            sha256_file(&p).expect("hash"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(sha256_hex(b"abc"), sha256_file(&p).expect("hash"));
        assert!(!t.path().join("a").join("f.txt.tmp").exists());
        write_atomic(&p, b"new").expect("overwrite");
        assert_eq!(fs::read(&p).expect("read"), b"new");
    }

    #[test]
    fn file_names_and_components() {
        for ok in [
            "fillwords-0.2.0-beta.1-windows-x86_64.exe",
            "bot.json",
            "a b.jar",
        ] {
            assert!(is_safe_file_name(ok), "{ok}");
        }
        for bad in [
            "", ".", "..", "../x", "a/b", "a\\b", "C:x", "x..y", " x", "x\n",
        ] {
            assert!(!is_safe_file_name(bad), "{bad:?}");
        }
        assert_eq!(safe_component("127.0.0.1:16480"), "127.0.0.1_16480");
        assert_eq!(safe_component(".."), "_");
        assert_eq!(safe_component("R58M/12 AB"), "R58M_12_AB");
    }

    #[cfg(windows)]
    #[test]
    fn run_with_timeout_captures_and_kills() {
        let cmd = resolve_program("cmd");
        let out = run_with_timeout(
            &cmd,
            &["/c", "echo hi& echo err 1>&2& exit /b 3"],
            Duration::from_secs(10),
        )
        .expect("run");
        assert_eq!(out.status, Some(3));
        assert_eq!(out.stdout.trim(), "hi");
        assert_eq!(out.stderr.trim(), "err");
        let start = Instant::now();
        let out = run_with_timeout(
            &cmd,
            &["/c", "ping -n 30 127.0.0.1 >nul"],
            Duration::from_millis(500),
        )
        .expect("run");
        assert!(out.timed_out);
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "{:?}",
            start.elapsed()
        );
    }
}
