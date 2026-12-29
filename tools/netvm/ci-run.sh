#!/bin/bash
# ci-run.sh WORKDIR HOST_BZIMAGE HORCRUX_BIN [STEPS]: the whole nested net VM test from built inputs, the same way in CI and in the lab.
# WORKDIR gets: art/ (guest kernel, three initramfs, signed test bundles, trust key), l1.img, result/ (serial log, result.json). Exit code = verdict.
# Needs: build-essential flex bison bc libssl-dev libelf-dev xz-utils curl cloc python3 busybox-static nftables file cpio gzip gnupg debootstrap e2fsprogs
# qemu-system-x86 (and /dev/kvm). sudo is used when not root (debootstrap, mke2fs -d).
set -euo pipefail
W=$(mkdir -p "${1:?workdir}" && cd "$1" && pwd); HK=$(realpath "${2:?host bzImage}"); HX=$(realpath "${3:?horcrux binary}"); STEPS=${4:-all}
HERE=$(cd "$(dirname "$0")" && pwd); T=$(cd "$HERE/.." && pwd)
mkdir -p "$W/art"; cp "$HX" "$W/art/horcrux"
if [ ! -s "$W/art/guest.bzImage" ]; then
  PROFILE=guest JOBS=${JOBS:-4} bash "$T/kernel/build-kernel.sh" "$W/gout"
  cp "$W/gout/bzImage" "$W/art/guest.bzImage"
fi
python3 -I "$HERE/make-bundles.py" "$W/art"   # first: it also makes the feed certificate the net VM image trusts
for r in netvm netvm-hostile domain; do bash "$HERE/build-initramfs.sh" "$r" "$W/art/initrd-$r.gz"; done
bash "$HERE/make-l1.sh" "$W/l1.img" "$W/art"
rm -rf "$W/result"
rc=0; python3 -I "$HERE/l1-run.py" "$HK" "$W/l1.img" "$W/art" "$W/result" "$STEPS" v || rc=$?
exit $rc
