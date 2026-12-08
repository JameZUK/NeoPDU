//! Firmware updates from the UI: of pxd and the web UI (a program update), or of those and the kernel (a
//! system update).
//!
//! An update file (`.npu`) is `NEOPDU-UPDATE\n`, a little-endian u32 and that many bytes of JSON header (the
//! build, and each file's path, size and SHA-256), a u32 and that many bytes of Ed25519 signature (0 or 64,
//! over everything before it), then the files, in the header's order: `pxd`, the kernel image `uImage` in a
//! system update, and the web UI under `www/`. The header's build must match the one pxd's binary carries
//! (`BUILD_MARK`), and the binary must be for this CPU. A system update's header has `kernel` too, the
//! kernel's build stamp (its `/etc/px-build`), and format 2: pxd before 0.2.0 takes format 1 only, so a
//! program update is still made as format 1. Made with `pxd --make-update` (`tools/make-update.sh`).
//!
//! Installing runs the new version on trial, from RAM: kept within [`TRIAL`], or the version before comes
//! back by itself, as it was. A program update is written to `/flash/pxd` when it's kept. A system update's
//! kernel is started by kexec, and kept it's written as the system image (`/flash/system`, then `/uImage`):
//! `sysupdate.rs`.
use base64ct::{Base64, Encoding};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const MAGIC: &[u8] = b"NEOPDU-UPDATE\n";
/// The newest update format this pxd takes: 1, pxd and the web UI; 2, with the kernel.
pub const FORMAT: u32 = 2;
/// The largest update taken (bytes): today's are about 2.7 MB, 4.7 MB with the kernel.
pub const MAX_SIZE: usize = 7 * 1024 * 1024;
/// How long a new version runs on trial before it's undone.
pub const TRIAL: Duration = Duration::from_secs(600);
const MAX_FILES: usize = 300;
const MAX_HEADER: usize = 256 * 1024;

/// This build, findable in the binary by `build_of` (the update maker reads it, and the Firmware page reads
/// the system image's).
#[used]
static BUILD_MARK: &str = concat!(
    "NEOPDU-BUILD|",
    env!("CARGO_PKG_VERSION"),
    "|",
    env!("PXD_COMMIT"),
    "|",
    env!("PXD_COMMIT_TIME"),
    "|",
    env!("PXD_MODIFIED"),
    "|END"
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    pub version: String,
    /// Short git commit; empty if unknown.
    pub commit: String,
    /// The commit's time (Unix).
    pub built: Option<u64>,
    /// Built with changes not yet committed.
    pub modified: bool,
}

fn parse_mark(s: &str) -> Option<Build> {
    let p: Vec<&str> = s.split('|').collect();
    let [tag, version, commit, built, modified, end] = p.as_slice() else {
        return None;
    };
    let ok = |x: &str| x.len() <= 40 && x.bytes().all(|b| b.is_ascii_graphic());
    if *tag != "NEOPDU-BUILD" || *end != "END" || version.is_empty() || !ok(version) || !ok(commit)
    {
        return None;
    }
    Some(Build {
        version: version.to_string(),
        commit: commit.to_string(),
        built: built.parse().ok(),
        modified: *modified == "1",
    })
}

/// This pxd's build.
pub fn this_build() -> Build {
    parse_mark(BUILD_MARK).unwrap_or(Build {
        version: env!("CARGO_PKG_VERSION").into(),
        commit: String::new(),
        built: None,
        modified: false,
    })
}

/// The build a pxd binary carries.
pub fn build_of(bin: &[u8]) -> Option<Build> {
    const NEEDLE: &[u8] = b"NEOPDU-BUILD|";
    let mut from = 0;
    while let Some(i) = bin[from..].windows(NEEDLE.len()).position(|w| w == NEEDLE) {
        let at = from + i;
        let end = (at + 160).min(bin.len());
        if let Some(j) = bin[at..end].windows(4).position(|w| w == b"|END")
            && let Ok(s) = std::str::from_utf8(&bin[at..at + j + 4])
            && let Some(b) = parse_mark(s)
        {
            return Some(b);
        }
        from = at + 1;
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Header {
    pub format: u32,
    pub build: Build,
    /// A system update's kernel: its build stamp (`/etc/px-build`: "20261208T0657Z ee3e68f", with `+` after
    /// a test build's commit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    pub files: Vec<FileEntry>,
}

fn stamp_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
}

/// A checked update file.
#[derive(Debug, Clone)]
pub struct Parsed {
    pub header: Header,
    /// The trusted key that signed it (its fingerprint), if one did.
    pub signed: Option<String>,
    /// Signed, but by a key this pxd doesn't trust.
    pub unknown_signer: bool,
    /// Each file's bytes in the update.
    pub files: Vec<(String, Range<usize>)>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A key's short fingerprint: the first 8 bytes of its SHA-256, in hex.
pub fn fingerprint(k: &VerifyingKey) -> String {
    hex(&Sha256::digest(k.as_bytes())[..8])
}

/// The keys an update may be signed with (built in: `PXD_UPDATE_KEYS`).
pub fn trusted_keys() -> Vec<VerifyingKey> {
    env!("PXD_UPDATE_KEYS")
        .split(',')
        .filter_map(|k| {
            let b = Base64::decode_vec(k.trim()).ok()?;
            VerifyingKey::from_bytes(&b.try_into().ok()?).ok()
        })
        .collect()
}

fn path_ok(p: &str) -> bool {
    if p == "pxd" {
        return true;
    }
    let Some(rest) = p.strip_prefix("www/") else {
        return false;
    };
    p.len() <= 200
        && rest.split('/').all(|c| {
            !c.is_empty()
                && c != "."
                && c != ".."
                && c.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

/// The ELF machine this pxd runs on, and whether it must be ARM EABI 5.
fn machine() -> (u16, u8) {
    if cfg!(target_arch = "arm") {
        (40, 1)
    } else if cfg!(target_arch = "x86_64") {
        (62, 2)
    } else if cfg!(target_arch = "aarch64") {
        (183, 2)
    } else {
        (0, 0)
    }
}

/// A pxd binary for this CPU (and on ARM, for this kernel's EABI).
fn elf_ok(b: &[u8], want: (u16, u8)) -> Result<(), String> {
    if b.len() < 52 || &b[..4] != b"\x7fELF" {
        return Err("its pxd isn't a program (no ELF header)".into());
    }
    let (machine, class) = want;
    let m = u16::from_le_bytes([b[18], b[19]]);
    let cpu = |m: u16| match m {
        40 => "ARM".to_string(),
        62 => "x86-64".to_string(),
        183 => "AArch64".to_string(),
        m => format!("ELF machine {m}"),
    };
    if b[5] != 1 || b[4] != class || m != machine {
        return Err(format!(
            "its pxd is for another CPU ({}; this one is {})",
            cpu(m),
            cpu(machine)
        ));
    }
    if machine == 40 {
        let flags = u32::from_le_bytes([b[36], b[37], b[38], b[39]]);
        if flags & 0xff00_0000 != 0x0500_0000 {
            return Err(
                "its pxd is for the stock kernel's old ABI (OABI), not this one's EABI".into(),
            );
        }
    }
    Ok(())
}

pub fn parse(b: &[u8]) -> Result<Parsed, String> {
    parse_for(b, machine(), &trusted_keys())
}

/// The update maker's own check: the PDU's checks for its CPU (ARM EABI), whatever this one is; with
/// `this_cpu`, for this one instead (an update for the simulator).
pub fn check_made(b: &[u8], this_cpu: bool) -> Result<Parsed, String> {
    let want = if this_cpu { machine() } else { (40, 1) };
    parse_for(b, want, &trusted_keys())
}

/// A new signing key: (private, public), both base64.
pub fn keygen() -> (String, String) {
    let seed: [u8; 32] = crate::auth::random_bytes(32).try_into().unwrap_or([0; 32]);
    let k = SigningKey::from_bytes(&seed);
    (
        Base64::encode_string(&seed),
        Base64::encode_string(k.verifying_key().as_bytes()),
    )
}

fn parse_for(b: &[u8], want: (u16, u8), trusted: &[VerifyingKey]) -> Result<Parsed, String> {
    if b.len() > MAX_SIZE {
        return Err("too large for an update".into());
    }
    if !b.starts_with(MAGIC) {
        return Err("that isn't a NeoPDU update file".into());
    }
    let short = || "a damaged update (cut short)".to_string();
    let u32_at = |i: usize| -> Result<usize, String> {
        let x: [u8; 4] = b
            .get(i..i + 4)
            .ok_or_else(short)?
            .try_into()
            .map_err(|_| short())?;
        Ok(u32::from_le_bytes(x) as usize)
    };
    let hlen = u32_at(MAGIC.len())?;
    if hlen > MAX_HEADER {
        return Err("a damaged update (header)".into());
    }
    let h0 = MAGIC.len() + 4;
    let signed_part = b.get(..h0 + hlen).ok_or_else(short)?;
    let v: Value = serde_json::from_slice(&b[h0..h0 + hlen])
        .map_err(|e| format!("a damaged update (header: {e})"))?;
    match v.get("format").and_then(Value::as_u64) {
        Some(f) if f > u64::from(FORMAT) => {
            return Err(format!(
                "made for a newer NeoPDU (update format {f}): install the versions between first"
            ));
        }
        _ => {}
    }
    let header: Header =
        serde_json::from_value(v).map_err(|e| format!("a damaged update (header: {e})"))?;
    let slen = u32_at(h0 + hlen)?;
    let s0 = h0 + hlen + 4;
    let sig = b.get(s0..s0 + slen).ok_or_else(short)?;
    let (signed, unknown_signer) = match slen {
        0 => (None, false),
        64 => {
            let sig = Signature::from_slice(sig).map_err(|_| "a damaged signature".to_string())?;
            match trusted.iter().find(|k| k.verify(signed_part, &sig).is_ok()) {
                Some(k) => (Some(fingerprint(k)), false),
                None => (None, true),
            }
        }
        _ => return Err("a damaged update (signature)".into()),
    };
    let fs = &header.files;
    if fs.is_empty() || fs.len() > MAX_FILES {
        return Err("a damaged update (files)".into());
    }
    let mut files = Vec::new();
    let mut at = s0 + slen;
    for (i, f) in fs.iter().enumerate() {
        let ok = path_ok(&f.path) || (f.path == "uImage" && header.format >= 2);
        if !ok || fs[..i].iter().any(|x| x.path == f.path) {
            return Err(format!("an update file it shouldn't have: {:?}", f.path));
        }
        let end = at
            .checked_add(usize::try_from(f.size).map_err(|_| short())?)
            .ok_or_else(short)?;
        let data = b.get(at..end).ok_or_else(short)?;
        if hex(&Sha256::digest(data)) != f.sha256 {
            return Err(format!("{} is damaged (its SHA-256 doesn't match)", f.path));
        }
        files.push((f.path.clone(), at..end));
        at = end;
    }
    if at != b.len() {
        return Err("a damaged update (extra bytes at the end)".into());
    }
    let pxd = files
        .iter()
        .find(|(p, _)| p == "pxd")
        .ok_or("the update has no pxd")?;
    if !files.iter().any(|(p, _)| p == "www/index.html") {
        return Err("the update has no web UI (www/index.html)".into());
    }
    let bin = &b[pxd.1.clone()];
    elf_ok(bin, want)?;
    match (files.iter().find(|(p, _)| p == "uImage"), &header.kernel) {
        (Some((_, r)), Some(stamp)) if stamp_ok(stamp) => {
            crate::sysupdate::check_uimage(&b[r.clone()])?;
        }
        (None, None) => {}
        _ => return Err("a damaged update (its kernel and its build stamp)".into()),
    }
    if build_of(bin).as_ref() != Some(&header.build) {
        return Err("its header doesn't describe its pxd (the builds differ)".into());
    }
    Ok(Parsed {
        header,
        signed,
        unknown_signer,
        files,
    })
}

/// Make an update file from a pxd binary and the web UI's files (paths under `www/`), and for a system
/// update the kernel image with its build stamp.
pub fn make(
    pxd: &[u8],
    www: &[(String, Vec<u8>)],
    kernel: Option<(&[u8], &str)>,
    key: Option<&SigningKey>,
) -> Result<Vec<u8>, String> {
    let build = build_of(pxd).ok_or("that pxd carries no NeoPDU build mark")?;
    let mut all: Vec<(String, &[u8])> = vec![("pxd".into(), pxd)];
    if let Some((image, stamp)) = kernel {
        crate::sysupdate::check_uimage(image)?;
        if !stamp_ok(stamp) {
            return Err(format!("not a kernel build stamp: {stamp:?}"));
        }
        all.push(("uImage".into(), image));
    }
    let mut web: Vec<&(String, Vec<u8>)> = www.iter().collect();
    web.sort_by(|a, b| a.0.cmp(&b.0));
    all.extend(
        web.into_iter()
            .map(|(p, d)| (format!("www/{p}"), d.as_slice())),
    );
    if let Some((p, _)) = all.iter().find(|(p, _)| !path_ok(p) && p != "uImage") {
        return Err(format!("a file name an update can't carry: {p}"));
    }
    let header = Header {
        // A program update stays format 1, for pxd before 0.2.0.
        format: if kernel.is_some() { 2 } else { 1 },
        build,
        kernel: kernel.map(|(_, s)| s.to_string()),
        files: all
            .iter()
            .map(|(p, d)| FileEntry {
                path: p.clone(),
                size: d.len() as u64,
                sha256: hex(&Sha256::digest(d)),
            })
            .collect(),
    };
    let h = serde_json::to_vec_pretty(&header).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(h.len() as u32).to_le_bytes());
    out.extend_from_slice(&h);
    let sig = key
        .map(|k| k.sign(&out).to_bytes().to_vec())
        .unwrap_or_default();
    out.extend_from_slice(&(sig.len() as u32).to_le_bytes());
    out.extend_from_slice(&sig);
    for (_, d) in &all {
        out.extend_from_slice(d);
    }
    if out.len() > MAX_SIZE {
        return Err(format!("{} bytes: more than an update may be", out.len()));
    }
    if let Some((image, _)) = kernel {
        crate::sysupdate::check_start(
            image,
            crate::sysupdate::initrd_estimate(out.len(), all.len()),
        )?;
    }
    Ok(out)
}

// ---- On the PDU
//
// A new version runs on trial from RAM: `/tmp/pxd-update` (pxd, www/, build.json, since), which `pxd-run`
// prefers to anything on the flash. Nothing is written to the flash until it's kept; undoing it, or a power
// cut, leaves the version before exactly as it was. Kept, it's copied to `/flash/pxd` (the version there
// before isn't running, so its space is free) and `kept` is left beside it: `pxd-run` then clears the RAM
// copy at the next start. A version on trial that stops within a minute three times is cleared by `pxd-run`
// (`/tmp/pxd-update-crashed.json`). What happens across a restart is logged (the event log is saved) and left
// in `/tmp/pxd-handover.json` too, for a version that doesn't save its log.

/// Who installed a version and when; `why`: why it was undone.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mark {
    pub build: Build,
    pub at: u64,
    pub by: String,
    #[serde(default)]
    pub signed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// A system update's kernel (its build stamp).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Note {
    kind: String,
    msg: String,
    by: Option<String>,
}

struct Staged {
    header: Header,
    signed: Option<String>,
    unknown_signer: bool,
    files: usize,
    size: usize,
    at: u64,
    by: String,
}

/// Which pxd is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum From {
    /// A new version on trial (from RAM).
    Trial,
    /// The update kept in `/flash/pxd`.
    Update,
    /// The system image's (`/flash/system/pxd`, written with the whole partition; `/usr/bin/pxd` in a kernel
    /// with pxd built in, as before 2026-12-07).
    SystemImage,
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Idle,
    Restarting,
    Keeping,
    Failed(String),
}

/// A binary's (size, change time), and the build it carries.
type FlashBuild = ((u64, i64), Option<Build>);

pub struct Updates {
    /// `/tmp` (the simulator: `<data>/sim-tmp`).
    tmp: PathBuf,
    /// NeoPDU's flash root (`/flash`: `uImage`, `system/`); the simulator's is `<data>/sim-root`. None where
    /// nothing can be kept.
    root: Option<PathBuf>,
    /// `/flash/pxd`; None where nothing can be kept (pxd isn't on NeoPDU's own flash root).
    flash: Option<PathBuf>,
    /// The pxd built into the system image.
    builtin: PathBuf,
    /// In pxd's data while a system update is on trial (`system-trial.json`, the trial's mark): the pxd
    /// that starts next, on whichever kernel, says what became of it. `system-trial.crashed` beside it:
    /// pxd-run reset the unit because the version on trial kept stopping.
    marker: PathBuf,
    /// Development: nothing restarts (what the next pxd would do at its start is done in place).
    sim: bool,
    staged: Mutex<Option<Staged>>,
    phase: Mutex<Phase>,
    builtin_build: Mutex<Option<FlashBuild>>,
    /// The build in `/flash/pxd/pxd`, by its size and change time (read from the binary only when
    /// `installed.json` is missing: one put there by hand).
    flash_build: Mutex<Option<FlashBuild>>,
    /// Bumped by each trial's start: an older trial's clock thread stops.
    trial_gen: std::sync::atomic::AtomicU32,
}

fn read_json<T: for<'de> Deserialize<'de>>(p: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

fn write_file(p: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let err = |e: std::io::Error| format!("{}: {e}", p.display());
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(err)?;
    }
    let mut f = std::fs::File::create(p).map_err(err)?;
    f.write_all(data).map_err(err)?;
    f.sync_all().map_err(err)?;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).map_err(err)
}

fn remove(p: &Path) {
    if p.is_dir() {
        let _ = std::fs::remove_dir_all(p);
    } else {
        let _ = std::fs::remove_file(p);
    }
}

/// Seconds since boot: the trial's clock, which carries across pxd restarts (and stops at a reset,
/// which clears the trial anyway).
fn uptime() -> u64 {
    std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split('.').next()?.trim().parse().ok())
        .unwrap_or(0)
}

/// Free space where `dir` is (KiB), from `df` (BusyBox on the PDU; it allows for JFFS2's reserve).
fn free_kib(dir: &Path) -> Option<u64> {
    let probe = dir.ancestors().find(|p| p.exists())?;
    let o = std::process::Command::new("df")
        .arg("-k")
        .arg(probe)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&o.stdout);
    text.lines().nth(1)?.split_whitespace().nth(3)?.parse().ok()
}

/// RAM the system can still give (KiB): MemAvailable.
fn mem_available_kib() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    s.lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))?
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .ok()
}

/// RAM a system update needs to start (KiB), its staged files already in RAM: building the initrd moves them
/// out of `/tmp` one by one (the largest is there twice for a moment), then kexec copies the initrd and the
/// kernel. Plus 2 MB in hand.
fn ram_to_start(staged: &[(String, u64)]) -> u64 {
    let total: u64 = staged.iter().map(|(_, n)| n).sum();
    let largest = staged.iter().map(|(_, n)| *n).max().unwrap_or(0);
    let kernel = staged
        .iter()
        .find(|(p, _)| p == "uImage")
        .map_or(0, |(_, n)| *n);
    largest.max(total + kernel) / 1024 + 2048
}

/// About what files take on JFFS2 (KiB): it compresses each 4 KiB page with zlib, pxd to about 58 %
/// (6/10 here); `.gz` files don't shrink. Plus a node per page and some per file.
fn flash_kib(files: &[(String, u64)]) -> u64 {
    files
        .iter()
        .map(|(name, size)| {
            // The kernel image is compressed already (XZ).
            let data = if name.ends_with(".gz") || name == "uImage" {
                *size
            } else {
                size * 6 / 10
            };
            data + size / 4096 * 68 + 1024
        })
        .sum::<u64>()
        / 1024
}

/// Every file under `dir` (paths relative to it) with its size.
fn tree(dir: &Path) -> Vec<(String, u64)> {
    fn walk(base: &Path, d: &Path, out: &mut Vec<(String, u64)>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            match e.metadata() {
                Ok(m) if m.is_dir() => walk(base, &p, out),
                Ok(m) => out.push((
                    p.strip_prefix(base)
                        .unwrap_or(&p)
                        .to_string_lossy()
                        .into_owned(),
                    m.len(),
                )),
                Err(_) => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    for (rel, _) in tree(from) {
        let data = std::fs::read(from.join(&rel)).map_err(|e| format!("{rel}: {e}"))?;
        write_file(&to.join(&rel), &data, 0o644)?;
    }
    Ok(())
}

/// The update's files (`pxd`, `www/...`) and the version on the flash now: whether keeping it fits.
fn fits(new: &[(String, u64)], old: &[(String, u64)], free: u64) -> Result<(), String> {
    let (need, freed) = (flash_kib(new) + 256, flash_kib(old));
    if free + freed < need {
        return Err(format!(
            "it wouldn't fit on the flash: it needs about {need} KB, and {free} KB are free{}",
            if freed > 0 {
                format!(" (about {} KB with the update there now)", free + freed)
            } else {
                String::new()
            }
        ));
    }
    Ok(())
}

/// A system update: its program (`pxd`, `www/...`) and kernel, with what's on the flash now (a kept update,
/// the system image's program): whether keeping it fits. The kept update goes first, then the program is
/// written, then the system image's program goes, then the kernel is written beside the one before.
fn fits_system(
    program: &[(String, u64)],
    kernel: u64,
    update: &[(String, u64)],
    system: &[(String, u64)],
    free: u64,
) -> Result<(), String> {
    let (prog, kern) = (flash_kib(program), flash_kib(&[("uImage".into(), kernel)]));
    let first = free + flash_kib(update);
    let then = (first + flash_kib(system)).saturating_sub(prog);
    if first < prog + 256 || then < kern + 256 {
        return Err(format!(
            "it wouldn't fit on the flash: its program needs about {} KB, then its kernel {} KB, and \
             {free} KB are free (about {} KB with the versions there now)",
            prog + 256,
            kern + 256,
            first + flash_kib(system),
        ));
    }
    Ok(())
}

/// A system update's Keep cut short between removing the system image's program and putting the new one
/// in its place (`/flash/pxd` to `/flash/system`): finish it. Only while a system update's marker is there.
fn finish_system_move(root: &Path, marker: &Path) {
    let (sys, upd) = (root.join("system"), root.join("pxd"));
    if marker.exists() && !sys.join("pxd").exists() && upd.join("pxd").exists() {
        remove(&sys);
        remove(&upd.join("installed.json"));
        if std::fs::rename(&upd, &sys).is_ok() {
            eprintln!(
                "pxd: a system update's Keep was cut short: its program is now the system image's"
            );
        }
    }
}

/// The build in a pxd binary, cached by the file's size and change time.
fn cached_build(path: &Path, cache: &Mutex<Option<FlashBuild>>) -> Option<Build> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    let key = (meta.len(), meta.mtime());
    let mut c = cache.lock().unwrap_or_else(|e| e.into_inner());
    match &*c {
        Some((k, b)) if *k == key => b.clone(),
        _ => {
            let b = std::fs::read(path).ok().and_then(|b| build_of(&b));
            *c = Some((key, b.clone()));
            b
        }
    }
}

fn read_stamp(p: &Path) -> Option<String> {
    let s = std::fs::read_to_string(p).ok()?;
    Some(s.trim().to_string()).filter(|s| stamp_ok(s))
}

/// A staged system update's program: a gzipped cpio archive of `update/` and `update/pxd`, the initrd's first
/// part. Its 3.2 MB are 1.65 MB so, in `/tmp` while it waits and in the initrd kexec copies.
const PXD_HEAD: &str = "pxd.cpio.gz";

fn write_pxd_head(dir: &Path, pxd: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let p = dir.join(PXD_HEAD);
    let err = |e: std::io::Error| format!("{}: {e}", p.display());
    std::fs::create_dir_all(dir).map_err(err)?;
    let f = std::io::BufWriter::new(std::fs::File::create(&p).map_err(err)?);
    let gz = flate2::write::GzEncoder::new(f, flate2::Compression::new(6));
    let mut c = crate::sysupdate::Cpio::new(gz);
    c.dir("update").map_err(err)?;
    c.file("update/pxd", 0o755, pxd).map_err(err)?;
    let (gz, _) = c.finish().map_err(err)?;
    gz.finish().map_err(err)?.flush().map_err(err)
}

/// The initrd that takes a system update to its kernel: `update/` with the staged files (each removed from
/// `dir` once it's in: RAM is short) and the trial's marks. The program comes first, gzipped
/// ([`PXD_HEAD`]); the rest follows as a plain archive from a 4-byte boundary (the kernel unpacks one after
/// the other, skipping the zeros between: init/initramfs.c). Returns it, and where the kernel image is in it.
fn initrd(dir: &Path, mark: &Mark) -> Result<(Vec<u8>, Range<usize>), String> {
    use crate::sysupdate::Cpio;
    use std::io::Read;
    let mut files: Vec<(String, u64)> = tree(dir)
        .into_iter()
        .filter(|(p, _)| p != PXD_HEAD)
        .collect();
    files.sort();
    let mut dirs = std::collections::BTreeSet::new();
    for (rel, _) in &files {
        let mut p = Path::new(rel).parent();
        while let Some(d) = p.filter(|d| !d.as_os_str().is_empty()) {
            dirs.insert(d.to_string_lossy().into_owned());
            p = d.parent();
        }
    }
    let head_path = dir.join(PXD_HEAD);
    let head = std::fs::metadata(&head_path).map_or(0, |m| m.len());
    let total: u64 =
        head + 4 + files.iter().map(|(_, n)| n + 512).sum::<u64>() + 512 * (dirs.len() as u64 + 8);
    let mut v = Vec::with_capacity(usize::try_from(total).unwrap_or(0));
    let io = |e: std::io::Error| format!("the initrd: {e}");
    if head > 0 {
        std::fs::File::open(&head_path)
            .and_then(|mut f| f.read_to_end(&mut v))
            .map_err(io)?;
        let _ = std::fs::remove_file(&head_path);
        v.resize(v.len().next_multiple_of(4), 0);
    }
    let base = v.len();
    let mut c = Cpio::new(v);
    if head == 0 {
        c.dir("update").map_err(io)?;
    }
    for d in &dirs {
        c.dir(&format!("update/{d}")).map_err(io)?;
    }
    let mut kernel = None;
    for (rel, size) in &files {
        let p = dir.join(rel);
        let mut f = std::fs::File::open(&p).map_err(|e| format!("{rel}: {e}"))?;
        let mode = if rel == "pxd" { 0o755 } else { 0o644 };
        let at = c
            .file_from(&format!("update/{rel}"), mode, *size, &mut f)
            .map_err(io)? as usize;
        drop(f);
        let _ = std::fs::remove_file(&p);
        if rel == "uImage" {
            kernel = Some(base + at..base + at + *size as usize);
        }
    }
    let json = serde_json::to_vec(mark).unwrap_or_default();
    for (name, data) in [
        ("build.json", &json[..]),
        ("since", &b"0"[..]),
        ("new", &b""[..]),
        ("system", &b""[..]),
    ] {
        c.file(&format!("update/{name}"), 0o644, data).map_err(io)?;
    }
    let (v, _) = c.finish().map_err(io)?;
    Ok((v, kernel.ok_or("the update has no kernel")?))
}

impl Updates {
    /// On the PDU: kept updates go to `/flash/pxd` when pxd's data is on NeoPDU's own flash root.
    pub fn device(data: &Path) -> Self {
        let root = data
            .parent()
            .filter(|r| r.join("PXD-ROOT").exists())
            .map(Path::to_path_buf);
        let marker = data.join("system-trial.json");
        if let Some(r) = &root {
            finish_system_move(r, &marker);
        }
        let flash = root.as_ref().map(|r| r.join("pxd"));
        let builtin = root
            .as_ref()
            .map(|r| r.join("system/pxd"))
            .filter(|p| p.exists())
            .unwrap_or_else(|| "/usr/bin/pxd".into());
        Self::new("/tmp".into(), root, flash, builtin, marker, false)
    }

    /// Development: `<data>/sim-tmp` and `<data>/sim-flash-pxd`.
    pub fn sim(data: &Path) -> Self {
        let exe = std::env::current_exe().unwrap_or_default();
        Self::new(
            data.join("sim-tmp"),
            Some(data.join("sim-root")),
            Some(data.join("sim-flash-pxd")),
            exe,
            data.join("sim-system-trial.json"),
            true,
        )
    }

    fn new(
        tmp: PathBuf,
        root: Option<PathBuf>,
        flash: Option<PathBuf>,
        builtin: PathBuf,
        marker: PathBuf,
        sim: bool,
    ) -> Self {
        Self {
            tmp,
            root,
            flash,
            builtin,
            marker,
            sim,
            staged: Mutex::new(None),
            phase: Mutex::new(Phase::Idle),
            builtin_build: Mutex::new(None),
            flash_build: Mutex::new(None),
            trial_gen: std::sync::atomic::AtomicU32::new(0),
        }
    }

    fn staged_dir(&self) -> PathBuf {
        self.tmp.join("pxd-staged")
    }
    fn trial_dir(&self) -> PathBuf {
        self.tmp.join("pxd-update")
    }
    fn undone_path(&self) -> PathBuf {
        self.tmp.join("pxd-update-undone.json")
    }
    fn crashed_path(&self) -> PathBuf {
        self.tmp.join("pxd-update-crashed.json")
    }
    fn handover_path(&self) -> PathBuf {
        self.tmp.join("pxd-handover.json")
    }
    /// The version on trial is a system update's (its kernel too).
    fn system_trial(&self) -> bool {
        self.trial_dir().join("system").exists()
    }
    /// The running kernel's build stamp (`/etc/px-build`); the simulator's: its last kept system update's.
    fn kernel_build(&self) -> Option<String> {
        if self.sim {
            read_stamp(&self.root.as_ref()?.join("system/build"))
        } else {
            read_stamp(Path::new("/etc/px-build"))
        }
    }
    /// The build stamp of the kernel on the flash (the one U-Boot starts): the system image's `build`.
    fn system_kernel(&self) -> Option<String> {
        read_stamp(&self.root.as_ref()?.join("system/build"))
    }
    fn flash_has_update(&self) -> bool {
        self.flash.as_ref().is_some_and(|f| f.join("pxd").exists())
    }
    fn phase(&self) -> std::sync::MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn running_from(&self) -> From {
        let t = self.trial_dir();
        let kept = t.join("kept").exists();
        if self.sim {
            return if t.join("pxd").exists() && !kept {
                From::Trial
            } else if self.flash_has_update() {
                From::Update
            } else {
                From::SystemImage
            };
        }
        let exe = std::env::current_exe().unwrap_or_default();
        if exe == t.join("pxd") {
            match (kept, self.system_trial()) {
                (false, _) => From::Trial,
                (true, false) => From::Update,
                (true, true) => From::SystemImage,
            }
        } else if self.flash.as_ref().is_some_and(|f| exe == f.join("pxd")) {
            From::Update
        } else {
            From::SystemImage
        }
    }

    /// This start is of a version on trial with time left: `on_start` logs it as "started on trial".
    pub fn starting_on_trial(&self) -> bool {
        self.trial_mark().is_some() && self.trial_left_s().is_some_and(|l| l > 0)
    }

    fn trial_mark(&self) -> Option<Mark> {
        read_json(&self.trial_dir().join("build.json"))
    }

    fn since(&self) -> Option<u64> {
        std::fs::read_to_string(self.trial_dir().join("since"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// Seconds left to keep the version on trial (None: none is running).
    pub fn trial_left_s(&self) -> Option<u64> {
        if self.running_from() != From::Trial {
            return None;
        }
        let gone = self
            .since()
            .map_or(u64::MAX, |s| uptime().saturating_sub(s));
        Some(TRIAL.as_secs().saturating_sub(gone))
    }

    /// Logged, and left as a note for the next pxd: a version before 2026-12-07 15:50 doesn't save its event
    /// log, and logs the notes instead (a later one skips those its saved log has).
    fn hand_over(&self, shared: &crate::engine::Shared, kind: &str, msg: String, by: Option<&str>) {
        shared.log(kind, None, msg.clone(), by.map(Into::into));
        let p = self.handover_path();
        let mut notes: Vec<Note> = read_json(&p).unwrap_or_default();
        notes.push(Note {
            kind: kind.into(),
            msg,
            by: by.map(Into::into),
        });
        let _ = write_file(&p, &serde_json::to_vec(&notes).unwrap_or_default(), 0o600);
    }

    /// pxd saves its state and exits, and `pxd-run` starts the version it should (the simulator: what
    /// the next pxd would do at its start, in place).
    fn restart(self: &Arc<Self>, shared: &Arc<crate::engine::Shared>) {
        *self.phase() = Phase::Restarting;
        let (me, shared) = (self.clone(), shared.clone());
        let _ = std::thread::Builder::new()
            .name("update-restart".into())
            .spawn(move || {
                // The HTTP answer goes out first.
                std::thread::sleep(Duration::from_secs(1));
                if me.sim {
                    me.on_start(&shared);
                    *me.phase() = Phase::Idle;
                } else {
                    crate::TERMINATE.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });
    }

    /// At start: what the pxd before left to log, a version on trial that kept stopping (cleared by
    /// `pxd-run`), and this one's own trial.
    pub fn on_start(self: &Arc<Self>, shared: &Arc<crate::engine::Shared>) {
        if !self.sim {
            remove(&self.staged_dir());
        }
        if let Some(notes) = read_json::<Vec<Note>>(&self.handover_path()) {
            for n in notes {
                if !shared.logged_recently(50, &n.kind, &n.msg, n.by.as_deref()) {
                    shared.log(&n.kind, None, n.msg, n.by);
                }
            }
        }
        remove(&self.handover_path());
        if let Some(m) = read_json::<Mark>(&self.crashed_path()) {
            remove(&self.crashed_path());
            self.undone(
                shared,
                m,
                "it stopped within a minute of starting, three times",
                None,
            );
        }
        if let Some(m) = read_json::<Mark>(&self.marker)
            && !(self.running_from() == From::Trial && self.system_trial())
        {
            // A system update's trial ended with a reset (or its kernel didn't start).
            remove(&self.marker);
            let crashed = self.marker.with_extension("crashed");
            let why = if crashed.exists() {
                "it stopped within a minute of starting, three times".to_string()
            } else {
                m.why.clone().unwrap_or_else(|| {
                    "NeoPDU restarted before it was kept (a reset or a power cut, or its kernel didn't \
                     start)"
                        .into()
                })
            };
            remove(&crashed);
            self.undone(shared, m, &why, None);
        }
        let t = self.trial_dir();
        match self.running_from() {
            From::Trial => self.trial_started(shared),
            _ if !self.sim && t.exists() && !t.join("kept").exists() => {
                // pxd-run started another version: that trial is over.
                let m = self.trial_mark();
                remove(&t);
                if let Some(m) = m {
                    self.undone(shared, m, "the version before started instead of it", None);
                }
            }
            _ => {}
        }
    }

    /// Record an undone version (shown on the Firmware page until the next upload) and log it.
    fn undone(&self, shared: &crate::engine::Shared, mut m: Mark, why: &str, by: Option<&str>) {
        let msg = format!("update to NeoPDU {} undone: {why}", label(&m.build));
        m.why = Some(why.into());
        m.at = crate::unix_now();
        let _ = write_file(
            &self.undone_path(),
            &serde_json::to_vec(&m).unwrap_or_default(),
            0o600,
        );
        shared.log("error", None, msg, by.map(Into::into));
    }

    fn trial_started(self: &Arc<Self>, shared: &Arc<crate::engine::Shared>) {
        let Some(m) = self.trial_mark() else {
            remove(&self.trial_dir());
            return;
        };
        let left = self.trial_left_s().unwrap_or(0);
        if left == 0 {
            self.undo(shared, "it wasn't kept within 10 minutes", None);
            return;
        }
        shared.log(
            "system",
            None,
            format!(
                "NeoPDU {} started on trial: keep it within {}, or the version before comes back",
                label(&m.build),
                mmss(left)
            ),
            None,
        );
        use std::sync::atomic::Ordering::SeqCst;
        let generation = self.trial_gen.fetch_add(1, SeqCst) + 1;
        let (me, shared) = (self.clone(), shared.clone());
        let _ = std::thread::Builder::new()
            .name("update-trial".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(2));
                    if me.running_from() != From::Trial || me.trial_gen.load(SeqCst) != generation {
                        return;
                    }
                    if *me.phase() == Phase::Keeping {
                        continue;
                    }
                    if me.trial_left_s() == Some(0) {
                        break;
                    }
                }
                me.undo(&shared, "it wasn't kept within 10 minutes", None);
            });
    }

    /// Back to the version before the one on trial. A system update's: its kernel is only in RAM, so a reset
    /// brings back the flash's, and everything with it; the pxd that starts then logs it (from the marker).
    fn undo(self: &Arc<Self>, shared: &Arc<crate::engine::Shared>, why: &str, by: Option<&str>) {
        let t = self.trial_dir();
        if self.system_trial() {
            if let Some(mut m) = read_json::<Mark>(&self.marker).or_else(|| self.trial_mark()) {
                m.why = Some(why.into());
                let _ = write_file(
                    &self.marker,
                    &serde_json::to_vec(&m).unwrap_or_default(),
                    0o600,
                );
            }
            shared.log(
                "system",
                None,
                format!(
                    "undoing the update on trial ({why}): NeoPDU restarts into the version before"
                ),
                by.map(Into::into),
            );
            self.reset(shared);
            return;
        }
        if let Some(mut m) = self.trial_mark() {
            m.why = Some(why.into());
            m.at = crate::unix_now();
            let _ = write_file(
                &self.undone_path(),
                &serde_json::to_vec(&m).unwrap_or_default(),
                0o600,
            );
            self.hand_over(
                shared,
                "error",
                format!("update to NeoPDU {} undone: {why}", label(&m.build)),
                by,
            );
        }
        remove(&t);
        self.restart(shared);
    }

    /// A reset (`/sbin/px-reboot`: pxd saves its state first), a second from now so the HTTP answer goes out
    /// first. The simulator: what the next pxd would do, in place.
    fn reset(self: &Arc<Self>, shared: &Arc<crate::engine::Shared>) {
        *self.phase() = Phase::Restarting;
        let (me, shared) = (self.clone(), shared.clone());
        let _ = std::thread::Builder::new()
            .name("update-reset".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(1));
                if me.sim {
                    remove(&me.trial_dir());
                    me.on_start(&shared);
                    *me.phase() = Phase::Idle;
                } else if let Err(e) = std::process::Command::new("/sbin/px-reboot")
                    .stdin(std::process::Stdio::null())
                    .spawn()
                {
                    shared.log("error", None, format!("the restart failed: {e}"), None);
                    *me.phase() = Phase::Failed(format!("the restart failed: {e}"));
                }
            });
    }

    fn flash_update(&self) -> Option<Value> {
        let f = self.flash.as_ref()?;
        let bin = f.join("pxd");
        std::fs::metadata(&bin).ok()?;
        let mark: Option<Mark> = read_json(&f.join("installed.json"));
        let build = match &mark {
            Some(m) => Some(m.build.clone()),
            None => cached_build(&bin, &self.flash_build),
        };
        Some(json!({
            "build": build,
            "at": mark.as_ref().map(|m| m.at),
            "by": mark.as_ref().map(|m| m.by.clone()),
            "signed": mark.and_then(|m| m.signed),
            "disabled": f.join("disabled").exists(),
        }))
    }

    pub fn status(&self) -> Value {
        let builtin = cached_build(&self.builtin, &self.builtin_build);
        let staged = self
            .staged
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| {
                json!({
                    "build": s.header.build,
                    "kernel": s.header.kernel,
                    "signed": s.signed,
                    "unknown_signer": s.unknown_signer,
                    "files": s.files,
                    "size": s.size,
                    "uploaded": s.at,
                    "by": s.by,
                })
            });
        let (phase, error) = match &*self.phase() {
            Phase::Idle => ("idle", None),
            Phase::Restarting => ("restarting", None),
            Phase::Keeping => ("keeping", None),
            Phase::Failed(e) => ("failed", Some(e.clone())),
        };
        let from = self.running_from();
        let trial = (from == From::Trial)
            .then(|| self.trial_mark())
            .flatten()
            .map(|m| {
                json!({
                    "build": m.build, "kernel": m.kernel, "by": m.by, "at": m.at, "signed": m.signed,
                    "left_s": self.trial_left_s(), "system": self.system_trial(),
                })
            });
        json!({
            "running": this_build(),
            "running_from": from,
            "system_image": builtin,
            "kernel": crate::about::kernel_short(),
            "kernel_build": self.kernel_build(),
            "system_kernel": self.system_kernel(),
            "update": self.flash_update(),
            "trial": trial,
            "undone": read_json::<Mark>(&self.undone_path()),
            "staged": staged,
            "phase": phase,
            "error": error,
            "possible": self.flash.is_some(),
            "trusted_keys": trusted_keys().iter().map(fingerprint).collect::<Vec<_>>(),
            "free_kib": self.flash.as_ref().and_then(|f| free_kib(f)),
        })
    }

    fn not_now(&self) -> Result<(), String> {
        if self.flash.is_none() {
            return Err(
                "updates aren't possible here: this pxd doesn't run from NeoPDU's own flash".into(),
            );
        }
        if self.running_from() == From::Trial {
            return Err("keep or undo the version on trial first".into());
        }
        match &*self.phase() {
            Phase::Keeping => Err("an update is being written to the flash".into()),
            Phase::Restarting => Err("NeoPDU is restarting".into()),
            _ => Ok(()),
        }
    }

    /// Check an uploaded update and unpack it into RAM (`/tmp/pxd-staged`) until it's installed or
    /// dropped. Refused if keeping it couldn't fit on the flash.
    pub fn stage(&self, bytes: Vec<u8>, by: &str) -> Result<Value, String> {
        self.not_now()?;
        let parsed = parse(&bytes)?;
        let kernel = parsed
            .files
            .iter()
            .find(|(p, _)| p == "uImage")
            .map(|(_, r)| r.clone());
        let root = self.root.as_ref();
        if kernel.is_some() && root.is_none() {
            return Err("system updates aren't possible here".into());
        }
        let sizes: Vec<(String, u64)> = parsed
            .header
            .files
            .iter()
            .filter(|f| f.path != "uImage")
            .map(|f| (f.path.clone(), f.size))
            .collect();
        if let (Some(f), Some(root), false) = (&self.flash, root, self.sim)
            && let Some(free) = free_kib(f)
        {
            let old: Vec<(String, u64)> = if self.flash_has_update() {
                tree(f)
            } else {
                vec![]
            };
            match &kernel {
                None => fits(&sizes, &old, free)?,
                Some(k) => fits_system(
                    &sizes,
                    k.len() as u64,
                    &old,
                    &tree(&root.join("system")),
                    free,
                )?,
            }
        }
        if let Some(r) = &kernel {
            // Its kernel and the initrd that takes the update to it must fit the RAM kexec puts them in.
            crate::sysupdate::check_start(
                &bytes[r.clone()],
                crate::sysupdate::initrd_estimate(bytes.len(), parsed.files.len()),
            )?;
        }
        let dir = self.staged_dir();
        remove(&dir);
        for (path, r) in &parsed.files {
            let mode = if path == "pxd" { 0o755 } else { 0o644 };
            // A system update's program waits as the first, gzipped part of its initrd (`initrd`).
            let w = if kernel.is_some() && path == "pxd" && !self.sim {
                write_pxd_head(&dir, &bytes[r.clone()])
            } else {
                write_file(&dir.join(path), &bytes[r.clone()], mode)
            };
            if let Err(e) = w {
                remove(&dir);
                return Err(format!("not enough room in RAM to unpack it ({e})"));
            }
        }
        let mut warnings = Vec::new();
        let now = this_build();
        let b = &parsed.header.build;
        let k = parsed.header.kernel.as_deref();
        if *b == now && (k.is_none() || k == self.kernel_build().as_deref()) {
            warnings.push("it's the version running now".to_string());
        } else if b.built.is_some() && b.built < now.built {
            warnings.push("it's older than the version running now".to_string());
        }
        if b.modified || k.is_some_and(|k| k.ends_with('+')) {
            warnings
                .push("it was built with changes that weren't committed: a test build".to_string());
        }
        if parsed.unknown_signer {
            warnings.push("it's signed, but by a key this NeoPDU doesn't trust".to_string());
        } else if parsed.signed.is_none() {
            warnings.push(
                "it isn't signed: install it only if you built it or trust where it came from"
                    .to_string(),
            );
        }
        *self.staged.lock().unwrap_or_else(|e| e.into_inner()) = Some(Staged {
            files: parsed.files.len(),
            size: bytes.len(),
            header: parsed.header,
            signed: parsed.signed,
            unknown_signer: parsed.unknown_signer,
            at: crate::unix_now(),
            by: by.into(),
        });
        remove(&self.undone_path());
        let mut phase = self.phase();
        if matches!(*phase, Phase::Failed(_)) {
            *phase = Phase::Idle;
        }
        drop(phase);
        let mut s = self.status();
        s["warnings"] = json!(warnings);
        Ok(s)
    }

    pub fn discard(&self) {
        *self.staged.lock().unwrap_or_else(|e| e.into_inner()) = None;
        remove(&self.staged_dir());
    }

    /// Run the uploaded update on trial: pxd restarts into it (from RAM).
    pub fn install(
        self: &Arc<Self>,
        shared: &Arc<crate::engine::Shared>,
        who: &str,
        allow_unsigned: bool,
    ) -> Result<(), String> {
        self.not_now()?;
        let mut slot = self.staged.lock().unwrap_or_else(|e| e.into_inner());
        let s = slot.as_ref().ok_or("upload an update first")?;
        if s.signed.is_none() && !allow_unsigned {
            return Err("it isn't signed by a trusted key: confirm to install it anyway".into());
        }
        if s.header.kernel.is_some() {
            if !self.sim
                && let Some(free) = mem_available_kib()
            {
                let need = ram_to_start(&tree(&self.staged_dir()));
                if free < need {
                    return Err(format!(
                        "not enough free RAM to start it: it needs about {} MB, and {} MB is free. \
                         Restart NeoPDU (About › Restart…) and upload it again",
                        need.div_ceil(1024),
                        free / 1024
                    ));
                }
            }
            let s = slot.take().ok_or("upload an update first")?;
            drop(slot);
            return self.install_system(shared, who, s);
        }
        let t = self.trial_dir();
        // A kept trial's RAM copy (pxd may still run from it: it restarts now).
        remove(&t);
        std::fs::rename(self.staged_dir(), &t)
            .map_err(|e| format!("the uploaded update is gone ({e}): upload it again"))?;
        let s = slot.take().ok_or("upload an update first")?;
        drop(slot);
        let mark = Mark {
            build: s.header.build.clone(),
            at: crate::unix_now(),
            by: who.into(),
            signed: s.signed,
            why: None,
            kernel: None,
        };
        let w = write_file(
            &t.join("build.json"),
            &serde_json::to_vec(&mark).unwrap_or_default(),
            0o644,
        )
        .and_then(|()| write_file(&t.join("since"), uptime().to_string().as_bytes(), 0o644))
        .and_then(|()| write_file(&t.join("new"), b"", 0o644));
        if let Err(e) = w {
            remove(&t);
            return Err(e);
        }
        remove(&self.undone_path());
        self.hand_over(
            shared,
            "system",
            format!(
                "NeoPDU {} installed: restarting into it on trial",
                label(&mark.build)
            ),
            Some(who),
        );
        self.restart(shared);
        Ok(())
    }

    /// Run a system update on trial: its kernel is started by kexec, with an initrd that carries the update
    /// (`/update`, which the new kernel's rcS moves to `/tmp/pxd-update`: from there it's a trial as a program
    /// update's is). The marker in pxd's data tells the pxd that starts after a reset what became of it.
    fn install_system(
        self: &Arc<Self>,
        shared: &Arc<crate::engine::Shared>,
        who: &str,
        s: Staged,
    ) -> Result<(), String> {
        let dir = self.staged_dir();
        let mark = Mark {
            build: s.header.build.clone(),
            at: crate::unix_now(),
            by: who.into(),
            signed: s.signed,
            why: None,
            kernel: s.header.kernel.clone(),
        };
        let gone = |e: String| {
            remove(&dir);
            format!("{e}: upload the update again")
        };
        let json = serde_json::to_vec(&mark).unwrap_or_default();
        if self.sim {
            // No kexec here: the trial runs as a program update's does, marked as a system update's.
            let t = self.trial_dir();
            remove(&t);
            std::fs::rename(&dir, &t).map_err(|e| gone(e.to_string()))?;
            let w = write_file(&t.join("build.json"), &json, 0o644)
                .and_then(|()| write_file(&t.join("since"), uptime().to_string().as_bytes(), 0o644))
                .and_then(|()| write_file(&t.join("system"), b"", 0o644))
                .and_then(|()| write_file(&self.marker, &json, 0o600));
            if let Err(e) = w {
                remove(&t);
                return Err(e);
            }
        } else {
            let (rd, at) = initrd(&dir, &mark).map_err(gone)?;
            let image = &rd[at];
            let k = crate::sysupdate::check_uimage(image).map_err(gone)?;
            let dtb =
                crate::sysupdate::dtb_with_initrd(&image[k.dtb.clone()], rd.len()).map_err(gone)?;
            write_file(&self.marker, &json, 0o600).map_err(gone)?;
            if let Err(e) = crate::sysupdate::load(k.mem_end, &image[k.zimage.clone()], &dtb, &rd) {
                remove(&self.marker);
                return Err(gone(e));
            }
            drop(rd);
            remove(&dir);
        }
        remove(&self.undone_path());
        self.hand_over(
            shared,
            "system",
            format!(
                "NeoPDU {} installed with its kernel: starting it on trial",
                label(&mark.build)
            ),
            Some(who),
        );
        // pxd saves its state and starts the loaded kernel (main.rs), instead of exiting.
        self.restart(shared);
        Ok(())
    }

    /// Keep the version on trial: write it to the flash (in the background: about half a minute, two
    /// minutes with a kernel).
    pub fn keep(
        self: &Arc<Self>,
        shared: &Arc<crate::engine::Shared>,
        who: &str,
    ) -> Result<(), String> {
        if self.running_from() != From::Trial {
            return Err("no update is on trial".into());
        }
        let flash = self.flash.clone().ok_or("updates can't be kept here")?;
        let system = self.system_trial();
        let root = self.root.clone().filter(|_| system);
        if system && root.is_none() {
            return Err("system updates can't be kept here".into());
        }
        {
            let mut ph = self.phase();
            if matches!(*ph, Phase::Keeping | Phase::Restarting) {
                return Err("busy: try again in a moment".into());
            }
            *ph = Phase::Keeping;
        }
        let t = self.trial_dir();
        let new: Vec<(String, u64)> = tree(&t)
            .into_iter()
            .filter(|(p, _)| p == "pxd" || p.starts_with("www/"))
            .collect();
        if !self.sim
            && let Some(free) = free_kib(&flash)
        {
            let old = if self.flash_has_update() {
                tree(&flash)
            } else {
                vec![]
            };
            let fit = match &root {
                None => fits(&new, &old, free),
                Some(r) => fits_system(
                    &new,
                    std::fs::metadata(t.join("uImage")).map_or(0, |m| m.len()),
                    &old,
                    &tree(&r.join("system")),
                    free,
                ),
            };
            if let Err(e) = fit {
                *self.phase() = Phase::Idle;
                return Err(e);
            }
        }
        let (me, shared, who) = (self.clone(), shared.clone(), who.to_string());
        std::thread::Builder::new()
            .name("update-keep".into())
            .spawn(move || {
                let m = me.trial_mark();
                let name = m.as_ref().map_or_else(|| "?".into(), |m| label(&m.build));
                let written = match &root {
                    None => me.write_flash(&flash, m),
                    Some(r) => me.write_system(&flash, r, m),
                };
                match written {
                    Ok(()) => {
                        if root.is_some() {
                            remove(&me.marker);
                            remove(&t.join("uImage"));
                        }
                        if me.sim {
                            remove(&t);
                        } else {
                            let _ = write_file(&t.join("kept"), b"", 0o644);
                        }
                        let what = if root.is_some() {
                            "kept (its program and kernel written to the flash)"
                        } else {
                            "kept (written to the flash)"
                        };
                        shared.log("system", None, format!("NeoPDU {name} {what}"), Some(who));
                        *me.phase() = Phase::Idle;
                    }
                    Err(e) => {
                        shared.log(
                            "error",
                            None,
                            format!("NeoPDU {name} couldn't be written to the flash: {e}"),
                            Some(who),
                        );
                        *me.phase() = Phase::Failed(e);
                    }
                }
            })
            .map(|_| ())
            .map_err(|e| {
                *self.phase() = Phase::Idle;
                e.to_string()
            })
    }

    fn write_flash(&self, flash: &Path, m: Option<Mark>) -> Result<(), String> {
        let t = self.trial_dir();
        // The version there before isn't running (this one runs from RAM): its room is needed. A power
        // cut from here until the last rename leaves no update: the system image's version starts.
        for f in [
            "pxd.new",
            "www.new",
            "pxd",
            "www",
            "installed.json",
            "disabled",
        ] {
            remove(&flash.join(f));
        }
        copy_tree(&t.join("www"), &flash.join("www.new"))?;
        let bin = std::fs::read(t.join("pxd")).map_err(|e| format!("pxd: {e}"))?;
        write_file(&flash.join("pxd.new"), &bin, 0o755)?;
        drop(bin);
        if let Some(mut m) = m {
            m.at = crate::unix_now(); // when it was kept
            write_file(
                &flash.join("installed.json"),
                &serde_json::to_vec(&m).unwrap_or_default(),
                0o644,
            )?;
        }
        // The UI first: pxd-run takes /flash/pxd/www only with /flash/pxd/pxd.
        let mv = |a: &str, b: &str| {
            std::fs::rename(flash.join(a), flash.join(b)).map_err(|e| format!("{a}: {e}"))
        };
        mv("www.new", "www")?;
        mv("pxd.new", "pxd")
    }

    /// Keep a system update: its program becomes the system image's (`/flash/system`), then its kernel is
    /// written (`/uImage`, `sysupdate::write_kernel`). Program first: cut short, the kernel before runs the
    /// new program (pxd-run takes `/flash/pxd` when the system image has none, and the next pxd finishes the
    /// move); a new kernel never starts an old program. The simulator keeps the program as an update.
    fn write_system(&self, flash: &Path, root: &Path, m: Option<Mark>) -> Result<(), String> {
        let t = self.trial_dir();
        let stamp = m.as_ref().and_then(|m| m.kernel.clone());
        self.write_flash(flash, m)?;
        let sys = root.join("system");
        if self.sim {
            std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
        } else {
            let before = std::fs::read_to_string(sys.join("build")).ok();
            remove(&sys);
            std::fs::rename(flash, &sys).map_err(|e| format!("system: {e}"))?;
            remove(&sys.join("installed.json"));
            if let Some(b) = before {
                write_file(&sys.join("build"), b.as_bytes(), 0o644)?;
            }
        }
        let image = std::fs::read(t.join("uImage")).map_err(|e| format!("uImage: {e}"))?;
        crate::sysupdate::write_kernel(root, &image)?;
        drop(image);
        if let Some(s) = stamp {
            write_file(&sys.join("build"), format!("{s}\n").as_bytes(), 0o644)?;
        }
        Ok(())
    }

    /// Back to the version before the one on trial, or from the kept update to the system image's
    /// version. True: pxd restarts.
    pub fn revert(
        self: &Arc<Self>,
        shared: &Arc<crate::engine::Shared>,
        who: &str,
    ) -> Result<bool, String> {
        if matches!(*self.phase(), Phase::Keeping | Phase::Restarting) {
            return Err("busy: try again in a moment".into());
        }
        let from = self.running_from();
        if from == From::Trial {
            self.undo(shared, &format!("undone by {who}"), Some(who));
            return Ok(true);
        }
        let flash = self.flash.clone().ok_or("updates aren't possible here")?;
        if !self.flash_has_update() {
            return Err("no update is installed: this is the system image's version".into());
        }
        if !self.sim && !self.builtin.exists() {
            return Err(
                "the system image has no pxd to go back to: install a system update".into(),
            );
        }
        let b = self
            .flash_update()
            .and_then(|v| serde_json::from_value::<Build>(v["build"].clone()).ok());
        for f in [
            "pxd",
            "www",
            "pxd.new",
            "www.new",
            "installed.json",
            "disabled",
        ] {
            remove(&flash.join(f));
        }
        let msg = format!(
            "update to NeoPDU {} removed: back to the system image's version",
            b.as_ref().map_or_else(|| "?".into(), label)
        );
        if from == From::Update && !self.sim {
            self.hand_over(shared, "system", msg, Some(who));
            self.restart(shared);
            Ok(true)
        } else {
            shared.log("system", None, msg, Some(who.into()));
            Ok(false)
        }
    }
}

fn mmss(s: u64) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

/// `neopdu-0.1.0-c787bad6e9.npu` (`-modified` for a test build; `-system` with the kernel).
pub fn file_name(b: &Build, system: bool) -> String {
    let commit = if b.commit.is_empty() {
        "unknown"
    } else {
        &b.commit
    };
    format!(
        "neopdu-{}-{commit}{}{}.npu",
        b.version,
        if b.modified { "-modified" } else { "" },
        if system { "-system" } else { "" }
    )
}

/// "0.1.0 (c787bad6e9)"
pub fn label(b: &Build) -> String {
    if b.commit.is_empty() {
        b.version.clone()
    } else {
        format!("{} ({})", b.version, b.commit)
    }
}

/// `pxd --make-update --pxd FILE --www DIR [--uimage FILE --kernel-build FILE] --out DIR [--sign KEYFILE]`
/// (`tools/make-update.sh`). `kernel`: the kernel image, and the file with its build stamp (the system
/// image's `build`).
pub fn make_from_files(
    pxd: &Path,
    www: &Path,
    kernel: Option<(&Path, &Path)>,
    key: Option<&Path>,
) -> Result<Vec<u8>, String> {
    let bin = std::fs::read(pxd).map_err(|e| format!("{}: {e}", pxd.display()))?;
    let kernel = match kernel {
        Some((img, stamp)) => Some((
            std::fs::read(img).map_err(|e| format!("{}: {e}", img.display()))?,
            read_stamp(stamp).ok_or_else(|| format!("{}: no build stamp", stamp.display()))?,
        )),
        None => None,
    };
    let mut files = Vec::new();
    fn walk(base: &Path, d: &Path, out: &mut Vec<(String, Vec<u8>)>) -> Result<(), String> {
        for e in std::fs::read_dir(d).map_err(|e| format!("{}: {e}", d.display()))? {
            let p = e.map_err(|e| e.to_string())?.path();
            if p.is_dir() {
                walk(base, &p, out)?;
                continue;
            }
            let rel = p
                .strip_prefix(base)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .to_string();
            // As the system image has it (hw/kernel/build.sh): a file with a .gz beside it goes only as
            // the .gz (pxd serves that), but index.html stays (pxd-run looks for it).
            let gz_beside = p.with_file_name(format!(
                "{}.gz",
                p.file_name().unwrap_or_default().to_string_lossy()
            ));
            if !gz_beside.is_file() || rel == "index.html" {
                out.push((
                    rel,
                    std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?,
                ));
            }
        }
        Ok(())
    }
    walk(www, www, &mut files)?;
    let key = match key {
        Some(k) => {
            let text = std::fs::read_to_string(k).map_err(|e| format!("{}: {e}", k.display()))?;
            let b = Base64::decode_vec(text.trim()).map_err(|_| "the key file isn't base64")?;
            Some(SigningKey::from_bytes(
                &b.try_into()
                    .map_err(|_| "the key file isn't a 32-byte Ed25519 key")?,
            ))
        }
        None => None,
    };
    make(
        &bin,
        &files,
        kernel.as_ref().map(|(i, s)| (i.as_slice(), s.as_str())),
        key.as_ref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake pxd for `want`: an ELF header and a build mark.
    fn fake_pxd(machine: u16, class: u8, flags: u32, mark: &str) -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[..4].copy_from_slice(b"\x7fELF");
        b[4] = class;
        b[5] = 1;
        b[18..20].copy_from_slice(&machine.to_le_bytes());
        b[36..40].copy_from_slice(&flags.to_le_bytes());
        b.extend_from_slice(b"padding NEOPDU-BUILD| and more ");
        b.extend_from_slice(mark.as_bytes());
        b.extend_from_slice(&[0; 32]);
        b
    }

    const MARK: &str = "NEOPDU-BUILD|0.2.0|abcdef1234|1796651072|0|END";
    const ARM: (u16, u8) = (40, 1);

    fn www() -> Vec<(String, Vec<u8>)> {
        vec![
            ("index.html".into(), b"<html>".to_vec()),
            ("assets/app-1.js.gz".into(), b"gz".to_vec()),
        ]
    }

    #[test]
    fn marks_are_found() {
        let b = fake_pxd(40, 1, 0x0500_0000, MARK);
        assert_eq!(
            build_of(&b),
            Some(Build {
                version: "0.2.0".into(),
                commit: "abcdef1234".into(),
                built: Some(1_796_651_072),
                modified: false
            })
        );
        assert_eq!(build_of(b"nothing"), None);
        assert!(
            build_of(BUILD_MARK.as_bytes()).is_some(),
            "this build's own"
        );
    }

    #[test]
    fn updates_are_checked() {
        let bin = fake_pxd(40, 1, 0x0500_0000, MARK);
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let other = SigningKey::from_bytes(&[8u8; 32]);
        let trusted = [key.verifying_key()];
        // Unsigned, signed by the trusted key, by another key.
        let u = make(&bin, &www(), None, None).unwrap();
        let p = parse_for(&u, ARM, &trusted).unwrap();
        assert_eq!((p.signed.clone(), p.unknown_signer), (None, false));
        assert_eq!(p.header.build.version, "0.2.0");
        assert_eq!(p.files.len(), 3);
        assert_eq!(
            &u[p.files[1].1.clone()],
            b"gz",
            "sorted: assets before index.html"
        );
        let s = make(&bin, &www(), None, Some(&key)).unwrap();
        assert_eq!(
            parse_for(&s, ARM, &trusted).unwrap().signed,
            Some(fingerprint(&key.verifying_key()))
        );
        let o = make(&bin, &www(), None, Some(&other)).unwrap();
        assert!(parse_for(&o, ARM, &trusted).unwrap().unknown_signer);
        // A changed byte anywhere is caught: in the header (signature), or in a file (its hash).
        let mut bad = s.clone();
        let n = bad.len();
        bad[n - 1] ^= 1;
        assert!(
            parse_for(&bad, ARM, &trusted)
                .unwrap_err()
                .contains("damaged")
        );
        let mut bad = s.clone();
        let i = MAGIC.len() + 4 + 20;
        bad[i] = if bad[i] == b' ' { b'\t' } else { b' ' };
        let r = parse_for(&bad, ARM, &trusted);
        assert!(
            r.is_err() || r.unwrap().unknown_signer,
            "a changed header loses its signature"
        );
        // Other CPUs, the stock kernel's OABI, other files.
        assert!(
            parse_for(&u, (62, 2), &trusted)
                .unwrap_err()
                .contains("another CPU")
        );
        let oabi = fake_pxd(40, 1, 0, MARK);
        assert!(
            parse_for(&make(&oabi, &www(), None, None).unwrap(), ARM, &trusted)
                .unwrap_err()
                .contains("OABI")
        );
        assert!(make(&bin, &[("../etc/passwd".into(), vec![1])], None, None).is_err());
        assert!(
            parse_for(&make(&bin, &www()[1..], None, None).unwrap(), ARM, &trusted)
                .unwrap_err()
                .contains("index.html")
        );
        assert!(
            parse_for(b"hello", ARM, &trusted)
                .unwrap_err()
                .contains("isn't a NeoPDU update")
        );
        assert!(make(b"no mark", &www(), None, None).is_err());
        assert!(parse_for(&u[..u.len() - 3], ARM, &trusted).is_err());
    }

    /// An update file from a header and its files' bytes, unsigned (to make ones `make` won't).
    fn assemble(header: &Header, files: &[&[u8]]) -> Vec<u8> {
        let h = serde_json::to_vec(header).unwrap();
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(h.len() as u32).to_le_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(&0u32.to_le_bytes());
        for f in files {
            out.extend_from_slice(f);
        }
        out
    }

    #[test]
    fn system_updates_carry_the_kernel() {
        use crate::sysupdate::{COMPATIBLE, fake};
        let bin = fake_pxd(40, 1, 0x0500_0000, MARK);
        let img = fake::uimage(COMPATIBLE);
        let stamp = "20261209T0000Z abcdef1";
        let u = make(&bin, &www(), Some((&img, stamp)), None).unwrap();
        let p = parse_for(&u, ARM, &[]).unwrap();
        assert_eq!(p.header.format, 2);
        assert_eq!(p.header.kernel.as_deref(), Some(stamp));
        assert_eq!(p.files[1].0, "uImage");
        assert_eq!(&u[p.files[1].1.clone()], &img[..]);
        // A program update stays format 1: pxd before 0.2.0 takes no other.
        let prog = make(&bin, &www(), None, None).unwrap();
        assert_eq!(parse_for(&prog, ARM, &[]).unwrap().header.format, 1);
        // Another device's kernel, a damaged one, no stamp.
        let other = fake::uimage("acme,other");
        assert!(
            make(&bin, &www(), Some((&other, stamp)), None)
                .unwrap_err()
                .contains("another device")
        );
        assert!(make(&bin, &www(), Some((&img, "")), None).is_err());
        let entry = |path: &str, d: &[u8]| FileEntry {
            path: path.into(),
            size: d.len() as u64,
            sha256: hex(&Sha256::digest(d)),
        };
        let (index, gz) = (b"<html>".as_slice(), b"gz".as_slice());
        let header = |format, kernel: Option<&str>, image: &[u8]| Header {
            format,
            build: build_of(&bin).unwrap(),
            kernel: kernel.map(Into::into),
            files: vec![
                entry("pxd", &bin),
                entry("uImage", image),
                entry("www/index.html", index),
                entry("www/assets/app-1.js.gz", gz),
            ],
        };
        let ok = assemble(&header(2, Some(stamp), &img), &[&bin, &img, index, gz]);
        parse_for(&ok, ARM, &[]).unwrap();
        // Its own SHA-256 matches, but U-Boot would refuse it (its CRC).
        let mut damaged = img.clone();
        damaged[200] ^= 1;
        let e = parse_for(
            &assemble(
                &header(2, Some(stamp), &damaged),
                &[&bin, &damaged, index, gz],
            ),
            ARM,
            &[],
        )
        .unwrap_err();
        assert!(e.contains("CRC"), "{e}");
        // A kernel in a format-1 file; a kernel without its stamp.
        let e = parse_for(
            &assemble(&header(1, Some(stamp), &img), &[&bin, &img, index, gz]),
            ARM,
            &[],
        )
        .unwrap_err();
        assert!(e.contains("shouldn't have"), "{e}");
        let e = parse_for(
            &assemble(&header(2, None, &img), &[&bin, &img, index, gz]),
            ARM,
            &[],
        )
        .unwrap_err();
        assert!(e.contains("its kernel"), "{e}");
        // Newer formats are refused with what to do.
        let e = parse_for(
            &assemble(&header(3, Some(stamp), &img), &[&bin, &img, index, gz]),
            ARM,
            &[],
        )
        .unwrap_err();
        assert!(e.contains("newer NeoPDU"), "{e}");
    }

    #[test]
    fn a_system_update_fits_the_flash_or_says_why() {
        let program = vec![
            ("pxd".to_string(), 2_400_000u64),
            ("www/index.html".to_string(), 1000),
            ("www/assets/a.js.gz".to_string(), 400_000),
        ];
        let kernel = 1_988_807;
        // About 1845 KB of program and 1975 KB of kernel. The desk on 2026-12-08: 3464 KB free.
        assert_eq!(flash_kib(&program), 1845);
        assert_eq!(flash_kib(&[("uImage".into(), kernel)]), 1975);
        fits_system(&program, kernel, &[], &program, 3464).unwrap();
        // Not enough for the program; then not enough for the kernel.
        assert!(
            fits_system(&program, kernel, &[], &program, 1500)
                .unwrap_err()
                .contains("wouldn't fit")
        );
        assert!(fits_system(&program, kernel, &[], &[], 2300).is_err());
        // A kept update's room counts.
        fits_system(&program, kernel, &program, &program, 1600).unwrap();
    }

    #[test]
    fn ram_to_start_a_system_update() {
        // Today's: pxd 3.06 MB, the kernel 1.99 MB, the UI 0.13 MB. The initrd and kexec's copies of it and
        // the kernel come to about 7.2 MB, more than pxd twice over for a moment.
        let staged = [
            ("pxd".to_string(), 3_058_652u64),
            ("uImage".to_string(), 1_988_367),
            ("www/index.html".to_string(), 130_000),
        ];
        assert_eq!(ram_to_start(&staged), (5_177_019 + 1_988_367) / 1024 + 2048);
        assert!(mem_available_kib().is_some_and(|k| k > 0));
    }

    #[test]
    fn the_initrd_carries_the_update_and_empties_the_staging() {
        let d = std::env::temp_dir().join(format!("pxd-initrd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let img = crate::sysupdate::fake::uimage(crate::sysupdate::COMPATIBLE);
        for (p, data) in [
            ("pxd", &b"\x7fELF..."[..]),
            ("uImage", &img[..]),
            ("www/index.html", b"<html>"),
            ("www/assets/a.js.gz", b"gz"),
        ] {
            write_file(&d.join(p), data, 0o644).unwrap();
        }
        let mark = Mark {
            build: build_of(MARK.as_bytes()).unwrap(),
            at: 1,
            by: "admin".into(),
            signed: None,
            why: None,
            kernel: Some("20261209T0000Z abcdef1".into()),
        };
        let (rd, at) = initrd(&d, &mark).unwrap();
        assert_eq!(&rd[at], &img[..]);
        assert!(
            tree(&d).is_empty(),
            "each file leaves RAM's staging once it's in"
        );
        // The entries, as the kernel unpacks them: directories before what's in them.
        let (mut o, mut names) = (0, Vec::new());
        loop {
            let field = |i: usize| {
                usize::from_str_radix(
                    std::str::from_utf8(&rd[o + 6 + i * 8..o + 14 + i * 8]).unwrap(),
                    16,
                )
                .unwrap()
            };
            let (size, namesize) = (field(6), field(11));
            let name = String::from_utf8(rd[o + 110..o + 109 + namesize].to_vec()).unwrap();
            let data = (o + 110 + namesize).div_ceil(4) * 4;
            if name == "update/since" {
                assert_eq!(&rd[data..data + size], b"0");
            }
            o = (data + size).div_ceil(4) * 4;
            if name == "TRAILER!!!" {
                break;
            }
            names.push(name);
        }
        assert_eq!(
            names,
            [
                "update",
                "update/www",
                "update/www/assets",
                "update/pxd",
                "update/uImage",
                "update/www/assets/a.js.gz",
                "update/www/index.html",
                "update/build.json",
                "update/since",
                "update/new",
                "update/system"
            ]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A newc cpio archive's entries up to its trailer: (name, data), and where the trailer ends.
    fn cpio_entries(a: &[u8]) -> (Vec<(String, Vec<u8>)>, usize) {
        let (mut o, mut out) = (0, Vec::new());
        loop {
            assert_eq!(&a[o..o + 6], b"070701", "an entry at {o}");
            let field = |i: usize| {
                usize::from_str_radix(
                    std::str::from_utf8(&a[o + 6 + i * 8..o + 14 + i * 8]).unwrap(),
                    16,
                )
                .unwrap()
            };
            let (size, namesize) = (field(6), field(11));
            let name = String::from_utf8(a[o + 110..o + 109 + namesize].to_vec()).unwrap();
            let data = (o + 110 + namesize).div_ceil(4) * 4;
            o = (data + size).div_ceil(4) * 4;
            if name == "TRAILER!!!" {
                return (out, o);
            }
            out.push((name, a[data..data + size].to_vec()));
        }
    }

    #[test]
    fn a_staged_system_updates_program_goes_first_gzipped() {
        use std::io::Read;
        let d = std::env::temp_dir().join(format!("pxd-initrd-gz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        // A program that compresses, as pxd does (to about half).
        let mut pxd = b"\x7fELF".to_vec();
        for i in 0..60_000u32 {
            pxd.extend_from_slice(&(i % 251).to_le_bytes());
        }
        write_pxd_head(&d, &pxd).unwrap();
        let head = std::fs::metadata(d.join(PXD_HEAD)).unwrap().len() as usize;
        assert!(head < pxd.len() / 2, "{head} bytes for {}", pxd.len());
        let img = crate::sysupdate::fake::uimage(crate::sysupdate::COMPATIBLE);
        for (p, data) in [("uImage", &img[..]), ("www/index.html", b"<html>")] {
            write_file(&d.join(p), data, 0o644).unwrap();
        }
        // What the RAM check counts: the gzipped program, not the program.
        assert!(tree(&d).iter().all(|(p, _)| p != "pxd"));
        let mark = Mark {
            build: build_of(MARK.as_bytes()).unwrap(),
            at: 1,
            by: "admin".into(),
            signed: None,
            why: None,
            kernel: Some("20261209T0000Z abcdef1".into()),
        };
        let (rd, at) = initrd(&d, &mark).unwrap();
        assert_eq!(&rd[at.clone()], &img[..], "the kernel's range");
        assert!(
            tree(&d).is_empty(),
            "each file leaves RAM's staging once it's in"
        );
        // As the kernel unpacks it (init/initramfs.c): a gzip member (its length counts its 8-byte trailer),
        // zeros up to a 4-byte boundary, then a plain archive.
        let mut gz = flate2::bufread::GzDecoder::new(&rd[..]);
        let mut first = Vec::new();
        gz.read_to_end(&mut first).unwrap();
        let used = rd.len() - gz.into_inner().len();
        let (entries, end) = cpio_entries(&first);
        assert_eq!(
            end,
            first.len(),
            "nothing after the first archive's trailer"
        );
        assert_eq!(
            entries.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["update", "update/pxd"]
        );
        assert_eq!(entries[1].1, pxd);
        let plain = used.next_multiple_of(4);
        assert!(rd[used..plain].iter().all(|&b| b == 0));
        let (entries, end) = cpio_entries(&rd[plain..]);
        assert_eq!(plain + end, rd.len());
        assert_eq!(
            entries.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            [
                "update/www",
                "update/uImage",
                "update/www/index.html",
                "update/build.json",
                "update/since",
                "update/new",
                "update/system"
            ]
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
