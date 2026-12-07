#!/usr/bin/env python3
"""QEMU tests for px-boot v3 (hw/pxboot/pxboot.S). Run with `python3 -I hw/pxboot/qemu_test.py`.

Each case builds a 32 MB RAM image (the selector at 0x00800000 as U-Boot's bootm leaves it, an ATAG list at
0x100 like U-Boot's, and whatever request, tagged pages and marker the case needs), starts qemu-system-arm
(versatilepb: RAM at 0, an ARMv5 core that runs ARMv4 code) paused with a gdb stub, loads the image at 0,
sets r0/r1/r2 as U-Boot does, runs to one of the two exits (stock zImage at 0x00801040 or the assembled trial
payload at 0x01101000), and checks registers and memory.

The selector is assembled with WDT_BASE pointed at RAM (0x01f00000) so the watchdog writes can be read back;
everything else is the production code and layout.
"""
import os
import random
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
# Raritan's firmware 1.5.13, unpacked by tools/lara_split.py (Raritan's file: download it from Raritan, it isn't
# in this repository): PX_STOCK_DIR, by default firmware/1.5.13-11595/unpacked here.
STOCK_DIR = Path(os.environ.get("PX_STOCK_DIR") or REPO / "firmware/1.5.13-11595/unpacked")
STOCK = STOCK_DIR / "rootfs/uImage"
LOAD, STOCK_ENTRY = 0x00800000, 0x00801040
REQ, PAYLOAD, WIN, WIN_END = 0x01100000, 0x01101000, 0x01600000, 0x01700000
WDT = 0x01f00000
ATAGS = 0x100
RAM = 0x02000000
MACHID = 0x0000_0a5c
REQ_MAGIC, USED, MRK, PAGE_MAGIC = 0x47545850, 0x44455355, 0x474C5850, 0x47505850
PAGE_DATA = 4080
CORE, MEM, CMDLINE = 0x54410001, 0x54410002, 0x54410009

failures = []


def check(name, cond, detail=""):
    print(f"  {'ok  ' if cond else 'FAIL'} {name}{(': ' + detail) if detail and not cond else ''}")
    if not cond:
        failures.append(name)


def u32s(*w):
    return struct.pack(f"<{len(w)}I", *w)


def uboot_atags(mem_size=0x2000000, mem_start=0, cmdline=b"console=ttyS0,115200 root=/dev/mtdblock0"):
    """CORE, MEM, CMDLINE, NONE: what U-Boot 1.3's do_bootm_linux builds."""
    cl = cmdline + b"\0"
    cl += b"\0" * (-len(cl) % 4)
    return (u32s(5, CORE, 1, 4096, 0xff) + u32s(4, MEM, mem_size, mem_start)
            + u32s(2 + len(cl) // 4, CMDLINE) + cl + u32s(0, 0))


def parse_atags(b):
    out, i = [], 0
    while i + 8 <= len(b):
        size, tag = struct.unpack_from("<II", b, i)
        if size == 0:
            out.append(("NONE",))
            break
        body = b[i + 8:i + size * 4]
        if tag == MEM:
            out.append(("MEM",) + struct.unpack_from("<II", body))   # (size, start)
        elif tag == CORE:
            out.append(("CORE",))
        elif tag == CMDLINE:
            out.append(("CMDLINE", body.split(b"\0")[0]))
        else:
            out.append((hex(tag),))
        i += size * 4
    return out


def pages_for(payload, session, addrs):
    """Tagged pages {addr: 4096 bytes} for payload, page i at addrs[i]."""
    n = (len(payload) + PAGE_DATA - 1) // PAGE_DATA
    assert len(addrs) >= n
    out = {}
    for i in range(n):
        chunk = payload[i * PAGE_DATA:(i + 1) * PAGE_DATA]
        out[addrs[i]] = u32s(PAGE_MAGIC, session, i, 0) + chunk + b"\0" * (PAGE_DATA - len(chunk))
    return out


def gather_request(payload, addrs, session, wd=120, crc=None, pages=None, magic=REQ_MAGIC, inv=None):
    n = (len(payload) + PAGE_DATA - 1) // PAGE_DATA if pages is None else pages
    crc = zlib.crc32(payload) if crc is None else crc
    inv = (~magic) & 0xffffffff if inv is None else inv
    return u32s(magic, inv, len(payload), crc, wd, session, n, 0) + u32s(*addrs[:max(n, 0)][:1016])


def scattered(rnd, n, lo=0x00100000, hi=0x00800000):
    """n distinct page addresses in [lo, hi), shuffled (the stock tool's pages are anywhere)."""
    return rnd.sample(range(lo, hi, 0x1000), n)


def marker(protect, event=1):
    return u32s(MRK, (~MRK) & 0xffffffff, protect, event, 0, 0, 0, 0, 3, 0)


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def ram_image(selector_data, blobs):
    ram = bytearray(RAM)
    ram[LOAD:LOAD + len(selector_data)] = selector_data
    for addr, data in blobs.items():
        ram[addr:addr + len(data)] = data
    return ram


def run_case(ram, r2=ATAGS, timeout=120, breaks=(STOCK_ENTRY, PAYLOAD), extra_gdb=(), dumps_extra=()):
    """ram: 32 MB image loaded at 0. Returns dict: pc, r0, r1, r2 and memory dumps."""
    with tempfile.TemporaryDirectory() as d:
        img = os.path.join(d, "ram.bin")
        Path(img).write_bytes(ram)
        port = free_port()
        args = ["qemu-system-arm", "-M", "versatilepb", "-cpu", "arm926", "-m", "64M",
                "-nographic", "-monitor", "none", "-serial", "none", "-S", "-gdb", f"tcp:127.0.0.1:{port}",
                "-device", f"loader,file={img},addr=0,force-raw=on"]
        q = subprocess.Popen(args, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        try:
            spans = {"req": (REQ, 64), "mrk": (WIN, 64), "wdt": (WDT, 16), "atags": (ATAGS, 512)}
            spans.update(dict(dumps_extra))
            dumps = {k: os.path.join(d, k + ".bin") for k in spans}
            g = os.path.join(d, "cmds.gdb")
            lines = ["set pagination off", "set confirm off", f"target remote 127.0.0.1:{port}",
                     "set $r0 = 0", f"set $r1 = {MACHID:#x}", f"set $r2 = {r2:#x}", f"set $pc = {LOAD:#x}"]
            lines += list(extra_gdb)
            lines += [f"hbreak *{b:#x}" for b in breaks]
            lines += ["continue", 'printf "RESULT pc=%#x r0=%#x r1=%#x r2=%#x\\n", $pc, $r0, $r1, $r2']
            lines += [f"dump binary memory {dumps[k]} {a:#x} {a + n:#x}" for k, (a, n) in spans.items()]
            lines += ["kill", "quit"]
            Path(g).write_text("\n".join(lines) + "\n")
            for _ in range(50):
                try:
                    socket.create_connection(("127.0.0.1", port), 0.2).close()
                    break
                except OSError:
                    time.sleep(0.1)
            out = subprocess.run(["gdb", "-nx", "-batch", "-x", g], capture_output=True, text=True,
                                 timeout=timeout).stdout
            line = next((l for l in out.splitlines() if l.startswith("RESULT")), None)
            if line is None:
                return {"error": out[-2000:]}
            res = {k: int(v, 16) for k, v in (kv.split("=") for kv in line.split()[1:])}
            for k, f in dumps.items():
                res[k] = Path(f).read_bytes()
            return res
        finally:
            q.kill()
            q.wait()


def build_selector(tmp):
    img = os.path.join(tmp, "pxboot-test.uImage")
    subprocess.run([sys.executable, "-I", str(REPO / "tools/pxboot_build.py"), "build", str(STOCK), img,
                    "--defsym", f"WDT_BASE={WDT:#x}"], check=True, stdout=subprocess.DEVNULL)
    return Path(img).read_bytes()[64:]


def main() -> int:
    sel = build_selector(tempfile.mkdtemp())
    rnd = random.Random(1)
    payload = bytes(rnd.getrandbits(8) for _ in range(300_000))
    n = (len(payload) + PAGE_DATA - 1) // PAGE_DATA
    atags = uboot_atags()
    session = 0x5EED1234
    addrs = scattered(rnd, n + 8)
    pages = pages_for(payload, session, addrs)
    dest_dump = (("dest", (PAYLOAD, len(payload))),)

    def ram(extra=None, with_pages=True):
        b = {ATAGS: atags}
        if with_pages:
            b.update(pages)
        b.update(extra or {})
        return ram_image(sel, b)

    def m10(r):
        return struct.unpack_from("<10I", r["mrk"])

    def wdt_load(r):
        return struct.unpack_from("<I", r["wdt"], 4)[0]

    def expect_split(r, name):
        tags = parse_atags(r["atags"])
        mems = [t[1:] for t in tags if t[0] == "MEM"]
        check(f"{name}: memory banks exclude only the log window 0x01600000..0x01700000",
              mems == [(WIN, 0), (RAM - WIN_END, WIN_END)], str(mems))
        check(f"{name}: cmdline kept", ("CMDLINE", b"console=ttyS0,115200 root=/dev/mtdblock0") in tags, str(tags))
        check(f"{name}: list ends with NONE", tags[-1] == ("NONE",))

    print("1. nothing staged: plain stock boot")
    r = run_case(ram(with_pages=False))
    check("exit at stock zImage", r.get("pc") == STOCK_ENTRY, str(r)[:200])
    check("r0/r1/r2 as U-Boot passed", (r.get("r0"), r.get("r1"), r.get("r2")) == (0, MACHID, ATAGS))
    check("ATAG list untouched", r.get("atags", b"")[:len(atags)] == atags)
    check("no watchdog writes", r.get("wdt") == bytes(16))
    check("marker area untouched", r.get("mrk") == bytes(64))

    print(f"2. valid gather request ({n} pages scattered over 1-8 MB, shuffled)")
    r = run_case(ram({REQ: gather_request(payload, addrs, session)}), dumps_extra=dest_dump)
    check("exit at the assembled payload", r.get("pc") == PAYLOAD, str(r)[:200])
    check("r0/r1/r2 as U-Boot passed", (r.get("r0"), r.get("r1"), r.get("r2")) == (0, MACHID, ATAGS))
    check("payload assembled byte-exact", r.get("dest") == payload)
    check("request consumed", struct.unpack_from("<II", r["req"]) == (USED, 0))
    m = m10(r)
    check("marker: trial started, protect 2, v3", m[:4] == (MRK, (~MRK) & 0xffffffff, 2, 1) and m[8] == 3, str(m))
    check("marker: length, CRCs, watchdog s", m[4:8] == (len(payload), zlib.crc32(payload), zlib.crc32(payload), 120))
    check("watchdog: LOAD = 120 << 15, RESTART, CR = 0x13", wdt_load(r) == 120 << 15
          and struct.unpack_from("<I", r["wdt"], 8)[0] == 0x5ab9 and r["wdt"][12] == 0x13)
    check("ATAG list untouched on the trial path", r["atags"][:len(atags)] == atags)

    print("3. after the trial (consumed request, marker from case 2): stock, log window protected")
    r2 = run_case(ram({REQ: r["req"], WIN: r["mrk"]}))
    check("exit at stock zImage", r2.get("pc") == STOCK_ENTRY, str(r2)[:200])
    expect_split(r2, "after-trial boot")
    check("marker: protect 2 -> 1, rewrite recorded", m10(r2)[2] == 1 and m10(r2)[9] == 1)
    check("watchdog armed 600 s as a safety net", wdt_load(r2) == 600 << 15)

    print("4. bad CRC")
    r = run_case(ram({REQ: gather_request(payload, addrs, session, crc=0x12345678)}))
    m = m10(r)
    check("stock, rejected (CRC), computed CRC recorded", r.get("pc") == STOCK_ENTRY and m[3] == 3
          and m[6] == zlib.crc32(payload), str(m))
    check("request consumed", struct.unpack_from("<II", r["req"]) == (USED, 0))
    expect_split(r, "bad CRC")
    check("marker: protect 1 -> 0", m[2] == 0)

    print("5. bad lengths and page counts")
    for name, req, ev in (
            ("length 0", u32s(REQ_MAGIC, (~REQ_MAGIC) & 0xffffffff, 0, 0, 120, session, 1, 0) + u32s(addrs[0]), 2),
            ("length too big", u32s(REQ_MAGIC, (~REQ_MAGIC) & 0xffffffff, 0x004ff001, 0, 120, session, 1, 0), 2),
            ("pages off by one", gather_request(payload, addrs, session, pages=n + 1), 4),
            ("pages too many", u32s(REQ_MAGIC, (~REQ_MAGIC) & 0xffffffff, 1016 * 4080, 0, 120, session, 1017, 0), 4)):
        r = run_case(ram({REQ: req}))
        check(f"{name}: stock, event {ev}", r.get("pc") == STOCK_ENTRY and m10(r)[3] == ev, str(m10(r)) if "mrk" in r else str(r)[:200])

    print("6. bad pages: stock, event 5, failing index recorded")
    k = n // 2
    def with_page(addr_list, page_overrides=None):
        pg = pages_for(payload, session, addr_list)
        pg.update(page_overrides or {})
        b = {ATAGS: atags, REQ: gather_request(payload, addr_list, session)}
        b.update(pg)
        return ram_image(sel, b)
    bad = {
        "session mismatch": with_page(addrs, {addrs[k]: u32s(PAGE_MAGIC, session + 1, k, 0) + pages[addrs[k]][16:]}),
        "index mismatch": with_page(addrs, {addrs[k]: u32s(PAGE_MAGIC, session, k + 1, 0) + pages[addrs[k]][16:]}),
        "magic wrong": with_page(addrs, {addrs[k]: u32s(0, session, k, 0) + pages[addrs[k]][16:]}),
    }
    for nm, a in (("misaligned", addrs[k] + 4), ("beyond RAM (UART)", 0x98200000), ("the request page", REQ),
                  ("inside the destination", PAYLOAD + 0x2000)):
        al = list(addrs)
        al[k] = a
        bad[nm] = with_page(addrs) if a >= RAM else None
        req = gather_request(payload, al, session)
        b = {ATAGS: atags, REQ: req}
        b.update(pages_for(payload, session, addrs))
        bad[nm] = ram_image(sel, b)
    for nm, image in bad.items():
        r = run_case(image)
        m = m10(r) if "mrk" in r else ()
        check(f"{nm}: stock, event 5, index {k}", r.get("pc") == STOCK_ENTRY and m[3] == 5 and m[6] == k, str(m))

    print("7. watchdog seconds clamped")
    small = payload[:5000]
    sp = pages_for(small, session, addrs)
    for wd, want in ((0, 600), (5, 60), (99999, 1800)):
        b = {ATAGS: atags, REQ: gather_request(small, addrs, session, wd=wd)}
        b.update(sp)
        r = run_case(ram_image(sel, b))
        check(f"wd {wd} -> {want} s", r.get("pc") == PAYLOAD and wdt_load(r) == want << 15, hex(wdt_load(r)) if "wdt" in r else str(r)[:200])

    print("8. things that must not trigger anything")
    for name, extra in (("marker protect 0", {WIN: marker(0)}), ("marker protect 7 (stale)", {WIN: marker(7)}),
                        ("marker bad inverse", {WIN: u32s(MRK, 0, 2, 1)}),
                        ("garbage at REQ and WIN", {REQ: bytes(rnd.getrandbits(8) for _ in range(4096)),
                                                    WIN: bytes(rnd.getrandbits(8) for _ in range(64))}),
                        ("old v2 request (PXTR)", {REQ: u32s(0x52545850, (~0x52545850) & 0xffffffff, 10, 0, 120)}),
                        ("request with a bad inverse", {REQ: gather_request(payload, addrs, session, inv=0)})):
        r = run_case(ram(extra))
        check(f"{name}: plain stock, ATAGs untouched, no watchdog",
              r.get("pc") == STOCK_ENTRY and r["atags"][:len(atags)] == atags and r["wdt"] == bytes(16), str(r.get("pc")))

    print("9. ATAG lists px-boot must leave alone (marker protect 1)")
    cases = {
        "no ATAG_CORE": u32s(4, MEM, 0x2000000, 0) + u32s(0, 0),
        "malformed MEM size": u32s(5, CORE, 1, 4096, 0xff) + u32s(3, MEM, 0x2000000) + u32s(0, 0),
        "tag size 1": u32s(5, CORE, 1, 4096, 0xff) + u32s(1, MEM) + u32s(0, 0),
        "no terminator in 32 tags": u32s(5, CORE, 1, 4096, 0xff) + u32s(2, 0x54410005) * 40,
    }
    for name, tl in cases.items():
        b = {ATAGS: tl, WIN: marker(1, 0)}
        r = run_case(ram_image(sel, b))
        m = m10(r)
        check(f"{name}: list untouched, recorded as not rewritten",
              r.get("pc") == STOCK_ENTRY and r["atags"][:len(tl)] == tl and m[9] == 0, str(m))
    for name, reg in (("r2 = 0", 0), ("r2 misaligned", 0x102), ("r2 too high", 0x8000)):
        r = run_case(ram({WIN: marker(1, 0)}, with_pages=False), r2=reg)
        check(f"{name}: stock, not rewritten", r.get("pc") == STOCK_ENTRY and r.get("r2") == reg and m10(r)[9] == 0)

    print("10. ATAG lists px-boot rewrites (marker protect 1)")
    r = run_case(ram_image(sel, {ATAGS: uboot_atags(mem_size=0x1000000), WIN: marker(1, 0)}))
    check("16 MB bank (no overlap): unchanged", [t[1:] for t in parse_atags(r["atags"]) if t[0] == "MEM"] == [(0x1000000, 0)])
    two = (u32s(5, CORE, 1, 4096, 0xff) + u32s(4, MEM, 0x1000000, 0) + u32s(4, MEM, 0x1000000, 0x1000000) + u32s(0, 0))
    r = run_case(ram_image(sel, {ATAGS: two, WIN: marker(1, 0)}))
    check("two 16 MB banks: second split around the window",
          [t[1:] for t in parse_atags(r["atags"]) if t[0] == "MEM"]
          == [(0x1000000, 0), (0x600000, 0x1000000), (0x900000, 0x1700000)], str(parse_atags(r["atags"])))
    r = run_case(ram({WIN: marker(1, 0)}, with_pages=False))
    expect_split(r, "U-Boot list")

    print()
    print(f"{'ALL PASSED' if not failures else str(len(failures)) + ' FAILED: ' + ', '.join(failures)}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
