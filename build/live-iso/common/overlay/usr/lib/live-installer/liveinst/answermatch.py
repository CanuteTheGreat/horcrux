"""Hardware-matched answer files: one answers volume (an unattended-install USB stick) for several machines, and a hard refusal on any other machine.

Layout of the <PROJ>-ANSWERS volume (ext4, FAT or ISO9660):

    answer.toml                        one machine, as before (may carry [match]: then it only installs a machine that matches)
    machines/<name>/answer.toml        one per machine, each MUST carry [match]
    machines/<name>/profile/           optional machine-profile bundle of that machine (the answer file says source = "/run/answers-media/profile")
    machines/<name>/INSTALLED          written after a successful install with [media] consume = true (no secrets: the [match] table only)
    machines/<name>/boot.cfg           written with INSTALLED (UEFI): a GRUB snippet that runs the installed disk's own GRUB config (its EFI
                                       system partition by UUID; chainload as a fallback); the stick's GRUB sources it, so a later boot from the stick starts the installed system
                                       even on firmware that shows its setup menu when a boot loader returns (OVMF does)

    [match]                            every criterion given must hold
    dmi = { product_name = "...", sys_vendor = "...", product_serial = "..." }   /sys/class/dmi/id/<key>, compared case- and space-insensitive
    macs = ["aa:bb:cc:dd:ee:ff", ...]   at least ONE of them is the address of a NIC of this machine (wired, Wi-Fi or USB)

    [media]
    consume = true                     after AUTOINSTALL-OK: overwrite and delete this machine's answer file and profile on the volume (they hold the
                                       disk passphrase and password hashes) and leave machines/<name>/INSTALLED; a later boot of the same stick on this
                                       machine then says AUTOINSTALL-ALREADY-INSTALLED and never installs again
    boot_disk_next = true              UEFI: add a firmware boot entry for the installed disk (first in BootOrder) and make it BootNext, so the restart
                                       after the install starts the installed system even when the firmware prefers USB (not on Apple firmware)

Outcomes of select(): None = no machines/ directory and no [match] (unchanged behaviour); a Selection; or an exception:
Refused (no entry matches, more than one matches, an entry without [match]) = the installer must not touch any disk and powers off;
AlreadyInstalled = this machine's entry was consumed by an earlier install.
"""
import glob
import json
import os
import re
import tomllib

DMI = "/sys/class/dmi/id"
NET = "/sys/class/net"
DMI_KEYS = ("sys_vendor", "product_name", "product_version", "product_serial", "product_uuid", "product_family", "product_sku",
            "board_vendor", "board_name", "board_serial", "chassis_vendor", "chassis_serial")
MACHINES = "machines"
MARKER = "INSTALLED"
SELECTED = "/run/live-installer-answers.selected.json"   # which entry was used (device + relative paths), for consume()
MAC_RE = re.compile(r"^[0-9a-f]{2}(:[0-9a-f]{2}){5}$")
ESP_TYPE = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b"


class Refused(Exception):
    """this machine must not be installed from this medium: nothing may be written"""


class AlreadyInstalled(Exception):
    """this machine's entry was consumed by an earlier install from this medium"""


def _rd(p):
    try:
        with open(p) as f:
            return f.read().strip()
    except OSError:
        return None


def identity(dmi=DMI, net=NET):
    """{"dmi": {key: value}, "macs": [...]}: DMI strings of this machine and the (current and permanent) address of every NIC"""
    d = {}
    for k in DMI_KEYS:
        v = _rd(os.path.join(dmi, k))
        if v is not None:
            d[k] = v
    macs = set()
    try:
        names = os.listdir(net)
    except OSError:
        names = []
    for n in names:
        if n == "lo":
            continue
        for f in ("address", "bonding_slave/perm_hwaddr"):
            v = (_rd(os.path.join(net, n, f)) or "").lower()
            if MAC_RE.match(v) and v != "00:00:00:00:00:00":
                macs.add(v)
    return {"dmi": d, "macs": sorted(macs)}


def _norm(s):
    return " ".join(str(s).split()).lower()


def rule_problems(rule):
    """syntax problems of a [match] table (an empty list = usable)"""
    if not isinstance(rule, dict) or not rule:
        return ["[match] is empty"]
    p = [f"unknown [match] key {k!r}" for k in sorted(set(rule) - {"dmi", "macs"})]
    dm, macs = rule.get("dmi", {}), rule.get("macs", [])
    if not isinstance(dm, dict) or not isinstance(macs, list):
        return p + ["[match] dmi must be a table and macs a list"]
    p += [f"unknown [match] dmi key {k!r} (known: {', '.join(DMI_KEYS)})" for k in sorted(set(dm) - set(DMI_KEYS))]
    p += [f"[match] dmi {k} is empty" for k, v in sorted(dm.items()) if not str(v).strip()]
    p += [f"[match] macs: {m!r} is not a MAC address" for m in macs if not MAC_RE.match(str(m).lower())]
    if not dm and not macs:
        p.append("[match] names neither dmi nor macs")
    return p


def match(rule, ident):
    """(ok, reasons): ok when every dmi key equals this machine's value and, if macs is given, one of them is present"""
    probs = rule_problems(rule)
    if probs:
        return False, probs
    why = []
    for k, v in sorted(rule.get("dmi", {}).items()):
        have = ident["dmi"].get(k)
        if have is None or _norm(have) != _norm(v):
            why.append(f"dmi {k} is {have!r}, the entry wants {v!r}")
    macs = {str(m).lower() for m in rule.get("macs", [])}
    if macs and not macs & set(ident["macs"]):
        why.append(f"none of the entry's {len(macs)} MAC address(es) is on this machine")
    return not why, why


def _load(p):
    with open(p, "rb") as f:
        return tomllib.load(f)


class Selection:
    def __init__(self, name, answer, profile, rel, a):
        self.name, self.answer, self.profile, self.rel, self.answers = name, answer, profile, rel, a

    def media(self):
        m = self.answers.get("media", {})
        return m if isinstance(m, dict) else {}


def select(mnt, ident=None, log=print):
    """the answer file for THIS machine on the mounted volume `mnt` (see the module doc for the outcomes)"""
    ident = ident or identity()
    mdir = os.path.join(mnt, MACHINES)
    if os.path.isdir(mdir):
        hits, done, why = [], [], []
        for name in sorted(os.listdir(mdir)):
            d = os.path.join(mdir, name)
            ans, mark = os.path.join(d, "answer.toml"), os.path.join(d, MARKER)
            if not os.path.isdir(d):
                continue
            if not os.path.exists(ans):
                if os.path.exists(mark):
                    try:
                        if match(_load(mark).get("match", {}), ident)[0]:
                            done.append(name)
                    except (OSError, tomllib.TOMLDecodeError):
                        pass
                continue
            try:
                a = _load(ans)
            except (OSError, tomllib.TOMLDecodeError) as e:
                raise Refused(f"machine entry {name}: unreadable answer file ({e})")
            if "match" not in a:
                raise Refused(f"machine entry {name} has no [match] table: a multi-machine medium only installs machines it can identify")
            ok, reasons = match(a["match"], ident)
            if ok:
                hits.append(Selection(name, ans, os.path.join(d, "profile"), f"{MACHINES}/{name}", a))
            else:
                why.append(f"{name}: " + "; ".join(reasons))
        if len(hits) > 1:
            raise Refused("more than one machine entry matches this machine: " + ", ".join(h.name for h in hits))
        if hits:
            log(f"AUTOINSTALL-MATCH machine entry {hits[0].name} matches this machine")
            return hits[0]
        if done:
            raise AlreadyInstalled(f"machine entry {done[0]} was already installed from this medium (its answer file was consumed)")
        raise Refused("no machine entry matches this machine (" + _ident_text(ident) + "): " + (" | ".join(why) or "the medium has no entries left"))
    ans = os.path.join(mnt, "answer.toml")
    if not os.path.exists(ans):
        mark = os.path.join(mnt, MARKER)
        if os.path.exists(mark):
            raise AlreadyInstalled("this medium's answer file was consumed by an earlier install")
        return None
    try:
        a = _load(ans)
    except (OSError, tomllib.TOMLDecodeError):
        return None                 # the normal answer-file parser reports the syntax error
    if "match" in a:
        ok, reasons = match(a["match"], ident)
        if not ok:
            raise Refused("the answer file's [match] does not fit this machine (" + _ident_text(ident) + "): " + "; ".join(reasons))
        log("AUTOINSTALL-MATCH the answer file's [match] fits this machine")
    return Selection("", ans, os.path.join(mnt, "profile"), "", a)


def check_answers(a, ident=None):
    """an answer file from anywhere (kernel arg URL/path): enforce its [match] (raises Refused)"""
    if "match" not in a:
        return
    ok, reasons = match(a["match"], ident or identity())
    if not ok:
        raise Refused("the answer file's [match] does not fit this machine (" + _ident_text(ident or identity()) + "): " + "; ".join(reasons))


def _ident_text(ident):
    d = ident["dmi"]
    return f"vendor {d.get('sys_vendor', '?')!r}, product {d.get('product_name', '?')!r}, {len(ident['macs'])} NIC address(es)"


def remember(dev, sel, path=SELECTED):
    """note which entry of which volume was used (consume() runs after the volume was unmounted)"""
    with open(path, "w") as f:
        json.dump({"device": dev, "rel": sel.rel, "media": sel.media(), "match": sel.answers.get("match", {})}, f)
    os.chmod(path, 0o600)


def selected(path=SELECTED):
    try:
        with open(path) as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def _wipe(p):
    """overwrite a file with zeros before unlinking it (best effort: flash media may keep old blocks)"""
    try:
        n = os.path.getsize(p)
        with open(p, "r+b") as f:
            while n > 0:
                k = min(n, 1 << 20)
                f.write(b"\0" * k)
                n -= k
            f.flush()
            os.fsync(f.fileno())
    except OSError:
        pass
    os.unlink(p)


def _toml_str(s):
    return '"' + str(s).replace("\\", "\\\\").replace('"', '\\"') + '"'


def marker_text(match_tbl, hostname, when):
    out = [f"# written by the installer after a successful install ({when}); the answer file of this entry was deleted",
           f"hostname = {_toml_str(hostname)}", f"installed = {_toml_str(when)}", "", "[match]"]
    if match_tbl.get("macs"):
        out.append("macs = [" + ", ".join(_toml_str(m) for m in match_tbl["macs"]) + "]")
    if match_tbl.get("dmi"):
        out.append("dmi = { " + ", ".join(f"{k} = {_toml_str(v)}" for k, v in sorted(match_tbl["dmi"].items())) + " }")
    return "\n".join(out) + "\n"


UUID_RE = re.compile(r"^[0-9A-Fa-f-]{4,36}$")
BOOT_CFG = "boot.cfg"


def boot_cfg_text(esp_uuid):
    """GRUB snippet (sourced by a multi-machine stick's grub.cfg): chainload the installed disk's removable-path loader"""
    return ("# written by the installer: boot the installed system from its own disk (EFI system partition UUID " + esp_uuid + ")\n"
            'set hx_esp=""\n'
            f"search --no-floppy --fs-uuid --set=hx_esp {esp_uuid}\n"
            'if [ -n "$hx_esp" ]; then\n'
            # the installed system's own GRUB config (written by the installer for its signed GRUB), run by THIS GRUB. Chainloading the
            # installed shim from the stick's shim-loaded GRUB came back to the stick's grubx64.efi (same binary, cmdpath on the stick): a loop
            '    if [ -f "($hx_esp)/EFI/BOOT/grub.cfg" ]; then\n'
            '        set root=$hx_esp\n'
            '        configfile "($hx_esp)/EFI/BOOT/grub.cfg"\n'
            "    fi\n"
            '    if [ -f "($hx_esp)/EFI/BOOT/BOOTX64.EFI" ]; then\n'
            '        chainloader "($hx_esp)/EFI/BOOT/BOOTX64.EFI"\n'
            "        boot\n"
            "    fi\n"
            "fi\n")


def esp_uuid(disks, sh):
    """file-system UUID of the installed EFI system partition (vfat serial, e.g. 7192-A091), else None"""
    esp = esp_of(disks, sh)
    if not esp or len(esp) < 3:
        return None
    rc, out = sh(["blkid", "-s", "UUID", "-o", "value", esp[2]])
    u = (out or "").strip()
    return u if rc == 0 and UUID_RE.match(u) else None


def consume(sh, hostname, log=print, mnt="/run/answers-consume", when=None, state=None, esp_uuid=None):
    """[media] consume = true: delete the used answer file + profile from the volume and leave the INSTALLED marker. Never raises."""
    st = state if state is not None else selected()
    if not st or not st.get("media", {}).get("consume"):
        return False
    import time
    when = when or time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    try:
        os.makedirs(mnt, exist_ok=True)
        if sh(["mount", "-o", "rw", st["device"], mnt])[0] != 0:
            log(f"AUTOINSTALL-CONSUME failed: cannot mount {st['device']} read-write (the answer file is still on the medium)")
            return False
        try:
            base = os.path.join(mnt, st["rel"]) if st["rel"] else mnt
            n = 0
            for p in [os.path.join(base, "answer.toml"), os.path.join(base, "answers.toml")] + \
                    sorted(glob.glob(os.path.join(base, "profile", "**"), recursive=True), reverse=True):
                if os.path.isfile(p) or os.path.islink(p):
                    _wipe(p) if os.path.isfile(p) and not os.path.islink(p) else os.unlink(p)
                    n += 1
                elif os.path.isdir(p):
                    os.rmdir(p)
            if esp_uuid and UUID_RE.match(esp_uuid):
                with open(os.path.join(base, BOOT_CFG), "w") as f:
                    f.write(boot_cfg_text(esp_uuid))
            with open(os.path.join(base, MARKER), "w") as f:
                f.write(marker_text(st.get("match", {}), hostname, when))
            os.sync()
            log(f"AUTOINSTALL-CONSUMED {n} file(s) of entry {st['rel'] or '/'} deleted from the medium; {MARKER} marker written")
            return True
        finally:
            sh(["umount", mnt])
    except Exception as e:  # noqa - the install itself succeeded; never fail it here
        log(f"AUTOINSTALL-CONSUME failed: {e}")
        return False


def esp_of(disks, sh):
    """(disk, partition number, partition device) of the EFI system partition the installer made on the first target disk, else None"""
    for disk in disks:
        rc, out = sh(["lsblk", "-nrpo", "NAME,PARTTYPE", disk])
        if rc != 0:
            continue
        for line in out.splitlines():
            f = line.split()
            if len(f) == 2 and f[1].lower() == ESP_TYPE:
                num = _rd(f"/sys/class/block/{os.path.basename(f[0])}/partition")
                if num and num.isdigit():
                    return disk, int(num), f[0]
    return None


def boot_disk_next(sh, disks, label, log=print, dmi=DMI, efi="/sys/firmware/efi"):
    """UEFI firmware entry for the installed disk's removable path (shim / GRUB), first in BootOrder and BootNext. Never raises."""
    try:
        if not os.path.isdir(efi):
            return False
        if "apple" in (_rd(os.path.join(dmi, "sys_vendor")) or "").lower():
            log("AUTOINSTALL-BOOTNEXT skipped: Apple firmware (the startup disk setting decides; NVRAM is left alone)")
            return False
        esp = esp_of(disks, sh)
        if not esp:
            log("AUTOINSTALL-BOOTNEXT skipped: no EFI system partition found on " + ",".join(disks))
            return False
        rc, out = sh(["efibootmgr", "-c", "-d", esp[0], "-p", str(esp[1]), "-L", label, "-l", "\\EFI\\BOOT\\BOOTX64.EFI"])
        m = re.findall(r"^Boot([0-9A-Fa-f]{4})\*? " + re.escape(label) + r"\b", out or "", re.M)
        if rc != 0 or not m:
            log(f"AUTOINSTALL-BOOTNEXT failed: efibootmgr rc={rc}")
            return False
        rc2, _ = sh(["efibootmgr", "-n", m[-1]])
        log(f"AUTOINSTALL-BOOTNEXT Boot{m[-1]} '{label}' on {esp[0]} partition {esp[1]}: first in BootOrder" + (", BootNext set" if rc2 == 0 else ""))
        return rc2 == 0
    except Exception as e:  # noqa
        log(f"AUTOINSTALL-BOOTNEXT failed: {e}")
        return False
"""Hardware-matched answer files: one answers volume (an unattended-install USB stick) for several machines, and a hard refusal on any other machine.

Layout of the <PROJ>-ANSWERS volume (ext4, FAT or ISO9660):

    answer.toml                        one machine, as before (may carry [match]: then it only installs a machine that matches)
    machines/<name>/answer.toml        one per machine, each MUST carry [match]
    machines/<name>/profile/           optional machine-profile bundle of that machine (the answer file says source = "/run/answers-media/profile")
    machines/<name>/INSTALLED          written after a successful install with [media] consume = true (no secrets: the [match] table only)
    machines/<name>/boot.cfg           written with INSTALLED (UEFI): a GRUB snippet that runs the installed disk's own GRUB config (its EFI
                                       system partition by UUID; chainload as a fallback); the stick's GRUB sources it, so a later boot from the stick starts the installed system
                                       even on firmware that shows its setup menu when a boot loader returns (OVMF does)

    [match]                            every criterion given must hold
    dmi = { product_name = "...", sys_vendor = "...", product_serial = "..." }   /sys/class/dmi/id/<key>, compared case- and space-insensitive
    macs = ["aa:bb:cc:dd:ee:ff", ...]   at least ONE of them is the address of a NIC of this machine (wired, Wi-Fi or USB)

    [media]
    consume = true                     after AUTOINSTALL-OK: overwrite and delete this machine's answer file and profile on the volume (they hold the
                                       disk passphrase and password hashes) and leave machines/<name>/INSTALLED; a later boot of the same stick on this
                                       machine then says AUTOINSTALL-ALREADY-INSTALLED and never installs again
    boot_disk_next = true              UEFI: add a firmware boot entry for the installed disk (first in BootOrder) and make it BootNext, so the restart
                                       after the install starts the installed system even when the firmware prefers USB (not on Apple firmware)

Outcomes of select(): None = no machines/ directory and no [match] (unchanged behaviour); a Selection; or an exception:
Refused (no entry matches, more than one matches, an entry without [match]) = the installer must not touch any disk and powers off;
AlreadyInstalled = this machine's entry was consumed by an earlier install.
"""
import glob
import json
import os
import re
import tomllib

DMI = "/sys/class/dmi/id"
NET = "/sys/class/net"
DMI_KEYS = ("sys_vendor", "product_name", "product_version", "product_serial", "product_uuid", "product_family", "product_sku",
            "board_vendor", "board_name", "board_serial", "chassis_vendor", "chassis_serial")
MACHINES = "machines"
MARKER = "INSTALLED"
SELECTED = "/run/live-installer-answers.selected.json"   # which entry was used (device + relative paths), for consume()
MAC_RE = re.compile(r"^[0-9a-f]{2}(:[0-9a-f]{2}){5}$")
ESP_TYPE = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b"


class Refused(Exception):
    """this machine must not be installed from this medium: nothing may be written"""


class AlreadyInstalled(Exception):
    """this machine's entry was consumed by an earlier install from this medium"""


def _rd(p):
    try:
        with open(p) as f:
            return f.read().strip()
    except OSError:
        return None


def identity(dmi=DMI, net=NET):
    """{"dmi": {key: value}, "macs": [...]}: DMI strings of this machine and the (current and permanent) address of every NIC"""
    d = {}
    for k in DMI_KEYS:
        v = _rd(os.path.join(dmi, k))
        if v is not None:
            d[k] = v
    macs = set()
    try:
        names = os.listdir(net)
    except OSError:
        names = []
    for n in names:
        if n == "lo":
            continue
        for f in ("address", "bonding_slave/perm_hwaddr"):
            v = (_rd(os.path.join(net, n, f)) or "").lower()
            if MAC_RE.match(v) and v != "00:00:00:00:00:00":
                macs.add(v)
    return {"dmi": d, "macs": sorted(macs)}


def _norm(s):
    return " ".join(str(s).split()).lower()


def rule_problems(rule):
    """syntax problems of a [match] table (an empty list = usable)"""
    if not isinstance(rule, dict) or not rule:
        return ["[match] is empty"]
    p = [f"unknown [match] key {k!r}" for k in sorted(set(rule) - {"dmi", "macs"})]
    dm, macs = rule.get("dmi", {}), rule.get("macs", [])
    if not isinstance(dm, dict) or not isinstance(macs, list):
        return p + ["[match] dmi must be a table and macs a list"]
    p += [f"unknown [match] dmi key {k!r} (known: {', '.join(DMI_KEYS)})" for k in sorted(set(dm) - set(DMI_KEYS))]
    p += [f"[match] dmi {k} is empty" for k, v in sorted(dm.items()) if not str(v).strip()]
    p += [f"[match] macs: {m!r} is not a MAC address" for m in macs if not MAC_RE.match(str(m).lower())]
    if not dm and not macs:
        p.append("[match] names neither dmi nor macs")
    return p


def match(rule, ident):
    """(ok, reasons): ok when every dmi key equals this machine's value and, if macs is given, one of them is present"""
    probs = rule_problems(rule)
    if probs:
        return False, probs
    why = []
    for k, v in sorted(rule.get("dmi", {}).items()):
        have = ident["dmi"].get(k)
        if have is None or _norm(have) != _norm(v):
            why.append(f"dmi {k} is {have!r}, the entry wants {v!r}")
    macs = {str(m).lower() for m in rule.get("macs", [])}
    if macs and not macs & set(ident["macs"]):
        why.append(f"none of the entry's {len(macs)} MAC address(es) is on this machine")
    return not why, why


def _load(p):
    with open(p, "rb") as f:
        return tomllib.load(f)


class Selection:
    def __init__(self, name, answer, profile, rel, a):
        self.name, self.answer, self.profile, self.rel, self.answers = name, answer, profile, rel, a

    def media(self):
        m = self.answers.get("media", {})
        return m if isinstance(m, dict) else {}


def select(mnt, ident=None, log=print):
    """the answer file for THIS machine on the mounted volume `mnt` (see the module doc for the outcomes)"""
    ident = ident or identity()
    mdir = os.path.join(mnt, MACHINES)
    if os.path.isdir(mdir):
        hits, done, why = [], [], []
        for name in sorted(os.listdir(mdir)):
            d = os.path.join(mdir, name)
            ans, mark = os.path.join(d, "answer.toml"), os.path.join(d, MARKER)
            if not os.path.isdir(d):
                continue
            if not os.path.exists(ans):
                if os.path.exists(mark):
                    try:
                        if match(_load(mark).get("match", {}), ident)[0]:
                            done.append(name)
                    except (OSError, tomllib.TOMLDecodeError):
                        pass
                continue
            try:
                a = _load(ans)
            except (OSError, tomllib.TOMLDecodeError) as e:
                raise Refused(f"machine entry {name}: unreadable answer file ({e})")
            if "match" not in a:
                raise Refused(f"machine entry {name} has no [match] table: a multi-machine medium only installs machines it can identify")
            ok, reasons = match(a["match"], ident)
            if ok:
                hits.append(Selection(name, ans, os.path.join(d, "profile"), f"{MACHINES}/{name}", a))
            else:
                why.append(f"{name}: " + "; ".join(reasons))
        if len(hits) > 1:
            raise Refused("more than one machine entry matches this machine: " + ", ".join(h.name for h in hits))
        if hits:
            log(f"AUTOINSTALL-MATCH machine entry {hits[0].name} matches this machine")
            return hits[0]
        if done:
            raise AlreadyInstalled(f"machine entry {done[0]} was already installed from this medium (its answer file was consumed)")
        raise Refused("no machine entry matches this machine (" + _ident_text(ident) + "): " + (" | ".join(why) or "the medium has no entries left"))
    ans = os.path.join(mnt, "answer.toml")
    if not os.path.exists(ans):
        mark = os.path.join(mnt, MARKER)
        if os.path.exists(mark):
            raise AlreadyInstalled("this medium's answer file was consumed by an earlier install")
        return None
    try:
        a = _load(ans)
    except (OSError, tomllib.TOMLDecodeError):
        return None                 # the normal answer-file parser reports the syntax error
    if "match" in a:
        ok, reasons = match(a["match"], ident)
        if not ok:
            raise Refused("the answer file's [match] does not fit this machine (" + _ident_text(ident) + "): " + "; ".join(reasons))
        log("AUTOINSTALL-MATCH the answer file's [match] fits this machine")
    return Selection("", ans, os.path.join(mnt, "profile"), "", a)


def check_answers(a, ident=None):
    """an answer file from anywhere (kernel arg URL/path): enforce its [match] (raises Refused)"""
    if "match" not in a:
        return
    ok, reasons = match(a["match"], ident or identity())
    if not ok:
        raise Refused("the answer file's [match] does not fit this machine (" + _ident_text(ident or identity()) + "): " + "; ".join(reasons))


def _ident_text(ident):
    d = ident["dmi"]
    return f"vendor {d.get('sys_vendor', '?')!r}, product {d.get('product_name', '?')!r}, {len(ident['macs'])} NIC address(es)"


def remember(dev, sel, path=SELECTED):
    """note which entry of which volume was used (consume() runs after the volume was unmounted)"""
    with open(path, "w") as f:
        json.dump({"device": dev, "rel": sel.rel, "media": sel.media(), "match": sel.answers.get("match", {})}, f)
    os.chmod(path, 0o600)


def selected(path=SELECTED):
    try:
        with open(path) as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def _wipe(p):
    """overwrite a file with zeros before unlinking it (best effort: flash media may keep old blocks)"""
    try:
        n = os.path.getsize(p)
        with open(p, "r+b") as f:
            while n > 0:
                k = min(n, 1 << 20)
                f.write(b"\0" * k)
                n -= k
            f.flush()
            os.fsync(f.fileno())
    except OSError:
        pass
    os.unlink(p)


def _toml_str(s):
    return '"' + str(s).replace("\\", "\\\\").replace('"', '\\"') + '"'


def marker_text(match_tbl, hostname, when):
    out = [f"# written by the installer after a successful install ({when}); the answer file of this entry was deleted",
           f"hostname = {_toml_str(hostname)}", f"installed = {_toml_str(when)}", "", "[match]"]
    if match_tbl.get("macs"):
        out.append("macs = [" + ", ".join(_toml_str(m) for m in match_tbl["macs"]) + "]")
    if match_tbl.get("dmi"):
        out.append("dmi = { " + ", ".join(f"{k} = {_toml_str(v)}" for k, v in sorted(match_tbl["dmi"].items())) + " }")
    return "\n".join(out) + "\n"


UUID_RE = re.compile(r"^[0-9A-Fa-f-]{4,36}$")
BOOT_CFG = "boot.cfg"


def boot_cfg_text(esp_uuid):
    """GRUB snippet (sourced by a multi-machine stick's grub.cfg): chainload the installed disk's removable-path loader"""
    return ("# written by the installer: boot the installed system from its own disk (EFI system partition UUID " + esp_uuid + ")\n"
            'set hx_esp=""\n'
            f"search --no-floppy --fs-uuid --set=hx_esp {esp_uuid}\n"
            'if [ -n "$hx_esp" ]; then\n'
            # the installed system's own GRUB config (written by the installer for its signed GRUB), run by THIS GRUB. Chainloading the
            # installed shim from the stick's shim-loaded GRUB came back to the stick's grubx64.efi (same binary, cmdpath on the stick): a loop
            '    if [ -f "($hx_esp)/EFI/BOOT/grub.cfg" ]; then\n'
            '        set root=$hx_esp\n'
            '        configfile "($hx_esp)/EFI/BOOT/grub.cfg"\n'
            "    fi\n"
            '    if [ -f "($hx_esp)/EFI/BOOT/BOOTX64.EFI" ]; then\n'
            '        chainloader "($hx_esp)/EFI/BOOT/BOOTX64.EFI"\n'
            "        boot\n"
            "    fi\n"
            "fi\n")


def esp_uuid(disks, sh):
    """file-system UUID of the installed EFI system partition (vfat serial, e.g. 7192-A091), else None"""
    esp = esp_of(disks, sh)
    if not esp or len(esp) < 3:
        return None
    rc, out = sh(["blkid", "-s", "UUID", "-o", "value", esp[2]])
    u = (out or "").strip()
    return u if rc == 0 and UUID_RE.match(u) else None


def consume(sh, hostname, log=print, mnt="/run/answers-consume", when=None, state=None, esp_uuid=None):
    """[media] consume = true: delete the used answer file + profile from the volume and leave the INSTALLED marker. Never raises."""
    st = state if state is not None else selected()
    if not st or not st.get("media", {}).get("consume"):
        return False
    import time
    when = when or time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    try:
        os.makedirs(mnt, exist_ok=True)
        if sh(["mount", "-o", "rw", st["device"], mnt])[0] != 0:
            log(f"AUTOINSTALL-CONSUME failed: cannot mount {st['device']} read-write (the answer file is still on the medium)")
            return False
        try:
            base = os.path.join(mnt, st["rel"]) if st["rel"] else mnt
            n = 0
            for p in [os.path.join(base, "answer.toml"), os.path.join(base, "answers.toml")] + \
                    sorted(glob.glob(os.path.join(base, "profile", "**"), recursive=True), reverse=True):
                if os.path.isfile(p) or os.path.islink(p):
                    _wipe(p) if os.path.isfile(p) and not os.path.islink(p) else os.unlink(p)
                    n += 1
                elif os.path.isdir(p):
                    os.rmdir(p)
            if esp_uuid and UUID_RE.match(esp_uuid):
                with open(os.path.join(base, BOOT_CFG), "w") as f:
                    f.write(boot_cfg_text(esp_uuid))
            with open(os.path.join(base, MARKER), "w") as f:
                f.write(marker_text(st.get("match", {}), hostname, when))
            os.sync()
            log(f"AUTOINSTALL-CONSUMED {n} file(s) of entry {st['rel'] or '/'} deleted from the medium; {MARKER} marker written")
            return True
        finally:
            sh(["umount", mnt])
    except Exception as e:  # noqa - the install itself succeeded; never fail it here
        log(f"AUTOINSTALL-CONSUME failed: {e}")
        return False


def esp_of(disks, sh):
    """(disk, partition number, partition device) of the EFI system partition the installer made on the first target disk, else None"""
    for disk in disks:
        rc, out = sh(["lsblk", "-nrpo", "NAME,PARTTYPE", disk])
        if rc != 0:
            continue
        for line in out.splitlines():
            f = line.split()
            if len(f) == 2 and f[1].lower() == ESP_TYPE:
                num = _rd(f"/sys/class/block/{os.path.basename(f[0])}/partition")
                if num and num.isdigit():
                    return disk, int(num), f[0]
    return None


def boot_disk_next(sh, disks, label, log=print, dmi=DMI, efi="/sys/firmware/efi"):
    """UEFI firmware entry for the installed disk's removable path (shim / GRUB), first in BootOrder and BootNext. Never raises."""
    try:
        if not os.path.isdir(efi):
            return False
        if "apple" in (_rd(os.path.join(dmi, "sys_vendor")) or "").lower():
            log("AUTOINSTALL-BOOTNEXT skipped: Apple firmware (the startup disk setting decides; NVRAM is left alone)")
            return False
        esp = esp_of(disks, sh)
        if not esp:
            log("AUTOINSTALL-BOOTNEXT skipped: no EFI system partition found on " + ",".join(disks))
            return False
        rc, out = sh(["efibootmgr", "-c", "-d", esp[0], "-p", str(esp[1]), "-L", label, "-l", "\\EFI\\BOOT\\BOOTX64.EFI"])
        m = re.findall(r"^Boot([0-9A-Fa-f]{4})\*? " + re.escape(label) + r"\b", out or "", re.M)
        if rc != 0 or not m:
            log(f"AUTOINSTALL-BOOTNEXT failed: efibootmgr rc={rc}")
            return False
        rc2, _ = sh(["efibootmgr", "-n", m[-1]])
        log(f"AUTOINSTALL-BOOTNEXT Boot{m[-1]} '{label}' on {esp[0]} partition {esp[1]}: first in BootOrder" + (", BootNext set" if rc2 == 0 else ""))
        return rc2 == 0
    except Exception as e:  # noqa
        log(f"AUTOINSTALL-BOOTNEXT failed: {e}")
        return False
