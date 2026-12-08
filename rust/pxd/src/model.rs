//! Runtime state, as the API and MQTT publish it.
use crate::bus::BusStats;
use serde::{Deserialize, Serialize, Serializer};

/// Meters go out rounded to what they mean (the API, SSE and MQTT alike).
fn round<const D: i32, S: Serializer>(x: &f64, s: S) -> Result<S::Ok, S::Error> {
    let m = 10f64.powi(D);
    s.serialize_f64((x * m).round() / m)
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Alarm {
    #[default]
    None,
    Warning,
    Critical,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct OutletState {
    pub n: u8,
    pub name: String,
    /// Never switched off, only cycled (`OutletConfig::critical`).
    pub critical: bool,
    pub on: bool,
    #[serde(serialize_with = "round::<3, _>")]
    pub current_a: f64,
    #[serde(serialize_with = "round::<1, _>")]
    pub voltage_v: f64,
    #[serde(serialize_with = "round::<3, _>")]
    pub power_factor: f64,
    #[serde(serialize_with = "round::<1, _>")]
    pub power_w: f64,
    #[serde(serialize_with = "round::<1, _>")]
    pub apparent_va: f64,
    #[serde(serialize_with = "round::<1, _>")]
    pub energy_wh: f64,
    #[serde(serialize_with = "round::<3, _>")]
    pub max_current_a: f64,
    pub alarm: Alarm,
    /// Unix time of the last switch by pxd, and who did it.
    pub last_change: Option<u64>,
    pub last_change_by: Option<String>,
    /// "cycling", "sequenced" or "queued" while a switch is still to come.
    pub pending: Option<String>,
    /// Identify: the outlet's LED blinks until this Unix time.
    pub identify_until: Option<u64>,
    /// The outlet's LED is blinking, as its board reads back (identify, or a current alarm as stock does).
    pub blinking: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct InletState {
    #[serde(serialize_with = "round::<1, _>")]
    pub voltage_v: f64,
    #[serde(serialize_with = "round::<2, _>")]
    pub frequency_hz: f64,
    #[serde(serialize_with = "round::<3, _>")]
    pub current_a: f64,
    #[serde(serialize_with = "round::<1, _>")]
    pub power_w: f64,
    #[serde(serialize_with = "round::<1, _>")]
    pub apparent_va: f64,
    #[serde(serialize_with = "round::<3, _>")]
    pub power_factor: f64,
    #[serde(serialize_with = "round::<1, _>")]
    pub energy_wh: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PsocState {
    pub addr: u8,
    pub hw_version: u8,
    pub fw_version: u8,
    pub control: u8,
    pub reset_flag: u8,
    /// The board's supply voltage (0 when it reads none: a tripped breaker or blown fuse).
    #[serde(serialize_with = "round::<1, _>")]
    pub voltage_v: f64,
    pub ok: bool,
    pub errors: u64,
}

/// An external sensor now (`sensors.rs`). Its settings are in the config (`GET /sensors` gives both).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SensorState {
    pub id: String,
    pub number: u32,
    pub name: String,
    pub kind: crate::onewire::Kind,
    pub channel: u8,
    pub serial: String,
    /// The 1-Wire device ("28-0316a2795cff") and its chip ("DS18B20"); the chip is null until it's seen.
    pub device: String,
    pub chip: Option<String>,
    /// Answering now (false: unplugged or not answering for 3 scans; its settings are kept).
    pub connected: bool,
    /// The measurement in its unit (°C, %, Pa, m/s); null when unavailable, and for contacts.
    pub value: Option<f64>,
    pub unit: &'static str,
    /// Contacts: "open" or "closed"; null when unavailable.
    pub input: Option<&'static str>,
    /// Contacts: what it is and its normal state (from the settings).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact: Option<crate::config::ContactSettings>,
    pub status: SensorStatus,
    /// Unix time the status last changed (null: not since pxd started).
    pub since: Option<u64>,
    /// Unix time of its last good reading.
    pub last_seen: Option<u64>,
}

/// A sensor's status: stock's states, plus unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorStatus {
    Normal,
    BelowLowerCritical,
    BelowLowerWarning,
    AboveUpperWarning,
    AboveUpperCritical,
    /// A contact away from its normal state.
    Alarm,
    #[default]
    Unavailable,
}

impl SensorStatus {
    pub fn words(self) -> &'static str {
        match self {
            SensorStatus::Normal => "normal",
            SensorStatus::BelowLowerCritical => "below lower critical",
            SensorStatus::BelowLowerWarning => "below lower warning",
            SensorStatus::AboveUpperWarning => "above upper warning",
            SensorStatus::AboveUpperCritical => "above upper critical",
            SensorStatus::Alarm => "alarm",
            SensorStatus::Unavailable => "unavailable",
        }
    }
}

/// The 1-Wire bus.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SensorBus {
    /// The bus can be read (false: no 1-Wire master; `error` says why).
    pub ok: bool,
    pub error: Option<String>,
    /// Devices on it now.
    pub devices: usize,
    /// Devices whose chips stock doesn't support (and neither does pxd): "29-0000004a1b2c".
    pub unsupported: Vec<String>,
}

/// The controller board: its temperature and the beeper (`beeper.rs`).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ControllerState {
    /// The controller board's temperature (its TMP101, stock's "CPU Temp."), °C; null if unreadable.
    pub temperature_c: Option<f64>,
    pub beeper: BeeperState,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct BeeperState {
    /// Sounding now: an alarm that isn't silenced (with the beeper on in the settings), or a test.
    pub on: bool,
    /// The controller's alarms standing now.
    pub alarms: Vec<ControllerAlarm>,
    /// Why the beeper can't be driven (no driver, a write error); null when it can.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ControllerAlarm {
    /// Stable while the alarm stands: "supply-0x21", "temperature-high" or "temperature-low".
    pub id: String,
    pub message: String,
    /// Silenced: the beeper stays quiet for this alarm until it clears.
    pub silenced: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct State {
    pub model: String,
    pub outlets: Vec<OutletState>,
    pub inlet: InletState,
    pub psocs: Vec<PsocState>,
    pub bus: BusStats,
    /// Unix time of the last complete poll.
    pub updated: u64,
    pub polls: u64,
    pub controller: ControllerState,
    /// External 1-Wire sensors, by number; the bus.
    pub sensors: Vec<SensorState>,
    pub sensor_bus: SensorBus,
}

impl State {
    /// Stock's breaker sensor (the front panel's "CbE"): relay board `board` answers, reads no
    /// supply (9 V or less), and none of its outlets draws current. `board_of`: each outlet's board.
    pub fn board_without_supply(&self, board_of: &[usize], board: usize) -> bool {
        let Some(p) = self.psocs.get(board).filter(|p| p.ok) else {
            return false;
        };
        p.voltage_v <= 9.0
            && board_of
                .iter()
                .zip(&self.outlets)
                .filter(|&(&b, _)| b == board)
                .all(|(_, o)| o.current_a <= 0.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    pub t: u64,
    pub kind: String,
    pub outlet: Option<u8>,
    pub msg: String,
    pub by: Option<String>,
}
