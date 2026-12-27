#!/bin/bash
# make-rootfs.sh FLAVOUR(openrc|systemd) OUT.img [STAGE3_DIR]: a Gentoo stage3 of that init as an ext4 root image with the boot check installed.
# The image is a TEST INPUT only (it proves the kernel boots with both of Horcrux's inits); it is not shipped. Integrity of the download: TLS to
# distfiles.gentoo.org plus the sha256 from the .sha256 file next to the tarball (the OpenPGP clearsign of that file is not verified here).
set -euo pipefail
FL=${1:?openrc|systemd}; IMG=$(realpath -m "${2:?out.img}"); CACHE=${3:-$(dirname "$IMG")/stage3}
HERE=$(cd "$(dirname "$0")" && pwd)
SUDO=""; [ "$(id -u)" = 0 ] || SUDO=sudo
BASE=https://distfiles.gentoo.org/releases/amd64/autobuilds
mkdir -p "$CACHE"
P=$(curl -fsSL "$BASE/latest-stage3-amd64-$FL.txt" | awk '/tar\.xz/{print $1; exit}')
T=$CACHE/$(basename "$P")
if [ ! -s "$T" ]; then curl -fsSL --retry 5 -o "$T.part" "$BASE/$P" && mv "$T.part" "$T"; fi
WANT=$(curl -fsSL "$BASE/$P.sha256" | awk '/tar\.xz$/{print $1; exit}')
[ -n "$WANT" ] || { echo "no sha256 for $P" >&2; exit 2; }
echo "$WANT  $T" | sha256sum -c -
R=$(mktemp -d "$CACHE/root.XXXXXX")
trap '$SUDO rm -rf "$R"' EXIT
$SUDO tar xpf "$T" -C "$R" --xattrs-include='*.*' --numeric-owner
# fstab: the stage3 one names LABELs that do not exist here
printf '/dev/vda\t/\text4\trw,noatime\t0 1\n' | $SUDO tee "$R/etc/fstab" >/dev/null
$SUDO install -m 0755 "$HERE/guest-check.sh" "$R/usr/local/sbin/occlumency-boot-check"
$SUDO install -d "$R/usr/share/occlumency"
$SUDO install -m 0644 "$HERE/check-fragment.py" "$R/usr/share/occlumency/check-fragment.py"
$SUDO install -m 0644 "$HERE/netless.config" "$R/usr/share/occlumency/netless.config"
$SUDO install -m 0644 "$HERE/../../gentoo/sys-kernel/horcrux-occlumency-kconfig/files/occlumency.config" "$R/usr/share/occlumency/occlumency.config"
$SUDO install -m 0755 "$HERE/../../gentoo/sys-apps/horcrux-occlumency/files/vfio-claim" "$R/usr/local/sbin/vfio-claim"
if [ "$FL" = openrc ]; then
  $SUDO tee "$R/etc/init.d/occlumency-boot-check" >/dev/null <<'EOS'
#!/sbin/openrc-run
description="Occlumency kernel boot check (CI only)"
depend() { need localmount; after *; }
start() { /usr/local/sbin/occlumency-boot-check openrc >/dev/console 2>&1; return 0; }
EOS
  $SUDO chmod 0755 "$R/etc/init.d/occlumency-boot-check"
  $SUDO ln -sf /etc/init.d/occlumency-boot-check "$R/etc/runlevels/default/occlumency-boot-check"
else
  $SUDO tee "$R/etc/systemd/system/occlumency-boot-check.service" >/dev/null <<'EOS'
[Unit]
Description=Occlumency kernel boot check (CI only)
After=multi-user.target
[Service]
Type=oneshot
ExecStart=/usr/local/sbin/occlumency-boot-check systemd
StandardOutput=journal+console
StandardError=journal+console
[Install]
WantedBy=multi-user.target
EOS
  $SUDO mkdir -p "$R/etc/systemd/system/multi-user.target.wants"
  $SUDO ln -sf /etc/systemd/system/occlumency-boot-check.service "$R/etc/systemd/system/multi-user.target.wants/occlumency-boot-check.service"
fi
rm -f "$IMG"; truncate -s 4G "$IMG"
$SUDO mke2fs -q -t ext4 -d "$R" -L occ-root "$IMG"
echo "rootfs $FL -> $IMG ($(du -h "$IMG" | cut -f1) used, from $P)"
