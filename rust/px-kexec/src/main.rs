//! kexec for trial kernels (our Linux 6.18, EABI): boot the next trial kernel straight from the
//! running one, without a reset, U-Boot or the stock system in between.
//!
//!   px-kexec load FILE    kexec_load FILE (a zImage with its DTB appended, as px-boot takes it)
//!                         as one segment at LOAD_ADDR, entry at its first byte
//!   px-kexec exec         reboot(LINUX_REBOOT_CMD_KEXEC) into the loaded kernel
//!
//! `/sbin/px-next` wraps both: it also feeds px-boot's watchdog (so the next kernel gets the full
//! time) and stops the Ethernet MAC's DMA first. The watchdog stays the fail-safe: a hung kernel
//! stops feeding it, and the unit resets into the stock system.
//!
//! The image is mapped, not read: on a 32 MB unit with it in tmpfs, a second 4.5 MB copy here left
//! too little for the kernel's own (the OOM killer stopped px-kexec on 2026-12-07, 16:21).
use std::ffi::{c_int, c_long, c_void};
use std::process::exit;

/// 16 MB: clear of the decompressed kernel at 0x8000 (about 5 MB) and below the log window at
/// 0x01600000 (reserved in the device tree), with room for the decompressor's stack and heap.
const LOAD_ADDR: usize = 0x0100_0000;
const MAX_LEN: usize = 0x0050_0000;
const PAGE: usize = 4096;

#[cfg(target_arch = "arm")]
mod nr {
    pub const KEXEC_LOAD: std::ffi::c_long = 347;
    pub const REBOOT: std::ffi::c_long = 88;
}
#[cfg(not(target_arch = "arm"))]
mod nr {
    // Host builds only check the logic; these are x86-64's numbers.
    pub const KEXEC_LOAD: std::ffi::c_long = 246;
    pub const REBOOT: std::ffi::c_long = 169;
}

// The kernel compares the low 32 bits, so the sign-extended value is fine on 64-bit hosts too.
const LINUX_REBOOT_MAGIC1: c_long = 0xfee1_deadu32 as i32 as c_long;
const LINUX_REBOOT_MAGIC2: c_long = 672_274_793;
const LINUX_REBOOT_CMD_KEXEC: c_long = 0x4558_4543;

#[repr(C)]
struct KexecSegment {
    buf: *const u8,
    bufsz: usize,
    mem: usize,
    memsz: usize,
}

unsafe extern "C" {
    fn syscall(num: c_long, ...) -> c_long;
    // off_t is a long on both targets (32-bit uClibc without LFS; 64-bit hosts).
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: c_long,
    ) -> *mut c_void;
}

const PROT_READ: c_int = 1;
const MAP_PRIVATE: c_int = 2;

/// The file, mapped read-only (its pages are the page cache's or tmpfs's own: no copy). Never unmapped:
/// the program ends soon after.
fn map(path: &str) -> &'static [u8] {
    use std::os::fd::AsRawFd;
    let f = std::fs::File::open(path).unwrap_or_else(|e| die(&format!("{path}: {e}")));
    let len = f
        .metadata()
        .unwrap_or_else(|e| die(&format!("{path}: {e}")))
        .len() as usize;
    if len == 0 || len > MAX_LEN {
        die(&format!("{path}: size {len} not in 1..{MAX_LEN}"));
    }
    // SAFETY: a fresh private read-only mapping of an open file, of its length; the mapping outlives
    // the fd, and nothing writes to the file while this short-lived program runs.
    let p = unsafe {
        mmap(
            std::ptr::null_mut(),
            len,
            PROT_READ,
            MAP_PRIVATE,
            f.as_raw_fd(),
            0,
        )
    };
    if p as isize == -1 {
        die(&format!(
            "{path}: mmap: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `p` maps `len` readable bytes for the rest of the program.
    unsafe { std::slice::from_raw_parts(p as *const u8, len) }
}

fn die(msg: &str) -> ! {
    eprintln!("px-kexec: {msg}");
    exit(1)
}

/// Check the image: a zImage (magic 0x016f2818 at offset 0x24) with a DTB appended (the zImage's own
/// end-of-image word at 0x2c points at it, and it starts with 0xd00dfeed).
fn check(data: &[u8]) -> Result<(), String> {
    if data.len() < 0x40 || data.len() > MAX_LEN {
        return Err(format!("size {} not in 64..{MAX_LEN}", data.len()));
    }
    let word = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
    if word(0x24) != 0x016f_2818 {
        return Err("not a zImage (no magic at 0x24)".into());
    }
    let end = (word(0x2c) - word(0x28)) as usize;
    if end + 4 > data.len() || data[end..end + 4] != [0xd0, 0x0d, 0xfe, 0xed] {
        return Err(format!("no DTB appended at the zImage's end ({end:#x})"));
    }
    Ok(())
}

fn load(path: &str) {
    let data = map(path);
    check(data).unwrap_or_else(|e| die(&format!("{path}: {e}")));
    let seg = KexecSegment {
        buf: data.as_ptr(),
        bufsz: data.len(),
        mem: LOAD_ADDR,
        memsz: data.len().div_ceil(PAGE) * PAGE,
    };
    // SAFETY: kexec_load(entry, nr_segments, segments, flags); the kernel copies the segment.
    let r = unsafe {
        syscall(
            nr::KEXEC_LOAD,
            LOAD_ADDR as c_long,
            1 as c_long,
            &raw const seg,
            0 as c_long,
        )
    };
    if r != 0 {
        die(&format!("kexec_load: {}", std::io::Error::last_os_error()));
    }
    println!("loaded {} bytes at {LOAD_ADDR:#x}", data.len());
}

fn exec() -> ! {
    // SAFETY: reboot(2) with the kexec command; it doesn't return on success.
    unsafe {
        syscall(
            nr::REBOOT,
            LINUX_REBOOT_MAGIC1,
            LINUX_REBOOT_MAGIC2,
            LINUX_REBOOT_CMD_KEXEC,
            0 as c_long,
        )
    };
    die(&format!(
        "reboot(KEXEC): {}",
        std::io::Error::last_os_error()
    ))
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("load") if args.len() == 3 => load(&args[2]),
        Some("check") if args.len() == 3 => {
            let data = map(&args[2]);
            check(data).unwrap_or_else(|e| die(&e));
            println!("ok: zImage with an appended DTB, {} bytes", data.len());
        }
        Some("exec") if args.len() == 2 => exec(),
        _ => die("usage: px-kexec load FILE | check FILE | exec"),
    }
}

#[cfg(test)]
mod tests {
    use super::check;

    fn image(dtb_ok: bool) -> Vec<u8> {
        let mut d = vec![0u8; 0x100];
        d[0x24..0x28].copy_from_slice(&0x016f_2818u32.to_le_bytes());
        d[0x28..0x2c].copy_from_slice(&0u32.to_le_bytes());
        d[0x2c..0x30].copy_from_slice(&0x80u32.to_le_bytes());
        if dtb_ok {
            d[0x80..0x84].copy_from_slice(&[0xd0, 0x0d, 0xfe, 0xed]);
        }
        d
    }

    #[test]
    fn accepts_zimage_with_dtb() {
        assert!(check(&image(true)).is_ok());
    }

    #[test]
    fn rejects_missing_dtb_and_garbage() {
        assert!(check(&image(false)).is_err());
        assert!(check(&[0u8; 0x100]).is_err());
        assert!(check(&[0u8; 8]).is_err());
    }
}
