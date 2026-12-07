//! Firmware updates of pxd and the web UI, from the UI.
//!
//! An update file (`.npu`) is `NEOPDU-UPDATE\n`, a little-endian u32 and that many bytes of JSON header (the
//! build, and each file's path, size and SHA-256), a u32 and that many bytes of Ed25519 signature (0 or 64,
//! over everything before it), then the files, in the header's order: `pxd` and the web UI under `www/`. The
//! header's build must match the one pxd's binary carries (`BUILD_MARK`), and the binary must be for this
//! CPU. Made with `pxd --make-update` (`tools/make-update.sh`).
//!
//! Installing runs the new version on trial, from RAM: kept within [`TRIAL`] (written to `/flash/pxd`), or
//! the version before comes back by itself, as it was. The kernel and the system image aren't updated this
//! way: a bad kernel can't undo itself, so they need the install procedure.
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
pub const FORMAT: u32 = 1;
/// The largest update taken (bytes): today's are about 2.7 MB.
pub const MAX_SIZE: usize = 6 * 1024 * 1024;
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
    pub files: Vec<FileEntry>,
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
        if !path_ok(&f.path) || fs[..i].iter().any(|x| x.path == f.path) {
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

/// Make an update file from a pxd binary and the web UI's files (paths under `www/`).
pub fn make(
    pxd: &[u8],
    www: &[(String, Vec<u8>)],
    key: Option<&SigningKey>,
) -> Result<Vec<u8>, String> {
    let build = build_of(pxd).ok_or("that pxd carries no NeoPDU build mark")?;
    let mut all: Vec<(String, &[u8])> = vec![("pxd".into(), pxd)];
    let mut web: Vec<&(String, Vec<u8>)> = www.iter().collect();
    web.sort_by(|a, b| a.0.cmp(&b.0));
    all.extend(
        web.into_iter()
            .map(|(p, d)| (format!("www/{p}"), d.as_slice())),
    );
    if let Some((p, _)) = all.iter().find(|(p, _)| !path_ok(p)) {
        return Err(format!("a file name an update can't carry: {p}"));
    }
    let header = Header {
        format: FORMAT,
        build,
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
    /// `/flash/pxd`; None where nothing can be kept (pxd isn't on NeoPDU's own flash root).
    flash: Option<PathBuf>,
    /// The pxd built into the system image.
    builtin: PathBuf,
    /// Development: nothing restarts (what the next pxd would do at its start is done in place).
    sim: bool,
    staged: Mutex<Option<Staged>>,
    phase: Mutex<Phase>,
    builtin_build: std::sync::OnceLock<Option<Build>>,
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

/// About what files take on JFFS2 (KiB): it compresses each 4 KiB page with zlib, pxd to about 58 %
/// (6/10 here); `.gz` files don't shrink. Plus a node per page and some per file.
fn flash_kib(files: &[(String, u64)]) -> u64 {
    files
        .iter()
        .map(|(name, size)| {
            let data = if name.ends_with(".gz") {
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

impl Updates {
    /// On the PDU: kept updates go to `/flash/pxd` when pxd's data is on NeoPDU's own flash root.
    pub fn device(data: &Path) -> Self {
        let root = data.parent().filter(|r| r.join("PXD-ROOT").exists());
        let flash = root.map(|r| r.join("pxd"));
        let builtin = root
            .map(|r| r.join("system/pxd"))
            .filter(|p| p.exists())
            .unwrap_or_else(|| "/usr/bin/pxd".into());
        Self::new("/tmp".into(), flash, builtin, false)
    }

    /// Development: `<data>/sim-tmp` and `<data>/sim-flash-pxd`.
    pub fn sim(data: &Path) -> Self {
        let exe = std::env::current_exe().unwrap_or_default();
        Self::new(
            data.join("sim-tmp"),
            Some(data.join("sim-flash-pxd")),
            exe,
            true,
        )
    }

    fn new(tmp: PathBuf, flash: Option<PathBuf>, builtin: PathBuf, sim: bool) -> Self {
        Self {
            tmp,
            flash,
            builtin,
            sim,
            staged: Mutex::new(None),
            phase: Mutex::new(Phase::Idle),
            builtin_build: std::sync::OnceLock::new(),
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
            if kept { From::Update } else { From::Trial }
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

    /// Back to the version before the one on trial.
    fn undo(self: &Arc<Self>, shared: &Arc<crate::engine::Shared>, why: &str, by: Option<&str>) {
        let t = self.trial_dir();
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

    fn flash_update(&self) -> Option<Value> {
        let f = self.flash.as_ref()?;
        let bin = f.join("pxd");
        let meta = std::fs::metadata(&bin).ok()?;
        let mark: Option<Mark> = read_json(&f.join("installed.json"));
        let build = match &mark {
            Some(m) => Some(m.build.clone()),
            None => {
                use std::os::unix::fs::MetadataExt;
                let key = (meta.len(), meta.mtime());
                let mut c = self.flash_build.lock().unwrap_or_else(|e| e.into_inner());
                match &*c {
                    Some((k, b)) if *k == key => b.clone(),
                    _ => {
                        let b = std::fs::read(&bin).ok().and_then(|b| build_of(&b));
                        *c = Some((key, b.clone()));
                        b
                    }
                }
            }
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
        let builtin = self
            .builtin_build
            .get_or_init(|| std::fs::read(&self.builtin).ok().and_then(|b| build_of(&b)))
            .clone();
        let staged = self
            .staged
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|s| {
                json!({
                    "build": s.header.build,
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
                    "build": m.build, "by": m.by, "at": m.at, "signed": m.signed,
                    "left_s": self.trial_left_s(),
                })
            });
        json!({
            "running": this_build(),
            "running_from": from,
            "system_image": builtin,
            "kernel": crate::about::kernel_short(),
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
        let sizes: Vec<(String, u64)> = parsed
            .header
            .files
            .iter()
            .map(|f| (f.path.clone(), f.size))
            .collect();
        if let (Some(f), false) = (&self.flash, self.sim)
            && let Some(free) = free_kib(f)
        {
            let old: Vec<(String, u64)> = if self.flash_has_update() {
                tree(f)
            } else {
                vec![]
            };
            fits(&sizes, &old, free)?;
        }
        let dir = self.staged_dir();
        remove(&dir);
        for (path, r) in &parsed.files {
            let mode = if path == "pxd" { 0o755 } else { 0o644 };
            if let Err(e) = write_file(&dir.join(path), &bytes[r.clone()], mode) {
                remove(&dir);
                return Err(format!("not enough room in RAM to unpack it ({e})"));
            }
        }
        let mut warnings = Vec::new();
        let now = this_build();
        let b = &parsed.header.build;
        if *b == now {
            warnings.push("it's the version running now".to_string());
        } else if b.built.is_some() && b.built < now.built {
            warnings.push("it's older than the version running now".to_string());
        }
        if b.modified {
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

    /// Keep the version on trial: write it to the flash (in the background: about half a minute).
    pub fn keep(
        self: &Arc<Self>,
        shared: &Arc<crate::engine::Shared>,
        who: &str,
    ) -> Result<(), String> {
        if self.running_from() != From::Trial {
            return Err("no update is on trial".into());
        }
        let flash = self.flash.clone().ok_or("updates can't be kept here")?;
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
            if let Err(e) = fits(&new, &old, free) {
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
                match me.write_flash(&flash, m) {
                    Ok(()) => {
                        if me.sim {
                            remove(&t);
                        } else {
                            let _ = write_file(&t.join("kept"), b"", 0o644);
                        }
                        shared.log(
                            "system",
                            None,
                            format!("NeoPDU {name} kept (written to the flash)"),
                            Some(who),
                        );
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

/// `neopdu-0.1.0-c787bad6e9.npu` (`-modified` for a test build).
pub fn file_name(b: &Build) -> String {
    let commit = if b.commit.is_empty() {
        "unknown"
    } else {
        &b.commit
    };
    format!(
        "neopdu-{}-{commit}{}.npu",
        b.version,
        if b.modified { "-modified" } else { "" }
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

/// `pxd --make-update --pxd FILE --www DIR --out FILE [--sign KEYFILE]` (`tools/make-update.sh`).
pub fn make_from_files(pxd: &Path, www: &Path, key: Option<&Path>) -> Result<Vec<u8>, String> {
    let bin = std::fs::read(pxd).map_err(|e| format!("{}: {e}", pxd.display()))?;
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
    make(&bin, &files, key.as_ref())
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
        let u = make(&bin, &www(), None).unwrap();
        let p = parse_for(&u, ARM, &trusted).unwrap();
        assert_eq!((p.signed.clone(), p.unknown_signer), (None, false));
        assert_eq!(p.header.build.version, "0.2.0");
        assert_eq!(p.files.len(), 3);
        assert_eq!(
            &u[p.files[1].1.clone()],
            b"gz",
            "sorted: assets before index.html"
        );
        let s = make(&bin, &www(), Some(&key)).unwrap();
        assert_eq!(
            parse_for(&s, ARM, &trusted).unwrap().signed,
            Some(fingerprint(&key.verifying_key()))
        );
        let o = make(&bin, &www(), Some(&other)).unwrap();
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
            parse_for(&make(&oabi, &www(), None).unwrap(), ARM, &trusted)
                .unwrap_err()
                .contains("OABI")
        );
        assert!(make(&bin, &[("../etc/passwd".into(), vec![1])], None).is_err());
        assert!(
            parse_for(&make(&bin, &www()[1..], None).unwrap(), ARM, &trusted)
                .unwrap_err()
                .contains("index.html")
        );
        assert!(
            parse_for(b"hello", ARM, &trusted)
                .unwrap_err()
                .contains("isn't a NeoPDU update")
        );
        assert!(make(b"no mark", &www(), None).is_err());
        assert!(parse_for(&u[..u.len() - 3], ARM, &trusted).is_err());
    }
}
