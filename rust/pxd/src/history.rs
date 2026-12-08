//! Meter history: per outlet and for the inlet, buckets of
//! power min/avg/max and current avg/max, at two resolutions:
//! - 1 minute for 24 hours (RAM only);
//! - 15 minutes for 30 days, kept in `history.ring`.
//!
//! The engine feeds one sample per poll; a bucket closes when its time slot ends.
//!
//! `history.ring` is a fixed-size ring with one slot per 15-minute bucket of the last 30 days (slot =
//! bucket number mod 2,880). Each closed bucket is written over its slot, in place. The file is never
//! rewritten whole, so it never needs room for a second copy. On JFFS2 a slot write is one small node,
//! and an overwritten slot's old node is garbage the filesystem reclaims a block at a time, so flash use
//! stays flat: about 0.36 MB for the inlet and 8 outlets, 0.56 MB for 20 (measured on real readings).
//!
//! Layout, little-endian:
//! - a header slot: `PXR1`, the number of series (1 byte), the slot size (u16), the number of slots (u16);
//! - the slots. A slot is the bucket's start (u32; 0 = empty), a check (FNV-1a of the start and the
//!   values), then for each series power min, avg, max in 0.1 W and current avg, max in mA (u16 each:
//!   up to 6,553.5 W and 65.535 A, more than a 16 A unit draws and finer than its meters).
//!
//! The slot size is a power of two (at least 64 bytes), so no slot straddles a 4 KB page, which JFFS2
//! would write as two nodes. A slot that doesn't check out (a torn write), or isn't where its time puts
//! it, is empty.
//!
//! Files of earlier versions are read once: `history.bin` (`PXH1`, appended 25-byte records: series,
//! bucket start, the five values as f32) is merged in, and `history.json` (older still) is converted.
use crate::model::State;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    /// Unix time of the bucket's start (32 bits: a point is 24 bytes, not 32).
    pub t: u32,
    pub p_min: f32,
    pub p_avg: f32,
    pub p_max: f32,
    pub i_avg: f32,
    pub i_max: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Acc {
    t: u64,
    n: u32,
    p_min: f32,
    p_sum: f64,
    p_max: f32,
    i_sum: f64,
    i_max: f32,
}

impl Acc {
    fn add(&mut self, slot: u64, p: f32, i: f32) -> Option<Point> {
        let done = if self.n > 0 && slot != self.t {
            self.close()
        } else {
            None
        };
        if self.n == 0 {
            *self = Acc {
                t: slot,
                n: 0,
                p_min: f32::MAX,
                p_sum: 0.0,
                p_max: f32::MIN,
                i_sum: 0.0,
                i_max: f32::MIN,
            };
        }
        self.n += 1;
        self.p_min = self.p_min.min(p);
        self.p_max = self.p_max.max(p);
        self.p_sum += f64::from(p);
        self.i_max = self.i_max.max(i);
        self.i_sum += f64::from(i);
        done
    }

    fn close(&mut self) -> Option<Point> {
        if self.n == 0 {
            return None;
        }
        let n = f64::from(self.n);
        let p = Point {
            t: self.t as u32,
            p_min: self.p_min,
            p_avg: (self.p_sum / n) as f32,
            p_max: self.p_max,
            i_avg: (self.i_sum / n) as f32,
            i_max: self.i_max,
        };
        self.n = 0;
        Some(p)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Series {
    pub res_s: u64,
    cap: usize,
    pub points: VecDeque<Point>,
    #[serde(skip)]
    acc: Acc,
}

impl Series {
    fn new(res_s: u64, cap: usize) -> Self {
        Self {
            res_s,
            cap,
            points: VecDeque::with_capacity(cap),
            acc: Acc::default(),
        }
    }

    /// Returns the point this closed, if it was kept.
    fn add(&mut self, t: u64, p: f32, i: f32) -> Option<Point> {
        let pt = self.acc.add(t - t % self.res_s, p, i)?;
        self.push(pt).then_some(pt)
    }

    /// Append a closed point. One not after the last (the clock stepped back) is dropped, so the
    /// series stays in time order.
    fn push(&mut self, pt: Point) -> bool {
        if self.points.back().is_some_and(|l| pt.t <= l.t) {
            return false;
        }
        if self.points.len() == self.cap {
            self.points.pop_front();
        }
        self.points.push_back(pt);
        true
    }

    /// Points with `from <= t < to`, the bucket in progress too (a day's last bucket, closed at the next
    /// reading, is counted even before that comes).
    pub fn between(&self, from: u64, to: u64) -> Vec<Point> {
        let a = self.points.partition_point(|p| u64::from(p.t) < from);
        let b = self.points.partition_point(|p| u64::from(p.t) < to);
        let mut v: Vec<Point> = self.points.range(a..b).copied().collect();
        if let Some(open) = self
            .acc
            .clone()
            .close()
            .filter(|p| (from..to).contains(&u64::from(p.t)))
        {
            v.push(open);
        }
        v
    }

    /// Closed points from `from` on, plus the bucket in progress (so a chart reaches "now").
    pub fn since(&self, from: u64) -> Vec<Point> {
        let mut v: Vec<Point> = self
            .points
            .iter()
            .filter(|p| u64::from(p.t) >= from)
            .copied()
            .collect();
        if let Some(open) = self.acc.clone().close() {
            v.push(open);
        }
        v
    }
}

/// Index 0 = the inlet, n = outlet n.
#[derive(Debug, Clone)]
pub struct History {
    pub minute: Vec<Series>,
    pub quarter: Vec<Series>,
    /// 15-minute points closed since the last `take_slots` (to write to the file).
    closed: Vec<(u8, Point)>,
    /// A year of daily totals (`daily.rs`).
    pub daily: crate::daily::Daily,
}

pub const MINUTE: u64 = 60;
pub const QUARTER: u64 = 900;
/// The hourly points made from the 15-minute ones (`hourly`).
pub const HOUR: u64 = 3600;
/// The 15-minute buckets kept: 30 days.
const SLOTS: usize = 30 * 96;
const MAGIC: &[u8; 4] = b"PXR1";
/// A slot's bucket start and check.
const SLOT_HEAD: usize = 8;
/// A series' five values in a slot.
const SERIES_BYTES: usize = 10;
/// `history.bin`, from earlier versions.
const V1_MAGIC: &[u8; 4] = b"PXH1";
const V1_RECORD: usize = 25;

/// Hourly points from 15-minute ones, in time order: each hour's average of the averages its buckets
/// have (an hour with a bucket missing averages the ones there), its lowest and highest.
pub fn hourly(q: &[Point]) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::new();
    let mut n = 0u32;
    for p in q {
        let t = p.t - p.t % HOUR as u32;
        match out.last_mut() {
            Some(h) if h.t == t => {
                n += 1;
                let k = n as f32;
                h.p_avg += (p.p_avg - h.p_avg) / k;
                h.i_avg += (p.i_avg - h.i_avg) / k;
                h.p_min = h.p_min.min(p.p_min);
                h.p_max = h.p_max.max(p.p_max);
                h.i_max = h.i_max.max(p.i_max);
            }
            _ => {
                n = 1;
                out.push(Point { t, ..*p });
            }
        }
    }
    out
}

impl History {
    pub fn new(outlets: usize) -> Self {
        Self {
            minute: (0..=outlets)
                .map(|_| Series::new(MINUTE, 24 * 60))
                .collect(),
            quarter: (0..=outlets).map(|_| Series::new(QUARTER, SLOTS)).collect(),
            closed: Vec::new(),
            daily: crate::daily::Daily::new(outlets + 1),
        }
    }

    pub fn record(&mut self, s: &State) {
        let t = s.updated;
        if t == 0 {
            return;
        }
        let closed = &mut self.closed;
        let mut feed = |k: usize, p: f64, i: f64| {
            if let (Some(m), Some(q)) = (self.minute.get_mut(k), self.quarter.get_mut(k)) {
                m.add(t, p as f32, i as f32);
                if let Some(pt) = q.add(t, p as f32, i as f32) {
                    closed.push((k as u8, pt));
                }
            }
        };
        feed(0, s.inlet.power_w, s.inlet.current_a);
        for o in &s.outlets {
            feed(usize::from(o.n), o.power_w, o.current_a);
        }
    }

    /// `which` 0 = inlet, n = outlet; `res` MINUTE or QUARTER.
    pub fn get(&self, which: usize, res: u64, from: u64) -> Option<Vec<Point>> {
        let s = if res == MINUTE {
            &self.minute
        } else {
            &self.quarter
        };
        s.get(which).map(|s| s.since(from))
    }

    /// The size of a slot (and of the header): a power of two, at least 64 bytes.
    pub fn slot_len(&self) -> usize {
        (SLOT_HEAD + self.quarter.len() * SERIES_BYTES)
            .next_power_of_two()
            .max(64)
    }

    /// Where in the file the slot of the bucket starting at `t` is.
    fn slot_at(&self, t: u32) -> usize {
        self.slot_len() * (1 + (u64::from(t) / QUARTER) as usize % SLOTS)
    }

    /// A slot: the bucket's start, its check, and each series' point (zeros for a series without one).
    fn slot(&self, t: u32, points: &[(u8, Point)]) -> Vec<u8> {
        let used = SLOT_HEAD + self.quarter.len() * SERIES_BYTES;
        let mut v = vec![0; self.slot_len()];
        v[..4].copy_from_slice(&t.to_le_bytes());
        for (k, p) in points {
            let at = SLOT_HEAD + usize::from(*k) * SERIES_BYTES;
            if let Some(out) = v.get_mut(at..at + SERIES_BYTES).filter(|_| at < used) {
                let vals = [
                    deci(p.p_min),
                    deci(p.p_avg),
                    deci(p.p_max),
                    milli(p.i_avg),
                    milli(p.i_max),
                ];
                for (o, x) in out.as_chunks_mut::<2>().0.iter_mut().zip(vals) {
                    *o = x.to_le_bytes();
                }
            }
        }
        let sum = check(t, &v[SLOT_HEAD..used]);
        v[4..SLOT_HEAD].copy_from_slice(&sum.to_le_bytes());
        v
    }

    /// The slots of the 15-minute buckets closed since the last call: (offset in the file, bytes).
    pub fn take_slots(&mut self) -> Vec<(u64, Vec<u8>)> {
        let mut closed = std::mem::take(&mut self.closed);
        closed.sort_by_key(|(k, p)| (p.t, *k));
        closed
            .chunk_by(|a, b| a.1.t == b.1.t)
            .map(|g| (self.slot_at(g[0].1.t) as u64, self.slot(g[0].1.t, g)))
            .collect()
    }

    /// The whole file, from the 15-minute points in memory (a new file, or one converted). Of two
    /// buckets 30 days apart, which share a slot, the later is kept.
    pub fn to_ring(&self) -> Vec<u8> {
        let len = self.slot_len();
        let mut out = vec![0; len * (1 + SLOTS)];
        out[..4].copy_from_slice(MAGIC);
        out[4] = self.quarter.len() as u8;
        out[5..7].copy_from_slice(&(len as u16).to_le_bytes());
        out[7..9].copy_from_slice(&(SLOTS as u16).to_le_bytes());
        let mut all: Vec<(u8, Point)> = self
            .quarter
            .iter()
            .enumerate()
            .flat_map(|(k, s)| s.points.iter().map(move |p| (k as u8, *p)))
            .collect();
        all.sort_by_key(|(k, p)| (p.t, *k));
        for g in all.chunk_by(|a, b| a.1.t == b.1.t) {
            let at = self.slot_at(g[0].1.t);
            out[at..at + len].copy_from_slice(&self.slot(g[0].1.t, g));
        }
        out
    }

    /// Load the 15-minute points: from `ring` (`history.ring`) and `v1` (`history.bin`, from earlier
    /// versions), merged by time; for a bucket in both, the ring's. Which of the two were read (a file of
    /// another kind, or for another number of series, isn't).
    pub fn restore(&mut self, ring: Option<&[u8]>, v1: Option<&[u8]>) -> (bool, bool) {
        let mut pts = Vec::new();
        let r = ring.is_some_and(|d| self.ring_points(d, &mut pts));
        let o = v1.is_some_and(|d| self.v1_points(d, &mut pts));
        // Stable: the ring's point for a bucket comes first, and `push` drops the second.
        pts.sort_by_key(|(k, p): &(u8, Point)| (p.t, *k));
        for (k, p) in pts {
            if let Some(s) = self.quarter.get_mut(usize::from(k)) {
                s.push(p);
            }
        }
        (r, o)
    }

    fn ring_points(&self, d: &[u8], out: &mut Vec<(u8, Point)>) -> bool {
        let (len, n) = (self.slot_len(), self.quarter.len());
        if d.len() < len
            || &d[..4] != MAGIC
            || usize::from(d[4]) != n
            || usize::from(u16::from_le_bytes([d[5], d[6]])) != len
            || usize::from(u16::from_le_bytes([d[7], d[8]])) != SLOTS
        {
            return false;
        }
        for (i, s) in d[len..].chunks_exact(len).take(SLOTS).enumerate() {
            let t = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
            let sum = u32::from_le_bytes([s[4], s[5], s[6], s[7]]);
            let body = &s[SLOT_HEAD..SLOT_HEAD + n * SERIES_BYTES];
            if t == 0
                || u64::from(t) % QUARTER != 0
                || self.slot_at(t) != len * (1 + i)
                || check(t, body) != sum
            {
                continue;
            }
            for (k, v) in body.as_chunks::<SERIES_BYTES>().0.iter().enumerate() {
                let g = |j: usize| f32::from(u16::from_le_bytes([v[2 * j], v[2 * j + 1]]));
                out.push((
                    k as u8,
                    Point {
                        t,
                        p_min: g(0) / 10.0,
                        p_avg: g(1) / 10.0,
                        p_max: g(2) / 10.0,
                        i_avg: g(3) / 1000.0,
                        i_max: g(4) / 1000.0,
                    },
                ));
            }
        }
        true
    }

    fn v1_points(&self, d: &[u8], out: &mut Vec<(u8, Point)>) -> bool {
        if d.len() < 5 || &d[..4] != V1_MAGIC || usize::from(d[4]) != self.quarter.len() {
            return false;
        }
        for r in d[5..].as_chunks::<V1_RECORD>().0 {
            let f = |i: usize| f32::from_le_bytes([r[i], r[i + 1], r[i + 2], r[i + 3]]);
            out.push((
                r[0],
                Point {
                    t: u32::from_le_bytes([r[1], r[2], r[3], r[4]]),
                    p_min: f(5),
                    p_avg: f(9),
                    p_max: f(13),
                    i_avg: f(17),
                    i_max: f(21),
                },
            ));
        }
        true
    }

    /// The JSON file of earlier versions (`history.json`).
    pub fn restore_legacy(&mut self, data: &[u8]) -> bool {
        #[derive(Deserialize)]
        struct Old {
            points: Vec<Point>,
        }
        match serde_json::from_slice::<Vec<Old>>(data) {
            Ok(q) if q.len() == self.quarter.len() => {
                for (s, o) in self.quarter.iter_mut().zip(q) {
                    for p in o.points {
                        s.push(p);
                    }
                }
                true
            }
            _ => false,
        }
    }
}

/// Watts in 0.1 W. The cast saturates: below zero is 0, above 6,553.5 W is the most.
fn deci(x: f32) -> u16 {
    (x * 10.0).round() as u16
}

/// Amps in mA, saturating like `deci`.
fn milli(x: f32) -> u16 {
    (x * 1000.0).round() as u16
}

/// FNV-1a over a slot's bucket start and values.
fn check(t: u32, values: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in t.to_le_bytes().iter().chain(values) {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Alarm, InletState, OutletState};

    #[test]
    fn hourly_points() {
        let p = |t: u32, w: f32| Point {
            t,
            p_min: w - 1.0,
            p_avg: w,
            p_max: w + 1.0,
            i_avg: w / 100.0,
            i_max: w / 50.0,
        };
        // An hour of four buckets, then one of two (the others missing).
        let q = [
            p(3600, 10.0),
            p(4500, 20.0),
            p(5400, 30.0),
            p(6300, 40.0),
            p(7200, 50.0),
            p(9000, 70.0),
        ];
        let h = hourly(&q);
        assert_eq!(h.len(), 2);
        assert_eq!(
            (h[0].t, h[0].p_avg, h[0].p_min, h[0].p_max, h[0].i_max),
            (3600, 25.0, 9.0, 41.0, 0.8)
        );
        assert_eq!((h[1].t, h[1].p_avg), (7200, 60.0));
        assert!(hourly(&[]).is_empty());
    }

    fn state(t: u64, p: f64) -> State {
        State {
            model: "8x1".into(),
            outlets: vec![OutletState {
                n: 1,
                name: "a".into(),
                critical: false,
                on: true,
                current_a: p / 230.0,
                voltage_v: 230.0,
                power_factor: 1.0,
                power_w: p,
                apparent_va: p,
                energy_wh: 0.0,
                max_current_a: 0.0,
                alarm: Alarm::None,
                last_change: None,
                last_change_by: None,
                pending: None,
                identify_until: None,
                blinking: false,
            }],
            inlet: InletState {
                power_w: p,
                current_a: p / 230.0,
                ..Default::default()
            },
            psocs: vec![],
            bus: Default::default(),
            updated: t,
            polls: 0,
            controller: Default::default(),
            sensors: Vec::new(),
            sensor_bus: Default::default(),
        }
    }

    #[test]
    fn buckets_min_avg_max() {
        let mut h = History::new(1);
        let t0 = 1_800_000_000; // a multiple of 900
        for (k, p) in [10.0, 20.0, 30.0].iter().enumerate() {
            h.record(&state(t0 + k as u64 * 20, *p));
        }
        h.record(&state(t0 + 60, 100.0)); // next minute: closes the first bucket
        let pts = h.get(1, MINUTE, 0).unwrap();
        assert_eq!(pts.len(), 2, "one closed bucket + the open one");
        assert_eq!(
            (pts[0].t, pts[0].p_min, pts[0].p_avg, pts[0].p_max),
            (t0 as u32, 10.0, 20.0, 30.0)
        );
        assert_eq!(pts[1].p_avg, 100.0);
        let q = h.get(0, QUARTER, 0).unwrap();
        assert_eq!(q.len(), 1);
        assert_eq!((q[0].p_min, q[0].p_max), (10.0, 100.0));
        assert!(h.get(5, MINUTE, 0).is_none());
    }

    /// The 15-minute points of series `k`.
    fn quarter_of(h: &History, k: usize) -> Vec<Point> {
        h.quarter[k].points.iter().copied().collect()
    }

    /// The same points, to the ring's resolution (0.1 W, 1 mA).
    fn near(a: &[Point], b: &[Point]) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|(x, y)| {
                x.t == y.t
                    && [(x.p_min, y.p_min), (x.p_avg, y.p_avg), (x.p_max, y.p_max)]
                        .iter()
                        .all(|(u, v)| (u - v).abs() <= 0.051)
                    && [(x.i_avg, y.i_avg), (x.i_max, y.i_max)]
                        .iter()
                        .all(|(u, v)| (u - v).abs() <= 0.000_51)
            })
    }

    #[test]
    fn slots_fit_in_pages() {
        for (outlets, len) in [(1, 64), (8, 128), (20, 256), (23, 256), (24, 512)] {
            let h = History::new(outlets);
            assert_eq!(h.slot_len(), len, "{outlets} outlets");
            assert_eq!(4096 % len, 0, "no slot straddles a 4 KB page");
            assert!(SLOT_HEAD + (outlets + 1) * SERIES_BYTES <= len);
        }
    }

    #[test]
    fn the_ring_holds_30_days_and_reloads() {
        let mut h = History::new(1);
        let t0 = 1_800_000_000; // a multiple of 900
        for k in 0..(31 * 96 + 5) {
            h.record(&state(t0 + k * 900, k as f64));
        }
        assert_eq!(h.quarter[1].points.len(), 30 * 96);
        let file = h.to_ring();
        assert_eq!(file.len(), 64 * (1 + 30 * 96));
        let mut h2 = History::new(1);
        assert_eq!(h2.restore(Some(&file), None), (true, false));
        assert!(near(&quarter_of(&h2, 1), &quarter_of(&h, 1)));
        assert!(near(&quarter_of(&h2, 0), &quarter_of(&h, 0)));
        assert!(h2.minute[1].points.is_empty(), "minute series are RAM only");
        assert_eq!(
            History::new(2).restore(Some(&file), None),
            (false, false),
            "another number of series"
        );
    }

    #[test]
    fn slots_are_written_in_place_and_a_torn_one_is_empty() {
        let mut h = History::new(1);
        let t0 = 1_800_000_000;
        let mut file = h.to_ring(); // a new, empty ring
        let len = file.len();
        let mut writes = 0;
        for k in 0..(32 * 96) {
            // Past 30 days: the ring wraps.
            h.record(&state(t0 + k * 900, (k % 500) as f64));
            for (at, s) in h.take_slots() {
                let at = at as usize;
                file[at..at + s.len()].copy_from_slice(&s);
                writes += 1;
            }
        }
        assert_eq!(file.len(), len, "the file never grows");
        assert_eq!(writes, 32 * 96 - 1, "one slot per closed bucket");
        let mut h2 = History::new(1);
        assert_eq!(h2.restore(Some(&file), None), (true, false));
        assert!(near(&quarter_of(&h2, 1), &quarter_of(&h, 1)));
        assert!(near(&quarter_of(&h2, 0), &quarter_of(&h, 0)));

        let torn = h.quarter[1].points[100].t;
        let at = h.slot_at(torn);
        file[at + SLOT_HEAD + 1] ^= 0xff;
        let mut h3 = History::new(1);
        h3.restore(Some(&file), None);
        assert_eq!(h3.quarter[1].points.len(), 30 * 96 - 1);
        assert!(!h3.quarter[1].points.iter().any(|p| p.t == torn));
    }

    #[test]
    fn the_old_file_is_merged_in() {
        let t0 = 1_800_000_000;
        // history.bin of the version before: buckets 0 to 10 (and a torn last record).
        let mut old = History::new(1);
        for k in 0..12 {
            old.record(&state(t0 + k * 900, 100.0 + k as f64));
        }
        let mut v1 = b"PXH1".to_vec();
        v1.push(2);
        for (k, s) in old.quarter.iter().enumerate() {
            for p in &s.points {
                v1.push(k as u8);
                v1.extend_from_slice(&p.t.to_le_bytes());
                for x in [p.p_min, p.p_avg, p.p_max, p.i_avg, p.i_max] {
                    v1.extend_from_slice(&x.to_le_bytes());
                }
            }
        }
        v1.extend_from_slice(&[1, 2]);
        // This version's ring: buckets 9 to 19, with other readings.
        let mut new = History::new(1);
        for k in 9..21 {
            new.record(&state(t0 + k * 900, 500.0 + k as f64));
        }
        let mut h = History::new(1);
        assert_eq!(h.restore(Some(&new.to_ring()), Some(&v1)), (true, true));
        let pts = quarter_of(&h, 1);
        let ts: Vec<u32> = pts.iter().map(|p| p.t).collect();
        assert_eq!(
            ts,
            (0..20).map(|k| (t0 + k * 900) as u32).collect::<Vec<_>>()
        );
        assert_eq!(pts[0].p_avg, 100.0);
        assert_eq!(pts[9].p_avg, 509.0, "a bucket in both: the ring's");
        assert_eq!(pts[19].p_avg, 519.0);
        assert_eq!(History::new(2).restore(None, Some(&v1)), (false, false));
    }

    #[test]
    fn of_two_buckets_on_one_slot_the_later_is_kept() {
        let mut h = History::new(1);
        let t0 = 1_800_000_000;
        let t1 = t0 + 30 * 86400; // the same slot
        for t in [t0, t0 + 900, t1, t1 + 900] {
            h.record(&state(t, (t - t0) as f64 / 1000.0));
        }
        assert_eq!(h.quarter[1].points.len(), 3);
        let mut h2 = History::new(1);
        h2.restore(Some(&h.to_ring()), None);
        let ts: Vec<u32> = h2.quarter[1].points.iter().map(|p| p.t).collect();
        assert_eq!(ts, [t0 + 900, t1].map(|t| t as u32));
    }

    #[test]
    fn values_saturate_at_the_ends() {
        assert_eq!(
            (deci(-3.0), deci(f32::NAN), deci(7000.0), deci(12.34)),
            (0, 0, 65535, 123)
        );
        assert_eq!((milli(70.0), milli(0.2894)), (65535, 289));
    }

    #[test]
    fn the_clock_stepping_back_keeps_the_order() {
        let mut h = History::new(1);
        let t0 = 1_800_000_000;
        for t in [t0, t0 + 900, t0 + 1800, t0 + 900, t0 + 2700, t0 + 3600] {
            h.record(&state(t, 1.0));
        }
        let ts: Vec<u32> = h.quarter[1].points.iter().map(|p| p.t).collect();
        assert!(ts.windows(2).all(|w| w[0] < w[1]), "{ts:?}");
    }

    #[test]
    fn the_old_json_file_is_read() {
        let mut h = History::new(1);
        let t0 = 1_800_000_000;
        for k in 0..5 {
            h.record(&state(t0 + k * 900, k as f64));
        }
        #[derive(Serialize)]
        struct Old<'a> {
            res_s: u64,
            cap: usize,
            points: &'a std::collections::VecDeque<Point>,
        }
        let old: Vec<Old> = h
            .quarter
            .iter()
            .map(|s| Old {
                res_s: 900,
                cap: s.cap,
                points: &s.points,
            })
            .collect();
        let mut h2 = History::new(1);
        assert!(h2.restore_legacy(&serde_json::to_vec(&old).unwrap()));
        assert_eq!(h2.quarter[1].points, h.quarter[1].points);
    }
}
