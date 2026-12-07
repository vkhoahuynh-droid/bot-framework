//! `windows-ios`: drive a stock iPhone through a preinstalled WebDriverAgent (WDA).
//!
//! The manager starts WDA and forwards its port with the pinned go-ios
//! (`protocols/ios-host.md`), then passes `--wda-url http://127.0.0.1:<port>` and
//! `--device <udid>`. [`IosWdaDevice`] is a zero-dependency WDA client:
//!
//! - blocking HTTP/1.1 over [`std::net::TcpStream`] (connect timeout 10 s, I/O 30 s;
//!   `Content-Length`, `Transfer-Encoding: chunked` and connection-close bodies);
//! - JSON through [`JsonValue::parse`], base64 through [`base64_decode`];
//! - one lazily created WDA session, deleted on [`IosWdaDevice::close`] or drop;
//! - **measured** pixel-to-point scale: PNG IHDR size / `window/size`, cached per session
//!   and re-measured whenever the screenshot size changes (rotation). Never assumed;
//! - input as W3C pointer actions in points (`POST /session/{id}/actions`).
//!
//! Bots use it through [`GameDevice`], with screenshot-pixel coordinates, like Android.
//!
//! ```no_run
//! use android_driver_starter::{GameDevice, IosWdaDevice};
//! let mut dev = IosWdaDevice::new("http://127.0.0.1:8100", "00008110-000A1B2C3D4E5F60")?;
//! dev.status()?; // WDA reachable and ready
//! let png = dev.screenshot_png()?; // also measures the scale (3.0 on an iPhone 16e)
//! dev.tap(585, 1266)?; // pixels; sent as (195, 422) pt
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use crate::contract::{json_object, JsonValue};
use crate::game_device::GameDevice;
use crate::humanizer::TimedPoint;
use crate::transport::TransportError;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// TCP connect timeout for every WDA request.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Read/write timeout for every WDA request (screenshots are a few MB of base64).
pub const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `ios apps` may run before it is killed.
pub const IOS_TOOL_TIMEOUT: Duration = Duration::from_secs(30);
/// Finger rest between down and up in [`IosWdaDevice`] taps.
pub const TAP_HOLD_MS: u64 = 40;

const MAX_HEADER_BYTES: u64 = 64 * 1024;
const MAX_BODY_BYTES: u64 = 64 * 1024 * 1024;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
/// Measured scales outside this range are rejected as nonsense.
const SCALE_RANGE: std::ops::RangeInclusive<f64> = 0.5..=10.0;
/// Maximum relative difference between the x and y scale (catches orientation mismatch).
const SCALE_SKEW: f64 = 0.02;

// ---------------------------------------------------------------------------------------
// URL.

/// A parsed `http://host[:port][/prefix]` WDA base URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WdaUrl {
    /// Host name or IP (IPv6 without brackets).
    pub host: String,
    pub port: u16,
    /// Path prefix without a trailing `/` (usually empty).
    pub base_path: String,
}

impl WdaUrl {
    /// Accepts only plain `http://`: the forwarded WDA port speaks HTTP.
    pub fn parse(url: &str) -> Result<Self, String> {
        let url = url.trim();
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| format!("{url:?} must start with http:// (WDA speaks plain HTTP)"))?;
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        if authority.contains('@') {
            return Err(format!("{url:?}: credentials in the URL are not supported"));
        }
        let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
            let (host, after) = v6
                .split_once(']')
                .ok_or_else(|| format!("{url:?}: unclosed '[' in host"))?;
            match after {
                "" => (host, None),
                p => (
                    host,
                    Some(
                        p.strip_prefix(':')
                            .ok_or_else(|| format!("{url:?}: bad port"))?,
                    ),
                ),
            }
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (authority, None),
            }
        };
        if host.is_empty()
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
        {
            return Err(format!("{url:?}: invalid host"));
        }
        let port = match port {
            None => 80,
            Some(p) => p
                .parse::<u16>()
                .ok()
                .filter(|&p| p != 0)
                .ok_or_else(|| format!("{url:?}: invalid port"))?,
        };
        if path.bytes().any(|b| b <= b' ' || matches!(b, b'?' | b'#')) {
            return Err(format!(
                "{url:?}: query, fragment or spaces are not supported"
            ));
        }
        Ok(Self {
            host: host.to_string(),
            port,
            base_path: path.trim_end_matches('/').to_string(),
        })
    }

    fn host_header(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

// ---------------------------------------------------------------------------------------
// Minimal HTTP/1.1 client.

/// Status and body of one HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

fn protocol_error(message: impl Into<String>) -> TransportError {
    TransportError::Wda {
        status: None,
        message: message.into(),
    }
}

/// Sends one request with `Connection: close` and reads the whole response.
fn http_request(
    url: &WdaUrl,
    method: &str,
    path: &str,
    body: Option<&str>,
    timeouts: (Duration, Duration),
) -> Result<HttpResponse, TransportError> {
    let target = format!("{}{}", url.base_path, path);
    let context = |what: &str| format!("{what} WDA {method} {}{target}", url.host_header());
    let io_err = |what: &str| {
        let context = context(what);
        move |source| TransportError::Io { context, source }
    };
    let (connect_timeout, io_timeout) = timeouts;
    let addrs = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(io_err("resolve"))?;
    let mut last_err = io::Error::new(io::ErrorKind::NotFound, "host resolved to no address");
    let mut stream = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, connect_timeout) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last_err = e,
        }
    }
    let mut stream = stream.ok_or_else(|| io_err("connect to")(last_err))?;
    stream
        .set_read_timeout(Some(io_timeout))
        .and_then(|()| stream.set_write_timeout(Some(io_timeout)))
        .map_err(io_err("configure"))?;
    let _ = stream.set_nodelay(true);

    let mut request = format!(
        "{method} {target} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\n\
         User-Agent: bot-wda-client\r\nConnection: close\r\n",
        url.host_header()
    );
    match body {
        Some(b) => request.push_str(&format!(
            "Content-Type: application/json;charset=utf-8\r\nContent-Length: {}\r\n\r\n{b}",
            b.len()
        )),
        None if method == "POST" => request.push_str("Content-Length: 0\r\n\r\n"),
        None => request.push_str("\r\n"),
    }
    stream
        .write_all(request.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(io_err("send"))?;
    read_response(&mut BufReader::new(stream)).map_err(|e| match e {
        TransportError::Io { source, .. } => io_err("read response of")(source),
        TransportError::Wda { status, message } => TransportError::Wda {
            status,
            message: format!("{}: {message}", context("bad response from")),
        },
        other => other,
    })
}

/// Reads one line (CRLF or LF), bounded by `budget`.
fn read_line<R: BufRead>(r: &mut R, budget: &mut u64) -> Result<String, TransportError> {
    let mut buf = Vec::new();
    let n = (&mut *r)
        .take(*budget)
        .read_until(b'\n', &mut buf)
        .map_err(|source| TransportError::Io {
            context: String::new(),
            source,
        })?;
    *budget = budget.saturating_sub(n as u64);
    if buf.last() != Some(&b'\n') {
        return Err(protocol_error(if *budget == 0 {
            "header section too large"
        } else {
            "connection closed in the middle of a line"
        }));
    }
    buf.pop();
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    String::from_utf8(buf).map_err(|_| protocol_error("non-UTF-8 header line"))
}

fn read_exact_body<R: Read>(r: &mut R, len: u64, out: &mut Vec<u8>) -> Result<(), TransportError> {
    if out.len() as u64 + len > MAX_BODY_BYTES {
        return Err(protocol_error("response body too large"));
    }
    let start = out.len();
    (&mut *r)
        .take(len)
        .read_to_end(out)
        .map_err(|source| TransportError::Io {
            context: String::new(),
            source,
        })?;
    if (out.len() - start) as u64 != len {
        return Err(protocol_error(
            "connection closed before the body was complete",
        ));
    }
    Ok(())
}

/// Parses an HTTP/1.x response: status line, headers, then a `Content-Length`,
/// `chunked` or read-until-close body. Interim `1xx` responses are skipped.
pub fn read_response<R: BufRead>(r: &mut R) -> Result<HttpResponse, TransportError> {
    let mut budget = MAX_HEADER_BYTES;
    let (status, content_length, chunked) = loop {
        let line = read_line(r, &mut budget)?;
        let mut parts = line.splitn(3, ' ');
        let version = parts.next().unwrap_or_default();
        let status = parts
            .next()
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|s| (100..1000).contains(s));
        let Some(status) = status.filter(|_| version.starts_with("HTTP/1.")) else {
            return Err(protocol_error(format!("bad status line {line:?}")));
        };
        let mut content_length: Option<u64> = None;
        let mut chunked = false;
        loop {
            let header = read_line(r, &mut budget)?;
            if header.is_empty() {
                break;
            }
            let Some((name, value)) = header.split_once(':') else {
                return Err(protocol_error(format!("bad header line {header:?}")));
            };
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                let n = value
                    .parse::<u64>()
                    .map_err(|_| protocol_error(format!("bad Content-Length {value:?}")))?;
                if content_length.is_some_and(|old| old != n) {
                    return Err(protocol_error("conflicting Content-Length headers"));
                }
                content_length = Some(n);
            } else if name.eq_ignore_ascii_case("transfer-encoding") {
                chunked = value
                    .rsplit(',')
                    .next()
                    .is_some_and(|last| last.trim().eq_ignore_ascii_case("chunked"));
                if !chunked {
                    return Err(protocol_error(format!(
                        "unsupported Transfer-Encoding {value:?}"
                    )));
                }
            }
        }
        if !(100..200).contains(&status) {
            break (status, content_length, chunked);
        }
    };

    let mut body = Vec::new();
    if status == 204 || status == 304 {
        // No body by definition.
    } else if chunked {
        let mut budget = MAX_HEADER_BYTES;
        loop {
            let line = read_line(r, &mut budget)?;
            let size_text = line.split(';').next().unwrap_or_default().trim();
            let size = u64::from_str_radix(size_text, 16)
                .map_err(|_| protocol_error(format!("bad chunk size {line:?}")))?;
            if size == 0 {
                // Trailers until the blank line.
                while !read_line(r, &mut budget)?.is_empty() {}
                break;
            }
            read_exact_body(r, size, &mut body)?;
            if !read_line(r, &mut budget)?.is_empty() {
                return Err(protocol_error("missing CRLF after chunk"));
            }
        }
    } else if let Some(len) = content_length {
        read_exact_body(r, len, &mut body)?;
    } else {
        (&mut *r)
            .take(MAX_BODY_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|source| TransportError::Io {
                context: String::new(),
                source,
            })?;
        if body.len() as u64 > MAX_BODY_BYTES {
            return Err(protocol_error("response body too large"));
        }
    }
    Ok(HttpResponse { status, body })
}

// ---------------------------------------------------------------------------------------
// base64 + PNG.

/// Decodes standard (or URL-safe) base64. Whitespace is ignored and padding is optional.
pub fn base64_decode(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3 + 3);
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    let mut symbols = 0usize;
    let mut padding = 0usize;
    for (i, &b) in text.as_bytes().iter().enumerate() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => {
                padding += 1;
                continue;
            }
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return Err(format!("invalid base64 byte {b:#04x} at offset {i}")),
        };
        if padding > 0 {
            return Err("base64 data after padding".to_string());
        }
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        symbols += 1;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    if symbols % 4 == 1 {
        return Err("truncated base64".to_string());
    }
    if padding > 2 || (padding > 0 && !(symbols + padding).is_multiple_of(4)) {
        return Err("invalid base64 padding".to_string());
    }
    Ok(out)
}

/// `(width, height)` from a PNG's IHDR chunk (bytes 16..24), or `None` when `png` is not
/// a PNG or a dimension is zero.
pub fn png_dimensions(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[..8] != PNG_SIGNATURE || &png[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    (w > 0 && h > 0).then_some((w, h))
}

// ---------------------------------------------------------------------------------------
// Scale.

/// Measured screenshot-pixel to WDA-point scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scale {
    pub png_w: u32,
    pub png_h: u32,
    /// `GET /window/size` in points.
    pub win_w: f64,
    pub win_h: f64,
    /// Pixels per point.
    pub x: f64,
    pub y: f64,
}

impl Scale {
    /// Checks both sizes and derives the scale. Rejects zero, non-finite, implausible
    /// (outside 0.5..=10) or skewed (x and y differ by more than 2 %, e.g. a portrait
    /// screenshot against a landscape window) values instead of guessing.
    pub fn measure(png_w: u32, png_h: u32, win_w: f64, win_h: f64) -> Result<Self, String> {
        if png_w == 0 || png_h == 0 {
            return Err(format!("invalid screenshot size {png_w}x{png_h}"));
        }
        if !(win_w.is_finite() && win_h.is_finite() && win_w > 0.0 && win_h > 0.0) {
            return Err(format!("invalid window size {win_w}x{win_h} pt"));
        }
        let x = f64::from(png_w) / win_w;
        let y = f64::from(png_h) / win_h;
        if !SCALE_RANGE.contains(&x) || !SCALE_RANGE.contains(&y) {
            return Err(format!(
                "implausible scale {x:.3}x{y:.3} (screenshot {png_w}x{png_h} px, window {win_w}x{win_h} pt)"
            ));
        }
        if (x - y).abs() / x.max(y) > SCALE_SKEW {
            return Err(format!(
                "screenshot {png_w}x{png_h} px does not match window {win_w}x{win_h} pt \
                 (scale {x:.3} vs {y:.3}; orientation mismatch?)"
            ));
        }
        Ok(Self {
            png_w,
            png_h,
            win_w,
            win_h,
            x,
            y,
        })
    }

    /// Screenshot pixel to WDA point, rounded to 0.01 pt.
    pub fn to_points(&self, x: i32, y: i32) -> (f64, f64) {
        let round = |v: f64| (v * 100.0).round() / 100.0;
        (round(f64::from(x) / self.x), round(f64::from(y) / self.y))
    }
}

// ---------------------------------------------------------------------------------------
// WDA device.

/// WebDriverAgent client for one iPhone (`windows-ios`). See the module docs.
#[derive(Debug)]
pub struct IosWdaDevice {
    url: WdaUrl,
    udid: String,
    ios_tool: Option<PathBuf>,
    session: Option<String>,
    scale: Option<Scale>,
    connect_timeout: Duration,
    io_timeout: Duration,
}

fn is_invalid_session(err: &TransportError) -> bool {
    matches!(err, TransportError::Wda { message, .. } if message.contains("invalid session id"))
}

/// Error text from a WDA body: W3C `{"value":{"error","message"}}` or a legacy non-zero
/// `status`.
fn wda_error_message(json: &JsonValue) -> Option<String> {
    let value = json.get("value");
    if let Some(error) = value
        .and_then(|v| v.get("error"))
        .and_then(JsonValue::as_str)
    {
        let message = value
            .and_then(|v| v.get("message"))
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        return Some(format!("{error}: {message}"));
    }
    let legacy = json.get("status").and_then(JsonValue::as_f64)?;
    (legacy != 0.0).then(|| {
        let detail = match value {
            Some(JsonValue::Str(s)) => s.clone(),
            Some(v) => v.to_compact(),
            None => String::new(),
        };
        format!("legacy status {legacy}: {detail}")
    })
}

fn snippet(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let mut s: String = text
        .chars()
        .take(200)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if text.chars().count() > 200 {
        s.push_str("...");
    }
    s
}

impl IosWdaDevice {
    /// `wda_url` is `http://host:port` (as `--wda-url`); `udid` is the iPhone's UDID. No
    /// network I/O happens here.
    pub fn new(wda_url: &str, udid: &str) -> Result<Self, String> {
        let udid = udid.trim();
        if udid.is_empty() {
            return Err("empty UDID".to_string());
        }
        Ok(Self {
            url: WdaUrl::parse(wda_url)?,
            udid: udid.to_string(),
            ios_tool: None,
            session: None,
            scale: None,
            connect_timeout: CONNECT_TIMEOUT,
            io_timeout: IO_TIMEOUT,
        })
    }

    /// Pinned go-ios `ios` executable, used by [`GameDevice::installed_version`].
    pub fn with_ios_tool(mut self, tool: impl Into<PathBuf>) -> Self {
        self.ios_tool = Some(tool.into());
        self
    }

    /// Overrides [`CONNECT_TIMEOUT`] and [`IO_TIMEOUT`].
    pub fn with_timeouts(mut self, connect: Duration, io: Duration) -> Self {
        self.connect_timeout = connect;
        self.io_timeout = io;
        self
    }

    pub fn udid(&self) -> &str {
        &self.udid
    }

    pub fn url(&self) -> &WdaUrl {
        &self.url
    }

    pub fn ios_tool(&self) -> Option<&Path> {
        self.ios_tool.as_deref()
    }

    /// `wda:<udid>`, the `transport` of the `started` event.
    pub fn describe(&self) -> String {
        format!("wda:{}", self.udid)
    }

    /// The current WDA session id, if one is open.
    pub fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// The scale measured by the last screenshot of this session.
    pub fn scale(&self) -> Option<Scale> {
        self.scale
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&JsonValue>,
    ) -> Result<(u16, JsonValue), TransportError> {
        let text = body.map(JsonValue::to_compact);
        let resp = http_request(
            &self.url,
            method,
            path,
            text.as_deref(),
            (self.connect_timeout, self.io_timeout),
        )?;
        let parsed = std::str::from_utf8(&resp.body)
            .map_err(|_| "body is not UTF-8".to_string())
            .and_then(|t| JsonValue::parse(t.trim()));
        if !(200..300).contains(&resp.status) {
            let message = parsed
                .ok()
                .and_then(|j| wda_error_message(&j))
                .unwrap_or_else(|| snippet(&resp.body));
            return Err(TransportError::Wda {
                status: Some(resp.status),
                message: format!("{method} {path}: {message}"),
            });
        }
        let json = parsed.map_err(|e| TransportError::Wda {
            status: Some(resp.status),
            message: format!("{method} {path}: {e}"),
        })?;
        if let Some(message) = wda_error_message(&json) {
            return Err(TransportError::Wda {
                status: Some(resp.status),
                message: format!("{method} {path}: {message}"),
            });
        }
        Ok((resp.status, json))
    }

    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&JsonValue>,
    ) -> Result<JsonValue, TransportError> {
        self.request(method, path, body).map(|(_, json)| json)
    }

    /// `GET /status`: Ok only for HTTP 200 with `value.ready == true`. Needs no session.
    pub fn status(&self) -> Result<(), TransportError> {
        let (status, json) = self.request("GET", "/status", None)?;
        if status != 200 {
            return Err(TransportError::Wda {
                status: Some(status),
                message: "GET /status: expected HTTP 200".to_string(),
            });
        }
        match json.get("value").and_then(|v| v.get("ready")) {
            Some(JsonValue::Bool(true)) => Ok(()),
            other => Err(TransportError::Wda {
                status: Some(status),
                message: format!(
                    "GET /status: WDA is not ready (value.ready = {})",
                    other.map_or_else(|| "missing".to_string(), JsonValue::to_compact)
                ),
            }),
        }
    }

    /// Returns the open session id, creating one with `POST /session` if needed.
    pub fn open_session(&mut self) -> Result<String, TransportError> {
        if let Some(id) = &self.session {
            return Ok(id.clone());
        }
        let body = json_object([(
            "capabilities",
            json_object([("alwaysMatch", json_object([]))]),
        )]);
        let json = self.call("POST", "/session", Some(&body))?;
        let id = json
            .get("sessionId")
            .and_then(JsonValue::as_str)
            .or_else(|| {
                json.get("value")
                    .and_then(|v| v.get("sessionId"))
                    .and_then(JsonValue::as_str)
            })
            .filter(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            })
            .ok_or_else(|| TransportError::Wda {
                status: None,
                message: format!(
                    "POST /session: no usable sessionId in {}",
                    json.to_compact()
                ),
            })?
            .to_string();
        self.session = Some(id.clone());
        self.scale = None;
        Ok(id)
    }

    /// Deletes the session (`DELETE /session/{id}`). A session WDA already forgot counts
    /// as closed. Also done on drop.
    pub fn close(&mut self) -> Result<(), TransportError> {
        let Some(id) = self.session.take() else {
            return Ok(());
        };
        self.scale = None;
        match self.call("DELETE", &format!("/session/{id}"), None) {
            Err(e) if !is_invalid_session(&e) => Err(e),
            _ => Ok(()),
        }
    }

    /// A request under `/session/{id}`. When WDA restarted and forgot the session, opens
    /// a new one and retries once.
    fn session_call(
        &mut self,
        method: &str,
        suffix: &str,
        body: Option<&JsonValue>,
    ) -> Result<JsonValue, TransportError> {
        let id = self.open_session()?;
        match self.call(method, &format!("/session/{id}{suffix}"), body) {
            Err(e) if is_invalid_session(&e) => {
                eprintln!("[wda] session {id} is gone ({e}); opening a new one");
                self.session = None;
                self.scale = None;
                let id = self.open_session()?;
                self.call(method, &format!("/session/{id}{suffix}"), body)
            }
            other => other,
        }
    }

    /// Measures the scale for a `png_w` x `png_h` screenshot from `GET /window/size`.
    fn measure_scale(&mut self, png_w: u32, png_h: u32) -> Result<Scale, TransportError> {
        let json = self.session_call("GET", "/window/size", None)?;
        let size = json.get("value");
        let dim = |k: &str| size.and_then(|v| v.get(k)).and_then(JsonValue::as_f64);
        let (Some(win_w), Some(win_h)) = (dim("width"), dim("height")) else {
            return Err(protocol_error(format!(
                "GET /window/size: no value.width/height in {}",
                json.to_compact()
            )));
        };
        let scale = Scale::measure(png_w, png_h, win_w, win_h).map_err(protocol_error)?;
        eprintln!(
            "[wda] scale {:.3}x{:.3} (screenshot {png_w}x{png_h} px, window {win_w}x{win_h} pt)",
            scale.x, scale.y
        );
        Ok(scale)
    }

    /// The scale for this session, taking a screenshot to measure it when needed.
    pub fn ensure_scale(&mut self) -> Result<Scale, TransportError> {
        if let Some(scale) = self.scale {
            return Ok(scale);
        }
        self.screenshot_png()?;
        self.scale
            .ok_or_else(|| protocol_error("scale not measured after screenshot"))
    }

    /// `POST /session/{id}/actions` with one touch pointer.
    fn perform(&mut self, actions: Vec<JsonValue>) -> Result<(), TransportError> {
        let body = json_object([(
            "actions",
            JsonValue::Array(vec![json_object([
                ("type", "pointer".into()),
                ("id", "finger1".into()),
                ("parameters", json_object([("pointerType", "touch".into())])),
                ("actions", JsonValue::Array(actions)),
            ])]),
        )]);
        self.session_call("POST", "/actions", Some(&body))?;
        Ok(())
    }
}

fn pointer_move(duration: u64, (x, y): (f64, f64)) -> JsonValue {
    json_object([
        ("type", "pointerMove".into()),
        ("duration", duration.into()),
        ("x", x.into()),
        ("y", y.into()),
    ])
}

fn pointer_button(kind: &str) -> JsonValue {
    json_object([("type", kind.into()), ("button", 0u64.into())])
}

fn pause(duration: u64) -> JsonValue {
    json_object([("type", "pause".into()), ("duration", duration.into())])
}

impl GameDevice for IosWdaDevice {
    /// `GET /session/{id}/screenshot`, base64-decoded and checked. Re-measures the scale
    /// when the screenshot size differs from the cached one.
    fn screenshot_png(&mut self) -> Result<Vec<u8>, TransportError> {
        let json = self.session_call("GET", "/screenshot", None)?;
        let b64 = json
            .get("value")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| protocol_error("GET /screenshot: value is not a base64 string"))?;
        let png =
            base64_decode(b64).map_err(|e| protocol_error(format!("GET /screenshot: {e}")))?;
        let (w, h) =
            png_dimensions(&png).ok_or(TransportError::InvalidScreencap { len: png.len() })?;
        if self.scale.is_none_or(|s| (s.png_w, s.png_h) != (w, h)) {
            self.scale = Some(self.measure_scale(w, h)?);
        }
        Ok(png)
    }

    fn tap(&mut self, x: i32, y: i32) -> Result<(), TransportError> {
        let at = self.ensure_scale()?.to_points(x, y);
        self.perform(vec![
            pointer_move(0, at),
            pointer_button("pointerDown"),
            pause(TAP_HOLD_MS),
            pointer_button("pointerUp"),
        ])
    }

    /// One held touch: move to the first point, down, one `pointerMove` per later point
    /// lasting its `t_ms` delta (at least 1 ms), up.
    fn drag(&mut self, points: &[TimedPoint]) -> Result<(), TransportError> {
        let Some((first, rest)) = points.split_first() else {
            return Ok(());
        };
        let scale = self.ensure_scale()?;
        let mut actions = Vec::with_capacity(points.len() + 2);
        actions.push(pointer_move(0, scale.to_points(first.x, first.y)));
        actions.push(pointer_button("pointerDown"));
        let mut prev_t = first.t_ms;
        for p in rest {
            let duration = u64::from(p.t_ms.saturating_sub(prev_t)).max(1);
            actions.push(pointer_move(duration, scale.to_points(p.x, p.y)));
            prev_t = p.t_ms;
        }
        actions.push(pointer_button("pointerUp"));
        self.perform(actions)
    }

    /// `GET /wda/activeAppInfo` → `value.bundleId`.
    fn foreground_app(&mut self) -> Result<Option<String>, TransportError> {
        let json = self.call("GET", "/wda/activeAppInfo", None)?;
        Ok(json
            .get("value")
            .and_then(|v| v.get("bundleId"))
            .and_then(JsonValue::as_str)
            .filter(|b| !b.is_empty())
            .map(str::to_string))
    }

    /// `POST /session/{id}/wda/apps/launch` with `{"bundleId": app_id}`.
    fn launch_app(&mut self, app_id: &str) -> Result<(), TransportError> {
        if app_id.trim().is_empty() {
            return Err(protocol_error("launch_app: empty bundle id"));
        }
        let body = json_object([("bundleId", app_id.into())]);
        self.session_call("POST", "/wda/apps/launch", Some(&body))?;
        Ok(())
    }

    /// `CFBundleVersion` of `app_id` from `<ios_tool> apps --udid=<udid>`; `Ok(None)` when
    /// no tool is configured or the app is not installed.
    fn installed_version(&mut self, app_id: &str) -> Result<Option<String>, TransportError> {
        let Some(tool) = &self.ios_tool else {
            return Ok(None);
        };
        let args = ["apps".to_string(), format!("--udid={}", self.udid)];
        let stdout = run_with_timeout(tool, &args, IOS_TOOL_TIMEOUT)?;
        parse_ios_apps_version(&stdout, app_id).map_err(|e| TransportError::CommandFailed {
            status: Some(0),
            stderr: format!("{} apps: {e}", tool.display()),
        })
    }
}

impl Drop for IosWdaDevice {
    fn drop(&mut self) {
        if let Err(e) = self.close() {
            eprintln!("[wda] closing the session failed: {e}");
        }
    }
}

/// Runs `program args`, kills it after `timeout`, and returns stdout (non-zero exit is
/// [`TransportError::CommandFailed`] with stderr).
fn run_with_timeout(
    program: &Path,
    args: &[String],
    timeout: Duration,
) -> Result<String, TransportError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| TransportError::Spawn {
            path: program.display().to_string(),
            source,
        })?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => thread::sleep(Duration::from_millis(25)),
            Err(source) => {
                let _ = child.kill();
                return Err(TransportError::Io {
                    context: format!("wait for {}", program.display()),
                    source,
                });
            }
        }
    };
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    match status {
        None => Err(TransportError::CommandFailed {
            status: None,
            stderr: format!("{} timed out after {timeout:?}", program.display()),
        }),
        Some(s) if !s.success() => Err(TransportError::CommandFailed {
            status: s.code(),
            stderr: String::from_utf8_lossy(&stderr).trim().to_string(),
        }),
        Some(_) => Ok(String::from_utf8_lossy(&stdout).into_owned()),
    }
}

/// Finds `CFBundleVersion` of `bundle_id` in `ios apps` output: a JSON array of app
/// objects (`CFBundleIdentifier`, `CFBundleVersion`...). Lines that are not JSON (logs)
/// are skipped. `Ok(None)` when the app is not listed.
pub fn parse_ios_apps_version(stdout: &str, bundle_id: &str) -> Result<Option<String>, String> {
    let whole = JsonValue::parse(stdout.trim());
    let apps = match whole {
        Ok(v) => v,
        Err(first_err) => stdout
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with('['))
            .find_map(|l| JsonValue::parse(l).ok())
            .ok_or(first_err)?,
    };
    let list = apps
        .as_array()
        .ok_or_else(|| "expected a JSON array of apps".to_string())?;
    Ok(list
        .iter()
        .find(|app| app.get("CFBundleIdentifier").and_then(JsonValue::as_str) == Some(bundle_id))
        .and_then(|app| app.get("CFBundleVersion"))
        .and_then(JsonValue::as_str)
        .map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::RunExit;
    use std::io::Cursor;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    // ---- fixtures ------------------------------------------------------------------

    fn base64_encode(data: &[u8]) -> String {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// PNG signature + IHDR header (enough for [`png_dimensions`]).
    fn fake_png(w: u32, h: u32) -> Vec<u8> {
        let mut png = PNG_SIGNATURE.to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&w.to_be_bytes());
        png.extend_from_slice(&h.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png.extend_from_slice(b"-pixels-");
        png
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Req {
        method: String,
        path: String,
        body: String,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Framing {
        Length,
        Chunked,
        Close,
    }

    struct Reply {
        status: u16,
        body: String,
    }

    fn reply(status: u16, body: &str) -> Reply {
        Reply {
            status,
            body: body.to_string(),
        }
    }

    type Handler = Arc<dyn Fn(&Req) -> Reply + Send + Sync>;

    /// A WDA stand-in on `127.0.0.1:0` that records every request.
    struct StubWda {
        url: String,
        log: Arc<Mutex<Vec<Req>>>,
    }

    impl StubWda {
        fn start(framing: Framing, handler: Handler) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub WDA");
            let port = listener.local_addr().expect("stub addr").port();
            let log = Arc::new(Mutex::new(Vec::new()));
            let log2 = Arc::clone(&log);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    let _ = serve_one(stream, framing, &handler, &log2);
                }
            });
            Self {
                url: format!("http://127.0.0.1:{port}"),
                log,
            }
        }

        fn requests(&self) -> Vec<Req> {
            self.log.lock().map(|l| l.clone()).unwrap_or_default()
        }

        fn paths(&self) -> Vec<String> {
            self.requests()
                .iter()
                .map(|r| format!("{} {}", r.method, r.path))
                .collect()
        }

        fn device(&self) -> IosWdaDevice {
            IosWdaDevice::new(&self.url, "00008110-TEST")
                .expect("stub url")
                .with_timeouts(Duration::from_secs(5), Duration::from_secs(5))
        }
    }

    fn serve_one(
        stream: TcpStream,
        framing: Framing,
        handler: &Handler,
        log: &Mutex<Vec<Req>>,
    ) -> io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_string();
        let path = parts.next().unwrap_or_default().to_string();
        let mut len = 0usize;
        loop {
            let mut h = String::new();
            reader.read_line(&mut h)?;
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                if k.eq_ignore_ascii_case("content-length") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body)?;
        let req = Req {
            method,
            path,
            body: String::from_utf8_lossy(&body).into_owned(),
        };
        let r = handler(&req);
        if let Ok(mut l) = log.lock() {
            l.push(req);
        }
        let mut out = stream;
        let head = format!(
            "HTTP/1.1 {} X\r\nContent-Type: application/json\r\n",
            r.status
        );
        match framing {
            Framing::Length => write!(
                out,
                "{head}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                r.body.len(),
                r.body
            )?,
            Framing::Close => write!(out, "{head}Connection: close\r\n\r\n{}", r.body)?,
            Framing::Chunked => {
                write!(out, "{head}Transfer-Encoding: chunked\r\n\r\n")?;
                for chunk in r.body.as_bytes().chunks(7) {
                    write!(out, "{:x};ext=1\r\n", chunk.len())?;
                    out.write_all(chunk)?;
                    out.write_all(b"\r\n")?;
                }
                out.write_all(b"0\r\nX-Trailer: 1\r\n\r\n")?;
            }
        }
        out.flush()
    }

    /// A fake phone: screenshot/window sizes can change while the stub runs.
    #[derive(Clone)]
    struct Phone {
        png: Arc<Mutex<(u32, u32)>>,
        win: Arc<Mutex<(String, String)>>,
        sessions: Arc<AtomicUsize>,
        bundle: &'static str,
        ready: bool,
        /// Session ids WDA no longer knows (simulates a WDA restart).
        dead_sessions: Arc<Mutex<Vec<String>>>,
    }

    impl Phone {
        fn new(png: (u32, u32), win: (u32, u32)) -> Self {
            Self {
                png: Arc::new(Mutex::new(png)),
                win: Arc::new(Mutex::new((win.0.to_string(), win.1.to_string()))),
                sessions: Arc::new(AtomicUsize::new(0)),
                bundle: "com.example.fillwords",
                ready: true,
                dead_sessions: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn set_png(&self, png: (u32, u32)) {
            if let Ok(mut p) = self.png.lock() {
                *p = png;
            }
        }

        fn set_win(&self, w: &str, h: &str) {
            if let Ok(mut s) = self.win.lock() {
                *s = (w.to_string(), h.to_string());
            }
        }

        fn handler(&self) -> Handler {
            let phone = self.clone();
            Arc::new(move |req: &Req| phone.route(req))
        }

        fn route(&self, req: &Req) -> Reply {
            let p = req.path.as_str();
            if let Some(rest) = p.strip_prefix("/session/") {
                let id = rest.split('/').next().unwrap_or_default();
                let dead = self
                    .dead_sessions
                    .lock()
                    .map(|d| d.iter().any(|s| s == id))
                    .unwrap_or(false);
                if dead {
                    return reply(
                        404,
                        r#"{"value":{"error":"invalid session id","message":"Session does not exist","traceback":""},"sessionId":null}"#,
                    );
                }
            }
            let sid = format!("S{}", self.sessions.load(Ordering::SeqCst));
            match (req.method.as_str(), p) {
                ("GET", "/status") => reply(
                    200,
                    &format!(
                        r#"{{"value":{{"ready":{},"message":"WebDriverAgent is ready to accept commands","state":"success"}},"sessionId":null}}"#,
                        self.ready
                    ),
                ),
                ("POST", "/session") => {
                    let n = self.sessions.fetch_add(1, Ordering::SeqCst) + 1;
                    reply(
                        200,
                        &format!(
                            r#"{{"value":{{"sessionId":"S{n}","capabilities":{{"device":"iphone"}}}},"sessionId":"S{n}"}}"#
                        ),
                    )
                }
                ("GET", "/wda/activeAppInfo") => reply(
                    200,
                    &format!(
                        r#"{{"value":{{"processArguments":{{"env":{{}},"args":[]}},"name":"","pid":4242,"bundleId":"{}"}},"sessionId":"{sid}"}}"#,
                        self.bundle
                    ),
                ),
                _ if p == format!("/session/{sid}/screenshot") && req.method == "GET" => {
                    let (w, h) = self.png.lock().map(|g| *g).unwrap_or((0, 0));
                    reply(
                        200,
                        &format!(
                            r#"{{"value":"{}","sessionId":"{sid}"}}"#,
                            base64_encode(&fake_png(w, h))
                        ),
                    )
                }
                _ if p == format!("/session/{sid}/window/size") && req.method == "GET" => {
                    let (w, h) = self.win.lock().map(|g| g.clone()).unwrap_or_default();
                    reply(
                        200,
                        &format!(r#"{{"value":{{"width":{w},"height":{h}}},"sessionId":"{sid}"}}"#),
                    )
                }
                _ if req.method == "POST"
                    && (p == format!("/session/{sid}/actions")
                        || p == format!("/session/{sid}/wda/apps/launch")) =>
                {
                    reply(200, &format!(r#"{{"value":null,"sessionId":"{sid}"}}"#))
                }
                _ if req.method == "DELETE" && p == format!("/session/{sid}") => {
                    reply(200, r#"{"value":null,"sessionId":null}"#)
                }
                _ => reply(
                    404,
                    &format!(
                        r#"{{"value":{{"error":"unknown command","message":"Unhandled endpoint: {p}","traceback":""}},"sessionId":null}}"#
                    ),
                ),
            }
        }
    }

    fn actions_bodies(stub: &StubWda) -> Vec<String> {
        stub.requests()
            .into_iter()
            .filter(|r| r.path.ends_with("/actions"))
            .map(|r| r.body)
            .collect()
    }

    fn wrap_actions(inner: &str) -> String {
        format!(
            r#"{{"actions":[{{"type":"pointer","id":"finger1","parameters":{{"pointerType":"touch"}},"actions":[{inner}]}}]}}"#
        )
    }

    // ---- scaling and input ---------------------------------------------------------

    #[test]
    fn iphone_16e_scale_is_measured_and_tap_is_sent_in_points() {
        // iPhone 16e portrait: 1170x2532 px screenshot, 390x844 pt window (@3x).
        let phone = Phone::new((1170, 2532), (390, 844));
        let stub = StubWda::start(Framing::Length, phone.handler());
        let mut dev = stub.device();
        assert!(dev.status().is_ok());
        assert_eq!(dev.scale(), None);
        let png = dev.screenshot_png().expect("screenshot");
        assert_eq!(png_dimensions(&png), Some((1170, 2532)));
        let scale = dev.scale().expect("measured");
        assert_eq!((scale.x, scale.y), (3.0, 3.0));
        assert_eq!((scale.win_w, scale.win_h), (390.0, 844.0));

        assert!(dev.tap(585, 1266).is_ok());
        assert_eq!(
            actions_bodies(&stub),
            [wrap_actions(
                r#"{"type":"pointerMove","duration":0,"x":195,"y":422},{"type":"pointerDown","button":0},{"type":"pause","duration":40},{"type":"pointerUp","button":0}"#
            )]
        );
        assert_eq!(
            stub.paths(),
            [
                "GET /status",
                "POST /session",
                "GET /session/S1/screenshot",
                "GET /session/S1/window/size",
                "POST /session/S1/actions",
            ]
        );
        let session_req = &stub.requests()[1];
        assert_eq!(session_req.body, r#"{"capabilities":{"alwaysMatch":{}}}"#);
    }

    #[test]
    fn drag_scales_points_and_keeps_exact_durations() {
        let phone = Phone::new((1170, 2532), (390, 844));
        let stub = StubWda::start(Framing::Length, phone.handler());
        let mut dev = stub.device();
        let pts = [
            TimedPoint {
                x: 300,
                y: 600,
                t_ms: 0,
            },
            TimedPoint {
                x: 300,
                y: 600,
                t_ms: 45,
            },
            TimedPoint {
                x: 600,
                y: 901,
                t_ms: 130,
            },
            TimedPoint {
                x: 900,
                y: 1200,
                t_ms: 130,
            },
            TimedPoint {
                x: 1169,
                y: 2531,
                t_ms: 147,
            },
        ];
        // No screenshot yet: drag measures the scale first.
        assert!(dev.drag(&pts).is_ok());
        assert_eq!(
            actions_bodies(&stub),
            [wrap_actions(
                r#"{"type":"pointerMove","duration":0,"x":100,"y":200},{"type":"pointerDown","button":0},{"type":"pointerMove","duration":45,"x":100,"y":200},{"type":"pointerMove","duration":85,"x":200,"y":300.33},{"type":"pointerMove","duration":1,"x":300,"y":400},{"type":"pointerMove","duration":17,"x":389.67,"y":843.67},{"type":"pointerUp","button":0}"#
            )]
        );
        // An empty drag sends nothing.
        assert!(dev.drag(&[]).is_ok());
        assert_eq!(actions_bodies(&stub).len(), 1);
    }

    #[test]
    fn second_device_at_2x_proves_the_scale_is_measured() {
        // A 750x1334 px / 375x667 pt (@2x) phone.
        let phone = Phone::new((750, 1334), (375, 667));
        let stub = StubWda::start(Framing::Length, phone.handler());
        let mut dev = stub.device();
        assert!(dev.tap(100, 200).is_ok());
        let scale = dev.scale().expect("measured");
        assert_eq!((scale.x, scale.y), (2.0, 2.0));
        assert_eq!(
            actions_bodies(&stub),
            [wrap_actions(
                r#"{"type":"pointerMove","duration":0,"x":50,"y":100},{"type":"pointerDown","button":0},{"type":"pause","duration":40},{"type":"pointerUp","button":0}"#
            )]
        );
    }

    #[test]
    fn scale_is_cached_and_remeasured_when_the_screenshot_size_changes() {
        let phone = Phone::new((1170, 2532), (390, 844));
        let stub = StubWda::start(Framing::Length, phone.handler());
        let mut dev = stub.device();
        assert!(dev.screenshot_png().is_ok());
        assert!(dev.screenshot_png().is_ok());
        assert!(dev.tap(3, 3).is_ok());
        let window_calls = |s: &StubWda| {
            s.paths()
                .iter()
                .filter(|p| p.ends_with("/window/size"))
                .count()
        };
        assert_eq!(window_calls(&stub), 1, "cached per session");

        // Rotate to landscape: new screenshot size, new window size.
        phone.set_png((2532, 1170));
        phone.set_win("844", "390");
        assert!(dev.screenshot_png().is_ok());
        assert_eq!(window_calls(&stub), 2);
        let s = dev.scale().expect("scale");
        assert_eq!((s.png_w, s.png_h, s.x, s.y), (2532, 1170, 3.0, 3.0));
    }

    #[test]
    fn rejects_invalid_or_mismatched_dimensions() {
        let phone = Phone::new((1170, 2532), (0, 844));
        let stub = StubWda::start(Framing::Length, phone.handler());
        let mut dev = stub.device();
        let err = dev.tap(1, 1).expect_err("zero width");
        assert!(err.to_string().contains("invalid window size"), "{err}");
        assert_eq!(dev.scale(), None);
        assert!(
            actions_bodies(&stub).is_empty(),
            "never taps with a guessed scale"
        );

        // Portrait screenshot against a landscape window.
        phone.set_win("844", "390");
        let err = dev.screenshot_png().expect_err("skewed");
        assert!(err.to_string().contains("orientation mismatch"), "{err}");

        // Non-numeric sizes.
        phone.set_win("\"wide\"", "844");
        assert!(dev.screenshot_png().is_err());

        // A zero-sized PNG is not a screenshot.
        phone.set_win("390", "844");
        phone.set_png((0, 2532));
        assert!(matches!(
            dev.screenshot_png(),
            Err(TransportError::InvalidScreencap { .. })
        ));

        assert!(Scale::measure(1170, 2532, f64::NAN, 844.0).is_err());
        assert!(Scale::measure(1170, 2532, 1170.0 * 4.0, 2532.0 * 4.0).is_err());
        assert!(Scale::measure(0, 2532, 390.0, 844.0).is_err());
        let ok = Scale::measure(1080, 2340, 375.0, 812.0).expect("@2.88");
        assert!((ok.x - 2.88).abs() < 1e-9);
    }

    // ---- app info, status, session -------------------------------------------------

    #[test]
    fn foreground_app_and_launch() {
        let phone = Phone::new((1170, 2532), (390, 844));
        let stub = StubWda::start(Framing::Length, phone.handler());
        let mut dev = stub.device();
        assert_eq!(
            dev.foreground_app().ok().flatten().as_deref(),
            Some("com.example.fillwords")
        );
        assert!(dev.launch_app("com.example.fillwords").is_ok());
        assert!(dev.launch_app(" ").is_err());
        let launch = stub
            .requests()
            .into_iter()
            .find(|r| r.path.ends_with("/wda/apps/launch"))
            .expect("launch request");
        assert_eq!(launch.path, "/session/S1/wda/apps/launch");
        assert_eq!(launch.body, r#"{"bundleId":"com.example.fillwords"}"#);

        let mut springboard = Phone::new((1170, 2532), (390, 844));
        springboard.bundle = "";
        let stub2 = StubWda::start(Framing::Length, springboard.handler());
        assert_eq!(stub2.device().foreground_app().ok(), Some(None));
    }

    #[test]
    fn status_requires_ready_and_http_200() {
        let mut phone = Phone::new((1170, 2532), (390, 844));
        phone.ready = false;
        let stub = StubWda::start(Framing::Length, phone.handler());
        let err = stub.device().status().expect_err("not ready");
        assert!(matches!(
            err,
            TransportError::Wda {
                status: Some(200),
                ..
            }
        ));
        assert!(err.to_string().contains("not ready"), "{err}");

        let busy = StubWda::start(
            Framing::Length,
            Arc::new(|_: &Req| reply(503, "WDA is starting")),
        );
        let err = busy.device().status().expect_err("503");
        assert!(matches!(
            err,
            TransportError::Wda {
                status: Some(503),
                ..
            }
        ));
        assert!(err.to_string().contains("WDA is starting"), "{err}");

        let accepted = StubWda::start(
            Framing::Length,
            Arc::new(|_: &Req| reply(202, r#"{"value":{"ready":true}}"#)),
        );
        assert!(accepted.device().status().is_err(), "only HTTP 200 counts");
    }

    #[test]
    fn unreachable_wda_is_a_device_error() {
        let port = {
            let l = TcpListener::bind("127.0.0.1:0").expect("bind");
            l.local_addr().expect("addr").port()
        };
        let dev = IosWdaDevice::new(&format!("http://127.0.0.1:{port}"), "U")
            .expect("url")
            .with_timeouts(Duration::from_secs(2), Duration::from_secs(2));
        let err = dev.status().expect_err("nothing listens");
        assert!(matches!(err, TransportError::Io { .. }), "{err:?}");
        assert!(
            err.to_string().contains("connect to WDA GET 127.0.0.1"),
            "{err}"
        );
        assert_eq!(RunExit::for_transport_error(&err), RunExit::Device);
    }

    #[test]
    fn session_is_created_once_and_deleted_on_close_or_drop() {
        let phone = Phone::new((1170, 2532), (390, 844));
        let stub = StubWda::start(Framing::Length, phone.handler());
        {
            let mut dev = stub.device();
            assert_eq!(dev.session_id(), None);
            assert_eq!(dev.open_session().ok().as_deref(), Some("S1"));
            assert!(dev.screenshot_png().is_ok());
            assert!(dev.tap(10, 10).is_ok());
            assert_eq!(dev.session_id(), Some("S1"));
        } // drop
        assert_eq!(
            stub.paths(),
            [
                "POST /session",
                "GET /session/S1/screenshot",
                "GET /session/S1/window/size",
                "POST /session/S1/actions",
                "DELETE /session/S1",
            ]
        );

        let mut dev = stub.device();
        assert!(dev.open_session().is_ok());
        assert!(dev.close().is_ok());
        assert_eq!(dev.session_id(), None);
        assert!(dev.close().is_ok(), "closing twice is a no-op");
        drop(dev);
        let deletes = stub
            .paths()
            .iter()
            .filter(|p| p.starts_with("DELETE"))
            .count();
        assert_eq!(deletes, 2, "one per session, none after an explicit close");
    }

    #[test]
    fn a_forgotten_session_is_reopened_once() {
        let phone = Phone::new((1170, 2532), (390, 844));
        let stub = StubWda::start(Framing::Length, phone.handler());
        let mut dev = stub.device();
        assert!(dev.screenshot_png().is_ok());
        // WDA restarts and forgets S1.
        if let Ok(mut d) = phone.dead_sessions.lock() {
            d.push("S1".to_string());
        }
        assert!(dev.tap(585, 1266).is_ok());
        assert_eq!(dev.session_id(), Some("S2"));
        let paths = stub.paths();
        assert_eq!(
            paths[3..],
            [
                "POST /session/S1/actions",
                "POST /session",
                "POST /session/S2/actions",
            ]
        );
        // Closing a session WDA already forgot is fine too.
        if let Ok(mut d) = phone.dead_sessions.lock() {
            d.push("S2".to_string());
        }
        assert!(dev.close().is_ok());
    }

    #[test]
    fn session_id_may_be_top_level_or_in_value() {
        for body in [
            r#"{"sessionId":"TOP","value":{"capabilities":{}}}"#,
            r#"{"sessionId":null,"value":{"sessionId":"INNER"}}"#,
        ] {
            let b = body.to_string();
            let stub = StubWda::start(
                Framing::Length,
                Arc::new(move |r: &Req| {
                    if r.method == "POST" {
                        reply(200, &b)
                    } else {
                        reply(200, r#"{"value":null}"#)
                    }
                }),
            );
            let mut dev = stub.device();
            let id = dev.open_session().expect("session");
            assert!(id == "TOP" || id == "INNER", "{id}");
        }
        let bad = StubWda::start(
            Framing::Length,
            Arc::new(|_: &Req| reply(200, r#"{"value":{"sessionId":"../x"}}"#)),
        );
        assert!(bad.device().open_session().is_err());
    }

    // ---- HTTP + WDA error mapping --------------------------------------------------

    #[test]
    fn chunked_and_close_delimited_responses_work_end_to_end() {
        for framing in [Framing::Chunked, Framing::Close] {
            let phone = Phone::new((1170, 2532), (390, 844));
            let stub = StubWda::start(framing, phone.handler());
            let mut dev = stub.device();
            assert!(dev.status().is_ok());
            let png = dev.screenshot_png().expect("screenshot");
            assert_eq!(png, fake_png(1170, 2532));
            assert!(dev.tap(585, 1266).is_ok());
            assert_eq!(
                dev.foreground_app().ok().flatten().as_deref(),
                Some("com.example.fillwords")
            );
        }
    }

    #[test]
    fn wda_and_http_errors_map_to_transport_errors() {
        let phone = Phone::new((1170, 2532), (390, 844));
        let stub = StubWda::start(Framing::Chunked, phone.handler());
        let dev = stub.device();
        let err = dev.call("GET", "/nope", None).expect_err("404");
        assert!(matches!(
            err,
            TransportError::Wda {
                status: Some(404),
                ..
            }
        ));
        assert!(err.to_string().contains("unknown command"), "{err}");
        assert_eq!(RunExit::for_transport_error(&err), RunExit::Device);

        let legacy = StubWda::start(
            Framing::Length,
            Arc::new(|_: &Req| reply(200, r#"{"status":13,"value":"boom"}"#)),
        );
        let err = legacy.device().call("GET", "/x", None).expect_err("legacy");
        assert!(err.to_string().contains("legacy status 13: boom"), "{err}");

        let garbage = StubWda::start(Framing::Close, Arc::new(|_: &Req| reply(200, "<html>")));
        let err = garbage
            .device()
            .call("GET", "/x", None)
            .expect_err("not json");
        assert!(matches!(
            err,
            TransportError::Wda {
                status: Some(200),
                ..
            }
        ));

        let not_b64 = StubWda::start(
            Framing::Length,
            Arc::new(|r: &Req| {
                if r.method == "POST" {
                    reply(200, r#"{"sessionId":"S1","value":{}}"#)
                } else {
                    reply(200, r#"{"value":"***"}"#)
                }
            }),
        );
        let err = not_b64.device().screenshot_png().expect_err("bad base64");
        assert!(err.to_string().contains("invalid base64"), "{err}");
    }

    #[test]
    fn reads_http_framings_and_rejects_malformed_responses() {
        let read = |raw: &str| read_response(&mut Cursor::new(raw.as_bytes().to_vec()));
        let ok = |raw: &str| read(raw).expect("valid response");

        let r = ok("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello-extra");
        assert_eq!((r.status, r.body.as_slice()), (200, b"hello".as_slice()));
        let r = ok("HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n5;x=y\r\nhello\r\n1\r\n!\r\n0\r\nT: v\r\n\r\n");
        assert_eq!(r.body, b"hello!");
        let r = ok("HTTP/1.0 500 Internal\r\n\r\n{\"a\":1}");
        assert_eq!(
            (r.status, r.body.as_slice()),
            (500, b"{\"a\":1}".as_slice())
        );
        let r =
            ok("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n");
        assert_eq!((r.status, r.body.len()), (204, 0));
        let r = ok("HTTP/1.1 200 OK\nContent-Length: 2\n\nok");
        assert_eq!(r.body, b"ok");

        for bad in [
            "",
            "garbage\r\n\r\n",
            "HTTP/1.1 abc OK\r\n\r\n",
            "HTTP/2 200 OK\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nshort",
            "HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhiXX0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nBadHeader\r\n\r\n",
        ] {
            assert!(read(bad).is_err(), "accepted {bad:?}");
        }
        let huge = format!("HTTP/1.1 200 OK\r\nX: {}\r\n\r\n", "a".repeat(70_000));
        assert!(read(&huge).is_err(), "header budget");
    }

    // ---- helpers -------------------------------------------------------------------

    #[test]
    fn decodes_base64() {
        for data in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
            assert_eq!(base64_decode(&base64_encode(data)).as_deref(), Ok(data));
        }
        assert_eq!(base64_decode("Zm9v\nYmE=").as_deref(), Ok(&b"fooba"[..]));
        assert_eq!(base64_decode("Zm9vYmE").as_deref(), Ok(&b"fooba"[..]));
        assert_eq!(base64_decode("-_-_").ok(), base64_decode("+/+/").ok());
        let png = fake_png(1170, 2532);
        assert_eq!(base64_decode(&base64_encode(&png)), Ok(png));
        for bad in ["Zm9v!", "Z", "Zm9vY", "Zm=9", "Zm9vYmE==="] {
            assert!(base64_decode(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn parses_wda_urls() {
        let u = WdaUrl::parse("http://127.0.0.1:8100").expect("url");
        assert_eq!(
            (u.host.as_str(), u.port, u.base_path.as_str()),
            ("127.0.0.1", 8100, "")
        );
        let u = WdaUrl::parse(" http://localhost:8100/wda/ ").expect("url");
        assert_eq!(
            (u.host.as_str(), u.base_path.as_str()),
            ("localhost", "/wda")
        );
        let u = WdaUrl::parse("http://[::1]:8100").expect("v6");
        assert_eq!((u.host.as_str(), u.port), ("::1", 8100));
        assert_eq!(u.host_header(), "[::1]:8100");
        assert_eq!(WdaUrl::parse("http://wda.local").map(|u| u.port), Ok(80));
        for bad in [
            "https://127.0.0.1:8100",
            "127.0.0.1:8100",
            "http://",
            "http://:8100",
            "http://h:0",
            "http://h:99999",
            "http://u:p@h:1",
            "http://h:1/a?b",
            "http://[::1",
            "http://h st:1",
        ] {
            assert!(WdaUrl::parse(bad).is_err(), "accepted {bad:?}");
        }
        assert!(IosWdaDevice::new("http://127.0.0.1:8100", " ").is_err());
        let dev = IosWdaDevice::new("http://127.0.0.1:8100", "U").expect("dev");
        assert_eq!(dev.describe(), "wda:U");
        assert_eq!(dev.udid(), "U");
    }

    #[test]
    fn installed_version_via_ios_apps() {
        let out = r#"[{"CFBundleIdentifier":"com.other","CFBundleVersion":"1"},{"CFBundleIdentifier":"com.example.fillwords","CFBundleShortVersionString":"4.1","CFBundleVersion":"412"}]"#;
        assert_eq!(
            parse_ios_apps_version(out, "com.example.fillwords"),
            Ok(Some("412".to_string()))
        );
        assert_eq!(parse_ios_apps_version(out, "com.missing"), Ok(None));
        let with_logs = format!("time=\"...\" level=info msg=\"listing\"\n{out}\n");
        assert_eq!(
            parse_ios_apps_version(&with_logs, "com.other"),
            Ok(Some("1".to_string()))
        );
        assert!(parse_ios_apps_version("{}", "x").is_err());
        assert!(parse_ios_apps_version("not json", "x").is_err());

        // No tool configured: unknown version, not an error.
        let mut dev = IosWdaDevice::new("http://127.0.0.1:1", "U").expect("dev");
        assert_eq!(
            dev.installed_version("com.example.fillwords").ok(),
            Some(None)
        );
        // A missing tool is a spawn error.
        let mut dev = dev.with_ios_tool("Z:\\definitely\\missing\\ios-tool.exe");
        assert!(matches!(
            dev.installed_version("com.example.fillwords"),
            Err(TransportError::Spawn { .. })
        ));
    }
}
