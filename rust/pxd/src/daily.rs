//! A year of daily totals: `daily.ring` in the data directory, for the inlet and each outlet.
//!
//! The 15-minute history (`history.rs`) keeps 30 days. When a local day closes (the PDU's timezone, `tz.rs`),
//! its totals are worked out from that history and kept here for a year: 366 slots, one per local day, each
//! the day's local midnight (Unix seconds), a check (FNV-1a), and per series the energy (Wh, f32), the
//! 15-minute buckets with data (u16: 96 for a full day, 92 or 100 on a daylight saving change day) and the
//! peak power (W, u16, saturating). The header (one slot long) holds the magic, the number of series, the
//! slot's size and the number of slots.
//!
//! A closed day is written to its slot alone (seek and write, then sync): one small flash write a day, never
//! the whole file. At start, any closed day the 15-minute history has that the file doesn't is written too,
//! so a new file gets the last 30 days at once. A slot whose check fails is skipped. A stored day keeps the
//! boundaries of the timezone it closed in; the last 30 days are always worked out from the 15-minute history
//! (`stats.rs`), so a timezone change shows there at once. A file for another number of series (another
//! model) is started again, as the history is. Backups leave it out: it's a measurement of this PDU.
use crate::history::{History, Point, QUARTER};
use crate::tz::Tz;

/// The slots: a year, a leap year's too.
pub const DAYS: usize = 366;
const MAGIC: &[u8; 4] = b"PXY1";
/// A slot's local midnight and check.
const SLOT_HEAD: usize = 8;
/// A series' energy (f32), buckets (u16) and peak (u16).
const SERIES_BYTES: usize = 8;
/// How long after local midnight a day is closed: its last bucket (23:45-24:00) closes with the first
/// reading after midnight; a minute's margin.
const CLOSE_AFTER: i64 = 60;

/// One series' day.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Total {
    pub wh: f32,
    /// 15-minute buckets with data.
    pub quarters: u16,
    /// The highest power seen (W).
    pub peak_w: u16,
}

/// One local day: its midnight (Unix seconds) and each series' totals (0 = the inlet, n = outlet n).
#[derive(Debug, Clone, PartialEq)]
pub struct Slot {
    pub midnight: u32,
    pub totals: Vec<Total>,
}

#[derive(Debug, Clone)]
pub struct Daily {
    series: usize,
    slots: Vec<Option<Slot>>,
    /// Slots to write: (offset in the file, bytes).
    pending: Vec<(u64, Vec<u8>)>,
    /// The last local day looked at, so each is closed once.
    done_through: Option<i64>,
}

impl Daily {
    pub fn new(series: usize) -> Self {
        Self {
            series,
            slots: vec![None; DAYS],
            pending: Vec::new(),
            done_through: None,
        }
    }

    /// A slot's size (and the header's): a power of two, at least 64 bytes.
    pub fn slot_len(&self) -> usize {
        (SLOT_HEAD + self.series * SERIES_BYTES)
            .next_power_of_two()
            .max(64)
    }

    fn index(day: i64) -> usize {
        day.rem_euclid(DAYS as i64) as usize
    }

    fn offset(&self, index: usize) -> u64 {
        (self.slot_len() * (1 + index)) as u64
    }

    fn encode(&self, s: &Slot) -> Vec<u8> {
        let used = SLOT_HEAD + self.series * SERIES_BYTES;
        let mut v = vec![0; self.slot_len()];
        v[..4].copy_from_slice(&s.midnight.to_le_bytes());
        for (k, t) in s.totals.iter().take(self.series).enumerate() {
            let at = SLOT_HEAD + k * SERIES_BYTES;
            v[at..at + 4].copy_from_slice(&t.wh.to_le_bytes());
            v[at + 4..at + 6].copy_from_slice(&t.quarters.to_le_bytes());
            v[at + 6..at + 8].copy_from_slice(&t.peak_w.to_le_bytes());
        }
        let sum = check(s.midnight, &v[SLOT_HEAD..used]);
        v[4..SLOT_HEAD].copy_from_slice(&sum.to_le_bytes());
        v
    }

    /// The whole file (a new one).
    pub fn to_file(&self) -> Vec<u8> {
        let len = self.slot_len();
        let mut out = vec![0; len * (1 + DAYS)];
        out[..4].copy_from_slice(MAGIC);
        out[4] = self.series as u8;
        out[5..7].copy_from_slice(&(len as u16).to_le_bytes());
        out[7..9].copy_from_slice(&(DAYS as u16).to_le_bytes());
        for (i, s) in self.slots.iter().enumerate() {
            if let Some(s) = s {
                let at = len * (1 + i);
                out[at..at + len].copy_from_slice(&self.encode(s));
            }
        }
        out
    }

    /// Load `daily.ring`. False for a file of another kind or another number of series (start again).
    pub fn restore(&mut self, d: &[u8]) -> bool {
        let (len, n) = (self.slot_len(), self.series);
        if d.len() < len
            || &d[..4] != MAGIC
            || usize::from(d[4]) != n
            || usize::from(u16::from_le_bytes([d[5], d[6]])) != len
            || usize::from(u16::from_le_bytes([d[7], d[8]])) != DAYS
        {
            return false;
        }
        for (i, s) in d[len..].chunks_exact(len).take(DAYS).enumerate() {
            let midnight = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
            let sum = u32::from_le_bytes([s[4], s[5], s[6], s[7]]);
            let body = &s[SLOT_HEAD..SLOT_HEAD + n * SERIES_BYTES];
            if midnight == 0 || check(midnight, body) != sum {
                continue;
            }
            let totals = body
                .as_chunks::<SERIES_BYTES>()
                .0
                .iter()
                .map(|b| Total {
                    wh: f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                    quarters: u16::from_le_bytes([b[4], b[5]]),
                    peak_w: u16::from_le_bytes([b[6], b[7]]),
                })
                .collect();
            self.slots[i] = Some(Slot { midnight, totals });
        }
        true
    }

    /// Whether local day `day` (starting at `start`) is stored: its slot holds a day within two days of that
    /// midnight (the same date, closed in this timezone or another; not the one a year before).
    fn has(&self, day: i64, start: i64) -> bool {
        self.slots[Self::index(day)]
            .as_ref()
            .is_some_and(|s| (i64::from(s.midnight) - start).abs() < 2 * 86400)
    }

    /// Store a day's totals (and queue its slot to be written).
    pub fn put(&mut self, day: i64, slot: Slot) {
        let i = Self::index(day);
        self.pending.push((self.offset(i), self.encode(&slot)));
        self.slots[i] = Some(slot);
    }

    /// The slots to write since the last call: (offset in the file, bytes).
    pub fn take_pending(&mut self) -> Vec<(u64, Vec<u8>)> {
        std::mem::take(&mut self.pending)
    }

    /// The stored days, oldest first.
    pub fn days(&self) -> Vec<&Slot> {
        let mut v: Vec<&Slot> = self.slots.iter().flatten().collect();
        v.sort_by_key(|s| s.midnight);
        v
    }
}

/// FNV-1a over a slot's midnight and values.
fn check(midnight: u32, values: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in midnight.to_le_bytes().iter().chain(values) {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// A day's totals from its 15-minute points.
pub fn total(points: &[Point]) -> Total {
    Total {
        wh: points
            .iter()
            .map(|p| p.p_avg * (QUARTER as f32 / 3600.0))
            .sum(),
        quarters: points.len().min(usize::from(u16::MAX)) as u16,
        peak_w: points
            .iter()
            .map(|p| p.p_max)
            .fold(0.0f32, f32::max)
            .round()
            .min(f32::from(u16::MAX)) as u16,
    }
}

impl History {
    /// Close the local days that ended (in `tz`) and aren't stored yet, from the 15-minute history: at most
    /// the last 30, each once. Their slots are queued (`Daily::take_pending`).
    pub fn close_days(&mut self, tz: &Tz, now: u64) {
        let now = now as i64;
        let today = tz.day(now);
        let ready = if now >= tz.day_start(today) + CLOSE_AFTER {
            today - 1
        } else {
            today - 2
        };
        let from = match self.daily.done_through {
            Some(d) => d + 1,
            None => today - 30,
        }
        .max(today - 30);
        for day in from..=ready {
            let (start, end) = (tz.day_start(day), tz.day_start(day + 1));
            if self.daily.has(day, start) {
                continue;
            }
            let totals: Vec<Total> = self
                .quarter
                .iter()
                .map(|s| total(&s.between(start as u64, end as u64)))
                .collect();
            if totals.iter().all(|t| t.quarters == 0) {
                continue;
            }
            self.daily.put(
                day,
                Slot {
                    midnight: start as u32,
                    totals,
                },
            );
        }
        if ready >= from || self.daily.done_through.is_none() {
            self.daily.done_through = Some(ready.max(self.daily.done_through.unwrap_or(ready)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{InletState, OutletState, State};

    // 2026-12-08 00:00 UTC.
    const DEC8: u64 = 1_796_688_000;

    /// A history for 2 outlets with readings every minute from `from` to `to`, at `w` W (outlet 1) and
    /// 2 × `w` (outlet 2).
    fn history(from: u64, to: u64, w: f64) -> History {
        let mut h = History::new(2);
        let outlet = |n: u8, p: f64| OutletState {
            n,
            power_w: p,
            ..Default::default()
        };
        let mut t = from;
        while t <= to {
            let s = State {
                model: "test".into(),
                outlets: vec![outlet(1, w), outlet(2, 2.0 * w)],
                inlet: InletState {
                    power_w: 3.0 * w,
                    ..Default::default()
                },
                psocs: vec![],
                bus: Default::default(),
                updated: t,
                polls: 0,
                controller: Default::default(),
                sensors: Vec::new(),
                sensor_bus: Default::default(),
            };
            h.record(&s);
            t += 60;
        }
        h
    }

    #[test]
    fn a_day_closes_once_and_survives_a_restart() {
        let tz = Tz::UTC;
        let mut h = history(DEC8 - 3 * 86400, DEC8 + 120, 10.0);
        // Before midnight + a minute: the day before yesterday and before only.
        h.close_days(&tz, DEC8 + 30);
        let first = h.daily.take_pending();
        assert_eq!(first.len(), 2, "6 and 5 December (the 5th from 00:00)");
        h.close_days(&tz, DEC8 + 61);
        let second = h.daily.take_pending();
        assert_eq!(second.len(), 1, "7 December, once midnight has passed");
        // Its last bucket counted although no reading after midnight had closed it.
        let mut late = history(DEC8 - 86400, DEC8 - 1, 10.0);
        late.close_days(&tz, DEC8 + 61);
        assert_eq!(late.daily.days()[0].totals[0].quarters, 96);
        h.close_days(&tz, DEC8 + 62);
        h.close_days(&tz, DEC8 + 3600);
        assert!(h.daily.take_pending().is_empty(), "each day written once");
        let days = h.daily.days();
        let dec7 = days.last().unwrap();
        assert_eq!(dec7.midnight, (DEC8 - 86400) as u32);
        assert_eq!(dec7.totals[0].quarters, 96);
        assert_eq!(dec7.totals[0].wh, 30.0 * 24.0);
        assert_eq!((dec7.totals[1].wh, dec7.totals[2].wh), (240.0, 480.0));
        assert_eq!(dec7.totals[2].peak_w, 20);
        // The file: written slot by slot over a new one, read back.
        let mut file = h.daily.to_file();
        let fresh = Daily::new(3).to_file();
        let mut rebuilt = fresh.clone();
        for (at, s) in first.iter().chain(&second) {
            rebuilt[*at as usize..*at as usize + s.len()].copy_from_slice(s);
        }
        assert_eq!(rebuilt, file);
        let mut back = Daily::new(3);
        assert!(back.restore(&file));
        assert_eq!(back.days(), h.daily.days());
        // Another model (series count): not read.
        assert!(!Daily::new(9).restore(&file));
        // A damaged slot is skipped, the others kept.
        let at = second[0].0 as usize + SLOT_HEAD + 1;
        file[at] ^= 0xff;
        let mut back = Daily::new(3);
        assert!(back.restore(&file));
        assert_eq!(back.days().len(), 2);
        // A restart with the file read: nothing closed again.
        let mut h2 = history(DEC8 - 3 * 86400, DEC8 + 120, 10.0);
        h2.daily = back;
        h2.close_days(&tz, DEC8 + 120);
        let again = h2.daily.take_pending();
        assert_eq!(again.len(), 1, "only the damaged day, from the history");
    }

    #[test]
    fn daylight_saving_days() {
        // London, 2026-03-29 (23 hours) and 2026-10-25 (25 hours).
        let tz = crate::tz::zone("Europe/London").unwrap();
        let spring = tz.day(1_774_785_600); // 2026-03-29 12:00 UTC
        let (s, e) = (tz.day_start(spring), tz.day_start(spring + 1));
        let mut h = history(s as u64 - 3600, e as u64 + 120, 4.0);
        h.close_days(&tz, e as u64 + 120);
        let d = h
            .daily
            .days()
            .into_iter()
            .find(|d| i64::from(d.midnight) == s)
            .cloned()
            .unwrap();
        assert_eq!((d.totals[1].quarters, d.totals[1].wh), (92, 92.0));
        let autumn = tz.day(1_792_929_600); // 2026-10-25 12:00 UTC
        let (s, e) = (tz.day_start(autumn), tz.day_start(autumn + 1));
        let mut h = history(s as u64 - 3600, e as u64 + 120, 4.0);
        h.close_days(&tz, e as u64 + 120);
        let d = h
            .daily
            .days()
            .into_iter()
            .find(|d| i64::from(d.midnight) == s)
            .cloned()
            .unwrap();
        assert_eq!((d.totals[1].quarters, d.totals[1].wh), (100, 100.0));
    }

    #[test]
    fn a_year_wraps_and_a_timezone_change_keeps_stored_days() {
        let mut d = Daily::new(1);
        let day = |n: i64| Slot {
            midnight: (n * 86400) as u32,
            totals: vec![Total {
                wh: n as f32,
                quarters: 96,
                peak_w: 1,
            }],
        };
        let base = 20_000;
        for n in base..base + 400 {
            d.put(n, day(n));
        }
        let days = d.days();
        assert_eq!(days.len(), DAYS);
        assert_eq!(days[0].midnight, ((base + 400 - 366) * 86400) as u32);
        // A day stored at UTC midnight is still "had" when New York's midnight for it is asked.
        let last = base + 399;
        assert!(d.has(last, last * 86400 + 5 * 3600));
        assert!(
            !d.has(last + 366, (last + 366) * 86400),
            "a year on is another day"
        );
    }
}
