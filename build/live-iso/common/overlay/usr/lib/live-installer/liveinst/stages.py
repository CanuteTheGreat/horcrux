"""bsdinstall-style install stages shared by the TUI, the GUI and the answer-file runner.

Every stage is a small unit with
  * fields(ctx)  - declarative form description (rendered by curses AND GTK; no UI code here)
  * commit(ctx, values) - copy the form values into the config
  * plan(ctx)    - PURE: list of human readable actions that apply() will perform
  * apply(inst)  - perform them on the target (Installer, see system.py)

Stage ids (UI order): keymap, hostname, disk, extract, rootpass, desktop (only with a hardware profile
that ships a desktop), netconfig, netadv (Patronus: bonds, VLANs, management network), services, hardening, use_flags, finish.  `extract` and `finish` have no form.  Disk and extract run first when installing
(APPLY_ORDER); everything else writes into the extracted system.

The install type is part of the first stage and follows the ISO edition (iso_install_type): the Desktop (XFCE / GNOME)
ISOs install the desktop profile, the Server ISO installs the server. No edition is announced as a future one:
only what this ISO really installs is listed. TYPE_DEFAULTS holds what differs per type.
"""
import os
import re

from . import netlayout as NL
from . import portableswap, secretcheck, sshunlock, zfsroot
from . import system as S

ERASE_WORD = "ERASE"

ISO_ROOT = os.environ.get("LIVEINST_ISO_ROOT", "/")        # tests point this at a fake image root

# what differs per install type
TYPE_DEFAULTS = {
    "server": {"sysctl_hardening": True, "keep_gui": False, "use_preset": "recommended"},
    "desktop": {"sysctl_hardening": False, "keep_gui": True, "use_preset": "recommended"},
}


def iso_install_type(root=None):
    """(value, label, hint) of the one install type this ISO installs: 'desktop' on the XFCE/GNOME/KDE images (marker file of the
    Desktop variant), 'server' on the Server image"""
    from . import desktop, machineprofile
    root = root or ISO_ROOT
    if desktop.available(root):
        ed = machineprofile.iso_edition(root)
        name = {"xfce": "XFCE", "gnome": "GNOME", "kde": "KDE"}.get(ed, ed.upper())
        return ("desktop", f"Desktop ({name}) - this ISO",
                f"This is the {name} desktop edition: it installs the {name} desktop with a login user. For a headless server, boot the Server ISO.")
    return ("server", "Server - this ISO",
            "Headless appliance with hardened defaults. For a desktop (GNOME, KDE or XFCE), boot a Desktop ISO.")


def _image_version():
    from . import pkgupdate
    return pkgupdate.image_info()[0]


class Field:
    """kind: text | password | choice | list | check | label | info | multi

    advanced=True fields live under 'Advanced options' (GUI expander, TUI toggle)."""

    def __init__(self, key, label, kind="text", value="", options=None, validate=None, hint="", width=38,
                 visible=None, optional=False, advanced=False, disabled=()):
        self.key, self.label, self.kind = key, label, kind
        self.value = value
        self.options = options or []      # choice/list/multi: [(value, text)]
        self.validate = validate
        self.hint = hint
        self.width = width
        self.visible = visible            # callable(values)->bool
        self.optional = optional
        self.advanced = advanced
        self.disabled = tuple(disabled)   # option values that are shown but cannot be picked

    def text_of(self):
        if self.kind == "password":
            return "*" * len(self.value)
        if self.kind == "check":
            return "[x]" if self.value else "[ ]"
        if self.kind in ("choice", "list"):
            for v, t in self.options:
                if v == self.value:
                    return t
            return str(self.value)
        if self.kind == "multi":
            return ", ".join(t for v, t in self.options if v in self.value) or "(none)"
        return str(self.value)


class Ctx:
    """Everything a stage may look at: profile, config and (injectable) hardware probes."""

    def __init__(self, profile, cfg, nics=None, disks=None, dry=False, efi=None, ram_mb=None):
        self.p, self.c = profile, cfg
        self.nics = nics if nics is not None else []
        self.disks = disks if disks is not None else []
        self.dry = dry
        self.efi = S.efi_boot() if efi is None else efi
        self.ram_mb = S.mem_mb() if ram_mb is None else ram_mb
        self.use_meta = None              # useflags.Meta, loaded lazily by the use_flags stage

    ui = "tui"                            # "gui" when the GTK installer renders the stages (key hints differ: tap vs. Space/Enter)

    def hint(self, tui, gui):
        return gui if self.ui == "gui" else tui

    @property
    def wanlan(self):
        return self.p["network_mode"] == "wan-lan"


# --------------------------------------------------------------------------
# pure helpers shared by plan(), the GUI layout preview and Installer.partition()
# --------------------------------------------------------------------------
def swap_plan(cfg, profile, ram_mb):
    """what portableswap would do on this machine: {mode: none|hibernate, mb, why}; servers get no swap, portables a hibernate swap"""
    try:
        hp, _hm = S.hwprofile.detect()
    except Exception:  # noqa
        hp = None
    p = portableswap.plan(cfg, ram_mb, hp)
    if p["mode"] == "hibernate" and p.get("requested") == "auto" and profile.get("portable_swap") is False:
        p = dict(p, mode="none", mb=0, why="this product profile sets portable_swap = false (appliance)")
    return p


def swap_field(cfg, profile, ram_mb):
    """the swap choice, shown with what 'auto' would do on THIS machine (battery / DMI chassis type)"""
    auto = swap_plan(dict(cfg, swap="auto"), profile, ram_mb)
    opts = [("auto", "Automatic: " + portableswap.describe(auto)),
            ("hibernate", f"Hibernate swap, {portableswap.fmt_gib(portableswap.swap_mb(ram_mb))} (laptop, tablet, desktop)"),
            ("none", "No swap (servers)")]
    return Field("swap", "Swap / hibernate", "choice", cfg.get("swap", "auto"), opts, visible=lambda v: v.get("fs") != "zfs" or v.get("enc"), advanced=True,
                 hint="Portables get an encrypted hibernate swap (RAM x 1.125) so sleep survives a flat battery; servers get none. zram stays the first swap")


def disk_layout(cfg, profile, size_bytes, efi, ram_mb):
    """Partition table the installer will write, as [(name, bytes, fs, mountpoint)]; root takes the rest."""
    MB = 1024 * 1024
    segs = []
    zfs = cfg["fs"] == "zfs"
    segs.append(("ESP", (1024 if zfs else 512) * MB, "vfat", "/boot/efi") if efi else ("BIOS boot", 1 * MB, "-", ""))
    segs.append(("boot", (2048 if zfs else 1024) * MB, "ext4", "/boot"))
    if cfg["fs"] == "xfs-luks":                        # encrypted root takes the rest, zram instead of a swap partition
        used = sum(s[1] for s in segs)
        segs.append(("root (LUKS2)", max(0, size_bytes - used - 2 * MB), "xfs in LUKS2", "/"))
        return segs
    sp = swap_plan(cfg, profile, ram_mb) if (cfg["fs"] != "zfs" or cfg.get("zfs_encrypt") or cfg.get("test_machine_no_encryption")) else {"mode": "none", "mb": 0}
    if sp["mode"] == "hibernate":
        segs.append(("swap", sp["mb"] * MB, "swap", "[swap]"))
    used = sum(s[1] for s in segs)
    segs.append(("root", max(0, size_bytes - used - 2 * MB), cfg["fs"], "/"))
    return segs


def kernel_cmdline_arg(cmdline, name, default=""):
    m = re.search(rf"(?:^|\s){re.escape(name)}=(\S+)", cmdline)
    return m.group(1) if m else default


# --------------------------------------------------------------------------
# the stages
# --------------------------------------------------------------------------
class Stage:
    id = ""
    title = ""
    short = ""            # sidebar label
    intro = ""
    ui = "form"           # form | custom | none

    def applies(self, ctx):
        return True

    def fields(self, ctx):
        return []

    def intro_text(self, ctx):
        """the screen's intro line (a stage whose text depends on the edition overrides this)"""
        return self.intro

    def commit(self, ctx, v):
        pass

    def validate(self, ctx, v):
        return None

    def plan(self, ctx):
        return []

    def apply(self, inst):
        getattr(inst, "stage_" + self.id)()


class KeymapStage(Stage):
    id, title, short = "keymap", "Language, keyboard and time zone", "Keyboard"
    intro = "Which edition this ISO installs, and how the installed system should speak and tell time."

    def fields(self, ctx):
        c = ctx.c
        it, label, hint = iso_install_type()
        c["install_type"] = it            # follows the ISO edition (a machine profile naming another edition is refused earlier)
        tzs = [(z, z) for z in S.timezones()]
        if not c["timezone"]:             # a desktop whose zone could not be detected: the user must pick one, never a silent UTC
            tzs = [("", "Choose your time zone...")] + tzs
        src = c.get("tz_source", "")
        how = ctx.hint("Enter opens a list; type to filter", "Tap to open the list; type to filter")
        tzhint = {"": how, "default": "UTC is the default for a server. " + how,
                  "unresolved": "Could not be detected: choose your time zone. " + how
                  }.get(src, f"Detected from {src}; change it if it is wrong. " + how)
        return [
            Field("install_type", "Install type", "choice", it, [(it, label)], hint=hint),
            Field("locale", "Language", "list", c["locale"], S.LOCALES,
                  hint="Language of the installed system (the installer itself is English)"),
            Field("keymap", "Keyboard layout", "list", c["keymap"], [(k, k) for k in S.keymaps()]),
            Field("timezone", "Time zone", "list", c["timezone"], tzs, hint=tzhint),
        ]

    def validate(self, ctx, v):
        if not v.get("timezone"):
            return "Choose your time zone (it could not be detected)."
        return None

    def commit(self, ctx, v):
        ctx.c.update({k: v[k] for k in ("install_type", "locale", "keymap", "timezone")})
        ctx.c["install_type"] = iso_install_type()[0]      # the Desktop image variant installs the desktop profile (user page follows)
        ctx.c["tz_source"] = "chosen"

    def plan(self, ctx):
        c = ctx.c
        return [f"Install type: {c['install_type']}; locale {c['locale']}, keyboard {c['keymap']}, time zone {c['timezone']}"]


class HostnameStage(Stage):
    id, title, short = "hostname", "Host name", "Host name"
    intro = "Name this machine. A fully qualified name (node1.example.com) is preferred."

    def fields(self, ctx):
        return [Field("hostname", "Hostname (FQDN)", "text", ctx.c["hostname"],
                      validate=lambda v, a: S.hostname_problem(v.strip().lower()), width=40)]

    def commit(self, ctx, v):
        ctx.c["hostname"] = v["hostname"].strip().lower()

    def plan(self, ctx):
        return [f"Set the host name to {ctx.c['hostname']}"]


class DiskStage(Stage):
    id, title, short = "disk", "File system and target disk", "Disk"
    ui = "custom"
    intro = "Choose the file system and the disk(s) to install to. Everything on a selected disk will be ERASED."

    def fields(self, ctx):
        """The file-system part (the disk list itself is a custom widget)."""
        c, p = ctx.c, ctx.p
        opts = {"ext4": "ext4 (manual choice)", "xfs": "XFS", "zfs": "ZFS (checksums, snapshots, boot environments, mirror)",
                "xfs-luks": "XFS in an encrypted LUKS2 volume (the fallback when ZFS is unsuitable)"}
        order = ("zfs", "xfs-luks", "xfs", "ext4")      # ext4 last: never preselected
        fss = sorted(p["filesystems"], key=lambda x: order.index(x) if x in order else 9)
        why = c.get("fs_why") or ""
        luks = lambda v: v.get("fs") == "xfs-luks"  # noqa: E731
        return [Field("fs", "Root file system", "choice", c["fs"], [(x, opts.get(x, x)) for x in fss],
                      hint=("Default: " + why + ". " if why else "") + "ext4 and XFS use one disk. ZFS uses the whole disk(s) as one pool (layout and pool name under Advanced)."),
                Field("zfs_raid", "ZFS layout", "choice", c["zfs_raid"],
                      [(x, zfsroot.RAID_LABELS[x]) for x in zfsroot.RAID_LEVELS],
                      visible=lambda v: v.get("fs") == "zfs", advanced=True,
                      hint="Pick the disks on the next screen (mirror/stripe 2+, RAID-Z1 3+, RAID-Z2 4+). Every disk gets a bootable copy of /boot."),
                Field("zfs_pool", "ZFS pool name", "text", zfsroot.pool_name(c), width=24,
                      visible=lambda v: v.get("fs") == "zfs", advanced=True,
                      hint="Default rpool. A letter first, then letters, digits, _ - . : (the boot environments live in <pool>/ROOT)."),
                *self._enc_fields(c, p),
                Field("lpw", "Disk passphrase", "password", c.get("luks_passphrase", ""), width=40, visible=luks,
                      hint="Typed at every boot (the Type Cover / a USB keyboard works). Min 12 chars. Lose it = lose the data"),
                Field("lpw2", "Confirm passphrase", "password", c.get("luks_passphrase", ""), width=40, visible=luks),
                *self._unlock_fields(c, p),
                swap_field(c, p, ctx.ram_mb)]

    @staticmethod
    def _sshu_visible(v):
        """the opt-in remote unlock only makes sense where a passphrase is typed at boot: LUKS, or ZFS with the passphrase encryption ticked"""
        return v.get("fs") == "xfs-luks" or (v.get("fs") == "zfs" and bool(v.get("enc")))

    def _unlock_fields(self, c, p):
        if p.get("encryption") == "tpm-or-none":
            return []
        keys = sshunlock.effective_keys(c)
        return [Field("sshu", "Remote (ssh) unlock", "check", c.get("unlock_ssh", False), visible=self._sshu_visible,
                      hint="Off by default. On: the machine can wait at the boot prompt and a holder of the key below can type the disk passphrase over ssh "
                           "(wired network). The passphrase is still required and is never stored"),
                Field("sshk", "Public key allowed to unlock (one ssh public key line)", "text", keys[0] if keys else "", width=60,
                      visible=lambda v: self._sshu_visible(v) and bool(v.get("sshu")),
                      hint="e.g. ssh-ed25519 AAAA... name. More keys: answer file [unlock] ssh_keys, or `horcrux-unlock ssh-enable` later")]

    def _reuse(self, ctx, pw):
        """going back to this page and choosing a passphrase that an account already uses"""
        probe = dict(ctx.c, fs="xfs-luks", luks_passphrase=pw)
        bad = secretcheck.reuse_problems(probe)
        return bad[0] if bad else None

    def _enc_fields(self, c, p):
        """passphrase encryption (laptops/servers) or, for an appliance profile (encryption = "tpm-or-none"), a read-only line that says what
        the machine itself decided: encrypted with TPM unlock, or not encrypted (never a boot-time passphrase)"""
        if p.get("encryption") == "tpm-or-none":
            from . import tpmunlock
            ok, why = tpmunlock.decide(p, accept_no_secureboot=c.get("enc_request") == tpmunlock.OPT_IN)    # the answer file's explicit opt-in is part of the decision
            return [Field("encinfo", "Disk encryption: " + why, "label", "", visible=lambda v: v.get("fs") == "zfs"),
                    Field("encinfo2", "Disk encryption: NOT encrypted (only ZFS can be unlocked unattended by the TPM)", "label", "",
                          visible=lambda v: v.get("fs") != "zfs")]
        return [Field("enc", "Encrypt the disk (ZFS native, AES-256-GCM)", "check", c.get("zfs_encrypt", False), visible=lambda v: v.get("fs") == "zfs",
                      hint="Recommended for laptops. The passphrase is asked at every boot; /boot and the EFI partition stay unencrypted"),
                Field("tm", "TEST MACHINE: NO disk encryption", "check", c.get("test_machine_no_encryption", False), visible=lambda v: v.get("fs") in ("zfs", "xfs-luks"),
                      advanced=True, hint="WARNING: not recommended; unencrypted, boots without a passphrase. Only for a machine used for testing. Overrides the encryption choice"),
                Field("pp", "Disk passphrase", "password", c.get("zfs_passphrase", ""), width=40, visible=lambda v: v.get("fs") == "zfs" and v.get("enc"),
                      hint="Min 12 characters. NOT recoverable: if you forget it the data is gone"),
                Field("pp2", "Confirm passphrase", "password", c.get("zfs_passphrase", ""), width=40, visible=lambda v: v.get("fs") == "zfs" and v.get("enc"))]

    def validate(self, ctx, v):
        if v.get("fs") == "zfs" and "zfs_pool" in v:
            bad = zfsroot.pool_name_problem((v.get("zfs_pool") or "").strip())
            if bad:
                return bad
        why = None
        if v.get("fs") == "xfs-luks":
            if v.get("lpw") != v.get("lpw2"):
                return "The two passphrases do not match."
            if len(v.get("lpw") or "") < 12:
                return "The disk passphrase needs at least 12 characters."
            why = self._reuse(ctx, v.get("lpw") or "")
        elif v.get("fs") == "zfs" and v.get("enc"):
            if v.get("pp") != v.get("pp2"):
                return "The two passphrases do not match."
            why = zfsroot.passphrase_problem(v.get("pp") or "") or self._reuse(ctx, v.get("pp") or "")
        if why:
            return why
        if self._sshu_visible(v) and v.get("sshu"):
            kp = sshunlock.key_problem(v.get("sshk") or "")
            if kp:
                return "Remote unlock key: " + kp
        return None

    def commit(self, ctx, v):
        ctx.c["fs"], ctx.c["zfs_raid"] = v["fs"], v["zfs_raid"]
        if v.get("zfs_pool"):
            ctx.c["zfs_pool"] = v["zfs_pool"].strip()
        ctx.c["test_machine_no_encryption"] = bool(v.get("tm"))
        if ctx.c["test_machine_no_encryption"]:
            from . import testmachine
            testmachine.normalize(ctx.c)
            v = dict(v, enc=False, lpw="", pp="")
        ctx.c["luks_passphrase"] = v.get("lpw", "") if v["fs"] == "xfs-luks" else ""
        if ctx.p.get("encryption") == "tpm-or-none":
            from . import system as _S
            _S.apply_encryption_policy(ctx.p, ctx.c)       # TPM present and working -> encrypted + unattended, else not encrypted; never a passphrase
        else:
            ctx.c["zfs_encrypt"] = bool(v["fs"] == "zfs" and v.get("enc"))
            ctx.c["zfs_passphrase"] = v.get("pp", "") if ctx.c["zfs_encrypt"] else ""
        on = bool(self._sshu_visible(dict(v, enc=ctx.c.get("zfs_encrypt")))
                  and v.get("sshu") and not ctx.c["test_machine_no_encryption"] and ctx.p.get("encryption") != "tpm-or-none")
        ctx.c["unlock_ssh"] = on
        ctx.c["unlock_ssh_keys"] = [v["sshk"].strip()] if on and (v.get("sshk") or "").strip() else []
        ctx.c["swap"] = v.get("swap", "auto") if (v["fs"] != "zfs" or ctx.c["zfs_encrypt"] or ctx.c["test_machine_no_encryption"]) else "auto"

    def need_disks(self, c):
        """the FEWEST disks the layout takes (single = exactly one; the multi-disk ZFS layouts take that many or more)"""
        return zfsroot.MIN_DISKS.get(c["zfs_raid"], 1) if c["fs"] == "zfs" else 1

    def multi_disk(self, c):
        """the disk picker lets the user tick several disks"""
        return c["fs"] == "zfs" and c["zfs_raid"] != "single"

    def check_selection(self, ctx, sel):
        """Return (error, warning) for a disk selection."""
        need = self.need_disks(ctx.c)
        if not self.multi_disk(ctx.c) and len(sel) != 1:
            return f"Select exactly one disk (selected: {len(sel)}).", None
        if len(sel) < need:
            w = {2: "two", 3: "three", 4: "four"}.get(need, str(need))
            return f"ZFS {ctx.c['zfs_raid']} needs at least {w} disks (selected: {len(sel)}).", None
        by = {d["path"]: d for d in ctx.disks}
        small = [by[x] for x in sel if x in by and by[x]["size"] < 8 * 10**9]
        if small:
            return f"{small[0]['path']} is smaller than 8 GB; the installed system needs more room.", None
        warn = None
        if len(sel) > 1 and all(x in by for x in sel):
            sizes = [by[x]["size"] for x in sel]
            if max(sizes) - min(sizes) > 0.1 * max(sizes):
                warn = "The disks differ in size by more than 10%; every disk of the pool is limited to the smallest one."
            if ctx.c.get("zfs_raid") == "stripe":
                warn = ((warn + " ") if warn else "") + "A stripe has NO redundancy: one failed disk loses the whole pool."
        return None, warn

    def plan(self, ctx):
        c = ctx.c
        out = []
        by = {d["path"]: d for d in ctx.disks}
        for disk in c["disks"]:
            size = by.get(disk, {}).get("size", 64 * 10**9)
            segs = disk_layout(c, ctx.p, size, ctx.efi, ctx.ram_mb)
            out.append(f"ERASE {disk} and create: " + ", ".join(f"{n} {S.fmt_size(b)}" for n, b, _f, _m in segs))
        if c.get("test_machine_no_encryption"):
            out.append("WARNING: TEST MACHINE - the disk is NOT encrypted and the machine boots without a passphrase")
        if c["fs"] != "zfs" or c.get("zfs_encrypt") or c.get("test_machine_no_encryption"):
            out.append("Swap: " + portableswap.describe(swap_plan(c, ctx.p, ctx.ram_mb)))
        if c["fs"] == "xfs-luks":
            out.append("Encrypt the root partition with LUKS2 (argon2id) and create XFS inside it; zram instead of swap")
        elif c["fs"] == "zfs":
            out.append(f"Create ZFS pool {zfsroot.pool_name(c)}" + ("" if c["zfs_raid"] == "single" else f" ({c['zfs_raid']}, {len(c['disks'])} disks)") + " with zstd compression"
                       + ((", natively ENCRYPTED (AES-256-GCM, key sealed to the TPM 2.0: unattended boot)" if c.get("zfs_keymode") == "tpm" else ", natively ENCRYPTED (AES-256-GCM, passphrase at every boot)") if c.get("zfs_encrypt") else ""))
        if ctx.p.get("encryption") == "tpm-or-none":
            out.append("Disk encryption: " + (c.get("enc_why") or "none"))
        else:
            out.append(f"Create {c['fs']} file systems and mount them under /mnt/target")
        return out


class ExtractStage(Stage):
    id, title, short = "extract", "Copy the system", "Install"
    ui = "none"

    def plan(self, ctx):
        return ["Copy the system image from the installation medium to the new root file system"]


def _user_problem(name):
    from . import desktop
    return desktop.user_problem(name)


class RootpassStage(Stage):
    id, title, short = "rootpass", "Administrator account", "Password"
    intro = ("Create the administrator account (REQUIRED - there is no default account or password). "
             "Sign in to the console and to the web UI with this user.")

    def intro_text(self, ctx):
        if self._user_machine(ctx) and not self._pam_web(ctx):
            return ("Root can stay locked: leave the password empty and sign in as the desktop user (created on the Desktop user screen), "
                    "who uses sudo. Set a root password only if you want a separate root login.")
        return self.intro

    def _pam_web(self, ctx):
        """the web UI signs in system users (PAM): ask for that user here (a desktop/Surface machine has its own user page)"""
        return bool(ctx.p.get("web_auth") == "pam") and not self._user_machine(ctx)

    def _user_machine(self, ctx):
        """a desktop/Surface install creates a sudo user: root then stays LOCKED unless a separate password is given"""
        try:
            from . import desktop
            if desktop.available(ISO_ROOT):
                return True
            hp, _hm = S.hwprofile.detect()
            return bool(hp and hp.get("defaults", {}).get("desktop"))
        except Exception:  # noqa
            return False

    def fields(self, ctx):
        c = ctx.c
        user_m = self._user_machine(ctx)
        if self._pam_web(ctx):
            return [
                Field("user", "Administrator user name", "text", c.get("user_name", ""), width=30,
                      validate=lambda v, a: _user_problem(v),
                      hint=f"A system account in the wheel + {ctx.p.get('web_admin_group', 'horcrux-admin')} groups: it signs in to the console and to the web UI (https, port {ctx.p.get('web_port', 443)}). root cannot sign in to the web UI"),
                Field("pw", "Password", "password", c["root_password"], width=40,
                      hint="At least 12 characters, mixed. Password of this administrator (console login, sudo, web UI). root stays locked. Never the disk passphrase"),
                Field("pw2", "Confirm password", "password", c["root_password"], width=40),
                Field("strength", "Strength", "info", lambda a: S.password_strength(a["pw"]) if a["pw"] else "-"),
            Field("pwcheck", "Check", "info", lambda a: S.password_hint(a["pw"]) or "-"),
                Field("email", "E-mail (notifications)", "text", c["email"], validate=lambda v, a: S.email_problem(v), width=40,
                      hint="Alerts and notices are addressed here"),
                Field("key", "SSH public key", "text", "\n".join(c["ssh_keys"]), optional=True, width=40, advanced=True,
                      validate=lambda v, a: S.ssh_key_problem(v), hint="Optional: paste one ssh-ed25519/ssh-rsa line for root key login"),
            ]
        return [
            Field("pw", "Root password (optional)" if user_m else "Password", "password", c["root_password"], width=40, optional=user_m,
                  hint="Leave EMPTY to keep root locked (log in as your user, sudo). Never the disk passphrase" if user_m
                  else "At least 12 characters, mixed. Used for console root and web admin. Never the disk passphrase"),
            Field("pw2", "Confirm password", "password", c["root_password"], width=40, optional=user_m),
            Field("strength", "Strength", "info", lambda a: S.password_strength(a["pw"]) if a["pw"] else "-"),
            Field("pwcheck", "Check", "info", lambda a: S.password_hint(a["pw"]) or "-"),
            Field("email", "E-mail (notifications)", "text", c["email"], validate=lambda v, a: S.email_problem(v), width=40,
                  hint="Alerts and notices are addressed here"),
            Field("key", "SSH public key", "text", "\n".join(c["ssh_keys"]), optional=True, width=40, advanced=True,
                  validate=lambda v, a: S.ssh_key_problem(v), hint="Optional: paste one ssh-ed25519/ssh-rsa line for root key login"),
        ]

    def validate(self, ctx, v):
        if v["pw"] != v["pw2"]:
            return "The two passwords do not match."
        if not v["pw"] and self._user_machine(ctx):
            return None                     # root stays locked
        return secretcheck.entry_problem(v["pw"], ctx.c) or S.password_problem(v["pw"], ctx.c["hostname"])

    def commit(self, ctx, v):
        c = ctx.c
        if self._pam_web(ctx):
            # root stays LOCKED (secretcheck: root and a user account never share a password); the administrator signs in and uses sudo
            c["root_password"] = ""
            c["user_name"], c["user_fullname"], c["user_password"], c["user_hash"] = v["user"].strip(), v["user"].strip(), v["pw"], ""
        else:
            c["root_password"] = v["pw"]
        c["root_hash"] = ""
        c["email"] = v["email"].strip()
        c["ssh_keys"] = [v["key"].strip()] if v["key"].strip() else []

    def plan(self, ctx):
        c = ctx.c
        who = "password hash from the answer file" if c["root_hash"] else "the password you entered"
        if ctx.p.get("web_auth") == "pam" and c.get("user_name"):
            return [f"Create the administrator user {c['user_name']} (groups wheel + {ctx.p.get('web_admin_group', 'horcrux-admin')}): console and web UI login; no default account exists",
                    "Keep root locked (no root password): the administrator uses sudo; root cannot sign in to the web UI",
                    "Install " + (f"{len(c['ssh_keys'])} SSH key(s) for root" if c["ssh_keys"] else "no SSH key (console login only)")]
        if not c["root_hash"] and not c["root_password"] and self._user_machine(ctx):
            return ["Keep root locked (no root password): sign in as the desktop user and use sudo",
                    "Install " + (f"{len(c['ssh_keys'])} SSH key(s) for root" if c["ssh_keys"] else "no SSH key (console login only)")]
        return [f"Set the root password ({who}); no default password exists",
                "Install " + (f"{len(c['ssh_keys'])} SSH key(s) for root" if c["ssh_keys"] else "no SSH key (console login only)")]


class NetconfigStage(Stage):
    id, title, short = "netconfig", "Network", "Network"
    ui = "custom"
    intro = "Pick the network interface(s) and addressing. Link state is read live."

    def plan(self, ctx):
        c = ctx.c
        out = []
        if ctx.wanlan and S.netvirt.enabled(ctx.p) and S.netvirt.in_use(c):
            return S.netvirt.plan_lines(c) + ([" (Wi-Fi WAN)"] if c["wifi"] else [])
        if ctx.wanlan:
            w, l = c["wan"], c["lan"]
            out.append(f"WAN {w['iface'] or '-'}: " + (w["address"] if w["mode"] == "static" else "DHCP") + (" (Wi-Fi)" if c["wifi"] else ""))
            out.append(f"LAN {l['iface'] or '-'}: {l['address'] if l['iface'] else '-'}")
            for i, o in enumerate(c.get("opt") or [], 1):
                out.append(f"OPT{i} {o}: role only (address set later: console menu or web UI)")
        else:
            n = NL.ensure(c["mgmt"], ctx.p)
            link = NL.describe(n) if not NL.is_plain(n) else (n["iface"] or "-")
            out.append(f"Management {link}: " + (f"{n['address']} gw {n['gateway']} dns {n['dns']}" if n["mode"] == "static" else "DHCP")
                       + (f" on {NL.l3_iface(n)}" if not NL.is_plain(n) else "") + (" (Wi-Fi)" if c["wifi"] else ""))
        return out


class NetAdvStage(Stage):
    """Optional: a bond (LAGG / LACP), VLAN tags on WAN / LAN, PPPoE and a dedicated management network (netvirt.py).

    Rendered by the GUI's generic form page and the text installer's form (one definition); the answer file sets the same keys."""
    id, title, short = "netadv", "Bonds, VLANs and management network", "LAGG / VLAN"
    intro = ("Optional. Combine ports into a bond (LAGG; LACP needs a switch with LACP), put the WAN, the LAN or a separate management "
             "network on VLAN tags, or log in to the ISP with PPPoE. The firewall sets them up itself at its first boot, so it is reachable "
             "on the right network without a console. Leave it off for one plain WAN port and one plain LAN port.")

    def applies(self, ctx):
        return ctx.wanlan and S.netvirt.enabled(ctx.p)

    def fields(self, ctx):
        NV = S.netvirt
        c = NV.defaults(ctx.c)
        wired = [(n["name"], S.nic_line(n)) for n in ctx.nics if not n.get("wifi")]
        b = c["bonds"][0] if c["bonds"] else {"members": [], "mode": NV.DEFAULT_BOND_MODE, "hash": NV.DEFAULT_HASH, "lacp_rate": NV.DEFAULT_LACP_RATE}
        bname = b.get("name", "bond0")
        on = lambda key: "bond" if c[key].get("iface") == bname and c["bonds"] else ("none" if not c[key].get("iface") else "port")
        m = c["mgmt_net"]
        mg_on = "none" if not m.get("iface") else ("bond" if m["iface"] == bname and c["bonds"] else m["iface"])
        use = lambda v: bool(v.get("use"))
        has_bond = lambda v: use(v) and bool(v.get("bond_members"))
        w = c["wan"]
        return [
            Field("use", "Set up a bond, VLANs, PPPoE or a management network", "check", NV.in_use(c)),
            Field("bond_members", "Bond (LAGG) member ports", "multi", list(b["members"]), wired, visible=use,
                  hint=ctx.hint("Space toggles a port. ", "Tick the ports to bond. ") + "Two or more ports become bond0; leave all off for no bond", optional=True),
            Field("bond_mode", "Bond mode", "choice", b["mode"], NV.BOND_MODES, visible=has_bond),
            Field("bond_hash", "Transmit hash policy", "choice", b.get("hash") or NV.DEFAULT_HASH, NV.HASH_POLICIES, advanced=True,
                  visible=lambda v: has_bond(v) and v.get("bond_mode") != "active-backup"),
            Field("lacp_rate", "LACP rate", "choice", b.get("lacp_rate") or NV.DEFAULT_LACP_RATE, NV.LACP_RATES, advanced=True,
                  visible=lambda v: has_bond(v) and v.get("bond_mode") == "802.3ad"),
            Field("wan_on", "WAN runs on", "choice", on("wan") if on("wan") != "none" else "port",
                  [("port", f"the WAN port ({w.get('iface') or 'chosen before'})"), ("bond", "the bond")], visible=has_bond),
            Field("wan_vlan", "WAN VLAN tag (0 = untagged)", "text", str(w.get("vlan") or 0), validate=lambda v, a: NV.vlan_problem(v), visible=use, width=8),
            Field("wan_pppoe", "WAN logs in with PPPoE", "check", w.get("mode") == "pppoe", visible=use),
            Field("pppoe_user", "PPPoE user name", "text", w.get("pppoe_user", ""), visible=lambda v: use(v) and v.get("wan_pppoe")),
            Field("pppoe_password", "PPPoE password", "password", w.get("pppoe_password", ""), visible=lambda v: use(v) and v.get("wan_pppoe")),
            Field("lan_on", "LAN runs on", "choice", on("lan") if on("lan") != "none" else "port",
                  [("port", f"the LAN port ({c['lan'].get('iface') or 'chosen before'})"), ("bond", "the bond"), ("none", "no LAN")], visible=use),
            Field("lan_vlan", "LAN VLAN tag (0 = untagged)", "text", str(c["lan"].get("vlan") or 0), validate=lambda v, a: NV.vlan_problem(v),
                  visible=use, width=8),
            Field("mgmt_on", "Management network", "choice", mg_on, [("none", "none: SSH and the web UI stay on the LAN"), ("bond", "on the bond")] + wired,
                  visible=use, hint="SSH and the web UI move to this network (port or VLAN)"),
            Field("mgmt_vlan", "Management VLAN tag (0 = untagged)", "text", str(m.get("vlan") or 0), validate=lambda v, a: NV.vlan_problem(v),
                  visible=lambda v: use(v) and v.get("mgmt_on") != "none", width=8),
            Field("mgmt_addr", "Management address/prefix", "text", m.get("address") or "", validate=lambda v, a: S.cidr_problem(v),
                  visible=lambda v: use(v) and v.get("mgmt_on") != "none", hint="The firewall's own address there, e.g. 10.20.0.1/24"),
            Field("mgmt_gw", "Management gateway (optional)", "text", m.get("gateway") or "", optional=True,
                  validate=lambda v, a: S.ip_problem(v, a.get("mgmt_addr")), visible=lambda v: use(v) and v.get("mgmt_on") != "none"),
            Field("mgmt_only", "SSH and the web UI answer only on the management network", "check", bool(m.get("only", True)),
                  visible=lambda v: use(v) and v.get("mgmt_on") != "none"),
        ]

    def _apply(self, c, v):
        NV = S.netvirt
        NV.defaults(c)
        # the plain ports chosen on the interface screen, remembered so switching back from the bond restores them
        for k in ("wan", "lan"):
            if c[k].get("iface") and not NV.bond(c, c[k]["iface"]):
                c[k]["_port"] = c[k]["iface"]
        if not v.get("use"):
            c["bonds"] = []
            for k in ("wan", "lan"):
                c[k]["vlan"] = 0
                c[k]["iface"] = c[k].get("_port", c[k].get("iface", ""))
            if c["wan"].get("mode") == "pppoe":
                c["wan"]["mode"] = "dhcp"
            c["mgmt_net"].update({"iface": "", "vlan": 0, "address": "", "gateway": ""})
            return c
        members = list(v.get("bond_members") or [])
        c["bonds"] = []
        if members:
            NV.add_bond(c, members, v.get("bond_mode"), v.get("bond_hash") if v.get("bond_mode") != "active-backup" else "",
                        v.get("lacp_rate") if v.get("bond_mode") == "802.3ad" else "", name="bond0")
        for k in ("wan", "lan"):
            where = v.get(f"{k}_on", "port")
            if k == "wan" and not members:
                where = "port"
            c[k]["iface"] = "bond0" if (where == "bond" and members) else ("" if where == "none" else c[k].get("_port", ""))
            c[k]["vlan"] = int(v.get(f"{k}_vlan") or 0) if not NV.vlan_problem(v.get(f"{k}_vlan") or 0) else 0
        if v.get("wan_pppoe"):
            c["wan"].update({"mode": "pppoe", "pppoe_user": v.get("pppoe_user", "").strip(), "pppoe_password": v.get("pppoe_password", "")})
        elif c["wan"].get("mode") == "pppoe":
            c["wan"]["mode"] = "dhcp"
        mo = v.get("mgmt_on", "none")
        if mo == "none" or (mo == "bond" and not members):
            c["mgmt_net"].update({"iface": "", "vlan": 0, "address": "", "gateway": ""})
        else:
            c["mgmt_net"].update({"iface": "bond0" if mo == "bond" else mo, "vlan": int(v.get("mgmt_vlan") or 0) if not NV.vlan_problem(v.get("mgmt_vlan") or 0) else 0,
                                  "mode": "static", "address": (v.get("mgmt_addr") or "").strip(), "gateway": (v.get("mgmt_gw") or "").strip(),
                                  "only": bool(v.get("mgmt_only", True))})
        return c

    def validate(self, ctx, v):
        import copy
        trial = self._apply(copy.deepcopy(S.netvirt.defaults(ctx.c)), v)
        if v.get("use") and v.get("bond_members") and len(v["bond_members"]) < 2:
            return "A bond needs at least two ports (or leave all ports off for no bond)."
        if v.get("use") and v.get("mgmt_on", "none") == "none" and not S.netvirt.in_use(trial):
            return "Nothing to set up: choose a bond, a VLAN tag, PPPoE or a management network, or untick the first box."
        p = S.netvirt.problems(ctx.p, trial, [n["name"] for n in ctx.nics] if ctx.nics else None)
        return p[0] if p else None

    def commit(self, ctx, v):
        self._apply(ctx.c, v)

    def plan(self, ctx):
        return []           # the netconfig stage plans (and applies) the whole network

    def apply(self, inst):
        pass                # written by the netconfig stage (Installer.write_roles -> netvirt.apply_bootstrap)


# --------------------------------------------------------------------------
# management link: bond (link aggregation) + VLAN tag - the same fields in the text and the graphical installer
# --------------------------------------------------------------------------
def _bonded(v):
    return bool([x for x in (v.get("bond_with") or []) if x != v.get("iface")])


def mgmt_link_fields(n, nics, profile=None):
    """Fields after the NIC choice (key 'iface' in the same form, or the GUI's radio rows): extra NICs to bond, bond options, VLAN id"""
    NL.ensure(n, profile)
    b = n["bond"]
    wired = [x for x in nics if not x.get("wifi")]
    f = []
    if len(wired) > 1:
        f.append(Field("bond_with", "Bond with (link aggregation)", "multi", [x for x in n["ifaces"][1:]],
                       [(x["name"], x["name"] + "  " + x.get("mac", "")) for x in wired], optional=True,
                       hint="Tick more NICs to combine them with the management NIC into one bond (failover or LACP)"))
        f.append(Field("bond_mode", "Bond mode", "list", b["mode"], [(m, NL.BOND_MODE_TEXT[m]) for m in NL.BOND_MODES], width=60,
                       visible=_bonded, hint="802.3ad needs an LACP group on the switch; active-backup works everywhere"))
        f.append(Field("bond_hash", "Transmit hash policy", "choice", b["xmit_hash_policy"], [(h, h) for h in NL.HASH_POLICIES],
                       visible=lambda v: _bonded(v) and v.get("bond_mode") in NL.HASH_MODES, advanced=True))
        f.append(Field("bond_lacp", "LACP rate", "choice", b["lacp_rate"], [("fast", "fast (1 s)"), ("slow", "slow (30 s)")],
                       visible=lambda v: _bonded(v) and v.get("bond_mode") == "802.3ad", advanced=True))
        f.append(Field("bond_miimon", "Link check interval (ms)", "text", str(b["miimon"]), width=8, visible=_bonded, advanced=True,
                       validate=lambda v, a: None if str(v).strip().isdigit() and 1 <= int(v) <= NL.MIIMON_MAX
                       else f"A number of milliseconds, 1-{NL.MIIMON_MAX}"))
    f.append(Field("vlan", "VLAN tag", "text", str(n["vlan"]) if n["vlan"] else "", width=6, optional=True,
                   hint="802.1Q VLAN id 1-4094 when the switch port only carries tagged frames; empty = untagged",
                   validate=lambda v, a: None if not str(v).strip() or (str(v).strip().isdigit() and 1 <= int(v) <= 4094)
                   else "VLAN id: a number 1-4094, or empty for untagged"))
    return f


def commit_mgmt_link(n, v, first, profile=None):
    """form values -> management section (first = the chosen management NIC); returns the problems (empty = ok)"""
    NL.ensure(n, profile)
    members = [first] + [x for x in (v.get("bond_with") or []) if x != first] if first else []
    n["iface"], n["ifaces"] = first, members
    b = n["bond"]
    if len(members) > 1:
        b["mode"] = v.get("bond_mode") or b["mode"]
        b["xmit_hash_policy"] = v.get("bond_hash") or b["xmit_hash_policy"]
        b["lacp_rate"] = v.get("bond_lacp") or b["lacp_rate"]
        if str(v.get("bond_miimon", "")).strip().isdigit():
            b["miimon"] = int(v["bond_miimon"])
    n["vlan"] = NL.vlan_int(str(v.get("vlan", "") or "").strip())
    return NL.problems(n)


class ServicesStage(Stage):
    id, title, short = "services", "Services", "Services"
    intro = "Choose which optional services start at boot. Required services are always enabled."

    def optional(self, p, desktop_type=False):
        from . import desktop
        # on a desktop edition libvirtd belongs to the "Run virtual machines on this computer" box, not to this page
        return [s for s in p.get("services_optional", []) if s in p["services"] and not (desktop_type and s in desktop.VM_SERVICES)]

    def required(self, p, desktop_type=False, c=None):
        """always-on services; on a desktop NetworkManager owns the network, so the server's dhcpcd/iwd are not among them, and the VM services
        (manager, libvirtd ...) are only there when "Run virtual machines on this computer" is ticked"""
        from . import desktop
        gone = list(desktop.REPLACED) if desktop_type else []
        if desktop_type:
            gone += desktop.vm_services_held_back({"install_type": "desktop", "run_vms": bool((c or {}).get("run_vms"))})
        return [s for s in p["services"] if s not in self.optional(p, desktop_type) and s != "sshd" and s not in gone]

    def fields(self, ctx):
        p, c = ctx.p, ctx.c
        info = p.get("service_info", {})
        dt = c.get("install_type") == "desktop"
        opts = [(s, f"{s} - {info.get(s, '')}".rstrip(" -")) for s in self.optional(p, dt)]
        f = [Field("req", "Always on", "info", ", ".join(self.required(p, c.get("install_type") == "desktop", c)) or "-")]
        if opts:
            f.append(Field("opt", "Optional services", "multi", [s for s in self.optional(p, dt) if s not in c["services_off"]], opts,
                           hint=ctx.hint("Space toggles the highlighted service (Left/Right moves)", "Untick a service to leave it off at boot")))
        else:
            f.append(Field("none", "There are no optional services for this product.", "label"))
        if S.updchan.enabled(p):
            f.append(Field("update_channel", "Update channel", "choice", c.get("update_channel") or S.updchan.default(p), S.updchan.options(p),
                           hint="Where updates come from; changeable later on the web UI (System) and the console menu"))
        if S.updpolicy.enabled(p):
            f.append(Field("update_track", "Update track", "choice", c.get("update_track") or S.updpolicy.default_track(p), S.updpolicy.tracks(p, _image_version()),
                           hint="Which builds this machine follows. Stable has no release yet: until it has, the machine follows Daily"))
            f.append(Field("updates_policy", "Updates", "choice", c.get("updates_policy") or S.updpolicy.DEFAULT_UPDATES, S.updpolicy.UPDATES,
                           hint="What may be installed. Changeable later on the Updates page and with `horcrux updates set`"))
        return f

    def commit(self, ctx, v):
        if "opt" in v:
            ctx.c["services_off"] = [s for s in self.optional(ctx.p, ctx.c.get("install_type") == "desktop") if s not in v["opt"]]
        if v.get("update_channel"):
            ctx.c["update_channel"] = v["update_channel"]
        if v.get("update_track"):
            ctx.c["update_track"] = v["update_track"]
        if v.get("updates_policy"):
            ctx.c["updates_policy"] = v["updates_policy"]

    def validate(self, ctx, v):
        if "update_channel" in v:
            return S.updchan.problem(ctx.p, v["update_channel"])
        if "update_track" in v or "updates_policy" in v:
            ps = S.updpolicy.problems(ctx.p, {"update_track": v.get("update_track", ctx.c.get("update_track")),
                                              "updates_policy": v.get("updates_policy", ctx.c.get("updates_policy"))})
            return ps[0] if ps else None
        return None

    def plan(self, ctx):
        from . import desktop
        gone = list(desktop.REPLACED if ctx.c.get("install_type") == "desktop" else []) + list(desktop.vm_services_held_back(ctx.c))
        on = [s for s in ctx.p["services"] if s not in ctx.c["services_off"] and s != "sshd" and s not in gone]
        out = ["Enable at boot: " + ", ".join(on)]
        if ctx.c["services_off"]:
            out.append("Left disabled: " + ", ".join(ctx.c["services_off"]))
        if S.updchan.enabled(ctx.p) and ctx.c.get("update_channel"):
            out.append(f"Update channel: {ctx.c['update_channel']}")
        if S.updpolicy.enabled(ctx.p):
            out.append(f"Update track: {S.updpolicy.summary(ctx.c)}")
        return out


class HardeningStage(Stage):
    id, title, short = "hardening", "Security hardening", "Hardening"
    intro = ("Secure defaults are pre-selected. Anything that weakens security is OFF and marked as a risk. "
             "Nothing here locks you out of the console.")

    def fields(self, ctx):
        c, p = ctx.c, ctx.p
        return [
            Field("ssh_enabled", "Enable the SSH server", "check", c["ssh_enabled"],
                  hint="Key-only root login unless password login is enabled below"),
            Field("sysctl", "Kernel and network hardening (sysctl)", "check", c["sysctl_hardening"],
                  hint="Restricts kernel pointers/dmesg/BPF, disables ICMP redirects, enables SYN cookies"),
            Field("pwauth", "Allow SSH password login", "check", c["ssh_password_auth"], advanced=True,
                  hint="OFF is recommended: root can then log in over SSH with a key only",
                  visible=lambda v: v.get("ssh_enabled", True)),
            Field("warn", "WARNING: password SSH login exposes the system to password guessing from the network.", "label", "",
                  hint="warn", visible=lambda v: v.get("pwauth") and v.get("ssh_enabled", True)),
            Field("conopen", "Open console menu (no login on the console)", "check", c["console_open"], advanced=True,
                  hint="OFF (default): the console asks for the root password first. ON = OPNsense style: anyone at the console can use the menu"),
            Field("warn2", "WARNING: anyone with physical or VM-console access can then reset the admin password.", "label", "",
                  hint="warn", visible=lambda v: v.get("conopen")),
        ]

    def commit(self, ctx, v):
        c = ctx.c
        c["ssh_enabled"] = bool(v["ssh_enabled"])
        c["sysctl_hardening"] = bool(v["sysctl"])
        c["ssh_password_auth"] = bool(v["pwauth"]) and c["ssh_enabled"]
        c["console_open"] = bool(v["conopen"])

    def plan(self, ctx):
        c = ctx.c
        out = []
        if c["ssh_enabled"]:
            out.append("SSH on: " + ("PASSWORD login ON (risk)" if c["ssh_password_auth"] else "key-only, no password login"))
        else:
            out.append("SSH server disabled")
        out.append("Kernel/network sysctl hardening: " + ("on" if c["sysctl_hardening"] else "off"))
        out.append("Console menu: " + ("OPEN (no login, risk)" if c["console_open"] else "after root login"))
        return out


class RoleStage(Stage):
    """host security role (docs/OCCLUMENCY.md): server (default) | occlumency. Only offered by a profile that sets occlumency_role (Horcrux server)."""
    id, title, short = "role", "Security role", "Role"
    intro = ("The default role is a normal Horcrux server. The Occlumency role makes the host a minimal, headless hypervisor: its network, USB and audio "
             "devices are claimed by vfio-pci at boot and are meant for service VMs behind the IOMMU. Nothing changes for the server role.")

    def applies(self, ctx):
        return bool(ctx.p.get("occlumency_role")) and ctx.c.get("install_type", "server") != "desktop"

    def fields(self, ctx):
        c = ctx.c
        return [
            Field("role", "Role of this host", "choice", c.get("role", "server"),
                  [("server", "Server (default): web UI, shell login, host network"),
                   ("occlumency", "Occlumency: secure headless host, devices claimed by vfio-pci (needs ZFS)")],
                  hint="Opt-in. A reversible change: a boot environment is taken before the role is applied on the first boot"),
            Field("occ_net", "Also claim the network cards (the host will have NO network of its own)", "check", c.get("role_accept_network_loss", False),
                  visible=lambda v: v.get("role") == "occlumency", advanced=True,
                  hint="A claimed NIC leaves the host itself without network (the network service VM serves the domains only). OFF = NICs stay with the host"),
            Field("occ_warn", "Occlumency isolation statement: KVM, the host kernel stays in the trusted base; it has had no independent review.",
                  "label", "", hint="warn", visible=lambda v: v.get("role") == "occlumency"),
        ]

    def commit(self, ctx, v):
        ctx.c["role"] = v.get("role", "server")
        ctx.c["role_accept_network_loss"] = bool(v.get("occ_net")) and ctx.c["role"] == "occlumency"

    def validate(self, ctx, v):
        if v.get("role") == "occlumency" and ctx.c.get("fs") != "zfs":
            return "The Occlumency role needs the ZFS file system (boot environments are its rollback). Choose ZFS on the disk page, or the Server role."
        return None

    def plan(self, ctx):
        c = ctx.c
        if c.get("role", "server") != "occlumency":
            return ["Role: server (default)"]
        out = ["Role: Occlumency (secure headless host). Applied on the first boot after a boot environment snapshot; reboot afterwards claims the devices",
               "Isolation statement: KVM, host kernel in TCB (no independent review yet)"]
        out.append("Network cards: " + ("CLAIMED, the host will have no network of its own" if c.get("role_accept_network_loss") else "stay with the host"))
        out.append("USB controllers and audio devices: claimed by vfio-pci")
        return out


class KernelStage(Stage):
    """kernel line (backend: kernelline.py, key kernel_line): offered when the profile sets kernel_line_choice"""
    id, title, short = "kernel", "Kernel", "Kernel"
    intro = ("Default follows the distribution's stable kernel. Newest is an opt-in: the newest kernel the package repositories carry, "
             "held at the newest line the installed OpenZFS module supports. The kernel switches with the first update of the installed "
             "system; the previous kernel stays in the boot menu, and the choice can be changed later (System > Packages > Kernel line).")

    def applies(self, ctx):
        from . import kernelline
        return kernelline.offered(ctx.p)

    def fields(self, ctx):
        from . import kernelline
        return [Field("line", "Kernel line", "choice", ctx.c.get("kernel_line", "default"), kernelline.LINES,
                      hint="Default is recommended; Newest gets new hardware support sooner")]

    def commit(self, ctx, v):
        ctx.c["kernel_line"] = v["line"]

    def plan(self, ctx):
        line = ctx.c.get("kernel_line", "default")
        if line == "newest":
            return ["Kernel line: newest (opt-in) - Portage pins written; the newest kernel OpenZFS supports arrives with the first update"]
        return ["Kernel line: default (the distribution's stable kernel)"]


class UseFlagsStage(Stage):
    id, title, short = "use_flags", "Software (USE flags)", "Software"
    ui = "custom"
    intro = "Choose a preset or tune individual Portage USE flags. The Portage sanity check runs live."

    def plan(self, ctx):
        from . import useflags
        c = ctx.c
        u = c["use"]
        out = [f"USE flag preset: {u['preset']}"]
        if u["flags"]:
            out.append(f"{len(u['flags'])} flag override(s): " + " ".join(("" if on else "-") + f for f, on in sorted(u["flags"].items())[:12])
                       + (" ..." if len(u["flags"]) > 12 else ""))
            meta = ctx.use_meta or useflags.load_meta()
            if meta:
                imp = useflags.impact(meta, useflags.effective_choices(meta, ctx.p, u))
                out.append(f"Writes /etc/portage/package.use; {imp['packages']} installed package(s) need a source rebuild "
                           f"(~{imp['minutes']} min, ~{imp['disk_mb']} MB build space) - done later, the system boots from binaries now")
        else:
            out.append("Image defaults (no USE changes): every package stays a pre-built binary")
        return out


class FinishStage(Stage):
    id, title, short = "finish", "Boot loader and finish", "Finish"
    ui = "none"

    def plan(self, ctx):
        return ["Install the boot loader (" + ("UEFI" if ctx.efi else "BIOS") + ") and unmount"]


class MachineStage(Stage):
    """machine profile + detected hardware layers, applied inside the new system from binary packages (machineprofile.py)"""
    id, title, short = "machine", "Machine profile and hardware support", "Machine"
    ui = "none"

    def applies(self, ctx):
        return bool(ctx.c.get("machine_profile") or ctx.c.get("_hw_layers"))

    def plan(self, ctx):
        mp = ctx.c.get("machine_profile") or {}
        out = []
        if mp:
            sw = mp.get("software", {})
            out.append(f"Machine profile {mp.get('machine', {}).get('hostname', '?')}: {len(sw.get('packages', [])) + len(sw.get('sets', []))} package(s)/set(s), "
                       f"{len(mp.get('users', []))} user(s), {len(mp.get('wifi', []))} Wi-Fi network(s) - binary packages from the binhosts")
        if ctx.c.get("_hw_layers"):
            out.append("Hardware support: " + ", ".join(ctx.c["_hw_layers"]))
        return out


class PkgUpdateStage(Stage):
    """newest binary packages of the update track, during the install (pkgupdate.py); no form: the answer file's [update] packages = "no" turns it off"""
    id, title, short = "pkgupdate", "Update to the newest packages", "Packages"
    ui = "none"

    def plan(self, ctx):
        from . import pkgupdate
        return pkgupdate.plan(ctx.c, ctx.p)


class DesktopStage(Stage):
    id, title, short = "desktop", "Desktop user", "Desktop"
    intro = "A touch-friendly desktop (sway, on-screen keyboard, pen) is installed for this machine."

    def applies(self, ctx):
        """only on a machine with a hardware profile that ships a desktop (Surface): user + autologin"""
        try:
            hp, _hm = S.hwprofile.detect()
        except Exception:  # noqa
            return False
        return bool(hp and hp.get("defaults", {}).get("desktop"))

    def fields(self, ctx):
        d = ctx.c["desktop"]
        return [Field("user", "User name", "text", d.get("user") or "surface", width=30,
                      validate=lambda v, a: None if re.fullmatch(r"[a-z_][a-z0-9_-]{0,30}", v or "") else "lower-case letters, digits, - and _"),
                Field("pw", "Password", "password", d.get("password", ""), width=40, hint="Min 12 chars. Needed to log in and for sudo. NOT the disk passphrase"),
                Field("pw2", "Confirm password", "password", d.get("password", ""), width=40),
                Field("auto", "Log in automatically on the console", "check", d.get("autologin", False),
                      hint="OFF (default, recommended): the login screen asks for the password after the disk passphrase. ON = WARNING: whoever has the tablet gets this session without a password")]

    def validate(self, ctx, v):
        if v["pw"] != v["pw2"]:
            return "The two passwords do not match."
        return (secretcheck.entry_problem(v["pw"], ctx.c)
                or (("root and the user must not share a password.") if v["pw"] and v["pw"] == ctx.c.get("root_password") else None)
                or S.password_problem(v["pw"], ctx.c["hostname"]))

    def commit(self, ctx, v):
        ctx.c["desktop"].update({"enable": True, "user": v["user"], "password": v["pw"], "autologin": bool(v["auto"])})

    def plan(self, ctx):
        d = ctx.c["desktop"]
        return [f"Create the desktop user {d.get('user') or '(not set)'}" + (" with automatic login" if d.get("autologin") else "")]

    def apply(self, inst):
        pass            # written by the hardware profile (hwprofile.apply_profile) while the finish stage configures the system


class T2Stage(Stage):
    """Apple T2 Mac (PCI 106b:1801): what the profile does and where the Wi-Fi firmware comes from (backend: t2.py, keys t2 / t2_firmware)"""
    id, title, short = "t2", "Apple T2 hardware", "T2 Mac"
    intro = "This Mac has the Apple T2 security chip."

    def applies(self, ctx):
        from . import t2
        want = str(ctx.c.get("t2", "auto")).lower()
        return want != "no" and (want in ("yes", "1", "true", "on") or bool(t2.detect()))

    def fields(self, ctx):
        from . import t2
        c = ctx.c
        found = [] if getattr(ctx, "dry", False) else t2.find_firmware_sources(["/mnt", "/media", "/run/media", "/root", "/home"])
        opts = [("auto", "Import automatically (first source found)" if found else "No firmware found: skip (add it later)"),
                ("none", "Skip: no Wi-Fi/Bluetooth until I import it")] + [(f["path"], f"{f['kind']}: {f['path']} ({f['apple']} Apple files)") for f in found]
        return [Field("info1", "Apple T2 Mac detected" + (f" ({t2.model()})" if t2.model() else ""), "label", "", hint="warn"),
                Field("info2", "Installs the T2 kernel (apple-bce keyboard in the passphrase prompt), fan control, Touch Bar and pm_async=off.", "label"),
                Field("fw", "Wi-Fi / Bluetooth firmware", "choice", c.get("t2_firmware", "auto"), opts,
                      hint="Apple firmware is never on the ISO. Put firmware.tar on a USB stick or point the installer at an old install")]

    def commit(self, ctx, v):
        ctx.c["t2_firmware"] = v["fw"]

    def plan(self, ctx):
        return [f"Apple T2 profile: T2 kernel, fan control, Touch Bar; Wi-Fi firmware: {ctx.c.get('t2_firmware', 'auto')}"]

    def apply(self, inst):
        pass            # done by the backend (t2.preflight in go(), t2.apply in profile_extras)


class GnomeStage(Stage):
    """the Desktop image variant: a normal user for the desktop session (GNOME, KDE or XFCE) (backend: desktop.py, keys user_name / user_fullname / user_password / user_autologin)"""
    id, title, short = "gnome", "Desktop user", "Desktop user"
    intro = "The desktop session needs a normal user account (the desktop never logs in as root)."

    def applies(self, ctx):
        from . import desktop
        return desktop.available(ISO_ROOT)

    def fields(self, ctx):
        from . import desktop
        c = ctx.c
        return [Field("user", "User name", "text", c["user_name"], width=30, validate=lambda v, a: desktop.user_problem(v)),
                Field("full", "Full name", "text", c["user_fullname"], width=30, optional=True),
                Field("pw", "Password", "password", c["user_password"], width=40, hint="Min 12 chars, mixed. NOT the disk passphrase"),
                Field("pw2", "Confirm password", "password", c["user_password"], width=40),
                Field("vms", desktop.VM_LABEL, "check", bool(c.get("run_vms"))),
                Field("vmsinfo", desktop.VM_HINT, "label"),
                *([Field("vmswarn", virt_text, "label", "", hint="warn")] if (virt_text := desktop.cpu_virt()[1]) else []),
                Field("auto", "Log in automatically", "check", c["user_autologin"], hint="OFF (default, recommended). ON = WARNING: whoever holds the laptop gets this session without a login password (the disk passphrase is the only lock)")]

    def validate(self, ctx, v):
        if v["pw"] != v["pw2"]:
            return "The two passwords do not match."
        return (secretcheck.entry_problem(v["pw"], ctx.c)
                or (("root and the user must not share a password.") if v["pw"] and v["pw"] == ctx.c.get("root_password") else None)
                or S.password_problem(v["pw"], ctx.c["hostname"]))

    def commit(self, ctx, v):
        c = ctx.c
        c["install_type"] = "desktop"
        c["user_name"], c["user_fullname"], c["user_password"] = v["user"], v["full"] or v["user"], v["pw"]
        c["user_autologin"] = bool(v["auto"])
        c["run_vms"] = bool(v.get("vms"))

    def plan(self, ctx):
        c = ctx.c
        return [f"Desktop image: {iso_install_type()[1].split(' - ')[0]} session for the user {c.get('user_name') or '(not set)'}" + (" with automatic login" if c.get("user_autologin") else ""),
                "Virtual machines on this computer: " + ("ON - the Horcrux web page and the VM service start at boot; the user is a web administrator" if c.get("run_vms") else "off - the manager is installed but not started (sudo horcrux-vm-host on)")]

    def apply(self, inst):
        pass            # desktop.apply runs from Installer.profile_extras


STAGES = [KeymapStage(), HostnameStage(), DiskStage(), ExtractStage(), RootpassStage(), DesktopStage(), T2Stage(), GnomeStage(), NetconfigStage(), NetAdvStage(),
          ServicesStage(), HardeningStage(), RoleStage(), KernelStage(), UseFlagsStage(), MachineStage(), PkgUpdateStage(), FinishStage()]
BY_ID = {s.id: s for s in STAGES}
UI_ORDER = [s.id for s in STAGES]
# disks must exist and be extracted before anything is written into the new system
APPLY_ORDER = ["disk", "extract", "keymap", "hostname", "rootpass", "desktop", "t2", "gnome", "netconfig", "netadv", "services", "hardening", "role", "kernel", "use_flags", "machine", "pkgupdate", "finish"]


def stage_list(ctx, ui_only=False):
    out = []
    for s in STAGES:
        if not s.applies(ctx):
            continue
        if ui_only and s.ui == "none":
            continue
        out.append(s)
    return out


def full_plan(ctx):
    """[(stage id, [actions])] in apply order: the same data the review page, `--plan` and the tests use."""
    return [(i, BY_ID[i].plan(ctx)) for i in APPLY_ORDER if BY_ID[i].applies(ctx)]


def run_stages(inst, only=None):
    """Apply every stage in sequence (Installer calls this; TUI, GUI and answer file all go through it)."""
    done = []
    for i in APPLY_ORDER:
        if only and i not in only:
            continue
        st = BY_ID[i]
        if not st.applies(inst.ctx()):
            continue
        if i in getattr(inst, "resume_done", ()) and i not in ("disk", "extract"):
            inst.log(f"== stage: {st.id} ({st.title}): finished by the earlier run, not repeated")
            done.append(i)
            continue
        inst.log(f"== stage: {st.id} ({st.title})")
        st.apply(inst)
        done.append(i)
        if hasattr(inst, "journal"):
            inst.journal(i)
    return done


def form_values(fields):
    return {f.key: f.value for f in fields}


def visible_fields(fields, values=None):
    vals = values if values is not None else form_values(fields)
    return [f for f in fields if f.visible is None or f.visible(vals)]


def first_problem(stage, ctx, fields):
    """Run every field validator + the stage validator exactly like the 'Next' button does. -> (field|None, message)|None"""
    vals = form_values(fields)
    vis = visible_fields(fields, vals)
    for f in vis:
        if f.kind in ("label", "info"):
            continue
        if f.validate and not (f.optional and not f.value):
            e = f.validate(f.value, {x.key: x.value for x in vis})
            if e:
                return f, e
    e = stage.validate(ctx, {x.key: x.value for x in vis})
    return (None, e) if e else None
