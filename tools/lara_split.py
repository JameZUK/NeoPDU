#!/usr/bin/env python3
"""Parse and split a Raritan/Peppercon "LARA" firmware image (Dominion PX 1.x *-WUB.bin).

Layout, as observed in PX-1.5.13-11595-WUB.bin (Raritan's file; download it from Raritan):

  0x000  16 bytes   MD5 of everything from offset 16 to end of file
  0x010  240 bytes  "LARA firmware " + header-version byte, then fields (version, min version, build, tag,
                    vendor, product, hardware id ...)
  0x100  partitions, each:
           +0x00 "LARA partition " (15 bytes) + header-version byte
           +0x10 u32be index (within its type)
           +0x14 u32be file offset of the NEXT partition header (= end of this partition's data)
           +0x18 u32be type
           +0x1c .. +0x3f zero
           +0x40 data

Run with `python3 -I tools/lara_split.py IMAGE OUTDIR`. Reads only; writes partition files into OUTDIR.
"""
import hashlib
import json
import struct
import sys
from pathlib import Path

FW_MAGIC = b"LARA firmware "
PART_MAGIC = b"LARA partition "


def cstr(b: bytes) -> str:
    return b.split(b"\0", 1)[0].decode("ascii", "replace")


def parse(data: bytes) -> dict:
    md5_stored = data[:16].hex()
    md5_calc = hashlib.md5(data[16:]).hexdigest()
    h = data[16:256]
    if not h.startswith(FW_MAGIC):
        raise SystemExit("no LARA firmware header at offset 16")
    hdr = {
        "md5_stored": md5_stored,
        "md5_calculated": md5_calc,
        "md5_ok": md5_stored == md5_calc,
        "header_version": h[14],
        "version": cstr(h[15:21]),
        "min_version": cstr(h[21:27]),
        "build": struct.unpack(">I", h[27:31])[0],
        "tag": cstr(h[31:0x5f]),
        "vendor": cstr(h[0x5f:0x6f]),
        "product": cstr(h[0x6f:0x7f]),
        "hardware_id": hex(h[0x7f]),
        "raw_header_hex": h.hex(),
    }
    parts = []
    off = 256
    while off < len(data):
        p = data[off:off + 0x40]
        if not p.startswith(PART_MAGIC):
            raise SystemExit(f"no partition header at {off:#x}")
        idx, nxt, typ = struct.unpack(">III", p[0x10:0x1c])
        start, end = off + 0x40, nxt
        body = data[start:end]
        parts.append({
            "header_offset": off,
            "data_offset": start,
            "size": end - start,
            "type": typ,
            "index": idx,
            "header_version": p[15],
            "tail_nonzero": p[0x1c:0x40].strip(b"\0").hex(),
            "md5": hashlib.md5(body).hexdigest(),
            "first16": body[:16].hex(),
        })
        if nxt <= off:
            raise SystemExit(f"partition at {off:#x} points backwards to {nxt:#x}")
        off = nxt
    if off != len(data):
        raise SystemExit(f"partitions end at {off:#x}, file is {len(data):#x}")
    return {"header": hdr, "partitions": parts}


def main() -> None:
    img, outdir = Path(sys.argv[1]), Path(sys.argv[2])
    data = img.read_bytes()
    info = parse(data)
    outdir.mkdir(parents=True, exist_ok=True)
    for p in info["partitions"]:
        name = f"part{p['header_offset']:08x}_type{p['type']}_idx{p['index']}.bin"
        p["file"] = name
        (outdir / name).write_bytes(data[p["data_offset"]:p["data_offset"] + p["size"]])
    (outdir / "layout.json").write_text(json.dumps(info, indent=2) + "\n")
    print(json.dumps(info, indent=2))


if __name__ == "__main__":
    main()
