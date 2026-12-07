//! Regression tests against real traffic: the two replies captured from a DPCR8A-16's relay boards on
//! 2026-12-06, and the stock firmware's own readings (its CLP) taken 16 s later.

use px_relay::check::Check;
use px_relay::{cmd, frame, regs, topo};

const RX_20: &[u8] = &[
    0xa0, 0x20, 0x01, 0x42, 0x3e, 0x30, 0xf4, 0x1c, 0x32, 0x29, 0x3c, 0x00, 0x11, 0x0f, 0x1c, 0x00,
    0x11, 0x12, 0x9b, 0x00, 0x11, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x20, 0x00, 0xca, 0xc3,
    0x30, 0x18, 0xf4, 0xf4, 0xf4, 0xf4, 0xf4, 0x02, 0x00, 0x22, 0x0b, 0xa5,
];
const RX_21: &[u8] = &[
    0xa0, 0x21, 0x01, 0x42, 0x3e, 0x10, 0xef, 0x1c, 0x32, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00,
    0x20, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x30, 0x00, 0x00, 0x00, 0x30, 0x00, 0xca, 0xc3,
    0x30, 0x18, 0xef, 0xef, 0xef, 0x00, 0x00, 0x02, 0x00, 0x6e, 0x30, 0xa5,
];

fn decode(wire: &[u8]) -> frame::Frame {
    let mut d = frame::Decoder::new(Check::Crc16);
    let mut out = None;
    for &b in wire {
        if let Some(r) = d.push(b) {
            out = Some(r.expect("captured frame must decode with a good CRC"));
        }
    }
    out.expect("one frame")
}

fn image(wire: &[u8], addr: u8) -> regs::Image {
    let f = decode(wire);
    assert_eq!(f.addr(), addr);
    let data = cmd::parse_read_reply(f.payload(), regs::BLOCK_LEN).unwrap();
    regs::Image::from_block(data).expect("sw-PSoC block")
}

#[test]
fn requests_we_sent_match_the_encoder() {
    // The PSoCs answered these, so they are right on the wire (CRC low byte first).
    let req = cmd::read(0, regs::BLOCK_LEN).unwrap();
    let a = frame::encode(0x20, req.as_bytes(), Check::Crc16).unwrap();
    let b = frame::encode(0x21, req.as_bytes(), Check::Crc16).unwrap();
    assert_eq!(
        a.as_bytes(),
        [0xa0, 0x20, 0x01, 0x80, 0x26, 0x82, 0xdb, 0xa5]
    );
    assert_eq!(
        b.as_bytes(),
        [0xa0, 0x21, 0x01, 0x80, 0x26, 0x36, 0xad, 0xa5]
    );
}

#[test]
fn captured_replies_decode() {
    let i20 = image(RX_20, 0x20);
    let i21 = image(RX_21, 0x21);
    for img in [&i20, &i21] {
        assert_eq!(img.reg(regs::HW_VERSION), 0x42);
        assert_eq!(img.reg(regs::FW_VERSION), 0x3e);
        assert_eq!(img.reg(regs::LINE_FREQUENCY), 50);
        assert!(!img.needs_reset_recovery());
    }
    assert_eq!(i20.reg(regs::BOARD_VOLTAGE), 244);
    assert_eq!(i21.reg(regs::BOARD_VOLTAGE), 239);
}

#[test]
fn relay_states_match_the_clp() {
    // CLP before and after: outlets 1-3 on, 4-8 off.
    let i20 = image(RX_20, 0x20);
    let i21 = image(RX_21, 0x21);
    let model = topo::Model::from_config("8x1").unwrap();
    for outlet in 1..=8u8 {
        let (addr, k) = model.locate(outlet).unwrap();
        let img = if addr == 0x20 { &i20 } else { &i21 };
        assert_eq!(img.relay_on(k), outlet <= 3, "outlet {outlet}");
        let ctrl = img.reg(regs::outlet_control(k));
        assert_eq!(
            ctrl,
            if outlet <= 3 { 0x11 } else { 0x20 },
            "outlet {outlet} control byte"
        );
    }
    // Locals 3-4 of the 3-outlet PSoC 0x21 don't exist: 0x30 and no voltage.
    for k in 3..5 {
        assert_eq!(i21.reg(regs::outlet_control(k)), 0x30);
        assert_eq!(i21.reg(regs::outlet_voltage(k)), 0);
    }
}

#[test]
fn current_conversion_reproduces_erics_readings() {
    let i20 = image(RX_20, 0x20);
    // eric's CLP: R.01 0.289068 A, R.02 0.149624 A, R.03 0.161436 A.
    let want_ma = [289, 150, 161];
    for (k, want) in want_ma.iter().enumerate() {
        let raw = i20.reg(regs::outlet_current(k as u8));
        assert_eq!(regs::current_milliamps(raw), *want, "outlet {}", k + 1);
    }
    assert_eq!(regs::current_milliamps(0), 0);
}

/// The first write, to outlet 8's LED on a DPCR8A-16 (PSoC 0x21, control reg 0x11), 2026-12-06: our two
/// write frames and the PSoC's acknowledgements.
#[test]
fn write_proof_frames() {
    let set = cmd::write(regs::outlet_control(2), &[0x60]).unwrap();
    let restore = cmd::write(regs::outlet_control(2), &[0x20]).unwrap();
    assert_eq!(
        frame::encode(0x21, set.as_bytes(), Check::Crc16)
            .unwrap()
            .as_bytes(),
        [0xa0, 0x21, 0x01, 0x11, 0x60, 0xee, 0xae, 0xa5]
    );
    assert_eq!(
        frame::encode(0x21, restore.as_bytes(), Check::Crc16)
            .unwrap()
            .as_bytes(),
        [0xa0, 0x21, 0x01, 0x11, 0x20, 0x2a, 0xe6, 0xa5]
    );
    // The acks echo the data byte after the command byte.
    for (wire, data) in [
        (&[0xa0u8, 0x21, 0x01, 0x60, 0xfd, 0x22, 0xa5][..], 0x60u8),
        (&[0xa0, 0x21, 0x01, 0x20, 0x39, 0x6a, 0xa5][..], 0x20),
    ] {
        let f = decode(wire);
        assert_eq!(f.addr(), 0x21);
        assert_eq!(f.payload(), [0x01, data]);
        assert!(cmd::parse_write_reply(f.payload()).is_ok());
    }
}

/// The first relay switch, outlet 8 on a DPCR8A-16, 2026-12-06 16:33 UTC: relay on, read back, relay off,
/// read back.
#[test]
fn relay_proof_frames() {
    let on = cmd::write(regs::outlet_control(2), &[0x21]).unwrap();
    assert_eq!(
        frame::encode(0x21, on.as_bytes(), Check::Crc16)
            .unwrap()
            .as_bytes(),
        [0xa0, 0x21, 0x01, 0x11, 0x21, 0x0b, 0xf6, 0xa5]
    );
    // The ON write was acknowledged with the data echoed.
    let ack = decode(&[0xa0, 0x21, 0x01, 0x21, 0x18, 0x7a, 0xa5]);
    assert_eq!(ack.payload(), [0x01, 0x21]);
    // Read-back with the relay on: outlet 8 (local 2) on, every other relay bit unchanged.
    const RX_ON: &[u8] = &[
        0xa0, 0x21, 0x01, 0x42, 0x3e, 0x10, 0xef, 0x1c, 0x32, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00,
        0x00, 0x20, 0x00, 0x00, 0x00, 0x21, 0x00, 0x00, 0x00, 0x30, 0x00, 0x00, 0x00, 0x30, 0x00,
        0xca, 0xc3, 0x30, 0x18, 0xef, 0xef, 0xef, 0x00, 0x00, 0x02, 0x00, 0x98, 0xe5, 0xa5,
    ];
    let img = image(RX_ON, 0x21);
    assert!(img.relay_on(2));
    assert!(!img.relay_on(0) && !img.relay_on(1));
    // The OFF write got no acknowledgement at all, but the next read showed it applied:
    // the original block, byte for byte.
    const RX_OFF: &[u8] = &[
        0xa0, 0x21, 0x01, 0x42, 0x3e, 0x10, 0xef, 0x1c, 0x32, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00,
        0x00, 0x20, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x30, 0x00, 0x00, 0x00, 0x30, 0x00,
        0xca, 0xc3, 0x30, 0x18, 0xef, 0xef, 0xef, 0x00, 0x00, 0x02, 0x00, 0x6e, 0x30, 0xa5,
    ];
    assert_eq!(RX_OFF, RX_21);
    assert!(!image(RX_OFF, 0x21).relay_on(2));
}
