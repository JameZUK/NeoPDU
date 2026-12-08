//! The real bus: `/dev/ttyS1`, 57600 8N2, RS-485 direction switched by the kernel (8250 em485 with
//! patch 0007). The timing rules were measured on the hardware: 5 ms quiet
//! before each request, 240 ms reply window, 3 attempts per read. The engine adds the 50 ms relay
//! settle and the read-back verification.
use crate::bus::{Bus, BusError, BusStats};
use px_relay::check::Check;
use px_relay::frame::{self, Decoder};
use px_relay::{cmd, regs};
use std::ffi::{c_int, c_ulong};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 32],
    ispeed: u32,
    ospeed: u32,
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

unsafe extern "C" {
    fn tcgetattr(fd: c_int, t: *mut Termios) -> c_int;
    fn tcsetattr(fd: c_int, act: c_int, t: *const Termios) -> c_int;
    fn cfmakeraw(t: *mut Termios);
    fn cfsetispeed(t: *mut Termios, s: u32) -> c_int;
    fn cfsetospeed(t: *mut Termios, s: u32) -> c_int;
    fn tcflush(fd: c_int, q: c_int) -> c_int;
    fn poll(fds: *mut PollFd, n: c_ulong, timeout: c_int) -> c_int;
    fn ioctl(fd: c_int, req: c_ulong, ...) -> c_int;
}

const B57600: u32 = 0o010001;
const CSIZE: u32 = 0o60;
const CS8: u32 = 0o60;
const CSTOPB: u32 = 0o100;
const CREAD: u32 = 0o200;
const PARENB: u32 = 0o400;
const CLOCAL: u32 = 0o4000;
const CRTSCTS: u32 = 0o20000000000;
const TCIFLUSH: c_int = 0;
const POLLIN: i16 = 1;
const TIOCGRS485: c_ulong = 0x542E;
const SER_RS485_ENABLED: u32 = 1;
const O_NOCTTY: i32 = 0o400;
/// Quiet time before each request (a PSoC misses requests sent <3 ms after another's reply).
pub const BUS_GAP: Duration = Duration::from_millis(5);

pub struct SerialBus {
    dev: File,
    last: Instant,
    stats: BusStats,
}

impl SerialBus {
    /// Open and configure the port. `require_rs485`: refuse unless the kernel's RS-485 mode is on
    /// (always on the device; a pty in tests has none).
    pub fn open(path: &str, require_rs485: bool) -> Result<Self, String> {
        let dev = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NOCTTY)
            .open(path)
            .map_err(|e| format!("{path}: {e}"))?;
        let fd = dev.as_raw_fd();
        if require_rs485 {
            let mut rs485 = [0u32; 8];
            // SAFETY: TIOCGRS485 fills a struct serial_rs485 (32 bytes).
            if unsafe { ioctl(fd, TIOCGRS485, rs485.as_mut_ptr()) } != 0
                || rs485[0] & SER_RS485_ENABLED == 0
            {
                return Err(format!("{path}: kernel RS-485 mode is off"));
            }
        }
        // SAFETY: a zeroed termios filled by tcgetattr; raw 57600 8N2 (the stock line settings).
        unsafe {
            let mut t: Termios = std::mem::zeroed();
            if tcgetattr(fd, &mut t) != 0 {
                return Err(format!(
                    "{path}: tcgetattr: {}",
                    std::io::Error::last_os_error()
                ));
            }
            cfmakeraw(&mut t);
            cfsetispeed(&mut t, B57600);
            cfsetospeed(&mut t, B57600);
            t.cflag = (t.cflag & !(CSIZE | PARENB | CRTSCTS)) | CS8 | CSTOPB | CREAD | CLOCAL;
            if tcsetattr(fd, 0, &t) != 0 {
                return Err(format!(
                    "{path}: tcsetattr: {}",
                    std::io::Error::last_os_error()
                ));
            }
        }
        Ok(Self {
            dev,
            last: Instant::now(),
            stats: BusStats::default(),
        })
    }

    /// One request, one reply window. `Ok(None)` = nothing valid from `addr`.
    fn exchange(&mut self, addr: u8, payload: &[u8]) -> Result<Option<Vec<u8>>, BusError> {
        if let Some(wait) = (self.last + BUS_GAP).checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        let fd = self.dev.as_raw_fd();
        // SAFETY: discard stale input on our own fd.
        unsafe { tcflush(fd, TCIFLUSH) };
        let f = frame::encode(addr, payload, Check::Crc16)
            .map_err(|e| BusError::Io(format!("{e:?}")))?;
        self.dev
            .write_all(f.as_bytes())
            .map_err(|e| BusError::Io(e.to_string()))?;
        self.stats.exchanges += 1;
        let deadline = Instant::now() + Duration::from_millis(u64::from(cmd::REPLY_TIMEOUT_MS));
        let mut dec = Decoder::new(Check::Crc16);
        let mut buf = [0u8; 256];
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let mut p = PollFd {
                fd,
                events: POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd for our own fd.
            if unsafe { poll(&mut p, 1, left.as_millis().max(1) as c_int) } <= 0 {
                continue;
            }
            let n = self
                .dev
                .read(&mut buf)
                .map_err(|e| BusError::Io(e.to_string()))?;
            for &b in &buf[..n] {
                match dec.push(b) {
                    Some(Ok(fr)) if fr.addr() == addr => {
                        self.last = Instant::now();
                        return Ok(Some(fr.payload().to_vec()));
                    }
                    Some(_) => dec.reset(),
                    None => {}
                }
            }
        }
        self.last = Instant::now();
        self.stats.no_reply += 1;
        Ok(None)
    }
}

impl Bus for SerialBus {
    fn read_block(&mut self, addr: u8) -> Result<regs::Image, BusError> {
        let req = cmd::read(0, regs::BLOCK_LEN).map_err(|e| BusError::Io(format!("{e:?}")))?;
        for _ in 0..cmd::ATTEMPTS {
            if let Some(p) = self.exchange(addr, req.as_bytes())?
                && let Some(img) = cmd::parse_read_reply(&p, regs::BLOCK_LEN)
                    .ok()
                    .and_then(regs::Image::from_block)
            {
                return Ok(img);
            }
        }
        Err(BusError::NoReply(addr))
    }

    fn write_reg(&mut self, addr: u8, reg: u8, value: u8) -> Result<bool, BusError> {
        // A wrong index could start a board's bootloader or rewrite its calibration (regs::host_may_write).
        if !regs::host_may_write(reg) {
            return Err(BusError::Io(format!(
                "refused: register {reg:#04x} isn't one pxd may write"
            )));
        }
        let req = cmd::write(reg, &[value]).map_err(|e| BusError::Io(format!("{e:?}")))?;
        self.stats.writes += 1;
        let acked = matches!(self.exchange(addr, req.as_bytes())?,
            Some(p) if cmd::parse_write_reply(&p).is_ok() && p.get(1) == Some(&value));
        if !acked {
            self.stats.writes_unacked += 1;
        }
        Ok(acked)
    }

    /// Not counted: the System page's counters are the boards' traffic, and the model check's reads
    /// of empty addresses would show as missed replies.
    fn probe(&mut self, addr: u8) -> bool {
        let before = self.stats;
        let found = self.read_block(addr).is_ok();
        self.stats = before;
        found
    }

    fn stats(&self) -> BusStats {
        self.stats
    }
}
