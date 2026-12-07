//! Randomness for the crypto crates on the device. Static uClibc has no `dlsym`, which the
//! `getrandom` crates use to find `getrandom()` at run time, so on uClibc both versions get a custom
//! backend that calls uClibc's `getrandom()` directly (kernel 6.18 has the syscall). The eabi build
//! sets `--cfg getrandom_backend="custom"` (rust/xbuild.sh). Elsewhere they use their defaults.
#[cfg(target_env = "uclibc")]
mod uclibc {
    unsafe extern "C" {
        fn getrandom(buf: *mut u8, len: usize, flags: u32) -> isize;
    }

    fn fill(dest: &mut [u8]) -> bool {
        let mut off = 0;
        while off < dest.len() {
            // SAFETY: writes at most dest.len() - off bytes into dest[off..].
            let r = unsafe { getrandom(dest[off..].as_mut_ptr(), dest.len() - off, 0) };
            if r <= 0 {
                return false;
            }
            off += r as usize;
        }
        true
    }

    fn custom02(dest: &mut [u8]) -> Result<(), getrandom02::Error> {
        if fill(dest) {
            Ok(())
        } else {
            Err(getrandom02::Error::UNSUPPORTED)
        }
    }
    getrandom02::register_custom_getrandom!(custom02);

    /// The getrandom 0.3 custom backend.
    #[unsafe(no_mangle)]
    unsafe extern "Rust" fn __getrandom_v03_custom(
        dest: *mut u8,
        len: usize,
    ) -> Result<(), getrandom::Error> {
        // SAFETY: getrandom passes a valid buffer of `len` bytes.
        let s = unsafe { core::slice::from_raw_parts_mut(dest, len) };
        if fill(s) {
            Ok(())
        } else {
            Err(getrandom::Error::UNSUPPORTED)
        }
    }
}
