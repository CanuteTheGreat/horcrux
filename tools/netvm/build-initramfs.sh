#!/bin/bash
# build-initramfs.sh ROLE OUT.cpio.gz   ROLE: netvm | netvm-hostile | domain
# Assembles an initramfs from the host's busybox-static (apt: busybox-static), nftables (+ its libraries), our static agent and the frame tool.
# The net VM image has NO login of any kind: no getty, no shell on a console, no /etc/passwd, no ssh, no key, no certificate. RAM only.
set -euo pipefail
ROLE=${1:?role}; OUT=$(realpath -m "${2:?out}")
HERE=$(cd "$(dirname "$0")" && pwd)
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
mkdir -p "$T"/{bin,sbin,proc,sys,dev,tmp,etc,lib,lib64,usr/bin}
BB=$(command -v busybox) ; file "$BB" | grep -q 'statically linked' || { echo "$BB is not static (apt install busybox-static)" >&2; exit 2; }
cp "$BB" "$T/bin/busybox"
for a in timeout sh ash mount umount ip udhcpc udhcpd ssl_client sleep cat echo printf head tr cut sed grep ls kill wget ps basename dirname cp mkdir rm date uname dmesg poweroff reboot sync; do ln -sf busybox "$T/bin/$a"; done
gcc -O2 -static -o "$T/bin/hx-netvm-agent" "$HERE/agent.c"
gcc -O2 -static -o "$T/bin/hx-inject" "$HERE/inject.c"
cp "$HERE/udhcpc.script" "$T/udhcpc.script"; chmod 755 "$T/udhcpc.script"
case "$ROLE" in
netvm|netvm-hostile)
	cp "$HERE/init-netvm.sh" "$T/init"
	[ "$ROLE" = netvm-hostile ] && cp "$HERE/hostile.sh" "$T/hostile.sh"
	NFT=$(command -v nft); cp "$NFT" "$T/bin/nft"
	for l in $(ldd "$NFT" | awk '/=>/{print $3} /ld-linux/{print $1}' | sort -u); do mkdir -p "$T$(dirname "$l")"; cp -L "$l" "$T$l"; done ;;
domain) cp "$HERE/init-domain.sh" "$T/init" ;;
*) echo "unknown role $ROLE" >&2; exit 2 ;;
esac
chmod 755 "$T/init"
( cd "$T" && find . | cpio -o -H newc --quiet | gzip -9 ) > "$OUT"
echo "initramfs $ROLE -> $OUT ($(du -h "$OUT" | cut -f1))"
