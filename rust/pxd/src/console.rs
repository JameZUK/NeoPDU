//! The serial console (the front RJ-45 port): its setting, in Settings › SSH and console. pxd keeps it in
//! `/flash/data/console.conf`; `/sbin/px-console` (`rust/px-console`, the whole scheme) reads it each time someone
//! presses Enter there:
//! - **off** (nothing saved means off): nothing but the kernel's messages;
//! - **password**: a root shell after the console password;
//! - **open**: a root shell for whoever presses Enter.
//!
//! When NeoPDU fails to start (pxd keeps failing, `/tmp/pxd-failing`, or the flash or the setting can't be read),
//! the console is the way back whatever the setting: the password first if one is set, else a shell. The password
//! is kept when the mode changes, so it still guards that.
use px_console::{CONF, Mode, Setting};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Console {
    /// Where the setting lives (`/flash/data`).
    data: PathBuf,
    /// pxd-run's "pxd keeps failing" flag.
    failing: PathBuf,
}

/// What a PUT asks for.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Want {
    pub mode: String,
    /// A new console password (8 to 128 characters, as an account's); none: the one set stays.
    #[serde(default)]
    pub password: Option<String>,
}

impl Console {
    pub fn device(data: &Path) -> Self {
        Self {
            data: data.into(),
            failing: px_console::FAILING.into(),
        }
    }

    /// Development: the flag beside SSH's (`Ssh::sim`).
    pub fn sim(data: &Path) -> Self {
        Self {
            data: data.into(),
            failing: data.join("sim-run").join("pxd-failing"),
        }
    }

    fn path(&self) -> PathBuf {
        self.data.join(CONF)
    }

    /// The saved setting; off when none is saved.
    pub fn setting(&self) -> Result<Setting, String> {
        match std::fs::read_to_string(self.path()) {
            Ok(t) => Setting::parse(&t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Setting::default()),
            Err(e) => Err(format!("{}: {e}", self.path().display())),
        }
    }

    pub fn get(&self) -> Value {
        let (s, error) = match self.setting() {
            Ok(s) => (s, None),
            Err(e) => (Setting::default(), Some(e)),
        };
        json!({
            "mode": s.mode.as_str(),
            "password_set": s.hash.is_some(),
            "way_back": self.failing.exists(),
            "error": error,
        })
    }

    fn save(&self, s: &Setting) -> Result<(), String> {
        crate::ssh::write_private(&self.path(), s.to_text().as_bytes())
    }

    /// Change the mode, and the password if one is given. Ok: what changed, for the event log.
    pub fn set(&self, w: &Want) -> Result<String, String> {
        let mode = Mode::parse(&w.mode).ok_or("mode: off, password or open")?;
        // An unreadable setting is replaced (the password with it, unless a new one is given).
        let mut s = self.setting().unwrap_or_default();
        if let Some(pw) = &w.password {
            s.hash = Some(crate::auth::hash_password(pw).map_err(|e| e.to_string())?);
        }
        if mode == Mode::Password && s.hash.is_none() {
            return Err("set a console password to use it".into());
        }
        s.mode = mode;
        self.save(&s)?;
        Ok(format!(
            "serial console: {}{}",
            describe(mode),
            if w.password.is_some() {
                "; its password changed"
            } else {
                ""
            }
        ))
    }

    /// Forget the password (not while the console asks for it).
    pub fn forget_password(&self) -> Result<(), String> {
        let mut s = self.setting().unwrap_or_default();
        if s.mode == Mode::Password {
            return Err("the console asks for it: choose off or open first".into());
        }
        s.hash = None;
        self.save(&s)
    }

    /// From a backup: the mode, with the backup's password hash or else the one set here. A password mode
    /// without either becomes off. Ok: a warning, if it did.
    pub fn restore(&self, mode: &str, hash: Option<&str>) -> Result<Option<String>, String> {
        let mut mode = Mode::parse(mode).ok_or_else(|| format!("serial console mode {mode:?}?"))?;
        let mut s = self.setting().unwrap_or_default();
        if let Some(h) = hash {
            // Checked as the console will read it.
            Setting::parse(&format!("MODE=off\nHASH={h}\n"))?;
            s.hash = Some(h.to_string());
        }
        let mut warning = None;
        if mode == Mode::Password && s.hash.is_none() {
            mode = Mode::Off;
            warning = Some(
                "the serial console is off: its password is sealed in the backup (give the passphrase), or set one"
                    .to_string(),
            );
        }
        s.mode = mode;
        self.save(&s)?;
        Ok(warning)
    }
}

pub fn describe(mode: Mode) -> &'static str {
    match mode {
        Mode::Off => "off",
        Mode::Password => "on, with a password",
        Mode::Open => "open (no password)",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pxd-console-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sim-run")).unwrap();
        d
    }

    fn want(mode: &str, password: Option<&str>) -> Want {
        Want {
            mode: mode.into(),
            password: password.map(str::to_string),
        }
    }

    #[test]
    fn modes_and_the_password() {
        let d = tmp("modes");
        let c = Console::sim(&d);
        assert_eq!(c.get()["mode"], "off");
        assert_eq!(c.get()["password_set"], false);
        assert!(c.set(&want("password", None)).is_err(), "no password yet");
        assert!(c.set(&want("password", Some("short"))).is_err());
        assert_eq!(
            c.set(&want("password", Some("a long one"))).unwrap(),
            "serial console: on, with a password; its password changed"
        );
        let s = c.setting().unwrap();
        assert!(px_console::verify(s.hash.as_deref().unwrap(), "a long one"));
        assert!(c.forget_password().is_err(), "in use");
        // Off keeps the password: it guards the way back.
        c.set(&want("off", None)).unwrap();
        assert_eq!(c.get()["password_set"], true);
        c.forget_password().unwrap();
        assert_eq!(c.get()["password_set"], false);
        c.set(&want("open", None)).unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("console.conf")).unwrap(),
            "MODE=open\n"
        );
        assert!(c.set(&want("sometimes", None)).is_err());
        assert_eq!(c.get()["way_back"], false);
        std::fs::write(d.join("sim-run/pxd-failing"), "").unwrap();
        assert_eq!(c.get()["way_back"], true);
    }

    #[test]
    fn restore_from_a_backup() {
        let d = tmp("restore");
        let c = Console::sim(&d);
        assert!(
            c.restore("password", None).unwrap().is_some(),
            "no hash anywhere"
        );
        assert_eq!(c.get()["mode"], "off");
        c.set(&want("off", Some("first password"))).unwrap();
        let h = c.setting().unwrap().hash.unwrap();
        // The password set here serves a backup without one.
        assert_eq!(c.restore("password", None).unwrap(), None);
        assert_eq!(c.get()["mode"], "password");
        let d2 = tmp("restore2");
        let c2 = Console::sim(&d2);
        assert_eq!(c2.restore("password", Some(&h)).unwrap(), None);
        assert_eq!(c2.setting().unwrap().hash.as_deref(), Some(h.as_str()));
        assert!(c2.restore("open", Some("not a hash")).is_err());
        assert!(c2.restore("loud", None).is_err());
    }
}
