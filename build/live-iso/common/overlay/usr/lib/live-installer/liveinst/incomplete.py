"""Interrupted-installation marker (installer QA 2026-12-18, H-30/H-31/H-32 and Patronus P-22).

A power cut or reset while the installer partitions the disk, copies the system or writes the boot loader used to leave a disk that is
partitioned but cannot boot: the firmware says nothing (BIOS: "Booting from Hard Disk..." and a hang), and the next ISO boot listed the
leftover partitions as if they were data. Nothing said "this install was never finished".

The installer now makes the half-installed state visible, on the disk itself, from the moment it has created the partition table:

* the 440 byte boot-code area of the first sector (a GPT disk keeps only its protective partition table behind it) gets a tiny real-mode
  program that prints the notice on the screen (int 10h) AND on COM1 (int 14h), then halts. A BIOS machine therefore says what happened
  instead of hanging; grub-install overwrites it with the real boot code, so the installer parks the real code and puts the notice back
  until the very last step of the install;
* on a UEFI machine the ESP gets a small GRUB image that prints the same notice (best effort: some firmware shows its own menu first);
* the next time the installer runs (ISO boot) `is_interrupted(disk)` finds the notice token in that sector and the disk screen says exactly
  what to do;
* the finished install is marked by `/boot/.horcrux-installed` (read by the ISO's GRUB menu: it boots the installed disk by default when the
  install medium is left in, H-21).
"""
import os

TOKEN = b"[INSTALL-INCOMPLETE]"
DONE_FILE = ".horcrux-installed"          # at the root of /boot, written as the last act of a finished install
CODE_LEN = 440                              # boot-code area of the MBR/protective MBR (the partition table starts at 446)
PARK = "/run/live-installer-bootcode-%s"   # saved real boot code of a disk while the notice is back in place

NOTICE = ("The installation of this computer was NOT finished (power cut or reset during the install).\r\n"
          "This disk is not bootable. Start the computer from the install medium again, run the installer\r\n"
          "and select this disk: the install starts from scratch and erases the disk.\r\n")


def stub():
    """real-mode boot sector code: initialise COM1, print NOTICE on screen and serial line, halt. Returns exactly CODE_LEN bytes."""
    msg = (b"\r\n" + TOKEN + b" " + NOTICE.encode() + b"\0")
    code = bytes([
        0xFA,                    # cli
        0x31, 0xC0,              # xor ax,ax
        0x8E, 0xD8,              # mov ds,ax
        0x8E, 0xC0,              # mov es,ax
        0x8E, 0xD0,              # mov ss,ax
        0xBC, 0x00, 0x7C,        # mov sp,0x7c00
        0xFB,                    # sti
        0xB4, 0x00, 0xB0, 0xE3,  # mov ah,0 ; mov al,0xE3  (COM1 9600 8N1)
        0x31, 0xD2,              # xor dx,dx
        0xCD, 0x14,              # int 0x14
        0xBE, 0x32, 0x7C,        # mov si,0x7c32 (message)
        0xFC,                    # cld
        0xAC,                    # next: lodsb
        0x08, 0xC0,              # or al,al
        0x74, 0x11,              # jz done
        0x50,                    # push ax
        0xB4, 0x0E, 0xBB, 0x07, 0x00,   # mov ah,0x0e ; mov bx,7
        0xCD, 0x10,              # int 0x10 (screen)
        0x58,                    # pop ax
        0xB4, 0x01,              # mov ah,1
        0x31, 0xD2,              # xor dx,dx
        0xCD, 0x14,              # int 0x14 (serial)
        0xEB, 0xEA,              # jmp next
        0xF4,                    # done: hlt
        0xEB, 0xFD,              # jmp done
    ])
    assert len(code) == 0x32, len(code)
    out = code + msg
    assert len(out) <= CODE_LEN, len(out)
    return out.ljust(CODE_LEN, b"\0")


def _disks(inst):
    return list((getattr(inst, "c", None) or {}).get("disks") or [])


def read_code(disk):
    try:
        with open(disk, "rb") as f:
            return f.read(CODE_LEN)
    except OSError:
        return b""


def is_interrupted(disk):
    """True when the first sector of `disk` carries the notice written by an installer that never finished"""
    return TOKEN in read_code(disk)


def _write_code(disk, data):
    with open(disk, "r+b") as f:
        f.seek(0)
        f.write(data.ljust(CODE_LEN, b"\0")[:CODE_LEN])
        f.flush()
        os.fsync(f.fileno())


def mark(inst, disks=None):
    """called right after the partition table exists: the disk now says 'install not finished' until finish() clears it"""
    for d in (disks or _disks(inst)):
        try:
            _write_code(d, stub())
            inst.log(f"{d}: marked as 'installation not finished' (removed when the install completes)")
        except OSError as e:
            inst.log(f"warning: could not mark {d} as not finished: {e}")


def release(inst):
    """BIOS, right before grub-install: grub-bios-setup keeps boot code that is already in the first sector (measured: with the notice there,
    grub-install says 'Installation finished' and the disk still carries the notice, not GRUB), so the notice is zeroed first and park() puts it
    back as soon as GRUB's own code is written (a few seconds)."""
    for d in _disks(inst):
        try:
            if is_interrupted(d):
                _write_code(d, b"")
        except OSError as e:
            inst.log(f"warning: could not release the boot sector of {d} for grub-install: {e}")


def park(inst):
    """after grub-install (BIOS): keep the real boot code in /run and put the notice back, so a cut before the last step still says so"""
    for d in _disks(inst):
        try:
            real = read_code(d)
            if not real or is_interrupted(d):
                continue
            with open(PARK % os.path.basename(d), "wb") as f:
                f.write(real)
            _write_code(d, stub())
        except OSError as e:
            inst.log(f"warning: could not park the boot code of {d}: {e}")


def clear(inst):
    """the install is complete: restore the parked boot code (BIOS) or zero the notice (UEFI) and write the 'installed' marker"""
    for d in _disks(inst):
        try:
            pk = PARK % os.path.basename(d)
            if os.path.exists(pk):
                with open(pk, "rb") as f:
                    _write_code(d, f.read())
                os.unlink(pk)
            elif is_interrupted(d):
                _write_code(d, b"")
        except OSError as e:
            inst.log(f"warning: could not clear the 'not finished' mark of {d}: {e}")


def esp_notice_cfg(title):
    return ("set timeout=-1\nterminal_input console\nterminal_output console\n"
            "if serial --unit=0 --speed=115200; then terminal_input console serial; terminal_output console serial; fi\n"
            + "".join(f"echo '{l}'\n" for l in (TOKEN.decode() + " " + title + ": " + NOTICE.replace("\r", "")).splitlines())
            + "sleep --verbose 86400\n")


def esp_notice(inst, esp_mount):
    """UEFI: a GRUB image that prints the notice, as the removable-media loader of the (still empty) ESP; grub-install --removable replaces it"""
    from . import arch
    b = arch.boot()
    import tempfile
    try:
        fd, cfg = tempfile.mkstemp(prefix="hx-notice-", suffix=".cfg")
        with os.fdopen(fd, "w") as f:
            f.write(esp_notice_cfg(inst.p["title"]))
        os.makedirs(f"{esp_mount}/EFI/BOOT", exist_ok=True)
        rc = inst.run(["grub-mkstandalone", "-O", b["efi_target"], "-o", f"{esp_mount}/EFI/BOOT/{b['efi_file']}",
                       f"boot/grub/grub.cfg={cfg}"], check=False)
        if rc != 0:
            inst.log("warning: could not write the 'not finished' notice loader to the ESP")
        os.unlink(cfg)
    except OSError as e:
        inst.log(f"warning: ESP notice not written: {e}")


def write_done_marker(inst):
    """/boot/.horcrux-installed: the install reached its last step (the ISO's GRUB menu boots such a disk by default)"""
    try:
        with open(os.path.join(getattr(inst, "target", "/mnt/target"), "boot", DONE_FILE), "w") as f:
            f.write("complete\n")
    except OSError as e:
        inst.log(f"warning: could not write /boot/{DONE_FILE}: {e}")


def disk_note(disk):
    """text for the disk screen about a disk that holds an unfinished install ('' otherwise)"""
    if not is_interrupted(disk["path"]):
        return ""
    return (f"{disk['path']} holds an installation that was NOT finished (power cut or reset). It cannot boot. "
            "Select it and install again: the disk is erased and the install starts from scratch.")
