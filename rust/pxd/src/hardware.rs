//! Which PDU this is, and whether its relay boards fit.
//!
//! The outlet map depends on the model: on a DPXR20A-16 (`10x2`) outlet 6 is board 0x21's first relay,
//! on a DPCR8A-16 (`8x1`) too, but outlet 9 is 0x21's fourth relay on one and doesn't exist on the
//! other. Driving a unit by another model's map switches the wrong outlets, so:
//! - the model comes from the unit's own stock configuration (`device.model` in `!system`, which the
//!   install keeps), never from a default;
//! - at the first poll the engine also asks every other address in [`PROBE`]: a board answering where
//!   the model has none means the map is wrong for this unit;
//! - an unknown or unsupported model, or a board that doesn't fit, turns switching off (everything,
//!   startup states included) with the reason shown in the web UI. pxd still serves the web UI and the
//!   API, so the unit stays reachable: SSH keys, updates and the way back to stock still work.
use px_relay::topo::Model;
use std::path::Path;

/// The addresses asked for boards at the first poll: eight boards, 40 outlets, more than any
/// first-generation PX has.
pub const PROBE: std::ops::RangeInclusive<u8> = 0x20..=0x27;

/// What pxd runs with.
#[derive(Debug, Clone, PartialEq)]
pub struct Hardware {
    /// The outlet map. `None` for a model pxd doesn't know: no outlets, and the bus isn't polled.
    pub model: Option<Model>,
    /// The model as stock names it (`8x1`), or `unknown`.
    pub name: String,
    /// Why switching is off, if it is.
    pub refused: Option<String>,
}

impl Hardware {
    /// A model known for certain (the simulator, tests).
    pub fn known(model: Model) -> Self {
        Self {
            model: Some(model),
            name: name_of(model).into(),
            refused: None,
        }
    }

    pub fn outlets(&self) -> u8 {
        self.model.map_or(0, Model::outlets)
    }
}

/// Stock's name for a model (`device.model`).
pub fn name_of(model: Model) -> &'static str {
    match model {
        Model::Px10x2 => "10x2",
        Model::Px8x1 => "8x1",
    }
}

/// The product a model is sold as, for Home Assistant's device page.
pub fn product(name: &str) -> &'static str {
    match name {
        "10x2" => "Dominion PX DPXR20A-16",
        "8x1" => "Dominion PX DPCR8A-16",
        _ => "Dominion PX",
    }
}

/// `device.model` from the stock configuration in `dir` (`!system`, else `!config`).
pub fn stock_model(dir: &Path) -> Result<String, String> {
    let mut seen = false;
    for f in ["!system", "!config"] {
        let Ok(text) = std::fs::read_to_string(dir.join(f)) else {
            continue;
        };
        seen = true;
        if let Some(v) = crate::stock::parse(&text).get("device.model") {
            return Ok(v.clone());
        }
    }
    Err(if seen {
        format!("{} names no model (device.model)", dir.display())
    } else {
        format!("no stock configuration in {}", dir.display())
    })
}

/// What to run with, given the stock model (or why it couldn't be read).
pub fn identify(stock: Result<String, String>) -> Hardware {
    match stock {
        Ok(name) => match Model::from_config(&name) {
            Some(m) => Hardware::known(m),
            None => {
                let shown = shown(&name);
                Hardware {
                    model: None,
                    refused: Some(format!(
                        "this PDU's model ({shown}) isn't supported yet, so NeoPDU doesn't switch its outlets"
                    )),
                    name: shown,
                }
            }
        },
        Err(e) => Hardware {
            model: None,
            name: "unknown".into(),
            refused: Some(format!(
                "this PDU's model couldn't be read ({e}), so NeoPDU doesn't switch its outlets"
            )),
        },
    }
}

/// A model name from a file, safe to show: printable ASCII, at most 24 characters.
fn shown(name: &str) -> String {
    let s: String = name
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(24)
        .collect();
    if s.is_empty() { "unnamed".into() } else { s }
}

/// The boards that answered at an address the model doesn't use: `Err` says which, and why that
/// matters.
pub fn check_boards(model: Model, strangers: &[u8]) -> Result<(), String> {
    if strangers.is_empty() {
        return Ok(());
    }
    let list = strangers
        .iter()
        .map(|a| format!("{a:#04x}"))
        .collect::<Vec<_>>()
        .join(", ");
    let own = model
        .controllers()
        .iter()
        .map(|c| format!("{:#04x}", c.addr))
        .collect::<Vec<_>>()
        .join(", ");
    let (s, ans) = if strangers.len() == 1 {
        ("board", "answers")
    } else {
        ("boards", "answer")
    };
    Err(format!(
        "relay {s} {list} {ans}, but model {} has boards {own} only: the outlet map would be wrong for this \
         PDU, so NeoPDU doesn't switch its outlets",
        name_of(model)
    ))
}

/// The addresses in [`PROBE`] that `model` doesn't use.
pub fn others(model: Model) -> Vec<u8> {
    PROBE
        .filter(|a| !model.controllers().iter().any(|c| c.addr == *a))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(files: &[(&str, &str)]) -> tempdir::Dir {
        let d = tempdir::Dir::new();
        for (name, text) in files {
            std::fs::write(d.path().join(name), text).unwrap();
        }
        d
    }

    /// A throwaway directory (removed on drop).
    mod tempdir {
        pub struct Dir(std::path::PathBuf);
        impl Dir {
            pub fn new() -> Self {
                static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let p = std::env::temp_dir().join(format!(
                    "pxd-hw-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&p).unwrap();
                Self(p)
            }
            pub fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    #[test]
    fn reads_the_model_from_the_stock_system_file() {
        // Prefix compression: one dot = "device." from the key before.
        let d = dir(&[("!system", "device.hwid=0x42\n.model=8x1\n.name=PX\n")]);
        assert_eq!(stock_model(d.path()), Ok("8x1".into()));
        let d = dir(&[
            ("!system", "bmc.rpc.x=1\n"),
            ("!config", "device.model=10x2\n"),
        ]);
        assert_eq!(stock_model(d.path()), Ok("10x2".into()));
        let d = dir(&[("!system", "bmc.rpc.x=1\n")]);
        assert!(
            stock_model(d.path())
                .unwrap_err()
                .contains("names no model")
        );
        let d = dir(&[]);
        assert!(
            stock_model(d.path())
                .unwrap_err()
                .contains("no stock configuration")
        );
    }

    #[test]
    fn known_models_switch_and_others_dont() {
        let h = identify(Ok("10x2".into()));
        assert_eq!(h.model, Some(Model::Px10x2));
        assert_eq!(
            (h.name.as_str(), h.outlets(), &h.refused),
            ("10x2", 20, &None)
        );
        assert_eq!(identify(Ok("8x1".into())), Hardware::known(Model::Px8x1));

        let h = identify(Ok("12x2".into()));
        assert_eq!((h.model, h.outlets()), (None, 0));
        assert_eq!(h.name, "12x2");
        assert!(h.refused.unwrap().contains("(12x2) isn't supported yet"));

        let h = identify(Err("no stock configuration in /flash/stock-config".into()));
        assert_eq!((h.model, h.name.as_str()), (None, "unknown"));
        assert!(h.refused.unwrap().contains("couldn't be read"));

        // A name from a file is shown tamed.
        let h = identify(Ok("<b>\u{7}x".repeat(10)));
        assert!(h.name.len() <= 24 && !h.name.contains('\u{7}'));
    }

    #[test]
    fn boards_outside_the_model_turn_switching_off() {
        assert_eq!(
            others(Model::Px8x1),
            vec![0x22, 0x23, 0x24, 0x25, 0x26, 0x27]
        );
        assert_eq!(others(Model::Px10x2), vec![0x24, 0x25, 0x26, 0x27]);
        assert_eq!(check_boards(Model::Px8x1, &[]), Ok(()));
        let e = check_boards(Model::Px8x1, &[0x22, 0x23]).unwrap_err();
        assert!(
            e.starts_with(
                "relay boards 0x22, 0x23 answer, but model 8x1 has boards 0x20, 0x21 only"
            ),
            "{e}"
        );
        assert_eq!(product("10x2"), "Dominion PX DPXR20A-16");
        assert_eq!(product("nope"), "Dominion PX");
    }
}
