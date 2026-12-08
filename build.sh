#!/bin/sh
# Build NeoPDU from source: the toolchains, the kernel, pxd and the web interface, and what a PDU takes from them.
#
#   ./build.sh            every step, in order (a step whose work is already done is quick)
#   ./build.sh STEP ...   some of them: buildroot mtd linux rust pxd web kernel installer update
#
# Results, in build/:
#   neopdu-<version>-<commit>.uImage          the kernel image (/uImage on the PDU: px-boot, then Linux and its init)
#   system/                                   pxd and the web interface, as the system image has them (/system)
#   neopdu-installer-<version>-<commit>.bin   the installer, for the stock web interface's Update Firmware page
#   updates/neopdu-<version>-<commit>-system.npu   a system update for Settings > Firmware (the kernel, pxd and
#                                             the web interface; NeoPDU 0.2.0 and later)
#   updates/neopdu-<version>-<commit>.npu     a program update (pxd and the web interface; any NeoPDU)
#
# Needs Linux, with (Debian/Ubuntu names) build-essential bc bison flex cpio rsync unzip wget curl file perl
# python3 git zlib1g-dev uuid-dev, rustup (https://rustup.rs, in ~/.cargo) and Node.js 20 or later with npm. About
# 6 GB of disk; the first run takes about an hour, most of it Buildroot's GCC.
#
# Everything that isn't source goes to PX_BUILD (default: px-build beside this repository): Buildroot and its
# output, the Linux source, the patched Rust toolchain, the kernel's build. Downloads, each checked: Buildroot and
# Linux (SHA-256 pinned below), what Buildroot fetches (by its own hashes), mtd-utils (Buildroot's hash) and a Rust
# nightly (rustup). BR2_DL_DIR shares a Buildroot download directory between trees.
#
# Your own options (local.env at the top, or the environment): hw/kernel/build.sh (SSH keys, network settings) and
# tools/make-update.sh (PX_SIGNING_KEY, your update key; without one the update is unsigned).
set -eu
repo=$(cd "$(dirname "$0")" && pwd)
cd "$repo"
B=${PX_BUILD:-$(cd .. && pwd)/px-build}
export PX_BUILD="$B"
TC=${PX_RUST_TOOLCHAIN:-px-armv4}
export PX_RUST_TOOLCHAIN="$TC"

BR_VER=2021.11
BR_SHA256=9b3c372076b5d3de4a1ffb6693a8b94723144fe2d894398bf42d5ddbc73d9911     # buildroot.org's signed .sign
LINUX_VER=6.18.67
LINUX_SHA256=5101aecb9198c8153f6915b5f5186333b8e5f01b7f19ae465f39c14dc3a0a54c  # kernel.org's signed sha256sums.asc
MTD_VER=2.1.3
MTD_SHA256=11305a5daf6fc6ed85120695c8593290b577effb039adbfa63d35b4418ff5630    # Buildroot's package/mtd/mtd.hash
RUST_NIGHTLY=nightly-2026-12-06
RUST_VERSION="rustc 1.102.0-nightly (522d96a57 2026-12-05)"
KOUT=$B/out-kernel-install
RUSTUP=$HOME/.cargo/bin/rustup
RUSTC=$HOME/.cargo/bin/rustc

say() { printf '\n=== %s\n' "$*"; }
die() { echo "build.sh: $*" >&2; exit 1; }

# fetch URL SHA256 FILE: downloaded once, checked every time.
fetch() {
    if [ ! -f "$3" ]; then
        mkdir -p "$(dirname "$3")"
        curl -fL --retry 3 -o "$3.part" "$1" || die "can't download $1"
        mv "$3.part" "$3"
    fi
    echo "$2  $3" | sha256sum -c --status || die "$3: wrong SHA-256 (delete it to download it again)"
}

need() {
    miss=
    for c in make gcc g++ patch perl rsync cpio unzip bc bison flex wget curl file python3 git sha256sum npm; do
        command -v "$c" >/dev/null || miss="$miss $c"
    done
    [ -x "$RUSTUP" ] || miss="$miss rustup(~/.cargo/bin)"
    [ -z "$miss" ] || die "missing:$miss"
}

step_buildroot() {
    say "Buildroot $BR_VER: the C cross-toolchain, BusyBox, Dropbear, dtc"
    fetch "https://buildroot.org/downloads/buildroot-$BR_VER.tar.gz" "$BR_SHA256" "$B/buildroot-$BR_VER.tar.gz"
    [ -f "$B/buildroot-$BR_VER/Makefile" ] || tar -xzf "$B/buildroot-$BR_VER.tar.gz" -C "$B"
    # Our changes to Buildroot itself (hw/buildroot/tree-patches: newer package versions), applied once.
    for p in "$repo"/hw/buildroot/tree-patches/*.patch; do
        [ -e "$p" ] || continue
        (cd "$B/buildroot-$BR_VER" && patch -p1 -R --dry-run -s -f < "$p" >/dev/null 2>&1) && continue
        (cd "$B/buildroot-$BR_VER" && patch -p1 -s -f < "$p") || die "$(basename "$p") doesn't apply to Buildroot $BR_VER"
        echo "applied to Buildroot: $(basename "$p")"
    done
    mkdir -p "$B/out"
    sed "s#@REPO@#$repo#g" hw/buildroot/defconfig > "$B/out/neopdu_defconfig"
    if ! cmp -s "$B/out/neopdu_defconfig" "$B/out/.neopdu_defconfig.applied"; then
        make -C "$B/buildroot-$BR_VER" O="$B/out" BR2_DEFCONFIG="$B/out/neopdu_defconfig" defconfig
        cp "$B/out/neopdu_defconfig" "$B/out/.neopdu_defconfig.applied"
    fi
    # Buildroot 2021.11's older host packages don't build under a C23/C++20 default (GCC 15 and later).
    brmake() {
        HOST_CFLAGS="-O2 -std=gnu17" HOST_CXXFLAGS="-O2 -std=gnu++14" CFLAGS_FOR_BUILD="-O2 -std=gnu11" \
            make -C "$B/buildroot-$BR_VER" O="$B/out" "$@"
    }
    # Buildroot applies package patches (hw/buildroot/patches) only when it unpacks a package. When ours change, a
    # tree built before rebuilds uClibc-ng, and BusyBox and Dropbear, which link it statically (the Rust binaries
    # are relinked by the pxd step).
    ph=$(cat "$repo"/hw/buildroot/patches/*/*.patch "$repo"/hw/buildroot/tree-patches/*.patch 2>/dev/null | sha256sum | cut -c1-16)
    if [ "$(cat "$B/out/.neopdu_patches" 2>/dev/null)" != "$ph" ] && ls -d "$B"/out/build/uclibc-* >/dev/null 2>&1; then
        echo "our Buildroot patches changed: rebuilding uClibc-ng, BusyBox and Dropbear"
        brmake uclibc-dirclean busybox-dirclean dropbear-dirclean
    fi
    brmake toolchain busybox dropbear host-dtc
    echo "$ph" > "$B/out/.neopdu_patches"
}

step_mtd() {
    # Buildroot's host-mtd needs its host CMake, which newer compilers can't build: mtd-utils directly instead,
    # only what the JFFS2 tools need.
    say "mtd-utils $MTD_VER: mkfs.jffs2 for this computer"
    dl=${BR2_DL_DIR:-$B/buildroot-$BR_VER/dl}
    t=$dl/mtd/mtd-utils-$MTD_VER.tar.bz2
    fetch "https://infraroot.at/pub/mtd/mtd-utils-$MTD_VER.tar.bz2" "$MTD_SHA256" "$t"
    d=$B/host-mtd/mtd-utils-$MTD_VER
    if [ ! -x "$d/mkfs.jffs2" ] || [ ! -x "$d/jffs2reader" ]; then
        mkdir -p "$B/host-mtd"
        [ -f "$d/configure" ] || tar -xjf "$t" -C "$B/host-mtd"
        (cd "$d" && ./configure --without-lzo --without-zstd --without-xattr --without-ubifs --without-tests \
            --disable-tests > "$B/host-mtd/configure.log" && make -j"$(nproc)" mkfs.jffs2 jffs2reader > "$B/host-mtd/make.log") ||
            die "mtd-utils didn't build: $B/host-mtd/*.log"
    fi
}

step_linux() {
    say "Linux $LINUX_VER source (hw/kernel/build.sh applies our patches)"
    t=$B/linux-src/linux-$LINUX_VER.tar.xz
    fetch "https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-$LINUX_VER.tar.xz" "$LINUX_SHA256" "$t"
    [ -f "$B/linux-src/linux-$LINUX_VER/Makefile" ] || tar -xJf "$t" -C "$B/linux-src"
}

step_rust() {
    # Rust has no ARMv4 target, and its runtime library returns with `bx lr` in a few hand-written functions,
    # which ARMv4 doesn't have: a copy of the nightly with rust/patches/ applied, linked as its own toolchain.
    say "Rust $RUST_NIGHTLY for ARMv4, as the rustup toolchain $TC"
    f=lib/rustlib/src/rust/library/compiler-builtins/compiler-builtins/src/arm.rs
    p=$repo/rust/patches/compiler-builtins-armv4-no-bx.patch
    if [ "$("$RUSTC" +"$TC" -V 2>/dev/null)" = "$RUST_VERSION" ]; then
        lib=$("$RUSTC" +"$TC" --print sysroot)/lib/rustlib/src/rust/library
        if (cd "$lib" && patch -p1 -R --dry-run -s < "$p" > /dev/null 2>&1); then echo "$TC: ready"; return; fi
    fi
    src=
    for t in "$RUST_NIGHTLY" nightly; do
        if [ "$("$RUSTC" +"$t" -V 2>/dev/null)" = "$RUST_VERSION" ]; then src=$t; break; fi
    done
    if [ -z "$src" ]; then
        "$RUSTUP" toolchain install "$RUST_NIGHTLY" --profile minimal --component rust-src
        src=$RUST_NIGHTLY
    fi
    from=$("$RUSTC" +"$src" --print sysroot)
    [ -f "$from/$f" ] || "$RUSTUP" component add rust-src --toolchain "$src"
    to=$B/rust-$TC
    rm -rf "$to"
    cp -al "$from" "$to"                       # hard links: the nightly itself is never changed
    cp --remove-destination "$from/$f" "$to/$f"
    (cd "$to/lib/rustlib/src/rust/library" && patch -p1 < "$p")
    "$RUSTUP" toolchain link "$TC" "$to"
}

step_pxd() {
    say "pxd, px-kexec, px-watchdog and px-console for the PDU"
    # Cargo doesn't track the C library it links statically: a binary older than uClibc-ng's libc.a is relinked.
    libc=$B/out/host/arm-buildroot-linux-uclibcgnueabi/sysroot/usr/lib/libc.a
    for p in pxd px-kexec px-watchdog px-console; do
        bin=rust/target/armv4-unknown-linux-uclibceabi/pdu/$p
        if [ -f "$bin" ] && [ "$libc" -nt "$bin" ]; then
            echo "$p: older than libc.a, relinking"
            (cd rust && "$HOME/.cargo/bin/cargo" +"${PX_RUST_TOOLCHAIN:-px-armv4}" clean -q -p "$p" --profile pdu -Z json-target-spec \
                --target targets/armv4-unknown-linux-uclibceabi.json)
        fi
    done
    (cd rust && ./xbuild.sh eabi -p pxd -p px-kexec -p px-watchdog -p px-console)
}

step_web() {
    say "the web interface"
    (cd web && { [ -d node_modules ] || npm ci; } && npm run build)
}

step_kernel() {
    say "the kernel, its init, and the system image's pxd and web interface"
    [ -f "$KOUT/.config" ] || PX_KERNEL_OUT=$KOUT hw/kernel/build.sh config
    PX_KERNEL_OUT=$KOUT hw/kernel/build.sh install
    v=$(sed -n 's/^version = "\(.*\)"/\1/p' rust/pxd/Cargo.toml | head -1)-$(git rev-parse --short=10 HEAD)
    mkdir -p build
    python3 -I tools/pxboot_build.py build-pxd "$KOUT/zImage-dtb" "build/neopdu-$v.uImage"
    python3 -I tools/pxboot_build.py check-pxd "build/neopdu-$v.uImage"
    rm -rf build/system
    cp -R "$KOUT/system" build/system
}

step_installer() {
    say "the installer (for the stock web interface's Update Firmware page)"
    v=$(sed -n 's/^version = "\(.*\)"/\1/p' rust/pxd/Cargo.toml | head -1)
    c=$(git rev-parse --short=10 HEAD)
    [ -f "build/neopdu-$v-$c.uImage" ] && [ -x build/system/pxd ] || die "no kernel image for $c: run the kernel step first"
    SOURCE_DATE_EPOCH=$(git log -1 --format=%ct HEAD) python3 -I tools/lara_build.py installer \
        --uimage "build/neopdu-$v-$c.uImage" --system build/system --tag "NeoPDU $v ($c)" \
        --out "build/neopdu-installer-$v-$c.bin"
}

step_update() {
    say "the update files: the system update (kernel, pxd and the web interface) and the program update"
    tools/make-update.sh --no-build --system
    tools/make-update.sh --no-build
}

need
mkdir -p "$B"
steps=${*:-buildroot mtd linux rust pxd web kernel installer update}
for s in $steps; do
    case $s in
    buildroot | mtd | linux | rust | pxd | web | kernel | installer | update) "step_$s" ;;
    *) die "no step $s (buildroot mtd linux rust pxd web kernel installer update)" ;;
    esac
done
say "done: $steps"
ls -l build/*.uImage build/neopdu-installer-*.bin build/updates/*.npu 2>/dev/null || true
