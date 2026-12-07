//! Command layer: register reads and writes use command `01`.
//!
//! | Operation | Request payload | Reply payload |
//! |---|---|---|
//! | write | `01 IDX DATA[n]` (IDX < 0x80, n <= 125) | `01 DATA` (the sw PSoC echoes the data; seen on the wire) |
//! | read  | `01 (0x80 or IDX) LEN` (LEN <= 125) | `01 DATA[LEN]` |
//!
//! Bootloader command `02` (sum-checked) exists but is deliberately not modelled: the
//! replacement firmware never reflashes the PSoCs.

/// Register read/write command byte.
pub const CMD_REG: u8 = 0x01;
/// Highest register index the protocol can address.
pub const MAX_INDEX: u8 = 0x7F;
/// Largest data block per request, as limited by the stock driver.
pub const MAX_DATA: usize = 125;
/// Reply timeout the stock driver uses for register traffic, in milliseconds.
pub const REPLY_TIMEOUT_MS: u32 = 240;
/// Minimum quiet time between a reply and the next request, in microseconds.
pub const TURNAROUND_US: u32 = 1000;
/// Attempts per request in the stock driver.
pub const ATTEMPTS: u32 = 3;

/// Errors building requests or parsing replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Register index above [`MAX_INDEX`].
    BadIndex,
    /// More than [`MAX_DATA`] bytes requested or supplied, or none.
    BadLength,
    /// Index + length runs past the addressable range.
    OutOfRange,
    /// Reply did not start with the request's command byte.
    WrongCommand,
    /// Reply shorter than expected.
    Short,
}

/// A request payload (command byte first), at most `2 + MAX_DATA` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    buf: [u8; 2 + MAX_DATA],
    len: usize,
}

impl Request {
    /// The payload to hand to [`crate::frame::encode`].
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

fn check_range(idx: u8, len: usize) -> Result<(), Error> {
    if idx > MAX_INDEX {
        return Err(Error::BadIndex);
    }
    if len == 0 || len > MAX_DATA {
        return Err(Error::BadLength);
    }
    if usize::from(idx) + len > usize::from(MAX_INDEX) + 1 {
        return Err(Error::OutOfRange);
    }
    Ok(())
}

/// `01 (0x80|idx) len`: read `len` registers starting at `idx`.
pub fn read(idx: u8, len: u8) -> Result<Request, Error> {
    check_range(idx, usize::from(len))?;
    let mut r = Request {
        buf: [0u8; 2 + MAX_DATA],
        len: 3,
    };
    r.buf[..3].copy_from_slice(&[CMD_REG, 0x80 | idx, len]);
    Ok(r)
}

/// `01 idx data...`: write `data` to consecutive registers starting at `idx`.
pub fn write(idx: u8, data: &[u8]) -> Result<Request, Error> {
    check_range(idx, data.len())?;
    let mut r = Request {
        buf: [0u8; 2 + MAX_DATA],
        len: 2 + data.len(),
    };
    r.buf[0] = CMD_REG;
    r.buf[1] = idx;
    r.buf[2..2 + data.len()].copy_from_slice(data);
    Ok(r)
}

/// Parse a read reply: `01 DATA[len]`. Returns exactly `len` bytes of data.
///
/// The stock driver silently truncates longer replies; we do the same, but a short reply is an
/// error rather than a partial update.
pub fn parse_read_reply(payload: &[u8], len: u8) -> Result<&[u8], Error> {
    match payload.split_first() {
        Some((&CMD_REG, data)) if data.len() >= usize::from(len) => Ok(&data[..usize::from(len)]),
        Some((&CMD_REG, _)) => Err(Error::Short),
        Some(_) => Err(Error::WrongCommand),
        None => Err(Error::Short),
    }
}

/// Parse a write acknowledgement: `01`, followed on the sw PSoC by an echo of the data written
/// (seen on a DPCR8A-16: `01 60` for a write of `0x60`). Only the command byte is checked.
///
/// **An acknowledgement is not proof either way.** On 2026-12-06 a write that switched a relay
/// *off* got no reply at all within 250 ms, yet the next read showed it applied; the switch-on write
/// was acknowledged in 10 ms. Confirm writes by reading back (the stock driver retries a write up
/// to 3 times, and resending the same byte is harmless).
pub fn parse_write_reply(payload: &[u8]) -> Result<(), Error> {
    match payload.first() {
        Some(&CMD_REG) => Ok(()),
        Some(_) => Err(Error::WrongCommand),
        None => Err(Error::Short),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_sets_high_bit() {
        assert_eq!(read(0, 38).unwrap().as_bytes(), [0x01, 0x80, 0x26]);
        assert_eq!(read(0x25, 1).unwrap().as_bytes(), [0x01, 0xA5, 0x01]);
    }

    #[test]
    fn write_layout() {
        assert_eq!(write(0x09, &[0x21]).unwrap().as_bytes(), [0x01, 0x09, 0x21]);
    }

    #[test]
    fn limits() {
        assert_eq!(read(0x80, 1).unwrap_err(), Error::BadIndex);
        assert_eq!(read(0, 0).unwrap_err(), Error::BadLength);
        assert_eq!(read(0, 126).unwrap_err(), Error::BadLength);
        assert_eq!(read(0x7F, 2).unwrap_err(), Error::OutOfRange);
        assert_eq!(write(0x10, &[]).unwrap_err(), Error::BadLength);
    }

    #[test]
    fn replies() {
        assert_eq!(parse_read_reply(&[0x01, 1, 2, 3], 2).unwrap(), [1, 2]);
        assert_eq!(parse_read_reply(&[0x01, 1], 2).unwrap_err(), Error::Short);
        assert_eq!(
            parse_read_reply(&[0x02, 1, 2], 2).unwrap_err(),
            Error::WrongCommand
        );
        assert!(parse_write_reply(&[0x01]).is_ok());
        assert_eq!(parse_write_reply(&[]).unwrap_err(), Error::Short);
    }
}
