#!/bin/bash
# build.sh OUTDIR VERSION   -- run INSIDE a gentoo/stage3 container (amd64 openrc): the net VM image from Patronus' PUBLISHED packages.
#   Installs net-firewall/patronus and what the net VM needs from the ctg binhost (binary packages only, no compile), assembles an initramfs from the
#   installed files and their libraries, and writes OUTDIR/{initrd.img,manifest.json}. It does NOT sign: the workflow signs the manifest with the
#   release key's process (build/live-iso/common/sign-artifacts.sh) and the host verifies it again (crates/horcrux-netvm/src/image.rs).
# Needs the horcrux checkout at $HX_SRC (default: this script's repo).
set -euo pipefail
OUT=$(mkdir -p "${1:?outdir}" && cd "$1" && pwd); VER=${2:?version}
HX_SRC=${HX_SRC:-$(cd "$(dirname "$0")/../../.." && pwd)}
BASE=${BUCKET_URL:-https://binhost.errant.solutions}
FPR=F41778D81FA05031383586B7F177C8887D2509D9
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
# the binhost setup script and key come from the binhost itself; the key is checked against the fingerprint pinned here before portage trusts it
curl -fsS --retry 3 -o "$T/setup.sh" "$BASE/ctg-binhost-setup.sh"; curl -fsS --retry 3 -o "$T/key.asc" "$BASE/ctg-binhost.asc"
got=$(gpg --batch --with-colons --show-keys "$T/key.asc" | awk -F: '/^fpr/{print $10; exit}')
[ "$got" = "$FPR" ] || { echo "binhost key is $got, expected $FPR" >&2; exit 1; }
sh "$T/setup.sh" --arch amd64 --init openrc; sh "$T/setup.sh" --key-only "$T/key.asc"
emerge-webrsync -q >/dev/null 2>&1 || emerge --sync -q >/dev/null 2>&1 || true
PKGS="net-firewall/patronus net-firewall/nftables net-dns/dnsmasq net-misc/curl sys-apps/iproute2 sys-apps/busybox app-misc/ca-certificates"
emerge --getbinpkg --usepkgonly --autounmask-continue --noreplace --quiet $PKGS
# build-time tools only (not in the image): the archive writer
emerge --getbinpkg --autounmask-continue --noreplace --quiet app-arch/cpio
R=$T/rootfs; mkdir -p "$R"/{bin,sbin,usr/bin,usr/sbin,proc,sys,dev,tmp,run,etc/ssl/certs,lib64,var/lib/patronus,etc/patronus}
copylibs() { # the libraries of a binary: at their own path AND flat in /lib64 (the image has no ld.so.cache or ld.so.conf, so a library that lives in e.g. /usr/lib/gcc/... is found only there)
	local l
	for l in $(ldd "$1" | awk '/=>/{print $3} /ld-linux/{print $1}' | sort -u); do
		mkdir -p "$R$(dirname "$l")"; cp -L "$l" "$R$l"
		case "$l" in /lib64/*|/lib/*) ;; *) ln -sf "$l" "$R/lib64/$(basename "$l")" ;; esac
	done
}
copybin() { # binary -> /bin with its libraries (dlopen'd NSS and friends are not needed: no name service, no users)
	local p; p=$(command -v "$1") || { echo "missing $1" >&2; exit 1; }
	cp -L "$p" "$R/bin/$(basename "$p")"; copylibs "$p"
}
for b in patronus-cli nft ip curl dnsmasq; do copybin $b; done
cp -L /bin/busybox "$R/bin/busybox"; for a in sh ash mount umount sleep cat echo printf tr cut sed grep head tail ls kill ps date uname dmesg poweroff reboot timeout basename dirname udhcpc awk base64; do ln -sf busybox "$R/bin/$a"; done
copylibs /bin/busybox
cp -L /etc/ssl/certs/ca-certificates.crt "$R/etc/ssl/certs/" 2>/dev/null || true
gcc -O2 -o "$R/bin/hx-netvm-agent" "$HX_SRC/tools/netvm/agent.c"
copylibs "$R/bin/hx-netvm-agent"
cp "$HX_SRC/tools/netvm/udhcpc.script" "$R/udhcpc.script"; chmod 755 "$R/udhcpc.script"
cp "$HX_SRC/tools/netvm/patronus-image/init.sh" "$R/init"; chmod 755 "$R/init"
# no login of any kind: the only account is `nobody` (no shell), which dnsmasq drops to; no password, no shadow
printf 'nobody:x:65534:65534:nobody:/:/bin/false\n' > "$R/etc/passwd"; printf 'nobody:x:65534:\n' > "$R/etc/group"
echo "$VER" > "$R/etc/hx-image-version"
# what went in, by package version (signed with the manifest)
qlist -ICv $PKGS | sort > "$OUT/packages.txt"
( cd "$R" && find . | cpio -o -H newc --quiet | gzip -9 ) > "$OUT/initrd.img"
# the net VM's OWN kernel (HX_KERNEL = the bzImage the workflow built from tools/kernel/guest.config, which carries what Patronus' ruleset needs): it travels in the
# signed manifest next to the initramfs, so a host boots exactly the kernel the image was made for and needs no kernel of its own for the net VM
if [ -n "${HX_KERNEL:-}" ]; then cp "$HX_KERNEL" "$OUT/vmlinuz"; chmod 644 "$OUT/vmlinuz"; fi
python3 - "$OUT" "$VER" <<'PY'
import hashlib, json, sys, time, os
out, ver = sys.argv[1:3]
def ent(n):
    b = open(os.path.join(out, n), "rb").read()
    return {"name": n, "size": len(b), "sha256": hashlib.sha256(b).hexdigest()}
pk = [l.strip() for l in open(os.path.join(out, "packages.txt")) if l.strip()]
m = {"version": 1, "kind": "netvm-image", "created": int(os.environ.get("HX_CREATED", time.time())), "packages": pk, "files": [ent("initrd.img")] + ([ent("vmlinuz")] if os.path.exists(os.path.join(out, "vmlinuz")) else [])}
open(os.path.join(out, "manifest.json"), "w").write(json.dumps(m, separators=(",", ":")))
print("image", ver, [f["name"] for f in m["files"]], len(pk), "packages")
PY
rm -f "$OUT/packages.txt"
echo "built $OUT ($(du -h "$OUT/initrd.img" | cut -f1) initramfs$([ -f "$OUT/vmlinuz" ] && echo ", $(du -h "$OUT/vmlinuz" | cut -f1) kernel"))"
