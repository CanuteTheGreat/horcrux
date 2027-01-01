#!/bin/bash
# make-l1.sh OUT.img ART_DIR USB_IMAGE_DIR AUDIO_IMAGE_DIR RELEASE_KEY.asc [SVC_DIR]: the L1 "host" root filesystem for the nested USB/audio VM test: Debian + qemu + the tools the supervisor shells out to,
# the built `horcrux` CLI, the two PACKAGED VM images where the packages install them (/usr/share/horcrux/{usbvm,audiovm}) and the key the host pins
# (/usr/share/openpgp-keys/errantsolutions.asc, as sec-keys/openpgp-keys-errantsolutions installs it). ART_DIR must contain: horcrux (CLI), initrd-usbvm-hostile.gz, initrd-domain.gz, initrd-shell-control.gz, other-key.asc
set -euo pipefail
IMG=$(realpath -m "${1:?out.img}"); ART=$(realpath "${2:?artifact dir}")
UI=$(realpath "${3:?usbvm image dir}"); AI=$(realpath "${4:?audiovm image dir}"); KEY=$(realpath "${5:?release key}")
SVC=${6:+$(realpath "$6")}   # systemd leg: a directory with horcrux-svcvm.service, as the package horcrux-svcvm installs it (HX_L1_INIT=systemd)
INIT=${HX_L1_INIT:-openrc}
HERE=$(cd "$(dirname "$0")" && pwd)
SUDO=""; [ "$(id -u)" = 0 ] || SUDO=sudo
R=$(mktemp -d); trap '$SUDO rm -rf "$R"' EXIT
# the part that does not change with the code under test comes from the saved base (L1_CACHE, see make-l1-base.sh); without one it is made here
if [ -n "${L1_CACHE:-}" ] && [ -s "$L1_CACHE" ]; then
	$SUDO tar xpf "$L1_CACHE" -C "$R"
else
	B=$(mktemp); bash "$HERE/make-l1-base.sh" "$B" "$INIT"; $SUDO tar xpf "$B" -C "$R"
	if [ -n "${L1_CACHE:-}" ]; then cp "$B" "$L1_CACHE" 2>/dev/null || true; fi; rm -f "$B"
fi
$SUDO install -d "$R/opt/l2" "$R/etc/horcrux/occlumency" "$R/var/lib/horcrux"
$SUDO install -m 0755 "$ART/horcrux" "$R/usr/local/bin/horcrux"
for f in initrd-usbvm-hostile.gz initrd-domain.gz initrd-shell-control.gz other-key.asc; do $SUDO install -m 0644 "$ART/$f" "$R/opt/l2/$f"; done
for v in usbvm:"$UI" audiovm:"$AI"; do
	n=${v%%:*}; d=${v#*:}; $SUDO install -d "$R/usr/share/horcrux/$n"
	for f in initrd.img vmlinuz manifest.json manifest.json.asc; do $SUDO install -m 0644 "$d/$f" "$R/usr/share/horcrux/$n/$f"; done
done
$SUDO install -d "$R/usr/share/openpgp-keys"; $SUDO install -m 0644 "$KEY" "$R/usr/share/openpgp-keys/errantsolutions.asc"
$SUDO install -m 0755 "$HERE/l1-init.sh" "$R/l1-init"
if [ "$INIT" = systemd ]; then
	[ -s "${SVC:-/nonexistent}/horcrux-svcvm.service" ] || { echo "make-l1: systemd leg needs SVC_DIR/horcrux-svcvm.service (the packaged unit)" >&2; exit 2; }
	# the supervisor runs as the PACKAGE installs it: its unit, /usr/bin/horcrux (ExecStart), nothing edited
	$SUDO install -m 0644 "$SVC/horcrux-svcvm.service" "$R/usr/lib/systemd/system/horcrux-svcvm.service"
	$SUDO install -m 0755 "$ART/horcrux" "$R/usr/bin/horcrux"
	$SUDO tee "$R/usr/lib/systemd/system/l1-lab.service" >/dev/null <<'EOU'
[Unit]
Description=the lab owner of the nested USB VM / audio VM test (tools/svcvm/l1-init.sh): claims the controllers, drives the supervisor unit, reports on the console
After=multi-user.target systemd-udevd.service
[Service]
Type=oneshot
ExecStart=/l1-init
StandardInput=null
StandardOutput=tty
StandardError=tty
TTYPath=/dev/console
TimeoutStartSec=infinity
[Install]
WantedBy=multi-user.target
EOU
	$SUDO mkdir -p "$R/etc/systemd/system/multi-user.target.wants"; $SUDO ln -sf /usr/lib/systemd/system/l1-lab.service "$R/etc/systemd/system/multi-user.target.wants/l1-lab.service"
fi
$SUDO install -m 0644 "$HERE/wait-lib.sh" "$R/l1-wait-lib.sh"
$SUDO install -m 0755 "$HERE/../../gentoo/sys-apps/horcrux-occlumency/files/vfio-claim" "$R/usr/local/sbin/vfio-claim"
rm -f "$IMG"; truncate -s 3G "$IMG"
$SUDO mke2fs -q -t ext4 -d "$R" -L l1root "$IMG"
echo "L1 rootfs -> $IMG ($(du -h "$IMG" | cut -f1))"
