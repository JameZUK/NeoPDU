//! The installed system's watchdog feeder (inittab respawns it; it replaces BusyBox `watchdog`).
//!
//! It holds `/dev/watchdog` with a 60 s timeout and feeds it every 5 s while the system is healthy, so a
//! hung kernel or user space still resets the controller (the relays keep their states). It also watches
//! pxd, which writes a heartbeat (`/tmp/pxd-alive`: "<pid> <uptime s>") every 10 s from its main loop, after
//! taking the locks the other threads share (a panic aborts pxd, so a hang is a deadlock or a stuck call):
//!
//! - a heartbeat older than `STALE` (once pxd has run `GRACE`): pxd is killed (SIGKILL); `pxd-run` starts it
//!   again, which switches nothing;
//! - a killed pxd still there after `KILL_WAIT`, or `MAX_KILLS` hangs with no healthy run between: feeding
//!   stops, and the watchdog resets the controller within 60 s;
//! - pxd stopped on purpose (`/tmp/pxd-stop`) or between starts, or a pxd that writes no heartbeat (a version
//!   from before it): fed as before.
//!
//! What it did goes to the kernel log, and to pxd's event log: a note (`/tmp/pxd-hung`; before a reset,
//! `/flash/data/pxd-hung`, as `/tmp` doesn't survive one) that the next pxd logs and removes.
//!
//! The device is never closed with the magic 'V': if this program dies, the watchdog keeps running and
//! resets the controller unless the respawned copy takes over in time.
use std::io::Write;
use std::time::Duration;

/// The hardware's timeout.
const TIMEOUT_S: i32 = 60;
const FEED_EVERY: Duration = Duration::from_secs(5);
/// A heartbeat older than this means pxd is hung...
const STALE: u64 = 90;
/// ...once it has had this long to start (history, certificates).
const GRACE: u64 = 180;
/// A killed pxd still there after this: the kernel can't stop it.
const KILL_WAIT: u64 = 30;
/// Hangs in a row (no healthy run between) before the controller is reset.
const MAX_KILLS: u32 = 3;

const ALIVE: &str = "/tmp/pxd-alive";
const STOP: &str = "/tmp/pxd-stop";
/// Notes for pxd's event log: "<unix time> <message>" a line.
const HUNG: &str = "/tmp/pxd-hung";
const HUNG_FLASH: &str = "/flash/data/pxd-hung";

#[derive(Debug, Clone, Copy, PartialEq)]
struct Pxd {
    pid: u32,
    /// Uptime (s) when it started.
    started: u64,
}

/// What one look at the system found.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Seen {
    /// Uptime (s).
    now: u64,
    /// pxd stopped on purpose.
    stop: bool,
    pxd: Option<Pxd>,
    /// The last heartbeat: (pid, uptime).
    beat: Option<(u32, u64)>,
}

#[derive(Debug, PartialEq)]
enum Act {
    Feed,
    /// Feed, and kill this pxd.
    Kill(u32, String),
    /// Stop feeding: the watchdog resets the controller.
    Reset(String),
}

#[derive(Default)]
struct Watch {
    kills: u32,
    killed: Option<(u32, u64)>,
    resetting: bool,
}

impl Watch {
    fn decide(&mut self, s: &Seen) -> Act {
        if self.resetting {
            return Act::Reset(String::new());
        }
        let Some(p) = s.pxd.filter(|_| !s.stop) else {
            return Act::Feed;
        };
        if let Some((pid, at)) = self.killed {
            if pid == p.pid {
                if s.now.saturating_sub(at) >= KILL_WAIT {
                    self.resetting = true;
                    return Act::Reset(format!(
                        "pxd ({pid}) is still there {KILL_WAIT} s after SIGKILL"
                    ));
                }
                return Act::Feed;
            }
            self.killed = None;
        }
        // A pxd that writes no heartbeat (a version from before them) isn't watched.
        let Some(at) = s.beat.filter(|b| b.0 == p.pid).map(|b| b.1) else {
            return Act::Feed;
        };
        let age = s.now.saturating_sub(at);
        let running = s.now.saturating_sub(p.started);
        if age <= STALE {
            if running > GRACE {
                self.kills = 0;
            }
            return Act::Feed;
        }
        if running <= GRACE {
            return Act::Feed;
        }
        self.kills += 1;
        if self.kills > MAX_KILLS {
            self.resetting = true;
            return Act::Reset(format!(
                "pxd hung {MAX_KILLS} times without a healthy run between"
            ));
        }
        self.killed = Some((p.pid, s.now));
        Act::Kill(
            p.pid,
            format!(
                "pxd ({}) has sent no heartbeat for {age} s: killed, pxd-run starts it again (hang {} of {MAX_KILLS})",
                p.pid, self.kills
            ),
        )
    }
}

// ---- I/O

unsafe extern "C" {
    fn ioctl(fd: i32, req: u32, ...) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn sync();
}
/// _IOWR('W', 6, int)
const WDIOC_SETTIMEOUT: u32 = 0xC004_5706;
const SIGKILL: i32 = 9;
/// USER_HZ: /proc/<pid>/stat's start time is in these.
const HZ: u64 = 100;

fn uptime() -> u64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split('.').next()?.parse().ok())
        .unwrap_or(0)
}

fn note(msg: &str) {
    // One write, one kernel log record (writeln! on a File writes each piece separately).
    let line = format!("px-watchdog: {msg}\n");
    if let Ok(mut k) = std::fs::OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = k.write_all(line.as_bytes());
    }
    eprint!("{line}");
}

/// A note for the next pxd's event log; `keep`: on the flash (when it's our read-write root), to outlive a
/// reset.
fn tell_pxd(msg: &str, keep: bool) {
    let flash = keep
        && std::fs::read_to_string("/tmp/flash-mode").is_ok_and(|m| m.trim() == "rw")
        && std::path::Path::new("/flash/data").is_dir();
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(if flash { HUNG_FLASH } else { HUNG })
    {
        let _ = f.write_all(format!("{t} {msg}\n").as_bytes());
        if flash {
            let _ = f.sync_all();
        }
    }
}

/// "<pid> <uptime>"
fn parse_beat(s: &str) -> Option<(u32, u64)> {
    let mut w = s.split_whitespace();
    Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
}

/// A process's start (uptime, s) from /proc/<pid>/stat: field 22, after the command in parentheses.
fn parse_start(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // Fields from 3 (state) on: start time is field 22, the 20th here.
    rest.split_whitespace()
        .nth(19)?
        .parse::<u64>()
        .ok()
        .map(|t| t / HZ)
}

/// pxd processes (pid, start), the one the heartbeat names first: a `pxd --about` over SSH is another.
fn find_pxd(beat: Option<(u32, u64)>) -> Option<Pxd> {
    let mut found: Vec<Pxd> = Vec::new();
    for e in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "pxd")
            && let Some(started) = std::fs::read_to_string(e.path().join("stat"))
                .ok()
                .and_then(|s| parse_start(&s))
        {
            found.push(Pxd { pid, started });
        }
    }
    found.sort_by_key(|p| (Some(p.pid) != beat.map(|b| b.0), p.started));
    found.first().copied()
}

fn look() -> Seen {
    let beat = std::fs::read_to_string(ALIVE)
        .ok()
        .and_then(|s| parse_beat(&s));
    Seen {
        now: uptime(),
        stop: std::path::Path::new(STOP).exists(),
        pxd: find_pxd(beat),
        beat,
    }
}

fn main() {
    use std::os::fd::AsRawFd;
    let mut dev = loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/watchdog")
        {
            Ok(f) => break f,
            Err(e) => {
                note(&format!("/dev/watchdog: {e}; trying again in 10 s"));
                std::thread::sleep(Duration::from_secs(10));
            }
        }
    };
    let mut t: i32 = TIMEOUT_S;
    // SAFETY: WDIOC_SETTIMEOUT reads and writes one int, which `t` is.
    if unsafe { ioctl(dev.as_raw_fd(), WDIOC_SETTIMEOUT, &mut t as *mut i32) } != 0 {
        note("couldn't set the timeout: the driver's stays");
    }
    note(&format!(
        "watchdog {t} s, fed every {} s while pxd is healthy (restarted after {STALE} s without a heartbeat)",
        FEED_EVERY.as_secs()
    ));
    let mut w = Watch::default();
    loop {
        match w.decide(&look()) {
            Act::Feed => {
                let _ = dev.write_all(b"k");
            }
            Act::Kill(pid, why) => {
                note(&why);
                tell_pxd(&why, false);
                // SAFETY: kill(2) with a pid and a signal number.
                unsafe { kill(pid as i32, SIGKILL) };
                let _ = dev.write_all(b"k");
            }
            Act::Reset(why) => {
                if !why.is_empty() {
                    note(&format!(
                        "{why}: no longer feeding the watchdog, the controller resets within {t} s (the relays keep their states)"
                    ));
                    tell_pxd(&format!("{why}: the controller was reset"), true);
                    // SAFETY: sync(2) takes nothing.
                    unsafe { sync() };
                }
            }
        }
        std::thread::sleep(FEED_EVERY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(now: u64, pid: u32, started: u64, beat: Option<u64>) -> Seen {
        Seen {
            now,
            stop: false,
            pxd: Some(Pxd { pid, started }),
            beat: beat.map(|b| (pid, b)),
        }
    }

    #[test]
    fn parses_proc_and_the_heartbeat() {
        let stat =
            "1234 (pxd) S 80 80 80 0 -1 4194560 1013 0 0 0 52 31 0 0 20 0 6 0 507 30212096 1420";
        assert_eq!(parse_start(stat), Some(5));
        // A command with spaces and parentheses.
        let odd = "77 (a) b (c)) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 12345 0 0";
        assert_eq!(parse_start(odd), Some(123));
        assert_eq!(parse_beat("1234 5678\n"), Some((1234, 5678)));
        assert_eq!(parse_beat("1234"), None);
    }

    #[test]
    fn a_healthy_or_stopped_pxd_is_fed() {
        let mut w = Watch::default();
        assert_eq!(w.decide(&seen(1000, 7, 10, Some(995))), Act::Feed);
        // No pxd (between starts), or stopped on purpose with a stale heartbeat.
        assert_eq!(
            w.decide(&Seen {
                now: 1000,
                ..Seen::default()
            }),
            Act::Feed
        );
        let mut s = seen(1000, 7, 10, Some(100));
        s.stop = true;
        assert_eq!(w.decide(&s), Act::Feed);
        // A pxd without heartbeats (an older version) isn't watched.
        assert_eq!(w.decide(&seen(5000, 7, 10, None)), Act::Feed);
        // The last heartbeat was another pxd's: not this one's.
        let mut s = seen(5000, 8, 4000, None);
        s.beat = Some((7, 100));
        assert_eq!(w.decide(&s), Act::Feed);
    }

    #[test]
    fn a_hung_pxd_is_killed_after_its_grace() {
        let mut w = Watch::default();
        // Starting slowly: its first heartbeat, then nothing, but within GRACE.
        assert_eq!(w.decide(&seen(150, 7, 10, Some(11))), Act::Feed);
        assert!(matches!(
            w.decide(&seen(200, 7, 10, Some(11))),
            Act::Kill(7, _)
        ));
        // Gone and restarted: fed again.
        assert_eq!(w.decide(&seen(215, 9, 212, Some(213))), Act::Feed);
    }

    #[test]
    fn a_pxd_that_will_not_die_resets() {
        let mut w = Watch::default();
        assert!(matches!(
            w.decide(&seen(1000, 7, 10, Some(800))),
            Act::Kill(7, _)
        ));
        assert_eq!(w.decide(&seen(1020, 7, 10, Some(800))), Act::Feed);
        assert!(
            matches!(w.decide(&seen(1030, 7, 10, Some(800))), Act::Reset(r) if r.contains("SIGKILL"))
        );
        // And stays resetting.
        assert!(matches!(
            w.decide(&seen(1035, 9, 1032, Some(1034))),
            Act::Reset(_)
        ));
    }

    #[test]
    fn repeated_hangs_reset_and_a_healthy_run_clears_them() {
        let mut w = Watch::default();
        let mut start = 10;
        let mut pid = 100;
        for _ in 0..MAX_KILLS {
            let hung = start + GRACE + STALE + 5;
            assert!(matches!(
                w.decide(&seen(hung, pid, start, Some(start + 1))),
                Act::Kill(..)
            ));
            start = hung + 10;
            pid += 1;
            // The next one's first heartbeat isn't a healthy run yet.
            assert_eq!(
                w.decide(&seen(start + 1, pid, start, Some(start + 1))),
                Act::Feed
            );
        }
        let hung = start + GRACE + STALE + 5;
        assert!(
            matches!(w.decide(&seen(hung, pid, start, Some(start + 1))), Act::Reset(r) if r.contains("times"))
        );

        // A run healthy past its grace clears the count.
        let mut w = Watch::default();
        assert!(matches!(
            w.decide(&seen(400, 7, 10, Some(100))),
            Act::Kill(..)
        ));
        assert_eq!(w.decide(&seen(700, 8, 410, Some(695))), Act::Feed);
        assert_eq!(w.kills, 0);
    }
}
