#!/usr/bin/env bash
# The Ceph install of a PUBLISHED server image compiles nothing: plan it, no VM.
#
#   ci/ceph-plan-only.sh IMAGE.iso LABEL [RELEASE=21]
#
# Unpacks the root file system of the image (LiveOS/squashfs.img, the very tree the installer copies to the disk), brings it up to the newest binary packages
# like a node does at its first start (tools/vmtest/vmtest/packages.py: a node is NOT the image, its configuration packages and USE move with the binhost:
# google-perftools was planned as a binary on the bare image and compiled on the updated node, 2026-12-29), writes the Portage files
# that `POST /api/ceph/install` writes (ci/ceph-pins.py reads them from crates/horcrux-api-handlers/src/handlers/ceph_install.rs) and plans what the install runs:
# `emerge -pv --update --noreplace --changed-use sys-cluster/ceph app-emulation/qemu`. Every `[ebuild` line is a package COMPILED on the node (OpenBLAS and
# Boost with Python took an hour per node before the binhost carried them). Exit 1 when anything but our own ::horcrux/::canutethegreat-overlay ebuilds is
# compiled, or the plan does not resolve. Output: $OUT (default ./ceph-plan-out). Needs docker and ~12 GB; nothing is installed on the host.
set -euo pipefail
iso=${1:?usage: ceph-plan-only.sh IMAGE.iso LABEL [RELEASE]}
label=${2:?label}
rel=${3:-21}
here=$(cd "$(dirname "$0")" && pwd)
out=${OUT:-$PWD/ceph-plan-out}
mkdir -p "$out"
python3 -I "$here/ceph-pins.py" "$out/pins" "$rel"
( cd "$here/../tools/vmtest" && python3 -I -c 'import sys; sys.path.insert(0, "."); from vmtest import packages; print(packages.script())' ) > "$out/update.sh"
test -s "$out/update.sh"
c="ceph-plan-$label-$$"
trap 'docker rm -fv "$c" >/dev/null 2>&1 || true' EXIT
docker create --name "$c" --cap-add SYS_ADMIN --security-opt apparmor=unconfined debian:stable-slim sleep 7200 >/dev/null
docker start "$c" >/dev/null
echo "== unpack the root file system of $iso"
docker cp "$iso" "$c":/image.iso
docker exec "$c" bash -c 'set -e
	apt-get update -qq >/dev/null; apt-get install -y -qq xorriso squashfs-tools >/dev/null 2>&1
	xorriso -osirrox on -indev /image.iso -extract /LiveOS/squashfs.img /squashfs.img >/dev/null 2>&1
	rm -f /image.iso
	unsquashfs -no-progress -d /r /squashfs.img >/dev/null
	rm -f /squashfs.img
	test -d /r/var/db/pkg; mkdir -p /r/pins'
for f in use mask kw; do docker cp "$out/pins/$f" "$c":/r/pins/$f; done
cat > "$out/plan.sh" <<'EOS'
set -u
for d in /etc/portage/postsync.d /etc/portage/repo.postsync.d; do [ -d "$d" ] && mv "$d" "$d.off"; done
echo "== newest binary packages (what a node does at its first start)"; sh /update.sh > /tmp/update.log 2>&1; echo "update rc=$?"; tail -3 /tmp/update.log
mkdir -p /etc/portage/package.use /etc/portage/package.mask /etc/portage/package.accept_keywords
# the installer's "Recommended" preset (liveinst/useflags.py package_use_text): a node is not the bare image, it has these three lines
printf '%s\n' '*/* -X' '*/* -debug' '*/* -static-libs' > /etc/portage/package.use/00-live-installer
cp /pins/use /etc/portage/package.use/horcrux-ceph-release
cp /pins/mask /etc/portage/package.mask/horcrux-ceph-release
cp /pins/kw /etc/portage/package.accept_keywords/horcrux-ceph-release
echo "== plan"; emerge -pv --ask=n --color=n --update --noreplace --changed-use --autounmask=n sys-cluster/ceph app-emulation/qemu > /tmp/plan.txt 2>&1; echo "plan rc=$?"
EOS
docker cp "$out/plan.sh" "$c":/r/plan.sh
docker cp "$out/update.sh" "$c":/r/update.sh
docker exec "$c" bash -c 'cp /etc/resolv.conf /r/etc/resolv.conf; mount -t proc proc /r/proc; mount --rbind /dev /r/dev; mount -t tmpfs tmpfs /r/run; chroot /r /bin/bash /plan.sh' | tee "$out/$label.log"
docker cp "$c":/r/tmp/plan.txt "$out/$label.plan.txt"
docker cp "$c":/r/tmp/update.log "$out/$label.update.log" || true
plan="$out/$label.plan.txt"
grep -q "^\[ebuild\|^\[binary" "$plan" || { echo "FAIL $label: the plan did not resolve"
	# the blocker first: emerge names it near the TOP of its output (the last lines are only the chain "dependency required by ..."), run 77306 showed the tail and hid it
	echo "--- blocker lines (emerge's own words):"; grep -n -E '^!!! |^emerge: |^- [a-z0-9-]+/|Change USE|\(dependency required by|masked by|The following |REQUIRED_USE|slot conflict|^\[blocks' "$plan" | head -30 | cut -c1-400
	echo "--- last 20 lines:"; tail -20 "$plan"; exit 1; }
if grep -q "Problems have been detected\|masked or don't exist\|^!!! " "$plan"; then echo "FAIL $label: the plan reports a problem"; grep -n "^!!! \|Problems" "$plan" | head; exit 1; fi
nb=$(grep -c "^\[binary" "$plan" || true)
src=$(grep "^\[ebuild" "$plan" | grep -v "::horcrux\|::canutethegreat-overlay" || true)
ns=0; [ -n "$src" ] && ns=$(printf '%s\n' "$src" | wc -l)
echo "RESULT $label: Ceph $rel install plans $nb binary packages and $ns compiled from source"
[ "$ns" -eq 0 ] || { printf '%s\n' "$src" | cut -c1-150; echo "FAIL $label: the Ceph install would compile the packages above"; exit 1; }
