#!/usr/bin/env python3
"""mk-answer-stick.py: an unattended-install USB stick image for ONE machine (or, with --multi-machine, several), built from the published (signed) ISOs, unmodified.

    mk-answer-stick.py --out tablet.img --iso xfce=horcrux-xfce-openrc-daily-x86_64.iso --machine tablet:xfce=machines/tablet

Default: exactly one --machine per stick, so a stick carries only that machine's disk passphrase and hashes, and only the ISO it
installs (an --iso no machine uses is refused). --multi-machine allows several machines (and editions) on one stick:

    mk-answer-stick.py --multi-machine --out stick.img \\
        --iso xfce=horcrux-xfce-openrc-daily-x86_64.iso --iso gnome=horcrux-gnome-light-openrc-daily-x86_64.iso \\
        --machine tablet:xfce=machines/tablet --machine laptop:gnome=machines/laptop

Each machine directory holds answer.toml (with a [match] table: docs/ISO-INSTALL.md "One stick for several machines") and optionally
profile/ (its machine-profile bundle; the answer file then says [profile] source = "/run/answers-media/profile").

Image layout (GPT, UEFI; every partition 1 MiB aligned):
  1  EFI system partition (label EFIBOOT): shim (Microsoft-signed) -> the image's signed GRUB (reads the grub.cfg next to itself) -> the ISO's signed kernel,
     so Secure Boot on (key enrolled once) and off both work. grub.cfg reads the machine's SMBIOS strings, picks the machine's entry,
     boots its image's "Automated install" kernel line (root=live:UUID=, since every image carries the same volume label) after a short
     timeout; an unknown machine gets a message and GRUB halts it; a machine whose entry was consumed (INSTALLED marker) boots
     its installed disk (boot.cfg written by the installer: the installed ESP's grub.cfg, by UUID), else leaves GRUB (`exit`).
  2..n  the ISO9660 file system of each image, byte for byte (partitions marked read-only, hidden, no automount).
  last  <PROJ>-ANSWERS (ext4): machines/<name>/answer.toml + profile/, files 0600 root, directories 0700 (they hold hashes and the disk passphrase).

The installer then checks the machine again with the full [match] (DMI + NIC addresses) and refuses before touching any disk.
Needs: sfdisk, sgdisk, mkfs.vfat, mtools, mke2fs, fakeroot, osirrox (xorriso), unsquashfs, blkid. Runs as an ordinary user (image file only).
BIOS boot is not provided (UEFI machines only).
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

try:
    import tomllib
except ImportError:            # Python < 3.11
    import tomli as tomllib

MIB = 1 << 20
# GRUB `smbios` (type, string offset) for the DMI keys the installer's [match] knows; product_uuid has no string form there
GRUB_DMI = {"sys_vendor": (1, 4), "product_name": (1, 5), "product_version": (1, 6), "product_serial": (1, 7), "product_sku": (1, 0x19),
            "product_family": (1, 0x1a), "board_vendor": (2, 4), "board_name": (2, 5), "board_serial": (2, 7), "chassis_vendor": (3, 4),
            "chassis_serial": (3, 7)}
NAME_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,30}$")


def run(argv, **kw):
    return subprocess.run(argv, check=True, capture_output=True, text=True, **kw).stdout


def die(msg):
    sys.exit("mk-answer-stick: " + msg)


def iso_info(path, tmp):
    """ISO9660 partition (offset/size inside the hybrid image), volume UUID, project name and the Automated install kernel line"""
    pt = json.loads(run(["sfdisk", "-J", path]))["partitiontable"]
    ssz = pt.get("sectorsize", 512)
    p1 = pt["partitions"][0]
    off, size = p1["start"] * ssz, p1["size"] * ssz
    with open(path, "rb") as f:
        f.seek(off + 32768)
        if f.read(6)[1:6] != b"CD001":
            die(f"{path}: partition 1 is not the ISO9660 file system")
    uuid = run(["blkid", "-p", "-O", str(off), "-s", "UUID", "-o", "value", path]).strip()
    label = run(["blkid", "-p", "-O", str(off), "-s", "LABEL", "-o", "value", path]).strip()
    d = tempfile.mkdtemp(dir=tmp)
    run(["osirrox", "-indev", path, "-extract", "/boot/grub/grub.cfg", d + "/grub.cfg"])
    cfg = open(d + "/grub.cfg").read()
    m = re.search(r'menuentry "[^"]*Automated install[^"]*"[^{]*\{\s*linux\s+(\S+)\s+([^\n]*)\n\s*initrd\s+(\S+)', cfg)
    if not m:
        die(f"{path}: no 'Automated install' entry in /boot/grub/grub.cfg")
    kernel, args, initrd = m.group(1), m.group(2).split(), m.group(3)
    pm = [re.match(r"^(\w+)\.autoinstall=1$", a) for a in args]
    proj = next((x.group(1) for x in pm if x), None)
    if not proj:
        die(f"{path}: the Automated install entry has no <proj>.autoinstall=1")
    args = [f"root=live:UUID={uuid}" if a.startswith("root=live:") else a for a in args]
    return {"path": path, "offset": off, "size": size, "uuid": uuid, "label": label, "proj": proj, "kernel": kernel, "initrd": initrd, "args": args}


def signed_boot_files(iso, tmp, allow_no_smbios=False):
    """shim, the image's signed GRUB (embedded config: `configfile ${cmdpath}/grub.cfg`), MokManager, certificate: from the image's rootfs"""
    d = tempfile.mkdtemp(dir=tmp)
    run(["osirrox", "-indev", iso["path"], "-extract", "/LiveOS/squashfs.img", d + "/sq.img"])
    run(["unsquashfs", "-q", "-n", "-d", d + "/r", d + "/sq.img", "usr/share/live-installer/secureboot"])
    os.unlink(d + "/sq.img")
    sb = d + "/r/usr/share/live-installer/secureboot"
    need = ["shimx64.efi", "grubx64.efi", "mmx64.efi", "ENROLL_THIS_KEY_IN_MOKMANAGER.cer"]
    miss = [n for n in need if not os.path.exists(os.path.join(sb, n))]
    if miss:
        die(f"{iso['path']}: the image has no signed boot chain ({', '.join(miss)} missing in /usr/share/live-installer/secureboot)")
    g = open(os.path.join(sb, "grubx64.efi"), "rb").read()
    if b"configfile ${cmdpath}/grub.cfg" not in g:
        die(f"{iso['path']}: its installed-system GRUB does not read ${{cmdpath}}/grub.cfg")
    if b"smbios" not in g and not allow_no_smbios:
        die(f"{iso['path']}: its signed GRUB has no smbios module (use an image built with smbios in SB_GRUB_MODS)")
    return sb


def grub_quote(s):
    if not re.match(r"^[\x20-\x7e]*$", s) or any(c in s for c in '"\\$`'):
        die(f"DMI value {s!r}: only printable ASCII without quotes, backslashes, $ or ` can be matched by GRUB")
    return '"' + s + '"'


def grub_cfg(machines, isos, timeout, extra, answers_label, assume=None):
    out = ["# generated by mk-answer-stick.py - one unattended-install stick for several machines (docs/ISO-INSTALL.md)",
           f"set timeout={timeout}", "set timeout_style=menu", "terminal_output console",
           "if serial --unit=0 --speed=115200; then terminal_input console serial; terminal_output console serial; fi",
           f"search --no-floppy --label --set=hx_answers {answers_label}"]
    keys = sorted({k for m in machines for k in m["dmi"]})
    if assume:      # TEST ONLY: images whose GRUB has no smbios; the installer's own [match] still decides
        out.append(f"set hx_machine={assume}")
        machines_sel = []
    else:
        for k in keys:
            t, o = GRUB_DMI[k]
            out.append(f"smbios --type {t} --get-string {o} --set hx_{k}")
        out.append('set hx_machine=""')
        machines_sel = machines
    for m in machines_sel:
        cond = [f'[ "$hx_{k}" = {grub_quote(v)} ]' for k, v in sorted(m["dmi"].items())]
        body = f'set hx_machine={m["name"]}'
        for c in reversed(cond):
            body = f"if {c}; then {body}; fi"
        out.append(body)
    out += ['if [ -z "$hx_machine" ]; then',
            '    echo "This stick does not install this machine (no entry matches its SMBIOS strings). Nothing was written."',
            '    echo "Powering off in 30 seconds."',
            "    sleep 30",
            "    halt",
            "fi",
            'if [ -f "($hx_answers)/machines/$hx_machine/INSTALLED" ]; then',
            '    echo "$hx_machine is already installed from this stick: starting the installed system from its own disk."',
            "    sleep 3",
            # the installer's boot.cfg runs the installed ESP's grub.cfg (by UUID); `exit` alone is not enough: some firmware (OVMF) shows its
            # setup menu when a boot loader returns instead of trying the next boot entry
            '    if [ -f "($hx_answers)/machines/$hx_machine/boot.cfg" ]; then source "($hx_answers)/machines/$hx_machine/boot.cfg"; fi',
            "    exit",
            "fi"]
    for m in machines:
        iso = isos[m["iso"]]
        args = " ".join(iso["args"] + extra)
        out += [f'if [ "$hx_machine" = {m["name"]} ]; then',
                f'    menuentry "Install {m["name"]} unattended ({m["iso"]} image, ERASES its internal disk)" --id install {{',
                f"        search --no-floppy --fs-uuid --set=root {iso['uuid']}",
                f"        linux {iso['kernel']} {args}",
                f"        initrd {iso['initrd']}",
                "    }",
                "fi"]
    out += ['menuentry "Power off" --id off {', "    halt", "}",
            'menuentry "Leave the stick (firmware boots the next device)" --id leave {', "    exit", "}",
            "set default=install", ""]
    return "\n".join(out)


def load_machine(spec):
    m = re.match(r"^([^:=]+):([^=]+)=(.+)$", spec)
    if not m:
        die(f"--machine {spec!r}: want NAME:ISOKEY=DIR")
    name, key, d = m.groups()
    if not NAME_RE.match(name):
        die(f"machine name {name!r}: lowercase letters, digits and '-' only")
    ans = os.path.join(d, "answer.toml")
    with open(ans, "rb") as f:
        a = tomllib.load(f)
    rule = a.get("match")
    if not isinstance(rule, dict) or not (rule.get("dmi") or rule.get("macs")):
        die(f"{ans}: an answer stick needs a [match] table (dmi and/or macs)")
    dmi = {k: str(v) for k, v in (rule.get("dmi") or {}).items() if k in GRUB_DMI}
    if not dmi:
        die(f"{ans}: [match] dmi needs at least one key GRUB can read ({', '.join(GRUB_DMI)}) to pick the image")
    if not (a.get("media") or {}).get("consume"):
        print(f"note: {name}: [media] consume is not set: its answer file (passphrase, hashes) stays on the stick after the install", file=sys.stderr)
    return {"name": name, "iso": key, "dir": d, "dmi": dmi}


def build_answers(machines, staging, out_img, label):
    os.makedirs(os.path.join(staging, "machines"), mode=0o755)
    for m in machines:
        dst = os.path.join(staging, "machines", m["name"])
        shutil.copytree(m["dir"], dst, symlinks=False)
        for root, dirs, files in os.walk(dst):
            os.chmod(root, 0o700)
            for f in files:
                os.chmod(os.path.join(root, f), 0o600)
    with open(os.path.join(staging, "README.txt"), "w") as f:
        f.write("Unattended-install answers (one entry per machine under machines/). Each entry is deleted by the installer after a\n"
                "successful install of its machine; machines/<name>/INSTALLED is left behind. Made by mk-answer-stick.py.\n")
    used = sum(os.path.getsize(os.path.join(r, f)) for r, _, fs in os.walk(staging) for f in fs)
    size = ((used * 13 // 10 + 24 * MIB) // MIB + 1) * MIB
    with open(out_img, "wb") as f:
        f.truncate(size)
    run(["fakeroot", "sh", "-c", 'chown -R 0:0 "$1" && mke2fs -q -t ext4 -L "$2" -d "$1" -E root_owner=0:0 "$3"', "sh", staging, label, out_img])
    return size


def build_esp(sb, cfg_text, out_img, size=64 * MIB):
    with open(out_img, "wb") as f:
        f.truncate(size)
    run(["mkfs.vfat", "-F", "32", "-n", "EFIBOOT", out_img])
    run(["mmd", "-i", out_img, "::EFI", "::EFI/BOOT"])
    for src, dst in (("shimx64.efi", "EFI/BOOT/BOOTX64.EFI"), ("grubx64.efi", "EFI/BOOT/grubx64.efi"), ("mmx64.efi", "EFI/BOOT/mmx64.efi"),
                     ("ENROLL_THIS_KEY_IN_MOKMANAGER.cer", "ENROLL_THIS_KEY_IN_MOKMANAGER.cer")):
        run(["mcopy", "-i", out_img, os.path.join(sb, src), "::" + dst])
    cfg = out_img + ".grub.cfg"
    open(cfg, "w").write(cfg_text)
    run(["mcopy", "-i", out_img, cfg, "::EFI/BOOT/grub.cfg"])
    os.unlink(cfg)
    return size


def copy_into(dst, offset, src, src_off, size):
    with open(src, "rb") as fi, open(dst, "r+b") as fo:
        fi.seek(src_off)
        fo.seek(offset)
        left = size
        while left:
            b = fi.read(min(left, 8 * MIB))
            if not b:
                die(f"{src}: short read")
            fo.write(b)
            left -= len(b)


def sha256(path, offset=0, size=None):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        f.seek(offset)
        left = size if size is not None else os.path.getsize(path) - offset
        while left:
            b = f.read(min(left, 8 * MIB))
            if not b:
                break
            h.update(b)
            left -= len(b)
    return h.hexdigest()


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--out", required=True)
    ap.add_argument("--iso", action="append", default=[], metavar="KEY=ISO", help="a published image (repeatable)")
    ap.add_argument("--machine", action="append", default=[], metavar="NAME:KEY=DIR",
                    help="the machine entry (exactly one, unless --multi-machine)")
    ap.add_argument("--multi-machine", action="store_true", help="allow several --machine entries on one stick (every machine's "
                    "passphrase and hashes then travel on the same stick until each is consumed)")
    ap.add_argument("--timeout", type=int, default=3, help="seconds the menu waits before the machine's install starts (default 3)")
    ap.add_argument("--arg", action="append", default=[], help="extra kernel argument for every install entry")
    ap.add_argument("--assume-machine", metavar="NAME", help="TEST ONLY: skip the SMBIOS pick in GRUB and boot NAME's entry (images "
                    "whose GRUB has no smbios); the installer's [match] still refuses a wrong machine")
    ap.add_argument("--no-reboot", action="store_true", help="do not add <proj>.autoinstall.after=reboot (the machine powers off when done)")
    a = ap.parse_args(argv)
    if not a.iso or not a.machine:
        die("need at least one --iso and one --machine")
    if len(a.machine) > 1 and not a.multi_machine:
        die(f"{len(a.machine)} --machine entries: a stick holds ONE machine by default (pass --multi-machine to put several on one stick)")
    tmp = tempfile.mkdtemp(prefix="answer-stick-", dir=os.path.dirname(os.path.abspath(a.out)))
    try:
        isos = {}
        for spec in a.iso:
            k, _, p = spec.partition("=")
            if not p or k in isos:
                die(f"--iso {spec!r}: want KEY=ISO, keys unique")
            isos[k] = iso_info(p, tmp)
        uu = [i["uuid"] for i in isos.values()]
        if len(set(uu)) != len(uu):
            die(f"two images share the ISO9660 volume UUID {uu}: root=live:UUID= could boot the wrong one")
        projs = {i["proj"] for i in isos.values()}
        if len(projs) != 1:
            die(f"images of different products on one stick: {sorted(projs)}")
        proj = projs.pop()
        machines = [load_machine(s) for s in a.machine]
        for m in machines:
            if m["iso"] not in isos:
                die(f"machine {m['name']}: no --iso {m['iso']}=...")
        unused = sorted(set(isos) - {m["iso"] for m in machines})
        if unused:
            die(f"--iso {', '.join(unused)}: no machine on this stick uses it")
        names = [m["name"] for m in machines]
        if len(set(names)) != len(names):
            die("machine names must be unique")
        sigs = {}
        for m in machines:
            sigs.setdefault(tuple(sorted(m["dmi"].items())), []).append(m["name"])
        dup = [v for v in sigs.values() if len(v) > 1]
        if dup:
            die(f"machines with identical GRUB-readable DMI strings cannot be told apart at boot: {dup}")
        extra = list(a.arg) + ([] if a.no_reboot else [f"{proj}.autoinstall.after=reboot"])
        label = f"{proj.upper()}-ANSWERS"
        if a.assume_machine and a.assume_machine not in names:
            die(f"--assume-machine {a.assume_machine}: no such machine")
        sb = signed_boot_files(next(iter(isos.values())), tmp, allow_no_smbios=bool(a.assume_machine))
        esp_img, ans_img = os.path.join(tmp, "esp.img"), os.path.join(tmp, "answers.img")
        esp_size = build_esp(sb, grub_cfg(machines, isos, a.timeout, extra, label, a.assume_machine), esp_img)
        ans_size = build_answers(machines, os.path.join(tmp, "answers"), ans_img, label)
        # GPT attribute 63 = "no automount" (udisks honours it: a desktop the stick is written on shows nothing); 60/62 = read-only, hidden
        parts = [("EFI", "ef00", esp_img, 0, esp_size, "63")]
        for k, i in isos.items():
            parts.append((f"ISO-{k}"[:36], "0700", i["path"], i["offset"], i["size"], "60:62:63"))
        parts.append((label, "8300", ans_img, 0, ans_size, "63"))
        off, layout = MIB, []
        for name, typ, src, soff, size, attrs in parts:
            psize = (size + MIB - 1) // MIB * MIB
            layout.append({"name": name, "type": typ, "src": src, "src_off": soff, "size": size, "start": off, "psize": psize, "attrs": attrs})
            off += psize
        total = off + MIB
        with open(a.out, "wb") as f:
            f.truncate(total)
        cmd = ["sgdisk", "-o"]
        for n, p in enumerate(layout, 1):
            cmd += [f"-n{n}:{p['start'] // 512}:{(p['start'] + p['psize']) // 512 - 1}", f"-t{n}:{p['type']}", f"-c{n}:{p['name']}"]
            for bit in (p["attrs"] or "").split(":"):
                if bit:
                    cmd += [f"-A{n}:set:{bit}"]
        run(cmd + [a.out])
        for p in layout:
            copy_into(a.out, p["start"], p["src"], p["src_off"], p["size"])
        man = {"image": os.path.basename(a.out), "size": total, "multi_machine": len(machines) > 1, "sha256": sha256(a.out), "proj": proj,
               "isos": {k: {"file": os.path.basename(i["path"]), "uuid": i["uuid"], "iso_sha256": sha256(i["path"])} for k, i in isos.items()},
               "machines": {m["name"]: {"iso": m["iso"], "dmi": m["dmi"]} for m in machines},
               "partitions": [{"n": n, "name": p["name"], "start": p["start"], "size": p["size"],
                               "sha256": sha256(a.out, p["start"], p["size"])} for n, p in enumerate(layout, 1)]}
        with open(a.out + ".json", "w") as f:
            json.dump(man, f, indent=1)
        with open(a.out + ".sha256", "w") as f:
            f.write(f"{man['sha256']}  {os.path.basename(a.out)}\n")
        print(f"{a.out}: {total // MIB} MiB, sha256 {man['sha256']}")
        for n, p in enumerate(layout, 1):
            print(f"  p{n} {p['name']:<18} {p['psize'] // MIB:>6} MiB")
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
#!/usr/bin/env python3
"""mk-answer-stick.py: ONE unattended-install USB stick image for several machines, built from the published (signed) ISOs, unmodified.

    mk-answer-stick.py --out stick.img \\
        --iso xfce=horcrux-xfce-openrc-daily-x86_64.iso --iso gnome=horcrux-gnome-light-openrc-daily-x86_64.iso \\
        --machine tablet:xfce=machines/tablet --machine laptop:gnome=machines/laptop

Each machine directory holds answer.toml (with a [match] table: docs/ISO-INSTALL.md "One stick for several machines") and optionally
profile/ (its machine-profile bundle; the answer file then says [profile] source = "/run/answers-media/profile").

Image layout (GPT, UEFI; every partition 1 MiB aligned):
  1  EFI system partition (label EFIBOOT): shim (Microsoft-signed) -> the image's signed GRUB (reads the grub.cfg next to itself) -> the ISO's signed kernel,
     so Secure Boot on (key enrolled once) and off both work. grub.cfg reads the machine's SMBIOS strings, picks the machine's entry,
     boots its image's "Automated install" kernel line (root=live:UUID=, since every image carries the same volume label) after a short
     timeout; an unknown machine gets a message and GRUB halts it; a machine whose entry was consumed (INSTALLED marker) boots
     its installed disk (boot.cfg written by the installer: the installed ESP's grub.cfg, by UUID), else leaves GRUB (`exit`).
  2..n  the ISO9660 file system of each image, byte for byte (partitions marked read-only, hidden, no automount).
  last  <PROJ>-ANSWERS (ext4): machines/<name>/answer.toml + profile/, files 0600 root, directories 0700 (they hold hashes and the disk passphrase).

The installer then checks the machine again with the full [match] (DMI + NIC addresses) and refuses before touching any disk.
Needs: sfdisk, sgdisk, mkfs.vfat, mtools, mke2fs, fakeroot, osirrox (xorriso), unsquashfs, blkid. Runs as an ordinary user (image file only).
BIOS boot is not provided (UEFI machines only).
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile

try:
    import tomllib
except ImportError:            # Python < 3.11
    import tomli as tomllib

MIB = 1 << 20
# GRUB `smbios` (type, string offset) for the DMI keys the installer's [match] knows; product_uuid has no string form there
GRUB_DMI = {"sys_vendor": (1, 4), "product_name": (1, 5), "product_version": (1, 6), "product_serial": (1, 7), "product_sku": (1, 0x19),
            "product_family": (1, 0x1a), "board_vendor": (2, 4), "board_name": (2, 5), "board_serial": (2, 7), "chassis_vendor": (3, 4),
            "chassis_serial": (3, 7)}
NAME_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,30}$")


def run(argv, **kw):
    return subprocess.run(argv, check=True, capture_output=True, text=True, **kw).stdout


def die(msg):
    sys.exit("mk-answer-stick: " + msg)


def iso_info(path, tmp):
    """ISO9660 partition (offset/size inside the hybrid image), volume UUID, project name and the Automated install kernel line"""
    pt = json.loads(run(["sfdisk", "-J", path]))["partitiontable"]
    ssz = pt.get("sectorsize", 512)
    p1 = pt["partitions"][0]
    off, size = p1["start"] * ssz, p1["size"] * ssz
    with open(path, "rb") as f:
        f.seek(off + 32768)
        if f.read(6)[1:6] != b"CD001":
            die(f"{path}: partition 1 is not the ISO9660 file system")
    uuid = run(["blkid", "-p", "-O", str(off), "-s", "UUID", "-o", "value", path]).strip()
    label = run(["blkid", "-p", "-O", str(off), "-s", "LABEL", "-o", "value", path]).strip()
    d = tempfile.mkdtemp(dir=tmp)
    run(["osirrox", "-indev", path, "-extract", "/boot/grub/grub.cfg", d + "/grub.cfg"])
    cfg = open(d + "/grub.cfg").read()
    m = re.search(r'menuentry "[^"]*Automated install[^"]*"[^{]*\{\s*linux\s+(\S+)\s+([^\n]*)\n\s*initrd\s+(\S+)', cfg)
    if not m:
        die(f"{path}: no 'Automated install' entry in /boot/grub/grub.cfg")
    kernel, args, initrd = m.group(1), m.group(2).split(), m.group(3)
    pm = [re.match(r"^(\w+)\.autoinstall=1$", a) for a in args]
    proj = next((x.group(1) for x in pm if x), None)
    if not proj:
        die(f"{path}: the Automated install entry has no <proj>.autoinstall=1")
    args = [f"root=live:UUID={uuid}" if a.startswith("root=live:") else a for a in args]
    return {"path": path, "offset": off, "size": size, "uuid": uuid, "label": label, "proj": proj, "kernel": kernel, "initrd": initrd, "args": args}


def signed_boot_files(iso, tmp, allow_no_smbios=False):
    """shim, the image's signed GRUB (embedded config: `configfile ${cmdpath}/grub.cfg`), MokManager, certificate: from the image's rootfs"""
    d = tempfile.mkdtemp(dir=tmp)
    run(["osirrox", "-indev", iso["path"], "-extract", "/LiveOS/squashfs.img", d + "/sq.img"])
    run(["unsquashfs", "-q", "-n", "-d", d + "/r", d + "/sq.img", "usr/share/live-installer/secureboot"])
    os.unlink(d + "/sq.img")
    sb = d + "/r/usr/share/live-installer/secureboot"
    need = ["shimx64.efi", "grubx64.efi", "mmx64.efi", "ENROLL_THIS_KEY_IN_MOKMANAGER.cer"]
    miss = [n for n in need if not os.path.exists(os.path.join(sb, n))]
    if miss:
        die(f"{iso['path']}: the image has no signed boot chain ({', '.join(miss)} missing in /usr/share/live-installer/secureboot)")
    g = open(os.path.join(sb, "grubx64.efi"), "rb").read()
    if b"configfile ${cmdpath}/grub.cfg" not in g:
        die(f"{iso['path']}: its installed-system GRUB does not read ${{cmdpath}}/grub.cfg")
    if b"smbios" not in g and not allow_no_smbios:
        die(f"{iso['path']}: its signed GRUB has no smbios module (use an image built with smbios in SB_GRUB_MODS)")
    return sb


def grub_quote(s):
    if not re.match(r"^[\x20-\x7e]*$", s) or any(c in s for c in '"\\$`'):
        die(f"DMI value {s!r}: only printable ASCII without quotes, backslashes, $ or ` can be matched by GRUB")
    return '"' + s + '"'


def grub_cfg(machines, isos, timeout, extra, answers_label, assume=None):
    out = ["# generated by mk-answer-stick.py - one unattended-install stick for several machines (docs/ISO-INSTALL.md)",
           f"set timeout={timeout}", "set timeout_style=menu", "terminal_output console",
           "if serial --unit=0 --speed=115200; then terminal_input console serial; terminal_output console serial; fi",
           f"search --no-floppy --label --set=hx_answers {answers_label}"]
    keys = sorted({k for m in machines for k in m["dmi"]})
    if assume:      # TEST ONLY: images whose GRUB has no smbios; the installer's own [match] still decides
        out.append(f"set hx_machine={assume}")
        machines_sel = []
    else:
        for k in keys:
            t, o = GRUB_DMI[k]
            out.append(f"smbios --type {t} --get-string {o} --set hx_{k}")
        out.append('set hx_machine=""')
        machines_sel = machines
    for m in machines_sel:
        cond = [f'[ "$hx_{k}" = {grub_quote(v)} ]' for k, v in sorted(m["dmi"].items())]
        body = f'set hx_machine={m["name"]}'
        for c in reversed(cond):
            body = f"if {c}; then {body}; fi"
        out.append(body)
    out += ['if [ -z "$hx_machine" ]; then',
            '    echo "This stick does not install this machine (no entry matches its SMBIOS strings). Nothing was written."',
            '    echo "Powering off in 30 seconds."',
            "    sleep 30",
            "    halt",
            "fi",
            'if [ -f "($hx_answers)/machines/$hx_machine/INSTALLED" ]; then',
            '    echo "$hx_machine is already installed from this stick: starting the installed system from its own disk."',
            "    sleep 3",
            # the installer's boot.cfg runs the installed ESP's grub.cfg (by UUID); `exit` alone is not enough: some firmware (OVMF) shows its
            # setup menu when a boot loader returns instead of trying the next boot entry
            '    if [ -f "($hx_answers)/machines/$hx_machine/boot.cfg" ]; then source "($hx_answers)/machines/$hx_machine/boot.cfg"; fi',
            "    exit",
            "fi"]
    for m in machines:
        iso = isos[m["iso"]]
        args = " ".join(iso["args"] + extra)
        out += [f'if [ "$hx_machine" = {m["name"]} ]; then',
                f'    menuentry "Install {m["name"]} unattended ({m["iso"]} image, ERASES its internal disk)" --id install {{',
                f"        search --no-floppy --fs-uuid --set=root {iso['uuid']}",
                f"        linux {iso['kernel']} {args}",
                f"        initrd {iso['initrd']}",
                "    }",
                "fi"]
    out += ['menuentry "Power off" --id off {', "    halt", "}",
            'menuentry "Leave the stick (firmware boots the next device)" --id leave {', "    exit", "}",
            "set default=install", ""]
    return "\n".join(out)


def load_machine(spec):
    m = re.match(r"^([^:=]+):([^=]+)=(.+)$", spec)
    if not m:
        die(f"--machine {spec!r}: want NAME:ISOKEY=DIR")
    name, key, d = m.groups()
    if not NAME_RE.match(name):
        die(f"machine name {name!r}: lowercase letters, digits and '-' only")
    ans = os.path.join(d, "answer.toml")
    with open(ans, "rb") as f:
        a = tomllib.load(f)
    rule = a.get("match")
    if not isinstance(rule, dict) or not (rule.get("dmi") or rule.get("macs")):
        die(f"{ans}: a multi-machine stick needs a [match] table (dmi and/or macs)")
    dmi = {k: str(v) for k, v in (rule.get("dmi") or {}).items() if k in GRUB_DMI}
    if not dmi:
        die(f"{ans}: [match] dmi needs at least one key GRUB can read ({', '.join(GRUB_DMI)}) to pick the image")
    if not (a.get("media") or {}).get("consume"):
        print(f"note: {name}: [media] consume is not set: its answer file (passphrase, hashes) stays on the stick after the install", file=sys.stderr)
    return {"name": name, "iso": key, "dir": d, "dmi": dmi}


def build_answers(machines, staging, out_img, label):
    os.makedirs(os.path.join(staging, "machines"), mode=0o755)
    for m in machines:
        dst = os.path.join(staging, "machines", m["name"])
        shutil.copytree(m["dir"], dst, symlinks=False)
        for root, dirs, files in os.walk(dst):
            os.chmod(root, 0o700)
            for f in files:
                os.chmod(os.path.join(root, f), 0o600)
    with open(os.path.join(staging, "README.txt"), "w") as f:
        f.write("Unattended-install answers (one entry per machine under machines/). Each entry is deleted by the installer after a\n"
                "successful install of its machine; machines/<name>/INSTALLED is left behind. Made by mk-answer-stick.py.\n")
    used = sum(os.path.getsize(os.path.join(r, f)) for r, _, fs in os.walk(staging) for f in fs)
    size = ((used * 13 // 10 + 24 * MIB) // MIB + 1) * MIB
    with open(out_img, "wb") as f:
        f.truncate(size)
    run(["fakeroot", "sh", "-c", 'chown -R 0:0 "$1" && mke2fs -q -t ext4 -L "$2" -d "$1" -E root_owner=0:0 "$3"', "sh", staging, label, out_img])
    return size


def build_esp(sb, cfg_text, out_img, size=64 * MIB):
    with open(out_img, "wb") as f:
        f.truncate(size)
    run(["mkfs.vfat", "-F", "32", "-n", "EFIBOOT", out_img])
    run(["mmd", "-i", out_img, "::EFI", "::EFI/BOOT"])
    for src, dst in (("shimx64.efi", "EFI/BOOT/BOOTX64.EFI"), ("grubx64.efi", "EFI/BOOT/grubx64.efi"), ("mmx64.efi", "EFI/BOOT/mmx64.efi"),
                     ("ENROLL_THIS_KEY_IN_MOKMANAGER.cer", "ENROLL_THIS_KEY_IN_MOKMANAGER.cer")):
        run(["mcopy", "-i", out_img, os.path.join(sb, src), "::" + dst])
    cfg = out_img + ".grub.cfg"
    open(cfg, "w").write(cfg_text)
    run(["mcopy", "-i", out_img, cfg, "::EFI/BOOT/grub.cfg"])
    os.unlink(cfg)
    return size


def copy_into(dst, offset, src, src_off, size):
    with open(src, "rb") as fi, open(dst, "r+b") as fo:
        fi.seek(src_off)
        fo.seek(offset)
        left = size
        while left:
            b = fi.read(min(left, 8 * MIB))
            if not b:
                die(f"{src}: short read")
            fo.write(b)
            left -= len(b)


def sha256(path, offset=0, size=None):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        f.seek(offset)
        left = size if size is not None else os.path.getsize(path) - offset
        while left:
            b = f.read(min(left, 8 * MIB))
            if not b:
                break
            h.update(b)
            left -= len(b)
    return h.hexdigest()


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--out", required=True)
    ap.add_argument("--iso", action="append", default=[], metavar="KEY=ISO", help="a published image (repeatable)")
    ap.add_argument("--machine", action="append", default=[], metavar="NAME:KEY=DIR", help="a machine entry (repeatable)")
    ap.add_argument("--timeout", type=int, default=3, help="seconds the menu waits before the machine's install starts (default 3)")
    ap.add_argument("--arg", action="append", default=[], help="extra kernel argument for every install entry")
    ap.add_argument("--assume-machine", metavar="NAME", help="TEST ONLY: skip the SMBIOS pick in GRUB and boot NAME's entry (images "
                    "whose GRUB has no smbios); the installer's [match] still refuses a wrong machine")
    ap.add_argument("--no-reboot", action="store_true", help="do not add <proj>.autoinstall.after=reboot (the machine powers off when done)")
    a = ap.parse_args(argv)
    if not a.iso or not a.machine:
        die("need at least one --iso and one --machine")
    tmp = tempfile.mkdtemp(prefix="answer-stick-", dir=os.path.dirname(os.path.abspath(a.out)))
    try:
        isos = {}
        for spec in a.iso:
            k, _, p = spec.partition("=")
            if not p or k in isos:
                die(f"--iso {spec!r}: want KEY=ISO, keys unique")
            isos[k] = iso_info(p, tmp)
        uu = [i["uuid"] for i in isos.values()]
        if len(set(uu)) != len(uu):
            die(f"two images share the ISO9660 volume UUID {uu}: root=live:UUID= could boot the wrong one")
        projs = {i["proj"] for i in isos.values()}
        if len(projs) != 1:
            die(f"images of different products on one stick: {sorted(projs)}")
        proj = projs.pop()
        machines = [load_machine(s) for s in a.machine]
        for m in machines:
            if m["iso"] not in isos:
                die(f"machine {m['name']}: no --iso {m['iso']}=...")
        names = [m["name"] for m in machines]
        if len(set(names)) != len(names):
            die("machine names must be unique")
        sigs = {}
        for m in machines:
            sigs.setdefault(tuple(sorted(m["dmi"].items())), []).append(m["name"])
        dup = [v for v in sigs.values() if len(v) > 1]
        if dup:
            die(f"machines with identical GRUB-readable DMI strings cannot be told apart at boot: {dup}")
        extra = list(a.arg) + ([] if a.no_reboot else [f"{proj}.autoinstall.after=reboot"])
        label = f"{proj.upper()}-ANSWERS"
        if a.assume_machine and a.assume_machine not in names:
            die(f"--assume-machine {a.assume_machine}: no such machine")
        sb = signed_boot_files(next(iter(isos.values())), tmp, allow_no_smbios=bool(a.assume_machine))
        esp_img, ans_img = os.path.join(tmp, "esp.img"), os.path.join(tmp, "answers.img")
        esp_size = build_esp(sb, grub_cfg(machines, isos, a.timeout, extra, label, a.assume_machine), esp_img)
        ans_size = build_answers(machines, os.path.join(tmp, "answers"), ans_img, label)
        # GPT attribute 63 = "no automount" (udisks honours it: a desktop the stick is written on shows nothing); 60/62 = read-only, hidden
        parts = [("EFI", "ef00", esp_img, 0, esp_size, "63")]
        for k, i in isos.items():
            parts.append((f"ISO-{k}"[:36], "0700", i["path"], i["offset"], i["size"], "60:62:63"))
        parts.append((label, "8300", ans_img, 0, ans_size, "63"))
        off, layout = MIB, []
        for name, typ, src, soff, size, attrs in parts:
            psize = (size + MIB - 1) // MIB * MIB
            layout.append({"name": name, "type": typ, "src": src, "src_off": soff, "size": size, "start": off, "psize": psize, "attrs": attrs})
            off += psize
        total = off + MIB
        with open(a.out, "wb") as f:
            f.truncate(total)
        cmd = ["sgdisk", "-o"]
        for n, p in enumerate(layout, 1):
            cmd += [f"-n{n}:{p['start'] // 512}:{(p['start'] + p['psize']) // 512 - 1}", f"-t{n}:{p['type']}", f"-c{n}:{p['name']}"]
            for bit in (p["attrs"] or "").split(":"):
                if bit:
                    cmd += [f"-A{n}:set:{bit}"]
        run(cmd + [a.out])
        for p in layout:
            copy_into(a.out, p["start"], p["src"], p["src_off"], p["size"])
        man = {"image": os.path.basename(a.out), "size": total, "sha256": sha256(a.out), "proj": proj,
               "isos": {k: {"file": os.path.basename(i["path"]), "uuid": i["uuid"], "iso_sha256": sha256(i["path"])} for k, i in isos.items()},
               "machines": {m["name"]: {"iso": m["iso"], "dmi": m["dmi"]} for m in machines},
               "partitions": [{"n": n, "name": p["name"], "start": p["start"], "size": p["size"],
                               "sha256": sha256(a.out, p["start"], p["size"])} for n, p in enumerate(layout, 1)]}
        with open(a.out + ".json", "w") as f:
            json.dump(man, f, indent=1)
        with open(a.out + ".sha256", "w") as f:
            f.write(f"{man['sha256']}  {os.path.basename(a.out)}\n")
        print(f"{a.out}: {total // MIB} MiB, sha256 {man['sha256']}")
        for n, p in enumerate(layout, 1):
            print(f"  p{n} {p['name']:<18} {p['psize'] // MIB:>6} MiB")
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
