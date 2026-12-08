//! End to end over TCP: the engine on the simulator, the HTTP server, the API.
use px_relay::topo::Model;
use pxd::api::Ctx;
use pxd::auth::Auth;
use pxd::config::Config;
use pxd::engine::{Engine, Persist};
use pxd::sim::SimBus;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

struct Srv {
    addr: SocketAddr,
    data: PathBuf,
    sim: SimBus,
    /// The 1-Wire bus: the simulator's desk sensors, scanned every second.
    wire: pxd::onewire::sim::SharedWire,
}

fn start() -> Srv {
    let dir = std::env::temp_dir().join(format!(
        "pxd-test-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let (data, www) = (dir.join("data"), dir.join("www"));
    std::fs::create_dir_all(www.join("assets")).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(www.join("index.html"), "<html>ui</html>").unwrap();
    std::fs::write(www.join("assets/app-1234.js"), "plain").unwrap();
    std::fs::write(www.join("assets/app-1234.js.gz"), "GZIPPED").unwrap();
    let sim = SimBus::desk();
    let mut cfg = Config::for_outlets("8x1", 8);
    cfg.sequence_delay_ms = 20;
    let (engine, shared) =
        Engine::new(Box::new(sim.clone()), Model::Px8x1, cfg, Persist::default());
    std::thread::spawn(move || engine.run());
    {
        // The controller at 34.5 °C, and a beeper that makes no sound.
        let shared = shared.clone();
        std::thread::spawn(move || {
            pxd::beeper::run(shared, Box::new(pxd::beeper::NoBeeper), || Some(34.5))
        });
    }
    let wire = {
        let mut w = pxd::onewire::sim::SimWire::new(pxd::onewire::sim::desk());
        pxd::onewire::sim::drift(&mut w, 0.0);
        pxd::onewire::sim::SharedWire(Arc::new(std::sync::Mutex::new(w)))
    };
    {
        let (shared, wire, path) = (shared.clone(), wire.clone(), data.join("config.json"));
        std::thread::spawn(move || {
            pxd::sensors::run(shared, Box::new(wire), path, Duration::from_secs(1))
        });
    }
    pxd::notify::start(shared.clone(), data.join("smtp-password"));
    let ctx = Arc::new(Ctx {
        shared,
        auth: Arc::new(Auth::load(Some(data.join("secrets.json"))).unwrap()),
        data: data.clone(),
        www: Some(www),
        stock_dir: None,
        firmware: "test".into(),
        about: pxd::about::About::sim(),
        started: std::time::Instant::now(),
        net: pxd::net::Net::sim(&data),
        ssh: pxd::ssh::Ssh::sim(&data),
        console: pxd::console::Console::sim(&data),
        reboot: None,
        updates: Arc::new(pxd::update::Updates::sim(&data)),
        tls: Arc::new(pxd::tls::Tls::open(&data, "pdu").unwrap().0),
        https: false,
    });
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let h: pxd::http::Handler = Arc::new(move |r| ctx.handle(r));
    std::thread::spawn(move || pxd::http::serve(l, h, None));
    std::thread::sleep(Duration::from_millis(1300)); // first poll
    Srv {
        addr,
        data,
        sim,
        wire,
    }
}

/// (status, head, body)
fn req(s: &Srv, method: &str, path: &str, headers: &[&str], body: &str) -> (u16, String, String) {
    req_bytes(s, method, path, headers, body.as_bytes())
}

/// One test with firmware uploads at a time: pxd takes one large body at a time for the whole process
/// (`http.rs`, `LargeBody`), and these tests share it, so one's upload could be refused for the other's.
static UPLOADS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn req_bytes(
    s: &Srv,
    method: &str,
    path: &str,
    headers: &[&str],
    body: &[u8],
) -> (u16, String, String) {
    let mut c = TcpStream::connect(s.addr).unwrap();
    let mut r = format!(
        "{method} {path} HTTP/1.1\r\nHost: t\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for h in headers {
        r += &format!("{h}\r\n");
    }
    r += "\r\n";
    let mut r = r.into_bytes();
    r.extend_from_slice(body);
    c.write_all(&r).unwrap();
    let mut out = String::new();
    c.read_to_string(&mut out).unwrap();
    let (head, body) = out.split_once("\r\n\r\n").unwrap();
    (
        head[9..12].parse().unwrap(),
        head.to_string(),
        body.to_string(),
    )
}

fn cookie_of(head: &str) -> String {
    let v = head
        .lines()
        .find(|l| l.starts_with("Set-Cookie: "))
        .unwrap();
    format!("Cookie: {}", v[12..].split(';').next().unwrap())
}

#[test]
fn api_end_to_end() {
    let s = start();
    assert_eq!(req(&s, "GET", "/api/v1/health", &[], "").0, 200);
    assert_eq!(req(&s, "GET", "/api/v1/outlets", &[], "").0, 401);
    assert!(req(&s, "GET", "/api/v1/setup", &[], "").2.contains("true"));
    let login = r#"{"username":"admin","password":"correct horse"}"#;
    assert_eq!(
        req(&s, "POST", "/api/v1/setup", &[], login).0,
        403,
        "setup needs X-PXD"
    );
    let (st, head, _) = req(&s, "POST", "/api/v1/setup", &["X-PXD: 1"], login);
    assert_eq!(st, 200);
    assert!(head.contains("HttpOnly") && head.contains("SameSite=Strict"));
    let ck = cookie_of(&head);
    assert_eq!(
        req(&s, "POST", "/api/v1/setup", &["X-PXD: 1"], login).0,
        400,
        "only once"
    );

    let (st, _, b) = req(&s, "GET", "/api/v1/outlets", &[&ck], "");
    let v: serde_json::Value = serde_json::from_str(&b).unwrap();
    assert_eq!(st, 200);
    assert_eq!(
        v.as_array()
            .unwrap()
            .iter()
            .map(|o| o["on"].as_bool().unwrap())
            .collect::<Vec<_>>(),
        [true, true, true, false, false, false, false, false]
    );

    let on = r#"{"action":"on"}"#;
    assert_eq!(
        req(&s, "POST", "/api/v1/outlets/4/actions", &[&ck], on).0,
        403,
        "CSRF header"
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/outlets/4/actions",
            &[&ck, "X-PXD: 1"],
            on
        )
        .0,
        202
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/outlets/9/actions",
            &[&ck, "X-PXD: 1"],
            on
        )
        .0,
        404
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/outlets/4/actions",
            &[&ck, "X-PXD: 1"],
            r#"{"action":"explode"}"#
        )
        .0,
        400
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        s.sim.control(0x20, 3),
        0x11,
        "switched with stock's on byte"
    );
    let (_, _, b) = req(&s, "GET", "/api/v1/outlets/4", &[&ck], "");
    assert!(b.contains(r#""on":true"#), "{b}");

    // Identify: the LED blinks, nothing is switched; seconds only with identify, at most 600.
    let act = |body: &str| {
        req(
            &s,
            "POST",
            "/api/v1/outlets/4/actions",
            &[&ck, "X-PXD: 1"],
            body,
        )
        .0
    };
    assert_eq!(act(r#"{"action":"on","seconds":5}"#), 400);
    assert_eq!(act(r#"{"action":"identify","seconds":601}"#), 400);
    assert_eq!(act(r#"{"action":"identify","seconds":20}"#), 202);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.sim.control(0x20, 3), 0x51, "on, and blinking");
    let (_, _, b) = req(&s, "GET", "/api/v1/outlets/4", &[&ck], "");
    assert!(
        b.contains(r#""blinking":true"#) && b.contains(r#""identify_until":17"#),
        "{b}"
    );
    assert_eq!(act(r#"{"action":"identify","seconds":0}"#), 202);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.sim.control(0x20, 3), 0x11);

    let (st, _, _) = req(
        &s,
        "PATCH",
        "/api/v1/outlets/4",
        &[&ck, "X-PXD: 1"],
        r#"{"name":"Desk lamp","current_warn_a":2.5}"#,
    );
    assert_eq!(st, 200);
    assert!(
        std::fs::read_to_string(s.data.join("config.json"))
            .unwrap()
            .contains("Desk lamp")
    );
    // null clears a setting; a field left out stays as it is.
    let (st, _, b) = req(
        &s,
        "PATCH",
        "/api/v1/outlets/4",
        &[&ck, "X-PXD: 1"],
        r#"{"current_warn_a":null,"startup":null}"#,
    );
    assert_eq!(st, 200, "{b}");
    assert!(
        b.contains(r#""current_warn_a":null"#) && b.contains("Desk lamp"),
        "{b}"
    );
    assert_eq!(
        req(
            &s,
            "PATCH",
            "/api/v1/settings",
            &[&ck, "X-PXD: 1"],
            r#"{"cycle_delay_s":0}"#
        )
        .0,
        400
    );

    // An operator token for outlet 4 only: no CSRF header needed, scoped.
    let (st, _, b) = req(
        &s,
        "POST",
        "/api/v1/tokens",
        &[&ck, "X-PXD: 1"],
        r#"{"name":"ha","role":"operator","outlets":[4]}"#,
    );
    assert_eq!(st, 201);
    let secret = serde_json::from_str::<serde_json::Value>(&b).unwrap()["secret"]
        .as_str()
        .unwrap()
        .to_string();
    let bearer = format!("Authorization: Bearer {secret}");
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/outlets/4/actions",
            &[&bearer],
            r#"{"action":"off"}"#
        )
        .0,
        202
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/outlets/1/actions",
            &[&bearer],
            r#"{"action":"off"}"#
        )
        .0,
        403
    );
    assert_eq!(req(&s, "GET", "/api/v1/users", &[&bearer], "").0, 403);
    assert!(
        !std::fs::read_to_string(s.data.join("secrets.json"))
            .unwrap()
            .contains(&secret[13..]),
        "only a hash stored"
    );

    // A viewer can read, not switch.
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/users",
            &[&ck, "X-PXD: 1"],
            r#"{"name":"bob","role":"viewer","password":"password123"}"#
        )
        .0,
        201
    );
    let (_, h, _) = req(
        &s,
        "POST",
        "/api/v1/auth/login",
        &["X-PXD: 1"],
        r#"{"username":"bob","password":"password123"}"#,
    );
    let bob = cookie_of(&h);
    assert_eq!(req(&s, "GET", "/api/v1/system", &[&bob], "").0, 200);
    let (_, _, b) = req(&s, "GET", "/api/v1/settings", &[&bob], "");
    assert!(
        b.contains("cycle_delay_s") && !b.contains("mqtt"),
        "no broker details for viewers: {b}"
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/outlets/5/actions",
            &[&bob, "X-PXD: 1"],
            on
        )
        .0,
        403
    );

    // The beeper: an alarm when the controller passes a temperature limit, silenced until it
    // clears, a test, and viewers may do neither.
    let controller = |ck: &str| -> serde_json::Value {
        let (_, _, b) = req(&s, "GET", "/api/v1/system", &[ck], "");
        serde_json::from_str::<serde_json::Value>(&b).unwrap()["controller"].clone()
    };
    let wait_for = |what: &dyn Fn(&serde_json::Value) -> bool| {
        for _ in 0..30 {
            let c = controller(&ck);
            if what(&c) {
                return c;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("controller never got there: {}", controller(&ck));
    };
    let c = wait_for(&|c| c["temperature_c"] == 34.5);
    assert_eq!(c["beeper"]["on"], false);
    let limit = |l: &str| {
        req(
            &s,
            "PATCH",
            "/api/v1/settings",
            &[&ck, "X-PXD: 1"],
            &format!(r#"{{"controller":{{"temperature_high_c":{l}}}}}"#),
        )
        .0
    };
    assert_eq!(limit("21"), 400, "within 2 °C of the low limit");
    assert_eq!(limit("30"), 200);
    let c = wait_for(&|c| c["beeper"]["on"] == true);
    assert_eq!(c["beeper"]["alarms"][0]["id"], "temperature-high");
    let beep = |who: &str, action: &str| {
        req(
            &s,
            "POST",
            "/api/v1/beeper/actions",
            &[who, "X-PXD: 1"],
            &format!(r#"{{"action":"{action}"}}"#),
        )
        .0
    };
    assert_eq!(beep(&bob, "silence"), 403, "viewers can't");
    assert_eq!(beep(&ck, "louder"), 400);
    assert_eq!(beep(&ck, "silence"), 202);
    let c = wait_for(&|c| c["beeper"]["on"] == false);
    assert_eq!(c["beeper"]["alarms"][0]["silenced"], true);
    assert_eq!(limit("65"), 200);
    wait_for(&|c| c["beeper"]["alarms"].as_array().is_some_and(Vec::is_empty));
    assert_eq!(beep(&ck, "test"), 202);
    wait_for(&|c| c["beeper"]["on"] == true);
    wait_for(&|c| c["beeper"]["on"] == false);
    let (_, _, b) = req(&s, "GET", "/api/v1/events", &[&ck], "");
    for m in [
        "The controller is at or above its 30 °C limit",
        "beeper silenced",
        "cleared: The controller is at or above its 30 °C limit",
        "beeper test",
    ] {
        assert!(b.contains(m), "{m}: {b}");
    }

    // Events record who did what. The token's "off" came less than MIN_DWELL after the "on", so
    // it waits for it.
    std::thread::sleep(pxd::engine::MIN_DWELL);
    let (_, _, b) = req(&s, "GET", "/api/v1/events", &[&ck], "");
    assert!(
        b.contains(r#""msg":"outlet 4 on""#)
            && b.contains(r#""by":"admin""#)
            && b.contains("token:ha"),
        "{b}"
    );

    // Groups: replace, validate, switch (sequenced), and a viewer can't.
    assert_eq!(
        req(
            &s,
            "PUT",
            "/api/v1/groups",
            &[&ck, "X-PXD: 1"],
            r#"[{"name":"Lab","members":[6,7]}]"#
        )
        .0,
        200
    );
    assert_eq!(
        req(
            &s,
            "PUT",
            "/api/v1/groups",
            &[&ck, "X-PXD: 1"],
            r#"[{"name":"Bad","members":[9]}]"#
        )
        .0,
        400
    );
    let (_, _, b) = req(&s, "GET", "/api/v1/groups", &[&bob], "");
    assert!(
        b.contains(r#""id":"lab""#) && b.contains(r#""state":"off""#),
        "an id made from the name, and live state: {b}"
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/groups/lab/actions",
            &[&bob, "X-PXD: 1"],
            on
        )
        .0,
        403
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/groups/0/actions",
            &[&ck, "X-PXD: 1"],
            on
        )
        .0,
        404
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/groups/lab/actions",
            &[&ck, "X-PXD: 1"],
            on
        )
        .0,
        202
    );
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        (s.sim.control(0x21, 0), s.sim.control(0x21, 1)),
        (0x11, 0x11),
        "outlets 6 and 7 on"
    );
    let (_, _, b) = req(&s, "GET", "/api/v1/groups/lab", &[&ck], "");
    assert!(
        b.contains(r#""state":"on""#) && b.contains(r#""on":2"#),
        "{b}"
    );
    // Renamed with its id kept: same address. A new group gets its own id.
    let (st, _, b) = req(
        &s,
        "PUT",
        "/api/v1/groups",
        &[&ck, "X-PXD: 1"],
        r#"[{"name":"Lab","members":[8]},{"id":"lab","name":"Bench","members":[6,7]}]"#,
    );
    assert_eq!(st, 200, "{b}");
    assert!(
        b.contains(r#""id":"lab-2""#) && b.contains(r#""id":"lab","name":"Bench""#),
        "{b}"
    );
    assert_eq!(
        req(
            &s,
            "PUT",
            "/api/v1/groups",
            &[&ck, "X-PXD: 1"],
            r#"[{"id":"Bad Id","name":"x","members":[8]}]"#
        )
        .0,
        400
    );

    // SSE: the first event is the full state.
    let mut c = TcpStream::connect(s.addr).unwrap();
    c.write_all(format!("GET /api/v1/stream HTTP/1.1\r\nHost: t\r\n{ck}\r\n\r\n").as_bytes())
        .unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut buf = vec![0u8; 8192];
    let n = c.read(&mut buf).unwrap();
    let mut got = String::from_utf8_lossy(&buf[..n]).to_string();
    while !(got.contains("event: state") && got.contains(r#""outlets":["#)) {
        let n = c.read(&mut buf).unwrap();
        got += &String::from_utf8_lossy(&buf[..n]);
    }
    assert!(got.contains("text/event-stream") && got.contains(r#""outlets":["#));

    // Static files: gzip when accepted, SPA fallback, no traversal.
    let (st, h, b) = req(
        &s,
        "GET",
        "/assets/app-1234.js",
        &["Accept-Encoding: gzip, br"],
        "",
    );
    assert!(
        st == 200
            && b == "GZIPPED"
            && h.contains("Content-Encoding: gzip")
            && h.contains("immutable")
    );
    assert_eq!(req(&s, "GET", "/assets/app-1234.js", &[], "").2, "plain");
    assert_eq!(req(&s, "GET", "/outlets/3", &[], "").2, "<html>ui</html>");
    assert_eq!(req(&s, "GET", "/../data/secrets.json", &[], "").0, 404);
    assert_eq!(req(&s, "GET", "/.hidden", &[], "").0, 404);

    // All outlets' power history in one request (the dashboard's sparklines).
    let (st, _, b) = req(&s, "GET", "/api/v1/history/outlets?hours=24", &[&bob], "");
    let v: serde_json::Value = serde_json::from_str(&b).unwrap();
    assert!(
        st == 200 && v["res_s"] == 900 && v["outlets"].as_array().unwrap().len() == 8,
        "{b}"
    );
    // Other resolutions: per minute for up to a day, hourly for up to 30 days.
    let get = |path: &str| {
        let (st, _, b) = req(&s, "GET", path, &[&bob], "");
        (
            st,
            serde_json::from_str::<serde_json::Value>(&b).unwrap_or_default(),
        )
    };
    let (st, v) = get("/api/v1/history/outlets?res=1m&hours=1");
    assert!(
        st == 200 && v["res_s"] == 60 && v["outlets"][0].as_array().is_some_and(|p| !p.is_empty())
    );
    assert_eq!(get("/api/v1/history/outlets?res=1m&hours=25").0, 400);
    assert_eq!(get("/api/v1/history/outlets?res=2m").0, 400);
    let (st, v) = get("/api/v1/history/outlets?res=1h&hours=720");
    assert!(st == 200 && v["res_s"] == 3600);
    let (st, v) = get("/api/v1/history/inlet?res=1h");
    assert!(st == 200 && v["res_s"] == 3600 && v["points"].as_array().is_some());
    assert_eq!(get("/api/v1/history/inlet?hours=0").0, 400);

    // Statistics, for anyone signed in; costs and local days once a price and a timezone are set.
    let (st, v) = get("/api/v1/stats");
    assert!(
        st == 200 && v["hours"] == 24 && v["timezone"] == "UTC" && v["price"].is_null(),
        "{v}"
    );
    // Seconds of history in a day: an average, a coverage that rounds to 0.
    assert!(
        v["inlet"]["range"]["avg_w"].is_number() && v["inlet"]["range"]["coverage"].is_number(),
        "{v}"
    );
    assert!(
        v["inlet"]["trend"]["days"]
            .as_array()
            .is_some_and(|d| d.len() == 1),
        "today only: {v}"
    );
    assert!(
        v["inlet"]["compare"]["day"]["change"].is_null(),
        "no day before: {v}"
    );
    assert_eq!(v["outlets"].as_array().map(Vec::len), Some(8));
    assert!(
        v["outlets"][0]["range"].get("share").is_some()
            && v["outlets"][0]["trend"].get("days").is_none()
    );
    assert!(
        v["inlet"]["trend"]["year_kwh"].is_number()
            && v["inlet"]["trend"]["year_days"] == 1
            && v["inlet"]["trend"]["year_cost"].is_null()
            && v["outlets"][0]["trend"]["year_kwh"].is_number(),
        "{v}"
    );
    assert_eq!(get("/api/v1/stats?hours=0").0, 400);
    assert_eq!(get("/api/v1/stats?hours=721").0, 400);
    // The daily totals: today so far, for the inlet and each outlet.
    let (st, v) = get("/api/v1/history/daily");
    assert!(
        st == 200 && v["timezone"] == "UTC" && v["res"] == "day",
        "{v}"
    );
    let today = v["inlet"][0].as_array().cloned().unwrap_or_default();
    assert!(
        v["inlet"].as_array().is_some_and(|d| d.len() == 1)
            && today.len() == 5
            && today[1].is_number()
            && today[4].is_number(),
        "{v}"
    );
    assert_eq!(v["outlets"].as_array().map(Vec::len), Some(8));
    assert_eq!(get("/api/v1/history/daily?days=1").0, 200);
    assert_eq!(get("/api/v1/history/daily?days=0").0, 400);
    assert_eq!(get("/api/v1/history/daily?days=367").0, 400);
    let (st, v) = get("/api/v1/outlets/3/stats?hours=168");
    assert!(
        st == 200 && v["n"] == 3 && v["trend"]["days"].is_array() && v["range"].is_object(),
        "{v}"
    );
    assert_eq!(get("/api/v1/outlets/99/stats").0, 404);
    let (st, v) = get("/api/v1/settings/timezones");
    let zones: Vec<&str> = v["timezones"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|z| z.as_str())
        .collect();
    assert!(
        st == 200
            && zones.contains(&"Europe/London")
            && zones.contains(&"UTC")
            && zones.len() > 400
    );
    let patch = |body: &str| req(&s, "PATCH", "/api/v1/settings", &[&ck, "X-PXD: 1"], body);
    for bad in [
        r#"{"timezone":"Mars/Olympus_Mons"}"#,
        r#"{"price_per_kwh":0}"#,
        r#"{"price_per_kwh":101}"#,
        r#"{"currency":"GB"}"#,
    ] {
        assert_eq!(patch(bad).0, 400, "{bad}");
    }
    assert_eq!(
        req(
            &s,
            "PATCH",
            "/api/v1/settings",
            &[&bob, "X-PXD: 1"],
            r#"{"timezone":"UTC"}"#
        )
        .0,
        403
    );
    let (st, _, b) = patch(r#"{"price_per_kwh":0.25,"currency":"gbp","timezone":"Europe/London"}"#);
    let c: serde_json::Value = serde_json::from_str(&b).unwrap();
    assert!(
        st == 200 && c["currency"] == "GBP" && c["timezone"] == "Europe/London",
        "{b}"
    );
    let (_, v) = get("/api/v1/stats");
    assert!(
        v["price"]["per_kwh"] == 0.25
            && v["price"]["currency"] == "GBP"
            && v["timezone"] == "Europe/London"
    );
    assert!(v["inlet"]["range"]["cost"].is_number(), "{v}");
    // null clears the price (the currency stays); costs go with it.
    let (st, _, b) = patch(r#"{"price_per_kwh":null}"#);
    let c: serde_json::Value = serde_json::from_str(&b).unwrap();
    assert!(st == 200 && c["price_per_kwh"].is_null() && c["currency"] == "GBP");
    assert!(get("/api/v1/stats").1["inlet"]["range"]["cost"].is_null());

    // Network settings: admin only, validated, saved for the next restart, then tried and kept.
    let net = r#"{"hostname":"renamed","dhcp":false,"address":"192.0.2.50/24","gateway":"192.0.2.1","dns":["192.0.2.1"],"ntp":[]}"#;
    assert_eq!(
        req(
            &s,
            "PUT",
            "/api/v1/settings/network",
            &[&bob, "X-PXD: 1"],
            net
        )
        .0,
        403
    );
    let (st, _, b) = req(
        &s,
        "PUT",
        "/api/v1/settings/network",
        &[&ck, "X-PXD: 1"],
        &net.replace("192.0.2.1\",\"dns", "198.51.100.1\",\"dns"),
    );
    assert!(st == 400 && b.contains("gateway"), "{st} {b}");
    let (st, _, b) = req(
        &s,
        "PUT",
        "/api/v1/settings/network",
        &[&ck, "X-PXD: 1"],
        net,
    );
    assert!(
        st == 200 && b.contains(r#""next":{"#) && b.contains("renamed"),
        "{b}"
    );
    assert_eq!(
        req(&s, "POST", "/api/v1/system/reboot", &[&ck, "X-PXD: 1"], "").0,
        202
    );
    let (_, _, b) = req(&s, "GET", "/api/v1/settings/network", &[&ck], "");
    assert!(
        b.contains(r#""trying":{"#) && b.contains(r#""next":null"#),
        "{b}"
    );
    let (_, _, b) = req(&s, "GET", "/api/v1/system", &[&ck], "");
    assert!(b.contains(r#""hostname":"renamed""#) && b.contains("network_trial_left_s\":"));
    assert!(b.contains(r#""model":"8x1""#) && b.contains(r#""switching_refused":null"#));
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/settings/network/confirm",
            &[&ck, "X-PXD: 1"],
            ""
        )
        .0,
        200
    );
    let (_, _, b) = req(&s, "GET", "/api/v1/settings/network", &[&ck], "");
    assert!(
        b.contains(r#""trying":null"#) && b.contains(r#""saved":{"address":"192.0.2.50/24""#),
        "{b}"
    );
    assert!(
        std::fs::read_to_string(s.data.join("network.conf"))
            .unwrap()
            .contains("DHCP=no\nADDRESS=192.0.2.50/24\n")
    );

    // The serial console: admin only; off until set; password mode needs a password.
    assert_eq!(
        req(&s, "GET", "/api/v1/settings/console", &[&bob], "").0,
        403
    );
    let (st, _, b) = req(&s, "GET", "/api/v1/settings/console", &[&ck], "");
    assert!(
        st == 200 && b.contains(r#""mode":"off""#) && b.contains(r#""password_set":false"#),
        "{b}"
    );
    let put = |body: &str| {
        req(
            &s,
            "PUT",
            "/api/v1/settings/console",
            &[&ck, "X-PXD: 1"],
            body,
        )
    };
    assert_eq!(put(r#"{"mode":"password"}"#).0, 400);
    assert_eq!(put(r#"{"mode":"password","password":"short"}"#).0, 400);
    let (st, _, b) = put(r#"{"mode":"password","password":"console pw 1"}"#);
    assert!(st == 200 && b.contains(r#""password_set":true"#), "{b}");
    let conf = std::fs::read_to_string(s.data.join("console.conf")).unwrap();
    assert!(conf.starts_with("MODE=password\nHASH=$argon2id$"), "{conf}");
    let forget = |ck: &str| {
        req(
            &s,
            "DELETE",
            "/api/v1/settings/console/password",
            &[ck, "X-PXD: 1"],
            "",
        )
    };
    assert_eq!(forget(&ck).0, 409, "in use");
    assert_eq!(put(r#"{"mode":"off"}"#).0, 200);
    let (st, _, b) = forget(&ck);
    assert!(st == 200 && b.contains(r#""password_set":false"#), "{b}");
    assert_eq!(
        std::fs::read_to_string(s.data.join("console.conf")).unwrap(),
        "MODE=off\n"
    );

    // SSH: admin only; off, on for a while, keys added and removed.
    assert_eq!(req(&s, "GET", "/api/v1/settings/ssh", &[&bob], "").0, 403);
    let (st, _, b) = req(&s, "GET", "/api/v1/settings/ssh", &[&ck], "");
    assert!(
        st == 200 && b.contains(r#""enabled":true"#) && b.contains("sim-builtin"),
        "{b}"
    );
    let (st, _, b) = req(
        &s,
        "PUT",
        "/api/v1/settings/ssh",
        &[&ck, "X-PXD: 1"],
        r#"{"enabled":false}"#,
    );
    assert!(st == 200 && b.contains(r#""on":false"#), "{b}");
    let (st, _, b) = req(
        &s,
        "PUT",
        "/api/v1/settings/ssh",
        &[&ck, "X-PXD: 1"],
        r#"{"enabled":true,"minutes":60}"#,
    );
    assert!(
        st == 200 && b.contains(r#""enabled":false"#) && b.contains(r#""on":true"#),
        "{b}"
    );
    assert_eq!(
        req(
            &s,
            "PUT",
            "/api/v1/settings/ssh",
            &[&ck, "X-PXD: 1"],
            r#"{"enabled":true,"minutes":0}"#
        )
        .0,
        400
    );
    let key = r#"{"key":"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEunqiVC0ZSBMEhpAnMs6CqnFVlIu/MeEWCx2b7aR19H a@b"}"#;
    let (st, _, b) = req(
        &s,
        "POST",
        "/api/v1/settings/ssh/keys",
        &[&ck, "X-PXD: 1"],
        key,
    );
    assert!(
        st == 201 && b.contains("SHA256:e9H6kG6wNDqzPfJb5KVD4QvcXKp6Tgvfj03m4xmtQ3A"),
        "{b}"
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/settings/ssh/keys",
            &[&ck, "X-PXD: 1"],
            key
        )
        .0,
        400
    );
    let v: serde_json::Value = serde_json::from_str(&b).unwrap();
    let id = v["keys"][1]["id"].as_str().unwrap().to_string();
    assert_eq!(
        req(
            &s,
            "DELETE",
            &format!("/api/v1/settings/ssh/keys/{id}"),
            &[&ck, "X-PXD: 1"],
            ""
        )
        .0,
        200
    );
    let (_, _, b) = req(&s, "GET", "/api/v1/events", &[&ck], "");
    assert!(
        b.contains("SSH turned on for 60 minutes") && b.contains("SSH key removed: Ed25519 a@b"),
        "{b}"
    );

    // HTTPS certificates: JSON or one PEM bundle, checked; a certificate token can do only that.
    let pem = |f: &str| {
        std::fs::read_to_string(format!("{}/tests/data/{f}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    };
    let (st, _, b) = req(&s, "GET", "/api/v1/settings/tls", &[&ck], "");
    assert!(
        st == 200 && b.contains(r#""self_signed":true"#) && b.contains("passkeys"),
        "{b}"
    );
    let json =
        serde_json::json!({ "certificate": pem("p384-cert.pem"), "key": pem("p384-key.pem") })
            .to_string();
    let (st, _, b) = req(
        &s,
        "PUT",
        "/api/v1/settings/tls",
        &[&ck, "X-PXD: 1", "Content-Type: application/json"],
        &json,
    );
    assert!(st == 200 && b.contains("ECDSA P-384"), "{b}");
    let wrong =
        serde_json::json!({ "certificate": pem("p384-cert.pem"), "key": pem("sec1-key.pem") })
            .to_string();
    let (st, _, b) = req(
        &s,
        "PUT",
        "/api/v1/settings/tls",
        &[&ck, "X-PXD: 1", "Content-Type: application/json"],
        &wrong,
    );
    assert!(st == 400 && b.contains("isn't the certificate's"), "{b}");
    let (st, _, b) = req(
        &s,
        "POST",
        "/api/v1/tokens",
        &[&ck, "X-PXD: 1"],
        r#"{"name":"acme","role":"certificate","outlets":null}"#,
    );
    assert_eq!(st, 201, "{b}");
    let acme = format!(
        "Authorization: Bearer {}",
        serde_json::from_str::<serde_json::Value>(&b).unwrap()["secret"]
            .as_str()
            .unwrap()
    );
    let bundle = pem("rsa-key.pem") + &pem("rsa-cert.pem");
    let (st, _, b) = req(&s, "PUT", "/api/v1/settings/tls", &[&acme], &bundle);
    assert!(
        st == 200 && b.contains("RSA 2048") && b.contains("slower"),
        "{b}"
    );
    assert_eq!(req(&s, "GET", "/api/v1/outlets", &[&acme], "").0, 403);
    assert_eq!(
        req(&s, "POST", "/api/v1/settings/tls/previous", &[&acme], "").0,
        403
    );
    let (st, _, b) = req(
        &s,
        "POST",
        "/api/v1/settings/tls/previous",
        &[&ck, "X-PXD: 1"],
        "",
    );
    assert!(st == 200 && b.contains(r#""key":"ECDSA P-384""#), "{b}");
    assert_eq!(
        req(
            &s,
            "PUT",
            "/api/v1/settings/tls",
            &[&bob, "X-PXD: 1"],
            &bundle
        )
        .0,
        403
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/users",
            &[&ck, "X-PXD: 1"],
            r#"{"name":"c","role":"certificate","outlets":null,"password":"password123"}"#
        )
        .0,
        400,
        "the certificate role is for tokens"
    );

    // Two-step sign-in with an authenticator app: the password then gives a ticket, not a session.
    let (st, _, b) = req(&s, "GET", "/api/v1/auth/mfa", &[&ck], "");
    assert!(st == 200 && b.contains("passkeys need HTTPS"), "{b}");
    let pw = r#"{"password":"correct horse"}"#;
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/auth/mfa/totp",
            &[&ck, "X-PXD: 1"],
            r#"{"password":"wrong one"}"#
        )
        .0,
        403
    );
    let (st, _, b) = req(&s, "POST", "/api/v1/auth/mfa/totp", &[&ck, "X-PXD: 1"], pw);
    assert_eq!(st, 200, "{b}");
    let v: serde_json::Value = serde_json::from_str(&b).unwrap();
    let key = base32_decode(v["secret"].as_str().unwrap());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let code = |t: u64| format!("{:06}", pxd::mfa::hotp(&key, t / 30));
    let (st, _, b) = req(
        &s,
        "POST",
        "/api/v1/auth/mfa/totp/confirm",
        &[&ck, "X-PXD: 1"],
        &format!(r#"{{"code":"{}"}}"#, code(now)),
    );
    assert!(
        st == 200 && b.matches('-').count() == 10,
        "ten recovery codes: {b}"
    );
    let recovery: Vec<String> =
        serde_json::from_str::<serde_json::Value>(&b).unwrap()["recovery_codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap().to_string())
            .collect();
    let (st, head, b) = req(&s, "POST", "/api/v1/auth/login", &["X-PXD: 1"], login);
    assert!(
        st == 200 && b.contains("second_step") && !head.contains("Set-Cookie"),
        "{b}"
    );
    let ticket = serde_json::from_str::<serde_json::Value>(&b).unwrap()["second_step"]["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    let (st, _, _) = req(
        &s,
        "POST",
        "/api/v1/auth/login/code",
        &["X-PXD: 1"],
        &format!(r#"{{"ticket":"{ticket}","code":"000000x"}}"#),
    );
    assert_eq!(st, 401);
    let (st, head, b) = req(
        &s,
        "POST",
        "/api/v1/auth/login/code",
        &["X-PXD: 1"],
        &format!(r#"{{"ticket":"{ticket}","code":"{}"}}"#, recovery[0]),
    );
    assert!(st == 200 && b.contains(r#""recovery_left":9"#), "{b}");
    let ck2 = cookie_of(&head);
    assert_eq!(req(&s, "GET", "/api/v1/system", &[&ck2], "").0, 200);
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/auth/login/code",
            &["X-PXD: 1"],
            &format!(r#"{{"ticket":"{ticket}","code":"{}"}}"#, recovery[1])
        )
        .0,
        410,
        "the ticket is used"
    );
    let (_, _, b) = req(&s, "GET", "/api/v1/users", &[&ck], "");
    assert!(
        b.contains(r#""mfa":["totp"]"#) && !b.contains("recovery"),
        "{b}"
    );
    let (_, _, b) = req(&s, "GET", "/api/v1/events", &[&ck], "");
    assert!(b.contains("with a recovery code (9 left)"), "{b}");
    // Your own reset needs your password; an admin can't do it for themselves.
    assert_eq!(
        req(
            &s,
            "DELETE",
            "/api/v1/users/admin/mfa",
            &[&ck, "X-PXD: 1"],
            ""
        )
        .0,
        400
    );
    assert_eq!(
        req(
            &s,
            "DELETE",
            "/api/v1/auth/mfa/totp",
            &[&ck, "X-PXD: 1"],
            pw
        )
        .0,
        200
    );
    let (st, _, b) = req(&s, "POST", "/api/v1/auth/login", &["X-PXD: 1"], login);
    assert!(st == 200 && !b.contains("second_step"), "{b}");

    // The API describes itself, to anyone signed in (not without).
    let (st, _, b) = req(&s, "GET", "/api/v1/docs", &[&bob], "");
    assert!(
        st == 200 && b.contains("/outlets/{n}/actions") && b.contains("\"no_try\""),
        "{st}"
    );
    let (st, _, b) = req(&s, "GET", "/api/v1/openapi.json", &[&ck], "");
    assert!(st == 200 && b.contains("\"openapi\":\"3.1.0\""), "{st}");
    assert_eq!(req(&s, "GET", "/api/v1/docs", &[], "").0, 401);

    // Logout ends the session; repeated failures lock the address out.
    assert_eq!(
        req(&s, "POST", "/api/v1/auth/logout", &[&bob, "X-PXD: 1"], "").0,
        200
    );
    assert_eq!(req(&s, "GET", "/api/v1/system", &[&bob], "").0, 401);
    for _ in 0..5 {
        assert_eq!(
            req(
                &s,
                "POST",
                "/api/v1/auth/login",
                &["X-PXD: 1"],
                r#"{"username":"admin","password":"wrong pass"}"#
            )
            .0,
            401
        );
    }
    assert_eq!(
        req(&s, "POST", "/api/v1/auth/login", &["X-PXD: 1"], login).0,
        429
    );
}

fn base32_decode(s: &str) -> Vec<u8> {
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'2'..=b'7' => c - b'2' + 26,
            _ => continue,
        };
        acc = (acc << 5) | u32::from(v);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// GET /sensors until `ok` holds (up to 10 s).
fn sensors_until(s: &Srv, ck: &str, ok: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
    for _ in 0..100 {
        let (st, _, b) = req(s, "GET", "/api/v1/sensors", &[ck], "");
        assert_eq!(st, 200, "{b}");
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        if ok(&v) {
            return v;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("sensors never got there");
}

#[test]
fn critical_outlets_are_only_cycled() {
    let s = start();
    let login = r#"{"username":"admin","password":"correct horse"}"#;
    let (st, head, _) = req(&s, "POST", "/api/v1/setup", &["X-PXD: 1"], login);
    assert_eq!(st, 200);
    let ck = cookie_of(&head);
    let h = [ck.as_str(), "X-PXD: 1"];
    // Outlets 1-3 are on in the simulation. Outlet 3 can't be made critical with startup off.
    let patch = |body: &str| req(&s, "PATCH", "/api/v1/outlets/3", &h, body);
    let (st, _, b) = patch(r#"{"critical":true,"startup":"off"}"#);
    assert_eq!(st, 400, "{b}");
    let (st, _, b) = patch(r#"{"name":"Network","critical":true,"cycle_delay_s":1}"#);
    assert_eq!(st, 200, "{b}");
    assert!(b.contains(r#""critical":true"#), "{b}");
    let (_, _, b) = req(&s, "GET", "/api/v1/outlets/3", &[&ck], "");
    assert!(b.contains(r#""critical":true"#), "{b}");

    let off = r#"{"action":"off"}"#;
    let (st, _, b) = req(&s, "POST", "/api/v1/outlets/3/actions", &h, off);
    assert_eq!(st, 409, "{b}");
    assert!(b.contains("outlet 3 (Network) is critical"), "{b}");
    let (st, _, b) = req(
        &s,
        "POST",
        "/api/v1/outlets/actions",
        &h,
        r#"{"outlets":[2,3],"action":"off"}"#,
    );
    assert_eq!(
        (st, b.as_str()),
        (202, r#"{"accepted":true,"left_on":[3]}"#)
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!([1, 2].map(|k| s.sim.control(0x20, k)), [0x20, 0x11]);

    let (st, _, _) = req(
        &s,
        "POST",
        "/api/v1/outlets/3/actions",
        &h,
        r#"{"action":"cycle"}"#,
    );
    assert_eq!(st, 202);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.sim.control(0x20, 2), 0x20, "off while cycling");
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(s.sim.control(0x20, 2), 0x11, "on again");

    // An admin can clear it; then it switches off like any other.
    let (st, _, b) = patch(r#"{"critical":false}"#);
    assert_eq!(st, 200, "{b}");
    std::thread::sleep(Duration::from_millis(2100)); // the 2 s between switches of one outlet
    let (st, _, _) = req(&s, "POST", "/api/v1/outlets/3/actions", &h, off);
    assert_eq!(st, 202);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.sim.control(0x20, 2), 0x20);
    let (_, _, b) = req(&s, "GET", "/api/v1/events?since=0", &[&ck], "");
    for m in [
        "outlet 3 made critical: only cycled, never switched off",
        "off refused: outlet 3 (Network) is critical",
        "outlet 3 (Network) left on: critical",
        "outlet 3 no longer critical: it can be switched off",
    ] {
        assert!(b.contains(m), "{m}: {b}");
    }
}

#[test]
fn sensors_end_to_end() {
    let s = start();
    let (_, head, _) = req(
        &s,
        "POST",
        "/api/v1/setup",
        &["X-PXD: 1"],
        r#"{"username":"admin","password":"correct horse"}"#,
    );
    let ck = cookie_of(&head);
    let ck = ck.as_str();
    let w = [ck, "X-PXD: 1"];
    // The desk's 5 chips: 8 sensors, added with stock's names and numbers, read on the next scan.
    let v = sensors_until(&s, ck, |v| {
        v["sensors"].as_array().unwrap().len() == 8
            && v["sensors"]
                .as_array()
                .unwrap()
                .iter()
                .all(|x| x["status"] == "normal")
    });
    assert_eq!(v["bus"]["devices"], 5);
    let ds18 = "28-0316a2795cff-temperature";
    let x = &v["sensors"][7];
    assert_eq!(
        (x["id"].as_str(), x["number"].as_u64()),
        (Some(ds18), Some(8))
    );
    assert_eq!(x["name"], "Temperature 28-0316a2795cff");
    assert_eq!(x["thresholds"]["upper_critical"], 60.0);
    assert!(
        std::fs::read_to_string(s.data.join("config.json"))
            .unwrap()
            .contains(ds18),
        "saved"
    );

    // Settings: a name, number 1 (swapped with the sensor that had it), a threshold off.
    let (st, _, b) = req(
        &s,
        "PATCH",
        &format!("/api/v1/sensors/{ds18}"),
        &w,
        r#"{"name":"Rack inlet","number":1,"location":{"x":"Rack 3"},"thresholds":{"upper_warning":null,"hysteresis":2}}"#,
    );
    assert_eq!(st, 200, "{b}");
    let x: serde_json::Value = serde_json::from_str(&b).unwrap();
    assert_eq!(
        (x["number"].as_u64(), x["name"].as_str()),
        (Some(1), Some("Rack inlet"))
    );
    assert_eq!(
        (
            x["thresholds"]["upper_warning"].is_null(),
            x["thresholds"]["hysteresis"].as_f64()
        ),
        (true, Some(2.0))
    );
    assert_eq!(x["location"]["x"], "Rack 3");
    let (_, _, b) = req(
        &s,
        "GET",
        "/api/v1/sensors/12-0000001a2b3c-contact1",
        &[ck],
        "",
    );
    assert!(b.contains(r#""number":8"#), "swapped: {b}");
    for (body, why) in [
        (
            r#"{"thresholds":{"lower_warning":70}}"#,
            "above upper critical",
        ),
        (r#"{"contact":{"normal":"closed"}}"#, "not a contact"),
        (r#"{"name":""}"#, "empty name"),
        (r#"{"number":0}"#, "no sensor 0"),
        (r#"{"nmae":"typo"}"#, "unknown field"),
    ] {
        assert_eq!(
            req(&s, "PATCH", &format!("/api/v1/sensors/{ds18}"), &w, body).0,
            400,
            "{why}"
        );
    }
    let (st, _, b) = req(
        &s,
        "PATCH",
        "/api/v1/sensors/12-0000001a2b3c-contact2",
        &w,
        r#"{"contact":{"type":"water","normal":"closed"}}"#,
    );
    assert_eq!(st, 200, "{b}");
    // Open is now the alarm.
    sensors_until(&s, ck, |v| {
        v["sensors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == "12-0000001a2b3c-contact2" && x["status"] == "alarm")
    });
    assert_eq!(req(&s, "PATCH", "/api/v1/sensors/nope", &w, "{}").0, 404);

    // Connected: can't be forgotten. Unplugged: lost after 3 scans, then forgotten.
    assert_eq!(
        req(&s, "DELETE", &format!("/api/v1/sensors/{ds18}"), &w, "").0,
        409
    );
    s.wire.0.lock().unwrap().chip("28-0316a2795cff").present = false;
    sensors_until(&s, ck, |v| {
        v["sensors"][0]["connected"] == false && v["sensors"][0]["status"] == "unavailable"
    });
    let (st, _, b) = req(&s, "DELETE", &format!("/api/v1/sensors/{ds18}"), &w, "");
    assert_eq!(st, 200, "{b}");
    let v = sensors_until(&s, ck, |_| true);
    assert_eq!(v["sensors"].as_array().unwrap().len(), 7);
    let (_, _, b) = req(&s, "GET", "/api/v1/events", &[ck], "");
    for e in [
        "new sensor 8, \\\"Temperature 28-0316a2795cff\\\"",
        "lost",
        "forgotten",
        "alarm (contact open)",
    ] {
        assert!(b.contains(e), "{e}: {b}");
    }
    // Plugged in again: a new sensor, with the lowest number free.
    s.wire.0.lock().unwrap().chip("28-0316a2795cff").present = true;
    let v = sensors_until(&s, ck, |v| v["sensors"].as_array().unwrap().len() == 8);
    assert_eq!(v["sensors"][0]["name"], "Temperature 28-0316a2795cff");

    // The altitude.
    assert_eq!(
        req(&s, "PATCH", "/api/v1/settings", &w, r#"{"altitude_m":305}"#).0,
        200
    );
    assert_eq!(
        req(
            &s,
            "PATCH",
            "/api/v1/settings",
            &w,
            r#"{"altitude_m":20000}"#
        )
        .0,
        400
    );
    assert_eq!(sensors_until(&s, ck, |_| true)["altitude_m"], 305.0);

    // A viewer reads sensors, can't change them.
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/users",
            &w,
            r#"{"name":"vic","role":"operator","outlets":[1],"password":"password123"}"#
        )
        .0,
        201
    );
    let (_, h, _) = req(
        &s,
        "POST",
        "/api/v1/auth/login",
        &["X-PXD: 1"],
        r#"{"username":"vic","password":"password123"}"#,
    );
    let vic = cookie_of(&h);
    assert_eq!(req(&s, "GET", "/api/v1/sensors", &[&vic], "").0, 200);
    assert_eq!(
        req(
            &s,
            "PATCH",
            &format!("/api/v1/sensors/{ds18}"),
            &[&vic, "X-PXD: 1"],
            r#"{"name":"x"}"#
        )
        .0,
        403
    );
    // null gives a user every outlet (it used to be ignored).
    let (st, _, b) = req(&s, "PATCH", "/api/v1/users/vic", &w, r#"{"outlets":null}"#);
    assert_eq!(st, 200, "{b}");
    let (_, _, b) = req(&s, "GET", "/api/v1/users", &[ck], "");
    assert!(
        b.contains(r#""name":"vic","role":"operator","outlets":null"#),
        "{b}"
    );
}

#[test]
fn backup_and_restore() {
    let s = start();
    let (_, head, _) = req(
        &s,
        "POST",
        "/api/v1/setup",
        &["X-PXD: 1"],
        r#"{"username":"admin","password":"correct horse"}"#,
    );
    let ck = cookie_of(&head);
    let w = [ck.as_str(), "X-PXD: 1"];
    let json = |b: &str| serde_json::from_str::<serde_json::Value>(b).unwrap();
    // Outlet 2's saved name (the live state takes it on the next poll).
    let outlet2 = |ck: &str| {
        json(&req(&s, "GET", "/api/v1/settings", &[ck], "").2)["outlets"][1]["name"].clone()
    };
    assert_eq!(
        req(
            &s,
            "PATCH",
            "/api/v1/outlets/2",
            &w,
            r#"{"name":"Monitors"}"#
        )
        .0,
        200
    );
    assert_eq!(
        req(
            &s,
            "PATCH",
            "/api/v1/settings/mqtt",
            &w,
            r#"{"password":"mq-secret"}"#
        )
        .0,
        200
    );
    let (st, _, _) = req(
        &s,
        "POST",
        "/api/v1/users",
        &w,
        r#"{"name":"viewer1","role":"viewer","password":"viewer pass"}"#,
    );
    assert_eq!(st, 201);
    assert_eq!(
        req(
            &s,
            "PUT",
            "/api/v1/settings/console",
            &w,
            r#"{"mode":"password","password":"console pw 1"}"#
        )
        .0,
        200
    );

    // Settings only: readable, nothing secret in it.
    let (st, head, plain) = req(&s, "POST", "/api/v1/backup", &w, "");
    assert_eq!(st, 200);
    assert!(
        head.contains("Content-Disposition: attachment; filename=\"neopdu-pdu-"),
        "{head}"
    );
    for secret in ["mq-secret", "$argon2", "PRIVATE KEY", "secrets"] {
        assert!(
            !plain.contains(secret),
            "{secret} in a settings-only backup"
        );
    }
    let pb = json(&plain);
    assert_eq!(pb["format"], "neopdu-backup");
    assert_eq!(pb["ssh"]["console"], "password");
    assert_eq!(pb["settings"]["outlets"][1]["name"], "Monitors");
    // With a passphrase: sealed, still nothing readable.
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/backup",
            &w,
            r#"{"passphrase":"short"}"#
        )
        .0,
        400
    );
    let (st, _, sealed) = req(
        &s,
        "POST",
        "/api/v1/backup",
        &w,
        r#"{"passphrase":"backup phrase 1"}"#,
    );
    assert_eq!(st, 200);
    for secret in ["mq-secret", "$argon2", "PRIVATE KEY", "viewer1"] {
        assert!(
            !sealed.contains(secret),
            "{secret} readable in a sealed backup"
        );
    }
    let sb = json(&sealed);
    assert_eq!(sb["secrets"]["kdf"], "argon2id");

    // Things change after the backup.
    assert_eq!(
        req(&s, "PATCH", "/api/v1/outlets/2", &w, r#"{"name":"Other"}"#).0,
        200
    );
    assert_eq!(
        req(
            &s,
            "PATCH",
            "/api/v1/settings/mqtt",
            &w,
            r#"{"password":"changed"}"#
        )
        .0,
        200
    );
    assert_eq!(req(&s, "DELETE", "/api/v1/users/viewer1", &w, "").0, 200);
    let console_hash = || {
        let t = std::fs::read_to_string(s.data.join("console.conf")).unwrap();
        t.lines()
            .find_map(|l| l.strip_prefix("HASH=").map(str::to_string))
    };
    let first_hash = console_hash().unwrap();
    assert_eq!(
        req(
            &s,
            "PUT",
            "/api/v1/settings/console",
            &w,
            r#"{"mode":"open","password":"console pw 2"}"#
        )
        .0,
        200
    );

    let restore = |b: &serde_json::Value, extra: &str| {
        let body = format!(r#"{{"backup":{b}{extra}}}"#);
        let (st, _, out) = req(&s, "POST", "/api/v1/backup/restore", &w, &body);
        (st, json(&out))
    };
    // A preview changes nothing.
    let (st, v) = restore(&pb, "");
    assert_eq!(st, 200, "{v}");
    assert_eq!(v["applied"], false);
    assert_eq!(v["parts"], serde_json::json!(["settings", "ssh"]));
    assert!(
        v["changes"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(
                "outlet 2.name: \"Other\" -> \"Monitors\""
            )),
        "{v}"
    );
    assert_eq!(outlet2(&ck), "Other");
    // Sealed without its passphrase: the settings only, and a warning.
    let (_, v) = restore(&sb, "");
    assert_eq!(
        v["available"],
        serde_json::json!(["settings", "network", "ssh"])
    );
    assert!(
        v["warnings"][0].as_str().unwrap().contains("passphrase"),
        "{v}"
    );
    let (st, v) = restore(&sb, r#","parts":["accounts"]"#);
    assert_eq!(st, 400, "{v}");
    let (st, v) = restore(&sb, r#","passphrase":"backup phrase 2""#);
    assert_eq!(st, 400);
    assert!(
        v["error"].as_str().unwrap().contains("wrong passphrase"),
        "{v}"
    );
    // Unknown parts, other PDUs and other files are refused.
    assert_eq!(restore(&sb, r#","parts":["everything"]"#).0, 400);
    let mut other = pb.clone();
    other["outlets"] = 20.into();
    assert!(
        restore(&other, "").1["error"]
            .as_str()
            .unwrap()
            .contains("20 outlets")
    );
    let (st, v) = restore(&serde_json::json!({"hello": 1}), "");
    assert_eq!(
        (st, v["error"].as_str().unwrap()),
        (400, "that isn't a NeoPDU backup")
    );
    let mut bad = pb.clone();
    bad["settings"]["cycle_delay_s"] = 0.into();
    assert!(
        restore(&bad, "").1["error"]
            .as_str()
            .unwrap()
            .contains("cycle delay")
    );

    // The whole sealed backup: settings, accounts, certificate, MQTT password.
    let (st, v) = restore(&sb, r#","passphrase":"backup phrase 1","apply":true"#);
    assert_eq!(st, 200, "{v}");
    assert_eq!(
        v["parts"],
        serde_json::json!(["settings", "ssh", "accounts", "certificate", "passwords"])
    );
    assert_eq!(
        (v["applied"].clone(), v["signed_out"].clone()),
        (true.into(), true.into())
    );
    assert_eq!(
        std::fs::read_to_string(s.data.join("mqtt-password")).unwrap(),
        "mq-secret"
    );
    // The console: its mode and the backup's password.
    assert!(
        std::fs::read_to_string(s.data.join("console.conf"))
            .unwrap()
            .starts_with("MODE=password\n")
    );
    assert_eq!(console_hash().as_deref(), Some(first_hash.as_str()));
    assert!(px_console::verify(&first_hash, "console pw 1"));
    // Everyone was signed out; the backup's accounts sign in.
    assert_eq!(
        req(&s, "GET", "/api/v1/outlets/2", &[ck.as_str()], "").0,
        401
    );
    let (st, head, _) = req(
        &s,
        "POST",
        "/api/v1/auth/login",
        &["X-PXD: 1"],
        r#"{"username":"viewer1","password":"viewer pass"}"#,
    );
    assert_eq!(st, 200, "viewer1 is back");
    let viewer = cookie_of(&head);
    assert_eq!(outlet2(&viewer), "Monitors");
    // A viewer can't make or restore backups.
    let vw = [viewer.as_str(), "X-PXD: 1"];
    assert_eq!(req(&s, "POST", "/api/v1/backup", &vw, "").0, 403);
    assert_eq!(req(&s, "POST", "/api/v1/backup/restore", &vw, "{}").0, 403);
    // Nor ask what admin-only paths exist: a made-up one is 403 for a viewer too.
    assert_eq!(req(&s, "POST", "/api/v1/firmware/undo", &vw, "").0, 403);
    let events = json(&req(&s, "GET", "/api/v1/events", &[viewer.as_str()], "").2);
    assert!(
        events.as_array().unwrap().iter().any(|e| e["msg"]
            .as_str()
            .unwrap()
            .starts_with("backup of pdu from ")),
        "{events}"
    );
}

#[test]
fn events_to_syslog() {
    let s = start();
    let (_, head, _) = req(
        &s,
        "POST",
        "/api/v1/setup",
        &["X-PXD: 1"],
        r#"{"username":"admin","password":"correct horse"}"#,
    );
    let ck = cookie_of(&head);
    let w = [ck.as_str(), "X-PXD: 1"];
    let json = |b: &str| serde_json::from_str::<serde_json::Value>(b).unwrap();
    let u = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    u.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let port = u.local_addr().unwrap().port();
    // Bad settings are refused; a test before saving works.
    assert_eq!(
        req(
            &s,
            "PATCH",
            "/api/v1/settings/syslog",
            &w,
            r#"{"host":"bad host"}"#
        )
        .0,
        400
    );
    assert_eq!(
        req(&s, "PATCH", "/api/v1/settings/syslog", &w, r#"{"nope":1}"#).0,
        400
    );
    let try_it = format!(r#"{{"host":"127.0.0.1","port":{port}}}"#);
    assert_eq!(
        req(&s, "POST", "/api/v1/settings/syslog/test", &w, &try_it).0,
        200
    );
    let mut b = [0u8; 2048];
    let n = u.recv(&mut b).unwrap();
    assert!(String::from_utf8_lossy(&b[..n]).contains("NeoPDU syslog test"));
    assert_eq!(
        json(&req(&s, "GET", "/api/v1/settings/syslog", &[ck.as_str()], "").2)["enabled"],
        false,
        "a test saves nothing"
    );
    // On: switch events only. A settings change isn't sent; a switch is.
    let on = format!(r#"{{"enabled":true,"host":"127.0.0.1","port":{port},"kinds":["switch"]}}"#);
    let (st, _, v) = req(&s, "PATCH", "/api/v1/settings/syslog", &w, &on);
    assert_eq!(st, 200, "{v}");
    assert_eq!(
        req(&s, "PATCH", "/api/v1/outlets/5", &w, r#"{"name":"Lamp"}"#).0,
        200
    );
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/outlets/5/actions",
            &w,
            r#"{"action":"on"}"#
        )
        .0,
        202
    );
    let n = u.recv(&mut b).unwrap();
    let line = String::from_utf8_lossy(&b[..n]).to_string();
    assert!(line.contains(" neopdu - switch - "), "{line}");
    assert!(line.contains("outlet 5: "), "{line}");
    let st =
        json(&req(&s, "GET", "/api/v1/settings/syslog", &[ck.as_str()], "").2)["status"].clone();
    assert_eq!(st["state"], "ok", "{st}");
    // Email: checked, and the password is never shown.
    let (st, _, v) = req(
        &s,
        "PATCH",
        "/api/v1/settings/email",
        &w,
        r#"{"enabled":true,"server":"smtp.example.org","from":"pdu@example.org","to":["me@example.org"],"username":"pdu","password":"app pw"}"#,
    );
    assert_eq!(st, 200, "{v}");
    let v = json(&v);
    assert_eq!(
        (v["password_set"].clone(), v.get("password")),
        (true.into(), None)
    );
    assert_eq!(
        std::fs::read_to_string(s.data.join("smtp-password")).unwrap(),
        "app pw"
    );
    assert_eq!(
        req(
            &s,
            "PATCH",
            "/api/v1/settings/email",
            &w,
            r#"{"to":["not an address"]}"#
        )
        .0,
        400
    );
    assert_eq!(
        req(
            &s,
            "PATCH",
            "/api/v1/settings/email",
            &w,
            r#"{"security":"none"}"#
        )
        .0,
        400,
        "no password over plain SMTP"
    );
}

/// A pxd for this CPU, as far as the update checks go: an ELF header and a build mark.
fn fake_pxd(commit: &str) -> Vec<u8> {
    let mut b = vec![0u8; 64];
    b[..4].copy_from_slice(b"\x7fELF");
    b[4] = 2; // 64-bit
    b[5] = 1; // little-endian
    b[18..20].copy_from_slice(&62u16.to_le_bytes()); // x86-64
    b.extend_from_slice(format!("NEOPDU-BUILD|0.9.0|{commit}|1796651072|0|END").as_bytes());
    b.extend_from_slice(&[0x5a; 300_000]);
    b
}

#[test]
#[cfg(target_arch = "x86_64")]
fn firmware_update_on_trial() {
    let _one = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
    let s = start();
    let (_, head, _) = req(
        &s,
        "POST",
        "/api/v1/setup",
        &["X-PXD: 1"],
        r#"{"username":"admin","password":"correct horse"}"#,
    );
    let ck = cookie_of(&head);
    let w = [ck.as_str(), "X-PXD: 1"];
    let json = |b: &str| serde_json::from_str::<serde_json::Value>(b).unwrap();
    let status = || json(&req(&s, "GET", "/api/v1/firmware", &[&ck], "").2);
    let until = |ok: &dyn Fn(&serde_json::Value) -> bool| {
        for _ in 0..100 {
            let v = status();
            if ok(&v) {
                return v;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("firmware status never got there: {}", status());
    };
    let events = || req(&s, "GET", "/api/v1/events", &[&ck], "").2;
    let www = vec![
        ("index.html".to_string(), b"<html>new".to_vec()),
        ("assets/app-1.js.gz".to_string(), vec![0x1f, 0x8b, 8, 0]),
    ];
    let update = |commit: &str| pxd::update::make(&fake_pxd(commit), &www, None, None).unwrap();

    let v = status();
    assert_eq!(v["running_from"], "system_image");
    assert_eq!(
        (v["possible"].as_bool(), v["update"].is_null()),
        (Some(true), true)
    );
    // Not an update; a damaged one.
    let (st, _, b) = req(&s, "POST", "/api/v1/firmware/upload", &w, "hello");
    assert_eq!(st, 400, "{b}");
    assert!(b.contains("isn't a NeoPDU update"), "{b}");
    let mut bad = update("abcdef1234");
    let n = bad.len();
    bad[n - 1] ^= 1;
    let (st, _, b) = req_bytes(&s, "POST", "/api/v1/firmware/upload", &w, &bad);
    assert_eq!(st, 400, "{b}");
    // A viewer may not.
    let (st, _, b) = req_bytes(
        &s,
        "POST",
        "/api/v1/firmware/upload",
        &["X-PXD: 1"],
        &update("x"),
    );
    assert_eq!(st, 401, "{b}");
    // A route that doesn't exist is a 404 for an admin, not "admin only".
    let (st, _, b) = req(&s, "POST", "/api/v1/firmware/undo", &w, "");
    assert_eq!(st, 404, "{b}");

    // Upload, then install: unsigned needs saying so.
    let (st, _, b) = req_bytes(
        &s,
        "POST",
        "/api/v1/firmware/upload",
        &w,
        &update("abcdef1234"),
    );
    assert_eq!(st, 200, "{b}");
    let v = json(&b);
    assert_eq!(v["staged"]["build"]["commit"], "abcdef1234");
    assert!(v["warnings"].to_string().contains("isn't signed"), "{v}");
    assert_eq!(req(&s, "POST", "/api/v1/firmware/install", &w, "").0, 409);
    let (st, _, b) = req(
        &s,
        "POST",
        "/api/v1/firmware/install",
        &w,
        r#"{"allow_unsigned":true}"#,
    );
    assert_eq!(st, 202, "{b}");
    let v = until(&|v| v["running_from"] == "trial" && v["phase"] == "idle");
    assert_eq!(v["trial"]["build"]["commit"], "abcdef1234");
    assert!(v["trial"]["left_s"].as_u64().unwrap() > 590, "{v}");
    assert!(v["staged"].is_null());
    let sys = json(&req(&s, "GET", "/api/v1/system", &[&ck], "").2);
    assert!(sys["firmware_trial_left_s"].as_u64().is_some(), "{sys}");
    let e = events();
    assert!(e.contains("installed: restarting into it on trial"), "{e}");
    assert!(e.contains("started on trial"), "{e}");
    // Nothing else while one is on trial.
    let (st, _, b) = req_bytes(
        &s,
        "POST",
        "/api/v1/firmware/upload",
        &w,
        &update("abcdef9999"),
    );
    assert_eq!(st, 400);
    assert!(b.contains("on trial first"), "{b}");

    // Keep: written to the flash.
    assert_eq!(req(&s, "POST", "/api/v1/firmware/keep", &w, "").0, 202);
    let v = until(&|v| v["running_from"] == "update" && v["phase"] == "idle");
    assert_eq!(v["update"]["build"]["commit"], "abcdef1234");
    assert_eq!(v["update"]["by"], "admin");
    let flash = s.data.join("sim-flash-pxd");
    assert_eq!(
        std::fs::read(flash.join("www/index.html")).unwrap(),
        b"<html>new"
    );
    assert_eq!(
        std::fs::read(flash.join("pxd")).unwrap(),
        fake_pxd("abcdef1234")
    );
    assert!(events().contains("kept (written to the flash)"));

    // Another, undone on trial: the kept one stays.
    let (st, _, b) = req_bytes(
        &s,
        "POST",
        "/api/v1/firmware/upload",
        &w,
        &update("abcdef5678"),
    );
    assert_eq!(st, 200, "{b}");
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/firmware/install",
            &w,
            r#"{"allow_unsigned":true}"#
        )
        .0,
        202
    );
    until(&|v| v["phase"] == "idle" && v["trial"]["build"]["commit"] == "abcdef5678");
    let (st, _, b) = req(&s, "POST", "/api/v1/firmware/revert", &w, "");
    assert_eq!(st, 202, "{b}");
    assert_eq!(json(&b)["restarting"], true);
    let v = until(&|v| v["running_from"] == "update" && v["phase"] == "idle");
    assert_eq!(v["update"]["build"]["commit"], "abcdef1234");
    assert_eq!(v["undone"]["build"]["commit"], "abcdef5678");
    assert_eq!(v["undone"]["why"], "undone by admin");
    assert!(events().contains("update to NeoPDU 0.9.0 (abcdef5678) undone: undone by admin"));

    // Not kept within 10 minutes (its clock moved back 10 minutes): undone by itself.
    let (st, _, b) = req_bytes(
        &s,
        "POST",
        "/api/v1/firmware/upload",
        &w,
        &update("abcdef4242"),
    );
    assert_eq!(st, 200, "{b}");
    assert_eq!(
        req(
            &s,
            "POST",
            "/api/v1/firmware/install",
            &w,
            r#"{"allow_unsigned":true}"#
        )
        .0,
        202
    );
    until(&|v| v["phase"] == "idle" && v["trial"]["build"]["commit"] == "abcdef4242");
    std::fs::write(s.data.join("sim-tmp/pxd-update/since"), "0").unwrap();
    let v = until(&|v| v["running_from"] == "update" && v["phase"] == "idle");
    assert_eq!(v["undone"]["build"]["commit"], "abcdef4242");
    assert_eq!(v["undone"]["why"], "it wasn't kept within 10 minutes");
    assert_eq!(v["update"]["build"]["commit"], "abcdef1234");

    // Remove the kept one: back to the system image's version.
    let (st, _, b) = req(&s, "POST", "/api/v1/firmware/revert", &w, "");
    assert_eq!(st, 202, "{b}");
    let v = status();
    assert_eq!(
        (v["running_from"].as_str(), v["update"].is_null()),
        (Some("system_image"), true)
    );
    assert!(!flash.join("pxd").exists());
    assert_eq!(req(&s, "POST", "/api/v1/firmware/revert", &w, "").0, 409);
}

#[test]
#[cfg(target_arch = "x86_64")]
fn system_update_on_trial() {
    let _one = UPLOADS.lock().unwrap_or_else(|e| e.into_inner());
    use pxd::sysupdate::{COMPATIBLE, fake};
    let s = start();
    let (_, head, _) = req(
        &s,
        "POST",
        "/api/v1/setup",
        &["X-PXD: 1"],
        r#"{"username":"admin","password":"correct horse"}"#,
    );
    let ck = cookie_of(&head);
    let w = [ck.as_str(), "X-PXD: 1"];
    let json = |b: &str| serde_json::from_str::<serde_json::Value>(b).unwrap();
    let status = || json(&req(&s, "GET", "/api/v1/firmware", &[&ck], "").2);
    let until = |ok: &dyn Fn(&serde_json::Value) -> bool| {
        for _ in 0..100 {
            let v = status();
            if ok(&v) {
                return v;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("firmware status never got there: {}", status());
    };
    let events = || req(&s, "GET", "/api/v1/events", &[&ck], "").2;
    let www = vec![("index.html".to_string(), b"<html>new".to_vec())];
    let img = fake::uimage(COMPATIBLE);
    let update = |commit: &str, stamp: &str| {
        pxd::update::make(&fake_pxd(commit), &www, Some((&img, stamp)), None).unwrap()
    };
    let install = |b: &[u8]| {
        let (st, _, body) = req_bytes(&s, "POST", "/api/v1/firmware/upload", &w, b);
        assert_eq!(st, 200, "{body}");
        let (st, _, body) = req(
            &s,
            "POST",
            "/api/v1/firmware/install",
            &w,
            r#"{"allow_unsigned":true}"#,
        );
        assert_eq!(st, 202, "{body}");
    };
    let (root, marker) = (
        s.data.join("sim-root"),
        s.data.join("sim-system-trial.json"),
    );

    // Uploaded: it says it has a kernel. Another device's kernel is refused.
    let other = pxd::update::make(
        &fake_pxd("abcdef0000"),
        &www,
        Some((&fake::uimage("acme,other"), "20261209T0000Z 1111111")),
        None,
    );
    assert!(other.unwrap_err().contains("another device"));
    let (st, _, b) = req_bytes(
        &s,
        "POST",
        "/api/v1/firmware/upload",
        &w,
        &update("abcdef1234", "20261209T0000Z 2222222"),
    );
    assert_eq!(st, 200, "{b}");
    assert_eq!(json(&b)["staged"]["kernel"], "20261209T0000Z 2222222");
    assert!(json(&b)["kernel_build"].is_null());

    // Installed: on trial, kernel and all, with the marker in pxd's data.
    let (st, _, b) = req(
        &s,
        "POST",
        "/api/v1/firmware/install",
        &w,
        r#"{"allow_unsigned":true}"#,
    );
    assert_eq!(st, 202, "{b}");
    let v = until(&|v| v["running_from"] == "trial" && v["phase"] == "idle");
    assert_eq!(v["trial"]["system"], true);
    assert_eq!(v["trial"]["kernel"], "20261209T0000Z 2222222");
    assert!(marker.exists());
    assert!(events().contains("installed with its kernel: starting it on trial"));

    // Kept: the kernel written as /uImage, its stamp as the system image's; the marker gone.
    assert_eq!(req(&s, "POST", "/api/v1/firmware/keep", &w, "").0, 202);
    let v = until(&|v| v["running_from"] != "trial" && v["phase"] == "idle");
    assert_eq!(std::fs::read(root.join("uImage")).unwrap(), img);
    assert_eq!(v["system_kernel"], "20261209T0000Z 2222222");
    assert_eq!(v["kernel_build"], "20261209T0000Z 2222222");
    assert!(!marker.exists());
    assert!(!root.join("uImage.new").exists() && !root.join("uImage.old").exists());
    assert!(events().contains("kept (its program and kernel written to the flash)"));

    // The same again: it's the version running now.
    let (st, _, b) = req_bytes(
        &s,
        "POST",
        "/api/v1/firmware/upload",
        &w,
        &update("abcdef1234", "20261209T0000Z 2222222"),
    );
    assert_eq!(st, 200, "{b}");
    assert!(
        json(&b)["warnings"].to_string().contains("running now"),
        "{b}"
    );
    assert_eq!(req(&s, "DELETE", "/api/v1/firmware/staged", &w, "").0, 200);

    // Another, undone: a reset (the simulator: what the next pxd does), and the next pxd says so.
    install(&update("abcdef5678", "20261210T0000Z 3333333"));
    until(&|v| v["phase"] == "idle" && v["trial"]["build"]["commit"] == "abcdef5678");
    let (st, _, b) = req(&s, "POST", "/api/v1/firmware/revert", &w, "");
    assert_eq!(st, 202, "{b}");
    let v = until(&|v| v["running_from"] != "trial" && v["phase"] == "idle");
    assert_eq!(v["undone"]["build"]["commit"], "abcdef5678");
    assert_eq!(v["undone"]["kernel"], "20261210T0000Z 3333333");
    assert_eq!(v["undone"]["why"], "undone by admin");
    assert_eq!(std::fs::read(root.join("uImage")).unwrap(), img);
    assert!(!marker.exists());

    // One not kept within 10 minutes (its clock moved back): undone by itself.
    install(&update("abcdef4242", "20261211T0000Z 4444444"));
    until(&|v| v["phase"] == "idle" && v["trial"]["build"]["commit"] == "abcdef4242");
    std::fs::write(s.data.join("sim-tmp/pxd-update/since"), "0").unwrap();
    let v = until(&|v| v["running_from"] != "trial" && v["phase"] == "idle");
    assert_eq!(v["undone"]["why"], "it wasn't kept within 10 minutes");
    assert_eq!(v["system_kernel"], "20261209T0000Z 2222222");
}
