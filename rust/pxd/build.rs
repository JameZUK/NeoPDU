//! Build details for About NeoPDU (`src/about.rs`): the commit pxd was built from and its date, whether pxd's
//! sources had changes not yet committed, the compiler, the C library, and the versions of the libraries that
//! matter (from Cargo.lock).
//!
//! Git runs without optional locks, so the build never rewrites the index, and the script reruns only when
//! pxd's sources or the branch's commit change.
use std::path::Path;
use std::process::Command;

/// pxd's own sources and the crates of ours it builds from.
const OURS: [&str; 4] = [
    "rust/pxd",
    "rust/px-relay",
    "rust/px-panel",
    "rust/Cargo.lock",
];
/// Libraries the About dialog names.
const CRATES: [&str; 3] = ["rustls", "rustls-rustcrypto", "argon2"];

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let o = Command::new(cmd)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn set(key: &str, value: &str) {
    println!("cargo:rustc-env={key}={value}");
}

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let repo = Path::new(&dir).join("../..");
    let r = repo.to_str().expect("a UTF-8 path");
    let git = |args: &[&str]| {
        let mut a = vec!["-C", r];
        a.extend_from_slice(args);
        run("git", &a)
    };

    let commit = git(&["rev-parse", "--short=10", "HEAD"]);
    let time = commit.as_ref().and(git(&["log", "-1", "--format=%ct"]));
    let mut status = vec!["status", "--porcelain", "--"];
    status.extend(OURS);
    let modified = commit.as_ref().and(git(&status)).map(|s| !s.is_empty());
    set("PXD_COMMIT", commit.as_deref().unwrap_or(""));
    set("PXD_COMMIT_TIME", time.as_deref().unwrap_or(""));
    set(
        "PXD_MODIFIED",
        match modified {
            Some(true) => "1",
            Some(false) => "0",
            None => "",
        },
    );

    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let v = run(&rustc, &["--version"]).unwrap_or_default();
    set("PXD_RUSTC", v.strip_prefix("rustc ").unwrap_or(&v));
    set("PXD_TARGET", &std::env::var("TARGET").unwrap_or_default());
    set("PXD_LIBC", &libc());
    // Keys whose signatures mark an update as signed (`src/update.rs`): base64 Ed25519 public keys,
    // comma-separated. None: every update shows as unsigned.
    // update-keys.pub (one a line, # comments) and PXD_UPDATE_KEYS.
    println!("cargo:rerun-if-env-changed=PXD_UPDATE_KEYS");
    println!("cargo:rerun-if-changed=update-keys.pub");
    let mut keys: Vec<String> = std::fs::read_to_string("update-keys.pub")
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect();
    keys.extend(
        std::env::var("PXD_UPDATE_KEYS")
            .unwrap_or_default()
            .split(',')
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty()),
    );
    set("PXD_UPDATE_KEYS", &keys.join(","));

    let lock = std::fs::read_to_string(repo.join("rust/Cargo.lock")).unwrap_or_default();
    let crates: Vec<String> = CRATES
        .iter()
        .filter_map(|c| locked_version(&lock, c).map(|v| format!("{c} {v}")))
        .collect();
    set("PXD_CRATES", &crates.join(","));

    for p in OURS {
        println!("cargo:rerun-if-changed={}", repo.join(p).display());
    }
    // A commit moves the branch's ref (loose, or packed); a checkout moves HEAD.
    let g = repo.join(".git");
    println!("cargo:rerun-if-changed={}", g.join("HEAD").display());
    let head = std::fs::read_to_string(g.join("HEAD")).unwrap_or_default();
    if let Some(r) = head.trim().strip_prefix("ref: ") {
        let f = g.join(r);
        if f.exists() {
            println!("cargo:rerun-if-changed={}", f.display());
        }
    }
    if g.join("packed-refs").exists() {
        println!("cargo:rerun-if-changed={}", g.join("packed-refs").display());
    }
}

/// The C library: uClibc-ng's version from the Buildroot toolchain's headers (the cross-build), or the host's.
fn libc() -> String {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("uclibc") {
        return "glibc".into();
    }
    let sysroot = run("arm-buildroot-linux-uclibcgnueabi-gcc", &["-print-sysroot"]);
    let cfg = sysroot
        .and_then(|s| {
            std::fs::read_to_string(Path::new(&s).join("usr/include/bits/uClibc_config.h")).ok()
        })
        .unwrap_or_default();
    let n = |m: &str| {
        cfg.lines()
            .find_map(|l| l.strip_prefix(&format!("#define __UCLIBC_{m}__ ")))
            .map(|v| v.trim().to_string())
    };
    match (n("MAJOR"), n("MINOR"), n("SUBLEVEL")) {
        (Some(a), Some(b), Some(c)) => format!("uClibc-ng {a}.{b}.{c}"),
        _ => "uClibc-ng".into(),
    }
}

/// A package's version in Cargo.lock (the first, if several are locked).
fn locked_version(lock: &str, name: &str) -> Option<String> {
    let mut lines = lock.lines();
    while let Some(l) = lines.next() {
        if l == format!("name = \"{name}\"") {
            return lines
                .next()?
                .strip_prefix("version = \"")?
                .strip_suffix('"')
                .map(String::from);
        }
    }
    None
}
