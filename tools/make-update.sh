#!/bin/sh
# A NeoPDU update file (.npu) for Settings › Firmware: pxd cross-built for the PDU (stripped, as the system
# image has it) and the web UI (the files the image has), checked as the PDU will check them (src/update.rs).
#
#   tools/make-update.sh [--sign KEYFILE | --unsigned] [--no-build]
#
# Builds first (rust/xbuild.sh eabi -p pxd, then the web UI) unless --no-build, and writes
# build/updates/neopdu-<version>-<commit>[-modified].npu. Signed with KEYFILE, or PX_SIGNING_KEY (environment, or
# local.env at the top of this tree, as hw/kernel/build.sh reads it), when one is given: a signed update installs without a confirmation on a PDU whose pxd trusts the
# key's public half (rust/pxd/update-keys.pub, or PXD_UPDATE_KEYS; `pxd --update-keygen FILE` makes a key). It updates pxd and the web UI only: the kernel and the system image are installed over SSH.
set -eu
repo=$(cd "$(dirname "$0")/.." && pwd)
env_file=${PX_LOCAL_ENV-$repo/local.env}
if [ -n "$env_file" ] && [ -f "$env_file" ]; then . "$env_file"; fi
sign=${PX_SIGNING_KEY:-}
if [ -n "$sign" ] && [ ! -f "$sign" ]; then echo "PX_SIGNING_KEY: no file $sign" >&2; exit 2; fi
build=1
while [ $# -gt 0 ]; do
    case $1 in
    --sign) sign=$2; shift 2 ;;
    --unsigned) sign=""; shift ;;
    --no-build) build=0; shift ;;
    *) echo "usage: $0 [--sign KEYFILE | --unsigned] [--no-build]" >&2; exit 2 ;;
    esac
done
cross=${PX_BR_HOST:-${PX_BUILD:-$(cd "$repo/.." && pwd)/px-build}/out/host}/bin/arm-buildroot-linux-uclibcgnueabi-
tgt=$repo/rust/target/armv4-unknown-linux-uclibceabi/pdu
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
