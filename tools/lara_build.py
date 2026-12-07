#!/usr/bin/env python3
"""Build and check Raritan/Peppercon "LARA" firmware images for the Dominion PX (stock web updater format).

Run with `python3 -I`. Reads vendor files as data only; never executes or extracts anything from them.

  selftest IMAGE PARTSDIR
      Rebuild IMAGE from PARTSDIR/layout.json (made by lara_split.py) and require a byte-identical result.
  check IMAGE [--device-version 010513] [--hw-id 0x1a]
      Apply the checks the stock updater makes (pp_firmware_erla_validate and the apply path), plus our own
      safety checks. Exit status 0 only if the image would be accepted and is safe by our rules.
  build --template IMAGE --out OUT PART [PART ...]
      PART is TYPE:INDEX:FILE. The header (version, min version, build, tag, vendor, product, HW IDs) is copied
      from the template; the MD5 is recomputed. Runs `check` on the result.
  installer --uimage UIMAGE --system DIR --tag TEXT --out OUT
      NeoPDU's installer for the stock web interface's Update Firmware page: our own header (own_header) and one
      partition, the root filesystem: ./uImage first, then ./system/ (pxd and its web interface), then ./PXD-ROOT
      last. Nothing else: no U-Boot, no relay-board firmware, nothing from a vendor image. Runs `check`.
  uboot-env show PART0
  uboot-env set PART0 OUT KEY=VALUE [KEY=VALUE ...]
      Show or change the U-Boot environment inside a type-0 (U-Boot) partition. Only the environment bytes
      change; the code is verified unchanged. Only keys in ENV_EDITABLE may be set.

The format and every rule here were reverse-engineered from the stock updater (libpp_firmware.so).
"""
import argparse
import gzip
import hashlib
import io
import json
import os
import struct
import sys
import tarfile
import zlib
from pathlib import Path

FW_MAGIC = b"LARA firmware "
PART_MAGIC = b"LARA partition "
HDR_END = 0x100
PART_HDR = 0x40

# Type 0 (U-Boot) partition: written whole to /dev/mtd1 by the updater.
UBOOT_PART_SIZE = 0x3FFF0
ENV_PRE = 0x3F7C4          # Peppercon header: CRC, "pp_env_magic_v000_...", sizes (left untouched)
ENV_CRC = 0x3F7F0          # u32le CRC32 of the next ENV_SIZE bytes
ENV_DATA = 0x3F7F4
ENV_SIZE = 0x7FC
# The updater appends these from the device's own config; our images must not carry them.
ENV_DEVICE_KEYS = {"serial#", "model", "ethaddr"}
# Keys we allow `uboot-env set` to change, and the values allowed. Anything that changes how U-Boot finds or
# starts the kernel (bootcmd, bootargs, ...) is deliberately not editable here.
ENV_EDITABLE = {"serial_debug": {"0", "1"}, "bootdelay": {"1", "2", "3", "5"}}

# Type 4 (flash directory, a gzipped tar) indexes and unpacked-size limits (libpp_firmware .data table).
FLASH_DIRS = {1: ("/", 0xC00000), 0: ("oem", 0x300000), 2: ("i18n", 0x100000)}

TYPE_NAMES = {0: "u-boot", 1: "kme", 2: "kme2", 4: "flash-dir", 5: "atmel", 8: "relay-board MCU"}


def cstr(b: bytes) -> str:
    return b.split(b"\0", 1)[0].decode("ascii", "replace")


def parse(data: bytes) -> dict:
    if data[0x10:0x1E] != FW_MAGIC:
        raise ValueError("no 'LARA firmware ' magic at 0x10")
    hdr = {
        "md5_ok": hashlib.md5(data[16:]).digest() == data[:16],
        "header_version": data[0x1E],
        "version": cstr(data[0x1F:0x25]),
        "min_version": cstr(data[0x25:0x2B]),
        "build": struct.unpack_from(">I", data, 0x2B)[0],
        "tag": cstr(data[0x2F:0x6F]),
        "vendor": cstr(data[0x6F:0x7F]),
        "product": cstr(data[0x7F:0x8F]),
        "hw_id": data[0x8F],
    }
    parts, off = [], HDR_END
    while off < len(data):
        p = data[off:off + PART_HDR]
        if p[:15] != PART_MAGIC:
            raise ValueError(f"no 'LARA partition ' magic at {off:#x}")
        idx, nxt, typ = struct.unpack_from(">III", p, 0x10)
        if nxt <= off + PART_HDR - 1 or nxt > len(data):
            raise ValueError(f"partition at {off:#x}: bad next offset {nxt:#x}")
        parts.append({"offset": off, "header_version": p[15], "index": idx, "type": typ,
                      "data": data[off + PART_HDR:nxt]})
        off = nxt
    return {"header": hdr, "parts": parts}


# Stock 1.5.13's updater (libpp_firmware.so) copies bytes 0x00-0xb0 of an image into its header structure and reads:
# the product (must be "pdu"), the MD5, the header version (<= 3), the version (>= the unit's downgrade floor), the
# minimum version (the unit's running version must be at least this: "Current firmware too old"), and the two
# zero-terminated hardware-ID lists at 0x8f and 0x9f (the second only if it isn't empty): the unit's ID must be in one
# of them. The build number and the tag are only shown and logged. Byte 0xb0 is copied but never read; Raritan's
# images have 1 there, and so does ours, so that our header differs from the tested ones only in what's shown.
STOCK_VERSION = "010513"      # 1.5.13: the last stock firmware for these units, and the only updater we've read
PX_HW_ID = 0x1A               # Dominion PX, first generation (supportdata: hardware ID 1A)


def own_header(tag: str, version: str = STOCK_VERSION, min_version: str = STOCK_VERSION, build: int = 0) -> bytes:
    """A header written from scratch (no vendor bytes). The version must not be below the unit's (the updater
    refuses downgrades), and the minimum version keeps units on older stock firmware out: their updaters are
    unread. The tag (64 bytes) names the image."""
    def put(off: int, size: int, s: str) -> None:
        b = s.encode("ascii")
        assert len(b) < size, s
        h[off:off + len(b)] = b

    assert len(version) == 6 and version.isdigit() and len(min_version) == 6 and min_version.isdigit()
    h = bytearray(HDR_END)
    h[0x10:0x1E] = FW_MAGIC
    h[0x1E] = 3
    h[0x1F:0x25] = version.encode()          # two 6-digit fields, back to back, no terminator
    h[0x25:0x2B] = min_version.encode()
    struct.pack_into(">I", h, 0x2B, build)
    put(0x2F, 64, tag)
    put(0x6F, 16, "raritan")
    put(0x7F, 16, "pdu")
    h[0x8F] = PX_HW_ID
    h[0xB0] = 1
    return bytes(h)


def rootfs_tgz(uimage: bytes, system: Path, mtime: int) -> bytes:
    """The root filesystem tarball: ./uImage first (the stock updater has just deleted the old one), ./system/,
    and ./PXD-ROOT last (rcS mounts the flash read-write only when it's there, so it marks a complete extraction).
    Owned by root, modes kept (executables 0755, the rest 0644), fixed times: the same inputs give the same file."""
    buf = io.BytesIO()

    def entry(name: str, kind: bytes, mode: int, data: bytes = b"") -> None:
        ti = tarfile.TarInfo(name)
        ti.type, ti.mode, ti.mtime = kind, mode, mtime
        ti.uid = ti.gid = 0
        ti.uname = ti.gname = "root"
        ti.size = len(data)
        tf.addfile(ti, io.BytesIO(data) if data else None)

    with tarfile.open(fileobj=buf, mode="w:", format=tarfile.USTAR_FORMAT) as tf:
        entry("./uImage", tarfile.REGTYPE, 0o644, uimage)
        entry("./system", tarfile.DIRTYPE, 0o755)
        for f in sorted(system.rglob("*")):
            rel = "./system/" + f.relative_to(system).as_posix()
            if f.is_symlink() or not (f.is_dir() or f.is_file()):
                raise SystemExit(f"{f}: only plain files and directories go in the installer")
            if f.is_dir():
                entry(rel, tarfile.DIRTYPE, 0o755)
            else:
                entry(rel, tarfile.REGTYPE, 0o755 if f.stat().st_mode & 0o111 else 0o644, f.read_bytes())
        entry("./PXD-ROOT", tarfile.REGTYPE, 0o644, b"NeoPDU root filesystem: /etc/rcS mounts it read-write.\n")
    return gzip.compress(buf.getvalue(), compresslevel=9, mtime=0)


def assemble(header: bytes, parts: list) -> bytes:
    """header = the 0x100 bytes of a template image (MD5 is replaced). parts = [(type, index, bytes)]."""
    assert len(header) == HDR_END and header[0x10:0x1E] == FW_MAGIC
    out = bytearray(header)
    for typ, idx, body in parts:
        start = len(out)
        nxt = start + PART_HDR + len(body)
        h = bytearray(PART_HDR)
        h[:15] = PART_MAGIC
        h[15] = 3
        struct.pack_into(">III", h, 0x10, idx, nxt, typ)
        out += h + body
    out[:16] = hashlib.md5(bytes(out[16:])).digest()
    return bytes(out)


# ---------------------------------------------------------------- U-Boot environment

def env_parse(part0: bytes) -> dict:
    blob = part0[ENV_DATA:ENV_DATA + ENV_SIZE]
    crc_ok = zlib.crc32(blob) == struct.unpack_from("<I", part0, ENV_CRC)[0]
    end = blob.find(b"\0\0")
    if end < 0:
        raise ValueError("environment has no terminator")
    env = {}
    for kv in blob[:end].split(b"\0"):
        k, _, v = kv.partition(b"=")
        env[k.decode()] = v.decode("latin1")
    return {"crc_ok": crc_ok, "env": env, "fill": blob[end + 2:]}


def env_build(part0: bytes, env: dict) -> bytes:
    body = b"".join(f"{k}={v}".encode("latin1") + b"\0" for k, v in env.items()) + b"\0"
    if len(body) > ENV_SIZE:
        raise ValueError("environment too big")
    old = part0[ENV_DATA:ENV_DATA + ENV_SIZE]
    fill = old[old.find(b"\0\0") + 2:][:1] or b"\0"   # keep the original padding byte
    blob = body + fill * (ENV_SIZE - len(body))
    out = bytearray(part0)
    out[ENV_DATA:ENV_DATA + ENV_SIZE] = blob
    struct.pack_into("<I", out, ENV_CRC, zlib.crc32(blob))
    assert out[:ENV_CRC] == part0[:ENV_CRC] and out[ENV_DATA + ENV_SIZE:] == part0[ENV_DATA + ENV_SIZE:]
    return bytes(out)


# ---------------------------------------------------------------- checks

def uimage_ok(blob: bytes) -> str:
    if len(blob) < 64 or blob[:4] != b"\x27\x05\x19\x56":
        return "not a legacy uImage"
    hcrc, = struct.unpack_from(">I", blob, 4)
    size, = struct.unpack_from(">I", blob, 12)
    dcrc, = struct.unpack_from(">I", blob, 24)
    h = bytearray(blob[:64])
    h[4:8] = b"\0\0\0\0"
    if zlib.crc32(bytes(h)) != hcrc:
        return "uImage header CRC bad"
    if len(blob) < 64 + size or zlib.crc32(blob[64:64 + size]) != dcrc:
        return "uImage data CRC bad"
    return ""


def check_flash_dir(idx: int, body: bytes, errs: list, notes: list) -> None:
    name, limit = FLASH_DIRS[idx]
    try:
        raw = gzip.decompress(body)
        tf = tarfile.open(fileobj=io.BytesIO(raw), mode="r:")
        members = tf.getmembers()
    except (OSError, EOFError, tarfile.TarError, zlib.error) as e:
        errs.append(f"flash-dir {name}: not a readable .tar.gz ({e})")
        return
    unpacked = sum(m.size for m in members if m.isreg())
    notes.append(f"flash-dir {name!r}: {len(members)} entries, {unpacked} bytes unpacked "
                 f"(updater limit {limit}), tar stream {len(raw)} bytes")
    if unpacked > limit:
        errs.append(f"flash-dir {name}: {unpacked} bytes unpacked exceeds the updater's limit {limit}")
    for m in members:
        n = m.name.lstrip("./")
        if m.name.startswith("/") or ".." in Path(m.name).parts:
            errs.append(f"flash-dir {name}: unsafe member path {m.name!r}")
        if idx == 1 and n.split("/", 1)[0] in ("config", "dev", "var", "bmc", "cons", "proc", "sys", "coredumps") \
                and not m.isdir():
            notes.append(f"  member {m.name!r} lands in a directory the updater preserves")
    if idx == 1:
        # Without /uImage on the JFFS2 root, U-Boot's `fsload uImage; bootm` fails and the unit won't boot.
        names = [m.name for m in members]
        target = next((m for m in members if m.name in ("./uImage", "uImage") and m.isreg()), None)
        if target is None:
            errs.append("rootfs: no ./uImage at the top level: the unit would not boot")
            return
        why = uimage_ok(tf.extractfile(target).read())
        if why:
            errs.append(f"rootfs: ./uImage invalid: {why}")
        pos = names.index(target.name)
        notes.append(f"rootfs: ./uImage is entry {pos + 1} of {len(names)} "
                     f"({'early' if pos < 4 else 'late: the unit has no kernel file for most of the extraction'})")


def check(data: bytes, device_version: str, hw_id: int) -> tuple:
    errs, warns, notes = [], [], []
    try:
        info = parse(data)
    except ValueError as e:
        return [str(e)], warns, notes
    h = info["header"]
    notes.append(f"header: version {h['version']}, min {h['min_version']}, build {h['build']}, tag {h['tag']!r}, "
                 f"vendor {h['vendor']!r}, product {h['product']!r}, hw id {h['hw_id']:#x}")
    if not h["md5_ok"]:
        errs.append("MD5 of bytes 16..end does not match")
    if h["header_version"] > 3:
        errs.append(f"header version {h['header_version']} > 3")
    if h["product"] != "pdu":
        errs.append(f"product {h['product']!r} != 'pdu'")
    if h["vendor"] != "raritan":
        errs.append(f"vendor/OEM {h['vendor']!r} != 'raritan'")
    if h["hw_id"] != hw_id:
        warns.append(f"hardware id {h['hw_id']:#x} != {hw_id:#x} (only the first HW-ID byte is compared here)")
    if not (h["version"].isdigit() and h["min_version"].isdigit()):
        errs.append("version fields are not 6 digits")
    elif int(h["min_version"]) > int(device_version):
        errs.append(f"min version {h['min_version']} > device version {device_version}")
    if not info["parts"]:
        errs.append("no partitions")
    seen = set()
    for p in info["parts"]:
        t, i, body = p["type"], p["index"], p["data"]
        where = f"part type {t} ({TYPE_NAMES.get(t, '?')}) index {i}, {len(body)} bytes"
        notes.append(where)
        if (t, i) in seen:
            warns.append(f"{where}: duplicate")
        seen.add((t, i))
        if p["header_version"] > 3:
            errs.append(f"{where}: partition header version > 3")
        if t == 0:
            if i != 1 or len(body) != UBOOT_PART_SIZE:
                errs.append(f"{where}: U-Boot must be index 1 and exactly {UBOOT_PART_SIZE:#x} bytes")
                continue
            e = env_parse(body)
            if not e["crc_ok"]:
                errs.append(f"{where}: environment CRC bad (the updater refuses to flash it)")
            extra = ENV_DEVICE_KEYS & e["env"].keys()
            if extra:
                errs.append(f"{where}: environment carries device keys {sorted(extra)}")
            warns.append(f"{where}: REWRITES U-BOOT (erase + write of /dev/mtd1). A power cut then bricks the unit. "
                         f"serial_debug={e['env'].get('serial_debug')!r} bootdelay={e['env'].get('bootdelay')!r}")
        elif t == 4:
            if i not in FLASH_DIRS:
                errs.append(f"{where}: no such flash dir index")
            else:
                check_flash_dir(i, body, errs, notes)
        elif t == 8:
            if not 1 <= i <= 4:
                warns.append(f"{where}: unknown relay index (stock logs and ignores it)")
            errs.append(f"{where}: REFLASHES THE RELAY-BOARD MCUs. Our images must never carry type 8.")
        elif t in (1, 2):
            errs.append(f"{where}: keyboard/mouse partition, rejected on a PDU")
        else:
            errs.append(f"{where}: unknown type (stock ignores it; we refuse it)")
    return errs, warns, notes


# ---------------------------------------------------------------- commands

def cmd_selftest(a) -> int:
    img = Path(a.image).read_bytes()
    layout = json.loads((Path(a.partsdir) / "layout.json").read_text())
    header = bytes(16) + bytes.fromhex(layout["header"]["raw_header_hex"])
    parts = [(p["type"], p["index"], (Path(a.partsdir) / p["file"]).read_bytes()) for p in layout["partitions"]]
    out = assemble(header, parts)
    same = out == img
    print(f"rebuilt {len(out)} bytes, md5 {hashlib.md5(out).hexdigest()}: {'IDENTICAL' if same else 'DIFFERENT'}")
    return 0 if same else 1


def report(data: bytes, a) -> int:
    errs, warns, notes = check(data, a.device_version, int(a.hw_id, 0))
    for n in notes:
        print("  " + n)
    for w in warns:
        print("WARN  " + w)
    for e in errs:
        print("ERROR " + e)
    print(f"{'REJECT' if errs else 'OK'}: md5 {hashlib.md5(data).hexdigest()}, {len(data)} bytes")
    return 1 if errs else 0


def cmd_check(a) -> int:
    return report(Path(a.image).read_bytes(), a)


def cmd_build(a) -> int:
    header = Path(a.template).read_bytes()[:HDR_END]
    parts = []
    for spec in a.parts:
        t, i, f = spec.split(":", 2)
        parts.append((int(t), int(i), Path(f).read_bytes()))
    out = assemble(header, parts)
    rc = report(out, a)
    if rc:
        print("not written")
        return rc
    Path(a.out).write_bytes(out)
    print(f"wrote {a.out}")
    return 0


def cmd_installer(a) -> int:
    uimage = Path(a.uimage).read_bytes()
    why = uimage_ok(uimage)
    if why:
        print(f"{a.uimage}: {why}")
        return 1
    system = Path(a.system)
    if not (system / "pxd").is_file() or not (system / "www" / "index.html").is_file():
        print(f"{system}: no pxd or www/index.html (hw/kernel/build.sh install makes it)")
        return 1
    mtime = int(os.environ.get("SOURCE_DATE_EPOCH") or max(int(f.stat().st_mtime) for f in system.rglob("*")))
    out = assemble(own_header(a.tag), [(4, 1, rootfs_tgz(uimage, system, mtime))])
    rc = report(out, a)
    if rc:
        print("not written")
        return rc
    Path(a.out).write_bytes(out)
    print(f"wrote {a.out}")
    return 0


def cmd_env(a) -> int:
    part0 = Path(a.part).read_bytes()
    if len(part0) != UBOOT_PART_SIZE:
        print(f"not a U-Boot partition ({len(part0)} bytes)")
        return 1
    e = env_parse(part0)
    if a.op == "show":
        print(f"crc {'ok' if e['crc_ok'] else 'BAD'}")
        for k, v in e["env"].items():
            print(f"  {k}={v}")
        return 0
    if not e["crc_ok"]:
        print("input environment CRC is bad; refusing")
        return 1
    env = dict(e["env"])
    for kv in a.kv:
        k, _, v = kv.partition("=")
        if k not in ENV_EDITABLE or v not in ENV_EDITABLE[k]:
            print(f"refusing {k}={v}: editable keys are {ENV_EDITABLE}")
            return 1
        env[k] = v
    out = env_build(part0, env)
    changed = [i for i in range(len(out)) if out[i] != part0[i]]
    assert all(ENV_CRC <= i < ENV_DATA + ENV_SIZE for i in changed)
    Path(a.out).write_bytes(out)
    print(f"wrote {a.out}: {len(changed)} bytes changed, all inside the environment "
          f"({ENV_CRC:#x}..{ENV_DATA + ENV_SIZE:#x}); code identical")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("selftest")
    s.add_argument("image")
    s.add_argument("partsdir")
    s.set_defaults(fn=cmd_selftest)
    for name, fn in (("check", cmd_check), ("build", cmd_build)):
        s = sub.add_parser(name)
        s.add_argument("--device-version", default="010513")
        s.add_argument("--hw-id", default="0x1a")
        if name == "check":
            s.add_argument("image")
        else:
            s.add_argument("--template", required=True)
            s.add_argument("--out", required=True)
            s.add_argument("parts", nargs="+")
        s.set_defaults(fn=fn)
    s = sub.add_parser("installer")
    s.add_argument("--device-version", default=STOCK_VERSION)
    s.add_argument("--hw-id", default=hex(PX_HW_ID))
    s.add_argument("--uimage", required=True)
    s.add_argument("--system", required=True)
    s.add_argument("--tag", required=True)
    s.add_argument("--out", required=True)
    s.set_defaults(fn=cmd_installer)
    s = sub.add_parser("uboot-env")
    s.add_argument("op", choices=["show", "set"])
    s.add_argument("part")
    s.add_argument("out", nargs="?")
    s.add_argument("kv", nargs="*")
    s.set_defaults(fn=cmd_env)
    a = ap.parse_args()
    if a.cmd == "uboot-env" and a.op == "set" and (not a.out or not a.kv):
        ap.error("uboot-env set PART OUT KEY=VALUE ...")
    return a.fn(a)


if __name__ == "__main__":
    sys.exit(main())
