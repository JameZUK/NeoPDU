//! The bus thread: polls the PSoCs, derives the meters, and runs switching commands.
//!
//! Switching follows trials 12-13 and stock: stock's control bytes (on 0x11, off 0x20, LEDs
//! included), 50 ms for the relay to settle, then a read-back that must show the new byte; resend
//! (idempotent) up to 3 times. Several outlets switched on together are sequenced (stock's power-on
//! delay); a cycle is off, the cycle delay, then on. A PSoC that reports a reset (its outlets back
//! at its power-on state) gets the configured startup states re-applied, once per reset, then its
//! flag cleared and read back.
//!
//! Nothing switches by itself: a pxd restart writes nothing to the boards. The "on"s still to come
//! (a cycle's second half, a power-on sequence) are saved with the relay states, so a restart or a
//! crash in the middle resumes them instead of leaving outlets off. Commands to one outlet less than
//! [`MIN_DWELL`] apart wait for it, and the last one wins (a looping automation can't chatter a
//! relay).
use crate::bus::{Bus, control_byte, with_blink};
use crate::config::{Config, Startup};
use crate::model::{Alarm, InletState, LogEntry, OutletState, PsocState, State};
use crate::unix_now;
use px_relay::regs::{self, Image};
use px_relay::topo::Model;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};

pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
pub const RELAY_SETTLE: Duration = Duration::from_millis(50);
const WRITE_ATTEMPTS: u32 = 3;
pub const LOG_CAP: usize = 1000;
/// Longest log message kept (bytes); longer ones are cut.
const LOG_MSG_MAX: usize = 240;
/// The shortest time between two switchings of one outlet that a command can ask for.
pub const MIN_DWELL: Duration = Duration::from_secs(2);
/// A resumed "on" waits at most this long (the longest cycle delay).
const RESUME_MAX_S: u64 = 3600;
/// Updates queued for one subscriber (an SSE client, MQTT) before it's dropped as stuck.
const SUBSCRIBER_QUEUE: usize = 64;
/// A board's line voltage as stock reports it (found in stock's `eric`): the raw byte scaled by `0.82 + 0.004·T`, T the controller's TMP101 in whole
/// °C (its high byte), in f32 and rounded down as stock does; unscaled without a temperature, at one
/// outside 0-127 °C, or with bit 0 or 6 of the board's control byte set. Both models pxd knows (8x1,
/// 10x2) use these constants; stock's 4xN and 12x2 use 0.003 and 0.85.
pub fn board_volts(raw: u8, controller_c: Option<f64>, control: u8) -> f64 {
    if raw == 0 {
        return 0.0;
    }
    let t = controller_c
        .filter(|t| (0.0..128.0).contains(t))
        .map(|t| t.floor() as u8);
    let f = match t {
        Some(t) if control & 0x41 == 0 => f32::from(t) * 0.004f32 + 0.82f32,
        _ => 1.0,
    };
    f64::from(((f * f32::from(raw)) as i32).min(255))
}

#[derive(Debug, Clone)]
pub enum Command {
    /// Switch outlets; several outlets switched on are sequenced.
    Switch {
        outlets: Vec<u8>,
        on: bool,
        by: String,
    },
    /// Off, wait each outlet's cycle delay, on.
    Cycle { outlets: Vec<u8>, by: String },
    /// Blink the outlets' LEDs for this long (0: stop), to find them in the rack. Switches nothing.
    Identify {
        outlets: Vec<u8>,
        seconds: u32,
        by: String,
    },
}

/// Identify's length when none is given (Home Assistant's button, the UI).
pub const IDENTIFY_S: u32 = 30;
/// The longest identify.
pub const IDENTIFY_MAX_S: u32 = 600;
/// A blink write the board didn't take is tried again after this.
const BLINK_RETRY: Duration = Duration::from_secs(10);

/// Why `Shared::send` didn't queue a command.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// An "off" for critical outlets only.
    Critical(String),
    /// Switching is off on this unit: its model is unknown, or its boards don't fit the model
    /// (`hardware.rs`).
    Off(String),
    /// The bus thread has stopped.
    Stopped,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Critical(why) | Refused::Off(why) => f.write_str(why),
            Refused::Stopped => f.write_str("engine stopped"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Update {
    /// The state changed (outlets, meters): read `Shared::state`.
    State,
    Log(LogEntry),
}

/// An "on" that was still to come when the state was saved: resumed after a restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingOn {
    pub outlet: u8,
    /// Unix time it was due.
    pub due: u64,
    pub why: String,
}

/// What survives a restart: energy counters and the last known relay states (for `Startup::Last`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Persist {
    pub energy_wh: Vec<f64>,
    /// The relay states, an "on" still to come counting as on.
    pub last_on: Vec<bool>,
    /// Every `last_on` came from a healthy poll (files from before `known_outlets`).
    #[serde(default)]
    pub known: bool,
    /// Per outlet: `last_on` came from a healthy poll of its board. Only those are restored as
    /// `Startup::Last` (an empty default would switch every outlet off).
    #[serde(default)]
    pub known_outlets: Vec<bool>,
    #[serde(default)]
    pub pending_on: Vec<PendingOn>,
}

impl Persist {
    pub fn known_at(&self, i: usize) -> bool {
        self.known_outlets.get(i).copied().unwrap_or(self.known)
    }

    /// `self` (just taken), keeping what `old` knew about outlets `self` doesn't (a board not
    /// answering, or mid-reset): a save never forgets a known state.
    pub fn merged_over(mut self, old: &Persist) -> Persist {
        let n = self.last_on.len();
        self.known_outlets.resize(n, false);
        for i in 0..n {
            if !self.known_outlets[i] && old.known_at(i) {
                self.last_on[i] = old.last_on.get(i).copied().unwrap_or(false);
                self.known_outlets[i] = true;
            }
        }
        self.known = n > 0 && self.known_outlets.iter().all(|&k| k);
        self
    }
}

pub struct Shared {
    pub state: RwLock<State>,
    pub config: RwLock<Config>,
    log: Mutex<VecDeque<LogEntry>>,
    /// Entries not yet on the flash (`eventlog`): the main loop takes them about once a second.
    unsaved: Mutex<Vec<LogEntry>>,
    subscribers: Mutex<Vec<mpsc::SyncSender<Update>>>,
    commands: mpsc::Sender<Command>,
    /// The board (index into `State::psocs`) of each outlet.
    board_of: Vec<usize>,
    /// The engine's "on"s still to come (for `persist`).
    pending_on: Mutex<Vec<PendingOn>>,
    /// Counts the bus thread's polls: the main loop restarts pxd if it stops moving.
    pub heartbeat: std::sync::atomic::AtomicU32,
    /// Bumped at every state change; keys `state_json` (32-bit: ARMv4 has no 64-bit atomics).
    version: std::sync::atomic::AtomicU32,
    state_json: Mutex<(u32, Arc<str>)>,
    mqtt_generation: std::sync::atomic::AtomicU32,
    mqtt_status: Mutex<String>,
    /// What the front display shows (channel, value): `None` until the panel thread runs.
    display: Mutex<Option<(String, String)>>,
    /// The controller's alarms and the beeper's silence and test (`beeper.rs`).
    pub alarms: Mutex<crate::beeper::Alarms>,
    pub history: Mutex<crate::history::History>,
    /// The syslog and email forwarders' status (`notify.rs`).
    pub notify: crate::notify::Statuses,
    /// Why switching is off, if it is (`hardware.rs`): set at start, or by the board check at the
    /// first poll. Nothing turns it back on but a restart.
    refused: Mutex<Option<String>>,
}

impl Shared {
    /// Updates as they happen. A subscriber that falls [`SUBSCRIBER_QUEUE`] behind is dropped (its
    /// receiver sees the channel close).
    pub fn subscribe(&self) -> mpsc::Receiver<Update> {
        let (tx, rx) = mpsc::sync_channel(SUBSCRIBER_QUEUE);
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        rx
    }

    /// An outlet's settings changed: its name and critical flag show at once, not at the next poll.
    pub fn refresh_outlet(&self, n: u8, c: &crate::config::OutletConfig) {
        {
            let mut s = self.state.write().unwrap_or_else(|e| e.into_inner());
            if let Some(o) = s.outlets.get_mut(usize::from(n).wrapping_sub(1)) {
                o.name.clone_from(&c.name);
                o.critical = c.critical;
            }
        }
        self.notify(Update::State);
    }

    fn notify(&self, u: Update) {
        if matches!(u, Update::State) {
            self.version
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|s| s.try_send(u.clone()).is_ok());
    }

    pub fn log(&self, kind: &str, outlet: Option<u8>, mut msg: String, by: Option<String>) {
        if msg.len() > LOG_MSG_MAX {
            let mut cut = LOG_MSG_MAX;
            while !msg.is_char_boundary(cut) {
                cut -= 1;
            }
            msg.truncate(cut);
            msg.push('…');
        }
        let by = by.map(|mut b| {
            b.truncate(b.char_indices().nth(64).map_or(b.len(), |(i, _)| i));
            b
        });
        let e = LogEntry {
            t: unix_now(),
            kind: kind.into(),
            outlet,
            msg,
            by,
        };
        {
            let mut l = self.log.lock().unwrap_or_else(|e| e.into_inner());
            if l.len() == LOG_CAP {
                l.pop_front();
            }
            l.push_back(e.clone());
        }
        {
            let mut u = self.unsaved.lock().unwrap_or_else(|e| e.into_inner());
            if u.len() == LOG_CAP {
                u.remove(0);
            }
            u.push(e.clone());
        }
        self.notify(Update::Log(e));
    }

    /// The saved log from before this start (oldest first), ahead of anything logged since.
    pub fn restore_log(&self, old: Vec<LogEntry>) {
        let mut l = self.log.lock().unwrap_or_else(|e| e.into_inner());
        for e in old.into_iter().rev() {
            if l.len() == LOG_CAP {
                break;
            }
            l.push_front(e);
        }
    }

    /// Entries logged since the last call, for the flash.
    pub fn take_unsaved(&self) -> Vec<LogEntry> {
        std::mem::take(&mut *self.unsaved.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Whether one of the newest `n` entries is `kind`/`msg`/`by` (a note handed over across a restart
    /// that the saved log already has).
    pub fn logged_recently(&self, n: usize, kind: &str, msg: &str, by: Option<&str>) -> bool {
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .rev()
            .take(n)
            .any(|e| e.kind == kind && e.msg == msg && e.by.as_deref() == by)
    }

    /// Log entries at or after `since` (Unix time), oldest first.
    pub fn log_since(&self, since: u64) -> Vec<LogEntry> {
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|e| e.t >= since)
            .cloned()
            .collect()
    }

    /// Bumped when the MQTT settings change: the MQTT thread restarts its session.
    pub fn mqtt_generation(&self) -> u32 {
        self.mqtt_generation
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn bump_mqtt(&self) {
        self.mqtt_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn set_mqtt_status(&self, s: &str) {
        *self.mqtt_status.lock().unwrap_or_else(|e| e.into_inner()) = s.to_string();
    }

    pub fn mqtt_status(&self) -> String {
        self.mqtt_status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_display(&self, channel: &str, value: &str) {
        *self.display.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((channel.to_string(), value.to_string()));
    }

    /// The front display's text (channel, value), if the panel runs.
    pub fn display(&self) -> Option<(String, String)> {
        self.display
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The relay board (index into `State::psocs`) of each outlet, outlet 1 first.
    pub fn board_of(&self) -> Vec<usize> {
        self.board_of.clone()
    }

    /// Why switching is off on this unit, if it is.
    pub fn refused(&self) -> Option<String> {
        self.refused
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn refuse(&self, why: String) {
        *self.refused.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
        self.notify(Update::State);
    }

    /// Queue a command. An "off" leaves critical outlets on (`OutletConfig::critical`), logged; one
    /// for critical outlets only is refused. Ok: the outlets left on.
    pub fn send(&self, cmd: Command) -> Result<Vec<u8>, Refused> {
        if let Some(why) = self.refused() {
            return Err(Refused::Off(why));
        }
        let (cmd, left_on) = match cmd {
            Command::Switch {
                outlets,
                on: false,
                by,
            } => {
                let cfg = self.config.read().unwrap_or_else(|e| e.into_inner());
                let (crit, rest): (Vec<u8>, Vec<u8>) =
                    outlets.iter().partition(|&&n| cfg.critical(n));
                if !crit.is_empty() {
                    let names = cfg.outlet_names(&crit);
                    let is = if crit.len() == 1 { "is" } else { "are" };
                    drop(cfg);
                    if rest.is_empty() {
                        let why = format!("{names} {is} critical: only cycled, never switched off");
                        self.log(
                            "switch",
                            crit.first().copied().filter(|_| crit.len() == 1),
                            format!("off refused: {why}"),
                            Some(by),
                        );
                        return Err(Refused::Critical(why));
                    }
                    self.log(
                        "switch",
                        crit.first().copied().filter(|_| crit.len() == 1),
                        format!("{names} left on: critical"),
                        Some(by.clone()),
                    );
                }
                (
                    Command::Switch {
                        outlets: rest,
                        on: false,
                        by,
                    },
                    crit,
                )
            }
            c => (c, Vec::new()),
        };
        self.commands.send(cmd).map_err(|_| Refused::Stopped)?;
        Ok(left_on)
    }

    /// The live state as the SSE stream sends it (outlets, inlet, updated, controller, sensors), built once per change
    /// however many clients are listening.
    pub fn state_json(&self) -> Arc<str> {
        let v = self.version.load(std::sync::atomic::Ordering::Relaxed);
        let mut c = self.state_json.lock().unwrap_or_else(|e| e.into_inner());
        if c.0 != v {
            let s = self.snapshot();
            let j = serde_json::json!({
                "outlets": s.outlets,
                "inlet": s.inlet,
                "updated": s.updated,
                "controller": s.controller,
                "sensors": s.sensors,
                "switching_refused": self.refused(),
            });
            *c = (v, Arc::from(j.to_string()));
        }
        c.1.clone()
    }

    /// The sensor thread's scan: published (SSE, MQTT) when anything in it changes.
    pub fn set_sensors(
        &self,
        sensors: Vec<crate::model::SensorState>,
        bus: crate::model::SensorBus,
    ) {
        {
            let mut s = self.state.write().unwrap_or_else(|e| e.into_inner());
            if s.sensors == sensors && s.sensor_bus == bus {
                return;
            }
            s.sensors = sensors;
            s.sensor_bus = bus;
        }
        self.notify(Update::State);
    }

    /// The beeper thread's view of the controller: published (SSE, MQTT) when it changes.
    pub fn set_controller(&self, c: crate::model::ControllerState) {
        {
            let mut s = self.state.write().unwrap_or_else(|e| e.into_inner());
            if s.controller == c {
                return;
            }
            s.controller = c;
        }
        self.notify(Update::State);
    }

    pub fn snapshot(&self) -> State {
        self.state.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The state to save. Merge it over the last save ([`Persist::merged_over`]).
    pub fn persist(&self) -> Persist {
        let pending = self
            .pending_on
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let s = self.state.read().unwrap_or_else(|e| e.into_inner());
        let healthy = |i: usize| {
            s.updated > 0
                && self
                    .board_of
                    .get(i)
                    .and_then(|&b| s.psocs.get(b))
                    .is_some_and(|p| p.ok && p.reset_flag == 0)
        };
        let known_outlets: Vec<bool> = (0..s.outlets.len()).map(healthy).collect();
        Persist {
            energy_wh: s.outlets.iter().map(|o| o.energy_wh).collect(),
            last_on: s
                .outlets
                .iter()
                .map(|o| o.on || pending.iter().any(|p| p.outlet == o.n))
                .collect(),
            known: known_outlets.iter().all(|&k| k),
            known_outlets,
            pending_on: pending,
        }
    }
}

struct Scheduled {
    at: Instant,
    /// `at` as Unix time (what's saved for a restart).
    due: u64,
    outlet: u8,
    on: bool,
    by: String,
    why: &'static str,
}

impl Scheduled {
    fn new(at: Instant, outlet: u8, on: bool, by: &str, why: &'static str) -> Self {
        Self {
            at,
            due: unix_now() + at.saturating_duration_since(Instant::now()).as_secs(),
            outlet,
            on,
            by: by.into(),
            why,
        }
    }
}

pub struct Engine {
    bus: Box<dyn Bus>,
    /// `None`: a model pxd doesn't know (no outlets; the bus isn't polled).
    model: Option<Model>,
    /// The first poll's board check (`hardware.rs`) is done.
    checked: bool,
    shared: Arc<Shared>,
    rx: mpsc::Receiver<Command>,
    images: Vec<Option<Image>>,
    scheduled: Vec<Scheduled>,
    last_poll: Option<Instant>,
    persist: Persist,
    /// Per outlet: `persist.last_on` is known (from a healthy poll, now or before the restart).
    known: Vec<bool>,
    /// Per board: startup states were re-applied for the reset its flag still shows.
    recovered: Vec<bool>,
    /// Per board: a flag that won't clear has been reported (once per reset).
    flag_stuck_logged: Vec<bool>,
    /// Per outlet: when a command last switched it.
    last_switch: Vec<Option<Instant>>,
    /// "On"s from before the restart, resumed once their board has been read.
    resume: Vec<PendingOn>,
    /// Per board: a write wasn't verified, so the cached image may be wrong: read before trusting it.
    stale: Vec<bool>,
    /// Per outlet: identify's end.
    identify: Vec<Option<Instant>>,
    /// Per outlet: the last blink value written, and when (a board that doesn't take it isn't written
    /// again for [`BLINK_RETRY`]).
    blink_sent: Vec<Option<(bool, Instant)>>,
}

impl Engine {
    /// An engine for a known model.
    pub fn new(
        bus: Box<dyn Bus>,
        model: Model,
        config: Config,
        persist: Persist,
    ) -> (Self, Arc<Shared>) {
        Self::new_for(
            bus,
            crate::hardware::Hardware::known(model),
            config,
            persist,
        )
    }

    /// An engine for what `hardware.rs` found: no outlets for an unknown model, and switching off
    /// if `hw.refused` says so.
    pub fn new_for(
        bus: Box<dyn Bus>,
        hw: crate::hardware::Hardware,
        config: Config,
        persist: Persist,
    ) -> (Self, Arc<Shared>) {
        let model = hw.model;
        let controllers = model.map_or(&[][..], Model::controllers);
        let n = usize::from(hw.outlets());
        let (tx, rx) = mpsc::channel();
        let outlets = (1..=hw.outlets())
            .map(|i| OutletState {
                n: i,
                name: config
                    .outlet(i)
                    .map_or_else(|| format!("Outlet {i}"), |o| o.name.clone()),
                critical: config.critical(i),
                on: false,
                current_a: 0.0,
                voltage_v: 0.0,
                power_factor: 0.0,
                power_w: 0.0,
                apparent_va: 0.0,
                energy_wh: persist
                    .energy_wh
                    .get(usize::from(i) - 1)
                    .copied()
                    .unwrap_or(0.0),
                max_current_a: 0.0,
                alarm: Alarm::None,
                last_change: None,
                last_change_by: None,
                pending: None,
                identify_until: None,
                blinking: false,
            })
            .collect();
        let state = State {
            model: hw.name.clone(),
            outlets,
            inlet: InletState::default(),
            psocs: controllers
                .iter()
                .map(|c| PsocState {
                    addr: c.addr,
                    ..Default::default()
                })
                .collect(),
            bus: Default::default(),
            updated: 0,
            polls: 0,
            controller: Default::default(),
            sensors: Vec::new(),
            sensor_bus: Default::default(),
        };
        let board_of: Vec<usize> = (1..=hw.outlets())
            .map(|n| {
                model
                    .and_then(|m| m.locate(n))
                    .and_then(|(addr, _)| controllers.iter().position(|c| c.addr == addr))
                    .unwrap_or(0)
            })
            .collect();
        let shared = Arc::new(Shared {
            state: RwLock::new(state),
            config: RwLock::new(config),
            log: Mutex::new(VecDeque::new()),
            unsaved: Mutex::new(Vec::new()),
            subscribers: Mutex::new(Vec::new()),
            commands: tx,
            board_of,
            pending_on: Mutex::new(Vec::new()),
            heartbeat: std::sync::atomic::AtomicU32::new(0),
            version: std::sync::atomic::AtomicU32::new(1),
            state_json: Mutex::new((0, Arc::from(""))),
            mqtt_generation: std::sync::atomic::AtomicU32::new(0),
            mqtt_status: Mutex::new("disabled".into()),
            display: Mutex::new(None),
            alarms: Mutex::new(crate::beeper::Alarms::default()),
            history: Mutex::new(crate::history::History::new(n)),
            notify: crate::notify::Statuses::default(),
            refused: Mutex::new(hw.refused),
        });
        let mut persist = persist;
        persist.last_on.resize(n, false);
        let known = (0..n).map(|i| persist.known_at(i)).collect();
        let resume = std::mem::take(&mut persist.pending_on);
        let boards = controllers.len();
        let engine = Self {
            bus,
            model,
            checked: false,
            shared: shared.clone(),
            rx,
            images: vec![None; boards],
            scheduled: Vec::new(),
            last_poll: None,
            persist,
            known,
            recovered: vec![false; boards],
            flag_stuck_logged: vec![false; boards],
            last_switch: vec![None; n],
            resume,
            stale: vec![false; boards],
            identify: vec![None; n],
            blink_sent: vec![None; n],
        };
        // Until the boards are read, the saved "on"s are still pending (a save now must keep them).
        *shared.pending_on.lock().unwrap_or_else(|e| e.into_inner()) = engine.resume.clone();
        (engine, shared)
    }

    /// Controller index, address and local outlet of outlet `n` (1-based).
    fn locate(&self, n: u8) -> Option<(usize, u8, u8)> {
        let (addr, local) = self.model?.locate(n)?;
        let ci = self.controllers().iter().position(|c| c.addr == addr)?;
        Some((ci, addr, local))
    }

    /// The model's boards in outlet order (none for an unknown model).
    fn controllers(&self) -> &'static [px_relay::topo::Controller] {
        self.model.map_or(&[], Model::controllers)
    }

    fn n_outlets(&self) -> u8 {
        self.model.map_or(0, Model::outlets)
    }

    /// Poll forever.
    pub fn run(mut self) {
        loop {
            self.poll();
            self.shared
                .heartbeat
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.step(POLL_INTERVAL);
        }
    }

    /// One poll of every PSoC, then the derived state.
    pub fn poll(&mut self) {
        for (i, c) in self.controllers().iter().enumerate() {
            match self.bus.read_block(c.addr) {
                Ok(img) => {
                    self.images[i] = Some(img);
                    self.stale[i] = false;
                }
                Err(e) => {
                    let mut s = self.shared.state.write().unwrap_or_else(|e| e.into_inner());
                    s.psocs[i].ok = false;
                    s.psocs[i].voltage_v = 0.0;
                    s.psocs[i].errors += 1;
                    drop(s);
                    if self.images[i].is_some() {
                        self.shared.log("bus", None, e.to_string(), None);
                    }
                    self.images[i] = None;
                }
            }
        }
        self.update_state();
        let snap = self.shared.snapshot();
        self.shared
            .history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(&snap);
        if !self.checked {
            self.checked = true;
            self.check_boards();
        }
        // With switching off nothing is written: no startup states after a board reset, no "on"s
        // resumed.
        if self.shared.refused().is_none() {
            self.check_resets();
            self.resume_pending();
            self.sync_blinks();
        }
    }

    /// Once, at the first poll: does any board answer at an address the model doesn't use? Then the
    /// outlet map is wrong for this unit, and switching goes off (`hardware.rs`).
    fn check_boards(&mut self) {
        let Some(model) = self.model else { return };
        let strangers: Vec<u8> = crate::hardware::others(model)
            .into_iter()
            .filter(|&a| self.bus.probe(a))
            .collect();
        let Err(why) = crate::hardware::check_boards(model, &strangers) else {
            return;
        };
        self.shared.log("error", None, why.clone(), None);
        self.shared.refuse(why);
        if !self.resume.is_empty() {
            self.shared.log(
                "switch",
                None,
                format!(
                    "the switching a restart interrupted isn't resumed (outlets {})",
                    self.resume
                        .iter()
                        .map(|p| p.outlet.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                None,
            );
            self.resume.clear();
            self.publish_pending();
        }
    }

    /// The "on"s a restart interrupted, once their board has been read: outlets still off get
    /// them (at the time they were due, or now if that has passed); boards that were reset in the
    /// meantime get their startup states instead (`check_resets`).
    fn resume_pending(&mut self) {
        if self.resume.is_empty() {
            return;
        }
        let now = unix_now();
        let mut keep = Vec::new();
        for p in std::mem::take(&mut self.resume) {
            let Some((ci, _, k)) = self.locate(p.outlet) else {
                continue;
            };
            let Some(img) = self.images[ci] else {
                keep.push(p);
                continue;
            };
            if self.recovered[ci] || img.relay_on(k) {
                continue;
            }
            let wait = p.due.saturating_sub(now).min(RESUME_MAX_S);
            self.shared.log(
                "switch",
                Some(p.outlet),
                format!(
                    "outlet {}: resuming the {} a restart interrupted: on in {wait} s",
                    p.outlet,
                    if p.why == "cycle" {
                        "cycle"
                    } else {
                        "power-on sequence"
                    }
                ),
                None,
            );
            let why = if p.why == "cycle" { "cycle" } else { "switch" };
            self.set_pending(
                p.outlet,
                Some(if why == "cycle" {
                    "cycling"
                } else {
                    "sequenced"
                }),
            );
            self.scheduled.push(Scheduled::new(
                Instant::now() + Duration::from_secs(wait),
                p.outlet,
                true,
                "resumed",
                why,
            ));
        }
        self.resume = keep;
        self.publish_pending();
    }

    /// Tell `Shared` (and so the next save) which "on"s are still to come.
    fn publish_pending(&self) {
        let mut v: Vec<PendingOn> = self
            .scheduled
            .iter()
            .filter(|s| s.on)
            .map(|s| PendingOn {
                outlet: s.outlet,
                due: s.due,
                why: s.why.into(),
            })
            .collect();
        v.extend(self.resume.iter().cloned());
        *self
            .shared
            .pending_on
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = v;
    }

    fn pending_on(&self, n: u8) -> bool {
        self.scheduled.iter().any(|s| s.outlet == n && s.on)
    }

    /// When a command may next switch outlet `n` (now, or [`MIN_DWELL`] after the last one).
    fn earliest(&self, n: u8) -> Instant {
        let now = Instant::now();
        self.last_switch[usize::from(n) - 1].map_or(now, |t| (t + MIN_DWELL).max(now))
    }

    /// Board index of outlet `n`.
    fn board(&self, n: u8) -> Option<usize> {
        self.locate(n).map(|(ci, _, _)| ci)
    }

    /// The relay state of outlet `n` as last read; None if its board isn't answering.
    fn is_on(&self, n: u8) -> Option<bool> {
        let (ci, _, k) = self.locate(n)?;
        self.images[ci].map(|img| img.relay_on(k))
    }

    /// Wait up to `budget` for commands, and run scheduled actions as they fall due.
    pub fn step(&mut self, budget: Duration) {
        let end = Instant::now() + budget;
        loop {
            self.run_due();
            let now = Instant::now();
            if now >= end {
                return;
            }
            let next = self
                .scheduled
                .iter()
                .map(|s| s.at)
                .min()
                .unwrap_or(end)
                .min(end);
            match self.rx.recv_timeout(next.saturating_duration_since(now)) {
                Ok(cmd) => self.handle(cmd),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn run_due(&mut self) {
        let now = Instant::now();
        if !self.scheduled.iter().any(|s| s.at <= now) {
            return;
        }
        let (mut due, later): (Vec<Scheduled>, Vec<Scheduled>) =
            std::mem::take(&mut self.scheduled)
                .into_iter()
                .partition(|s| s.at <= now);
        self.scheduled = later;
        due.sort_by_key(|s| s.at);
        for s in due {
            if !self.scheduled.iter().any(|x| x.outlet == s.outlet) {
                self.set_pending(s.outlet, None);
            }
            self.switch_now(s.outlet, s.on, &s.by, s.why);
        }
        self.publish_pending();
    }

    fn handle(&mut self, cmd: Command) {
        let n_max = self.n_outlets();
        match cmd {
            Command::Switch { outlets, on, by } => {
                let cfg = self.config();
                let delay = Duration::from_millis(u64::from(cfg.sequence_delay_ms));
                let mut valid: Vec<u8> = outlets
                    .into_iter()
                    .filter(|&n| (1..=n_max).contains(&n))
                    .collect();
                // Power-on follows the configured order; unlisted outlets come after, by number.
                valid.sort_by_key(|n| {
                    (
                        cfg.sequence_order
                            .iter()
                            .position(|x| x == n)
                            .unwrap_or(usize::MAX),
                        *n,
                    )
                });
                valid.dedup();
                // Each "on" after the first comes a sequence delay after the one before, counted
                // from when the first was switched. An outlet switched less than MIN_DWELL ago
                // waits for it.
                let mut base: Option<Instant> = None;
                for (i, n) in valid.into_iter().enumerate() {
                    self.scheduled.retain(|s| s.outlet != n);
                    let now = Instant::now();
                    let at = match base {
                        Some(b) if on => b + delay * i as u32,
                        _ => now,
                    }
                    .max(self.earliest(n));
                    if at <= now {
                        self.set_pending(n, None);
                        self.switch_now(n, on, &by, "switch");
                        base.get_or_insert_with(Instant::now);
                    } else {
                        self.set_pending(n, Some(if on && i > 0 { "sequenced" } else { "queued" }));
                        self.scheduled
                            .push(Scheduled::new(at, n, on, &by, "switch"));
                        base.get_or_insert(at);
                    }
                }
                self.publish_pending();
            }
            Command::Cycle { outlets, by } => {
                let cfg = self.config();
                let seq = Duration::from_millis(u64::from(cfg.sequence_delay_ms));
                let mut valid: Vec<u8> = outlets
                    .into_iter()
                    .filter(|&n| (1..=n_max).contains(&n))
                    .collect();
                valid.sort_by_key(|n| {
                    (
                        cfg.sequence_order
                            .iter()
                            .position(|x| x == n)
                            .unwrap_or(usize::MAX),
                        *n,
                    )
                });
                valid.dedup();
                let mut i = 0u32;
                for n in valid {
                    match self.is_on(n) {
                        Some(true) => {}
                        Some(false) => {
                            self.shared.log(
                                "cycle",
                                Some(n),
                                format!("outlet {n} is off: not cycled"),
                                Some(by.clone()),
                            );
                            continue;
                        }
                        None => {
                            self.shared.log(
                                "error",
                                Some(n),
                                format!("outlet {n}: its board isn't responding; not cycled"),
                                Some(by.clone()),
                            );
                            continue;
                        }
                    }
                    self.scheduled.retain(|s| s.outlet != n);
                    let off_at = self.earliest(n);
                    // The "on" is scheduled whatever the "off" read-back says: it's idempotent and
                    // verified, and an outlet must never be left off by a cycle. Several outlets
                    // come back on in the power-on order, a sequence delay apart.
                    let on_at =
                        off_at + Duration::from_secs(u64::from(cfg.cycle_delay(n))) + seq * i;
                    i += 1;
                    self.scheduled
                        .push(Scheduled::new(on_at, n, true, &by, "cycle"));
                    self.set_pending(n, Some("cycling"));
                    self.publish_pending();
                    if off_at <= Instant::now() {
                        self.switch_now(n, false, &by, "cycle");
                    } else {
                        self.scheduled
                            .push(Scheduled::new(off_at, n, false, &by, "cycle"));
                    }
                }
                self.publish_pending();
            }
            Command::Identify {
                outlets,
                seconds,
                by,
            } => {
                let mut valid: Vec<u8> = outlets
                    .into_iter()
                    .filter(|&n| (1..=n_max).contains(&n))
                    .collect();
                valid.sort_unstable();
                valid.dedup();
                if valid.is_empty() {
                    return;
                }
                let secs = seconds.min(IDENTIFY_MAX_S);
                let (end, until) = (
                    Instant::now() + Duration::from_secs(u64::from(secs)),
                    unix_now() + u64::from(secs),
                );
                {
                    let mut s = self.shared.state.write().unwrap_or_else(|e| e.into_inner());
                    for &n in &valid {
                        let i = usize::from(n) - 1;
                        self.identify[i] = (secs > 0).then_some(end);
                        self.blink_sent[i] = None;
                        s.outlets[i].identify_until = (secs > 0).then_some(until);
                    }
                }
                self.shared.notify(Update::State);
                let which = if valid.len() == 1 {
                    format!("outlet {}", valid[0])
                } else {
                    format!(
                        "outlets {}",
                        valid
                            .iter()
                            .map(u8::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                let one = valid.first().copied().filter(|_| valid.len() == 1);
                self.shared.log(
                    "switch",
                    one,
                    if secs > 0 {
                        format!("{which}: identify, the LED blinking for {secs} s")
                    } else {
                        format!("{which}: identify stopped")
                    },
                    Some(by),
                );
                self.sync_blinks();
                let missed: Vec<u8> = valid
                    .into_iter()
                    .filter(|&n| self.blinking(n) != Some(self.want_blink(n)))
                    .collect();
                if !missed.is_empty() {
                    self.shared.log(
                        "error",
                        one,
                        format!(
                            "identify: the LED of outlet{} {} didn't follow (its board didn't take the write); tried again in {} s",
                            if missed.len() == 1 { "" } else { "s" },
                            missed
                                .iter()
                                .map(u8::to_string)
                                .collect::<Vec<_>>()
                                .join(", "),
                            BLINK_RETRY.as_secs()
                        ),
                        None,
                    );
                }
            }
        }
    }

    /// Whether outlet `n`'s LED should blink: identify, or a current alarm (stock blinks it from the
    /// upper warning threshold up).
    fn want_blink(&self, n: u8) -> bool {
        let i = usize::from(n) - 1;
        self.identify.get(i).is_some_and(Option::is_some)
            || self
                .shared
                .state
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .outlets
                .get(i)
                .is_some_and(|o| o.alarm != Alarm::None)
    }

    /// Outlet `n`'s blink bit as last read; None if its board isn't answering.
    fn blinking(&self, n: u8) -> Option<bool> {
        let (ci, _, k) = self.locate(n)?;
        self.images[ci]
            .map(|img| img.reg(regs::outlet_control(k)) & px_relay::regs::bits::LED_BLINK != 0)
    }

    /// Identifies that have run their time end; then every outlet's LED is brought in step with
    /// [`Self::want_blink`]. Nothing is written while switching is off.
    fn sync_blinks(&mut self) {
        if self.shared.refused().is_some() {
            return;
        }
        let now = Instant::now();
        let ended: Vec<usize> = (0..self.identify.len())
            .filter(|&i| self.identify[i].is_some_and(|t| t <= now))
            .collect();
        if !ended.is_empty() {
            let mut s = self.shared.state.write().unwrap_or_else(|e| e.into_inner());
            for &i in &ended {
                self.identify[i] = None;
                self.blink_sent[i] = None;
                s.outlets[i].identify_until = None;
            }
            drop(s);
            self.shared.notify(Update::State);
        }
        for n in 1..=self.n_outlets() {
            let want = self.want_blink(n);
            let Some(have) = self.blinking(n) else {
                continue;
            };
            let i = usize::from(n) - 1;
            let tried = self.blink_sent[i]
                .is_some_and(|(v, t)| v == want && now.duration_since(t) < BLINK_RETRY);
            if have != want && !tried {
                self.blink_sent[i] = Some((want, now));
                self.write_blink(n, want);
            }
        }
    }

    /// Set or clear outlet `n`'s LED blink bit, nothing else. The byte is read from the board just
    /// before (not the cached image), so the relay bit written back is the board's own; a board that
    /// shows a reset is left to `check_resets`. Returns true if the board reads back the new byte.
    fn write_blink(&mut self, n: u8, on: bool) -> bool {
        let Some((ci, addr, local)) = self.locate(n) else {
            return false;
        };
        let reg = regs::outlet_control(local);
        let Ok(img) = self.bus.read_block(addr) else {
            self.stale[ci] = true;
            return false;
        };
        self.images[ci] = Some(img);
        self.stale[ci] = false;
        if img.reg(regs::RESET_FLAG) != 0 {
            return false;
        }
        let current = img.reg(reg);
        let target = with_blink(current, on);
        if target == current {
            return true;
        }
        let _ = self.bus.write_reg(addr, reg, target);
        std::thread::sleep(RELAY_SETTLE);
        match self.bus.read_block(addr) {
            Ok(back) => {
                self.images[ci] = Some(back);
                let ok = back.reg(reg) == target;
                if ok {
                    let mut s = self.shared.state.write().unwrap_or_else(|e| e.into_inner());
                    s.outlets[usize::from(n) - 1].blinking = on;
                    drop(s);
                    self.shared.notify(Update::State);
                }
                ok
            }
            Err(_) => {
                self.stale[ci] = true;
                false
            }
        }
    }

    fn config(&self) -> Config {
        self.shared
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_pending(&self, n: u8, what: Option<&str>) {
        let mut s = self.shared.state.write().unwrap_or_else(|e| e.into_inner());
        if let Some(o) = s.outlets.get_mut(usize::from(n) - 1) {
            o.pending = what.map(str::to_string);
        }
        drop(s);
        self.shared.notify(Update::State);
    }

    /// Switch one outlet and verify by reading back. Returns true if it is now in that state.
    fn switch_now(&mut self, n: u8, on: bool, by: &str, why: &str) -> bool {
        let Some((ci, addr, local)) = self.locate(n) else {
            return false;
        };
        // `Shared::send` refuses commands once switching is off; this catches one queued before.
        if let Some(off) = self.shared.refused() {
            self.shared.log(
                "switch",
                Some(n),
                format!("outlet {n} not switched: {off}"),
                Some(by.into()),
            );
            return false;
        }
        // Critical outlets go off only to be cycled. `Shared::send` refuses the rest; this catches
        // an "off" queued before the outlet was made critical.
        if !on
            && why != "cycle"
            && self
                .shared
                .config
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .critical(n)
        {
            self.shared.log(
                "switch",
                Some(n),
                format!("outlet {n} left on: critical"),
                Some(by.into()),
            );
            return false;
        }
        let reg = regs::outlet_control(local);
        if self.stale[ci]
            && let Ok(img) = self.bus.read_block(addr)
        {
            self.images[ci] = Some(img);
            self.stale[ci] = false;
        }
        let Some(img) = self.images[ci] else {
            self.shared.log(
                "error",
                Some(n),
                format!("outlet {n}: board {addr:#04x} not responding; not switched"),
                Some(by.into()),
            );
            return false;
        };
        // Stock's byte for on or off, with the LED blinking if it should be (identify, an alarm).
        let target = with_blink(control_byte(img.reg(reg), on), self.want_blink(n));
        if img.reg(reg) == target {
            return true;
        }
        self.last_switch[usize::from(n) - 1] = Some(Instant::now());
        for attempt in 1..=WRITE_ATTEMPTS {
            let acked = self.bus.write_reg(addr, reg, target);
            std::thread::sleep(RELAY_SETTLE);
            match self.bus.read_block(addr) {
                Ok(back) if back.reg(reg) == target => {
                    self.images[ci] = Some(back);
                    self.stale[ci] = false;
                    let ack = match acked {
                        Ok(true) => "",
                        _ => " (no ack; verified by read-back)",
                    };
                    let resent = if attempt > 1 {
                        format!(", attempt {attempt}")
                    } else {
                        String::new()
                    };
                    {
                        let mut s = self.shared.state.write().unwrap_or_else(|e| e.into_inner());
                        let o = &mut s.outlets[usize::from(n) - 1];
                        o.on = on;
                        o.last_change = Some(unix_now());
                        o.last_change_by = Some(by.into());
                    }
                    self.persist.last_on[usize::from(n) - 1] = on || self.pending_on(n);
                    self.known[usize::from(n) - 1] = true;
                    self.shared.log(
                        why,
                        Some(n),
                        format!("outlet {n} {}{ack}{resent}", if on { "on" } else { "off" }),
                        Some(by.into()),
                    );
                    self.update_state();
                    return true;
                }
                Ok(back) => self.images[ci] = Some(back),
                Err(_) => self.stale[ci] = true,
            }
        }
        self.shared.log(
            "error",
            Some(n),
            format!(
                "outlet {n}: switching {} not verified after {WRITE_ATTEMPTS} attempts",
                if on { "on" } else { "off" }
            ),
            Some(by.into()),
        );
        false
    }

    /// Meters and alarms from the latest images.
    fn update_state(&mut self) {
        let now = Instant::now();
        let dt = self
            .last_poll
            .map_or(0.0, |t| now.duration_since(t).as_secs_f64().min(10.0));
        self.last_poll = Some(now);
        let cfg = self.config();
        let mut alarms: Vec<(u8, Alarm, Alarm, f64)> = Vec::new();
        let pending: Vec<u8> = self
            .scheduled
            .iter()
            .filter(|s| s.on)
            .map(|s| s.outlet)
            .collect();
        {
            let mut s = self.shared.state.write().unwrap_or_else(|e| e.into_inner());
            let controller_c = s.controller.temperature_c;
            for (i, img) in self.images.iter().enumerate() {
                let p = &mut s.psocs[i];
                if let Some(img) = img {
                    p.ok = true;
                    p.hw_version = img.reg(regs::HW_VERSION);
                    p.fw_version = img.reg(regs::FW_VERSION);
                    p.control = img.reg(regs::CONTROL);
                    p.reset_flag = img.reg(regs::RESET_FLAG);
                    p.voltage_v =
                        board_volts(img.reg(regs::BOARD_VOLTAGE), controller_c, p.control);
                }
            }
            let board_v: Vec<f64> = s.psocs.iter().map(|p| p.voltage_v).collect();
            for n in 1..=self.n_outlets() {
                let Some((ci, _, k)) = self.locate(n) else {
                    continue;
                };
                let o = &mut s.outlets[usize::from(n) - 1];
                let Some(img) = self.images[ci] else {
                    // A board that isn't answering: no readings rather than frozen ones.
                    o.current_a = 0.0;
                    o.power_factor = 0.0;
                    o.voltage_v = 0.0;
                    o.apparent_va = 0.0;
                    o.power_w = 0.0;
                    continue;
                };
                o.on = img.relay_on(k);
                o.blinking =
                    img.reg(regs::outlet_control(k)) & px_relay::regs::bits::LED_BLINK != 0;
                let raw = img.reg(regs::outlet_current(k));
                o.current_a = if raw == 0 {
                    0.0
                } else {
                    f64::from(regs::current_milliamps(raw)) / 1000.0
                };
                o.power_factor = f64::from(regs::power_factor_milli(
                    img.reg(regs::outlet_power_factor(k)),
                )) / 1000.0;
                // Stock gives an outlet its board's voltage (the topology's `rNN_sens_volt`); the
                // outlet's own register reads the same on these boards, and 0 for one that doesn't exist.
                o.voltage_v = if img.reg(regs::outlet_voltage(k)) == 0 {
                    0.0
                } else {
                    board_v[ci]
                };
                o.apparent_va = o.voltage_v * o.current_a;
                o.power_w = o.apparent_va * o.power_factor;
                o.energy_wh += o.power_w * dt / 3600.0;
                o.max_current_a = o.max_current_a.max(o.current_a);
                if let Some(c) = cfg.outlet(n) {
                    o.name.clone_from(&c.name);
                    o.critical = c.critical;
                }
                let new = alarm_for(
                    o.current_a,
                    o.alarm,
                    cfg.outlet(n),
                    cfg.current_hysteresis_a,
                );
                if new != o.alarm {
                    alarms.push((n, o.alarm, new, o.current_a));
                    o.alarm = new;
                }
                // A board showing a reset has its power-on states, not the ones to keep; an
                // outlet with an "on" to come counts as on.
                if img.reg(regs::RESET_FLAG) == 0 {
                    self.persist.last_on[usize::from(n) - 1] = o.on || pending.contains(&n);
                    self.known[usize::from(n) - 1] = true;
                }
            }
            if let Some(Some(img)) = self.images.first() {
                s.inlet.voltage_v = s.psocs[0].voltage_v;
                s.inlet.frequency_hz = f64::from(img.reg(regs::LINE_FREQUENCY));
            }
            s.inlet.current_a = s.outlets.iter().map(|o| o.current_a).sum();
            s.inlet.power_w = s.outlets.iter().map(|o| o.power_w).sum();
            s.inlet.apparent_va = s.outlets.iter().map(|o| o.apparent_va).sum();
            s.inlet.power_factor = if s.inlet.apparent_va > 0.0 {
                s.inlet.power_w / s.inlet.apparent_va
            } else {
                0.0
            };
            s.inlet.energy_wh = s.outlets.iter().map(|o| o.energy_wh).sum();
            s.bus = self.bus.stats();
            s.updated = unix_now();
            s.polls += 1;
        }
        for (n, old, new, a) in alarms {
            self.shared.log(
                "alarm",
                Some(n),
                format!("outlet {n} current {a:.2} A: {old:?} -> {new:?}"),
                None,
            );
        }
        self.shared.notify(Update::State);
    }

    /// Stock's reset recovery: a PSoC whose reset flag is set (and whose control bits for the check
    /// are clear) lost power. Re-apply each outlet's startup state, once per reset, then clear the
    /// flag with the protected-write handshake and read it back. Boards reset together (an outage)
    /// share one power-on sequence. `Last` needs a known state; `On` and `Off` don't.
    fn check_resets(&mut self) {
        let cfg = self.config();
        let (mut ons, mut offs, mut unknown) = (Vec::new(), Vec::new(), Vec::new());
        for (ci, c) in self.controllers().iter().enumerate() {
            let Some(img) = self.images[ci] else { continue };
            if img.reg(regs::RESET_FLAG) == 0 {
                self.recovered[ci] = false;
                self.flag_stuck_logged[ci] = false;
                continue;
            }
            if !img.needs_reset_recovery() {
                continue;
            }
            if self.recovered[ci] {
                // Applied already for this reset: only the clear is retried.
                self.clear_reset_flag(ci, c.addr, img.reg(regs::CONTROL));
                continue;
            }
            self.recovered[ci] = true;
            self.shared.log(
                "psoc",
                None,
                format!(
                    "board {:#04x} was reset: re-applying startup states",
                    c.addr
                ),
                None,
            );
            for n in (1..=self.n_outlets()).filter(|&n| self.board(n) == Some(ci)) {
                let i = usize::from(n) - 1;
                match cfg.startup(n) {
                    Startup::On => ons.push(n),
                    Startup::Off => offs.push(n),
                    Startup::Last if self.known[i] => {
                        if self.persist.last_on[i] {
                            ons.push(n)
                        } else {
                            offs.push(n)
                        }
                    }
                    Startup::Last => unknown.push(n),
                }
            }
            let model = self.model;
            self.resume
                .retain(|p| model.and_then(|m| m.locate(p.outlet)).map(|(a, _)| a) != Some(c.addr));
        }
        if !unknown.is_empty() {
            self.shared.log(
                "psoc",
                None,
                format!(
                    "no saved state for outlet{} {}: left as the board has {}",
                    if unknown.len() == 1 { "" } else { "s" },
                    unknown
                        .iter()
                        .map(u8::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                    if unknown.len() == 1 { "it" } else { "them" }
                ),
                None,
            );
        }
        if !offs.is_empty() {
            self.handle(Command::Switch {
                outlets: offs,
                on: false,
                by: "recovery".into(),
            });
        }
        if !ons.is_empty() {
            self.handle(Command::Switch {
                outlets: ons,
                on: true,
                by: "recovery".into(),
            });
        }
        for (ci, c) in self.controllers().iter().enumerate() {
            if self.recovered[ci]
                && let Some(img) = self.images[ci]
                && img.reg(regs::RESET_FLAG) != 0
            {
                self.clear_reset_flag(ci, c.addr, img.reg(regs::CONTROL));
            }
        }
    }

    /// The protected write that clears a PSoC's reset flag: reg 2 = old | 0x80, reg 0x25 = 0,
    /// reg 2 = old. Then read back: a flag that stays set is retried at the next poll (reported
    /// once), and recovery isn't run again for it.
    fn clear_reset_flag(&mut self, ci: usize, addr: u8, old: u8) {
        let _ = self.bus.write_reg(
            addr,
            regs::CONTROL,
            (old & 0x7f) | regs::CONTROL_WRITE_ENABLE,
        );
        let _ = self.bus.write_reg(addr, regs::RESET_FLAG, 0);
        let _ = self.bus.write_reg(addr, regs::CONTROL, old);
        if let Ok(img) = self.bus.read_block(addr) {
            self.images[ci] = Some(img);
            if img.reg(regs::RESET_FLAG) == 0 {
                return;
            }
        }
        if !self.flag_stuck_logged[ci] {
            self.flag_stuck_logged[ci] = true;
            self.shared.log(
                "error",
                None,
                format!(
                    "board {addr:#04x}: its reset flag didn't clear; retrying (the startup states aren't applied again)"
                ),
                None,
            );
        }
    }
}

fn alarm_for(a: f64, old: Alarm, cfg: Option<&crate::config::OutletConfig>, hyst: f64) -> Alarm {
    let Some(c) = cfg else { return Alarm::None };
    let above =
        |t: Option<f64>, was: bool| t.is_some_and(|t| if was { a > t - hyst } else { a > t });
    if above(c.current_crit_a, old == Alarm::Critical) {
        Alarm::Critical
    } else if above(c.current_warn_a, old != Alarm::None) {
        Alarm::Warning
    } else {
        Alarm::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::SimBus;

    fn desk(cfg: Config) -> (Engine, Arc<Shared>, SimBus) {
        let sim = SimBus::desk();
        let (mut e, s) = Engine::new(Box::new(sim.clone()), Model::Px8x1, cfg, Persist::default());
        e.poll();
        (e, s, sim)
    }

    fn cfg() -> Config {
        let mut c = Config::for_outlets("8x1", 8);
        c.sequence_delay_ms = 30;
        c.cycle_delay_s = 1;
        c
    }

    #[test]
    fn the_desk_boards_fit_its_model() {
        let (_e, s, _sim) = desk(cfg());
        assert_eq!(s.refused(), None);
        assert!(s.state_json().contains(r#""switching_refused":null"#));
    }

    #[test]
    fn a_board_the_model_lacks_turns_switching_off() {
        // A 20-outlet unit (four boards) taken for an 8x1: 0x22 and 0x23 answer where an 8x1 has none.
        let sim = SimBus::new(Model::Px10x2, &[], &[]);
        let mut c = cfg();
        c.startup_default = Startup::On;
        let (mut e, s) = Engine::new(Box::new(sim.clone()), Model::Px8x1, c, Persist::default());
        assert_eq!(s.refused(), None, "not until the boards are asked");
        e.poll();
        let why = s.refused().expect("switching off");
        assert!(why.starts_with("relay boards 0x22, 0x23 answer"), "{why}");
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.kind == "error" && l.msg == why)
        );
        let on = |outlets: Vec<u8>| Command::Switch {
            outlets,
            on: true,
            by: "test".into(),
        };
        assert_eq!(s.send(on(vec![1])), Err(Refused::Off(why.clone())));
        let cycle = Command::Cycle {
            outlets: vec![2],
            by: "test".into(),
        };
        assert!(matches!(s.send(cycle), Err(Refused::Off(_))));
        // Nor does a board reset bring its startup states (on) back: nothing is written at all.
        sim.power_loss(0x20);
        e.poll();
        e.step(Duration::from_millis(300));
        assert_eq!([0, 1, 2, 3, 4].map(|k| sim.control(0x20, k)), [0x20; 5]);
        assert_ne!(
            sim.reg(0x20, regs::RESET_FLAG),
            0,
            "not even the flag cleared"
        );
        assert_eq!(sim.stats().writes, 0);
        // A command queued before the check is caught by the bus thread.
        let (mut e, s) = Engine::new(
            Box::new(sim.clone()),
            Model::Px8x1,
            cfg(),
            Persist::default(),
        );
        s.send(on(vec![3])).unwrap();
        e.poll();
        e.step(Duration::from_millis(300));
        assert_eq!(sim.control(0x20, 2), 0x20);
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.msg.starts_with("outlet 3 not switched: relay boards"))
        );
        assert_eq!(sim.stats().writes, 0);
    }

    #[test]
    fn an_interrupted_cycle_is_not_resumed_on_a_map_that_does_not_fit() {
        let sim = SimBus::new(Model::Px10x2, &[], &[]);
        let saved = Persist {
            pending_on: vec![PendingOn {
                outlet: 4,
                due: unix_now(),
                why: "cycle".into(),
            }],
            ..Persist::default()
        };
        let (mut e, s) = Engine::new(Box::new(sim.clone()), Model::Px8x1, cfg(), saved);
        e.poll();
        e.step(Duration::from_millis(300));
        assert_eq!(sim.control(0x20, 3), 0x20, "left off");
        assert!(s.persist().pending_on.is_empty());
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.msg.contains("isn't resumed (outlets 4)"))
        );
    }

    #[test]
    fn an_unknown_model_has_no_outlets_and_switches_nothing() {
        let sim = SimBus::desk();
        let hw = crate::hardware::identify(Ok("12x2".into()));
        let (mut e, s) = Engine::new_for(Box::new(sim.clone()), hw, cfg(), Persist::default());
        e.poll();
        e.step(Duration::from_millis(50));
        let snap = s.snapshot();
        assert!(snap.outlets.is_empty() && snap.psocs.is_empty());
        assert_eq!(snap.model, "12x2");
        assert_eq!(sim.stats().exchanges, 0, "the bus isn't touched");
        let cmd = Command::Switch {
            outlets: vec![1],
            on: true,
            by: "test".into(),
        };
        assert!(
            matches!(s.send(cmd), Err(Refused::Off(w)) if w.contains("(12x2) isn't supported"))
        );
        assert!(s.state_json().contains("isn't supported yet"));
    }

    #[test]
    fn board_voltage_as_stock() {
        // A DPCR8A-16 on stock firmware: raw 244/239 at 36 °C were 235/230 V on stock's CLP,
        // and board 1's raw 239 read 229 V at 35 °C.
        let (a, b) = (
            board_volts(244, Some(36.0), 0x30),
            board_volts(239, Some(36.5), 0x10),
        );
        assert_eq!((a, b), (235.0, 230.0));
        assert_eq!(board_volts(239, Some(35.9375), 0x10), 229.0);
        // Factor 1 at 45 °C; and without a temperature, out of range, or with bit 0 or 6 set.
        assert_eq!(board_volts(230, Some(45.0), 0), 230.0);
        assert_eq!(board_volts(239, None, 0), 239.0);
        assert_eq!(board_volts(239, Some(-0.5), 0), 239.0);
        assert_eq!(board_volts(239, Some(36.0), 0x40), 239.0);
        assert_eq!(board_volts(239, Some(36.0), 0x01), 239.0);
        // At 25 °C "raw - 9" would have been 11 V high.
        assert_eq!(board_volts(250, Some(25.0), 0), 230.0);
        assert_eq!(board_volts(0, Some(36.0), 0), 0.0);
        assert_eq!(board_volts(255, Some(127.0), 0), 255.0, "capped");
    }

    #[test]
    fn polls_the_desk_state() {
        let (_, s, _) = desk(cfg());
        let st = s.snapshot();
        let on: Vec<bool> = st.outlets.iter().map(|o| o.on).collect();
        assert_eq!(on, [true, true, true, false, false, false, false, false]);
        assert!(
            (st.outlets[0].current_a - 0.282).abs() < 0.02,
            "{}",
            st.outlets[0].current_a
        );
        assert_eq!(st.outlets[3].current_a, 0.0);
        assert!(st.inlet.voltage_v > 200.0 && st.inlet.frequency_hz == 50.0);
        assert!(st.psocs.iter().all(|p| p.ok && p.hw_version == 0x42));
    }

    #[test]
    fn switches_with_stock_bytes_and_verifies() {
        let (mut e, s, sim) = desk(cfg());
        s.send(Command::Switch {
            outlets: vec![4],
            on: true,
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(10));
        assert_eq!(sim.control(0x20, 3), 0x11);
        e.poll();
        assert!(s.snapshot().outlets[3].on && s.snapshot().outlets[3].current_a > 0.4);
        s.send(Command::Switch {
            outlets: vec![2],
            on: false,
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(10));
        assert_eq!(sim.control(0x20, 1), 0x20);
        e.poll();
        assert_eq!(s.snapshot().outlets[1].current_a, 0.0);
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.msg == "outlet 4 on" && l.by.as_deref() == Some("test"))
        );
    }

    #[test]
    fn sequences_several_outlets() {
        let (mut e, s, sim) = desk(cfg());
        s.send(Command::Switch {
            outlets: vec![4, 6, 7],
            on: true,
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(5));
        assert_eq!(
            (
                sim.control(0x20, 3),
                sim.control(0x21, 0),
                sim.control(0x21, 1)
            ),
            (0x11, 0x20, 0x20)
        );
        assert_eq!(
            s.snapshot().outlets[5].pending.as_deref(),
            Some("sequenced")
        );
        e.step(Duration::from_millis(200));
        assert_eq!((sim.control(0x21, 0), sim.control(0x21, 1)), (0x11, 0x11));
        assert_eq!(s.snapshot().outlets[5].pending, None);
    }

    #[test]
    fn power_on_follows_the_sequence_order() {
        let mut c = cfg();
        c.sequence_order = vec![7, 4];
        let (mut e, s, sim) = desk(c);
        s.send(Command::Switch {
            outlets: vec![4, 6, 7],
            on: true,
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(5));
        assert_eq!(
            (sim.control(0x21, 1), sim.control(0x20, 3)),
            (0x11, 0x20),
            "7 first"
        );
        e.step(Duration::from_millis(45));
        assert_eq!(
            (sim.control(0x20, 3), sim.control(0x21, 0)),
            (0x11, 0x20),
            "then 4"
        );
        e.step(Duration::from_millis(200));
        assert_eq!(sim.control(0x21, 0), 0x11, "6 last (unlisted)");
    }

    #[test]
    fn cycles_with_the_delay() {
        let (mut e, s, sim) = desk(cfg());
        s.send(Command::Cycle {
            outlets: vec![1],
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(10));
        assert_eq!(sim.control(0x20, 0), 0x20);
        assert_eq!(s.snapshot().outlets[0].pending.as_deref(), Some("cycling"));
        e.step(Duration::from_millis(1300));
        assert_eq!(sim.control(0x20, 0), 0x11);
    }

    #[test]
    fn lost_writes_are_resent_until_verified() {
        let (mut e, s, sim) = desk(cfg());
        sim.set_drop_rate(0.4);
        for n in [4, 5, 6, 7, 8] {
            s.send(Command::Switch {
                outlets: vec![n],
                on: true,
                by: "test".into(),
            })
            .unwrap();
            e.step(Duration::from_millis(5));
        }
        sim.set_drop_rate(0.0);
        e.poll();
        let st = s.snapshot();
        let ok = st.outlets[3..].iter().filter(|o| o.on).count();
        let failed = s.log_since(0).iter().filter(|l| l.kind == "error").count();
        assert_eq!(ok + failed, 5, "each switch either verified or reported");
        assert!(
            ok >= 4,
            "retries should carry most through at 40% loss: {ok}"
        );
        assert!(st.bus.writes > 5, "some writes were resent");
    }

    #[test]
    fn psoc_reset_reapplies_last_states() {
        let (mut e, s, sim) = desk(cfg());
        sim.power_loss(0x20);
        e.poll();
        e.step(Duration::from_millis(200));
        assert_eq!(
            [0, 1, 2, 3, 4].map(|k| sim.control(0x20, k)),
            [0x11, 0x11, 0x11, 0x20, 0x20]
        );
        assert_eq!(sim.reg(0x20, regs::RESET_FLAG), 0);
        assert!(s.log_since(0).iter().any(|l| l.kind == "psoc"));
    }

    #[test]
    fn reset_before_any_known_state_switches_nothing() {
        let sim = SimBus::desk();
        sim.power_loss(0x20); // before pxd's first poll: no outlet states known yet
        let (mut e, s) = Engine::new(
            Box::new(sim.clone()),
            Model::Px8x1,
            cfg(),
            Persist::default(),
        );
        e.poll();
        e.step(Duration::from_millis(200));
        assert_eq!(
            [0, 1, 2].map(|k| sim.control(0x20, k)),
            [0x20, 0x20, 0x20],
            "left as the PSoC has them"
        );
        assert_eq!(sim.reg(0x20, regs::RESET_FLAG), 0, "flag cleared");
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.msg.contains("no saved state for outlets 1, 2, 3, 4, 5"))
        );
        assert!(s.log_since(0).iter().all(|l| l.kind != "switch"));
    }

    /// Outlet 4 on (as if switched long ago: no dwell to wait for).
    fn desk_with_4_on(cfg: Config) -> (Engine, Arc<Shared>, SimBus) {
        let (mut e, s, sim) = desk(cfg);
        s.send(Command::Switch {
            outlets: vec![4],
            on: true,
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(5));
        e.last_switch[3] = None;
        e.poll();
        assert!(s.snapshot().outlets[3].on);
        (e, s, sim)
    }

    #[test]
    fn cycling_an_outlet_that_is_off_leaves_it_off() {
        let (mut e, s, sim) = desk(cfg());
        s.send(Command::Cycle {
            outlets: vec![5],
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(1300));
        assert_eq!(sim.control(0x20, 4), 0x20);
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.msg == "outlet 5 is off: not cycled")
        );
    }

    #[test]
    fn a_cycle_comes_back_on_even_if_the_off_was_not_verified() {
        let (mut e, s, sim) = desk_with_4_on(cfg());
        sim.fail_reads(WRITE_ATTEMPTS); // the off lands, but no read-back confirms it
        s.send(Command::Cycle {
            outlets: vec![4],
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(10));
        assert_eq!(sim.control(0x20, 3), 0x20);
        assert!(s.log_since(0).iter().any(|l| l.kind == "error"));
        e.step(Duration::from_millis(1300));
        assert_eq!(sim.control(0x20, 3), 0x11, "back on");
    }

    #[test]
    fn a_restart_in_the_middle_of_a_cycle_resumes_its_on() {
        let (mut e, s, sim) = desk_with_4_on(cfg());
        s.send(Command::Cycle {
            outlets: vec![4],
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(10));
        assert_eq!(sim.control(0x20, 3), 0x20);
        let saved = s.persist().merged_over(&Persist::default());
        assert!(
            saved.last_on[3],
            "an outlet with an on to come is saved as on"
        );
        assert_eq!(saved.pending_on.len(), 1);
        drop(e); // pxd stops: the "on" never runs

        let (mut e, s) = Engine::new(Box::new(sim.clone()), Model::Px8x1, cfg(), saved.clone());
        assert_eq!(
            s.persist().pending_on,
            saved.pending_on,
            "kept until resumed"
        );
        e.poll();
        assert_eq!(s.snapshot().outlets[3].pending.as_deref(), Some("cycling"));
        assert!(s.persist().last_on[3]);
        e.step(Duration::from_millis(1300));
        assert_eq!(sim.control(0x20, 3), 0x11, "resumed");
        assert!(s.persist().pending_on.is_empty());
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.msg.starts_with("outlet 4: resuming the cycle"))
        );
    }

    #[test]
    fn a_resumed_on_is_dropped_if_the_outlet_is_already_on() {
        let (e, s, sim) = desk_with_4_on(cfg());
        let mut saved = s.persist().merged_over(&Persist::default());
        saved.pending_on.push(PendingOn {
            outlet: 4,
            due: unix_now(),
            why: "cycle".into(),
        });
        drop(e);
        let (mut e, s) = Engine::new(Box::new(sim.clone()), Model::Px8x1, cfg(), saved);
        e.poll();
        e.step(Duration::from_millis(50));
        assert!(s.persist().pending_on.is_empty());
        assert!(s.log_since(0).iter().all(|l| l.kind != "switch"));
    }

    #[test]
    fn a_reset_flag_that_will_not_clear_is_recovered_once() {
        let (mut e, s, sim) = desk_with_4_on(cfg());
        sim.power_loss(0x20);
        sim.set_sticky_flag(0x20);
        e.poll();
        e.step(Duration::from_millis(200));
        assert_eq!(sim.control(0x20, 3), 0x11, "4 restored");
        // Someone switches 4 off; the flag is still set, but recovery doesn't run again.
        e.last_switch[3] = None;
        s.send(Command::Switch {
            outlets: vec![4],
            on: false,
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(5));
        for _ in 0..3 {
            e.poll();
            e.step(Duration::from_millis(100));
        }
        assert_eq!(sim.control(0x20, 3), 0x20, "left off");
        let log = s.log_since(0);
        assert_eq!(
            log.iter().filter(|l| l.msg.contains("re-applying")).count(),
            1
        );
        assert_eq!(
            log.iter()
                .filter(|l| l.msg.contains("didn't clear"))
                .count(),
            1
        );
        assert!(
            !s.persist().known_outlets[3],
            "a board showing a reset isn't saved from"
        );
    }

    #[test]
    fn startup_on_and_off_apply_without_a_saved_state() {
        let mut c = cfg();
        c.outlets[3].startup = Some(Startup::On);
        c.outlets[4].startup = Some(Startup::Off);
        let sim = SimBus::desk();
        sim.power_loss(0x20);
        let (mut e, _s) = Engine::new(Box::new(sim.clone()), Model::Px8x1, c, Persist::default());
        e.poll();
        e.step(Duration::from_millis(200));
        assert_eq!(
            [0, 1, 2, 3, 4].map(|k| sim.control(0x20, k)),
            [0x20, 0x20, 0x20, 0x11, 0x20],
            "4 On, 5 Off; 1-3 (Last, unknown) left"
        );
    }

    #[test]
    fn the_saved_log_comes_back_ahead_of_new_entries() {
        let (_e, s, _sim) = desk(cfg());
        let _ = s.take_unsaved();
        s.log("system", None, "new".into(), None);
        let old = LogEntry {
            t: 1,
            kind: "switch".into(),
            outlet: Some(4),
            msg: "old".into(),
            by: Some("alice".into()),
        };
        s.restore_log(vec![old.clone()]);
        let l = s.log_since(0);
        assert_eq!(
            (&l[0], l.last().map(|e| e.msg.as_str())),
            (&old, Some("new"))
        );
        // Only what was logged here goes to the flash; the restored entries are there already.
        let u = s.take_unsaved();
        assert_eq!(
            u.iter().map(|e| e.msg.as_str()).collect::<Vec<_>>(),
            ["new"]
        );
        assert!(s.take_unsaved().is_empty());
        assert!(s.logged_recently(5, "switch", "old", Some("alice")));
        assert!(!s.logged_recently(1, "switch", "old", Some("alice")));
    }

    #[test]
    fn a_critical_outlet_is_only_cycled() {
        let mut c = cfg();
        c.outlets[2].critical = true; // outlet 3: on in the desk simulation
        c.outlets[2].name = "Network".into();
        let (mut e, s, sim) = desk(c);
        assert!(s.snapshot().outlets[2].critical);
        let off = |outlets: Vec<u8>| Command::Switch {
            outlets,
            on: false,
            by: "test".into(),
        };
        assert_eq!(
            s.send(off(vec![3])),
            Err(Refused::Critical(
                "outlet 3 (Network) is critical: only cycled, never switched off".into()
            ))
        );
        // With others: they go off, it stays on.
        assert_eq!(s.send(off(vec![2, 3])), Ok(vec![3]));
        e.step(Duration::from_millis(10));
        assert_eq!([1, 2].map(|k| sim.control(0x20, k)), [0x20, 0x11]);
        let log: Vec<String> = s.log_since(0).into_iter().map(|l| l.msg).collect();
        assert!(
            log.iter()
                .any(|m| m.starts_with("off refused: outlet 3 (Network)")),
            "{log:?}"
        );
        assert!(
            log.iter()
                .any(|m| m == "outlet 3 (Network) left on: critical"),
            "{log:?}"
        );
        // Cycled: off, then on again by itself.
        s.send(Command::Cycle {
            outlets: vec![3],
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(10));
        assert_eq!(sim.control(0x20, 2), 0x20);
        e.step(Duration::from_millis(1300));
        assert_eq!(sim.control(0x20, 2), 0x11);
    }

    #[test]
    fn an_off_sent_before_an_outlet_became_critical_leaves_it_on() {
        let (mut e, s, sim) = desk(cfg());
        s.send(Command::Switch {
            outlets: vec![3],
            on: false,
            by: "test".into(),
        })
        .unwrap();
        s.config.write().unwrap().outlets[2].critical = true;
        e.step(Duration::from_millis(10));
        assert_eq!(sim.control(0x20, 2), 0x11);
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.msg == "outlet 3 left on: critical")
        );
    }

    #[test]
    fn a_critical_outlet_comes_on_at_power_up() {
        let mut c = cfg();
        c.startup_default = Startup::Off;
        c.outlets[2].critical = true;
        let sim = SimBus::desk();
        sim.power_loss(0x20);
        let (mut e, _s) = Engine::new(Box::new(sim.clone()), Model::Px8x1, c, Persist::default());
        e.poll();
        e.step(Duration::from_millis(200));
        assert_eq!(
            [0, 1, 2, 3].map(|k| sim.control(0x20, k)),
            [0x20, 0x20, 0x11, 0x20],
            "the default (off) for all but 3"
        );
    }

    #[test]
    fn switching_one_outlet_waits_for_the_dwell_and_the_last_command_wins() {
        let (mut e, s, sim) = desk(cfg());
        let sw = |on| Command::Switch {
            outlets: vec![5],
            on,
            by: "test".into(),
        };
        s.send(sw(true)).unwrap();
        s.send(sw(false)).unwrap();
        s.send(sw(true)).unwrap();
        s.send(sw(false)).unwrap();
        e.step(Duration::from_millis(100));
        assert_eq!(sim.control(0x20, 4), 0x11, "on, then the rest waits");
        assert_eq!(s.snapshot().outlets[4].pending.as_deref(), Some("queued"));
        e.step(MIN_DWELL);
        assert_eq!(sim.control(0x20, 4), 0x20, "the last command, once");
        let log = s.log_since(0);
        assert_eq!(log.iter().filter(|l| l.kind == "switch").count(), 2);
        assert_eq!(s.snapshot().outlets[4].pending, None);
    }

    #[test]
    fn a_board_that_stops_answering_keeps_its_saved_states() {
        let (mut e, s, sim) = desk_with_4_on(cfg());
        let first = s.persist().merged_over(&Persist::default());
        assert!(first.known && first.last_on[3]);
        sim.set_offline(0x20, true);
        e.poll();
        let st = s.snapshot();
        assert_eq!(st.outlets[3].current_a, 0.0, "no frozen readings");
        let now = s.persist();
        assert!(!now.known_outlets[3]);
        let merged = now.merged_over(&first);
        assert!(merged.known && merged.last_on[3], "kept from the last save");
    }

    #[test]
    fn long_log_messages_are_cut() {
        let (_, s, _) = desk(cfg());
        s.log("mqtt", None, "é".repeat(1000), Some("x".repeat(500)));
        let l = s.log_since(0).pop().unwrap();
        assert!(l.msg.len() <= LOG_MSG_MAX + 3 && l.msg.ends_with('…'));
        assert_eq!(l.by.unwrap().len(), 64);
    }

    #[test]
    fn current_alarms_with_hysteresis() {
        let mut c = cfg();
        c.outlets[0].current_warn_a = Some(0.25);
        c.outlets[0].current_crit_a = Some(0.5);
        let (_, s, _) = desk(c);
        assert_eq!(s.snapshot().outlets[0].alarm, Alarm::Warning);
        assert_eq!(
            alarm_for(0.2, Alarm::Warning, s.config.read().unwrap().outlet(1), 0.1),
            Alarm::Warning,
            "within hysteresis"
        );
        assert_eq!(
            alarm_for(0.1, Alarm::Warning, s.config.read().unwrap().outlet(1), 0.1),
            Alarm::None
        );
    }

    fn identify(outlets: Vec<u8>, seconds: u32) -> Command {
        Command::Identify {
            outlets,
            seconds,
            by: "test".into(),
        }
    }

    #[test]
    fn identify_blinks_the_led_and_switches_nothing() {
        let (mut e, s, sim) = desk(cfg());
        let relays = |sim: &SimBus| [0u8, 1, 2, 3, 4].map(|k| sim.control(0x20, k) & 1);
        let before = relays(&sim);
        // Outlet 1 is on, outlet 5 off.
        s.send(identify(vec![1, 5], 60)).unwrap();
        e.step(Duration::from_millis(300));
        assert_eq!((sim.control(0x20, 0), sim.control(0x20, 4)), (0x51, 0x60));
        assert_eq!(relays(&sim), before, "no relay touched");
        let st = s.snapshot();
        assert!(st.outlets[0].blinking && st.outlets[4].blinking && !st.outlets[1].blinking);
        let until = st.outlets[0].identify_until.unwrap();
        assert!((unix_now() + 59..=unix_now() + 60).contains(&until));
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.msg == "outlets 1, 5: identify, the LED blinking for 60 s")
        );
        // Polls keep it, and write nothing more.
        let w = sim.stats().writes;
        e.poll();
        e.poll();
        assert_eq!(sim.stats().writes, w);
        // Stopped.
        s.send(identify(vec![5, 1], 0)).unwrap();
        e.step(Duration::from_millis(300));
        assert_eq!((sim.control(0x20, 0), sim.control(0x20, 4)), (0x11, 0x20));
        assert_eq!(relays(&sim), before);
        assert_eq!(s.snapshot().outlets[0].identify_until, None);
        assert!(
            s.log_since(0)
                .iter()
                .any(|l| l.msg == "outlets 1, 5: identify stopped")
        );
    }

    #[test]
    fn identify_ends_by_itself_and_survives_switching() {
        let (mut e, s, sim) = desk(cfg());
        s.send(identify(vec![6], 2)).unwrap();
        e.step(Duration::from_millis(100));
        assert_eq!(sim.control(0x21, 0), 0x60);
        // Switched on and off while it blinks: stock's bytes, still blinking.
        s.send(Command::Switch {
            outlets: vec![6],
            on: true,
            by: "test".into(),
        })
        .unwrap();
        e.step(Duration::from_millis(100));
        assert_eq!(sim.control(0x21, 0), 0x51);
        std::thread::sleep(Duration::from_millis(2100));
        e.poll();
        assert_eq!(sim.control(0x21, 0), 0x11, "ended: on, not blinking");
        assert_eq!(s.snapshot().outlets[5].identify_until, None);
        assert!(!s.snapshot().outlets[5].blinking);
    }

    #[test]
    fn a_current_alarm_blinks_the_led_as_stock_does() {
        let mut c = cfg();
        c.outlets[0].current_warn_a = Some(0.25);
        let (mut e, s, sim) = desk(c);
        assert_eq!(s.snapshot().outlets[0].alarm, Alarm::Warning);
        assert_eq!(sim.control(0x20, 0), 0x51, "on, blinking");
        assert!(s.snapshot().outlets[0].blinking);
        // The threshold raised: the alarm ends, and so does the blink.
        s.config.write().unwrap().outlets[0].current_warn_a = Some(1.0);
        e.poll();
        e.poll();
        assert_eq!(s.snapshot().outlets[0].alarm, Alarm::None);
        assert_eq!(sim.control(0x20, 0), 0x11);
    }

    #[test]
    fn no_blink_is_written_while_switching_is_off() {
        let sim = SimBus::new(Model::Px10x2, &[], &[]);
        let (mut e, s) = Engine::new(
            Box::new(sim.clone()),
            Model::Px8x1,
            cfg(),
            Persist::default(),
        );
        e.poll();
        assert!(s.refused().is_some());
        assert!(matches!(
            s.send(identify(vec![1], 30)),
            Err(Refused::Off(_))
        ));
        e.poll();
        assert_eq!(sim.stats().writes, 0);
    }
}
