#!/bin/bash
# build-initramfs.sh ROLE OUT.cpio.gz   ROLE: usbvm | audiovm | domain
# From the host's busybox-static (apt: busybox-static), our static agents, and for the audio VM aplay with its libraries and alsa.conf (apt: alsa-utils).
# The USB VM and the audio VM have NO login of any kind: no getty, no shell on a console, no ssh, no key. RAM only. Lab telemetry (`OCCU|`/`OCCA|` lines on the
# output-only serial console) is printed only when the kernel command line has hx_lab=1.
set -euo pipefail
ROLE=${1:?role}; OUT=$(realpath -m "${2:?out}")
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
mkdir -p "$T"/{bin,sbin,proc,sys,dev,tmp,etc,lib,lib64,usr/bin}
BB=$(command -v busybox); file "$BB" | grep -q 'statically linked' || { echo "$BB is not static (apt install busybox-static)" >&2; exit 2; }
cp "$BB" "$T/bin/busybox"
for a in sh ash mount umount sleep cat echo printf head tr cut sed grep ls kill ps basename dirname cp mkdir rm date uname dmesg poweroff reboot sync readlink wc find; do ln -sf busybox "$T/bin/$a"; done
case "$ROLE" in
usbvm)   gcc -O2 -static -o "$T/bin/hx-usb-agent" "$HERE/usb-agent.c"; cp "$HERE/init-usbvm.sh" "$T/init" ;;
audiovm)
	gcc -O2 -static -o "$T/bin/hx-audio-agent" "$HERE/audio-agent.c"
	AP=$(command -v aplay) || { echo "aplay missing (apt install alsa-utils)" >&2; exit 2; }
	AM=$(command -v amixer) || { echo "amixer missing (apt install alsa-utils)" >&2; exit 2; }
	cp "$AP" "$T/bin/aplay"; cp "$AM" "$T/bin/amixer"   # amixer: an HDA codec starts with its output switches off; the init script switches the PLAYBACK ones on
	for l in $(ldd "$AP" "$AM" | awk '/=>/{print $3} /ld-linux/{print $1}' | sort -u); do mkdir -p "$T$(dirname "$l")"; cp -L "$l" "$T$l"; done
	mkdir -p "$T/usr/share"; cp -rL /usr/share/alsa "$T/usr/share/alsa"
	cp "$HERE/init-audiovm.sh" "$T/init" ;;
domain)  gcc -O2 -static -o "$T/bin/hx-pcm" "$HERE/pcm.c" -lm; cp "$HERE/init-domain.sh" "$T/init" ;;
*) echo "unknown role $ROLE" >&2; exit 2 ;;
esac
chmod 755 "$T/init"
( cd "$T" && find . | cpio -o -H newc --quiet | gzip -9 ) > "$OUT"
echo "initramfs $ROLE -> $OUT ($(du -h "$OUT" | cut -f1))"
