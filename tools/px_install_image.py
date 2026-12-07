#!/usr/bin/env python3
"""Build and verify the root-partition image (mtd "root", JFFS2) of the installed pxd system.
Run with `python3 -I`.

  build --uimage UIMAGE --system DIR (--stock-dump MTD_ROOT_DUMP | --keep DIR) --out IMAGE
      The filesystem: /uImage (tools/pxboot_build.py build-pxd), /system/ (the system image's pxd, its UI
      in www/ and the build stamp: hw/kernel/build.sh install makes them in $PX_KERNEL_OUT/system), /stock-config/ (the stock /config tree,
      copied out of a dump of the same unit's root partition, for pxd's settings import), /data/ (pxd's,
      empty), /PXD-ROOT (marker: rcS mounts the flash read-write only when it's there). mkfs.jffs2 with
      zlib only, 128 KB erase blocks, padded to the whole partition, then everything `check` does.
  check IMAGE UIMAGE
      Size and block structure, compression types (U-Boot 1.3 reads none, zero and zlib), every node's CRCs,
      our reader (Linux's rules), and U-Boot 1.3.0-rc2's own reader (tools/uboot-jffs2/check.sh) loading /uImage byte-identical.

The stock /config holds secrets (stock password hashes): the image and the staging stay under build/
(git-ignored), and nothing here prints file contents.
"""
import argparse
import hashlib
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
# The Buildroot work tree: PX_BUILD, by default px-build beside this repository.
BUILD = Path(os.environ.get("PX_BUILD") or REPO.parent / "px-build")
MTD = BUILD / "host-mtd/mtd-utils-2.1.3"
MKFS, READER = MTD / "mkfs.jffs2", MTD / "jffs2reader"
PART_SIZE = 0x7C0000          # mtd "root": 0x40000-0x800000
ERASE = 0x20000               # Intel 28F640J3: 64 x 128 KB
MAGIC = 0x1985
T_DIRENT, T_INODE, T_CLEAN, T_PAD = 0xE001, 0xE002, 0x2003, 0x2004
COMPR_OK = {0: "none", 1: "zero", 6: "zlib"}


def crc(b: bytes) -> int:
    """JFFS2's CRC-32: Linux crc32(0, ...), no inversion."""
    return zlib.crc32(b, 0xFFFFFFFF) ^ 0xFFFFFFFF


def run(cmd, **kw):
    return subprocess.run([str(c) for c in cmd], check=True, **kw)


def rtime(src: bytes, dlen: int) -> bytes:
    """JFFS2's rtime decompressor (Linux fs/jffs2/compr_rtime.c): byte, repeat count, copied from where that byte
    last appeared. Linux and U-Boot both read it; stock's kernel writes it for some small files, and an install
    through stock's updater is written by stock's kernel."""
    out, last, pos = bytearray(), [0] * 256, 0
    while len(out) < dlen and pos + 1 < len(src):
        value, repeat = src[pos], src[pos + 1]
        pos += 2
        out.append(value)
        back = last[value]
        last[value] = len(out)
        for _ in range(repeat):
            out.append(out[back])
            back += 1
    return bytes(out[:dlen])


def jffs2_files(img: bytes, modes: dict | None = None) -> tuple:
    """Every regular file in a JFFS2 image, read as Linux does: CRC-checked nodes only, the newest dirent per
    (parent, name) (ino 0 = deleted), data nodes applied oldest to newest, then cut to the newest isize.
    Returns ({path: bytes}, [paths left out: compression we can't read]); `modes` gets each file's newest mode."""
    dirents, inodes = {}, {}
    i = 0
    while i + 12 <= len(img):
        magic, typ, totlen = struct.unpack_from("<HHI", img, i)
        if magic != MAGIC or totlen < 12 or i + totlen > len(img) \
                or crc(img[i:i + 8]) != struct.unpack_from("<I", img, i + 8)[0]:
            i += 4
            continue
        if typ == T_DIRENT and crc(img[i:i + 0x20]) == struct.unpack_from("<I", img, i + 0x20)[0]:
            pino, version, ino, _, nsize, dtype = struct.unpack_from("<IIIIBB", img, i + 12)
            name = img[i + 0x28:i + 0x28 + nsize]
            if crc(name) == struct.unpack_from("<I", img, i + 0x24)[0]:
                k = (pino, name.decode("latin1"))
                if k not in dirents or dirents[k][0] < version:
                    dirents[k] = (version, ino, dtype)
        elif typ == T_INODE and crc(img[i:i + 0x3C]) == struct.unpack_from("<I", img, i + 0x40)[0]:
            ino, version, mode = struct.unpack_from("<III", img, i + 12)
            isize = struct.unpack_from("<I", img, i + 0x1C)[0]
            offset, csize, dsize = struct.unpack_from("<III", img, i + 0x2C)
            comp = img[i + 0x38]
            data = img[i + 0x44:i + 0x44 + csize]
            if crc(data) == struct.unpack_from("<I", img, i + 0x3C)[0]:
                inodes.setdefault(ino, []).append((version, offset, dsize, comp, data, isize, mode))
        i += (totlen + 3) & ~3
    children = {}
    for (pino, name), (_, ino, dtype) in dirents.items():
        if ino:
            children.setdefault(pino, []).append((name, ino, dtype))
    files, skipped = {}, []

    def walk(pino, path, depth):
        for name, ino, dtype in sorted(children.get(pino, [])):
            p = f"{path}/{name}"
            if dtype == 4 and depth < 16:            # DT_DIR
                walk(ino, p, depth + 1)
            elif dtype == 8:                         # DT_REG
                buf, ok = bytearray(), True
                ns = sorted(inodes.get(ino, []), key=lambda n: n[0])
                for version, offset, dsize, comp, data, isize, mode in ns:
                    if comp == 0:
                        d = data
                    elif comp == 1:
                        d = bytes(dsize)
                    elif comp == 2:
                        d = rtime(data, dsize)
                    elif comp == 6:
                        d = zlib.decompress(data)
                    else:
                        ok = False
                        break
                    if len(buf) < offset + dsize:
                        buf.extend(bytes(offset + dsize - len(buf)))
                    buf[offset:offset + dsize] = d[:dsize]
                if not ok:
                    skipped.append(p)
                    continue
                isize = ns[-1][5] if ns else 0
                files[p] = bytes(buf[:isize]) + bytes(max(0, isize - len(buf)))
                if modes is not None and ns:
                    modes[p] = ns[-1][6]
    walk(1, "", 0)
    return files, skipped


def reader_file(image: Path, path: str) -> bytes:
    """mtd-utils' jffs2reader, as an independent cross-check (only on the stock dump: it assumes each inode's
    node versions are consecutive, which mkfs.jffs2's big files break)."""
    return run([READER, image, "-f", path], capture_output=True).stdout


def nodes(img: bytes):
    """Walk the image the way JFFS2 does: (offset, type, totlen) for every node; checks CRCs."""
    errs, out = [], []
    i = 0
    while i < len(img):
        if img[i:i + 4] == b"\xff\xff\xff\xff":
            # free space: skip to the next non-0xff word (or the next block)
            j = i
            while j < len(img) and img[j:j + 4] == b"\xff\xff\xff\xff":
                j += 4
            i = j
            continue
        magic, typ, totlen = struct.unpack_from("<HHI", img, i)
        if magic != MAGIC:
            errs.append(f"garbage at {i:#x}")
            i += 4
            continue
        if crc(img[i:i + 8]) != struct.unpack_from("<I", img, i + 8)[0]:
            errs.append(f"header CRC bad at {i:#x}")
        if i // ERASE != (i + totlen - 1) // ERASE:
            errs.append(f"node at {i:#x} ({totlen} bytes) crosses an erase block")
        if typ == T_INODE:
            if crc(img[i:i + 0x3C]) != struct.unpack_from("<I", img, i + 0x40)[0]:
                errs.append(f"inode node CRC bad at {i:#x}")
            csize = struct.unpack_from("<I", img, i + 0x30)[0]
            if crc(img[i + 0x44:i + 0x44 + csize]) != struct.unpack_from("<I", img, i + 0x3C)[0]:
                errs.append(f"inode data CRC bad at {i:#x}")
            if img[i + 0x38] not in COMPR_OK:
                errs.append(f"compression type {img[i + 0x38]} at {i:#x} (U-Boot reads none/zero/zlib)")
        elif typ == T_DIRENT:
            if crc(img[i:i + 0x20]) != struct.unpack_from("<I", img, i + 0x20)[0]:
                errs.append(f"dirent node CRC bad at {i:#x}")
        elif typ not in (T_CLEAN, T_PAD):
            errs.append(f"unexpected node type {typ:#x} at {i:#x}")
        out.append((i, typ, totlen, img[i + 0x38] if typ == T_INODE else None))
        i += (totlen + 3) & ~3
    return out, errs


def check(image: Path, uimage: Path, expect_files=None) -> list:
    errs = []
    img = image.read_bytes()
    if len(img) != PART_SIZE:
        errs.append(f"image is {len(img)} bytes, the partition {PART_SIZE}")
    ns, e = nodes(img)
    errs += e
    starts = {o for o, t, _, _ in ns if t == T_CLEAN}
    missing = [b for b in range(0, len(img), ERASE) if b not in starts]
    if missing:
        errs.append(f"{len(missing)} erase blocks without a cleanmarker (first {missing[0]:#x})")
    used = max((o + tl for o, t, tl, _ in ns if t != T_CLEAN), default=0)
    comp = {}
    for _, t, _, c in ns:
        if t == T_INODE:
            comp[COMPR_OK.get(c, c)] = comp.get(COMPR_OK.get(c, c), 0) + 1
    print(f"{image.name}: {len(img)} bytes, {len(ns)} nodes, data up to {used:#x} "
          f"({used * 100 // len(img)}%), cleanmarkers {len(starts)}/{len(img) // ERASE}, "
          f"data nodes by compression {comp}")
    want = uimage.read_bytes()
    modes: dict = {}
    files, skipped = jffs2_files(img, modes)
    if skipped:
        errs.append(f"files with compression U-Boot/Linux setups may not read: {skipped}")
    if "/system/pxd" not in files:
        errs.append("/system/pxd missing: the unit would start no pxd")
    elif modes["/system/pxd"] & 0o111 != 0o111:
        errs.append(f"/system/pxd isn't executable (mode {modes['/system/pxd'] & 0o7777:o})")
    else:
        print(f"reader: /system/pxd {len(files['/system/pxd'])} bytes, mode {modes['/system/pxd'] & 0o7777:o}")
    if files.get("/uImage") != want:
        errs.append(f"/uImage differs ({len(files.get('/uImage', b''))} vs {len(want)} bytes)")
    else:
        print(f"reader: /uImage byte-identical ({len(want)} bytes); files: {len(files)}")
    if not files.get("/PXD-ROOT"):
        errs.append("/PXD-ROOT missing or empty")
    if expect_files is not None:
        have = {k: v for k, v in files.items() if k.startswith(("/stock-config/", "/data/", "/system/"))}
        for k in sorted(set(have) | set(expect_files)):
            if have.get(k) != expect_files.get(k):
                errs.append(f"{k}: differs from what was staged" if k in have and k in expect_files
                            else f"{k}: {'missing' if k in expect_files else 'unexpected'}")
        if have == expect_files:
            print(f"reader: /system, /stock-config and /data byte-identical to what was staged ({len(have)} files)")
        else:
            print(f"reader: /stock-config holds the stock /config's {len(have)} files, identical")
    r = subprocess.run([str(REPO / "tools/uboot-jffs2/check.sh"), str(image), "uImage", str(uimage)],
                       capture_output=True, text=True)
    for line in r.stdout.splitlines():
        if line.startswith("SORT_FRAGMENTS"):
            print("U-Boot 1.3.0-rc2 reader:", line)
    if r.returncode != 0:
        errs.append("U-Boot's reader doesn't load /uImage byte-identical")
        print(r.stdout[-3000:], r.stderr[-2000:])
    return errs


def build(a) -> list:
    """The root image: the uImage, PXD-ROOT, and either the stock /config from a stock root dump (first install,
    empty /data) or --keep DIR: DIR/data and DIR/stock-config copied off an installed unit (a rebuild that keeps
    its users, settings, certificate, energy and history). Modes are kept (the secrets are 0600)."""
    uimage, out = Path(a.uimage), Path(a.out)
    sd = Path(a.system)
    pxd = sd / "pxd"
    if not pxd.is_file() or pxd.read_bytes()[:4] != b"\x7fELF" or pxd.read_bytes()[18] != 40:
        return [f"{pxd} isn't an ARM ELF binary"]
    if not (sd / "www" / "index.html").is_file():
        return [f"{sd}/www has no index.html"]
    system = {str(f.relative_to(sd)): f for f in sorted(sd.rglob("*")) if f.is_file()}
    print(f"system: pxd md5 {hashlib.md5(pxd.read_bytes()).hexdigest()[:8]}, {len(system)} files")
    data: dict[str, Path] = {}
    if a.keep:
        keep = Path(a.keep)
        sc_dir, data_dir = keep / "stock-config", keep / "data"
        if not data_dir.is_dir() or not (data_dir / "secrets.json").is_file():
            return [f"{data_dir} has no secrets.json: not a copy of an installed unit's /flash/data"]
        stock = {"/config/" + str(f.relative_to(sc_dir)): f.read_bytes() for f in sorted(sc_dir.rglob("*")) if f.is_file()}
        data = {str(f.relative_to(data_dir)): f for f in sorted(data_dir.rglob("*")) if f.is_file()}
        source = f"stock-config and data kept from an installed unit ({len(stock)} + {len(data)} files)"
        print(f"kept: {len(stock)} stock-config files, {len(data)} data files")
    else:
        if not a.stock_dump:
            return ["give --stock-dump (first install) or --keep (rebuild)"]
        dump = Path(a.stock_dump)
        if len(dump.read_bytes()) != PART_SIZE:
            return [f"{dump} isn't a whole root partition ({PART_SIZE} bytes)"]
        allf, skipped = jffs2_files(dump.read_bytes())
        stock = {k: v for k, v in allf.items() if k.startswith("/config/")}
        for p in skipped:
            print(f"warning: {p}: compression we don't read, left out")
        for need in ("/config/!config", "/config/!system"):
            if not stock.get(need):
                return [f"the dump has no {need}"]
            if reader_file(dump, need) != stock[need]:
                return [f"{need}: jffs2reader and our reader disagree"]
        print(f"stock /config: {len(stock)} files; !config and !system agree with jffs2reader")
        source = f"stock-config from root dump md5 {hashlib.md5(dump.read_bytes()).hexdigest()}"
    with tempfile.TemporaryDirectory(dir=out.parent) as d:
        root = Path(d) / "root"
        root.mkdir()
        shutil.copyfile(uimage, root / "uImage")
        os.chmod(root / "uImage", 0o644)
        sc = root / "stock-config"
        sc.mkdir(mode=0o700)
        for path, blob in stock.items():
            dst = sc / path[len("/config/"):]
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            dst.write_bytes(blob)
            os.chmod(dst, 0o600)
        os.chmod(sc, 0o700)
        (root / "system").mkdir(mode=0o755)
        for rel, src in system.items():
            dst = root / "system" / rel
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o755)
            shutil.copyfile(src, dst)
            os.chmod(dst, 0o755 if rel == "pxd" else 0o644)
        (root / "data").mkdir(mode=0o700)
        for rel, src in data.items():
            dst = root / "data" / rel
            dst.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
            shutil.copyfile(src, dst)
            os.chmod(dst, src.stat().st_mode & 0o777)
        (root / "PXD-ROOT").write_text(
            "pxd root filesystem (NeoPDU). rcS mounts /flash read-write only when this file exists.\n"
            f"built {time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())}\n"
            f"uImage md5 {hashlib.md5(uimage.read_bytes()).hexdigest()}\n"
            f"system pxd md5 {hashlib.md5(pxd.read_bytes()).hexdigest()}\n"
            f"{source}\n")
        run([MKFS, "-r", root, "-o", out, "-e", hex(ERASE), f"--pad={PART_SIZE:#x}", "-l", "-U", "-x", "rtime"])
    os.chmod(out, 0o600)
    print(f"wrote {out}: md5 {hashlib.md5(out.read_bytes()).hexdigest()}")
    expect = {"/stock-config/" + k[len("/config/"):]: v for k, v in stock.items()}
    expect.update({"/data/" + rel: src.read_bytes() for rel, src in data.items()})
    expect.update({"/system/" + rel: src.read_bytes() for rel, src in system.items()})
    return check(out, uimage, expect)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("--uimage", required=True)
    b.add_argument("--system", required=True, help="DIR with pxd, www/ and build ($PX_KERNEL_OUT/system)")
    b.add_argument("--stock-dump", help="first install: the stock root partition dump")
    b.add_argument("--keep", help="rebuild: DIR with data/ and stock-config/ copied off the installed unit")
    b.add_argument("--out", required=True)
    c = sub.add_parser("check")
    c.add_argument("image")
    c.add_argument("uimage")
    a = ap.parse_args()
    errs = build(a) if a.cmd == "build" else check(Path(a.image), Path(a.uimage))
    for e in errs[:20]:
        print("ERROR", e)
    print("OK" if not errs else f"{len(errs)} problems")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main())
