#!/usr/bin/env python3
"""Wrap a kernel (zImage + appended DTB) in a legacy U-Boot uImage, as U-Boot 1.3.0's `bootm` expects.

  python3 -I tools/mkuimage.py --load 0x00800000 --name neopdu IN OUT

Header (64 bytes, big-endian): magic 0x27051956, header CRC32, time, data size, load address, entry point,
data CRC32, OS (5 = Linux), arch (2 = ARM), type (2 = kernel), compression (0 = none), 32-byte name.
Same format as the stock /uImage (load = entry = 0x8000 there). The entry point is the load address: a
zImage starts executing at its first byte and relocates/decompresses itself.
"""
import argparse
import struct
import sys
import time
import zlib

MAGIC = 0x27051956


def make(data: bytes, load: int, name: str, stamp: int) -> bytes:
    nm = name.encode("ascii")[:31].ljust(32, b"\0")
    dcrc = zlib.crc32(data)
    hdr = struct.pack(">IIIIIIIBBBB", MAGIC, 0, stamp, len(data), load, load, dcrc, 5, 2, 2, 0) + nm
    hcrc = zlib.crc32(hdr)
    return hdr[:4] + struct.pack(">I", hcrc) + hdr[8:] + data


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--load", default="0x00800000", help="load address = entry point (default 0x00800000)")
    ap.add_argument("--name", default="Linux")
    ap.add_argument("--time", type=int, default=None, help="timestamp (default: now)")
    ap.add_argument("inp")
    ap.add_argument("out")
    a = ap.parse_args()
    data = open(a.inp, "rb").read()
    out = make(data, int(a.load, 0), a.name, int(time.time()) if a.time is None else a.time)
    open(a.out, "wb").write(out)
    print(f"{a.out}: {len(out)} bytes, load/entry {int(a.load, 0):#010x}, name {a.name!r}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
