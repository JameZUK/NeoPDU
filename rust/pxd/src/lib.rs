//! pxd: NeoPDU's daemon.
//!
//! - [`bus`]: the relay-board bus (trait), with the serial implementation ([`serial`]) and an
//!   in-process simulator ([`sim`]) for development on the host.
//! - [`engine`]: the bus thread: polling, metering, verified switching, cycling, sequencing.
//! - [`model`]: state as the API sees it. [`config`]: persistent settings.
//! - [`http`], [`api`], [`auth`]: the web server, the REST API with SSE, users/sessions/tokens.
//! - [`net`]: network settings, tried once before they're kept.
//! - [`ssh`]: the SSH server setting and its keys.
//! - [`onewire`], [`sensors`]: external 1-Wire sensors, as stock's.
//! - [`backup`]: configuration backup and restore (the file format, sealing, differences).
//! - [`notify`]: events to a syslog server and by email.
//! - [`update`]: firmware updates of pxd and the web UI (the file format, the trial).
pub mod about;
pub mod api;
pub mod apidoc;
pub mod auth;
pub mod backup;
pub mod beeper;
pub mod bus;
pub mod config;
pub mod console;
pub mod daily;
pub mod engine;
pub mod eventlog;
pub mod hardware;
pub mod history;
pub mod http;
pub mod mfa;
pub mod model;
pub mod mqtt;
pub mod net;
pub mod notify;
pub mod onewire;
pub mod outbound;
pub mod panel;
mod rng;
pub mod sensors;
pub mod serial;
pub mod sim;
pub mod ssh;
pub mod stats;
pub mod stock;
pub mod sysupdate;
pub mod tls;
pub mod tz;
mod tz_table;
pub mod update;

/// A Unix time as UTC calendar parts: (year, month 1-12, day 1-31, hour, minute, second, weekday 0 =
/// Sunday). Howard Hinnant's `civil_from_days`.
pub fn civil(unix: u64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let (days, s) = ((unix / 86400) as i64, unix % 86400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    let weekday = (days + 4).rem_euclid(7) as u32;
    (
        year,
        month,
        day,
        (s / 3600) as u32,
        (s % 3600 / 60) as u32,
        (s % 60) as u32,
        weekday,
    )
}

/// Set by SIGTERM or SIGINT, or by pxd itself (a firmware update): the main loop saves and exits within a
/// second, and `pxd-run` starts pxd again.
pub static TERMINATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Seconds since the Unix epoch (the RTC sets the clock at boot).
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
