//! Frame check values.
//!
//! The stock driver (`libpp_bmc_sensor` `rc_rs485_dev.c`) uses two kinds:
//! - CRC mode for all register traffic: CRC-16/CCITT-FALSE over `addr + payload`, sent low byte
//!   first. The stock code computes it with a table at .rodata 0x4e43c (poly 0x1021) in the
//!   "augmented" form with seed 0x84CF, which equals the direct form with init 0xFFFF.
//! - Sum mode for the bootloader command `02`: the two's complement of the 8-bit byte sum.

/// Which check a frame carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    /// CRC-16/CCITT-FALSE, two bytes, low byte first on the wire.
    Crc16,
    /// One byte: `-(sum of bytes) mod 256`.
    Sum8,
}

impl Check {
    /// Number of check bytes on the wire.
    pub const fn wire_len(self) -> usize {
        match self {
            Check::Crc16 => 2,
            Check::Sum8 => 1,
        }
    }
}

/// CRC-16/CCITT-FALSE: poly 0x1021, init 0xFFFF, no reflection, no final XOR.
pub fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &byte in data {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Two's complement of the 8-bit sum, so that the sum over data plus this byte is 0.
pub fn sum8(data: &[u8]) -> u8 {
    data.iter()
        .fold(0u8, |acc, &b| acc.wrapping_add(b))
        .wrapping_neg()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc16_check_value() {
        // Catalogue check value for CRC-16/CCITT-FALSE (aka CRC-16/IBM-3740).
        assert_eq!(crc16(b"123456789"), 0x29B1);
        assert_eq!(crc16(b""), 0xFFFF);
    }

    #[test]
    fn crc16_residue_with_big_endian_append_is_zero() {
        // The stock receiver swaps the two (little-endian) CRC bytes and checks for residue 0.
        let body = [0x20, 0x01, 0x80, 0x26];
        let c = crc16(&body);
        let mut with = [0u8; 6];
        with[..4].copy_from_slice(&body);
        with[4..].copy_from_slice(&c.to_be_bytes());
        assert_eq!(crc16(&with), 0);
    }

    #[test]
    fn sum8_closes_to_zero() {
        let data = [0x20, 0x02, 0x10, 0xFF, 0x7F];
        let s = sum8(&data);
        let total = data.iter().fold(s, |a, &b| a.wrapping_add(b));
        assert_eq!(total, 0);
    }
}
