#!/bin/bash
# build-ipxe.sh OUTDIR [SRC]
#   Builds the Horcrux netinstall iPXE binaries from the pinned upstream commit (IPXE_COMMIT) with embed.ipxe and config/*.h.
#   Runs INSIDE the stub toolbox image (Dockerfile). SRC = an iPXE git checkout (default: fetch the pin into $OUTDIR/.src).
#   Outputs (unsigned): ipxe.efi (native drivers: Intel, Realtek PCI, AX88179 (axge), CDC-ECM/NCM (e.g. RTL8153 in its
#   ECM configuration), SMSC, LAN78xx; xHCI/EHCI/UHCI), snponly.efi (the firmware's own NIC driver: firmware-PXE path),
#   undionly.kpxe (BIOS PXE), ipxe.lkrn (BIOS stub, started by syslinux), BUILDINFO.
# Reproducible: fixed SOURCE_DATE_EPOCH (the pin's commit time), fixed GITVERSION, no host paths in the output.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
OUT=${1:?usage: build-ipxe.sh OUTDIR [SRC]}
PIN=$(grep -v '^#' "$HERE/IPXE_COMMIT" | tr -d ' \n')
[[ "$PIN" =~ ^[0-9a-f]{40}$ ]] || { echo "build-ipxe: bad pin '$PIN'" >&2; exit 1; }
mkdir -p "$OUT"
SRC=${2:-$OUT/.src}
if [ ! -d "$SRC/.git" ]; then
  git init -q "$SRC"
  git -C "$SRC" fetch -q --depth 1 https://github.com/ipxe/ipxe.git "$PIN"
  git -C "$SRC" -c advice.detachedHead=false checkout -q FETCH_HEAD
fi
got=$(git -C "$SRC" rev-parse HEAD)
[ "$got" = "$PIN" ] || { echo "build-ipxe: REFUSED: source is $got, the pin is $PIN" >&2; exit 1; }
git -C "$SRC" diff --quiet HEAD -- || git -C "$SRC" checkout -q -- .
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$SRC" log -1 --format=%ct)}
mkdir -p "$SRC/src/config/local"
for f in general console branding; do cp "$HERE/config/$f.h" "$SRC/src/config/local/$f.h"; done
cp "$HERE/embed.ipxe" "$SRC/src/hx-embed.ipxe"
J=${JOBS:-$(nproc)}
M=(make -C "$SRC/src" -j"$J" EMBED=hx-embed.ipxe GITVERSION="$PIN" SOURCE_DATE_EPOCH="$SOURCE_DATE_EPOCH" NO_WERROR=1)
# the BIOS stick binary first, with hxnextdrive=0x81 (started by syslinux from the stick = BIOS disk 0x80: "next device" = 0x81)
{ head -1 "$HERE/embed.ipxe"; echo "set hxnextdrive 0x81"; tail -n +2 "$HERE/embed.ipxe"; } > "$SRC/src/hx-embed-usb.ipxe"
"${M[@]/EMBED=hx-embed.ipxe/EMBED=hx-embed-usb.ipxe}" bin/ipxe.lkrn >"$OUT/build.log" 2>&1 || { tail -40 "$OUT/build.log" >&2; exit 1; }
cp "$SRC/src/bin/ipxe.lkrn" "$OUT/"
"${M[@]}" bin-x86_64-efi/ipxe.efi bin-x86_64-efi/snponly.efi bin/undionly.kpxe >>"$OUT/build.log" 2>&1 || { tail -40 "$OUT/build.log" >&2; exit 1; }
cp "$SRC/src/bin-x86_64-efi/ipxe.efi" "$SRC/src/bin-x86_64-efi/snponly.efi" "$SRC/src/bin/undionly.kpxe" "$OUT/"
# the EFI binaries (stored uncompressed) must carry the embedded script and their SBAT product line (BIOS images are
# LZMA-compressed: the QEMU smoke test proves their script by running it)
for b in ipxe.efi snponly.efi; do
  grep -a -q '/ni/v1/boot.ipxe' "$OUT/$b" || { echo "build-ipxe: $b lacks the embedded script" >&2; exit 1; }
  grep -a -q 'ipxe.horcrux,1' "$OUT/$b" || { echo "build-ipxe: $b has no SBAT line ipxe.horcrux,1" >&2; exit 1; }
done
{ echo "ipxe_commit=$PIN"; echo "source_date_epoch=$SOURCE_DATE_EPOCH"; echo "gcc=$(gcc -dumpfullversion)"; echo "binutils=$(ld --version | head -1)"
  (cd "$OUT" && sha256sum ipxe.efi snponly.efi undionly.kpxe ipxe.lkrn); } > "$OUT/BUILDINFO"
cat "$OUT/BUILDINFO"
# TEST_APPS=1: two throw-away iPXE builds for the QEMU smoke test (never shipped): the "next boot device" a stub must fall
# through to (prints HXNI-NEXT-DEVICE-REACHED and powers off), as an EFI app and as a BIOS-bootable disk image
if [ "${TEST_APPS:-0}" = 1 ]; then
  mkdir -p "$OUT/test"
  printf '#!ipxe\necho HXNI-NEXT-DEVICE-REACHED (the firmware booted the next device)\nsleep 2\npoweroff\n' > "$SRC/src/hx-next.ipxe"
  "${M[@]/EMBED=hx-embed.ipxe/EMBED=hx-next.ipxe}" bin-x86_64-efi/ipxe.efi bin/ipxe.usb >>"$OUT/build.log" 2>&1 || { tail -40 "$OUT/build.log" >&2; exit 1; }
  cp "$SRC/src/bin-x86_64-efi/ipxe.efi" "$OUT/test/next.efi"; cp "$SRC/src/bin/ipxe.usb" "$OUT/test/next.usb"
  grep -a -q HXNI-NEXT-DEVICE-REACHED "$OUT/test/next.efi" || { echo "build-ipxe: test app lacks its script" >&2; exit 1; }
fi
