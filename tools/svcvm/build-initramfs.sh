#!/bin/bash
# build-initramfs.sh ROLE OUT.cpio.gz   ROLE: usbvm-plain | usbvm-hostile | domain | usbdomain | shell-control      (LAB ONLY: the USB VM and the audio VM of a host are the packages sys-apps/horcrux-usbvm-image and
# horcrux-audiovm-image, built by tools/svcvm/package-image/build.sh; this script makes the two things a package must not contain)
#   usbvm-plain    the product USB VM's own init and agent, static, for the thin forwarding test that runs before the packaged image carries the new agent
#   usbvm-hostile  the USB VM's own init and agent compiled with -DHX_LAB_HOSTILE (a lying, flooding, hanging, crashing USB VM) + the marker /hx-lab-hostile that makes /init
#                  honour hx_hostile=; the lab runs it with the PACKAGED USB VM kernel (image_source = "files")
#   domain         a guest of the host with a vsock device that plays a tone to the host's sound relay (tools/svcvm/pcm.c)
#   shell-control  an image with a shell on its console: the CONTROL of the no-login test (it must be answered; the packages must not)
# From the host's busybox-static (apt: busybox-static) and our static programs.
set -euo pipefail
ROLE=${1:?role}; OUT=$(realpath -m "${2:?out}")
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
mkdir -p "$T"/{bin,sbin,proc,sys,dev,tmp,etc,lib,lib64,usr/bin}
BB=$(command -v busybox); file "$BB" | grep -q 'statically linked' || { echo "$BB is not static (apt install busybox-static)" >&2; exit 2; }
cp "$BB" "$T/bin/busybox"
for a in sh ash mount umount sleep cat echo printf head tr cut sed grep ls kill ps basename dirname cp mkdir rm date uname dmesg poweroff reboot sync readlink wc find dd; do ln -sf busybox "$T/bin/$a"; done
case "$ROLE" in
usbvm-plain) gcc -O2 -static -o "$T/bin/hx-usb-agent" "$HERE/usb-agent.c"; cp "$HERE/init-usbvm.sh" "$T/init" ;;
usbvm-hostile) gcc -O2 -static -DHX_LAB_HOSTILE -o "$T/bin/hx-usb-agent" "$HERE/usb-agent.c"; cp "$HERE/init-usbvm.sh" "$T/init"; : > "$T/hx-lab-hostile" ;;
usbdomain) gcc -O2 -static -o "$T/bin/hx-usb-domain" "$HERE/usb-domain-agent.c"; cp "$HERE/init-usbdomain.sh" "$T/init" ;;
domain)  gcc -O2 -static -o "$T/bin/hx-pcm" "$HERE/pcm.c" -lm; cp "$HERE/init-domain.sh" "$T/init" ;;
shell-control) printf '#!/bin/sh\nmount -t proc proc /proc; mount -t devtmpfs dev /dev\necho "OCCU|boot|control"\nexec sh </dev/console >/dev/console 2>&1\n' > "$T/init" ;;
*) echo "unknown role $ROLE" >&2; exit 2 ;;
esac
chmod 755 "$T/init"
( cd "$T" && find . | cpio -o -H newc --quiet | gzip -9 ) > "$OUT"
echo "initramfs $ROLE -> $OUT ($(du -h "$OUT" | cut -f1))"
