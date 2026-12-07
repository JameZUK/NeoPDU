#!/usr/bin/env python3
"""Build and check the px-boot selector /uImage (the design: hw/pxboot/pxboot.S). Run with `python3 -I`.

  build  STOCK_UIMAGE OUT [--defsym NAME=VALUE ...]
      Assemble hw/pxboot/pxboot.S, then OUT = uImage(load = entry = 0x00800000) of
      [px-boot, zero-padded to 0x1000][STOCK_UIMAGE, unchanged]. STOCK_UIMAGE must be the vendor's
      (md5 STOCK_MD5) unless --any-stock is given. --defsym is for tests only (e.g. WDT_BASE=0x01f00000).
  check  IMAGE
      Verify a selector /uImage: outer header and CRCs, px-boot table, and that the embedded stock uImage
      is intact. Prints the dd command that restores it (the rollback).
  extract-stock IMAGE OUT
      Write the embedded stock uImage to OUT: the stock kernel, byte for byte.
  build-pxd ZIMAGE_DTB OUT [--name NAME] [--defsym NAME=VALUE ...]
      The installed pxd system's /uImage: px-boot, then our kernel (zImage with its
      device tree appended) wrapped as a uImage in the stock kernel's place. px-boot's normal path jumps to
      0x1040 with U-Boot's registers; our decompressor uses the appended device tree and ignores the ATAGs.
  check-pxd IMAGE
      Verify such an image: headers, CRCs, px-boot table, zImage magic and the appended device tree.
"""
import argparse
import hashlib
import os
import struct
import subprocess
import sys
import tempfile
import zlib
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SRC = REPO / "hw" / "pxboot" / "pxboot.S"
# The Buildroot work tree: PX_BUILD, by default px-build beside this repository.
CROSS = Path(os.environ.get("PX_BUILD") or REPO.parent / "px-build") / "out/host/bin/arm-buildroot-linux-uclibcgnueabi-"
STOCK_MD5 = "02f96804ec792e92198958b4681d9950"   # vendor 1.5.13 /uImage (Linux 2.6.23.1)
LOAD = 0x00800000
STOCK_AT = 0x1000                                 # stock uImage offset inside the outer uImage's data
HDR = 64
TABLE_MAGIC = 0x54425850                          # "PXBT"
NAME = "px-boot+stock 01.05.13"

sys.path.insert(0, str(REPO / "tools"))
import mkuimage  # noqa: E402  (our legacy uImage writer)


def uimage_parse(b: bytes) -> dict:
    if len(b) < HDR:
        raise ValueError("too short for a uImage")
    magic, hcrc, ts, size, load, ep, dcrc, os_, arch, typ, comp = struct.unpack_from(">IIIIIIIBBBB", b, 0)
    if magic != 0x27051956:
        raise ValueError("not a uImage")
    h = bytearray(b[:HDR])
    h[4:8] = b"\0\0\0\0"
    if zlib.crc32(bytes(h)) != hcrc:
        raise ValueError("uImage header CRC bad")
    if len(b) < HDR + size or zlib.crc32(b[HDR:HDR + size]) != dcrc:
        raise ValueError("uImage data CRC bad")
    name = b[32:64].split(b"\0")[0].decode("latin1")
    return {"size": size, "load": load, "ep": ep, "os": os_, "arch": arch, "type": typ, "comp": comp,
            "name": name, "data": b[HDR:HDR + size], "tail": b[HDR + size:]}


def assemble(defsyms: list) -> bytes:
    with tempfile.TemporaryDirectory() as d:
        o, elf, bin_ = (os.path.join(d, n) for n in ("pxboot.o", "pxboot.elf", "pxboot.bin"))
        cmd = [f"{CROSS}gcc", "-c", "-x", "assembler-with-cpp", "-march=armv4", "-marm",
               "-Wa,--fatal-warnings", "-o", o, str(SRC)]
        cmd += [f"-D{s}" for s in defsyms]
        subprocess.run(cmd, check=True)
        subprocess.run([f"{CROSS}ld", "-Ttext=0", "-e", "_start", "-o", elf, o], check=True)
        subprocess.run([f"{CROSS}objcopy", "-O", "binary", elf, bin_], check=True)
        return Path(bin_).read_bytes()


def table(code: bytes) -> dict:
    words = struct.unpack_from("<9I", code, 4)
    keys = ["magic", "version", "stock_off", "wdt_base", "req", "payload_off", "payload_max", "win", "win_size"]
    return dict(zip(keys, words))


def compose(code: bytes, stock: bytes) -> bytes:
    if len(code) > STOCK_AT:
        raise ValueError(f"px-boot is {len(code)} bytes, more than {STOCK_AT:#x}")
    t = table(code)
    if t["magic"] != TABLE_MAGIC or t["stock_off"] != STOCK_AT + HDR:
        raise ValueError(f"px-boot table unexpected: {t}")
    return code + b"\0" * (STOCK_AT - len(code)) + stock


def check(img: bytes) -> list:
    """Returns a list of problems (empty = good). Prints what it verified."""
    errs = []
    outer = uimage_parse(img)
    print(f"outer uImage: {outer['name']!r}, {outer['size']} bytes, load {outer['load']:#x} entry {outer['ep']:#x}")
    if (outer["load"], outer["ep"]) != (LOAD, LOAD):
        errs.append("load/entry is not 0x00800000")
    if (outer["os"], outer["arch"], outer["type"], outer["comp"]) != (5, 2, 2, 0):
        errs.append("not a Linux/ARM/kernel/uncompressed uImage")
    data = outer["data"]
    t = table(data)
    print("px-boot table:", {k: hex(v) for k, v in t.items()})
    if t["magic"] != TABLE_MAGIC:
        errs.append("px-boot table magic missing")
    stock = data[STOCK_AT:]
    try:
        s = uimage_parse(stock)
        if s["tail"]:
            errs.append(f"{len(s['tail'])} bytes after the embedded stock uImage")
        md5 = hashlib.md5(stock).hexdigest()
        print(f"embedded stock uImage: {s['name']!r}, {len(stock)} bytes, md5 {md5}"
              f" ({'vendor' if md5 == STOCK_MD5 else 'NOT the vendor 1.5.13 kernel'})")
        if md5 != STOCK_MD5:
            errs.append("embedded stock uImage is not the vendor's")
    except ValueError as e:
        errs.append(f"embedded stock uImage: {e}")
    skip = HDR + STOCK_AT
    print(f"rollback on the unit: dd if=/uImage of=/uImage.new bs={skip} skip=1  (then md5 = {STOCK_MD5})")
    return errs


ZIMAGE_MAGIC = 0x016F2818
FDT_MAGIC = b"\xd0\x0d\xfe\xed"


def check_pxd(img: bytes) -> list:
    """Problems with an installed-system /uImage (empty = good). Prints what it verified."""
    errs = []
    outer = uimage_parse(img)
    print(f"outer uImage: {outer['name']!r}, {outer['size']} bytes, load {outer['load']:#x} entry {outer['ep']:#x}")
    if (outer["load"], outer["ep"]) != (LOAD, LOAD):
        errs.append("load/entry is not 0x00800000")
    if (outer["os"], outer["arch"], outer["type"], outer["comp"]) != (5, 2, 2, 0):
        errs.append("not a Linux/ARM/kernel/uncompressed uImage")
    if outer["tail"]:
        errs.append(f"{len(outer['tail'])} bytes after the outer uImage")
    data = outer["data"]
    t = table(data)
    print("px-boot table:", {k: hex(v) for k, v in t.items()})
    if t["magic"] != TABLE_MAGIC or t["stock_off"] != STOCK_AT + HDR:
        errs.append("px-boot table unexpected")
    try:
        k = uimage_parse(data[STOCK_AT:])
        z = k["data"]
        magic, start, end = struct.unpack_from("<III", z, 0x24)
        print(f"kernel uImage: {k['name']!r}, {len(z)} bytes; zImage magic {magic:#x}, image {end - start} bytes")
        if k["tail"]:
            errs.append(f"{len(k['tail'])} bytes after the kernel uImage")
        if magic != ZIMAGE_MAGIC:
            errs.append("no zImage magic in the kernel uImage")
        elif z[end - start:end - start + 4] != FDT_MAGIC:
            errs.append("no device tree appended to the zImage")
        else:
            dtb_len = struct.unpack_from(">I", z, end - start + 4)[0]
            print(f"appended device tree: {dtb_len} bytes")
            if end - start + dtb_len != len(z):
                errs.append("zImage + device tree don't make up the whole kernel uImage")
    except ValueError as e:
        errs.append(f"kernel uImage: {e}")
    return errs


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    b = sub.add_parser("build")
    b.add_argument("stock")
    b.add_argument("out")
    b.add_argument("--defsym", action="append", default=[])
    b.add_argument("--any-stock", action="store_true")
    c = sub.add_parser("check")
    c.add_argument("image")
    e = sub.add_parser("extract-stock")
    e.add_argument("image")
    e.add_argument("out")
    bp = sub.add_parser("build-pxd")
    bp.add_argument("zimage")
    bp.add_argument("out")
    bp.add_argument("--name", default="pxd")
    bp.add_argument("--defsym", action="append", default=[])
    cp = sub.add_parser("check-pxd")
    cp.add_argument("image")
    a = ap.parse_args()

    if a.cmd == "build-pxd":
        z = Path(a.zimage).read_bytes()
        kernel = mkuimage.make(z, LOAD + STOCK_AT + HDR, a.name, 0)
        code = assemble(a.defsym)
        out = mkuimage.make(compose(code, kernel), LOAD, f"px-boot+{a.name}"[:31], 0)
        Path(a.out).write_bytes(out)
        print(f"px-boot {len(code)} bytes{' (TEST BUILD: ' + ', '.join(a.defsym) + ')' if a.defsym else ''}")
        print(f"wrote {a.out}: {len(out)} bytes, md5 {hashlib.md5(out).hexdigest()}")
        errs = check_pxd(out)
    elif a.cmd == "check-pxd":
        errs = check_pxd(Path(a.image).read_bytes())
    elif a.cmd == "build":
        stock = Path(a.stock).read_bytes()
        uimage_parse(stock)
        if hashlib.md5(stock).hexdigest() != STOCK_MD5 and not a.any_stock:
            print("stock uImage is not the vendor 1.5.13 kernel (use --any-stock for tests)")
            return 1
        code = assemble(a.defsym)
        data = compose(code, stock)
        out = mkuimage.make(data, LOAD, NAME, 0)
        Path(a.out).write_bytes(out)
        print(f"px-boot {len(code)} bytes{' (TEST BUILD: ' + ', '.join(a.defsym) + ')' if a.defsym else ''}")
        print(f"wrote {a.out}: {len(out)} bytes, md5 {hashlib.md5(out).hexdigest()}")
        errs = check(out)
    elif a.cmd == "check":
        errs = check(Path(a.image).read_bytes())
    else:
        img = Path(a.image).read_bytes()
        stock = img[HDR + STOCK_AT:]
        uimage_parse(stock)
        Path(a.out).write_bytes(stock)
        print(f"wrote {a.out}: md5 {hashlib.md5(stock).hexdigest()}")
        errs = [] if hashlib.md5(stock).hexdigest() == STOCK_MD5 else ["not the vendor kernel"]
    for x in errs:
        print("ERROR", x)
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main())
