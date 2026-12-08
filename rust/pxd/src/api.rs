//! The REST API (`/api/v1`), the SSE stream and static files.
//!
//! Authorization: a session cookie (`pxd_session`) or `Authorization: Bearer pxd_...`. Requests
//! that change state with a cookie must carry `X-PXD: 1` (a custom header a cross-site form or
//! request can't send without CORS, which pxd never grants).
use crate::auth::{Auth, AuthError, LoginStep, Principal, Role};
use crate::config::{Config, ContactType, MAX_SENSORS, NormalState, OutletConfig, Startup};
use crate::engine::{Command, Refused, Shared, Update};
use crate::history::{HOUR, MINUTE, QUARTER};
use crate::http::{Body, Request, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub struct Ctx {
    pub shared: Arc<Shared>,
    pub auth: Arc<Auth>,
    pub data: PathBuf,
    pub www: Option<PathBuf>,
    /// The stock firmware's /config directory, when it's readable (import from this unit).
    pub stock_dir: Option<PathBuf>,
    pub firmware: String,
    /// About NeoPDU (`GET /about`).
    pub about: crate::about::About,
    pub started: std::time::Instant,
    pub net: crate::net::Net,
    pub ssh: crate::ssh::Ssh,
    /// The serial console's setting.
    pub console: crate::console::Console,
    /// The HTTPS certificate (also kept with --no-tls, where it isn't served).
    pub tls: Arc<crate::tls::Tls>,
    /// Whether pxd serves HTTPS (false with --no-tls).
    pub https: bool,
    /// The clean-restart command (`/sbin/px-reboot`); None in the simulator, where a restart only
    /// does what rcS would do with the network settings.
    pub reboot: Option<PathBuf>,
    /// Firmware updates of pxd and the web UI.
    pub updates: Arc<crate::update::Updates>,
}

const COOKIE: &str = "pxd_session";
/// Event streams open at once (each holds a connection and a thread).
const MAX_STREAMS: usize = 8;

/// A group as the API shows it: its settings and its members' live state.
#[derive(Serialize)]
struct GroupView {
    id: String,
    name: String,
    members: Vec<u8>,
    /// `on` (every member), `off` (none) or `mixed`.
    state: &'static str,
    /// Members that are on.
    on: usize,
    /// A member has a switch to come (sequenced, cycling, queued).
    pending: bool,
    power_w: f64,
    current_a: f64,
}

/// The response for an authentication or user-management error.
fn auth_error(e: AuthError) -> Response {
    let code = match e {
        AuthError::Invalid => 401,
        AuthError::Expired => 410,
        AuthError::Locked(_) => 429,
        AuthError::Policy(_) => 400,
        AuthError::Busy => 503,
    };
    Response::error(code, &e.to_string())
}

/// A history request's `res` (`1m`, `15m` or `1h`; `default` without one) and `hours` (1-720; `1m` keeps 24;
/// without one `default_hours`, or with 0 there 24 for `1m` and 720 otherwise).
fn history_query(req: &Request, default: u64, default_hours: u64) -> Result<(u64, u64), Response> {
    let res = match req.query_param("res") {
        None => default,
        Some("1m") => MINUTE,
        Some("15m") => QUARTER,
        Some("1h") => HOUR,
        Some(_) => return Err(Response::error(400, "res: 1m, 15m or 1h")),
    };
    let max = if res == MINUTE { 24 } else { 720 };
    let hours = match req.query_param("hours") {
        None if default_hours > 0 => default_hours,
        None => max,
        Some(h) => match h.parse::<u64>() {
            Ok(h) if (1..=max).contains(&h) => h,
            _ if res == MINUTE => return Err(Response::error(400, "hours: 1-24 for res=1m")),
            _ => return Err(Response::error(400, "hours: 1-720")),
        },
    };
    Ok((res, hours))
}

/// For a PATCH field that can be cleared: missing is `None` (leave it), `null` is `Some(None)` (clear it). Serde
/// alone reads both as `None`. Use with `#[serde(default, deserialize_with = "nullable")]`.
fn nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// `cur` with the patch's keys (except `skip`) over it.
fn merged<T: Serialize + for<'de> Deserialize<'de>>(
    cur: &T,
    patch: &serde_json::Value,
    skip: &[&str],
) -> Result<T, Response> {
    let mut v = serde_json::to_value(cur).unwrap_or_default();
    let Some(p) = patch.as_object() else {
        return Err(Response::error(400, "a JSON object"));
    };
    if let Some(m) = v.as_object_mut() {
        for (k, val) in p {
            if skip.contains(&k.as_str()) {
                continue;
            }
            if !m.contains_key(k) {
                return Err(Response::error(400, &format!("no setting {k:?}")));
            }
            m.insert(k.clone(), val.clone());
        }
    }
    serde_json::from_value(v).map_err(|e| Response::error(400, &format!("bad settings: {e}")))
}

fn body<T: for<'de> Deserialize<'de>>(req: &Request) -> Result<T, Response> {
    serde_json::from_slice(&req.body).map_err(|e| Response::error(400, &format!("bad json: {e}")))
}

fn session_cookie(token: &str, req: &Request) -> String {
    let secure = if req.tls { "; Secure" } else { "" };
    format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict{secure}")
}

impl Ctx {
    fn principal(&self, req: &Request) -> Option<Principal> {
        if let Some(t) = req
            .header("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
        {
            return self.auth.bearer(t.trim());
        }
        req.cookie(COOKIE).and_then(|t| self.auth.session(t))
    }

    fn save_config(&self, cfg: &Config) -> Result<(), Response> {
        cfg.save(&self.data.join("config.json"))
            .map_err(|e| Response::error(500, &e))
    }

    pub fn handle(&self, mut req: Request) -> Response {
        // A firmware update (up to 7 MB) is moved out, not copied.
        let mut upload = (req.method == "POST" && req.path == "/api/v1/firmware/upload")
            .then(|| std::mem::take(&mut req.body));
        let req = req;
        let seg = req.segments();
        if seg.first() != Some(&"api") {
            return self.static_file(&req);
        }
        if seg.get(1) != Some(&"v1") {
            return Response::error(404, "unknown api version");
        }
        let rest: Vec<&str> = seg[2..].to_vec();
        let m = req.method.as_str();
        // Unauthenticated endpoints.
        if let Some(why) = self.auth.lock_reason()
            && rest.as_slice() != ["health"]
        {
            return Response::error(
                503,
                &format!(
                    "the user database can't be read ({why}): nobody can log in until it's repaired over SSH (on for this)"
                ),
            );
        }
        match (m, rest.as_slice()) {
            ("GET", ["health"]) => return Response::json(200, &json!({ "ok": true })),
            ("GET", ["setup"]) => {
                // Whether the login page offers signing in with a passkey (someone has one for
                // the address the browser used).
                let passkey = self
                    .rp(&req)
                    .is_ok_and(|rp| self.auth.any_passkey_for(&rp.id));
                return Response::json(
                    200,
                    &json!({ "needed": self.auth.needs_setup(), "passkey_login": passkey }),
                );
            }
            ("POST", ["auth", "login", "code"]) => {
                if req.header("x-pxd") != Some("1") {
                    return Response::error(403, "missing X-PXD header");
                }
                #[derive(Deserialize)]
                struct C {
                    ticket: String,
                    code: String,
                }
                let c: C = match body(&req) {
                    Ok(c) => c,
                    Err(r) => return r,
                };
                let who = self.auth.ticket_name(&c.ticket);
                return match self.auth.login_code(&c.ticket, &c.code) {
                    Ok(s) => self.signed_in(&req, s),
                    Err(e) => self.second_step_failed(&req, who, e),
                };
            }
            ("POST", ["auth", "passkey", "options"]) => {
                if req.header("x-pxd") != Some("1") {
                    return Response::error(403, "missing X-PXD header");
                }
                #[derive(Deserialize)]
                struct O {
                    ticket: Option<String>,
                }
                let o: O = if req.body.is_empty() {
                    O { ticket: None }
                } else {
                    match body(&req) {
                        Ok(o) => o,
                        Err(r) => return r,
                    }
                };
                let rp = match self.rp(&req) {
                    Ok(rp) => rp,
                    Err(e) => return Response::error(400, &e),
                };
                return match self.auth.passkey_login_options(o.ticket.as_deref(), &rp) {
                    Ok(v) => Response::json(200, &v),
                    Err(e) => auth_error(e),
                };
            }
            ("POST", ["auth", "passkey"]) => {
                if req.header("x-pxd") != Some("1") {
                    return Response::error(403, "missing X-PXD header");
                }
                #[derive(Deserialize)]
                struct P {
                    ticket: Option<String>,
                    #[serde(flatten)]
                    answer: crate::auth::Assertion,
                }
                let a: P = match body(&req) {
                    Ok(a) => a,
                    Err(r) => return r,
                };
                let rp = match self.rp(&req) {
                    Ok(rp) => rp,
                    Err(e) => return Response::error(400, &e),
                };
                let who = a.ticket.as_deref().and_then(|t| self.auth.ticket_name(t));
                return match self
                    .auth
                    .passkey_login(a.ticket.as_deref(), &a.answer, &rp, req.peer)
                {
                    Ok(s) => self.signed_in(&req, s),
                    Err(e) => self.second_step_failed(&req, who, e),
                };
            }
            ("POST", ["setup"]) | ("POST", ["auth", "login"]) => {
                if req.header("x-pxd") != Some("1") {
                    return Response::error(403, "missing X-PXD header");
                }
                #[derive(Deserialize)]
                struct Login {
                    username: String,
                    password: String,
                }
                let l: Login = match body(&req) {
                    Ok(l) => l,
                    Err(r) => return r,
                };
                let res = if rest == ["setup"] {
                    self.auth
                        .setup(&l.username, &l.password)
                        .map(|(t, p)| LoginStep::Done(t, p))
                } else {
                    self.auth.login(&l.username, &l.password, req.peer)
                };
                return match res {
                    Ok(LoginStep::Done(token, p)) => {
                        self.shared.log(
                            "auth",
                            None,
                            format!("{} logged in from {}", p.name, req.peer),
                            Some(p.name.clone()),
                        );
                        Response::json(200, &json!({ "user": p.name, "role": p.role }))
                            .with_header("Set-Cookie", &session_cookie(&token, &req))
                    }
                    // The password was right: no session until the second step.
                    Ok(LoginStep::SecondStep { ticket, methods }) => Response::json(
                        200,
                        &json!({ "second_step": { "ticket": ticket, "methods": methods } }),
                    ),
                    Err(AuthError::Invalid) => {
                        // Only a name that could exist is logged as given.
                        let name = if crate::auth::valid_name(&l.username) {
                            format!("{:?}", l.username)
                        } else {
                            "<an invalid name>".into()
                        };
                        self.shared.log(
                            "auth",
                            None,
                            format!("failed login for {name} from {}", req.peer),
                            None,
                        );
                        Response::error(401, "invalid credentials")
                    }
                    Err(e) => auth_error(e),
                };
            }
            _ => {}
        }
        let Some(who) = self.principal(&req) else {
            return Response::error(401, "not logged in");
        };
        if m != "GET" && who.cookie && req.header("x-pxd") != Some("1") {
            return Response::error(403, "missing X-PXD header");
        }
        if who.role == Role::Certificate
            && !matches!(
                (m, rest.as_slice()),
                ("GET" | "PUT", ["settings", "tls"]) | ("GET", ["auth", "me"])
            )
        {
            return Response::error(403, "a certificate token can only install certificates");
        }
        match (m, rest.as_slice()) {
            ("GET", ["settings", "tls"]) => self.get_tls(),
            ("PUT", ["settings", "tls"]) if who.is_admin() || who.role == Role::Certificate => {
                self.put_tls(&req, &who)
            }
            ("POST", ["settings", "tls", "previous"]) if who.is_admin() => {
                match self.tls.restore_previous() {
                    Ok(i) => {
                        self.shared.log(
                            "config",
                            None,
                            format!(
                                "HTTPS certificate: back to the previous one ({})",
                                i.subject
                            ),
                            Some(who.name.clone()),
                        );
                        self.get_tls()
                    }
                    Err(e) => Response::error(409, &e),
                }
            }
            ("POST", ["settings", "tls", "self-signed"]) if who.is_admin() => {
                match self.tls.new_self_signed() {
                    Ok(_) => {
                        self.shared.log(
                            "config",
                            None,
                            "HTTPS certificate: a new self-signed one".into(),
                            Some(who.name.clone()),
                        );
                        self.get_tls()
                    }
                    Err(e) => Response::error(500, &e),
                }
            }
            ("POST", ["auth", "logout"]) => {
                if let Some(t) = req.cookie(COOKIE) {
                    self.auth.logout(t);
                }
                Response::json(200, &json!({}))
                    .with_header("Set-Cookie", &format!("{COOKIE}=; Path=/; Max-Age=0"))
            }
            ("GET", ["auth", "me"]) => Response::json(
                200,
                &json!({ "user": who.name, "role": who.role, "outlets": who.outlets }),
            ),
            (_, ["auth", "mfa", more @ ..]) => self.mfa(&req, &who, more),
            ("DELETE", ["users", name, "mfa"]) if who.is_admin() => {
                if *name == who.name {
                    return Response::error(
                        400,
                        "your own: in My account (it needs your password)",
                    );
                }
                match self.auth.reset_mfa(name) {
                    Ok(()) => {
                        self.shared.log(
                            "auth",
                            None,
                            format!("two-step sign-in turned off for {name}: the password alone signs in"),
                            Some(who.name.clone()),
                        );
                        Response::json(200, &json!({}))
                    }
                    Err(e) => auth_error(e),
                }
            }
            ("GET", ["system"]) => self.system(),
            ("GET", ["about"]) => Response::json(200, &self.about.json()),
            ("GET", ["docs"]) => Response::json(
                200,
                &crate::apidoc::docs(req.header("host").unwrap_or("pdu")),
            ),
            ("GET", ["openapi.json"]) => Response::json(
                200,
                &crate::apidoc::openapi(req.header("host").unwrap_or("pdu"), &self.firmware),
            ),
            ("POST", ["system", "reboot"]) if who.is_admin() => {
                self.shared.log(
                    "system",
                    None,
                    "restart requested".into(),
                    Some(who.name.clone()),
                );
                self.restart()
            }
            ("GET", ["settings", "network"]) if who.is_admin() => {
                Response::json(200, &self.net.get())
            }
            ("PUT", ["settings", "network"]) if who.is_admin() => {
                let n: crate::net::NetSettings = match body(&req) {
                    Ok(n) => n,
                    Err(r) => return r,
                };
                match self.net.put(&n) {
                    Ok(()) => {
                        self.shared.log(
                            "config",
                            None,
                            "network settings saved: tried at the next restart".into(),
                            Some(who.name.clone()),
                        );
                        Response::json(200, &self.net.get())
                    }
                    Err(e) => Response::error(400, &e),
                }
            }
            ("GET", ["settings", "ssh"]) if who.is_admin() => Response::json(200, &self.ssh.get()),
            ("PUT", ["settings", "ssh"]) if who.is_admin() => {
                let w: crate::ssh::Want = match body(&req) {
                    Ok(w) => w,
                    Err(r) => return r,
                };
                if let Err(e) = self.ssh.set(&w) {
                    return Response::error(400, &e);
                }
                let msg = match (w.enabled, w.minutes) {
                    (true, Some(m)) => format!("SSH turned on for {m} minutes"),
                    (true, None) => "SSH turned on".to_string(),
                    (false, _) => "SSH turned off".to_string(),
                };
                self.shared.log("config", None, msg, Some(who.name.clone()));
                Response::json(200, &self.ssh.get())
            }
            ("POST", ["settings", "ssh", "keys"]) if who.is_admin() => {
                #[derive(Deserialize)]
                struct K {
                    key: String,
                }
                let k: K = match body(&req) {
                    Ok(k) => k,
                    Err(r) => return r,
                };
                match self.ssh.add_key(&k.key) {
                    Ok(k) => {
                        self.shared.log(
                            "config",
                            None,
                            format!(
                                "SSH key added: {} {} ({})",
                                k.kind, k.comment, k.fingerprint
                            ),
                            Some(who.name.clone()),
                        );
                        Response::json(201, &self.ssh.get())
                    }
                    Err(e) => Response::error(400, &e),
                }
            }
            ("GET", ["settings", "console"]) if who.is_admin() => {
                Response::json(200, &self.console.get())
            }
            ("PUT", ["settings", "console"]) if who.is_admin() => {
                let w: crate::console::Want = match body(&req) {
                    Ok(w) => w,
                    Err(r) => return r,
                };
                match self.console.set(&w) {
                    Ok(msg) => {
                        self.shared.log("config", None, msg, Some(who.name.clone()));
                        Response::json(200, &self.console.get())
                    }
                    Err(e) => Response::error(400, &e),
                }
            }
            ("DELETE", ["settings", "console", "password"]) if who.is_admin() => {
                match self.console.forget_password() {
                    Ok(()) => {
                        self.shared.log(
                            "config",
                            None,
                            "serial console: its password removed".into(),
                            Some(who.name.clone()),
                        );
                        Response::json(200, &self.console.get())
                    }
                    Err(e) => Response::error(409, &e),
                }
            }
            ("DELETE", ["settings", "ssh", "keys", id]) if who.is_admin() => {
                match self.ssh.remove_key(id) {
                    Ok(k) => {
                        self.shared.log(
                            "config",
                            None,
                            format!(
                                "SSH key removed: {} {} ({})",
                                k.kind, k.comment, k.fingerprint
                            ),
                            Some(who.name.clone()),
                        );
                        Response::json(200, &self.ssh.get())
                    }
                    Err(e) => Response::error(404, &e),
                }
            }
            ("DELETE", ["settings", "network", "next"]) if who.is_admin() => {
                self.net.discard_next();
                Response::json(200, &self.net.get())
            }
            ("DELETE", ["settings", "network", "rejected"]) if who.is_admin() => {
                self.net.dismiss_rejected();
                Response::json(200, &self.net.get())
            }
            ("POST", ["settings", "network", "confirm"]) if who.is_admin() => {
                match self.net.confirm() {
                    Ok(()) => {
                        self.shared.log(
                            "config",
                            None,
                            "network settings kept".into(),
                            Some(who.name.clone()),
                        );
                        Response::json(200, &self.net.get())
                    }
                    Err(e) => Response::error(409, &e),
                }
            }
            ("POST", ["settings", "network", "undo"]) if who.is_admin() => match self.net.undo() {
                Ok(()) => {
                    self.shared.log(
                        "config",
                        None,
                        "network settings undone: restarting with the previous ones".into(),
                        Some(who.name.clone()),
                    );
                    self.restart()
                }
                Err(e) => Response::error(409, &e),
            },
            ("GET", ["outlets"]) => Response::json(200, &self.shared.snapshot().outlets),
            ("GET", ["outlets", n]) => match n.parse::<u8>().ok().and_then(|n| {
                self.shared
                    .snapshot()
                    .outlets
                    .into_iter()
                    .find(|o| o.n == n)
            }) {
                Some(o) => Response::json(200, &o),
                None => Response::error(404, "no such outlet"),
            },
            ("POST", ["outlets", n, "actions"]) => match n.parse::<u8>() {
                Ok(n) => self.action(&req, &who, vec![n]),
                Err(_) => Response::error(404, "no such outlet"),
            },
            ("POST", ["outlets", "actions"]) => {
                #[derive(Deserialize)]
                struct Bulk {
                    outlets: Vec<u8>,
                }
                match body::<Bulk>(&req) {
                    Ok(b) => self.action(&req, &who, b.outlets),
                    Err(r) => r,
                }
            }
            ("PATCH", ["outlets", n]) => self.patch_outlet(&req, &who, n),
            ("GET", ["sensors"]) => {
                let cfg = self.shared.config.read().unwrap_or_else(|e| e.into_inner());
                let st = self.shared.snapshot();
                Response::json(
                    200,
                    &json!({
                        "sensors": crate::sensors::views(&cfg, &st),
                        "bus": st.sensor_bus,
                        "altitude_m": cfg.altitude_m,
                    }),
                )
            }
            ("GET", ["sensors", id]) => self.sensor(id),
            ("PATCH", ["sensors", id]) => self.patch_sensor(&req, &who, id),
            ("DELETE", ["sensors", id]) => self.delete_sensor(&who, id),
            ("POST", ["beeper", "actions"]) => self.beeper_action(&req, &who),
            ("GET", ["outlets", n, "history"]) => match n.parse::<usize>() {
                Ok(n) if n >= 1 => self.history(&req, n),
                _ => Response::error(404, "no such outlet"),
            },
            ("GET", ["outlets", n, "stats"]) => match n.parse::<usize>() {
                Ok(n) if n >= 1 => self.stats(&req, Some(n)),
                _ => Response::error(404, "no such outlet"),
            },
            ("GET", ["history", "inlet"]) => self.history(&req, 0),
            ("GET", ["history", "outlets"]) => self.history_outlets(&req),
            ("GET", ["history", "daily"]) => self.history_daily(&req),
            ("GET", ["stats"]) => self.stats(&req, None),
            ("GET", ["groups"]) => Response::json(200, &self.group_views()),
            ("GET", ["groups", id]) => match self.group_views().into_iter().find(|g| g.id == *id) {
                Some(g) => Response::json(200, &g),
                None => Response::error(404, "no such group"),
            },
            ("PUT", ["groups"]) if who.is_admin() => self.put_groups(&req, &who),
            ("POST", ["groups", id, "actions"]) => {
                let members = self
                    .shared
                    .config
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .group(id)
                    .map(|x| x.members.clone());
                match members {
                    Some(m) => self.action(&req, &who, m),
                    None => Response::error(404, "no such group"),
                }
            }
            // `?since=<unix time>`, `&outlet=<n>` for one outlet's.
            ("GET", ["events"]) => {
                let since = req
                    .query_param("since")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let mut log = self.shared.log_since(since);
                if let Some(n) = req.query_param("outlet").and_then(|n| n.parse::<u8>().ok()) {
                    log.retain(|e| e.outlet == Some(n));
                }
                Response::json(200, &log)
            }
            ("GET", ["stream"]) => self.stream(&req),
            ("GET", ["settings"]) => {
                let mut v = serde_json::to_value(
                    &*self.shared.config.read().unwrap_or_else(|e| e.into_inner()),
                )
                .unwrap_or_default();
                // The broker's address and user are for admins (GET /settings/mqtt).
                if !who.is_admin()
                    && let Some(o) = v.as_object_mut()
                {
                    o.remove("mqtt");
                }
                Response::json(200, &v)
            }
            ("PATCH", ["settings"]) => self.patch_settings(&req, &who),
            ("GET", ["settings", "timezones"]) => Response::json(
                200,
                &json!({ "timezones": crate::tz::names().collect::<Vec<_>>() }),
            ),
            ("GET", ["settings", "syslog"]) if who.is_admin() => self.get_syslog(),
            ("PATCH", ["settings", "syslog"]) if who.is_admin() => self.patch_syslog(&req, &who),
            ("POST", ["settings", "syslog", "test"]) if who.is_admin() => self.test_syslog(&req),
            ("GET", ["settings", "email"]) if who.is_admin() => self.get_email(),
            ("PATCH", ["settings", "email"]) if who.is_admin() => self.patch_email(&req, &who),
            ("POST", ["settings", "email", "test"]) if who.is_admin() => self.test_email(&req),
            ("GET", ["settings", "mqtt"]) if who.is_admin() => self.get_mqtt(),
            ("PATCH", ["settings", "mqtt"]) if who.is_admin() => self.patch_mqtt(&req, &who),
            ("POST", ["import", "stock"]) if who.is_admin() => self.import_stock(&req, &who),
            ("POST", ["backup"]) if who.is_admin() => self.backup(&req, &who),
            ("GET", ["firmware"]) if who.is_admin() => Response::json(200, &self.updates.status()),
            ("POST", ["firmware", "upload"]) if who.is_admin() => {
                match self
                    .updates
                    .stage(upload.take().unwrap_or_default(), &who.name)
                {
                    Ok(v) => Response::json(200, &v),
                    Err(e) => Response::error(400, &e),
                }
            }
            ("DELETE", ["firmware", "staged"]) if who.is_admin() => {
                self.updates.discard();
                Response::json(200, &self.updates.status())
            }
            ("POST", ["firmware", "install"]) if who.is_admin() => {
                #[derive(Deserialize, Default)]
                #[serde(deny_unknown_fields)]
                struct I {
                    #[serde(default)]
                    allow_unsigned: bool,
                }
                let i: I = if req.body.is_empty() {
                    I::default()
                } else {
                    match body(&req) {
                        Ok(i) => i,
                        Err(r) => return r,
                    }
                };
                match self
                    .updates
                    .install(&self.shared, &who.name, i.allow_unsigned)
                {
                    Ok(()) => Response::json(202, &self.updates.status()),
                    Err(e) => Response::error(409, &e),
                }
            }
            ("POST", ["firmware", "keep"]) if who.is_admin() => {
                match self.updates.keep(&self.shared, &who.name) {
                    Ok(()) => Response::json(202, &self.updates.status()),
                    Err(e) => Response::error(409, &e),
                }
            }
            ("POST", ["firmware", "revert"]) if who.is_admin() => {
                match self.updates.revert(&self.shared, &who.name) {
                    Ok(restarting) => {
                        let mut v = self.updates.status();
                        v["restarting"] = json!(restarting);
                        Response::json(202, &v)
                    }
                    Err(e) => Response::error(409, &e),
                }
            }
            ("POST", ["backup", "restore"]) if who.is_admin() => self.restore(&req, &who),
            ("GET", ["users"]) if who.is_admin() => Response::json(200, &self.auth.users()),
            ("POST", ["users"]) if who.is_admin() => self.add_user(&req, &who),
            ("PATCH", ["users", name]) => self.patch_user(&req, &who, name),
            ("DELETE", ["users", name]) if who.is_admin() => match self.auth.delete_user(name) {
                Ok(()) => {
                    self.shared.log(
                        "config",
                        None,
                        format!("user {name} deleted"),
                        Some(who.name.clone()),
                    );
                    Response::json(200, &json!({}))
                }
                Err(e) => auth_error(e),
            },
            ("GET", ["tokens"]) if who.is_admin() => Response::json(200, &self.auth.tokens()),
            ("POST", ["tokens"]) if who.is_admin() => self.add_token(&req, &who),
            ("DELETE", ["tokens", id]) if who.is_admin() => match self.auth.delete_token(id) {
                Ok(()) => {
                    self.shared.log(
                        "config",
                        None,
                        format!("token {id} revoked"),
                        Some(who.name.clone()),
                    );
                    Response::json(200, &json!({}))
                }
                Err(e) => auth_error(e),
            },
            (
                _,
                [
                    "settings",
                    "network" | "ssh" | "console" | "tls" | "syslog" | "email",
                    ..,
                ]
                | ["backup" | "firmware", ..],
            )
            | ("POST", ["system", "reboot"])
                if !who.is_admin() =>
            {
                Response::error(403, "admin only")
            }
            ("GET" | "POST" | "PATCH" | "DELETE", ["users" | "tokens", ..]) if !who.is_admin() => {
                Response::error(403, "admin only")
            }
            // An admin asking for a path that doesn't exist (no route above matched it).
            _ => Response::error(404, "no such endpoint"),
        }
    }

    /// A clean restart a second from now (so this response gets out first). pxd saves its state on
    /// the SIGTERM px-reboot sends.
    fn restart(&self) -> Response {
        match &self.reboot {
            Some(cmd) => {
                let cmd = cmd.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(1));
                    if let Err(e) = std::process::Command::new(&cmd)
                        .stdin(std::process::Stdio::null())
                        .spawn()
                    {
                        eprintln!("pxd: {}: {e}", cmd.display());
                    }
                });
            }
            None => self.net.sim_boot(),
        }
        Response::json(
            202,
            &json!({ "restarting": true, "simulated": self.reboot.is_none() }),
        )
    }

    fn system(&self) -> Response {
        let s = self.shared.snapshot();
        Response::json(
            200,
            &json!({
                "hostname": self.net.status()["hostname"],
                "network_trial_left_s": self.net.trial_left(),
                "firmware_trial_left_s": self.updates.trial_left_s(),
                "model": s.model,
                "switching_refused": self.shared.refused(),
                "firmware": self.firmware,
                "uptime_s": self.started.elapsed().as_secs(),
                "time": crate::unix_now(),
                "inlet": s.inlet,
                "psocs": s.psocs,
                "bus": s.bus,
                "polls": s.polls,
                "updated": s.updated,
                "mqtt": self.shared.mqtt_status(),
                "display": self.shared.display().map(|(c, v)| json!({"channel": c, "value": v})),
                "controller": s.controller,
            }),
        )
    }

    fn action(&self, req: &Request, who: &Principal, outlets: Vec<u8>) -> Response {
        #[derive(Deserialize)]
        struct A {
            action: String,
            /// identify: how long (0 stops it).
            #[serde(default)]
            seconds: Option<u32>,
        }
        let a: A = match body(req) {
            Ok(a) => a,
            Err(r) => return r,
        };
        if let Some(why) = self.shared.refused() {
            return Response::error(409, &why);
        }
        let n_max = self.shared.snapshot().outlets.len() as u8;
        if outlets.is_empty() || outlets.iter().any(|&n| n == 0 || n > n_max) {
            return Response::error(404, "no such outlet");
        }
        if let Some(n) = outlets.iter().find(|&&n| !who.can_switch(n)) {
            return Response::error(403, &format!("not allowed to switch outlet {n}"));
        }
        let by = who.name.clone();
        if a.seconds.is_some() && a.action != "identify" {
            return Response::error(400, "seconds only goes with identify");
        }
        let cmd = match a.action.as_str() {
            "identify" => {
                let seconds = a.seconds.unwrap_or(crate::engine::IDENTIFY_S);
                if seconds > crate::engine::IDENTIFY_MAX_S {
                    return Response::error(
                        400,
                        &format!("seconds: 0 (stop) to {}", crate::engine::IDENTIFY_MAX_S),
                    );
                }
                Command::Identify {
                    outlets,
                    seconds,
                    by,
                }
            }
            "on" => Command::Switch {
                outlets,
                on: true,
                by,
            },
            "off" => Command::Switch {
                outlets,
                on: false,
                by,
            },
            "cycle" => Command::Cycle { outlets, by },
            _ => return Response::error(400, "action must be on, off, cycle or identify"),
        };
        match self.shared.send(cmd) {
            Ok(left_on) if left_on.is_empty() => Response::json(202, &json!({ "accepted": true })),
            Ok(left_on) => Response::json(202, &json!({ "accepted": true, "left_on": left_on })),
            Err(e @ (Refused::Critical(_) | Refused::Off(_))) => {
                Response::error(409, &e.to_string())
            }
            Err(e) => Response::error(503, &e.to_string()),
        }
    }

    fn patch_outlet(&self, req: &Request, who: &Principal, n: &str) -> Response {
        if !who.is_admin() {
            return Response::error(403, "admin only");
        }
        #[derive(Deserialize)]
        struct P {
            name: Option<String>,
            #[serde(default, deserialize_with = "nullable")]
            startup: Option<Option<Startup>>,
            #[serde(default, deserialize_with = "nullable")]
            cycle_delay_s: Option<Option<u32>>,
            #[serde(default, deserialize_with = "nullable")]
            current_warn_a: Option<Option<f64>>,
            #[serde(default, deserialize_with = "nullable")]
            current_crit_a: Option<Option<f64>>,
            critical: Option<bool>,
        }
        let p: P = match body(req) {
            Ok(p) => p,
            Err(r) => return r,
        };
        let Ok(n) = n.parse::<u8>() else {
            return Response::error(404, "no such outlet");
        };
        let mut cfg = self
            .shared
            .config
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut next = cfg.clone();
        let Some(o) = next.outlets.get_mut(usize::from(n).wrapping_sub(1)) else {
            return Response::error(404, "no such outlet");
        };
        if let Some(name) = p.name {
            o.name = name.trim().to_string();
        }
        if let Some(v) = p.startup {
            o.startup = v;
        }
        if let Some(v) = p.cycle_delay_s {
            o.cycle_delay_s = v;
        }
        if let Some(v) = p.current_warn_a {
            o.current_warn_a = v;
        }
        if let Some(v) = p.current_crit_a {
            o.current_crit_a = v;
        }
        let became = p.critical.filter(|&c| c != o.critical);
        if let Some(v) = p.critical {
            o.critical = v;
        }
        let out: OutletConfig = o.clone();
        if let Err(e) = next.validate(next.outlets.len() as u8) {
            return Response::error(400, &e);
        }
        if let Err(r) = self.save_config(&next) {
            return r;
        }
        *cfg = next;
        drop(cfg);
        self.shared.refresh_outlet(n, &out);
        self.shared.log(
            "config",
            Some(n),
            match became {
                Some(true) => format!("outlet {n} made critical: only cycled, never switched off"),
                Some(false) => format!("outlet {n} no longer critical: it can be switched off"),
                None => format!("outlet {n} settings changed"),
            },
            Some(who.name.clone()),
        );
        Response::json(200, &out)
    }

    fn sensor(&self, id: &str) -> Response {
        let cfg = self.shared.config.read().unwrap_or_else(|e| e.into_inner());
        let st = self.shared.snapshot();
        match cfg.sensors.iter().find(|c| c.id == id) {
            Some(c) => Response::json(
                200,
                &crate::sensors::view(c, st.sensors.iter().find(|s| s.id == id)),
            ),
            None => Response::error(404, "no such sensor"),
        }
    }

    /// A sensor's name, number, location, thresholds or contact settings. A number another sensor has is
    /// swapped with it (stock's "assign sensor ID").
    fn patch_sensor(&self, req: &Request, who: &Principal, id: &str) -> Response {
        if !who.is_admin() {
            return Response::error(403, "admin only");
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct P {
            name: Option<String>,
            number: Option<u32>,
            location: Option<L>,
            thresholds: Option<T>,
            contact: Option<C>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct L {
            x: Option<String>,
            y: Option<String>,
            z: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct T {
            #[serde(default, deserialize_with = "nullable")]
            lower_critical: Option<Option<f64>>,
            #[serde(default, deserialize_with = "nullable")]
            lower_warning: Option<Option<f64>>,
            #[serde(default, deserialize_with = "nullable")]
            upper_warning: Option<Option<f64>>,
            #[serde(default, deserialize_with = "nullable")]
            upper_critical: Option<Option<f64>>,
            hysteresis: Option<f64>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct C {
            #[serde(rename = "type")]
            kind: Option<ContactType>,
            normal: Option<NormalState>,
        }
        let p: P = match body(req) {
            Ok(p) => p,
            Err(r) => return r,
        };
        let mut cfg = self
            .shared
            .config
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut next = cfg.clone();
        let Some(i) = next.sensors.iter().position(|s| s.id == id) else {
            return Response::error(404, "no such sensor");
        };
        if let Some(n) = p.number {
            if n == 0 || n > MAX_SENSORS as u32 {
                return Response::error(400, &format!("numbers: 1-{MAX_SENSORS}"));
            }
            let old = next.sensors[i].number;
            if let Some(o) = next.sensors.iter_mut().find(|s| s.number == n) {
                o.number = old;
            }
            next.sensors[i].number = n;
        }
        let s = &mut next.sensors[i];
        if let Some(name) = p.name {
            s.name = name.trim().to_string();
        }
        if let Some(l) = p.location {
            for (to, from) in [
                (&mut s.location.x, l.x),
                (&mut s.location.y, l.y),
                (&mut s.location.z, l.z),
            ] {
                if let Some(v) = from {
                    *to = v.trim().to_string();
                }
            }
        }
        if let Some(t) = p.thresholds {
            let Some(th) = s.thresholds.as_mut() else {
                return Response::error(400, "contacts have no thresholds");
            };
            for (to, from) in [
                (&mut th.lower_critical, t.lower_critical),
                (&mut th.lower_warning, t.lower_warning),
                (&mut th.upper_warning, t.upper_warning),
                (&mut th.upper_critical, t.upper_critical),
            ] {
                if let Some(v) = from {
                    *to = v;
                }
            }
            if let Some(h) = t.hysteresis {
                th.hysteresis = h;
            }
        }
        if let Some(c) = p.contact {
            let Some(cs) = s.contact.as_mut() else {
                return Response::error(400, "only contacts have contact settings");
            };
            cs.kind = c.kind.unwrap_or(cs.kind);
            cs.normal = c.normal.unwrap_or(cs.normal);
        }
        let (number, name) = (s.number, s.name.clone());
        if let Err(e) = next.validate(next.outlets.len() as u8) {
            return Response::error(400, &e);
        }
        if let Err(r) = self.save_config(&next) {
            return r;
        }
        *cfg = next;
        let view = crate::sensors::view(
            &cfg.sensors[i],
            self.shared.snapshot().sensors.iter().find(|s| s.id == id),
        );
        drop(cfg);
        self.shared.log(
            "config",
            None,
            format!("sensor {number}, \"{name}\": settings changed"),
            Some(who.name.clone()),
        );
        crate::sensors::republish(&self.shared);
        Response::json(200, &view)
    }

    /// Forget a sensor that isn't connected: its settings go. If it's plugged in again it's new.
    fn delete_sensor(&self, who: &Principal, id: &str) -> Response {
        if !who.is_admin() {
            return Response::error(403, "admin only");
        }
        let mut cfg = self
            .shared
            .config
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let Some(i) = cfg.sensors.iter().position(|s| s.id == id) else {
            return Response::error(404, "no such sensor");
        };
        if self
            .shared
            .snapshot()
            .sensors
            .iter()
            .any(|s| s.id == id && s.connected)
        {
            return Response::error(
                409,
                "the sensor is connected: unplug it first (forgotten while connected, it would come back as new at once)",
            );
        }
        let mut next = cfg.clone();
        let gone = next.sensors.remove(i);
        if let Err(r) = self.save_config(&next) {
            return r;
        }
        *cfg = next;
        drop(cfg);
        self.shared.log(
            "config",
            None,
            format!("sensor {}, \"{}\": forgotten", gone.number, gone.name),
            Some(who.name.clone()),
        );
        crate::sensors::republish(&self.shared);
        Response::json(200, &json!({}))
    }

    fn patch_settings(&self, req: &Request, who: &Principal) -> Response {
        if !who.is_admin() {
            return Response::error(403, "admin only");
        }
        #[derive(Deserialize)]
        struct P {
            startup_default: Option<Startup>,
            sequence_delay_ms: Option<u32>,
            cycle_delay_s: Option<u32>,
            current_hysteresis_a: Option<f64>,
            controller: Option<C>,
            altitude_m: Option<f64>,
            #[serde(default, deserialize_with = "nullable")]
            price_per_kwh: Option<Option<f64>>,
            currency: Option<String>,
            timezone: Option<String>,
        }
        #[derive(Deserialize)]
        struct C {
            beeper: Option<bool>,
            temperature_low_c: Option<f64>,
            temperature_high_c: Option<f64>,
        }
        let p: P = match body(req) {
            Ok(p) => p,
            Err(r) => return r,
        };
        let mut cfg = self
            .shared
            .config
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut next = cfg.clone();
        if let Some(v) = p.startup_default {
            next.startup_default = v;
        }
        if let Some(v) = p.sequence_delay_ms {
            next.sequence_delay_ms = v;
        }
        if let Some(v) = p.cycle_delay_s {
            next.cycle_delay_s = v;
        }
        if let Some(v) = p.current_hysteresis_a {
            next.current_hysteresis_a = v;
        }
        if let Some(v) = p.altitude_m {
            next.altitude_m = v;
        }
        if let Some(v) = p.price_per_kwh {
            next.price_per_kwh = v;
        }
        if let Some(v) = p.currency {
            next.currency = v.trim().to_ascii_uppercase();
        }
        if let Some(v) = p.timezone {
            next.timezone = v.trim().to_string();
        }
        if let Some(c) = p.controller {
            let n = &mut next.controller;
            n.beeper = c.beeper.unwrap_or(n.beeper);
            n.temperature_low_c = c.temperature_low_c.unwrap_or(n.temperature_low_c);
            n.temperature_high_c = c.temperature_high_c.unwrap_or(n.temperature_high_c);
        }
        if let Err(e) = next.validate(next.outlets.len() as u8) {
            return Response::error(400, &e);
        }
        if let Err(r) = self.save_config(&next) {
            return r;
        }
        *cfg = next.clone();
        drop(cfg);
        let snapshot = next;
        self.shared.log(
            "config",
            None,
            "settings changed".into(),
            Some(who.name.clone()),
        );
        Response::json(200, &snapshot)
    }

    /// Silence the beeper (for the alarms standing now, each until it clears) or test it.
    fn beeper_action(&self, req: &Request, who: &Principal) -> Response {
        if !matches!(who.role, Role::Admin | Role::Operator) {
            return Response::error(403, "admins and operators only");
        }
        #[derive(Deserialize)]
        struct A {
            action: String,
        }
        let a: A = match body(req) {
            Ok(a) => a,
            Err(r) => return r,
        };
        let by = Some(who.name.clone());
        match a.action.as_str() {
            "silence" => {
                let n = self
                    .shared
                    .alarms
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .silence();
                if n > 0 {
                    self.shared.log("alarm", None, "beeper silenced".into(), by);
                }
            }
            "test" => {
                self.shared
                    .alarms
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .test(std::time::Instant::now());
                self.shared.log("system", None, "beeper test".into(), by);
            }
            other => {
                return Response::error(
                    400,
                    &format!("unknown action {other:?}: \"silence\" or \"test\""),
                );
            }
        }
        Response::json(202, &json!({ "accepted": true }))
    }

    /// Stock configuration import: `{"config": "<!config text>", "system": "<!system text>"}` or
    /// `{"from_flash": true}` (this unit's own stock config, from `--stock-config DIR`), with
    /// `"apply": false` for a preview.
    fn import_stock(&self, req: &Request, who: &Principal) -> Response {
        #[derive(Deserialize)]
        struct I {
            config: Option<String>,
            system: Option<String>,
            #[serde(default)]
            from_flash: bool,
            #[serde(default)]
            apply: bool,
        }
        let i: I = match body(req) {
            Ok(i) => i,
            Err(r) => return r,
        };
        let (config, system) = if i.from_flash {
            let Some(dir) = &self.stock_dir else {
                return Response::error(404, "no stock configuration on this unit");
            };
            match std::fs::read_to_string(dir.join("!config")) {
                Ok(c) => (c, std::fs::read_to_string(dir.join("!system")).ok()),
                Err(e) => return Response::error(404, &format!("stock configuration: {e}")),
            }
        } else {
            match i.config {
                Some(c) => (c, i.system),
                None => return Response::error(400, "config or from_flash needed"),
            }
        };
        let current = self
            .shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let n = self.shared.snapshot().outlets.len() as u8;
        let imp = match crate::stock::import(&config, system.as_deref(), &current, n) {
            Ok(imp) => imp,
            Err(e) => return Response::error(400, &e),
        };
        if let Err(e) = imp.config.validate(n) {
            return Response::error(
                400,
                &format!("the stock configuration has a value pxd can't take: {e}"),
            );
        }
        if i.apply && !imp.changes.is_empty() {
            if let Err(r) = self.save_config(&imp.config) {
                return r;
            }
            *self
                .shared
                .config
                .write()
                .unwrap_or_else(|e| e.into_inner()) = imp.config.clone();
            self.shared.log(
                "config",
                None,
                format!(
                    "stock configuration imported ({} changes)",
                    imp.changes.len()
                ),
                Some(who.name.clone()),
            );
        }
        Response::json(
            200,
            &json!({ "applied": i.apply, "changes": imp.changes, "warnings": imp.warnings }),
        )
    }

    /// A backup of the settings (`backup.rs`); with a passphrase, the accounts, the certificate and the
    /// MQTT and email passwords too, sealed with it.
    fn backup(&self, req: &Request, who: &Principal) -> Response {
        #[derive(Deserialize, Default)]
        #[serde(deny_unknown_fields)]
        struct B {
            #[serde(default)]
            passphrase: Option<String>,
        }
        let b: B = if req.body.is_empty() {
            B::default()
        } else {
            match body(req) {
                Ok(b) => b,
                Err(r) => return r,
            }
        };
        let settings = self
            .shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let network = self.net.saved();
        let secrets = match b.passphrase.as_deref().filter(|p| !p.is_empty()) {
            Some(p) => {
                let secret = crate::backup::Secret {
                    accounts: self.auth.export(),
                    mqtt_password: std::fs::read_to_string(self.mqtt_password_file()).ok(),
                    smtp_password: std::fs::read_to_string(self.smtp_password_file()).ok(),
                    certificate: self
                        .tls
                        .pem()
                        .map(|(cert, key)| crate::backup::Pem { cert, key }),
                    console_password: self.console.setting().ok().and_then(|s| s.hash),
                };
                match crate::backup::seal(&secret, p) {
                    Ok(s) => Some(s),
                    Err(e) => return Response::error(400, &e),
                }
            }
            None => None,
        };
        let now = crate::unix_now();
        let file = format!(
            "neopdu-{}-{}.json",
            network.hostname,
            crate::backup::stamp(now)
        );
        let with = if secrets.is_some() {
            "with accounts, certificate and passwords"
        } else {
            "settings only"
        };
        let bk = crate::backup::Backup {
            format: crate::backup::FORMAT.into(),
            version: crate::backup::VERSION,
            created: now,
            hostname: network.hostname.clone(),
            firmware: self.firmware.clone(),
            outlets: self.shared.snapshot().outlets.len() as u8,
            settings,
            network,
            ssh: crate::backup::SshPart {
                enabled: self.ssh.enabled(),
                keys: self.ssh.key_lines(),
                console: self
                    .console
                    .setting()
                    .ok()
                    .map(|s| s.mode.as_str().to_string()),
            },
            secrets,
        };
        self.shared.log(
            "config",
            None,
            format!("backup downloaded ({with})"),
            Some(who.name.clone()),
        );
        Response::json(200, &bk)
            .with_header(
                "Content-Disposition",
                &format!("attachment; filename=\"{file}\""),
            )
            .with_header("Cache-Control", "no-store")
    }

    /// Restore from a backup: `apply: false` (the default) only says what would change. `parts` picks
    /// what's restored: settings, network, ssh, and with the passphrase accounts, certificate and
    /// passwords (MQTT's and the email server's); by default everything the file has except the network settings.
    fn restore(&self, req: &Request, who: &Principal) -> Response {
        use crate::backup;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct R {
            backup: serde_json::Value,
            #[serde(default)]
            passphrase: Option<String>,
            #[serde(default)]
            parts: Option<Vec<String>>,
            #[serde(default)]
            apply: bool,
        }
        const PARTS: [&str; 6] = [
            "settings",
            "network",
            "ssh",
            "accounts",
            "certificate",
            "passwords",
        ];
        let r: R = match body(req) {
            Ok(r) => r,
            Err(r) => return r,
        };
        let bk = match backup::from_value(r.backup) {
            Ok(b) => b,
            Err(e) => return Response::error(400, &e),
        };
        let n = self.shared.snapshot().outlets.len() as u8;
        if bk.outlets != n {
            return Response::error(
                400,
                &format!(
                    "it's from a PDU with {} outlets; this one has {n}",
                    bk.outlets
                ),
            );
        }
        let mut warnings: Vec<String> = Vec::new();
        let secret = match (
            &bk.secrets,
            r.passphrase.as_deref().filter(|p| !p.is_empty()),
        ) {
            (Some(s), Some(p)) => match backup::unseal(s, p) {
                Ok(x) => Some(x),
                Err(e) => return Response::error(400, &e),
            },
            (Some(_), None) => {
                warnings.push(
                    "it has accounts, a certificate and passwords, sealed: give its passphrase to restore them"
                        .into(),
                );
                None
            }
            (None, _) => None,
        };
        let mut available = vec!["settings", "network", "ssh"];
        if let Some(s) = &secret {
            available.push("accounts");
            if s.certificate.is_some() {
                available.push("certificate");
            }
            if s.mqtt_password.is_some() || s.smtp_password.is_some() {
                available.push("passwords");
            }
        }
        let chosen: Vec<&str> = match &r.parts {
            Some(p) => {
                for x in p {
                    if !PARTS.contains(&x.as_str()) {
                        return Response::error(400, &format!("no part {x:?}"));
                    }
                    if !available.contains(&x.as_str()) {
                        return Response::error(
                            400,
                            &format!("the file has no {x} (or its passphrase wasn't given)"),
                        );
                    }
                }
                PARTS
                    .into_iter()
                    .filter(|x| p.iter().any(|y| y == x))
                    .collect()
            }
            None => available
                .iter()
                .copied()
                .filter(|x| *x != "network")
                .collect(),
        };
        let has = |x: &str| chosen.contains(&x);

        // Everything is checked before anything is changed.
        let current = self
            .shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut next = bk.settings.clone();
        next.model = current.model.clone();
        let mut changes: Vec<String> = Vec::new();
        if has("settings") {
            if let Err(e) = next.validate(n) {
                return Response::error(400, &format!("its settings: {e}"));
            }
            let (a, b) = (
                serde_json::to_value(&current).unwrap_or_default(),
                serde_json::to_value(&next).unwrap_or_default(),
            );
            changes.extend(backup::diff(&a, &b));
        }
        if has("network") {
            if let Err(e) = bk.network.validate() {
                return Response::error(400, &format!("its network settings: {e}"));
            }
            if self.net.trial_left().is_some() {
                return Response::error(
                    409,
                    "network settings are being tried: keep or undo them first",
                );
            }
            let (a, b) = (
                serde_json::to_value(self.net.saved()).unwrap_or_default(),
                serde_json::to_value(&bk.network).unwrap_or_default(),
            );
            let d = backup::diff(&a, &b);
            if !d.is_empty() {
                changes.extend(d.into_iter().map(|c| format!("network {c}")));
                warnings.push(
                    "the network settings are tried after the next restart, and kept only if you confirm them within 10 minutes"
                        .into(),
                );
            }
        }
        if has("ssh") {
            let keys = match crate::ssh::check_keys(&bk.ssh.keys) {
                Ok(k) => k,
                Err(e) => return Response::error(400, &format!("its SSH settings: {e}")),
            };
            if bk.ssh.enabled != self.ssh.enabled() {
                changes.push(format!(
                    "SSH: {}",
                    if bk.ssh.enabled { "on" } else { "off" }
                ));
            }
            let now: Vec<crate::ssh::Key> = self.ssh.keys();
            for k in &keys {
                if !now.iter().any(|x| x.id == k.id) {
                    changes.push(format!("SSH key added: {} {}", k.kind, k.comment));
                }
            }
            for k in &now {
                if !keys.iter().any(|x| x.id == k.id) {
                    changes.push(format!("SSH key removed: {} {}", k.kind, k.comment));
                }
            }
            if let Some(m) = &bk.ssh.console {
                let Some(mode) = px_console::Mode::parse(m) else {
                    return Response::error(400, &format!("its serial console mode {m:?}?"));
                };
                let here = self.console.setting().unwrap_or_default();
                if mode != here.mode {
                    changes.push(format!(
                        "serial console: {}",
                        crate::console::describe(mode)
                    ));
                }
                let sealed = secret.as_ref().and_then(|s| s.console_password.as_ref());
                if sealed.is_some_and(|h| here.hash.as_ref() != Some(h)) {
                    changes.push("serial console password: the backup's".into());
                } else if mode == px_console::Mode::Password
                    && sealed.is_none()
                    && here.hash.is_none()
                {
                    warnings.push(
                        "its serial console asks for a password that isn't here (it's sealed: give the passphrase): the console is left off"
                            .into(),
                    );
                }
            }
        }
        let empty = backup::Secret::default();
        let s = secret.as_ref().unwrap_or(&empty);
        if has("accounts") {
            match Auth::check_import(&s.accounts, n) {
                Ok((users, tokens)) => {
                    let list: Vec<String> = users
                        .iter()
                        .map(|(u, role)| format!("{u} ({})", format!("{role:?}").to_lowercase()))
                        .collect();
                    changes.push(format!(
                        "accounts: {}; {tokens} API {}; everyone is signed out",
                        list.join(", "),
                        if tokens == 1 { "token" } else { "tokens" }
                    ));
                }
                Err(e) => return Response::error(400, &e),
            }
        }
        if has("certificate") {
            let pem = s.certificate.clone().unwrap_or(backup::Pem {
                cert: String::new(),
                key: String::new(),
            });
            match crate::tls::inspect(pem.cert.as_bytes(), pem.key.as_bytes()) {
                Ok((info, w)) => {
                    if self.tls.info().sha256 != info.sha256 {
                        changes.push(format!(
                            "HTTPS certificate: {} ({})",
                            info.subject,
                            info.names.join(", ")
                        ));
                    }
                    warnings.extend(w.into_iter().map(|w| format!("its certificate: {w}")));
                }
                Err(e) => return Response::error(400, &format!("its certificate: {e}")),
            }
        }
        if has("passwords") {
            for (what, pw, file) in [
                ("MQTT", &s.mqtt_password, self.mqtt_password_file()),
                ("email server", &s.smtp_password, self.smtp_password_file()),
            ] {
                let Some(pw) = pw else { continue };
                if pw.is_empty() || pw.len() > 256 {
                    return Response::error(
                        400,
                        &format!("its {what} password is empty or too long"),
                    );
                }
                if std::fs::read_to_string(file).ok().as_ref() != Some(pw) {
                    changes.push(format!("{what} password"));
                }
            }
        }

        let meta = json!({
            "created": bk.created,
            "hostname": bk.hostname,
            "firmware": bk.firmware,
            "sealed": bk.secrets.is_some(),
        });
        let view = |applied: bool, signed_out: bool| {
            json!({
                "backup": meta,
                "available": available,
                "parts": chosen,
                "changes": changes,
                "warnings": warnings,
                "applied": applied,
                "signed_out": signed_out,
            })
        };
        if !r.apply {
            return Response::json(200, &view(false, false));
        }

        let fail = |what: &str, e: String| {
            self.shared.log(
                "error",
                None,
                format!("restore stopped at the {what}: {e}"),
                Some(who.name.clone()),
            );
            Response::error(500, &format!("restore stopped at the {what}: {e}"))
        };
        if has("settings") {
            let mut cfg = self
                .shared
                .config
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if let Err(e) = next.save(&self.data.join("config.json")) {
                return fail("settings", e);
            }
            *cfg = next;
        }
        if has("network")
            && let Err(e) = self.net.put(&bk.network)
        {
            return fail("network settings", e);
        }
        if has("ssh") {
            let r = self.ssh.replace_keys(&bk.ssh.keys).and_then(|()| {
                self.ssh.set(&crate::ssh::Want {
                    enabled: bk.ssh.enabled,
                    minutes: None,
                })
            });
            if let Err(e) = r {
                return fail("SSH settings", e);
            }
            if let Some(m) = &bk.ssh.console {
                let sealed = secret.as_ref().and_then(|s| s.console_password.as_deref());
                if let Err(e) = self.console.restore(m, sealed) {
                    return fail("the serial console's setting", e);
                }
            }
        }
        if has("passwords") {
            for (pw, path) in [
                (&s.mqtt_password, self.mqtt_password_file()),
                (&s.smtp_password, self.smtp_password_file()),
            ] {
                let Some(pw) = pw else { continue };
                if let Err(e) = crate::config::write_atomic(&path, pw.as_bytes()) {
                    return fail("passwords", e);
                }
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
        }
        if has("certificate")
            && let Some(p) = &s.certificate
            && let Err(e) = self.tls.install(p.cert.as_bytes(), p.key.as_bytes())
        {
            return fail("certificate", e);
        }
        if has("settings") || has("passwords") {
            self.shared.bump_mqtt();
        }
        self.shared.log(
            "config",
            None,
            format!(
                "backup of {} from {} restored ({})",
                bk.hostname,
                backup::stamp(bk.created),
                chosen.join(", ")
            ),
            Some(who.name.clone()),
        );
        // Last: it signs everyone out, this request's session too.
        if has("accounts")
            && let Err(e) = self.auth.replace(&s.accounts)
        {
            return fail("accounts", e);
        }
        Response::json(200, &view(true, has("accounts")))
    }

    /// `?res=1m|15m&hours=N`: `{"res_s": 60, "points": [[t, p_min, p_avg, p_max, i_avg, i_max], ...]}`.
    /// Every outlet's average power at 15-minute resolution (the dashboard's sparklines, one request).
    fn history_outlets(&self, req: &Request) -> Response {
        let (res, hours) = match history_query(req, QUARTER, 24) {
            Ok(q) => q,
            Err(r) => return r,
        };
        let from = crate::unix_now().saturating_sub(hours * 3600);
        let n = self.shared.snapshot().outlets.len();
        // One series at a time under the lock, which the bus thread also needs; JSON after.
        let series: Vec<Vec<crate::history::Point>> = (1..=n)
            .map(|i| self.points(i, res, from).unwrap_or_default())
            .collect();
        let outlets: Vec<Vec<serde_json::Value>> = series
            .iter()
            .map(|pts| {
                pts.iter()
                    .map(|p| json!([p.t, (f64::from(p.p_avg) * 10.0).round() / 10.0]))
                    .collect()
            })
            .collect();
        Response::json(200, &json!({ "res_s": res, "outlets": outlets }))
    }

    /// `GET /history/daily`: each local day's energy, from the year of daily totals (`daily.rs`) and the
    /// 15-minute history's last 30 days.
    fn history_daily(&self, req: &Request) -> Response {
        let days: i64 = match req.query_param("days") {
            None => crate::daily::DAYS as i64,
            Some(v) => match v.parse() {
                Ok(d) if (1..=crate::daily::DAYS as i64).contains(&d) => d,
                _ => return Response::error(400, "days: 1-366"),
            },
        };
        let (tz, timezone) = {
            let c = self.shared.config.read().unwrap_or_else(|e| e.into_inner());
            (c.tz(), c.timezone.clone())
        };
        let now = crate::unix_now();
        let n = self.shared.snapshot().outlets.len();
        // One series at a time under the history lock; worked out after.
        let series = |which: usize| {
            let h = self
                .shared
                .history
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let q = h
                .get(which, QUARTER, now.saturating_sub(31 * 86400))
                .unwrap_or_default();
            let year = crate::stats::year_days(&h, which);
            drop(h);
            crate::stats::daily(&q, &year, now, &tz, days)
        };
        let inlet = series(0);
        let outlets: Vec<_> = (1..=n).map(series).collect();
        Response::json(
            200,
            &json!({ "timezone": timezone, "res": "day", "inlet": inlet, "outlets": outlets }),
        )
    }

    /// Series `which`'s points at `res` (MINUTE, QUARTER or HOUR) from `from` on.
    fn points(&self, which: usize, res: u64, from: u64) -> Option<Vec<crate::history::Point>> {
        let h = self
            .shared
            .history
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if res == HOUR {
            let q = h.get(which, QUARTER, from - from % HOUR)?;
            drop(h);
            Some(crate::history::hourly(&q))
        } else {
            h.get(which, res, from)
        }
    }

    /// `GET /stats` (`outlet` None) and `GET /outlets/{n}/stats`.
    fn stats(&self, req: &Request, outlet: Option<usize>) -> Response {
        let hours: u64 = match req.query_param("hours") {
            None => 24,
            Some(h) => match h.parse() {
                Ok(h) if (1..=720).contains(&h) => h,
                _ => return Response::error(400, "hours: 1-720"),
            },
        };
        let (tz, timezone, price, currency) = {
            let c = self.shared.config.read().unwrap_or_else(|e| e.into_inner());
            (
                c.tz(),
                c.timezone.clone(),
                c.price_per_kwh,
                c.currency.clone(),
            )
        };
        let now = crate::unix_now();
        let of = |which: usize| {
            crate::stats::gather(&self.shared.history, which, hours, now)
                .map(|p| crate::stats::of(&p, hours, now, &tz, price))
        };
        let mut out = json!({
            "now": now, "hours": hours, "timezone": timezone,
            "price": price.map(|p| json!({ "per_kwh": p, "currency": currency })),
        });
        if let Some(n) = outlet {
            let Some(s) = of(n) else {
                return Response::error(404, "no such outlet");
            };
            out["n"] = json!(n);
            if let (Some(o), serde_json::Value::Object(f)) = (
                out.as_object_mut(),
                serde_json::to_value(&s).unwrap_or_default(),
            ) {
                o.extend(f);
            }
            return Response::json(200, &out);
        }
        let Some(inlet) = of(0) else {
            return Response::error(500, "no inlet history");
        };
        let n = self.shared.snapshot().outlets.len();
        let outlets: Vec<serde_json::Value> = (1..=n)
            .filter_map(|i| of(i).map(|s| (i, s)))
            .map(|(i, s)| {
                let share = (inlet.range.energy_wh >= 0.5)
                    .then(|| (s.range.energy_wh / inlet.range.energy_wh * 1000.0).round() / 1000.0);
                let mut range = serde_json::to_value(s.range).unwrap_or_default();
                range["share"] = json!(share);
                let mut trend = serde_json::to_value(&s.trend).unwrap_or_default();
                if let Some(o) = trend.as_object_mut() {
                    o.remove("days");
                }
                json!({ "n": i, "range": range, "compare": s.compare, "trend": trend })
            })
            .collect();
        out["inlet"] = serde_json::to_value(&inlet).unwrap_or_default();
        out["outlets"] = json!(outlets);
        Response::json(200, &out)
    }

    fn history(&self, req: &Request, which: usize) -> Response {
        let (res, hours) = match history_query(req, MINUTE, 0) {
            Ok(q) => q,
            Err(r) => return r,
        };
        let from = crate::unix_now().saturating_sub(hours * 3600);
        let pts = self.points(which, res, from);
        match pts {
            Some(pts) => {
                let r2 = |x: f32| (f64::from(x) * 100.0).round() / 100.0;
                let rows: Vec<serde_json::Value> = pts
                    .iter()
                    .map(|p| {
                        json!([
                            p.t,
                            r2(p.p_min),
                            r2(p.p_avg),
                            r2(p.p_max),
                            r2(p.i_avg),
                            r2(p.i_max)
                        ])
                    })
                    .collect();
                Response::json(200, &json!({ "res_s": res, "points": rows }))
            }
            None => Response::error(404, "no such outlet"),
        }
    }

    /// The WebAuthn relying party for a request: the host name the browser used, which must be a
    /// name (not an IP address) over HTTPS (or `localhost`, which browsers allow over HTTP).
    fn rp(&self, req: &Request) -> Result<crate::mfa::Rp, String> {
        let host = req.header("host").unwrap_or("").to_ascii_lowercase();
        if host.is_empty()
            || host.len() > 260
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
        {
            return Err("bad Host header".into());
        }
        let name = host.split(':').next().unwrap_or("");
        if host.starts_with('[') || name.parse::<std::net::IpAddr>().is_ok() {
            return Err(
                "passkeys need the PDU opened by its name (like https://pdu.example.com), not by an IP address"
                    .into(),
            );
        }
        let scheme = if req.tls {
            "https"
        } else if name == "localhost" {
            "http"
        } else {
            return Err("passkeys need HTTPS".into());
        };
        Ok(crate::mfa::Rp {
            id: name.into(),
            origin: format!("{scheme}://{host}"),
        })
    }

    fn signed_in(&self, req: &Request, s: crate::auth::SignedIn) -> Response {
        let how = match (s.how, s.recovery_left) {
            ("totp", _) => "an authenticator app".to_string(),
            ("passkey", _) => "a passkey".into(),
            (_, Some(n)) => format!("a recovery code ({n} left)"),
            (h, None) => h.into(),
        };
        self.shared.log(
            "auth",
            None,
            format!(
                "{} logged in from {} with {how}",
                s.principal.name, req.peer
            ),
            Some(s.principal.name.clone()),
        );
        Response::json(
            200,
            &json!({
                "user": s.principal.name, "role": s.principal.role,
                "recovery_left": s.recovery_left,
            }),
        )
        .with_header("Set-Cookie", &session_cookie(&s.token, req))
    }

    fn second_step_failed(&self, req: &Request, who: Option<String>, e: AuthError) -> Response {
        if matches!(e, AuthError::Invalid | AuthError::Locked(_)) {
            let who = who.map_or("a passkey".into(), |n| format!("{n:?}"));
            self.shared.log(
                "auth",
                None,
                format!("failed sign-in (second step) for {who} from {}", req.peer),
                None,
            );
        }
        auth_error(e)
    }

    /// `/auth/mfa/...`: your own two-step sign-in. Changes need your password again.
    fn mfa(&self, req: &Request, who: &Principal, rest: &[&str]) -> Response {
        if !who.cookie {
            return Response::error(403, "two-step sign-in is for users, not API tokens");
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct B {
            password: String,
            code: String,
            name: String,
            #[serde(rename = "clientDataJSON")]
            client_data_json: String,
            #[serde(rename = "attestationObject")]
            attestation_object: String,
        }
        let b: B = if req.body.is_empty() {
            B::default()
        } else {
            match body(req) {
                Ok(b) => b,
                Err(r) => return r,
            }
        };
        let name = who.name.as_str();
        let reauth = || match self.auth.check_password(name, &b.password, req.peer) {
            Ok(_) => Ok(()),
            Err(AuthError::Invalid) => Err(Response::error(403, "password wrong")),
            Err(e) => Err(auth_error(e)),
        };
        let log = |what: String| {
            self.shared
                .log("auth", None, format!("{name}: {what}"), Some(name.into()));
        };
        let codes = |c: Option<Vec<String>>| json!({ "recovery_codes": c });
        let res: Result<Response, Response> = (|| {
            Ok(match (req.method.as_str(), rest) {
                ("GET", []) => {
                    let rp = self.rp(req);
                    Response::json(
                        200,
                        &json!({
                            "status": self.auth.mfa_status(name),
                            "passkeys_here": rp.as_ref().ok().map(|r| &r.id),
                            "passkeys_why_not": rp.err(),
                        }),
                    )
                }
                ("POST", ["totp"]) => {
                    reauth()?;
                    let (secret, uri) = self
                        .auth
                        .totp_begin(name, self.tls.hostname())
                        .map_err(auth_error)?;
                    Response::json(200, &json!({ "secret": secret, "uri": uri }))
                }
                ("POST", ["totp", "confirm"]) => {
                    let c = self.auth.totp_confirm(name, &b.code).map_err(auth_error)?;
                    log("authenticator app added for two-step sign-in".into());
                    Response::json(200, &codes(c))
                }
                ("DELETE", ["totp"]) => {
                    reauth()?;
                    self.auth.totp_remove(name).map_err(auth_error)?;
                    log("authenticator app removed".into());
                    Response::json(200, &json!({}))
                }
                ("POST", ["passkeys", "options"]) => {
                    reauth()?;
                    let rp = self.rp(req).map_err(|e| Response::error(400, &e))?;
                    Response::json(
                        200,
                        &self
                            .auth
                            .passkey_register_options(name, &rp)
                            .map_err(auth_error)?,
                    )
                }
                ("POST", ["passkeys"]) => {
                    let rp = self.rp(req).map_err(|e| Response::error(400, &e))?;
                    let (info, c) = self
                        .auth
                        .passkey_register(
                            name,
                            &b.name,
                            &b.client_data_json,
                            &b.attestation_object,
                            &rp,
                        )
                        .map_err(auth_error)?;
                    log(format!("passkey \"{}\" added (for {})", info.name, info.rp));
                    Response::json(200, &json!({ "passkey": info, "recovery_codes": c }))
                }
                ("DELETE", ["passkeys", id]) => {
                    reauth()?;
                    let n = self.auth.passkey_remove(name, id).map_err(auth_error)?;
                    log(format!("passkey \"{n}\" removed"));
                    Response::json(200, &json!({}))
                }
                ("POST", ["recovery"]) => {
                    reauth()?;
                    let c = self.auth.new_recovery_codes(name).map_err(auth_error)?;
                    log("new recovery codes made (the old ones no longer work)".into());
                    Response::json(200, &codes(Some(c)))
                }
                _ => Response::error(404, "not found"),
            })
        })();
        res.unwrap_or_else(|r| r)
    }

    /// The certificate in use, the one before it, and what to know about it.
    fn get_tls(&self) -> Response {
        let cur = self.tls.info();
        let now = crate::unix_now();
        let host = self.tls.hostname();
        let mut notes = Vec::new();
        if cur.not_after <= now {
            notes.push("it has expired".to_string());
        } else if cur.not_after - now < 30 * 86400 {
            notes.push(format!(
                "it expires in {} days",
                (cur.not_after - now) / 86400
            ));
        }
        if cur.self_signed {
            notes.push("self-signed: browsers warn, and passkeys can't be used".into());
        }
        if !crate::tls::names_cover(&cur.names, host) {
            notes.push(format!("it isn't for this PDU's hostname ({host})"));
        }
        Response::json(
            200,
            &json!({
                "current": cur, "previous": self.tls.previous(), "hostname": host,
                "served": self.https, "notes": notes,
            }),
        )
    }

    /// Install a certificate: JSON `{"certificate": "<PEM chain>", "key": "<PEM key>"}`, or the key
    /// and chain as one PEM body (any other content type), as `cat key.pem fullchain.pem | curl
    /// --data-binary @- ...` sends.
    fn put_tls(&self, req: &Request, who: &Principal) -> Response {
        let json = req
            .header("content-type")
            .is_some_and(|c| c.starts_with("application/json"));
        let (cert, key) = if json {
            #[derive(Deserialize)]
            struct T {
                certificate: String,
                key: String,
            }
            match body::<T>(req) {
                Ok(t) => (t.certificate.into_bytes(), t.key.into_bytes()),
                Err(r) => return r,
            }
        } else {
            (req.body.clone(), req.body.clone())
        };
        match self.tls.install(&cert, &key) {
            Ok((info, warnings)) => {
                self.shared.log(
                    "config",
                    None,
                    format!(
                        "HTTPS certificate installed: {} ({}, until {})",
                        info.names.first().unwrap_or(&info.subject),
                        info.key,
                        {
                            let (y, mo, d, ..) = crate::civil(info.not_after);
                            format!("{y:04}-{mo:02}-{d:02}")
                        }
                    ),
                    Some(who.name.clone()),
                );
                Response::json(200, &json!({ "current": info, "warnings": warnings }))
            }
            Err(e) => Response::error(400, &e),
        }
    }

    /// The groups with their members' live state.
    fn group_views(&self) -> Vec<GroupView> {
        let groups = self
            .shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .groups
            .clone();
        let snap = self.shared.snapshot();
        groups
            .into_iter()
            .map(|g| {
                let members: Vec<&crate::model::OutletState> = g
                    .members
                    .iter()
                    .filter_map(|&n| snap.outlets.get(usize::from(n).wrapping_sub(1)))
                    .collect();
                let on = members.iter().filter(|o| o.on).count();
                GroupView {
                    state: if on == 0 {
                        "off"
                    } else if on == members.len() {
                        "on"
                    } else {
                        "mixed"
                    },
                    on,
                    pending: members.iter().any(|o| o.pending.is_some()),
                    power_w: members.iter().map(|o| o.power_w).sum(),
                    current_a: members.iter().map(|o| o.current_a).sum(),
                    id: g.id,
                    name: g.name,
                    members: g.members,
                }
            })
            .collect()
    }

    /// Replace the outlet groups: `[{"id": "rack-a", "name": "...", "members": [1, 2]}, ...]`.
    /// A group without an id is new and gets one from its name; keep a group's id to keep its API
    /// address, MQTT topics and Home Assistant entities.
    fn put_groups(&self, req: &Request, who: &Principal) -> Response {
        #[derive(Deserialize)]
        struct In {
            #[serde(default)]
            id: String,
            name: String,
            members: Vec<u8>,
        }
        let groups: Vec<In> = match body(req) {
            Ok(g) => g,
            Err(r) => return r,
        };
        let mut groups: Vec<crate::config::Group> = groups
            .into_iter()
            .map(|g| crate::config::Group {
                id: g.id,
                name: g.name.trim().to_string(),
                members: g.members,
            })
            .collect();
        let n = self.shared.snapshot().outlets.len() as u8;
        for (i, g) in groups.iter().enumerate() {
            if !g.id.is_empty() && !crate::config::valid_group_id(&g.id) {
                return Response::error(
                    400,
                    &format!("group id {:?}: a-z, 0-9 and hyphens, 1-32 characters", g.id),
                );
            }
            if !g.id.is_empty() && groups[..i].iter().any(|x| x.id == g.id) {
                return Response::error(400, &format!("group id {:?} is used twice", g.id));
            }
            if g.name.is_empty()
                || g.name.chars().count() > 32
                || g.name.chars().any(char::is_control)
            {
                return Response::error(400, "group names: 1-32 characters");
            }
            if g.members.is_empty() || g.members.iter().any(|&m| m == 0 || m > n) {
                return Response::error(
                    400,
                    &format!("group {}: outlets 1-{n}, at least one", g.name),
                );
            }
        }
        if groups.len() > 32 {
            return Response::error(400, "at most 32 groups");
        }
        let mut cfg = self
            .shared
            .config
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut next = cfg.clone();
        next.groups = std::mem::take(&mut groups);
        next.normalise_groups();
        if let Err(e) = next.validate(n) {
            return Response::error(400, &e);
        }
        if let Err(r) = self.save_config(&next) {
            return r;
        }
        *cfg = next;
        drop(cfg);
        self.shared.log(
            "config",
            None,
            "outlet groups changed".into(),
            Some(who.name.clone()),
        );
        Response::json(200, &self.group_views())
    }

    fn smtp_password_file(&self) -> PathBuf {
        self.data.join("smtp-password")
    }

    fn get_syslog(&self) -> Response {
        let s = self
            .shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .syslog
            .clone();
        let mut v = serde_json::to_value(&s).unwrap_or_default();
        v["status"] = json!(
            self.shared
                .notify
                .syslog
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        );
        Response::json(200, &v)
    }

    fn get_email(&self) -> Response {
        let s = self
            .shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .email
            .clone();
        let mut v = serde_json::to_value(&s).unwrap_or_default();
        v["password_set"] = json!(self.smtp_password_file().exists());
        v["status"] = json!(
            self.shared
                .notify
                .email
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        );
        Response::json(200, &v)
    }

    fn patch_syslog(&self, req: &Request, who: &Principal) -> Response {
        let patch: serde_json::Value = match body(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let mut cfg = self
            .shared
            .config
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let s: crate::config::SyslogSettings = match merged(&cfg.syslog, &patch, &["status"]) {
            Ok(s) => s,
            Err(r) => return r,
        };
        if let Err(e) = s.validate() {
            return Response::error(400, &e);
        }
        let mut next = cfg.clone();
        next.syslog = s;
        if let Err(r) = self.save_config(&next) {
            return r;
        }
        *cfg = next;
        drop(cfg);
        self.shared.log(
            "config",
            None,
            "syslog settings changed".into(),
            Some(who.name.clone()),
        );
        self.get_syslog()
    }

    /// The email settings. `password`: a string sets it, null clears it, absent keeps it; it's stored
    /// apart (mode 0600) and never returned.
    fn patch_email(&self, req: &Request, who: &Principal) -> Response {
        let patch: serde_json::Value = match body(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let mut cfg = self
            .shared
            .config
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let s: crate::config::EmailSettings =
            match merged(&cfg.email, &patch, &["password", "password_set", "status"]) {
                Ok(s) => s,
                Err(r) => return r,
            };
        if let Err(e) = s.validate() {
            return Response::error(400, &e);
        }
        match patch.get("password") {
            Some(serde_json::Value::String(p)) => {
                if p.is_empty() || p.len() > 256 || p.contains(['\r', '\n']) {
                    return Response::error(400, "the password: 1-256 characters, one line");
                }
                let path = self.smtp_password_file();
                if let Err(e) = crate::config::write_atomic(&path, p.as_bytes()) {
                    return Response::error(500, &e);
                }
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            Some(serde_json::Value::Null) => {
                let _ = std::fs::remove_file(self.smtp_password_file());
            }
            _ => {}
        }
        let mut next = cfg.clone();
        next.email = s;
        if let Err(r) = self.save_config(&next) {
            return r;
        }
        *cfg = next;
        drop(cfg);
        self.shared.log(
            "config",
            None,
            "email settings changed".into(),
            Some(who.name.clone()),
        );
        self.get_email()
    }

    /// A test message with the saved settings, changed by the body's (not saved): a form can be tried
    /// before it's kept.
    fn test_syslog(&self, req: &Request) -> Response {
        let patch: serde_json::Value = if req.body.is_empty() {
            json!({})
        } else {
            match body(req) {
                Ok(v) => v,
                Err(r) => return r,
            }
        };
        let cur = self
            .shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .syslog
            .clone();
        let s: crate::config::SyslogSettings = match merged(&cur, &patch, &["status"]) {
            Ok(s) => s,
            Err(r) => return r,
        };
        match crate::notify::test_syslog(&s, &crate::notify::hostname()) {
            Ok(()) => Response::json(200, &json!({ "sent": true })),
            Err(e) => Response::error(502, &e),
        }
    }

    fn test_email(&self, req: &Request) -> Response {
        let patch: serde_json::Value = if req.body.is_empty() {
            json!({})
        } else {
            match body(req) {
                Ok(v) => v,
                Err(r) => return r,
            }
        };
        let cur = self
            .shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .email
            .clone();
        let s: crate::config::EmailSettings =
            match merged(&cur, &patch, &["password", "password_set", "status"]) {
                Ok(s) => s,
                Err(r) => return r,
            };
        // A password typed into the form is tried without being saved.
        let typed = patch.get("password").and_then(|p| p.as_str());
        let file = self.smtp_password_file();
        let r = match typed {
            Some(p) => crate::notify::send_email(
                &s,
                Some(p),
                &crate::notify::hostname(),
                &format!("[{}] NeoPDU email test", crate::notify::hostname()),
                "NeoPDU can send you email.\n",
            ),
            None => crate::notify::test_email(&s, &file, &crate::notify::hostname()),
        };
        match r {
            Ok(()) => Response::json(200, &json!({ "sent": true })),
            Err(e) => Response::error(502, &e),
        }
    }

    fn mqtt_password_file(&self) -> PathBuf {
        self.data.join("mqtt-password")
    }

    fn get_mqtt(&self) -> Response {
        let m = self
            .shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .mqtt
            .clone();
        let mut v = serde_json::to_value(&m).unwrap_or_default();
        v["password_set"] = json!(self.mqtt_password_file().exists());
        v["status"] = json!(self.shared.mqtt_status());
        Response::json(200, &v)
    }

    /// MQTT settings. `password`: a string sets it, null clears it, absent keeps it; it's stored
    /// apart (mode 0600) and never returned.
    fn patch_mqtt(&self, req: &Request, who: &Principal) -> Response {
        let v: serde_json::Value = match body(req) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let mut cfg = self
            .shared
            .config
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut merged = serde_json::to_value(&cfg.mqtt).unwrap_or_default();
        if let (Some(m), Some(patch)) = (merged.as_object_mut(), v.as_object()) {
            for (k, val) in patch {
                if k != "password" && k != "password_set" && k != "status" {
                    m.insert(k.clone(), val.clone());
                }
            }
        }
        let m: crate::config::MqttSettings = match serde_json::from_value(merged) {
            Ok(m) => m,
            Err(e) => return Response::error(400, &format!("bad mqtt settings: {e}")),
        };
        let topic_ok =
            |s: &str| !s.is_empty() && s.len() <= 64 && !s.contains(['+', '#', '/', ' ']);
        if !topic_ok(&m.node_id) || !topic_ok(&m.base_topic) || !topic_ok(&m.discovery_prefix) {
            return Response::error(
                400,
                "node id, base topic and discovery prefix: 1-64 characters, no + # / or spaces",
            );
        }
        cfg.mqtt = m;
        let snapshot = cfg.clone();
        drop(cfg);
        match v.get("password") {
            Some(serde_json::Value::String(p)) => {
                let path = self.mqtt_password_file();
                if let Err(e) = crate::config::write_atomic(&path, p.as_bytes()) {
                    return Response::error(500, &e);
                }
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            Some(serde_json::Value::Null) => {
                let _ = std::fs::remove_file(self.mqtt_password_file());
            }
            _ => {}
        }
        if let Err(r) = self.save_config(&snapshot) {
            return r;
        }
        self.shared.bump_mqtt();
        self.shared.log(
            "config",
            None,
            "mqtt settings changed".into(),
            Some(who.name.clone()),
        );
        self.get_mqtt()
    }

    fn add_user(&self, req: &Request, who: &Principal) -> Response {
        #[derive(Deserialize)]
        struct U {
            name: String,
            role: Role,
            outlets: Option<Vec<u8>>,
            password: String,
        }
        let u: U = match body(req) {
            Ok(u) => u,
            Err(r) => return r,
        };
        if u.role == Role::Certificate {
            return Response::error(400, "the certificate role is for tokens");
        }
        match self.auth.add_user(&u.name, u.role, u.outlets, &u.password) {
            Ok(()) => {
                self.shared.log(
                    "config",
                    None,
                    format!("user {} added ({:?})", u.name, u.role),
                    Some(who.name.clone()),
                );
                Response::json(
                    201,
                    &self.auth.users().into_iter().find(|x| x.name == u.name),
                )
            }
            Err(e) => auth_error(e),
        }
    }

    /// Admins change anyone; others only their own password (with the current one).
    fn patch_user(&self, req: &Request, who: &Principal, name: &str) -> Response {
        #[derive(Deserialize)]
        struct U {
            role: Option<Role>,
            #[serde(default, deserialize_with = "nullable")]
            outlets: Option<Option<Vec<u8>>>,
            password: Option<String>,
            current_password: Option<String>,
        }
        let u: U = match body(req) {
            Ok(u) => u,
            Err(r) => return r,
        };
        if !who.is_admin() && (who.name != name || u.role.is_some() || u.outlets.is_some()) {
            return Response::error(403, "admin only");
        }
        if u.role == Some(Role::Certificate) {
            return Response::error(400, "the certificate role is for tokens");
        }
        // Your own password, admin or not, needs the current one (a stolen session can't lock
        // you out). An admin setting someone else's doesn't.
        if who.name == name && u.password.is_some() {
            let cur = u.current_password.as_deref().unwrap_or("");
            match self.auth.check_password(name, cur, req.peer) {
                Ok(_) => {}
                Err(crate::auth::AuthError::Invalid) => {
                    return Response::error(403, "current password wrong");
                }
                Err(e) => return auth_error(e),
            }
        }
        match self
            .auth
            .update_user(name, u.role, u.outlets, u.password.as_deref())
        {
            Ok(()) => {
                self.shared.log(
                    "config",
                    None,
                    format!("user {name} changed"),
                    Some(who.name.clone()),
                );
                Response::json(200, &json!({}))
            }
            Err(e) => auth_error(e),
        }
    }

    fn add_token(&self, req: &Request, who: &Principal) -> Response {
        #[derive(Deserialize)]
        struct T {
            name: String,
            role: Role,
            outlets: Option<Vec<u8>>,
        }
        let t: T = match body(req) {
            Ok(t) => t,
            Err(r) => return r,
        };
        if t.role == Role::Admin {
            return Response::error(400, "tokens can be operator, viewer or certificate");
        }
        match self.auth.create_token(&t.name, t.role, t.outlets) {
            Ok((tok, secret)) => {
                self.shared.log(
                    "config",
                    None,
                    format!("token {} ({}) created", tok.id, tok.name),
                    Some(who.name.clone()),
                );
                Response::json(201, &json!({ "token": tok, "secret": secret }))
            }
            Err(e) => auth_error(e),
        }
    }

    /// Server-Sent Events: the state (at most once a second) and log entries. At most
    /// [`MAX_STREAMS`] at once. A stream ends when its session or token stops being valid (logout,
    /// expiry, revocation), checked every few seconds.
    fn stream(&self, req: &Request) -> Response {
        static OPEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        struct Open;
        impl Drop for Open {
            fn drop(&mut self) {
                OPEN.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        if OPEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= MAX_STREAMS {
            OPEN.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            return Response::error(503, "too many event streams open");
        }
        let open = Open;
        let bearer = req
            .header("authorization")
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|t| t.trim().to_string());
        let cookie = req.cookie(COOKIE).map(str::to_string);
        let auth = self.auth.clone();
        let valid = move || match (&bearer, &cookie) {
            (Some(t), _) => auth.bearer(t).is_some(),
            (None, Some(c)) => auth.session_valid(c),
            (None, None) => false,
        };
        let rx = self.shared.subscribe();
        let shared = self.shared.clone();
        let f = move |w: &mut dyn std::io::Write| {
            let _open = open;
            if write!(w, "retry: 3000\n{}", state_event(&shared))
                .and_then(|_| w.flush())
                .is_err()
            {
                return;
            }
            let mut last_state = std::time::Instant::now();
            let mut last_check = std::time::Instant::now();
            let mut dirty = false;
            loop {
                let msg = match rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(Update::State) => {
                        dirty = true;
                        None
                    }
                    Ok(Update::Log(e)) => Some(format!(
                        "event: log\ndata: {}\n\n",
                        serde_json::to_string(&e).unwrap_or_default()
                    )),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                    // Fell too far behind (a client not reading): end; it reconnects.
                    Err(_) => return,
                };
                if last_check.elapsed() >= Duration::from_secs(5) {
                    if !valid() {
                        let _ = w.write_all(b"event: ended\ndata: {}\n\n");
                        let _ = w.flush();
                        return;
                    }
                    last_check = std::time::Instant::now();
                }
                let mut out = msg.unwrap_or_default();
                if dirty && last_state.elapsed() >= Duration::from_secs(1) {
                    out += &state_event(&shared);
                    dirty = false;
                    last_state = std::time::Instant::now();
                } else if out.is_empty() && last_state.elapsed() >= Duration::from_secs(15) {
                    out = ":\n\n".into();
                    last_state = std::time::Instant::now();
                }
                if !out.is_empty() && w.write_all(out.as_bytes()).and_then(|_| w.flush()).is_err() {
                    return;
                }
            }
        };
        Response {
            status: 200,
            headers: vec![
                ("Content-Type".into(), "text/event-stream".into()),
                ("Cache-Control".into(), "no-cache".into()),
            ],
            body: Body::Stream(Box::new(f)),
        }
    }

    /// Static files from `www`: `.gz` variants when the browser takes gzip; hashed assets cached
    /// for a year; anything unknown falls back to `index.html` (the SPA routes itself).
    fn static_file(&self, req: &Request) -> Response {
        if req.method != "GET" && req.method != "HEAD" {
            return Response::error(405, "method not allowed");
        }
        let Some(root) = &self.www else {
            return Response::error(404, "no web ui installed");
        };
        let rel = req.path.trim_start_matches('/');
        if rel.split('/').any(|s| s == ".." || s.starts_with('.')) {
            return Response::error(404, "not found");
        }
        let mut path = root.join(if rel.is_empty() { "index.html" } else { rel });
        if !path.is_file()
            && !path
                .with_file_name(format!("{}.gz", file_name(&path)))
                .is_file()
        {
            path = root.join("index.html");
        }
        let gz = path.with_file_name(format!("{}.gz", file_name(&path)));
        let accepts_gzip = req
            .header("accept-encoding")
            .is_some_and(|v| v.contains("gzip"));
        // The image ships most files only gzipped: those go out gzipped (every browser takes it).
        let (file, encoded) = if gz.is_file() && (accepts_gzip || !path.is_file()) {
            (gz, true)
        } else {
            (path.clone(), false)
        };
        let Ok(data) = std::fs::read(&file) else {
            return Response::error(404, "not found");
        };
        let mut r = Response::new(200, mime(&path), data);
        if encoded {
            r = r
                .with_header("Content-Encoding", "gzip")
                .with_header("Vary", "Accept-Encoding");
        }
        let cache = if rel.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        r.with_header("Cache-Control", cache)
    }
}

/// One SSE `state` event: the live state (built once per change) with `now`, the PDU's clock as the event is sent.
/// The UI measures the readings' age (`now - updated`) and relative times against the PDU's clock, so a PDU whose
/// clock is off doesn't look stale.
fn state_event(shared: &Shared) -> String {
    let json = shared.state_json();
    let rest = json.strip_prefix('{').unwrap_or("}");
    let sep = if rest.starts_with('}') { "" } else { "," };
    format!(
        "event: state\ndata: {{\"now\":{}{sep}{rest}\n\n",
        crate::unix_now()
    )
}

fn file_name(p: &Path) -> String {
    p.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn mime(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("json") | Some("webmanifest") => "application/json",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}
