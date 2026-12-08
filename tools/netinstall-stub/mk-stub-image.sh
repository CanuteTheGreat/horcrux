#!/bin/bash
# mk-stub-image.sh BINDIR OUTDIR
#   BINDIR = build-ipxe.sh output (ipxe.efi snponly.efi undionly.kpxe ipxe.lkrn BUILDINFO). Runs INSIDE the stub toolbox image.
#   Signs the EFI iPXE binaries with OUR Secure Boot key (the one the ISOs use; users enroll it once in MokManager) and builds:
#     OUTDIR/horcrux-netinstall-stub.img   40 MiB hybrid BIOS + UEFI USB image: MBR (syslinux mbr.bin, one active FAT32
#        partition labelled HXNETSTUB): EFI/BOOT/BOOTX64.EFI = Fedora's Microsoft-signed shim, EFI/BOOT/grubx64.efi = our signed
#        native-driver iPXE (shim's second stage), EFI/BOOT/mmx64.efi = MokManager, ENROLL_THIS_KEY_IN_MOKMANAGER.cer;
#        BIOS: syslinux -> ipxe.lkrn. No secret, no address, no machine name anywhere on it.
#     OUTDIR/horcrux-netinstall-boot-x86_64.tar   what the netinstall server serves: shimx64.efi mmx64.efi grubx64.efi
#        (= signed snponly.efi: firmware PXE -> TFTP shim -> TFTP grubx64.efi) ipxe.efi (signed native) undionly.kpxe ipxe.lkrn
#        horcrux-netinstall-stub.img ENROLL_THIS_KEY_IN_MOKMANAGER.cer BUILDINFO SHA256SUMS
#     OUTDIR/unsigned-stub.img   the same image with the UNSIGNED iPXE (reproducibility check: signatures carry no fixed bytes)
# Env: SECUREBOOT_SIGNING_KEY (PEM text) or SECUREBOOT_KEY_FILE; SECUREBOOT_CERT_FILE (default: the project certificate
#      build/live-iso/common/boot/secureboot/signing.crt). No key = unsigned artifacts (BUILDINFO says signed=no; never published).
#      SOURCE_DATE_EPOCH (default: from BUILDINFO) fixes every timestamp.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
BIN=${1:?usage: mk-stub-image.sh BINDIR OUTDIR}; OUT=${2:?usage: mk-stub-image.sh BINDIR OUTDIR}
SHIM=${SHIM_DIR:-/usr/share/shim}
MBR=${SYSLINUX_MBR:-/usr/share/syslinux/mbr.bin}
for f in ipxe.efi snponly.efi undionly.kpxe ipxe.lkrn BUILDINFO; do [ -f "$BIN/$f" ] || { echo "mk-stub: $BIN/$f missing" >&2; exit 1; }; done
[ -f "$SHIM/BOOTX64.EFI" ] && [ -f "$SHIM/mmx64.efi" ] || { echo "mk-stub: no shim in $SHIM (sys-boot/shim)" >&2; exit 1; }
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(sed -n 's/^source_date_epoch=//p' "$BIN/BUILDINFO")}
export TZ=UTC LC_ALL=C
mkdir -p "$OUT"
W=$(mktemp -d); trap 'rm -rf "$W"' EXIT; chmod 700 "$W"
CERT=${SECUREBOOT_CERT_FILE:-$REPO/build/live-iso/common/boot/secureboot/signing.crt}
signed=no
if [ -n "${SECUREBOOT_SIGNING_KEY:-}" ]; then ( umask 077; printf '%s\n' "$SECUREBOOT_SIGNING_KEY" > "$W/key.pem" ); elif [ -n "${SECUREBOOT_KEY_FILE:-}" ]; then install -m 600 "$SECUREBOOT_KEY_FILE" "$W/key.pem"; fi
unset SECUREBOOT_SIGNING_KEY
mkdir -p "$W/u" "$W/s"
cp "$BIN"/ipxe.efi "$BIN"/snponly.efi "$W/u/"
if [ -s "$W/key.pem" ]; then
  [ "$(openssl x509 -in "$CERT" -noout -pubkey | sha256sum)" = "$(openssl pkey -in "$W/key.pem" -pubout | sha256sum)" ] \
    || { echo "mk-stub: the signing key does not match $CERT" >&2; exit 1; }
  for b in ipxe.efi snponly.efi; do
    sbsign --key "$W/key.pem" --cert "$CERT" --output "$W/s/$b" "$W/u/$b" >/dev/null 2>&1 || { echo "mk-stub: sbsign $b failed" >&2; exit 1; }
    sbverify --cert "$CERT" "$W/s/$b" >/dev/null || { echo "mk-stub: $b does not verify after signing" >&2; exit 1; }
  done
  signed=yes
else
  echo "mk-stub: no Secure Boot key: UNSIGNED stub (boots only with Secure Boot off; never published)" >&2
  cp "$W/u"/*.efi "$W/s/"
fi
rm -f "$W/key.pem"
openssl x509 -in "$CERT" -outform DER -out "$W/cert.der"

# one image: <img> <ipxe.efi to use as grubx64.efi>
mkimg() {
  local img=$1 ipxe=$2 t="$W/tree" p="$W/part.img" f
  rm -rf "$t" "$p"; mkdir -p "$t/EFI/BOOT" "$t/syslinux"
  cp "$SHIM/BOOTX64.EFI" "$t/EFI/BOOT/BOOTX64.EFI"; cp "$ipxe" "$t/EFI/BOOT/grubx64.efi"; cp "$SHIM/mmx64.efi" "$t/EFI/BOOT/mmx64.efi"
  cp "$W/cert.der" "$t/ENROLL_THIS_KEY_IN_MOKMANAGER.cer"; cp "$BIN/ipxe.lkrn" "$t/ipxe.lkrn"
  printf 'DEFAULT hx\nPROMPT 0\nTIMEOUT 0\nLABEL hx\n  KERNEL /ipxe.lkrn\n' > "$t/syslinux/syslinux.cfg"
  cat > "$t/README.TXT" <<'TXT'
Horcrux netinstall boot stub (generic, the same for every machine; holds no secret and no machine name).
On boot it brings up a wired NIC by DHCP and asks the Horcrux netinstall server on this network what to do with this machine
(identified by its firmware DMI strings). Not armed for a reinstall, no server, no wired network: it exits and the firmware
boots the next device (the local disk), so it can stay plugged in. Wi-Fi is not supported.
Secure Boot: enroll ENROLL_THIS_KEY_IN_MOKMANAGER.cer once in MokManager (or boot with Secure Boot off).
TXT
  find "$t" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
  # 40 MiB disk, partition 1 = LBA 2048 .. end, FAT32 (smallest valid FAT32 with 512-byte clusters is ~32.5 MiB)
  local total=$((40 * 1024 * 1024 / 512)) start=2048; local n=$((total - start))
  truncate -s $((n * 512)) "$p"
  mkfs.fat -F 32 -s 1 -S 512 -n HXNETSTUB -i 48584e53 --invariant -h $start "$p" >/dev/null
  # mtools: files with their (fixed) mtime; directories first
  export MTOOLS_SKIP_CHECK=1
  mmd -i "$p" ::EFI ::EFI/BOOT ::syslinux
  for f in EFI/BOOT/BOOTX64.EFI EFI/BOOT/grubx64.efi EFI/BOOT/mmx64.efi ENROLL_THIS_KEY_IN_MOKMANAGER.cer ipxe.lkrn README.TXT syslinux/syslinux.cfg; do
    mcopy -m -i "$p" "$t/$f" "::$f"
  done
  syslinux --install --directory /syslinux "$p"
  # MBR: syslinux boot code + one active FAT32 (LBA) partition
  truncate -s 0 "$img"; truncate -s $((total * 512)) "$img"
  dd if="$MBR" of="$img" bs=440 count=1 conv=notrunc status=none
  python3 - "$img" "$start" "$n" <<'PY'
import struct, sys
img, start, n = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
with open(img, "r+b") as f:
    f.seek(440); f.write(struct.pack("<IH", 0x48584e53, 0))                      # disk signature (fixed)
    f.write(bytes([0x80, 0xfe, 0xff, 0xff, 0x0c, 0xfe, 0xff, 0xff]) + struct.pack("<II", start, n))
    f.write(bytes(48)); f.write(b"\x55\xaa")
PY
  dd if="$p" of="$img" bs=512 seek=$start conv=notrunc status=none
}
mkimg "$OUT/horcrux-netinstall-stub.img" "$W/s/ipxe.efi"
mkimg "$OUT/unsigned-stub.img" "$W/u/ipxe.efi"

P="$W/pay"; mkdir -p "$P"
cp "$SHIM/BOOTX64.EFI" "$P/shimx64.efi"; cp "$SHIM/mmx64.efi" "$P/mmx64.efi"
cp "$W/s/snponly.efi" "$P/grubx64.efi"; cp "$W/s/ipxe.efi" "$P/ipxe.efi"
cp "$BIN/undionly.kpxe" "$BIN/ipxe.lkrn" "$P/"; cp "$W/cert.der" "$P/ENROLL_THIS_KEY_IN_MOKMANAGER.cer"
cp "$OUT/horcrux-netinstall-stub.img" "$P/"
{ cat "$BIN/BUILDINFO" | grep -v '  '; echo "signed=$signed"; echo "cert_sha256=$(openssl x509 -in "$CERT" -noout -fingerprint -sha256 | cut -d= -f2)"
  echo "shim_sha256=$(sha256sum "$SHIM/BOOTX64.EFI" | cut -d' ' -f1)"; } > "$P/BUILDINFO"
(cd "$P" && sha256sum $(ls | grep -v SHA256SUMS) > SHA256SUMS)
find "$P" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner --format=gnu -C "$P" -cf "$OUT/horcrux-netinstall-boot-x86_64.tar" .
cp "$P/BUILDINFO" "$P/SHA256SUMS" "$OUT/"
(cd "$OUT" && sha256sum horcrux-netinstall-boot-x86_64.tar horcrux-netinstall-stub.img unsigned-stub.img)
