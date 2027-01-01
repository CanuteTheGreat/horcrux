#!/bin/bash
# ci-run.sh WORKDIR HOST_BZIMAGE HORCRUX_BIN USB_IMAGE_DIR AUDIO_IMAGE_DIR [STEPS]: the whole nested USB VM / audio VM test from built inputs, the same way in CI and in the lab.
# The two VMs are the PACKAGES (sys-apps/horcrux-usbvm-image, horcrux-audiovm-image: signed manifest, own kernel, initramfs), installed unchanged in the L1 host
# under /usr/share/horcrux/{usbvm,audiovm}; the lab builds no kernel and no image of its own for them. Only the hostile USB VM (a lab-only build of the agent that
# lies, floods, hangs, crashes: never shipped) and the domain guests are built here.
# HX_L1_INIT=openrc|systemd (default openrc): the host leg. systemd: real systemd is PID 1 of L1 and the supervisor is the unit of the package horcrux-svcvm, found in SVC_DIR (horcrux-svcvm.service).
# L1_CACHE=file.tar: the saved L1 base (tools/svcvm/make-l1-base.sh; ci/svcvm-l1-base.sh keeps it in the runner's image store), else it is made here.
# WORKDIR gets: art/ (two lab initramfs, the other key), l1.img, result/ (serial log, result.json, hda.wav). Exit code = verdict.
# Needs: build-essential busybox-static file cpio gzip debootstrap e2fsprogs gnupg alsa-utils qemu-system-x86 python3 (and /dev/kvm).
set -euo pipefail
W=$(mkdir -p "${1:?workdir}" && cd "$1" && pwd); HK=$(realpath "${2:?host bzImage}"); HX=$(realpath "${3:?horcrux binary}")
UI=$(realpath "${4:?usbvm package dir (initrd.img manifest.json manifest.json.asc vmlinuz)}"); AI=$(realpath "${5:?audiovm package dir}"); STEPS=${6:-all}
HERE=$(cd "$(dirname "$0")" && pwd); T=$(cd "$HERE/.." && pwd); REPO=$(cd "$T/.." && pwd)
mkdir -p "$W/art"; cp "$HX" "$W/art/horcrux"
for d in "$UI" "$AI"; do for f in initrd.img vmlinuz manifest.json manifest.json.asc; do [ -s "$d/$f" ] || { echo "ci-run: $d/$f missing: that is not an installed image package" >&2; exit 2; }; done; done
for r in usbvm-hostile domain shell-control; do bash "$HERE/build-initramfs.sh" "$r" "$W/art/initrd-$r.gz"; done
# a second, unrelated key: the "image signed by someone else" case. It is only ever the trust key of one lab case.
G=$(mktemp -d); trap 'rm -rf "$G"' EXIT; chmod 700 "$G"
GNUPGHOME=$G gpg --batch --quiet --pinentry-mode loopback --passphrase '' --quick-generate-key "lab other key <other@lab.invalid>" ed25519 sign never >/dev/null 2>&1
GNUPGHOME=$G gpg --batch --armor --export > "$W/art/other-key.asc"
# what is inside: the inventory of each package (no login, no disk, no network, nothing of the other VM), checked before the VMs start
python3 -I "$REPO/ci/image-inventory.py" usbvm "$UI" --json "$W/inventory-usbvm.json"
python3 -I "$REPO/ci/image-inventory.py" audiovm "$AI" --json "$W/inventory-audiovm.json"
export HX_L1_INIT=${HX_L1_INIT:-openrc}
bash "$HERE/make-l1.sh" "$W/l1.img" "$W/art" "$UI" "$AI" "$REPO/keys/release-signing.asc" ${SVC_DIR:+"$SVC_DIR"}
rm -rf "$W/result"
rc=0; python3 -I "$HERE/l1-run.py" "$HK" "$W/l1.img" "$W/art" "$W/result" "$STEPS" v || rc=$?
exit $rc
