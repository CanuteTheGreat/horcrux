#!/bin/bash
# build-initramfs.sh ROLE OUT.cpio.gz   ROLE: netvm | netvm-hostile | domain
# The nested net VM lab (ci-run.sh) boots the PACKAGED Patronus image for the good net VM and builds only netvm-hostile and domain here; role `netvm` is
# still used by the move-card lane (.forgejo/workflows/occlumency-move-card.yml), which is not this lab's.
# Assembles an initramfs from the host's busybox-static (apt: busybox-static), nftables (+ its libraries), our static agent and the frame tool.
# The net VM image has NO login of any kind: no getty, no shell on a console, no /etc/passwd, no ssh, no key, no certificate. RAM only.
set -euo pipefail
ROLE=${1:?role}; OUT=$(realpath -m "${2:?out}")
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
mkdir -p "$T"/{bin,sbin,proc,sys,dev,tmp,etc,lib,lib64,usr/bin}
BB=$(command -v busybox) ; file "$BB" | grep -q 'statically linked' || { echo "$BB is not static (apt install busybox-static)" >&2; exit 2; }
cp "$BB" "$T/bin/busybox"
for a in timeout sh ash mount umount ip udhcpc udhcpd sleep cat echo printf head tr cut sed grep ls kill wget ps basename dirname cp mkdir rm date uname dmesg poweroff reboot sync; do ln -sf busybox "$T/bin/$a"; done
gcc -O2 -static -o "$T/bin/hx-netvm-agent" "$HERE/agent.c"
gcc -O2 -static -o "$T/bin/hx-inject" "$HERE/inject.c"
cp "$HERE/udhcpc.script" "$T/udhcpc.script"; chmod 755 "$T/udhcpc.script"
case "$ROLE" in
netvm|netvm-hostile)
	cp "$HERE/init-netvm.sh" "$T/init"
	[ "$ROLE" = netvm-hostile ] && cp "$HERE/hostile.sh" "$T/hostile.sh"
	for tool in nft curl; do
		P=$(command -v $tool); cp "$P" "$T/bin/$tool"
		for l in $(ldd "$P" | awk '/=>/{print $3} /ld-linux/{print $1}' | sort -u); do mkdir -p "$T$(dirname "$l")"; cp -L "$l" "$T$l"; done
	done
	# the update feed's certificate (public) is the one root curl trusts in the lab; a product image carries the system CA bundle instead
	[ -f "$(dirname "$OUT")/lab-feed-cert.pem" ] && { mkdir -p "$T/etc/ssl"; cp "$(dirname "$OUT")/lab-feed-cert.pem" "$T/etc/ssl/lab-feed.pem"; } ;;
domain) cp "$HERE/init-domain.sh" "$T/init" ;;
*) echo "unknown role $ROLE" >&2; exit 2 ;;
esac
chmod 755 "$T/init"
( cd "$T" && find . | cpio -o -H newc --quiet | gzip -9 ) > "$OUT"
echo "initramfs $ROLE -> $OUT ($(du -h "$OUT" | cut -f1))"
