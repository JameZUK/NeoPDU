//! External 1-Wire sensors: the scan, every 3 s as stock's.
//! - New devices are identified (`onewire.rs`). Each sensor goes into the settings when it's first seen:
//!   with the settings imported from stock for it, if any; else with stock's default name ("Humidity
//!   AEI1FA0B0C2D") and thresholds. It takes the lowest free number (stock's sensor ID).
//! - A device that doesn't answer for 3 scans in a row is lost: its sensors show unavailable, an event says
//!   so, and their settings stay until someone forgets them.
//! - Measurements are checked against their thresholds (an alarm clears once the value is the hysteresis
//!   back inside), contacts against their normal state. Every change of status is an event. As stock,
//!   external sensors don't sound the beeper.
use crate::config::{Config, MAX_SENSORS, NormalState, SensorConfig, SensorImport, Thresholds};
use crate::engine::Shared;
use crate::model::{SensorBus, SensorState, SensorStatus};
use crate::onewire::{Chip, Device, Kind, Reading, Wire, rom_code};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const SCAN: Duration = Duration::from_secs(3);
/// Scans a device may miss before it's lost (stock: 3 search passes).
const LIVES: u8 = 3;

/// A sensor's id: "<device>-<what>".
pub fn sensor_id(device: &str, kind: Kind, channel: u8) -> String {
    match kind {
        Kind::Contact => format!("{device}-contact{channel}"),
        k => format!("{device}-{}", k.key()),
    }
}

/// The device a sensor id belongs to.
pub fn device_of(id: &str) -> &str {
    id.rsplit_once('-').map_or(id, |(d, _)| d)
}

/// Stock's default name: "<Type> <serial>", contacts "<Type> <serial> <channel>"; at most 32 characters.
pub fn default_name(kind: Kind, serial: &str, channel: u8) -> String {
    let n = match kind {
        Kind::Contact => format!("{} {serial} {channel}", kind.stock_name()),
        k => format!("{} {serial}", k.stock_name()),
    };
    n.chars().take(32).collect()
}

/// Readings as they're kept and shown: 0.01 °C, 0.1 %, 0.1 Pa, 0.01 m/s.
fn round(kind: Kind, x: f64) -> f64 {
    let m = match kind {
        Kind::Humidity | Kind::AirPressure => 10.0,
        _ => 100.0,
    };
    (x * m).round() / m
}

pub fn format_value(kind: Kind, x: f64) -> String {
    match kind {
        Kind::Temperature => format!("{x:.1} °C"),
        Kind::Humidity => format!("{x:.1} %"),
        Kind::AirPressure => format!("{x:.0} Pa"),
        Kind::AirFlow => format!("{x:.2} m/s"),
        Kind::Contact => String::new(),
    }
}

/// A measurement's status, from its last one: a threshold reached is an alarm, which holds until the value
/// is `hysteresis` back inside.
pub fn level(v: f64, old: SensorStatus, t: &Thresholds) -> SensorStatus {
    use SensorStatus::*;
    let h = t.hysteresis;
    let (up, down) = match old {
        AboveUpperCritical => (2, 0),
        AboveUpperWarning => (1, 0),
        BelowLowerWarning => (0, 1),
        BelowLowerCritical => (0, 2),
        _ => (0, 0),
    };
    let above = |x: Option<f64>, held: bool| x.is_some_and(|x| v >= x || (held && v > x - h));
    let below = |x: Option<f64>, held: bool| x.is_some_and(|x| v <= x || (held && v < x + h));
    if above(t.upper_critical, up >= 2) {
        AboveUpperCritical
    } else if above(t.upper_warning, up >= 1) {
        AboveUpperWarning
    } else if below(t.lower_critical, down >= 2) {
        BelowLowerCritical
    } else if below(t.lower_warning, down >= 1) {
        BelowLowerWarning
    } else {
        Normal
    }
}

struct Known {
    dev: Device,
    lives: u8,
    last_seen: Option<u64>,
}

#[derive(Default)]
struct Track {
    /// The alarm status from the last reading (never unavailable).
    level: Option<SensorStatus>,
    value: Option<f64>,
    /// Contacts: the input is high (open).
    input: Option<bool>,
    /// The status as last shown, and since when.
    shown: Option<SensorStatus>,
    since: Option<u64>,
}

/// The scan's memory from one scan to the next.
#[derive(Default)]
pub struct Manager {
    known: BTreeMap<String, Known>,
    /// Identification failures by device (a DS2438 whose page 3 can't be read becomes a temperature
    /// sensor after 3, as stock).
    failed: HashMap<String, u32>,
    unsupported: BTreeSet<String>,
    tracks: HashMap<String, Track>,
    bus_error: Option<String>,
    full_warned: bool,
}

/// What a scan found.
#[derive(Default)]
pub struct Scan {
    pub sensors: Vec<SensorState>,
    pub bus: SensorBus,
    /// Sensors seen for the first time, for the settings, and the imported settings they took.
    pub added: Vec<SensorConfig>,
    pub used_imports: Vec<SensorImport>,
    /// (event kind, message).
    pub events: Vec<(&'static str, String)>,
}

impl Manager {
    pub fn scan(&mut self, w: &mut dyn Wire, cfg: &Config, now: Instant, unix: u64) -> Scan {
        let mut out = Scan::default();
        let ids = match w.devices() {
            Ok(v) => {
                if self.bus_error.take().is_some() {
                    out.events
                        .push(("sensor", "the 1-Wire bus can be read again".into()));
                }
                v
            }
            Err(e) => {
                let msg = e.to_string();
                if self.bus_error.as_deref() != Some(&msg) {
                    out.events.push(("error", format!("1-Wire bus: {msg}")));
                }
                self.bus_error = Some(msg);
                Vec::new()
            }
        };

        // New devices: what they are.
        for id in &ids {
            if self.known.contains_key(id) || self.unsupported.contains(id) {
                continue;
            }
            match Device::identify(w, id) {
                Ok(Some(dev)) => {
                    self.failed.remove(id);
                    self.known.insert(
                        id.clone(),
                        Known {
                            dev,
                            lives: LIVES,
                            last_seen: None,
                        },
                    );
                }
                Ok(None) => {
                    self.unsupported.insert(id.clone());
                }
                Err(_) => {
                    let n = self.failed.entry(id.clone()).or_default();
                    *n += 1;
                    if *n >= 3 && id.starts_with("26-") {
                        self.known.insert(
                            id.clone(),
                            Known {
                                dev: Device::ds2438_untagged(id),
                                lives: LIVES,
                                last_seen: None,
                            },
                        );
                    }
                }
            }
        }

        // Their sensors in the settings: kept, imported, or new.
        let mut sensors = cfg.sensors.clone();
        let mut imports = cfg.sensor_imports.clone();
        for k in self.known.values().filter(|k| ids.contains(&k.dev.id)) {
            for &(kind, ch) in &k.dev.sensors {
                let id = sensor_id(&k.dev.id, kind, ch);
                if sensors.iter().any(|s| s.id == id) {
                    continue;
                }
                if sensors.len() >= MAX_SENSORS {
                    if !self.full_warned {
                        self.full_warned = true;
                        out.events.push((
                            "error",
                            format!("sensor {id} not added: at most {MAX_SENSORS} sensors (forget some that are unplugged)"),
                        ));
                    }
                    continue;
                }
                let serial = k.dev.serial_or_id().to_string();
                let rc = rom_code(&k.dev.id);
                let imported = imports
                    .iter()
                    .position(|i| {
                        i.kind == kind
                            && i.channel == ch
                            && (i.serial == serial || (i.rom_code.is_some() && i.rom_code == rc))
                    })
                    .map(|i| imports.remove(i));
                let free = |n: &u32| *n > 0 && !sensors.iter().any(|s| s.number == *n);
                let number = imported
                    .as_ref()
                    .and_then(|i| i.number)
                    .filter(free)
                    .or_else(|| (1..).find(free))
                    .unwrap_or(1);
                let contact = kind == Kind::Contact;
                let s = SensorConfig {
                    id: id.clone(),
                    number,
                    kind,
                    channel: ch,
                    serial: serial.clone(),
                    name: imported
                        .as_ref()
                        .map_or_else(|| default_name(kind, &serial, ch), |i| i.name.clone()),
                    location: imported
                        .as_ref()
                        .map(|i| i.location.clone())
                        .unwrap_or_default(),
                    thresholds: if contact {
                        None
                    } else {
                        imported
                            .as_ref()
                            .and_then(|i| i.thresholds.clone())
                            .or_else(|| Thresholds::stock(kind))
                    },
                    contact: contact.then(|| {
                        imported
                            .as_ref()
                            .and_then(|i| i.contact.clone())
                            .unwrap_or_default()
                    }),
                };
                let what = match kind {
                    Kind::Contact => format!("contact {ch}"),
                    k => k.key().replace('_', " "),
                };
                out.events.push((
                    "sensor",
                    format!(
                        "new sensor {number}, \"{}\": {what} on {} {}{}{}",
                        s.name,
                        k.dev.chip.name(),
                        k.dev.id,
                        if serial == k.dev.id {
                            String::new()
                        } else {
                            format!(" (serial {serial})")
                        },
                        if imported.is_some() {
                            "; settings from stock"
                        } else {
                            ""
                        },
                    ),
                ));
                if let Some(i) = imported {
                    out.used_imports.push(i);
                }
                out.added.push(s.clone());
                sensors.push(s);
            }
        }

        // Read each device; a device that misses 3 scans is lost.
        let Manager { known, tracks, .. } = self;
        for k in known.values_mut() {
            let r = if ids.contains(&k.dev.id) {
                k.dev.read(w, now, cfg.altitude_m)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "gone",
                ))
            };
            let names = |k: &Known| -> Vec<(u32, String)> {
                k.dev
                    .sensors
                    .iter()
                    .filter_map(|&(kind, ch)| {
                        let id = sensor_id(&k.dev.id, kind, ch);
                        sensors
                            .iter()
                            .find(|s| s.id == id)
                            .map(|s| (s.number, s.name.clone()))
                    })
                    .collect()
            };
            let readings = match r {
                Ok(r) => {
                    if k.lives == 0 {
                        for (n, name) in names(k) {
                            out.events.push((
                                "sensor",
                                format!("sensor {n}, \"{name}\": connected again"),
                            ));
                        }
                    }
                    k.lives = LIVES;
                    k.last_seen = Some(unix);
                    r
                }
                Err(_) => {
                    if k.lives > 0 {
                        k.lives -= 1;
                        if k.lives == 0 {
                            for (n, name) in names(k) {
                                out.events.push((
                                    "sensor",
                                    format!("sensor {n}, \"{name}\": lost (not answering; its settings are kept)"),
                                ));
                            }
                        }
                    }
                    continue;
                }
            };
            let ds18 = matches!(k.dev.chip, Chip::Ds18x20(_));
            for (&(kind, ch), reading) in k.dev.sensors.iter().zip(readings) {
                let id = sensor_id(&k.dev.id, kind, ch);
                let Some(s) = sensors.iter().find(|s| s.id == id) else {
                    continue;
                };
                let tr = tracks.entry(id).or_default();
                let new = match reading {
                    Reading::Value(v) => {
                        // A DS18x20 that lost power between conversion and read gives its power-on 85 °C.
                        let v = v.filter(|&x| {
                            !(ds18 && x == 85.0 && tr.value.is_none_or(|p| (p - 85.0).abs() > 5.0))
                        });
                        tr.value = v.map(|x| round(kind, x));
                        tr.value.map(|x| {
                            let none = Thresholds {
                                lower_critical: None,
                                lower_warning: None,
                                upper_warning: None,
                                upper_critical: None,
                                hysteresis: 0.0,
                            };
                            let t = s.thresholds.as_ref().unwrap_or(&none);
                            (
                                level(x, tr.level.unwrap_or_default(), t),
                                format_value(kind, x),
                            )
                        })
                    }
                    Reading::Contact(c) => {
                        tr.input = c.map(|(high, _)| high);
                        c.map(|(high, excursion)| {
                            let normal_high = s
                                .contact
                                .as_ref()
                                .is_none_or(|c| c.normal == NormalState::Open);
                            let alarm = high != normal_high || excursion;
                            let words = match (high, excursion) {
                                (true, false) => "contact open",
                                (false, false) => "contact closed",
                                (true, true) => {
                                    "contact open; it closed briefly since the last scan"
                                }
                                (false, true) => {
                                    "contact closed; it opened briefly since the last scan"
                                }
                            }
                            .to_string();
                            (
                                if alarm {
                                    SensorStatus::Alarm
                                } else {
                                    SensorStatus::Normal
                                },
                                words,
                            )
                        })
                    }
                };
                let Some((new, words)) = new else {
                    continue;
                };
                let first = tr.level.is_none();
                if tr.level != Some(new) && (!first || new != SensorStatus::Normal) {
                    let msg = if new == SensorStatus::Normal {
                        format!(
                            "sensor {}, \"{}\": back to normal ({words})",
                            s.number, s.name
                        )
                    } else {
                        format!(
                            "sensor {}, \"{}\": {} ({words})",
                            s.number,
                            s.name,
                            new.words()
                        )
                    };
                    out.events.push(("alarm", msg));
                }
                tr.level = Some(new);
            }
        }

        // Every sensor in the settings, connected or not.
        for s in &sensors {
            let k = known.get(device_of(&s.id));
            let connected = k.is_some_and(|k| k.lives > 0);
            let tr = tracks.entry(s.id.clone()).or_default();
            let (value, input) = if connected {
                (tr.value, tr.input)
            } else {
                (None, None)
            };
            let readable = if s.kind == Kind::Contact {
                input.is_some()
            } else {
                value.is_some()
            };
            let status = match tr.level {
                Some(l) if readable => l,
                _ => SensorStatus::Unavailable,
            };
            if tr.shown != Some(status) {
                tr.shown = Some(status);
                tr.since = Some(unix);
            }
            out.sensors.push(SensorState {
                id: s.id.clone(),
                number: s.number,
                name: s.name.clone(),
                kind: s.kind,
                channel: s.channel,
                serial: s.serial.clone(),
                device: device_of(&s.id).to_string(),
                chip: k.map(|k| k.dev.chip.name().to_string()),
                connected,
                value: if s.kind == Kind::Contact { None } else { value },
                unit: s.kind.unit(),
                input: if s.kind == Kind::Contact {
                    input.map(|h| if h { "open" } else { "closed" })
                } else {
                    None
                },
                contact: s.contact.clone(),
                status,
                since: tr.since,
                last_seen: k.and_then(|k| k.last_seen),
            });
        }
        out.sensors.sort_by_key(|s| s.number);
        // Forgotten sensors: no memory of them, and a device gone with all its sensors forgotten is new again.
        tracks.retain(|id, _| sensors.iter().any(|s| s.id == *id));
        known.retain(|_, k| {
            k.lives > 0
                || k.dev
                    .sensors
                    .iter()
                    .any(|&(kind, ch)| tracks.contains_key(&sensor_id(&k.dev.id, kind, ch)))
        });
        out.bus = SensorBus {
            ok: self.bus_error.is_none(),
            error: self.bus_error.clone(),
            devices: ids.len(),
            unsupported: ids
                .iter()
                .filter(|i| self.unsupported.contains(*i))
                .cloned()
                .collect(),
        };
        out
    }
}

/// The published sensors lined up with the settings as they are now: forgotten ones gone, names and numbers
/// current. A scan's result is a few ms old by the time it's published; an API change shouldn't wait 3 s.
pub fn current(mut sensors: Vec<SensorState>, cfg: &Config) -> Vec<SensorState> {
    sensors.retain_mut(|s| {
        let Some(c) = cfg.sensors.iter().find(|c| c.id == s.id) else {
            return false;
        };
        s.name.clone_from(&c.name);
        s.number = c.number;
        s.contact.clone_from(&c.contact);
        true
    });
    sensors.sort_by_key(|s| s.number);
    sensors
}

/// Publish the sensors again after a change to their settings.
pub fn republish(shared: &Shared) {
    let cfg = shared
        .config
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let st = shared.snapshot();
    shared.set_sensors(current(st.sensors, &cfg), st.sensor_bus);
}

/// A sensor as the API shows it: its state now and its settings. A sensor in the settings that hasn't been
/// seen since pxd started shows unavailable.
pub fn view(c: &SensorConfig, s: Option<&SensorState>) -> serde_json::Value {
    let s = s.cloned().unwrap_or_else(|| SensorState {
        id: c.id.clone(),
        number: c.number,
        name: c.name.clone(),
        kind: c.kind,
        channel: c.channel,
        serial: c.serial.clone(),
        device: device_of(&c.id).to_string(),
        chip: None,
        connected: false,
        value: None,
        unit: c.kind.unit(),
        input: None,
        contact: c.contact.clone(),
        status: SensorStatus::Unavailable,
        since: None,
        last_seen: None,
    });
    let mut v = serde_json::to_value(&s).unwrap_or_default();
    v["name"] = c.name.clone().into();
    v["number"] = c.number.into();
    v["location"] = serde_json::to_value(&c.location).unwrap_or_default();
    v["thresholds"] = serde_json::to_value(&c.thresholds).unwrap_or_default();
    v["contact"] = serde_json::to_value(&c.contact).unwrap_or_default();
    v
}

/// Every sensor in the settings, by number.
pub fn views(cfg: &Config, st: &crate::model::State) -> Vec<serde_json::Value> {
    let mut c: Vec<&SensorConfig> = cfg.sensors.iter().collect();
    c.sort_by_key(|c| c.number);
    c.into_iter()
        .map(|c| view(c, st.sensors.iter().find(|s| s.id == c.id)))
        .collect()
}

/// The sensor thread: a scan every `every` ([`SCAN`]; tests go faster), new sensors saved to the settings,
/// events logged, the state published.
pub fn run(
    shared: Arc<Shared>,
    mut wire: Box<dyn Wire>,
    config_path: std::path::PathBuf,
    every: Duration,
) {
    let mut m = Manager::default();
    std::thread::sleep(every.min(Duration::from_secs(2)));
    loop {
        let started = Instant::now();
        let cfg = shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let out = m.scan(wire.as_mut(), &cfg, started, crate::unix_now());
        if !out.added.is_empty() || !out.used_imports.is_empty() {
            let mut c = shared.config.write().unwrap_or_else(|e| e.into_inner());
            let mut next = c.clone();
            for s in &out.added {
                if next.sensors.iter().any(|x| x.id == s.id) {
                    continue;
                }
                let mut s = s.clone();
                // Another sensor took the number meanwhile (an API change): the next free one.
                if next.sensors.iter().any(|x| x.number == s.number) {
                    s.number = (1..)
                        .find(|n| !next.sensors.iter().any(|x| x.number == *n))
                        .unwrap_or(1);
                }
                next.sensors.push(s);
            }
            next.sensor_imports
                .retain(|i| !out.used_imports.contains(i));
            let n = next.outlets.len() as u8;
            match next.validate(n).and_then(|_| next.save(&config_path)) {
                Ok(()) => *c = next,
                Err(e) => {
                    drop(c);
                    shared.log("error", None, format!("new sensors not saved: {e}"), None);
                }
            }
        }
        for (kind, msg) in out.events {
            shared.log(kind, None, msg, None);
        }
        let cfg = shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        shared.set_sensors(current(out.sensors, &cfg), out.bus);
        std::thread::sleep(every.saturating_sub(started.elapsed()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ContactSettings, SensorImport};
    use crate::onewire::sim::{Model, SimChip, SimWire, desk, drift};

    struct T {
        w: SimWire,
        m: Manager,
        cfg: Config,
        now: Instant,
        unix: u64,
    }

    impl T {
        fn new(chips: Vec<SimChip>) -> T {
            T {
                w: SimWire::new(chips),
                m: Manager::default(),
                cfg: Config::for_outlets("8x1", 8),
                now: Instant::now(),
                unix: 1_796_640_000,
            }
        }

        /// One scan, 3 s after the last; new sensors saved as the thread does.
        fn scan(&mut self) -> Scan {
            self.now += SCAN;
            self.unix += 3;
            let out = self.m.scan(&mut self.w, &self.cfg, self.now, self.unix);
            self.cfg.sensors.extend(out.added.iter().cloned());
            self.cfg
                .sensor_imports
                .retain(|i| !out.used_imports.contains(i));
            self.cfg.validate(8).unwrap();
            out
        }

        fn set_temp(&mut self, id: &str, v: f64) {
            if let Model::Ds18 { t, .. } = &mut self.w.chip(id).model {
                *t = v;
            }
        }
    }

    fn sensor(out: &Scan, id: &str) -> SensorState {
        out.sensors.iter().find(|s| s.id == id).cloned().expect(id)
    }

    const DS18: &str = "28-0316a2795cff";
    const CC2: &str = "12-0000001a2b3c";

    #[test]
    fn new_sensors_are_added_as_stock_adds_them() {
        let mut t = T::new(desk());
        drift(&mut t.w, 0.0);
        let out = t.scan();
        let names: Vec<(u32, &str)> = out
            .added
            .iter()
            .map(|s| (s.number, s.name.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                (1, "On/Off CC24C1223344 1"),
                (2, "On/Off CC24C1223344 2"),
                (3, "Humidity AEI1FA0B0C2D"),
                (4, "Temperature AEI1FA0B0C2D"),
                (5, "AirPressure PJ82A1102030"),
                (6, "Temperature PJ82A1102030"),
                (7, "AirFlow PRB3B2112131"),
                (8, "Temperature 28-0316a2795cff"),
            ]
        );
        assert_eq!(out.events.iter().filter(|e| e.0 == "sensor").count(), 8);
        let h = &out.added[2];
        assert_eq!(h.id, "26-00000186a3c1-humidity");
        assert_eq!(h.thresholds, Thresholds::stock(Kind::Humidity));
        assert_eq!(out.added[0].contact, Some(ContactSettings::default()));
        // The DS18B20's first conversion is read on the next scan; the rest read at once.
        assert_eq!(
            sensor(&out, &format!("{DS18}-temperature")).status,
            SensorStatus::Unavailable
        );
        assert_eq!(
            sensor(&out, "26-00000186a3c1-humidity").status,
            SensorStatus::Normal
        );
        let out = t.scan();
        assert!(
            out.added.is_empty() && out.events.is_empty(),
            "{:?}",
            out.events
        );
        let s = sensor(&out, &format!("{DS18}-temperature"));
        assert_eq!(
            (s.status, s.value, s.unit),
            (SensorStatus::Normal, Some(23.38), "°C")
        );
        assert_eq!(s.chip.as_deref(), Some("DS18B20"));
        let c = sensor(&out, &format!("{CC2}-contact1"));
        assert_eq!(
            (c.input, c.status, c.value),
            (Some("open"), SensorStatus::Normal, None)
        );
        assert_eq!(
            out.bus,
            SensorBus {
                ok: true,
                error: None,
                devices: 5,
                unsupported: vec![]
            }
        );
    }

    #[test]
    fn thresholds_with_hysteresis() {
        let mut t = T::new(vec![SimChip::new(
            DS18,
            Model::Ds18 {
                family: 0x28,
                t: 25.0,
            },
        )]);
        let id = format!("{DS18}-temperature");
        t.scan();
        t.scan();
        let status = |t: &mut T, v: f64| {
            t.set_temp(DS18, v);
            // The reading is the conversion one scan before.
            t.scan();
            let out = t.scan();
            (sensor(&out, &id).status, out.events)
        };
        let (s, e) = status(&mut t, 56.0);
        assert_eq!(s, SensorStatus::AboveUpperWarning);
        assert_eq!(e[0].0, "alarm");
        assert!(e[0].1.contains("above upper warning (56.0 °C)"), "{e:?}");
        assert_eq!(status(&mut t, 61.0).0, SensorStatus::AboveUpperCritical);
        assert_eq!(
            status(&mut t, 59.5).0,
            SensorStatus::AboveUpperCritical,
            "within the hysteresis"
        );
        assert_eq!(status(&mut t, 58.9).0, SensorStatus::AboveUpperWarning);
        assert_eq!(status(&mut t, 54.5).0, SensorStatus::AboveUpperWarning);
        let (s, e) = status(&mut t, 53.9);
        assert_eq!(s, SensorStatus::Normal);
        assert!(e[0].1.contains("back to normal"), "{e:?}");
        assert_eq!(
            status(&mut t, -5.0).0,
            SensorStatus::BelowLowerCritical,
            "below zero reads"
        );
        assert_eq!(status(&mut t, 18.5).0, SensorStatus::BelowLowerCritical);
        assert_eq!(status(&mut t, 19.5).0, SensorStatus::BelowLowerWarning);
        // Thresholds off: no alarm.
        t.cfg.sensors[0].thresholds.as_mut().unwrap().lower_warning = None;
        t.cfg.sensors[0].thresholds.as_mut().unwrap().lower_critical = None;
        assert_eq!(status(&mut t, 0.0).0, SensorStatus::Normal);
    }

    #[test]
    fn contacts_and_their_normal_state() {
        let mut t = T::new(desk());
        drift(&mut t.w, 0.0);
        let id = format!("{CC2}-contact1");
        t.scan();
        t.w.set_level(CC2, 0, false);
        let out = t.scan();
        let s = sensor(&out, &id);
        assert_eq!((s.status, s.input), (SensorStatus::Alarm, Some("closed")));
        assert!(
            out.events
                .iter()
                .any(|e| e.1.contains("alarm (contact closed)")),
            "{:?}",
            out.events
        );
        // Normally closed: closed is normal, open the alarm.
        t.cfg
            .sensors
            .iter_mut()
            .find(|s| s.id == id)
            .unwrap()
            .contact = Some(ContactSettings {
            normal: NormalState::Closed,
            ..Default::default()
        });
        assert_eq!(sensor(&t.scan(), &id).status, SensorStatus::Normal);
        // Open and closed again between scans: an alarm for one scan.
        t.w.set_level(CC2, 0, true);
        t.w.set_level(CC2, 0, false);
        assert_eq!(sensor(&t.scan(), &id).status, SensorStatus::Alarm);
        assert_eq!(sensor(&t.scan(), &id).status, SensorStatus::Normal);
    }

    #[test]
    fn lost_after_three_scans_and_back() {
        let mut t = T::new(vec![SimChip::new(
            DS18,
            Model::Ds18 {
                family: 0x28,
                t: 22.0,
            },
        )]);
        let id = format!("{DS18}-temperature");
        t.scan();
        t.scan();
        t.w.chip(DS18).present = false;
        for _ in 0..2 {
            let out = t.scan();
            assert!(sensor(&out, &id).connected);
            assert!(out.events.is_empty());
        }
        let out = t.scan();
        let s = sensor(&out, &id);
        assert_eq!(
            (s.connected, s.status, s.value),
            (false, SensorStatus::Unavailable, None)
        );
        assert!(out.events[0].1.contains("lost"), "{:?}", out.events);
        assert_eq!(t.cfg.sensors.len(), 1, "settings kept");
        t.w.chip(DS18).present = true;
        let out = t.scan();
        assert!(
            out.events[0].1.contains("connected again"),
            "{:?}",
            out.events
        );
        assert!(sensor(&out, &id).connected);
        assert_eq!(sensor(&t.scan(), &id).status, SensorStatus::Normal);
    }

    #[test]
    fn a_forgotten_sensor_comes_back_as_new() {
        let mut t = T::new(vec![SimChip::new(
            DS18,
            Model::Ds18 {
                family: 0x28,
                t: 22.0,
            },
        )]);
        t.scan();
        t.scan();
        t.cfg.sensors[0].name = "Inlet".into();
        t.w.chip(DS18).present = false;
        for _ in 0..3 {
            t.scan();
        }
        t.cfg.sensors.clear();
        assert!(t.scan().sensors.is_empty());
        t.w.chip(DS18).present = true;
        let out = t.scan();
        assert_eq!(out.added.len(), 1);
        assert_eq!(out.added[0].name, "Temperature 28-0316a2795cff");
        assert!(
            !out.events.iter().any(|e| e.1.contains("connected again")),
            "{:?}",
            out.events
        );
    }

    #[test]
    fn imported_settings_apply_when_the_sensor_turns_up() {
        let mut t = T::new(desk());
        drift(&mut t.w, 0.0);
        let th = Thresholds {
            lower_critical: None,
            lower_warning: Some(20.0),
            upper_warning: Some(60.0),
            upper_critical: None,
            hysteresis: 2.0,
        };
        t.cfg.sensor_imports = vec![
            SensorImport {
                number: Some(9),
                serial: "AEI1FA0B0C2D".into(),
                kind: Kind::Humidity,
                channel: 1,
                rom_code: None,
                name: "Rack 3 humidity".into(),
                location: crate::config::Location {
                    x: "Rack 3".into(),
                    y: "top".into(),
                    z: "42".into(),
                },
                thresholds: Some(th.clone()),
                contact: None,
            },
            SensorImport {
                number: None,
                serial: "nothing".into(),
                kind: Kind::Temperature,
                channel: 1,
                rom_code: crate::onewire::rom_code(DS18),
                name: "Inlet air".into(),
                location: Default::default(),
                thresholds: None,
                contact: None,
            },
        ];
        let out = t.scan();
        let h = out.added.iter().find(|s| s.kind == Kind::Humidity).unwrap();
        assert_eq!(
            (h.name.as_str(), h.location.x.as_str(), &h.thresholds),
            ("Rack 3 humidity", "Rack 3", &Some(th))
        );
        assert_eq!(h.number, 9, "stock's sensor ID kept");
        let d = out.added.iter().find(|s| s.id.starts_with(DS18)).unwrap();
        assert_eq!(d.name, "Inlet air", "matched by ROM code");
        assert_eq!(d.thresholds, Thresholds::stock(Kind::Temperature));
        assert_eq!(out.used_imports.len(), 2);
        assert!(t.cfg.sensor_imports.is_empty());
        assert!(
            out.events
                .iter()
                .any(|e| e.1.contains("settings from stock"))
        );
    }

    #[test]
    fn odd_devices() {
        let mut t = T::new(vec![
            SimChip::new(
                "26-000000000009",
                Model::Ds2438 {
                    page3: crate::onewire::sim::page3("AEI", [1, 2, 3, 4, 5]),
                    t: 20.0,
                    vad: 2.0,
                    vdd: 5.0,
                },
            ),
            SimChip::new(
                DS18,
                Model::Ds18 {
                    family: 0x28,
                    t: 85.0,
                },
            ),
        ]);
        // A DS2438 whose page 3 never reads: a temperature sensor after 3 scans.
        t.w.corrupt = 3 * 4 * 4;
        for _ in 0..2 {
            assert!(t.scan().added.iter().all(|s| !s.id.starts_with("26-")));
        }
        t.w.corrupt = 4 * 4;
        let out = t.scan();
        let ds2438: Vec<&SensorConfig> = out
            .added
            .iter()
            .filter(|s| s.id.starts_with("26-"))
            .collect();
        assert_eq!(ds2438.len(), 1);
        assert_eq!(ds2438[0].kind, Kind::Temperature);
        // A DS18B20 reading its power-on 85 °C first: unavailable, not 85.
        let s = sensor(&t.scan(), &format!("{DS18}-temperature"));
        assert_eq!((s.status, s.value), (SensorStatus::Unavailable, None));
        t.set_temp(DS18, 24.0);
        t.scan();
        assert_eq!(
            sensor(&t.scan(), &format!("{DS18}-temperature")).value,
            Some(24.0)
        );
    }
}
