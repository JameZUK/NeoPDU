//! The front panel: the 7-segment displays and the two buttons. The behaviour is stock's.
//!
//! - **Displays:** two SAA1064 LED drivers on I2C bus 0, written through i2c-dev: 0x38 is the
//!   2-digit "channel" display, 0x39 the 3-digit "value" display. The chips multiplex by themselves,
//!   so they're written only when the text changes, and once a minute anyway (a chip that lost power
//!   or took a glitch comes back).
//! - **Buttons:** the kernel's gpio-keys-polled device "keys" (KEY_UP, KEY_DOWN), read from evdev.
//! - **What's shown** comes from [`Menu`], which is pure (no I/O) and tested on the host.
//!
//! The panel never stops pxd: a display that doesn't answer is logged once and retried, and without
//! the buttons the display still shows the default view.
use crate::engine::Shared;
use crate::model::State;
use px_panel::{Expander, saa1064};
use std::io::{self, Read};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// What the two displays show: up to 2 characters on the channel display and 3 on the value
/// display, plus decimal points (`saa1064::encode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub channel: String,
    pub value: String,
}

impl Frame {
    pub fn new(channel: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            channel: channel.into(),
            value: value.into(),
        }
    }
}

/// A button change, as the panel loop sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Up,
    Down,
}

/// Where frames go: the SAA1064s on the PDU, nowhere in the simulator.
pub trait Display: Send {
    fn show(&mut self, f: &Frame) -> io::Result<()>;
}

/// The two SAA1064s, opened at the first write (and again after an error). Each write sets the
/// control register first (stock's 0x17: dynamic mode, all digits on, 3 mA), so a chip that reset
/// comes back at the next write.
#[derive(Default)]
pub struct Saa1064 {
    devs: Option<(Expander, Expander)>,
}

impl Display for Saa1064 {
    fn show(&mut self, f: &Frame) -> io::Result<()> {
        // Kept open only while writes succeed: the next write after an error opens them again.
        let (mut channel, mut value) = match self.devs.take() {
            Some(d) => d,
            None => (
                Expander::open(0, saa1064::CHANNEL)?,
                Expander::open(0, saa1064::VALUE)?,
            ),
        };
        for (dev, text, digits) in [
            (&mut channel, f.channel.as_str(), 2),
            (&mut value, f.value.as_str(), 3),
        ] {
            dev.write_reg(0, saa1064::CONTROL)?;
            for (reg, byte) in saa1064::registers(text, digits) {
                dev.write_reg(reg, byte)?;
            }
        }
        self.devs = Some((channel, value));
        Ok(())
    }
}

/// No display (the simulator): the frames still reach the API through `Shared::set_display`.
pub struct NoDisplay;

impl Display for NoDisplay {
    fn show(&mut self, _: &Frame) -> io::Result<()> {
        Ok(())
    }
}

/// The evdev node of the input device named `name` ("keys": gpio-keys-polled).
pub(crate) fn input_device(name: &str) -> Option<std::path::PathBuf> {
    std::fs::read_dir("/sys/class/input")
        .ok()?
        .flatten()
        .find(|e| {
            e.file_name().to_string_lossy().starts_with("event")
                && std::fs::read_to_string(e.path().join("device/name"))
                    .is_ok_and(|n| n.trim() == name)
        })
        .map(|e| std::path::Path::new("/dev/input").join(e.file_name()))
}

/// Reads the buttons into `tx` until the device goes away: (button, pressed, when).
fn read_keys(tx: mpsc::Sender<(Button, bool, Instant)>) -> io::Result<()> {
    let path = input_device("keys")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no input device \"keys\""))?;
    let mut f = std::fs::File::open(&path)?;
    let mut b = [0u8; 16];
    loop {
        f.read_exact(&mut b)?;
        let Some(k) = px_panel::parse_event(&b) else {
            continue;
        };
        let button = match k.code {
            103 => Button::Up,
            108 => Button::Down,
            _ => continue,
        };
        // 1 = pressed, 0 = released; the device has no autorepeat (2).
        if (k.value == 0 || k.value == 1)
            && tx.send((button, k.value == 1, Instant::now())).is_err()
        {
            return Ok(());
        }
    }
}

/// How often the loop wakes without a button event (to follow the readings and the timeouts).
const TICK: Duration = Duration::from_millis(100);
/// A frame is written again after this long even if unchanged.
const REWRITE: Duration = Duration::from_secs(60);
/// A display that failed is tried again after this long.
const RETRY: Duration = Duration::from_secs(10);

/// The panel thread. `buttons`: read the "keys" device (false in the simulator).
pub fn run(shared: Arc<Shared>, mut display: Box<dyn Display>, buttons: bool, firmware: &str) {
    let board_of = shared.board_of();
    let (tx, rx) = mpsc::channel();
    if buttons {
        let s = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("panel-keys".into())
            .spawn(move || {
                if let Err(e) = read_keys(tx) {
                    s.log("error", None, format!("front-panel buttons: {e}"), None);
                }
            });
        if let Err(e) = spawned {
            shared.log("error", None, format!("front-panel buttons: {e}"), None);
        }
    } else {
        drop(tx);
    }
    let mut menu = Menu::new(firmware, board_of, Instant::now());
    let mut shown: Option<(Frame, Instant)> = None;
    let mut failing: Option<Instant> = None;
    loop {
        match rx.recv_timeout(TICK) {
            Ok((b, pressed, at)) => menu.button(b, pressed, at),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // No buttons: just follow the readings.
            Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(TICK),
        }
        let now = Instant::now();
        let frame = {
            let s = shared.state.read().unwrap_or_else(|e| e.into_inner());
            menu.frame(&s, now)
        };
        let due = match &shown {
            Some((f, at)) => *f != frame || now.duration_since(*at) >= REWRITE,
            None => true,
        };
        if !due || failing.is_some_and(|t| now.duration_since(t) < RETRY) {
            continue;
        }
        match display.show(&frame) {
            Ok(()) => {
                if failing.take().is_some() {
                    shared.log("system", None, "front display answering again".into(), None);
                }
                shared.set_display(&frame.channel, &frame.value);
                shown = Some((frame, now));
            }
            Err(e) => {
                if failing.is_none() {
                    shared.log("error", None, format!("front display: {e}"), None);
                }
                failing = Some(now);
            }
        }
    }
}

/// How long the startup screen (version, "pdu") stays: about one of stock's scan passes.
const STARTUP: Duration = Duration::from_secs(3);
/// A button view goes back to the line total this long after the last button action (stock: 5 s).
const TIMEOUT: Duration = Duration::from_secs(5);

/// What the value display shows for an outlet; both buttons together step through them in this
/// order (stock: current, voltage, power, current, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quantity {
    Current,
    Voltage,
    Power,
}

/// Stock's front-panel menu for the 8x1, without I/O.
///
/// Items are the outlets (channel "01".."08") and the line ("L1", the sum of the outlet
/// currents). Idle, it shows the line. A single button acts when released: up and down step through
/// the items, wrapping. Both buttons together (when the second goes down) step the quantity; their
/// releases do nothing. Any button change holds the view; 5 s after the last action it goes back
/// to the line, with the quantity back to current.
pub struct Menu {
    version: String,
    board_of: Vec<usize>,
    started: Instant,
    /// 0..n are the outlets, n the line.
    sel: usize,
    qty: Quantity,
    /// A button view is up (the idle view is held).
    held_view: bool,
    timeout: Option<Instant>,
    /// Buttons down now (up, down), and whose release is swallowed after both were pressed.
    down: [bool; 2],
    swallow: [bool; 2],
}

impl Menu {
    /// `firmware` is pxd's version ("0.1.0" shows as "0.1"); `board_of` gives each outlet's relay
    /// board (an index into `State::psocs`).
    pub fn new(firmware: &str, board_of: Vec<usize>, now: Instant) -> Self {
        let mut v = firmware.split('.');
        let version = format!("{}.{}", v.next().unwrap_or("0"), v.next().unwrap_or("0"));
        Self {
            version,
            board_of,
            started: now,
            // Stock starts on outlet 1 until the first idle refresh moves it to the line.
            sel: 0,
            qty: Quantity::Current,
            held_view: false,
            timeout: None,
            down: [false; 2],
            swallow: [false; 2],
        }
    }

    fn items(&self) -> usize {
        self.board_of.len() + 1
    }

    pub fn button(&mut self, b: Button, pressed: bool, now: Instant) {
        let i = match b {
            Button::Up => 0,
            Button::Down => 1,
        };
        if self.down[i] == pressed {
            return;
        }
        self.down[i] = pressed;
        self.held_view = true;
        if pressed {
            if self.down == [true, true] {
                self.qty = match self.qty {
                    Quantity::Current => Quantity::Voltage,
                    Quantity::Voltage => Quantity::Power,
                    Quantity::Power => Quantity::Current,
                };
                self.swallow = [true, true];
                self.timeout = Some(now + TIMEOUT);
            }
            return;
        }
        if std::mem::take(&mut self.swallow[i]) {
            self.timeout = Some(now + TIMEOUT);
            return;
        }
        let n = self.items();
        self.sel = if i == 0 {
            (self.sel + 1) % n
        } else {
            (self.sel + n - 1) % n
        };
        if self.sel == n - 1 {
            self.qty = Quantity::Current;
        }
        self.timeout = Some(now + TIMEOUT);
    }

    /// What to show now.
    pub fn frame(&mut self, s: &State, now: Instant) -> Frame {
        if self.timeout.is_some_and(|t| now >= t) {
            self.timeout = None;
            self.qty = Quantity::Current;
            self.held_view = false;
        }
        if !self.held_view {
            if now.duration_since(self.started) < STARTUP {
                return Frame::new(self.version.as_str(), "pdu");
            }
            self.sel = self.items() - 1;
        }
        match (self.sel < self.board_of.len()).then_some(self.sel) {
            Some(i) => Frame::new(format!("{:02}", i + 1), self.outlet_value(s, i)),
            // Stock truncates the line current (and shows 00.0 without a reading).
            None => Frame::new("L1", digits((s.inlet.current_a * 10.0).max(0.0) as u32, 2)),
        }
    }

    fn outlet_value(&self, s: &State, i: usize) -> String {
        let board = self.board_of[i];
        if !s.psocs.get(board).is_some_and(|p| p.ok) {
            return "---".into();
        }
        let Some(o) = s.outlets.get(i) else {
            return "---".into();
        };
        if s.board_without_supply(&self.board_of, board) {
            return "CbE".into();
        }
        // Stock rounds half up: amps in tenths, volts, kilowatts in hundredths (10 W).
        let (x, point) = match self.qty {
            Quantity::Current => (o.current_a * 10.0, 2),
            Quantity::Voltage => (o.voltage_v, 0),
            Quantity::Power => (o.power_w / 10.0, 1),
        };
        digits((x + 0.5).floor().max(0.0) as u32, point)
    }
}

/// Three digits with leading zeros (stock never suppresses them), with a decimal point after digit
/// `point` (1 = "X.YZ", 2 = "XY.Z", 0 = none). Values over 999 show as 999.
fn digits(v: u32, point: usize) -> String {
    let mut t = format!("{:03}", v.min(999));
    if point > 0 {
        t.insert(point, '.');
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{InletState, OutletState, PsocState};

    /// 8 outlets: 1-5 on board 0, 6-8 on board 1, all boards answering at 230 V.
    fn state() -> State {
        State {
            model: "8x1".into(),
            outlets: (1..=8)
                .map(|n| OutletState {
                    n,
                    voltage_v: 229.6,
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

    fn menu(t0: Instant) -> Menu {
        Menu::new("0.1.0", vec![0, 0, 0, 0, 0, 1, 1, 1], t0)
    }

    fn press(m: &mut Menu, b: Button, at: Instant) {
        m.button(b, true, at);
        m.button(b, false, at + Duration::from_millis(120));
    }

    fn f(c: &str, v: &str) -> Frame {
        Frame::new(c, v)
    }

    #[test]
    fn startup_then_the_line_total_truncated() {
        let t0 = Instant::now();
        let mut s = state();
        let mut m = menu(t0);
        assert_eq!(m.frame(&s, t0), f("0.1", "pdu"));
        s.inlet.current_a = 1.29;
        assert_eq!(m.frame(&s, t0 + STARTUP), f("L1", "01.2"));
        s.inlet.current_a = 15.97;
        assert_eq!(m.frame(&s, t0 + STARTUP), f("L1", "15.9"));
    }

    #[test]
    fn stepping_wraps_and_times_out_to_the_line() {
        let t0 = Instant::now();
        let mut s = state();
        s.outlets[0].current_a = 0.29;
        s.outlets[7].current_a = 1.25;
        let mut m = menu(t0);
        let t = t0 + STARTUP;
        m.frame(&s, t);
        // From the line, up is outlet 1 and down outlet 8 (acting on release).
        m.button(Button::Up, true, t);
        assert_eq!(m.frame(&s, t), f("L1", "00.0"));
        m.button(Button::Up, false, t);
        assert_eq!(m.frame(&s, t), f("01", "00.3"));
        press(&mut m, Button::Down, t);
        press(&mut m, Button::Down, t);
        assert_eq!(m.frame(&s, t), f("08", "01.3"));
        press(&mut m, Button::Up, t);
        assert_eq!(m.frame(&s, t), f("L1", "00.0"));
        press(&mut m, Button::Up, t);
        assert_eq!(m.frame(&s, t), f("01", "00.3"));
        // 5 s after the last action: back to the line.
        let last = t + Duration::from_millis(120);
        assert_eq!(
            m.frame(&s, last + TIMEOUT - Duration::from_millis(1)),
            f("01", "00.3")
        );
        assert_eq!(m.frame(&s, last + TIMEOUT), f("L1", "00.0"));
        // And down from there is outlet 8 again.
        press(&mut m, Button::Down, last + TIMEOUT);
        assert_eq!(m.frame(&s, last + TIMEOUT), f("08", "01.3"));
    }

    #[test]
    fn both_buttons_step_the_quantity_and_their_releases_do_nothing() {
        let t0 = Instant::now();
        let mut s = state();
        s.outlets[1].current_a = 0.6;
        s.outlets[1].power_w = 128.0;
        s.inlet.current_a = 0.6;
        let mut m = menu(t0);
        let t = t0 + STARTUP;
        m.frame(&s, t);
        press(&mut m, Button::Up, t);
        press(&mut m, Button::Up, t);
        assert_eq!(m.frame(&s, t), f("02", "00.6"));
        let both = |m: &mut Menu| {
            m.button(Button::Down, true, t);
            m.button(Button::Up, true, t);
            m.button(Button::Up, false, t);
            m.button(Button::Down, false, t);
        };
        both(&mut m);
        assert_eq!(m.frame(&s, t), f("02", "230"));
        both(&mut m);
        assert_eq!(m.frame(&s, t), f("02", "0.13"));
        // The quantity carries over to the next outlet...
        press(&mut m, Button::Up, t);
        assert_eq!(m.frame(&s, t), f("03", "0.00"));
        both(&mut m);
        assert_eq!(m.frame(&s, t), f("03", "00.0"));
        // ...but the line resets it, and so does the timeout.
        both(&mut m);
        for _ in 0..6 {
            press(&mut m, Button::Up, t);
        }
        assert_eq!(m.frame(&s, t), f("L1", "00.6"));
        press(&mut m, Button::Up, t);
        assert_eq!(m.frame(&s, t), f("01", "00.0"));
        both(&mut m);
        assert_eq!(m.frame(&s, t + TIMEOUT * 2), f("L1", "00.6"));
        press(&mut m, Button::Up, t + TIMEOUT * 2);
        assert_eq!(m.frame(&s, t + TIMEOUT * 2), f("01", "00.0"));
    }

    #[test]
    fn a_silent_board_and_a_tripped_one() {
        let t0 = Instant::now();
        let mut s = state();
        let mut m = menu(t0);
        let t = t0 + STARTUP;
        m.frame(&s, t);
        for _ in 0..6 {
            press(&mut m, Button::Up, t);
        }
        assert_eq!(m.frame(&s, t), f("06", "00.0"));
        s.psocs[1].ok = false;
        assert_eq!(m.frame(&s, t), f("06", "---"));
        s.psocs[1].ok = true;
        s.psocs[1].voltage_v = 0.0;
        assert_eq!(m.frame(&s, t), f("06", "CbE"));
        // Current on one of its outlets: the board has power after all.
        s.outlets[7].current_a = 0.2;
        assert_eq!(m.frame(&s, t), f("06", "00.0"));
    }

    #[test]
    fn digits_like_stock() {
        assert_eq!(digits(3, 2), "00.3");
        assert_eq!(digits(230, 0), "230");
        assert_eq!(digits(13, 1), "0.13");
        assert_eq!(digits(4000, 2), "99.9");
    }
}
