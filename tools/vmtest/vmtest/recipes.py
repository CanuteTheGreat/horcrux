"""Reusable multi-step procedures for the two products: unattended install from the live ISO.

Shared by install_smoke.py and every scenario that needs an installed Horcrux/Patronus node.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import tempfile
import time

PW = "Kx9!mQv2-tle-77Zp"          # >= 12 chars, mixed: passes the installer's strength rules
PROJECTS = {
    "horcrux": dict(svc="horcrux-api", port=443, web_user="hxadmin", health="/api/health"),
    "patronus": dict(svc="patronus-web", port=443, web_user="pxadmin", health="/login"),
}


def answer_toml(project, pubkey, pwhash, lan_ip="10.77.0.1", fs="ext4", luks=None, disks=("/dev/vda",), zfs_raid=None, zfs_pool=None, hostname=None, mgmt=(), preset="minimal", update_packages=None):
    """mgmt: extra TOML lines for [network.management] (Horcrux), e.g. interfaces / vlan / an inline bond table.
    update_packages=False: [update] packages = false, the installer does not fetch the newest packages from the binhost during the install
    (an image built after 2026-12-26 does, and a lab with a NATing router then installs for 30+ min instead of 3)"""
    p, P = project, PROJECTS[project]
    hostname = hostname or f"{p}-vmt.test.lan"          # several nodes of one test need their own names
    L = ["[global]", 'keyboard = "us"', 'timezone = "Europe/Berlin"', f'hostname = "{hostname}"', 'email = "ops@example.test"',
         f'root_password_hash = "{pwhash}"', f'ssh_keys = ["{pubkey}"]', "ssh_password_auth = false", "console_menu_open = false",
         "", "[disk]", f'filesystem = "{fs}"', *([f'luks_passphrase = "{luks}"'] if luks else []),
         *([f'zfs_raid = "{zfs_raid}"'] if zfs_raid else []), *([f'zfs_pool = "{zfs_pool}"'] if zfs_pool else []),
         "disks = [" + ", ".join(f'"{d}"' for d in disks) + "]", "", "[user]", f'name = "{P["web_user"]}"', f'password_hash = "{pwhash}"', "",
         "[hardening]", "ssh = true", "sysctl = true", "", "[use_flags]", f'preset = "{preset}"', "",
         *(["[update]", "packages = false", ""] if update_packages is False else [])]
    L += ["[network.management]", 'mode = "dhcp"', *mgmt] if p == "horcrux" else ["[network.wan]", 'mode = "dhcp"', "", "[network.lan]", f'address = "{lan_ip}/24"']
    return "\n".join(L) + "\n"


def make_answers(project, work=None, **kw):
    """-> (answers.img path, ssh private key path, root/web password). ssh key is authorised for root by the answer file."""
    work = work or tempfile.mkdtemp(prefix="vmt-ans-")
    key = os.path.join(work, "key")
    subprocess.check_call(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "vmtest", "-f", key])
    pwhash = subprocess.check_output(["openssl", "passwd", "-6", "-salt", "vmtest01", PW]).decode().strip()
    d = os.path.join(work, "a")
    os.mkdir(d)
    open(f"{d}/answer.toml", "w").write(answer_toml(project, open(key + ".pub").read().strip(), pwhash, **kw))
    img = os.path.join(work, "answers.img")
    subprocess.check_call(["mke2fs", "-q", "-t", "ext4", "-L", f"{project.upper()}-ANSWERS", "-d", d, img, "8M"])
    return img, key


def wait_progress(q, pat, quiet, redrive=None, tries=0):
    """Wait for `pat` on the serial console with NO total limit: ends on the match, on QEMU exiting, or after `quiet` s without a new serial byte.
    On such a silence `redrive()` (e.g. press the menu keys again) is called up to `tries` times before giving up. Returns the match or None."""
    last_len, last_t, used = -1, time.time(), 0
    while True:
        m = q.expect(pat, 1)
        if m or not q.alive():
            return m or q.expect(pat, 0)
        with q.lock:
            ln = len(q.buf)
        if ln != last_len:
            last_len, last_t = ln, time.time()
        elif time.time() - last_t >= quiet:
            if redrive is None or used >= tries:
                return None
            used += 1
            redrive()
            last_t = time.time()


def unattended_install(m, n, install_timeout=1700, update=True):
    """Drive GRUB (serial submenu, automated entry), wait for AUTOINSTALL-OK and for the VM to power itself off.
    Then swap to the installed disk (eject media, fresh NVRAM) so the next n.start() is the first boot."""
    q = n.start().q

    def drive_menu():
        q.send("s")                   # serial-console submenu, then 4 = automated install (entry hotkeys, gen-grub-cfg.sh)
        time.sleep(1.5)
        q.send("4")

    # No fixed 90 s / 120 s timers (runs 63808, 64624: kvm2 sat at the GRUB menu with nothing booting and the red line said only "no kernel in 90 s"):
    # wait on PROGRESS (serial bytes), give a menu that took no key one more try, and fail with the console tail when the guest is silent.
    r = wait_progress(q, r"Serial console \(ttyS0", n.T(120))
    m.check(f"{n.name}:grub-menu-reached", r, "" if r else f"no console output for {n.T(120):.0f} s: {q.serial_tail(300)!r}")
    time.sleep(2)
    drive_menu()
    r = wait_progress(q, r"(Linux version|Booting|OpenRC|systemd)", n.T(45), redrive=lambda: (q.send("\x1b"), time.sleep(1), drive_menu()), tries=3)
    m.check(f"{n.name}:kernel-boot-started", r, "" if r else f"GRUB took the keys {3} times and nothing booted: {q.serial_tail(300)!r}")
    m.check(f"{n.name}:live-userland-up", q.expect(r"AUTOINSTALL-START", n.T(420)), "answer file found")
    bad = q.expect(r"(ANSWER-FILE-ERROR[^\n]*|No answer file found[^\n]*)", 3, consume=False)
    m.check(f"{n.name}:answer-file-accepted", not bad, bad.group(0).decode() if bad else "validated")
    r = q.expect(r"AUTOINSTALL-(OK|FAILED[^\n]*)", n.T(install_timeout), consume=False)
    m.check(f"{n.name}:installer-finished", r and b"AUTOINSTALL-OK" in r.group(0), r.group(0).decode() if r else "timeout")
    m.check(f"{n.name}:vm-stopped-after-install", q.wait_exit(n.T(180)), "installer powers the VM off")
    n.eject_media()
    n.reset_nvram()
    n.update_after_boot = m if update else None      # packages.bring_up_to_date runs at the first horcrux-api wait_for_unit (vmtest/packages.py)


def firstboot_over(n):
    """the image's first boot is over: its tree sync (horcrux-firstboot, emerge-webrsync) no longer runs"""
    return n.execute("! pgrep -f '[h]orcrux-firstboot' >/dev/null && ! pgrep -x emerge-webrsync >/dev/null", 30)[0] == 0


def build_stage_a(m, n, out_base, out_key, key_path, install_timeout=5400, firstboot_timeout=2700):
    """STAGE A of the prepared images (vmtest/imgstore.py): the published image installed, booted once, its first boot finished, powered off cleanly;
    the disk is flattened into `out_base` and the ssh key the answer file authorises is copied to `out_key`. Used by the scenarios' `mode=base`.
    A first boot that does not finish is an error: a half-prepared base must never be stored."""
    unattended_install(m, n, install_timeout=install_timeout, update=False)
    n.start()
    n.q.expect(r"login:", n.T(120))                  # a hint only: ssh decides
    n.wait_for_ssh(900)
    n.wait_until(lambda: firstboot_over(n), firstboot_timeout, 15, "the first boot (tree sync) to finish")
    n.execute("sync; poweroff", 15)
    m.check("stage-a-powered-off", n.q.wait_exit(n.T(300)), "clean power off before the disk is copied")
    subprocess.check_call(["qemu-img", "convert", "-O", "qcow2", n.disks[0], out_base])
    shutil.copyfile(key_path, out_key)
    os.chmod(out_key, 0o600)
    m.check("stage-a-written", os.path.getsize(out_base) > 1 << 29, out_base)
