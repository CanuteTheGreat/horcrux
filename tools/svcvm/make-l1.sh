#!/bin/bash
# make-l1.sh OUT.img ART_DIR: the L1 "host" root filesystem for the nested USB/audio VM test: Debian + qemu + the tools the supervisor shells out to,
# the built `horcrux` CLI and the L2 artifacts. ART_DIR must contain: horcrux (CLI), svc.bzImage, initrd-usbvm.gz, initrd-audiovm.gz, initrd-domain.gz
set -euo pipefail
IMG=$(realpath -m "${1:?out.img}"); ART=$(realpath "${2:?artifact dir}")
HERE=$(cd "$(dirname "$0")" && pwd)
SUDO=""; [ "$(id -u)" = 0 ] || SUDO=sudo
R=$(mktemp -d); trap '$SUDO rm -rf "$R"' EXIT
if [ -n "${L1_CACHE:-}" ] && [ -s "$L1_CACHE" ]; then
	$SUDO tar xpf "$L1_CACHE" -C "$R"
else
	$SUDO debootstrap --variant=minbase --include=qemu-system-x86,iproute2,acl,util-linux,procps,libvirt0,libpam0g,ca-certificates,kmod,bash,coreutils,gzip,grep,sed,gawk,python3-minimal \
		trixie "$R" http://deb.debian.org/debian >/dev/null
	if [ -n "${L1_CACHE:-}" ]; then $SUDO tar cpf "$L1_CACHE" -C "$R" .; fi
fi
$SUDO install -d "$R/opt/l2" "$R/etc/horcrux/occlumency" "$R/var/lib/horcrux"
$SUDO install -m 0755 "$ART/horcrux" "$R/usr/local/bin/horcrux"
for f in svc.bzImage initrd-usbvm.gz initrd-audiovm.gz initrd-domain.gz; do $SUDO install -m 0644 "$ART/$f" "$R/opt/l2/$f"; done
$SUDO install -m 0755 "$HERE/l1-init.sh" "$R/l1-init"
$SUDO install -m 0644 "$HERE/wait-lib.sh" "$R/l1-wait-lib.sh"
$SUDO install -m 0755 "$HERE/../../gentoo/sys-apps/horcrux-occlumency/files/vfio-claim" "$R/usr/local/sbin/vfio-claim"
rm -f "$IMG"; truncate -s 3G "$IMG"
$SUDO mke2fs -q -t ext4 -d "$R" -L l1root "$IMG"
echo "L1 rootfs -> $IMG ($(du -h "$IMG" | cut -f1))"
