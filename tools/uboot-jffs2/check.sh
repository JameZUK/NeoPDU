#!/bin/sh
# Build the host harness from U-Boot v1.3.0-rc2's fs/jffs2 (fetched from the u-boot repository, pinned by
# sha256 below), then check that U-Boot would load FILE from IMAGE byte-identical to EXPECTED. Both
# fragment orders (CFG_JFFS2_SORT_FRAGMENTS off and on) are tried: we don't know how Raritan configured it.
#   tools/uboot-jffs2/check.sh IMAGE FILE EXPECTED
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src=${UBOOT_SRC:-${PX_BUILD:-$(cd "$here/../../.." && pwd)/px-build}/uboot-v1.3.0-rc2-src}
base=https://raw.githubusercontent.com/u-boot/u-boot/v1.3.0-rc2
pins="e5534f6a9601ff70cae6b58b5968528ac1fafb4c975cbc84b81ad683cabe25cf fs/jffs2/compr_rtime.c
9846db823894917bf870ee926be81f0a3b7db879a2ca915acebc188fe39aa650 fs/jffs2/compr_rubin.c
56ce848000489bf15bb6e6b25f0b1ab3f6060f963a29b1a938e6371156f8afd7 fs/jffs2/compr_zlib.c
efd774a544f565ac24f83935afb1af10f08d401cc6cf4618cb075007aed5037f fs/jffs2/jffs2_1pass.c
2353de1c491294a5e3abf4dbac45e3706de852fe90631826797cc31102e0191b fs/jffs2/jffs2_private.h
44834603a025324ada3b58cf472ee056ee81abca6ab0b1990f6bc35c2c367fce fs/jffs2/mini_inflate.c
567b53481eaa322e25e1b93780c0a5a91216359995cf1cc804edec2349bc005d include/jffs2/compr_rubin.h
409dcbd67de67f8116f558bd382b781f61b4e2ea3455e213e11029ed41111e69 include/jffs2/jffs2_1pass.h
e510b4703a0479759d828b839a7fccef726bf093a4d551d73b30b1c5e8c83ec9 include/jffs2/jffs2.h
b02226d9b05fcaa5a00d18153cd07e180ddb6367d914721387714fba9ba1827f include/jffs2/load_kernel.h
23bbef566768d2857048f2ec6205d6f313964b7a4166a022c62dd0149e430e5d include/jffs2/mini_inflate.h"
echo "$pins" | while read -r sum f; do
    if [ ! -f "$src/$f" ]; then mkdir -p "$src/$(dirname "$f")"; curl -sfL -o "$src/$f" "$base/$f"; fi
    echo "$sum  $src/$f" | sha256sum -c --quiet
done
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
rc=0
for sort in 0 1; do
    def=""; [ $sort = 1 ] && def=-DCFG_JFFS2_SORT_FRAGMENTS
    gcc -O1 -w $def -I"$here/shim" -I"$src/include" -o "$out/uboot-jffs2" "$here/main.c" \
        "$src/fs/jffs2/jffs2_1pass.c" "$src/fs/jffs2/compr_rtime.c" "$src/fs/jffs2/compr_rubin.c" \
        "$src/fs/jffs2/compr_zlib.c" "$src/fs/jffs2/mini_inflate.c" -lz
    "$out/uboot-jffs2" "$1" "$2" "$out/loaded" > "$out/log" 2>&1 || true
    tr '\r\b' '\n\n' < "$out/log" | grep -v '^ *$' | grep -vE '^[|/\\-] *$' | sed 's/^/  /' | tail -n 25
    if cmp -s "$out/loaded" "$3"; then
        echo "SORT_FRAGMENTS=$sort: U-Boot loads $2 byte-identical ($(wc -c < "$3") bytes, md5 $(md5sum < "$3" | cut -c1-32))"
    else
        echo "SORT_FRAGMENTS=$sort: MISMATCH: U-Boot's $2 ($(wc -c < "$out/loaded" 2>/dev/null || echo 0) bytes) differs from $3"
        rc=1
    fi
done
exit $rc
