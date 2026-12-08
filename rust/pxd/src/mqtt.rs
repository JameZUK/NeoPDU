//! MQTT 3.1.1 for Home Assistant. A small client of our own:
//! connect (with an "offline" will), subscribe to the command topics, publish retained discovery
//! configs and availability, then outlet and inlet state as JSON (on every switch, and every
//! `interval_s` for the meters). Reconnects with backoff; settings changes restart the session.
//!
//! Topics, with `base/node` = e.g. `pdu/pdu-desk`:
//! - `base/node/status`: `online` / `offline` (retained, the will)
//! - `base/node/outlet/<n>/state`: `{"state":"ON","power":15.1,"current":0.28,...}` (retained)
//! - `base/node/outlet/<n>/set`: `ON`, `OFF`, `CYCLE` or `IDENTIFY` (the LED blinks for 30 s; only if switching
//!   is allowed)
//! - `base/node/group/<id>/state`: `{"state":"ON","on":2,"members":[4,5],"power":...}` (retained;
//!   `ON` if any member is on)
//! - `base/node/group/<id>/set`: `ON`, `OFF`, `CYCLE` or `IDENTIFY` (only if MQTT may switch every member)
//! - `base/node/inlet/state`
//! - `base/node/inlet/stats`, `base/node/outlet/<n>/stats`: statistics (`stats.rs`), `{"avg_24h":43.9,
//!   "min_24h":13.1,"peak_24h":73.4,"energy_24h":1.054,"energy_7d":7.12,"change_24h":6.6,"change_7d":-0.7,
//!   "trend":0.12,"month_kwh":30.24,"month_cost":7.56}`: watts and kWh over the last 24 hours and 7 days, the
//!   change in % on the 24 hours and 7 days before, the daily average's trend (W a day) and a 30-day month at
//!   the last week's rate (null where there isn't the history for it). Retained; every 5 minutes, when
//!   changed. In Home Assistant the outlets' statistics are disabled until enabled (20 outlets would add 200
//!   entities), the inlet's enabled; the cost only with a price and a currency set.
//! - `base/node/controller/state`: `{"temperature":37.5,"alarm":"OFF","beeper":"OFF","alarms":[],
//!   "silenced":false}` (retained; at once when an alarm or the beeper changes, the temperature every
//!   interval)
//! - `base/node/beeper/set`: `SILENCE` or `TEST`. Always listened for: neither can switch power, and a
//!   silenced alarm stays listed.
//! - `base/node/sensor/<id>/state`: an external sensor, `{"value":23.4,"unit":"°C","status":"normal",
//!   "alarm":"OFF","input":null,"connected":true,...}` (retained; at once when its status, input or name
//!   changes, the value every interval). In Home Assistant a measurement is a sensor plus an alarm
//!   binary_sensor; a contact is a binary_sensor, on in alarm. Both unavailable while the sensor is.
//! - `<discovery>/switch|binary_sensor|button|sensor/<node>/.../config`: Home Assistant discovery
//!
//! Commands are the same as the API's (`POST /outlets/{n}/actions`, `POST /groups/{id}/actions`),
//! and go through the same engine. Retained commands are ignored: the broker would replay them at
//! every connect. State payloads that haven't changed aren't sent again.
use crate::config::{Group, MqttSettings};
use crate::engine::{Command, Shared, Update};
use crate::model::State;
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

const KEEPALIVE: u16 = 60;
/// How often the statistics (`<base>/.../stats`) are worked out and published (when changed).
const STATS_EVERY: Duration = Duration::from_secs(300);

/// Encode an MQTT "remaining length".
fn varint(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

fn str16(s: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s);
}

fn packet(first: u8, body: &[u8]) -> Vec<u8> {
    let mut p = vec![first];
    varint(body.len(), &mut p);
    p.extend_from_slice(body);
    p
}

pub fn connect_packet(
    client_id: &str,
    will_topic: &str,
    user: Option<&str>,
    pass: Option<&str>,
) -> Vec<u8> {
    let mut b = Vec::new();
    str16(b"MQTT", &mut b);
    b.push(4); // 3.1.1
    let mut flags = 0x02 | 0x04 | 0x20; // clean session, will, will retain (QoS 0)
    if user.is_some() {
        flags |= 0x80;
    }
    if user.is_some() && pass.is_some() {
        flags |= 0x40;
    }
    b.push(flags);
    b.extend_from_slice(&KEEPALIVE.to_be_bytes());
    str16(client_id.as_bytes(), &mut b);
    str16(will_topic.as_bytes(), &mut b);
    str16(b"offline", &mut b);
    if let Some(u) = user {
        str16(u.as_bytes(), &mut b);
        if let Some(p) = pass {
            str16(p.as_bytes(), &mut b);
        }
    }
    packet(0x10, &b)
}

pub fn publish_packet(topic: &str, payload: &[u8], retain: bool) -> Vec<u8> {
    let mut b = Vec::new();
    str16(topic.as_bytes(), &mut b);
    b.extend_from_slice(payload);
    packet(0x30 | u8::from(retain), &b)
}

fn subscribe_packet(id: u16, filter: &str) -> Vec<u8> {
    let mut b = id.to_be_bytes().to_vec();
    str16(filter.as_bytes(), &mut b);
    b.push(0);
    packet(0x82, &b)
}

/// Read one packet: (first byte, body). `Ok(None)` on a read timeout before any byte.
pub fn read_packet(s: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut first = [0u8];
    match s.read(&mut first) {
        Ok(0) => {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "broker closed",
            ));
        }
        Ok(_) => {}
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    }
    let (mut len, mut mult) = (0usize, 1usize);
    for _ in 0..4 {
        let mut b = [0u8];
        s.read_exact(&mut b)?;
        len += usize::from(b[0] & 0x7f) * mult;
        mult *= 128;
        if b[0] & 0x80 == 0 {
            break;
        }
    }
    if len > 64 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "packet too large",
        ));
    }
    let mut body = vec![0u8; len];
    s.read_exact(&mut body)?;
    Ok(Some((first[0], body)))
}

/// Topic and payload of a PUBLISH body (QoS 0 or 1).
pub fn parse_publish(first: u8, body: &[u8]) -> Option<(String, Vec<u8>)> {
    let tl = usize::from(u16::from_be_bytes([*body.first()?, *body.get(1)?]));
    let topic = String::from_utf8(body.get(2..2 + tl)?.to_vec()).ok()?;
    let start = 2 + tl + if (first >> 1) & 3 > 0 { 2 } else { 0 };
    Some((topic, body.get(start..)?.to_vec()))
}

fn r(x: f64, d: i32) -> f64 {
    let m = 10f64.powi(d);
    (x * m).round() / m
}

fn outlet_json(o: &crate::model::OutletState) -> Value {
    json!({
        "state": if o.on { "ON" } else { "OFF" },
        "power": r(o.power_w, 1), "apparent": r(o.apparent_va, 1), "current": r(o.current_a, 3),
        "voltage": r(o.voltage_v, 0), "pf": r(o.power_factor, 3), "energy": r(o.energy_wh, 1),
        "alarm": o.alarm, "name": o.name, "pending": o.pending,
    })
}

/// A group's state: `ON` if any member is on (so `OFF` always means every member is off), with
/// how many are on and their summed meters.
fn group_json(g: &Group, s: &State) -> Value {
    let members: Vec<&crate::model::OutletState> = g
        .members
        .iter()
        .filter_map(|&n| s.outlets.get(usize::from(n).wrapping_sub(1)))
        .collect();
    let on = members.iter().filter(|o| o.on).count();
    json!({
        "state": if on > 0 { "ON" } else { "OFF" },
        "on": on, "members": g.members, "name": g.name,
        "pending": members.iter().any(|o| o.pending.is_some()),
        "power": r(members.iter().map(|o| o.power_w).sum(), 1),
        "current": r(members.iter().map(|o| o.current_a).sum(), 3),
    })
}

/// What changes a group's, outlet's or sensor's state at once (the meters wait for the interval).
fn switching_part(v: &Value) -> (Value, Value, Value, Value) {
    (
        v["state"].clone(),
        v["pending"].clone(),
        v["name"].clone(),
        // A sensor's status covers its alarm; its input and whether it's connected change it too.
        json!([v["alarm"], v["status"], v["input"], v["connected"]]),
    )
}

fn controller_json(s: &State) -> Value {
    let c = &s.controller;
    let a = &c.beeper.alarms;
    json!({
        "temperature": c.temperature_c,
        "alarm": if a.is_empty() { "OFF" } else { "ON" },
        "beeper": if c.beeper.on { "ON" } else { "OFF" },
        "alarms": a.iter().map(|x| x.message.as_str()).collect::<Vec<_>>(),
        "silenced": !a.is_empty() && a.iter().all(|x| x.silenced),
    })
}

/// What a beeper command asks for.
#[derive(Debug, PartialEq)]
pub enum BeeperAction {
    Silence,
    Test,
}

/// A command from `<base>/<node>/beeper/set`; `None` for any other topic.
pub fn beeper_command(
    m: &MqttSettings,
    topic: &str,
    payload: &[u8],
) -> Option<Result<BeeperAction, String>> {
    if topic != format!("{}/{}/beeper/set", m.base_topic, m.node_id) {
        return None;
    }
    Some(
        match String::from_utf8_lossy(payload)
            .trim()
            .to_ascii_uppercase()
            .as_str()
        {
            "SILENCE" => Ok(BeeperAction::Silence),
            "TEST" => Ok(BeeperAction::Test),
            p => Err(format!("beeper: unknown command {p:?}")),
        },
    )
}

/// An external sensor's state. `alarm` is ON for any status but normal and unavailable.
fn sensor_json(x: &crate::model::SensorState) -> Value {
    use crate::model::SensorStatus;
    json!({
        "value": x.value, "unit": x.unit, "status": x.status, "input": x.input, "connected": x.connected,
        "alarm": if matches!(x.status, SensorStatus::Normal | SensorStatus::Unavailable) { "OFF" } else { "ON" },
        "name": x.name, "number": x.number,
    })
}

fn inlet_json(s: &State) -> Value {
    let i = &s.inlet;
    json!({
        "power": r(i.power_w, 1), "apparent": r(i.apparent_va, 1), "current": r(i.current_a, 3), "voltage": r(i.voltage_v, 0),
        "frequency": i.frequency_hz, "pf": r(i.power_factor, 3), "energy": r(i.energy_wh, 1),
    })
}

/// MQTT may switch outlet `n`.
fn may_switch(m: &MqttSettings, n: u8) -> bool {
    m.allow_switching && m.switch_outlets.as_ref().is_none_or(|l| l.contains(&n))
}

/// MQTT may switch group `g`: every member, the same rule as for a user in the API.
fn may_switch_group(m: &MqttSettings, g: &Group) -> bool {
    !g.members.is_empty() && g.members.iter().all(|&n| may_switch(m, n))
}

/// Home Assistant discovery: (topic, retained JSON) for every entity. Each outlet and group is a
/// switch (a binary_sensor if MQTT may not switch it) with a Cycle button, and meters as sensors.
/// `money`: the currency, when a price per kWh is set too (the projected cost's entity).
pub fn discovery(
    m: &MqttSettings,
    s: &State,
    groups: &[Group],
    firmware: &str,
    money: Option<&str>,
) -> Vec<(String, String)> {
    let (node, base, disc) = (
        &m.node_id,
        format!("{}/{}", m.base_topic, m.node_id),
        &m.discovery_prefix,
    );
    let device = json!({
        "identifiers": [format!("pxd_{node}")],
        "name": format!("NeoPDU {node}"),
        "manufacturer": "Raritan (NeoPDU firmware)",
        "model": crate::hardware::product(&s.model),
        "sw_version": firmware,
    });
    let avail = format!("{base}/status");
    let sensors: [(&str, &str, Option<&str>, &str, &str); 5] = [
        ("power", "Power", Some("W"), "power", "measurement"),
        ("current", "Current", Some("A"), "current", "measurement"),
        ("voltage", "Voltage", Some("V"), "voltage", "measurement"),
        ("energy", "Energy", Some("Wh"), "energy", "total_increasing"),
        ("pf", "Power factor", None, "power_factor", "measurement"),
    ];
    let mut out = Vec::new();
    // A switch (or a read-only binary_sensor), and Cycle and Identify buttons, for one outlet or group.
    let switchable = |out: &mut Vec<(String, String)>,
                      key: &str,
                      name: &str,
                      topic: &str,
                      can: bool,
                      icon: &str,
                      attrs: Option<&str>| {
        let st = format!("{topic}/state");
        let mut sw = json!({
            "name": name, "unique_id": format!("{node}_{key}"), "state_topic": st,
            "value_template": "{{ value_json.state }}", "availability_topic": avail, "device": device,
            "icon": icon, "payload_on": "ON", "payload_off": "OFF",
        });
        if let Some(t) = attrs {
            sw["json_attributes_topic"] = json!(st);
            sw["json_attributes_template"] = json!(t);
        }
        if can {
            sw["command_topic"] = json!(format!("{topic}/set"));
            sw["state_on"] = json!("ON");
            sw["state_off"] = json!("OFF");
            out.push((format!("{disc}/switch/{node}/{key}/config"), sw.to_string()));
            let b = json!({
                "name": format!("{name} Cycle"), "unique_id": format!("{node}_{key}_cycle"),
                "command_topic": format!("{topic}/set"), "payload_press": "CYCLE",
                "availability_topic": avail, "device": device, "device_class": "restart",
            });
            out.push((
                format!("{disc}/button/{node}/{key}_cycle/config"),
                b.to_string(),
            ));
            let b = json!({
                "name": format!("{name} Identify"), "unique_id": format!("{node}_{key}_identify"),
                "command_topic": format!("{topic}/set"), "payload_press": "IDENTIFY",
                "availability_topic": avail, "device": device, "device_class": "identify",
                "entity_category": "diagnostic",
            });
            out.push((
                format!("{disc}/button/{node}/{key}_identify/config"),
                b.to_string(),
            ));
        } else {
            sw["device_class"] = json!("power");
            out.push((
                format!("{disc}/binary_sensor/{node}/{key}/config"),
                sw.to_string(),
            ));
        }
    };
    for o in &s.outlets {
        let topic = format!("{base}/outlet/{}", o.n);
        switchable(
            &mut out,
            &format!("outlet{}", o.n),
            &o.name,
            &topic,
            may_switch(m, o.n),
            "mdi:power-socket-eu",
            None,
        );
        let st = format!("{topic}/state");
        for (key, label, unit, dc, sc) in sensors {
            let mut c = json!({
                "name": format!("{} {label}", o.name), "unique_id": format!("{node}_outlet{}_{key}", o.n),
                "state_topic": st, "value_template": format!("{{{{ value_json.{key} }}}}"),
                "device_class": dc, "state_class": sc, "availability_topic": avail, "device": device,
            });
            if let Some(u) = unit {
                c["unit_of_measurement"] = json!(u);
            }
            out.push((
                format!("{disc}/sensor/{node}/outlet{}_{key}/config", o.n),
                c.to_string(),
            ));
        }
        stats_discovery(
            &mut out,
            &Where {
                disc,
                node,
                avail: &avail,
                device: &device,
            },
            &format!("outlet{}", o.n),
            &o.name,
            &format!("{topic}/stats"),
            false,
            money,
        );
    }
    for g in groups {
        let topic = format!("{base}/group/{}", g.id);
        let key = format!("group_{}", g.id.replace('-', "_"));
        switchable(
            &mut out,
            &key,
            &g.name,
            &topic,
            may_switch_group(m, g),
            "mdi:power-socket-eu",
            Some(r#"{{ {"outlets_on": value_json.on, "outlets": value_json.members} | tojson }}"#),
        );
        for (k, label, unit, dc) in [
            ("power", "Power", "W", "power"),
            ("current", "Current", "A", "current"),
        ] {
            let c = json!({
                "name": format!("{} {label}", g.name), "unique_id": format!("{node}_{key}_{k}"),
                "state_topic": format!("{topic}/state"), "value_template": format!("{{{{ value_json.{k} }}}}"),
                "device_class": dc, "state_class": "measurement", "unit_of_measurement": unit,
                "availability_topic": avail, "device": device,
            });
            out.push((
                format!("{disc}/sensor/{node}/{key}_{k}/config"),
                c.to_string(),
            ));
        }
    }
    let ist = format!("{base}/inlet/state");
    for (key, label, unit, dc, sc) in sensors.iter().copied().chain([(
        "frequency",
        "Frequency",
        Some("Hz"),
        "frequency",
        "measurement",
    )]) {
        let mut c = json!({
            "name": format!("Inlet {label}"), "unique_id": format!("{node}_inlet_{key}"), "state_topic": ist,
            "value_template": format!("{{{{ value_json.{key} }}}}"), "device_class": dc, "state_class": sc,
            "availability_topic": avail, "device": device,
        });
        if let Some(u) = unit {
            c["unit_of_measurement"] = json!(u);
        }
        out.push((
            format!("{disc}/sensor/{node}/inlet_{key}/config",),
            c.to_string(),
        ));
    }
    stats_discovery(
        &mut out,
        &Where {
            disc,
            node,
            avail: &avail,
            device: &device,
        },
        "inlet",
        "Inlet",
        &format!("{base}/inlet/stats"),
        true,
        money,
    );
    // The controller: its temperature, an alarm (a problem while any stands), and the beeper.
    let cst = format!("{base}/controller/state");
    out.push((
        format!("{disc}/sensor/{node}/controller_temperature/config"),
        json!({
            "name": "Controller temperature", "unique_id": format!("{node}_controller_temperature"),
            "state_topic": cst, "value_template": "{{ value_json.temperature }}",
            "device_class": "temperature", "state_class": "measurement", "unit_of_measurement": "°C",
            "entity_category": "diagnostic", "availability_topic": avail, "device": device,
        })
        .to_string(),
    ));
    out.push((
        format!("{disc}/binary_sensor/{node}/alarm/config"),
        json!({
            "name": "Alarm", "unique_id": format!("{node}_alarm"), "state_topic": cst,
            "value_template": "{{ value_json.alarm }}", "payload_on": "ON", "payload_off": "OFF",
            "device_class": "problem", "json_attributes_topic": cst,
            "json_attributes_template": r#"{{ {"alarms": value_json.alarms, "beeper": value_json.beeper, "silenced": value_json.silenced} | tojson }}"#,
            "availability_topic": avail, "device": device,
        })
        .to_string(),
    ));
    for (key, name, press, icon, category) in [
        (
            "beeper_silence",
            "Silence beeper",
            "SILENCE",
            "mdi:volume-off",
            None,
        ),
        (
            "beeper_test",
            "Test beeper",
            "TEST",
            "mdi:bullhorn",
            Some("diagnostic"),
        ),
    ] {
        let mut b = json!({
            "name": name, "unique_id": format!("{node}_{key}"), "command_topic": format!("{base}/beeper/set"),
            "payload_press": press, "icon": icon, "availability_topic": avail, "device": device,
        });
        if let Some(c) = category {
            b["entity_category"] = json!(c);
        }
        out.push((format!("{disc}/button/{node}/{key}/config"), b.to_string()));
    }
    // External sensors: unavailable while pxd is offline, or the sensor is.
    use crate::config::ContactType;
    use crate::onewire::Kind;
    for x in &s.sensors {
        let key = format!("sensor_{}", x.id.replace('-', "_"));
        let st = format!("{base}/sensor/{}/state", x.id);
        let availability = json!([
            {"topic": avail},
            {"topic": st, "value_template": "{{ 'offline' if value_json.status == 'unavailable' else 'online' }}"},
        ]);
        let attrs = r#"{{ {"status": value_json.status, "input": value_json.input, "number": value_json.number} | tojson }}"#;
        let alarm = |name: String, key: &str, dc: &str| {
            json!({
                "name": name, "unique_id": format!("{node}_{key}"), "state_topic": st,
                "value_template": "{{ value_json.alarm }}", "payload_on": "ON", "payload_off": "OFF",
                "device_class": dc, "json_attributes_topic": st, "json_attributes_template": attrs,
                "availability": availability, "availability_mode": "all", "device": device,
            })
        };
        if x.kind == Kind::Contact {
            let dc = match x.contact.as_ref().map(|c| c.kind) {
                Some(ContactType::Smoke) => "smoke",
                Some(ContactType::Water) => "moisture",
                Some(ContactType::Vibration) => "vibration",
                _ => "problem",
            };
            out.push((
                format!("{disc}/binary_sensor/{node}/{key}/config"),
                alarm(x.name.clone(), &key, dc).to_string(),
            ));
            continue;
        }
        let dc = match x.kind {
            Kind::Temperature => "temperature",
            Kind::Humidity => "humidity",
            Kind::AirPressure => "pressure",
            _ => "speed",
        };
        out.push((
            format!("{disc}/sensor/{node}/{key}/config"),
            json!({
                "name": x.name, "unique_id": format!("{node}_{key}"), "state_topic": st,
                "value_template": "{{ value_json.value }}", "device_class": dc, "state_class": "measurement",
                "unit_of_measurement": x.unit, "json_attributes_topic": st, "json_attributes_template": attrs,
                "availability": availability, "availability_mode": "all", "device": device,
            })
            .to_string(),
        ));
        out.push((
            format!("{disc}/binary_sensor/{node}/{key}_alarm/config"),
            alarm(
                format!("{} Alarm", x.name),
                &format!("{key}_alarm"),
                "problem",
            )
            .to_string(),
        ));
    }
    out
}

/// The retained state topics published for `s` and `groups` under `base`.
/// Where discovery entries go, and what each carries.
struct Where<'a> {
    disc: &'a str,
    node: &'a str,
    avail: &'a str,
    device: &'a Value,
}

/// Home Assistant sensors for a series' statistics (`topic`: its `.../stats`), `key` "inlet" or "outlet<n>".
#[allow(clippy::too_many_arguments)]
fn stats_discovery(
    out: &mut Vec<(String, String)>,
    w: &Where,
    key: &str,
    name: &str,
    topic: &str,
    enabled: bool,
    money: Option<&str>,
) {
    // field, label, unit, device class, state class, icon
    type Row<'a> = (
        &'a str,
        &'a str,
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
    );
    let mut rows: Vec<Row> = vec![
        (
            "avg_24h",
            "Average power (24 h)",
            "W",
            Some("power"),
            Some("measurement"),
            None,
        ),
        (
            "min_24h",
            "Lowest power (24 h)",
            "W",
            Some("power"),
            Some("measurement"),
            None,
        ),
        (
            "peak_24h",
            "Peak power (24 h)",
            "W",
            Some("power"),
            Some("measurement"),
            None,
        ),
        (
            "energy_24h",
            "Energy (24 h)",
            "kWh",
            None,
            Some("measurement"),
            Some("mdi:lightning-bolt"),
        ),
        (
            "energy_7d",
            "Energy (7 days)",
            "kWh",
            None,
            Some("measurement"),
            Some("mdi:lightning-bolt"),
        ),
        (
            "change_24h",
            "Change on the 24 h before",
            "%",
            None,
            Some("measurement"),
            Some("mdi:trending-up"),
        ),
        (
            "change_7d",
            "Change on the 7 days before",
            "%",
            None,
            Some("measurement"),
            Some("mdi:trending-up"),
        ),
        (
            "trend",
            "Trend",
            "W/d",
            None,
            Some("measurement"),
            Some("mdi:chart-line"),
        ),
        (
            "month_kwh",
            "Projected energy (30 days)",
            "kWh",
            None,
            Some("measurement"),
            Some("mdi:calendar-month"),
        ),
    ];
    if let Some(c) = money {
        rows.push((
            "month_cost",
            "Projected cost (30 days)",
            c,
            Some("monetary"),
            None,
            None,
        ));
    }
    let (disc, node) = (w.disc, w.node);
    for (f, label, unit, dc, sc, icon) in rows {
        let mut c = json!({
            "name": format!("{name} {label}"), "unique_id": format!("{node}_{key}_stats_{f}"),
            "state_topic": topic, "value_template": format!("{{{{ value_json.{f} }}}}"),
            "unit_of_measurement": unit, "availability_topic": w.avail, "device": w.device,
        });
        if let Some(v) = dc {
            c["device_class"] = json!(v);
        }
        if let Some(v) = sc {
            c["state_class"] = json!(v);
        }
        if let Some(v) = icon {
            c["icon"] = json!(v);
        }
        if !enabled {
            c["enabled_by_default"] = json!(false);
        }
        out.push((
            format!("{disc}/sensor/{node}/{key}_stats_{f}/config"),
            c.to_string(),
        ));
    }
}

fn state_topics(base: &str, s: &State, groups: &[Group]) -> Vec<String> {
    let mut v: Vec<String> = s
        .outlets
        .iter()
        .map(|o| format!("{base}/outlet/{}/state", o.n))
        .collect();
    v.extend(
        groups
            .iter()
            .map(|g| format!("{base}/group/{}/state", g.id)),
    );
    v.push(format!("{base}/inlet/state"));
    v.push(format!("{base}/controller/state"));
    v.push(format!("{base}/inlet/stats"));
    v.extend(
        s.outlets
            .iter()
            .map(|o| format!("{base}/outlet/{}/stats", o.n)),
    );
    v.extend(
        s.sensors
            .iter()
            .map(|x| format!("{base}/sensor/{}/state", x.id)),
    );
    v
}

/// What to publish (retained) on the old connection when the settings change from `old` to `new`.
/// An empty retained payload deletes the retained message, and Home Assistant removes a discovered
/// entity whose config goes empty. Without this a renamed node (or an outlet that changes between
/// switch and binary_sensor) would leave stale entities beside the new ones.
/// - MQTT turned off: only `offline` (the entities stay, unavailable, for when it's turned back on).
/// - Same broker and topics: remove only the discovery entries the new settings don't publish.
/// - Another node, base topic, discovery prefix or broker: remove every discovery entry and clear the
///   old retained states and availability.
pub fn retire(
    old: &MqttSettings,
    new: &MqttSettings,
    s: &State,
    groups: &[Group],
    firmware: &str,
    money: Option<&str>,
) -> Vec<(String, String)> {
    let base = format!("{}/{}", old.base_topic, old.node_id);
    if !new.enabled || new.host.is_empty() {
        return vec![(format!("{base}/status"), "offline".into())];
    }
    let same_broker = new.host == old.host && new.port == old.port;
    let moved = !same_broker
        || new.node_id != old.node_id
        || new.base_topic != old.base_topic
        || new.discovery_prefix != old.discovery_prefix;
    let keep: std::collections::HashSet<String> = if moved {
        Default::default()
    } else {
        discovery(new, s, groups, firmware, money)
            .into_iter()
            .map(|(t, _)| t)
            .collect()
    };
    let mut out: Vec<(String, String)> = discovery(old, s, groups, firmware, money)
        .into_iter()
        .filter(|(t, _)| !keep.contains(t))
        .map(|(t, _)| (t, String::new()))
        .collect();
    if moved {
        out.extend(
            state_topics(&base, s, groups)
                .into_iter()
                .map(|t| (t, String::new())),
        );
        out.push((format!("{base}/status"), String::new()));
    } else {
        out.push((format!("{base}/status"), "offline".into()));
    }
    out
}

/// A command from `<base>/<node>/outlet/<n>/set` or `<base>/<node>/group/<id>/set`, if allowed.
pub fn command(
    m: &MqttSettings,
    groups: &[Group],
    topic: &str,
    payload: &[u8],
) -> Result<Command, String> {
    let base = format!("{}/{}/", m.base_topic, m.node_id);
    let rest = topic
        .strip_prefix(&base)
        .and_then(|r| r.strip_suffix("/set"))
        .ok_or_else(|| format!("unexpected topic {topic}"))?;
    let (what, outlets) = if let Some(n) = rest.strip_prefix("outlet/") {
        let n: u8 = n.parse().map_err(|_| format!("unexpected topic {topic}"))?;
        if !may_switch(m, n) {
            return Err(format!("switching outlet {n} over MQTT is not allowed"));
        }
        (format!("outlet {n}"), vec![n])
    } else if let Some(id) = rest.strip_prefix("group/") {
        let g = groups
            .iter()
            .find(|g| g.id == id)
            .ok_or_else(|| format!("no group {id:?}"))?;
        if !may_switch_group(m, g) {
            return Err(format!(
                "switching group {id} over MQTT is not allowed (MQTT may not switch all of its outlets)"
            ));
        }
        (format!("group {id}"), g.members.clone())
    } else {
        return Err(format!("unexpected topic {topic}"));
    };
    let by = "mqtt".to_string();
    match String::from_utf8_lossy(payload)
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "ON" => Ok(Command::Switch {
            outlets,
            on: true,
            by,
        }),
        "OFF" => Ok(Command::Switch {
            outlets,
            on: false,
            by,
        }),
        "CYCLE" => Ok(Command::Cycle { outlets, by }),
        "IDENTIFY" => Ok(Command::Identify {
            outlets,
            seconds: crate::engine::IDENTIFY_S,
            by,
        }),
        p => Err(format!("{what}: unknown command {p:?}")),
    }
}

/// The MQTT thread: one session at a time, reconnecting with backoff, restarting when the settings
/// change (`Shared::mqtt_generation`).
pub fn run(shared: Arc<Shared>, password_file: std::path::PathBuf, firmware: String) {
    let mut backoff = Duration::from_secs(2);
    loop {
        let generation = shared.mqtt_generation();
        let m = shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .mqtt
            .clone();
        if !m.enabled || m.host.is_empty() {
            shared.set_mqtt_status("disabled");
            while shared.mqtt_generation() == generation {
                std::thread::sleep(Duration::from_secs(1));
            }
            continue;
        }
        let password = std::fs::read_to_string(&password_file)
            .ok()
            .map(|s| s.trim_end_matches('\n').to_string());
        match session(&shared, &m, password.as_deref(), &firmware, generation) {
            Ok(()) => backoff = Duration::from_secs(2),
            Err(e) => {
                shared.set_mqtt_status(&format!("error: {e}"));
                let end = Instant::now() + backoff;
                while Instant::now() < end && shared.mqtt_generation() == generation {
                    std::thread::sleep(Duration::from_millis(500));
                }
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
        }
    }
}

/// Retained publishing that skips a topic whose payload hasn't changed since this session sent it.
struct Publisher {
    s: crate::outbound::Conn,
    sent: std::collections::HashMap<String, String>,
}

impl Publisher {
    fn put(&mut self, topic: &str, payload: &str) -> io::Result<()> {
        if self.sent.get(topic).is_some_and(|p| p == payload) {
            return Ok(());
        }
        self.s
            .write_all(&publish_packet(topic, payload.as_bytes(), true))?;
        if payload.is_empty() {
            self.sent.remove(topic);
        } else {
            self.sent.insert(topic.into(), payload.into());
        }
        Ok(())
    }

    /// Publish `now` (topic, payload), and clear the topics of `before` that `now` no longer has.
    fn replace(&mut self, before: &[String], now: &[(String, String)]) -> io::Result<()> {
        for t in before {
            if !now.iter().any(|(n, _)| n == t) {
                self.put(t, "")?;
            }
        }
        for (t, p) in now {
            self.put(t, p)?;
        }
        Ok(())
    }
}

/// TCP to the broker, then TLS if the settings ask for it (the certificate checked, the handshake done).
fn connect(m: &MqttSettings) -> io::Result<crate::outbound::Conn> {
    use crate::outbound::{Conn, tcp, tls_wrap};
    let s = tcp(&m.host, m.port).map_err(io::Error::other)?;
    // A broker that stops reading can't block this thread for long.
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    Ok(if m.tls {
        Conn::Tls(Box::new(
            tls_wrap(s, &m.host, &m.ca).map_err(io::Error::other)?,
        ))
    } else {
        Conn::Plain(s)
    })
}

fn session(
    shared: &Arc<Shared>,
    m: &MqttSettings,
    password: Option<&str>,
    firmware: &str,
    generation: u32,
) -> io::Result<()> {
    let mut s = connect(m)?;
    // Short reads: the loop below does other work between packets. (The TLS handshake had the longer.)
    s.set_read_timeout(Some(Duration::from_millis(500)))?;
    let base = format!("{}/{}", m.base_topic, m.node_id);
    let user = if m.username.is_empty() {
        None
    } else {
        Some(m.username.as_str())
    };
    s.write_all(&connect_packet(
        &format!("pxd-{}", m.node_id),
        &format!("{base}/status"),
        user,
        password,
    ))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match read_packet(&mut s)? {
            Some((0x20, b)) if b.len() == 2 => {
                if b[1] != 0 {
                    return Err(io::Error::other(format!(
                        "broker refused the connection (code {})",
                        b[1]
                    )));
                }
                break;
            }
            Some(_) => {}
            None if Instant::now() > deadline => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "no CONNACK"));
            }
            None => {}
        }
    }
    let groups_now = || {
        shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .groups
            .clone()
    };
    let mut groups = groups_now();
    // The price and currency (the cost entity), and the price and timezone (the statistics).
    let econ_now = || {
        let c = shared.config.read().unwrap_or_else(|e| e.into_inner());
        (c.price_per_kwh, c.currency.clone(), c.timezone.clone())
    };
    let money_of =
        |e: &(Option<f64>, String, String)| (e.0.is_some() && !e.1.is_empty()).then(|| e.1.clone());
    let mut econ = econ_now();
    let mut money = money_of(&econ);
    // Outlet and group commands are listened for only while some switching is allowed; the beeper's
    // always (neither silence nor test can switch power).
    if m.allow_switching {
        s.write_all(&subscribe_packet(1, &format!("{base}/outlet/+/set")))?;
        s.write_all(&subscribe_packet(2, &format!("{base}/group/+/set")))?;
    }
    s.write_all(&subscribe_packet(3, &format!("{base}/beeper/set")))?;
    let mut p = Publisher {
        s,
        sent: Default::default(),
    };
    p.put(&format!("{base}/status"), "online")?;
    let snap = shared.snapshot();
    let mut disc = discovery(m, &snap, &groups, firmware, money.as_deref());
    let mut topics = state_topics(&base, &snap, &groups);
    // What discovery depends on besides the groups: outlet names, and which sensors there are and what.
    let shape = |s: &State| {
        let o = s.outlets.iter().map(|o| o.name.clone());
        let x = s.sensors.iter().map(|x| {
            format!(
                "{}\t{}\t{}\t{:?}",
                x.id,
                x.name,
                x.unit,
                x.contact.as_ref().map(|c| c.kind)
            )
        });
        o.chain(x).collect::<Vec<_>>()
    };
    let mut shaped = shape(&snap);
    for (t, d) in &disc {
        p.put(t, d)?;
    }
    let how = if m.tls { " (TLS)" } else { "" };
    shared.set_mqtt_status(&format!("connected to {}:{}{how}", m.host, m.port));
    shared.log(
        "mqtt",
        None,
        format!("connected to {}:{}{how}", m.host, m.port),
        None,
    );
    let mut updates = shared.subscribe();
    let interval = Duration::from_secs(u64::from(m.interval_s.clamp(1, 3600)));
    let mut last_full = Instant::now() - interval;
    let (mut last_ping, mut last_rx) = (Instant::now(), Instant::now());
    let mut switching: std::collections::HashMap<String, (Value, Value, Value, Value)> =
        Default::default();
    // The controller's state without the temperature, as last published.
    let mut alarm_sent: Option<Value> = None;
    let mut retained_warned = false;
    // Statistics: at connect, then every 5 minutes (sooner after a price or timezone change).
    let mut stats_at: Option<Instant> = None;
    loop {
        if shared.mqtt_generation() != generation {
            let new = shared
                .config
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .mqtt
                .clone();
            for (t, d) in retire(
                m,
                &new,
                &shared.snapshot(),
                &groups,
                firmware,
                money.as_deref(),
            ) {
                p.s.write_all(&publish_packet(&t, d.as_bytes(), true))?;
            }
            let _ = p.s.write_all(&[0xe0, 0]);
            return Ok(());
        }
        // Incoming: commands and keep-alive answers.
        while let Some((first, body)) = read_packet(&mut p.s)? {
            last_rx = Instant::now();
            if first >> 4 != 3 {
                continue;
            }
            let Some((topic, payload)) = parse_publish(first, &body) else {
                continue;
            };
            // A retained command is a replay of an old one (sent at every connect): ignored.
            if first & 0x01 != 0 {
                if !retained_warned {
                    retained_warned = true;
                    shared.log(
                        "mqtt",
                        None,
                        format!(
                            "ignored a retained command on {topic}: publish commands without the retain flag"
                        ),
                        Some("mqtt".into()),
                    );
                }
                continue;
            }
            if let Some(b) = beeper_command(m, &topic, &payload) {
                let by = Some("mqtt".to_string());
                let mut alarms = shared.alarms.lock().unwrap_or_else(|e| e.into_inner());
                match b {
                    Ok(BeeperAction::Silence) => {
                        let n = alarms.silence();
                        drop(alarms);
                        if n > 0 {
                            shared.log("alarm", None, "beeper silenced".into(), by);
                        }
                    }
                    Ok(BeeperAction::Test) => {
                        alarms.test(Instant::now());
                        drop(alarms);
                        shared.log("system", None, "beeper test".into(), by);
                    }
                    Err(e) => {
                        drop(alarms);
                        shared.log("mqtt", None, e, by);
                    }
                }
                continue;
            }
            match command(m, &groups, &topic, &payload) {
                Ok(cmd) => {
                    // A critical outlet's refusal is logged by `send`; switching being off isn't.
                    if let Err(e @ crate::engine::Refused::Off(_)) = shared.send(cmd) {
                        shared.log(
                            "mqtt",
                            None,
                            format!("not switched: {e}"),
                            Some("mqtt".into()),
                        );
                    }
                }
                Err(e) => shared.log("mqtt", None, e, Some("mqtt".into())),
            }
        }
        if last_rx.elapsed() > Duration::from_secs(u64::from(KEEPALIVE)) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the broker stopped answering",
            ));
        }
        let mut changed = false;
        loop {
            match updates.try_recv() {
                Ok(u) => changed |= matches!(u, Update::State),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                // Fell too far behind and was dropped: listen again, and look at everything.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    updates = shared.subscribe();
                    changed = true;
                    break;
                }
            }
        }
        // Groups, outlet names or sensors changed: new discovery, and the old entries and states removed.
        let g = groups_now();
        let snap = shared.snapshot();
        let e = econ_now();
        if e != econ {
            econ = e;
            stats_at = None;
        }
        let mo = money_of(&econ);
        if g != groups || mo != money || (changed && shape(&snap) != shaped) {
            shaped = shape(&snap);
            money = mo;
            let before: Vec<String> = disc.iter().map(|(t, _)| t.clone()).collect();
            let new_disc = discovery(m, &snap, &g, firmware, money.as_deref());
            if new_disc != disc {
                let now = state_topics(&base, &snap, &g);
                for t in topics.iter().filter(|t| !now.contains(t)) {
                    p.put(t, "")?;
                }
                topics = now;
                p.replace(&before, &new_disc)?;
                disc = new_disc;
            }
            groups = g;
        }
        // States: what switching changes goes out at once; the meters every interval. Unchanged
        // payloads aren't sent again (they're retained).
        let full = last_full.elapsed() >= interval;
        if full || changed {
            let mut items: Vec<(String, Value)> = snap
                .outlets
                .iter()
                .map(|o| (format!("{base}/outlet/{}/state", o.n), outlet_json(o)))
                .collect();
            items.extend(
                groups
                    .iter()
                    .map(|g| (format!("{base}/group/{}/state", g.id), group_json(g, &snap))),
            );
            items.extend(
                snap.sensors
                    .iter()
                    .map(|x| (format!("{base}/sensor/{}/state", x.id), sensor_json(x))),
            );
            for (t, v) in items {
                let sw = switching_part(&v);
                if full || switching.get(&t) != Some(&sw) {
                    p.put(&t, &v.to_string())?;
                    switching.insert(t, sw);
                }
            }
            let c = controller_json(&snap);
            let mut alarm_part = c.clone();
            alarm_part["temperature"] = Value::Null;
            if full || alarm_sent.as_ref() != Some(&alarm_part) {
                p.put(&format!("{base}/controller/state"), &c.to_string())?;
                alarm_sent = Some(alarm_part);
            }
            if full {
                p.put(
                    &format!("{base}/inlet/state"),
                    &inlet_json(&snap).to_string(),
                )?;
                last_full = Instant::now();
            }
        }
        if stats_at.is_none_or(|t| t.elapsed() >= STATS_EVERY) {
            stats_at = Some(Instant::now());
            let (now, tz) = (
                crate::unix_now(),
                crate::tz::zone(&econ.2).unwrap_or(crate::tz::Tz::UTC),
            );
            let series = std::iter::once((0, format!("{base}/inlet/stats"))).chain(
                snap.outlets
                    .iter()
                    .map(|o| (usize::from(o.n), format!("{base}/outlet/{}/stats", o.n))),
            );
            for (which, topic) in series {
                if let Some(pts) = crate::stats::gather(&shared.history, which, 24, now) {
                    let s = crate::stats::of(&pts, 24, now, &tz, econ.0);
                    p.put(&topic, &crate::stats::mqtt_json(&s).to_string())?;
                }
            }
        }
        if last_ping.elapsed() >= Duration::from_secs(u64::from(KEEPALIVE / 2)) {
            p.s.write_all(&[0xc0, 0])?;
            last_ping = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retire_removes_only_what_the_new_settings_drop() {
        let (_, shared) = crate::engine::Engine::new(
            Box::new(crate::sim::SimBus::desk()),
            px_relay::topo::Model::Px8x1,
            crate::config::Config::for_outlets("8x1", 8),
            crate::engine::Persist::default(),
        );
        let st = shared.snapshot();
        let mut old = MqttSettings {
            enabled: true,
            host: "broker".into(),
            node_id: "desk".into(),
            ..Default::default()
        };
        old.allow_switching = false;
        // Turned off: the entities stay (unavailable).
        let off = MqttSettings {
            enabled: false,
            ..old.clone()
        };
        assert_eq!(
            retire(&old, &off, &st, &[], "t", None),
            vec![("pdu/desk/status".to_string(), "offline".to_string())]
        );
        // Switching allowed for outlet 2 only: its binary_sensor goes, nothing else.
        let mut sw = old.clone();
        sw.allow_switching = true;
        sw.switch_outlets = Some(vec![2]);
        let r = retire(&old, &sw, &st, &[], "t", None);
        let removed: Vec<&str> = r
            .iter()
            .filter(|(_, p)| p.is_empty())
            .map(|(t, _)| t.as_str())
            .collect();
        assert_eq!(removed, ["homeassistant/binary_sensor/desk/outlet2/config"]);
        assert!(r.contains(&("pdu/desk/status".into(), "offline".into())));
        // Renamed: every old discovery entry, state and the availability are cleared.
        let renamed = MqttSettings {
            node_id: "rack-pdu-1".into(),
            ..old.clone()
        };
        let groups = [Group {
            id: "rack-a".into(),
            name: "Rack A".into(),
            members: vec![4, 5],
        }];
        let r = retire(&old, &renamed, &st, &groups, "t", None);
        assert!(r.iter().all(|(_, p)| p.is_empty()));
        assert_eq!(
            r.len(),
            // 8 outlets, a group, the inlet and the controller; the inlet's and outlets' statistics; the
            // availability.
            discovery(&old, &st, &groups, "t", None).len() + 8 + 1 + 2 + 9 + 1
        );
        assert!(r.iter().any(|(t, _)| t == "pdu/desk/group/rack-a/state"));
        assert!(r.iter().any(|(t, _)| t == "pdu/desk/controller/state"));
        assert!(r.iter().all(|(t, _)| t.contains("/desk/")));
    }

    #[test]
    fn a_session_over_tls() {
        // A broker for "localhost" with a certificate of pxd's own making: it answers CONNECT and passes on
        // the topics and payloads it's sent.
        let dir = std::env::temp_dir().join(format!("pxd-mqtt-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (t, _) = crate::tls::Tls::open(&dir, "localhost").unwrap();
        let (cert, _) = t.pem().unwrap();
        let server = t.config();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel::<(String, String)>();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let conn = rustls::ServerConnection::new(server.clone()).unwrap();
                let mut t = rustls::StreamOwned::new(conn, c);
                let Ok(Some((0x10, _))) = read_packet(&mut t) else {
                    continue; // the client refused the certificate
                };
                t.write_all(&[0x20, 2, 0, 0]).unwrap();
                while let Ok(Some((first, b))) = read_packet(&mut t) {
                    if first & 0xf0 == 0x30 {
                        let n = usize::from(u16::from_be_bytes([b[0], b[1]]));
                        let topic = String::from_utf8_lossy(&b[2..2 + n]).to_string();
                        let payload = String::from_utf8_lossy(&b[2 + n..]).to_string();
                        let _ = tx.send((topic, payload));
                    }
                }
            }
        });
        let mut m = MqttSettings {
            enabled: true,
            host: "localhost".into(),
            port,
            tls: true,
            node_id: "desk".into(),
            ..Default::default()
        };
        // The public CAs don't know this certificate.
        let e = connect(&m).err().unwrap().to_string();
        assert!(e.contains("TLS"), "{e}");
        // Trusting it: a session.
        m.ca = cert;
        let (_, shared) = crate::engine::Engine::new(
            Box::new(crate::sim::SimBus::desk()),
            px_relay::topo::Model::Px8x1,
            crate::config::Config::for_outlets("8x1", 8),
            crate::engine::Persist::default(),
        );
        shared.config.write().unwrap().mqtt = m;
        {
            let shared = shared.clone();
            std::thread::spawn(move || run(shared, dir.join("mqtt-password"), "test".into()));
        }
        let online = loop {
            let (topic, payload) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            if topic == "pdu/desk/status" {
                break payload;
            }
        };
        assert_eq!(online, "online");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !shared.mqtt_status().contains("(TLS)") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            shared.mqtt_status(),
            format!("connected to localhost:{port} (TLS)")
        );
    }

    #[test]
    fn packets() {
        let c = connect_packet("pxd-x", "pdu/x/status", Some("u"), Some("p"));
        assert_eq!(&c[..2], &[0x10, (c.len() - 2) as u8]);
        assert_eq!(&c[2..8], b"\0\x04MQTT");
        assert_eq!(c[8], 4);
        assert_eq!(c[9], 0x80 | 0x40 | 0x20 | 0x04 | 0x02);
        let p = publish_packet("a/b", b"ON", true);
        assert_eq!(p, [0x31, 7, 0, 3, b'a', b'/', b'b', b'O', b'N']);
        let (t, payload) = parse_publish(p[0], &p[2..]).unwrap();
        assert_eq!((t.as_str(), payload.as_slice()), ("a/b", b"ON".as_slice()));
        let mut v = Vec::new();
        varint(321, &mut v);
        assert_eq!(v, [0xc1, 0x02]);
    }

    #[test]
    fn commands_obey_the_settings() {
        let mut m = MqttSettings {
            node_id: "desk".into(),
            ..Default::default()
        };
        let g = [Group {
            id: "rack-a".into(),
            name: "Rack A".into(),
            members: vec![4, 5],
        }];
        assert!(
            command(&m, &g, "pdu/desk/outlet/3/set", b"ON")
                .unwrap_err()
                .contains("not allowed"),
            "off by default"
        );
        assert!(command(&m, &g, "pdu/desk/group/rack-a/set", b"ON").is_err());
        m.allow_switching = true;
        assert!(matches!(
            command(&m, &g, "pdu/desk/outlet/3/set", b"on"),
            Ok(Command::Switch { on: true, .. })
        ));
        assert!(matches!(
            command(&m, &g, "pdu/desk/outlet/3/set", b"CYCLE"),
            Ok(Command::Cycle { .. })
        ));
        assert!(matches!(
            command(&m, &g, "pdu/desk/group/rack-a/set", b"identify"),
            Ok(Command::Identify { seconds: 30, ref outlets, .. }) if outlets == &[4, 5]
        ));
        assert!(matches!(
            command(&m, &g, "pdu/desk/group/rack-a/set", b"OFF"),
            Ok(Command::Switch { on: false, ref outlets, .. }) if outlets == &[4, 5]
        ));
        assert!(command(&m, &g, "pdu/desk/group/rack-b/set", b"ON").is_err());
        assert!(command(&m, &g, "pdu/desk/outlet/3/set", b"explode").is_err());
        assert!(command(&m, &g, "pdu/other/outlet/3/set", b"ON").is_err());
        assert!(command(&m, &g, "pdu/desk/outlet/3/get", b"ON").is_err());
        m.switch_outlets = Some(vec![4]);
        assert!(command(&m, &g, "pdu/desk/outlet/3/set", b"ON").is_err());
        assert!(command(&m, &g, "pdu/desk/outlet/4/set", b"OFF").is_ok());
        assert!(
            command(&m, &g, "pdu/desk/group/rack-a/set", b"ON")
                .unwrap_err()
                .contains("all of its outlets"),
            "outlet 5 isn't allowed, so neither is the group"
        );
        m.switch_outlets = Some(vec![4, 5]);
        assert!(command(&m, &g, "pdu/desk/group/rack-a/set", b"CYCLE").is_ok());
    }

    #[test]
    fn groups_in_home_assistant() {
        let (_, shared) = crate::engine::Engine::new(
            Box::new(crate::sim::SimBus::desk()),
            px_relay::topo::Model::Px8x1,
            crate::config::Config::for_outlets("8x1", 8),
            crate::engine::Persist::default(),
        );
        let st = shared.snapshot();
        let g = [Group {
            id: "rack-a".into(),
            name: "Rack A".into(),
            members: vec![4, 5],
        }];
        let mut m = MqttSettings {
            node_id: "desk".into(),
            ..Default::default()
        };
        let d = discovery(&m, &st, &g, "t", None);
        let find = |d: &[(String, String)], t: &str| d.iter().find(|x| x.0 == t).cloned();
        assert!(find(&d, "homeassistant/binary_sensor/desk/group_rack_a/config").is_some());
        assert!(find(&d, "homeassistant/button/desk/group_rack_a_cycle/config").is_none());
        assert!(find(&d, "homeassistant/button/desk/outlet4_identify/config").is_none());
        assert!(find(&d, "homeassistant/sensor/desk/group_rack_a_power/config").is_some());
        m.allow_switching = true;
        let d = discovery(&m, &st, &g, "t", None);
        let sw = find(&d, "homeassistant/switch/desk/group_rack_a/config").unwrap();
        assert!(sw.1.contains(r#""command_topic":"pdu/desk/group/rack-a/set""#));
        assert!(sw.1.contains("outlets_on"));
        let b = find(&d, "homeassistant/button/desk/group_rack_a_cycle/config").unwrap();
        assert!(b.1.contains(r#""payload_press":"CYCLE""#));
        assert!(find(&d, "homeassistant/button/desk/outlet4_cycle/config").is_some());
        let b = find(&d, "homeassistant/button/desk/outlet4_identify/config").unwrap();
        assert!(
            b.1.contains(r#""payload_press":"IDENTIFY""#)
                && b.1.contains(r#""device_class":"identify""#)
        );
        assert!(find(&d, "homeassistant/button/desk/group_rack_a_identify/config").is_some());
        let v = group_json(&g[0], &st);
        assert_eq!(
            (v["state"].as_str(), v["on"].as_u64()),
            (Some("OFF"), Some(0))
        );
    }

    #[test]
    fn external_sensors_in_home_assistant() {
        use crate::config::{ContactSettings, ContactType, NormalState};
        use crate::model::{SensorState, SensorStatus};
        use crate::onewire::Kind;
        let (_, shared) = crate::engine::Engine::new(
            Box::new(crate::sim::SimBus::desk()),
            px_relay::topo::Model::Px8x1,
            crate::config::Config::for_outlets("8x1", 8),
            crate::engine::Persist::default(),
        );
        let mut st = shared.snapshot();
        let sensor = |id: &str, kind: Kind, name: &str, status, contact| SensorState {
            id: id.into(),
            number: 1,
            name: name.into(),
            kind,
            channel: 1,
            serial: "x".into(),
            device: crate::sensors::device_of(id).into(),
            chip: None,
            connected: true,
            value: (kind != Kind::Contact).then_some(23.4),
            unit: kind.unit(),
            input: (kind == Kind::Contact).then_some("closed"),
            contact,
            status,
            since: None,
            last_seen: None,
        };
        st.sensors = vec![
            sensor(
                "28-0316a2795cff-temperature",
                Kind::Temperature,
                "Rack inlet",
                SensorStatus::Normal,
                None,
            ),
            sensor(
                "12-0000001a2b3c-contact2",
                Kind::Contact,
                "Smoke",
                SensorStatus::Alarm,
                Some(ContactSettings {
                    kind: ContactType::Smoke,
                    normal: NormalState::Open,
                }),
            ),
        ];
        let m = MqttSettings {
            node_id: "desk".into(),
            ..Default::default()
        };
        let d = discovery(&m, &st, &[], "t", None);
        let find = |t: &str| d.iter().find(|x| x.0 == t).map(|x| x.1.clone()).expect(t);
        let t = find("homeassistant/sensor/desk/sensor_28_0316a2795cff_temperature/config");
        assert!(
            t.contains(r#""device_class":"temperature""#)
                && t.contains(r#""unit_of_measurement":"°C""#),
            "{t}"
        );
        assert!(
            t.contains(r#""state_topic":"pdu/desk/sensor/28-0316a2795cff-temperature/state""#),
            "{t}"
        );
        assert!(t.contains(r#""availability_mode":"all""#), "{t}");
        let a = find(
            "homeassistant/binary_sensor/desk/sensor_28_0316a2795cff_temperature_alarm/config",
        );
        assert!(
            a.contains(r#""name":"Rack inlet Alarm""#) && a.contains(r#""device_class":"problem""#),
            "{a}"
        );
        let c = find("homeassistant/binary_sensor/desk/sensor_12_0000001a2b3c_contact2/config");
        assert!(c.contains(r#""device_class":"smoke""#), "{c}");
        assert_eq!(
            sensor_json(&st.sensors[1]).to_string(),
            r#"{"alarm":"ON","connected":true,"input":"closed","name":"Smoke","number":1,"status":"alarm","unit":"","value":null}"#
        );
        assert!(
            state_topics("pdu/desk", &st, &[])
                .contains(&"pdu/desk/sensor/12-0000001a2b3c-contact2/state".into())
        );
        // Renamed node: the sensors' entries and states are cleared with the rest.
        let renamed = MqttSettings {
            node_id: "rack-pdu-1".into(),
            enabled: true,
            host: "broker".into(),
            ..m.clone()
        };
        let old = MqttSettings {
            enabled: true,
            host: "broker".into(),
            ..m.clone()
        };
        let r = retire(&old, &renamed, &st, &[], "t", None);
        assert!(r.iter().any(
            |(t, p)| t == "pdu/desk/sensor/28-0316a2795cff-temperature/state" && p.is_empty()
        ));
        assert!(
            r.iter().any(
                |(t, p)| t.ends_with("sensor_12_0000001a2b3c_contact2/config") && p.is_empty()
            )
        );
    }

    #[test]
    fn the_controller_in_home_assistant() {
        let (_, shared) = crate::engine::Engine::new(
            Box::new(crate::sim::SimBus::desk()),
            px_relay::topo::Model::Px8x1,
            crate::config::Config::for_outlets("8x1", 8),
            crate::engine::Persist::default(),
        );
        let mut st = shared.snapshot();
        let m = MqttSettings {
            node_id: "desk".into(),
            ..Default::default()
        };
        // Offered whether or not MQTT may switch outlets.
        let d = discovery(&m, &st, &[], "t", None);
        let find = |t: &str| d.iter().find(|x| x.0 == t).map(|x| x.1.clone());
        let t = find("homeassistant/sensor/desk/controller_temperature/config").unwrap();
        assert!(t.contains(r#""unit_of_measurement":"°C""#));
        let a = find("homeassistant/binary_sensor/desk/alarm/config").unwrap();
        assert!(a.contains(r#""device_class":"problem""#));
        let b = find("homeassistant/button/desk/beeper_silence/config").unwrap();
        assert!(b.contains(r#""command_topic":"pdu/desk/beeper/set""#));
        assert!(b.contains(r#""payload_press":"SILENCE""#));
        assert!(find("homeassistant/button/desk/beeper_test/config").is_some());
        assert!(state_topics("pdu/desk", &st, &[]).contains(&"pdu/desk/controller/state".into()));

        st.controller.temperature_c = Some(37.5);
        st.controller.beeper.on = true;
        st.controller.beeper.alarms = vec![crate::model::ControllerAlarm {
            id: "supply-0x21".into(),
            message: "Relay board 0x21 (outlets 6-8) has no supply".into(),
            silenced: false,
        }];
        assert_eq!(
            controller_json(&st).to_string(),
            r#"{"alarm":"ON","alarms":["Relay board 0x21 (outlets 6-8) has no supply"],"beeper":"ON","silenced":false,"temperature":37.5}"#
        );

        assert_eq!(
            beeper_command(&m, "pdu/desk/beeper/set", b"silence"),
            Some(Ok(BeeperAction::Silence))
        );
        assert_eq!(
            beeper_command(&m, "pdu/desk/beeper/set", b"TEST"),
            Some(Ok(BeeperAction::Test))
        );
        assert!(matches!(
            beeper_command(&m, "pdu/desk/beeper/set", b"LOUDER"),
            Some(Err(_))
        ));
        assert_eq!(beeper_command(&m, "pdu/desk/outlet/3/set", b"ON"), None);
    }

    #[test]
    fn statistics_in_home_assistant() {
        let (_, shared) = crate::engine::Engine::new(
            Box::new(crate::sim::SimBus::desk()),
            px_relay::topo::Model::Px8x1,
            crate::config::Config::for_outlets("8x1", 8),
            crate::engine::Persist::default(),
        );
        let st = shared.snapshot();
        let m = MqttSettings {
            node_id: "desk".into(),
            ..Default::default()
        };
        let d = discovery(&m, &st, &[], "t", None);
        let find = |d: &[(String, String)], t: &str| {
            d.iter()
                .find(|x| x.0 == t)
                .map(|x| serde_json::from_str::<Value>(&x.1).unwrap())
        };
        let avg = find(&d, "homeassistant/sensor/desk/inlet_stats_avg_24h/config").unwrap();
        assert_eq!(avg["name"], "Inlet Average power (24 h)");
        assert_eq!(avg["state_topic"], "pdu/desk/inlet/stats");
        assert_eq!(avg["value_template"], "{{ value_json.avg_24h }}");
        assert_eq!(avg["device_class"], "power");
        assert!(
            avg.get("enabled_by_default").is_none(),
            "the inlet's are on"
        );
        let e = find(
            &d,
            "homeassistant/sensor/desk/outlet3_stats_energy_7d/config",
        )
        .unwrap();
        assert_eq!(e["state_topic"], "pdu/desk/outlet/3/stats");
        assert_eq!(e["enabled_by_default"], false, "the outlets' are off");
        assert!(e.get("device_class").is_none() && e["state_class"] == "measurement");
        assert_eq!(e["unit_of_measurement"], "kWh");
        // 9 for each of the inlet and 8 outlets; the cost only with a price and a currency.
        let stats = |d: &[(String, String)]| d.iter().filter(|x| x.0.contains("_stats_")).count();
        assert_eq!(stats(&d), 9 * 9);
        assert!(
            find(
                &d,
                "homeassistant/sensor/desk/inlet_stats_month_cost/config"
            )
            .is_none()
        );
        let d = discovery(&m, &st, &[], "t", Some("GBP"));
        assert_eq!(stats(&d), 10 * 9);
        let c = find(
            &d,
            "homeassistant/sensor/desk/inlet_stats_month_cost/config",
        )
        .unwrap();
        assert_eq!(c["device_class"], "monetary");
        assert_eq!(c["unit_of_measurement"], "GBP");
        assert!(c.get("state_class").is_none());
        let topics = state_topics("pdu/desk", &st, &[]);
        assert!(topics.contains(&"pdu/desk/inlet/stats".into()));
        assert!(topics.contains(&"pdu/desk/outlet/8/stats".into()));
    }
}
