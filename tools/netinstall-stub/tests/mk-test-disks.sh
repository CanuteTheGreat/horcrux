#!/bin/bash
# mk-test-disks.sh TESTBIN OUT: the throw-away "next boot device" disks of the QEMU smoke test (never shipped)
#   OUT/next-efi.img  MBR + FAT, EFI/BOOT/BOOTX64.EFI = TESTBIN/next.efi (prints HXNI-NEXT-DEVICE-REACHED)
#   OUT/next.usb      TESTBIN/next.usb (iPXE's own BIOS-bootable disk image with the same script)
set -euo pipefail
B=${1:?}; O=${2:?}; mkdir -p "$O"
p=$(mktemp); truncate -s $((15 * 1024 * 1024)) "$p"
mkfs.fat -F 16 -n HXNEXT -h 2048 "$p" >/dev/null
export MTOOLS_SKIP_CHECK=1
mmd -i "$p" ::EFI ::EFI/BOOT; mcopy -i "$p" "$B/next.efi" ::EFI/BOOT/BOOTX64.EFI
truncate -s $((16 * 1024 * 1024)) "$O/next-efi.img"
python3 - "$O/next-efi.img" <<'PY'
import struct, sys
with open(sys.argv[1], "r+b") as f:
    f.seek(446); f.write(bytes([0, 0xfe, 0xff, 0xff, 0x0e, 0xfe, 0xff, 0xff]) + struct.pack("<II", 2048, 30720)); f.seek(510); f.write(b"\x55\xaa")
PY
dd if="$p" of="$O/next-efi.img" bs=512 seek=2048 conv=notrunc status=none; rm -f "$p"
cp "$B/next.usb" "$O/next.usb"
