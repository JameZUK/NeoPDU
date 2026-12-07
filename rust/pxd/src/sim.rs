//! An in-process simulation of the relay boards, for developing pxd, the API and the UI on the host.
//! Register blocks follow the sw-PSoC map (`px_relay::regs`); relays respond to control
//! writes; loads draw current only while their relay is on (as the PSoC reports it: zero when off).
use crate::bus::{Bus, BusError, BusStats};
use px_relay::regs::{self, Image, bits};
use px_relay::topo::Model;

/// A simulated load: RMS current (mA) and power factor (×1000) while its outlet is on.
#[derive(Clone, Copy, Debug, Default)]
pub struct Load {
    pub milliamps: u32,
    pub pf_milli: u32,
}

struct Psoc {
    addr: u8,
    outlets: u8,
    image: [u8; regs::BLOCK_LEN as usize],
    loads: [Load; 5],
}

pub struct Inner {
    psocs: Vec<Psoc>,
    stats: BusStats,
    rng: u64,
    /// Probability (0..1) that an exchange gets no reply (and a write isn't applied).
    pub drop_rate: f64,
    /// Tests: boards that ignore the host clearing their reset flag.
    pub sticky_flag: Vec<u8>,
    /// Tests: boards that don't answer at all.
    pub offline: Vec<u8>,
    /// Tests: this many block reads fail (writes still land).
    pub fail_reads: u32,
}

/// The simulated bus. Clones share the boards, so a test (or a dev endpoint) can keep a handle
/// while the engine owns the bus.
#[derive(Clone)]
pub struct SimBus(pub std::sync::Arc<std::sync::Mutex<Inner>>);

impl SimBus {
    /// The boards of `model`, with `on[n]` the initial relay state and `loads[n]` the load of
    /// outlet n+1 (missing entries: off, no load).
    pub fn new(model: Model, on: &[bool], loads: &[Load]) -> Self {
        let mut psocs = Vec::new();
        let mut n = 0usize;
        for (i, c) in model.controllers().iter().enumerate() {
            let mut image = [0u8; regs::BLOCK_LEN as usize];
            image[usize::from(regs::HW_VERSION)] = 0x42;
            image[usize::from(regs::FW_VERSION)] = 0x3e;
            image[usize::from(regs::CONTROL)] = if i == 0 { 0x30 } else { 0x10 };
            image[usize::from(regs::BOARD_VOLTAGE)] = 244;
            image[usize::from(regs::BOARD_TEMPERATURE)] = 28;
            image[usize::from(regs::LINE_FREQUENCY)] = 50;
            image[0x1a..0x1f].copy_from_slice(&[0x00, 0xca, 0xc3, 0x30, 0x18]);
            image[0x24] = 0x02;
            let mut l = [Load::default(); 5];
            for k in 0..5u8 {
                if k < c.outlets {
                    let is_on = on.get(n).copied().unwrap_or(false);
                    image[usize::from(regs::outlet_control(k))] = if is_on { 0x11 } else { 0x20 };
                    l[usize::from(k)] = loads.get(n).copied().unwrap_or_default();
                    n += 1;
                } else {
                    image[usize::from(regs::outlet_control(k))] = 0x30;
                }
            }
            psocs.push(Psoc {
                addr: c.addr,
                outlets: c.outlets,
                image,
                loads: l,
            });
        }
        Self(std::sync::Arc::new(std::sync::Mutex::new(Inner {
            psocs,
            stats: BusStats::default(),
            rng: 0x9e37_79b9_7f4a_7c15,
            drop_rate: 0.0,
            sticky_flag: Vec::new(),
            offline: Vec::new(),
            fail_reads: 0,
        })))
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_drop_rate(&self, p: f64) {
        self.inner().drop_rate = p;
    }

    /// Tests: `addr` ignores clears of its reset flag.
    pub fn set_sticky_flag(&self, addr: u8) {
        self.inner().sticky_flag.push(addr);
    }

    /// Tests: `addr` stops (or starts again) answering.
    pub fn set_offline(&self, addr: u8, off: bool) {
        let mut g = self.inner();
        g.offline.retain(|&a| a != addr);
        if off {
            g.offline.push(addr);
        }
    }

    /// Tests: the next `n` block reads fail; writes still land.
    pub fn fail_reads(&self, n: u32) {
        self.inner().fail_reads = n;
    }

    /// A brown-out of one board: relays drop to off, the reset flag reads 1 (reg 2 bits for the
    /// recovery check clear), as the stock driver's recovery expects.
    pub fn power_loss(&self, addr: u8) {
        let mut g = self.inner();
        if let Some(p) = g.psocs.iter_mut().find(|p| p.addr == addr) {
            for k in 0..p.outlets {
                p.image[usize::from(regs::outlet_control(k))] = 0x20;
            }
            p.image[usize::from(regs::RESET_FLAG)] = 1;
            p.image[usize::from(regs::CONTROL)] &= !regs::CONTROL_RESET_CHECK_MASK;
        }
    }

    /// The raw control byte of outlet `local` on `addr` (tests).
    pub fn control(&self, addr: u8, local: u8) -> u8 {
        let g = self.inner();
        g.psocs
            .iter()
            .find(|p| p.addr == addr)
            .map_or(0, |p| p.image[usize::from(regs::outlet_control(local))])
    }

    pub fn reg(&self, addr: u8, reg: u8) -> u8 {
        let g = self.inner();
        g.psocs
            .iter()
            .find(|p| p.addr == addr)
            .map_or(0, |p| p.image[usize::from(reg)])
    }

    /// The desk unit as found on 2026-12-06 (outlets 1-3 on with their measured loads), plus some
    /// loads on the off outlets so switching them shows something.
    pub fn desk() -> Self {
        let l = |ma, pf| Load {
            milliamps: ma,
            pf_milli: pf,
        };
        Self::new(
            Model::Px8x1,
            &[true, true, true, false, false, false, false, false],
            &[
                l(282, 235),
                l(153, 141),
                l(161, 635),
                l(450, 990),
                l(0, 0),
                l(1200, 650),
                l(80, 450),
                l(0, 0),
            ],
        )
    }
}

impl Inner {
    fn rand(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 11) as f64 / (1u64 << 53) as f64
    }

    fn dropped(&mut self) -> bool {
        let d = self.drop_rate > 0.0 && self.rand() < self.drop_rate;
        if d {
            self.stats.no_reply += 1;
        }
        d
    }
}

/// The raw current byte whose stock conversion is closest to `ma` (0 = no reading).
fn current_raw(ma: u32) -> u8 {
    if ma < 100 {
        return 0;
    }
    (1..=255u8)
        .min_by_key(|&r| regs::current_milliamps(r).abs_diff(ma))
        .unwrap_or(0)
}

impl Bus for SimBus {
    fn read_block(&mut self, addr: u8) -> Result<Image, BusError> {
        self.inner().read_block(addr)
    }

    fn write_reg(&mut self, addr: u8, reg: u8, value: u8) -> Result<bool, BusError> {
        self.inner().write_reg(addr, reg, value)
    }

    fn stats(&self) -> BusStats {
        self.inner().stats
    }
}

impl Inner {
    fn read_block(&mut self, addr: u8) -> Result<Image, BusError> {
        // No board there: no reply (and the random sequence the tests rely on isn't touched).
        if self.offline.contains(&addr) || !self.psocs.iter().any(|p| p.addr == addr) {
            return Err(BusError::NoReply(addr));
        }
        if self.fail_reads > 0 {
            self.fail_reads -= 1;
            return Err(BusError::NoReply(addr));
        }
        for _ in 0..px_relay::cmd::ATTEMPTS {
            self.stats.exchanges += 1;
            if self.dropped() {
                continue;
            }
            let jitter = 1.0 + (self.rand() - 0.5) * 0.04;
            let vj = (self.rand() * 3.0) as u8;
            let p = self
                .psocs
                .iter_mut()
                .find(|p| p.addr == addr)
                .ok_or(BusError::NoReply(addr))?;
            let v = 243 + vj;
            p.image[usize::from(regs::BOARD_VOLTAGE)] = v;
            for k in 0..p.outlets {
                let on = p.image[usize::from(regs::outlet_control(k))] & bits::RELAY != 0;
                let load = p.loads[usize::from(k)];
                let (cur, pf) = if on && load.milliamps > 0 {
                    (
                        current_raw((f64::from(load.milliamps) * jitter) as u32),
                        (load.pf_milli * 100 / 392) as u8,
                    )
                } else {
                    (0, 0)
                };
                p.image[usize::from(regs::outlet_current(k))] = cur;
                p.image[usize::from(regs::outlet_power_factor(k))] = pf;
                p.image[usize::from(regs::outlet_voltage(k))] = v;
            }
            return Image::from_block(&p.image).ok_or(BusError::NoReply(addr));
        }
        Err(BusError::NoReply(addr))
    }

    fn write_reg(&mut self, addr: u8, reg: u8, value: u8) -> Result<bool, BusError> {
        self.stats.exchanges += 1;
        self.stats.writes += 1;
        if self.offline.contains(&addr) {
            return Err(BusError::NoReply(addr));
        }
        if self.dropped() {
            self.stats.writes_unacked += 1;
            return Ok(false);
        }
        let p = self
            .psocs
            .iter_mut()
            .find(|p| p.addr == addr)
            .ok_or(BusError::NoReply(addr))?;
        if usize::from(reg) < p.image.len()
            && !(reg == regs::RESET_FLAG && self.sticky_flag.contains(&addr))
        {
            p.image[usize::from(reg)] = value;
        }
        // The PSoC clears the reset flag when the host writes 0 to it (a protected write).
        Ok(true)
    }
}
