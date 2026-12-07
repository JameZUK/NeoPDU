//! Link-layer framing: `A0 <stuffed: ADDR PAYLOAD CHECK> A5`.
//!
//! Inside a frame, `A0`, `A5` and `AA` are sent as `AA` followed by the byte XOR `0x10`
//! (`AA B0`, `AA B5`, `AA BA`).

use crate::check::{self, Check};

/// Start-of-frame byte.
pub const SOF: u8 = 0xA0;
/// End-of-frame byte.
pub const EOF: u8 = 0xA5;
/// Escape byte.
pub const ESC: u8 = 0xAA;
/// XOR applied to an escaped byte.
pub const ESC_XOR: u8 = 0x10;

/// Largest payload (command byte included) the stock driver sends: `01 IDX DATA[125]`.
pub const MAX_PAYLOAD: usize = 127;
/// Largest unstuffed body: address + payload + two CRC bytes.
pub const MAX_BODY: usize = 1 + MAX_PAYLOAD + 2;
/// Largest frame on the wire: every body byte escaped, plus the two delimiters.
pub const MAX_FRAME: usize = 2 * MAX_BODY + 2;

/// Broadcast / "don't check the reply address" address used by the stock driver.
pub const ADDR_ANY: u8 = 0xFF;

/// Errors from encoding or decoding frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Payload longer than [`MAX_PAYLOAD`].
    PayloadTooLong,
    /// Body shorter than address + check.
    TooShort,
    /// Body longer than [`MAX_BODY`] (no end marker in time).
    TooLong,
    /// `AA` followed by something other than `B0`, `B5`, `BA`.
    BadEscape,
    /// Check value mismatch.
    BadCheck,
}

/// An encoded frame, ready to write to the port.
#[derive(Clone, Debug)]
pub struct Encoded {
    buf: [u8; MAX_FRAME],
    len: usize,
}

impl Encoded {
    /// The bytes to put on the wire.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// Encode one frame for `addr` with `payload`, protected by `check`.
pub fn encode(addr: u8, payload: &[u8], check: Check) -> Result<Encoded, Error> {
    if payload.len() > MAX_PAYLOAD {
        return Err(Error::PayloadTooLong);
    }
    let mut body = [0u8; MAX_BODY];
    body[0] = addr;
    body[1..1 + payload.len()].copy_from_slice(payload);
    let mut n = 1 + payload.len();
    match check {
        Check::Crc16 => {
            let c = check::crc16(&body[..n]);
            body[n..n + 2].copy_from_slice(&c.to_le_bytes());
            n += 2;
        }
        Check::Sum8 => {
            body[n] = check::sum8(&body[..n]);
            n += 1;
        }
    }

    let mut out = Encoded {
        buf: [0u8; MAX_FRAME],
        len: 0,
    };
    let mut push = |b: u8| {
        out.buf[out.len] = b;
        out.len += 1;
    };
    push(SOF);
    for &b in &body[..n] {
        if b == SOF || b == EOF || b == ESC {
            push(ESC);
            push(b ^ ESC_XOR);
        } else {
            push(b);
        }
    }
    push(EOF);
    Ok(out)
}

/// A verified, unstuffed frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    body: [u8; MAX_BODY],
    len: usize,
    check: Check,
}

impl Frame {
    /// The sender's bus address.
    pub fn addr(&self) -> u8 {
        self.body[0]
    }
    /// The payload (command byte first), without address and check bytes.
    pub fn payload(&self) -> &[u8] {
        &self.body[1..self.len - self.check.wire_len()]
    }
}

/// Streaming decoder. Feed received bytes one at a time; it hunts for `A0`, discards noise
/// outside frames, and yields each complete frame (or the error that ended it).
///
/// An unescaped `A0` inside a frame restarts the frame (resynchronisation after a lost `A5`).
#[derive(Clone, Debug)]
pub struct Decoder {
    check: Check,
    body: [u8; MAX_BODY],
    len: usize,
    in_frame: bool,
    escaped: bool,
}

impl Decoder {
    /// A decoder expecting frames protected by `check`.
    pub fn new(check: Check) -> Self {
        Self {
            check,
            body: [0u8; MAX_BODY],
            len: 0,
            in_frame: false,
            escaped: false,
        }
    }

    /// Drop any partial frame and go back to hunting for `A0`.
    pub fn reset(&mut self) {
        self.len = 0;
        self.in_frame = false;
        self.escaped = false;
    }

    /// Feed one byte. Returns `Some` when a frame ends (good or bad), `None` otherwise.
    pub fn push(&mut self, b: u8) -> Option<Result<Frame, Error>> {
        if b == SOF {
            // Start (or restart) a frame. Escaped data never contains a raw A0.
            self.len = 0;
            self.in_frame = true;
            self.escaped = false;
            return None;
        }
        if !self.in_frame {
            return None;
        }
        if b == EOF {
            let done = self.finish();
            self.reset();
            return Some(done);
        }
        let byte = if self.escaped {
            self.escaped = false;
            match b {
                0xB0 | 0xB5 | 0xBA => b ^ ESC_XOR,
                _ => {
                    self.reset();
                    return Some(Err(Error::BadEscape));
                }
            }
        } else if b == ESC {
            self.escaped = true;
            return None;
        } else {
            b
        };
        if self.len == MAX_BODY {
            self.reset();
            return Some(Err(Error::TooLong));
        }
        self.body[self.len] = byte;
        self.len += 1;
        None
    }

    fn finish(&self) -> Result<Frame, Error> {
        if self.escaped {
            return Err(Error::BadEscape);
        }
        let n = self.len;
        if n < 1 + self.check.wire_len() {
            return Err(Error::TooShort);
        }
        let ok = match self.check {
            Check::Crc16 => {
                let got = u16::from_le_bytes([self.body[n - 2], self.body[n - 1]]);
                check::crc16(&self.body[..n - 2]) == got
            }
            Check::Sum8 => check::sum8(&self.body[..n - 1]) == self.body[n - 1],
        };
        if !ok {
            return Err(Error::BadCheck);
        }
        Ok(Frame {
            body: self.body,
            len: n,
            check: self.check,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    fn decode_all(check: Check, wire: &[u8]) -> Vec<Result<Frame, Error>> {
        let mut d = Decoder::new(check);
        wire.iter().filter_map(|&b| d.push(b)).collect()
    }

    #[test]
    fn read_request_examples() {
        // Worked examples, computed independently in Python.
        let f = encode(0x20, &[0x01, 0x80, 0x26], Check::Crc16).unwrap();
        assert_eq!(
            f.as_bytes(),
            [0xA0, 0x20, 0x01, 0x80, 0x26, 0x82, 0xDB, 0xA5]
        );
        let f = encode(0x23, &[0x01, 0x80, 0x26], Check::Crc16).unwrap();
        assert_eq!(
            f.as_bytes(),
            [0xA0, 0x23, 0x01, 0x80, 0x26, 0x5E, 0x40, 0xA5]
        );
        let f = encode(0x20, &[0x01], Check::Crc16).unwrap();
        assert_eq!(f.as_bytes(), [0xA0, 0x20, 0x01, 0xC8, 0x0B, 0xA5]);
    }

    #[test]
    fn stuffing_escapes_and_round_trips() {
        let payload = [0x01, SOF, EOF, ESC, 0x00, 0xB0];
        let f = encode(0x21, &payload, Check::Crc16).unwrap();
        let wire = f.as_bytes();
        // No raw delimiter or escape-target bytes between the delimiters.
        let inner = &wire[1..wire.len() - 1];
        assert!(!inner.contains(&SOF) && !inner.contains(&EOF));
        assert!(inner.windows(2).any(|w| w == [ESC, 0xB0]));
        assert!(inner.windows(2).any(|w| w == [ESC, 0xB5]));
        assert!(inner.windows(2).any(|w| w == [ESC, 0xBA]));
        let got = decode_all(Check::Crc16, wire);
        assert_eq!(got.len(), 1);
        let fr = got[0].as_ref().unwrap();
        assert_eq!(fr.addr(), 0x21);
        assert_eq!(fr.payload(), payload);
    }

    #[test]
    fn decoder_skips_noise_and_handles_two_frames() {
        let a = encode(0x20, &[0x01, 0x11], Check::Crc16).unwrap();
        let b = encode(0x21, &[0x01, 0x22, 0x33], Check::Crc16).unwrap();
        let mut wire = Vec::from([0x00u8, 0xFF, 0x55]);
        wire.extend_from_slice(a.as_bytes());
        wire.extend_from_slice(&[0x42, 0x43]);
        wire.extend_from_slice(b.as_bytes());
        let got = decode_all(Check::Crc16, &wire);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].as_ref().unwrap().payload(), [0x01, 0x11]);
        assert_eq!(got[1].as_ref().unwrap().addr(), 0x21);
    }

    #[test]
    fn decoder_rejects_corruption() {
        let f = encode(0x20, &[0x01, 0x80, 0x26], Check::Crc16).unwrap();
        let mut wire = Vec::from(f.as_bytes());
        wire[3] ^= 0x01;
        assert_eq!(decode_all(Check::Crc16, &wire), [Err(Error::BadCheck)]);
        assert_eq!(
            decode_all(Check::Crc16, &[SOF, 0x20, ESC, 0x42, EOF]),
            [Err(Error::BadEscape)]
        );
        assert_eq!(
            decode_all(Check::Crc16, &[SOF, 0x20, 0x01, 0x02, EOF]),
            [Err(Error::BadCheck)]
        );
        // Address + one byte cannot hold a two-byte CRC.
        assert_eq!(
            decode_all(Check::Crc16, &[SOF, 0x20, 0x01, EOF]),
            [Err(Error::TooShort)]
        );
        assert_eq!(
            decode_all(Check::Crc16, &[SOF, 0x20, EOF]),
            [Err(Error::TooShort)]
        );
    }

    #[test]
    fn decoder_resyncs_on_new_start() {
        let f = encode(0x22, &[0x01], Check::Crc16).unwrap();
        let mut wire = Vec::from([SOF, 0x20, 0x01]); // truncated frame, A5 lost
        wire.extend_from_slice(f.as_bytes());
        let got = decode_all(Check::Crc16, &wire);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].as_ref().unwrap().addr(), 0x22);
    }

    #[test]
    fn sum8_frames_round_trip() {
        let f = encode(0x20, &[0x02, 0x10, 0x20], Check::Sum8).unwrap();
        let got = decode_all(Check::Sum8, f.as_bytes());
        assert_eq!(got[0].as_ref().unwrap().payload(), [0x02, 0x10, 0x20]);
    }

    #[test]
    fn max_payload_fits_and_overflow_is_rejected() {
        let worst = [ESC; MAX_PAYLOAD];
        let f = encode(ESC, &worst, Check::Crc16).unwrap();
        assert!(f.as_bytes().len() <= MAX_FRAME);
        let got = decode_all(Check::Crc16, f.as_bytes());
        assert_eq!(got[0].as_ref().unwrap().payload(), worst);
        assert_eq!(
            encode(0x20, &[0u8; MAX_PAYLOAD + 1], Check::Crc16).unwrap_err(),
            Error::PayloadTooLong
        );
    }
}
