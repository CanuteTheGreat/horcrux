#!/bin/bash
# build.sh OUTDIR VERSION   -- run INSIDE a gentoo/stage3 container (amd64 openrc): the net VM image from Patronus' PUBLISHED packages.
#   Installs net-firewall/patronus and what the net VM needs from the ctg binhost (binary packages only, no compile), assembles an initramfs from the
#   installed files and their libraries, and writes OUTDIR/{initrd.img,vmlinuz,manifest.json}. It does NOT sign (tools/image/lib.sh says why).
# Needs the horcrux checkout at $HX_SRC (default: this script's repo).
set -euo pipefail
HX_SRC=${HX_SRC:-$(cd "$(dirname "$0")/../../.." && pwd)}
. "$HX_SRC/tools/image/lib.sh"
hx_begin "${1:?outdir}" "${2:?version}" netvm-image
mkdir -p "$R"/{etc/ssl/certs,var/lib/patronus,etc/patronus}
hx_binhost
hx_install net-firewall/patronus net-firewall/nftables net-dns/dnsmasq net-misc/curl sys-apps/iproute2 sys-apps/busybox app-misc/ca-certificates
hx_copybin patronus-cli nft ip curl dnsmasq
hx_applets sh ash mount umount sleep cat echo printf tr cut sed grep head tail ls kill ps date uname dmesg poweroff reboot timeout basename dirname udhcpc awk base64
cp -L /etc/ssl/certs/ca-certificates.crt "$R/etc/ssl/certs/" 2>/dev/null || true
hx_ownbin hx-netvm-agent "$HX_SRC/tools/netvm/agent.c"
cp "$HX_SRC/tools/netvm/udhcpc.script" "$R/udhcpc.script"; chmod 755 "$R/udhcpc.script"
cp "$HX_SRC/tools/netvm/patronus-image/init.sh" "$R/init"; chmod 755 "$R/init"
# no login of any kind: the only account is `nobody` (no shell), which dnsmasq drops to; no password, no shadow
printf 'nobody:x:65534:65534:nobody:/:/bin/false\n' > "$R/etc/passwd"; printf 'nobody:x:65534:\n' > "$R/etc/group"
hx_pack
