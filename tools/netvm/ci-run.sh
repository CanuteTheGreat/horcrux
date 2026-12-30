#!/bin/bash
# ci-run.sh WORKDIR HOST_BZIMAGE HORCRUX_BIN IMAGE_DIR [STEPS]: the whole nested net VM test from built inputs, the same way in CI and in the lab.
# IMAGE_DIR: the net VM image PACKAGE as installed from the binhost (initrd.img, manifest.json, manifest.json.asc: tools/netvm/fetch-packaged-image.sh).
# WORKDIR gets: art/ (guest kernel, the hostile and the domain initramfs, the package image, signed test bundles, trust keys), l1.img, result/ (serial log, result.json). Exit code = verdict.
# Needs: build-essential flex bison bc libssl-dev libelf-dev xz-utils curl cloc python3 busybox-static nftables file cpio gzip gnupg debootstrap e2fsprogs
# qemu-system-x86 (and /dev/kvm). sudo is used when not root (debootstrap, mke2fs -d).
set -euo pipefail
W=$(mkdir -p "${1:?workdir}" && cd "$1" && pwd); HK=$(realpath "${2:?host bzImage}"); HX=$(realpath "${3:?horcrux binary}"); IMG=$(realpath "${4:?packaged image dir}"); STEPS=${5:-all}
HERE=$(cd "$(dirname "$0")" && pwd); T=$(cd "$HERE/.." && pwd)
mkdir -p "$W/art"; cp "$HX" "$W/art/horcrux"
if [ ! -s "$W/art/guest.bzImage" ]; then
  PROFILE=guest JOBS=${JOBS:-4} bash "$T/kernel/build-kernel.sh" "$W/gout"
  cp "$W/gout/bzImage" "$W/art/guest.bzImage"
fi
python3 -I "$HERE/make-bundles.py" "$W/art"   # first: it also makes the feed certificate the net VM image trusts
for r in netvm-hostile domain; do bash "$HERE/build-initramfs.sh" "$r" "$W/art/initrd-$r.gz"; done
rm -rf "$W/art/image"; mkdir -p "$W/art/image"; cp "$IMG/initrd.img" "$IMG/manifest.json" "$IMG/manifest.json.asc" "$W/art/image/"; [ ! -f "$IMG/vmlinuz" ] || cp "$IMG/vmlinuz" "$W/art/image/"   # the package's own kernel, when it has one
# the host trusts the RELEASE key (the packaged image is signed with it) and the lab's throw-away key (the test bundles)
cat "$T/../keys/release-signing.asc" "$W/art/trust.asc" ${LAB_EXTRA_TRUST:+"$LAB_EXTRA_TRUST"} > "$W/art/trust-all.asc"   # LAB_EXTRA_TRUST: lab iteration only, with a hand-built image signed by a key of the developer's own
bash "$HERE/make-l1.sh" "$W/l1.img" "$W/art"
rm -rf "$W/result"
rc=0; python3 -I "$HERE/l1-run.py" "$HK" "$W/l1.img" "$W/art" "$W/result" "$STEPS" v || rc=$?
exit $rc
