#!/bin/sh
# Cross-build Rust for the Dominion PX (FA526, ARMv4 without Thumb). The wiki's Building from source page has the setup.
#
#   ./xbuild.sh stock -p <crate> [cargo args]   freestanding, OABI syscalls: runs on the STOCK firmware
#   ./xbuild.sh eabi  -p <crate> [cargo args]   std on uClibc-ng, static: for the REPLACEMENT firmware
#
# Needs the rustup toolchain "px-armv4" (nightly + patches/compiler-builtins-armv4-no-bx.patch); "eabi" also
# needs the Buildroot toolchain ($PX_BUILD/out/host, PX_BUILD by default px-build beside this repository; or PX_BR_HOST).
# Test results under `qemu-arm -cpu sa1110` (StrongARM: ARMv4, no Thumb) before they go near a PDU.
set -eu
cd "$(dirname "$0")"
mode=${1:-}
[ $# -gt 0 ] && shift
CARGO="$HOME/.cargo/bin/cargo"
TC=${PX_RUST_TOOLCHAIN:-px-armv4}   # the patched nightly (build.sh's rust step makes it)
# Binaries carry source paths (panic locations): neutral ones in place of this machine's home, registry and toolchain.
sysroot=$("$HOME/.cargo/bin/rustc" +"$TC" --print sysroot)
REMAP="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo --remap-path-prefix=$sysroot=/rustc --remap-path-prefix=$(cd .. && pwd)=/neopdu"

case $mode in
stock)
    exec "$CARGO" +"$TC" build --profile pdu \
        -Z build-std=core -Z json-target-spec --target targets/armv4-none-eabi.json "$@"
    ;;
eabi)
    BR_HOST=${PX_BR_HOST:-${PX_BUILD:-$(cd ../.. && pwd)/px-build}/out/host}
    CC="$BR_HOST/bin/arm-buildroot-linux-uclibcgnueabi-gcc"
    [ -x "$CC" ] || { echo "no Buildroot toolchain at $BR_HOST" >&2; exit 1; }
    # A static-only GCC keeps the unwinder in libgcc.a and builds no libgcc_eh.a, but std asks for
    # -lgcc_eh: give it an empty archive.
    shim="$PWD/target/link-shim"
    mkdir -p "$shim"
    [ -f "$shim/libgcc_eh.a" ] || "$BR_HOST/bin/arm-buildroot-linux-uclibcgnueabi-ar" rcs "$shim/libgcc_eh.a"
    # getrandom: static uClibc has no dlsym; pxd provides a custom backend (pxd/src/rng.rs).
    PATH="$BR_HOST/bin:$PATH" \
    RUSTFLAGS="-C target-feature=+crt-static -L native=$shim --cfg getrandom_backend=\"custom\" $REMAP ${RUSTFLAGS:-}" \
        exec "$CARGO" +"$TC" build --profile pdu \
            -Z build-std=std,panic_abort -Z json-target-spec \
            --target targets/armv4-unknown-linux-uclibceabi.json "$@"
    ;;
*)
    echo "usage: $0 stock|eabi -p <crate> [cargo args]" >&2
    exit 2
    ;;
esac
