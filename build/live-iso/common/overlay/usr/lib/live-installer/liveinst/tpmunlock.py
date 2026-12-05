"""Unattended disk encryption for appliances (Patronus): ZFS native encryption whose key is sealed to the machine's TPM 2.0.

Owner rule (2026-11-03): a firewall must NEVER wait for a human at the console. So encryption is used only when it can be
unlocked without one: a working TPM 2.0 on this hardware -> encrypted pool, key sealed to the TPM (PCR 7 policy), unsealed by
the initramfs (dracut module `tpm-unlock`). No working TPM -> NO encryption and no prompt, ever. The installer decides this
by itself (`decide`) and shows which one it chose and why.

Owner rule "no insecure auto-unlock" (2026-12-01 audit): a key sealed to PCR 7 protects only when PCR 7 means something. With Secure
Boot OFF, PCR 7 is the same constant on every boot of this machine, so ANY operating system started from a USB stick gets the key
from the TPM: the disk would be called "encrypted" while protecting almost nothing. So `decide` refuses to seal unless Secure Boot
is enabled, in user mode and measured (`secureboot_state`). An administrator who accepts the weaker guarantee (a stolen DISK is
still unreadable without this TPM) says so explicitly (answer file `[disk] encryption = "tpm-no-secureboot"`); the installer then
reports "encrypted (disk-theft protection only ...)" and writes /etc/tpm-unlock/state so the installed system can show it. Extra PCRs
(for example 11, a UKI's measured kernel/initrd/command line) are a profile choice: `tpm_pcrs = "7,11"`; PCRs that change with every
firmware or boot-loader update (0, 2, 4) are refused, because a failed unseal means a prompt on a firewall.

The pool key is 32 random bytes written as 64 hex digits (zfs keyformat=hex). It exists on tmpfs (0600) only during the install.
The same hex string is the RECOVERY KEY shown once at the end of the install: the stock ZFS prompt accepts it if the TPM ever
refuses to unseal (replaced board, firmware change that moves PCR 7).
"""
import json
import os
import re
import secrets
import shutil
import subprocess
import tempfile

PCR = "sha256:7"
DIR = "/etc/tpm-unlock"
EFIVARS = "/sys/firmware/efi/efivars"
EFI_GLOBAL = "8be4df61-93ca-11d2-aa0d-00a0c9c1b2a3"
OPT_IN = "tpm-no-secureboot"            # answer file [disk] encryption value: accept TPM-only binding with Secure Boot off
PCRS_REFUSED = {0, 2, 4}                # change with firmware / boot loader updates: a failed unseal would stop the firewall at a prompt
MODULE = "tpm-unlock"
TCTI = "device:/dev/tpmrm0"
TOOLS = ("tpm2_createprimary", "tpm2_create", "tpm2_load", "tpm2_unseal", "tpm2_createpolicy", "tpm2_pcrread", "tpm2_startauthsession",
         "tpm2_policypcr", "tpm2_flushcontext")


def new_key():
    return secrets.token_hex(32)        # 64 hex digits = 256 bit


def pcr_spec(profile=None):
    """`sha256:7` or `sha256:7,11` from the profile key tpm_pcrs ("7" or "7,11"): 7 is always part of it (Secure Boot state)."""
    raw = str((profile or {}).get("tpm_pcrs", "7")).replace(" ", "")
    try:
        n = sorted({int(x) for x in raw.split(",") if x != ""})
    except ValueError:
        raise ValueError(f"tpm_pcrs {raw!r}: comma separated PCR numbers")
    if 7 not in n:
        raise ValueError("tpm_pcrs must include 7 (Secure Boot state)")
    bad = [x for x in n if x in PCRS_REFUSED or not 0 <= x <= 23]
    if bad:
        raise ValueError(f"tpm_pcrs {bad}: these PCRs change with firmware/boot-loader updates (or do not exist), the key would stop unsealing")
    return "sha256:" + ",".join(str(x) for x in n)


def _efivar_value(name):
    """last byte of an EFI global variable (SecureBoot / SetupMode: 1 byte after the 4 attribute bytes), None when unreadable"""
    try:
        with open(f"{EFIVARS}/{name}-{EFI_GLOBAL}", "rb") as f:
            data = f.read()
    except OSError:
        return None
    return data[-1] if len(data) > 4 else None


def _pcr_is_zero(pcr_num):
    r = _run(["tpm2_pcrread", f"sha256:{pcr_num}"])
    if r.returncode:
        return None
    m = re.search(r"0x([0-9A-Fa-f]{64})", r.stdout)
    return None if not m else int(m.group(1), 16) == 0


def secureboot_state():
    """what PCR 7 means on this boot: {efi, enabled, user_mode, measured, ok, why}. ok = Secure Boot enabled, in user mode (not setup mode:
    no platform key enrolled = anyone can enrol theirs) and PCR 7 really measured (non-zero: firmware extended it)."""
    s = {"efi": os.path.isdir(EFIVARS), "enabled": False, "user_mode": False, "measured": False, "ok": False, "why": ""}
    if not s["efi"]:
        s["why"] = "this machine booted in BIOS/legacy mode (no UEFI, no Secure Boot)"
        return s
    sb, setup = _efivar_value("SecureBoot"), _efivar_value("SetupMode")
    s["enabled"], s["user_mode"] = sb == 1, setup == 0
    if sb is None:
        s["why"] = "the firmware does not report a Secure Boot state"
    elif not s["enabled"]:
        s["why"] = "Secure Boot is OFF in the firmware"
    elif not s["user_mode"]:
        s["why"] = "Secure Boot is enabled but the firmware is in setup mode (no platform key enrolled)"
    else:
        z = _pcr_is_zero(7)
        s["measured"] = z is False
        if not s["measured"]:
            s["why"] = "PCR 7 is not measured by the firmware" if z else "PCR 7 could not be read"
    s["ok"] = s["enabled"] and s["user_mode"] and s["measured"]
    return s


def _run(argv, **kw):
    env = dict(os.environ, TPM2TOOLS_TCTI=TCTI)
    return subprocess.run(argv, capture_output=True, text=True, timeout=kw.pop("timeout", 60), env=env, **kw)


def seal_cmds(workdir, keyfile, pcr=PCR):
    """argv list sealing `keyfile` under a PCR policy (pure: unit tested). Primary key = deterministic ECC primary in the owner hierarchy."""
    w = workdir
    return [
        ["tpm2_createprimary", "-C", "o", "-g", "sha256", "-G", "ecc", "-c", f"{w}/prim.ctx"],
        ["tpm2_pcrread", pcr, "-o", f"{w}/pcr.bin"],
        ["tpm2_createpolicy", "--policy-pcr", "-l", pcr, "-f", f"{w}/pcr.bin", "-L", f"{w}/policy.dat"],
        ["tpm2_create", "-C", f"{w}/prim.ctx", "-i", keyfile, "-L", f"{w}/policy.dat", "-a", "fixedtpm|fixedparent|noda",
         "-u", f"{w}/key.pub", "-r", f"{w}/key.priv"],
    ]


def unseal_cmds(workdir, pubpriv_dir, pcr=PCR):
    w = workdir
    return [
        ["tpm2_createprimary", "-C", "o", "-g", "sha256", "-G", "ecc", "-c", f"{w}/prim2.ctx"],
        ["tpm2_load", "-C", f"{w}/prim2.ctx", "-u", f"{pubpriv_dir}/key.pub", "-r", f"{pubpriv_dir}/key.priv", "-c", f"{w}/key.ctx"],
        ["tpm2_unseal", "-c", f"{w}/key.ctx", "-p", f"pcr:{pcr}", "-o", f"{w}/out.key"],
    ]


def _have_device():
    if os.environ.get("LIVEINST_TPM") in ("0", "1"):
        return os.environ["LIVEINST_TPM"] == "1"
    return os.path.exists("/dev/tpmrm0")


def selftest():
    """(ok, why): a TPM 2.0 that really works = seal a throw-away value to PCR 7 and unseal it again, exactly what the installer and
    the initramfs will do. A TPM that exists but fails this (broken firmware, locked out, disabled) counts as 'no TPM'."""
    if os.environ.get("LIVEINST_TPM") == "0":
        return False, "no TPM 2.0 (forced off)"
    if not os.path.exists("/dev/tpmrm0"):
        return False, "no TPM 2.0 device (/dev/tpmrm0) on this machine"
    miss = [t for t in ("tpm2_createprimary", "tpm2_create", "tpm2_load", "tpm2_unseal", "tpm2_createpolicy", "tpm2_pcrread") if not shutil.which(t)]
    if miss:
        return False, "the image has no tpm2-tools (" + ", ".join(miss) + ")"
    w = tempfile.mkdtemp(prefix="tpmtest")
    try:
        probe = os.path.join(w, "probe.key")
        with open(probe, "w") as f:
            f.write(new_key())
        for argv in seal_cmds(w, probe):
            r = _run(argv)
            if r.returncode:
                return False, f"the TPM cannot seal a key ({argv[0]}: {(r.stderr or r.stdout).strip().splitlines()[-1:] or ['failed']})"
        for argv in unseal_cmds(w, w):
            r = _run(argv)
            if r.returncode:
                return False, f"the TPM cannot unseal a key ({argv[0]}: {(r.stderr or r.stdout).strip().splitlines()[-1:] or ['failed']})"
        if open(os.path.join(w, "out.key")).read() != open(probe).read():
            return False, "the TPM returned a different key than was sealed"
        return True, "a working TPM 2.0 (seal + unseal self-test passed)"
    except (OSError, subprocess.SubprocessError) as e:
        return False, f"the TPM self-test failed: {e}"
    finally:
        shutil.rmtree(w, ignore_errors=True)


def evaluate(profile, tpm_ok=None, sb=None, accept_no_secureboot=False):
    """(encrypt, why, weak, weak_reason) for a profile with encryption = "tpm-or-none". Never returns an option that needs a typed passphrase.
    A working TPM is not enough: the key is sealed only to a measured Secure Boot chain (see the module docstring); `accept_no_secureboot`
    (the answer file's explicit "tpm-no-secureboot") seals anyway and says what that does and does not protect. weak = sealed without it."""
    if (profile or {}).get("encryption") != "tpm-or-none":
        return False, "this product profile does not choose encryption by itself", False, ""
    ok, why = selftest() if tpm_ok is None else tpm_ok
    if not ok:
        return False, f"NOT encrypted: {why}. An appliance must boot without anyone typing a passphrase, so without a working TPM there is no encryption", False, ""
    s = secureboot_state() if sb is None else sb
    if s.get("ok"):
        return True, ("encrypted (ZFS native, AES-256-GCM): the key is sealed to the TPM 2.0 and bound to the measured Secure Boot chain (PCR 7), "
                      "the system boots without a passphrase and another operating system started on this machine does not get the key"), False, ""
    reason = s.get("why") or "Secure Boot is not enabled and measured"
    if accept_no_secureboot:
        return True, (f"encrypted (disk-theft protection ONLY, accepted by the administrator): the key is sealed to the TPM 2.0 but {reason}, so any operating system "
                      "started from a USB stick on THIS machine gets the key from the TPM. A stolen disk is unreadable; a stolen machine is not. "
                      "Enable Secure Boot (user mode, keys enrolled) and reinstall to close that"), True, reason
    return False, (f"NOT encrypted: {reason}. A TPM key sealed without Secure Boot is released to any operating system started on this machine, which would only look like "
                   f"encryption, so the installer refuses to seal it. Enable Secure Boot in the firmware setup and install again, or accept disk-theft-only protection "
                   f"with encryption = \"{OPT_IN}\" in the answer file"), False, reason


def decide(profile, tpm_ok=None, sb=None, accept_no_secureboot=False):
    """(encrypt: bool, why: str): evaluate() without the weak flag"""
    return evaluate(profile, tpm_ok, sb, accept_no_secureboot)[:2]


def dracut_conf():
    return ('# written by the installer: unattended unlock of the encrypted ZFS root (TPM 2.0, dracut module %s)\n'
            'add_dracutmodules+=" %s zfs "\n'
            'add_drivers+=" tpm tpm_tis tpm_tis_core tpm_crb "\n'
            'install_optional_items+=" /usr/lib64/libtss2-tcti-device.so.0 /usr/lib/libtss2-tcti-device.so.0 "\n' % (MODULE, MODULE))


def seal_to_target(inst, key_hex):
    """seal key_hex and write the blobs into the target (/etc/tpm-unlock); returns the recovery key (= key_hex)"""
    pcr = pcr_spec(getattr(inst, "p", None))
    w = tempfile.mkdtemp(prefix="tpmseal")
    try:
        kf = os.path.join(w, "in.key")
        fd = os.open(kf, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            f.write(key_hex)
        for argv in seal_cmds(w, kf, pcr):
            r = _run(argv)
            if r.returncode:
                from .system import InstallError
                raise InstallError(f"TPM sealing failed at {argv[0]}: {(r.stderr or r.stdout).strip()[-300:]}")
        t = f"{inst.target}{DIR}"
        os.makedirs(t, mode=0o700, exist_ok=True)
        for n in ("key.pub", "key.priv"):
            shutil.copyfile(f"{w}/{n}", f"{t}/{n}")
            os.chmod(f"{t}/{n}", 0o600)
        with open(f"{t}/pcr", "w") as f:
            f.write(pcr)
        # what the seal protects, for the installed system (console / web UI read it): written at install time, never trusted for the unlock itself
        weak = bool(getattr(inst, "c", {}).get("tpm_weak"))
        with open(f"{t}/state", "w") as f:
            json.dump({"pcr": pcr, "secureboot_bound": not weak, "protects": "stolen disk only" if weak else "stolen disk and other operating systems on this machine",
                       "reason": getattr(inst, "c", {}).get("tpm_weak_reason", "")}, f)
        os.chmod(t, 0o700)
        # prove the blob unseals again before the disk depends on it
        for argv in unseal_cmds(w, t, pcr):
            r = _run(argv)
            if r.returncode:
                from .system import InstallError
                raise InstallError(f"TPM unseal check failed at {argv[0]}: {(r.stderr or r.stdout).strip()[-300:]}")
        if open(f"{w}/out.key").read() != key_hex:
            from .system import InstallError
            raise InstallError("TPM unseal returned a different key")
        inst.write("/etc/dracut.conf.d/92-tpm-unlock.conf", dracut_conf())
    finally:
        shutil.rmtree(w, ignore_errors=True)
    return key_hex


def initramfs_problems(lsinitrd_text):
    miss = []
    for need in ("tpm2_unseal", "tpm2_load", "tpm2_createprimary", "etc/tpm-unlock/key.priv", "etc/tpm-unlock/key.pub", "libtss2-tcti-device", "tpm-zfskey"):
        if need not in lsinitrd_text:
            miss.append(need)
    return miss
