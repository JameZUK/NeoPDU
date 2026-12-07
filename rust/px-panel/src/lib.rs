//! Front-panel plumbing on our kernel: I2C expanders through `/dev/i2c-N`, the board temperature
//! through hwmon, and button events through evdev. No device-specific encoding here (see `display`).
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

const I2C_SLAVE: std::ffi::c_ulong = 0x0703;

unsafe extern "C" {
    fn ioctl(fd: std::ffi::c_int, req: std::ffi::c_ulong, ...) -> std::ffi::c_int;
}

/// One I2C device opened through i2c-dev (bus 0's display drivers are SAA1064s: see `saa1064`).
pub struct Expander {
    dev: File,
}

impl Expander {
    pub fn open(bus: u32, addr: u16) -> io::Result<Self> {
        let dev = OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/dev/i2c-{bus}"))?;
        // SAFETY: I2C_SLAVE takes the 7-bit address as an integer argument.
        if unsafe { ioctl(dev.as_raw_fd(), I2C_SLAVE, std::ffi::c_ulong::from(addr)) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { dev })
    }

    pub fn write(&mut self, byte: u8) -> io::Result<()> {
        self.dev.write_all(&[byte])
    }

    /// A register write, `[reg, val]` (SMBus write-byte-data), as the SAA1064 takes it.
    pub fn write_reg(&mut self, reg: u8, val: u8) -> io::Result<()> {
        self.dev.write_all(&[reg, val])
    }

    pub fn read(&mut self) -> io::Result<u8> {
        let mut b = [0u8];
        self.dev.read_exact(&mut b)?;
        Ok(b[0])
    }
}

/// The hwmon directory whose `name` is `want` (e.g. "tmp101").
pub fn hwmon(want: &str) -> Option<PathBuf> {
    std::fs::read_dir("/sys/class/hwmon")
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            std::fs::read_to_string(p.join("name"))
                .map(|n| n.trim() == want)
                .unwrap_or(false)
        })
}

/// A hwmon temperature in millidegrees Celsius.
pub fn temp_milli_c(dir: &Path) -> io::Result<i32> {
    let s = std::fs::read_to_string(dir.join("temp1_input"))?;
    s.trim()
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, s))
}

/// A key event from evdev: `code` (KEY_UP = 103, KEY_DOWN = 108) and `value` (1 press, 0 release,
/// 2 repeat).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub code: u16,
    pub value: i32,
}

/// Parse a `struct input_event` as our 32-bit userspace sees it: a 32-bit `timeval` (8 bytes, uClibc
/// with 32-bit time_t), then type, code (u16) and value (i32): 16 bytes. Only EV_KEY events are kept.
pub fn parse_event(b: &[u8; 16]) -> Option<Key> {
    let ty = u16::from_le_bytes([b[8], b[9]]);
    let code = u16::from_le_bytes([b[10], b[11]]);
    let value = i32::from_le_bytes([b[12], b[13], b[14], b[15]]);
    (ty == 1).then_some(Key { code, value })
}

/// The front-panel displays: two Philips SAA1064 LED drivers on bus 0 (stock firmware analysis,
/// `libpp_bmc_sensor.so`): 0x38 = the 2-digit "channel" display, 0x39 = the 3-digit "value" display.
/// Register 0 is control, registers 1-3 hold digits (right, middle, left); bits 0-6 are segments a-g,
/// bit 7 the decimal point, 1 = lit. The chip multiplexes by itself: nothing needs refreshing.
pub mod saa1064 {
    /// Dynamic mode, digits 1+3 and 2+4 on, 3 mA: what stock writes at startup.
    pub const CONTROL: u8 = 0x17;
    /// The same with all digits blanked.
    pub const CONTROL_BLANK: u8 = 0x01;
    pub const CHANNEL: u16 = 0x38;
    pub const VALUE: u16 = 0x39;

    /// Stock's `seg7printf` tables, verbatim (K, M, V and W have no glyph: 0xE5, as stock).
    const DIGITS: [u8; 10] = [0x3F, 0x06, 0x5B, 0x4F, 0x66, 0x6D, 0x7D, 0x27, 0x7F, 0x6F];
    const LETTERS: [u8; 26] = [
        0x77, 0x7C, 0x39, 0x5E, 0x79, 0x71, 0x3D, 0x74, 0x04, 0x1E, 0xE5, 0x38, 0xE5, 0x54, 0x5C,
        0x73, 0xB7, 0x60, 0x6D, 0x78, 0x1C, 0xE5, 0xE5, 0x76, 0x9C, 0x49,
    ];

    fn glyph(c: char) -> u8 {
        match c.to_ascii_lowercase() {
            d @ '0'..='9' => DIGITS[d as usize - '0' as usize],
            l @ 'a'..='z' => LETTERS[l as usize - 'a' as usize],
            '-' => 0x40,
            '?' => 0xE5,
            '.' | ',' => 0x80,
            _ => 0x00,
        }
    }

    /// Text to `n` digit bytes, left-aligned like stock: a '.' or ',' after a character lights that
    /// character's decimal point instead of taking a position. Extra characters are dropped.
    pub fn encode(text: &str, n: usize) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::with_capacity(n);
        for c in text.chars() {
            if matches!(c, '.' | ',') && out.last().is_some_and(|b| b & 0x80 == 0) {
                *out.last_mut().unwrap() |= 0x80;
            } else if out.len() < n {
                out.push(glyph(c));
            }
        }
        out.resize(n, 0);
        out
    }

    /// (register, digit byte) pairs for a display, left to right: 3 digits = registers 3, 2, 1;
    /// 2 digits = registers 3 and 1 (stock never writes register 2 on the channel display).
    pub fn registers(text: &str, digits: usize) -> Vec<(u8, u8)> {
        let regs: &[u8] = if digits == 3 { &[3, 2, 1] } else { &[3, 1] };
        regs.iter().copied().zip(encode(text, digits)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_key_events_only() {
        let mut b = [0u8; 16];
        b[8] = 1; // EV_KEY
        b[10] = 103; // KEY_UP
        b[12] = 1;
        assert_eq!(
            parse_event(&b),
            Some(Key {
                code: 103,
                value: 1
            })
        );
        b[8] = 0; // EV_SYN
        assert_eq!(parse_event(&b), None);
    }

    #[test]
    fn saa1064_matches_stock_startup_text() {
        // Stock shows the firmware version on the channel display and "pdu" on the value display.
        assert_eq!(saa1064::registers("1.5", 2), vec![(3, 0x86), (1, 0x6D)]);
        assert_eq!(
            saa1064::registers("pdu", 3),
            vec![(3, 0x73), (2, 0x5E), (1, 0x1C)]
        );
    }

    #[test]
    fn saa1064_points_blanks_and_truncation() {
        assert_eq!(saa1064::encode("36.0", 3), vec![0x4F, 0x7D | 0x80, 0x3F]);
        assert_eq!(saa1064::encode("t", 2), vec![0x78, 0x00]);
        assert_eq!(saa1064::encode("-", 3), vec![0x40, 0, 0]);
        assert_eq!(saa1064::encode("12345", 3), vec![0x06, 0x5B, 0x4F]);
        assert_eq!(saa1064::encode(".", 2), vec![0x80, 0]);
    }
}
