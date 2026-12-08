//! `/sbin/px-console`: the serial console (the front RJ-45 port, ttyS0), from inittab in place of a bare shell.
//!
//! It waits for Enter, then does what `px_console::decide` says: a root shell, the console password first, or
//! nothing (the setting is off). Wrong passwords cost 3 s each, and three in a row 30 s. Shells opened and wrong
//! passwords go to the kernel log and to pxd's event log (`/tmp/pxd-console`). When the shell ends, init starts
//! this again.
use px_console::{Access, CONF, FAILING, NOTES, Setting, decide, verify};
use std::ffi::c_char;
use std::io::{BufRead, Write};
use std::time::Duration;

const DATA: &str = "/flash/data";
const TRIES: u32 = 3;

fn main() {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    loop {
        let _ = write!(
            out,
            "\r\n{}NeoPDU's serial console. Press Enter.\r\n",
            hostname().map(|h| format!("{h}: ")).unwrap_or_default()
        );
        let _ = out.flush();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).unwrap_or(0) == 0 {
            // No terminal (or it went away): init starts this again.
            std::thread::sleep(Duration::from_secs(5));
            return;
        }
        let (access, why) = decide(setting(), failing().as_deref());
        if let Some(w) = &why {
            say(&mut out, &format!("NeoPDU {w}."));
        }
        match access {
            Access::Closed => {
                say(
                    &mut out,
                    "The serial console is off. An admin turns it on in the web UI: Settings › SSH and console.",
                );
            }
            Access::Shell => {
                note(&format!(
                    "a shell opened without a password{}",
                    if why.is_some() {
                        " (as the way back)"
                    } else {
                        ""
                    }
                ));
                shell(&mut out);
            }
            Access::Password(hash) => {
                for n in 1..=TRIES {
                    let Some(pw) = ask(&mut out, "Password: ") else {
                        break;
                    };
                    if verify(&hash, &pw) {
                        note("a shell opened with the console password");
                        shell(&mut out);
                    }
                    note("a wrong console password");
                    std::thread::sleep(Duration::from_secs(3));
                    say(&mut out, "Wrong password.");
                    if n == TRIES {
                        std::thread::sleep(Duration::from_secs(30));
                    }
                }
            }
        }
    }
}

/// The saved setting: `Ok(None)` when none is saved.
fn setting() -> Result<Option<Setting>, String> {
    let p = std::path::Path::new(DATA).join(CONF);
    match std::fs::read_to_string(&p) {
        Ok(t) => Setting::parse(&t).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Why NeoPDU counts as failing, if it does.
fn failing() -> Option<String> {
    let mode = std::fs::read_to_string("/tmp/flash-mode").unwrap_or_default();
    if !matches!(mode.trim(), "rw" | "ro") {
        return Some("has no flash to start from".into());
    }
    std::path::Path::new(FAILING)
        .exists()
        .then(|| "keeps failing to start".into())
}

fn say(out: &mut impl Write, msg: &str) {
    let _ = write!(out, "{msg}\r\n");
    let _ = out.flush();
}

/// To the kernel log, and for pxd's event log.
fn note(msg: &str) {
    if let Ok(mut k) = std::fs::OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = writeln!(k, "px: console: {msg}");
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(NOTES)
    {
        let _ = writeln!(f, "{now} {msg}");
    }
}

unsafe extern "C" {
    fn execv(path: *const c_char, argv: *const *const c_char) -> i32;
    fn setenv(name: *const c_char, value: *const c_char, overwrite: i32) -> i32;
    fn tcgetattr(fd: i32, t: *mut u32) -> i32;
    fn tcsetattr(fd: i32, when: i32, t: *const u32) -> i32;
    fn gethostname(name: *mut c_char, len: usize) -> i32;
}

/// The host name (gethostname: the installed kernel has no `/proc/sys`), if one is set.
fn hostname() -> Option<String> {
    let mut buf = [0u8; 65];
    // SAFETY: the buffer is writable for its whole length, one byte is kept for the terminating NUL.
    if unsafe { gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) } != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    let h = String::from_utf8_lossy(&buf[..end]).trim().to_string();
    (!h.is_empty() && h != "(none)").then_some(h)
}

/// A login shell (`-sh`, so it reads /etc/profile), in place of this program.
fn shell(out: &mut impl Write) {
    let _ = std::env::set_current_dir("/root");
    let (home, root) = (c"HOME", c"/root");
    let (path, arg0) = (c"/bin/sh", c"-sh");
    let argv = [arg0.as_ptr(), std::ptr::null()];
    // SAFETY: NUL-terminated strings and a NULL-terminated argv; nothing else runs in this process
    // (no threads), so setenv can't race. execv returns only on failure.
    unsafe {
        setenv(home.as_ptr(), root.as_ptr(), 1);
        execv(path.as_ptr(), argv.as_ptr());
    }
    say(
        out,
        &format!("no shell: {}", std::io::Error::last_os_error()),
    );
    std::thread::sleep(Duration::from_secs(5));
    std::process::exit(1);
}

// The terminal's settings as tcgetattr has them: c_iflag, c_oflag, c_cflag, c_lflag, then the rest (60 bytes on
// uClibc and glibc alike; this buffer is larger).
const ECHO: u32 = 0o10;
const ECHONL: u32 = 0o100;
const LFLAG: usize = 3;
const TCSANOW: i32 = 0;

/// A line read without echo. None: no terminal input.
fn ask(out: &mut impl Write, prompt: &str) -> Option<String> {
    let _ = write!(out, "{prompt}");
    let _ = out.flush();
    let mut t = [0u32; 32];
    // SAFETY: the buffer is larger than struct termios, and only fd 0 is touched.
    let saved = (unsafe { tcgetattr(0, t.as_mut_ptr()) } == 0).then_some(t);
    if let Some(mut q) = saved {
        q[LFLAG] = (q[LFLAG] & !ECHO) | ECHONL;
        // SAFETY: as above.
        unsafe { tcsetattr(0, TCSANOW, q.as_ptr()) };
    }
    let mut line = String::new();
    let n = std::io::stdin().lock().read_line(&mut line).unwrap_or(0);
    match saved {
        // SAFETY: as above.
        Some(t) => unsafe {
            tcsetattr(0, TCSANOW, t.as_ptr());
        },
        None => {
            let _ = write!(out, "\r\n");
        }
    }
    (n > 0).then(|| line.trim_end_matches(['\r', '\n']).to_string())
}
