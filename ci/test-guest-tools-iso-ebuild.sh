#!/usr/bin/env bash
# Prove, with REAL Portage, that installing app-emulation/horcrux-guest-tools-iso puts a valid guest tools CD at the node's default path.
#   ci/test-guest-tools-iso-ebuild.sh [ISO]       (default dist/horcrux-guest-tools.iso; Docker; the runner's daemon, no bind mounts)
# 1. cuts the ebuild + Manifest for ISO with ci/bump-guest-tools-iso.sh (digests computed from the file, version is a throw-away),
# 2. in a gentoo/stage3 container (tree via emerge-webrsync) emerges it from a local repo with the file in DISTDIR and FEATURES=test,
# 3. asserts: the file is at the path compiled into the node (horcrux-common/src/console.rs, read here, not hard-coded), is owned by the
#    package (qfile), is mode 0644, is byte-identical to ISO and an ISO9660 volume labelled HXTOOLS,
# 4. a distfile that does not match the Manifest is REFUSED (the digest is enforced), and `emerge -C` removes the file again.
# Env: STAGE3 (default gentoo/stage3:amd64-openrc), DOCKER (default docker; `ssh host docker` style wrappers are not supported: run it on the host).
set -uo pipefail
cd "$(dirname "$0")/.."
ISO=${1:-dist/horcrux-guest-tools.iso}; STAGE3=${STAGE3:-gentoo/stage3:amd64-openrc}
[ -s "$ISO" ] || { echo "no image at $ISO" >&2; exit 66; }
want=$(sed -n 's/.*guest_tools_iso: "\([^"]*\)".into().*/\1/p' horcrux-common/src/console.rs | head -1)
[ -n "$want" ] || { echo "FAIL - cannot read the default guest_tools_iso from horcrux-common/src/console.rs" >&2; exit 1; }
ver="0.0.1_p$(date -u +%Y%m%d%H%M)"
w=$(mktemp -d); trap 'rm -rf "$w"; [ -z "${id:-}" ] || docker rm -f "$id" >/dev/null 2>&1' EXIT
pkg=$w/horcrux-guest-tools-iso; mkdir -p "$pkg"
bash ci/bump-guest-tools-iso.sh --version "$ver" --iso "$ISO" --dir "$pkg" >/dev/null || { echo "FAIL - bump script" >&2; exit 1; }
cp gentoo/app-emulation/horcrux-guest-tools-iso/metadata.xml "$pkg/"
cp "$ISO" "$w/image.iso"
cat > "$w/inner.sh" <<INNER
set -eu
want='$want'; P=horcrux-guest-tools-iso-$ver
for i in 1 2 3; do emerge-webrsync -q && break; sleep 20; done
mkdir -p /var/db/repos/hxtest/profiles /var/db/repos/hxtest/metadata /var/db/repos/hxtest/app-emulation /etc/portage/repos.conf
echo hxtest > /var/db/repos/hxtest/profiles/repo_name
printf 'masters = gentoo\nthin-manifests = true\n' > /var/db/repos/hxtest/metadata/layout.conf
printf '[hxtest]\nlocation = /var/db/repos/hxtest\n' > /etc/portage/repos.conf/hxtest.conf
cp -r /t/horcrux-guest-tools-iso /var/db/repos/hxtest/app-emulation/
# docker cp keeps the host user's ids and the 0700 of mktemp: Portage (user portage) must be able to read the repo
chown -R root:root /var/db/repos/hxtest; chmod -R a+rX /var/db/repos/hxtest
export FEATURES='test -network-sandbox' ACCEPT_LICENSE='*'
# negative: a distfile that is not the one in the Manifest must be refused, and nothing installed
cp /t/image.iso /var/cache/distfiles/\$P.iso; printf x >> /var/cache/distfiles/\$P.iso; chmod 664 /var/cache/distfiles/\$P.iso; chgrp portage /var/cache/distfiles/\$P.iso
if emerge --oneshot --nodeps --usepkg=n --color=n =app-emulation/\$P >/tmp/neg.log 2>&1; then echo 'FAIL - a distfile with the wrong digest was installed'; exit 1; fi
grep -qiE 'checksum|digest|VERIFY FAILED|size does not match' /tmp/neg.log || { echo 'FAIL - the emerge failed, but not on the Manifest check:'; tail -30 /tmp/neg.log; exit 1; }
test ! -e "\$want" || { echo 'FAIL - refused emerge still left the image'; exit 1; }
rm -f /var/cache/distfiles/\$P.iso
# positive: the real install
cp /t/image.iso /var/cache/distfiles/\$P.iso; chmod 664 /var/cache/distfiles/\$P.iso; chgrp portage /var/cache/distfiles/\$P.iso
emerge --oneshot --nodeps --usepkg=n --color=n =app-emulation/\$P
test -f "\$want" || { echo "FAIL - no image at the node's default path \$want"; exit 1; }
cmp "\$want" /t/image.iso || { echo 'FAIL - installed image differs from the built one'; exit 1; }
test "\$(stat -c %a "\$want")" = 644 || { echo 'FAIL - mode is not 0644'; exit 1; }
test "\$(dd if="\$want" bs=1 skip=32769 count=5 2>/dev/null)" = CD001 || { echo 'FAIL - not ISO9660'; exit 1; }
test "\$(dd if="\$want" bs=1 skip=32808 count=32 2>/dev/null | tr -d ' \\0')" = HXTOOLS || { echo 'FAIL - label is not HXTOOLS'; exit 1; }
qfile -C "\$want" | grep -q 'app-emulation/horcrux-guest-tools-iso' || { echo 'FAIL - the file is not owned by the package'; exit 1; }
emerge --unmerge --color=n =app-emulation/\$P >/dev/null
test ! -e "\$want" || { echo 'FAIL - unmerge left the image'; exit 1; }
echo 'ok - install at the default path, digest enforced, owned, removable'
INNER
id=$(docker create "$STAGE3" bash /t/inner.sh) || { echo "FAIL - docker create" >&2; exit 1; }
docker cp "$w" "$id:/t" || { echo "FAIL - docker cp" >&2; exit 1; }
docker start -a "$id"; rc=$?
exit $rc
