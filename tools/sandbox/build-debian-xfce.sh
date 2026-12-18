#!/usr/bin/env bash
# Build a standalone Debian XFCE qcow2 from Debian's cloud image and the
# Horcrux guest tools Debian package (ci/build-guest-tools-pkgs.sh).
set -euo pipefail
if [ "$#" -ne 2 ]; then
  echo "usage: $0 HORCRUX_GUEST_TOOLS.deb OUTPUT.qcow2" >&2
  exit 2
fi

tools=$(realpath "$1")
out=$(realpath -m "$2")
test -s "$tools"
test ! -e "$out"
test ! -e "$out.part"
base_url=${HX_SANDBOX_DEBIAN_URL:-https://cloud.debian.org/images/cloud/trixie/latest}
image=${HX_SANDBOX_DEBIAN_IMAGE:-debian-13-generic-amd64.qcow2}
work=$(mktemp -d)
trap 'rm -rf "$work"; rm -f "$out.part"' EXIT
curl -fsSL --retry 3 "$base_url/SHA512SUMS" -o "$work/SHA512SUMS"
curl -fsSL --retry 3 "$base_url/$image" -o "$work/$image"
(cd "$work" && awk -v image="$image" '$2 == image || $2 == "*" image' SHA512SUMS | sha512sum -c -)
qemu-img convert -O qcow2 "$work/$image" "$out.part"
cp "$tools" "$work/horcrux-guest-tools.deb"

cat > "$work/lightdm.conf" <<'LIGHTDM'
[Seat:*]
autologin-user=sandbox
autologin-user-timeout=0
user-session=xfce
LIGHTDM

cat > "$work/setup" <<'GUEST'
#!/bin/sh
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y --no-install-recommends   xfce4 xfce4-terminal xclip x11-xserver-utils xserver-xorg-core xserver-xorg-input-libinput   xserver-xorg-video-all lightdm lightdm-gtk-greeter network-manager dbus-x11   qemu-guest-agent util-linux-extra curl /tmp/horcrux-guest-tools.deb
useradd -m -s /bin/bash sandbox
passwd -l root
mkdir -p /etc/lightdm/lightdm.conf.d
install -m 644 /tmp/lightdm.conf /etc/lightdm/lightdm.conf.d/90-sandbox.conf
touch /etc/cloud/cloud-init.disabled
systemctl --root=/ disable systemd-networkd.service systemd-networkd.socket   systemd-networkd-wait-online.service
if [ -e /lib/systemd/system/ssh.service ]; then
  systemctl --root=/ disable ssh.service ssh.socket
fi
mkdir -p /mnt/sandbox
cat > /etc/systemd/system/mnt-sandbox.mount <<'MOUNT'
[Mount]
What=sandbox
Where=/mnt/sandbox
Type=9p
Options=trans=virtio,version=9p2000.L,ro
TimeoutSec=5s
MOUNT
cat > /etc/systemd/system/mnt-sandbox.automount <<'AUTOMOUNT'
[Automount]
Where=/mnt/sandbox
TimeoutIdleSec=30s

[Install]
WantedBy=multi-user.target
AUTOMOUNT
systemctl --root=/ enable lightdm.service NetworkManager.service mnt-sandbox.automount \
  horcrux-guest-agent.service
systemctl --root=/ set-default graphical.target
rm -f /etc/ssh/ssh_host_* /tmp/horcrux-guest-tools.deb /tmp/lightdm.conf
truncate -s 0 /etc/machine-id
apt-get clean
GUEST

virt-customize -a "$out.part"   --copy-in "$work/horcrux-guest-tools.deb:/tmp"   --copy-in "$work/lightdm.conf:/tmp"   --run "$work/setup"
mv "$out.part" "$out"
