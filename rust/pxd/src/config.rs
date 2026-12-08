//! Persistent settings (JSON, written atomically). Secrets (passwords, keys) live in their own files.
use crate::onewire::Kind;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// External sensors kept in the settings, connected or not (stock manages 16; it's an IPMI limit).
pub const MAX_SENSORS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Startup {
    On,
    Off,
    /// The state the outlet had before the PSoC lost power.
    Last,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OutletConfig {
    pub name: String,
    /// None = the unit default.
    pub startup: Option<Startup>,
    /// Off-time when cycling; None = the unit default.
    pub cycle_delay_s: Option<u32>,
    pub current_warn_a: Option<f64>,
    pub current_crit_a: Option<f64>,
    /// Never switched off, only cycled (pxd turns it back on by itself), and always on at power-up:
    /// for an outlet whose load keeps the PDU on the network, such as its network switch. An "off"
    /// for several outlets leaves it on. An admin can clear it.
    pub critical: bool,
}

/// MQTT / Home Assistant (`src/mqtt.rs`). The broker password is kept apart, in `mqtt-password`
/// (mode 0600), and never returned by the API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MqttSettings {
    pub enabled: bool,
    pub host: String,
    /// 1883 plain; 8883 is TLS's usual.
    pub port: u16,
    /// TLS to the broker (MQTT over TLS), checking its certificate.
    pub tls: bool,
    /// TLS: trust only this certificate or CA (PEM); empty = the public CAs.
    pub ca: String,
    pub username: String,
    /// This PDU in topics and in Home Assistant (`pdu/<node_id>/...`).
    pub node_id: String,
    pub base_topic: String,
    pub discovery_prefix: String,
    /// Meter updates every this many seconds (switching is published at once).
    pub interval_s: u32,
    /// Accept ON/OFF/CYCLE on `.../outlet/<n>/set`.
    pub allow_switching: bool,
    /// Outlets MQTT may switch; None = all.
    pub switch_outlets: Option<Vec<u8>>,
}

impl Default for MqttSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 1883,
            tls: false,
            ca: String::new(),
            username: String::new(),
            node_id: "pdu".into(),
            base_topic: "pdu".into(),
            discovery_prefix: "homeassistant".into(),
            interval_s: 10,
            allow_switching: false,
            switch_outlets: None,
        }
    }
}

/// The event kinds (the event log's `kind`), for choosing what's sent by syslog and email.
pub const EVENT_KINDS: [&str; 11] = [
    "alarm", "auth", "bus", "config", "cycle", "error", "mqtt", "psoc", "sensor", "switch",
    "system",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    Udp,
    Tcp,
    Tls,
}

/// Events to a syslog server (`notify.rs`), RFC 5424.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyslogSettings {
    pub enabled: bool,
    pub host: String,
    /// 0: the transport's own (514; 6514 for TLS).
    pub port: u16,
    pub transport: Transport,
    /// TLS: trust only this certificate or CA (PEM); empty = the public CAs.
    pub ca: String,
    /// 0-23; 16 = local0.
    pub facility: u8,
    /// Event kinds sent; empty = all.
    pub kinds: Vec<String>,
}

impl Default for SyslogSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 0,
            transport: Transport::Udp,
            ca: String::new(),
            facility: 16,
            kinds: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Security {
    /// Plain, then STARTTLS (required).
    Starttls,
    /// TLS from the start (SMTPS).
    Tls,
    /// No encryption (a relay on the LAN; no password then).
    None,
}

/// Events by email (`notify.rs`), batched. The server's password is kept apart, like MQTT's
/// (`smtp-password`, mode 0600), and never returned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmailSettings {
    pub enabled: bool,
    pub server: String,
    /// 0: the security's own (587 STARTTLS, 465 TLS, 25 none).
    pub port: u16,
    pub security: Security,
    /// TLS: trust only this certificate or CA (PEM); empty = the public CAs.
    pub ca: String,
    /// Empty: no sign-in.
    pub username: String,
    pub from: String,
    pub to: Vec<String>,
    /// Event kinds sent; empty = all.
    pub kinds: Vec<String>,
}

impl Default for EmailSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            server: String::new(),
            port: 0,
            security: Security::Starttls,
            ca: String::new(),
            username: String::new(),
            from: String::new(),
            to: Vec::new(),
            kinds: ["alarm", "error", "sensor", "system"]
                .map(String::from)
                .to_vec(),
        }
    }
}

/// A host name or IP address to connect to.
pub fn host_ok(h: &str) -> bool {
    h.parse::<std::net::IpAddr>().is_ok()
        || (!h.is_empty()
            && h.len() <= 253
            && h.split('.').all(|l| {
                !l.is_empty()
                    && l.len() <= 63
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }))
}

/// An email address, plainly: something@host, no spaces, brackets or control characters.
pub fn email_ok(a: &str) -> bool {
    a.len() <= 254
        && a.split_once('@').is_some_and(|(l, d)| {
            !l.is_empty() && !d.contains('@') && host_ok(d) && d.contains('.')
        })
        && !a
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "<>(),;:\\\"[]".contains(c))
}

fn kinds_ok(k: &[String]) -> Result<(), String> {
    match k.iter().find(|k| !EVENT_KINDS.contains(&k.as_str())) {
        Some(x) => Err(format!(
            "no event kind {x:?} (there are {})",
            EVENT_KINDS.join(", ")
        )),
        None => Ok(()),
    }
}

fn ca_ok(pem: &str) -> Result<(), String> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    if pem.trim().is_empty() {
        return Ok(());
    }
    let n = CertificateDer::pem_slice_iter(pem.as_bytes())
        .map(|c| c.map_err(|_| ()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|()| "the trusted certificate isn't PEM".to_string())?
        .len();
    if n == 0 || n > 8 {
        return Err("the trusted certificate: 1 to 8 PEM certificates".into());
    }
    Ok(())
}

impl SyslogSettings {
    pub fn validate(&self) -> Result<(), String> {
        if (self.enabled || !self.host.is_empty()) && !host_ok(&self.host) {
            return Err("syslog: a server's host name or IP address".into());
        }
        if self.facility > 23 {
            return Err("syslog: facility 0-23".into());
        }
        kinds_ok(&self.kinds).map_err(|e| format!("syslog: {e}"))?;
        ca_ok(&self.ca).map_err(|e| format!("syslog: {e}"))
    }

    pub fn port(&self) -> u16 {
        match (self.port, self.transport) {
            (0, Transport::Tls) => 6514,
            (0, _) => 514,
            (p, _) => p,
        }
    }
}

impl EmailSettings {
    pub fn validate(&self) -> Result<(), String> {
        if (self.enabled || !self.server.is_empty()) && !host_ok(&self.server) {
            return Err("email: the server's host name or IP address".into());
        }
        if self.enabled && self.from.is_empty() {
            return Err("email: a From address".into());
        }
        if !self.from.is_empty() && !email_ok(&self.from) {
            return Err(format!("email: {:?} isn't an email address", self.from));
        }
        if self.enabled && self.to.is_empty() {
            return Err("email: at least one address to send to".into());
        }
        if self.to.len() > 10 {
            return Err("email: at most 10 addresses".into());
        }
        if let Some(a) = self.to.iter().find(|a| !email_ok(a)) {
            return Err(format!("email: {a:?} isn't an email address"));
        }
        if self.username.len() > 128 || self.username.chars().any(char::is_control) {
            return Err("email: the user name is up to 128 characters".into());
        }
        if !self.username.is_empty() && self.security == Security::None {
            return Err("email: a password only goes over TLS: choose STARTTLS or TLS".into());
        }
        kinds_ok(&self.kinds).map_err(|e| format!("email: {e}"))?;
        ca_ok(&self.ca).map_err(|e| format!("email: {e}"))
    }

    pub fn port(&self) -> u16 {
        match (self.port, self.security) {
            (0, Security::Starttls) => 587,
            (0, Security::Tls) => 465,
            (0, Security::None) => 25,
            (p, _) => p,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    /// Stable: the API, MQTT topics and Home Assistant address the group by it, so renaming or
    /// reordering groups never moves a command to another group. `[a-z0-9-]`, 1-32 characters;
    /// made from the name when a group is created without one.
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub members: Vec<u8>,
}

/// A group id made from `name`: lower case, runs of other characters as one hyphen.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.truncate(28);
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "group".into() } else { out }
}

pub fn valid_group_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub model: String,
    pub outlets: Vec<OutletConfig>,
    pub startup_default: Startup,
    /// Delay between outlets when several are switched on together (stock default 200 ms).
    pub sequence_delay_ms: u32,
    /// Off-time when cycling (stock default 10 s).
    pub cycle_delay_s: u32,
    /// Hysteresis for current alarms.
    pub current_hysteresis_a: f64,
    pub groups: Vec<Group>,
    /// Power-on order when several outlets are switched on together (outlet numbers); outlets not
    /// listed come after, in number order. Empty = number order.
    pub sequence_order: Vec<u8>,
    pub mqtt: MqttSettings,
    pub controller: ControllerSettings,
    /// External 1-Wire sensors (`sensors.rs`), added as they're first seen and kept until forgotten.
    pub sensors: Vec<SensorConfig>,
    /// Sensor settings imported from stock, applied when a matching sensor is first seen.
    pub sensor_imports: Vec<SensorImport>,
    /// The site's altitude (m): air pressure sensors correct for it (stock's `elevation.Altitude`).
    pub altitude_m: f64,
    pub syslog: SyslogSettings,
    pub email: EmailSettings,
    /// The price of a kWh, for the costs in the statistics (`stats.rs`); none = no costs.
    pub price_per_kwh: Option<f64>,
    /// The price's currency, an ISO 4217 code ("GBP"), or empty (costs shown as plain numbers).
    pub currency: String,
    /// The PDU's timezone, an IANA name pxd knows (`tz.rs`): its days, for the statistics.
    pub timezone: String,
}

/// An external sensor's settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorConfig {
    /// "<device>-<what>": "28-0316a2795cff-temperature", "12-0000001a2b3c-contact1". Stable: the API,
    /// MQTT topics and Home Assistant address the sensor by it.
    pub id: String,
    /// Stock's sensor ID: the lowest number free when the sensor was first seen. The order they're listed in.
    pub number: u32,
    pub kind: Kind,
    /// 1; contacts 1 or 2.
    pub channel: u8,
    /// Stock's serial number (DS2438 and DS2406 sensors carry one), else the device id.
    pub serial: String,
    pub name: String,
    #[serde(default)]
    pub location: Location,
    /// Measurements only: the alarm thresholds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thresholds: Option<Thresholds>,
    /// Contacts only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<ContactSettings>,
}

/// Where a sensor is: stock's X, Y and Z coordinates, free text (up to 24 characters each).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Location {
    pub x: String,
    pub y: String,
    pub z: String,
}

/// A measurement's alarm thresholds, in its unit; any can be off (null). An alarm clears once the value is
/// `hysteresis` back inside the threshold.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thresholds {
    pub lower_critical: Option<f64>,
    pub lower_warning: Option<f64>,
    pub upper_warning: Option<f64>,
    pub upper_critical: Option<f64>,
    pub hysteresis: f64,
}

impl Thresholds {
    /// Stock's defaults (its topology's), except two hysteresis values: stock's 22 °C and 63 Pa would hold
    /// an alarm long after the cause has gone.
    pub fn stock(kind: Kind) -> Option<Thresholds> {
        let t = |lc, lw, uw, uc, h| Thresholds {
            lower_critical: Some(lc),
            lower_warning: Some(lw),
            upper_warning: Some(uw),
            upper_critical: Some(uc),
            hysteresis: h,
        };
        match kind {
            Kind::Temperature => Some(t(18.0, 20.0, 55.0, 60.0, 1.0)),
            Kind::Humidity => Some(t(10.0, 15.0, 85.0, 90.0, 1.0)),
            Kind::AirPressure => Some(t(12.0, 25.0, 80.0, 105.0, 5.0)),
            Kind::AirFlow => Some(t(0.39, 0.80, 2.61, 3.20, 0.09)),
            Kind::Contact => None,
        }
    }

    /// The values a measurement can take (thresholds must be inside), and the largest hysteresis.
    pub fn range(kind: Kind) -> (f64, f64, f64) {
        match kind {
            Kind::Temperature => (-55.0, 125.0, 20.0),
            Kind::Humidity => (0.0, 100.0, 20.0),
            Kind::AirPressure => (-55.0, 185.0, 50.0),
            Kind::AirFlow => (0.0, 4.0, 1.0),
            Kind::Contact => (0.0, 0.0, 0.0),
        }
    }

    pub fn validate(&self, kind: Kind) -> Result<(), String> {
        let (lo, hi, hmax) = Self::range(kind);
        let u = kind.unit();
        let all = [
            self.lower_critical,
            self.lower_warning,
            self.upper_warning,
            self.upper_critical,
        ];
        if all
            .iter()
            .flatten()
            .any(|x| !(lo..=hi).contains(x) || !x.is_finite())
        {
            return Err(format!("thresholds: {lo} to {hi} {u}"));
        }
        if !(0.0..=hmax).contains(&self.hysteresis) {
            return Err(format!("hysteresis: 0 to {hmax} {u}"));
        }
        // Stock's rules: lower critical <= lower warning < upper warning <= upper critical.
        if let (Some(c), Some(w)) = (self.lower_critical, self.lower_warning)
            && c > w
        {
            return Err("the lower critical threshold is above the lower warning one".into());
        }
        if let (Some(w), Some(c)) = (self.upper_warning, self.upper_critical)
            && w > c
        {
            return Err("the upper warning threshold is above the upper critical one".into());
        }
        let lower = [self.lower_critical, self.lower_warning]
            .into_iter()
            .flatten()
            .fold(f64::NEG_INFINITY, f64::max);
        let upper = [self.upper_warning, self.upper_critical]
            .into_iter()
            .flatten()
            .fold(f64::INFINITY, f64::min);
        if lower >= upper {
            return Err("the lower thresholds must be below the upper ones".into());
        }
        Ok(())
    }
}

/// What a contact sensor is (stock's subtypes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ContactType {
    #[default]
    Contact,
    Smoke,
    Water,
    Vibration,
}

/// A contact's normal state: the other one is an alarm. Stock always alarms on closed (a dry contact pulls
/// the input low), as "open" does here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NormalState {
    #[default]
    Open,
    Closed,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContactSettings {
    #[serde(rename = "type")]
    pub kind: ContactType,
    pub normal: NormalState,
}

/// A sensor's settings from stock (its `extsens` entries), for when the sensor turns up: matched by ROM code
/// if stock had one, else by serial number, kind and channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorImport {
    /// Stock's sensor ID, kept if it's free when the sensor turns up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    pub serial: String,
    pub kind: Kind,
    pub channel: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rom_code: Option<String>,
    pub name: String,
    #[serde(default)]
    pub location: Location,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thresholds: Option<Thresholds>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<ContactSettings>,
}

/// The controller's own alarms (`beeper.rs`): the beeper, and the limits for the controller board's
/// temperature (stock's "CPU Temp." sensor, with stock's defaults).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ControllerSettings {
    /// Sound the beeper while an alarm stands (stock always does).
    pub beeper: bool,
    /// An alarm at or below this temperature (°C).
    pub temperature_low_c: f64,
    /// An alarm at or above this temperature (°C).
    pub temperature_high_c: f64,
}

impl Default for ControllerSettings {
    fn default() -> Self {
        Self {
            beeper: true,
            temperature_low_c: 20.0,
            temperature_high_c: 65.0,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: "8x1".into(),
            outlets: Vec::new(),
            startup_default: Startup::Last,
            sequence_delay_ms: 200,
            cycle_delay_s: 10,
            current_hysteresis_a: 0.1,
            groups: Vec::new(),
            sequence_order: Vec::new(),
            mqtt: MqttSettings::default(),
            controller: ControllerSettings::default(),
            sensors: Vec::new(),
            sensor_imports: Vec::new(),
            altitude_m: 0.0,
            syslog: SyslogSettings::default(),
            email: EmailSettings::default(),
            price_per_kwh: None,
            currency: String::new(),
            timezone: "UTC".into(),
        }
    }
}

impl Config {
    /// The timezone's rule (UTC if the name isn't known: `validate` refuses that).
    pub fn tz(&self) -> crate::tz::Tz {
        crate::tz::zone(&self.timezone).unwrap_or(crate::tz::Tz::UTC)
    }

    /// Defaults for `n_outlets` outlets named "Outlet 1".."Outlet n".
    pub fn for_outlets(model: &str, n_outlets: u8) -> Self {
        Self {
            model: model.into(),
            outlets: (1..=n_outlets)
                .map(|n| OutletConfig {
                    name: format!("Outlet {n}"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut c: Self =
            serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))?;
        c.normalise_groups();
        Ok(c)
    }

    /// Give every group without an id one (from its name, unique), and drop repeated members.
    pub fn normalise_groups(&mut self) {
        let mut used: Vec<String> = self
            .groups
            .iter()
            .filter(|g| valid_group_id(&g.id))
            .map(|g| g.id.clone())
            .collect();
        for g in &mut self.groups {
            let mut seen = Vec::new();
            g.members.retain(|m| {
                let new = !seen.contains(m);
                seen.push(*m);
                new
            });
            if valid_group_id(&g.id) {
                continue;
            }
            let base = slug(&g.name);
            let mut id = base.clone();
            let mut k = 2;
            while used.contains(&id) {
                id = format!("{base}-{k}");
                k += 1;
            }
            used.push(id.clone());
            g.id = id;
        }
    }

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    /// Everything within range, for a unit with `n` outlets. Every change (API, stock import) is
    /// checked with this before it's saved or used.
    pub fn validate(&self, n: u8) -> Result<(), String> {
        let name_ok = |s: &str| {
            !s.trim().is_empty() && s.chars().count() <= 32 && !s.chars().any(char::is_control)
        };
        let outlet_ok = |m: &u8| (1..=n).contains(m);
        if self.outlets.len() != usize::from(n) {
            return Err(format!(
                "{} outlet settings for {n} outlets",
                self.outlets.len()
            ));
        }
        if self.sequence_delay_ms > 255_000 {
            return Err("sequence delay: 0-255000 ms".into());
        }
        if !(1..=3600).contains(&self.cycle_delay_s) {
            return Err("cycle delay: 1-3600 s".into());
        }
        if !(0.0..=5.0).contains(&self.current_hysteresis_a) {
            return Err("current hysteresis: 0-5 A".into());
        }
        let c = &self.controller;
        if !(-40.0..=125.0).contains(&c.temperature_low_c)
            || !(-40.0..=125.0).contains(&c.temperature_high_c)
        {
            return Err("controller temperature limits: -40 to 125 °C".into());
        }
        // Each alarm clears 1 °C back inside its limit: the two mustn't overlap.
        if c.temperature_high_c - c.temperature_low_c < 2.0 {
            return Err(
                "controller temperature limits: the high one at least 2 °C above the low one"
                    .into(),
            );
        }
        for (i, o) in self.outlets.iter().enumerate() {
            let k = i + 1;
            if !name_ok(&o.name) {
                return Err(format!("outlet {k}: names are 1-32 characters"));
            }
            if o.cycle_delay_s.is_some_and(|d| !(1..=3600).contains(&d)) {
                return Err(format!("outlet {k}: cycle delay 1-3600 s"));
            }
            for a in [o.current_warn_a, o.current_crit_a].into_iter().flatten() {
                if !(0.0..=32.0).contains(&a) {
                    return Err(format!("outlet {k}: current thresholds 0-32 A"));
                }
            }
            if let (Some(w), Some(c)) = (o.current_warn_a, o.current_crit_a)
                && w > c
            {
                return Err(format!(
                    "outlet {k}: the warning threshold is above the critical one"
                ));
            }
            if o.critical && o.startup == Some(Startup::Off) {
                return Err(format!(
                    "outlet {k} is critical: it always comes on at power-up, so its startup state can't be off"
                ));
            }
        }
        self.syslog.validate()?;
        self.email.validate()?;
        ca_ok(&self.mqtt.ca).map_err(|e| format!("mqtt: {e}"))?;
        if self.groups.len() > 32 {
            return Err("at most 32 groups".into());
        }
        for (i, g) in self.groups.iter().enumerate() {
            if !valid_group_id(&g.id) || self.groups[..i].iter().any(|x| x.id == g.id) {
                return Err(format!(
                    "group {:?}: ids are unique, a-z 0-9 -, 1-32 characters",
                    g.id
                ));
            }
            if !name_ok(&g.name) {
                return Err("group names: 1-32 characters".into());
            }
            if g.members.is_empty() || !g.members.iter().all(outlet_ok) {
                return Err(format!("group {}: outlets 1-{n}, at least one", g.name));
            }
        }
        if !(0.0..=10000.0).contains(&self.altitude_m) {
            return Err("altitude: 0-10000 m".into());
        }
        if self
            .price_per_kwh
            .is_some_and(|p| !(p.is_finite() && p > 0.0 && p <= 100.0))
        {
            return Err("price per kWh: more than 0, at most 100".into());
        }
        if !(self.currency.is_empty()
            || (self.currency.len() == 3 && self.currency.bytes().all(|b| b.is_ascii_uppercase())))
        {
            return Err("currency: a three-letter code (GBP, EUR, USD), or empty".into());
        }
        if crate::tz::posix(&self.timezone).is_none() {
            return Err(format!(
                "timezone {:?}: not one NeoPDU knows (GET /settings/timezones lists them)",
                self.timezone
            ));
        }
        if self.sensors.len() > MAX_SENSORS || self.sensor_imports.len() > MAX_SENSORS {
            return Err(format!("at most {MAX_SENSORS} sensors"));
        }
        for (i, s) in self.sensors.iter().enumerate() {
            let earlier = &self.sensors[..i];
            if s.id.is_empty()
                || s.id.len() > 48
                || !s
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
                || earlier.iter().any(|x| x.id == s.id)
            {
                return Err(format!("sensor {:?}: ids are unique, a-z 0-9 - _", s.id));
            }
            if s.number == 0 || earlier.iter().any(|x| x.number == s.number) {
                return Err(format!("sensor {}: numbers are unique, from 1", s.id));
            }
            check_sensor(
                &s.name,
                s.kind,
                &s.location,
                s.thresholds.as_ref(),
                s.contact.as_ref(),
            )
            .map_err(|e| format!("sensor {}: {e}", s.number))?;
        }
        for s in &self.sensor_imports {
            check_sensor(
                &s.name,
                s.kind,
                &s.location,
                s.thresholds.as_ref(),
                s.contact.as_ref(),
            )
            .map_err(|e| format!("imported sensor {}: {e}", s.serial))?;
        }
        if !self.sequence_order.iter().all(outlet_ok)
            || (1..self.sequence_order.len())
                .any(|i| self.sequence_order[..i].contains(&self.sequence_order[i]))
        {
            return Err(format!("power-on order: outlets 1-{n}, each once"));
        }
        Ok(())
    }

    /// Write to a temporary file, fsync, then rename over the old one (atomic on JFFS2 and ext4).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        write_atomic(
            path,
            serde_json::to_string_pretty(self)
                .map_err(|e| e.to_string())?
                .as_bytes(),
        )
    }

    pub fn outlet(&self, n: u8) -> Option<&OutletConfig> {
        self.outlets.get(usize::from(n).checked_sub(1)?)
    }

    pub fn cycle_delay(&self, n: u8) -> u32 {
        self.outlet(n)
            .and_then(|o| o.cycle_delay_s)
            .unwrap_or(self.cycle_delay_s)
    }

    /// A critical outlet comes on at power-up whatever the unit default says.
    pub fn startup(&self, n: u8) -> Startup {
        if self.critical(n) {
            return Startup::On;
        }
        self.outlet(n)
            .and_then(|o| o.startup)
            .unwrap_or(self.startup_default)
    }

    /// Outlet `n` is critical: never switched off, only cycled.
    pub fn critical(&self, n: u8) -> bool {
        self.outlet(n).is_some_and(|o| o.critical)
    }

    /// "outlet 3 (Network)" or "outlets 3 (Network) and 5 (Router)", for messages.
    pub fn outlet_names(&self, ns: &[u8]) -> String {
        let one = |n: &u8| match self.outlet(*n).map(|o| o.name.as_str()) {
            Some(name) if !name.is_empty() => format!("{n} ({name})"),
            _ => n.to_string(),
        };
        let mut v: Vec<String> = ns.iter().map(one).collect();
        let last = v.pop().unwrap_or_default();
        match v.len() {
            0 => format!("outlet {last}"),
            _ => format!("outlets {} and {last}", v.join(", ")),
        }
    }
}

/// A sensor's name, location, and thresholds or contact settings (whichever its kind has).
fn check_sensor(
    name: &str,
    kind: Kind,
    l: &Location,
    t: Option<&Thresholds>,
    c: Option<&ContactSettings>,
) -> Result<(), String> {
    if name.trim().is_empty() || name.chars().count() > 32 || name.chars().any(char::is_control) {
        return Err("names are 1-32 characters".into());
    }
    if [&l.x, &l.y, &l.z]
        .iter()
        .any(|s| s.chars().count() > 24 || s.chars().any(char::is_control))
    {
        return Err("locations: up to 24 characters each".into());
    }
    match (kind, t, c) {
        (Kind::Contact, None, _) => Ok(()),
        (Kind::Contact, Some(_), _) => Err("contacts have no thresholds".into()),
        (_, _, Some(_)) => Err("only contacts have contact settings".into()),
        (_, Some(t), None) => t.validate(kind),
        (_, None, None) => Ok(()),
    }
}

/// Write `data` to a temporary file beside `path`, fsync, then rename over `path` (atomic on JFFS2
/// and ext4). Each call has its own temporary name, so two threads saving at once can't mix.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp{n}"));
    let tmp = path.with_file_name(name);
    let r = std::fs::File::create(&tmp)
        .and_then(|mut f| f.write_all(data).and_then(|_| f.sync_all()))
        .map_err(|e| format!("{}: {e}", tmp.display()))
        .and_then(|_| std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display())));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}
