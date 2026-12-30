#!/bin/bash
# make-l1.sh OUT.img ART_DIR: the L1 "host" root filesystem for the nested net VM test: Debian + qemu + the tools the supervisor shells out to,
# the built `horcrux` CLI, and the L2 artifacts (guest kernel, initramfs of the net VM, the hostile net VM and the domain, the trust key, test bundles).
# ART_DIR must contain: horcrux (CLI), guest.bzImage, initrd-netvm-hostile.gz, initrd-domain.gz, image/ (the packaged net VM image), trust-all.asc, lab-feed-cert.pem, *.hxub
set -euo pipefail
IMG=$(realpath -m "${1:?out.img}"); ART=$(realpath "${2:?artifact dir}")
HERE=$(cd "$(dirname "$0")" && pwd)
SUDO=""; [ "$(id -u)" = 0 ] || SUDO=sudo
R=$(mktemp -d); trap '$SUDO rm -rf "$R"' EXIT
# L1_CACHE=file.tar: keep the debootstrap result between runs (lab iteration); CI builds it fresh every time
if [ -n "${L1_CACHE:-}" ] && [ -s "$L1_CACHE" ]; then
	$SUDO tar xpf "$L1_CACHE" -C "$R"
else
	$SUDO debootstrap --variant=minbase --include=qemu-system-x86,iproute2,nftables,acl,util-linux,procps,libvirt0,libpam0g,ca-certificates,kmod,bash,coreutils,gzip,grep,sed,gawk,iputils-ping,netcat-openbsd,python3-minimal \
		trixie "$R" http://deb.debian.org/debian >/dev/null
	if [ -n "${L1_CACHE:-}" ]; then $SUDO tar cpf "$L1_CACHE" -C "$R" .; fi
fi
$SUDO install -d "$R/opt/l2" "$R/etc/horcrux/occlumency" "$R/usr/share/horcrux/keys" "$R/var/lib/horcrux"
$SUDO install -m 0755 "$ART/horcrux" "$R/usr/local/bin/horcrux"
for f in guest.bzImage initrd-netvm-hostile.gz initrd-domain.gz; do $SUDO install -m 0644 "$ART/$f" "$R/opt/l2/$f"; done
$SUDO install -m 0644 "$ART/trust-all.asc" "$R/usr/share/horcrux/keys/release-signing.asc"
# the PACKAGE: where `emerge sys-apps/horcrux-netvm-image` puts the image; the host verifies it before it boots it
$SUDO install -d "$R/usr/share/horcrux/netvm"; for f in initrd.img manifest.json manifest.json.asc vmlinuz; do [ -f "$ART/image/$f" ] && $SUDO install -m 0644 "$ART/image/$f" "$R/usr/share/horcrux/netvm/$f"; done; true
$SUDO install -m 0644 "$ART/lab-feed-cert.pem" "$R/opt/l2/lab-feed.pem"
$SUDO install -d "$R/opt/bundles"; for f in "$ART"/*.hxub; do [ -f "$f" ] && $SUDO install -m 0644 "$f" "$R/opt/bundles/"; done
$SUDO install -m 0755 "$HERE/l1-init.sh" "$R/l1-init"
$SUDO install -m 0755 "$HERE/../../gentoo/sys-apps/horcrux-occlumency/files/vfio-claim" "$R/usr/local/sbin/vfio-claim"
rm -f "$IMG"; truncate -s 3G "$IMG"
$SUDO mke2fs -q -t ext4 -d "$R" -L l1root "$IMG"
echo "L1 rootfs -> $IMG ($(du -h "$IMG" | cut -f1))"
