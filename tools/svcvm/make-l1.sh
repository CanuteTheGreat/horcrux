#!/bin/bash
# make-l1.sh OUT.img ART_DIR USB_IMAGE_DIR AUDIO_IMAGE_DIR RELEASE_KEY.asc: the L1 "host" root filesystem for the nested USB/audio VM test: Debian + qemu + the tools the supervisor shells out to,
# the built `horcrux` CLI, the two PACKAGED VM images where the packages install them (/usr/share/horcrux/{usbvm,audiovm}) and the key the host pins
# (/usr/share/openpgp-keys/errantsolutions.asc, as sec-keys/openpgp-keys-errantsolutions installs it). ART_DIR must contain: horcrux (CLI), initrd-usbvm-hostile.gz, initrd-domain.gz, other-key.asc
set -euo pipefail
IMG=$(realpath -m "${1:?out.img}"); ART=$(realpath "${2:?artifact dir}")
UI=$(realpath "${3:?usbvm image dir}"); AI=$(realpath "${4:?audiovm image dir}"); KEY=$(realpath "${5:?release key}")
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
for f in initrd-usbvm-hostile.gz initrd-domain.gz other-key.asc; do $SUDO install -m 0644 "$ART/$f" "$R/opt/l2/$f"; done
for v in usbvm:"$UI" audiovm:"$AI"; do
	n=${v%%:*}; d=${v#*:}; $SUDO install -d "$R/usr/share/horcrux/$n"
	for f in initrd.img vmlinuz manifest.json manifest.json.asc; do $SUDO install -m 0644 "$d/$f" "$R/usr/share/horcrux/$n/$f"; done
done
$SUDO install -d "$R/usr/share/openpgp-keys"; $SUDO install -m 0644 "$KEY" "$R/usr/share/openpgp-keys/errantsolutions.asc"
$SUDO install -m 0755 "$HERE/l1-init.sh" "$R/l1-init"
$SUDO install -m 0644 "$HERE/wait-lib.sh" "$R/l1-wait-lib.sh"
$SUDO install -m 0755 "$HERE/../../gentoo/sys-apps/horcrux-occlumency/files/vfio-claim" "$R/usr/local/sbin/vfio-claim"
rm -f "$IMG"; truncate -s 3G "$IMG"
$SUDO mke2fs -q -t ext4 -d "$R" -L l1root "$IMG"
echo "L1 rootfs -> $IMG ($(du -h "$IMG" | cut -f1))"
