//! Statistics over the history (`history.rs`): for the inlet and each outlet, a range's average, lowest and
//! highest power, energy and cost; the last day and week against the ones before; the daily energy of the last
//! 30 days, its trend and a month's projection. The API (`GET /stats`, `GET /outlets/{n}/stats`), the web UI
//! and MQTT (`<base>/inlet/stats`, `<base>/outlet/<n>/stats`) all show these.
//!
//! - A range of up to 24 hours comes from the 1-minute series (kept 24 hours), a longer one from the
//!   15-minute series (kept 30 days).
//! - The comparisons and the projection are rolling windows: the last 24 hours against the 24 before, the last
//!   7 days against the 7 before, and a 30-day month at the last 7 days' average.
//! - The daily bars are the PDU's local days (its timezone setting, `tz.rs`), local midnight to local
//!   midnight: a daylight saving change makes a day of 23 or 25 hours.
//! - Coverage is the share of the time a window has history for: a PDU that was off, or new, has less.
//!   A comparison needs half of each window; the trend needs seven complete days with 90 % each.
//!
//! The functions here are pure, over points copied out of the history; `gather` copies them, one series at a
//! time, so the history's lock (which the bus thread needs) is held only for the copy.
use crate::history::{History, MINUTE, Point, QUARTER};
use crate::tz::Tz;
use serde::Serialize;
use std::sync::Mutex;

/// A month for the projection: 30 days.
pub const MONTH_H: f64 = 720.0;
const DAY: u64 = 86400;
const WEEK: u64 = 7 * DAY;
/// The days of daily energy.
pub const DAYS: i64 = 30;

fn r(x: f64, d: i32) -> f64 {
    let f = 10f64.powi(d);
    // + 0.0: a small negative rounds to -0.0, which JSON would show as "-0.0".
    (x * f).round() / f + 0.0
}

/// A range's figures.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Range {
    /// Average power over the time with history (W).
    pub avg_w: Option<f64>,
    /// The lowest bucket average (W): the load that's always there.
    pub min_w: Option<f64>,
    /// The highest power seen (W).
    pub peak_w: Option<f64>,
    pub energy_wh: f64,
    /// energy × the price per kWh, without a price none.
    pub cost: Option<f64>,
    /// The share of the range with history, 0-1.
    pub coverage: f64,
}

/// Energy, covered time and extremes, added up over points.
struct Sum {
    wh: f64,
    covered: u64,
    lo: f64,
    hi: f64,
}

impl Sum {
    fn new() -> Self {
        Sum {
            wh: 0.0,
            covered: 0,
            lo: f64::INFINITY,
            hi: f64::NEG_INFINITY,
        }
    }

    /// `points` (bucket starts, `res_s` apart) in [`from`, `to`); a bucket reaching past `to` counts up to it.
    fn add(&mut self, points: &[Point], res_s: u64, from: u64, to: u64) {
        for p in points {
            let t = u64::from(p.t);
            if t < from || t >= to {
                continue;
            }
            let dur = res_s.min(to - t);
            self.wh += f64::from(p.p_avg) * dur as f64 / 3600.0;
            self.covered += dur;
            self.lo = self.lo.min(f64::from(p.p_avg));
            self.hi = self.hi.max(f64::from(p.p_max));
        }
    }

    fn finish(self, from: u64, to: u64, price: Option<f64>) -> Range {
        let span = to.saturating_sub(from).max(1);
        let some = self.covered > 0;
        Range {
            avg_w: some.then(|| r(self.wh * 3600.0 / self.covered as f64, 1)),
            min_w: some.then(|| r(self.lo, 1)),
            peak_w: some.then(|| r(self.hi, 1)),
            energy_wh: r(self.wh, 1),
            cost: price.map(|p| r(self.wh / 1000.0 * p, 2)),
            coverage: r((self.covered as f64 / span as f64).min(1.0), 3),
        }
    }
}

/// `points` (bucket starts, `res_s` apart) in [`from`, `to`). The bucket in progress counts up to `to`.
pub fn range(points: &[Point], res_s: u64, from: u64, to: u64, price: Option<f64>) -> Range {
    let mut s = Sum::new();
    s.add(points, res_s, from, to);
    s.finish(from, to, price)
}

/// The minute points from where they begin, and the 15-minute points before that. The minute history is
/// kept only in memory, so after a restart it starts then; without this a 24-hour figure would cover only the
/// time since.
pub fn range_filled(
    minute: &[Point],
    quarter: &[Point],
    from: u64,
    to: u64,
    price: Option<f64>,
) -> Range {
    let start = minute
        .first()
        .map_or(to, |p| u64::from(p.t))
        .clamp(from, to);
    let mut s = Sum::new();
    s.add(quarter, QUARTER, from, start);
    s.add(minute, MINUTE, start, to);
    s.finish(from, to, price)
}

/// A window against the one before it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Cmp {
    pub now_w: Option<f64>,
    pub before_w: Option<f64>,
    /// (now - before) / before: 0.12 is 12 % more. None without half of each window, or under 0.5 W before.
    pub change: Option<f64>,
}

/// The last `span` seconds of the 15-minute `q` against the `span` before.
pub fn compare(q: &[Point], now: u64, span: u64) -> Cmp {
    let a = range(q, QUARTER, now.saturating_sub(span), now, None);
    let b = range(
        q,
        QUARTER,
        now.saturating_sub(2 * span),
        now.saturating_sub(span),
        None,
    );
    let change = match (a.avg_w, b.avg_w) {
        (Some(x), Some(y)) if a.coverage >= 0.5 && b.coverage >= 0.5 && y >= 0.5 => {
            Some(r((x - y) / y, 3))
        }
        _ => None,
    };
    Cmp {
        now_w: a.avg_w,
        before_w: b.avg_w,
        change,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Compare {
    /// The last 24 hours against the 24 before.
    pub day: Cmp,
    /// The last 7 days against the 7 before.
    pub week: Cmp,
}

/// One local day: [its start (Unix seconds), energy (Wh), average power (W), coverage (of the day so far)].
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Day(pub i64, pub f64, pub Option<f64>, pub f64);

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Trend {
    /// The last 30 local days, oldest first, from the first with history; today, so far, last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days: Option<Vec<Day>>,
    /// The least-squares slope of the daily average over complete days (W a day); none with fewer than 7.
    pub w_per_day: Option<f64>,
    /// A 30-day month at the last 7 days' average (kWh); none without half of the 7 days.
    pub month_kwh: Option<f64>,
    pub month_cost: Option<f64>,
    /// The energy of the last 365 local days, today included (kWh): the stored days and the last 30.
    pub year_kwh: f64,
    pub year_cost: Option<f64>,
    /// The days of those with data.
    pub year_days: usize,
}

/// A stored day (`daily.rs`) of one series.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YearDay {
    pub midnight: i64,
    pub wh: f64,
    pub quarters: u16,
    pub peak_w: u16,
}

/// The last `DAYS` local days from the 15-minute points: each day's start (one past today too), energy,
/// seconds with data and peak.
struct RingDays {
    starts: Vec<i64>,
    wh: Vec<f64>,
    covered: Vec<u64>,
    peak: Vec<f32>,
}

impl RingDays {
    fn of(q: &[Point], now: u64, tz: &Tz) -> Self {
        let today = tz.day(now as i64);
        // A 15-minute bucket never straddles a local midnight (every offset is a multiple of 15 minutes).
        let starts: Vec<i64> = (today - (DAYS - 1)..=today + 1)
            .map(|d| tz.day_start(d))
            .collect();
        let n = starts.len() - 1;
        let mut d = RingDays {
            wh: vec![0.0; n],
            covered: vec![0; n],
            peak: vec![0.0; n],
            starts,
        };
        for p in q {
            let t = i64::from(p.t);
            if t < d.starts[0] || t >= now as i64 {
                continue;
            }
            let i = d.starts.partition_point(|&s| s <= t) - 1;
            if i >= n {
                continue;
            }
            let dur = (QUARTER as i64).min(now as i64 - t) as u64;
            d.wh[i] += f64::from(p.p_avg) * dur as f64 / 3600.0;
            d.covered[i] += dur;
            d.peak[i] = d.peak[i].max(p.p_max);
        }
        d
    }

    fn len(&self) -> usize {
        self.wh.len()
    }

    /// Day `i`'s length so far (today's up to `now`).
    fn elapsed(&self, i: usize, now: u64) -> i64 {
        (self.starts[i + 1] - self.starts[i])
            .min(now as i64 - self.starts[i])
            .max(1)
    }

    /// Where the stored days stop and these start: a stored day counts if its noon (in the timezone it closed
    /// in) is before the first of these days, so a timezone change can't count a date twice.
    fn first(&self) -> i64 {
        self.starts[0]
    }
}

/// The daily energy of `q` (15-minute points) over the last `DAYS` local days, the trend and projection, and
/// the year's energy with the stored days (`year`) before them.
pub fn trend(
    q: &[Point],
    year: &[YearDay],
    now: u64,
    tz: &Tz,
    price: Option<f64>,
) -> (Trend, Range) {
    let rd = RingDays::of(q, now, tz);
    let n = rd.len();
    let mut days = Vec::new();
    let mut fit = Vec::new();
    for i in 0..n {
        if days.is_empty() && rd.covered[i] == 0 {
            continue;
        }
        let cov = (rd.covered[i] as f64 / rd.elapsed(i, now) as f64).min(1.0);
        let avg = (rd.covered[i] > 0).then(|| rd.wh[i] * 3600.0 / rd.covered[i] as f64);
        if i + 1 < n
            && cov >= 0.9
            && let Some(a) = avg
        {
            fit.push((i as f64, a));
        }
        days.push(Day(
            rd.starts[i],
            r(rd.wh[i], 1),
            avg.map(|a| r(a, 1)),
            r(cov, 3),
        ));
    }
    let w_per_day = (fit.len() >= 7).then(|| {
        let k = fit.len() as f64;
        let (mx, my) = (
            fit.iter().map(|p| p.0).sum::<f64>() / k,
            fit.iter().map(|p| p.1).sum::<f64>() / k,
        );
        let sxy: f64 = fit.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
        let sxx: f64 = fit.iter().map(|p| (p.0 - mx).powi(2)).sum();
        r(sxy / sxx, 2)
    });
    let week = range(q, QUARTER, now.saturating_sub(WEEK), now, price);
    let month_kwh = week
        .avg_w
        .filter(|_| week.coverage >= 0.5)
        .map(|w| r(w * MONTH_H / 1000.0, 2));
    // The year: the last 365 local days, today included.
    let year_from = tz.day_start(tz.day(now as i64) - 364);
    let stored = year.iter().filter(|d| {
        d.midnight >= year_from - 43200 && d.midnight + 43200 < rd.first() && d.quarters > 0
    });
    let recent = (0..n).filter(|&i| rd.covered[i] > 0);
    let year_wh =
        stored.clone().map(|d| d.wh).sum::<f64>() + recent.clone().map(|i| rd.wh[i]).sum::<f64>();
    let year_days = stored.count() + recent.count();
    let year_kwh = r(year_wh / 1000.0, 2);
    (
        Trend {
            days: Some(days),
            w_per_day,
            month_kwh,
            month_cost: month_kwh.zip(price).map(|(k, p)| r(k * p, 2)),
            year_kwh,
            year_cost: price.map(|p| r(year_kwh * p, 2)),
            year_days,
        },
        week,
    )
}

/// A day of `GET /history/daily`: [local midnight, Wh, average W, coverage, peak W].
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DayTotal(pub i64, pub f64, pub f64, pub f64, pub f64);

/// Each local day with data, oldest first, over the last `n` days: the stored days (`year`) before the 15-minute
/// history's 30, then those (today, so far, last). Each [local midnight, Wh, average W, coverage, peak W]:
/// coverage is the share of the day's 15-minute buckets with data (today's: of those so far).
pub fn daily(q: &[Point], year: &[YearDay], now: u64, tz: &Tz, n: i64) -> Vec<DayTotal> {
    let rd = RingDays::of(q, now, tz);
    let from = tz.day_start(tz.day(now as i64) - (n - 1));
    let mut out: Vec<DayTotal> = year
        .iter()
        .filter(|d| d.midnight >= from - 43200 && d.midnight + 43200 < rd.first() && d.quarters > 0)
        .map(|d| {
            // The day's length in this timezone, for its bucket count.
            let day = tz.day(d.midnight + 43200);
            let quarters = ((tz.day_start(day + 1) - tz.day_start(day)) / QUARTER as i64).max(1);
            DayTotal(
                d.midnight,
                r(d.wh, 1),
                r(d.wh / (f64::from(d.quarters) * 0.25), 1),
                r((f64::from(d.quarters) / quarters as f64).min(1.0), 3),
                f64::from(d.peak_w),
            )
        })
        .collect();
    for i in 0..rd.len() {
        if rd.covered[i] == 0 || rd.starts[i] < from {
            continue;
        }
        out.push(DayTotal(
            rd.starts[i],
            r(rd.wh[i], 1),
            r(rd.wh[i] * 3600.0 / rd.covered[i] as f64, 1),
            r(
                (rd.covered[i] as f64 / rd.elapsed(i, now) as f64).min(1.0),
                3,
            ),
            r(f64::from(rd.peak[i]), 1),
        ));
    }
    out
}

/// One series' statistics.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Stats {
    pub range: Range,
    pub compare: Compare,
    pub trend: Trend,
    /// The last 7 days (for MQTT's energy_7d).
    #[serde(skip)]
    pub week: Range,
}

/// What a series' statistics need, copied out of the history.
pub struct Points {
    /// The range's points and their resolution.
    pub range: Vec<Point>,
    pub res_s: u64,
    /// The 15-minute points of the last 31 days.
    pub quarter: Vec<Point>,
    /// The stored days (`daily.rs`).
    pub year: Vec<YearDay>,
}

/// Copy series `which` (0 = the inlet, n = outlet n) out of the history for a range of `hours` ending `now`.
/// None for an outlet the history doesn't have.
pub fn gather(h: &Mutex<History>, which: usize, hours: u64, now: u64) -> Option<Points> {
    let from = now.saturating_sub(hours * 3600);
    let h = h.lock().unwrap_or_else(|e| e.into_inner());
    let quarter = h.get(which, QUARTER, now.saturating_sub(31 * DAY))?;
    let year = year_days(&h, which);
    let (range, res_s) = if hours <= 24 {
        (h.get(which, MINUTE, from)?, MINUTE)
    } else {
        drop(h);
        let r = quarter
            .iter()
            .filter(|p| u64::from(p.t) >= from)
            .copied()
            .collect();
        (r, QUARTER)
    };
    Some(Points {
        range,
        res_s,
        quarter,
        year,
    })
}

/// Series `which`'s stored days.
pub fn year_days(h: &History, which: usize) -> Vec<YearDay> {
    h.daily
        .days()
        .into_iter()
        .filter_map(|s| {
            s.totals.get(which).map(|t| YearDay {
                midnight: i64::from(s.midnight),
                wh: f64::from(t.wh),
                quarters: t.quarters,
                peak_w: t.peak_w,
            })
        })
        .collect()
}

/// A series' statistics for a range of `hours` ending `now`.
pub fn of(p: &Points, hours: u64, now: u64, tz: &Tz, price: Option<f64>) -> Stats {
    let (trend, week) = trend(&p.quarter, &p.year, now, tz, price);
    let from = now.saturating_sub(hours * 3600);
    Stats {
        range: if p.res_s == MINUTE {
            range_filled(&p.range, &p.quarter, from, now, price)
        } else {
            range(&p.range, p.res_s, from, now, price)
        },
        compare: Compare {
            day: compare(&p.quarter, now, DAY),
            week: compare(&p.quarter, now, WEEK),
        },
        trend,
        week,
    }
}

/// The MQTT payload of a series (`<base>/inlet/stats`, `<base>/outlet/<n>/stats`), from 24-hour statistics.
pub fn mqtt_json(s: &Stats) -> serde_json::Value {
    let pct = |c: Option<f64>| c.map(|c| r(c * 100.0, 1));
    serde_json::json!({
        "avg_24h": s.range.avg_w, "min_24h": s.range.min_w, "peak_24h": s.range.peak_w,
        "energy_24h": r(s.range.energy_wh / 1000.0, 3), "energy_7d": r(s.week.energy_wh / 1000.0, 3),
        "change_24h": pct(s.compare.day.change), "change_7d": pct(s.compare.week.change),
        "trend": s.trend.w_per_day, "month_kwh": s.trend.month_kwh, "month_cost": s.trend.month_cost,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pt(t: u64, w: f32) -> Point {
        Point {
            t: t as u32,
            p_min: w * 0.9,
            p_avg: w,
            p_max: w * 1.1,
            i_avg: w / 230.0,
            i_max: w / 200.0,
        }
    }

    /// 15-minute points from `from` to `to` with power `w(t)`.
    fn quarters(from: u64, to: u64, w: impl Fn(u64) -> f32) -> Vec<Point> {
        (from / QUARTER..to.div_ceil(QUARTER))
            .map(|k| k * QUARTER)
            .filter(|&t| t >= from)
            .map(|t| pt(t, w(t)))
            .collect()
    }

    // 2026-12-08 12:00 UTC.
    const NOW: u64 = 1_796_731_200;

    #[test]
    fn after_a_restart_the_day_is_filled_from_the_quarter_hours() {
        let pt = |t: u64, w: f32| Point {
            t: t as u32,
            p_min: w,
            p_avg: w,
            p_max: w,
            i_avg: 0.0,
            i_max: 0.0,
        };
        let now = 1_800_000_000 - 1_800_000_000 % QUARTER;
        let from = now - DAY;
        // 15-minute points for the whole day at 40 W; minute points only for the last hour, at 100 W.
        let quarter: Vec<Point> = (0..96).map(|k| pt(from + k * QUARTER, 40.0)).collect();
        let minute: Vec<Point> = (0..60)
            .map(|k| pt(now - 3600 + k * MINUTE, 100.0))
            .collect();
        let g = range_filled(&minute, &quarter, from, now, None);
        assert_eq!(g.coverage, 1.0);
        assert_eq!(g.energy_wh, 23.0 * 40.0 + 100.0);
        assert_eq!((g.min_w, g.peak_w), (Some(40.0), Some(100.0)));
        // Minute points for the whole day: the quarter hours add nothing.
        let all: Vec<Point> = (0..1440).map(|k| pt(from + k * MINUTE, 100.0)).collect();
        assert_eq!(
            range_filled(&all, &quarter, from, now, None).energy_wh,
            2400.0
        );
        // No minute points at all (just started): the quarter hours alone.
        assert_eq!(
            range_filled(&[], &quarter, from, now, None).energy_wh,
            960.0
        );
    }

    #[test]
    fn a_range() {
        // 100 W for an hour of minutes, 300 W for the next hour, the range 3 hours: two thirds covered.
        let from = NOW - 3 * 3600;
        let pts: Vec<Point> = (0..120)
            .map(|i| pt(NOW - 2 * 3600 + i * 60, if i < 60 { 100.0 } else { 300.0 }))
            .collect();
        let g = range(&pts, MINUTE, from, NOW, Some(0.25));
        assert_eq!(g.energy_wh, 400.0);
        assert_eq!(g.avg_w, Some(200.0));
        assert_eq!(g.min_w, Some(100.0));
        assert_eq!(g.peak_w, Some(330.0));
        assert_eq!(g.cost, Some(0.1));
        assert_eq!(g.coverage, 0.667);
        let none = range(&[], MINUTE, from, NOW, None);
        assert_eq!(
            (none.avg_w, none.energy_wh, none.cost, none.coverage),
            (None, 0.0, None, 0.0)
        );
    }

    #[test]
    fn the_bucket_in_progress_counts_up_to_now() {
        let now = NOW + 300;
        let pts = vec![pt(NOW, 60.0)];
        let g = range(&pts, QUARTER, now - 3600, now, None);
        assert_eq!(g.energy_wh, 5.0, "60 W for 5 minutes");
    }

    #[test]
    fn comparisons() {
        // 100 W until a day ago, 112 W since.
        let q = quarters(NOW - 15 * DAY, NOW, |t| {
            if t >= NOW - DAY { 112.0 } else { 100.0 }
        });
        let c = compare(&q, NOW, DAY);
        assert_eq!(
            (c.now_w, c.before_w, c.change),
            (Some(112.0), Some(100.0), Some(0.12))
        );
        // Half a week of history before: still compared; a day of it: not.
        let q = quarters(NOW - 11 * DAY, NOW, |_| 50.0);
        assert_eq!(compare(&q, NOW, WEEK).change, Some(0.0));
        let q = quarters(NOW - 8 * DAY, NOW, |_| 50.0);
        assert_eq!(compare(&q, NOW, WEEK).change, None);
        // Under half a watt before: no percentage.
        let q = quarters(
            NOW - 2 * DAY,
            NOW,
            |t| if t >= NOW - DAY { 5.0 } else { 0.0 },
        );
        assert_eq!(compare(&q, NOW, DAY).change, None);
    }

    #[test]
    fn daily_energy_and_the_trend() {
        // 30 days rising 2 W a day from 100 W, in London (UTC in December).
        let tz = crate::tz::zone("Europe/London").unwrap();
        let start = NOW - 40 * DAY;
        let q = quarters(start, NOW, |t| 100.0 + 2.0 * ((t - start) / DAY) as f32);
        let (t, week) = trend(&q, &[], NOW, &tz, Some(0.3));
        let days = t.days.unwrap();
        assert_eq!(days.len(), 30);
        let last = days.last().unwrap();
        assert_eq!(last.0, 1_796_688_000, "today starts at midnight");
        assert_eq!(last.3, 1.0, "today so far fully covered");
        // A full day: 24 h × its power.
        assert_eq!(days[0].1, 24.0 * days[0].2.unwrap());
        assert_eq!(t.w_per_day, Some(2.0));
        assert_eq!(t.month_kwh, Some(r(week.avg_w.unwrap() * 0.72, 2)));
        assert_eq!(t.month_cost, Some(r(t.month_kwh.unwrap() * 0.3, 2)));
    }

    #[test]
    fn days_follow_the_timezone() {
        // New York: the local day starts at 05:00 UTC in December; a summer change day is 23 hours.
        let ny = crate::tz::zone("America/New_York").unwrap();
        let q = quarters(NOW - 3 * DAY, NOW, |_| 10.0);
        let (t, _) = trend(&q, &[], NOW, &ny, None);
        let days = t.days.unwrap();
        assert_eq!(
            days.last().unwrap().0,
            1_796_706_000,
            "2026-12-08 05:00 UTC"
        );
        // 2026-11-01 is 25 hours in New York: a full day of 10 W is 250 Wh.
        let nov2 = 1_793_595_600; // 2026-11-02 05:00 UTC, the local midnight after it
        let q = quarters(nov2 - 3 * DAY, nov2 + 3600, |_| 10.0);
        let (t, _) = trend(&q, &[], nov2 + 3600, &ny, None);
        let d = t.days.unwrap();
        let change = &d[d.len() - 2];
        assert_eq!((change.1, change.3), (250.0, 1.0));
        assert_eq!(t.w_per_day, None, "fewer than 7 days");
    }

    #[test]
    fn no_negative_zero() {
        assert_eq!(serde_json::to_string(&r(-0.001, 2)).unwrap(), "0.0");
        assert_eq!(r(-0.006, 2), -0.01);
    }

    #[test]
    fn the_year_and_the_daily_list() {
        // 10 days of 10 W in the 15-minute history (from noon 10 days ago), and stored days of 100 Wh from
        // 400 days ago to 5 days ago: those inside the last 30 days are the history's, not counted twice.
        let tz = Tz::UTC;
        let q = quarters(NOW - 10 * DAY, NOW, |_| 10.0);
        let today = tz.day(NOW as i64);
        let year: Vec<YearDay> = (today - 400..=today - 5)
            .map(|d| YearDay {
                midnight: tz.day_start(d),
                wh: 100.0,
                quarters: 96,
                peak_w: 12,
            })
            .collect();
        let (t, _) = trend(&q, &year, NOW, &tz, Some(0.5));
        // 335 stored days (364 to 30 days ago) and 2400 Wh over 11 days of history.
        assert_eq!(t.year_kwh, 35.9);
        assert_eq!(t.year_days, 346);
        assert_eq!(t.year_cost, Some(17.95));
        let all = daily(&q, &year, NOW, &tz, 366);
        assert_eq!(all.len(), 336 + 11);
        assert!(all.windows(2).all(|w| w[0].0 < w[1].0), "oldest first");
        assert_eq!(
            all[0],
            DayTotal(tz.day_start(today - 365), 100.0, 4.2, 1.0, 12.0)
        );
        let last = all.last().unwrap();
        assert_eq!(
            (last.0, last.1, last.3, last.4),
            (tz.day_start(today), 120.0, 1.0, 11.0)
        );
        let week = daily(&q, &year, NOW, &tz, 7);
        assert_eq!(week.len(), 7);
        assert_eq!(week[0].0, tz.day_start(today - 6));
        assert_eq!(
            serde_json::to_string(&all[0]).unwrap(),
            format!("[{},100.0,4.2,1.0,12.0]", all[0].0)
        );
    }

    #[test]
    fn little_history_is_said() {
        let q = quarters(NOW - 2 * 3600, NOW, |_| 20.0);
        let (t, week) = trend(&q, &[], NOW, &Tz::UTC, Some(0.3));
        assert_eq!(t.days.unwrap().len(), 1, "only today, from its first point");
        assert_eq!((t.w_per_day, t.month_kwh, t.month_cost), (None, None, None));
        assert!(week.coverage < 0.5);
    }

    #[test]
    fn the_mqtt_payload() {
        let q = quarters(NOW - 15 * DAY, NOW, |t| {
            if t >= NOW - DAY { 112.0 } else { 100.0 }
        });
        let p = Points {
            range: q
                .iter()
                .filter(|p| u64::from(p.t) >= NOW - DAY)
                .copied()
                .collect(),
            res_s: QUARTER,
            quarter: q,
            year: vec![],
        };
        let s = of(&p, 24, NOW, &Tz::UTC, None);
        let j = mqtt_json(&s);
        assert_eq!(j["avg_24h"], 112.0);
        assert_eq!(j["energy_24h"], 2.688);
        assert_eq!(j["change_24h"], 12.0);
        assert_eq!(j["month_cost"], serde_json::Value::Null);
    }
}
