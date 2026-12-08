//! The relay-board bus, as the engine sees it: read a PSoC's register block, write one register.
use px_relay::regs::{Image, bits};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BusError {
    /// No valid reply after the retries.
    NoReply(u8),
    /// The port itself failed.
    Io(String),
}

impl std::fmt::Display for BusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BusError::NoReply(a) => write!(f, "psoc {a:#04x}: no reply"),
            BusError::Io(e) => write!(f, "bus: {e}"),
        }
    }
}

/// Counters for the API (and for spotting a flaky bus).
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct BusStats {
    pub exchanges: u64,
    pub no_reply: u64,
    pub writes: u64,
    pub writes_unacked: u64,
    pub writes_resent: u64,
}

pub trait Bus: Send {
    /// The 38-register block of PSoC `addr` (with the backend's own retries).
    fn read_block(&mut self, addr: u8) -> Result<Image, BusError>;
    /// One register write. `Ok(true)` = acknowledged; `Ok(false)` = no ack (it may still have been
    /// applied: callers verify by reading back).
    fn write_reg(&mut self, addr: u8, reg: u8, value: u8) -> Result<bool, BusError>;
    fn stats(&self) -> BusStats;
    /// Does a board answer at `addr`? A read, for the model check (`hardware.rs`).
    fn probe(&mut self, addr: u8) -> bool {
        self.read_block(addr).is_ok()
    }
}

/// The control byte stock writes to switch an outlet: the relay bit plus the outlet's LEDs (on:
/// relay + red; off: green), keeping the other bits (SCB, blink cleared).
pub fn control_byte(current: u8, on: bool) -> u8 {
    let keep = current & !(bits::RELAY | bits::LED_RED | bits::LED_GREEN | bits::LED_BLINK);
    if on {
        keep | bits::RELAY | bits::LED_RED
    } else {
        keep | bits::LED_GREEN
    }
}

/// `current` with the LED blink bit set or cleared, and nothing else changed: never the relay.
pub fn with_blink(current: u8, on: bool) -> u8 {
    if on {
        current | bits::LED_BLINK
    } else {
        current & !bits::LED_BLINK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blink_changes_only_its_bit() {
        for b in 0..=255u8 {
            for on in [false, true] {
                let x = with_blink(b, on);
                assert_eq!(x & !bits::LED_BLINK, b & !bits::LED_BLINK, "{b:#04x}");
                assert_eq!(x & bits::LED_BLINK != 0, on);
            }
        }
        assert_eq!(with_blink(0x11, true), 0x51, "on, blinking");
        assert_eq!(
            with_blink(0x20, true),
            0x60,
            "off, blinking (the LED proof's byte)"
        );
    }

    #[test]
    fn stock_control_bytes() {
        assert_eq!(control_byte(0x20, true), 0x11);
        assert_eq!(control_byte(0x11, false), 0x20);
        assert_eq!(
            control_byte(0x10, false),
            0x20,
            "the 0x10 our first loaded toggle left"
        );
        assert_eq!(control_byte(0x22, true), 0x13, "SCB bit kept");
        assert_eq!(control_byte(0x51, false), 0x20, "blink cleared");
    }
}
