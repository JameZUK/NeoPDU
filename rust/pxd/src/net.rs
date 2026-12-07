//! Network settings (Settings > Network): hostname, DHCP or a static address, DNS and NTP servers.
//!
//! `/etc/rcS` applies them at boot, before pxd runs, so they're kept in their own `KEY=value` file in
//! the data directory (not in `config.json`). rcS parses it with a whitelist and never sources it.
//!
//! A change is tried once before it's kept, so a bad address can't lock anyone out:
//! 1. pxd saves it as `network.next`.
//! 2. At the next boot rcS renames that `network.trying` and uses it, with a 10-minute timer.
//! 3. Confirming it (from the new address) renames it `network.conf`, the settings used from then on.
//! 4. Unconfirmed when the timer runs out, it's renamed `network.rejected` and the unit restarts with
//!    the previous settings (`network.conf`, or the built-in `/etc/network.conf`). A trial lasts one
//!    boot: any restart before it's kept (Restart, a power cut, the watchdog) undoes it the same way.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

pub const TRIAL_S: u64 = 600;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetSettings {
    pub hostname: String,
    /// DHCP, with `address` (and its gateway and DNS) used until a lease comes; otherwise static.
    pub dhcp: bool,
    /// `a.b.c.d/prefix`.
    pub address: String,
    #[serde(default)]
    pub gateway: String,
    #[serde(default)]
    pub dns: Vec<String>,
    /// Used when DHCP doesn't name any (option 42).
    #[serde(default)]
    pub ntp: Vec<String>,
}

impl Default for NetSettings {
    fn default() -> Self {
        Self {
            hostname: "pdu".into(),
            dhcp: true,
            // As hw/install/network.conf: link-local while there's no lease.
            address: "169.254.100.100/16".into(),
            gateway: String::new(),
            dns: Vec::new(),
            ntp: Vec::new(),
        }
    }
}

fn hostname_ok(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 63
        && !h.starts_with('-')
        && !h.ends_with('-')
        && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A DNS name (for NTP servers): dot-separated hostname labels.
fn dns_name_ok(h: &str) -> bool {
    h.len() <= 253 && h.split('.').all(hostname_ok)
}

/// `a.b.c.d/prefix` → (address, prefix).
pub fn parse_cidr(s: &str) -> Option<(Ipv4Addr, u8)> {
    let (a, p) = s.split_once('/')?;
    let p: u8 = p.parse().ok()?;
    (1..=32).contains(&p).then_some(())?;
    Some((a.parse().ok()?, p))
}

fn mask(p: u8) -> u32 {
    if p == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(p))
    }
}

impl NetSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !hostname_ok(&self.hostname) {
            return Err(
                "hostname: 1-63 letters, digits and hyphens, not starting or ending with a hyphen"
                    .into(),
            );
        }
        let (a, p) = parse_cidr(&self.address)
            .ok_or("address: an IPv4 address with a prefix length, like 192.0.2.23/24")?;
        let (ai, m) = (u32::from(a), mask(p));
        if a.is_unspecified() || a.is_multicast() || a.is_broadcast() || a.is_loopback() {
            return Err("address: not usable as a host address".into());
        }
        if p <= 30 && (ai & !m == 0 || ai & !m == !m) {
            return Err(format!(
                "address: {a} is the network or broadcast address of /{p}"
            ));
        }
        if !self.gateway.is_empty() {
            let g: Ipv4Addr = self
                .gateway
                .parse()
                .map_err(|_| "gateway: an IPv4 address (or blank)".to_string())?;
            if u32::from(g) & m != ai & m {
                return Err(format!(
                    "gateway: {g} isn't in {}/{p}",
                    Ipv4Addr::from(ai & m)
                ));
            }
            if g == a {
                return Err("gateway: that's this unit's own address".into());
            }
        }
        if self.dns.len() > 3 || self.dns.iter().any(|d| d.parse::<Ipv4Addr>().is_err()) {
            return Err("DNS servers: up to 3 IPv4 addresses".into());
        }
        if self.ntp.len() > 3
            || self
                .ntp
                .iter()
                .any(|n| n.parse::<Ipv4Addr>().is_err() && !dns_name_ok(n))
        {
            return Err("NTP servers: up to 3 addresses or host names".into());
        }
        Ok(())
    }

    /// The file rcS reads. Only validated settings get here, so every value is in rcS's character
    /// whitelist.
    pub fn to_file(&self) -> String {
        format!(
            "# Network settings, written by pxd (Settings > Network). /etc/rcS reads them at boot (never sourced).\n\
             HOSTNAME={}\nDHCP={}\nADDRESS={}\nGATEWAY={}\nDNS={}\nNTP={}\n",
            self.hostname,
            if self.dhcp { "yes" } else { "no" },
            self.address,
            self.gateway,
            self.dns.join(" "),
            self.ntp.join(" "),
        )
    }

    /// Reads `to_file`'s format; also the built-in `/etc/network.conf`. Unknown keys are ignored.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut s = Self {
            hostname: String::new(),
            dhcp: true,
            address: String::new(),
            ..Default::default()
        };
        let list = |v: &str| v.split_whitespace().map(String::from).collect::<Vec<_>>();
        for line in text.lines() {
            let Some((k, v)) = line.trim().split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "HOSTNAME" => s.hostname = v.into(),
                "DHCP" => s.dhcp = v == "yes",
                "ADDRESS" => s.address = v.into(),
                "GATEWAY" => s.gateway = v.into(),
                "DNS" => s.dns = list(v),
                "NTP" => s.ntp = list(v),
                _ => {}
            }
        }
        s.validate()?;
        Ok(s)
    }
}

/// Where the settings and the live state are. On the unit: the data directory on /flash, the built-in
/// defaults in the initramfs, and what rcS, udhcpc and ntpd write to /tmp.
pub struct Net {
    pub data: PathBuf,
    pub builtin: Option<PathBuf>,
    pub run: PathBuf,
    pub iface: Option<PathBuf>,
    pub sim: bool,
}

fn read(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok()
}

fn kv(text: &str) -> std::collections::HashMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// The kernel's hostname (set by rcS). Through libc: our kernel has no /proc/sys.
pub fn hostname() -> Option<String> {
    unsafe extern "C" {
        fn gethostname(name: *mut std::ffi::c_char, len: usize) -> i32;
    }
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is valid for its length; gethostname writes at most that many bytes.
    if unsafe { gethostname(buf.as_mut_ptr().cast(), buf.len()) } != 0 {
        return None;
    }
    let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let h = String::from_utf8_lossy(&buf[..n]).trim().to_string();
    (!h.is_empty() && h != "(none)").then_some(h)
}

pub fn uptime() -> Option<u64> {
    read(Path::new("/proc/uptime"))?
        .split('.')
        .next()?
        .parse()
        .ok()
}

impl Net {
    pub fn device(data: &Path) -> Self {
        Self {
            data: data.into(),
            builtin: Some("/etc/network.conf".into()),
            run: "/tmp".into(),
            iface: Some("/sys/class/net/eth0".into()),
            sim: false,
        }
    }

    /// Development: files in the data directory, made-up live state, restarts simulated.
    pub fn sim(data: &Path) -> Self {
        let run = data.join("sim-run");
        let _ = std::fs::create_dir_all(&run);
        Self {
            data: data.into(),
            builtin: None,
            run,
            iface: None,
            sim: true,
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.data.join(name)
    }

    fn load(&self, name: &str) -> Option<NetSettings> {
        NetSettings::parse(&read(&self.file(name))?).ok()
    }

    /// The settings a normal boot uses: confirmed ones, else the built-in ones.
    pub fn saved(&self) -> NetSettings {
        self.load("network.conf")
            .or_else(|| {
                self.builtin
                    .as_deref()
                    .and_then(read)
                    .and_then(|t| NetSettings::parse(&t).ok())
            })
            .unwrap_or_default()
    }

    /// Seconds left to confirm the settings being tried, if there's a trial.
    pub fn trial_left(&self) -> Option<u64> {
        if !self.file("network.trying").exists() {
            return None;
        }
        let until: u64 = read(&self.run.join("network-trial-until"))?
            .trim()
            .parse()
            .ok()?;
        Some(until.saturating_sub(uptime()?))
    }

    pub fn get(&self) -> Value {
        let trying = self.load("network.trying");
        json!({
            "saved": self.saved(),
            "trying": trying,
            "trial_left_s": trying.as_ref().and(self.trial_left()),
            "next": self.load("network.next"),
            "rejected": self.load("network.rejected"),
            "status": self.status(),
            "trial_s": TRIAL_S,
        })
    }

    /// Save settings to be tried at the next restart.
    pub fn put(&self, s: &NetSettings) -> Result<(), String> {
        s.validate()?;
        if self.file("network.trying").exists() {
            return Err("keep or undo the settings being tried first".into());
        }
        // New settings make an earlier rejection moot.
        self.dismiss_rejected();
        let current = self.saved();
        if *s == current {
            let _ = std::fs::remove_file(self.file("network.next"));
            return Ok(());
        }
        crate::config::write_atomic(&self.file("network.next"), s.to_file().as_bytes())
    }

    pub fn discard_next(&self) {
        let _ = std::fs::remove_file(self.file("network.next"));
    }

    pub fn dismiss_rejected(&self) {
        let _ = std::fs::remove_file(self.file("network.rejected"));
    }

    /// Keep the settings being tried.
    pub fn confirm(&self) -> Result<(), String> {
        std::fs::rename(self.file("network.trying"), self.file("network.conf"))
            .map_err(|_| "no settings are being tried (the time may have run out)".to_string())?;
        let _ = std::fs::remove_file(self.run.join("network-trial-until"));
        Ok(())
    }

    /// Give up the settings being tried; the caller restarts the unit.
    pub fn undo(&self) -> Result<(), String> {
        std::fs::rename(self.file("network.trying"), self.file("network.rejected"))
            .map_err(|_| "no settings are being tried".to_string())
    }

    /// What rcS does at boot, for the simulator's restart.
    pub fn sim_boot(&self) {
        if self.file("network.trying").exists() {
            let _ = std::fs::rename(self.file("network.trying"), self.file("network.rejected"));
        }
        if self.file("network.next").exists()
            && std::fs::rename(self.file("network.next"), self.file("network.trying")).is_ok()
        {
            let until = uptime().unwrap_or(0) + TRIAL_S;
            let _ = std::fs::write(self.run.join("network-trial-until"), until.to_string());
        }
    }

    /// What the unit is using now.
    pub fn status(&self) -> Value {
        if self.sim {
            let s = self.load("network.trying").unwrap_or_else(|| self.saved());
            return json!({
                "hostname": s.hostname, "mac": "02:00:00:5e:00:01",
                "link": { "up": true, "speed_mbps": 100, "duplex": "full" },
                "source": if s.dhcp { "dhcp" } else { "static" },
                "address": if s.dhcp { "192.0.2.23/24" } else { s.address.as_str() },
                "gateway": "192.0.2.1", "dns": ["192.0.2.1"],
                "lease_s": if s.dhcp { Some(86400) } else { None }, "server": "192.0.2.1",
                "ntp": ["192.0.2.1"], "ntp_synced": true,
            });
        }
        let st = read(&self.run.join("network.state"))
            .map(|t| kv(&t))
            .unwrap_or_default();
        let iface = |f: &str| {
            self.iface
                .as_ref()
                .and_then(|d| read(&d.join(f)))
                .map(|s| s.trim().to_string())
        };
        let list = |v: Option<String>| {
            v.map(|v| v.split_whitespace().map(String::from).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let dns: Vec<String> = read(Path::new("/etc/resolv.conf"))
            .map(|t| {
                t.lines()
                    .filter_map(|l| l.strip_prefix("nameserver "))
                    .map(|s| s.trim().to_string())
                    .collect()
            })
            .unwrap_or_default();
        let get = |k: &str| st.get(k).cloned().filter(|v| !v.is_empty());
        // A lease's remaining time: udhcpc records when it got it (uptime) and for how long.
        let lease_left = match (
            get("lease").and_then(|v| v.parse::<u64>().ok()),
            get("since").and_then(|v| v.parse::<u64>().ok()),
            uptime(),
        ) {
            (Some(l), Some(s), Some(now)) => Some((s + l).saturating_sub(now)),
            _ => None,
        };
        json!({
            "hostname": hostname(),
            "mac": iface("address"),
            "link": {
                "up": iface("carrier").as_deref() == Some("1"),
                "speed_mbps": iface("speed").and_then(|s| s.parse::<i64>().ok()).filter(|&s| s > 0),
                "duplex": iface("duplex"),
            },
            "source": get("source"),
            "address": get("address"),
            "gateway": get("gateway"),
            "dns": dns,
            "lease_s": lease_left,
            "server": get("server"),
            "ntp": list(read(&self.run.join("ntp-servers"))),
            "ntp_synced": self.run.join("ntp-synced").exists(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Documentation addresses (RFC 5737).
    fn sample() -> NetSettings {
        NetSettings {
            hostname: "rack-pdu-1".into(),
            dhcp: true,
            address: "192.0.2.23/24".into(),
            gateway: "192.0.2.1".into(),
            dns: vec!["192.0.2.1".into()],
            ntp: vec!["192.0.2.1".into(), "pool.ntp.org".into()],
        }
    }

    #[test]
    fn hostname_from_libc() {
        assert!(hostname().is_some_and(|h| !h.is_empty()));
    }

    #[test]
    fn validation() {
        assert!(sample().validate().is_ok());
        let bad = |f: &dyn Fn(&mut NetSettings)| {
            let mut s = sample();
            f(&mut s);
            s.validate().is_err()
        };
        assert!(bad(&|s| s.hostname = "-desk".into()));
        assert!(bad(&|s| s.hostname = "desk;reboot".into()));
        assert!(bad(&|s| s.hostname = "a".repeat(64)));
        assert!(bad(&|s| s.address = "192.0.2.23".into()));
        assert!(
            bad(&|s| s.address = "192.0.2.0/24".into()),
            "network address"
        );
        assert!(bad(&|s| s.address = "192.0.2.255/24".into()), "broadcast");
        assert!(
            bad(&|s| s.gateway = "198.51.100.1".into()),
            "gateway off the subnet"
        );
        assert!(
            bad(&|s| s.gateway = "192.0.2.23".into()),
            "gateway = itself"
        );
        assert!(bad(&|s| s.dns = vec!["dns.example".into()]));
        assert!(bad(&|s| s.ntp = vec!["$(reboot)".into()]));
        assert!(bad(&|s| s.ntp = vec!["a".into(); 4]));
        assert!(!bad(&|s| s.gateway.clear()));
    }

    #[test]
    fn file_round_trip_and_builtin() {
        let s = sample();
        assert_eq!(NetSettings::parse(&s.to_file()).unwrap(), s);
        let builtin = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../hw/install/network.conf"),
        )
        .unwrap();
        let b = NetSettings::parse(&builtin).expect("the built-in file parses");
        assert_eq!(
            b,
            NetSettings::default(),
            "the built-in file and pxd's default agree"
        );
    }

    #[test]
    fn trial_flow() {
        let d = std::env::temp_dir().join(format!("pxd-net-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let net = Net::sim(&d);
        let mut s = net.saved();
        s.hostname = "renamed".into();
        net.put(&s).unwrap();
        assert_eq!(net.get()["next"]["hostname"], "renamed");
        // Saving what's already in use cancels a pending change.
        net.put(&net.saved()).unwrap();
        assert!(net.get()["next"].is_null());
        net.put(&s).unwrap();
        net.sim_boot();
        let g = net.get();
        assert_eq!(g["trying"]["hostname"], "renamed");
        assert!(g["trial_left_s"].as_u64().unwrap() > TRIAL_S - 5);
        assert!(net.put(&s).is_err(), "no new change during a trial");
        net.confirm().unwrap();
        assert_eq!(net.saved().hostname, "renamed");
        assert!(net.get()["trying"].is_null());
        // A restart during a trial undoes it.
        s.hostname = "restarted".into();
        net.put(&s).unwrap();
        net.sim_boot();
        assert_eq!(net.get()["trying"]["hostname"], "restarted");
        net.sim_boot();
        assert!(net.get()["trying"].is_null());
        assert_eq!(net.get()["rejected"]["hostname"], "restarted");
        assert_eq!(net.saved().hostname, "renamed");
        // Undo: back to the confirmed settings, the tried ones kept for the UI to show.
        s.hostname = "again".into();
        net.put(&s).unwrap();
        net.sim_boot();
        net.undo().unwrap();
        assert_eq!(net.saved().hostname, "renamed");
        assert_eq!(net.get()["rejected"]["hostname"], "again");
        net.put(&net.saved()).unwrap();
        assert!(net.get()["rejected"].is_null(), "saving again clears it");
        let _ = std::fs::remove_dir_all(&d);
    }
}
