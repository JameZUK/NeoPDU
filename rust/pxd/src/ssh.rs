//! The SSH server (Dropbear, key only), switched on and off in the web UI (Settings › SSH).
//!
//! pxd keeps the setting and the keys; `/etc/sshd-run` (respawned by init) starts and stops Dropbear
//! to match, within two seconds. Files (on the unit):
//! - `/flash/data/ssh.conf` (`ENABLED=yes|no`): the setting, which rcS reads at boot. None saved: the
//!   image's own, `/etc/ssh.conf` (on in an image built with keys, off in one without; an image
//!   without that file: on).
//! - `/tmp/ssh-on`: Dropbear should run. rcS makes it at boot from the setting; pxd keeps it in step.
//! - `/tmp/ssh-until`: the uptime (s) at which SSH turned on "for a while" goes off again. sshd-run
//!   enforces it, so it holds even if pxd isn't running; a restart ends it too (`/tmp` is RAM).
//! - `/tmp/pxd-failing`: pxd-run's flag when pxd keeps exiting. SSH then runs whatever the setting,
//!   as the way in; pxd removes the flag once it has run for two minutes.
//! - `/flash/data/authorized_keys`: the keys, copied to `/root/.ssh/authorized_keys` at boot. None
//!   saved yet: the ones built into the firmware image are in effect, if it has any.
//! - The host key: the image's, or the unit's own, made at its first start (`/etc/sshd-run`).
use base64ct::{Base64, Base64Unpadded, Encoding};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Key types our Dropbear (2020.81) accepts.
const TYPES: [&str; 5] = [
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];
pub const MAX_KEYS: usize = 16;
/// The longest "on for a while": a day.
pub const MAX_MINUTES: u32 = 24 * 60;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Key {
    /// Short id for the API (hex of the first 8 bytes of the key's SHA-256).
    pub id: String,
    /// "Ed25519", "ECDSA P-256", "RSA 3072", or "unrecognised" for a line pxd can't read (kept as is).
    pub kind: String,
    pub comment: String,
    /// As `ssh-keygen -l` shows it: `SHA256:` and unpadded base64.
    pub fingerprint: String,
    #[serde(skip)]
    line: String,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// An SSH wire-format string at `*at`: its bytes, and `*at` moved past it.
fn ssh_string<'a>(blob: &'a [u8], at: &mut usize) -> Option<&'a [u8]> {
    let len = u32::from_be_bytes(blob.get(*at..*at + 4)?.try_into().ok()?) as usize;
    let s = blob.get(*at + 4..(*at + 4).checked_add(len)?)?;
    *at += 4 + len;
    Some(s)
}

fn rsa_bits(blob: &[u8]) -> Option<usize> {
    let mut at = 0;
    ssh_string(blob, &mut at)?; // type
    ssh_string(blob, &mut at)?; // e
    let n = ssh_string(blob, &mut at)?;
    let i = n.iter().position(|&b| b != 0)?;
    Some((n.len() - i) * 8 - n[i].leading_zeros() as usize)
}

/// One `authorized_keys` line: `type base64 [comment]`. Options before the type aren't supported.
pub fn parse_key(line: &str) -> Result<Key, String> {
    let mut it = line.split_whitespace();
    let t = it.next().ok_or("empty")?;
    if !TYPES.contains(&t) {
        return Err(format!(
            "not a public key type this SSH server accepts ({}); options before the key aren't supported",
            TYPES.join(", ")
        ));
    }
    let b64 = it.next().ok_or("the key data is missing")?;
    let blob = Base64::decode_vec(b64).map_err(|_| "the key data isn't valid base64")?;
    if blob.len() > 2048 {
        return Err("the key is too long".into());
    }
    let mut at = 0;
    if ssh_string(&blob, &mut at) != Some(t.as_bytes()) {
        return Err(
            "the key data doesn't match its type (a private key, or a damaged copy?)".into(),
        );
    }
    let kind = match t {
        "ssh-ed25519" => "Ed25519".to_string(),
        "ssh-rsa" => {
            let bits = rsa_bits(&blob).ok_or("the RSA key data is damaged")?;
            if bits < 2048 {
                return Err(format!(
                    "an RSA key of {bits} bits is too weak: use 2048 or more, or Ed25519"
                ));
            }
            format!("RSA {bits}")
        }
        _ => format!("ECDSA P-{}", &t[t.len() - 3..]),
    };
    let comment: String = it
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    let digest = Sha256::digest(&blob);
    let line = if comment.is_empty() {
        format!("{t} {b64}")
    } else {
        format!("{t} {b64} {comment}")
    };
    Ok(Key {
        id: hex(&digest[..8]),
        kind,
        comment,
        fingerprint: format!("SHA256:{}", Base64Unpadded::encode_string(&digest)),
        line,
    })
}

/// Lines from a backup: each a key pxd can read, no repeats, at most `MAX_KEYS`.
pub fn check_keys(lines: &[String]) -> Result<Vec<Key>, String> {
    if lines.len() > MAX_KEYS {
        return Err(format!("at most {MAX_KEYS} SSH keys"));
    }
    let mut keys: Vec<Key> = Vec::new();
    for l in lines {
        let k = parse_key(l.trim()).map_err(|e| format!("an SSH key: {e}"))?;
        if keys.iter().any(|x| x.id == k.id) {
            return Err("an SSH key is there twice".into());
        }
        keys.push(k);
    }
    Ok(keys)
}

fn parse_file(text: &str) -> Vec<Key> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            parse_key(l).unwrap_or_else(|_| Key {
                id: hex(&Sha256::digest(l.as_bytes())[..8]),
                kind: "unrecognised".into(),
                comment: l.chars().filter(|c| !c.is_control()).take(60).collect(),
                fingerprint: String::new(),
                line: l.to_string(),
            })
        })
        .collect()
}

/// Write `data` to `path` by way of a temporary file, mode 0600 before it has any content.
pub(crate) fn write_private(path: &Path, data: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let err = |e: std::io::Error| format!("{}: {e}", tmp.display());
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(err)?;
    f.write_all(data).and_then(|_| f.sync_all()).map_err(err)?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

pub struct Ssh {
    /// Where the setting and the saved keys live (`/flash/data`).
    data: PathBuf,
    /// The live flags (`/tmp`).
    run: PathBuf,
    /// The keys Dropbear reads (`/root/.ssh/authorized_keys`).
    live_keys: PathBuf,
    /// The image's setting (`/etc/ssh.conf`), in effect while none is saved.
    builtin: Option<PathBuf>,
    sim: bool,
}

/// What a PUT asks for.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Want {
    pub enabled: bool,
    /// With `enabled`: on for this many minutes only, the setting left as it is.
    #[serde(default)]
    pub minutes: Option<u32>,
}

impl Ssh {
    pub fn device(data: &Path) -> Self {
        Self {
            data: data.into(),
            run: "/tmp".into(),
            live_keys: "/root/.ssh/authorized_keys".into(),
            builtin: Some("/etc/ssh.conf".into()),
            sim: false,
        }
    }

    /// Development: the flags in the data directory, with a made-up built-in key.
    pub fn sim(data: &Path) -> Self {
        let run = data.join("sim-run");
        let _ = std::fs::create_dir_all(&run);
        let s = Self {
            data: data.into(),
            live_keys: run.join("authorized_keys"),
            run,
            builtin: None,
            sim: true,
        };
        if !s.live_keys.exists() {
            let saved = std::fs::read(s.data.join("authorized_keys")).unwrap_or_else(|_| {
                b"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJ8Sl6t0Q6PzwCz0JX9T37Eyj6QqHtMI+vCaUJBeq52c sim-builtin\n"
                    .to_vec()
            });
            let _ = write_private(&s.live_keys, &saved);
            if !s.enabled() {
                let _ = std::fs::remove_file(s.run.join("ssh-on"));
            } else {
                let _ = std::fs::write(s.run.join("ssh-on"), "");
            }
        }
        s
    }

    fn flag(&self, name: &str) -> PathBuf {
        self.run.join(name)
    }

    /// The setting: the saved one, else the image's, else on (as rcS decides at boot).
    pub fn enabled(&self) -> bool {
        let read = |p: &Path| std::fs::read_to_string(p).ok();
        read(&self.data.join("ssh.conf"))
            .or_else(|| self.builtin.as_deref().and_then(read))
            .is_none_or(|t| !t.lines().any(|l| l.trim() == "ENABLED=no"))
    }

    /// Seconds left of "on for a while", if that's what it is.
    pub fn until_left(&self) -> Option<u64> {
        let until: u64 = std::fs::read_to_string(self.flag("ssh-until"))
            .ok()?
            .trim()
            .parse()
            .ok()?;
        let now = crate::net::uptime()?;
        if now >= until {
            // sshd-run ends it on the unit; the simulator has no sshd-run.
            if self.sim {
                let _ = std::fs::remove_file(self.flag("ssh-until"));
                let _ = std::fs::remove_file(self.flag("ssh-on"));
            }
            return None;
        }
        self.flag("ssh-on").exists().then_some(until - now)
    }

    /// Dropbear processes: the server and one per open session.
    fn processes(&self) -> usize {
        if self.sim {
            return usize::from(self.flag("ssh-on").exists());
        }
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return 0;
        };
        dir.flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            })
            .filter(|e| {
                std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "dropbear")
            })
            .count()
    }

    pub fn keys(&self) -> Vec<Key> {
        parse_file(&std::fs::read_to_string(&self.live_keys).unwrap_or_default())
    }

    pub fn get(&self) -> Value {
        let until = self.until_left();
        let n = self.processes();
        json!({
            "enabled": self.enabled(),
            "on": self.flag("ssh-on").exists(),
            "until_left_s": until,
            "rescue": self.flag("pxd-failing").exists(),
            "running": n > 0,
            "sessions": n.saturating_sub(1),
            "keys": self.keys(),
            "keys_saved": self.data.join("authorized_keys").exists(),
            "port": 22,
            "max_minutes": MAX_MINUTES,
        })
    }

    pub fn set(&self, w: &Want) -> Result<(), String> {
        let on = self.flag("ssh-on");
        let until = self.flag("ssh-until");
        let touch = |p: &Path| std::fs::write(p, "").map_err(|e| format!("{}: {e}", p.display()));
        match (w.enabled, w.minutes) {
            (false, Some(_)) => return Err("minutes only go with enabled: true".into()),
            (true, Some(m)) => {
                if m == 0 || m > MAX_MINUTES {
                    return Err(format!("minutes: 1 to {MAX_MINUTES}"));
                }
                let now = crate::net::uptime().ok_or("no uptime")?;
                std::fs::write(&until, format!("{}\n", now + u64::from(m) * 60))
                    .map_err(|e| format!("{}: {e}", until.display()))?;
                touch(&on)?;
            }
            (true, None) => {
                write_private(&self.data.join("ssh.conf"), b"ENABLED=yes\n")?;
                let _ = std::fs::remove_file(&until);
                touch(&on)?;
            }
            (false, None) => {
                write_private(&self.data.join("ssh.conf"), b"ENABLED=no\n")?;
                let _ = std::fs::remove_file(&until);
                let _ = std::fs::remove_file(&on);
            }
        }
        Ok(())
    }

    fn save_keys(&self, keys: &[Key]) -> Result<(), String> {
        let text: String = keys.iter().map(|k| format!("{}\n", k.line)).collect();
        write_private(&self.data.join("authorized_keys"), text.as_bytes())?;
        write_private(&self.live_keys, text.as_bytes())
    }

    pub fn add_key(&self, line: &str) -> Result<Key, String> {
        let line = line.trim();
        if line.lines().count() != 1 {
            return Err("one key at a time, on one line".into());
        }
        let k = parse_key(line)?;
        let mut keys = self.keys();
        if keys.iter().any(|x| x.id == k.id) {
            return Err("that key is already there".into());
        }
        if keys.len() >= MAX_KEYS {
            return Err(format!("at most {MAX_KEYS} keys"));
        }
        keys.push(k.clone());
        self.save_keys(&keys)?;
        Ok(k)
    }

    /// The saved keys, as lines: for a backup.
    pub fn key_lines(&self) -> Vec<String> {
        self.keys().into_iter().map(|k| k.line).collect()
    }

    /// Replace every key with these lines (each a key pxd can read, no repeats).
    pub fn replace_keys(&self, lines: &[String]) -> Result<(), String> {
        let keys = check_keys(lines)?;
        self.save_keys(&keys)
    }

    pub fn remove_key(&self, id: &str) -> Result<Key, String> {
        let mut keys = self.keys();
        let i = keys.iter().position(|k| k.id == id).ok_or("no such key")?;
        let k = keys.remove(i);
        self.save_keys(&keys)?;
        Ok(k)
    }

    /// Something only a shell can fix (an unreadable user database): SSH on whatever its setting,
    /// as when pxd keeps failing, until pxd next starts healthy.
    pub fn rescue(&self) {
        if std::fs::write(self.flag("pxd-failing"), b"").is_ok() {
            eprintln!("pxd: SSH on whatever its setting, to repair this");
        }
    }

    /// pxd has run for a while: SSH goes back to its setting (see `/tmp/pxd-failing` above).
    pub fn pxd_healthy(&self) {
        if std::fs::remove_file(self.flag("pxd-failing")).is_ok() {
            eprintln!("pxd: running steadily: SSH back to its setting");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEunqiVC0ZSBMEhpAnMs6CqnFVlIu/MeEWCx2b7aR19H a@b";
    const RSA: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABgQC0oXHKvkfu43WLkqySrGvKzC1o3QUr9SvTthgbTkLNTs/X3N00edD/TEVns/yGkPO1uXO2qBHZKYSXEWp7LiaroJPCVMldbt4r25iwQGZrZ5BSpK58FZPmsk+bwfpe4RF63O05xwXyar4lpH7iiSKr5CWK1ZQkG7KKhnj0h+fJ6I+xbI19IafFyKkP1nhU+pGK80ikxeX9P1+YhFfysNbCC2znKDmIiNkdSenqrVPqYuksxsQYqFb0oqAXM3kBikTuAIpLipwjpHdtUhZIkdZQgd9gI69Z15vFHggr4ytMpJan8X3C/6zS7Oy/bLuubCd19F/XcNGVW+eo2X9P7DuEA0GFJfBYbD1Bd7+iW842PdMq7DMH5B8+RlKrsx4IxAEaTtCZ+333UuMozKu9Hs1DP4q9W50wTPdm+/5JdIgSVkuFn4H2ZHin+3IATTtbJcXP8RvwD1FZ7IhVXoJ/q0I3iIPtuP0UepGiRX8WXUGri8tBvt8wXQRtjqSEli/n56k= r";

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pxd-ssh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn keys_parse_like_ssh_keygen() {
        let k = parse_key(ED).unwrap();
        assert_eq!(k.kind, "Ed25519");
        assert_eq!(k.comment, "a@b");
        // ssh-keygen -lf on the same line.
        assert_eq!(
            k.fingerprint,
            "SHA256:e9H6kG6wNDqzPfJb5KVD4QvcXKp6Tgvfj03m4xmtQ3A"
        );
        let r = parse_key(RSA).unwrap();
        assert_eq!(
            (r.kind.as_str(), r.fingerprint.as_str()),
            (
                "RSA 3072",
                "SHA256:0bwOMdAaicb4urr7X2FwjnaJBrtcaCZ68BCJfYr+yLU"
            )
        );
        assert!(parse_key("ssh-dss AAAA x").is_err());
        assert!(parse_key("from=\"x\" ssh-ed25519 AAAA").is_err());
        assert!(parse_key("ssh-ed25519 !!!").is_err());
        // An RSA blob under the ed25519 name.
        assert!(parse_key("ssh-ed25519 AAAAB3NzaC1yc2EAAAADAQABAAAAAQC7").is_err());
    }

    #[test]
    fn rsa_bits_and_minimum() {
        // A 1024-bit modulus (made up): type, e = 65537, n with a leading zero byte.
        let mut blob = Vec::new();
        for part in [
            b"ssh-rsa".to_vec(),
            vec![1, 0, 1],
            [vec![0u8], vec![0xc5; 128]].concat(),
        ] {
            blob.extend((part.len() as u32).to_be_bytes());
            blob.extend(part);
        }
        assert_eq!(rsa_bits(&blob), Some(1024));
        let line = format!("ssh-rsa {}", Base64::encode_string(&blob));
        assert!(parse_key(&line).unwrap_err().contains("too weak"));
    }

    #[test]
    fn setting_flags_and_keys() {
        let d = tmp("flow");
        let s = Ssh::sim(&d);
        assert!(s.enabled() && s.flag("ssh-on").exists());
        assert_eq!(s.keys().len(), 1);
        s.set(&Want {
            enabled: false,
            minutes: None,
        })
        .unwrap();
        assert!(!s.enabled() && !s.flag("ssh-on").exists());
        s.set(&Want {
            enabled: true,
            minutes: Some(30),
        })
        .unwrap();
        assert!(!s.enabled(), "a while doesn't change the setting");
        let left = s.until_left().unwrap();
        assert!((1790..=1800).contains(&left), "{left}");
        assert!(
            s.set(&Want {
                enabled: true,
                minutes: Some(0)
            })
            .is_err()
        );
        assert!(
            s.set(&Want {
                enabled: false,
                minutes: Some(5)
            })
            .is_err()
        );
        s.set(&Want {
            enabled: true,
            minutes: None,
        })
        .unwrap();
        assert!(s.enabled() && s.until_left().is_none());

        let k = s.add_key(ED).unwrap();
        assert!(s.add_key(ED).is_err(), "duplicate");
        assert_eq!(s.keys().len(), 2);
        let saved = std::fs::read_to_string(d.join("authorized_keys")).unwrap();
        assert!(saved.ends_with("a@b\n"));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(d.join("authorized_keys"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        s.remove_key(&k.id).unwrap();
        assert_eq!(s.keys().len(), 1);
        assert!(s.remove_key("nope").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_image_decides_until_a_setting_is_saved() {
        let d = tmp("builtin");
        let image = d.join("image-ssh.conf");
        let mut s = Ssh::sim(&d);
        s.builtin = Some(image.clone());
        assert!(s.enabled(), "an image without the file: on");
        std::fs::write(&image, "ENABLED=no\n").unwrap();
        assert!(!s.enabled(), "an image built without keys: off");
        std::fs::write(&image, "ENABLED=yes\n").unwrap();
        assert!(s.enabled(), "an image built with keys: on");
        std::fs::write(d.join("ssh.conf"), "ENABLED=no\n").unwrap();
        assert!(!s.enabled(), "a saved setting wins");
        let _ = std::fs::remove_dir_all(&d);
    }
}
