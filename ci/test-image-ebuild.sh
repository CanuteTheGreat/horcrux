#!/usr/bin/env bash
# Prove, with REAL Portage, that sys-apps/horcrux-<IMAGE>-image installs the signed VM image like any other package.
#   ci/test-image-ebuild.sh netvm|usbvm|audiovm IMAGE_DIR       (IMAGE_DIR: initrd.img, manifest.json, manifest.json.asc; Docker; the runner's daemon, no bind mounts)
# 1. cuts the ebuild + Manifest for the archive of IMAGE_DIR with ci/bump-image.sh (digests computed from the file, throw-away version),
# 2. in a gentoo/stage3 container (tree via emerge-webrsync) emerges it from a local repo with the archive in DISTDIR,
# 3. asserts: the three files are in /usr/share/horcrux/netvm, owned by the package, byte-identical, and a newer version replaces them in place
#    (a plain upgrade), and an archive that does not match the Manifest is REFUSED. The signature itself is the HOST's check (crates/horcrux-netvm).
set -uo pipefail
cd "$(dirname "$0")/.."
IMAGE=${1:?netvm, usbvm or audiovm}; IMG=${2:?image directory}; STAGE3=${STAGE3:-gentoo/stage3:amd64-openrc}
for f in initrd.img manifest.json manifest.json.asc; do [ -s "$IMG/$f" ] || { echo "no $IMG/$f" >&2; exit 66; }; done
ver="0.0.1_p$(date -u +%Y%m%d%H%M)"; ver2="0.0.2_p$(date -u +%Y%m%d%H%M)"
w=$(mktemp -d); trap 'rm -rf "$w"; [ -z "${id:-}" ] || docker rm -f "$id" >/dev/null 2>&1' EXIT
pkg=$w/horcrux-$IMAGE-image; mkdir -p "$pkg" "$w/img"
tar -C "$IMG" --owner=0 --group=0 --numeric-owner --sort=name -cf "$w/a1.tar" initrd.img $([ -s "$IMG/vmlinuz" ] && echo vmlinuz) manifest.json manifest.json.asc
cp "$w/a1.tar" "$w/a2.tar"
cp -r "$IMG/." "$w/img/"
bash ci/bump-image.sh --image "$IMAGE" --version "$ver" --file "$w/a1.tar" --dir "$pkg" >/dev/null || { echo "FAIL - bump script" >&2; exit 1; }
bash ci/bump-image.sh --image "$IMAGE" --version "$ver2" --file "$w/a2.tar" --dir "$pkg" >/dev/null || { echo "FAIL - bump script (2)" >&2; exit 1; }
cp gentoo/sys-apps/horcrux-netvm/metadata.xml "$pkg/"
cat > "$w/inner.sh" <<INNER
set -eu
D=/usr/share/horcrux/$IMAGE; P1=horcrux-$IMAGE-image-$ver; P2=horcrux-$IMAGE-image-$ver2
for i in 1 2 3; do emerge-webrsync -q && break; sleep 20; done
mkdir -p /var/db/repos/hxtest/profiles /var/db/repos/hxtest/metadata /var/db/repos/hxtest/sys-apps /etc/portage/repos.conf
echo hxtest > /var/db/repos/hxtest/profiles/repo_name
printf 'masters = gentoo\nthin-manifests = true\n' > /var/db/repos/hxtest/metadata/layout.conf
printf '[hxtest]\nlocation = /var/db/repos/hxtest\n' > /etc/portage/repos.conf/hxtest.conf
cp -r /t/horcrux-$IMAGE-image /var/db/repos/hxtest/sys-apps/
chown -R root:root /var/db/repos/hxtest; chmod -R a+rX /var/db/repos/hxtest
export FEATURES='-network-sandbox' ACCEPT_LICENSE='*' ACCEPT_KEYWORDS='amd64'
put() { cp /t/\$1 /var/cache/distfiles/\$2.tar; chmod 664 /var/cache/distfiles/\$2.tar; chgrp portage /var/cache/distfiles/\$2.tar; }
# negative: an archive that is not the one in the Manifest is refused, nothing installed
cp /t/a1.tar /var/cache/distfiles/\$P1.tar; printf x >> /var/cache/distfiles/\$P1.tar; chmod 664 /var/cache/distfiles/\$P1.tar; chgrp portage /var/cache/distfiles/\$P1.tar
if emerge --oneshot --nodeps --usepkg=n --color=n =sys-apps/\$P1 >/tmp/neg.log 2>&1; then echo 'FAIL - an archive with the wrong digest was installed'; exit 1; fi
grep -qiE 'checksum|digest|VERIFY FAILED|size does not match' /tmp/neg.log || { echo 'FAIL - the emerge failed, but not on the Manifest check:'; tail -30 /tmp/neg.log; exit 1; }
test ! -e \$D/initrd.img || { echo 'FAIL - refused emerge still left the image'; exit 1; }
rm -f /var/cache/distfiles/\$P1.tar
put a1.tar \$P1
emerge --oneshot --nodeps --usepkg=n --color=n =sys-apps/\$P1
for f in initrd.img vmlinuz manifest.json manifest.json.asc; do [ -f /t/img/\$f ] || continue; cmp \$D/\$f /t/img/\$f || { echo "FAIL - \$f differs from the built one"; exit 1; }; done
qfile -C \$D/manifest.json.asc | grep -q 'sys-apps/horcrux-$IMAGE-image' || { echo 'FAIL - the signature file is not owned by the package'; exit 1; }
# a normal upgrade replaces it in place (the host keeps its own verified copy of the old image for the way back)
put a2.tar \$P2
emerge --oneshot --nodeps --usepkg=n --color=n =sys-apps/\$P2
test "\$(qlist -Iv sys-apps/horcrux-$IMAGE-image | tr -d '\\n')" = "sys-apps/\$P2" || { echo 'FAIL - the upgrade did not replace the package'; qlist -Iv sys-apps/horcrux-$IMAGE-image; exit 1; }
emerge --unmerge --color=n sys-apps/horcrux-$IMAGE-image >/dev/null
test ! -e \$D/manifest.json || { echo 'FAIL - unmerge left the image'; exit 1; }
echo 'ok - installed as a package, digest enforced, owned, upgraded in place, removable'
INNER
id=$(docker create "$STAGE3" bash /t/inner.sh) || { echo "FAIL - docker create" >&2; exit 1; }
docker cp "$w" "$id:/t" || { echo "FAIL - docker cp" >&2; exit 1; }
docker start -a "$id"; rc=$?
exit $rc
