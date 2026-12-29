#!/usr/bin/env python3
"""QEMU test: erase-disk install with ZFS NATIVE ENCRYPTION, passphrase at boot, boot environments and rollback.

  zfs-enc-test.py --iso X.iso --out DIR [--desktop] [--t2-fake]

Phases (UEFI, USB stick, unattended answer file with encryption=true):
  1. install (qemu-test.py's auto flow), disk is ENCRYPTED zfs: ESP + /boot ext4 + rpool
  2. boot #1 on the serial console: the initramfs asks for the passphrase, the test types it, SSH comes up
     asserts: encryption=aes-256-gcm keyformat=passphrase keylocation=prompt keystatus=available, ashift 12, zstd, autotrim,
     datasets (ROOT/horcrux home var/log var/lib/libvirt recordsize 64K), /boot + ESP unencrypted, zram swap (no ZFS swap),
     the passphrase is nowhere on the unencrypted partitions or in the logs, no Apple firmware on the public image,
     pre-upgrade snapshot hook, `horcrux-be snapshot` + change + `horcrux-be rollback`
  3. boot #2 with NO serial console and NO PS/2 keyboard (q35 i8042=off): the passphrase is typed on the emulated USB keyboard
     (QMP send-key) at the VGA prompt (screenshot saved), the system boots into the ROLLED-BACK boot environment: the change is gone.
  4. --desktop: GDM + GNOME Wayland session processes are running and the login screen is on the VGA console (screenshot).
     XFCE edition (ISO name horcrux-xfce-*, or --de xfce): LightDM + its GTK greeter instead, no user session before the login.
     KDE edition (ISO name horcrux-kde-*, or --de kde): SDDM + its Wayland (kwin_wayland) greeter, no user session before the login, and the
     kwallet-pam login wallet stack (sddm + sddm-autologin PAM lines) intact.
  --fs xfs-luks: the portable XFS-on-LUKS2 layout instead of ZFS (encrypted LVM swap, root LOCKED, no root password in the answer file): passphrase
     typed on the serial console at boot #1 and on the USB keyboard at boot #2, then the same desktop checks.
  --ssh-unlock: the OPT-IN remote unlock ([unlock] ssh = true in the answer file, dracut module horcrux-sshunlock): the boot WAITS at the prompt (nothing
     unlocks by itself), the initramfs sshd answers only the authorized key (a wrong key is refused, only the forced command runs), a wrong passphrase is
     refused and the boot keeps waiting, the right one over ssh boots the system; then `horcrux-unlock ssh-disable` -> nothing listens in the initramfs and the
     console prompt still works, `ssh-enable` -> it works again. Works with ZFS (desktop = horcrux-unlock prompt, server = stock ZFS prompt) and --fs xfs-luks.
Evidence in --out; exit 0 = all steps passed.
"""
import argparse, base64, hashlib, importlib.util, json, os, re, subprocess, sys, time, types

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("qt", os.path.join(HERE, "qemu-test.py"))
qt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qt)
init_cmds = qt.init_cmds          # init-aware guest snippets (OpenRC / systemd), loaded by qemu-test.py

PASSPHRASE = "correct horse battery staple 2026"
SNI_TEST = "aW1wb3J0IGdpCmdpLnJlcXVpcmVfdmVyc2lvbigiR2lvIiwgIjIuMCIpCmZyb20gZ2kucmVwb3NpdG9yeSBpbXBvcnQgR2lvLCBHTGliClhNTCA9ICIiIjxub2RlPjxpbnRlcmZhY2UgbmFtZT0ib3JnLmtkZS5TdGF0dXNOb3RpZmllckl0ZW0iPgo8cHJvcGVydHkgbmFtZT0iQ2F0ZWdvcnkiIHR5cGU9InMiIGFjY2Vzcz0icmVhZCIvPjxwcm9wZXJ0eSBuYW1lPSJJZCIgdHlwZT0icyIgYWNjZXNzPSJyZWFkIi8+PHByb3BlcnR5IG5hbWU9IlRpdGxlIiB0eXBlPSJzIiBhY2Nlc3M9InJlYWQiLz4KPHByb3BlcnR5IG5hbWU9IlN0YXR1cyIgdHlwZT0icyIgYWNjZXNzPSJyZWFkIi8+PHByb3BlcnR5IG5hbWU9Ikljb25OYW1lIiB0eXBlPSJzIiBhY2Nlc3M9InJlYWQiLz48cHJvcGVydHkgbmFtZT0iTWVudSIgdHlwZT0ibyIgYWNjZXNzPSJyZWFkIi8+Cjxwcm9wZXJ0eSBuYW1lPSJJdGVtSXNNZW51IiB0eXBlPSJiIiBhY2Nlc3M9InJlYWQiLz48L2ludGVyZmFjZT48L25vZGU+IiIiClAgPSB7IkNhdGVnb3J5IjogKCJzIiwgIkFwcGxpY2F0aW9uU3RhdHVzIiksICJJZCI6ICgicyIsICJoeC10ZXN0IiksICJUaXRsZSI6ICgicyIsICJoeCB0cmF5IHRlc3QiKSwgIlN0YXR1cyI6ICgicyIsICJBY3RpdmUiKSwKICAgICAiSWNvbk5hbWUiOiAoInMiLCAibmV0d29yay13aXJlZCIpLCAiTWVudSI6ICgibyIsICIvTk9fREJVU01FTlUiKSwgIkl0ZW1Jc01lbnUiOiAoImIiLCBGYWxzZSl9Ck5BTUUgPSAib3JnLmtkZS5TdGF0dXNOb3RpZmllckl0ZW0tNDI0Mi0xIgpsb29wID0gR0xpYi5NYWluTG9vcCgpCnJlcyA9IHt9CmRlZiBnZXRwKGNvbm4sIHNlbmRlciwgcGF0aCwgaWZhY2UsIG5hbWUpOgogICAgdCwgdiA9IFBbbmFtZV0KICAgIHJldHVybiBHTGliLlZhcmlhbnQodCwgdikKZGVmIG9uX2J1cyhjb25uLCBuYW1lKToKICAgIGNvbm4ucmVnaXN0ZXJfb2JqZWN0KCIvU3RhdHVzTm90aWZpZXJJdGVtIiwgR2lvLkRCdXNOb2RlSW5mby5uZXdfZm9yX3htbChYTUwpLmludGVyZmFjZXNbMF0sIE5vbmUsIGdldHAsIE5vbmUpCmRlZiBvbl9uYW1lKGNvbm4sIG5hbWUpOgogICAgdHJ5OgogICAgICAgIGNvbm4uY2FsbF9zeW5jKCJvcmcua2RlLlN0YXR1c05vdGlmaWVyV2F0Y2hlciIsICIvU3RhdHVzTm90aWZpZXJXYXRjaGVyIiwgIm9yZy5rZGUuU3RhdHVzTm90aWZpZXJXYXRjaGVyIiwgIlJlZ2lzdGVyU3RhdHVzTm90aWZpZXJJdGVtIiwKICAgICAgICAgICAgICAgICAgICAgICBHTGliLlZhcmlhbnQoIihzKSIsIChOQU1FLCkpLCBOb25lLCBHaW8uREJ1c0NhbGxGbGFncy5OT05FLCA1MDAwLCBOb25lKQogICAgICAgIEdMaWIudGltZW91dF9hZGQoMTUwMCwgbGFtYmRhOiBjaGVjayhjb25uKSkKICAgIGV4Y2VwdCBFeGNlcHRpb24gYXMgZToKICAgICAgICByZXNbImVyciJdID0gc3RyKGUpCiAgICAgICAgbG9vcC5xdWl0KCkKZGVmIGNoZWNrKGNvbm4pOgogICAgZm9yIHAgaW4gKCJSZWdpc3RlcmVkU3RhdHVzTm90aWZpZXJJdGVtcyIsICJJc1N0YXR1c05vdGlmaWVySG9zdFJlZ2lzdGVyZWQiKToKICAgICAgICByID0gY29ubi5jYWxsX3N5bmMoIm9yZy5rZGUuU3RhdHVzTm90aWZpZXJXYXRjaGVyIiwgIi9TdGF0dXNOb3RpZmllcldhdGNoZXIiLCAib3JnLmZyZWVkZXNrdG9wLkRCdXMuUHJvcGVydGllcyIsICJHZXQiLAogICAgICAgICAgICAgICAgICAgICAgICAgICBHTGliLlZhcmlhbnQoIihzcykiLCAoIm9yZy5rZGUuU3RhdHVzTm90aWZpZXJXYXRjaGVyIiwgcCkpLCBOb25lLCBHaW8uREJ1c0NhbGxGbGFncy5OT05FLCA1MDAwLCBOb25lKQogICAgICAgIHJlc1twXSA9IHIudW5wYWNrKClbMF0KICAgIGxvb3AucXVpdCgpCkdpby5idXNfb3duX25hbWUoR2lvLkJ1c1R5cGUuU0VTU0lPTiwgTkFNRSwgR2lvLkJ1c05hbWVPd25lckZsYWdzLk5PTkUsIG9uX2J1cywgb25fbmFtZSwgbGFtYmRhICphOiAocmVzLnNldGRlZmF1bHQoImVyciIsICJuYW1lIGxvc3QiKSwgbG9vcC5xdWl0KCkpKQpHTGliLnRpbWVvdXRfYWRkKDE1MDAwLCBsb29wLnF1aXQpCmxvb3AucnVuKCkKcHJpbnQoIlNOSS1SRVNVTFQiLCByZXMpCg=="      # registers a StatusNotifierItem with the watcher the AppIndicator extension provides
# every installed .desktop file's TryExec/Exec binary must exist, or GNOME/XFCE hides the app
DESKTOP_EXEC_CHECK = "echo aW1wb3J0IGdsb2IsIG9zLCByZSwgc2hsZXgsIHNodXRpbCwgc3lzCm1pc3MgPSBbXQpmb3IgZiBpbiBzb3J0ZWQoZ2xvYi5nbG9iKCIvdXNyL3NoYXJlL2FwcGxpY2F0aW9ucy8qKi8qLmRlc2t0b3AiLCByZWN1cnNpdmU9VHJ1ZSkpOgogICAgdHJ5OgogICAgICAgIHR4dCA9IG9wZW4oZiwgZXJyb3JzPSJyZXBsYWNlIikucmVhZCgpLnNwbGl0KCJbRGVza3RvcCBBY3Rpb24iKVswXQogICAgZXhjZXB0IE9TRXJyb3I6CiAgICAgICAgY29udGludWUKICAgIGt2ID0gZGljdChsLnNwbGl0KCI9IiwgMSkgZm9yIGwgaW4gdHh0LnNwbGl0bGluZXMoKSBpZiAiPSIgaW4gbCBhbmQgbm90IGwuc3RhcnRzd2l0aCgiIyIpKQogICAgaWYga3YuZ2V0KCJOb0Rpc3BsYXkiLCAiIikubG93ZXIoKSA9PSAidHJ1ZSIgb3Iga3YuZ2V0KCJIaWRkZW4iLCAiIikubG93ZXIoKSA9PSAidHJ1ZSIgb3Iga3YuZ2V0KCJUeXBlIiwgIkFwcGxpY2F0aW9uIikgIT0gIkFwcGxpY2F0aW9uIjoKICAgICAgICBjb250aW51ZQogICAgZm9yIGtleSBpbiAoIlRyeUV4ZWMiLCAiRXhlYyIpOgogICAgICAgIHYgPSBrdi5nZXQoa2V5KQogICAgICAgIGlmIG5vdCB2OgogICAgICAgICAgICBjb250aW51ZQogICAgICAgIHRyeToKICAgICAgICAgICAgdCA9IHNobGV4LnNwbGl0KHYpCiAgICAgICAgZXhjZXB0IFZhbHVlRXJyb3I6CiAgICAgICAgICAgIHQgPSB2LnNwbGl0KCkKICAgICAgICB3aGlsZSB0IGFuZCAodFswXSA9PSAiZW52IiBvciAiPSIgaW4gdFswXSk6CiAgICAgICAgICAgIHQgPSB0WzE6XQogICAgICAgIGlmIHQgYW5kIHRbMF0gbm90IGluICgic2giLCAiYmFzaCIpIGFuZCBub3Qgc2h1dGlsLndoaWNoKHRbMF0pIGFuZCBub3QgKHRbMF0uc3RhcnRzd2l0aCgiLyIpIGFuZCBvcy5hY2Nlc3ModFswXSwgb3MuWF9PSykpOgogICAgICAgICAgICBtaXNzLmFwcGVuZChmIntvcy5wYXRoLmJhc2VuYW1lKGYpfTp7a2V5fT17dFswXX0iKQpwcmludCgiREVTS1RPUC1GSUxFUy1DSEVDS0VEIiwgbGVuKGdsb2IuZ2xvYigiL3Vzci9zaGFyZS9hcHBsaWNhdGlvbnMvKiovKi5kZXNrdG9wIiwgcmVjdXJzaXZlPVRydWUpKSkKcHJpbnQoIkRFU0tUT1AtRklMRVMtTUlTU0lORyIsICIgIi5qb2luKG1pc3MpIGlmIG1pc3MgZWxzZSAibm9uZSIpCg== | base64 -d | python3"
USER_PW = "Xv5#kP2-lima-48Qr"


# `emerge -puDN @world` on a fresh image: judge the FULL output, not a tail window. Informational notices ("The following packages are
# causing rebuilds", dist-kernel bumps, warnings) are fine; only real blocker markers fail the step (they used to push
# "Calculating dependencies" out of a tail -25 window and trip on the words "warning"/"conflict").
WORLD_BLOCKERS = r"\[blocks |is blocking|blocked by|masked by|Multiple package instances|!!! All ebuilds|keyword changes are necessary|The following mask changes|REQUIRED_USE flag constraints|profile is invalid"
WORLD_RESOLVE_CMD = ("emerge -puDN @world > /tmp/world.txt 2>&1; rc=$?; tail -25 /tmp/world.txt; "
                     "echo CALC=$(grep -c 'Calculating dependencies' /tmp/world.txt); "
                     f"echo BLOCK=$(grep -cE '{WORLD_BLOCKERS}' /tmp/world.txt); echo RC=$rc")


def world_resolve_verdict(o):
    m = lambda k: (re.findall(k + r"=(\d+)", o) or [None])[-1]
    rc, calc, block = m("RC"), m("CALC"), m("BLOCK")
    if rc != "0":
        return False, f"emerge exited {rc}"
    if not calc or int(calc) < 1:
        return False, "no 'Calculating dependencies' in the full output"
    if block is None or int(block) > 0:
        return False, f"{block} real blocker marker line(s)"
    return True, "resolves, no blocker markers"



def zfs_scrub_progress(o):
    """the (scanned, issued) byte counters of a running scrub in `zpool status` output, or None"""
    m = re.search(r"scan:\s+scrub in progress.*?\n\s+(\S+)(?: / \S+)? scanned.*?(\S+)(?: / \S+)? issued", o, re.S)
    return (m.group(1), m.group(2)) if m else None

class ZRun(qt.Runner):
    def __init__(self, a):
        ns = types.SimpleNamespace(iso=a.iso, project="horcrux", arch=qt.HOST_ARCH, mode="uefi", media="usb", flow="auto", fs=getattr(a, "fs", "zfs"),
                                   zfs_raid="single", ssh_password_opt_in=False, static_ip="", lan_ip="10.77.0.1", console_open=False,
                                   out=a.out, mem=a.mem, cpu=a.cpu, restarts=0, disk_gb=a.disk_gb, tpm="none", tpm_negative=False,
                                   init=a.init or ("systemd" if "-systemd-" in os.path.basename(a.iso) else "openrc"))
        super().__init__(ns)
        self.z = a
        self.luks = getattr(a, "fs", "zfs") == "xfs-luks"
        self.de = getattr(a, "de", "") or next((d for d in ("xfce", "kde") if f"-{d}-" in os.path.basename(a.iso)), "gnome")
        self.no_ps2 = False
        self.vga_only = False

    def qemu_args(self, iso, installed, nvars):
        args = super().qemu_args(iso, installed, nvars)
        if self.no_ps2 and not iso:
            i = args.index("-machine")
            args[i + 1] = args[i + 1] + ",i8042=off"
            args += ["-device", "usb-kbd,bus=xhci.0"]     # the ONLY keyboard: like the T2 Mac, whose keyboard is a USB device
        if (self.z.desktop or self.z.server) and getattr(self.z, "rtc_base", "") and not getattr(self, "resume_boot", False):
            # (not on the hibernate RESUME boot: a hibernated machine's hardware clock keeps running while it is off, so the resumed kernel finds the RTC
            # at "now"; restoring the image against an RTC 140 days in the PAST is a state no real machine is in, and the guest died seconds later with
            # QEMU exit 0 in runs 3087/3150/3168/3447/3824/3825 once the clock was stepped forward again. The months-off clock gates run on the other boots.)
            # a MONTHS-OFF hardware clock on every boot, like gringotts' first real boot (RTC in July, installed in November): the installer must write a
            # good time to the RTC (checked in the install log) and the installed system must get its clock stepped by chrony once the network is up
            args += ["-rtc", f"base={self.z.rtc_base}"]
        if self.z.desktop and not iso:
            args += ["-audiodev", "none,id=hxaudio", "-device", "intel-hda", "-device", "hda-duplex,audiodev=hxaudio"]   # a real ALSA card: wpctl/gsd-sound/volume keys need a sink
        return args

    def step(self, name, ok, info=""):
        """record + print; a failed step does NOT stop the run once the installed system is up (all findings in one pass)"""
        self.res["steps"][name] = {"ok": bool(ok), "info": info}
        print(f"[{'PASS' if ok else 'FAIL'}] {name} {info}", flush=True)
        json.dump(self.res, open(f"{self.a.out}/result.json", "w"), indent=1)
        if not ok:
            self.failed = getattr(self, "failed", []) + [name]
            if name in ("answer-file-built", "installer-finished", "boot1-passphrase-prompt", "boot1-ssh-after-passphrase", "vm-stopped-after-install"):
                sys.exit(1)

    # --- answers
    def toml(self, pubkey, pwhash):
        t = ["[global]", 'keyboard = "us"', 'timezone = "UTC"', 'hostname = "zfs-enc.test.lan"', 'email = "ops@example.test"',
             f'ssh_keys = ["{pubkey}"]', "ssh_password_auth = false", f't2 = "{self.z.t2}"']
        if not self.luks:
            t.insert(5, f'root_password_hash = "{pwhash}"')        # the LUKS run is the shipped shape: root has NO password (locked), the key is the way in
        if self.z.desktop:
            t.append('install_type = "desktop"')
            # this gate proves the manager-on desktop (web API, services): the installer's "Run virtual machines on this computer" box ticked
            # (default OFF; vm-choice-test.py covers unticked and the old answer file)
            t += ["", "[desktop]", "run_vms = true"]
        if self.luks:
            t += ["", "[disk]", 'filesystem = "xfs-luks"', 'disks = ["/dev/vda"]', f'luks_passphrase = "{PASSPHRASE}"']
        else:
            t += ["", "[disk]", 'filesystem = "zfs"', 'zfs_raid = "single"', 'disks = ["/dev/vda"]', "encryption = true"]
        if self.z.hibernate:
            t.append('swap = "hibernate"')
        if not self.luks:
            t.append(f'passphrase = "{PASSPHRASE}"')
        if getattr(self.z, "ssh_unlock", False):
            t += ["", "[unlock]", "ssh = true", f'ssh_keys = ["{pubkey}"]', "net_wait_s = 20"]
        t += ["", "[network.management]", 'mode = "dhcp"', ""]
        # desktop: the owner's login user; server: the web-UI administrator (the web UI signs in system users, so the installer requires one)
        uh = subprocess.check_output(["openssl", "passwd", "-6", "-salt", "qemuuser1", USER_PW]).decode().strip()
        t += ["[user]", "name = \"" + ("owner" if self.z.desktop else "hxadmin") + "\"", f'password_hash = "{uh}"', ""]
        return "\n".join(t)

    def run(self):
        a = self.z
        os.makedirs(a.out, exist_ok=True)
        self.disk, self.disk2, self.answers = f"{a.out}/target.qcow2", f"{a.out}/target2.qcow2", f"{a.out}/answers.img"
        nvars = f"{a.out}/OVMF_VARS.fd"
        subprocess.check_call(["qemu-img", "create", "-q", "-f", "qcow2", self.disk, f"{a.disk_gb}G"])
        qt.pflash_vars(nvars)
        self.key = f"{a.out}/test_key"
        for f in (self.key, self.key + ".pub"):
            if os.path.exists(f):
                os.unlink(f)
        subprocess.check_call(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "qemu-test", "-f", self.key])
        self.pub = open(self.key + ".pub").read().strip()
        pwhash = subprocess.check_output(["openssl", "passwd", "-6", "-salt", "qemutest1", qt.PW]).decode().strip()
        qt.make_answer_image(self.answers, "horcrux", self.toml(self.pub, pwhash))
        self.step("answer-file-built", True, "encryption=true, passphrase typed by the harness only")
        if a.fake_t2 and a.expect_t2_refusal:
            return self.t2_guard(nvars)
        self.phase1(nvars)
        self.boot1(nvars)
        if a.server:
            self.boot2_server(nvars)      # reboot into the installed system on the serial console (no VGA / USB keyboard)
        elif self.luks:
            self.boot2_luks(nvars)
        else:
            self.boot2(nvars)
        if a.hibernate and not self.luks:
            self.hibernate_phase(nvars)
        self.res["ok"] = not getattr(self, "failed", [])
        json.dump(self.res, open(f"{a.out}/result.json", "w"), indent=1)
        if getattr(self, "failed", []):
            print("FAILED STEPS:", ", ".join(self.failed))
            sys.exit(1)
        print("ALL PASS zfs-encrypted", "desktop" if a.desktop else "server")

    def t2_guard(self, nvars):
        """public image has no T2 kernel: on a (fake) T2 Mac the installer must refuse an ENCRYPTED install instead of
        producing a system whose passphrase prompt has no keyboard"""
        a = self.z
        vm = qt.VM("1-t2guard", self.qemu_args(a.iso, False, nvars), a.out)
        try:
            self.step("grub-menu-reached", vm.expect_raw(r"Serial console \(ttyS0", 120))
            time.sleep(2)
            vm.send("s")                       # boot menu hotkeys (common/boot/gen-grub-cfg.sh): serial-console submenu, 4 = automated
            time.sleep(1.5)
            vm.send("4")
            self.step("live-userland-up", vm.expect_raw(r"AUTOINSTALL-START", 420), "live system booted, answer file found")
            m = vm.expect_raw(r"AUTOINSTALL-(OK|FAILED[^\n]*)", 900, consume=False)
            txt = m.group(0).decode(errors="replace") if m else "timeout"
            self.step("t2-detected-and-install-refused-without-t2-kernel", m and b"FAILED" in m.group(0) and b"T2 kernel" in m.group(0), txt[:200])
            seen = vm.expect_raw(r"Apple T2 Mac detected[^\n]*", 5, consume=False)
            self.step("t2-profile-announced", seen, seen.group(0).decode(errors="replace") if seen else "no announcement")
        finally:
            if vm.alive():
                vm.p.kill()
        self.res["ok"] = not getattr(self, "failed", [])
        json.dump(self.res, open(f"{a.out}/result.json", "w"), indent=1)
        if getattr(self, "failed", []):
            sys.exit(1)
        print("ALL PASS t2 guard")

    # --- helpers
    def wait_ssh(self, timeout=420):
        end = time.time() + qt.T(timeout)
        while time.time() < end:
            if qt.ssh_banner(qt.FWD_SSH).startswith("SSH-"):
                time.sleep(3)
                rc, o = qt.ssh(qt.FWD_SSH, self.key, "echo up")
                if rc == 0 and "up" in o:
                    qt.ssh(qt.FWD_SSH, self.key, qt.HOLD_UPDATER)   # no cron-started update under the remaining (slow, TCG) gates
                    return True
            time.sleep(4)
        return False

    def sh(self, cmd, timeout=None):
        # the default scales with the emulation factor: under TCG a command that takes 20 s on KVM (systemctl list-unit-files, qfile) needs minutes
        # an explicit timeout is a KVM-speed budget too: scale it by the emulation factor (run 42756: zfsforce_checks' 120 s expired on the aarch64 TCG guest after the rollback boot -> three bogus [FAIL]s from `None` output)
        return qt.ssh(qt.FWD_SSH, self.key, cmd, timeout=int(qt.T(60)) if timeout is None else int(qt.T(timeout)))

    def sh_until(self, cmd, ok, label, tries=4, pause=20):
        """`sh` for a status query that can answer empty or late while an emulated guest is still busy (systemd's manager answers `systemctl list-unit-files`
        / `--failed` over D-Bus, whose 25 s call timeout expires under TCG load: runs 3161/3281 got an empty enabled list and `timeout` from a guest whose
        services were fine). Re-ask up to `tries` times until `ok(output)`; the caller asserts on the LAST answer, unchanged. A miss prints the manager state."""
        rc, o = self.sh(cmd, timeout=int(qt.T(120)))
        for _ in range(1, tries):
            if ok(o):
                break
            time.sleep(qt.T(pause))
            rc, o = self.sh(cmd, timeout=int(qt.T(120)))
        if not ok(o):
            _r, d = self.sh("export SYSTEMD_BUS_TIMEOUT=150; systemctl is-system-running 2>&1; cat /proc/loadavg; systemctl list-unit-files --state=enabled --no-legend --plain 2>&1 | head -3", timeout=int(qt.T(90)))
            print(f"[DIAG] {label}: no usable answer after {tries} tries; guest: " + re.sub(r"\s+", " ", d).strip()[:300], flush=True)
        return rc, o

    TRANSPORT_LOST = re.compile(r"closed by remote host|Connection reset|Broken pipe|Connection refused|kex_exchange_identification|Connection timed out", re.I)

    def vm_death_report(self, vm, label):
        """The guest's QEMU is gone (a 'closed by remote host' followed by 'Connection refused' on the forward = QEMU exited, not sshd): there is no\n        resumed system to re-attach to, and re-running the command cannot help. Print how QEMU ended (exit status: negative = killed by a signal,\n        0 = the guest powered itself off, with -no-reboot a guest reset/panic also ends it here), its stderr, the job cgroup's OOM counters and the\n        guest's last serial lines (kernel oops/panic, shutdown or hibernate messages), and return the one-line cause for the [FAIL] detail."""
        rc = vm.p.poll()
        err = ""
        try:
            err = open(f"{vm.out}/{vm.name}-qemu.err", errors="replace").read().strip()[-400:]
        except OSError:
            pass
        ev = ""
        try:
            ev = " ".join(open("/sys/fs/cgroup/memory.events").read().split())
        except OSError:
            pass
        dbg = ""
        try:
            raw = open(f"{vm.out}/{vm.name}-qemu-debug.log", errors="replace").read()
            # the register dumps fill the tail; the lines that NAME the reset (Triple fault, shutdown, exception) are what matters
            named = [l.strip() for l in raw.splitlines() if re.search(r"triple|shutdown|exception|fault|KVM|error|Servicing", l, re.I)][-15:]
            dbg = " | qemu -d cpu_reset: reset-naming lines: " + " / ".join(named) + " | log tail: " + raw.strip()[-600:].replace("\n", " / ")
        except OSError:
            pass
        err += dbg
        rs = getattr(vm, "reset_state", "")
        if rs:
            print("[DIAG] guest-vanished CPU state (QEMU held paused by -no-shutdown, registers read over HMP):\n" + rs[-6000:], flush=True)
            self.res["reset_state"] = rs
            for m in re.finditer(r"^RIP=([0-9a-f]{16})", rs, flags=re.M):
                tr = self.res.get("text_runtime")
                if tr:
                    off = (int(m.group(1), 16) - int(tr, 16)) & (2**64 - 1)
                    self.res.setdefault("rip_offsets", []).append(f"{off:x}")
            err += f" | runstate/regs: {' '.join(rs.split()[:60])}"
        tail = qt.serial_tail(vm, 40)
        evs = list(getattr(vm, "events", []) or [])
        if evs:
            err += " | qmp events: " + " / ".join(evs[-12:])
        msg = f"{label}: QEMU exited during the command (exit status {rc}); qemu stderr: {err!r}; cgroup memory.events: {ev}{tail}"
        print("[DIAG] " + msg, flush=True)
        self.res.setdefault("vm_died_during_command", []).append(msg)
        return msg

    def sh_resilient(self, cmd, timeout=60, label="cmd", boot_id=None, attempts=3, vm=None):
        """`sh` for a LONG idempotent command right after a hibernate resume (or any idempotent command that rebuilds initramfs images, ssh-enable/-disable): when sshd drops the transport mid-command (rc 255, 'closed by remote
        host') the guest is still the same resumed system and the command's effect (a scrub) is intact, so re-attach over a fresh session and run it
        again. The caller's assertion on the output is unchanged. Every drop is explained (boot id, uptime, sshd state, log tail, dmesg) in
        res['ssh_transport_loss'] and printed, so a product cause (sshd restarted by a resume hook, guest reset) is visible, never silently retried."""
        rc, o = self.sh(cmd, timeout=timeout)
        for n in range(1, attempts):
            if rc != 255 or not self.TRANSPORT_LOST.search(o):
                break
            if vm is not None:
                # QEMU may still be mid-exit when ssh reports the drop (run 3168: the forward was already refused but poll() was not yet set): give it
                # a moment, and always show the guest's last serial lines at the first drop (what the guest was doing as it went down)
                try:
                    vm.p.wait(timeout=30)
                except Exception:
                    pass
                if not vm.alive():
                    return rc, o.strip() + " | " + self.vm_death_report(vm, label)
                qt.serial_tail(vm, 40)
            up = self.wait_ssh(180)
            _r, diag = self.sh("echo BOOT=$(cat /proc/sys/kernel/random/boot_id); uptime; "
                               "{ rc-service sshd status 2>&1 || systemctl status sshd ssh 2>&1 | head -5; } | head -5; "
                               "ps -o pid,lstart,args -C sshd | head -5; "
                               "{ tail -n 25 /var/log/messages /var/log/auth.log 2>/dev/null; journalctl -b -u sshd -u ssh -n 25 --no-pager 2>/dev/null; } | grep -iE 'sshd|ssh|chrony|time|clock|hx-|kill' | tail -15; "
                               "dmesg | tail -15", timeout=40)
            same = bool(boot_id) and boot_id in diag
            msg = f"{label}: ssh transport lost on attempt {n} ({o.strip()[:120]!r}); re-attached={up}; same boot id={same}\n{diag.strip()}"
            print("[DIAG] " + msg, flush=True)
            self.res.setdefault("ssh_transport_loss", []).append(msg)
            if not up:
                break
            rc, o = self.sh(cmd, timeout=timeout)
        return rc, o

    @staticmethod
    def scrub_state(o):
        """(done, progress-token) from `zpool status rpool`: done once a scrub FINISHED ('scrub repaired ... with N errors'); the token changes
        whenever the scrub scanned/issued more (None when no scrub is running and none finished)"""
        if re.search(r"scan:\s+scrub repaired .* with \d+ errors", o):
            return True, "done"
        m = zfs_scrub_progress(o)
        return False, m

    def scrub_wait(self, vm, boot_id, label="scrub-after-resume", idle=600, hard=None, poll=15):
        """Scrub the resumed pool and wait until it is finished. Replaces one blocking `zpool scrub -w` capped at 600 s (run 4083: the resumed guest was
        alive, pool ONLINE, and the single ssh command simply outlived its cap on the nested-KVM runner, so the harness saw only 'timeout'). The scrub is
        started (a scrub already running or paused is resumed), then `zpool status` is polled; the wait ends when the scrub finished, fails when it
        made NO progress (scanned/issued bytes unchanged) for `idle` seconds (`hard` = optional total cap, default none: no fixed time limit). The assertion on the final
        `zpool status` ('with 0 errors', 'No known data errors') is unchanged; a failure prints why the scrub is stuck (D-state tasks, load, zpool
        events, dmesg) instead of 'timeout'. Returns (rc, output) like sh()."""
        grep = "zpool status rpool | grep -E 'scan:|errors:|state:'"
        rc, o = self.sh_resilient("zpool scrub rpool 2>&1; zpool status rpool | sed -n '/scan:/,/config:/p'", timeout=int(qt.T(120)), label=label, boot_id=boot_id, vm=vm)
        t0 = last_change = time.time()
        prev, polls = None, 0
        while True:
            done, tok = self.scrub_state(o)
            if done:
                rc, o = self.sh_resilient(grep, timeout=int(qt.T(120)), label=label, boot_id=boot_id, vm=vm)
                print(f"[DIAG] {label}: scrub finished after {int(time.time() - t0)} s ({polls} polls)", flush=True)
                return rc, o
            if "paused" in o and "scrub" in o:
                self.sh_resilient("zpool scrub rpool 2>&1", timeout=int(qt.T(60)), label=label, boot_id=boot_id, vm=vm)
            if tok != prev:
                prev, last_change = tok, time.time()
            now = time.time()
            if rc != 0 and "timeout" not in o and not self.TRANSPORT_LOST.search(o) and polls > 2:
                return rc, o
            if now - last_change > qt.T(idle) or (hard and now - t0 > qt.T(hard)):
                _r, d = self.sh("cat /proc/loadavg; ps -eo pid,stat,wchan:24,comm | awk '$2 ~ /D/' | head -15; zpool events 2>&1 | tail -8; "
                                "zpool status rpool | head -15; dmesg | tail -20", timeout=int(qt.T(60)))
                msg = (f"{label}: scrub made no progress for {int(now - last_change)} s (total {int(now - t0)} s, progress token {tok!r}); guest: "
                       + re.sub(r"\s+", " ", d).strip()[:900])
                print("[DIAG] " + msg, flush=True)
                self.res.setdefault("scrub_stalled", []).append(msg)
                return 1, "scrub stalled: " + o.strip()[:200] + " | " + msg[-300:]
            time.sleep(qt.T(poll))
            polls += 1
            rc, o = self.sh_resilient("zpool status rpool | sed -n '/scan:/,/config:/p'", timeout=int(qt.T(120)), label=label, boot_id=boot_id, vm=vm)

    def vga_stable(self, vm, label, timeout=360):
        """wait until the VGA console shows something and then stops changing (= the passphrase prompt)"""
        end = time.time() + qt.T(timeout)
        prev, still, seen_text = None, 0, False
        while time.time() < end:
            ppm = vm.grab()
            if ppm:
                m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", ppm)
                px = ppm[m.end():] if m else b""
                nonblack = sum(1 for i in range(0, len(px), 97) if px[i] > 40)
                seen_text = seen_text or nonblack > 40
                if prev is not None and len(px) == len(prev):
                    diff = sum(1 for i in range(0, len(px), 97) if px[i] != prev[i])
                    still = still + 1 if (seen_text and diff < 6) else 0
                prev = px
                if still >= 4:
                    vm.shot(label)
                    return True
            time.sleep(2.5)
        vm.shot(label + "-timeout")
        return False

    # --- boot 1: serial passphrase
    def phase1(self, nvars):
        super().phase1(nvars)
        if (self.z.desktop or self.z.server) and getattr(self.z, "rtc_base", ""):
            self.install_rtc_check(f"{self.z.out}/1-install-serial.log")

    def boot1(self, nvars):
        a = self.z
        qt.pflash_vars(nvars)
        usb = self.luks and a.desktop        # LUKS desktop: /dev/console is the screen (tty0 last), so the prompt is answered on the USB keyboard, as on a laptop
        if usb:
            self.no_ps2 = True
        vm = qt.VM("2-boot1", self.qemu_args(None, True, nvars), a.out)
        try:
            if getattr(a, "ssh_unlock", False):
                self.ssh_unlock_boot1(vm, usb, nvars)
                return
            if usb:
                ok, up = self.type_passphrase_usb(vm, "passphrase-prompt-boot1")
                self.step("boot1-passphrase-prompt", ok, "VGA console settled at the LUKS passphrase prompt (/dev/console is tty0)")
                self.step("boot1-ssh-after-passphrase", up, "system came up after the passphrase typed on the USB keyboard")
                self.checks()
                self.sh("sync; reboot", timeout=15)
                t = time.time()
                while vm.alive() and time.time() - t < 90:
                    time.sleep(1)
                return
            m = vm.expect_raw(r"(?i)(encrypted zfs password|enter passphrase|password for rpool|disk passphrase(?! also works))[^\n]*", 420)
            self.step("boot1-passphrase-prompt", m, m.group(0).decode(errors="replace").strip() if m else "no prompt (system booted without asking?)")
            time.sleep(1)
            vm.send(PASSPHRASE + "\r")
            self.step("boot1-ssh-after-passphrase", self.wait_ssh(), "system came up after the passphrase")
            self.checks()
            if not self.luks:
                self.change_and_rollback()
            self.sh("sync; reboot", timeout=15)
            t = time.time()
            while vm.alive() and time.time() - t < 90:
                time.sleep(1)
        finally:
            if vm.alive():
                vm.p.kill()

    def checks_luks(self):
        """XFS on LUKS2 (portable layout): encrypted root + encrypted swap, root locked, passphrase only for the disk"""
        a = self.z
        self.luks_layout_checks("boot1")
        qt.no_autologin_config_gate(self.sh, self.step)
        qt.shadow_reuse_gate(self.sh, self.step, PASSPHRASE)
        rc, o = self.sh(f"grep -rIlF -- '{PASSPHRASE}' /etc /boot /var/log /root /var/lib/horcrux /run 2>/dev/null | head; echo done", timeout=int(qt.T(600)))   # reads every file under /boot + /var/log while the first-boot tree sync loads the guest: the default 60 s timed out (runs 39203, 38458, 38214: 'hits: timeout')
        if o.strip() == "timeout":
            _r, d = self.sh("du -sxk /etc /boot /var/log /root /var/lib/horcrux /run 2>&1 | tr '\\n' ' '; uptime", timeout=int(qt.T(120)))
            print("[DIAG] passphrase scan timed out; sizes (KiB) and load: " + d.strip(), flush=True)
        self.step("passphrase-not-stored-anywhere", o.strip() == "done", f"hits: {o.strip()}")
        rc, o = self.sh("passwd -S root | awk '{print $2}'; grep -c '^root:[^:]' /etc/shadow >/dev/null; getent shadow root | cut -d: -f2 | cut -c1")
        self.step("root-account-is-locked", o.split()[:1] == ["L"] and o.split()[-1:] in (["!"], ["*"]), "passwd -S root: " + o.strip().replace("\n", " | "))
        rc, o = self.sh(WORLD_RESOLVE_CMD, timeout=600)
        if "profile is invalid" in o:
            # a first-boot service (horcrux-firstboot) is still fetching the Portage trees: wait for it, or the webrsync below races its rsync/git clone
            # (run 9198: "rsync error: some files/attrs were not transferred (code 23)" into /var/db/repos/gentoo)
            end = time.time() + qt.T(1200)
            while time.time() < end:
                rc, t = self.sh("test -e /var/db/repos/gentoo/profiles/repo_name && ! pgrep -f '[e]maint|[e]merge-webrsync|[g]it clone|[r]sync' >/dev/null && echo TREE-READY", timeout=60)
                if "TREE-READY" in t:
                    break
                time.sleep(20)
            rc, o = self.sh(WORLD_RESOLVE_CMD, timeout=600)
        if "profile is invalid" in o:
            for _try in range(3):
                rc, t = self.sh("emerge-webrsync -q 2>&1 | tail -5; echo RC=${PIPESTATUS[0]}", timeout=1500)
                if "RC=0" in t:
                    break
                time.sleep(30)
            self.step("portage-tree-syncs-on-the-installed-system", "RC=0" in t, t.strip().replace("\n", " | ")[-300:])
            rc, o = self.sh(WORLD_RESOLVE_CMD, timeout=600)
        open(f"{a.out}/world-resolve.txt", "w").write(o)
        ok, why = world_resolve_verdict(o)
        self.step("emerge-world-resolves-no-blockers", ok, why + " :: " + o.strip().replace("\n", " | ")[-300:])
        if a.desktop:
            self.desktop_checks()

    def luks_layout_checks(self, tag):
        rc, o = self.sh("src=$(findmnt -no SOURCE /); echo SRC=$src; findmnt -no FSTYPE /; lsblk -s -rno NAME,TYPE,FSTYPE $src; echo ---; cat /proc/cmdline")
        self.step(f"{tag}-root-is-xfs-on-a-dm-crypt-volume", "xfs" in o and " crypt" in o, re.sub(r"\s+", " ", o)[:260])
        rc, o = self.sh("n=$(lsblk -s -rno NAME,TYPE $(findmnt -no SOURCE /) | awk '$2==\"crypt\"{print $1; exit}'); cryptsetup status $n 2>&1 | head -12")
        self.step(f"{tag}-luks2-cipher", "LUKS2" in o and "aes" in o, re.sub(r"\s+", " ", o)[:200])
        rc, o = self.sh("for d in $(swapon --noheadings --raw --show=NAME | grep -v zram); do echo \"SWAP $d: $(lsblk -s -rno TYPE $d | tr '\\n' ' ')\"; done; echo END; "
                        "swapon --noheadings --raw --show=NAME | grep -c zram; grep -E '^[^#].*[[:space:]]swap[[:space:]]' /etc/fstab")
        swaps = [l for l in o.splitlines() if l.startswith("SWAP ")]
        self.step(f"{tag}-disk-swap-is-encrypted", bool(swaps) and all(" crypt" in l for l in swaps), "; ".join(swaps) or "NO disk swap on a portable install: " + re.sub(r"\s+", " ", o)[:160])

    def boot2_luks(self, nvars):
        a = self.z
        self.no_ps2 = True
        qt.pflash_vars(nvars)
        vm = qt.VM("3-boot2", self.qemu_args(None, True, nvars), a.out)
        try:
            ok = self.vga_stable(vm, "passphrase-prompt-vga")
            self.step("boot2-vga-prompt-screen", ok, "VGA console settled at the passphrase prompt (see 3-boot2-passphrase-prompt-vga.png); no serial console, PS/2 off")
            kb = qt.Kbd(vm, True)
            up = self.unlock_usb(vm, kb, "boot2")
            self.step("boot2-ssh-after-usb-keyboard-passphrase", up, "passphrase typed on the USB keyboard")
            self.luks_layout_checks("boot2")
            if a.desktop:
                self.desktop_checks(vm)
            self.sh("poweroff", timeout=10)
            self.wait_exit(vm)
        finally:
            if vm.alive():
                vm.p.kill()

    def checks(self):
        a = self.z
        if self.luks:
            return self.checks_luks()
        rc, o = self.sh("zfs get -H -o property,value encryption,keyformat,keylocation,keystatus,compression rpool; "
                        "zpool get -H -o property,value ashift,autotrim,bootfs rpool")
        self.res["zfs_props"] = o
        want = ["encryption\taes-256-gcm", "keyformat\tpassphrase", "keylocation\tprompt", "keystatus\tavailable", "compression\tzstd",
                "ashift\t12", "autotrim\ton", "bootfs\trpool/ROOT/horcrux"]
        miss = [w for w in want if w.replace("\t", " ") not in o.replace("\t", " ")]
        self.step("zfs-native-encryption-and-pool-props", rc == 0 and not miss, f"missing: {miss}" if miss else "aes-256-gcm/passphrase/prompt/zstd/ashift 12/autotrim")
        rc, o = self.sh("zfs list -H -o name,mountpoint,recordsize,encryptionroot -r rpool")
        names = [l.split("\t")[0] for l in o.splitlines()]
        need = ["rpool/ROOT/horcrux", "rpool/home", "rpool/var/log", "rpool/var/lib/libvirt"]
        self.step("datasets", all(n in names for n in need) and "rpool/var/lib/libvirt\t/var/lib/libvirt\t64K" in o, ", ".join(names))
        rc, dbg = self.sh("cat /etc/fstab; echo ---; findmnt -o TARGET,SOURCE,FSTYPE | head -30; echo ---; { rc-status -a 2>/dev/null || systemctl list-units --no-legend --plain 2>/dev/null; } | head -40; dmesg | grep -iE 'fstab|zfs|mount' | tail -10")
        open(f"{a.out}/debug-boot1.txt", "w").write(dbg)
        rc, o = self.sh("findmnt -no SOURCE /; findmnt -no FSTYPE /boot; findmnt -no FSTYPE /boot/efi; cat /proc/cmdline")
        self.step("root-on-zfs-boot-environment", "rpool/ROOT/horcrux" in o and "ext4" in o and "vfat" in o, o.replace("\n", " | ")[:200])
        self.zfsforce_checks()
        rc, o = self.sh("swapon --noheadings --show=NAME,TYPE; echo ---; zfs list -H -t volume; true")
        self.step("no-swap-on-zfs", "zd" not in o.split("---")[0] and "/dev/zvol" not in o, f"swap: {o.split('---')[0].strip() or 'none (zram-init not in image)'}")
        rc, o = self.sh("ls /lib/firmware/brcm 2>/dev/null | grep -ci apple; true")
        self.step("no-apple-firmware-on-the-public-image", o.strip().splitlines()[-1] == "0", f"apple files under /lib/firmware/brcm: {o.strip()}")
        qt.no_autologin_config_gate(self.sh, self.step)             # OWNER RULE: no display-manager autologin in the installed configs (GDM/LightDM/SDDM/agetty)
        qt.shadow_reuse_gate(self.sh, self.step, PASSPHRASE)       # SECURITY: no account (user, root, ...) may have the disk passphrase as its password
        rc, o = self.sh(f"grep -rIlF -- '{PASSPHRASE}' /etc /boot /var/log /root /var/lib/horcrux /run 2>/dev/null | head; echo done", timeout=int(qt.T(600)))   # reads every file under /boot + /var/log while the first-boot tree sync loads the guest: the default 60 s timed out (runs 39203, 38458, 38214: 'hits: timeout')
        if o.strip() == "timeout":
            _r, d = self.sh("du -sxk /etc /boot /var/log /root /var/lib/horcrux /run 2>&1 | tr '\\n' ' '; uptime", timeout=int(qt.T(120)))
            print("[DIAG] passphrase scan timed out; sizes (KiB) and load: " + d.strip(), flush=True)
        self.step("passphrase-not-stored-anywhere", o.strip() == "done", f"hits: {o.strip()}")
        rc, o = self.sh("zfs get -H -o value keylocation rpool; test -e /run/horcrux-zfs.key && echo KEYFILE || echo nokeyfile")
        self.step("key-file-removed", "nokeyfile" in o and "prompt" in o, o.strip().replace("\n", " "))
        rc, o = self.sh("ssh_ok=1; horcrux-be list")
        self.step("horcrux-be-list", rc == 0 and "horcrux" in o, o.strip().replace("\n", " | "))
        rc, o = self.sh("HOME=/root; ( . /etc/portage/bashrc 2>/dev/null; EBUILD_PHASE=setup; horcrux-be auto-snapshot ); zfs list -H -t snapshot -o name | grep pre-upgrade")
        self.step("pre-upgrade-snapshot-hook", "ROOT/horcrux@pre-upgrade-" in o, o.strip().replace("\n", " "))
        rc, o = self.sh("/etc/kernel/postinst.d/90-horcrux-be && ls -l /boot/be/horcrux/ && grep -c 'be-horcrux' /boot/grub/grub.cfg", timeout=600)
        self.step("kernel-update-hook-refreshes-boot-environment", rc == 0 and "vmlinuz" in o and "initramfs.img" in o, o.strip().replace("\n", " | ")[:200])
        # a kernel update must leave the previous kernel in the boot menu (one-key rollback): add a second kernel, run the hook, expect both entries
        # and a grub.cfg GRUB itself accepts; then remove the test kernel and re-run the hook so the image is as before
        rc, o = self.sh("set -e; kv=$(uname -r); test -e /boot/vmlinuz-$kv; n=$kv-kfbtest; cp /boot/vmlinuz-$kv /boot/vmlinuz-$n; cp /boot/initramfs-$kv.img /boot/initramfs-$n.img; "
                        "mkdir -p /lib/modules/$n; /etc/kernel/postinst.d/90-horcrux-be; grep -c '^menuentry' /boot/grub/grub.cfg; grep -c 'previous kernel' /boot/grub/grub.cfg; "
                        "horcrux-be kernels --json; (command -v grub-script-check >/dev/null && grub-script-check /boot/grub/grub.cfg && echo GRUBCFG-OK || echo GRUBCFG-UNCHECKED); "
                        "rm -rf /boot/vmlinuz-$n /boot/initramfs-$n.img /lib/modules/$n; /etc/kernel/postinst.d/90-horcrux-be; echo CLEANED", timeout=900)
        # the hook prints its own progress line first ("kernel X -> /boot/be/NAME"): the two counts are the first two lines that are bare numbers
        nums = [int(l) for l in o.splitlines() if l.strip().isdigit()]
        ok = rc == 0 and "CLEANED" in o and len(nums) >= 2 and nums[0] >= 2 and nums[1] >= 1 and "GRUBCFG-OK" in o
        self.step("kernel-update-keeps-previous-kernel-in-menu", ok, o.strip().replace("\n", " | ")[:300])
        # owner rule (hogshead): everything on the installed system belongs to a Portage package (horcrux-orphans = qfile -o made
        # merged-/usr safe). Allowed: files generated by postinst/eselect/installkernel and the installer's data dir, and Python byte-code
        # caches written at run time (the image strip drops every .pyc and its CONTENTS entry, so the first emerge/eix run as root re-creates them).
        rc, o = self.sh("horcrux-orphans > /tmp/orph.txt; wc -l < /tmp/orph.txt; while read f; do [ -L \"$f\" ] && echo \"LINK $f\" || echo \"FILE $f\"; done < /tmp/orph.txt", timeout=900)
        allow = re.compile(r"^(/usr/share/mime/|/usr/share/info/dir$|/usr/share/(binutils|gcc)-data/.*/info/dir$|/usr/share/applications/mimeinfo\.cache$|"
                           r"/usr/share/icons/[^/]+/icon-theme\.cache$|/usr/lib/locale/locale-archive$|/usr/lib/cracklib_dict\.|/usr/lib64/lib(freebl3|softokn3|nssdbm3)\.chk$|"
                           r"/usr/lib64/gconv/gconv-modules\.cache$|.*/__pycache__/[^/]+\.pyc$|/usr/lib64/vlc/plugins/plugins\.dat$|/boot/(vmlinuz|System\.map|config|initramfs)-|/usr/libexec/rc/console/keymap$|/boot/(be|grub|efi)/|/usr/lib(64)?/(gio/modules|gdk-pixbuf-[^/]*|gtk-[34]\.0)/.*cache)")
        lines = [l.split(" ", 1) for l in o.splitlines() if l.startswith(("FILE ", "LINK "))]
        bad = [p for k, p in lines if k == "FILE" and not allow.match(p)]     # symlinks are eselect/gcc-config/perl-cleaner products: reported, allowed
        open(f"{a.out}/orphans.txt", "w").write(o)
        self.step("portage-owns-every-file", rc == 0 and not bad, f"{len(lines)} generated/eselect paths allowed, {len(bad)} unowned: {bad[:25]}")
        if a.server:
            self.copy_local_overlay()
        rc, o = self.sh(WORLD_RESOLVE_CMD, timeout=600)
        if "profile is invalid" in o:
            # a first-boot service (gringotts-firstboot) is still fetching the Portage trees: wait for it, then resolve again
            end = time.time() + qt.T(1200)
            while time.time() < end:
                rc, t = self.sh("test -e /var/db/repos/gentoo/profiles/repo_name && ! pgrep -f '[e]maint|[e]merge-webrsync|[g]it clone' >/dev/null && echo TREE-READY", timeout=60)
                if "TREE-READY" in t:
                    break
                time.sleep(20)
            rc, o = self.sh(WORLD_RESOLVE_CMD, timeout=600)
        if "profile is invalid" in o:
            # the public images ship NO Portage tree (setup-rootfs.sh empties /var/db/repos/gentoo): a user syncs first, so the gate does the same
            rc, t = self.sh("emerge-webrsync -q 2>&1 | tail -5; echo RC=${PIPESTATUS[0]}", timeout=1500)
            self.step("portage-tree-syncs-on-the-installed-system", "RC=0" in t, t.strip().replace("\n", " | ")[-300:])
            rc, o = self.sh(WORLD_RESOLVE_CMD, timeout=600)
        open(f"{a.out}/world-resolve.txt", "w").write(o)
        ok, why = world_resolve_verdict(o)
        self.step("emerge-world-resolves-no-blockers", ok, why + " :: " + o.strip().replace("\n", " | ")[-300:])
        rc, o = self.sh("mkdir -p /mnt/under; mount --bind / /mnt/under; ls -A /mnt/under/home | wc -l; umount /mnt/under; zfs get -H -o value mounted rpool/home")
        self.step("nothing-hidden-under-the-home-dataset", o.strip().splitlines()[-2:] == ["0", "yes"], "files in the root BE's /home beneath the mounted home dataset: " + o.strip().replace("\n", " "))
        if a.desktop:
            self.desktop_checks()
        elif a.server:
            self.server_checks(first_boot=True)

    # --- boot-environment rollback with a REAL Portage upgrade and VM storage (docs/design/boot-environments.md)
    PROBE_EBUILD = ("EAPI=8\nDESCRIPTION=\"boot environment test probe\"\nKEYWORDS=\"amd64 arm64 riscv ~amd64 ~arm64\"\nLICENSE=metapackage\nSLOT=0\n"
                    "S=\"${WORKDIR}\"\nsrc_install() { insinto /usr/share/hx-be-probe; echo \"${PV}\" > version; doins version; }\n")
    VM_DATA = {"/var/lib/horcrux/vms/hxbe-vm.qcow2": "horcrux-vm-disk-written-after-the-pre-upgrade-snapshot",
               "/var/lib/libvirt/hxbe-vm.qcow2": "libvirt-vm-disk-written-after-the-pre-upgrade-snapshot",
               "/home/hxbe-user-data": "user-data-written-after-the-pre-upgrade-snapshot"}

    # --- zfsforce=1 is off on an installed system: the pool is imported by a matching host id, and a pool another host still has imported is REFUSED
    ZFS_FORCE_PROBE = r"""
echo CMDLINE=$(cat /proc/cmdline)
echo CFG_FORCE=$(grep -c zfsforce /boot/grub/grub.cfg)
echo CONF=$(grep -h '^ZFS_FORCE_IMPORT' /etc/horcrux/be.conf)
horcrux-be import-policy | sed 's/^/POLICY /'
echo SYSID=$(od -An -tu4 -N4 /etc/hostid | tr -d ' ')
echo POOLID=$(zdb -C rpool 2>/dev/null | sed -n 's/^ *hostid: *//p' | head -1)
echo INITRDID=$(lsinitrd -f etc/hostid /boot/initramfs-$(uname -r).img 2>/dev/null | od -An -tu4 -N4 | tr -d ' ')
echo STATUS_HOSTID_NOTICE=$(zpool status rpool 2>&1 | grep -ci 'hostid')
echo DRACUT_MODULE_KNOWS_FORCE=$(grep -rl zfsforce /usr/lib/dracut/modules.d/*zfs*/ 2>/dev/null | wc -l)
"""
    # a pool left ACTIVE by another host id (a shared disk, a pool moved between machines): a plain import (what the initramfs does without
    # zfsforce=1) must fail and say why; only -f takes it over. The image is copied while the pool is imported, so its labels still say "in use".
    ZFS_FOREIGN_PROBE = r"""
d=/var/tmp/hxforeign; zpool export -f hxforeign 2>/dev/null; rm -rf $d; mkdir -p $d/a $d/b || exit 1
cp -p /etc/hostid $d/hostid.save; truncate -s 128M $d/a/v
P=/sys/module/spl/parameters/spl_hostid; old=$(cat $P 2>/dev/null || echo 0)
# "another host" for the ONE second the pool is created: 0xdeadbeef in /etc/hostid and in the SPL parameter, whichever this ZFS reads; both restored at once
printf '\357\276\255\336' > /etc/hostid; echo 3735928559 > $P 2>/dev/null
zpool create -f -O mountpoint=none hxforeign $d/a/v >$d/create.log 2>&1; crc=$?
cp -p $d/hostid.save /etc/hostid; echo $old > $P 2>/dev/null
[ $crc = 0 ] || { echo CREATE-FAILED; cat $d/create.log; exit 0; }
cp --sparse=always $d/a/v $d/b/v
zpool export -f hxforeign
cmp /etc/hostid $d/hostid.save && echo HOSTID-RESTORED
zpool import -d $d/b 2>&1 | sed 's/^/LIST /'
zpool import -d $d/b -N hxforeign >$d/plain.log 2>&1; echo PLAIN_RC=$?; sed 's/^/PLAIN /' $d/plain.log
zpool import -d $d/b -N -f hxforeign >$d/force.log 2>&1; echo FORCE_RC=$?; sed 's/^/FORCE /' $d/force.log
zpool export -f hxforeign 2>/dev/null; rm -rf $d; echo CLEANED
"""

    def zfsforce_checks(self):
        rc, o = self.sh(self.ZFS_FORCE_PROBE, timeout=120)
        kv = dict(l.split("=", 1) for l in o.splitlines() if re.match(r"^[A-Z_]+=", l))
        cmd = kv.get("CMDLINE", "")
        policy = [l for l in o.splitlines() if l.startswith("POLICY ")]
        ok = ("zfsforce" not in cmd and kv.get("CFG_FORCE") == "0" and kv.get("CONF", "").endswith('"auto"') and policy
              and all("no force" in l for l in policy if "be-" in l))
        self.step("boot-entries-do-not-force-the-pool-import", bool(ok), f"cmdline={cmd!r} grub.cfg zfsforce lines={kv.get('CFG_FORCE')} {kv.get('CONF')} :: " + " | ".join(policy)[:300])
        same = kv.get("SYSID") and kv.get("SYSID") == kv.get("POOLID") == kv.get("INITRDID") and kv.get("SYSID") != "0"
        self.step("hostid-consistent-system-pool-initramfs", bool(same) and kv.get("STATUS_HOSTID_NOTICE") == "0",
                  f"/etc/hostid={kv.get('SYSID')} pool={kv.get('POOLID')} initramfs={kv.get('INITRDID')} zpool-status-hostid-notice-lines={kv.get('STATUS_HOSTID_NOTICE')}")
        self.step("dracut-zfs-module-gates-the-force-on-the-cmdline", kv.get("DRACUT_MODULE_KNOWS_FORCE", "0") not in ("", "0"), f"files naming zfsforce: {kv.get('DRACUT_MODULE_KNOWS_FORCE')}")
        rc, o = self.sh(self.ZFS_FOREIGN_PROBE, timeout=300)
        kv = dict(l.split("=", 1) for l in o.splitlines() if re.match(r"^[A-Z_]+=", l))
        plain = "\n".join(l for l in o.splitlines() if l.startswith(("LIST ", "PLAIN ")))
        refused = kv.get("PLAIN_RC") not in (None, "0") and re.search(r"(?i)in use|another system|hostid", plain) is not None
        self.step("foreign-hostid-pool-refused-without-force", bool(refused) and "HOSTID-RESTORED" in o, f"plain import rc={kv.get('PLAIN_RC')} :: " + re.sub(r"\s+", " ", plain)[:300])
        self.step("foreign-hostid-pool-imports-only-with-force", kv.get("FORCE_RC") == "0" and "CLEANED" in o, f"zpool import -f rc={kv.get('FORCE_RC')}")

    def probe_upgrade_and_rollback(self):
        """install probe 1.0, then UPGRADE it to 2.0 through emerge (the Portage bashrc hook must snapshot the boot environment by itself),
        write VM + user data, then `horcrux-be rollback` with no argument (= boot the previous version)"""
        put = "mkdir -p /var/lib/horcrux/vms /var/lib/libvirt && " + " && ".join(f"printf '%s' '{v}' > {k}" for k, v in self.VM_DATA.items())
        setup = (
            "set -e\n"
            "R=/var/db/repos/hxbe; mkdir -p $R/profiles $R/metadata $R/app-misc/hx-be-probe /etc/portage/repos.conf\n"
            "echo hxbe > $R/profiles/repo_name; printf 'masters = gentoo\\nthin-manifests = true\\n' > $R/metadata/layout.conf\n"
            "printf '[hxbe]\\nlocation = %s\\n' $R > /etc/portage/repos.conf/hxbe.conf\n"
            "cat > $R/app-misc/hx-be-probe/hx-be-probe-1.0.ebuild <<'EOF'\n" + self.PROBE_EBUILD + "EOF\n"
            "cp $R/app-misc/hx-be-probe/hx-be-probe-1.0.ebuild $R/app-misc/hx-be-probe/hx-be-probe-2.0.ebuild\n"
            "set +e\n"
            "emerge -1q --nodeps --usepkg=n --getbinpkg=n =app-misc/hx-be-probe-1.0 2>&1 | tail -5; cat /usr/share/hx-be-probe/version\n")
        b64 = base64.b64encode(setup.encode()).decode()
        rc, o = self.sh(f"echo {b64} | base64 -d | sh", timeout=900)
        self.step("probe-package-v1-installed", o.strip().endswith("1.0"), o.strip().replace("\n", " | ")[-250:])
        rc, o = self.sh("rm -f /run/horcrux-be-auto; zfs list -H -t snapshot -o name | grep -c pre-upgrade; "
                        "emerge -1q --nodeps --usepkg=n --getbinpkg=n =app-misc/hx-be-probe-2.0 2>&1 | tail -5; cat /usr/share/hx-be-probe/version; "
                        "zfs list -H -t snapshot -o name | grep -c pre-upgrade", timeout=900)
        lines = [l for l in o.strip().splitlines() if l.strip()]
        try:
            before, after = int(lines[0]), int(lines[-1])
        except ValueError:
            before, after = 0, 0
        self.step("emerge-upgrade-took-a-pre-upgrade-snapshot", "2.0" in lines and after == before + 1, f"v2 installed, pre-upgrade snapshots {before} -> {after}: " + " | ".join(lines)[-250:])
        rc, o = self.sh(put + " && sync; horcrux-be list --json | python3 -c 'import json,sys; d=json.load(sys.stdin); "
                        "print(d[\"running\"], len(d[\"snapshots\"]), [x[\"path\"] for x in d[\"data\"] if not x[\"safe\"]])'; horcrux-be check; echo CHECK=$?")
        self.step("vm-and-user-data-on-shared-datasets", "CHECK=0" in o, o.strip().replace("\n", " | ")[-400:])
        rc, o = self.sh("zfs list -H -o name,mountpoint rpool/var/lib/horcrux/vms rpool/var/lib/libvirt rpool/home")
        self.step("vm-datasets-are-not-under-ROOT", rc == 0 and "ROOT" not in o, o.strip().replace("\n", " | "))

    def verify_after_rollback(self):
        """boot 2, in the rolled-back boot environment: the OLD package version, and every VM/user file written after the snapshot is intact"""
        rc, o = self.sh("cat /usr/share/hx-be-probe/version; ls /var/db/pkg/app-misc/ | grep hx-be-probe")
        self.step("rollback-booted-the-previous-package-version", o.split() and o.split()[0] == "1.0" and "hx-be-probe-1.0" in o and "hx-be-probe-2.0" not in o,
                  o.strip().replace("\n", " | "))
        bad = []
        for path, want in self.VM_DATA.items():
            rc, o = self.sh(f"cat {path}")
            if o.strip() != want:
                bad.append(path)
        self.step("rollback-left-vm-and-user-data-untouched", not bad, f"{len(self.VM_DATA)} files checked, damaged or missing: {bad}")
        rc, o = self.sh("horcrux-be list --json | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d[\"running\"], d[\"active\"], [e[\"name\"] for e in d[\"environments\"]])'")
        self.step("old-environment-still-listed-after-rollback", "rolledback rolledback" in o and "horcrux" in o, o.strip())

    def change_and_rollback(self):
        if self.z.server:
            # headless server: the rolled-back BE must keep its serial console (the reboot is driven over the serial line); the desktop run proves a BE switch with
            # a changed kernel command line (console=ttyS0 dropped) instead
            self.probe_upgrade_and_rollback()
            rc, o = self.sh("echo CHANGE > /root/marker-after-snapshot && "
                            "horcrux-be rollback --name rolledback && horcrux-be list && zpool get -H -o value bootfs rpool && "
                            "grep -c 'be-rolledback' /boot/grub/grub.cfg && grep -Eq 'console=tty(S0|AMA0)' /boot/grub/grub.cfg", timeout=int(qt.T(300)))   # clone + grub-mkconfig: > 180 s under TCG (run 42434, systemd aarch64)
            self.step("rollback-boot-environment-created", rc == 0 and "rpool/ROOT/rolledback" in o, o.strip().replace("\n", " | ")[-300:])
            self.sh("cat /boot/grub/grub.cfg > /root/grub.cfg.copy")
            return
        self.probe_upgrade_and_rollback()
        rc, o = self.sh("echo CHANGE > /root/marker-after-snapshot && "
                        "sed -i 's/console=ttyS0,115200n8//' /etc/horcrux/be.conf && grep ^CMDLINE /etc/horcrux/be.conf && "
                        "horcrux-be rollback --name rolledback && horcrux-be list && zpool get -H -o value bootfs rpool && "
                        "grep -c 'be-rolledback' /boot/grub/grub.cfg && ! grep -q ttyS0 /boot/grub/grub.cfg")
        self.step("rollback-boot-environment-created", rc == 0 and "rpool/ROOT/rolledback" in o, o.strip().replace("\n", " | ")[-300:])
        self.sh("cat /boot/grub/grub.cfg > /root/grub.cfg.copy")

    def wait_exit(self, vm, secs=120):
        """let the guest power off by itself (the next phase boots the same qcow2: QEMU's write lock must be gone)"""
        t = time.time()
        while vm.alive() and time.time() - t < qt.T(secs):
            time.sleep(1)
        if vm.alive():
            vm.p.kill()
        try:
            vm.p.wait(timeout=20)
        except Exception:
            pass
        time.sleep(2)

    # --- boot 2: USB keyboard, VGA only, rolled-back BE
    def boot2(self, nvars):
        a = self.z
        self.no_ps2 = True
        qt.pflash_vars(nvars)
        vm = qt.VM("3-boot2", self.qemu_args(None, True, nvars), a.out)
        kb = qt.Kbd(vm, True)
        try:
            ok = self.vga_stable(vm, "passphrase-prompt-vga")
            self.step("boot2-vga-prompt-screen", ok, "VGA console settled at the passphrase prompt (see 3-boot2-passphrase-prompt-vga.png); no serial console, PS/2 off")
            up = self.unlock_usb(vm, kb, "boot2")
            self.step("boot2-ssh-after-usb-keyboard-passphrase", up, "passphrase typed on the USB keyboard")
            rc, o = self.sh("zpool get -H -o value bootfs rpool; findmnt -no SOURCE /; test -e /root/marker-after-snapshot && echo MARKER || echo NOMARKER; "
                            "horcrux-be list; dmesg | grep -ci 'i8042' ")
            self.step("rolled-back-to-previous-boot-environment", "rpool/ROOT/rolledback" in o and "NOMARKER" in o, o.strip().replace("\n", " | ")[:300])
            self.verify_after_rollback()
            rc, o = self.sh("zfs get -H -o value keystatus rpool; lsblk -no FSTYPE,MOUNTPOINT | head -20")
            if a.desktop:
                self.desktop_checks(vm)
            self.sh("poweroff", timeout=10)
            self.wait_exit(vm)
        finally:
            if vm.alive():
                vm.p.kill()


    # ======================================================================== HEADLESS SERVER GATE (--server)
    # Horcrux is a server-first OS: the server image must install and run with NO display at all (serial console + ssh, answer file), and carry the same
    # regression gates as the desktop. Everything below runs over ssh/serial; nothing needs VGA, a USB keyboard or a GPU, so it works under x86_64 KVM and
    # aarch64 TCG alike.
    # display-stack packages that must not be on a server (the live-only graphical installer stack is removed by the installer; a few non-GUI LIBRARIES live in
    # x11-libs/x11-misc because Portage categorises them there: libpciaccess + pixman are qemu/libvirt dependencies, libdrm is a GPU-access library that sys-process/criu (container checkpoint, VIDEO_CARDS amdgpu) depends on since criu-4.1 (no display server), shared-mime-info is data)
    DISPLAY_RE = (r"^(gui-libs|gui-wm|x11-base|x11-libs|x11-misc|x11-apps|x11-drivers|x11-themes|x11-terms|gnome-base|gnome-extra|kde-[a-z]+|xfce-[a-z]+|dev-qt|"
                  r"media-libs/(mesa|libglvnd|libepoxy)|x11-wm|www-client|media-video/(pipewire|wireplumber)|sys-auth/(seatd|elogind)|net-misc/networkmanager)/")
    DISPLAY_ALLOW = ("x11-libs/libpciaccess", "x11-libs/libdrm", "x11-libs/pixman", "x11-misc/shared-mime-info", "x11-apps/bdftopcf", "x11-base/xorg-proto")   # bdftopcf: font compiler, build dependency of media-fonts/terminus-font (the console font); xorg-proto: header-only build dependency (no server, no library) that the default --with-bdeps=y world update installs
    CORE_PKGS = ("sys-apps/horcrux-core", "net-misc/horcrux-time", "net-misc/horcrux-chrony-nm", "sys-apps/horcrux-firstboot", "sys-apps/horcrux-backup", "net-misc/chrony")

    def public_image_checks(self):
        """a PUBLIC image carries nothing personal: project/public-forbidden.txt lists the owner's own picks and machine-specific apps (Steam is for one machine only)"""
        try:
            forb = [l.strip() for l in open(os.path.join(HERE, "..", "project", "public-forbidden.txt")) if l.strip() and not l.startswith("#")]
        except OSError as e:
            self.step("public-image-has-no-personal-or-machine-packages", False, f"cannot read public-forbidden.txt: {e}")
            return
        rc, o = self.sh("for p in " + " ".join(forb) + "; do qlist -I \"$p\"; done; echo CHECKED")
        hit = [l for l in o.splitlines() if "/" in l]
        self.step("public-image-has-no-personal-or-machine-packages", "CHECKED" in o and not hit, f"{len(forb)} forbidden atoms checked; installed: {hit or 'none'}")

    def headless_checks(self):
        rc, o = self.sh("qlist -I | sort")
        pk = [l.strip() for l in o.splitlines() if "/" in l]
        gui = [x for x in pk if re.match(self.DISPLAY_RE, x + "/") and x not in self.DISPLAY_ALLOW]
        open(f"{self.z.out}/installed-packages.txt", "w").write("\n".join(pk) + "\n")
        why = ""
        if gui:
            # name what pulled each display package in (reverse deps + install time + world membership), so a red run explains itself
            rc2, o2 = self.sh("for p in " + " ".join(gui[:6]) + "; do echo \"== $p $(date -r /var/db/pkg/$p-[0-9]* +%FT%T 2>/dev/null | head -1) USE=$(cat /var/db/pkg/$p-[0-9]*/USE 2>/dev/null | head -1 | cut -c1-80)\"; "
                              "grep -qx \"$p\" /var/lib/portage/world && echo IN-WORLD; qdepends -Q -q $p 2>/dev/null | head -8; done; tail -3 /var/log/horcrux-firstboot.log 2>/dev/null; grep -c . /var/log/emerge.log 2>/dev/null; tail -6 /var/log/emerge.log 2>/dev/null", timeout=120)
            why = " :: why: " + re.sub(r"\s+", " ", o2).strip()[:900]
            open(f"{self.z.out}/display-stack-why.txt", "w").write(o2)
        self.step("server-has-no-display-stack-installed", rc == 0 and len(pk) > 100 and not gui,
                  f"{len(pk)} packages installed; gui-libs/gui-wm/x11-*/gnome-*/mesa/qt/pipewire/NetworkManager found: {gui[:20] or 'none'} (allowed library deps: {', '.join(self.DISPLAY_ALLOW)})" + why)
        rc, o = self.sh("(pgrep -x 'Xorg|Xwayland|gdm|lightdm|sddm|gnome-shell|cage|sway|weston' || true) | wc -l; (" + init_cmds.running_list_sh("gdm|lightdm|sddm|display-manager|xdm") + " | wc -l)")
        self.step("server-runs-no-x-wayland-or-display-manager", o.split()[-2:] == ["0", "0"], f"display processes / display-manager services: {' '.join(o.split()[-2:])}")
        rc, o = self.sh("grep -o 'console=tty[A-Za-z0-9,]*' /proc/cmdline | tr '\\n' ' '; echo; pgrep -af 'agetty|console-menu|live-serial' | head -4")
        self.step("serial-console-is-the-system-console", "console=tty" in o, re.sub(r"\s+", " ", o).strip()[:200])

    def copy_local_overlay(self):
        """(--overlay-dir) copy the branch's core packages over the synced /var/db/repos/horcrux, once the first-boot sync is DONE (it would overwrite them);
        used when the branch is not on main yet, i.e. the published overlay (what an installed system really syncs) lacks the new packages"""
        if not getattr(self.z, "overlay_dir", "") or getattr(self, "_overlay_copied", False):
            return
        self.firstboot_check()
        self._overlay_copied = True
        if True:
            import base64, io, tarfile
            buf = io.BytesIO()
            with tarfile.open(fileobj=buf, mode="w:gz") as tf:
                for rel in ("sys-apps/horcrux-core", "sys-apps/horcrux-firstboot", "sys-apps/horcrux-backup", "sys-apps/horcrux-repo-config", "net-misc/horcrux-time",
                            "net-misc/horcrux-chrony-nm", "profiles", "metadata", "gnome-extra/horcrux-gnome-defaults"):
                    full = os.path.join(self.z.overlay_dir, rel)
                    if os.path.exists(full):
                        tf.add(full, arcname=rel)
            b64 = base64.b64encode(buf.getvalue()).decode()
            tmp = os.path.join(self.z.out, "overlay-core.b64")
            open(tmp, "w").write(b64)
            prc, pt = qt.ssh_put(qt.FWD_SSH, self.key, tmp, "/tmp/overlay-core.b64")      # too large for an ssh argument (aarch64 run 66567: Argument list too long)
            rc, t = self.sh("base64 -d /tmp/overlay-core.b64 | tar xz -C /var/db/repos/horcrux && echo OVERLAY-COPIED", timeout=120) if prc == 0 else (prc, pt)
            self.step("local-overlay-copied-for-the-world-check", "OVERLAY-COPIED" in t, f"{len(b64)} bytes of the branch's core packages over the synced overlay (branch not published yet)")

    def world_headless_check(self):
        """`emerge -pv @world` on the installed server: a world update must not pull a single display package (the Portage tree is fetched by horcrux-firstboot)"""
        end = time.time() + qt.T(1500)
        o = ""
        while time.time() < end:
            rc, o = self.sh("emerge -pvuDN @world 2>&1 | tail -80; echo RC=${PIPESTATUS[0]}", timeout=900)
            if "profile is invalid" not in o:
                break
            time.sleep(25)       # horcrux-firstboot is still fetching the tree
        open(f"{self.z.out}/server-world-resolve.txt", "w").write(o)
        merges = [l for l in o.splitlines() if l.startswith(("[ebuild", "[binary"))]
        gui = [l for l in merges if re.search(r"\] (gui-libs|gui-wm|gnome-base|gnome-extra|x11-base|xfce-[a-z]+|kde-[a-z]+|dev-qt)/|x11-libs/(gtk|cairo|pango|libX)|media-libs/mesa", l)]
        self.step("server-world-update-pulls-no-display-stack", "RC=0" in o and "blocked" not in o.lower() and not gui,
                  f"{len(merges)} packages in the update list; display packages in it: {gui[:6] or 'none'}; " + re.sub(r"\s+", " ", o)[-160:])

    def core_checks(self):
        core_cmd = ("for p in " + " ".join(self.CORE_PKGS) + "; do qlist -I $p || echo MISSING:$p; done; cat /usr/share/horcrux/core-release; horcrux-time-config check; "
                    "qfile -q /usr/sbin/horcrux-time-config /usr/libexec/horcrux-timesync /usr/libexec/horcrux-firstboot /etc/init.d/horcrux-timesync /etc/init.d/horcrux-firstboot "
                    "/etc/portage/package.use/horcrux-core /usr/sbin/ctg-restic && echo OWNED; "
                    "{ " + init_cmds.enabled_list_sh() + "; } | grep -E 'chronyd|horcrux-timesync|horcrux-firstboot|cronie|horcrux-api|sshd' | tr -s ' ' | tr '\\n' ';'")
        pk_ok = lambda o: ("MISSING" not in o and "OWNED" in o and "OK horcrux time config" in o and "horcrux-core" in o
                           and all(x in o for x in ("chronyd", "horcrux-timesync", "horcrux-firstboot", "horcrux-api")))
        rc, o = self.sh_until(core_cmd, pk_ok, "core-packages")
        self.step("core-packages-installed-package-owned-and-enabled", pk_ok(o), re.sub(r"\s+", " ", o).strip()[:400])
        svc_cmd = init_cmds.failed_sh() + "; " + init_cmds.stopped_sh("chronyd|horcrux") + "; echo END; " + init_cmds.running_list_sh("chronyd|horcrux-timesync|horcrux-api|sshd")
        svc_ok = lambda o: o.split("END")[0].strip() == "" and "chronyd" in o and "horcrux-timesync" in o and "horcrux-api" in o
        rc, o = self.sh_until(svc_cmd, svc_ok, "core-services")
        self.step("core-services-running-none-crashed", svc_ok(o), re.sub(r"\s+", " ", o).strip()[:300])
        rc, o = self.sh("/usr/sbin/ctg-restic-cron backup; echo BACKUP-RC=$?; ctg-restic content; echo CONTENT-RC=$?; ls /etc/cron.d/horcrux-backup; pgrep -x crond >/dev/null && echo CRONDUP; "
                        "grep -c canutethegreat /etc/ctg-backup/paths /etc/ctg-backup/excludes; ls /etc/ctg-backup/required 2>&1 | head -1")
        self.step("backup-in-core-generic-not-provisioned-no-owner-paths", "BACKUP-RC=0" in o and "CONTENT-RC=0" in o and "/etc/cron.d/horcrux-backup" in o and "CRONDUP" in o
                  and "paths:0" in o and "excludes:0" in o and "No such file" in o, re.sub(r"\s+", " ", o).strip()[:300])
        rc, o = self.sh("grep -x 'sys-fs/zfs rootfs dist-kernel modules' /etc/portage/package.use/horcrux-core && grep -qw modules /var/db/pkg/sys-fs/zfs-[0-9]*/USE && ! qlist -I sys-fs/zfs-kmod | grep -q . && echo KMOD-DIST-KERNEL-OK; "
                        "grep -x 'sys-fs/zfs rootfs dist-kernel modules' /etc/portage/package.use/horcrux-core | head -1; grep -qw dist-kernel /var/db/pkg/sys-fs/zfs-[0-9]*/USE && echo ZFS-DIST-KERNEL-OK")
        self.step("zfs-dist-kernel-rule-owned-by-core-and-active", "KMOD-DIST-KERNEL-OK" in o and "ZFS-DIST-KERNEL-OK" in o, re.sub(r"\s+", " ", o).strip()[:300])

    def web_checks(self):
        sc, code, body = qt.http(qt.FWD_WEB, "/")
        rc, o = self.sh("curl -sk -o /dev/null -w '%{http_code}' https://127.0.0.1/; echo; ss -ltn | grep -c ':443 '")
        self.step("server-web-ui-reachable-from-the-network", code in (200, 301, 302, 303, 401) and re.match(r"\s*(200|30\d|401)", o) is not None, f"host->guest forward: {sc} {code}; in guest: {re.sub(chr(10), ' ', o).strip()}")
        sc, code, body = qt.http(qt.FWD_WEB, self.P["health"][0])
        self.step("server-web-api-health", code == 200, f"{self.P['health'][0]} -> {code}")

    def firstboot_check(self):
        if getattr(self, "_firstboot_checked", False):
            return
        self._firstboot_checked = True
        end = time.time() + qt.T(1500)
        o = ""
        while time.time() < end:
            rc, o = self.sh("ls /var/lib/horcrux/ 2>&1; grep -E '^== (horcrux-firstboot|waiting|network is up|hook|portage trees|done|tree sync)' /var/log/horcrux-firstboot.log 2>&1; " + init_cmds.failed_sh("horcrux-firstboot") + "; test -s /run/horcrux-firstboot.pid && echo PIDLEFT || echo PIDGONE", timeout=60)
            if "firstboot-done" in o:
                break
            time.sleep(20)
        open(f"{self.z.out}/firstboot.log", "w").write(o)
        self.step("firstboot-waits-for-network-syncs-trees-not-crashed", "== horcrux-firstboot" in o and "firstboot-done" in o and "== done" in o and "crashed" not in o and "PIDGONE" in o,
                  re.sub(r"\s+", " ", o).strip()[-300:])
        self.incus_firstboot_check()

    @staticmethod
    def image_ships(atom):
        """True when project/packages.txt puts `atom` in the image for this architecture (a plain line, or `<arch>? <atom>`)"""
        try:
            lines = open(os.path.join(HERE, "..", "project", "packages.txt")).read().splitlines()
        except OSError:
            return False
        for l in lines:
            l = l.split("#", 1)[0].split()
            if l and l[-1] == atom and (len(l) == 1 or l[0] == qt.HOST_ARCH + "?"):
                return True
        return False

    def incus_firstboot_check(self):
        """Incus is a default runtime where the image ships it: horcrux-firstboot runs `incus admin init --minimal` (horcrux-incus-init), so a fresh install
        can create containers at once. The marker is written only after `incus info` answered and a storage pool exists; the gate also asks Incus itself."""
        if not self.image_ships("app-containers/incus"):
            return
        cmd = ("cat /var/lib/horcrux/incus-init-done 2>&1; echo POOLS=$(incus storage list -f csv -c n 2>&1 | tr '\\n' ,); "
               "echo NETS=$(incus network list -f csv -c n 2>&1 | tr '\\n' ,); grep '^== incus' /var/log/horcrux-firstboot.log 2>&1 | tail -3")
        end = time.time() + qt.T(300)
        while True:
            rc, o = self.sh(cmd, timeout=int(qt.T(60)))
            if "initialised" in o or time.time() > end:
                break
            time.sleep(10)
        pools = re.search(r"^POOLS=(\S*)", o, re.M)
        nets = re.search(r"^NETS=(\S*)", o, re.M)
        self.step("incus-initialised-on-first-boot", "initialised" in o and bool(pools and pools.group(1).strip(",")) and bool(nets and "incusbr0" in nets.group(1)),
                  "marker + storage pool + incusbr0: " + re.sub(r"\s+", " ", o).strip()[:300])

    def server_checks(self, first_boot=True):
        """the server gate: every desktop regression gate that does not need a display, plus the headless ones"""
        a = self.z
        self.headless_checks()
        qt.HG.portage_group_gate(self.sh, self.step, "hxadmin", wait=int(qt.T(300)))     # the installer's administrator: portage group, equery + eix (owner 2026-11-17)
        if getattr(a, "public", False):
            self.public_image_checks()
        self.core_checks()
        self.web_checks()
        if getattr(a, "rtc_base", ""):
            self.clock_checks()                 # months-off RTC on every boot: chrony steps it after the network is up (dhcpcd/static, no NetworkManager)
        self.toolchain_check()
        self.package_contents_check()
        self.gpu_settings_check()
        self.kmod_build_check()
        if first_boot:
            self.firstboot_check()
            self.world_headless_check()

    def boot2_server(self, nvars):
        """REBOOT into the installed system, serial console only: passphrase on the serial line, rolled-back boot environment, then the server gates again
        (with --late-network N the NIC link is DOWN while the system boots and comes up N seconds later)"""
        a = self.z
        qt.pflash_vars(nvars)
        vm = qt.VM("3-boot2-server", self.qemu_args(None, True, nvars), a.out)
        try:
            if a.late_network:
                time.sleep(1)
                vm.qmp("human-monitor-command", **{"command-line": "set_link n0 off"})
                self.step("late-network-link-down-from-the-start", True, f"set_link n0 off right after QEMU start; up again in {a.late_network} s (wall clock)")
            m = vm.expect_raw(r"(?i)(encrypted zfs password|enter passphrase|password for rpool|disk passphrase(?! also works))[^\n]*", 420)
            self.step("boot2-passphrase-prompt-on-serial", m, m.group(0).decode(errors="replace").strip() if m else "no prompt")
            time.sleep(1)
            vm.send(PASSPHRASE + "\r")
            if a.late_network:
                time.sleep(a.late_network)
                vm.qmp("human-monitor-command", **{"command-line": "set_link n0 on"})
            up = self.wait_ssh(timeout=600 if a.late_network else 420)
            detail = "installed system rebooted and reachable"
            if not up:
                # nightlies 12888 and 13164 (server-openrc-x86_64) failed here with no evidence (the serial log is not uploaded): say whether QEMU is
                # still alive and what the guest's console last showed after the passphrase (stuck unlock, no DHCP lease, sshd down, reset loop)
                try:
                    vm.p.wait(timeout=30)
                except Exception:
                    pass
                if not vm.alive():
                    detail += " | " + self.vm_death_report(vm, "boot2-ssh-after-serial-passphrase-reboot")
                else:
                    detail += " | QEMU still running; ssh banner on the forward: " + repr(qt.ssh_banner(qt.FWD_SSH)[:60]) + qt.serial_tail(vm, 60)
                print("[DIAG] boot2-ssh-after-serial-passphrase-reboot: " + detail, flush=True)
            self.step("boot2-ssh-after-serial-passphrase-reboot", up, detail)
            if not up:
                return
            rc, o = self.sh("zpool get -H -o value bootfs rpool; findmnt -no SOURCE /; test -e /root/marker-after-snapshot && echo MARKER || echo NOMARKER")
            self.step("rolled-back-to-previous-boot-environment", "rpool/ROOT/rolledback" in o and "NOMARKER" in o, o.strip().replace("\n", " | ")[:300])
            self.verify_after_rollback()
            self.server_checks(first_boot=False)
            self.sh("poweroff", timeout=10)
            self.wait_exit(vm)
        finally:
            if vm.alive():
                vm.p.kill()

    # --- opt-in remote (ssh) unlock gate (--ssh-unlock)
    def ssh_raw(self, key, stdin="", cmd="true", timeout=90):
        """ssh to the forwarded guest port with `key`, feeding `stdin` (the initramfs sshd's forced command reads the passphrase from it)"""
        args = ["ssh", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "ConnectTimeout=10", "-o", "LogLevel=ERROR",
                "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes", "-p", str(qt.FWD_SSH), "-i", key, "root@127.0.0.1", cmd]
        try:
            r = subprocess.run(args, input=stdin, capture_output=True, text=True, timeout=int(qt.T(timeout)))
            return r.returncode, r.stdout + r.stderr
        except subprocess.TimeoutExpired:
            return 255, "timeout"

    def wait_initramfs_ssh(self, timeout=240):
        """the initramfs sshd answers with its forced command ('hx-ssh-unlock: ...'); the installed system's sshd would run `true` silently"""
        end = time.time() + qt.T(timeout)
        o = ""
        while time.time() < end:
            rc, o = self.ssh_raw(self.key, "")
            if "hx-ssh-unlock" in o:
                return True, o.strip()
            time.sleep(qt.T(4))
        return False, o.strip()[:200]

    def wait_prompt(self, vm, usb, label):
        """the console passphrase prompt is up: (serial) the prompt text, (USB-keyboard LUKS desktop) the VGA screen settled"""
        if usb:
            return self.vga_stable(vm, label)
        # consume the match: after a reboot an OLD prompt still in the serial buffer must not count as the new one (the passphrase would be typed too early)
        return bool(vm.expect_raw(r"(?i)(encrypted zfs password|enter passphrase|password for rpool|disk passphrase(?! also works))[^\n]*", 420))

    def console_unlock(self, vm, usb, label):
        if usb:
            _ok, up = self.type_passphrase_usb(vm, label)
            return up
        for attempt in (1, 2, 3):      # keys sent before the prompt exists are lost (a wrong/missing passphrase just re-prompts)
            time.sleep(qt.T(3))
            vm.send(PASSPHRASE + "\r")
            if self.wait_ssh(timeout=150 if attempt < 3 else 420):
                return True
        return False

    def ssh_unlock_boot1(self, vm, usb, nvars):
        """boot 1 (the answer file has [unlock] ssh = true): the boot WAITS, ssh unlock works / is refused; then three more boots because the installed-system
        VMs run with -no-reboot (a guest reboot ends QEMU): ssh-disable -> prompt only, console typing works; ssh-enable -> ssh unlock works again"""
        a = self.z
        wrong = self.key + ".wrong"
        if not os.path.exists(wrong):
            subprocess.check_call(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "not-authorized", "-f", wrong])
        ok = self.wait_prompt(vm, usb, "sshunlock-prompt")
        self.step("sshunlock-console-prompt-waits", ok, "the boot stops at the passphrase prompt: nothing unlocks by itself")
        up, o = self.wait_initramfs_ssh()
        self.step("sshunlock-initramfs-sshd-answers", up, o[:160])
        rc, o = self.ssh_raw(self.key, "", "id")
        self.step("sshunlock-forced-command-only", "uid=" not in o and "hx-ssh-unlock" in o, "a command asked for over ssh is ignored; only the unlock command runs: " + o.strip()[:120])
        rc, o = self.ssh_raw(wrong, "")
        self.step("sshunlock-wrong-key-refused", rc != 0 and "hx-ssh-unlock" not in o and "ermission denied" in o, o.strip()[:120])
        rc, o = self.ssh_raw(self.key, "definitely not the passphrase\n")
        self.step("sshunlock-wrong-passphrase-refused", rc != 0 and "wrong passphrase" in o and "unlocked" not in o, f"rc={rc}: {o.strip()[:120]}")
        up2, o2 = self.wait_initramfs_ssh(60)
        self.step("sshunlock-still-waiting-after-a-wrong-passphrase", up2, "the initramfs still answers (still waiting at the prompt)")
        rc, o = self.ssh_raw(self.key, PASSPHRASE + "\n")
        self.step("sshunlock-right-passphrase-accepted", rc == 0 and "unlocked" in o, f"rc={rc}: {o.strip()[:140]}")
        self.step("sshunlock-boots-after-ssh-unlock", self.wait_ssh(), "the installed system's sshd came up after the passphrase was supplied over ssh")
        self.ssh_unlock_state_checks()
        self.checks()
        # ---- ssh-disable: the next boot has no sshd in the initramfs and still takes the passphrase at the console
        # idempotent and long (it rebuilds every initramfs with dracut): a transport drop mid-command (nightly 16545 gnome-light-openrc: 'closed by remote host',
        # the initramfs still held dropbear) is re-attached and the command run again, with the guest's state explained, exactly like the scrub after a resume
        rc, o = self.sh_resilient("horcrux-unlock ssh-disable 2>&1 | tail -3; echo RC=${PIPESTATUS[0]}", timeout=1200, label="sshunlock-cli-disable", vm=vm)
        self.step("sshunlock-cli-disable", "RC=0" in o and "ssh unlock is off" in o, re.sub(r"\s+", " ", o)[-200:])
        self.reboot_and_wait_exit(vm)
        qt.pflash_vars(nvars)
        vm = qt.VM("2b-boot1-sshoff", self.qemu_args(None, True, nvars), a.out)
        try:
            ok = self.wait_prompt(vm, usb, "sshunlock-off-prompt")
            self.step("sshunlock-off-console-prompt", ok, "ssh unlock off: the boot waits at the console prompt")
            time.sleep(qt.T(60))                                  # long past the DHCP + dropbear start of the enabled run
            banner = qt.ssh_banner(qt.FWD_SSH)
            self.step("sshunlock-off-nothing-listens-in-the-initramfs", not banner.startswith("SSH-"), f"banner after 60 s: {banner!r}")
            self.step("sshunlock-off-console-unlock-works", self.console_unlock(vm, usb, "sshunlock-off-typed"), "the passphrase typed at the console boots the system")
            pub = open(self.key + ".pub").read().strip()
            rc, o = self.sh_resilient(f"horcrux-unlock ssh-enable --key '{pub}' --net-wait 25 2>&1 | tail -3; echo RC=${{PIPESTATUS[0]}}", timeout=1200, label="sshunlock-cli-enable", vm=vm)
            self.step("sshunlock-cli-enable", "RC=0" in o and "ssh unlock is ON" in o, re.sub(r"\s+", " ", o)[-200:])
            self.reboot_and_wait_exit(vm)
        finally:
            if vm.alive():
                vm.p.kill()
        # ---- enabled again (kernel arg from --net-wait 25): ssh unlock works
        qt.pflash_vars(nvars)
        vm = qt.VM("2c-boot1-sshon", self.qemu_args(None, True, nvars), a.out)
        try:
            up, o = self.wait_initramfs_ssh()
            self.step("sshunlock-cli-enabled-sshd-answers", up, o[:120])
            rc, o = self.ssh_raw(self.key, PASSPHRASE + "\n")
            self.step("sshunlock-cli-enabled-unlocks", rc == 0 and "unlocked" in o and self.wait_ssh(), f"rc={rc}: {o.strip()[:120]}")
            rc, o = self.sh("cat /proc/cmdline")
            self.step("sshunlock-cli-net-wait-kernel-arg", "rd.hx.netwait=25" in o, "ssh-enable --net-wait 25 updated the kernel command line")
            if not self.luks:
                self.change_and_rollback()
            self.reboot_and_wait_exit(vm)
        finally:
            if vm.alive():
                vm.p.kill()

    def reboot_and_wait_exit(self, vm):
        self.sh("sync; reboot", timeout=15)
        t = time.time()
        while vm.alive() and time.time() - t < 120:
            time.sleep(1)

    def ssh_unlock_state_checks(self):
        rc, o = self.sh("echo CMDLINE=$(cat /proc/cmdline); echo DROPBEAR=$(pgrep -c dropbear); echo DHCPCD=$(pgrep -fc 'dhcpcd.*eth0|dhcpcd: eth0'); "
                        "ls /run/hx 2>&1 | head -3; echo ---; ls -l /etc/horcrux/unlock /etc/dracut.conf.d/93-horcrux-sshunlock.conf; echo ---; "
                        "grep -c . /etc/horcrux/unlock/authorized_keys; stat -c %a /etc/horcrux/unlock/dropbear_ed25519_host_key")
        self.step("sshunlock-kernel-arg-net-wait", "rd.hx.netwait=20" in o, "answer file net_wait_s = 20 reaches the kernel command line")
        self.step("sshunlock-initramfs-sshd-stopped-before-switch-root", "DROPBEAR=0" in o, "no dropbear left in the running system: " + re.sub(r"\s+", " ", o)[:140])
        self.step("sshunlock-no-key-material-left-in-run", "key" not in o.split("---")[0].split("DHCPCD=")[-1], "/run/hx holds no passphrase file after the boot")
        self.step("sshunlock-host-key-private-and-persistent", o.rstrip().endswith("600"), "initramfs host key is 0600 in /etc/horcrux/unlock")
        rc, o = self.sh("horcrux-unlock status; echo RC=$?", timeout=int(qt.T(300)))   # lsinitrd of every kernel: slow on a loaded runner
        self.step("sshunlock-cli-status", "remote (ssh) unlock: ON" in o and "has the ssh unlock" in o, re.sub(r"\s+", " ", o)[:200])

    # --- boot 3 (--hibernate): ONE passphrase, hibernate, power off, boot, ONE passphrase, resume
    def unlock_usb(self, vm, kb, label):
        """type the passphrase on the USB keyboard; on a loaded host the screen can look settled while GRUB/the kernel is still
        loading and the keys are lost: type again (a wrong/missing passphrase just re-prompts) before giving up"""
        for attempt in (1, 2, 3):
            kb.text(PASSPHRASE, pause=0.05)
            kb.key("ENTER")
            if self.wait_ssh(timeout=150 if attempt < 3 else 420):
                if attempt > 1:
                    print(f"  ({label}: passphrase had to be typed {attempt} times: keys sent before the prompt exists are lost)", flush=True)
                return True
            vm.shot(f"{label}-retype-{attempt}")
        return False

    def type_passphrase_usb(self, vm, label):
        ok = self.vga_stable(vm, label)
        kb = qt.Kbd(vm, True)
        up = self.unlock_usb(vm, kb, label)
        return ok, up

    def hibernate_phase(self, nvars):
        a = self.z
        self.no_ps2 = True
        qt.pflash_vars(nvars)
        vm = qt.VM("4-boot3-hibernate", self.qemu_args(None, True, nvars), a.out)
        try:
            _ok, up = self.type_passphrase_usb(vm, "passphrase-prompt-before-hibernate")
            self.step("boot3-single-passphrase-ssh", up, "ONE passphrase typed (LUKS swap + ZFS): a second prompt would have blocked boot")
            rc, o = self.sh("swapon --noheadings --bytes --show=NAME,SIZE,PRIO; echo ---; cryptsetup status hxswap | head -8; echo ---; "
                            "cat /sys/power/resume; echo ---; test -e /run/hx/key && echo KEYLEFT || echo nokey; echo ---; "
                            "grep -E 'resume=|rd.hx.swap=' /proc/cmdline | tr ' ' '\\n' | grep -E 'resume|hx'; echo ---; "
                            "zfs get -H -o value keystatus,keylocation rpool | tr '\\n' ' '; echo ---; grep -c hxswap /etc/fstab; cat /etc/fstab | grep swap")
            self.res["hibernate_swap"] = o
            sw = o.split("---")[0]
            m = re.search(r"/dev/(?:mapper/hxswap|dm-\d+)\s+(\d+)\s+(-?\d+)", sw)
            ram_kb = int(re.search(r"MemTotal:\s+(\d+)", self.sh("cat /proc/meminfo")[1]).group(1))
            self.step("hibernate-swap-is-luks2-dm-device-at-least-ram", bool(m) and int(m.group(1)) >= ram_kb * 1024 and "LUKS2" in o,
                      o.replace("\n", " | ")[:400])
            self.step("resume-device-set-and-no-key-left-in-run", re.search(r"---\s*\d+:\d+", o) is not None and "nokey" in o and "KEYLEFT" not in o,
                      "/sys/power/resume set by hx-resume; /run/hx/key shredded")
            self.step("kernel-args-resume-and-unlock", "resume=UUID=" in o and "rd.hx.swap=" in o, "")
            # OpenRC's zram script uses priority 16383, systemd's zram-swap.service 100: what matters is zram > the disk swap (10)
            zr = re.search(r"zram\d+\s+\d+\s+(-?\d+)", sw)
            self.step("zram-higher-priority-than-disk-swap", "zram" not in sw or (bool(zr and m) and int(zr.group(1)) > int(m.group(2))), sw.strip().replace("\n", " | "))
            # initramfs: the one-passphrase module and the hook order, on the REAL installed image
            # lsinitrd of every image of the (large) desktop install can outlast the default 60 s ssh timeout on a loaded runner,
            # which returned (255, "timeout") = zero images listed: allow it the time it needs and retry a failed transport
            for _try in range(3):
                rc, o = self.sh("for k in /boot/initramfs-*.img /boot/be/*/initramfs.img; do echo \"== $k\"; lsinitrd $k | grep -E 'hx-unlock|hx-zfskey|resume|cryptsetup|zfs.ko|dm-crypt|mount-zfs|horcrux-unlock'; done", timeout=300)
                if re.search(r"^== ", o, flags=re.M):
                    break
                print(f"  (initramfs listing attempt {_try + 1} returned no images: rc={rc} {o.strip()[:200]!r})", flush=True)
            open(f"{a.out}/initramfs-listing.txt", "w").write(o)
            # zfsswap uses package-relative imports (`from . import testmachine`): import it as liveinst.zfsswap
            _pkg_root = os.path.join(HERE, "overlay/usr/lib/live-installer")
            if _pkg_root not in sys.path:
                sys.path.insert(0, _pkg_root)
            from liveinst import zfsswap as zs
            parts = re.split(r"^== (\S+)$", o, flags=re.M)
            bad = []
            for img, txt in zip(parts[1::2], parts[2::2]):
                pr = zs.initramfs_problems(txt)
                ho = zs.hook_order_ok(txt + "\nusr/lib/dracut/hooks/pre-mount/50-hx-zfskey.sh\n")
                if pr or not ho:
                    bad.append(f"{img}: missing {pr} hook-order-ok={ho}")
            self.step("initramfs-has-unlock-resume-zfs-and-hook-order", bool(parts[1::2]) and not bad, "; ".join(bad) or (f"{len(parts[1::2])} images ok" if parts[1::2] else f"no images listed: rc={rc} {o.strip()[:200]!r}"))
            # marker in RAM + a running process
            rc, o = self.sh("echo $(cat /proc/sys/kernel/random/boot_id) > /dev/shm/boot_id_before; head -c 24 /dev/urandom | base64 > /dev/shm/marker; "
                            "cp /dev/shm/marker /run/marker-run; "
                            "nohup sh -c 'i=0; while :; do i=$((i+1)); echo $i > /dev/shm/counter; sleep 1; done' >/dev/null 2>&1 & echo $! > /dev/shm/counter.pid; "
                            "sleep 4; cat /dev/shm/counter /dev/shm/counter.pid /dev/shm/marker /dev/shm/boot_id_before; zpool status -x")
            self.res["marker_before"] = o
            lines = o.strip().splitlines()
            before = {"counter": int(lines[0]), "pid": lines[1].strip(), "marker": lines[2].strip(), "boot_id": lines[3].strip()}
            self.step("marker-and-process-written", before["counter"] >= 3, f"counter={before['counter']} pid={before['pid']}")
            rc, o = self.sh("if command -v systemctl >/dev/null 2>&1; then systemctl hibernate; else loginctl hibernate; fi; echo rc=$?", timeout=40)   # loginctl has no hibernate verb on systemd
            # elogind starts the hibernation and the guest dies under the ssh session: "closed by remote host" / no output = it worked;
            # an explicit non-zero rc means loginctl refused (then the kernel interface is tried so the rest still runs)
            refused = "rc=" in o and "rc=0" not in o
            if refused:
                self.step("loginctl-hibernate", False, o.strip().replace("\n", " | ")[:300])
                self.sh("echo disk > /sys/power/state", timeout=30)
            t = time.time()
            while vm.alive() and time.time() - t < qt.T(420):   # a loaded shared KVM runner took > 180 s to write the image (nightly 14126 xfce-openrc)
                time.sleep(2)
            gone = not vm.alive()
            if not refused:
                self.step("loginctl-hibernate", gone, "`hibernate` (elogind: loginctl, systemd: systemctl) wrote the image and powered the guest off: " + o.strip().replace("\n", " | ")[:100])
            self.step("hibernate-powered-off", gone, f"VM powered off after writing the image ({int(time.time() - t)}s)")
            if not gone:
                vm.p.kill()
        finally:
            if vm.alive():
                vm.p.kill()
        if not gone:
            return
        time.sleep(3)
        # boot again: ONE passphrase; the kernel resumes the saved memory BEFORE the pool is imported
        qt.pflash_vars(nvars)
        self.resume_boot = True
        qt.VM.HOLD_ON_RESET = True      # keep a guest that resets after the resume paused so its registers can be read (vm_death_report)
        try:
            vm = qt.VM("5-boot4-resume", self.qemu_args(None, True, nvars), a.out)
        finally:
            qt.VM.HOLD_ON_RESET = False
        self.resume_boot = False
        try:
            _ok, ok = self.type_passphrase_usb(vm, "passphrase-prompt-resume-boot")
            self.step("resume-boot-single-passphrase-ssh", ok, "back on the network after ONE passphrase")
            # diagnostics (runs 3963/3964: the resumed guest resets seconds later and says nothing): the quiet kernel prints nothing on the serial line, so
            # stream every kernel message to it from the first command on; an oops/VERIFY/panic before the reset then lands in the serial tail of the report
            self.sh("dmesg -n 8; nohup sh -c 'dmesg -w > /dev/ttyS0' </dev/null >/dev/null 2>&1 & sleep 1; echo streaming", timeout=15)
            # runtime address of the kernel text of the RESUMED kernel (its KASLR base): a register dump of a vanished guest is turned into a symbol
            # by resume_postmortem (RIP minus this, looked up in the postmortem boot's own kallsyms)
            rc, o = self.sh("sysctl -qw kernel.kptr_restrict=0 2>/dev/null; grep -m1 -E ' [Tt] _text$' /proc/kallsyms", timeout=30)
            m = re.search(r"^([0-9a-f]{16}) [Tt] _text$", o, flags=re.M)
            self.res["text_runtime"] = m.group(1) if m else ""
            rc, o = self.sh("echo BOOT_NOW=$(cat /proc/sys/kernel/random/boot_id); echo BOOT_BEFORE=$(cat /dev/shm/boot_id_before 2>/dev/null); "
                            "echo GUEST_DATE=$(date -u +%FT%TZ); echo MARKER=$(cat /dev/shm/marker 2>/dev/null); echo C1=$(cat /dev/shm/counter 2>/dev/null); "
                            "p=$(cat /dev/shm/counter.pid 2>/dev/null); kill -0 $p 2>/dev/null && echo PROC=ALIVE || echo PROC=DEAD; sleep 3; "
                            "echo C2=$(cat /dev/shm/counter 2>/dev/null); dmesg | grep -iE 'hibernat|image restored|PM: Image' | tail -6")
            kv = dict(l.split("=", 1) for l in o.splitlines() if re.match(r"^[A-Z0-9_]+=", l))
            resumed = bool(kv.get("BOOT_NOW")) and kv.get("BOOT_NOW") == kv.get("BOOT_BEFORE") == before["boot_id"] and kv.get("MARKER") == before["marker"]
            self.step("resumed-same-boot-id-and-marker-survived", resumed, f"boot_id before/now: {before['boot_id'][:8]}/{(kv.get('BOOT_NOW') or '')[:8]}; marker equal={kv.get('MARKER') == before['marker']}")
            print(f"[DIAG] resume-clock: guest date right after the resume {kv.get('GUEST_DATE')}, host {time.strftime('%FT%TZ', time.gmtime())}", flush=True)
            c1 = int(kv["C1"]) if (kv.get("C1") or "").isdigit() else -1
            c2 = int(kv["C2"]) if (kv.get("C2") or "").isdigit() else -1
            self.step("process-survived-and-still-running", kv.get("PROC") == "ALIVE" and c1 >= before["counter"] and c2 > c1,
                      f"counter before hibernate {before['counter']}, after resume {c1} -> {c2}")
            if rc != 0 or kv.get("PROC") != "ALIVE" or c2 <= c1:
                try:
                    vm.p.wait(timeout=30)       # a guest that died right after the resume: how did QEMU end, what did the guest print last
                except Exception:
                    pass
                self.vm_death_report(vm, "post-resume-first-command") if not vm.alive() else qt.serial_tail(vm, 40)
            ls = [l for l in o.splitlines() if not re.match(r"^[A-Z0-9_]+=", l)]
            self.res["resume_dmesg"] = "\n".join(ls)
            rc, o = self.sh("zpool status -x; zpool status rpool | grep -E 'state|errors'; zfs get -H -o value keystatus rpool; test -e /run/hx/key && echo KEYLEFT || echo nokey")
            self.step("pool-healthy-after-resume", "all pools are healthy" in o and "available" in o and "KEYLEFT" not in o, o.strip().replace("\n", " | ")[:300])
            rc, o = self.scrub_wait(vm, before["boot_id"])
            self.step("scrub-clean-after-resume", rc == 0 and "with 0 errors" in o and "No known data errors" in o, o.strip().replace("\n", " | ")[:300])
            wd = [e for e in (getattr(vm, "events", []) or []) if " WATCHDOG " in e]
            if wd:
                print("[DIAG] resumed guest: the emulated watchdog fired (action only logged, guest kept running): " + " / ".join(wd[-3:]), flush=True)
                self.res["watchdog_events_after_resume"] = wd
            self.sh("poweroff", timeout=10)
            self.wait_exit(vm)
        finally:
            if vm.alive():
                vm.p.kill()
        if self.res.get("vm_died_during_command"):
            self.resume_postmortem(nvars)

    POSTMORTEM_CMD = ("echo BOOTS; uptime; last -x 2>/dev/null | head -8; echo ---SYSLOG; "
                      "for f in /var/log/messages /var/log/syslog; do test -s $f && { tail -n 30 $f; "
                      "echo ---SYSLOG-BEFORE-LAST-BOOT; n=$(grep -n 'Linux version' $f | tail -n 1 | cut -d: -f1); "
                      "test -n \"$n\" && head -n $((n-1)) $f | tail -n 90; "
                      "echo ---SYSLOG-POWER; grep -aiE 'PM:|hibernat|resume|panic|oops|BUG:|shut" "down|power.?off|segfault|killed process|out of memory' $f | tail -n 40; break; }; done; "
                      "echo ---JOURNAL; command -v journalctl >/dev/null && journalctl -b -1 -n 80 --no-pager 2>&1; "
                      "echo ---PSTORE; ls /sys/fs/pstore 2>&1; cat /sys/fs/pstore/dmesg* 2>/dev/null | tail -40; "
                      "echo ---RC; rc-status -a 2>/dev/null | grep -vE 'started|stopped|^ *$' | head -20; "
                      "echo ---ZPOOL; zpool history -il rpool 2>&1 | tail -12")

    def resume_postmortem(self, nvars):
        """The resumed guest vanished seconds after the resume (QEMU exit 0 under -no-reboot: a guest reset or poweroff, runs 3087/3150/3168/18193/19058)\n        and its serial console says nothing (quiet kernel, the only text is the bootloader countdown from before the resume). Boot the same disk once more\n        and print what the guest itself logged before it died, so the next run names the cause. Diagnostics only: never changes a verdict."""
        a = self.z
        try:
            time.sleep(3)
            qt.pflash_vars(nvars)
            vm = qt.VM("6-postmortem", self.qemu_args(None, True, nvars), a.out)
            try:
                _ok, up = self.type_passphrase_usb(vm, "passphrase-prompt-postmortem")
                if not up:
                    print("[DIAG] resume-postmortem: the disk did not come back after one passphrase", flush=True)
                    return
                sym = ""
                for off in self.res.get("rip_offsets", [])[:4]:     # hex of RIP - _text of the vanished guest (resumed kernel) -> symbol in this boot's kallsyms
                    if re.fullmatch(r"[0-9a-f]{1,16}", off):
                        sym += (f"; echo ---RIP-SYMBOL-{off}; T=$(grep -m1 -E ' [Tt] _text$' /proc/kallsyms | cut -d' ' -f1); "
                                f"tg=$(printf '%016x' $((0x$T + 0x{off}))); echo target $tg; "
                                "awk -v tg=$tg '($1 \"\") <= (tg \"\") {last=$0} ($1 \"\") > (tg \"\") {print last; exit}' /proc/kallsyms")
                rc, o = self.sh(self.POSTMORTEM_CMD + sym, timeout=120)
                self.res["resume_postmortem"] = o
                open(f"{a.out}/resume-postmortem.txt", "w").write(o)
                print("[DIAG] resume-postmortem (what the guest logged before it died after the resume):\n" + o[-14000:], flush=True)
                self.sh("poweroff", timeout=10)
                self.wait_exit(vm)
            finally:
                if vm.alive():
                    vm.p.kill()
        except BaseException as e:        # diagnostics must never mask the failure
            print(f"[DIAG] resume-postmortem failed: {e!r}", flush=True)

    def session_audio_autostart_pre(self, user):
        """before the first GNOME login: an XDG autostart entry for this user and a system-wide one, each leaving a marker when gnome-session-openrc runs it"""
        import base64
        ent = lambda n: base64.b64encode(f"[Desktop Entry]\nType=Application\nName=hx {n}\nExec=/bin/sh -c 'date > /tmp/hx-autostart-{n}'\n".encode()).decode()
        self.sh(f"rm -f /tmp/hx-autostart-*; mkdir -p /home/{user}/.config/autostart; chown -R {user}:{user} /home/{user}/.config; echo {ent('user')} | base64 -d > /home/{user}/.config/autostart/hx-autostart-user.desktop; "
                f"chown {user}:{user} /home/{user}/.config/autostart/hx-autostart-user.desktop; echo {ent('xdg')} | base64 -d > /etc/xdg/autostart/hx-autostart-xdg.desktop")

    def session_audio_autostart_checks(self, user, vm):
        """after the GNOME login: XDG autostart ran, PipeWire is up in the user session by itself (no per-user runlevel), the gsd audio daemons started after it,
        and a volume key (QMP volumeup -> USB keyboard -> mutter -> gsd-media-keys) really changes the sink volume"""
        uid = self.sh(f"id -u {user}")[1].strip().splitlines()[-1]
        env = f"XDG_RUNTIME_DIR=/run/user/{uid} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus"
        u = lambda c, t=60: self.sh(f"su - {user} -c \"export {env}; {c}\" 2>&1", timeout=t)
        # the first login of a fresh account is slow (cold caches): XDG autostart runs some seconds after gnome-shell appears, so poll instead of sampling once
        end = time.time() + qt.T(120)
        while True:
            rc, o = self.sh("ls /tmp/hx-autostart-* 2>&1; cat /etc/user/init.d/gsd 2>/dev/null | grep -c 'want pipewire-pulse wireplumber'")
            if ("hx-autostart-user" in o and "hx-autostart-xdg" in o) or time.time() > end:
                break
            time.sleep(5)
        self.step("xdg-autostart-runs-under-gnome-session-openrc", "hx-autostart-user" in o and "hx-autostart-xdg" in o, o.strip().replace("\n", " | ")[:200])
        self.sh("rm -f /etc/xdg/autostart/hx-autostart-xdg.desktop /home/%s/.config/autostart/hx-autostart-user.desktop /tmp/hx-autostart-*" % user)
        time.sleep(8)
        rc, o = u("wpctl status | sed -n 1,30p")
        self.step("pipewire-wireplumber-pulse-running-after-login-and-sink-present", "WirePlumber" in o and re.search(r"\d+\.\s+\S", o.partition("Sinks:")[2].partition("Sources:")[0]) is not None and "Could not connect" not in o,
                  re.sub(r"\s+", " ", o)[:400])
        rc, o = self.sh(f"for p in $(pgrep -u {user} 'pipewire|wireplumber|gsd-media-keys|gsd-sound'); do echo $(awk '{{print $22}}' /proc/$p/stat) $(cat /proc/$p/comm) $(tr '\\0' ' ' < /proc/$p/cmdline | cut -c1-60); done | sort -n")
        t = {}
        for l in o.strip().splitlines():
            f = l.split()
            if len(f) >= 2 and f[0].isdigit():
                t.setdefault("pulse" if "pipewire-pulse" in l or "pipewire.*pulse" in l or "pulse.conf" in l else f[1], int(f[0]))
        okord = all(k in t for k in ("wireplumber", "gsd-media-keys", "gsd-sound", "pipewire")) and max(t["wireplumber"], t["pipewire"], t.get("pulse", 0)) <= min(t["gsd-media-keys"], t["gsd-sound"])
        if "SYSTEMD" in self.sh("[ -d /run/systemd/system ] && echo SYSTEMD")[1]:
            # systemd: upstream gnome-session; PipeWire is socket-activated by the user manager, so a gsd daemon may start first and connect through
            # the socket (the OpenRC start-order workaround does not apply). Gate: the sockets are active and the daemons run; the volume key below
            # proves gsd really reaches the sink.
            rc, so = u("systemctl --user is-active pipewire.socket pipewire-pulse.socket wireplumber.service")
            okord = all(k in t for k in ("wireplumber", "gsd-media-keys", "gsd-sound", "pipewire")) and so.split()[:3] == ["active", "active", "active"]
            o = o + " | user units: " + " ".join(so.split()[:3])
        self.step("gsd-media-keys-and-gsd-sound-started-after-pipewire-and-wireplumber", okord, o.strip().replace("\n", " | ")[:300])
        rc, o = u("wpctl set-volume @DEFAULT_AUDIO_SINK@ 0.40; wpctl get-volume @DEFAULT_AUDIO_SINK@")
        before = re.findall(r"Volume: ([0-9.]+)", o)
        after = []
        for _ in range(30):     # gsd-media-keys grabs its accelerators a while after it starts (slow VM): keep pressing for up to ~2 min
            vm.qmp("send-key", keys=[{"type": "qcode", "data": "volumeup"}])
            time.sleep(4)
            rc, o2 = u("wpctl get-volume @DEFAULT_AUDIO_SINK@")
            after = re.findall(r"Volume: ([0-9.]+)", o2)
            if after and before and float(after[-1]) > float(before[-1]):
                break
        self.step("volume-key-changes-the-sink-volume", bool(before and after and float(after[-1]) > float(before[-1])), f"before {before} after {after}")

    def tray_extension_checks(self, user):
        """GNOME has no tray without the AppIndicator extension: it must be enabled by the system dconf default and a StatusNotifierItem must register"""
        uid = self.sh(f"id -u {user}")[1].strip().splitlines()[-1]
        env = f"XDG_RUNTIME_DIR=/run/user/{uid} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus"
        rc, o = self.sh(f"su - {user} -c \"export {env}; gnome-extensions list --enabled; echo ---; gsettings get org.gnome.shell enabled-extensions; echo ---; "
                        f"gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.NameHasOwner org.kde.StatusNotifierWatcher\" 2>&1; "
                        f"ls /etc/dconf/db/local /etc/dconf/profile/user; qfile /etc/dconf/db/local /etc/dconf/profile/user")
        self.step("gnome-extensions-enabled-includes-appindicator-from-system-dconf", "appindicatorsupport@rgcjonas.gmail.com" in o.partition("---")[0] and "(true,)" in o, re.sub(r"\s+", " ", o)[:400])
        rc, o = self.sh(f"echo {SNI_TEST} | base64 -d > /tmp/hx-sni.py; su - {user} -c \"export {env}; python3 /tmp/hx-sni.py\" 2>&1; rm -f /tmp/hx-sni.py", timeout=90)
        self.step("status-notifier-item-registers-on-the-watcher-and-a-host-exists", "StatusNotifierItem-4242-1" in o.partition("SNI-RESULT")[2] and "'IsStatusNotifierHostRegistered': True" in o, re.sub(r"\s+", " ", o)[:400])

        # Chromium/Electron 43+ (Slack, Signal, Docker Desktop) answer Properties.Get/GetAll only on the item's well-known name and fail on the unique
        # bus name with "error occurred in Get": the stock extension (::gentoo 64/66) destroys such an item right after registration (icon flashes "...").
        fake = base64.b64encode(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "sni_chromium_fake.py"), "rb").read()).decode()
        rc, o = self.sh(f"echo {fake} | base64 -d > /tmp/hx-sni-chromium.py; su - {user} -c \"export {env}; python3 /tmp/hx-sni-chromium.py 15\" 2>&1; echo FAKE-RC=$?; rm -f /tmp/hx-sni-chromium.py", timeout=120)
        self.step("chromium-style-status-notifier-item-is-kept-by-the-appindicator-extension", "FAKE-RC=0" in o and "watcher items matching us: ['org.freedesktop.StatusNotifierItem-" in o, re.sub(r"\s+", " ", o)[-400:])
        # Qt apps (Nextcloud) register by their unique bus name, serve only IconPixmap and change the icon after login (grey "disconnected" ->
        # coloured): the extension must re-read the icon on NewIcon, or the tray keeps the first icon (66-r1 regression, fixed in -r2).
        rc, o = self.sh(f"echo {fake} | base64 -d > /tmp/hx-sni-qt.py; su - {user} -c \"export {env}; python3 /tmp/hx-sni-qt.py 15 --qt --icon-update\" 2>&1; echo FAKE-RC=$?; rm -f /tmp/hx-sni-qt.py", timeout=120)
        self.step("qt-style-status-notifier-item-icon-change-reaches-the-extension", "FAKE-RC=0" in o and "icon re-read after NewIcon: ['" in o, re.sub(r"\s+", " ", o)[-400:])

    def _user_bus_env(self, user):
        uid = self.sh(f"id -u {user}")[1].strip().splitlines()[-1]
        return uid, f"XDG_RUNTIME_DIR=/run/user/{uid} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus"

    def session_bus_checks(self, user):
        """gnome-shell must live on the OpenRC user bus (/run/user/UID/bus), not on gdm's private /tmp/dbus-* bus, so that org.gnome.Shell and
        org.gnome.SessionManager are on the SAME bus (otherwise Log Out / Restart / Power Off in the shell menu do nothing, and gsd-media-keys cannot grab keys)"""
        uid, env = self._user_bus_env(user)
        rc, o = self.sh(f"P=$(pgrep -u {user} -x gnome-shell | head -1); echo PID=$P; tr '\\0' '\\n' < /proc/$P/environ | grep -E '^(DBUS_SESSION_BUS_ADDRESS|XDG_RUNTIME_DIR)='")
        self.step("gnome-shell-runs-on-the-user-bus-not-gdms-private-bus", f"DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus" in o and "/tmp/dbus-" not in o, re.sub(r"\s+", " ", o)[:300])
        names = "; ".join(f"echo {n}: \\$(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.NameHasOwner {n})" for n in ("org.gnome.SessionManager", "org.gnome.Shell"))
        rc, o = self.sh(f"B=$(tr '\\0' '\\n' < /proc/$(pgrep -u {user} -x gnome-shell | head -1)/environ | grep '^DBUS_SESSION_BUS_ADDRESS=' | cut -d= -f2-); "
                        f"su - {user} -c \"export XDG_RUNTIME_DIR=/run/user/{uid} DBUS_SESSION_BUS_ADDRESS=$B; echo BUS=$B; {names}\" 2>&1")
        self.step("session-manager-and-shell-names-on-the-shells-own-bus", o.count("(true,)") == 2, re.sub(r"\s+", " ", o)[:300])

    def session_activation_env_checks(self, user):
        """D-Bus-activated apps get the session environment: the OpenRC user dbus-daemon starts BEFORE gnome-shell, so unless horcrux-session-env pushed it,
        GNOME Settings (DBusActivatable) exits with "only supported under GNOME and Unity". A throwaway activatable service dumps the environment dbus-daemon
        gives it; and xdg-desktop-portal must have been (re)started with XDG_CURRENT_DESKTOP, as it picks its backend from it. Headless: no app window opens."""
        uid, env = self._user_bus_env(user)
        probe = "[D-BUS Service]\\nName=org.horcrux.EnvProbe\\nExec=/bin/sh -c 'env > /tmp/hx-probe.env; chmod 644 /tmp/hx-probe.env; sleep 2'\\n"
        self.sh(f"rm -f /tmp/hx-probe.env; printf '{probe}' > /usr/share/dbus-1/services/org.horcrux.EnvProbe.service")
        end, o = time.time() + qt.T(90), ""
        while time.time() < end:     # the autostart entry runs a few seconds after the shell is up
            self.sh("rm -f /tmp/hx-probe.env")
            self.sh(f"su - {user} -c \"export {env}; gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.StartServiceByName org.horcrux.EnvProbe 0\" 2>&1", timeout=40)
            time.sleep(3)
            rc, o = self.sh("grep -E '^(XDG_CURRENT_DESKTOP|XDG_SESSION_TYPE|XDG_SESSION_DESKTOP|WAYLAND_DISPLAY|XDG_DATA_DIRS)=' /tmp/hx-probe.env 2>&1")
            if "XDG_CURRENT_DESKTOP=GNOME" in o:
                break
            time.sleep(5)
        self.sh("rm -f /usr/share/dbus-1/services/org.horcrux.EnvProbe.service /tmp/hx-probe.env")
        self.step("dbus-activated-service-gets-the-gnome-session-environment", all(k in o for k in ("XDG_CURRENT_DESKTOP=GNOME", "XDG_SESSION_TYPE=wayland", "WAYLAND_DISPLAY=", "XDG_DATA_DIRS=")), re.sub(r"\s+", " ", o)[:300])
        rc, o = self.sh(f"P=$(pgrep -u {user} -x xdg-desktop-portal | head -1); echo PID=$P; tr '\\0' '\\n' < /proc/$P/environ | grep -E '^XDG_CURRENT_DESKTOP='")
        self.step("xdg-desktop-portal-runs-with-the-gnome-desktop-name", "XDG_CURRENT_DESKTOP=GNOME" in o, re.sub(r"\s+", " ", o)[:200])
        rc, o = self.sh(f"su - {user} -c \"export {env}; gsettings get org.gnome.mutter experimental-features\" 2>&1")
        self.step("mutter-fractional-scaling-is-the-system-default", "scale-monitor-framebuffer" in o and "xwayland-native-scaling" not in o, re.sub(r"\s+", " ", o)[:200])

    def session_logout(self, user):
        """Log Out through the shell's own bus (org.gnome.SessionManager.Logout 1); wait until the user's shell is gone and GDM shows a greeter session again"""
        uid, env = self._user_bus_env(user)
        self.sh(f"B=$(tr '\\0' '\\n' < /proc/$(pgrep -u {user} -x gnome-shell | head -1)/environ | grep '^DBUS_SESSION_BUS_ADDRESS=' | cut -d= -f2-); "
                f"su - {user} -c \"export XDG_RUNTIME_DIR=/run/user/{uid} DBUS_SESSION_BUS_ADDRESS=$B; gdbus call --session --dest org.gnome.SessionManager --object-path /org/gnome/SessionManager --method org.gnome.SessionManager.Logout 1\" 2>&1")
        end, gone, greeter = time.time() + qt.T(150), False, False
        o = ""
        while time.time() < end:
            rc, o = self.sh(f"pgrep -u {user} -x gnome-shell >/dev/null && echo USERSHELL; loginctl list-sessions --no-legend | awk '{{print $3}}' | tr '\\n' ' '; pgrep -u gdm-greeter -x gnome-shell >/dev/null && echo GREETERSHELL")
            gone = "USERSHELL" not in o
            greeter = "gdm-greeter" in o and "GREETERSHELL" in o
            if gone and greeter:
                break
            time.sleep(5)
        return gone and greeter, re.sub(r"\s+", " ", o)[:300]

    def session_logout_check(self, user):
        ok, o = self.session_logout(user)
        self.step("shell-log-out-via-session-manager-returns-to-gdm", ok, o)

    def install_rtc_check(self, serial_log):
        """the installer must have written the RTC from a synced clock (liveinst/rtc.py logs one `rtc:` line)"""
        try:
            txt = open(serial_log, errors="replace").read()
        except OSError:
            txt = ""
        m = re.findall(r"rtc: [^\r\n]*", txt)
        self.step("installer-writes-rtc-from-a-synced-clock", any("hardware clock written (UTC) from a synced clock" in x for x in m), " | ".join(m)[:300] or "no `rtc:` line in the install log")

    def clock_checks(self):
        """regression gate for gringotts 2026-11-03 (RTC months off, chrony without sources, no clock hook): the dispatcher hook is package-owned,
        chronyd steps (makestep) and is enabled, and a VM booted with a months-off RTC ends up with the right time after the network is up"""
        clk_cmd = ("f=/etc/NetworkManager/dispatcher.d/20-horcrux-chrony; test -x $f && echo HOOK; qfile -q $f && echo OWNED; qlist -I net-misc/horcrux-chrony-nm; "
                        "grep -h '^makestep' /etc/chrony/chrony.conf /etc/chrony.conf 2>/dev/null | head -2; grep -hE '^rtcsync' /etc/chrony/chrony.conf 2>/dev/null; "
                        "{ " + init_cmds.enabled_list_sh() + "; } | sed -E 's/^[[:space:]]+//' | grep -c '^chronyd '; grep -h '^clock=' /etc/conf.d/hwclock; test -f /usr/lib/live-installer/liveinst/rtc.py && echo RTCPY")
        clk_ok = lambda o: re.search(r"(?m)^1$", o) is not None      # an empty enabled list under TCG load reads as 0 chronyd entries
        rc, o = self.sh_until(clk_cmd, clk_ok, "clock-checks")
        self.step("chrony-nm-dispatcher-hook-installed-and-package-owned", "HOOK" in o and "OWNED" in o and "horcrux-chrony-nm" in o, re.sub(r"\s+", " ", o).strip()[:300])
        self.step("chronyd-enabled-makestep-rtcsync-clock-utc", "makestep" in o and "rtcsync" in o and re.search(r"(?m)^1$", o) is not None and 'clock="UTC"' in o and "RTCPY" in o, re.sub(r"\s+", " ", o).strip()[:300])
        rc, o = self.sh("date -u +%s")
        try:
            first = int(o.strip().splitlines()[-1])
        except (ValueError, IndexError):
            first = 0
        t0, ok, delta = time.time(), False, None
        end = t0 + qt.T(480)
        while time.time() < end:
            rc, o = self.sh("date -u +%s", timeout=30)
            try:
                delta = int(o.strip().splitlines()[-1]) - int(time.time())
            except (ValueError, IndexError):
                time.sleep(5)
                continue
            if abs(delta) < 120:
                ok = True
                break
            time.sleep(8)
        rc, ch = self.sh("chronyc -n sources 2>&1 | head -6; chronyc -n tracking 2>&1 | head -3")
        # the step itself, from chronyd's own log (on a slow/emulated guest the clock may already be right when ssh answers)
        rc, wr = self.sh("{ grep -h 'System clock wrong by' /var/log/messages /var/log/syslog /var/log/chrony/*.log 2>/dev/null; journalctl -q --no-pager -u chronyd 2>/dev/null | grep 'System clock wrong by'; } | tail -2")
        self.res.setdefault("chrony_steps", []).append(wr.strip())
        ch += " | chronyd: " + re.sub(r"\s+", " ", wr)[:160]
        self.step("months-off-rtc-clock-stepped-by-chrony-after-network", ok,
                  f"booted {int(time.time()) - first} s from the host clock ({(int(time.time()) - first) // 86400} days off), after {int(time.time() - t0)} s the offset is {delta} s | " + re.sub(r"\s+", " ", ch)[:200])

    def toolchain_check(self):
        """the image strip once deleted /usr/include and every static lib: `C compiler cannot create executables`, no zfs module rebuild on a kernel update"""
        rc, o = self.sh("printf '#include <stdio.h>\\n#include <linux/types.h>\\nint main(void){puts(\"hx-ok\");return 0;}\\n' > /tmp/t.c && gcc /tmp/t.c -o /tmp/t && /tmp/t; rm -f /tmp/t /tmp/t.c", timeout=90)
        self.step("toolchain-compiles-and-links-a-c-program", "hx-ok" in o, o.strip()[-200:])

    # ---- the installed system must be repairable by Portage: every package file exists, and a kernel module can be built against the running kernel
    CONTENTS_CHECK, KMOD_CHECK = qt.CONTENTS_CHECK, qt.KMOD_CHECK     # one copy, in qemu-test.py (every project's server gates use it)

    def _b64sh(self, interp, text):
        import base64
        return f"echo {base64.b64encode(text.encode()).decode()} | base64 -d | {interp}"

    def package_contents_check(self):
        """gringotts 2026-11-03: the image strip deleted 444 packages' dev files and the unpack dropped every dir named `dev`: a package database that lies, so no
        file-level repair and no kernel-module rebuild. FAIL if any installed package has a missing CONTENTS file (beyond the runtime-state allowlist above)."""
        # nightly 45604 t2 xfce luks-desktop: the installed system's horcrux-autoupdate was merging dev-python/mako under the walk (CONTENTS vanished between glob and open): hold it and let a running emerge finish first
        rc, q = self.sh(qt.QUIESCE_UPDATER, timeout=3000)
        self.step("package-updater-held-and-idle-before-the-database-check", "QUIESCED" in q, re.sub(r"\s+", " ", q).strip()[:200])
        rc, o = self.sh(self._b64sh("python3", self.CONTENTS_CHECK), timeout=300)
        m = re.search(r"CONTENTS-MISSING (\d+) files", o)
        self.step("package-contents-complete-no-missing-files", bool(m) and m.group(1) == "0" and "CONTENTS-PACKAGES" in o and "MERGING-LEFT 0" in o, re.sub(r"\s+", " ", o).strip()[:400])

    def gpu_settings_check(self):
        """the installer/first boot wrote Portage's graphics settings for this machine (sys-apps/horcrux-gpu); a build without the tool passes"""
        rc, o = self.sh(self._b64sh("sh", qt.GPU_CHECK), timeout=120)
        self.step("gpu-settings-written-for-this-machine", qt.gpu_check_ok(o), re.sub(r"\s+", " ", o).strip()[-300:])

    def kmod_build_check(self):
        """a kernel module builds against the RUNNING kernel's build tree (what the zfs module needs after every kernel update: kernel tree + compiler + libelf/openssl)"""
        rc, o = self.sh(self._b64sh("sh", self.KMOD_CHECK), timeout=600)
        self.step("kernel-module-builds-against-running-kernel", "KMOD-OK" in o, re.sub(r"\s+", " ", o).strip()[-300:])
        # ... and a kernel UPDATE must rebuild the ZFS module in the same transaction (USE=dist-kernel modules on sys-fs/zfs), else the new initramfs has no zfs.ko
        rc, o = self.sh("if qlist -I sys-kernel/gentoo-kernel-bin sys-kernel/gentoo-kernel | grep -q .; then "
                        "grep -qw dist-kernel /var/db/pkg/sys-fs/zfs-[0-9]*/USE && grep -qw modules /var/db/pkg/sys-fs/zfs-[0-9]*/USE && echo DISTKERNEL-OK || echo DISTKERNEL-MISSING; else echo NOT-DIST-KERNEL; fi; "
                        "grep -h dist-kernel /etc/portage/package.use/* 2>/dev/null | head -4; qfile -q /etc/portage/package.use/horcrux-zfs")
        self.step("zfs-module-rebuilds-with-every-dist-kernel-update", "DISTKERNEL-OK" in o or "NOT-DIST-KERNEL" in o, re.sub(r"\s+", " ", o).strip()[:300])

    def desktop_exec_check(self):
        rc, o = self.sh(DESKTOP_EXEC_CHECK, timeout=120)
        self.step("desktop-files-exec-binaries-exist", "DESKTOP-FILES-CHECKED" in o and "DESKTOP-FILES-MISSING none" in o, re.sub(r"\s+", " ", o).strip()[:400])

    def keyring_pam_checks(self):
        """owner order 2026-11-03 (never sign in again after a reboot/restore): a GDM password login must start exactly ONE pam_gnome_keyring set, with
        the session line AFTER pam_elogind. pambase[gnome-keyring] + gdm-password gave two daemons, the first before /run/user/UID existed: no persistent
        login keyring (gringotts: empty ~/.local/share/keyrings, every sign-in lost at logout). Reproduced and fixed in a VM with real GDM keyboard logins
        (ctg-infrastructure hosts/gringotts/keyring-qa); this static gate keeps the stack from regressing (stale base, pambase update)."""
        rc, o = self.sh("/usr/libexec/horcrux-keyring-pam check; echo rc=$?; qfile /usr/libexec/horcrux-keyring-pam /usr/bin/horcrux-keyring-status; "
                        "echo SLL=$(grep -c '^[^#]*pam_gnome_keyring' /etc/pam.d/system-local-login); echo GDM=$(grep -c '^[^#]*pam_gnome_keyring' /etc/pam.d/gdm-password); "
                        "echo PASSWD=$(grep -c '^[^#]*pam_gnome_keyring' /etc/pam.d/passwd)")
        self.step("gdm-login-starts-one-keyring-daemon-after-elogind", "OK keyring PAM" in o and "rc=0" in o and "SLL=0" in o and "GDM=3" in o and "PASSWD=1" in o
                  and "gnome-extra/horcrux-gnome-defaults" in o, re.sub(r"\s+", " ", o)[:300])

    def kwallet_pam_checks(self):
        """KDE edition: an SDDM password login must open the login wallet (kwallet-pam: auth + session lines in sddm and sddm-autologin, the session
        line after the system-login include so /run/user/UID exists), with the helper and the autostart that start kwallet at the session."""
        rc, o = self.sh("/usr/libexec/horcrux-kwallet-pam check; echo rc=$?; qfile /usr/libexec/horcrux-kwallet-pam /usr/bin/horcrux-kwallet-status; "
                        "echo SDDM_SESS=$(grep -c 'pam_kwallet5.so.*auto_start' /etc/pam.d/sddm); "
                        "test -x /usr/libexec/pam_kwallet_init && echo INIT-OK")
        self.step("sddm-login-opens-the-kwallet-wallet", "rc=0" in o and "INIT-OK" in o and "SDDM_SESS=1" in o
                  and "app-misc/horcrux-kde-defaults" in o, re.sub(r"\s+", " ", o)[:300])

    def desktop_checks(self, vm=None):
        end = time.time() + qt.T(240)
        o = ""
        while time.time() < end:
            if self.de == "kde":
                rc, o = self.sh("pgrep -x sddm >/dev/null && echo GDM; pgrep -af 'sddm-greeter|kwin_wayland' | grep -v pgrep >/dev/null && echo SHELL; pgrep -x NetworkManager >/dev/null && echo NM; "
                                + init_cmds.running_list_sh("sddm|display-manager|elogind|logind|NetworkManager|dbus") + "; id owner")
            elif self.de == "xfce":
                rc, o = self.sh("pgrep -x lightdm >/dev/null && echo GDM; pgrep -f lightdm-gtk-greeter >/dev/null && echo SHELL; pgrep -x NetworkManager >/dev/null && echo NM; "
                                + init_cmds.running_list_sh("lightdm|display-manager|elogind|logind|NetworkManager|dbus") + "; id owner")
            else:
                rc, o = self.sh("pgrep -x gdm >/dev/null && echo GDM; pgrep -x gnome-shell >/dev/null && echo SHELL; pgrep -x NetworkManager >/dev/null && echo NM; "
                                + init_cmds.running_list_sh("gdm|xdm|elogind|logind|NetworkManager|dbus") + "; id owner")
            if "GDM" in o and "SHELL" in o:
                break
            time.sleep(6)
        dm = {"xfce": "lightdm", "kde": "sddm"}.get(self.de, "gdm")
        self.step(f"desktop-{dm}-and-{'greeter' if self.de in ('xfce', 'kde') else 'gnome-shell'}-running", "GDM" in o and "SHELL" in o, o.strip().replace("\n", " | ")[:300])
        if not ("GDM" in o and "SHELL" in o):
            qt.dm_diag(self.sh, dm)
        qt.greeter_no_session_gate(self.sh, self.step, "owner", dm, wait=60)            # OWNER RULE: after the disk unlock the greeter shows, no user session exists before a greeter login
        self.desktop_exec_check()
        qt.HG.portage_group_gate(self.sh, self.step, "owner", wait=int(qt.T(300)))       # the desktop user is an administrator: portage group, equery + eix (owner 2026-11-17)
        if getattr(self.z, "public", False):
            self.public_image_checks()
        if self.de == "kde":
            self.kwallet_pam_checks()
        elif self.de != "xfce":
            self.keyring_pam_checks()
        self.clock_checks()
        self.toolchain_check()
        self.package_contents_check()
        self.gpu_settings_check()
        self.kmod_build_check()
        # hogshead hand-off: an account with an EMPTY, expired (day 0) password must force the owner to choose a password at the first
        # login (PAM nullok + new_authtok_reqd), with no temporary password stored anywhere. Exercised through login(1) on a pty: no password prompt (nullok), forced new-password prompt, passwdqc.
        rc, o = self.sh("userdel -rf hxtmp >/dev/null 2>&1; useradd -m hxtmp && passwd -d hxtmp >/dev/null && chage -d 0 hxtmp && grep '^hxtmp:' /etc/shadow | cut -d: -f2,3; "
                        "(sleep 2; printf 'Granite-Meadow-Lantern-47!\\n'; sleep 1; printf 'Granite-Meadow-Lantern-47!\\n'; sleep 4; printf 'id\\nexit\\n') | "
                        "script -qec 'login hxtmp' /dev/null | tr -d '\\r' | tail -6; "
                        "echo AFTER; grep '^hxtmp:' /etc/shadow | cut -d: -f2,3 | cut -c1-3; sleep 3; userdel -rf hxtmp >/dev/null 2>&1; true", timeout=90)
        before, _, after = o.partition("AFTER")
        self.step("empty-expired-password-forces-change-at-first-login", before.strip().startswith(":0") and after.strip()[:1] == "$" and "uid=" in before,
                  o.strip().replace("\n", " | ")[:300])
        if vm:
            # the greeter is graphical: wait until the VGA console is no longer the black text console (many distinct colours)
            end, colours = time.time() + qt.T(150), 0
            while time.time() < end:
                ppm = vm.grab()
                m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", ppm or b"")
                if m:
                    px = ppm[m.end():]
                    colours = len({px[i:i + 3] for i in range(0, min(len(px), 3 * 1280 * 800), 3 * 53)})
                    if colours > 40:
                        break
                time.sleep(4)
            time.sleep(3)
            vm.shot(f"{dm}-login-screen")
            self.step(f"{dm}-greeter-is-graphical-on-vga", colours > 40, f"{colours} distinct colours sampled on the VGA console (text console has < 10)")


def main():
    qt.arm_stall_guard()
    ap = argparse.ArgumentParser()
    ap.add_argument("--iso", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--desktop", action="store_true")
    ap.add_argument("--fs", choices=["zfs", "xfs-luks"], default="zfs", help="root file system: encrypted ZFS (default) or the portable XFS-on-LUKS2 layout (root locked, no root password in the answer file)")
    ap.add_argument("--de", choices=["", "gnome", "xfce", "kde"], default="", help="desktop environment of the ISO (default: from its file name)")
    ap.add_argument("--server", action="store_true", help="HEADLESS SERVER gate (server-first): serial console + ssh only, no VGA/USB keyboard path; the same checks as the desktop run "
                    "(months-off RTC, late network, package-contents-complete, kernel-module build, zfs module dist-kernel rule, shadow reuse, no autologin, reboot into the installed system) "
                    "plus: no display stack installed, web UI answers, core packages present, nothing personal. Runs on x86_64 (KVM) and aarch64 (TCG).")
    ap.add_argument("--public", action="store_true", help="a PUBLIC image: nothing personal / machine-specific may be installed (project/public-forbidden.txt)")
    ap.add_argument("--overlay-dir", default="", help="(--server) the repo's gentoo/ overlay: its horcrux-core packages are copied over the synced /var/db/repos/horcrux before `emerge -pvuDN @world`, "
                    "for a run on a branch whose overlay is not published yet (on main the published overlay is what the installed system really syncs)")
    ap.add_argument("--init", choices=["openrc", "systemd"], default="", help="init system of the ISO (default: from its file name, <p>-<edition>-<init>-...)")
    ap.add_argument("--late-network", type=int, default=0, metavar="SECS", help="(--server) boot #2 with the NIC link DOWN for SECS seconds (QMP set_link), then up: chrony must still step the clock and the web UI must come up")
    ap.add_argument("--hibernate", action="store_true", help="portable profile: LUKS2 hibernation swap, ONE passphrase, hibernate -> power off -> boot -> resume (marker + process survive, pool clean, scrub clean)")
    ap.add_argument("--fake-t2", action="store_true", help="force the T2 path with answer-file t2=yes (this QEMU cannot present PCI id 106b:1801; detection itself is unit-tested with a fake sysfs)")
    ap.add_argument("--expect-t2-refusal", action="store_true", help="(with --fake-t2) the image has no T2 kernel: assert the installer refuses")
    ap.add_argument("--t2", default="no", help="answer file t2 = no|auto|yes (default no: the normal tests ignore a T2 device)")
    ap.add_argument("--rtc-base", default="2026-07-01T12:00:00", help="desktop runs: start EVERY boot with this (months-off) hardware clock; '' disables the clock gates")
    ap.add_argument("--mem", type=int, default=4096)
    ap.add_argument("--cpu", default=os.environ.get("QEMU_TEST_CPU", "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16"))
    ap.add_argument("--disk-gb", type=int, default=24)
    ap.add_argument("--hibernate-mem", type=int, default=int(os.environ.get("QEMU_TEST_HIBERNATE_MEM", 5120)),
                    help="guest RAM (MiB) of the desktop --hibernate run; the cgroup's page-cache room is the cap minus this (env QEMU_TEST_HIBERNATE_MEM)")
    ap.add_argument("--ssh-unlock", action="store_true", help="opt-in remote (ssh) unlock gate: [unlock] ssh = true; unlock over ssh with the right passphrase, wrong key/passphrase refused, horcrux-unlock ssh-disable/ssh-enable cycle, console prompt always works (see the module docstring)")
    ap.add_argument("--keep-disks", action="store_true")
    a = ap.parse_args()
    qt.ARCH = qt.HOST_ARCH
    kvm = os.path.exists("/dev/kvm")
    qt.SLOW = float(os.environ.get("QEMU_SLOW", 0) or 0) or (1.0 if kvm else 3.0)
    if a.desktop:
        # the hibernate flow restores the whole guest RAM from swap while QEMU's disk writes fill the host page cache, all inside ONE job cgroup:
        # with a 6144 MiB guest in the kvm runner's 7 GiB cap the cgroup hit memory.max 35999 times (runs 4082/4083/4126/4127: reclaim thrash, then a
        # scrub that outlived 600 s, ssh banner timeouts, a guest gone seconds after the resume). A smaller guest leaves room for the page cache.
        if a.fs != "xfs-luks":      # the LUKS desktop run keeps the RAM it was given (--mem 3800 = the Surface Pro 1)
            a.mem = max(a.mem, a.hibernate_mem if a.hibernate else 6144)
    a.mem, note = qt.fit_guest_mem(a.mem, qt.cgroup_mem_limit_mb())      # never a guest the container's memory cap would OOM-kill mid-install
    if note:
        print("NOTE " + note, flush=True)
    try:
        ZRun(a).run()
    finally:
        if not a.keep_disks:
            for n in ("target.qcow2", "target2.qcow2", "answers.img", "OVMF_VARS.fd"):
                try:
                    os.unlink(os.path.join(a.out, n))
                except OSError:
                    pass


if __name__ == "__main__":
    main()
