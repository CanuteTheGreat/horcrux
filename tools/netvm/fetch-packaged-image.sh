#!/bin/bash
# fetch-packaged-image.sh OUTDIR [ATOM]: install the net VM image PACKAGE from the ctg binhost with a normal `emerge --getbinpkg --usepkgonly` in a throw-away
# Gentoo stage3 container (docker create / cp / start: no bind mounts) and copy what the package installs (initrd.img, manifest.json, manifest.json.asc)
# to OUTDIR (plus vmlinuz, the image's own kernel, when the package has one). Nothing is built or edited: the bytes are the binhost's package, which carries the archive the release workflow signed. The binhost's own
# signing key is checked against the fingerprint pinned here before portage trusts it. Needs docker and network.
set -euo pipefail
OUT=$(mkdir -p "${1:?outdir}" && cd "$1" && pwd); ATOM=${2:-sys-apps/horcrux-netvm-image}
BASE=${BUCKET_URL:-https://binhost.errant.solutions}; FPR=F41778D81FA05031383586B7F177C8887D2509D9
IMG=${STAGE3_IMAGE:-gentoo/stage3:amd64-openrc}
T=$(mktemp -d); trap 'rm -rf "$T"; docker rm -f "$NAME" >/dev/null 2>&1 || true' EXIT
NAME=hx-fetch-image-$$
cat > "$T/inner.sh" <<EOS
set -euo pipefail
curl -fsS --retry 3 -o /tmp/setup.sh $BASE/ctg-binhost-setup.sh; curl -fsS --retry 3 -o /tmp/key.asc $BASE/ctg-binhost.asc
got=\$(gpg --batch --with-colons --show-keys /tmp/key.asc | awk -F: '/^fpr/{print \$10; exit}')
[ "\$got" = "$FPR" ] || { echo "binhost key is \$got, expected $FPR" >&2; exit 1; }
sh /tmp/setup.sh --arch amd64 --init openrc >/dev/null; sh /tmp/setup.sh --key-only /tmp/key.asc >/dev/null
emerge-webrsync -q >/dev/null 2>&1 || emerge --sync -q >/dev/null 2>&1 || true
emerge --getbinpkg --usepkgonly --autounmask-continue --quiet $ATOM
mkdir -p /out; cp /usr/share/horcrux/netvm/initrd.img /usr/share/horcrux/netvm/manifest.json /usr/share/horcrux/netvm/manifest.json.asc /out/
[ ! -f /usr/share/horcrux/netvm/vmlinuz ] || cp /usr/share/horcrux/netvm/vmlinuz /out/
qlist -Iv horcrux-netvm-image > /out/package.txt
EOS
docker create --name "$NAME" "$IMG" bash /inner.sh >/dev/null
docker cp "$T/inner.sh" "$NAME:/inner.sh"
docker start -a "$NAME" | tail -15
docker cp "$NAME:/out/." "$OUT/"
ls -l "$OUT"; cat "$OUT/package.txt"
