//! Events to a syslog server and by email.
//!
//! Each forwarder has two threads: one drains pxd's update stream at once (a subscriber that falls
//! behind is dropped, and the stream carries a state update every second), keeping the events it wants
//! in a bounded queue; the other sends, so a slow or dead server never holds anything else up.
//!
//! - Syslog: RFC 5424 lines over UDP, TCP or TLS (octet-counted framing, RFC 6587/5425). A connection is
//!   kept and remade with backoff; up to [`QUEUE`] events wait while the server is away.
//! - Email: SMTP with STARTTLS, TLS or (on a LAN relay, with no password) neither. Events are batched:
//!   the first one waits [`BATCH`] for others, then one message carries them all; at most
//!   [`EMAILS_PER_HOUR`] messages, later events wait for the next. A failed send is retried.
//!
//! TLS checks the server's certificate against the public CAs (webpki-roots), or against the one
//! certificate (or CA) given in the settings.
use crate::config::{EmailSettings, Security, SyslogSettings, Transport};
use crate::engine::{Shared, Update};
use crate::model::LogEntry;
use crate::outbound::{Conn, tcp, tls_wrap};
use base64ct::{Base64, Encoding};
use serde::Serialize;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Events kept while a server can't be reached; the oldest go first.
pub const QUEUE: usize = 256;
/// How long the first event of an email waits for others.
pub const BATCH: Duration = Duration::from_secs(30);
pub const EMAILS_PER_HOUR: usize = 20;
/// The most events in one email.
const EMAIL_MAX_EVENTS: usize = 100;

/// How a forwarder is doing, for `GET /settings/syslog` and `/settings/email`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    /// `disabled`, `ok`, `waiting` (nothing sent yet) or `error`.
    pub state: &'static str,
    pub error: Option<String>,
    /// When something last went out (Unix time).
    pub last_sent: Option<u64>,
    /// Events waiting to go.
    pub queued: usize,
    /// Events dropped because too many waited.
    pub dropped: u64,
}

#[derive(Default)]
pub struct Statuses {
    pub syslog: Mutex<Status>,
    pub email: Mutex<Status>,
}

/// The events one forwarder wants, as they come.
struct Feed {
    q: Mutex<(VecDeque<LogEntry>, u64)>,
    ready: Condvar,
}

impl Feed {
    /// Start draining `shared`'s updates; `wants` picks the events kept.
    fn start(
        shared: Arc<Shared>,
        wants: impl Fn(&Shared, &LogEntry) -> bool + Send + 'static,
    ) -> Arc<Self> {
        let f = Arc::new(Self {
            q: Mutex::new((VecDeque::new(), 0)),
            ready: Condvar::new(),
        });
        let feed = f.clone();
        let spawned = std::thread::Builder::new()
            .name("notify-feed".into())
            .spawn(move || {
                loop {
                    let rx = shared.subscribe();
                    // Ends only if this receiver was dropped as stuck: subscribe again.
                    while let Ok(u) = rx.recv() {
                        if let Update::Log(e) = u
                            && wants(&shared, &e)
                        {
                            feed.push(e);
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            eprintln!("pxd: notify feed: {e}");
        }
        f
    }

    fn push(&self, e: LogEntry) {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        if q.0.len() == QUEUE {
            q.0.pop_front();
            q.1 += 1;
        }
        q.0.push_back(e);
        self.ready.notify_all();
    }

    /// Wait up to `t` for an event; doesn't take it.
    fn wait(&self, t: Duration) -> bool {
        let q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        let (q, _) = self
            .ready
            .wait_timeout_while(q, t, |q| q.0.is_empty())
            .unwrap_or_else(|e| e.into_inner());
        !q.0.is_empty()
    }

    fn front(&self) -> Option<LogEntry> {
        self.q
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .front()
            .cloned()
    }

    fn pop(&self) {
        self.q
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .pop_front();
    }

    /// Up to `n` events, taken.
    fn take(&self, n: usize) -> Vec<LogEntry> {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        let k = n.min(q.0.len());
        q.0.drain(..k).collect()
    }

    fn clear(&self) {
        self.q.lock().unwrap_or_else(|e| e.into_inner()).0.clear();
    }

    /// (waiting, dropped so far)
    fn counts(&self) -> (usize, u64) {
        let q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        (q.0.len(), q.1)
    }
}

fn wanted(kinds: &[String], e: &LogEntry) -> bool {
    kinds.is_empty() || kinds.contains(&e.kind)
}

// ---- Syslog

/// `2026-12-07T13:44:01Z`
pub fn rfc3339(t: u64) -> String {
    let (y, mo, d, h, mi, s, _) = crate::civil(t);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

/// An event's syslog severity: errors 3, alarms 4 (critical ones 2), sign-in failures 5, the rest 6.
fn severity(e: &LogEntry) -> u8 {
    let m = e.msg.to_ascii_lowercase();
    match e.kind.as_str() {
        "error" => 3,
        "alarm" if m.contains("critical") => 2,
        "alarm" => 4,
        "sensor" if m.contains("lost") => 4,
        "auth" if m.contains("fail") || m.contains("locked") => 5,
        "bus" | "psoc" => 4,
        _ => 6,
    }
}

/// One RFC 5424 message (no framing). The message is the event's text, with the outlet and who did it.
pub fn syslog_line(e: &LogEntry, hostname: &str, facility: u8) -> String {
    let pri = u16::from(facility) * 8 + u16::from(severity(e));
    let clean = |s: &str, n: usize| -> String {
        let s: String = s.chars().filter(|c| c.is_ascii_graphic()).take(n).collect();
        if s.is_empty() { "-".into() } else { s }
    };
    let mut msg = String::new();
    if let Some(o) = e.outlet {
        msg += &format!("outlet {o}: ");
    }
    msg += &e.msg;
    if let Some(b) = &e.by {
        msg += &format!(" (by {b})");
    }
    let msg: String = msg
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    format!(
        "<{pri}>1 {} {} neopdu - {} - \u{feff}{msg}",
        rfc3339(e.t),
        clean(hostname, 255),
        clean(&e.kind, 32)
    )
}

enum Syslog {
    Udp(UdpSocket),
    Stream(Conn),
}

impl Syslog {
    fn open(s: &SyslogSettings) -> Result<Self, String> {
        let port = s.port();
        match s.transport {
            Transport::Udp => {
                let addr = (s.host.as_str(), port)
                    .to_socket_addrs()
                    .map_err(|e| format!("{}: {e}", s.host))?
                    .next()
                    .ok_or_else(|| format!("{}: no address", s.host))?;
                let bind = if addr.is_ipv4() {
                    "0.0.0.0:0"
                } else {
                    "[::]:0"
                };
                let u = UdpSocket::bind(bind).map_err(|e| e.to_string())?;
                u.connect(addr).map_err(|e| format!("{addr}: {e}"))?;
                Ok(Syslog::Udp(u))
            }
            Transport::Tcp => Ok(Syslog::Stream(Conn::Plain(tcp(&s.host, port)?))),
            Transport::Tls => Ok(Syslog::Stream(Conn::Tls(Box::new(tls_wrap(
                tcp(&s.host, port)?,
                &s.host,
                &s.ca,
            )?)))),
        }
    }

    fn send(&mut self, line: &str) -> Result<(), String> {
        match self {
            // A datagram is one message; the PDU's links aren't jumbo.
            Syslog::Udp(u) => {
                let b = line.as_bytes();
                let mut n = b.len().min(1400);
                while !line.is_char_boundary(n) {
                    n -= 1;
                }
                u.send(&b[..n]).map(|_| ()).map_err(|e| e.to_string())
            }
            Syslog::Stream(c) => {
                let framed = format!("{} {line}", line.len());
                c.write_all(framed.as_bytes())
                    .and_then(|()| c.flush())
                    .map_err(|e| e.to_string())
            }
        }
    }
}

/// This PDU's name in messages.
pub fn hostname() -> String {
    crate::net::hostname().unwrap_or_else(|| "pdu".into())
}

fn set(status: &Mutex<Status>, f: impl FnOnce(&mut Status)) {
    f(&mut status.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Send one test message now with these settings.
pub fn test_syslog(s: &SyslogSettings, host: &str) -> Result<(), String> {
    s.validate()?;
    if s.host.is_empty() {
        return Err("no syslog server set".into());
    }
    let e = LogEntry {
        t: crate::unix_now(),
        kind: "system".into(),
        outlet: None,
        msg: "NeoPDU syslog test".into(),
        by: None,
    };
    Syslog::open(s)?.send(&syslog_line(&e, host, s.facility))
}

fn run_syslog(shared: Arc<Shared>) {
    let feed = Feed::start(shared.clone(), |sh, e| {
        let c = sh.config.read().unwrap_or_else(|e| e.into_inner());
        c.syslog.enabled && wanted(&c.syslog.kinds, e)
    });
    let status = &shared.notify.syslog;
    let mut conn: Option<(SyslogSettings, Syslog)> = None;
    let mut backoff = Duration::from_secs(1);
    loop {
        let s = shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .syslog
            .clone();
        if !s.enabled || s.host.is_empty() {
            conn = None;
            feed.clear();
            set(status, |st| {
                *st = Status {
                    state: "disabled",
                    ..Status::default()
                }
            });
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        if conn.as_ref().is_some_and(|(c, _)| *c != s) {
            conn = None;
        }
        let (n, dropped) = feed.counts();
        set(status, |st| {
            st.queued = n;
            st.dropped = dropped;
            if st.state == "disabled" {
                st.state = "waiting";
            }
        });
        if !feed.wait(Duration::from_secs(1)) {
            continue;
        }
        let Some(e) = feed.front() else { continue };
        let host = hostname();
        let sent = (|| {
            if conn.is_none() {
                conn = Some((s.clone(), Syslog::open(&s)?));
            }
            let (_, c) = conn.as_mut().ok_or("no connection")?;
            c.send(&syslog_line(&e, &host, s.facility))
        })();
        match sent {
            Ok(()) => {
                feed.pop();
                backoff = Duration::from_secs(1);
                set(status, |st| {
                    st.state = "ok";
                    st.error = None;
                    st.last_sent = Some(crate::unix_now());
                });
            }
            Err(err) => {
                conn = None;
                set(status, |st| {
                    st.state = "error";
                    st.error = Some(err);
                });
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
        }
    }
}

// ---- Email

fn rfc5322_date(t: u64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (y, mo, d, h, mi, s, wd) = crate::civil(t);
    format!(
        "{}, {d:02} {} {y} {h:02}:{mi:02}:{s:02} +0000",
        DAYS[wd as usize],
        MONTHS[(mo - 1) as usize]
    )
}

/// A header value: as it is if plain ASCII, else an RFC 2047 encoded word.
fn header_text(s: &str) -> String {
    let s: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if s.is_ascii() {
        s
    } else {
        format!("=?UTF-8?B?{}?=", Base64::encode_string(s.as_bytes()))
    }
}

/// The subject and text of an email for these events.
pub fn email_text(events: &[LogEntry], host: &str, dropped: u64) -> (String, String) {
    let first = events.first().map(|e| {
        let mut m = e.msg.clone();
        if let Some(o) = e.outlet {
            m = format!("outlet {o}: {m}");
        }
        m
    });
    let subject = match (first, events.len()) {
        (Some(m), 1) => format!("[{host}] {m}"),
        (Some(m), n) => format!("[{host}] {m} (and {} more)", n - 1),
        (None, _) => format!("[{host}] NeoPDU"),
    };
    let mut body = format!("NeoPDU {host}:\n\n");
    for e in events {
        let (y, mo, d, h, mi, s, _) = crate::civil(e.t);
        body += &format!(
            "{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC  {:<7} ",
            e.kind
        );
        if let Some(o) = e.outlet {
            body += &format!("outlet {o}: ");
        }
        body += &e.msg;
        if let Some(b) = &e.by {
            body += &format!(" (by {b})");
        }
        body += "\n";
    }
    if dropped > 0 {
        body += &format!("\n{dropped} earlier events weren't sent: too many waited.\n");
    }
    body += "\nThe event log: Events in the PDU's web UI.\n";
    (subject, body)
}

/// The whole message: headers and a base64 UTF-8 body (no line can start with a dot).
fn message(s: &EmailSettings, host: &str, subject: &str, body: &str, now: u64) -> String {
    let id = Base64::encode_string(&crate::auth::random_bytes(12)).replace(['+', '/', '='], "x");
    let text = body.replace('\n', "\r\n");
    let b64 = Base64::encode_string(text.as_bytes());
    let mut lines = String::new();
    for chunk in b64.as_bytes().chunks(76) {
        lines += std::str::from_utf8(chunk).unwrap_or_default();
        lines += "\r\n";
    }
    format!(
        "From: {} <{}>\r\nTo: {}\r\nSubject: {}\r\nDate: {}\r\nMessage-ID: <{id}.{now}@{host}>\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Transfer-Encoding: base64\r\nAuto-Submitted: auto-generated\r\n\r\n{lines}",
        header_text(&format!("NeoPDU {host}")),
        s.from,
        s.to.join(", "),
        header_text(subject),
        rfc5322_date(now),
    )
}

struct Smtp {
    c: Conn,
}

impl Smtp {
    /// A reply: (code, its lines' text). Read a byte at a time, so nothing past it is taken from the
    /// socket (STARTTLS hands the socket over after one).
    fn reply(&mut self) -> Result<(u16, Vec<String>), String> {
        let mut lines = Vec::new();
        loop {
            let mut line = Vec::new();
            let mut b = [0u8; 1];
            loop {
                match self.c.read(&mut b) {
                    Ok(0) => return Err("the server closed the connection".into()),
                    Ok(_) => {}
                    Err(e) => return Err(format!("reading: {e}")),
                }
                if b[0] == b'\n' {
                    break;
                }
                if line.len() > 1000 {
                    return Err("an over-long reply".into());
                }
                line.push(b[0]);
            }
            let l = String::from_utf8_lossy(&line).trim_end().to_string();
            if l.len() < 3 {
                return Err(format!("a bad reply: {l:?}"));
            }
            let code: u16 = l[..3].parse().map_err(|_| format!("a bad reply: {l:?}"))?;
            let more = l.as_bytes().get(3) == Some(&b'-');
            lines.push(l.get(4..).unwrap_or("").to_string());
            if !more {
                return Ok((code, lines));
            }
            if lines.len() > 100 {
                return Err("an over-long reply".into());
            }
        }
    }

    fn cmd(&mut self, line: &str, want: u16, what: &str) -> Result<Vec<String>, String> {
        self.c
            .write_all(format!("{line}\r\n").as_bytes())
            .and_then(|()| self.c.flush())
            .map_err(|e| format!("{what}: {e}"))?;
        self.expect(want, what)
    }

    fn expect(&mut self, want: u16, what: &str) -> Result<Vec<String>, String> {
        let (code, lines) = self.reply()?;
        if code != want {
            return Err(format!(
                "{what}: the server said {code} {}",
                lines.join(" ")
            ));
        }
        Ok(lines)
    }
}

/// Send one message now. The password, if any, is only ever sent over TLS.
pub fn send_email(
    s: &EmailSettings,
    password: Option<&str>,
    host: &str,
    subject: &str,
    body: &str,
) -> Result<(), String> {
    let port = s.port();
    let sock = tcp(&s.server, port)?;
    let mut m = Smtp {
        c: match s.security {
            Security::Tls => Conn::Tls(Box::new(tls_wrap(sock, &s.server, &s.ca)?)),
            _ => Conn::Plain(sock),
        },
    };
    m.expect(220, "greeting")?;
    let ehlo = format!(
        "EHLO {}",
        if crate::config::host_ok(host) {
            host
        } else {
            "pdu"
        }
    );
    let mut caps = m.cmd(&ehlo, 250, "EHLO")?;
    if s.security == Security::Starttls {
        if !caps.iter().any(|c| c.eq_ignore_ascii_case("STARTTLS")) {
            return Err(
                "the server doesn't offer STARTTLS (choose TLS, or none on a LAN relay)".into(),
            );
        }
        m.cmd("STARTTLS", 220, "STARTTLS")?;
        let Conn::Plain(sock) = m.c else {
            return Err("already TLS".into());
        };
        m.c = Conn::Tls(Box::new(tls_wrap(sock, &s.server, &s.ca)?));
        caps = m.cmd(&ehlo, 250, "EHLO")?;
    }
    if !s.username.is_empty() {
        let pw = password.ok_or("no password set for the email server")?;
        let auth = caps
            .iter()
            .find(|c| c.to_ascii_uppercase().starts_with("AUTH"))
            .map(|c| c.to_ascii_uppercase())
            .unwrap_or_default();
        if auth.split_whitespace().any(|x| x == "PLAIN") {
            let token = Base64::encode_string(format!("\0{}\0{pw}", s.username).as_bytes());
            m.cmd(&format!("AUTH PLAIN {token}"), 235, "signing in")?;
        } else if auth.split_whitespace().any(|x| x == "LOGIN") {
            m.cmd("AUTH LOGIN", 334, "signing in")?;
            m.cmd(
                &Base64::encode_string(s.username.as_bytes()),
                334,
                "signing in",
            )?;
            m.cmd(&Base64::encode_string(pw.as_bytes()), 235, "signing in")?;
        } else {
            return Err("the server offers no sign-in pxd can use (PLAIN or LOGIN)".into());
        }
    }
    m.cmd(&format!("MAIL FROM:<{}>", s.from), 250, "MAIL FROM")?;
    for to in &s.to {
        m.cmd(&format!("RCPT TO:<{to}>"), 250, &format!("RCPT TO {to}"))?;
    }
    m.cmd("DATA", 354, "DATA")?;
    let msg = message(s, host, subject, body, crate::unix_now());
    m.c.write_all(msg.as_bytes())
        .map_err(|e| format!("sending: {e}"))?;
    m.cmd(".", 250, "the message")?;
    let _ = m.cmd("QUIT", 221, "QUIT");
    Ok(())
}

fn password(file: &PathBuf) -> Option<String> {
    std::fs::read_to_string(file)
        .ok()
        .map(|s| s.trim_end_matches('\n').to_string())
        .filter(|s| !s.is_empty())
}

/// Send a test message now with these settings.
pub fn test_email(s: &EmailSettings, password_file: &PathBuf, host: &str) -> Result<(), String> {
    s.validate()?;
    if s.server.is_empty() || s.to.is_empty() || s.from.is_empty() {
        return Err("set the server, From and To first".into());
    }
    send_email(
        s,
        password(password_file).as_deref(),
        host,
        &format!("[{host}] NeoPDU email test"),
        &format!(
            "NeoPDU {host} can send you email.\n\nThe events chosen in Settings, Notifications come like this.\n"
        ),
    )
}

fn run_email(shared: Arc<Shared>, password_file: PathBuf) {
    let feed = Feed::start(shared.clone(), |sh, e| {
        let c = sh.config.read().unwrap_or_else(|e| e.into_inner());
        c.email.enabled && wanted(&c.email.kinds, e)
    });
    let status = &shared.notify.email;
    let mut sent_at: VecDeque<Instant> = VecDeque::new();
    let mut pending: Vec<LogEntry> = Vec::new();
    let mut reported_dropped = 0u64;
    let mut retry = Duration::from_secs(60);
    loop {
        let s = shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .email
            .clone();
        if !s.enabled {
            pending.clear();
            feed.clear();
            set(status, |st| {
                *st = Status {
                    state: "disabled",
                    ..Status::default()
                }
            });
            std::thread::sleep(Duration::from_secs(1));
            continue;
        }
        let (n, dropped) = feed.counts();
        set(status, |st| {
            st.queued = n + pending.len();
            st.dropped = dropped;
            if st.state == "disabled" {
                st.state = "waiting";
            }
        });
        if pending.is_empty() {
            if !feed.wait(Duration::from_secs(1)) {
                continue;
            }
            // The first event waits for others.
            let until = Instant::now() + BATCH;
            while Instant::now() < until && feed.counts().0 < EMAIL_MAX_EVENTS {
                std::thread::sleep(Duration::from_millis(500));
            }
            pending = feed.take(EMAIL_MAX_EVENTS);
        }
        while sent_at
            .front()
            .is_some_and(|t| t.elapsed() > Duration::from_secs(3600))
        {
            sent_at.pop_front();
        }
        if sent_at.len() >= EMAILS_PER_HOUR {
            // Over the hourly limit: the events wait (more join them) until one is allowed.
            let room = EMAIL_MAX_EVENTS.saturating_sub(pending.len());
            pending.extend(feed.take(room));
            std::thread::sleep(Duration::from_secs(10));
            continue;
        }
        let host = hostname();
        let new_drops = dropped - reported_dropped;
        let (subject, body) = email_text(&pending, &host, new_drops);
        match send_email(
            &s,
            password(&password_file).as_deref(),
            &host,
            &subject,
            &body,
        ) {
            Ok(()) => {
                pending.clear();
                reported_dropped = dropped;
                sent_at.push_back(Instant::now());
                retry = Duration::from_secs(60);
                set(status, |st| {
                    st.state = "ok";
                    st.error = None;
                    st.last_sent = Some(crate::unix_now());
                });
            }
            Err(e) => {
                set(status, |st| {
                    st.state = "error";
                    st.error = Some(e);
                });
                // Wait, but let changed settings take effect sooner.
                let until = Instant::now() + retry;
                while Instant::now() < until {
                    std::thread::sleep(Duration::from_secs(1));
                    let now = shared
                        .config
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .email
                        .clone();
                    if now != s {
                        break;
                    }
                }
                retry = (retry * 2).min(Duration::from_secs(1800));
            }
        }
    }
}

/// Start the syslog and email forwarders.
pub fn start(shared: Arc<Shared>, smtp_password: PathBuf) {
    let sh = shared.clone();
    let _ = std::thread::Builder::new()
        .name("syslog".into())
        .spawn(move || run_syslog(sh));
    let _ = std::thread::Builder::new()
        .name("email".into())
        .spawn(move || run_email(shared, smtp_password));
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::StreamOwned;

    fn ev(t: u64, kind: &str, outlet: Option<u8>, msg: &str, by: Option<&str>) -> LogEntry {
        LogEntry {
            t,
            kind: kind.into(),
            outlet,
            msg: msg.into(),
            by: by.map(String::from),
        }
    }

    #[test]
    fn syslog_lines_are_rfc5424() {
        let e = ev(
            1_796_651_072,
            "switch",
            Some(3),
            "switched on",
            Some("alice"),
        );
        assert_eq!(
            syslog_line(&e, "rack-pdu-1", 16),
            "<134>1 2026-12-07T13:44:32Z rack-pdu-1 neopdu - switch - \u{feff}outlet 3: switched on (by alice)"
        );
        let a = ev(0, "alarm", Some(1), "current 9.1 A: critical", None);
        assert!(syslog_line(&a, "pdu", 16).starts_with("<130>1 1970-01-01T00:00:00Z"));
        let e = ev(0, "error", None, "line\nbreak", None);
        assert!(syslog_line(&e, "", 23).starts_with("<187>1 1970-01-01T00:00:00Z - neopdu"));
        assert!(syslog_line(&e, "", 23).ends_with("line break"));
    }

    #[test]
    fn email_dates_and_headers() {
        assert_eq!(
            rfc5322_date(1_796_651_072),
            "Mon, 07 Dec 2026 13:44:32 +0000"
        );
        assert_eq!(rfc5322_date(0), "Thu, 01 Jan 1970 00:00:00 +0000");
        assert_eq!(header_text("plain"), "plain");
        assert_eq!(header_text("20 °C"), "=?UTF-8?B?MjAgwrBD?=");
        let events = [
            ev(1_796_651_072, "alarm", Some(2), "current high", None),
            ev(1_796_651_080, "sensor", None, "Temperature 1 lost", None),
        ];
        let (subject, body) = email_text(&events, "desk", 3);
        assert_eq!(subject, "[desk] outlet 2: current high (and 1 more)");
        assert!(body.contains("2026-12-07 13:44:32 UTC  alarm   outlet 2: current high\n"));
        assert!(body.contains("3 earlier events weren't sent"));
        let s = EmailSettings {
            from: "pdu@example.org".into(),
            to: vec!["a@example.org".into(), "b@example.org".into()],
            ..EmailSettings::default()
        };
        let m = message(&s, "desk", &subject, &body, 0);
        assert!(m.starts_with(
            "From: NeoPDU desk <pdu@example.org>\r\nTo: a@example.org, b@example.org\r\n"
        ));
        assert!(m.contains("\r\n\r\n"));
        let (_, b64) = m.split_once("\r\n\r\n").unwrap();
        assert!(b64.lines().all(|l| l.len() <= 76 && !l.starts_with('.')));
        let back = Base64::decode_vec(&b64.replace("\r\n", "")).unwrap();
        assert_eq!(String::from_utf8(back).unwrap(), body.replace('\n', "\r\n"));
    }

    /// A certificate for "localhost", and a TLS server config with it.
    fn localhost_tls() -> (String, Arc<rustls::ServerConfig>) {
        let dir = std::env::temp_dir().join(format!(
            "pxd-notify-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (t, _) = crate::tls::Tls::open(&dir, "localhost").unwrap();
        let (cert, _) = t.pem().unwrap();
        (cert, t.config())
    }

    fn read_line(r: &mut impl Read) -> String {
        let mut l = Vec::new();
        let mut b = [0u8; 1];
        while r.read(&mut b).unwrap() == 1 && b[0] != b'\n' {
            l.push(b[0]);
        }
        String::from_utf8(l).unwrap().trim_end().to_string()
    }

    #[test]
    fn syslog_over_udp_tcp_and_tls() {
        let base = SyslogSettings {
            enabled: true,
            host: "127.0.0.1".into(),
            ..SyslogSettings::default()
        };
        // UDP: one datagram.
        let u = UdpSocket::bind("127.0.0.1:0").unwrap();
        let s = SyslogSettings {
            port: u.local_addr().unwrap().port(),
            ..base.clone()
        };
        test_syslog(&s, "desk").unwrap();
        let mut b = [0u8; 2048];
        let n = u.recv(&mut b).unwrap();
        let got = String::from_utf8_lossy(&b[..n]).to_string();
        assert!(got.starts_with("<134>1 "), "{got}");
        assert!(
            got.ends_with(" desk neopdu - system - \u{feff}NeoPDU syslog test"),
            "{got}"
        );
        // TCP: octet-counted.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let s = SyslogSettings {
            port: l.local_addr().unwrap().port(),
            transport: Transport::Tcp,
            ..base.clone()
        };
        let h = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut v = Vec::new();
            c.read_to_end(&mut v).unwrap();
            String::from_utf8(v).unwrap()
        });
        test_syslog(&s, "desk").unwrap();
        let got = h.join().unwrap();
        let (len, msg) = got.split_once(' ').unwrap();
        assert_eq!(len.parse::<usize>().unwrap(), msg.len());
        // TLS, trusting the server's own certificate; and refused without it.
        let (cert, server) = localhost_tls();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let mut out = Vec::new();
            for _ in 0..2 {
                let (c, _) = l.accept().unwrap();
                let conn = rustls::ServerConnection::new(server.clone()).unwrap();
                let mut t = StreamOwned::new(conn, c);
                let mut v = Vec::new();
                let _ = t.read_to_end(&mut v);
                out.push(String::from_utf8_lossy(&v).to_string());
            }
            out
        });
        let tls = SyslogSettings {
            host: "localhost".into(),
            port,
            transport: Transport::Tls,
            ..base.clone()
        };
        let e = test_syslog(&tls, "desk").unwrap_err();
        assert!(e.contains("TLS"), "an unknown certificate is refused: {e}");
        test_syslog(&SyslogSettings { ca: cert, ..tls }, "desk").unwrap();
        let got = h.join().unwrap();
        assert!(got[1].contains("NeoPDU syslog test"), "{got:?}");
    }

    #[test]
    fn email_with_starttls_and_sign_in() {
        let (cert, server) = localhost_tls();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        // A small SMTP server: STARTTLS, then AUTH PLAIN, then one message.
        let h = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut log = Vec::new();
            c.write_all(b"220 test ESMTP\r\n").unwrap();
            log.push(read_line(&mut c)); // EHLO
            c.write_all(b"250-test\r\n250-STARTTLS\r\n250 8BITMIME\r\n")
                .unwrap();
            log.push(read_line(&mut c)); // STARTTLS
            c.write_all(b"220 go ahead\r\n").unwrap();
            let conn = rustls::ServerConnection::new(server).unwrap();
            let mut t = StreamOwned::new(conn, c);
            log.push(read_line(&mut t)); // EHLO again
            t.write_all(b"250-test\r\n250 AUTH LOGIN PLAIN\r\n")
                .unwrap();
            log.push(read_line(&mut t)); // AUTH PLAIN
            t.write_all(b"235 ok\r\n").unwrap();
            log.push(read_line(&mut t)); // MAIL FROM
            t.write_all(b"250 ok\r\n").unwrap();
            log.push(read_line(&mut t)); // RCPT TO
            t.write_all(b"250 ok\r\n").unwrap();
            log.push(read_line(&mut t)); // DATA
            t.write_all(b"354 send\r\n").unwrap();
            let mut data = Vec::new();
            loop {
                let l = read_line(&mut t);
                if l == "." {
                    break;
                }
                data.push(l);
            }
            t.write_all(b"250 queued\r\n").unwrap();
            log.push(read_line(&mut t)); // QUIT
            t.write_all(b"221 bye\r\n").unwrap();
            t.flush().unwrap();
            (log, data)
        });
        let s = EmailSettings {
            enabled: true,
            server: "localhost".into(),
            port,
            ca: cert,
            username: "pdu".into(),
            from: "pdu@example.org".into(),
            to: vec!["me@example.org".into()],
            ..EmailSettings::default()
        };
        send_email(&s, Some("s3cret"), "desk", "[desk] test", "hello\n").unwrap();
        let (log, data) = h.join().unwrap();
        assert_eq!(log[0], "EHLO desk");
        assert_eq!(log[1], "STARTTLS");
        assert_eq!(
            log[3],
            format!("AUTH PLAIN {}", Base64::encode_string(b"\0pdu\0s3cret"))
        );
        assert_eq!(
            &log[4..7],
            [
                "MAIL FROM:<pdu@example.org>",
                "RCPT TO:<me@example.org>",
                "DATA"
            ]
        );
        assert_eq!(log[7], "QUIT");
        assert!(
            data.contains(&"Subject: [desk] test".to_string()),
            "{data:?}"
        );
        let body = data.last().unwrap();
        assert_eq!(Base64::decode_vec(body).unwrap(), b"hello\r\n");
        // No password over plain SMTP, even if the server would take it.
        let s = EmailSettings {
            security: Security::None,
            ..s
        };
        assert!(s.validate().is_err());
    }

    #[test]
    fn settings_are_checked() {
        let mut e = EmailSettings {
            enabled: true,
            server: "smtp.example.org".into(),
            from: "pdu@example.org".into(),
            to: vec!["me@example.org".into()],
            ..EmailSettings::default()
        };
        assert_eq!(e.validate(), Ok(()));
        assert_eq!(e.port(), 587);
        e.to.push("not an address".into());
        assert!(e.validate().is_err());
        e.to.pop();
        e.security = Security::None;
        e.username = "me".into();
        assert!(e.validate().unwrap_err().contains("only goes over TLS"));
        e.username.clear();
        e.kinds = vec!["nope".into()];
        assert!(e.validate().unwrap_err().contains("no event kind"));
        let mut s = SyslogSettings {
            enabled: true,
            host: "syslog.lan".into(),
            transport: Transport::Tls,
            ..SyslogSettings::default()
        };
        assert_eq!((s.validate(), s.port()), (Ok(()), 6514));
        s.ca = "not pem".into();
        assert!(s.validate().is_err());
        s.ca = std::fs::read_to_string("tests/data/sec1-cert.pem").unwrap();
        assert_eq!(s.validate(), Ok(()));
        s.host = "bad host".into();
        assert!(s.validate().is_err());
    }
}
