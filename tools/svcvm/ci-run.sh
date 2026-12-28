#!/bin/bash
# ci-run.sh WORKDIR HOST_BZIMAGE HORCRUX_BIN [STEPS]: the whole nested USB VM / audio VM test from built inputs, the same way in CI and in the lab.
# WORKDIR gets: art/ (svc guest kernel, three initramfs), l1.img, result/ (serial log, result.json, hda.wav). Exit code = verdict.
# Needs: build-essential flex bison bc libssl-dev libelf-dev xz-utils curl cloc python3 busybox-static file cpio gzip debootstrap e2fsprogs alsa-utils qemu-system-x86 (and /dev/kvm).
set -euo pipefail
W=$(mkdir -p "${1:?workdir}" && cd "$1" && pwd); HK=$(realpath "${2:?host bzImage}"); HX=$(realpath "${3:?horcrux binary}"); STEPS=${4:-all}
HERE=$(cd "$(dirname "$0")" && pwd); T=$(cd "$HERE/.." && pwd)
mkdir -p "$W/art"; cp "$HX" "$W/art/horcrux"
if [ ! -s "$W/art/svc.bzImage" ]; then
  PROFILE=svc JOBS=${JOBS:-4} bash "$T/kernel/build-kernel.sh" "$W/sout"
  cp "$W/sout/bzImage" "$W/art/svc.bzImage"
fi
for r in usbvm audiovm domain; do bash "$HERE/build-initramfs.sh" "$r" "$W/art/initrd-$r.gz"; done
bash "$HERE/make-l1.sh" "$W/l1.img" "$W/art"
rm -rf "$W/result"
rc=0; python3 -I "$HERE/l1-run.py" "$HK" "$W/l1.img" "$W/art" "$W/result" "$STEPS" v || rc=$?
exit $rc
