#!/bin/sh
# Build the trial kernel for the Dominion PX (KIRA100): Linux 6.18 LTS + hw/kernel/kira100.config,
# cross-compiled with the Buildroot toolchain (GCC 10.3, EABI). Output in $PX_BUILD/out-kernel.
#
#   hw/kernel/build.sh config    # allnoconfig + fragment, then report any requested option that didn't stick
#   hw/kernel/build.sh build     # zImage + dtbs
#
# The source tree is $PX_BUILD/linux-src/linux-6.18.67 (kernel.org tarball, sha256 checked against
# kernel.org's sha256sums.asc on 2026-12-06).
#
# Options (environment, or your own local.env at the top of this tree, which isn't in git; PX_LOCAL_ENV= skips it):
#   PX_BUILD=DIR           the Buildroot work tree: toolchain, BusyBox, Dropbear, kernel source and outputs
#                          (default: px-build beside this repository).
#   PX_SSH_KEY=FILE        public keys built into the image as root's authorized_keys. Unset: none, and SSH is off
#                          until it's turned on in the web UI (Settings > SSH, where keys are added).
#   PX_SSH_HOSTKEY=FILE    a Dropbear ed25519 host key built into the image. Unset: each unit makes its own at its
#                          first start and keeps it (/flash/data/ssh_host_ed25519_key).
#   PX_NETWORK_CONF=FILE   the built-in network settings (default hw/install/network.conf: DHCP, hostname pdu).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
env_file=${PX_LOCAL_ENV-$(cd "$here/../.." && pwd)/local.env}
if [ -n "$env_file" ] && [ -f "$env_file" ]; then
    echo "settings from $env_file" >&2
    . "$env_file"
fi
for v in PX_SSH_KEY PX_SSH_HOSTKEY PX_NETWORK_CONF; do
    eval "f=\${$v:-}"
    if [ -n "$f" ] && [ ! -f "$f" ]; then echo "$v: no file $f" >&2; exit 2; fi
done
build=${PX_BUILD:-$(cd "$here/../../.." && pwd)/px-build}
src=${PX_LINUX_SRC:-$build/linux-src/linux-6.18.67}
out=${PX_KERNEL_OUT:-$build/out-kernel}
cross=$build/out/host/bin/arm-buildroot-linux-uclibcgnueabi-
frag=$here/kira100.config
# The kernel's version string (/proc/version, uname -v) names who built it, where and when: a fixed name, and the
# commit's time rather than the build's, so the image says nothing about the computer that built it.
export KBUILD_BUILD_USER=neopdu KBUILD_BUILD_HOST=build
KBUILD_BUILD_TIMESTAMP=$(git -C "$here" log -1 --format=%cD 2>/dev/null || date -R)
export KBUILD_BUILD_TIMESTAMP
mk() { make -C "$src" O="$out" ARCH=arm CROSS_COMPILE="$cross" "$@"; }

# Our kernel patches (hw/kernel/patches/*.patch), applied once; already-applied ones are skipped.
apply_patches() {
    for p in "$here"/patches/*.patch; do
        [ -e "$p" ] || continue
        if (cd "$src" && patch -p1 -R --dry-run -s < "$p" >/dev/null 2>&1); then
            echo "patch already applied: $(basename "$p")"
        else
            (cd "$src" && patch -p1 -N < "$p") || { echo "patch FAILED: $p" >&2; exit 1; }
        fi
    done
}

case "${1:-}" in
config)
    apply_patches
    mkdir -p "$out"
    mk KCONFIG_ALLCONFIG="$frag" allnoconfig >/dev/null
    # Every CONFIG_X=... / "# CONFIG_X is not set" line in the fragment must have survived Kconfig.
    bad=0
    grep -E '^(CONFIG_[A-Z0-9_]+=|# CONFIG_[A-Z0-9_]+ is not set)' "$frag" | while IFS= read -r want; do
        case "$want" in
        "# "*) sym=$(echo "$want" | sed -E 's/^# (CONFIG_[A-Z0-9_]+) is not set/\1/')
               if grep -qE "^$sym=" "$out/.config"; then echo "NOT APPLIED: $want  (have: $(grep -E "^$sym=" "$out/.config"))"; fi ;;
        *)     if ! grep -qxF "$want" "$out/.config"; then
                   sym=${want%%=*}
                   echo "NOT APPLIED: $want  (have: $(grep -E "^$sym=|^# $sym is not set" "$out/.config" || echo absent))"
               fi ;;
        esac
    done
    echo "config written to $out/.config"
    ;;
build)
    mk -j"$(nproc)" zImage
    ;;
install)
    # The installed pxd system: hw/install/ built into the kernel; pxd and the UI go
    # to $out/system/, which tools/px_install_image.py puts on the root partition as /system (--system).
    # Use its own output directory: PX_KERNEL_OUT=$PX_BUILD/out-kernel-install (config first).
    # Needs: rust/xbuild.sh eabi -p pxd -p px-kexec -p px-watchdog -p px-console, web: npm run build. SSH keys and network
    # settings: the options at the top.
    repo=$(cd "$here/../.." && pwd)
    case "$out" in *install*) ;; *) echo "set PX_KERNEL_OUT to an install output directory" >&2; exit 2 ;; esac
    ird=$out/initramfs
    rm -rf "$ird"
    mkdir -p "$ird"
    tgt=$repo/rust/target/armv4-unknown-linux-uclibceabi/pdu
    www=$repo/web/dist
    netconf=${PX_NETWORK_CONF:-$repo/hw/install/network.conf}
    for f in "$tgt/pxd" "$tgt/px-kexec" "$tgt/px-watchdog" "$tgt/px-console" "$www/index.html"; do
        [ -f "$f" ] || { echo "missing $f" >&2; exit 1; }
    done
    "${cross}strip" -o "$ird/busybox" "$build/out/target/bin/busybox"
    # The pxd packed must be this commit's, built from a clean tree (this step doesn't build it).
    head=$(cd "$repo" && git rev-parse --short=10 HEAD)
    mark=$(grep -ao 'NEOPDU-BUILD|[^|]*|[0-9a-f]*|[0-9]*|[01]|END' "$tgt/pxd" | head -1)
    case "$mark" in
        *"|$head|"*"|0|END") ;;
        *) echo "$tgt/pxd is $mark, not HEAD ($head) from a clean tree: commit, then rust/xbuild.sh eabi -p pxd" >&2
           exit 1 ;;
    esac
    sys=$out/system
    rm -rf "$sys"
    mkdir -p "$sys/www"
    "${cross}strip" -o "$sys/pxd" "$tgt/pxd"
    # A file with a .gz beside it ships only as the .gz (pxd serves that); index.html stays (pxd-run looks for it).
    (cd "$www" && find . -mindepth 1 | sort) | while IFS= read -r p; do
        p=${p#./}
        if [ -d "$www/$p" ]; then mkdir -p "$sys/www/$p"
        elif [ -f "$www/$p.gz" ] && [ "$p" != index.html ]; then :
        else cp "$www/$p" "$sys/www/$p"; fi
    done
    "${cross}strip" -o "$ird/px-kexec" "$tgt/px-kexec"
    "${cross}strip" -o "$ird/px-watchdog" "$tgt/px-watchdog"
    "${cross}strip" -o "$ird/px-console" "$tgt/px-console"
    "${cross}strip" -o "$ird/dropbear" "$build/out/target/usr/sbin/dropbear"
    echo "$(date -u +%Y%m%dT%H%MZ) $(cd "$repo" && git rev-parse --short HEAD)$(cd "$repo" && git diff --quiet HEAD || echo +)" > "$ird/px-build"
    # SSH as set in the web UI; until then, on only in an image with keys built in (rcS, rust/pxd/src/ssh.rs).
    if [ -n "${PX_SSH_KEY:-}" ]; then echo ENABLED=yes; else echo ENABLED=no; fi > "$ird/ssh.conf"
    list=$ird/list.txt
    {
        echo "dir /dev 0755 0 0"
        echo "nod /dev/console 0600 0 0 c 5 1"
        for d in /bin /sbin /usr /usr/bin /usr/sbin /usr/share /etc /etc/init.d /proc /sys /tmp /flash /mnt; do
            echo "dir $d 0755 0 0"
        done
        echo "dir /root 0700 0 0"
        echo "file /bin/busybox $ird/busybox 0755 0 0"
        echo "slink /bin/sh busybox 0777 0 0"
        echo "slink /sbin/init ../bin/busybox 0777 0 0"
        echo "slink /init bin/busybox 0777 0 0"
        echo "file /etc/inittab $repo/hw/install/inittab 0644 0 0"
        echo "file /etc/init.d/rcS $repo/hw/install/rcS 0755 0 0"
        echo "file /etc/network.conf $netconf 0644 0 0"
        echo "file /etc/ssh.conf $ird/ssh.conf 0644 0 0"
        echo "file /etc/px-build $ird/px-build 0644 0 0"
        for f in udhcpc.script ntp-event pxd-run sshd-run; do echo "file /etc/$f $repo/hw/install/$f 0755 0 0"; done
        for f in px-reboot px-flash-root; do echo "file /sbin/$f $repo/hw/install/$f 0755 0 0"; done
        for f in px-reset px-next; do echo "file /sbin/$f $repo/hw/initramfs/sbin/$f 0755 0 0"; done
        for f in passwd group shells; do echo "file /etc/$f $repo/hw/initramfs/etc/$f 0644 0 0"; done
        echo "file /etc/shadow $repo/hw/initramfs/etc/shadow 0600 0 0"
        echo "file /bin/px-kexec $ird/px-kexec 0755 0 0"
        echo "file /sbin/px-watchdog $ird/px-watchdog 0755 0 0"
        echo "file /sbin/px-console $ird/px-console 0755 0 0"
        echo "file /usr/sbin/dropbear $ird/dropbear 0755 0 0"
        echo "slink /usr/bin/dropbearkey ../sbin/dropbear 0777 0 0"
        echo "dir /etc/dropbear 0700 0 0"
        [ -n "${PX_SSH_HOSTKEY:-}" ] && echo "file /etc/dropbear/dropbear_ed25519_host_key $PX_SSH_HOSTKEY 0600 0 0"
        echo "dir /root/.ssh 0700 0 0"
        [ -n "${PX_SSH_KEY:-}" ] && echo "file /root/.ssh/authorized_keys $PX_SSH_KEY 0600 0 0"
        :
    } > "$list"
    # XZ for the whole image, the initramfs inside it uncompressed (compressed once): 1.95 MB, not 2.95 with gzip
    # (2026-12-07), for px-boot's 5 MB limit and the flash.
    "$src/scripts/config" --file "$out/.config" --set-str INITRAMFS_SOURCE "$list" \
        --disable KERNEL_GZIP --enable KERNEL_XZ --disable INITRAMFS_COMPRESSION_GZIP --enable INITRAMFS_COMPRESSION_NONE
    mk olddefconfig >/dev/null
    mk -j"$(nproc)" zImage
    dtc=$build/out/host/bin/dtc
    "$dtc" -I dts -O dtb -o "$out/kira100-px-install.dtb" "$repo/hw/kira100-px-install.dts"
    cat "$out/arch/arm/boot/zImage" "$out/kira100-px-install.dtb" > "$out/zImage-dtb"
    ls -l "$out/zImage-dtb"
    md5sum "$out/zImage-dtb"
    cp "$ird/px-build" "$sys/build"
    echo "system: $sys (pxd $(md5sum < "$sys/pxd" | cut -c1-8), $(find "$sys/www" -type f | wc -l) UI files)"
    cat "$ird/px-build"
    echo "built in: network settings $netconf; SSH keys ${PX_SSH_KEY:-none (SSH off until set up in the web UI)};" \
        "host key ${PX_SSH_HOSTKEY:-none (each unit makes its own)}"
    ;;
*)
    echo "usage: $0 config|build|install" >&2
    exit 2
    ;;
esac
