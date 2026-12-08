//! External 1-Wire sensors at the chip level. pxd speaks to each chip itself, as stock
//! does, through the kernel's raw per-device file: `/sys/bus/w1/devices/<id>/rw`. A write resets the bus,
//! selects the device (Match ROM) and sends the bytes, or sends nothing if the device doesn't answer the
//! reset; a read reads bytes. The kernel only finds devices (the DS2482 bridge, a search every 3 s with
//! `wire.timeout=3`); it has no drivers for these chips, or it would take them and give no `rw` file.
//!
//! The chips stock 1.5.13 supports, and what they become:
//! - DS18S20, DS1822, DS18B20 (families 0x10, 0x22, 0x28): a temperature.
//! - DS2438 (0x26): Raritan's tag in page 3 says what it measures. "AEI": humidity and temperature; "PJ8":
//!   air pressure and temperature; "PRB": air flow; anything else: temperature.
//! - DS2406 (0x12): two contacts (one if the chip has one channel).
//!
//! The conversions are stock's (its humidity formula, air pressure with its altitude curve, air flow from its
//! voltage curve). Unlike stock:
//! - temperatures below 0 °C read correctly (stock decoded them as sign and magnitude, and got about -127);
//! - an out-of-range DS18x20 is unavailable (stock showed 107.5 °C, an alarm);
//! - every read is checked: a CRC where the chip sends one, otherwise two reads that must agree.
use serde::{Deserialize, Serialize};
use std::io;
use std::time::{Duration, Instant};

/// What a sensor measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Temperature,
    Humidity,
    AirPressure,
    AirFlow,
    Contact,
}

impl Kind {
    /// The id suffix and the API's word: "temperature", "humidity", "air_pressure", "air_flow", "contact".
    pub fn key(self) -> &'static str {
        match self {
            Kind::Temperature => "temperature",
            Kind::Humidity => "humidity",
            Kind::AirPressure => "air_pressure",
            Kind::AirFlow => "air_flow",
            Kind::Contact => "contact",
        }
    }

    /// As stock names it in a new sensor's default name.
    pub fn stock_name(self) -> &'static str {
        match self {
            Kind::Temperature => "Temperature",
            Kind::Humidity => "Humidity",
            Kind::AirPressure => "AirPressure",
            Kind::AirFlow => "AirFlow",
            Kind::Contact => "On/Off",
        }
    }

    pub fn unit(self) -> &'static str {
        match self {
            Kind::Temperature => "°C",
            Kind::Humidity => "%",
            Kind::AirPressure => "Pa",
            Kind::AirFlow => "m/s",
            Kind::Contact => "",
        }
    }
}

/// The bus: the devices on it, and raw transactions with one of them.
pub trait Wire: Send {
    /// The devices the bus master knows, as the kernel names them ("28-0316a2795cff").
    fn devices(&mut self) -> io::Result<Vec<String>>;
    /// Reset the bus, select `dev` and send `data`. An error if the device doesn't answer.
    fn write(&mut self, dev: &str, data: &[u8]) -> io::Result<()>;
    /// Read `n` bytes (what `dev` sends after the last write to it).
    fn read(&mut self, dev: &str, n: usize) -> io::Result<Vec<u8>>;
    /// Wait for a conversion (the simulator's chips finish at once).
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The kernel's 1-Wire bus (`/sys/bus/w1/devices`).
pub struct SysfsWire {
    root: std::path::PathBuf,
}

impl Default for SysfsWire {
    fn default() -> Self {
        SysfsWire {
            root: "/sys/bus/w1/devices".into(),
        }
    }
}

impl Wire for SysfsWire {
    fn devices(&mut self) -> io::Result<Vec<String>> {
        let list = std::fs::read_to_string(self.root.join("w1_bus_master1/w1_master_slaves"))
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    io::Error::new(e.kind(), "no 1-Wire master (the kernel found no DS2482)")
                } else {
                    e
                }
            })?;
        let mut v: Vec<String> = list
            .lines()
            .map(str::trim)
            .filter(|l| rom_of(l).is_some())
            .map(String::from)
            .collect();
        v.sort();
        Ok(v)
    }

    fn write(&mut self, dev: &str, data: &[u8]) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(self.root.join(dev).join("rw"))?;
        // The kernel takes nothing when the device doesn't answer the reset.
        if f.write_at(data, 0)? != data.len() {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "no answer"));
        }
        Ok(())
    }

    fn read(&mut self, dev: &str, n: usize) -> io::Result<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        let f = std::fs::File::open(self.root.join(dev).join("rw"))?;
        let mut buf = vec![0; n];
        if f.read_at(&mut buf, 0)? != n {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short read"));
        }
        Ok(buf)
    }
}

/// The 8 ROM bytes of a kernel device name ("28-0316a2795cff": family, the 48-bit serial, then the CRC).
pub fn rom_of(dev: &str) -> Option<[u8; 8]> {
    let (f, s) = dev.split_once('-')?;
    if f.len() != 2 || s.len() != 12 {
        return None;
    }
    let family = u8::from_str_radix(f, 16).ok()?;
    let serial = u64::from_str_radix(s, 16).ok()?.to_le_bytes();
    let mut rom = [
        family, serial[0], serial[1], serial[2], serial[3], serial[4], serial[5], 0,
    ];
    rom[7] = crc8(&rom[..7]);
    Some(rom)
}

/// Stock's `rom_code`: the ROM's 8 bytes in hex, upper case, family first.
pub fn rom_code(dev: &str) -> Option<String> {
    rom_of(dev).map(|r| r.iter().map(|b| format!("{b:02X}")).collect())
}

/// Dallas/Maxim CRC-8 (x^8 + x^5 + x^4 + 1): ROMs and scratchpads.
pub fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        let mut x = b;
        for _ in 0..8 {
            let mix = (crc ^ x) & 1;
            crc >>= 1;
            if mix != 0 {
                crc ^= 0x8c;
            }
            x >>= 1;
        }
    }
    crc
}

/// CRC-16 (x^16 + x^15 + x^2 + 1, as the DS2406 sends it inverted, low byte first).
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xa001
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// Tries per read, as stock (a bad CRC is read again).
const TRIES: usize = 4;

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// Send `cmd`, read `n` bytes whose last is the CRC-8 of the others; up to [`TRIES`] times.
fn read_crc8(w: &mut dyn Wire, dev: &str, cmd: &[u8], n: usize) -> io::Result<Vec<u8>> {
    let mut last = bad("no read");
    for _ in 0..TRIES {
        let r = w.write(dev, cmd).and_then(|_| w.read(dev, n));
        match r {
            Ok(b) if crc8(&b[..n - 1]) == b[n - 1] => return Ok(b),
            Ok(_) => last = bad("bad CRC"),
            Err(e) if e.kind() == io::ErrorKind::NotConnected => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// A spline segment: f = a0 + a1·dx + a2·dx² + a3·dx³ with dx = x - lo, for lo <= x < hi.
type Segment = [f64; 6];

/// Stock's spline evaluator: below the first segment its a0, past the last the last's a0.
fn spline(segs: &[Segment], x: f64) -> f64 {
    if x < segs[0][0] {
        return segs[0][2];
    }
    for s in segs {
        if x >= s[0] && x < s[1] {
            let dx = x - s[0];
            return s[2] + s[3] * dx + s[4] * dx * dx + s[5] * dx * dx * dx;
        }
    }
    segs[segs.len() - 1][2]
}

/// Air pressure's altitude factor, by altitude in metres (stock's table).
const ALTITUDE: [Segment; 8] = [
    [0.0, 250.0, 0.95, 0.000148346, -1.7217e-07, 2.3515e-10],
    [250.0, 425.0, 0.98, 0.000106351, 4.19091e-09, 2.3515e-10],
    [425.0, 500.0, 1.00, 0.000129422, 1.27645e-07, -1e-09],
    [500.0, 750.0, 1.01, 0.000131582, -9.884e-08, 2.10041e-10],
    [750.0, 1500.0, 1.04, 0.000121545, 5.86906e-08, -3.3594e-11],
    [1500.0, 2250.0, 1.15, 0.000152892, -1.6895e-08, 1.14594e-11],
    [2250.0, 3000.0, 1.26, 0.000146887, 8.88889e-09, 1.14594e-11],
    [3000.0, 10000.0, 1.38, 0.0, 0.0, 0.0],
];

/// Air flow (m/s) by the probe's voltage (stock's table): nothing below 1 V, 4 m/s from 5 V.
const FLOW: [Segment; 5] = [
    [1.00, 1.58, 0.0, 2.24777, -1.024650045, 0.210049067],
    [1.58, 2.88, 1.0, 1.27116, -0.659164669, 0.210049067],
    [2.88, 4.11, 2.0, 0.62228, 0.160026691, -0.00403678],
    [4.11, 5.00, 3.0, 0.99763, 0.145130974, -0.00403678],
    [5.00, f64::INFINITY, 4.0, 0.0, 0.0, 0.0],
];

/// Stock's humidity (%RH) from the DS2438's VAD and VDD (volts) and its temperature, for the sensor with
/// stock serial `serial` (its 4th and 5th characters pick the formula). 0-100.
pub fn humidity(serial: &str, vad: f64, vdd: f64, t: f64) -> f64 {
    let c = serial.as_bytes();
    let (c3, c4) = (
        c.get(3).copied().unwrap_or(0),
        c.get(4).copied().unwrap_or(0),
    );
    let rhs = if c3 == b'7' || c3 == b'8' || (c3 == b'9' && c4 <= b'8') {
        ((4.0 * vad / 3.9 + 0.1) / vdd - 0.16) / 0.0062
    } else {
        (1.046_153_846_153_846_2 * vad / vdd - 0.18) / 0.0062
    };
    (rhs / (1.0546 - 0.00216 * t)).clamp(0.0, 100.0)
}

/// Stock's air pressure (Pa) from the probe's voltage, at `altitude_m`.
pub fn air_pressure(v: f64, altitude_m: f64) -> f64 {
    (v - 0.625) * spline(&ALTITUDE, altitude_m) * 125.0 / 9.375
}

/// Stock's air flow (m/s) from the probe's voltage.
pub fn air_flow(v: f64) -> f64 {
    spline(&FLOW, v)
}

/// Valid readings (outside: unavailable). Temperatures: the chips' range; humidity 0-100 (clamped); air
/// pressure and flow: stock's.
fn in_range(kind: Kind, x: f64) -> bool {
    match kind {
        Kind::Temperature => (-55.0..=125.0).contains(&x),
        Kind::Humidity => (0.0..=100.0).contains(&x),
        Kind::AirPressure => (-55.0..=185.0).contains(&x),
        Kind::AirFlow => (0.0..=4.0).contains(&x),
        Kind::Contact => true,
    }
}

/// The chip, as identified.
#[derive(Debug, Clone, PartialEq)]
pub enum Chip {
    /// DS18S20 (0x10), DS1822 (0x22) or DS18B20 (0x28).
    Ds18x20(u8),
    /// DS2438 with its page-3 tag ("AEI", "PJ8", "PRB"; None if it has none).
    Ds2438(Option<String>),
    /// DS2406 with 1 or 2 channels.
    Ds2406(u8),
}

impl Chip {
    pub fn name(&self) -> &'static str {
        match self {
            Chip::Ds18x20(0x10) => "DS18S20",
            Chip::Ds18x20(0x22) => "DS1822",
            Chip::Ds18x20(_) => "DS18B20",
            Chip::Ds2438(_) => "DS2438",
            Chip::Ds2406(_) => "DS2406",
        }
    }
}

/// One scan's reading of one sensor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reading {
    /// A measurement; None when it couldn't be read this scan.
    Value(Option<f64>),
    /// A contact: whether its input is high (open: a dry contact pulls it low), and whether it went the
    /// other way and back since the last scan (the chip's activity latch). None: couldn't be read.
    Contact(Option<(bool, bool)>),
}

/// A supported device on the bus, and what it needs from scan to scan.
#[derive(Debug, Clone)]
pub struct Device {
    pub id: String,
    pub chip: Chip,
    /// Stock's serial number (DS2438 page 3, DS2406 memory), if the chip has one.
    pub serial: Option<String>,
    /// Its sensors: what each measures, and its channel (1, or 1-2 for contacts).
    pub sensors: Vec<(Kind, u8)>,
    /// DS18x20: when its last conversion started (each reading is the one started a scan before).
    converted: Option<Instant>,
    /// DS2406: each channel's level at the last scan.
    levels: Option<[bool; 2]>,
}

/// Stock's serial number from 8 bytes: 3 characters, then "%X%X%02X%02X%02X". None unless the 3 are
/// printable (an unprogrammed chip).
fn stock_serial(b: &[u8]) -> Option<String> {
    if b.len() < 8 || !b[..3].iter().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(format!(
        "{}{}{}{:X}{:X}{:02X}{:02X}{:02X}",
        b[0] as char, b[1] as char, b[2] as char, b[3], b[4], b[5], b[6], b[7]
    ))
}

/// A DS2438 scratchpad page after Recall Memory: 8 bytes.
fn ds2438_page(w: &mut dyn Wire, dev: &str, page: u8) -> io::Result<Vec<u8>> {
    let mut last = bad("no read");
    for _ in 0..TRIES {
        if let Err(e) = w.write(dev, &[0xb8, page]) {
            if e.kind() == io::ErrorKind::NotConnected {
                return Err(e);
            }
            last = e;
            continue;
        }
        match read_crc8(w, dev, &[0xbe, page], 9) {
            Ok(b) => return Ok(b[..8].to_vec()),
            Err(e) if e.kind() == io::ErrorKind::NotConnected => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Page 0 once a DS2438 conversion is done (status bits 4 and 6: temperature and A/D busy).
fn ds2438_converted(w: &mut dyn Wire, dev: &str) -> io::Result<Vec<u8>> {
    for _ in 0..3 {
        w.sleep(Duration::from_millis(12));
        let p = ds2438_page(w, dev, 0)?;
        if p[0] & 0x50 == 0 {
            return Ok(p);
        }
    }
    Err(bad("conversion not done"))
}

/// A DS2438 voltage: VAD (the sensor's output) or VDD (its supply), as stock reads them.
fn ds2438_voltage(w: &mut dyn Wire, dev: &str, vdd: bool) -> io::Result<f64> {
    // The configuration byte: AD (bit 3) picks VDD; the current A/D off.
    w.write(dev, &[0x4e, 0x00, if vdd { 0x08 } else { 0x00 }])?;
    w.write(dev, &[0xb4])?;
    let p = ds2438_converted(w, dev)?;
    Ok(f64::from(u16::from(p[4] & 3) << 8 | u16::from(p[3])) / 100.0)
}

fn ds2438_temperature(w: &mut dyn Wire, dev: &str) -> io::Result<f64> {
    w.write(dev, &[0x44])?;
    let p = ds2438_converted(w, dev)?;
    // Two's complement, 1/256 °C (the low 3 bits are always 0).
    Ok(f64::from(i16::from_le_bytes([p[1], p[2]])) / 256.0)
}

/// A DS2406's channel info byte, read twice (with no CRC, the two must agree); the second read resets the
/// activity latches.
fn ds2406_info(w: &mut dyn Wire, dev: &str) -> io::Result<u8> {
    let mut last = bad("no read");
    for _ in 0..TRIES {
        // Channel Access: both channels, asynchronous, read; no CRC. Then the same with ALR (reset latches).
        let a = w
            .write(dev, &[0xf5, 0x7c, 0xff])
            .and_then(|_| w.read(dev, 1));
        let b = w
            .write(dev, &[0xf5, 0xfc, 0xff])
            .and_then(|_| w.read(dev, 1));
        match (a, b) {
            (Ok(a), Ok(b)) if a[0] & 0x0c == b[0] & 0x0c => return Ok(a[0]),
            (Ok(_), Ok(_)) => last = bad("channel info reads disagree"),
            (Err(e), _) | (_, Err(e)) if e.kind() == io::ErrorKind::NotConnected => return Err(e),
            (Err(e), _) | (_, Err(e)) => last = e,
        }
    }
    Err(last)
}

impl Device {
    /// What `id` is and its sensors; None if stock doesn't support its family. An error if it can't be read
    /// now (try again next scan).
    pub fn identify(w: &mut dyn Wire, id: &str) -> io::Result<Option<Device>> {
        let Some(rom) = rom_of(id) else {
            return Ok(None);
        };
        let (chip, serial, sensors) = match rom[0] {
            f @ (0x10 | 0x22 | 0x28) => (Chip::Ds18x20(f), None, vec![(Kind::Temperature, 1)]),
            0x26 => {
                let p = ds2438_page(w, id, 3)?;
                let tag = String::from_utf8_lossy(&p[..3]).into_owned();
                let sensors = match tag.as_str() {
                    "AEI" => vec![(Kind::Humidity, 1), (Kind::Temperature, 1)],
                    "PJ8" => vec![(Kind::AirPressure, 1), (Kind::Temperature, 1)],
                    "PRB" => vec![(Kind::AirFlow, 1)],
                    _ => vec![(Kind::Temperature, 1)],
                };
                let serial = stock_serial(&p);
                (
                    Chip::Ds2438(serial.is_some().then_some(tag)),
                    serial,
                    sensors,
                )
            }
            0x12 => {
                let mut mem = None;
                for _ in 0..TRIES {
                    let r = w
                        .write(id, &[0xf0, 0x00, 0x00])
                        .and_then(|_| w.read(id, 130));
                    match r {
                        Ok(b) => {
                            let mut c = vec![0xf0, 0x00, 0x00];
                            c.extend_from_slice(&b[..128]);
                            if !crc16(&c) == u16::from_le_bytes([b[128], b[129]]) {
                                mem = Some(b);
                                break;
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotConnected => return Err(e),
                        Err(_) => {}
                    }
                }
                let mem = mem.ok_or_else(|| bad("memory: bad CRC"))?;
                let info = ds2406_info(w, id)?;
                let channels = if info & 0x40 != 0 { 2 } else { 1 };
                let sensors = (1..=channels).map(|c| (Kind::Contact, c)).collect();
                (Chip::Ds2406(channels), stock_serial(&mem[..8]), sensors)
            }
            _ => return Ok(None),
        };
        Ok(Some(Device {
            id: id.to_string(),
            chip,
            serial,
            sensors,
            converted: None,
            levels: None,
        }))
    }

    /// A DS2438 whose page 3 can't be read: a temperature sensor, as stock makes it.
    pub fn ds2438_untagged(id: &str) -> Device {
        Device {
            id: id.to_string(),
            chip: Chip::Ds2438(None),
            serial: None,
            sensors: vec![(Kind::Temperature, 1)],
            converted: None,
            levels: None,
        }
    }

    /// Stock's serial if there is one, else the device id.
    pub fn serial_or_id(&self) -> &str {
        self.serial.as_deref().unwrap_or(&self.id)
    }

    /// One scan: a reading for each of `sensors`. An error if the device didn't answer at all.
    pub fn read(
        &mut self,
        w: &mut dyn Wire,
        now: Instant,
        altitude_m: f64,
    ) -> io::Result<Vec<Reading>> {
        let id = self.id.clone();
        let value = |kind: Kind, r: io::Result<f64>| -> io::Result<Reading> {
            match r {
                Ok(x) => Ok(Reading::Value(Some(x).filter(|&x| in_range(kind, x)))),
                Err(e) if e.kind() == io::ErrorKind::NotConnected => Err(e),
                Err(_) => Ok(Reading::Value(None)),
            }
        };
        match self.chip.clone() {
            Chip::Ds18x20(family) => {
                // The conversion started a scan ago (750 ms at most); then the next one.
                let ready = self
                    .converted
                    .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(750));
                let r = if ready {
                    value(
                        Kind::Temperature,
                        read_crc8(w, &id, &[0xbe], 9).map(|b| ds18_temperature(family, &b)),
                    )?
                } else {
                    Reading::Value(None)
                };
                w.write(&id, &[0x44])?;
                self.converted = Some(now);
                Ok(vec![r])
            }
            Chip::Ds2438(tag) => {
                let mut out = Vec::new();
                match tag.as_deref() {
                    Some("AEI") => {
                        let t = ds2438_temperature(w, &id);
                        let h = match (
                            &t,
                            ds2438_voltage(w, &id, false),
                            ds2438_voltage(w, &id, true),
                        ) {
                            (Ok(t), Ok(vad), Ok(vdd)) if vdd > 0.0 => {
                                Ok(humidity(self.serial_or_id(), vad, vdd, *t))
                            }
                            (_, Err(e), _) | (_, _, Err(e)) => Err(e),
                            (Err(e), _, _) => Err(io::Error::new(e.kind(), e.to_string())),
                            _ => Err(bad("no supply voltage")),
                        };
                        out.push(value(Kind::Humidity, h)?);
                        out.push(value(Kind::Temperature, t)?);
                    }
                    Some("PJ8") => {
                        let v = ds2438_voltage(w, &id, false);
                        out.push(value(
                            Kind::AirPressure,
                            v.map(|v| air_pressure(v, altitude_m)),
                        )?);
                        out.push(value(Kind::Temperature, ds2438_temperature(w, &id))?);
                    }
                    Some("PRB") => {
                        let v = ds2438_voltage(w, &id, false);
                        out.push(value(Kind::AirFlow, v.map(air_flow))?);
                    }
                    _ => out.push(value(Kind::Temperature, ds2438_temperature(w, &id))?),
                }
                Ok(out)
            }
            Chip::Ds2406(channels) => match ds2406_info(w, &id) {
                Ok(info) => {
                    let level = [info & 0x04 != 0, info & 0x08 != 0];
                    let latch = [info & 0x10 != 0, info & 0x20 != 0];
                    let prev = self.levels.replace(level);
                    Ok((0..usize::from(channels))
                        .map(|c| {
                            // Back where it was, but the latch saw it move: it went the other way and back.
                            let excursion = prev.is_some_and(|p| p[c] == level[c]) && latch[c];
                            Reading::Contact(Some((level[c], excursion)))
                        })
                        .collect())
                }
                Err(e) if e.kind() == io::ErrorKind::NotConnected => Err(e),
                Err(_) => Ok(vec![Reading::Contact(None); usize::from(channels)]),
            },
        }
    }
}

/// A DS18x20 scratchpad's temperature (°C, two's complement).
fn ds18_temperature(family: u8, b: &[u8]) -> f64 {
    let raw = i16::from_le_bytes([b[0], b[1]]);
    if family == 0x10 {
        // DS18S20: 0.5 °C steps, refined with COUNT_REMAIN and COUNT_PER_C.
        let (remain, per_c) = (f64::from(b[6]), f64::from(b[7]));
        if per_c > 0.0 {
            f64::from(raw >> 1) - 0.25 + (per_c - remain) / per_c
        } else {
            f64::from(raw) / 2.0
        }
    } else {
        f64::from(raw) / 16.0
    }
}

/// Simulated chips on a simulated bus, byte for byte as the datasheets (and stock) have them: for the
/// tests and `pxd --sim`.
pub mod sim {
    use super::*;

    #[derive(Debug, Clone)]
    pub enum Model {
        /// A DS18x20 (family) at this temperature.
        Ds18 { family: u8, t: f64 },
        /// A DS2438 with page 3 as given, its temperature, VAD and VDD.
        Ds2438 {
            page3: [u8; 8],
            t: f64,
            vad: f64,
            vdd: f64,
        },
        /// A DS2406: its memory's first 8 bytes, channels, and each PIO's level (true: high, open).
        Ds2406 {
            serial: [u8; 8],
            channels: u8,
            level: [bool; 2],
        },
    }

    #[derive(Debug, Clone)]
    pub struct SimChip {
        pub id: String,
        pub model: Model,
        pub present: bool,
        scratch: [[u8; 8]; 8],
        mem: [[u8; 8]; 8],
        latch: [bool; 2],
    }

    impl SimChip {
        pub fn new(id: &str, model: Model) -> SimChip {
            SimChip {
                id: id.into(),
                model,
                present: true,
                scratch: [[0; 8]; 8],
                mem: [[0; 8]; 8],
                latch: [false; 2],
            }
        }
    }

    /// A Raritan-style DS2438 page 3: the tag, then the bytes of the serial.
    pub fn page3(tag: &str, rest: [u8; 5]) -> [u8; 8] {
        let t = tag.as_bytes();
        [
            t[0], t[1], t[2], rest[0], rest[1], rest[2], rest[3], rest[4],
        ]
    }

    #[derive(Default)]
    pub struct SimWire {
        pub chips: Vec<SimChip>,
        reply: Option<(String, Vec<u8>)>,
        /// Corrupt the next this-many reads (bit flips), to exercise the retries.
        pub corrupt: usize,
        /// Transactions so far.
        pub writes: usize,
    }

    impl SimWire {
        pub fn new(chips: Vec<SimChip>) -> SimWire {
            SimWire {
                chips,
                ..Default::default()
            }
        }

        pub fn chip(&mut self, id: &str) -> &mut SimChip {
            self.chips
                .iter_mut()
                .find(|c| c.id == id)
                .expect("a simulated chip")
        }

        /// A DS2406 input changes (the activity latch records it).
        pub fn set_level(&mut self, id: &str, channel: usize, high: bool) {
            let c = self.chip(id);
            if let Model::Ds2406 { level, .. } = &mut c.model {
                if level[channel] != high {
                    c.latch[channel] = true;
                }
                level[channel] = high;
            }
        }

        fn with_crc8(mut b: Vec<u8>) -> Vec<u8> {
            b.push(crc8(&b));
            b
        }
    }

    impl Wire for SimWire {
        fn devices(&mut self) -> io::Result<Vec<String>> {
            let mut v: Vec<String> = self
                .chips
                .iter()
                .filter(|c| c.present)
                .map(|c| c.id.clone())
                .collect();
            v.sort();
            Ok(v)
        }

        fn write(&mut self, dev: &str, data: &[u8]) -> io::Result<()> {
            self.writes += 1;
            self.reply = None;
            let Some(c) = self.chips.iter_mut().find(|c| c.id == dev && c.present) else {
                return Err(io::Error::new(io::ErrorKind::NotConnected, "no answer"));
            };
            let reply = match (&mut c.model, data) {
                (Model::Ds18 { family, t }, [0x44]) => {
                    let raw = if *family == 0x10 {
                        ((*t * 2.0).round() as i16).to_le_bytes()
                    } else {
                        ((*t * 16.0).round() as i16).to_le_bytes()
                    };
                    c.scratch[0] = [raw[0], raw[1], 0x4b, 0x46, 0x7f, 0xff, 0x0c, 0x10];
                    None
                }
                (Model::Ds18 { .. }, [0xbe]) => Some(Self::with_crc8(c.scratch[0].to_vec())),
                (Model::Ds2438 { .. }, [0x4e, page, bytes @ ..]) => {
                    for (i, b) in bytes.iter().enumerate().take(8) {
                        c.scratch[usize::from(*page & 7)][i] = *b;
                    }
                    None
                }
                (Model::Ds2438 { vad, vdd, .. }, [0xb4]) => {
                    // The A/D reads the input the scratchpad's configuration picks.
                    let v = if c.scratch[0][0] & 0x08 != 0 {
                        *vdd
                    } else {
                        *vad
                    };
                    let raw = ((v * 100.0).round() as u16).min(1023);
                    c.mem[0][3] = (raw & 0xff) as u8;
                    c.mem[0][4] = (raw >> 8) as u8;
                    c.mem[0][0] = c.scratch[0][0];
                    None
                }
                (Model::Ds2438 { t, .. }, [0x44]) => {
                    let raw = (((*t * 32.0).round() as i16) << 3).to_le_bytes();
                    c.mem[0][1] = raw[0];
                    c.mem[0][2] = raw[1];
                    None
                }
                (Model::Ds2438 { page3, .. }, [0xb8, page]) => {
                    let p = usize::from(*page & 7);
                    c.scratch[p] = if p == 3 { *page3 } else { c.mem[p] };
                    None
                }
                (Model::Ds2438 { .. }, [0xbe, page]) => {
                    Some(Self::with_crc8(c.scratch[usize::from(*page & 7)].to_vec()))
                }
                (Model::Ds2406 { serial, .. }, [0xf0, 0x00, 0x00]) => {
                    let mut mem = serial.to_vec();
                    mem.resize(128, 0xff);
                    let mut all = vec![0xf0, 0x00, 0x00];
                    all.extend_from_slice(&mem);
                    let crc = !crc16(&all);
                    mem.extend_from_slice(&crc.to_le_bytes());
                    Some(mem)
                }
                (
                    Model::Ds2406 {
                        channels, level, ..
                    },
                    [0xf5, ctl, 0xff],
                ) => {
                    let mut info = 0x80u8;
                    if *channels == 2 {
                        info |= 0x40;
                    }
                    let n = usize::from(*channels);
                    for (ch, (&high, &latched)) in level.iter().zip(&c.latch).take(n).enumerate() {
                        if high {
                            info |= 0x04 << ch;
                        }
                        if latched {
                            info |= 0x10 << ch;
                        }
                    }
                    if ctl & 0x80 != 0 {
                        c.latch = [false; 2];
                    }
                    Some(vec![info])
                }
                _ => {
                    return Err(io::Error::other(format!(
                        "simulated {dev}: unknown command {data:02x?}"
                    )));
                }
            };
            self.reply = reply.map(|r| (dev.to_string(), r));
            Ok(())
        }

        fn read(&mut self, dev: &str, n: usize) -> io::Result<Vec<u8>> {
            let mut b = match self.reply.take() {
                Some((d, r)) if d == dev => r,
                _ => Vec::new(),
            };
            // Nothing sending: the bus floats high.
            b.resize(n, 0xff);
            if self.corrupt > 0 {
                self.corrupt -= 1;
                b[0] ^= 0x01;
            }
            Ok(b)
        }

        fn sleep(&mut self, _: Duration) {}
    }

    /// A [`SimWire`] a test can reach into while a thread uses it.
    #[derive(Clone)]
    pub struct SharedWire(pub std::sync::Arc<std::sync::Mutex<SimWire>>);

    impl Wire for SharedWire {
        fn devices(&mut self) -> io::Result<Vec<String>> {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).devices()
        }
        fn write(&mut self, dev: &str, data: &[u8]) -> io::Result<()> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .write(dev, data)
        }
        fn read(&mut self, dev: &str, n: usize) -> io::Result<Vec<u8>> {
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .read(dev, n)
        }
        fn sleep(&mut self, _: Duration) {}
    }

    /// `pxd --sim`'s bus: [`desk`]'s chips, drifting with time.
    pub struct Desk {
        w: SimWire,
        start: Instant,
    }

    impl Default for Desk {
        fn default() -> Self {
            Desk::with(desk())
        }
    }

    impl Desk {
        /// The simulator with these sensors (`desk()`: one of each kind; `rack()`: a typical rack's).
        pub fn with(chips: Vec<SimChip>) -> Self {
            Desk {
                w: SimWire::new(chips),
                start: Instant::now(),
            }
        }
    }

    impl Wire for Desk {
        fn devices(&mut self) -> io::Result<Vec<String>> {
            drift(&mut self.w, self.start.elapsed().as_secs_f64());
            self.w.devices()
        }
        fn write(&mut self, dev: &str, data: &[u8]) -> io::Result<()> {
            self.w.write(dev, data)
        }
        fn read(&mut self, dev: &str, n: usize) -> io::Result<Vec<u8>> {
            self.w.read(dev, n)
        }
        fn sleep(&mut self, _: Duration) {}
    }

    /// The simulator's sensors: one of each kind, with values that drift over time (`t`: seconds).
    pub fn desk() -> Vec<SimChip> {
        vec![
            SimChip::new(
                "28-0316a2795cff",
                Model::Ds18 {
                    family: 0x28,
                    t: 23.4,
                },
            ),
            SimChip::new(
                "26-00000186a3c1",
                Model::Ds2438 {
                    page3: page3("AEI", [0x1f, 0x0a, 0x0b, 0x0c, 0x2d]),
                    t: 24.1,
                    vad: 0.0,
                    vdd: 5.0,
                },
            ),
            SimChip::new(
                "26-00000186b412",
                Model::Ds2438 {
                    page3: page3("PJ8", [0x2a, 0x01, 0x10, 0x20, 0x30]),
                    t: 22.8,
                    vad: 0.0,
                    vdd: 5.0,
                },
            ),
            SimChip::new(
                "26-00000186c5e7",
                Model::Ds2438 {
                    page3: page3("PRB", [0x3b, 0x02, 0x11, 0x21, 0x31]),
                    t: 22.0,
                    vad: 0.0,
                    vdd: 5.0,
                },
            ),
            SimChip::new(
                "12-0000001a2b3c",
                Model::Ds2406 {
                    serial: *b"CC2\x4c\x01\x22\x33\x44",
                    channels: 2,
                    level: [true, true],
                },
            ),
        ]
    }

    /// A typical rack's sensors (`pxd --sim --sim-sensors rack`, for screenshots): a temperature and
    /// humidity probe and a two-channel contact (the front and rear doors).
    pub fn rack() -> Vec<SimChip> {
        desk()
            .into_iter()
            .filter(|c| match &c.model {
                Model::Ds2438 { page3, .. } => &page3[..3] == b"AEI",
                Model::Ds2406 { .. } => true,
                Model::Ds18 { .. } => false,
            })
            .collect()
    }

    /// Move the simulator's sensors to their values at `t` seconds: slow drifts, and the contact on
    /// channel 1 closing for a minute every ten.
    pub fn drift(w: &mut SimWire, t: f64) {
        let wave = |period: f64, phase: f64| ((t / period + phase) * std::f64::consts::TAU).sin();
        for i in 0..w.chips.len() {
            let id = w.chips[i].id.clone();
            match &mut w.chips[i].model {
                Model::Ds18 { t: temp, .. } => *temp = 23.4 + 0.8 * wave(900.0, 0.0),
                Model::Ds2438 {
                    page3,
                    t: temp,
                    vad,
                    vdd,
                } => {
                    *temp = 24.0 + 0.6 * wave(1200.0, 0.3);
                    match &page3[..3] {
                        b"AEI" => {
                            let rh = 41.0 + 4.0 * wave(1800.0, 0.1);
                            // Stock's second formula, inverted (this serial's 4th character is '1').
                            let rhs = rh * (1.0546 - 0.00216 * *temp);
                            *vad = (rhs * 0.0062 + 0.18) * *vdd / 1.046_153_846_153_846_2;
                        }
                        b"PJ8" => {
                            let pa = 32.0 + 6.0 * wave(600.0, 0.5);
                            *vad = pa * 9.375 / (125.0 * 0.95) + 0.625;
                        }
                        b"PRB" => {
                            let target = 1.4 + 0.3 * wave(700.0, 0.7);
                            *vad = invert(air_flow, target, 1.0, 5.0);
                        }
                        _ => {}
                    }
                }
                Model::Ds2406 { .. } => {
                    let closed = (t % 600.0) >= 540.0;
                    w.set_level(&id, 0, !closed);
                }
            }
        }
    }

    /// x in [lo, hi] with f(x) = y, for an increasing f (bisection).
    fn invert(f: fn(f64) -> f64, y: f64, mut lo: f64, mut hi: f64) -> f64 {
        for _ in 0..50 {
            let mid = (lo + hi) / 2.0;
            if f(mid) < y {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::sim::*;
    use super::*;

    #[test]
    fn crcs_and_roms() {
        // Maxim's example ROM: family 0x02, serial 0x1C B8 01 00 00 00, CRC 0xA2.
        assert_eq!(crc8(&[0x02, 0x1c, 0xb8, 0x01, 0x00, 0x00, 0x00]), 0xa2);
        let mut all = vec![0x12, 0x34];
        let c = !crc16(&all);
        all.extend_from_slice(&c.to_le_bytes());
        assert_eq!(crc16(&all), 0xb001, "the residue of a good CRC-16");
        let rom = rom_of("28-0316a2795cff").unwrap();
        assert_eq!(&rom[..7], &[0x28, 0xff, 0x5c, 0x79, 0xa2, 0x16, 0x03]);
        assert_eq!(crc8(&rom), 0, "a ROM with its CRC checks to 0");
        assert_eq!(rom_code("28-0316a2795cff").unwrap().len(), 16);
        assert!(rom_of("w1_bus_master1").is_none());
    }

    #[test]
    fn stock_serials() {
        assert_eq!(
            stock_serial(&[b'A', b'E', b'I', 0x1f, 0x0a, 0x0b, 0x0c, 0x2d]).as_deref(),
            Some("AEI1FA0B0C2D"),
            "b3 and b4 without leading zeros, as stock"
        );
        assert_eq!(stock_serial(&[0, 0, 0, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn conversions_follow_stock() {
        // The splines join up.
        assert!((air_flow(1.58) - 1.0).abs() < 1e-3);
        assert!((air_flow(4.11) - 3.0).abs() < 1e-3);
        assert_eq!(air_flow(0.5), 0.0);
        assert_eq!(air_flow(6.0), 4.0);
        assert!((spline(&ALTITUDE, 250.0) - 0.98).abs() < 1e-3);
        assert_eq!(spline(&ALTITUDE, 20000.0), 1.38);
        // 0.625 V is no pressure difference.
        assert_eq!(air_pressure(0.625, 0.0), 0.0);
        assert!((air_pressure(1.0, 0.0) - 4.75).abs() < 1e-9);
        // The humidity formula: stock's first branch for serials whose 4th character is 7, 8, or 9 then <= 8.
        let a = humidity("AEI7xxxx", 2.0, 5.0, 25.0);
        let b = humidity("AEIAxxxx", 2.0, 5.0, 25.0);
        assert!(a != b && (0.0..=100.0).contains(&a) && (0.0..=100.0).contains(&b));
        assert_eq!(humidity("AEIA", 5.0, 5.0, 25.0), 100.0, "clamped");
    }

    #[test]
    fn temperatures_below_zero() {
        // DS18B20 -10.125 °C = 0xFF5E. DS18S20 0xFFFF (-0.5 °C in half degrees), refined by COUNT_REMAIN 12
        // of COUNT_PER_C 16 to -1.0 °C.
        assert_eq!(ds18_temperature(0x28, &[0x5e, 0xff]), -10.125);
        let t = ds18_temperature(0x10, &[0xff, 0xff, 0, 0, 0, 0, 12, 16]);
        assert!((t - -1.0).abs() < 1e-9, "{t}");
        let mut w = SimWire::new(vec![
            SimChip::new(
                "28-000000000001",
                Model::Ds18 {
                    family: 0x28,
                    t: -12.5,
                },
            ),
            SimChip::new(
                "26-000000000002",
                Model::Ds2438 {
                    page3: [0; 8],
                    t: -3.25,
                    vad: 0.0,
                    vdd: 5.0,
                },
            ),
        ]);
        let now = Instant::now();
        let mut d = Device::identify(&mut w, "28-000000000001")
            .unwrap()
            .unwrap();
        assert_eq!(
            d.read(&mut w, now, 0.0).unwrap(),
            vec![Reading::Value(None)],
            "nothing converted yet"
        );
        let r = d.read(&mut w, now + Duration::from_secs(3), 0.0).unwrap();
        assert_eq!(r, vec![Reading::Value(Some(-12.5))]);
        let mut d = Device::identify(&mut w, "26-000000000002")
            .unwrap()
            .unwrap();
        assert_eq!(d.chip, super::Chip::Ds2438(None));
        assert_eq!(
            d.sensors,
            vec![(Kind::Temperature, 1)],
            "untagged: temperature only"
        );
        assert_eq!(
            d.read(&mut w, now, 0.0).unwrap(),
            vec![Reading::Value(Some(-3.25))]
        );
    }

    #[test]
    fn the_simulated_desk_reads_back() {
        let mut w = SimWire::new(desk());
        drift(&mut w, 0.0);
        let now = Instant::now();
        let mut devs: Vec<Device> = w
            .devices()
            .unwrap()
            .iter()
            .map(|id| Device::identify(&mut w, id).unwrap().unwrap())
            .collect();
        let kinds: Vec<Vec<Kind>> = devs
            .iter()
            .map(|d| d.sensors.iter().map(|s| s.0).collect())
            .collect();
        assert_eq!(
            kinds,
            vec![
                vec![Kind::Contact, Kind::Contact],
                vec![Kind::Humidity, Kind::Temperature],
                vec![Kind::AirPressure, Kind::Temperature],
                vec![Kind::AirFlow],
                vec![Kind::Temperature],
            ]
        );
        assert_eq!(devs[1].serial.as_deref(), Some("AEI1FA0B0C2D"));
        assert_eq!(devs[0].serial.as_deref(), Some("CC24C1223344"));
        assert_eq!(devs[4].serial, None);
        for d in devs.iter_mut() {
            d.read(&mut w, now, 0.0).unwrap();
        }
        let later = now + Duration::from_secs(3);
        let r: Vec<Vec<Reading>> = devs
            .iter_mut()
            .map(|d| d.read(&mut w, later, 0.0).unwrap())
            .collect();
        let v = |r: &Reading| match r {
            Reading::Value(Some(x)) => *x,
            other => panic!("{other:?}"),
        };
        // What drift() set at t = 0, within the chips' steps (10 mV, 1/32 °C).
        let wave = |phase: f64| (phase * std::f64::consts::TAU).sin();
        let near = |got: f64, want: f64, tol: f64, what: &str| {
            assert!((got - want).abs() < tol, "{what}: {got} for {want}");
        };
        near(v(&r[1][0]), 41.0 + 4.0 * wave(0.1), 0.5, "humidity");
        near(
            v(&r[1][1]),
            24.0 + 0.6 * wave(0.3),
            0.05,
            "temperature (AEI)",
        );
        near(v(&r[2][0]), 32.0 + 6.0 * wave(0.5), 0.2, "air pressure");
        near(v(&r[3][0]), 1.4 + 0.3 * wave(0.7), 0.03, "air flow");
        near(v(&r[4][0]), 23.4, 0.07, "temperature (DS18B20)");
        assert_eq!(
            r[0],
            vec![Reading::Contact(Some((true, false))); 2],
            "both open, steady"
        );
    }

    #[test]
    fn contacts_catch_what_happens_between_scans() {
        let mut w = SimWire::new(desk());
        let id = "12-0000001a2b3c";
        let now = Instant::now();
        let mut d = Device::identify(&mut w, id).unwrap().unwrap();
        d.read(&mut w, now, 0.0).unwrap();
        // Channel 1 closes and opens again between two scans: the latch tells.
        w.set_level(id, 0, false);
        w.set_level(id, 0, true);
        let r = d.read(&mut w, now, 0.0).unwrap();
        assert_eq!(r[0], Reading::Contact(Some((true, true))));
        assert_eq!(r[1], Reading::Contact(Some((true, false))));
        // Closes and stays closed.
        w.set_level(id, 0, false);
        let r = d.read(&mut w, now, 0.0).unwrap();
        assert_eq!(r[0], Reading::Contact(Some((false, false))));
    }

    #[test]
    fn bad_reads_are_retried_and_absent_devices_fail() {
        let mut w = SimWire::new(desk());
        drift(&mut w, 0.0);
        let id = "26-00000186a3c1";
        let mut d = Device::identify(&mut w, id).unwrap().unwrap();
        w.corrupt = 2;
        let r = d.read(&mut w, Instant::now(), 0.0).unwrap();
        assert!(matches!(r[0], Reading::Value(Some(_))), "{r:?}");
        w.chip(id).present = false;
        let e = d.read(&mut w, Instant::now(), 0.0).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotConnected);
        // Every try corrupted: unavailable this scan, but the device answered.
        w.chip(id).present = true;
        w.corrupt = 1000;
        let r = d.read(&mut w, Instant::now(), 0.0).unwrap();
        assert_eq!(r, vec![Reading::Value(None), Reading::Value(None)]);
    }
}
