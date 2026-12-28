#!/bin/bash
# Build a REAL guest template for Occlumency domains: a Debian 13 cloud image, started once under KVM with a cloud-init seed that installs
# what the test needs (qemu-guest-agent; for `desktop` also XFCE + LightDM with autologin), mounts the domain's HOME VOLUME (the second disk,
# /dev/vdb, formatted on first use) at /home, then powers off. The result is the template image (qcow2) that `POST /api/domains/templates` takes.
# Usage: build-template.sh server|desktop <version-marker> <out.qcow2> [base-image.qcow2]
# Needs /dev/kvm, qemu-system-x86, qemu-utils, xorriso (run inside catthehacker/ubuntu:act-26.04 with --device /dev/kvm by run-build-template.sh).
set -euo pipefail
KIND=${1:?server|desktop}; VER=${2:?version marker}; OUT=${3:?out.qcow2}
BASE=${4:-/var/cache/hx-guest/debian-13-generic-amd64.qcow2}
W=$(mktemp -d /var/tmp/hxtpl.XXXXXX); trap 'rm -rf "$W"' EXIT
mkdir -p "$(dirname "$BASE")"
[ -s "$BASE" ] || curl -fsSL --retry 3 -o "$BASE.part" https://cloud.debian.org/images/cloud/trixie/latest/debian-13-generic-amd64.qcow2 && mv -f "$BASE.part" "$BASE" 2>/dev/null || true
[ -s "$BASE" ] || { echo "no base image"; exit 1; }
qemu-img create -q -f qcow2 -F qcow2 -b "$BASE" "$W/disk.qcow2" 6G
PKGS="qemu-guest-agent e2fsprogs iproute2 curl"
EXTRA=""
if [ "$KIND" = desktop ]; then PKGS="$PKGS xfce4 lightdm dbus-x11 xserver-xorg-core xserver-xorg-video-fbdev xfce4-terminal"; fi
HASH=$(openssl passwd -6 hxpass)
cat > "$W/user-data" <<EOD
#cloud-config
hostname: hx-$KIND
users:
  - name: hxuser
    shell: /bin/bash
    sudo: ALL=(ALL) NOPASSWD:ALL
    lock_passwd: false
    passwd: $HASH
ssh_pwauth: false
package_update: true
packages: [$(echo $PKGS | sed 's/ /, /g')]
write_files:
  - path: /etc/hx-template-version
    content: "$VER\n"
  - path: /etc/hx-template-kind
    content: "$KIND\n"
  - path: /usr/local/sbin/hx-home
    permissions: '0755'
    content: |
      #!/bin/sh
      # the domain's home volume is the second disk: format it on first use, mount it as /home, give the user a home there
      for i in \$(seq 1 50); do [ -b /dev/vdb ] && break; sleep 0.2; done
      [ -b /dev/vdb ] || exit 0
      blkid /dev/vdb >/dev/null 2>&1 || mkfs.ext4 -q -L hxhome /dev/vdb
      mountpoint -q /home || mount LABEL=hxhome /home
      if [ ! -d /home/hxuser ]; then mkdir -p /home/hxuser; cp -a /etc/skel/. /home/hxuser/; chown -R hxuser:hxuser /home/hxuser; fi
  - path: /etc/systemd/system/hx-home.service
    content: |
      [Unit]
      Description=Mount the domain home volume
      DefaultDependencies=no
      After=systemd-udev-settle.service local-fs-pre.target
      Before=local-fs.target display-manager.service getty.target systemd-user-sessions.service
      [Service]
      Type=oneshot
      RemainAfterExit=yes
      ExecStart=/usr/local/sbin/hx-home
      [Install]
      WantedBy=sysinit.target
  - path: /etc/lightdm/lightdm.conf.d/50-hx.conf
    content: |
      [Seat:*]
      autologin-user=hxuser
      autologin-session=xfce
      autologin-user-timeout=0
runcmd:
  - systemctl enable hx-home.service qemu-guest-agent
  - [ sh, -c, "if [ $KIND = desktop ]; then systemctl set-default graphical.target; systemctl enable lightdm; else systemctl set-default multi-user.target; fi" ]
  - touch /etc/cloud/cloud-init.disabled
  - [ sh, -c, "echo 'cloud-init finished' > /dev/ttyS0" ]
power_state:
  mode: poweroff
  timeout: 600
  condition: true
EOD
printf 'instance-id: hx-%s-%s\nlocal-hostname: hx-%s\n' "$KIND" "$VER" "$KIND" > "$W/meta-data"
xorriso -as mkisofs -quiet -volid cidata -joliet -rock -o "$W/seed.iso" "$W/user-data" "$W/meta-data"
echo "building $KIND template $VER (this installs packages over the network) ..."
timeout 3000 qemu-system-x86_64 -machine accel=kvm -cpu host -smp 2 -m 2048 -nographic -serial file:"$W/serial.log" -monitor none \
  -drive file="$W/disk.qcow2",if=virtio,format=qcow2 -drive file="$W/seed.iso",if=virtio,format=raw,media=cdrom,readonly=on \
  -netdev user,id=n0 -device virtio-net-pci,netdev=n0 || { echo "qemu rc=$?"; tail -30 "$W/serial.log"; exit 1; }
grep -q "cloud-init finished" "$W/serial.log" || { echo "cloud-init did not finish"; tail -40 "$W/serial.log"; exit 1; }
qemu-img convert -O qcow2 "$W/disk.qcow2" "$OUT"
qemu-img info "$OUT" | head -5
echo "template $KIND $VER built: $OUT"
