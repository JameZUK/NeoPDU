//! Import of a stock firmware 1.5.13 configuration.
//!
//! The stock config (`/config/!config` on the JFFS2 root, `libpp_cfg.so`) is `key=value` lines, sorted,
//! with prefix compression: N leading dots mean "the first N dot-separated parts of the previous key".
//! Vectors are `._e_.<i>` (elements) and `._s_` (sizes). Values are plain text.
//!
//! Imported: outlet names, startup states, cycle delays, the unit's startup default, power-on
//! (sequence) delay and cycle delay, the sequence order (group 255), outlet groups, outlet current
//! thresholds (raw IPMI bytes, converted with the stock current formula), the controller's
//! temperature limits (sensor 244, "CPU Temp.", which sounds the beeper), the external sensors (`extsens`:
//! names, locations, thresholds, contact types; kept until each sensor turns up) and the site's altitude.
//! Never read: anything that looks like a secret (passwords, hashes, communities, keys) is dropped
//! while parsing, before anything else sees it.
use crate::config::{
    Config, ContactSettings, ContactType, Group, Location, NormalState, SensorImport, Startup,
    Thresholds,
};
use crate::onewire::Kind;
use std::collections::BTreeMap;

/// Whole tokens (between `.` and `_`) that mark a secret, and substrings that do anywhere.
const SECRET_TOKENS: [&str; 12] = [
    "pw", "passwd", "password", "hash", "sha256", "md5", "key", "privkey", "cert", "token", "encr",
    "psk",
];
const SECRET_PARTS: [&str; 4] = ["pass", "secret", "community", "hash"];

fn is_secret(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.split(['.', '_']).any(|t| SECRET_TOKENS.contains(&t))
        || SECRET_PARTS.iter().any(|p| lower.contains(p))
}

/// The decompressed keys of a stock config, without secrets.
pub fn parse(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut prev: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let dots = k.len() - k.trim_start_matches('.').len();
        let mut parts: Vec<String> = prev.iter().take(dots).cloned().collect();
        parts.extend(k[dots..].split('.').map(str::to_string));
        prev = parts.clone();
        let key = parts.join(".");
        if is_secret(&key) {
            continue;
        }
        out.insert(key, v.to_string());
    }
    out
}

/// Stock outlet current: `I = 10^(0.011·raw − 0.99)` A (stock's IPMI conversion). 0 and
/// 255 mean "no threshold".
fn current_from_raw(raw: &str) -> Option<f64> {
    let r: u8 = raw.trim().parse().ok()?;
    if r == 0 || r == 255 {
        return None;
    }
    let a = 10f64.powf(0.011 * f64::from(r) - 0.99);
    Some((a * 100.0).round() / 100.0)
}

/// An external sensor's raw IPMI byte as stock stores it (thresholds), in the sensor's unit
/// (IPMI's linear conversion): real = (M·raw + B·10^Bexp)·10^Rexp.
fn sensor_from_raw(kind: Kind, raw: u8) -> f64 {
    let r = f64::from(raw);
    let v = match kind {
        Kind::Temperature => 0.5 * r - 20.0,
        Kind::AirPressure => r - 60.0,
        Kind::AirFlow => 0.0157 * r,
        Kind::Humidity | Kind::Contact => r,
    };
    (v * 10000.0).round() / 10000.0
}

/// Hysteresis in raw counts: M·counts·10^Rexp, no offset.
fn hysteresis_from_raw(kind: Kind, counts: u8) -> f64 {
    let c = f64::from(counts);
    let v = match kind {
        Kind::Temperature => 0.5 * c,
        Kind::AirFlow => 0.0157 * c,
        _ => c,
    };
    (v * 10000.0).round() / 10000.0
}

/// Stock's managed external sensors, `extsens._e_.<i>` (i = 0-15, the sensor ID less one), with their
/// thresholds from `bmc.sensors._e_.<ipmi>`. Stock applies a sensor's thresholds only when all six are set;
/// otherwise its defaults stand, as they do here (`Thresholds::stock`).
fn sensors(
    k: &BTreeMap<String, String>,
    cfg: &mut Config,
    changes: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    for i in 0..16 {
        let get = |f: &str| k.get(&format!("extsens._e_.{i}.{f}")).map(|v| v.trim());
        let n = i + 1;
        let Some(kind) = get("type").and_then(|t| match t {
            "0" => Some(Kind::Temperature),
            "1" => Some(Kind::Humidity),
            "2" => Some(Kind::Contact),
            "3" => Some(Kind::AirPressure),
            "4" => Some(Kind::AirFlow),
            _ => None,
        }) else {
            continue;
        };
        let serial = get("serial_num").unwrap_or("").to_string();
        let rom_code = get("rom_code")
            .filter(|r| r.len() == 16 && r.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(|r| r.to_ascii_uppercase());
        if (serial.is_empty() || serial == "NA") && rom_code.is_none() {
            warnings.push(format!(
                "stock sensor {n}: no serial number or ROM code, so it can't be matched; skipped"
            ));
            continue;
        }
        let channel = match kind {
            Kind::Contact => get("channel_num")
                .and_then(|c| c.parse::<u8>().ok())
                .filter(|c| (1..=2).contains(c))
                .unwrap_or(1),
            _ => 1,
        };
        let name = get("name")
            .map(|v| v.chars().take(32).collect::<String>())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| crate::sensors::default_name(kind, &serial, channel));
        let coord = |f: &str| get(f).unwrap_or("").chars().take(24).collect::<String>();
        let mut location = Location {
            x: coord("x_coordinate"),
            y: coord("y_coordinate"),
            z: coord("z_coordinate"),
        };
        // Stock's default is "0" for each.
        if [&location.x, &location.y, &location.z]
            .iter()
            .all(|v| v.is_empty() || v.as_str() == "0")
        {
            location = Location::default();
        }
        let contact = (kind == Kind::Contact).then(|| ContactSettings {
            kind: match get("sub_type") {
                Some("Smoke Detection") => ContactType::Smoke,
                Some("Water Detection") => ContactType::Water,
                Some("Vibration") => ContactType::Vibration,
                _ => ContactType::Contact,
            },
            normal: match k
                .get(&format!(
                    "contact_closure._e_.{serial}.normal_state_{channel}"
                ))
                .map(|v| v.trim())
            {
                Some("1") => NormalState::Closed,
                _ => NormalState::Open,
            },
        });
        let thresholds = Thresholds::stock(kind).map(|mut t| {
            let ipmi = get("ipmi_sensor_num").and_then(|v| v.parse::<i32>().ok()).filter(|&v| v >= 0);
            let raw = |f: &str| {
                ipmi.and_then(|s| k.get(&format!("bmc.sensors._e_.{s}.{f}")))
                    .and_then(|v| v.trim().parse::<u8>().ok())
            };
            let six = ["low_crit", "low_noncrit", "low_nonrecover", "up_noncrit", "up_crit", "up_nonrecover"];
            if six.iter().all(|f| raw(&format!("thresh.{f}")).is_some()) {
                let th = |f: &str| raw(&format!("thresh.{f}")).map(|r| sensor_from_raw(kind, r));
                t.lower_critical = th("low_crit");
                t.lower_warning = th("low_noncrit");
                t.upper_warning = th("up_noncrit");
                t.upper_critical = th("up_crit");
            }
            if let Some(h) = raw("hysteresis").map(|h| hysteresis_from_raw(kind, h)) {
                let max = Thresholds::range(kind).2;
                if h <= max {
                    t.hysteresis = h;
                } else {
                    warnings.push(format!(
                        "stock sensor {n}: a hysteresis of {h} {} would hold an alarm long after its cause; {} instead",
                        kind.unit(),
                        t.hysteresis
                    ));
                }
            }
            if let Err(e) = t.validate(kind) {
                warnings.push(format!("stock sensor {n}: its thresholds don't fit ({e}); stock's defaults instead"));
                t = Thresholds::stock(kind).expect("a measurement");
            }
            t
        });
        let imp = SensorImport {
            number: Some(n as u32),
            serial: serial.clone(),
            kind,
            channel,
            rom_code: rom_code.clone(),
            name,
            location,
            thresholds,
            contact,
        };
        let what = format!(
            "stock sensor {n} ({} {serial}, \"{}\")",
            kind.stock_name(),
            imp.name
        );
        // Known here already: applied now. Otherwise kept until it turns up.
        let matches = |s: &crate::config::SensorConfig| {
            s.kind == kind
                && s.channel == channel
                && ((!serial.is_empty() && s.serial == serial)
                    || (rom_code.is_some()
                        && crate::onewire::rom_code(crate::sensors::device_of(&s.id)) == rom_code))
        };
        if let Some(s) = cfg.sensors.iter_mut().find(|s| matches(s)) {
            let before = s.clone();
            s.name.clone_from(&imp.name);
            s.location = imp.location;
            s.thresholds = imp.thresholds;
            s.contact = imp.contact;
            if *s != before {
                changes.push(format!("{what}: its settings for sensor {}", s.number));
            }
            continue;
        }
        cfg.sensor_imports.retain(|x| {
            !(x.kind == kind
                && x.channel == channel
                && x.serial == serial
                && x.rom_code == rom_code)
        });
        changes.push(format!("{what}: its settings kept for when it's connected"));
        cfg.sensor_imports.push(imp);
    }
}

fn startup(v: &str) -> Option<Option<Startup>> {
    match v {
        "on" => Some(Some(Startup::On)),
        "off" => Some(Some(Startup::Off)),
        "last_known_state" => Some(Some(Startup::Last)),
        "dev_default" => Some(None),
        _ => None,
    }
}

pub struct Import {
    pub config: Config,
    /// One line per change, for the preview.
    pub changes: Vec<String>,
    pub warnings: Vec<String>,
}

/// Apply a stock config (and optionally the stock `!system`, as a model check) to `current`.
pub fn import(
    config_text: &str,
    system_text: Option<&str>,
    current: &Config,
    outlets: u8,
) -> Result<Import, String> {
    let k = parse(config_text);
    if !k.keys().any(|k| k.starts_with("bmc.rpc.")) {
        return Err(
            "this doesn't look like a stock Dominion PX configuration (no bmc.rpc keys)".into(),
        );
    }
    let mut cfg = current.clone();
    let (mut changes, mut warnings) = (Vec::new(), Vec::new());
    if let Some(sys) = system_text {
        let s = parse(sys);
        let n = (0..64)
            .filter(|i| s.contains_key(&format!("bmc.rpc.outlet._e_.{i}.name")))
            .count();
        if n != usize::from(outlets) {
            warnings.push(format!(
                "the stock system file describes {n} outlets; this unit has {outlets}"
            ));
        }
    }
    if let Some(v) = k
        .get("bmc.rpc.initstate")
        .and_then(|v| startup(v))
        .flatten()
        && v != cfg.startup_default
    {
        changes.push(format!(
            "startup default: {:?} -> {:?}",
            cfg.startup_default, v
        ));
        cfg.startup_default = v;
    }
    if let Some(v) = k
        .get("bmc.rpc.pwr_on_delay")
        .and_then(|v| v.parse::<u32>().ok())
        && v != cfg.sequence_delay_ms
    {
        changes.push(format!(
            "sequence delay: {} -> {v} ms",
            cfg.sequence_delay_ms
        ));
        cfg.sequence_delay_ms = v;
    }
    if let Some(v) = k
        .get("bmc.rpc.power_cycle_delay")
        .and_then(|v| v.parse::<u32>().ok())
        && v != cfg.cycle_delay_s
    {
        changes.push(format!("cycle delay: {} -> {v} s", cfg.cycle_delay_s));
        cfg.cycle_delay_s = v;
    }
    // The controller's temperature limits: stock sensor 244 ("CPU Temp.", raw = °C). Stock's beeper
    // sounds at any of its thresholds, so on each side the innermost one is the limit.
    let temp = |fs: [&str; 3]| {
        fs.iter()
            .filter_map(|f| k.get(&format!("bmc.sensors._e_.244.thresh.{f}")))
            .filter_map(|v| v.trim().parse::<u8>().ok())
            .map(f64::from)
            .collect::<Vec<_>>()
    };
    let c = &mut cfg.controller;
    if let Some(v) = temp(["low_noncrit", "low_crit", "low_nonrecover"])
        .into_iter()
        .reduce(f64::max)
        && v != c.temperature_low_c
    {
        changes.push(format!(
            "controller low temperature limit: {} -> {v} °C",
            c.temperature_low_c
        ));
        c.temperature_low_c = v;
    }
    if let Some(v) = temp(["up_noncrit", "up_crit", "up_nonrecover"])
        .into_iter()
        .reduce(f64::min)
        .map(|v| v.min(125.0))
        && v != c.temperature_high_c
    {
        changes.push(format!(
            "controller high temperature limit: {} -> {v} °C",
            c.temperature_high_c
        ));
        c.temperature_high_c = v;
    }
    cfg.outlets
        .resize_with(usize::from(outlets), Default::default);
    for i in 0..usize::from(outlets) {
        let n = i + 1;
        let o = &mut cfg.outlets[i];
        let get = |f: &str| k.get(&format!("bmc.rpc.outlet._e_.{i}.{f}"));
        if let Some(name) = get("name").map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let name: String = name.chars().take(32).collect();
            if name != o.name {
                changes.push(format!("outlet {n} name: {:?} -> {name:?}", o.name));
                o.name = name;
            }
        }
        if let Some(v) = get("initstate").and_then(|v| startup(v))
            && v != o.startup
        {
            if o.critical && v == Some(Startup::Off) {
                warnings.push(format!(
                    "outlet {n} is critical: its startup state stays as it is (stock's is off)"
                ));
            } else {
                changes.push(format!("outlet {n} startup: {:?} -> {v:?}", o.startup));
                o.startup = v;
            }
        }
        if let Some(v) = get("power_cycle_delay") {
            // 0 or anything unreadable: the unit's default.
            let d = v.trim().parse::<u32>().ok().filter(|&d| d > 0);
            if d != o.cycle_delay_s {
                changes.push(format!(
                    "outlet {n} cycle delay: {:?} -> {d:?}",
                    o.cycle_delay_s
                ));
                o.cycle_delay_s = d;
            }
        }
        // Outlet k's current sensor is stock sensor 8k.
        let th = |f: &str| {
            k.get(&format!("bmc.sensors._e_.{}.thresh.{f}", 8 * i))
                .and_then(|v| current_from_raw(v))
        };
        let (warn, crit) = (th("up_noncrit"), th("up_crit"));
        if (warn.is_some() || crit.is_some())
            && (warn, crit) != (o.current_warn_a, o.current_crit_a)
        {
            changes.push(format!(
                "outlet {n} current thresholds: warning {warn:?} A, critical {crit:?} A"
            ));
            o.current_warn_a = warn;
            o.current_crit_a = crit;
        }
    }
    sensors(&k, &mut cfg, &mut changes, &mut warnings);
    // Stock's altitude: metres, or feet with a conversion factor of 3048.
    if let Some(a) = k
        .get("elevation.Altitude")
        .and_then(|v| v.trim().parse::<f64>().ok())
    {
        let fact = k
            .get("elevation.Alt_conversion_fact")
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|f| (3000.0..=10000.0).contains(f))
            .unwrap_or(10000.0);
        let m = (a * fact / 10000.0).round();
        if (0.0..=10000.0).contains(&m) && m != cfg.altitude_m {
            changes.push(format!("altitude: {} -> {m} m", cfg.altitude_m));
            cfg.altitude_m = m;
        }
    }
    // Stock's timezone (an IANA name), if NeoPDU knows it.
    if let Some(name) = k
        .get("time.timezone_name")
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
    {
        if crate::tz::posix(name).is_none() {
            warnings.push(format!(
                "timezone {name:?}: not one NeoPDU knows; set it in Settings › General"
            ));
        } else if name != cfg.timezone {
            changes.push(format!("timezone: {} -> {name}", cfg.timezone));
            cfg.timezone = name.to_string();
        }
    }
    // Groups: 255 is stock's power-on sequence order; others are user groups.
    let mut groups: BTreeMap<u32, (String, Vec<u8>)> = BTreeMap::new();
    for (key, v) in &k {
        let Some(rest) = key.strip_prefix("bmc.rpc.outlet_groups._e_.") else {
            continue;
        };
        let mut it = rest.split('.');
        let Some(g) = it.next().and_then(|g| g.parse::<u32>().ok()) else {
            continue;
        };
        let entry = groups.entry(g).or_default();
        match (it.next(), it.next(), it.next()) {
            (Some("name"), None, None) => entry.0 = v.clone(),
            (Some("members"), Some("_e_"), Some(_)) => {
                if let Ok(m) = v.parse::<u8>()
                    && m < outlets
                {
                    entry.1.push(m + 1);
                }
            }
            _ => {}
        }
    }
    for (g, (name, members)) in groups {
        if members.is_empty() {
            continue;
        }
        if g == 255 {
            if members != cfg.sequence_order {
                changes.push(format!("power-on order: {members:?}"));
                cfg.sequence_order = members;
            }
        } else {
            let name = if name.is_empty() {
                format!("Group {}", g + 1)
            } else {
                name
            };
            if !cfg.groups.iter().any(|x| x.name == name) {
                changes.push(format!("group {name:?}: outlets {members:?}"));
                cfg.groups.push(Group {
                    id: String::new(),
                    name,
                    members,
                });
                cfg.normalise_groups();
            }
        }
    }
    if changes.is_empty() {
        warnings.push("nothing to change: the settings already match".into());
    }
    Ok(Import {
        config: cfg,
        changes,
        warnings,
    })
}

/// Stock's network settings (`network.*` and `time.proto.*` in `!config`) as NeoPDU's, for the first start after
/// stock's own updater installed NeoPDU (`pxd --stock-network DIR`, run by `/etc/rcS`): the unit comes back at the
/// address it had. Returns the settings and one line per decision.
/// - DHCP (or BOOTP) stays DHCP, with NeoPDU's link-local address until a lease; `none` is a static address.
/// - The hostname: the device name, else stock's DHCP hostname (`pref_hostname`, by default the serial number),
///   whichever is a valid hostname first, else `pdu`.
/// - DNS servers, and NTP servers when stock used NTP. A gateway outside the subnet, or a server that isn't
///   valid, is left out rather than losing the rest.
pub fn network(config_text: &str) -> Result<(crate::net::NetSettings, Vec<String>), String> {
    use std::net::Ipv4Addr;
    let k = parse(config_text);
    if !k.keys().any(|k| k.starts_with("network.")) {
        return Err("no network settings in this stock configuration".into());
    }
    let get = |key: &str| k.get(key).map(|v| v.trim()).filter(|v| !v.is_empty());
    let mut notes = Vec::new();
    let dhcp = match get("network.ip_auto_config_proto") {
        Some("none") => false,
        Some("dhcp") | Some("bootp") | None => true,
        Some(other) => return Err(format!("unknown address mode {other:?}")),
    };
    let mut s = crate::net::NetSettings {
        dhcp,
        ..Default::default()
    };
    let name_ok = |h: &str| {
        let t = crate::net::NetSettings {
            hostname: h.into(),
            ..Default::default()
        };
        t.validate().is_ok()
    };
    match ["network.devicename", "network.pref_hostname"]
        .iter()
        .filter_map(|key| get(key))
        .find(|h| name_ok(h))
    {
        Some(h) => s.hostname = h.into(),
        None => notes.push("hostname: stock's device name isn't a valid hostname: pdu".into()),
    }
    let ip = |key: &str| get(key).and_then(|v| v.parse::<Ipv4Addr>().ok());
    if !s.dhcp {
        let (Some(a), Some(m)) = (ip("network.ipaddr"), ip("network.netmask")) else {
            return Err("a static address without a valid address and subnet mask".into());
        };
        let m = u32::from(m);
        if m.leading_ones() + m.trailing_zeros() != 32 {
            return Err(format!(
                "subnet mask {} isn't contiguous",
                Ipv4Addr::from(m)
            ));
        }
        s.address = format!("{a}/{}", m.leading_ones());
        s.gateway = String::new();
        s.validate()
            .map_err(|e| format!("stock's static address: {e}"))?;
        if let Some(g) = get("network.gateway") {
            let mut t = s.clone();
            t.gateway = g.into();
            match t.validate() {
                Ok(()) => s = t,
                Err(e) => notes.push(format!("{e}: no gateway")),
            }
        }
    }
    for key in ["network.dns_ip_1", "network.dns_ip_2"] {
        match get(key) {
            Some(v) if v.parse::<Ipv4Addr>().is_ok() => s.dns.push(v.into()),
            Some(v) => notes.push(format!("DNS server {v:?} isn't an IPv4 address: left out")),
            None => {}
        }
    }
    if get("time.proto._c_") == Some("ntp") {
        for key in ["time.proto.ntp.server_1", "time.proto.ntp.server_2"] {
            let Some(v) = get(key) else { continue };
            let mut t = s.clone();
            t.ntp.push(v.into());
            match t.validate() {
                Ok(()) => s = t,
                Err(_) => notes.push(format!("NTP server {v:?} isn't valid: left out")),
            }
        }
    }
    s.validate()?;
    notes.insert(
        0,
        format!(
            "{}, {}{}{}{}",
            s.hostname,
            if s.dhcp {
                "DHCP".to_string()
            } else {
                format!("static {}", s.address)
            },
            if s.gateway.is_empty() {
                String::new()
            } else {
                format!(" via {}", s.gateway)
            },
            if s.dns.is_empty() {
                String::new()
            } else {
                format!(", DNS {}", s.dns.join(" "))
            },
            if s.ntp.is_empty() {
                String::new()
            } else {
                format!(", NTP {}", s.ntp.join(" "))
            },
        ),
    );
    Ok((s, notes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stock's network and time keys as it writes them (sorted, prefix-compressed), for a unit on a
    /// static address.
    const NET_STATIC: &str = "network.devicename=rack-pdu-1\n\
.dns_ip_1=192.0.2.53\n\
.dns_ip_2=\n\
.eth_duplex=auto\n\
.eth_speed=auto\n\
.gateway=192.0.2.1\n\
.ip_auto_config_proto=none\n\
.ipaddr=192.0.2.13\n\
.netmask=255.255.255.0\n\
.pref_hostname=ADK0000000\n\
time.apply_dst=no\n\
.proto._c_=ntp\n\
..ntp.server_1=192.0.2.123\n\
...server_1_from_dhcp=yes\n\
...server_2=ntp.example\n\
...use_dhcp_supplied_ntp=yes\n\
.timezone_name=Europe/London\n";

    #[test]
    fn a_static_address_comes_across() {
        let (s, notes) = network(NET_STATIC).unwrap();
        assert_eq!(s.hostname, "rack-pdu-1");
        assert!(!s.dhcp);
        assert_eq!(s.address, "192.0.2.13/24");
        assert_eq!(s.gateway, "192.0.2.1");
        assert_eq!(s.dns, ["192.0.2.53"]);
        assert_eq!(s.ntp, ["192.0.2.123", "ntp.example"]);
        assert_eq!(
            notes,
            [
                "rack-pdu-1, static 192.0.2.13/24 via 192.0.2.1, DNS 192.0.2.53, NTP 192.0.2.123 ntp.example"
            ]
        );
        // What rcS reads back.
        assert_eq!(crate::net::NetSettings::parse(&s.to_file()).unwrap(), s);
    }

    #[test]
    fn dhcp_stays_dhcp_with_the_link_local_fallback() {
        let cfg = NET_STATIC
            .replace(".ip_auto_config_proto=none", ".ip_auto_config_proto=dhcp")
            .replace(
                "network.devicename=rack-pdu-1",
                "network.devicename=Rack PDU 1",
            )
            .replace(".proto._c_=ntp", ".proto._c_=local");
        let (s, _) = network(&cfg).unwrap();
        assert!(s.dhcp);
        assert_eq!(s.address, crate::net::NetSettings::default().address);
        assert_eq!(s.gateway, "");
        // The device name isn't a hostname: stock's DHCP hostname instead.
        assert_eq!(s.hostname, "ADK0000000");
        assert_eq!(s.dns, ["192.0.2.53"]);
        assert!(s.ntp.is_empty(), "stock set the time by hand");
        let (s, _) =
            network(&cfg.replace(".ip_auto_config_proto=dhcp", ".ip_auto_config_proto=bootp"))
                .unwrap();
        assert!(s.dhcp);
        let (s, notes) =
            network(&cfg.replace(".pref_hostname=ADK0000000", ".pref_hostname=")).unwrap();
        assert_eq!(s.hostname, "pdu");
        assert!(notes[1].contains("hostname"));
    }

    #[test]
    fn what_doesnt_fit_is_left_out_or_refused() {
        let (s, notes) =
            network(&NET_STATIC.replace(".gateway=192.0.2.1", ".gateway=198.51.100.1")).unwrap();
        assert_eq!(
            (s.address.as_str(), s.gateway.as_str()),
            ("192.0.2.13/24", "")
        );
        assert!(notes[1].contains("no gateway"), "{notes:?}");
        let (s, notes) =
            network(&NET_STATIC.replace("...server_2=ntp.example", "...server_2=bad name"))
                .unwrap();
        assert_eq!(s.ntp, ["192.0.2.123"]);
        assert!(notes[1].contains("NTP server"), "{notes:?}");
        for bad in [
            NET_STATIC.replace(".netmask=255.255.255.0", ".netmask=255.0.255.0"),
            NET_STATIC.replace(".ipaddr=192.0.2.13", ".ipaddr="),
            NET_STATIC.replace(".ipaddr=192.0.2.13", ".ipaddr=192.0.2.0"),
            NET_STATIC.replace(".ip_auto_config_proto=none", ".ip_auto_config_proto=pppoe"),
            "bmc.rpc.initstate=on\n".into(),
        ] {
            assert!(network(&bad).is_err(), "{bad}");
        }
    }

    /// The shape of the desk unit's real !config (same keys and compression; illustrative values,
    /// plus secret-looking keys that must never come out).
    const SAMPLE: &str = "bmc.lan.rcmpp_mcs_priv_level._e_.0=4\n\
....1=4\n\
.rpc.initstate=last_known_state\n\
..outlet._e_.0.initstate=dev_default\n\
.....name=JMDESK Desktop Workstation\n\
.....power_cycle_delay=\n\
.....state=yes\n\
....1.initstate=on\n\
.....name=Monitors\n\
.....power_cycle_delay=5\n\
.....state=yes\n\
....3.state=no\n\
..outlet_groups._e_.2.members._e_.0=3\n\
.......1=4\n\
.....name=Lab\n\
....255.members._e_.0=2\n\
.......1=0\n\
.......2=1\n\
......_s_=3\n\
..power_cycle_delay=10\n\
..pwr_on_delay=500\n\
.sensors._e_.0.hysteresis=0\n\
....thresh.up_crit=178\n\
.....up_noncrit=175\n\
...8.thresh.up_crit=255\n\
...244.hysteresis=1\n\
....thresh.low_crit=12\n\
.....low_noncrit=15\n\
.....low_nonrecover=0\n\
.....up_crit=80\n\
.....up_noncrit=60\n\
.....up_nonrecover=90\n\
snmp.read_community=SECRET3\n\
user._e_.0.pw_hash=SECRETHASH\n\
...sha256_hash=SECRET2\n";

    #[test]
    fn decompresses_and_drops_secrets() {
        let k = parse(SAMPLE);
        assert_eq!(
            k.get("bmc.rpc.outlet._e_.0.name").map(String::as_str),
            Some("JMDESK Desktop Workstation")
        );
        assert_eq!(
            k.get("bmc.rpc.outlet._e_.1.power_cycle_delay")
                .map(String::as_str),
            Some("5")
        );
        assert_eq!(
            k.get("bmc.rpc.outlet_groups._e_.2.members._e_.1")
                .map(String::as_str),
            Some("4")
        );
        assert_eq!(
            k.get("bmc.rpc.outlet_groups._e_.255.members._s_")
                .map(String::as_str),
            Some("3")
        );
        assert_eq!(
            k.get("bmc.sensors._e_.0.thresh.up_noncrit")
                .map(String::as_str),
            Some("175")
        );
        assert!(
            k.values().all(|v| !v.contains("SECRET")),
            "secrets never parsed"
        );
        assert_eq!(
            k.get("bmc.rpc.pwr_on_delay").map(String::as_str),
            Some("500"),
            "pwr is not pw"
        );
        assert!(
            is_secret("user._e_.0.pw_encr")
                && is_secret("ldap.bind_password")
                && is_secret("snmp.v3.privkey")
        );
        assert!(
            !is_secret("bmc.rpc.outlet._e_.0.power_cycle_delay")
                && !is_secret("bmc.sensors._e_.0.thresh.up_crit")
        );
    }

    #[test]
    fn imports_outlets_delays_order_groups_thresholds() {
        let cur = Config::for_outlets("8x1", 8);
        let i = import(SAMPLE, None, &cur, 8).unwrap();
        let c = &i.config;
        assert_eq!(c.outlets[0].name, "JMDESK Desktop Workstation");
        assert_eq!(c.outlets[0].startup, None);
        assert_eq!(c.outlets[1].startup, Some(Startup::On));
        assert_eq!(c.outlets[1].cycle_delay_s, Some(5));
        assert_eq!(
            (c.startup_default, c.cycle_delay_s, c.sequence_delay_ms),
            (Startup::Last, 10, 500)
        );
        assert_eq!(c.sequence_order, vec![3, 1, 2]);
        assert_eq!(c.groups.len(), 1);
        assert_eq!(
            (c.groups[0].name.as_str(), c.groups[0].members.clone()),
            ("Lab", vec![4, 5])
        );
        assert_eq!(
            (c.outlets[0].current_warn_a, c.outlets[0].current_crit_a),
            (Some(8.61), Some(9.29))
        );
        assert_eq!(c.outlets[1].current_crit_a, None, "255 = no threshold");
        assert_eq!(
            (
                c.controller.temperature_low_c,
                c.controller.temperature_high_c
            ),
            (15.0, 60.0),
            "the innermost of stock's three thresholds on each side"
        );
        assert!(i.changes.iter().any(|l| l.contains("Monitors")));
        let again = import(SAMPLE, None, c, 8).unwrap();
        assert!(again.changes.is_empty(), "idempotent: {:?}", again.changes);
    }

    #[test]
    fn rejects_other_files_and_checks_the_model() {
        assert!(import("hello=world\n", None, &Config::for_outlets("8x1", 8), 8).is_err());
        let sys = "bmc.rpc.outlet._e_.0.name=Outlet 1\n......label=1\n";
        let i = import(SAMPLE, Some(sys), &Config::for_outlets("8x1", 8), 8).unwrap();
        assert!(i.warnings.iter().any(|w| w.contains("1 outlets")));
    }
    #[test]
    fn a_critical_outlet_keeps_its_startup_state() {
        let mut cur = Config::for_outlets("8x1", 8);
        cur.outlets[2].critical = true;
        let text = "bmc.rpc.outlet._e_.2.initstate=off\nbmc.rpc.outlet._e_.3.initstate=off\n";
        let i = import(text, None, &cur, 8).unwrap();
        assert_eq!(i.config.outlets[2].startup, None);
        assert_eq!(i.config.outlets[3].startup, Some(Startup::Off));
        assert!(
            i.warnings
                .iter()
                .any(|w| w.starts_with("outlet 3 is critical")),
            "{:?}",
            i.warnings
        );
        assert!(i.config.validate(8).is_ok());
    }
    #[test]
    fn imports_external_sensors_and_the_altitude() {
        let rom = crate::onewire::rom_code("28-0316a2795cff").unwrap();
        // Uncompressed keys (no leading dots) parse as they are.
        let text = format!(
            "bmc.rpc.initstate=on\n\
bmc.sensors._e_.196.hysteresis=4\n\
bmc.sensors._e_.196.thresh.low_crit=70\n\
bmc.sensors._e_.196.thresh.low_noncrit=76\n\
bmc.sensors._e_.196.thresh.low_nonrecover=0\n\
bmc.sensors._e_.196.thresh.up_crit=120\n\
bmc.sensors._e_.196.thresh.up_noncrit=110\n\
bmc.sensors._e_.196.thresh.up_nonrecover=255\n\
bmc.sensors._e_.197.hysteresis=63\n\
bmc.sensors._e_.197.thresh.up_crit=150\n\
contact_closure._e_.CC24C1223344.normal_state_2=1\n\
elevation.Alt_conversion_fact=3048\n\
elevation.Altitude=1000\n\
extsens._e_.0.channel_num=1\n\
extsens._e_.0.ipmi_sensor_num=196\n\
extsens._e_.0.name=Rack inlet \n\
extsens._e_.0.serial_num=AEI1FA0B0C2D\n\
extsens._e_.0.type=0\n\
extsens._e_.0.x_coordinate=Rack 3\n\
extsens._e_.0.y_coordinate=0\n\
extsens._e_.0.z_coordinate=40\n\
extsens._e_.1.channel_num=1\n\
extsens._e_.1.ipmi_sensor_num=197\n\
extsens._e_.1.name=AirPressure PJ82A1102030 \n\
extsens._e_.1.serial_num=PJ82A1102030\n\
extsens._e_.1.type=3\n\
extsens._e_.1.x_coordinate=0\n\
extsens._e_.1.y_coordinate=0\n\
extsens._e_.1.z_coordinate=0\n\
extsens._e_.2.channel_num=2\n\
extsens._e_.2.ipmi_sensor_num=198\n\
extsens._e_.2.name=Smoke\n\
extsens._e_.2.serial_num=CC24C1223344\n\
extsens._e_.2.sub_type=Smoke Detection\n\
extsens._e_.2.type=2\n\
extsens._e_.3.serial_num=NA\n\
extsens._e_.3.type=0\n\
extsens._e_.4.name=Inlet probe\n\
extsens._e_.4.rom_code={rom}\n\
extsens._e_.4.serial_num=NA\n\
extsens._e_.4.type=0\n\
time.apply_dst=no\n\
.timezone_name=Europe/London\n"
        );
        let mut current = Config::for_outlets("8x1", 8);
        // The humidity sensor's temperature is known here already.
        current.sensors.push(crate::config::SensorConfig {
            id: "26-00000186a3c1-temperature".into(),
            number: 1,
            kind: Kind::Temperature,
            channel: 1,
            serial: "AEI1FA0B0C2D".into(),
            name: "Temperature AEI1FA0B0C2D".into(),
            location: Location::default(),
            thresholds: Thresholds::stock(Kind::Temperature),
            contact: None,
        });
        let i = import(&text, None, &current, 8).unwrap();
        let c = &i.config;
        c.validate(8).unwrap();
        assert_eq!(c.altitude_m, 305.0, "1000 ft");
        assert_eq!(c.timezone, "Europe/London");
        assert!(
            i.changes
                .iter()
                .any(|l| l == "timezone: UTC -> Europe/London")
        );
        let unknown = import(
            &text.replace("Europe/London", "Mars/Olympus_Mons"),
            None,
            &current,
            8,
        )
        .unwrap();
        assert_eq!(unknown.config.timezone, "UTC");
        assert!(
            unknown
                .warnings
                .iter()
                .any(|w| w.contains("Mars/Olympus_Mons"))
        );
        let t = &c.sensors[0];
        assert_eq!(
            (
                t.name.as_str(),
                t.location.x.as_str(),
                t.location.y.as_str(),
                t.location.z.as_str()
            ),
            ("Rack inlet", "Rack 3", "0", "40")
        );
        let th = t.thresholds.as_ref().unwrap();
        assert_eq!(
            (
                th.lower_critical,
                th.lower_warning,
                th.upper_warning,
                th.upper_critical,
                th.hysteresis
            ),
            (Some(15.0), Some(18.0), Some(35.0), Some(40.0), 2.0)
        );
        assert_eq!(c.sensor_imports.len(), 3, "{:?}", c.sensor_imports);
        let p = &c.sensor_imports[0];
        assert_eq!(
            (p.number, p.kind, p.name.as_str()),
            (Some(2), Kind::AirPressure, "AirPressure PJ82A1102030")
        );
        assert_eq!(p.location, Location::default(), "stock's 0, 0, 0");
        assert_eq!(
            p.thresholds,
            Thresholds::stock(Kind::AirPressure),
            "five of six thresholds: stock's defaults"
        );
        assert!(
            i.warnings
                .iter()
                .any(|w| w.contains("stock sensor 2") && w.contains("63 Pa")),
            "{:?}",
            i.warnings
        );
        let k = &c.sensor_imports[1];
        assert_eq!((k.channel, k.thresholds.is_none()), (2, true));
        assert_eq!(
            k.contact,
            Some(ContactSettings {
                kind: ContactType::Smoke,
                normal: NormalState::Closed
            })
        );
        assert!(
            i.warnings
                .iter()
                .any(|w| w.contains("stock sensor 4") && w.contains("skipped"))
        );
        assert_eq!(c.sensor_imports[2].rom_code.as_deref(), Some(rom.as_str()));
        assert!(
            i.changes
                .iter()
                .any(|x| x.contains("stock sensor 1") && x.contains("sensor 1")),
            "{:?}",
            i.changes
        );
        // Imported again: replaced, not doubled.
        let again = import(&text, None, c, 8).unwrap();
        assert_eq!(again.config.sensor_imports.len(), 3);
    }
}
