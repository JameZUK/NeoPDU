//! Register map of the CY8C26 "sw" PSoC firmware.
//!
//! Sources: topology files in `appfs/etc/bmc.tar.gz` and the sensor descriptor table in
//! `libpp_bmc_sensor` (.data 0x5e2e0), confirmed on the wire on a DPCR8A-16 on 2026-12-06. Scaling: [`current_milliamps`] and
//! [`power_factor_milli`] are the stock IPMI conversion records and reproduce eric's own readings.

/// Length of the register block the host polls from a sw PSoC.
pub const BLOCK_LEN: u8 = 38;
/// Relay-board hardware version (0x42 on a DPCR8A-16's PSoCs).
pub const HW_VERSION: u8 = 0x00;
/// PSoC firmware version (0x3e = 62 on a DPCR8A-16's PSoCs).
pub const FW_VERSION: u8 = 0x01;
/// Length of the block on STM32-based boards (identified by [`STM_MARKER`] at index 0).
pub const BLOCK_LEN_STM: u8 = 39;
/// First byte of the block on STM32-based boards.
pub const STM_MARKER: u8 = 0x45;

/// Control/status register. Bit 7 is the write-enable handshake for protected writes.
pub const CONTROL: u8 = 0x02;
/// Write-enable bit in [`CONTROL`].
pub const CONTROL_WRITE_ENABLE: u8 = 0x80;
/// Bits of [`CONTROL`] that must be clear for the reset-recovery check.
pub const CONTROL_RESET_CHECK_MASK: u8 = 0x45;
/// Board line voltage (raw, about volts + 9; eric applies a temperature compensation using the
/// TMP101 that is not decoded yet).
pub const BOARD_VOLTAGE: u8 = 0x03;
/// "Board temperature": almost certainly not a measurement. The boards' firmware (`rbc_cy8c26_sw.bin`,
/// fw 0x3e) writes the constant 28 here from its mains-frequency routine, and both boards always read 28
/// (found by disassembling it).
pub const BOARD_TEMPERATURE: u8 = 0x04;
/// Line frequency in hertz (raw = Hz).
pub const LINE_FREQUENCY: u8 = 0x05;
/// Reads 1 after the PSoC has reset; the host clears it (protected write) and re-applies outlet
/// states.
pub const RESET_FLAG: u8 = 0x25;

/// Most outlets one sw PSoC drives.
pub const MAX_LOCAL_OUTLETS: u8 = 5;

/// RMS current of local outlet `k` (raw).
pub const fn outlet_current(k: u8) -> u8 {
    0x06 + 4 * k
}
/// Power factor of local outlet `k` (raw).
pub const fn outlet_power_factor(k: u8) -> u8 {
    0x07 + 4 * k
}
/// "SCB threshold" register of local outlet `k`: a software circuit breaker's trip level. On fw 0x3e it's
/// a RAM byte nothing reads (the trip routine is never called), cleared at the board's reset, and stock
/// never writes it. Never written here either: other board firmware may act on it.
pub const fn outlet_scb_threshold(k: u8) -> u8 {
    0x08 + 4 * k
}
/// Control byte (relay + LEDs) of local outlet `k`. See [`bits`].
pub const fn outlet_control(k: u8) -> u8 {
    0x09 + 4 * k
}
/// The only registers a host may write (`01 idx value`): an outlet's control byte, [`CONTROL`] (the
/// write-enable handshake) and [`RESET_FLAG`]. Others are dangerous on the boards' firmware (0x3e,
/// disassembled 2026-12-08): 0x1A starts the board's bootloader, 0x1B-0x1E are written to its flash, and
/// 0x03 or an outlet's current written while write-enabled recalibrates that channel and saves it to flash.
pub const fn host_may_write(reg: u8) -> bool {
    if reg == CONTROL || reg == RESET_FLAG {
        return true;
    }
    reg >= outlet_control(0)
        && reg <= outlet_control(MAX_LOCAL_OUTLETS - 1)
        && (reg - outlet_control(0)).is_multiple_of(4)
}

/// Voltage at local outlet `k` (raw).
pub const fn outlet_voltage(k: u8) -> u8 {
    0x1F + k
}

// Layout invariants, checked at compile time: the five 4-byte outlet records end before the
// per-outlet voltages, which end before the reset flag, which is inside the polled block.
const _: () = {
    assert!(outlet_control(MAX_LOCAL_OUTLETS - 1) < outlet_voltage(0));
    assert!(outlet_voltage(MAX_LOCAL_OUTLETS - 1) < RESET_FLAG);
    assert!(RESET_FLAG < BLOCK_LEN);
};

/// Bits of the outlet control byte.
pub mod bits {
    /// Relay: 1 = on.
    pub const RELAY: u8 = 1 << 0;
    /// "SCB" (software circuit breaker?) actuator/sense.
    pub const SCB: u8 = 1 << 1;
    /// "Red" LED (topology name). On the wire it is set on every outlet that is on (`0x11`).
    pub const LED_RED: u8 = 1 << 4;
    /// "Green" LED (topology name). On the wire it is set on every outlet that is off (`0x20`).
    pub const LED_GREEN: u8 = 1 << 5;
    /// LED blink.
    pub const LED_BLINK: u8 = 1 << 6;
}

/// Outlet RMS current in milliamps. Stock conversion record: M=110, B=−99, Bexp=2, Rexp=−4,
/// linearization exp10, so `I = 10^(0.011·raw − 0.99)` A. Raw 0 means no reading (the meter's floor
/// is about 0.1 A). Raws 41/15/18 gave eric's CLP values 0.289068/0.149624/0.161436 A.
pub const fn current_milliamps(raw: u8) -> u32 {
    CURRENT_MA[raw as usize]
}

/// Power factor × 1000. Stock conversion record: M=392, Rexp=−5, linear, so `pf = 0.00392·raw`.
pub const fn power_factor_milli(raw: u8) -> u32 {
    raw as u32 * 392 / 100
}

/// `round(1000 · 10^(0.011·raw − 0.99))`, with raw 0 = 0. Generated from the stock formula.
const CURRENT_MA: [u32; 256] = [
    0, 105, 108, 110, 113, 116, 119, 122, 125, 129, 132, 135, 139, 142, 146, 150, 153, 157, 161,
    166, 170, 174, 179, 183, 188, 193, 198, 203, 208, 213, 219, 224, 230, 236, 242, 248, 255, 261,
    268, 275, 282, 289, 296, 304, 312, 320, 328, 337, 345, 354, 363, 372, 382, 392, 402, 412, 423,
    434, 445, 456, 468, 480, 492, 505, 518, 531, 545, 558, 573, 587, 603, 618, 634, 650, 667, 684,
    701, 719, 738, 757, 776, 796, 817, 838, 859, 881, 904, 927, 951, 975, 1000, 1026, 1052, 1079,
    1107, 1135, 1164, 1194, 1225, 1256, 1288, 1321, 1355, 1390, 1426, 1462, 1500, 1538, 1578, 1618,
    1660, 1702, 1746, 1791, 1837, 1884, 1932, 1982, 2032, 2084, 2138, 2193, 2249, 2307, 2366, 2427,
    2489, 2553, 2618, 2685, 2754, 2825, 2897, 2972, 3048, 3126, 3206, 3289, 3373, 3459, 3548, 3639,
    3733, 3828, 3926, 4027, 4130, 4236, 4345, 4457, 4571, 4688, 4808, 4932, 5058, 5188, 5321, 5458,
    5598, 5741, 5888, 6039, 6194, 6353, 6516, 6683, 6855, 7031, 7211, 7396, 7586, 7780, 7980, 8185,
    8395, 8610, 8831, 9057, 9290, 9528, 9772, 10023, 10280, 10544, 10814, 11092, 11376, 11668,
    11967, 12274, 12589, 12912, 13243, 13583, 13932, 14289, 14655, 15031, 15417, 15812, 16218,
    16634, 17061, 17498, 17947, 18408, 18880, 19364, 19861, 20370, 20893, 21429, 21979, 22542,
    23121, 23714, 24322, 24946, 25586, 26242, 26915, 27606, 28314, 29040, 29785, 30549, 31333,
    32137, 32961, 33806, 34674, 35563, 36475, 37411, 38371, 39355, 40365, 41400, 42462, 43551,
    44668, 45814, 46989, 48195, 49431, 50699, 52000, 53333, 54702, 56105, 57544, 59020, 60534,
    62087, 63680, 65313,
];

/// One polled register block from a sw PSoC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Image(pub [u8; BLOCK_LEN as usize]);

impl Image {
    /// Build from a read reply's data. `None` unless exactly [`BLOCK_LEN`] bytes, and not an STM
    /// board (those have a different layout and are not supported).
    pub fn from_block(data: &[u8]) -> Option<Self> {
        let arr: [u8; BLOCK_LEN as usize] = data.try_into().ok()?;
        if arr[0] == STM_MARKER {
            return None;
        }
        Some(Self(arr))
    }

    /// Raw register value.
    pub fn reg(&self, idx: u8) -> u8 {
        self.0[usize::from(idx)]
    }

    /// Relay state of local outlet `k`.
    pub fn relay_on(&self, k: u8) -> bool {
        self.reg(outlet_control(k)) & bits::RELAY != 0
    }

    /// The control byte with the relay bit set or cleared, keeping the LED bits: what the host
    /// writes back to switch an outlet.
    pub fn control_with_relay(&self, k: u8, on: bool) -> u8 {
        let b = self.reg(outlet_control(k));
        if on {
            b | bits::RELAY
        } else {
            b & !bits::RELAY
        }
    }

    /// True when the stock firmware would run reset recovery: clear [`RESET_FLAG`] and re-apply
    /// the saved outlet states.
    pub fn needs_reset_recovery(&self) -> bool {
        self.reg(CONTROL) & CONTROL_RESET_CHECK_MASK == 0 && self.reg(RESET_FLAG) == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_control_bytes_and_the_reset_handshake_are_writable() {
        let want = [0x02, 0x09, 0x0d, 0x11, 0x15, 0x19, 0x25];
        for r in 0..=0xffu8 {
            assert_eq!(host_may_write(r), want.contains(&r), "register {r:#04x}");
        }
    }

    #[test]
    fn outlet_records_tile_without_overlap() {
        assert_eq!(outlet_control(0), 0x09);
        assert_eq!(outlet_control(4), 0x19);
        assert_eq!(outlet_current(4), 0x16);
        assert_eq!(outlet_voltage(4), 0x23);
        // Each outlet's 4-byte record (current, PF, SCB threshold, control) is followed directly
        // by the next outlet's.
        for k in 0..MAX_LOCAL_OUTLETS - 1 {
            assert_eq!(outlet_control(k) + 1, outlet_current(k + 1));
        }
    }

    #[test]
    fn image_relay_and_recovery() {
        let mut raw = [0u8; BLOCK_LEN as usize];
        raw[usize::from(outlet_control(2))] = bits::RELAY | bits::LED_GREEN;
        raw[usize::from(RESET_FLAG)] = 1;
        let img = Image::from_block(&raw).unwrap();
        assert!(img.relay_on(2));
        assert!(!img.relay_on(1));
        assert_eq!(img.control_with_relay(2, false), bits::LED_GREEN);
        assert!(img.needs_reset_recovery());
        raw[usize::from(CONTROL)] = 0x01;
        assert!(!Image::from_block(&raw).unwrap().needs_reset_recovery());
    }

    #[test]
    fn conversions_match_stock_records() {
        // eric's CLP values: 0.289068, 0.149624, 0.161436 A at raws 41, 15, 18.
        assert_eq!(current_milliamps(41), 289);
        assert_eq!(current_milliamps(15), 150);
        assert_eq!(current_milliamps(18), 161);
        assert_eq!(current_milliamps(0), 0);
        assert_eq!(current_milliamps(1), 105); // floor of the meter
        // strictly increasing above 0
        for r in 1..255u8 {
            assert!(current_milliamps(r + 1) > current_milliamps(r));
        }
        // eric's CLP power factors 0.23128, 0.098, 0.61544 are raws 59, 25, 157 exactly.
        assert_eq!(power_factor_milli(59), 231);
        assert_eq!(power_factor_milli(25), 98);
        assert_eq!(power_factor_milli(157), 615);
    }

    #[test]
    fn rejects_stm_and_wrong_length() {
        let mut raw = [0u8; BLOCK_LEN as usize];
        raw[0] = STM_MARKER;
        assert!(Image::from_block(&raw).is_none());
        assert!(Image::from_block(&[0u8; 37]).is_none());
    }
}
