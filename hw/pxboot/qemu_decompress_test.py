#!/usr/bin/env python3
"""QEMU end-to-end test: px-boot hands over to each real kernel, which decompresses correctly from where
px-boot starts it. Run with `python3 -I hw/pxboot/qemu_decompress_test.py`.

  stock: the production px-boot /uImage, nothing staged -> vendor zImage at 0x00801040 -> kernel entry 0x8000
  trial: + a request carrying our zImage-dtb at 0x01101000 -> kernel entry 0x8000, r2 = the appended DTB
  install: the installed system's /uImage (px-boot + our kernel in the stock kernel's place), nothing staged
           -> our zImage at 0x00801040 with U-Boot's ATAGs in r2 -> kernel entry 0x8000, r2 = our DTB

At the kernel entry the decompressed image must equal the real `Image` byte for byte. Both decompressors
print through the KIRA UART and busy-wait on its status register, which versatilepb doesn't have, so gdb
makes their output routine return at once (stock `putc` at zImage+0xab8, ours `putstr` at zImage+0x8fc,
from the decompressor's symbols). The watchdog is pointed at RAM, as in qemu_test.py.
"""
import os
import subprocess
import sys
import tempfile
import random
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "hw/pxboot"))
import qemu_test as qt  # noqa: E402

BUILD = Path(os.environ.get("PX_BUILD") or REPO.parent / "px-build")   # the Buildroot work tree
KOUT = BUILD / "out-kernel"
STOCK_IMAGE = qt.STOCK_DIR / "kernel.Image"
TRIAL_PAYLOAD = KOUT / "zImage-dtb"
TRIAL_IMAGE = KOUT / "arch/arm/boot/Image"
TRIAL_DTB = KOUT / "kira100-px.dtb"
STOCK_PUTC = qt.STOCK_ENTRY + 0xab8
TRIAL_PUTSTR = qt.PAYLOAD + 0x8fc   # the gathered payload starts at DEST = PAYLOAD
KENTRY = 0x8000
INSTALL = BUILD / "out-kernel-install"
INSTALL_PUTSTR = qt.STOCK_ENTRY + 0x8fc   # our decompressor, now where the stock zImage would be


def main() -> int:
    sel = qt.build_selector(tempfile.mkdtemp())
    atags = qt.uboot_atags()

    print("stock: px-boot -> vendor zImage -> decompressed vendor kernel")
    stock = STOCK_IMAGE.read_bytes()
    r = qt.run_case(qt.ram_image(sel, {qt.ATAGS: atags}), breaks=(KENTRY,), timeout=300,
                    extra_gdb=(f"break *{STOCK_PUTC:#x}", "commands", "silent", "set $pc = $lr", "continue", "end"),
                    dumps_extra=(("image", (KENTRY, len(stock))),))
    qt.check("stopped at the kernel entry 0x8000", r.get("pc") == KENTRY, str(r)[:300])
    # The vendor decompressor hard-codes the machine number (`ldr r7, =0x2f6` at zImage+0x58), whatever U-Boot
    # passes; px-boot hands r1 through unchanged (qemu_test.py case 1 checks that at the zImage entry).
    qt.check("r0 = 0, r1 = vendor machine 0x2f6, r2 = U-Boot's ATAGs",
             (r.get("r0"), r.get("r1"), r.get("r2")) == (0, 0x2f6, qt.ATAGS), str(r)[:120])
    qt.check(f"decompressed image == vendor kernel.Image ({len(stock)} bytes)", r.get("image") == stock)

    if not TRIAL_PAYLOAD.exists():
        print(f"trial: skipped (no trial kernel in {KOUT}; the lab builds one with hw/kernel/build.sh image)")
    else:
        print("trial: tagged pages scattered over 1-8 MB -> px-boot gathers -> our zImage-dtb -> decompressed 6.18 kernel")
        payload = TRIAL_PAYLOAD.read_bytes()
        image = TRIAL_IMAGE.read_bytes()
        dtb = TRIAL_DTB.read_bytes()
        rnd = random.Random(3)
        n = (len(payload) + qt.PAGE_DATA - 1) // qt.PAGE_DATA
        addrs = qt.scattered(rnd, n, lo=0x00100000, hi=0x00800000)
        blobs = {qt.ATAGS: atags, qt.REQ: qt.gather_request(payload, addrs, 0xC0FFEE, wd=600)}
        blobs.update(qt.pages_for(payload, 0xC0FFEE, addrs))
        ram = qt.ram_image(sel, blobs)
        r = qt.run_case(ram, breaks=(KENTRY,), timeout=300,
                        extra_gdb=(f"break *{TRIAL_PUTSTR:#x}", "commands", "silent", "set $pc = $lr", "continue", "end"),
                        dumps_extra=(("image", (KENTRY, len(image))),))
        qt.check("stopped at the kernel entry 0x8000", r.get("pc") == KENTRY, str(r)[:300])
        qt.check("r0 = 0, r1 = machine id", (r.get("r0"), r.get("r1")) == (0, qt.MACHID))
        r2 = r.get("r2", 0)
        if 0 < r2 < qt.RAM - 0x2000:
            d = qt.run_case(ram, breaks=(KENTRY,), timeout=300,
                            extra_gdb=(f"break *{TRIAL_PUTSTR:#x}", "commands", "silent", "set $pc = $lr", "continue", "end"),
                            dumps_extra=(("dtb", (r2, len(dtb))),))
            qt.check("r2 points at our device tree", d.get("dtb", b"")[:4] == b"\xd0\x0d\xfe\xed" and d["dtb"] == dtb, hex(r2))
        else:
            qt.check("r2 points at our device tree", False, hex(r2))
        qt.check(f"decompressed image == our arch/arm/boot/Image ({len(image)} bytes)", r.get("image") == image)

    print("install: px-boot, nothing staged -> our zImage-dtb at 0x00801040 -> decompressed install kernel")
    with tempfile.TemporaryDirectory() as d:
        out = Path(d) / "uImage"
        subprocess.run([sys.executable, "-I", str(REPO / "tools/pxboot_build.py"), "build-pxd",
                        str(INSTALL / "zImage-dtb"), str(out), "--defsym", f"WDT_BASE={qt.WDT:#x}"],
                       check=True, stdout=subprocess.DEVNULL)
        sel_pxd = out.read_bytes()[64:]
    image = (INSTALL / "arch/arm/boot/Image").read_bytes()
    dtb = (INSTALL / "kira100-px-install.dtb").read_bytes()
    brk = (f"break *{INSTALL_PUTSTR:#x}", "commands", "silent", "set $pc = $lr", "continue", "end")
    ram = qt.ram_image(sel_pxd, {qt.ATAGS: atags})
    r = qt.run_case(ram, breaks=(KENTRY,), timeout=300, extra_gdb=brk,
                    dumps_extra=(("image", (KENTRY, len(image))),))
    qt.check("stopped at the kernel entry 0x8000", r.get("pc") == KENTRY, str(r)[:300])
    qt.check("r0 = 0, r1 = U-Boot's machine id", (r.get("r0"), r.get("r1")) == (0, qt.MACHID), str(r)[:120])
    r2 = r.get("r2", 0)
    if 0 < r2 < qt.RAM - 0x2000:
        d = qt.run_case(ram, breaks=(KENTRY,), timeout=300, extra_gdb=brk, dumps_extra=(("dtb", (r2, len(dtb))),))
        qt.check("r2 points at our install device tree (not the ATAGs)", d.get("dtb") == dtb, hex(r2))
    else:
        qt.check("r2 points at our install device tree (not the ATAGs)", False, hex(r2))
    qt.check(f"decompressed image == our install Image ({len(image)} bytes)", r.get("image") == image)

    print()
    print("ALL PASSED" if not qt.failures else f"{len(qt.failures)} FAILED: {', '.join(qt.failures)}")
    return 1 if qt.failures else 0


if __name__ == "__main__":
    sys.exit(main())
