//! A small HTTP/1.1 server: enough for a JSON API, static files and Server-Sent Events, with strict
//! limits (a PDU's web server is an attack surface). One thread per connection, capped overall and
//! per client address. A request, once begun, must arrive within [`REQUEST_TIMEOUT`] (a client
//! trickling bytes can't hold a connection), and every write times out. It works over any
//! `Read + Write` stream, so TLS can wrap it.
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_HEAD: usize = 16 * 1024;
/// Request bodies: JSON settings and commands are small.
const MAX_BODY: usize = 64 * 1024;
/// The routes that take more (a stock configuration, a backup), one such request at a time.
const MAX_LARGE_BODY: usize = 1024 * 1024;
const LARGE_BODY_PATHS: [&str; 2] = ["/api/v1/import/stock", "/api/v1/backup/restore"];
/// A firmware update: up to `update::MAX_SIZE`, also one large request at a time.
const UPDATE_PATH: &str = "/api/v1/firmware/upload";
const MAX_CONNECTIONS: usize = 32;
/// A browser keeps at most 6 connections to a host over HTTP/1.1.
const MAX_PER_PEER: usize = 10;
/// Between requests on a kept-alive connection: longer than the UI's 30-second poll, so it doesn't
/// meet a closed connection (and a new TLS handshake) every time.
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// A request's head and body, from its first byte (and a new connection's TLS handshake); also
/// each write.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const READ_TIMEOUT: Duration = Duration::from_secs(10);

static LARGE_BODY_BUSY: AtomicBool = AtomicBool::new(false);

/// Held while a large request body is in memory.
#[derive(Debug)]
pub struct LargeBody(());

impl LargeBody {
    fn take() -> Option<Self> {
        (!LARGE_BODY_BUSY.swap(true, Ordering::AcqRel)).then_some(Self(()))
    }
}

impl Drop for LargeBody {
    fn drop(&mut self) {
        LARGE_BODY_BUSY.store(false, Ordering::Release);
    }
}

#[derive(Debug)]
pub struct Request {
    pub method: String,
    /// Path without the query string, percent-decoding not applied (routes are ASCII).
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub peer: IpAddr,
    pub tls: bool,
    pub large: Option<LargeBody>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.header("cookie")?
            .split(';')
            .filter_map(|c| c.trim().split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v)
    }

    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query
            .split('&')
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v)
    }

    pub fn segments(&self) -> Vec<&str> {
        self.path.split('/').filter(|s| !s.is_empty()).collect()
    }
}

/// Writes a long-lived response body (SSE) to the connection.
pub type StreamFn = Box<dyn FnOnce(&mut dyn Write) + Send>;

pub enum Body {
    Bytes(Vec<u8>),
    /// A long-lived stream (SSE): gets the connection after the headers; the connection then closes.
    Stream(StreamFn),
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}

impl Response {
    pub fn new(status: u16, content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), content_type.into())],
            body: Body::Bytes(body),
        }
    }

    pub fn json<T: serde::Serialize>(status: u16, v: &T) -> Self {
        Self::new(
            status,
            "application/json",
            serde_json::to_vec(v).unwrap_or_default(),
        )
    }

    pub fn error(status: u16, msg: &str) -> Self {
        Self::json(status, &serde_json::json!({ "error": msg }))
    }

    pub fn with_header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

#[derive(Debug)]
pub enum HttpError {
    Closed,
    Bad(u16, &'static str),
    Io(io::Error),
}

/// Read one request. `Err(Closed)` on a clean end of the connection.
pub fn read_request<R: BufRead>(r: &mut R, peer: IpAddr, tls: bool) -> Result<Request, HttpError> {
    let mut head = Vec::new();
    loop {
        let n = r
            .by_ref()
            .take((MAX_HEAD - head.len()) as u64 + 1)
            .read_until(b'\n', &mut head)
            .map_err(HttpError::Io)?;
        if n == 0 {
            return Err(if head.is_empty() {
                HttpError::Closed
            } else {
                HttpError::Bad(400, "truncated")
            });
        }
        if head.len() > MAX_HEAD {
            return Err(HttpError::Bad(431, "headers too large"));
        }
        if head.ends_with(b"\r\n\r\n") || head.ends_with(b"\n\n") {
            break;
        }
        if head == b"\r\n" || head == b"\n" {
            head.clear(); // tolerate a stray empty line between keep-alive requests
        }
    }
    let text = std::str::from_utf8(&head).map_err(|_| HttpError::Bad(400, "not utf-8"))?;
    let mut lines = text.lines();
    let mut first = lines.next().unwrap_or("").split(' ');
    let (method, target, version) = (
        first.next().unwrap_or(""),
        first.next().unwrap_or(""),
        first.next().unwrap_or(""),
    );
    if method.is_empty() || !target.starts_with('/') || !version.starts_with("HTTP/1.") {
        return Err(HttpError::Bad(400, "bad request line"));
    }
    let mut headers = Vec::new();
    for l in lines.filter(|l| !l.is_empty()) {
        let (k, v) = l.split_once(':').ok_or(HttpError::Bad(400, "bad header"))?;
        headers.push((k.trim().to_string(), v.trim().to_string()));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut req = Request {
        method: method.to_string(),
        path: path.to_string(),
        query: query.to_string(),
        headers,
        body: Vec::new(),
        peer,
        tls,
        large: None,
    };
    if req.header("transfer-encoding").is_some() {
        return Err(HttpError::Bad(400, "chunked request bodies not supported"));
    }
    let len: usize = match req.header("content-length") {
        Some(v) => v
            .parse()
            .map_err(|_| HttpError::Bad(400, "bad content-length"))?,
        None => 0,
    };
    let max = if req.path == UPDATE_PATH {
        crate::update::MAX_SIZE
    } else if LARGE_BODY_PATHS.contains(&req.path.as_str()) {
        MAX_LARGE_BODY
    } else {
        MAX_BODY
    };
    if len > max {
        return Err(HttpError::Bad(413, "body too large"));
    }
    if len > MAX_BODY {
        req.large = Some(LargeBody::take().ok_or(HttpError::Bad(
            503,
            "another large upload is in progress: try again",
        ))?);
    }
    req.body.resize(len, 0);
    r.read_exact(&mut req.body).map_err(HttpError::Io)?;
    Ok(req)
}

/// The security headers every response gets.
const SECURITY_HEADERS: [(&str, &str); 5] = [
    (
        "Content-Security-Policy",
        "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'",
    ),
    ("X-Content-Type-Options", "nosniff"),
    ("X-Frame-Options", "DENY"),
    ("Referrer-Policy", "no-referrer"),
    ("Cross-Origin-Opener-Policy", "same-origin"),
];

/// Write a response. Returns whether the connection may be kept open.
pub fn write_response(
    w: &mut dyn Write,
    resp: Response,
    keep_alive: bool,
    tls: bool,
) -> io::Result<bool> {
    let mut head = format!("HTTP/1.1 {} {}\r\n", resp.status, reason(resp.status));
    for (k, v) in SECURITY_HEADERS {
        head += &format!("{k}: {v}\r\n");
    }
    if tls {
        head += "Strict-Transport-Security: max-age=31536000\r\n";
    }
    for (k, v) in &resp.headers {
        head += &format!("{k}: {v}\r\n");
    }
    match resp.body {
        Body::Bytes(b) => {
            head += &format!("Content-Length: {}\r\n", b.len());
            head += if keep_alive {
                "Connection: keep-alive\r\n\r\n"
            } else {
                "Connection: close\r\n\r\n"
            };
            w.write_all(head.as_bytes())?;
            w.write_all(&b)?;
            w.flush()?;
            Ok(keep_alive)
        }
        Body::Stream(f) => {
            head += "Connection: close\r\n\r\n";
            w.write_all(head.as_bytes())?;
            w.flush()?;
            f(w);
            Ok(false)
        }
    }
}

pub type Handler = Arc<dyn Fn(Request) -> Response + Send + Sync>;
/// Takes over an accepted connection (TLS: handshake, then `serve_stream`).
pub type Wrap = Arc<dyn Fn(TcpStream, IpAddr, &Handler) + Send + Sync>;

/// Connections open, overall and per client address.
#[derive(Default)]
struct Slots {
    total: AtomicUsize,
    peers: Mutex<HashMap<IpAddr, usize>>,
}

/// One connection's place in [`Slots`], given back when dropped (also if its thread never started).
struct Slot {
    slots: Arc<Slots>,
    peer: IpAddr,
}

impl Slots {
    fn take(self: &Arc<Self>, peer: IpAddr) -> Option<Slot> {
        let mut p = self.peers.lock().unwrap_or_else(|e| e.into_inner());
        let n = p.get(&peer).copied().unwrap_or(0);
        if n >= MAX_PER_PEER || self.total.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
            return None;
        }
        p.insert(peer, n + 1);
        self.total.fetch_add(1, Ordering::Relaxed);
        Some(Slot {
            slots: self.clone(),
            peer,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut p = self.slots.peers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = p.get_mut(&self.peer) {
            *n -= 1;
            if *n == 0 {
                p.remove(&self.peer);
            }
        }
        self.slots.total.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A stream whose reads fail once `until` has passed.
struct Deadline<S> {
    inner: S,
    until: Option<Instant>,
}

impl<S: Read> Read for Deadline<S> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if self.until.is_some_and(|u| Instant::now() >= u) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "request too slow"));
        }
        self.inner.read(b)
    }
}

impl<S: Write> Write for Deadline<S> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.inner.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Serve one connection: requests until close, error or timeout. `sock` (a handle on the same
/// socket) sets the read timeouts: short within a request, longer while idle between requests.
pub fn serve_stream<S: Read + Write>(
    stream: S,
    peer: IpAddr,
    tls: bool,
    handler: &Handler,
    sock: Option<&TcpStream>,
) {
    let timeout = |d| {
        if let Some(s) = sock {
            let _ = s.set_read_timeout(Some(d));
        }
    };
    let mut r = BufReader::new(Deadline {
        inner: stream,
        until: None,
    });
    let mut first = true;
    loop {
        // Wait for a request: a new connection (with its TLS handshake) must start one soon; a
        // kept-alive one may idle.
        if first {
            timeout(READ_TIMEOUT);
            r.get_mut().until = Some(Instant::now() + REQUEST_TIMEOUT);
        } else {
            timeout(IDLE_TIMEOUT);
            r.get_mut().until = None;
        }
        first = false;
        match r.fill_buf() {
            Ok([]) | Err(_) => return,
            Ok(_) => {}
        }
        timeout(READ_TIMEOUT);
        r.get_mut().until = Some(Instant::now() + REQUEST_TIMEOUT);
        let got = read_request(&mut r, peer, tls);
        r.get_mut().until = None;
        match got {
            Ok(req) => {
                let keep = !req
                    .header("connection")
                    .is_some_and(|v| v.eq_ignore_ascii_case("close"));
                let resp = handler(req);
                match write_response(&mut r.get_mut().inner, resp, keep, tls) {
                    Ok(true) => continue,
                    _ => return,
                }
            }
            Err(HttpError::Bad(code, msg)) => {
                let _ = write_response(
                    &mut r.get_mut().inner,
                    Response::error(code, msg),
                    false,
                    tls,
                );
                return;
            }
            Err(_) => return,
        }
    }
}

/// Accept plain-TCP connections forever. `wrap` may turn a connection into something else (TLS);
/// by default it is served as plain HTTP.
pub fn serve(listener: TcpListener, handler: Handler, wrap: Option<Wrap>) {
    let slots = Arc::new(Slots::default());
    for conn in listener.incoming() {
        let Ok(stream) = conn else { continue };
        let Ok(peer) = stream.peer_addr().map(|a| a.ip()) else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));
        let Some(slot) = slots.take(peer) else {
            // Plain HTTP gets a 503; a TLS client couldn't read one, so it's just closed.
            if wrap.is_none() {
                let mut s = stream;
                let _ = write_response(
                    &mut s,
                    Response::error(503, "too many connections"),
                    false,
                    false,
                );
            }
            continue;
        };
        let _ = stream.set_nodelay(true);
        let (handler, wrap) = (handler.clone(), wrap.clone());
        let spawned = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let _slot = slot;
                match &wrap {
                    Some(w) => w(stream, peer, &handler),
                    None => {
                        let sock = stream.try_clone().ok();
                        serve_stream(stream, peer, false, &handler, sock.as_ref())
                    }
                }
            });
        if spawned.is_err() {
            eprintln!("pxd: http: cannot spawn a connection thread");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &[u8]) -> Result<Request, HttpError> {
        read_request(
            &mut BufReader::new(raw),
            "127.0.0.1".parse().unwrap(),
            false,
        )
    }

    #[test]
    fn parses_requests() {
        let r = parse(b"POST /api/v1/outlets/3/actions?x=1&y=2 HTTP/1.1\r\nHost: pdu\r\nCookie: a=1; pxd_session=abc\r\nContent-Length: 4\r\n\r\nbody").unwrap();
        assert_eq!(
            (r.method.as_str(), r.path.as_str(), r.query_param("y")),
            ("POST", "/api/v1/outlets/3/actions", Some("2"))
        );
        assert_eq!(r.cookie("pxd_session"), Some("abc"));
        assert_eq!(r.body, b"body");
        assert_eq!(r.segments(), ["api", "v1", "outlets", "3", "actions"]);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(matches!(
            parse(b"GET / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"),
            Err(HttpError::Bad(400, _))
        ));
        assert!(matches!(
            parse(b"GET / HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n"),
            Err(HttpError::Bad(413, _))
        ));
        assert!(matches!(
            parse(b"GARBAGE\r\n\r\n"),
            Err(HttpError::Bad(400, _))
        ));
        let big = [
            b"GET / HTTP/1.1\r\nX: ".as_slice(),
            &[b'a'; 20000],
            b"\r\n\r\n",
        ]
        .concat();
        assert!(matches!(parse(&big), Err(HttpError::Bad(431, _))));
        assert!(matches!(parse(b""), Err(HttpError::Closed)));
    }

    #[test]
    fn body_limits_by_route() {
        let req = |path: &str, len: usize| {
            parse(format!("POST {path} HTTP/1.1\r\nContent-Length: {len}\r\n\r\n").as_bytes())
        };
        assert!(matches!(
            req("/api/v1/settings", MAX_BODY + 1),
            Err(HttpError::Bad(413, _))
        ));
        // The import may be larger (the body itself is missing here: truncated, not refused).
        assert!(matches!(
            req("/api/v1/import/stock", MAX_BODY + 1),
            Err(HttpError::Io(_))
        ));
        let _held = LargeBody::take().unwrap();
        assert!(matches!(
            req("/api/v1/import/stock", MAX_BODY + 1),
            Err(HttpError::Bad(503, _))
        ));
    }

    #[test]
    fn connections_are_capped_per_address() {
        let slots = Arc::new(Slots::default());
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        let held: Vec<Slot> = (0..MAX_PER_PEER).map(|_| slots.take(a).unwrap()).collect();
        assert!(slots.take(a).is_none());
        assert!(slots.take(b).is_some(), "another address isn't affected");
        drop(held);
        assert!(slots.take(a).is_some());
        assert_eq!(
            slots.total.load(Ordering::Relaxed),
            0,
            "every slot given back"
        );
    }

    #[test]
    fn a_trickled_request_times_out() {
        let mut d = Deadline {
            inner: io::Cursor::new(b"GET / HTTP/1.1\r\n".to_vec()),
            until: Some(Instant::now()),
        };
        assert_eq!(
            d.read(&mut [0u8; 4]).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
    }

    #[test]
    fn keep_alive_and_security_headers() {
        let mut out = Vec::new();
        assert!(
            write_response(
                &mut out,
                Response::json(200, &serde_json::json!({"a":1})),
                true,
                true
            )
            .unwrap()
        );
        let s = String::from_utf8(out).unwrap();
        assert!(
            s.starts_with("HTTP/1.1 200 OK\r\n")
                && s.contains("Content-Length: 7\r\n")
                && s.ends_with("{\"a\":1}")
        );
        assert!(s.contains("X-Frame-Options: DENY") && s.contains("Strict-Transport-Security"));
    }
}
