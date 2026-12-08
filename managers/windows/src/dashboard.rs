//! Phase 7d: local web dashboard served by `daemon` (`docs/manager-plan.md` §7).
//!
//! A small HTTP/1.1 server on `std::net` only, bound to `127.0.0.1`. Every request must carry
//! `Host: 127.0.0.1:<port>`; an `Origin` header, when present, must be
//! `http://127.0.0.1:<port>`. Every write (`POST`) also needs the per-launch token in
//! `X-Dashboard-Token` (32 bytes from the OS CSPRNG, compared in constant time) and is refused
//! for `Sec-Fetch-Site` other than `same-origin`/`none`. No CORS header is ever sent, so other
//! browser tabs can neither read the page (which embeds the token) nor write; the Host check
//! blocks DNS rebinding.
//!
//! The daemon publishes a JSON state snapshot (`Shared::state`) every pass and receives
//! **Run now** through a channel (`Cmd`). Settings edits go straight to `config.json` through
//! the validated atomic helpers in `config.rs` and ask the daemon to reload at once.

use crate::collect::RunRecord;
use crate::config::{self, Config};
use crate::daily::{self, PlanFile, Reason, Session, Zone};
use crate::log;
use crate::manager::DeviceKind;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Largest accepted request (head and body together).
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Socket read and write timeout.
pub const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// A whole request must arrive within this time (a client trickling bytes is cut off).
const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
/// Connections handled at once; more are closed at once.
const MAX_CONNECTIONS: usize = 8;
/// How long **Run now** waits for the daemon to answer before replying `202 Accepted`.
const RUN_NOW_WAIT: Duration = Duration::from_secs(15);
const TOKEN_HEADER: &str = "x-dashboard-token";

// ---------------------------------------------------------------------------------------------
// Shared state between the daemon and the server.

/// State the daemon and the dashboard share.
#[derive(Debug, Default)]
pub struct Shared {
    /// **Pause all**: no scheduled run starts while set (running ones finish, plans are kept).
    pub paused: AtomicBool,
    /// A dashboard edit wrote `config.json`: re-read it now instead of at the next interval.
    pub reload_now: AtomicBool,
    /// Ends the daemon's sleep between passes early.
    pub wake: AtomicBool,
    /// The newest `/api/state` document (built by the daemon every pass).
    pub state: Mutex<Value>,
}

impl Shared {
    fn poke(&self, reload: bool) {
        if reload {
            self.reload_now.store(true, Ordering::SeqCst);
        }
        self.wake.store(true, Ordering::SeqCst);
    }

    /// Today's local date as the daemon last reported it.
    fn today(&self) -> Option<String> {
        let st = self.state.lock().ok()?;
        st.get("daemon")?.get("today")?.as_str().map(str::to_string)
    }
}

/// The daemon's answer to a command: a JSON body, or an HTTP status and a message.
pub type Reply = Result<Value, (u16, String)>;

/// Commands the daemon runs on its own thread.
#[derive(Debug)]
pub enum Cmd {
    /// Start `bot` now on `device` (or the first free Android phone that runs it).
    RunNow {
        bot: String,
        device: Option<String>,
        reply: mpsc::Sender<Reply>,
    },
}

/// The dashboard's address and token once it is listening (for `daemon` callers and tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    pub port: u16,
    pub token: String,
}

/// Asks `daemon_with` to serve the dashboard.
#[derive(Debug, Clone)]
pub struct DashboardLaunch {
    /// `0`: any free port.
    pub port: u16,
    pub shared: Arc<Shared>,
    /// Filled in once the server listens.
    pub bound: Arc<Mutex<Option<Bound>>>,
}

impl DashboardLaunch {
    pub fn new(port: u16) -> Self {
        DashboardLaunch {
            port,
            shared: Arc::new(Shared::default()),
            bound: Arc::new(Mutex::new(None)),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Randomness and token comparison.

#[cfg(windows)]
#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(
        h_algorithm: *mut std::ffi::c_void,
        pb_buffer: *mut u8,
        cb_buffer: u32,
        dw_flags: u32,
    ) -> i32;
}

#[cfg(windows)]
const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

/// Fills `buf` from the OS CSPRNG (`BCryptGenRandom`; `/dev/urandom` elsewhere).
pub fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
    #[cfg(windows)]
    {
        let len = u32::try_from(buf.len()).map_err(|_| "random buffer too large".to_string())?;
        // SAFETY: a null algorithm handle is allowed with BCRYPT_USE_SYSTEM_PREFERRED_RNG; the
        // pointer and length describe `buf`, which stays borrowed mutably for the call.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                buf.as_mut_ptr(),
                len,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(format!("BCryptGenRandom failed (NTSTATUS {status:#010x})"));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(buf))
            .map_err(|e| format!("cannot read /dev/urandom: {e}"))
    }
}

/// `n` random bytes as lowercase hex.
pub fn random_hex(n: usize) -> Result<String, String> {
    let mut buf = vec![0u8; n];
    random_bytes(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Constant-time equality for equal lengths (the length itself is not secret).
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ---------------------------------------------------------------------------------------------
// HTTP plumbing.

#[derive(Debug)]
pub struct Request {
    pub method: String,
    /// Path without the query string.
    pub path: String,
    /// Lowercase names, in order.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    fn all(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    csp: String,
}

const API_CSP: &str = "default-src 'none'; frame-ancestors 'none'; base-uri 'none'";

impl Response {
    fn json(status: u16, v: &Value) -> Self {
        Response {
            status,
            content_type: "application/json; charset=utf-8",
            body: serde_json::to_vec(v).unwrap_or_default(),
            csp: API_CSP.into(),
        }
    }

    fn error(status: u16, msg: impl Into<String>) -> Self {
        Self::json(status, &json!({ "error": msg.into() }))
    }

    fn reason(status: u16) -> &'static str {
        match status {
            200 => "OK",
            202 => "Accepted",
            400 => "Bad Request",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            413 => "Payload Too Large",
            431 => "Request Header Fields Too Large",
            500 => "Internal Server Error",
            501 => "Not Implemented",
            503 => "Service Unavailable",
            _ => "Status",
        }
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\
             Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n\
             Referrer-Policy: no-referrer\r\nCross-Origin-Opener-Policy: same-origin\r\n\
             Cross-Origin-Resource-Policy: same-origin\r\nContent-Security-Policy: {}\r\n\r\n",
            self.status,
            Self::reason(self.status),
            self.content_type,
            self.body.len(),
            self.csp
        );
        let mut out = head.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Reads one request (bounded size and time). Errors are ready-made responses.
pub fn read_request(stream: &mut impl Read) -> Result<Request, Response> {
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = find(&buf, b"\r\n\r\n") {
            break i;
        }
        if buf.len() >= MAX_REQUEST_BYTES {
            return Err(Response::error(431, "request head too large"));
        }
        if Instant::now() >= deadline {
            return Err(Response::error(400, "request too slow"));
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(Response::error(400, "incomplete request")),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(Response::error(400, "cannot read the request")),
        }
    };
    let head = std::str::from_utf8(&buf[..head_end])
        .map_err(|_| Response::error(400, "request head is not UTF-8"))?;
    let mut lines = head.split("\r\n");
    let line = lines.next().unwrap_or_default();
    let parts: Vec<&str> = line.split(' ').collect();
    let [method, target, version] = parts.as_slice() else {
        return Err(Response::error(400, "bad request line"));
    };
    if !version.starts_with("HTTP/1.") || method.is_empty() || !target.starts_with('/') {
        return Err(Response::error(400, "bad request line"));
    }
    let mut headers = Vec::new();
    for l in lines {
        let Some((name, value)) = l.split_once(':') else {
            return Err(Response::error(400, "bad header line"));
        };
        if name.is_empty() || name.contains(|c: char| c.is_whitespace() || c.is_control()) {
            return Err(Response::error(400, "bad header name"));
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
    let mut req = Request {
        method: method.to_string(),
        path: target.split('?').next().unwrap_or_default().to_string(),
        headers,
        body: Vec::new(),
    };
    if !req.all("transfer-encoding").is_empty() {
        return Err(Response::error(501, "Transfer-Encoding is not supported"));
    }
    let lengths = req.all("content-length");
    let len = match lengths.as_slice() {
        [] => 0,
        [one] => one
            .parse::<usize>()
            .map_err(|_| Response::error(400, "bad Content-Length"))?,
        _ => return Err(Response::error(400, "repeated Content-Length")),
    };
    let body_start = head_end + 4;
    if body_start.saturating_add(len) > MAX_REQUEST_BYTES {
        return Err(Response::error(413, "request body too large"));
    }
    let mut body = buf[body_start..].to_vec();
    while body.len() < len {
        if Instant::now() >= deadline {
            return Err(Response::error(400, "request too slow"));
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(Response::error(400, "incomplete body")),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return Err(Response::error(400, "cannot read the body")),
        }
    }
    body.truncate(len);
    req.body = body;
    Ok(req)
}

// ---------------------------------------------------------------------------------------------
// Server.

/// What a connection handler needs.
pub struct Ctx {
    port: u16,
    token: String,
    nonce: String,
    shared: Arc<Shared>,
    cmds: mpsc::Sender<Cmd>,
    config_path: Option<PathBuf>,
    /// One config edit at a time.
    write_lock: Mutex<()>,
    active: AtomicUsize,
}

pub struct Server {
    listener: TcpListener,
    ctx: Arc<Ctx>,
}

impl Server {
    /// Binds `127.0.0.1:<port>` (`0`: any free port) and makes the per-launch token.
    pub fn bind(
        port: u16,
        shared: Arc<Shared>,
        cmds: mpsc::Sender<Cmd>,
        config_path: Option<PathBuf>,
    ) -> Result<Server, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .map_err(|e| format!("cannot listen on 127.0.0.1:{port}: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("cannot read the dashboard address: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("cannot set up the dashboard socket: {e}"))?;
        Ok(Server {
            listener,
            ctx: Arc::new(Ctx {
                port,
                token: random_hex(32)?,
                nonce: random_hex(16)?,
                shared,
                cmds,
                config_path,
                write_lock: Mutex::new(()),
                active: AtomicUsize::new(0),
            }),
        })
    }

    pub fn port(&self) -> u16 {
        self.ctx.port
    }

    pub fn token(&self) -> &str {
        &self.ctx.token
    }

    /// Accepts connections until `stop` is set; each is handled on its own short-lived thread
    /// (at most `MAX_CONNECTIONS` at once, each bounded by `IO_TIMEOUT`/`REQUEST_DEADLINE`).
    pub fn serve(self, stop: &AtomicBool) {
        log!("dashboard", "serving http://127.0.0.1:{}/", self.ctx.port);
        while !stop.load(Ordering::SeqCst) {
            match self.listener.accept() {
                Ok((stream, peer)) => {
                    if !peer.ip().is_loopback()
                        || self.ctx.active.load(Ordering::SeqCst) >= MAX_CONNECTIONS
                    {
                        let _ = stream.shutdown(Shutdown::Both);
                        continue;
                    }
                    self.ctx.active.fetch_add(1, Ordering::SeqCst);
                    let ctx = self.ctx.clone();
                    let spawned =
                        thread::Builder::new()
                            .name("dashboard-conn".into())
                            .spawn(move || {
                                handle_connection(&ctx, stream);
                                ctx.active.fetch_sub(1, Ordering::SeqCst);
                            });
                    if let Err(e) = spawned {
                        self.ctx.active.fetch_sub(1, Ordering::SeqCst);
                        log!("dashboard", "WARN cannot start a connection thread: {e}");
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) => {
                    log!("dashboard", "WARN accept failed: {e}");
                    thread::sleep(Duration::from_millis(200));
                }
            }
        }
        log!("dashboard", "stopped");
    }
}

fn handle_connection(ctx: &Ctx, mut stream: TcpStream) {
    // Accepted sockets inherit the listener's non-blocking mode on Windows.
    if stream.set_nonblocking(false).is_err()
        || stream.set_read_timeout(Some(IO_TIMEOUT)).is_err()
        || stream.set_write_timeout(Some(IO_TIMEOUT)).is_err()
    {
        return;
    }
    let resp = match read_request(&mut stream) {
        Ok(req) => ctx.handle(&req),
        Err(resp) => resp,
    };
    let _ = stream.write_all(&resp.to_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}

fn is_write(method: &str) -> bool {
    matches!(method, "POST" | "PUT" | "DELETE" | "PATCH")
}

/// `/api/bots/<name>/<action>` with a valid bot name.
fn bot_route(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("/api/bots/")?;
    let (name, action) = rest.split_once('/')?;
    let ok = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    (ok && !action.contains('/')).then_some((name, action))
}

impl Ctx {
    /// The security checks every request passes before routing.
    fn check(&self, req: &Request) -> Result<(), Response> {
        let host = format!("127.0.0.1:{}", self.port);
        match req.all("host").as_slice() {
            [h] if h.eq_ignore_ascii_case(&host) => {}
            [] => return Err(Response::error(403, "missing Host header")),
            [_] => return Err(Response::error(403, "Host must be 127.0.0.1 and this port")),
            _ => return Err(Response::error(403, "repeated Host header")),
        }
        let origin = format!("http://{host}");
        if req
            .all("origin")
            .iter()
            .any(|o| !o.eq_ignore_ascii_case(&origin))
        {
            return Err(Response::error(403, "cross-origin request refused"));
        }
        if is_write(&req.method) {
            if req
                .all("sec-fetch-site")
                .iter()
                .any(|s| !matches!(s.to_ascii_lowercase().as_str(), "same-origin" | "none"))
            {
                return Err(Response::error(403, "cross-site request refused"));
            }
            let ok = matches!(req.all(TOKEN_HEADER).as_slice(),
                [t] if ct_eq(t.as_bytes(), self.token.as_bytes()));
            if !ok {
                return Err(Response::error(403, "missing or wrong dashboard token"));
            }
        }
        Ok(())
    }

    pub fn handle(&self, req: &Request) -> Response {
        if let Err(resp) = self.check(req) {
            return resp;
        }
        let m = req.method.as_str();
        match (m, req.path.as_str()) {
            ("GET", "/") | ("GET", "/index.html") => self.page(),
            ("GET", "/api/state") => {
                let st = self
                    .shared
                    .state
                    .lock()
                    .map(|s| s.clone())
                    .unwrap_or(Value::Null);
                Response::json(200, &st)
            }
            ("POST", "/api/pause") => self.pause(req),
            ("POST", path) => match bot_route(path) {
                Some((bot, action)) => self.bot_action(req, bot, action),
                None => Response::error(404, "not found"),
            },
            (_, "/") | (_, "/index.html") | (_, "/api/state") | (_, "/api/pause") => {
                Response::error(405, "method not allowed")
            }
            (_, path) if bot_route(path).is_some() => Response::error(405, "method not allowed"),
            _ => Response::error(404, "not found"),
        }
    }

    fn page(&self) -> Response {
        let html = PAGE
            .replace("{{TOKEN}}", &self.token)
            .replace("{{NONCE}}", &self.nonce);
        Response {
            status: 200,
            content_type: "text/html; charset=utf-8",
            body: html.into_bytes(),
            csp: format!(
                "default-src 'none'; script-src 'nonce-{n}'; style-src 'nonce-{n}'; \
                 connect-src 'self'; img-src 'self'; base-uri 'none'; form-action 'none'; \
                 frame-ancestors 'none'",
                n = self.nonce
            ),
        }
    }

    fn pause(&self, req: &Request) -> Response {
        let body = match body_object(req) {
            Ok(b) => b,
            Err(r) => return r,
        };
        let Some(paused) = body.get("paused").and_then(Value::as_bool) else {
            return Response::error(400, "\"paused\" must be true or false");
        };
        let was = self.shared.paused.swap(paused, Ordering::SeqCst);
        if was != paused {
            log!(
                "dashboard",
                "{}",
                if paused {
                    "pause all: no scheduled run starts until resumed"
                } else {
                    "resumed scheduled runs"
                }
            );
        }
        if let Ok(mut st) = self.shared.state.lock() {
            if let Some(o) = st.as_object_mut() {
                o.insert("paused".into(), Value::Bool(paused));
            }
        }
        self.shared.poke(false);
        Response::json(200, &json!({ "paused": paused }))
    }

    fn bot_action(&self, req: &Request, bot: &str, action: &str) -> Response {
        let body = match body_object(req) {
            Ok(b) => b,
            Err(r) => return r,
        };
        match action {
            "toggle" => {
                let Some(on) = body.get("enabled").and_then(Value::as_bool) else {
                    return Response::error(400, "\"enabled\" must be true or false");
                };
                self.edit(bot, |p| config::set_daily_enabled(p, bot, on))
                    .map(|changed| {
                        log!("dashboard", "{bot}: daily switch {}", on_off(on));
                        Response::json(200, &json!({ "enabled": on, "changed": changed }))
                    })
                    .unwrap_or_else(|r| r)
            }
            "settings" => self.settings(bot, &body),
            "skip-today" => {
                let Some(today) = self.shared.today() else {
                    return Response::error(503, "the daemon has not reported today's date yet");
                };
                self.skip(bot, &today, false)
            }
            "skip-date" => {
                let Some(date) = body.get("date").and_then(Value::as_str) else {
                    return Response::error(400, "\"date\" must be YYYY-MM-DD");
                };
                let remove = match body.get("remove") {
                    None => false,
                    Some(v) => match v.as_bool() {
                        Some(b) => b,
                        None => return Response::error(400, "\"remove\" must be true or false"),
                    },
                };
                self.skip(bot, date, remove)
            }
            "run-now" => self.run_now(bot, &body),
            _ => Response::error(404, "not found"),
        }
    }

    fn settings(&self, bot: &str, body: &serde_json::Map<String, Value>) -> Response {
        let mut windows: Option<Vec<String>> = None;
        let mut daily = serde_json::Map::new();
        for (k, v) in body {
            if k == "windows" {
                let list: Option<Vec<String>> = v.as_array().and_then(|a| {
                    a.iter()
                        .map(|w| w.as_str().map(str::to_string))
                        .collect::<Option<Vec<String>>>()
                });
                match list {
                    Some(l) => windows = Some(l),
                    None => {
                        return Response::error(400, "\"windows\" must be a list of HH:MM-HH:MM")
                    }
                }
            } else if config::DAILY_SETTING_KEYS.contains(&k.as_str()) {
                daily.insert(k.clone(), v.clone());
            } else {
                return Response::error(400, format!("unknown setting {k:?}"));
            }
        }
        if windows.is_none() && daily.is_empty() {
            return Response::error(400, "nothing to change");
        }
        self.edit(bot, |p| {
            config::update_bot_schedule(p, bot, windows.as_deref(), &daily)
        })
        .map(|cfg| {
            log!("dashboard", "{bot}: schedule settings saved");
            let sched = cfg.bot(bot).map(|b| b.schedule.clone());
            Response::json(200, &json!({ "ok": true, "schedule": sched }))
        })
        .unwrap_or_else(|r| r)
    }

    fn skip(&self, bot: &str, date: &str, remove: bool) -> Response {
        self.edit(bot, |p| config::set_skip_date(p, bot, date, !remove))
            .map(|changed| {
                if changed {
                    log!(
                        "dashboard",
                        "{bot}: {} skip date {date}",
                        if remove { "removed" } else { "added" }
                    );
                }
                Response::json(
                    200,
                    &json!({ "date": date, "skipped": !remove, "changed": changed }),
                )
            })
            .unwrap_or_else(|r| r)
    }

    fn run_now(&self, bot: &str, body: &serde_json::Map<String, Value>) -> Response {
        let device = match body.get("device") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Response::error(400, "\"device\" must be a serial"),
        };
        let (tx, rx) = mpsc::channel();
        let cmd = Cmd::RunNow {
            bot: bot.into(),
            device,
            reply: tx,
        };
        if self.cmds.send(cmd).is_err() {
            return Response::error(503, "the daemon is stopping");
        }
        self.shared.poke(false);
        match rx.recv_timeout(RUN_NOW_WAIT) {
            Ok(Ok(v)) => Response::json(200, &v),
            Ok(Err((status, msg))) => Response::error(status, msg),
            Err(mpsc::RecvTimeoutError::Timeout) => Response::json(
                202,
                &json!({ "queued": true, "note": "the daemon is busy; it starts the run shortly" }),
            ),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Response::error(503, "the daemon is stopping")
            }
        }
    }

    /// Runs a validated config edit (serialised), retrying while Windows reports the file busy
    /// (the daemon may be reading it), then asks the daemon to reload at once.
    fn edit<T>(&self, bot: &str, f: impl Fn(&Path) -> Result<T, String>) -> Result<T, Response> {
        let Some(path) = self.config_path.as_deref() else {
            return Err(Response::error(
                503,
                "the daemon has no config file to edit",
            ));
        };
        let _guard = self.write_lock.lock().map_err(|_| {
            Response::error(500, "config edit lock is poisoned; restart the daemon")
        })?;
        let mut tries = 0;
        let out = loop {
            match f(path) {
                Err(e) if e.starts_with("cannot write") && tries < 40 => {
                    tries += 1;
                    thread::sleep(Duration::from_millis(50));
                }
                other => break other,
            }
        };
        match out {
            Ok(v) => {
                self.shared.poke(true);
                Ok(v)
            }
            Err(e) => {
                let status = if e.contains(&format!("no bot named {bot}")) {
                    404
                } else if e.contains("changed while it was being edited") {
                    409
                } else if e.starts_with("cannot write") || e.starts_with("cannot read") {
                    500
                } else {
                    400
                };
                Err(Response::error(status, e))
            }
        }
    }
}

fn on_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

fn body_object(req: &Request) -> Result<serde_json::Map<String, Value>, Response> {
    if req.body.iter().all(u8::is_ascii_whitespace) {
        return Ok(serde_json::Map::new());
    }
    match serde_json::from_slice::<Value>(&req.body) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(Response::error(400, "the body must be a JSON object")),
        Err(e) => Err(Response::error(400, format!("bad JSON: {e}"))),
    }
}

// ---------------------------------------------------------------------------------------------
// The `/api/state` document.

/// A phone as the daemon sees it.
#[derive(Debug, Clone)]
pub struct DeviceView {
    pub serial: String,
    pub kind: DeviceKind,
    pub online: bool,
    pub busy: bool,
    pub running_bot: Option<String>,
}

/// The daemon's own counters for the state document.
#[derive(Debug, Clone, Default)]
pub struct DaemonView {
    pub paused: bool,
    pub reloads: u64,
    pub rejected: u64,
    pub last_error: Option<String>,
    pub keep_awake: bool,
}

fn local_str(zone: &dyn Zone, ms: i64, fmt: &str) -> Option<String> {
    zone.local(ms).map(|t| t.format(fmt).to_string())
}

fn session_json(
    day: &daily::DayPlan,
    s: &Session,
    progress: &BTreeMap<String, u64>,
    zone: &dyn Zone,
) -> Value {
    let status = if s.dropped.is_some() {
        "dropped"
    } else if s.started_ms.is_some() {
        "started"
    } else {
        "pending"
    };
    let max_levels = s
        .pending()
        .then(|| daily::session_levels(day, s, progress.get(&s.bot).copied().unwrap_or(0)));
    json!({
        "id": s.id,
        "bot": s.bot,
        "start_ms": s.start_ms,
        "start_local": local_str(zone, s.start_ms, "%Y-%m-%d %H:%M:%S"),
        "share": s.share,
        "max_levels": max_levels,
        "status": status,
        "started_local": s.started_ms.and_then(|t| local_str(zone, t, "%H:%M:%S")),
        "dropped_reason": s.dropped.map(Reason::as_str),
        "note": s.note.as_ref().map(|n| json!({
            "reason": n.reason.as_str(),
            "detail": n.detail,
            "count": n.count,
            "at_local": local_str(zone, n.at_ms, "%H:%M:%S"),
        })),
    })
}

/// The `/api/state` document: pause state, daemon counters, bots with today's progress and
/// next session, and phones with today's timeline (Android) from the daily plan.
pub fn build_state(
    cfg: &Config,
    plans: &PlanFile,
    records: &[RunRecord],
    devices: &[DeviceView],
    daemon: &DaemonView,
    now: i64,
    zone: &dyn Zone,
) -> Value {
    let today = zone.local(now).map(|t| t.date());
    let today_str = today.map(|d| d.format("%Y-%m-%d").to_string());
    let on_today = |r: &RunRecord| {
        i64::try_from(r.started_ts)
            .ok()
            .and_then(|ms| zone.local(ms))
            .map(|t| t.date())
            == today
            && today.is_some()
    };

    let mut device_out = Vec::new();
    for d in devices {
        let android = d.kind == DeviceKind::Android;
        let timeline = if android {
            let progress = today
                .map(|date| daily::progress_on(records, &d.serial, date, zone))
                .unwrap_or_default();
            let day = plans.today(&d.serial, now, zone);
            let sessions: Vec<Value> = day
                .map(|day| {
                    day.sessions
                        .iter()
                        .map(|s| session_json(day, s, &progress, zone))
                        .collect()
                })
                .unwrap_or_default();
            let bots: Vec<Value> = day
                .map(|day| {
                    day.bots
                        .iter()
                        .map(|b| {
                            json!({
                                "bot": b.bot,
                                "done": progress.get(&b.bot).copied().unwrap_or(0),
                                "target": b.target,
                                "skip": b.skip.map(Reason::as_str),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut runs: Vec<&RunRecord> = records
                .iter()
                .filter(|r| r.device == d.serial && on_today(r))
                .collect();
            runs.sort_by_key(|r| r.started_ts);
            let runs: Vec<Value> = runs
                .iter()
                .map(|r| {
                    json!({
                        "bot": r.bot,
                        "run_id": r.run_id,
                        "started_local": i64::try_from(r.started_ts).ok()
                            .and_then(|ms| local_str(zone, ms, "%H:%M:%S")),
                        "levels_done": r.levels_done,
                        "outcome": r.outcome,
                    })
                })
                .collect();
            json!({
                "date": today_str,
                "planned": day.is_some(),
                "sessions": sessions,
                "bots": bots,
                "runs": runs,
            })
        } else {
            Value::Null
        };
        device_out.push(json!({
            "serial": d.serial,
            "kind": if android { "android" } else { "ios" },
            "online": d.online,
            "busy": d.busy,
            "running_bot": d.running_bot,
            "daily_supported": android,
            "timeline": timeline,
        }));
    }

    let mut bot_out = Vec::new();
    for b in &cfg.bots {
        let done: u64 = records
            .iter()
            .filter(|r| r.bot == b.name && on_today(r))
            .map(|r| r.levels_done)
            .sum();
        let days: Vec<&daily::DayPlan> = devices
            .iter()
            .filter(|d| d.kind == DeviceKind::Android)
            .filter_map(|d| plans.today(&d.serial, now, zone))
            .collect();
        let targets: Vec<u64> = days
            .iter()
            .filter_map(|day| day.bot(&b.name).and_then(|e| e.target))
            .collect();
        let target = (!targets.is_empty()).then(|| targets.iter().sum::<u64>());
        let mut next: Option<(i64, Value)> = None;
        for day in &days {
            let progress = today
                .map(|date| daily::progress_on(records, &day.device, date, zone))
                .unwrap_or_default();
            for s in day
                .sessions
                .iter()
                .filter(|s| s.bot == b.name && s.pending())
            {
                let levels =
                    daily::session_levels(day, s, progress.get(&s.bot).copied().unwrap_or(0));
                if levels > 0 && next.as_ref().is_none_or(|(t, _)| s.start_ms < *t) {
                    next = Some((
                        s.start_ms,
                        json!({
                            "device": day.device,
                            "session": s.id,
                            "start_ms": s.start_ms,
                            "start_local": local_str(zone, s.start_ms, "%Y-%m-%d %H:%M:%S"),
                            "max_levels": levels,
                        }),
                    ));
                }
            }
        }
        let run_devices: Vec<&str> = devices
            .iter()
            .filter(|d| d.online && d.kind == DeviceKind::Android)
            .filter(|d| !cfg.bots_for(&d.serial, Some(&b.name)).is_empty())
            .map(|d| d.serial.as_str())
            .collect();
        let daily = b.schedule.daily.as_ref();
        bot_out.push(json!({
            "name": b.name,
            "enabled": b.enabled,
            "windows": b.schedule.windows,
            "daily": daily,
            "skip_dates": daily.map(|d| d.skip_dates.clone()).unwrap_or_default(),
            "today": { "done": done, "target": target },
            "next": next.map(|(_, v)| v),
            "run_devices": run_devices,
        }));
    }

    json!({
        "paused": daemon.paused,
        "daemon": {
            "reloads": daemon.reloads,
            "rejected": daemon.rejected,
            "last_error": daemon.last_error,
            "keep_awake": daemon.keep_awake,
            "today": today_str,
            "now_local": local_str(zone, now, "%Y-%m-%d %H:%M:%S"),
        },
        "bots": bot_out,
        "devices": device_out,
    })
}

// ---------------------------------------------------------------------------------------------
// The page (self-contained: no external requests).

const PAGE: &str = include_str!("dashboard.html");

#[cfg(test)]
pub mod testclient {
    //! Raw HTTP over a socket, so tests control every header.

    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    #[derive(Debug)]
    pub struct Resp {
        pub status: u16,
        /// Lowercase names.
        pub headers: Vec<(String, String)>,
        pub body: String,
    }

    impl Resp {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        }

        pub fn json(&self) -> serde_json::Value {
            serde_json::from_str(&self.body)
                .unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
        }
    }

    pub fn raw(port: u16, request: &str) -> Resp {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.set_read_timeout(Some(Duration::from_secs(30)))
            .expect("timeout");
        s.write_all(request.as_bytes()).expect("send");
        let mut out = Vec::new();
        s.read_to_end(&mut out).expect("read");
        let text = String::from_utf8_lossy(&out).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").expect("response head");
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|l| l.split(' ').nth(1))
            .and_then(|s| s.parse().ok())
            .expect("status");
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        Resp {
            status,
            headers,
            body: body.to_string(),
        }
    }

    /// A request from the dashboard page itself (right Host and Origin, and the token on
    /// writes).
    pub fn page(port: u16, token: &str, method: &str, path: &str, body: &str) -> Resp {
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
             Origin: http://127.0.0.1:{port}\r\nSec-Fetch-Site: same-origin\r\n"
        );
        if method != "GET" {
            req.push_str(&format!(
                "X-Dashboard-Token: {token}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\n",
                body.len()
            ));
        }
        req.push_str("\r\n");
        req.push_str(body);
        raw(port, &req)
    }
}

#[cfg(test)]
mod tests {
    use super::testclient::{page, raw, Resp};
    use super::*;
    use crate::daily::{BotDay, DayPlan, SessionNote};
    use crate::util::testutil::TempDir;

    const CFG: &str = r#"{
  "bots": [
    {"name": "alpha", "repo": "o/alpha",
     "schedule": {"windows": ["16:00-21:00"],
                  "daily": {"levels": [25, 35], "sessions": [3, 5], "skip_dates": ["2026-12-25"]}}},
    {"name": "beta", "repo": "o/beta", "schedule": {"every_minutes": 60}}
  ],
  "devices": [{"serial": "R58M"}]
}"#;

    struct Fixture {
        _t: TempDir,
        path: PathBuf,
        port: u16,
        token: String,
        shared: Arc<Shared>,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    /// A server on an ephemeral port over a temp `manager.json`, with a fake daemon answering
    /// **Run now** with `daemon`'s reply.
    fn start(daemon: impl Fn(&str, Option<&str>) -> Reply + Send + 'static) -> Fixture {
        let t = TempDir::new("dashboard");
        let path = t.path().join("manager.json");
        std::fs::write(&path, CFG).expect("write cfg");
        let shared = Arc::new(Shared::default());
        if let Ok(mut st) = shared.state.lock() {
            *st = json!({"paused": false, "daemon": {"today": "2026-12-08"}});
        }
        let (tx, rx) = mpsc::channel::<Cmd>();
        thread::spawn(move || {
            while let Ok(Cmd::RunNow { bot, device, reply }) = rx.recv() {
                let _ = reply.send(daemon(&bot, device.as_deref()));
            }
        });
        let server = Server::bind(0, shared.clone(), tx, Some(path.clone())).expect("bind");
        let (port, token) = (server.port(), server.token().to_string());
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let handle = thread::spawn(move || server.serve(&st));
        Fixture {
            _t: t,
            path,
            port,
            token,
            shared,
            stop,
            handle: Some(handle),
        }
    }

    fn no_cors(r: &Resp) {
        assert!(
            r.headers
                .iter()
                .all(|(n, _)| !n.starts_with("access-control-")),
            "{:?}",
            r.headers
        );
        assert_eq!(r.header("x-frame-options"), Some("DENY"));
        assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(r.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(r.header("cache-control"), Some("no-store"));
    }

    #[test]
    fn tokens_are_random_hex_and_compared_exactly() {
        let a = random_hex(32).expect("rng");
        let b = random_hex(32).expect("rng");
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert_ne!(a, "0".repeat(64));
        assert!(ct_eq(a.as_bytes(), a.clone().as_bytes()));
        assert!(!ct_eq(a.as_bytes(), b.as_bytes()));
        assert!(!ct_eq(a.as_bytes(), &a.as_bytes()[..63]));
        assert!(!ct_eq(b"", b"x"));
        assert!(ct_eq(b"", b""));
    }

    #[test]
    fn page_embeds_the_token_with_defensive_headers() {
        let f = start(|_, _| Err((500, "unused".into())));
        let r = raw(
            f.port,
            &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", f.port),
        );
        assert_eq!(r.status, 200);
        no_cors(&r);
        assert!(r
            .header("content-type")
            .is_some_and(|c| c.starts_with("text/html")));
        assert!(r.body.contains(&f.token), "token embedded");
        let csp = r.header("content-security-policy").expect("csp");
        assert!(csp.contains("default-src 'none'") && csp.contains("frame-ancestors 'none'"));
        // Self-contained: nothing is loaded from another host.
        for needle in ["http://", "https://", "//cdn", "<link", " src="] {
            assert!(!r.body.contains(needle), "{needle} in the page");
        }
        let state = page(f.port, &f.token, "GET", "/api/state", "");
        assert_eq!(state.status, 200);
        no_cors(&state);
        assert_eq!(state.json()["daemon"]["today"], "2026-12-08");
        assert!(
            !state.body.contains(&f.token),
            "the API never echoes the token"
        );
    }

    #[test]
    fn host_origin_token_and_fetch_site_checks() {
        let f = start(|_, _| Err((500, "unused".into())));
        let p = f.port;
        let get = |host: Option<&str>, origin: Option<&str>| {
            let mut req = "GET /api/state HTTP/1.1\r\n".to_string();
            if let Some(h) = host {
                req.push_str(&format!("Host: {h}\r\n"));
            }
            if let Some(o) = origin {
                req.push_str(&format!("Origin: {o}\r\n"));
            }
            req.push_str("\r\n");
            raw(p, &req)
        };
        let right = format!("127.0.0.1:{p}");
        let right_origin = format!("http://127.0.0.1:{p}");
        let bad_hosts = [
            None,
            Some("evil.com".to_string()),
            Some(format!("localhost:{p}")),
            Some(format!("127.0.0.1:{}", p.wrapping_add(1))),
            Some("127.0.0.1".to_string()),
            Some(format!("[::1]:{p}")),
            Some(format!("evil.com:{p}")),
        ];
        for h in &bad_hosts {
            let r = get(h.as_deref(), None);
            assert_eq!(r.status, 403, "{h:?}: {}", r.body);
            no_cors(&r);
        }
        // Repeated Host headers are refused too.
        let r = raw(
            p,
            &format!("GET /api/state HTTP/1.1\r\nHost: {right}\r\nHost: evil.com\r\n\r\n"),
        );
        assert_eq!(r.status, 403);
        assert_eq!(get(Some(&right.to_uppercase()), None).status, 200);
        assert_eq!(get(Some(&right), None).status, 200);
        for o in [
            "http://evil.com".to_string(),
            format!("http://localhost:{p}"),
            format!("https://127.0.0.1:{p}"),
            "null".to_string(),
        ] {
            let r = get(Some(&right), Some(&o));
            assert_eq!(r.status, 403, "{o}");
            no_cors(&r);
        }
        let ok = get(Some(&right), Some(&right_origin));
        assert_eq!(ok.status, 200);
        no_cors(&ok);

        // Writes: token required, constant-time compared; cross-site fetches refused.
        let post = |extra: &str| {
            raw(
                p,
                &format!(
                    "POST /api/pause HTTP/1.1\r\nHost: {right}\r\nContent-Length: 15\r\n\
                     {extra}\r\n{{\"paused\":true}}"
                ),
            )
        };
        let wrong = "0".repeat(64);
        for extra in [
            String::new(),
            format!("X-Dashboard-Token: {wrong}\r\n"),
            format!("X-Dashboard-Token: {}\r\n", &f.token[..63]),
            format!("X-Dashboard-Token: {}x\r\n", f.token),
            format!(
                "X-Dashboard-Token: {}\r\nX-Dashboard-Token: {}\r\n",
                f.token, f.token
            ),
            format!(
                "X-Dashboard-Token: {}\r\nSec-Fetch-Site: cross-site\r\n",
                f.token
            ),
            format!(
                "X-Dashboard-Token: {}\r\nSec-Fetch-Site: same-site\r\n",
                f.token
            ),
            format!(
                "X-Dashboard-Token: {}\r\nOrigin: http://evil.com\r\n",
                f.token
            ),
        ] {
            let r = post(&extra);
            assert_eq!(r.status, 403, "{extra}: {}", r.body);
            no_cors(&r);
            assert!(!f.shared.paused.load(Ordering::SeqCst), "{extra}");
        }
        let r = raw(
            p,
            &format!(
                "POST /api/pause HTTP/1.1\r\nHost: evil.com\r\nX-Dashboard-Token: {}\r\n\
                 Content-Length: 15\r\n\r\n{{\"paused\":true}}",
                f.token
            ),
        );
        assert_eq!(r.status, 403, "the token does not bypass the Host check");
        for extra in [
            format!("X-Dashboard-Token: {}\r\n", f.token),
            format!(
                "x-dashboard-token: {}\r\nSec-Fetch-Site: same-origin\r\n",
                f.token
            ),
            format!("X-Dashboard-Token: {}\r\nSec-Fetch-Site: none\r\n", f.token),
        ] {
            f.shared.paused.store(false, Ordering::SeqCst);
            let r = post(&extra);
            assert_eq!(r.status, 200, "{extra}: {}", r.body);
            no_cors(&r);
            assert!(f.shared.paused.load(Ordering::SeqCst));
        }
        assert!(f.shared.wake.load(Ordering::SeqCst));
        assert_eq!(
            page(p, &f.token, "GET", "/api/state", "").json()["paused"],
            true
        );
        let r = page(p, &f.token, "POST", "/api/pause", r#"{"paused":false}"#);
        assert_eq!((r.status, r.json()["paused"].clone()), (200, json!(false)));
        assert!(!f.shared.paused.load(Ordering::SeqCst));
        assert_eq!(
            page(p, &f.token, "POST", "/api/pause", r#"{"paused":"yes"}"#).status,
            400
        );
    }

    #[test]
    fn bad_requests_are_bounded_and_routed() {
        let f = start(|_, _| Err((500, "unused".into())));
        let p = f.port;
        let host = format!("Host: 127.0.0.1:{p}\r\n");
        let r = raw(
            p,
            &format!("POST /api/pause HTTP/1.1\r\n{host}Content-Length: 70000\r\n\r\n"),
        );
        assert_eq!(r.status, 413);
        let r = raw(
            p,
            &format!(
                "POST /api/pause HTTP/1.1\r\n{host}Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
            ),
        );
        assert_eq!(r.status, 501);
        assert_eq!(raw(p, "garbage\r\n\r\n").status, 400);
        let big = format!(
            "GET / HTTP/1.1\r\n{host}X-Pad: {}\r\n\r\n",
            "a".repeat(70_000)
        );
        let mut s = TcpStream::connect(("127.0.0.1", p)).expect("connect");
        // The server may stop reading (and reset) once the head is too large.
        let _ = s.write_all(big.as_bytes());
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        if !out.is_empty() {
            assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 431"));
        }
        assert_eq!(page(p, &f.token, "GET", "/nope", "").status, 404);
        assert_eq!(page(p, &f.token, "POST", "/api/nope", "{}").status, 404);
        assert_eq!(page(p, &f.token, "GET", "/api/pause", "").status, 405);
        assert_eq!(page(p, &f.token, "PUT", "/api/state", "{}").status, 405);
        assert_eq!(
            page(p, &f.token, "GET", "/api/bots/alpha/toggle", "").status,
            405
        );
        assert_eq!(
            page(p, &f.token, "POST", "/api/bots/ALPHA/toggle", "{}").status,
            404
        );
        assert_eq!(
            page(p, &f.token, "POST", "/api/bots/alpha/explode", "{}").status,
            404
        );
        assert_eq!(
            page(p, &f.token, "POST", "/api/bots/alpha/toggle", "[1]").status,
            400
        );
        assert_eq!(
            page(p, &f.token, "POST", "/api/bots/alpha/toggle", "{bad").status,
            400
        );
        // The server still answers after all that.
        assert_eq!(page(p, &f.token, "GET", "/api/state", "").status, 200);
    }

    fn daily_of(path: &Path, bot: &str) -> config::DailySchedule {
        Config::load(path)
            .expect("load")
            .bot(bot)
            .and_then(|b| b.schedule.daily.clone())
            .expect("daily")
    }

    #[test]
    fn switches_settings_and_skip_dates_round_trip_through_config_json() {
        let f = start(|_, _| Err((500, "unused".into())));
        let (p, tok) = (f.port, f.token.as_str());
        let post = |path: &str, body: &str| page(p, tok, "POST", path, body);

        let r = post("/api/bots/alpha/toggle", r#"{"enabled":false}"#);
        assert_eq!((r.status, r.json()["changed"].clone()), (200, json!(true)));
        assert!(!daily_of(&f.path, "alpha").enabled);
        assert!(
            f.shared.reload_now.load(Ordering::SeqCst),
            "daemon asked to reload"
        );
        assert_eq!(
            post("/api/bots/alpha/toggle", r#"{"enabled":true}"#).status,
            200
        );
        assert!(daily_of(&f.path, "alpha").enabled);
        assert_eq!(
            post("/api/bots/beta/toggle", r#"{"enabled":true}"#).status,
            400,
            "beta has no daily"
        );
        assert_eq!(
            post("/api/bots/gamma/toggle", r#"{"enabled":true}"#).status,
            404
        );

        let r = post(
            "/api/bots/alpha/settings",
            r#"{"windows":["17:00-22:30"],"days":["mon","wed","sat"],"levels":[10,20],
                "sessions":[2,3],"min_battery":45,"min_gap_minutes":25,
                "rest_days_per_week":1,"defer_if_in_use":false}"#,
        );
        assert_eq!(r.status, 200, "{}", r.body);
        let cfg = Config::load(&f.path).expect("load");
        let alpha = cfg.bot("alpha").expect("alpha");
        assert_eq!(alpha.schedule.windows, vec!["17:00-22:30"]);
        let d = alpha.schedule.daily.clone().expect("daily");
        use crate::config::{RangeSpec, Weekday};
        assert_eq!(d.days, vec![Weekday::Mon, Weekday::Wed, Weekday::Sat]);
        assert_eq!(d.levels, RangeSpec { min: 10, max: 20 });
        assert_eq!(d.sessions, RangeSpec { min: 2, max: 3 });
        assert_eq!((d.min_battery, d.min_gap_minutes), (45, 25));
        assert_eq!(d.rest_days_per_week, RangeSpec::exactly(1));
        assert!(!d.defer_if_in_use);
        assert_eq!(d.skip_dates, vec!["2026-12-25"]);
        assert!(!f.path.with_extension("json.tmp").exists());

        // Invalid settings: 400 and the file is byte-for-byte unchanged.
        let before = std::fs::read(&f.path).expect("read");
        for bad in [
            r#"{"levels":[40,20]}"#,
            r#"{"windows":["16:00"]}"#,
            r#"{"windows":["16:00-16:00"]}"#,
            r#"{"windows":"16:00-21:00"}"#,
            r#"{"min_battery":150}"#,
            r#"{"sessions":0}"#,
            r#"{"days":["mon","funday"]}"#,
            r#"{"skip_dates":["2026-13-01"]}"#,
            r#"{"max_levels":5}"#,
            r#"{}"#,
        ] {
            let r = post("/api/bots/alpha/settings", bad);
            assert_eq!(r.status, 400, "{bad}: {}", r.body);
            assert!(r.json()["error"].is_string());
            assert_eq!(std::fs::read(&f.path).expect("read"), before, "{bad}");
        }
        assert_eq!(
            post("/api/bots/nope/settings", r#"{"levels":3}"#).status,
            404
        );

        // Skip today uses the daemon's date; skip-date adds and removes.
        let r = post("/api/bots/alpha/skip-today", "");
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(r.json()["date"], "2026-12-08");
        assert_eq!(
            daily_of(&f.path, "alpha").skip_dates,
            vec!["2026-12-08", "2026-12-25"]
        );
        let r = post("/api/bots/alpha/skip-date", r#"{"date":"2026-12-31"}"#);
        assert_eq!(r.status, 200);
        let r = post(
            "/api/bots/alpha/skip-date",
            r#"{"date":"2026-12-25","remove":true}"#,
        );
        assert_eq!((r.status, r.json()["changed"].clone()), (200, json!(true)));
        let cfg = Config::load(&f.path).expect("parses the exact new values");
        assert_eq!(
            cfg.bots[0].schedule.daily.as_ref().expect("d").skip_dates,
            vec!["2026-12-08", "2026-12-31"]
        );
        let before = std::fs::read(&f.path).expect("read");
        for bad in [
            r#"{"date":"2026-2-1"}"#,
            r#"{"date":"2026-02-30"}"#,
            r#"{}"#,
            r#"{"date":"2026-12-31","remove":"yes"}"#,
        ] {
            assert_eq!(post("/api/bots/alpha/skip-date", bad).status, 400, "{bad}");
        }
        assert_eq!(post("/api/bots/beta/skip-today", "").status, 400);
        assert_eq!(std::fs::read(&f.path).expect("read"), before);

        // No date from the daemon yet: Skip today waits for it.
        if let Ok(mut st) = f.shared.state.lock() {
            *st = Value::Null;
        }
        assert_eq!(post("/api/bots/alpha/skip-today", "").status, 503);
    }

    #[test]
    fn run_now_relays_the_daemon_answer() {
        let f = start(|bot, device| match (bot, device) {
            ("alpha", Some("BUSY")) => Err((409, "BUSY is busy".into())),
            ("alpha", Some("GONE")) => Err((404, "device GONE is not online".into())),
            ("alpha", d) => Ok(json!({"started": true, "bot": "alpha",
                                       "device": d.unwrap_or("R58M")})),
            _ => Err((404, format!("no bot named {bot}"))),
        });
        let post = |path: &str, body: &str| page(f.port, &f.token, "POST", path, body);
        let r = post("/api/bots/alpha/run-now", "");
        assert_eq!((r.status, r.json()["device"].clone()), (200, json!("R58M")));
        let r = post("/api/bots/alpha/run-now", r#"{"device":"X1"}"#);
        assert_eq!(r.json()["device"], "X1");
        assert_eq!(
            post("/api/bots/alpha/run-now", r#"{"device":"BUSY"}"#).status,
            409
        );
        assert_eq!(
            post("/api/bots/alpha/run-now", r#"{"device":"GONE"}"#).status,
            404
        );
        assert_eq!(post("/api/bots/zeta/run-now", "{}").status, 404);
        assert_eq!(
            post("/api/bots/alpha/run-now", r#"{"device":5}"#).status,
            400
        );
        let r = raw(
            f.port,
            &format!(
                "POST /api/bots/alpha/run-now HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
                 Content-Length: 2\r\n\r\n{{}}",
                f.port
            ),
        );
        assert_eq!(r.status, 403, "run-now needs the token");
    }

    #[test]
    fn state_document_has_the_timeline_with_reasons_and_progress() {
        struct Utc;
        impl Zone for Utc {
            fn local(&self, ms: i64) -> Option<chrono::NaiveDateTime> {
                chrono::DateTime::from_timestamp_millis(ms).map(|d| d.naive_utc())
            }
            fn instants(&self, l: chrono::NaiveDateTime) -> chrono::MappedLocalTime<i64> {
                chrono::MappedLocalTime::Single(l.and_utc().timestamp_millis())
            }
        }
        let cfg = Config::parse(CFG).expect("cfg");
        // 2026-12-08 17:00 UTC.
        let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 8)
            .and_then(|d| d.and_hms_opt(17, 0, 0))
            .expect("t")
            .and_utc()
            .timestamp_millis();
        let min = 60_000;
        let mk = |id, start: i64, share| Session {
            id,
            bot: "alpha".into(),
            start_ms: start,
            start_local: String::new(),
            window_end_ms: now + 240 * min,
            share,
            started_ms: None,
            dropped: None,
            note: None,
        };
        let mut s1 = mk(1, now - 50 * min, 10);
        s1.started_ms = Some(now - 50 * min);
        let mut s2 = mk(2, now - 20 * min, 10);
        s2.started_ms = Some(now - 20 * min);
        s2.dropped = Some(Reason::DeviceLocked);
        s2.note = Some(SessionNote {
            reason: Reason::DeviceLocked,
            at_ms: now - 19 * min,
            detail: "secure lock screen after waking".into(),
            count: 1,
        });
        let mut s3 = mk(3, now + 30 * min, 10);
        s3.note = Some(SessionNote {
            reason: Reason::LowBattery,
            at_ms: now - min,
            detail: "battery 12%".into(),
            count: 2,
        });
        let plans = PlanFile {
            version: 1,
            days: vec![DayPlan {
                device: "R58M".into(),
                date: "2026-12-08".into(),
                bots: vec![BotDay {
                    bot: "alpha".into(),
                    target: Some(30),
                    min_gap_minutes: 20,
                    skip: None,
                }],
                sessions: vec![s1, s2, s3],
                next_id: 4,
            }],
            rest: Vec::new(),
        };
        let rec: RunRecord = serde_json::from_value(json!({
            "run_id": "r1", "bot": "alpha", "version": "1", "channel": "stable",
            "device": "R58M", "started_ts": now - 50 * min, "finished_ts": now - 40 * min,
            "duration_ms": 1, "exit_code": 0, "outcome": "ok", "levels_done": 8,
            "events": {}, "invalid_lines": 0, "protocol_warnings": [], "report_present": false,
            "errors_total": 0, "unknowns": {}, "new_unknown_reasons": [], "collected_files": [],
            "run_dir": "x", "needs_triage": false, "triage_reasons": []
        }))
        .expect("record");
        let devices = vec![
            DeviceView {
                serial: "R58M".into(),
                kind: DeviceKind::Android,
                online: true,
                busy: false,
                running_bot: None,
            },
            DeviceView {
                serial: "00008140-IPHONE".into(),
                kind: DeviceKind::Ios,
                online: true,
                busy: true,
                running_bot: Some("beta".into()),
            },
        ];
        let st = build_state(
            &cfg,
            &plans,
            &[rec],
            &devices,
            &DaemonView {
                paused: true,
                reloads: 2,
                ..DaemonView::default()
            },
            now,
            &Utc,
        );
        assert_eq!(st["paused"], true);
        assert_eq!(st["daemon"]["today"], "2026-12-08");
        assert_eq!(st["daemon"]["reloads"], 2);
        let phone = &st["devices"][0];
        assert_eq!(
            (phone["kind"].clone(), phone["daily_supported"].clone()),
            (json!("android"), json!(true))
        );
        let tl = &phone["timeline"];
        let statuses: Vec<&str> = tl["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .map(|s| s["status"].as_str().expect("status"))
            .collect();
        assert_eq!(statuses, vec!["started", "dropped", "pending"]);
        assert_eq!(tl["sessions"][1]["dropped_reason"], "device_locked");
        assert_eq!(tl["sessions"][1]["note"]["reason"], "device_locked");
        assert_eq!(tl["sessions"][2]["note"]["reason"], "low_battery");
        assert_eq!(tl["sessions"][2]["note"]["count"], 2);
        assert_eq!(tl["sessions"][2]["start_local"], "2026-12-08 17:30:00");
        // Share 10 plus 20 carried from the two started sessions minus 8 played, capped at
        // the 22 left of 30.
        assert_eq!(tl["sessions"][2]["max_levels"], 22);
        assert_eq!(tl["sessions"][0]["max_levels"], Value::Null);
        assert_eq!(
            tl["bots"][0],
            json!({"bot": "alpha", "done": 8, "target": 30, "skip": null})
        );
        assert_eq!(tl["runs"][0]["levels_done"], 8);
        let iphone = &st["devices"][1];
        assert_eq!(
            (
                iphone["kind"].clone(),
                iphone["daily_supported"].clone(),
                iphone["timeline"].clone(),
                iphone["running_bot"].clone()
            ),
            (json!("ios"), json!(false), Value::Null, json!("beta"))
        );
        let alpha = &st["bots"][0];
        assert_eq!(alpha["today"], json!({"done": 8, "target": 30}));
        assert_eq!(alpha["next"]["session"], 3);
        assert_eq!(alpha["next"]["max_levels"], 22);
        assert_eq!(alpha["skip_dates"], json!(["2026-12-25"]));
        assert_eq!(alpha["run_devices"], json!(["R58M"]));
        assert_eq!(alpha["daily"]["levels"], json!([25, 35]));
        let beta = &st["bots"][1];
        assert_eq!(
            (beta["daily"].clone(), beta["next"].clone()),
            (Value::Null, Value::Null)
        );
    }
}
