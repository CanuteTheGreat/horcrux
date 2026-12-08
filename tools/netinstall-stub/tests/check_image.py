#!/usr/bin/env python3
"""check_image.py STUB.IMG [MDIR-LISTING]: structural check of the netinstall boot stub image (stdlib only).
MBR with boot code + 55AA, exactly one partition: active, type 0x0C (FAT32 LBA), starting at LBA 2048; its FAT32 boot sector has the
volume label HXNETSTUB; the whole image is < 50 MB; the file list (mdir -/ -b, if given) is exactly the expected set: no secret, no
machine name, nothing else can be on a stub."""
import struct
import sys

EXPECTED = {"::/EFI/BOOT/BOOTX64.EFI", "::/EFI/BOOT/grubx64.efi", "::/EFI/BOOT/mmx64.efi", "::/ENROLL_THIS_KEY_IN_MOKMANAGER.cer",
            "::/ipxe.lkrn", "::/README.TXT", "::/syslinux/syslinux.cfg", "::/syslinux/ldlinux.sys", "::/syslinux/ldlinux.c32"}


def problems(img, listing=None):
    p = []
    with open(img, "rb") as f:
        mbr = f.read(512)
        f.seek(0, 2)
        size = f.tell()
        if size >= 50 * 1000 * 1000:
            p.append(f"image is {size} bytes (>= 50 MB)")
        if mbr[510:512] != b"\x55\xaa":
            p.append("no MBR signature")
        if mbr[:440].count(0) == 440:
            p.append("no MBR boot code (BIOS boot impossible)")
        parts = [mbr[446 + 16 * i:462 + 16 * i] for i in range(4)]
        used = [e for e in parts if e[4] != 0]
        if len(used) != 1:
            p.append(f"{len(used)} partitions (want exactly 1)")
            return p
        e = used[0]
        start, n = struct.unpack("<II", e[8:16])
        if e[0] != 0x80:
            p.append("partition 1 is not active (BIOS)")
        if e[4] != 0x0C:
            p.append(f"partition type {e[4]:#x} (want 0x0c FAT32 LBA)")
        if start != 2048 or start + n > size // 512:
            p.append(f"partition at {start}+{n} does not fit")
        f.seek(start * 512)
        bs = f.read(512)
        if bs[82:90] != b"FAT32   ":
            p.append("partition 1 is not FAT32")
        if bs[71:82].rstrip() != b"HXNETSTUB":
            p.append(f"volume label {bs[71:82]!r} (want HXNETSTUB)")
    if listing:
        files = {l.strip() for l in open(listing) if l.strip() and not l.strip().endswith(("/", "/.", "/.."))}
        if files != EXPECTED:
            p.append(f"unexpected files {sorted(files - EXPECTED)}, missing {sorted(EXPECTED - files)}")
    return p


if __name__ == "__main__":
    pr = problems(sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else None)
    for x in pr:
        print("check_image: FAIL " + x)
    if pr:
        sys.exit(1)
    print(f"check_image: OK {sys.argv[1]} (MBR + active FAT32 HXNETSTUB, expected files only)")
