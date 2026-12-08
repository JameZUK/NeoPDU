//! System updates: the kernel image (`/uImage`) with pxd and the web UI, from Settings › Firmware.
//! `update.rs` handles the update file, the trial and Keep; this module is the kernel's side: checking a
//! uImage, the device tree and initrd the kernel on trial gets, kexec, and writing `/uImage`.
//!
//! A system update runs on trial from RAM, as a program update does. pxd starts the new kernel by kexec
//! with an initrd that carries the update (`/update`: pxd, `www/`, `uImage` and the trial's marks), which
//! the new kernel's rcS bind-mounts on `/tmp/pxd-update`. Nothing is written to the flash before it's
//! kept: a reset (Undo, 10 minutes without Keep, a pxd that keeps stopping, the watchdog, a power cut)
//! brings back the flash's `/uImage`, and everything with it.
//!
//! Kept, the program is written first (it becomes the system image, `/flash/system`), then the kernel
//! ([`write_kernel`]): `/uImage.new`, read back from the flash with the page cache dropped, then renamed
//! over `/uImage`, the old one hard-linked as `/uImage.old` until the new one reads back under its own
//! name. U-Boot only ever loads `/uImage`, so a power cut leaves the old kernel or the new one, whole.

use std::io::Write;
use std::ops::Range;
use std::path::Path;

/// The largest kernel image accepted (ours are about 2 MB).
pub const UIMAGE_MAX: usize = 3 << 20;
/// What the kernel's device tree must name in its root `compatible`.
pub const COMPATIBLE: &str = "raritan,dominion-px";

const UIMAGE_MAGIC: u32 = 0x2705_1956;
const HDR: usize = 64;
/// px-boot's load address, and where the kernel's own uImage starts in px-boot's (tools/pxboot_build.py).
const PXBOOT_LOAD: u32 = 0x0080_0000;
const KERNEL_AT: usize = 0x1000;
/// px-boot's table magic ("PXBT"), at byte 4 of its code.
const PXBT: u32 = 0x5442_5850;
const ZIMAGE_MAGIC: u32 = 0x016f_2818;
/// The zImage's table of extra data (at 0x34, then its offset at 0x38), and its tag for the kernel's size
/// ("KLSZ": where the decompressed size is, and the BSS's size), as kexec-tools reads them.
const ZIMAGE_TABLE: u32 = 0x4545_4545;
const ZIMAGE_TAG_SIZE: u32 = 0x5a53_4c4b;
/// Where the kernel decompresses itself to (physical).
const KERNEL_RAM_AT: usize = 0x8000;
const FDT_MAGIC: u32 = 0xd00d_feed;

// ---- CRC-32 (IEEE 802.3), as U-Boot's image headers use

fn crc_table() -> &'static [u32; 256] {
    static T: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *e = c;
        }
        t
    })
}

pub fn crc32(data: &[u8]) -> u32 {
    let t = crc_table();
    !data.iter().fold(!0u32, |c, &b| {
        t[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8)
    })
}

// ---- The kernel image: px-boot, then our kernel's own uImage (a zImage with its device tree appended)

fn be32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

fn le32(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

struct UHeader<'a> {
    load: u32,
    ep: u32,
    kind: [u8; 4],
    name: String,
    data: &'a [u8],
    tail: usize,
}

/// A legacy U-Boot image header, both its CRCs checked.
fn uheader<'a>(b: &'a [u8], what: &str) -> Result<UHeader<'a>, String> {
    let short = || format!("{what} is cut short");
    if be32(b, 0).ok_or_else(short)? != UIMAGE_MAGIC {
        return Err(format!("{what} isn't a U-Boot image"));
    }
    let mut h = b.get(..HDR).ok_or_else(short)?.to_vec();
    h[4..8].fill(0);
    if crc32(&h) != be32(b, 4).ok_or_else(short)? {
        return Err(format!("{what} is damaged (its header's CRC)"));
    }
    let size = be32(b, 12).ok_or_else(short)? as usize;
    let data = b.get(HDR..HDR + size).ok_or_else(short)?;
    if crc32(data) != be32(b, 24).ok_or_else(short)? {
        return Err(format!("{what} is damaged (its data's CRC)"));
    }
    let name = &b[32..HDR];
    let name = &name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())];
    Ok(UHeader {
        load: be32(b, 16).ok_or_else(short)?,
        ep: be32(b, 20).ok_or_else(short)?,
        kind: [b[28], b[29], b[30], b[31]],
        name: String::from_utf8_lossy(name).into_owned(),
        data,
        tail: b.len() - HDR - size,
    })
}

/// A checked kernel image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kernel {
    /// The image's name, as U-Boot shows it (`px-boot+NeoPDU 0.2.0-…`).
    pub name: String,
    /// Where the zImage (without its device tree) and the device tree are, in the image.
    pub zimage: Range<usize>,
    pub dtb: Range<usize>,
    /// Where the kernel ends in RAM once it has decompressed itself (with its BSS): what's put above it
    /// for it (the initrd) must start there or later.
    pub mem_end: usize,
}

/// The decompressed kernel's end in RAM, from the zImage's size tag.
fn kernel_end(z: &[u8]) -> Option<usize> {
    if le32(z, 0x34)? != ZIMAGE_TABLE {
        return None;
    }
    let mut at = le32(z, 0x38)? as usize;
    for _ in 0..16 {
        let (words, tag) = (le32(z, at)? as usize, le32(z, at + 4)?);
        if words == 0 {
            return None;
        }
        if tag == ZIMAGE_TAG_SIZE {
            let inflated = le32(z, le32(z, at + 8)? as usize)? as usize;
            let bss = le32(z, at + 12)? as usize;
            return KERNEL_RAM_AT.checked_add(inflated)?.checked_add(bss);
        }
        at = at.checked_add(words * 4)?;
    }
    None
}

/// Check an installed-system kernel image as U-Boot and px-boot will take it (both U-Boot headers and
/// their CRCs, px-boot's table, the zImage and its appended device tree), and that it's for this PDU.
pub fn check_uimage(b: &[u8]) -> Result<Kernel, String> {
    if b.len() > UIMAGE_MAX {
        return Err(format!(
            "the kernel image is too large ({} KB; at most {} KB)",
            b.len() / 1024,
            UIMAGE_MAX / 1024
        ));
    }
    let outer = uheader(b, "the kernel image")?;
    if outer.tail != 0 {
        return Err("the kernel image has bytes after its end".into());
    }
    // Linux, ARM, kernel, not compressed: what U-Boot's `bootm` runs, at px-boot's address.
    if (outer.load, outer.ep) != (PXBOOT_LOAD, PXBOOT_LOAD) || outer.kind != [5, 2, 2, 0] {
        return Err("the kernel image isn't NeoPDU's (px-boot's address and image type)".into());
    }
    let d = outer.data;
    if le32(d, 4) != Some(PXBT) || le32(d, 12) != Some((KERNEL_AT + HDR) as u32) {
        return Err("the kernel image doesn't start with px-boot".into());
    }
    let inner = uheader(d.get(KERNEL_AT..).unwrap_or_default(), "the kernel")?;
    if inner.tail != 0 {
        return Err("the kernel has bytes after its end".into());
    }
    let z = inner.data;
    let bad = |what: &str| format!("the kernel isn't a zImage with its device tree ({what})");
    if le32(z, 0x24) != Some(ZIMAGE_MAGIC) {
        return Err(bad("no zImage magic"));
    }
    let (start, end) = (
        le32(z, 0x28).unwrap_or(0) as usize,
        le32(z, 0x2c).unwrap_or(0) as usize,
    );
    let zlen = end
        .checked_sub(start)
        .filter(|&n| n >= 0x30)
        .ok_or_else(|| bad("its size"))?;
    if be32(z, zlen) != Some(FDT_MAGIC) {
        return Err(bad("no device tree after it"));
    }
    let dlen = be32(z, zlen + 4).unwrap_or(0) as usize;
    if zlen + dlen != z.len() {
        return Err(bad("the device tree's size"));
    }
    let mem_end = kernel_end(&z[..zlen]).ok_or_else(|| bad("its size in RAM isn't recorded"))?;
    let dtb = &z[zlen..];
    let compatible = fdt::root_strings(dtb, "compatible").unwrap_or_default();
    if !compatible.iter().any(|c| c == COMPATIBLE) {
        return Err(format!(
            "the kernel is for another device ({})",
            if compatible.is_empty() {
                "its device tree names none".to_string()
            } else {
                compatible.join(", ")
            }
        ));
    }
    let base = HDR + KERNEL_AT + HDR;
    Ok(Kernel {
        name: outer.name,
        zimage: base..base + zlen,
        dtb: base + zlen..base + z.len(),
        mem_end,
    })
}

/// The name in a kernel image file's header (`/uImage`), if it has one.
pub fn image_name(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut h = [0u8; HDR];
    std::fs::File::open(path).ok()?.read_exact(&mut h).ok()?;
    if be32(&h, 0)? != UIMAGE_MAGIC {
        return None;
    }
    let n = &h[32..];
    Some(
        String::from_utf8_lossy(&n[..n.iter().position(|&c| c == 0).unwrap_or(n.len())])
            .into_owned(),
    )
}

// ---- Device trees: reading the root's strings, and setting properties of /chosen

pub mod fdt {
    use super::{FDT_MAGIC, be32};
    use std::ops::Range;

    const BEGIN_NODE: u32 = 1;
    const END_NODE: u32 = 2;
    const PROP: u32 = 3;
    const NOP: u32 = 4;
    const END: u32 = 9;

    fn damaged() -> String {
        "a damaged device tree".into()
    }

    fn align4(n: usize) -> usize {
        n.div_ceil(4) * 4
    }

    struct Blob<'a> {
        b: &'a [u8],
        structure: Range<usize>,
        strings: Range<usize>,
        rsvmap: usize,
        version: u32,
        last_comp: u32,
        cpu: u32,
    }

    fn blob(b: &[u8]) -> Result<Blob<'_>, String> {
        let w = |i: usize| be32(b, i * 4).ok_or_else(damaged);
        if w(0)? != FDT_MAGIC {
            return Err("not a device tree".into());
        }
        let total = w(1)? as usize;
        let (off_struct, off_strings, rsvmap) = (w(2)? as usize, w(3)? as usize, w(4)? as usize);
        let (version, last_comp, cpu) = (w(5)?, w(6)?, w(7)?);
        if version < 17 {
            return Err(format!("device tree version {version} (17 is needed)"));
        }
        let (size_strings, size_struct) = (w(8)? as usize, w(9)? as usize);
        let structure = off_struct..off_struct.checked_add(size_struct).ok_or_else(damaged)?;
        let strings = off_strings..off_strings.checked_add(size_strings).ok_or_else(damaged)?;
        if total > b.len() || structure.end > total || strings.end > total || rsvmap >= total {
            return Err(damaged());
        }
        Ok(Blob {
            b,
            structure,
            strings,
            rsvmap,
            version,
            last_comp,
            cpu,
        })
    }

    #[derive(Debug)]
    enum Tok<'a> {
        Begin(&'a [u8]),
        End,
        Prop { name: u32, value: &'a [u8] },
        Other,
    }

    /// The structure block's tokens, each with its bytes' range.
    fn tokens<'a>(bl: &Blob<'a>) -> Result<Vec<(Range<usize>, Tok<'a>)>, String> {
        let (b, s) = (bl.b, &bl.structure);
        let mut out = Vec::new();
        let mut o = s.start;
        loop {
            let start = o;
            let t = be32(b, o).ok_or_else(damaged)?;
            o += 4;
            let tok = match t {
                BEGIN_NODE => {
                    let rest = b.get(o..s.end).ok_or_else(damaged)?;
                    let n = rest.iter().position(|&c| c == 0).ok_or_else(damaged)?;
                    let name = &rest[..n];
                    o = align4(o + n + 1);
                    Tok::Begin(name)
                }
                END_NODE => Tok::End,
                PROP => {
                    let len = be32(b, o).ok_or_else(damaged)? as usize;
                    let name = be32(b, o + 4).ok_or_else(damaged)?;
                    o += 8;
                    let value = b.get(o..o + len).ok_or_else(damaged)?;
                    o = align4(o + len);
                    Tok::Prop { name, value }
                }
                NOP => Tok::Other,
                END => {
                    out.push((start..o, Tok::Other));
                    return Ok(out);
                }
                _ => return Err(damaged()),
            };
            if o > s.end {
                return Err(damaged());
            }
            out.push((start..o, tok));
        }
    }

    fn string_at<'a>(bl: &Blob<'a>, off: u32) -> Option<&'a [u8]> {
        let s = bl.b.get(bl.strings.start + off as usize..bl.strings.end)?;
        Some(&s[..s.iter().position(|&c| c == 0)?])
    }

    /// A string-list property of the root node (`compatible`, `model`).
    pub fn root_strings(b: &[u8], prop: &str) -> Option<Vec<String>> {
        let bl = blob(b).ok()?;
        let mut depth = 0;
        for (_, t) in tokens(&bl).ok()? {
            match t {
                Tok::Begin(_) => depth += 1,
                Tok::End => depth -= 1,
                Tok::Prop { name, value }
                    if depth == 1 && string_at(&bl, name) == Some(prop.as_bytes()) =>
                {
                    return Some(
                        value
                            .split(|&c| c == 0)
                            .filter(|s| !s.is_empty())
                            .map(|s| String::from_utf8_lossy(s).into_owned())
                            .collect(),
                    );
                }
                _ => {}
            }
        }
        None
    }

    /// The same device tree with these properties of `/chosen` set (added, or replacing ones of the same
    /// name). The blob is rebuilt: header, memory reservations, structure, strings.
    pub fn set_chosen(b: &[u8], props: &[(&str, Vec<u8>)]) -> Result<Vec<u8>, String> {
        let bl = blob(b)?;
        let mut strings = b[bl.strings.clone()].to_vec();
        let mut name_off = |n: &str| -> u32 {
            let want: Vec<u8> = n.bytes().chain([0]).collect();
            let mut i = 0;
            while i + want.len() <= strings.len() {
                if strings[i..i + want.len()] == want[..] {
                    return i as u32;
                }
                i += strings[i..]
                    .iter()
                    .position(|&c| c == 0)
                    .map_or(strings.len(), |p| p + 1);
            }
            let at = strings.len() as u32;
            strings.extend_from_slice(&want);
            at
        };
        let mut st = Vec::new();
        let (mut depth, mut in_chosen, mut found) = (0, false, false);
        for (r, t) in tokens(&bl)? {
            match t {
                Tok::Begin(name) => {
                    depth += 1;
                    if depth == 2 && name == b"chosen" {
                        in_chosen = true;
                        found = true;
                    }
                }
                Tok::End => {
                    if in_chosen && depth == 2 {
                        for (n, v) in props {
                            st.extend_from_slice(&PROP.to_be_bytes());
                            st.extend_from_slice(&(v.len() as u32).to_be_bytes());
                            st.extend_from_slice(&name_off(n).to_be_bytes());
                            st.extend_from_slice(v);
                            st.resize(align4(st.len()), 0);
                        }
                        in_chosen = false;
                    }
                    depth -= 1;
                }
                Tok::Prop { name, .. } if in_chosen && depth == 2 => {
                    let n = string_at(&bl, name).ok_or_else(damaged)?;
                    if props.iter().any(|(p, _)| p.as_bytes() == n) {
                        continue;
                    }
                }
                _ => {}
            }
            st.extend_from_slice(&b[r]);
        }
        if !found {
            return Err("the device tree has no /chosen".into());
        }
        // The memory reservations, up to and with their terminating empty entry.
        let mut rsv = Vec::new();
        let mut o = bl.rsvmap;
        loop {
            let e = b.get(o..o + 16).ok_or_else(damaged)?;
            rsv.extend_from_slice(e);
            o += 16;
            if e.iter().all(|&c| c == 0) {
                break;
            }
        }
        let off_rsv = 40usize;
        let off_struct = off_rsv + rsv.len();
        let off_strings = off_struct + st.len();
        let total = off_strings + strings.len();
        let mut out = Vec::with_capacity(total);
        for w in [
            FDT_MAGIC,
            total as u32,
            off_struct as u32,
            off_strings as u32,
            off_rsv as u32,
            bl.version,
            bl.last_comp,
            bl.cpu,
            strings.len() as u32,
            st.len() as u32,
        ] {
            out.extend_from_slice(&w.to_be_bytes());
        }
        out.extend_from_slice(&rsv);
        out.extend_from_slice(&st);
        out.extend_from_slice(&strings);
        Ok(out)
    }

    /// A property of `/chosen`, if it's there (for tests and checks).
    pub fn chosen_prop(b: &[u8], prop: &str) -> Option<Vec<u8>> {
        let bl = blob(b).ok()?;
        let (mut depth, mut in_chosen) = (0, false);
        for (_, t) in tokens(&bl).ok()? {
            match t {
                Tok::Begin(n) => {
                    depth += 1;
                    if depth == 2 {
                        in_chosen = n == b"chosen";
                    }
                }
                Tok::End => {
                    if depth == 2 {
                        in_chosen = false;
                    }
                    depth -= 1;
                }
                Tok::Prop { name, value }
                    if in_chosen && depth == 2 && string_at(&bl, name) == Some(prop.as_bytes()) =>
                {
                    return Some(value.to_vec());
                }
                _ => {}
            }
        }
        None
    }
}

// ---- The initrd: a newc cpio archive

/// A newc cpio archive (what the kernel unpacks as an initrd), written as it goes.
pub struct Cpio<W: Write> {
    w: W,
    pos: u64,
    ino: u32,
}

impl<W: Write> Cpio<W> {
    pub fn new(w: W) -> Self {
        Self { w, pos: 0, ino: 1 }
    }

    fn put(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.w.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    fn pad(&mut self) -> std::io::Result<()> {
        let n = (4 - (self.pos % 4) as usize) % 4;
        self.put(&[0; 3][..n])
    }

    fn entry(&mut self, name: &str, mode: u32, nlink: u32, size: u64) -> std::io::Result<()> {
        let ino = self.ino;
        self.ino += 1;
        let size = u32::try_from(size).map_err(|_| std::io::Error::other("file too large"))?;
        let namesize = name.len() + 1;
        let h = format!(
            "070701{ino:08x}{mode:08x}{z:08x}{z:08x}{nlink:08x}{z:08x}{size:08x}{z:08x}{z:08x}{z:08x}{z:08x}{namesize:08x}{z:08x}",
            z = 0
        );
        self.put(h.as_bytes())?;
        self.put(name.as_bytes())?;
        self.put(&[0])?;
        self.pad()
    }

    /// A directory (its parents first).
    pub fn dir(&mut self, name: &str) -> std::io::Result<()> {
        self.entry(name, 0o040_755, 2, 0)
    }

    /// A file; returns where its data starts in the archive.
    pub fn file(&mut self, name: &str, mode: u32, data: &[u8]) -> std::io::Result<u64> {
        self.entry(name, 0o100_000 | mode, 1, data.len() as u64)?;
        let at = self.pos;
        self.put(data)?;
        self.pad()?;
        Ok(at)
    }

    /// A file of `size` bytes read from `r` (which must have that many); returns where its data starts.
    pub fn file_from(
        &mut self,
        name: &str,
        mode: u32,
        size: u64,
        r: &mut impl std::io::Read,
    ) -> std::io::Result<u64> {
        self.entry(name, 0o100_000 | mode, 1, size)?;
        let at = self.pos;
        let n = std::io::copy(&mut std::io::Read::take(r, size), &mut self.w)?;
        self.pos += n;
        if n != size {
            return Err(std::io::Error::other(format!("{name}: cut short")));
        }
        self.pad()?;
        Ok(at)
    }

    /// The trailer; returns the writer and the archive's length.
    pub fn finish(mut self) -> std::io::Result<(W, u64)> {
        self.entry("TRAILER!!!", 0, 1, 0)?;
        self.w.flush()?;
        Ok((self.w, self.pos))
    }
}

// ---- kexec

/// Where kexec puts things, in physical memory (32 MB from 0). The kernel decompresses itself to 0x8000
/// (about 6.3 MB with its built-in initramfs, to 0x610000), so the initrd starts at 9 MB; the device tree
/// sits just below the zImage, which is where px-kexec puts it (16 MB). px-boot's log window and ramoops
/// (22-23 MB) are reserved and stay clear.
pub const INITRD_AT: usize = 0x0090_0000;
pub const DTB_AT: usize = 0x00ff_0000;
pub const ZIMAGE_AT: usize = 0x0100_0000;
const LOG_WINDOW_AT: usize = 0x0160_0000;
const PAGE: usize = 4096;

/// The three segments (address, length): the initrd, the device tree, the zImage. `kernel_end`: where the
/// kernel ends once decompressed ([`Kernel::mem_end`]).
pub fn plan(
    kernel_end: usize,
    zimage: usize,
    dtb: usize,
    initrd: usize,
) -> Result<[(usize, usize); 3], String> {
    if kernel_end > INITRD_AT {
        return Err(format!(
            "the kernel is too large to start from RAM ({} KB decompressed)",
            (kernel_end - KERNEL_RAM_AT) / 1024
        ));
    }
    if zimage == 0 || ZIMAGE_AT + zimage.div_ceil(PAGE) * PAGE > LOG_WINDOW_AT {
        return Err(format!(
            "the kernel is too large to start from RAM ({} KB)",
            zimage / 1024
        ));
    }
    if dtb == 0 || dtb > ZIMAGE_AT - DTB_AT {
        return Err("the kernel's device tree is too large".into());
    }
    if initrd == 0 || INITRD_AT + initrd.div_ceil(PAGE) * PAGE > DTB_AT {
        return Err(format!(
            "the update is too large to try from RAM ({} KB; at most {} KB)",
            initrd / 1024,
            (DTB_AT - INITRD_AT) / 1024
        ));
    }
    Ok([(INITRD_AT, initrd), (DTB_AT, dtb), (ZIMAGE_AT, zimage)])
}

/// The kernel's device tree, telling it where its initrd is.
pub fn dtb_with_initrd(dtb: &[u8], initrd_len: usize) -> Result<Vec<u8>, String> {
    fdt::set_chosen(
        dtb,
        &[
            (
                "linux,initrd-start",
                (INITRD_AT as u32).to_be_bytes().to_vec(),
            ),
            (
                "linux,initrd-end",
                ((INITRD_AT + initrd_len) as u32).to_be_bytes().to_vec(),
            ),
        ],
    )
}

/// Whether a kernel image can be started by kexec with an initrd of `initrd_len` bytes: its device tree takes
/// the initrd's place, and the three fit the RAM they're put in. The update maker checks this too.
pub fn check_start(image: &[u8], initrd_len: usize) -> Result<(), String> {
    let k = check_uimage(image)?;
    let dtb = dtb_with_initrd(&image[k.dtb.clone()], initrd_len)?;
    plan(k.mem_end, k.zimage.len(), dtb.len(), initrd_len).map(|_| ())
}

/// About how large the initrd that takes an update of `size` bytes and `files` files will be.
pub fn initrd_estimate(size: usize, files: usize) -> usize {
    size + 512 * (files + 16)
}

static LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A kernel is loaded: pxd starts it ([`start`]) once its state is saved, instead of exiting.
pub fn loaded() -> bool {
    LOADED.load(std::sync::atomic::Ordering::SeqCst)
}

#[repr(C)]
struct KexecSegment {
    buf: *const u8,
    bufsz: usize,
    mem: usize,
    memsz: usize,
}

#[cfg(all(target_arch = "arm", target_os = "linux"))]
mod sys {
    use std::ffi::c_long;
    pub const KEXEC_LOAD: c_long = 347;
    pub const REBOOT: c_long = 88;
    pub const MAGIC1: c_long = 0xfee1_deadu32 as i32 as c_long;
    pub const MAGIC2: c_long = 672_274_793;
    pub const CMD_KEXEC: c_long = 0x4558_4543;
    unsafe extern "C" {
        pub fn syscall(num: c_long, ...) -> c_long;
        pub fn sync();
    }
}

/// Load the kernel (kexec_load): the kernel copies the three segments now, so the buffers can go after.
#[cfg(all(target_arch = "arm", target_os = "linux"))]
pub fn load(kernel_end: usize, zimage: &[u8], dtb: &[u8], initrd: &[u8]) -> Result<(), String> {
    use std::ffi::c_long;
    let p = plan(kernel_end, zimage.len(), dtb.len(), initrd.len())?;
    let segs: Vec<KexecSegment> = p
        .iter()
        .zip([initrd, dtb, zimage])
        .map(|(&(mem, len), b)| KexecSegment {
            buf: b.as_ptr(),
            bufsz: len,
            mem,
            memsz: len.div_ceil(PAGE) * PAGE,
        })
        .collect();
    // SAFETY: kexec_load(entry, nr_segments, segments, flags); the segments point at live buffers of their
    // stated sizes, and the kernel copies them before returning.
    let r = unsafe {
        sys::syscall(
            sys::KEXEC_LOAD,
            ZIMAGE_AT as c_long,
            segs.len() as c_long,
            segs.as_ptr(),
            0 as c_long,
        )
    };
    if r != 0 {
        return Err(format!(
            "the kernel couldn't be loaded (kexec_load: {})",
            std::io::Error::last_os_error()
        ));
    }
    LOADED.store(true, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

#[cfg(not(all(target_arch = "arm", target_os = "linux")))]
pub fn load(kernel_end: usize, zimage: &[u8], dtb: &[u8], initrd: &[u8]) -> Result<(), String> {
    let _ = KexecSegment {
        buf: std::ptr::null(),
        bufsz: 0,
        mem: 0,
        memsz: 0,
    };
    plan(kernel_end, zimage.len(), dtb.len(), initrd.len())?;
    Err("a kernel can only be started this way on the PDU".into())
}

/// Start the loaded kernel, as /sbin/px-next does: the flash synced, the watchdog's count restarted (so
/// the new kernel has px-watchdog's whole timeout to start feeding it, or the unit resets into the flash's
/// kernel), the Ethernet MAC stopped (its receive DMA would write into the next kernel's memory).
#[cfg(all(target_arch = "arm", target_os = "linux"))]
pub fn start() -> ! {
    use std::process::Command;
    // SAFETY: sync(2) takes no arguments.
    unsafe { sys::sync() };
    // As px-reboot leaves it (refused while a file is open for writing: synced is enough for JFFS2).
    let _ = Command::new("mount")
        .args(["-o", "remount,ro", "/flash"])
        .status();
    let _ = Command::new("devmem")
        .args(["0x98500008", "32", "0x5ab9"])
        .status();
    let _ = Command::new("ip")
        .args(["link", "set", "eth0", "down"])
        .status();
    // SAFETY: reboot(2) with the kexec command; it doesn't return on success.
    unsafe {
        sys::syscall(
            sys::REBOOT,
            sys::MAGIC1,
            sys::MAGIC2,
            sys::CMD_KEXEC,
            0 as std::ffi::c_long,
        )
    };
    eprintln!("pxd: reboot(KEXEC): {}", std::io::Error::last_os_error());
    std::process::exit(1)
}

#[cfg(not(all(target_arch = "arm", target_os = "linux")))]
pub fn start() -> ! {
    std::process::exit(0)
}

// ---- Writing /uImage (Keep)

/// Read a file back from the flash itself, not the page cache (`drop_caches` needs root: in the simulator
/// the cache is read, which is all there is to check there).
fn read_back(p: &Path) -> Result<Vec<u8>, String> {
    let _ = std::fs::write("/proc/sys/vm/drop_caches", "3");
    std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))
}

fn sync_dir(d: &Path) {
    if let Ok(f) = std::fs::File::open(d) {
        let _ = f.sync_all();
    }
}

/// Write `image` as `<root>/uImage`, so that a power cut at any moment leaves a whole kernel there: the
/// old one or the new one, each read back from the flash before it's the one U-Boot loads.
pub fn write_kernel(root: &Path, image: &[u8]) -> Result<(), String> {
    check_uimage(image)?;
    let (cur, new, old) = (
        root.join("uImage"),
        root.join("uImage.new"),
        root.join("uImage.old"),
    );
    let _ = std::fs::remove_file(&new);
    let _ = std::fs::remove_file(&old);
    {
        let err = |e: std::io::Error| format!("uImage.new: {e}");
        let mut f = std::fs::File::create(&new).map_err(err)?;
        // A page at a time: one JFFS2 node per page, none overlapping another.
        for page in image.chunks(PAGE) {
            f.write_all(page).map_err(err)?;
        }
        f.sync_all().map_err(err)?;
    }
    sync_dir(root);
    let same = |p: &Path| -> Result<(), String> {
        let b = read_back(p)?;
        if b != image {
            return Err(format!(
                "{} doesn't read back as written",
                p.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
        check_uimage(&b).map(|_| ())
    };
    if let Err(e) = same(&new) {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    // The old kernel keeps a name until the new one has read back as /uImage.
    let had_old = cur.exists() && std::fs::hard_link(&cur, &old).is_ok();
    std::fs::rename(&new, &cur).map_err(|e| format!("uImage: {e}"))?;
    sync_dir(root);
    if let Err(e) = same(&cur) {
        if had_old {
            let _ = std::fs::rename(&old, &cur);
            sync_dir(root);
        }
        return Err(format!("{e}: the kernel before was put back"));
    }
    if had_old {
        let _ = std::fs::remove_file(&old);
        sync_dir(root);
    }
    Ok(())
}

/// Made-up device trees and kernel images, for tests (pxd's own and tests/api.rs).
#[doc(hidden)]
pub mod fake {
    use super::*;

    /// A small device tree: a root with `compatible`, a `/chosen` with `bootargs` and a child node of its
    /// own, and a `/memory`.
    pub fn dtb(compatible: &str, with_chosen: bool) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut s = |n: &str| {
            let at = strings.len() as u32;
            strings.extend_from_slice(n.as_bytes());
            strings.push(0);
            at
        };
        let (c, ba, reg) = (s("compatible"), s("bootargs"), s("reg"));
        let mut st = Vec::new();
        let tok = |st: &mut Vec<u8>, t: u32| st.extend_from_slice(&t.to_be_bytes());
        let node = |st: &mut Vec<u8>, name: &str| {
            st.extend_from_slice(&1u32.to_be_bytes());
            st.extend_from_slice(name.as_bytes());
            st.push(0);
            st.resize(st.len().div_ceil(4) * 4, 0);
        };
        let prop = |st: &mut Vec<u8>, name: u32, v: &[u8]| {
            st.extend_from_slice(&3u32.to_be_bytes());
            st.extend_from_slice(&(v.len() as u32).to_be_bytes());
            st.extend_from_slice(&name.to_be_bytes());
            st.extend_from_slice(v);
            st.resize(st.len().div_ceil(4) * 4, 0);
        };
        node(&mut st, "");
        prop(
            &mut st,
            c,
            format!("{compatible}\0raritan,kira100\0").as_bytes(),
        );
        if with_chosen {
            node(&mut st, "chosen");
            prop(&mut st, ba, b"console=ttyS0\0");
            node(&mut st, "sub");
            prop(&mut st, ba, b"inner\0");
            tok(&mut st, 2);
            tok(&mut st, 2);
        }
        node(&mut st, "memory");
        prop(&mut st, reg, &[0, 0, 0, 0, 2, 0, 0, 0]);
        tok(&mut st, 2);
        tok(&mut st, 2);
        tok(&mut st, 9);
        let (ost, ostr) = (56usize, 56 + st.len());
        let total = ostr + strings.len();
        let mut b = Vec::new();
        for w in [
            FDT_MAGIC,
            total as u32,
            ost as u32,
            ostr as u32,
            40,
            17,
            16,
            0,
            strings.len() as u32,
            st.len() as u32,
        ] {
            b.extend_from_slice(&w.to_be_bytes());
        }
        b.extend_from_slice(&[0u8; 16]);
        b.extend_from_slice(&st);
        b.extend_from_slice(&strings);
        b
    }

    /// A kernel image as tools/pxboot_build.py makes one: px-boot (its table at byte 4), the kernel's own
    /// uImage at 0x1000, a "zImage" with its device tree appended.
    pub fn uimage(compatible: &str) -> Vec<u8> {
        fn wrap(data: &[u8], load: u32, name: &str) -> Vec<u8> {
            let mut h = vec![0u8; HDR];
            h[0..4].copy_from_slice(&UIMAGE_MAGIC.to_be_bytes());
            h[12..16].copy_from_slice(&(data.len() as u32).to_be_bytes());
            h[16..20].copy_from_slice(&load.to_be_bytes());
            h[20..24].copy_from_slice(&load.to_be_bytes());
            h[24..28].copy_from_slice(&crc32(data).to_be_bytes());
            h[28..32].copy_from_slice(&[5, 2, 2, 0]);
            h[32..32 + name.len()].copy_from_slice(name.as_bytes());
            let c = crc32(&h);
            h[4..8].copy_from_slice(&c.to_be_bytes());
            h.extend_from_slice(data);
            h
        }
        let mut z = vec![0u8; 0x800];
        let mut put = |o: usize, v: u32| z[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(0x24, ZIMAGE_MAGIC);
        put(0x2c, 0x800);
        // The size table: a "KLSZ" tag (the decompressed size is at 0x203, unaligned; 64 KB of BSS).
        put(0x34, ZIMAGE_TABLE);
        put(0x38, 0x100);
        for (i, v) in [6, ZIMAGE_TAG_SIZE, 0x203, 0x1_0000, 0, 0, 0, 0]
            .into_iter()
            .enumerate()
        {
            put(0x100 + i * 4, v);
        }
        put(0x203, 0x40_0000);
        z.extend_from_slice(&dtb(compatible, true));
        let kernel = wrap(&z, 0x0080_1040, "NeoPDU 9.9.9");
        let mut code = vec![0u8; KERNEL_AT];
        code[4..8].copy_from_slice(&PXBT.to_le_bytes());
        code[12..16].copy_from_slice(&((KERNEL_AT + HDR) as u32).to_le_bytes());
        code.extend_from_slice(&kernel);
        wrap(&code, PXBOOT_LOAD, "px-boot+NeoPDU 9.9.9")
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{dtb, uimage as fake_uimage};
    use super::*;

    #[test]
    fn crc32_matches_the_standard() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn device_tree_root_strings() {
        let d = dtb(COMPATIBLE, true);
        assert_eq!(
            fdt::root_strings(&d, "compatible").unwrap(),
            [COMPATIBLE, "raritan,kira100"]
        );
        assert_eq!(fdt::root_strings(&d, "model"), None);
        assert_eq!(fdt::root_strings(b"junk", "compatible"), None);
    }

    #[test]
    fn device_tree_chosen_gets_the_initrd_and_keeps_the_rest() {
        let d = dtb(COMPATIBLE, true);
        let e = dtb_with_initrd(&d, 0x12345).unwrap();
        assert_eq!(
            fdt::chosen_prop(&e, "linux,initrd-start").unwrap(),
            0x0090_0000u32.to_be_bytes()
        );
        assert_eq!(
            fdt::chosen_prop(&e, "linux,initrd-end").unwrap(),
            (0x0090_0000u32 + 0x12345).to_be_bytes()
        );
        assert_eq!(
            fdt::chosen_prop(&e, "bootargs").unwrap(),
            b"console=ttyS0\0"
        );
        assert_eq!(
            fdt::root_strings(&e, "compatible"),
            fdt::root_strings(&d, "compatible")
        );
        // Setting them again replaces them; a child node's property of the same name is left alone.
        let e2 = dtb_with_initrd(&e, 0x10).unwrap();
        assert_eq!(e2.len(), e.len());
        assert_eq!(
            fdt::chosen_prop(&e2, "linux,initrd-end").unwrap(),
            (0x0090_0000u32 + 0x10).to_be_bytes()
        );
        let with_bootargs = fdt::set_chosen(&e2, &[("bootargs", b"x\0".to_vec())]).unwrap();
        assert_eq!(
            fdt::chosen_prop(&with_bootargs, "bootargs").unwrap(),
            b"x\0"
        );
        assert!(with_bootargs.windows(6).any(|w| w == b"inner\0"));
        assert!(dtb_with_initrd(&dtb(COMPATIBLE, false), 1).is_err());
        assert!(dtb_with_initrd(b"\xd0\x0d\xfe\xedjunk", 1).is_err());
    }

    #[test]
    fn a_kernel_image_is_checked_as_u_boot_and_px_boot_take_it() {
        let img = fake_uimage(COMPATIBLE);
        let k = check_uimage(&img).unwrap();
        assert_eq!(k.name, "px-boot+NeoPDU 9.9.9");
        assert_eq!(k.zimage.len(), 0x800);
        assert_eq!(
            &img[k.zimage.start + 0x24..k.zimage.start + 0x28],
            &ZIMAGE_MAGIC.to_le_bytes()
        );
        assert_eq!(be32(&img, k.dtb.start), Some(FDT_MAGIC));
        assert_eq!(k.dtb.end, img.len());
        assert_eq!(k.mem_end, 0x8000 + 0x40_0000 + 0x1_0000);

        let err = |b: &[u8]| check_uimage(b).unwrap_err();
        assert!(err(&fake_uimage("acme,other")).contains("another device"));
        let mut bad = img.clone();
        bad[HDR + 0x1100] ^= 1;
        assert!(err(&bad).contains("data's CRC"), "{}", err(&bad));
        let mut bad = img.clone();
        bad[40] ^= 1;
        assert!(err(&bad).contains("header's CRC"));
        let mut long = img.clone();
        long.push(0);
        assert!(err(&long).contains("after its end"));
        assert!(err(&img[..100]).contains("cut short"));
        assert!(
            err(b"not an image at all, but long enough to have a header.......")
                .contains("isn't a U-Boot")
        );
    }

    #[test]
    fn cpio_archives_read_back() {
        let mut c = Cpio::new(Vec::new());
        c.dir("update").unwrap();
        let at = c.file("update/pxd", 0o755, b"binary!").unwrap();
        c.file("update/since", 0o644, b"0").unwrap();
        let at2 = c
            .file_from("update/www", 0o644, 3, &mut &b"abcdef"[..])
            .unwrap();
        let mut short = Cpio::new(Vec::new());
        assert!(short.file_from("x", 0o644, 9, &mut &b"short"[..]).is_err());
        let (b, len) = c.finish().unwrap();
        assert_eq!(b.len() as u64, len);
        assert_eq!(len % 4, 0);
        assert_eq!(&b[at as usize..at as usize + 7], b"binary!");
        assert_eq!(&b[at2 as usize..at2 as usize + 3], b"abc");
        // Read it back as the kernel does.
        let mut o = 0;
        let mut names = Vec::new();
        loop {
            assert_eq!(&b[o..o + 6], b"070701");
            let field = |i: usize| {
                let s = std::str::from_utf8(&b[o + 6 + i * 8..o + 14 + i * 8]).unwrap();
                u32::from_str_radix(s, 16).unwrap() as usize
            };
            let (mode, size, namesize) = (field(1), field(6), field(11));
            let name = std::str::from_utf8(&b[o + 110..o + 110 + namesize - 1])
                .unwrap()
                .to_string();
            o = (o + 110 + namesize).div_ceil(4) * 4;
            o = (o + size).div_ceil(4) * 4;
            if name == "TRAILER!!!" {
                break;
            }
            names.push((name, mode));
        }
        assert_eq!(o, b.len());
        assert_eq!(
            names,
            [
                ("update".to_string(), 0o040_755),
                ("update/pxd".to_string(), 0o100_755),
                ("update/since".to_string(), 0o100_644),
                ("update/www".to_string(), 0o100_644)
            ]
        );
    }

    #[test]
    fn the_kexec_plan_keeps_clear_of_the_kernel_and_the_log_window() {
        const END: usize = 0x0061_0000;
        let p = plan(END, 2 << 20, 9000, 5_500_000).unwrap();
        assert_eq!(
            p,
            [(INITRD_AT, 5_500_000), (DTB_AT, 9000), (ZIMAGE_AT, 2 << 20)]
        );
        for w in p.windows(2) {
            assert!(w[0].0 + w[0].1.div_ceil(PAGE) * PAGE <= w[1].0);
        }
        assert!(
            plan(END, 2 << 20, 9000, DTB_AT - INITRD_AT + 1)
                .unwrap_err()
                .contains("too large to try")
        );
        assert!(plan(END, 6 << 20, 9000, 100).is_ok());
        assert!(plan(END, (6 << 20) + 1, 9000, 100).is_err());
        assert!(
            plan(INITRD_AT + 1, 2 << 20, 9000, 100)
                .unwrap_err()
                .contains("decompressed")
        );
        assert!(plan(END, 2 << 20, 70_000, 100).is_err());
        assert!(plan(END, 2 << 20, 9000, 0).is_err());
    }

    #[test]
    fn writing_the_kernel_leaves_one_whole_image() {
        let d = std::env::temp_dir().join(format!("pxd-sysupdate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let old = fake_uimage(COMPATIBLE);
        std::fs::write(d.join("uImage"), &old).unwrap();
        let mut new = fake_uimage(COMPATIBLE);
        // Another kernel: a different name, its header's CRC made again.
        new[32..36].copy_from_slice(b"pX-b");
        new[4..8].fill(0);
        let c = crc32(&new[..HDR]);
        new[4..8].copy_from_slice(&c.to_be_bytes());
        write_kernel(&d, &new).unwrap();
        assert_eq!(std::fs::read(d.join("uImage")).unwrap(), new);
        assert!(!d.join("uImage.new").exists() && !d.join("uImage.old").exists());
        assert_eq!(
            image_name(&d.join("uImage")).unwrap(),
            "pX-boot+NeoPDU 9.9.9"
        );
        // A damaged image is refused before anything is written.
        let mut bad = new.clone();
        bad[HDR + 10] ^= 1;
        assert!(write_kernel(&d, &bad).is_err());
        assert_eq!(std::fs::read(d.join("uImage")).unwrap(), new);
        let _ = std::fs::remove_dir_all(&d);
    }
}
