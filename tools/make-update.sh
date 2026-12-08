#!/bin/sh
# A NeoPDU update file (.npu) for Settings › Firmware: pxd cross-built for the PDU (stripped, as the system
# image has it) and the web UI (the files the image has), checked as the PDU will check them (src/update.rs).
#
#   tools/make-update.sh [--sign KEYFILE | --unsigned] [--no-build] [--system]
#
# A program update (pxd and the web UI): builds first (rust/xbuild.sh eabi -p pxd, then the web UI) unless
# --no-build, and writes build/updates/neopdu-<version>-<commit>[-modified].npu (update format 1, which NeoPDU
# before 0.2.0 takes too).
# --system: a system update, the kernel too (format 2, NeoPDU 0.2.0 and later), from the kernel step's results
# (./build.sh kernel): build/neopdu-<version>-<commit>.uImage and build/system (pxd, the web UI and the kernel's
# build stamp, as the system image has them). Writes build/updates/neopdu-<version>-<commit>-system.npu.
# Signed with KEYFILE, or PX_SIGNING_KEY (environment, or local.env at the top of this tree, as hw/kernel/build.sh
# reads it), when one is given: a signed update installs without a confirmation on a PDU whose pxd trusts the
# key's public half (rust/pxd/update-keys.pub, or PXD_UPDATE_KEYS; `pxd --update-keygen FILE` makes a key).
set -eu
repo=$(cd "$(dirname "$0")/.." && pwd)
env_file=${PX_LOCAL_ENV-$repo/local.env}
if [ -n "$env_file" ] && [ -f "$env_file" ]; then . "$env_file"; fi
sign=${PX_SIGNING_KEY:-}
if [ -n "$sign" ] && [ ! -f "$sign" ]; then echo "PX_SIGNING_KEY: no file $sign" >&2; exit 2; fi
build=1
system=0
while [ $# -gt 0 ]; do
    case $1 in
    --sign) sign=$2; shift 2 ;;
    --unsigned) sign=""; shift ;;
    --no-build) build=0; shift ;;
    --system) system=1; shift ;;
    *) echo "usage: $0 [--sign KEYFILE | --unsigned] [--no-build] [--system]" >&2; exit 2 ;;
    esac
done
cross=${PX_BR_HOST:-${PX_BUILD:-$(cd "$repo/.." && pwd)/px-build}/out/host}/bin/arm-buildroot-linux-uclibcgnueabi-
tgt=$repo/rust/target/armv4-unknown-linux-uclibceabi/pdu
if [ "$system" = 1 ]; then
    v=$(sed -n 's/^version = "\(.*\)"/\1/p' "$repo/rust/pxd/Cargo.toml" | head -1)
    c=$(cd "$repo" && git rev-parse --short=10 HEAD)
    img=$repo/build/neopdu-$v-$c.uImage
    sys=$repo/build/system
    if [ ! -f "$img" ] || [ ! -x "$sys/pxd" ] || [ ! -f "$sys/build" ]; then
        echo "no kernel image and system for $c (build/neopdu-$v-$c.uImage, build/system): run ./build.sh kernel" >&2
        exit 1
    fi
    case $(cat "$sys/build") in
        *" ${c%???}"*) ;;
        *) echo "build/system is from another commit ($(cat "$sys/build")): run ./build.sh kernel" >&2; exit 1 ;;
    esac
    (cd "$repo/rust" && cargo build -q -p pxd)
    mkdir -p "$repo/build/updates"
    exec "$repo/rust/target/debug/pxd" --make-update --pxd "$sys/pxd" --www "$sys/www" \
        --uimage "$img" --kernel-build "$sys/build" --out "$repo/build/updates" ${sign:+--sign "$sign"}
fi
if [ "$build" = 1 ]; then
    (cd "$repo/rust" && ./xbuild.sh eabi -p pxd)
    (cd "$repo/web" && npm run build >/dev/null)
fi
# The host's pxd makes the file.
(cd "$repo/rust" && cargo build -q -p pxd)
mkdir -p "$repo/build/updates"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
"${cross}strip" -o "$tmp/pxd" "$tgt/pxd"
"$repo/rust/target/debug/pxd" --make-update --pxd "$tmp/pxd" --www "$repo/web/dist" \
    --out "$repo/build/updates" ${sign:+--sign "$sign"}
