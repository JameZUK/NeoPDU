//! px-panel: the Dominion PX front panel from our kernel.
//!   px-panel temp                     board temperature (TMP101 via hwmon)
//!   px-panel raw ADDR BYTE            write one byte to the expander at ADDR on bus 0 (hex), read it back
//!   px-panel read ADDR                read the expander's pins
//!   px-panel keys SECONDS             print button events for a while
//!   px-panel show CHN VAL             the two displays: CHN on the 2-digit, VAL on the 3-digit
//!   px-panel blank | lamp             all digits off | all segments on (stock's lamp test)
//!   px-panel thermo SECONDS           "t" and the board temperature, updated every second
use px_panel::{Expander, hwmon, parse_event, saa1064, temp_milli_c};
use std::io::Read;
use std::process::exit;
use std::time::{Duration, Instant};

fn die(msg: &str) -> ! {
    eprintln!("px-panel: {msg}");
    exit(1)
}

fn hex(s: &str) -> u16 {
    u16::from_str_radix(s.trim_start_matches("0x"), 16)
        .unwrap_or_else(|_| die(&format!("bad hex {s}")))
}

/// Write both displays the way stock does: control word, then each digit register.
fn show(chn: &str, val: &str) {
    for (addr, text, digits) in [(saa1064::CHANNEL, chn, 2), (saa1064::VALUE, val, 3)] {
        let mut d = Expander::open(0, addr).unwrap_or_else(|e| die(&e.to_string()));
        d.write_reg(0, saa1064::CONTROL)
            .unwrap_or_else(|e| die(&e.to_string()));
        for (reg, byte) in saa1064::registers(text, digits) {
            d.write_reg(reg, byte)
                .unwrap_or_else(|e| die(&e.to_string()));
        }
    }
    println!("display: [{chn}] [{val}]");
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    match (a.get(1).map(String::as_str), a.len()) {
        (Some("temp"), 2) => {
            let d = hwmon("tmp101").unwrap_or_else(|| die("no tmp101 hwmon"));
            let t = temp_milli_c(&d).unwrap_or_else(|e| die(&e.to_string()));
            println!("{:.3} C", f64::from(t) / 1000.0);
        }
        (Some("raw"), 4) => {
            let (addr, byte) = (hex(&a[2]), hex(&a[3]));
            let mut e = Expander::open(0, addr).unwrap_or_else(|e| die(&e.to_string()));
            e.write(byte as u8).unwrap_or_else(|e| die(&e.to_string()));
            println!(
                "{addr:#04x} <- {byte:#04x}, reads {:#04x}",
                e.read().unwrap_or_else(|e| die(&e.to_string()))
            );
        }
        (Some("read"), 3) => {
            let addr = hex(&a[2]);
            let mut e = Expander::open(0, addr).unwrap_or_else(|e| die(&e.to_string()));
            println!(
                "{addr:#04x}: {:#04x}",
                e.read().unwrap_or_else(|e| die(&e.to_string()))
            );
        }
        (Some("keys"), 3) => {
            let secs: u64 = a[2].parse().unwrap_or_else(|_| die("bad seconds"));
            let mut f =
                std::fs::File::open("/dev/input/event0").unwrap_or_else(|e| die(&e.to_string()));
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut b = [0u8; 16];
                while f.read_exact(&mut b).is_ok() {
                    if let Some(k) = parse_event(&b) {
                        let _ = tx.send(k);
                    }
                }
            });
            let end = Instant::now() + Duration::from_secs(secs);
            while let Some(left) = end.checked_duration_since(Instant::now()) {
                if let Ok(k) = rx.recv_timeout(left) {
                    println!(
                        "key {} {}",
                        k.code,
                        ["released", "pressed", "repeat"]
                            .get(k.value as usize)
                            .unwrap_or(&"?")
                    );
                }
            }
        }
        (Some("show"), 4) => show(&a[2], &a[3]),
        (Some("blank"), 2) => {
            for addr in [saa1064::CHANNEL, saa1064::VALUE] {
                let mut d = Expander::open(0, addr).unwrap_or_else(|e| die(&e.to_string()));
                d.write_reg(0, saa1064::CONTROL_BLANK)
                    .unwrap_or_else(|e| die(&e.to_string()));
            }
            println!("blanked");
        }
        (Some("lamp"), 2) => {
            for (addr, regs) in [
                (saa1064::CHANNEL, &[3u8, 1][..]),
                (saa1064::VALUE, &[3u8, 2, 1][..]),
            ] {
                let mut d = Expander::open(0, addr).unwrap_or_else(|e| die(&e.to_string()));
                d.write_reg(0, saa1064::CONTROL)
                    .unwrap_or_else(|e| die(&e.to_string()));
                for &r in regs {
                    d.write_reg(r, 0xFF).unwrap_or_else(|e| die(&e.to_string()));
                }
            }
            println!("lamp test: all segments on");
        }
        (Some("thermo"), 3) => {
            let secs: u64 = a[2].parse().unwrap_or_else(|_| die("bad seconds"));
            let dir = hwmon("tmp101").unwrap_or_else(|| die("no tmp101 hwmon"));
            for _ in 0..secs {
                let t = temp_milli_c(&dir).unwrap_or_else(|e| die(&e.to_string()));
                show("t", &format!("{:.1}", f64::from(t) / 1000.0));
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        _ => die(
            "usage: px-panel temp | raw ADDR BYTE | read ADDR | keys SECONDS | show CHN VAL | blank | lamp | thermo SECONDS",
        ),
    }
}
