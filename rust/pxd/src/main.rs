//! pxd, NeoPDU's daemon.
//!
//!   pxd --bus /dev/ttyS1 [--data DIR] [--www DIR] [--listen-tls ADDR] [--listen ADDR]   (the device)
//!   pxd --sim [--no-tls] [--data DIR] [--www DIR] [--listen ADDR]                       (development)
//!   pxd --reset-mfa USER [--data DIR]       (over SSH: USER signs in with the password alone again)
//!   pxd --about [--sim]                     (About NeoPDU, as GET /about gives it; reads only)
//!   pxd --sensors [--sim]                   (one scan of the 1-Wire bus, printed; changes no settings)
//!   pxd --stock-network DIR                 (stock's network settings in DIR/!config as network.conf, on
//!                                           stdout: /etc/rcS, at the first start after stock's updater)
//!   pxd --make-update --pxd FILE --www DIR --out FILE|DIR [--sign KEY] [--sim]   (an update file;
//!                                           make-update.sh; --sim: for the simulator, this CPU)
//!   pxd --update-keygen FILE                (a key to sign updates with)
//!
//! HTTPS by default (a self-signed certificate is made on first start); plain HTTP only redirects.
//! `--no-tls` serves plain HTTP (development).
use px_relay::topo::Model;
use pxd::bus::Bus;
use pxd::config::{Config, write_atomic};
use pxd::engine::{Engine, Persist};
use pxd::http::{Handler, Request, Response};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

fn die(msg: &str) -> ! {
    eprintln!("pxd: {msg}");
    std::process::exit(1)
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .unwrap_or_else(|e| die(&format!("thread {name}: {e}")));
}

/// Development only: the simulator's 1-Wire sensors, one of each kind, or with `--sim-sensors rack` a
/// typical rack's (a temperature and humidity probe, two door contacts).
fn sim_sensors(kit: Option<&str>) -> pxd::onewire::sim::Desk {
    match kit {
        Some("rack") => pxd::onewire::sim::Desk::with(pxd::onewire::sim::rack()),
        None | Some("all") => pxd::onewire::sim::Desk::default(),
        Some(o) => die(&format!("--sim-sensors {o}: rack or all")),
    }
}

/// Slots over a ring file (`history.ring`, `daily.ring`): each written at its offset, then synced.
fn write_slots(path: &std::path::Path, slots: &[(u64, Vec<u8>)]) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    let f = std::fs::OpenOptions::new().write(true).open(path)?;
    for (at, s) in slots {
        f.write_all_at(s, *at)?;
    }
    f.sync_data()
}

/// Development only (`--sim`, without a daily.ring): made-up daily totals for the 335 days before the 30
/// days of history, with the same daily rhythm and a seasonal swing (more in winter), for the year view.
fn backfill_sim_daily(h: &mut pxd::history::History, tz: &pxd::tz::Tz, now: u64) {
    use pxd::daily::{Slot, Total};
    let base = [13.0f32, 5.0, 24.0];
    let series = h.quarter.len();
    let today = tz.day(now as i64);
    for day in today - 365..today - 30 {
        let (start, end) = (tz.day_start(day), tz.day_start(day + 1));
        let hours = (end - start) as f32 / 3600.0;
        let season = 1.0 + 0.15 * ((day as f32 - 15.0) / 365.25 * std::f32::consts::TAU).cos();
        let f = season * (1.0 + 0.06 * (day as f32 * 1.7).sin());
        let mut totals = vec![Total::default(); series];
        for (i, b) in base.iter().enumerate().take(series.saturating_sub(1)) {
            totals[i + 1] = Total {
                wh: b * f * hours,
                quarters: (hours * 4.0) as u16,
                peak_w: (b * f * 1.7).round() as u16,
            };
        }
        let inlet = Total {
            wh: totals.iter().map(|t| t.wh).sum(),
            quarters: (hours * 4.0) as u16,
            peak_w: totals.iter().map(|t| t.peak_w).sum(),
        };
        totals[0] = inlet;
        h.daily.put(
            day,
            Slot {
                midnight: start as u32,
                totals,
            },
        );
    }
}

/// Development only (`--sim`): 30 days of made-up history with a daily rhythm, so the UI's charts
/// have something to show.
fn backfill_sim_history(shared: &pxd::engine::Shared) {
    let mut s = shared.snapshot();
    let now = pxd::unix_now();
    // Power, current, and how much an outlet follows the day-to-day swing.
    let base = [(13.0, 0.28, 0.3), (5.0, 0.15, 0.2), (24.0, 0.16, 1.0)];
    let mut h = shared.history.lock().unwrap_or_else(|e| e.into_inner());
    let mut t = now - 30 * 86400;
    while t < now - 60 {
        let ago = (now - t) as f64 / 86400.0;
        let mut total = (0.0, 0.0);
        for (i, o) in s.outlets.iter_mut().enumerate() {
            let (p, a, w) = base.get(i).copied().unwrap_or((0.0, 0.0, 0.0));
            let k = pxd::sim::rhythm(t, w, ago);
            o.power_w = p * k;
            o.current_a = a * k;
            total.0 += o.power_w;
            total.1 += o.current_a;
        }
        s.inlet.power_w = total.0;
        s.inlet.current_a = total.1;
        s.updated = t;
        h.record(&s);
        t += 60;
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let flag = |name: &str| args.iter().any(|a| a == name);
    if flag("--make-update") {
        // On dev: an update file from a pxd built for the PDU and the web UI, and for a system update the
        // kernel image and its build stamp (tools/make-update.sh).
        let need = |n: &str| arg(n).unwrap_or_else(|| die(&format!("{n} is needed")));
        let out = need("--out");
        let (uimage, stamp) = (arg("--uimage"), arg("--kernel-build"));
        if uimage.is_some() != stamp.is_some() {
            die("--uimage and --kernel-build go together");
        }
        let bytes = pxd::update::make_from_files(
            std::path::Path::new(&need("--pxd")),
            std::path::Path::new(&need("--www")),
            uimage
                .as_deref()
                .zip(stamp.as_deref())
                .map(|(i, s)| (std::path::Path::new(i), std::path::Path::new(s))),
            arg("--sign").as_deref().map(std::path::Path::new),
        )
        .unwrap_or_else(|e| die(&e));
        // For the PDU; --sim: for this computer's simulator.
        let p = pxd::update::check_made(&bytes, flag("--sim")).unwrap_or_else(|e| die(&e));
        // A directory: the file is named after the build.
        let out = if std::path::Path::new(&out).is_dir() {
            std::path::Path::new(&out)
                .join(pxd::update::file_name(
                    &p.header.build,
                    p.header.kernel.is_some(),
                ))
                .to_string_lossy()
                .into_owned()
        } else {
            out
        };
        std::fs::write(&out, &bytes).unwrap_or_else(|e| die(&format!("{out}: {e}")));
        println!(
            "{out}: NeoPDU {}{}, {} files, {} bytes, {}",
            pxd::update::label(&p.header.build),
            p.header
                .kernel
                .as_deref()
                .map(|k| format!(" with kernel {k}"))
                .unwrap_or_default(),
            p.files.len(),
            bytes.len(),
            if p.signed.is_some() || p.unknown_signer {
                "signed"
            } else {
                "not signed"
            }
        );
        return;
    }
    if flag("--update-keygen") {
        // On dev: a key to sign updates with (kept private), and its public half for PXD_UPDATE_KEYS.
        let out = arg("--update-keygen").unwrap_or_else(|| die("--update-keygen FILE"));
        if std::path::Path::new(&out).exists() {
            die(&format!("{out} exists: not overwritten"));
        }
        let (private, public) = pxd::update::keygen();
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&out)
            .and_then(|mut f| f.write_all(format!("{private}\n").as_bytes()))
            .unwrap_or_else(|e| die(&format!("{out}: {e}")));
        println!(
            "private key: {out} (mode 0600: keep it off any PDU)\npublic key, for PXD_UPDATE_KEYS: {public}"
        );
        return;
    }
    if flag("--about") {
        let a = if flag("--sim") {
            pxd::about::About::sim()
        } else {
            pxd::about::About::device()
        };
        // A reader that stops early (`| head`) closes the pipe: that's not worth a panic.
        use std::io::Write;
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::to_string_pretty(&a.json()).unwrap_or_default()
        );
        return;
    }
    if let Some(dir) = arg("--stock-network") {
        let text = std::fs::read_to_string(PathBuf::from(&dir).join("!config"))
            .unwrap_or_else(|e| die(&format!("{dir}/!config: {e}")));
        let (s, notes) = pxd::stock::network(&text).unwrap_or_else(|e| die(&e));
        for n in notes {
            eprintln!("{n}");
        }
        print!("{}", s.to_file());
        return;
    }
    if flag("--sensors") {
        // Two passes 1 s apart (a temperature probe's first conversion is read on the second), with stock's
        // defaults for every sensor: what's on the bus and what it reads, beside a running pxd.
        let kit = arg("--sim-sensors");
        let mut w: Box<dyn pxd::onewire::Wire> = if flag("--sim") {
            Box::new(sim_sensors(kit.as_deref()))
        } else {
            Box::new(pxd::onewire::SysfsWire::default())
        };
        let mut m = pxd::sensors::Manager::default();
        let mut cfg = Config::default();
        let first = m.scan(w.as_mut(), &cfg, std::time::Instant::now(), pxd::unix_now());
        cfg.sensors.extend(first.added);
        std::thread::sleep(std::time::Duration::from_secs(1));
        let out = m.scan(w.as_mut(), &cfg, std::time::Instant::now(), pxd::unix_now());
        let events: Vec<String> = first
            .events
            .iter()
            .chain(&out.events)
            .map(|(k, m)| format!("{k}: {m}"))
            .collect();
        let j = serde_json::json!({ "bus": out.bus, "sensors": out.sensors, "events": events });
        println!("{}", serde_json::to_string_pretty(&j).unwrap_or_default());
        return;
    }
    let data = PathBuf::from(arg("--data").unwrap_or_else(|| "/data/pxd".into()));
    std::fs::create_dir_all(&data).unwrap_or_else(|e| die(&format!("{}: {e}", data.display())));
    if let Some(user) = arg("--reset-mfa") {
        let a = pxd::auth::Auth::load(Some(data.join("secrets.json"))).unwrap_or_else(|e| die(&e));
        a.reset_mfa(&user).unwrap_or_else(|e| die(&e.to_string()));
        println!(
            "two-step sign-in is off for {user}: the password alone signs in.\n\
             Restart pxd now so it reads the change (it would write its own copy back): killall pxd"
        );
        return;
    }

    // The model, from the unit's own stock configuration (`hardware.rs`). The simulator is an 8x1
    // unless --stock-config names another model.
    let stock_dir = arg("--stock-config").map(PathBuf::from);
    let hw = match &stock_dir {
        Some(d) => pxd::hardware::identify(pxd::hardware::stock_model(d)),
        None if flag("--sim") => pxd::hardware::Hardware::known(Model::Px8x1),
        None => pxd::hardware::identify(Err(
            "no stock configuration was found to read it from".into()
        )),
    };
    // An unknown model has no outlets: what's saved for them (relay states, energy, history, outlet
    // settings) is left as it is, for when the model is known again.
    let outlet_data = hw.model.is_some();
    let cfg_path = data.join("config.json");
    // A config that can't be read is kept aside (for repair), never silently overwritten.
    let mut startup_notes: Vec<String> = Vec::new();
    let mut config = match Config::load(&cfg_path) {
        Ok(c) => c,
        Err(e) => {
            let c = Config::for_outlets(&hw.name, hw.outlets());
            if cfg_path.exists() {
                let aside = data.join(format!("config.json.unreadable-{}", pxd::unix_now()));
                let _ = std::fs::rename(&cfg_path, &aside);
                startup_notes.push(format!(
                    "the settings couldn't be read ({e}): starting with the defaults; the old file is {}",
                    aside.display()
                ));
            }
            c.save(&cfg_path).unwrap_or_else(|e| die(&e));
            c
        }
    };
    if outlet_data && config.model != hw.name {
        config.model.clone_from(&hw.name);
        if let Err(e) = config.save(&cfg_path) {
            eprintln!("pxd: {e}");
        }
    }
    if outlet_data && let Err(e) = config.validate(hw.outlets()) {
        startup_notes.push(format!(
            "a saved setting is out of range ({e}): change it in the web UI"
        ));
    }
    let persist_path = data.join("persist.json");
    let persist: Persist = std::fs::read_to_string(&persist_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    let bus: Box<dyn Bus> = if flag("--sim") {
        match hw.model {
            Some(Model::Px8x1) | None => {
                let b = pxd::sim::SimBus::desk();
                b.0.lock().unwrap_or_else(|e| e.into_inner()).rhythm = true;
                Box::new(b)
            }
            Some(m) => Box::new(pxd::sim::SimBus::new(m, &[], &[])),
        }
    } else {
        let dev = arg("--bus").unwrap_or_else(|| "/dev/ttyS1".into());
        Box::new(
            pxd::serial::SerialBus::open(&dev, dev == "/dev/ttyS1").unwrap_or_else(|e| die(&e)),
        )
    };
    let on_disk = persist.clone();
    let refused = hw.refused.clone();
    let (engine, shared) = Engine::new_for(bus, hw, config, persist);
    if let Some(why) = refused {
        eprintln!("pxd: {why}");
        shared.log("error", None, why, None);
    }
    // The heartbeat px-watchdog watches (not in the simulator): written now, then every 10 s by the main loop.
    let alive = (!flag("--sim")).then(|| PathBuf::from("/tmp/pxd-alive"));
    if let Some(p) = &alive {
        heartbeat(p);
    }
    // The event log from before this start (events.jsonl).
    let (mut events, old) = pxd::eventlog::EventFile::open(&data.join("events.jsonl"));
    shared.restore_log(old);
    // The 15-minute history: history.ring (`history.rs`), written a slot at a time. history.bin, from the
    // versions before, is merged in at every start and removed once this version isn't on trial (the
    // version before goes on with it if this one isn't kept); history.json, older still, is read once.
    let ring_path = data.join("history.ring");
    let v1_path = data.join("history.bin");
    let legacy_history = data.join("history.json");
    // A year of daily totals (`daily.rs`): read, filled in from the 15-minute history, written a slot a day.
    let daily_path = data.join("daily.ring");
    let tz_now = || shared.config.read().unwrap_or_else(|e| e.into_inner()).tz();
    {
        let (tz, now) = (tz_now(), pxd::unix_now());
        let mut h = shared.history.lock().unwrap_or_else(|e| e.into_inner());
        let ring = std::fs::read(&ring_path).ok();
        let v1 = std::fs::read(&v1_path).ok();
        let (ring_read, v1_read) = h.restore(ring.as_deref(), v1.as_deref());
        if outlet_data && (!ring_read || v1_read) {
            if !ring_read && !v1_read {
                if let Ok(b) = std::fs::read(&legacy_history) {
                    h.restore_legacy(&b);
                } else if flag("--sim") {
                    drop(h);
                    backfill_sim_history(&shared);
                    h = shared.history.lock().unwrap_or_else(|e| e.into_inner());
                }
            }
            let _ = h.take_slots();
            if let Err(e) = write_atomic(&ring_path, &h.to_ring()) {
                eprintln!("pxd: {e}");
            }
            if ring_path.exists() {
                let _ = std::fs::remove_file(&legacy_history);
            }
        }
        if outlet_data {
            let read = std::fs::read(&daily_path).is_ok_and(|d| h.daily.restore(&d));
            if !read && flag("--sim") {
                backfill_sim_daily(&mut h, &tz, now);
            }
            h.close_days(&tz, now);
            let slots = h.daily.take_pending();
            let written = if read {
                write_slots(&daily_path, &slots)
            } else {
                write_atomic(&daily_path, &h.daily.to_file()).map_err(std::io::Error::other)
            };
            if let Err(e) = written {
                eprintln!("pxd: {}: {e}", daily_path.display());
            }
        }
    }
    let mut v1_left = outlet_data && v1_path.exists();
    spawn("bus", move || engine.run());
    {
        // The front panel: the real displays and buttons, or (simulator) only the API's copy.
        let (shared, fw, sim) = (shared.clone(), env!("CARGO_PKG_VERSION"), flag("--sim"));
        spawn("panel", move || {
            let display: Box<dyn pxd::panel::Display> = if sim {
                Box::new(pxd::panel::NoDisplay)
            } else {
                Box::new(pxd::panel::Saa1064::default())
            };
            pxd::panel::run(shared, display, !sim, fw)
        });
    }
    {
        // External 1-Wire sensors; the simulator has one of each kind stock supports.
        let (shared, sim, path) = (shared.clone(), flag("--sim"), cfg_path.clone());
        let kit = arg("--sim-sensors");
        spawn("sensors", move || {
            let wire: Box<dyn pxd::onewire::Wire> = if sim {
                Box::new(sim_sensors(kit.as_deref()))
            } else {
                Box::new(pxd::onewire::SysfsWire::default())
            };
            pxd::sensors::run(shared, wire, path, pxd::sensors::SCAN)
        });
    }
    {
        // The beeper and the controller's alarms; the simulator's controller sits at 34.5 °C.
        let (shared, sim) = (shared.clone(), flag("--sim"));
        spawn("beeper", move || {
            if sim {
                pxd::beeper::run(shared, Box::new(pxd::beeper::NoBeeper), || Some(34.5))
            } else {
                pxd::beeper::run(
                    shared,
                    Box::new(pxd::beeper::GpioBeeper::default()),
                    pxd::beeper::read_temperature,
                )
            }
        });
    }

    {
        let (shared, pw, fw) = (
            shared.clone(),
            data.join("mqtt-password"),
            env!("CARGO_PKG_VERSION").to_string(),
        );
        spawn("mqtt", move || pxd::mqtt::run(shared, pw, fw));
    }
    // Events to a syslog server and by email.
    pxd::notify::start(shared.clone(), data.join("smtp-password"));
    // Firmware updates (after the forwarders start, so what this logs goes out too): what the pxd before
    // left to log, and a version on trial starts its clock or is undone.
    let updates = Arc::new(if flag("--sim") {
        pxd::update::Updates::sim(&data)
    } else {
        pxd::update::Updates::device(&data)
    });
    // A version on trial says so in its own start event ("started on trial: keep it within …").
    if !updates.starting_on_trial() {
        shared.log(
            "system",
            None,
            format!(
                "NeoPDU {} started",
                pxd::update::label(&pxd::update::this_build())
            ),
            None,
        );
    }
    updates.on_start(&shared);
    if alive.is_some() {
        for p in [PathBuf::from("/tmp/pxd-hung"), data.join("pxd-hung")] {
            watchdog_notes(&shared, &p);
        }
    }
    // An unreadable user database doesn't stop the relays: the API refuses everyone (setup stays
    // closed), and SSH comes on so it can be repaired.
    let auth = Arc::new(
        pxd::auth::Auth::load(Some(data.join("secrets.json"))).unwrap_or_else(|e| {
            startup_notes.push(format!(
                "the user database couldn't be read ({e}): nobody can log in until it's repaired over SSH"
            ));
            pxd::auth::Auth::locked(e)
        }),
    );
    for n in &startup_notes {
        eprintln!("pxd: {n}");
        shared.log("error", None, n.clone(), None);
    }
    if auth.needs_setup() {
        eprintln!("pxd: no users yet: open the web UI to create the first admin");
    }
    // The HTTPS certificate: the installed one, else the previous, else a new self-signed one.
    let host = pxd::net::hostname().unwrap_or_else(|| "pdu".into());
    let tls = match pxd::tls::Tls::open(&data, &host) {
        Ok((t, notes)) => {
            for n in notes {
                eprintln!("pxd: {n}");
                shared.log("error", None, n, None);
            }
            Arc::new(t)
        }
        // Not even a new self-signed certificate could be written (a full or read-only /data).
        Err(e) => die(&format!("tls: {e}")),
    };
    let alive_auth = auth.clone();
    let ctx = Arc::new(pxd::api::Ctx {
        shared: shared.clone(),
        auth,
        data: data.clone(),
        www: arg("--www").map(PathBuf::from),
        stock_dir,
        firmware: env!("CARGO_PKG_VERSION").into(),
        about: if flag("--sim") {
            pxd::about::About::sim()
        } else {
            pxd::about::About::device()
        },
        started: std::time::Instant::now(),
        net: if flag("--sim") {
            pxd::net::Net::sim(&data)
        } else {
            pxd::net::Net::device(&data)
        },
        ssh: if flag("--sim") {
            pxd::ssh::Ssh::sim(&data)
        } else {
            pxd::ssh::Ssh::device(&data)
        },
        console: if flag("--sim") {
            pxd::console::Console::sim(&data)
        } else {
            pxd::console::Console::device(&data)
        },
        reboot: Some(PathBuf::from("/sbin/px-reboot")).filter(|p| !flag("--sim") && p.exists()),
        updates: updates.clone(),
        tls,
        https: !flag("--no-tls"),
    });
    if !flag("--sim") && ctx.auth.lock_reason().is_some() {
        pxd::ssh::Ssh::device(&data).rescue();
    } else if !flag("--sim") {
        // pxd-run turns SSH on while pxd keeps exiting (/tmp/pxd-failing); two steady minutes end that.
        let d = data.clone();
        spawn("ssh-rescue", move || {
            std::thread::sleep(std::time::Duration::from_secs(120));
            pxd::ssh::Ssh::device(&d).pxd_healthy();
        });
    }
    let tls_for_https = ctx.tls.clone();
    let handler: Handler = Arc::new(move |req| ctx.handle(req));
    let bind =
        |a: &str| std::net::TcpListener::bind(a).unwrap_or_else(|e| die(&format!("{a}: {e}")));
    if flag("--no-tls") {
        let listen = arg("--listen").unwrap_or_else(|| "127.0.0.1:8080".into());
        let l = bind(&listen);
        eprintln!("pxd: plain http on {listen} (--no-tls: development only)");
        spawn("http", move || pxd::http::serve(l, handler, None));
    } else {
        let tls = tls_for_https;
        let listen = arg("--listen-tls").unwrap_or_else(|| "0.0.0.0:443".into());
        let l = bind(&listen);
        eprintln!("pxd: https on {listen}");
        spawn("https", move || {
            pxd::http::serve(l, handler, Some(pxd::tls::wrap(tls)))
        });
        // Plain HTTP only redirects to HTTPS.
        let plain = arg("--listen").unwrap_or_else(|| "0.0.0.0:80".into());
        let l = bind(&plain);
        let redirect: Handler = Arc::new(|req: Request| {
            let host = req
                .header("host")
                .unwrap_or("pdu")
                .split(':')
                .next()
                .unwrap_or("pdu")
                .to_string();
            Response::new(301, "text/plain", b"https only\n".to_vec())
                .with_header("Location", &format!("https://{host}{}", req.path))
        });
        spawn("http-redirect", move || pxd::http::serve(l, redirect, None));
    }

    // Energy every 15 minutes (flash wear); the relay states as soon as they change, since a power cut
    // brings `Startup::Last` outlets back from this file. SIGTERM (shutdown) saves both, then exits.
    on_terminate();
    let save_persist = |p: &Persist| {
        if !outlet_data {
            return;
        }
        let b = serde_json::to_vec(p).unwrap_or_default();
        if let Err(e) = write_atomic(&persist_path, &b) {
            eprintln!("pxd: {e}");
        }
    };
    // Closed 15-minute buckets are written over their slots (outside the history lock, which the bus
    // thread needs). A ring that's gone is made again from what's in memory.
    let save_history = || {
        if !outlet_data {
            return;
        }
        // A local day that ended: its totals, one slot, over daily.ring (made again if it's gone).
        let (tz, now) = (tz_now(), pxd::unix_now());
        let days = {
            let mut h = shared.history.lock().unwrap_or_else(|e| e.into_inner());
            h.close_days(&tz, now);
            h.daily.take_pending()
        };
        if !days.is_empty() {
            match write_slots(&daily_path, &days) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    let all = shared
                        .history
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .daily
                        .to_file();
                    if let Err(e) = write_atomic(&daily_path, &all) {
                        eprintln!("pxd: {e}");
                    }
                }
                Err(e) => eprintln!("pxd: {}: {e}", daily_path.display()),
            }
        }
        let slots = shared
            .history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_slots();
        if slots.is_empty() {
            return;
        }
        use std::os::unix::fs::FileExt;
        let written = std::fs::OpenOptions::new()
            .write(true)
            .open(&ring_path)
            .and_then(|f| {
                for (at, s) in &slots {
                    f.write_all_at(s, *at)?;
                }
                f.sync_data()
            });
        match written {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let all = shared
                    .history
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .to_ring();
                if let Err(e) = write_atomic(&ring_path, &all) {
                    eprintln!("pxd: {e}");
                }
            }
            Err(e) => eprintln!("pxd: {}: {e}", ring_path.display()),
        }
    };
    // Compared with what's on disk: the first healthy poll is saved even if it came before this loop.
    // Each save is merged over the last, so a board that isn't answering keeps its saved states.
    let mut saved = on_disk;
    let mut ticks = 0u64;
    let (mut beat, mut beat_at) = (u32::MAX, 0u64);
    loop {
        std::thread::sleep(Duration::from_secs(1));
        ticks += 1;
        events.save(&shared.take_unsaved(), || shared.log_since(0));
        if pxd::TERMINATE.load(std::sync::atomic::Ordering::Relaxed) {
            events.save(&shared.take_unsaved(), || shared.log_since(0));
            save_persist(&shared.persist().merged_over(&saved));
            save_history();
            if pxd::sysupdate::loaded() {
                // A system update: its kernel starts now (update.rs, install_system).
                eprintln!("pxd: state, history and events saved: starting the kernel on trial");
                pxd::sysupdate::start();
            }
            eprintln!("pxd: stopped (state, history and events saved)");
            std::process::exit(0);
        }
        // A cycle's "on" still to come is saved within a second (so a restart mid-cycle still turns the
        // outlet on: a critical one may be what keeps the PDU on the network); the rest every 5 s.
        let now = shared.persist().merged_over(&saved);
        let changed = now.last_on != saved.last_on || now.known_outlets != saved.known_outlets;
        if now.pending_on != saved.pending_on
            || (ticks.is_multiple_of(5) && changed)
            || ticks.is_multiple_of(900)
        {
            save_persist(&now);
            saved = now;
        }
        if let Some(p) = &alive
            && ticks.is_multiple_of(10)
        {
            // The locks the other threads share (the state's and the log's were taken above): a deadlock on
            // one stops the heartbeat here, and px-watchdog restarts pxd.
            drop(shared.config.read().unwrap_or_else(|e| e.into_inner()));
            drop(shared.history.lock().unwrap_or_else(|e| e.into_inner()));
            let _ = alive_auth.needs_setup();
            heartbeat(p);
        }
        if ticks.is_multiple_of(5) {
            // The bus thread polls every second. Stalled for a minute (a hung serial write, say):
            // exit, and pxd-run starts a fresh pxd (a restart switches nothing).
            let b = shared.heartbeat.load(std::sync::atomic::Ordering::Relaxed);
            if b != beat {
                (beat, beat_at) = (b, ticks);
            } else if ticks - beat_at >= 60 {
                eprintln!("pxd: the bus thread has stalled for a minute: exiting to be restarted");
                shared.log(
                    "error",
                    None,
                    "the relay bus stalled for a minute: pxd restarts".into(),
                    None,
                );
                events.save(&shared.take_unsaved(), || shared.log_since(0));
                save_persist(&shared.persist().merged_over(&saved));
                std::process::exit(1);
            }
        }
        if ticks.is_multiple_of(5) {
            save_history();
            if alive.is_some() {
                console_notes(&shared);
            }
        }
        if v1_left && ticks.is_multiple_of(60) && updates.running_from() != pxd::update::From::Trial
        {
            // Kept (or not an update): the version before won't be back for its history.bin.
            if let Err(e) = std::fs::remove_file(&v1_path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("pxd: {}: {e}", v1_path.display());
            }
            v1_left = false;
        }
    }
}

/// SIGTERM and SIGINT set `TERMINATE`; the main loop saves and exits within a second.
fn on_terminate() {
    extern "C" fn handler(_: i32) {
        pxd::TERMINATE.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
    unsafe {
        signal(15, handler); // SIGTERM
        signal(2, handler); // SIGINT
    }
}

/// px-watchdog's notes (a pxd it killed, a reset it caused): "<unix time> <message>" a line; logged as
/// errors, then removed.
fn watchdog_notes(shared: &pxd::engine::Shared, p: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(p) else {
        return;
    };
    let now = pxd::unix_now();
    for l in text.lines() {
        let Some((t, msg)) = l.split_once(' ') else {
            continue;
        };
        let t: u64 = t.parse().unwrap_or(now);
        // A reset's note is a minute or two old by now: say when.
        let when = if now.saturating_sub(t) > 60 {
            let (_, _, _, h, mi, s, _) = pxd::civil(t);
            format!(" (at {h:02}:{mi:02}:{s:02} UTC)")
        } else {
            String::new()
        };
        shared.log(
            "error",
            None,
            format!("watchdog: {msg}{when}"),
            Some("watchdog".into()),
        );
    }
    let _ = std::fs::remove_file(p);
}

/// What happened on the serial console (px-console's notes, "<unix time> <message>" a line): to the event log.
fn console_notes(shared: &pxd::engine::Shared) {
    // Moved aside first: a note px-console adds meanwhile goes to a new file, not lost.
    let taken = format!("{}.taken", px_console::NOTES);
    if std::fs::rename(px_console::NOTES, &taken).is_err() {
        return;
    }
    let text = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    for l in text.lines() {
        let msg = l.split_once(' ').map_or(l, |(_, m)| m);
        shared.log(
            "auth",
            None,
            format!("serial console: {msg}"),
            Some("console".into()),
        );
    }
}

/// "<pid> <uptime>" for px-watchdog, replaced whole (a rename on tmpfs).
fn heartbeat(p: &std::path::Path) {
    let up = pxd::net::uptime().unwrap_or(0);
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, format!("{} {up}\n", std::process::id())).is_ok() {
        let _ = std::fs::rename(&tmp, p);
    }
}
