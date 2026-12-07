//! The beeper and the controller's own alarms. Like stock, it sounds
//! continuously while a relay board has no supply (the front panel's "CbE") or the controller
//! board's temperature is at or beyond a limit (stock's "CPU Temp." thresholds, 20 and 65 °C by
//! default, each clearing 1 °C back inside). Unlike stock, it can be turned off in the settings, an
//! alarm can be silenced (until it clears: a new alarm sounds again), and it can be tested.
//!
//! The hardware: GPIO 6, active-low, which the kernel's gpio-beeper driver makes an input device
//! named "beeper" (EV_SND / SND_BELL). The driver turns it off when its last opener closes it, so
//! the beeper goes quiet if pxd dies.
use crate::config::ControllerSettings;
use crate::engine::Shared;
use crate::model::{BeeperState, ControllerAlarm, ControllerState, State};
use std::collections::BTreeSet;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(100);
/// How often the temperature is read.
const TEMP_EVERY: Duration = Duration::from_secs(2);
/// How long a test sounds.
pub const TEST: Duration = Duration::from_millis(500);
/// A temperature alarm clears this far back inside its limit (stock's hysteresis, 1 °C).
const HYSTERESIS_C: f64 = 1.0;
/// After a failure, how long before the beeper is tried again.
const RETRY: Duration = Duration::from_secs(10);

/// Something that sounds.
pub trait Sounder: Send {
    fn set(&mut self, on: bool) -> io::Result<()>;
}

/// The kernel's gpio-beeper input device, opened on first use (and again after an error).
#[derive(Default)]
pub struct GpioBeeper {
    dev: Option<std::fs::File>,
}

impl Sounder for GpioBeeper {
    fn set(&mut self, on: bool) -> io::Result<()> {
        if self.dev.is_none() {
            let path = crate::panel::input_device("beeper").ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "no beeper device (the kernel has no driver for it)",
                )
            })?;
            self.dev = Some(std::fs::OpenOptions::new().write(true).open(path)?);
        }
        let r = match self.dev.as_mut() {
            Some(d) => d.write_all(&sound_event(on)),
            None => Ok(()),
        };
        if r.is_err() {
            self.dev = None;
        }
        r
    }
}

/// The simulator's: silent.
pub struct NoBeeper;

impl Sounder for NoBeeper {
    fn set(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
}

/// A `struct input_event` for EV_SND / SND_BELL. The time (two longs) is ignored on a write.
fn sound_event(on: bool) -> Vec<u8> {
    const EV_SND: u16 = 0x12;
    const SND_BELL: u16 = 0x01;
    let mut e = vec![0u8; 2 * std::mem::size_of::<std::ffi::c_long>()];
    e.extend_from_slice(&EV_SND.to_ne_bytes());
    e.extend_from_slice(&SND_BELL.to_ne_bytes());
    e.extend_from_slice(&i32::from(on).to_ne_bytes());
    e
}

/// The controller board's temperature (°C), from the kernel's hwmon device for its TMP101.
pub fn read_temperature() -> Option<f64> {
    std::fs::read_dir("/sys/class/hwmon")
        .ok()?
        .flatten()
        .find(|e| {
            std::fs::read_to_string(e.path().join("name")).is_ok_and(|n| n.trim() == "tmp101")
        })
        .and_then(|e| std::fs::read_to_string(e.path().join("temp1_input")).ok())
        .and_then(|m| m.trim().parse::<i32>().ok())
        .map(|m| f64::from(m) / 1000.0)
}

/// The alarm logic. It lives in `Shared`, so the API and MQTT can silence or test directly.
#[derive(Default)]
pub struct Alarms {
    high: bool,
    low: bool,
    silenced: BTreeSet<String>,
    test_until: Option<Instant>,
    /// The ids standing at the last update.
    standing: Vec<String>,
}

impl Alarms {
    /// The alarms standing now, and whether the beeper sounds. `board_of`: each outlet's board.
    pub fn update(
        &mut self,
        s: &State,
        board_of: &[usize],
        temp: Option<f64>,
        c: &ControllerSettings,
        now: Instant,
    ) -> BeeperState {
        let mut alarms: Vec<(String, String)> = Vec::new();
        for (i, p) in s.psocs.iter().enumerate() {
            if s.board_without_supply(board_of, i) {
                let outlets: Vec<usize> = board_of
                    .iter()
                    .enumerate()
                    .filter(|&(_, &b)| b == i)
                    .map(|(k, _)| k + 1)
                    .collect();
                let range = match (outlets.first(), outlets.last()) {
                    (Some(a), Some(b)) if a != b => format!(" (outlets {a}-{b})"),
                    (Some(a), _) => format!(" (outlet {a})"),
                    _ => String::new(),
                };
                alarms.push((
                    format!("supply-0x{:02x}", p.addr),
                    format!("Relay board 0x{:02x}{range} has no supply", p.addr),
                ));
            }
        }
        // Asserted at the limit; cleared once 1 °C back inside. No reading, no alarm (as stock).
        match temp {
            Some(t) => {
                let (hi, lo) = (c.temperature_high_c, c.temperature_low_c);
                self.high = if self.high {
                    t > hi - HYSTERESIS_C
                } else {
                    t >= hi
                };
                self.low = if self.low {
                    t < lo + HYSTERESIS_C
                } else {
                    t <= lo
                };
            }
            None => (self.high, self.low) = (false, false),
        }
        if self.high {
            alarms.push((
                "temperature-high".into(),
                format!(
                    "The controller is at or above its {} °C limit",
                    c.temperature_high_c
                ),
            ));
        }
        if self.low {
            alarms.push((
                "temperature-low".into(),
                format!(
                    "The controller is at or below its {} °C limit",
                    c.temperature_low_c
                ),
            ));
        }
        // A silence lasts while its alarm stands.
        self.silenced
            .retain(|id| alarms.iter().any(|(a, _)| a == id));
        self.standing = alarms.iter().map(|(id, _)| id.clone()).collect();
        if self.test_until.is_some_and(|u| now >= u) {
            self.test_until = None;
        }
        let alarms: Vec<ControllerAlarm> = alarms
            .into_iter()
            .map(|(id, message)| ControllerAlarm {
                silenced: self.silenced.contains(&id),
                id,
                message,
            })
            .collect();
        BeeperState {
            on: self.test_until.is_some() || (c.beeper && alarms.iter().any(|a| !a.silenced)),
            alarms,
            error: None,
        }
    }

    /// Silence the alarms standing (at the last update) until each clears. How many weren't yet.
    pub fn silence(&mut self) -> usize {
        let before = self.silenced.len();
        self.silenced.extend(self.standing.iter().cloned());
        self.silenced.len() - before
    }

    /// Sound for [`TEST`], whatever the settings.
    pub fn test(&mut self, now: Instant) {
        self.test_until = Some(now + TEST);
    }
}

/// The beeper thread: reads the temperature, re-evaluates the alarms every 100 ms, drives the
/// beeper, logs alarms as they come and go, and publishes `State::controller`.
pub fn run(
    shared: Arc<Shared>,
    mut sounder: Box<dyn Sounder>,
    mut temperature: impl FnMut() -> Option<f64>,
) {
    let board_of = shared.board_of();
    let (mut temp, mut next_temp) = (None, Instant::now());
    // What the beeper was last set to (None: not yet, or after an error).
    let mut driven: Option<bool> = None;
    let mut failing: Option<(Instant, String)> = None;
    let mut last = ControllerState::default();
    loop {
        let now = Instant::now();
        if now >= next_temp {
            temp = temperature();
            next_temp = now + TEMP_EVERY;
        }
        let c = shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .controller
            .clone();
        let mut b = {
            let s = shared.state.read().unwrap_or_else(|e| e.into_inner());
            // Not before the first poll: the boards' readings aren't there yet.
            if s.polls == 0 {
                drop(s);
                std::thread::sleep(TICK);
                continue;
            }
            shared
                .alarms
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .update(&s, &board_of, temp, &c, now)
        };
        let retry = failing
            .as_ref()
            .is_none_or(|(t, _)| now.duration_since(*t) >= RETRY);
        if driven != Some(b.on) && retry {
            match sounder.set(b.on) {
                Ok(()) => {
                    if failing.take().is_some() {
                        shared.log("system", None, "beeper answering again".into(), None);
                    }
                    driven = Some(b.on);
                }
                Err(e) => {
                    if failing.is_none() {
                        shared.log("error", None, format!("beeper: {e}"), None);
                    }
                    failing = Some((now, e.to_string()));
                    driven = None;
                }
            }
        }
        b.error = failing.as_ref().map(|(_, e)| e.clone());
        let now_state = ControllerState {
            temperature_c: temp,
            beeper: b,
        };
        for a in &now_state.beeper.alarms {
            if !last.beeper.alarms.iter().any(|x| x.id == a.id) {
                shared.log("alarm", None, a.message.clone(), None);
            }
        }
        for a in &last.beeper.alarms {
            if !now_state.beeper.alarms.iter().any(|x| x.id == a.id) {
                shared.log("alarm", None, format!("cleared: {}", a.message), None);
            }
        }
        if now_state != last {
            shared.set_controller(now_state.clone());
            last = now_state;
        }
        std::thread::sleep(TICK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{InletState, OutletState, PsocState};

    /// 8 outlets: 1-5 on board 0x20, 6-8 on 0x21, both answering with supply.
    fn state() -> State {
        State {
            model: "8x1".into(),
            outlets: (1..=8)
                .map(|n| OutletState {
                    n,
                    ..Default::default()
                })
                .collect(),
            inlet: InletState::default(),
            psocs: (0..2)
                .map(|i| PsocState {
                    addr: 0x20 + i,
                    ok: true,
                    voltage_v: 229.6,
                    ..Default::default()
                })
                .collect(),
            bus: Default::default(),
            updated: 0,
            polls: 1,
            controller: Default::default(),
            sensors: Vec::new(),
            sensor_bus: Default::default(),
        }
    }

    const BOARD_OF: [usize; 8] = [0, 0, 0, 0, 0, 1, 1, 1];

    fn ids(b: &BeeperState) -> Vec<&str> {
        b.alarms.iter().map(|a| a.id.as_str()).collect()
    }

    #[test]
    fn a_board_without_supply_sounds_until_it_has_supply_or_draws_current() {
        let (mut a, c, t) = (
            Alarms::default(),
            ControllerSettings::default(),
            Instant::now(),
        );
        let mut s = state();
        let b = a.update(&s, &BOARD_OF, Some(36.0), &c, t);
        assert!(!b.on && b.alarms.is_empty());
        s.psocs[1].voltage_v = 0.0;
        let b = a.update(&s, &BOARD_OF, Some(36.0), &c, t);
        assert!(b.on);
        assert_eq!(b.alarms[0].id, "supply-0x21");
        assert_eq!(
            b.alarms[0].message,
            "Relay board 0x21 (outlets 6-8) has no supply"
        );
        // Current on one of its outlets: stock's sensor says it isn't tripped.
        s.outlets[6].current_a = 0.2;
        assert!(!a.update(&s, &BOARD_OF, Some(36.0), &c, t).on);
        // A board that doesn't answer isn't an alarm here (the panel shows "---").
        s.outlets[6].current_a = 0.0;
        s.psocs[1].ok = false;
        assert!(!a.update(&s, &BOARD_OF, Some(36.0), &c, t).on);
    }

    #[test]
    fn temperature_limits_with_hysteresis() {
        let (mut a, c, t) = (
            Alarms::default(),
            ControllerSettings::default(),
            Instant::now(),
        );
        let s = state();
        let mut at = |x: Option<f64>| a.update(&s, &BOARD_OF, x, &c, t);
        assert!(!at(Some(64.5)).on);
        assert_eq!(ids(&at(Some(65.0))), ["temperature-high"]);
        assert!(at(Some(64.5)).on, "still within 1 °C of the limit");
        assert!(!at(Some(64.0)).on, "cleared 1 °C back inside");
        assert!(!at(Some(20.5)).on);
        assert_eq!(ids(&at(Some(20.0))), ["temperature-low"]);
        assert!(at(Some(20.5)).on);
        assert!(!at(Some(21.0)).on);
        assert_eq!(ids(&at(Some(19.0))), ["temperature-low"]);
        assert!(!at(None).on, "no reading, no alarm");
    }

    #[test]
    fn silence_lasts_until_the_alarm_clears_and_a_new_alarm_sounds() {
        let (mut a, c, t) = (
            Alarms::default(),
            ControllerSettings::default(),
            Instant::now(),
        );
        let mut s = state();
        s.psocs[0].voltage_v = 0.0;
        assert!(a.update(&s, &BOARD_OF, Some(36.0), &c, t).on);
        assert_eq!(a.silence(), 1);
        assert_eq!(a.silence(), 0);
        let b = a.update(&s, &BOARD_OF, Some(36.0), &c, t);
        assert!(!b.on && b.alarms[0].silenced);
        // Another alarm comes up: it sounds; the silenced one stays silenced.
        let b = a.update(&s, &BOARD_OF, Some(70.0), &c, t);
        assert!(b.on);
        assert_eq!(ids(&b), ["supply-0x20", "temperature-high"]);
        assert!(b.alarms[0].silenced && !b.alarms[1].silenced);
        a.silence();
        assert!(!a.update(&s, &BOARD_OF, Some(70.0), &c, t).on);
        // The board gets its supply back, then loses it again: that sounds again.
        s.psocs[0].voltage_v = 229.6;
        assert!(!a.update(&s, &BOARD_OF, Some(70.0), &c, t).on);
        s.psocs[0].voltage_v = 0.0;
        assert!(a.update(&s, &BOARD_OF, Some(70.0), &c, t).on);
    }

    #[test]
    fn turned_off_it_stays_quiet_but_lists_alarms_and_tests_still_sound() {
        let (mut a, t) = (Alarms::default(), Instant::now());
        let c = ControllerSettings {
            beeper: false,
            ..Default::default()
        };
        let s = state();
        let b = a.update(&s, &BOARD_OF, Some(80.0), &c, t);
        assert!(!b.on);
        assert_eq!(ids(&b), ["temperature-high"]);
        a.test(t);
        assert!(a.update(&s, &BOARD_OF, Some(36.0), &c, t).on);
        assert!(a.update(&s, &BOARD_OF, Some(36.0), &c, t + TEST / 2).on);
        assert!(!a.update(&s, &BOARD_OF, Some(36.0), &c, t + TEST).on);
    }

    #[test]
    fn the_event_is_an_input_event() {
        let e = sound_event(true);
        let long = std::mem::size_of::<std::ffi::c_long>();
        assert_eq!(e.len(), 2 * long + 8);
        assert_eq!(&e[2 * long..], &[0x12, 0, 0x01, 0, 1, 0, 0, 0]);
    }
}
