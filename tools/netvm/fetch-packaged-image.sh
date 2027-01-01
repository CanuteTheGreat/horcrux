#!/bin/bash
# fetch-packaged-image.sh OUTDIR [ATOM...]: install the VM image PACKAGE(S) (net VM, USB VM, audio VM: sys-apps/horcrux-{netvm,usbvm,audiovm}-image) from the ctg binhost with a normal `emerge --getbinpkg --usepkgonly` in a throw-away
# Gentoo stage3 container (docker create / cp / start: no bind mounts) and copy what the package installs (initrd.img, manifest.json, manifest.json.asc)
# to OUTDIR (one atom: straight into OUTDIR; several: into OUTDIR/<netvm|usbvm|audiovm>/) (plus vmlinuz, the image's own kernel, when the package has one). Nothing is built or edited: the bytes are the binhost's package, which carries the archive the release workflow signed. The binhost's own
# signing key is checked against the fingerprint pinned here before portage trusts it. Needs docker and network.
# FETCH_INIT=openrc|systemd (default openrc): which binhost lane and which stage3 (gentoo/stage3:amd64-<init>). FETCH_SVC_UNIT=1: also install sys-apps/horcrux-svcvm with --nodeps (its two
# files only: the init script and the unit) and copy them to OUTDIR/svc/ (the systemd lab leg runs the supervisor as exactly that unit).
set -euo pipefail
OUT=$(mkdir -p "${1:?outdir}" && cd "$1" && pwd); shift; ATOMS=${*:-sys-apps/horcrux-netvm-image}
BASE=${BUCKET_URL:-https://binhost.errant.solutions}; FPR=F41778D81FA05031383586B7F177C8887D2509D9
FETCH_INIT=${FETCH_INIT:-openrc}; case "$FETCH_INIT" in openrc|systemd) ;; *) echo "FETCH_INIT must be openrc or systemd" >&2; exit 2;; esac
IMG=${STAGE3_IMAGE:-gentoo/stage3:amd64-$FETCH_INIT}
T=$(mktemp -d); trap 'rm -rf "$T"; docker rm -f "$NAME" >/dev/null 2>&1 || true' EXIT
NAME=hx-fetch-image-$$
cat > "$T/inner.sh" <<EOS
set -euo pipefail
curl -fsS --retry 3 -o /tmp/setup.sh $BASE/ctg-binhost-setup.sh; curl -fsS --retry 3 -o /tmp/key.asc $BASE/ctg-binhost.asc
got=\$(gpg --batch --with-colons --show-keys /tmp/key.asc | awk -F: '/^fpr/{print \$10; exit}')
[ "\$got" = "$FPR" ] || { echo "binhost key is \$got, expected $FPR" >&2; exit 1; }
sh /tmp/setup.sh --arch amd64 --init $FETCH_INIT >/dev/null; sh /tmp/setup.sh --key-only /tmp/key.asc >/dev/null
emerge-webrsync -q >/dev/null 2>&1 || emerge --sync -q >/dev/null 2>&1 || true
emerge --getbinpkg --usepkgonly --autounmask-continue --quiet $ATOMS
mkdir -p /out
if [ -n "${FETCH_SVC_UNIT:-}" ]; then
	emerge --getbinpkg --usepkgonly --autounmask-continue --nodeps --quiet sys-apps/horcrux-svcvm
	mkdir -p /out/svc; cp /usr/lib/systemd/system/horcrux-svcvm.service /etc/init.d/horcrux-svcvm /out/svc/ 2>/dev/null || cp /lib/systemd/system/horcrux-svcvm.service /out/svc/
	qlist -Iv horcrux-svcvm >> /out/package.txt
fi
n=0; for a in $ATOMS; do n=\$((n+1)); done
for a in $ATOMS; do
	pn=\${a##*/}; vm=\${pn#horcrux-}; vm=\${vm%-image}
	o=/out; [ \$n -le 1 ] || o=/out/\$vm; mkdir -p \$o
	for f in initrd.img manifest.json manifest.json.asc; do cp /usr/share/horcrux/\$vm/\$f \$o/; done
	[ ! -f /usr/share/horcrux/\$vm/vmlinuz ] || cp /usr/share/horcrux/\$vm/vmlinuz \$o/
	qlist -Iv \$pn >> /out/package.txt
done
EOS
docker create --name "$NAME" "$IMG" bash /inner.sh >/dev/null
docker cp "$T/inner.sh" "$NAME:/inner.sh"
docker start -a "$NAME" | tail -15
docker cp "$NAME:/out/." "$OUT/"
ls -lR "$OUT"; cat "$OUT/package.txt"
