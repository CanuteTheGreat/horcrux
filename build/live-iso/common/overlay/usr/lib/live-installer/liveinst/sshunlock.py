"""Opt-in REMOTE (ssh) UNLOCK of an encrypted install (dracut module `horcrux-sshunlock`, package sys-kernel/horcrux-unlock).

Owner rule (2026-12-01): no automatic unlock. The passphrase is still typed on every boot; this only lets an AUTHORIZED KEY HOLDER type it over the network
instead of at the console. Default OFF. Nothing derived from the passphrase is stored anywhere (no key file, no wrapped secret).

Answer file / machine profile:

    [unlock]
    ssh = true                          # default false
    ssh_keys = ["ssh-ed25519 AAAA..."]  # public keys allowed to unlock (default: the install's [global] ssh_keys)
    net_wait_s = 30                     # seconds the initramfs waits for a DHCP lease per attempt (default 30, 5..300)

What the installer writes into the target (BEFORE the initramfs is built):
    /etc/horcrux/unlock/authorized_keys           public keys only (the module ties each to the forced command /sbin/hx-ssh-unlock)
    /etc/horcrux/unlock/dropbear_ed25519_host_key the machine's persistent initramfs host key (made here with dropbearkey, 0600)
    /etc/dracut.conf.d/93-horcrux-sshunlock.conf  adds the module (wired DHCP + dropbear + NIC/USB drivers only exist in the initramfs when enabled)
    kernel args: rd.hx.netwait=N (only when not the default)
"""
import os
import re

DEFAULT_NET_WAIT = 30
DIR = "/etc/horcrux/unlock"
KEYS = DIR + "/authorized_keys"
HOSTKEY = DIR + "/dropbear_ed25519_host_key"
CONF = "/etc/dracut.conf.d/93-horcrux-sshunlock.conf"
MODULE = "horcrux-sshunlock"
CONF_TEXT = ("# Horcrux: remote (ssh) unlock of the encrypted root: wired DHCP + dropbear in the initramfs, authorized keys only,\n"
             "# forced command that supplies the typed passphrase to the pending prompt. Remove this file + `dracut -f` to turn it off.\n"
             f'add_dracutmodules+=" {MODULE} "\n')
# OpenSSH public key lines dropbear understands (a trailing comment is fine; options in front are NOT accepted: the module adds the forced command)
KEY_RE = re.compile(r"^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(?:256|384|521)) [A-Za-z0-9+/]+={0,3}( [^\n]*)?$")


def key_problem(k):
    k = str(k).strip()
    if not KEY_RE.match(k):
        return "not an OpenSSH public key line (ssh-ed25519 / ssh-rsa / ecdsa-sha2-nistp*; no options in front)"
    return ""


def from_answers(c, a):
    """answer file / profile [unlock] -> config keys"""
    u = a.get("unlock", {}) if isinstance(a, dict) else {}
    c["unlock_ssh"] = bool(u.get("ssh", False))
    ks = u.get("ssh_keys", [])
    c["unlock_ssh_keys"] = [ks] if isinstance(ks, str) else [str(x) for x in ks]
    c["unlock_net_wait"] = int(u.get("net_wait_s", DEFAULT_NET_WAIT))


def effective_keys(c):
    return list(dict.fromkeys(k.strip() for k in (c.get("unlock_ssh_keys") or c.get("ssh_keys") or []) if str(k).strip()))


def encrypted(c):
    """does this install have a passphrase-unlocked root (native-encrypted ZFS or LUKS)?"""
    from . import luksroot, testmachine
    if testmachine.requested(c):
        return False
    return bool(luksroot.is_luks(c) or (c.get("fs") == "zfs" and c.get("zfs_encrypt")))


def validate(c, init=None):
    """problems (strings); nothing when the feature is off. `init` = the init system of the image (openrc | systemd | None = not checked)"""
    if not c.get("unlock_ssh"):
        return []
    errs = []
    if init == "systemd":
        errs.append("unlock.ssh is not available on the systemd images yet (the initramfs module hooks the scripted OpenRC initramfs); use an OpenRC image")
    if not encrypted(c):
        errs.append("unlock.ssh needs an encrypted install (ZFS with encryption, or XFS+LUKS): there is no passphrase to type otherwise")
    keys = effective_keys(c)
    if not keys:
        errs.append("unlock.ssh needs at least one public key (unlock.ssh_keys, or [global] ssh_keys)")
    for k in keys:
        why = key_problem(k)
        if why:
            errs.append(f"unlock.ssh_keys: {k[:40]}...: {why}")
    n = c.get("unlock_net_wait", DEFAULT_NET_WAIT)
    if not isinstance(n, int) or not 5 <= n <= 300:
        errs.append("unlock.net_wait_s must be a whole number of seconds between 5 and 300")
    return errs


def kernel_args(c):
    n = c.get("unlock_net_wait", DEFAULT_NET_WAIT)
    return f"rd.hx.netwait={n}" if c.get("unlock_ssh") and n != DEFAULT_NET_WAIT else ""


def summary(c):
    if not c.get("unlock_ssh"):
        return "remote (ssh) unlock: off"
    return f"remote (ssh) unlock: ON for {len(effective_keys(c))} key(s); the passphrase is still required"


def authorized_keys_text(c):
    return "# keys allowed to supply the disk passphrase over ssh in the initramfs (Horcrux sshunlock)\n" + "\n".join(effective_keys(c)) + "\n"


def prepare(inst):
    """BEFORE any initramfs is built (the XFS+LUKS path builds it in luksroot.configure_stage, ZFS in zfsswap/t2/zfsroot): module config, keys, host key"""
    c = inst.c
    if not c.get("unlock_ssh"):
        return
    inst.log("remote (ssh) unlock: writing the initramfs sshd config (authorized keys, persistent host key)")
    os.makedirs(f"{inst.target}{DIR}", mode=0o700, exist_ok=True)
    inst.write(KEYS, authorized_keys_text(c), 0o644)
    hk = f"{inst.target}{HOSTKEY}"
    if os.path.exists(hk):
        os.unlink(hk)
    inst.run(["dropbearkey", "-t", "ed25519", "-f", HOSTKEY], chroot=True)
    os.chmod(hk, 0o600)
    inst.write(CONF, CONF_TEXT, 0o644)
    extra = kernel_args(c)
    if extra:
        c["kernel_cmdline"] = (str(c.get("kernel_cmdline") or "") + " " + extra).strip()
