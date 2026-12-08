//! The serial console's setting and what it means at the moment someone presses Enter on the front port.
//!
//! pxd writes the setting (Settings › SSH and console in the web UI) to `/flash/data/console.conf`:
//! ```text
//! MODE=off|password|open
//! HASH=<the console password: an Argon2id PHC string>
//! ```
//! `HASH` is there only once a password is set, and it stays when the mode changes. No file: off.
//!
//! `/sbin/px-console` (`main.rs`, on ttyS0 from inittab) reads it at every Enter. It goes by the setting while
//! NeoPDU runs normally. When it doesn't, the console is the way back, whatever the setting: a password first if
//! one is set and readable, else a shell. That's when:
//! - pxd keeps failing (`/tmp/pxd-failing`, pxd-run's; also pxd's own when its user database can't be read):
//!   the same flag that turns SSH on whatever its setting;
//! - the flash isn't mounted (`/tmp/flash-mode` isn't `rw` or `ro`): no setting can be read;
//! - the setting can't be read or makes no sense.
use argon2::{Argon2, PasswordHash, PasswordVerifier};

/// The setting's file, in pxd's data directory.
pub const CONF: &str = "console.conf";
/// pxd-run's flag: pxd keeps failing.
pub const FAILING: &str = "/tmp/pxd-failing";
/// What happened on the console, for pxd's event log: "<unix time> <message>" a line.
pub const NOTES: &str = "/tmp/pxd-console";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Nothing but kernel messages (and the way back when NeoPDU fails to start).
    Off,
    /// A root shell after the console password.
    Password,
    /// A root shell for whoever presses Enter.
    Open,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Password => "password",
            Mode::Open => "open",
        }
    }

    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "off" => Some(Mode::Off),
            "password" => Some(Mode::Password),
            "open" => Some(Mode::Open),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    pub mode: Mode,
    /// The console password's hash, if one is set.
    pub hash: Option<String>,
}

impl Default for Setting {
    /// What a unit with nothing saved does.
    fn default() -> Self {
        Setting {
            mode: Mode::Off,
            hash: None,
        }
    }
}

impl Setting {
    pub fn parse(text: &str) -> Result<Setting, String> {
        let (mut mode, mut hash) = (None, None);
        for l in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            match l.split_once('=') {
                Some(("MODE", v)) => mode = Some(Mode::parse(v).ok_or(format!("MODE={v}?"))?),
                Some(("HASH", v)) => {
                    PasswordHash::new(v).map_err(|e| format!("HASH: {e}"))?;
                    hash = Some(v.to_string());
                }
                _ => return Err(format!("{l}?")),
            }
        }
        let s = Setting {
            mode: mode.ok_or("no MODE")?,
            hash,
        };
        if s.mode == Mode::Password && s.hash.is_none() {
            return Err("MODE=password without a HASH".into());
        }
        Ok(s)
    }

    pub fn to_text(&self) -> String {
        let mut t = format!("MODE={}\n", self.mode.as_str());
        if let Some(h) = &self.hash {
            t += &format!("HASH={h}\n");
        }
        t
    }
}

/// What the console offers when someone presses Enter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    Shell,
    /// A shell after the password with this hash.
    Password(String),
    Closed,
}

/// The setting as read (`Ok(None)`: none saved), and whether NeoPDU is failing (see the module's notes):
/// what the console does, and why when that isn't the setting.
pub fn decide(
    read: Result<Option<Setting>, String>,
    failing: Option<&str>,
) -> (Access, Option<String>) {
    let why = match (&read, failing) {
        (_, Some(f)) => f.to_string(),
        (Err(e), None) => format!("its setting can't be read ({e})"),
        (Ok(s), None) => {
            let s = s.clone().unwrap_or_default();
            let a = match s.mode {
                Mode::Off => Access::Closed,
                Mode::Password => Access::Password(s.hash.unwrap_or_default()),
                Mode::Open => Access::Shell,
            };
            return (a, None);
        }
    };
    match read {
        Ok(Some(Setting { hash: Some(h), .. })) => (
            Access::Password(h),
            Some(format!(
                "{why}: the console is on, with its password, as the way back"
            )),
        ),
        _ => (
            Access::Shell,
            Some(format!("{why}: the console is open, as the way back")),
        ),
    }
}

/// Whether `password` is the one `hash` was made from (its parameters are in the hash).
pub fn verify(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::password_hash::{PasswordHasher, SaltString};

    fn hash(pw: &str) -> String {
        let salt = SaltString::encode_b64(b"0123456789abcdef").unwrap();
        let a = Argon2::new(
            argon2::Algorithm::Argon2id,
            argon2::Version::V0x13,
            argon2::Params::new(1536, 2, 1, None).unwrap(),
        );
        a.hash_password(pw.as_bytes(), &salt).unwrap().to_string()
    }

    #[test]
    fn setting_round_trip_and_refusals() {
        let h = hash("correct horse");
        let s = Setting {
            mode: Mode::Password,
            hash: Some(h.clone()),
        };
        assert_eq!(Setting::parse(&s.to_text()), Ok(s));
        assert_eq!(
            Setting::parse("MODE=off\n").unwrap(),
            Setting {
                mode: Mode::Off,
                hash: None
            }
        );
        assert!(Setting::parse("MODE=password\n").is_err());
        assert!(Setting::parse("MODE=sometimes\n").is_err());
        assert!(Setting::parse("HASH=x\nMODE=off\n").is_err());
        assert!(Setting::parse("MODE=open\nEXTRA=1\n").is_err());
        assert!(Setting::parse("").is_err());
    }

    #[test]
    fn verify_uses_the_hash_parameters() {
        let h = hash("correct horse");
        assert!(verify(&h, "correct horse"));
        assert!(!verify(&h, "correct horsE"));
        assert!(!verify("not a hash", "correct horse"));
        assert!(!verify("", ""));
    }

    #[test]
    fn decide_by_setting_while_healthy() {
        let h = hash("pw-pw-pw-pw");
        let set = |mode, hash: Option<&str>| {
            Ok(Some(Setting {
                mode,
                hash: hash.map(str::to_string),
            }))
        };
        assert_eq!(decide(Ok(None), None), (Access::Closed, None));
        assert_eq!(
            decide(set(Mode::Off, Some(&h)), None),
            (Access::Closed, None)
        );
        assert_eq!(
            decide(set(Mode::Open, Some(&h)), None),
            (Access::Shell, None)
        );
        assert_eq!(
            decide(set(Mode::Password, Some(&h)), None),
            (Access::Password(h.clone()), None)
        );
    }

    #[test]
    fn decide_the_way_back() {
        let h = hash("pw-pw-pw-pw");
        let failing = Some("NeoPDU keeps failing to start");
        // Off, with a password set: the password.
        let (a, why) = decide(
            Ok(Some(Setting {
                mode: Mode::Off,
                hash: Some(h.clone()),
            })),
            failing,
        );
        assert_eq!(a, Access::Password(h));
        assert!(why.unwrap().contains("with its password"));
        // Off, none set; nothing saved; an unreadable setting: open.
        for read in [
            Ok(Some(Setting::default())),
            Ok(None),
            Err("MODE=?".to_string()),
        ] {
            assert_eq!(decide(read, failing).0, Access::Shell);
        }
        let (a, why) = decide(Err("bad".into()), None);
        assert_eq!(a, Access::Shell);
        assert!(why.unwrap().contains("can't be read (bad)"));
    }
}
