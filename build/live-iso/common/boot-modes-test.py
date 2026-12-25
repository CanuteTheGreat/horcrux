#!/usr/bin/env python3
"""QEMU tests for the boot menu modes and the rescue / forensic / live / persistence modes of a live ISO.

  boot-modes-test.py --iso X.iso --project horcrux --mode uefi|bios --out DIR [--only menu,modes,forensic,rescue,live,persist,shots]

Every test runs in UEFI and BIOS (pick with --mode). Tests that need an installed system run the answer-file install
of qemu-test.py once (DIR/install), turn the disk into a raw image and work on throw-away copies, so "the disk hash is
unchanged" is a byte-for-byte statement about the whole disk.

  menu       GRUB menu on the serial port lists every entry; BIOS: the VGA text screen shows the same entries (QMP pmemsave
             of the text buffer); UEFI: VGA screenshot has the highlighted bar. Screenshots for docs/ISO-INSTALL.md.
  modes      boots every entry (serial-console submenu) and checks the mode the session announces
  forensic   forensic rescue: nothing mounted, no swap, disks read-only at the block layer (write attempts fail), a
             read-only mount + chroot cannot write, SHA-256 of the whole disk is identical before and after
  rescue     rescue mode: finds the installed system, restores a config backup, resets the "forgotten" admin password,
             reinstalls the boot loader, runs fsck; then the installed system boots and the web UI accepts ONLY the new password
  live       try it live: web UI up with the random session password, disks untouched (hash)
  persist    live + persistence on a second disk (encrypted: wrong passphrase refused, right one unlocks; plain too)
  shots      VGA-console screenshots of the rescue / forensic / live screens (docs)
Exit 0 = every step passed; result.json, serial logs and PNGs go to --out.
"""
import argparse
import hashlib
import importlib.util
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("qt", os.path.join(HERE, "qemu-test.py"))
qt = importlib.util.module_from_spec(spec)
sys.modules["qt"] = qt
spec.loader.exec_module(qt)
VM, Kbd, http = qt.VM, qt.Kbd, qt.http

T = qt.T          # timeouts scaled for emulation speed (1 with KVM)
PW2 = qt.PW2
PERSIST_PW = "Persist-Passw0rd!"


class Result:
    def __init__(self, a):
        self.a, self.res = a, {"project": a.project, "mode": a.mode, "steps": {}}

    def step(self, name, ok, info=""):
        self.res["steps"][name] = {"ok": bool(ok), "info": info}
        print(f"[{'PASS' if ok else 'FAIL'}] {name} {info}", flush=True)
        json.dump(self.res, open(f"{self.a.out}/result.json", "w"), indent=1)
        if not ok:
            sys.exit(1)


class Tests:
    def __init__(self, a):
        self.a = a
        self.R = Result(a)
        self.step = self.R.step
        self.P = qt.PROJECTS[a.project]
        self.title = a.project.capitalize()
        os.makedirs(a.out, exist_ok=True)
        self.nvars = f"{a.out}/OVMF_VARS.fd"
        self.ns = argparse.Namespace(project=a.project, mode=a.mode, media=a.media, flow="tui", fs="ext4", fs_default=False, install_only=False, zfs_raid="single", static_ip="", lan_ip="10.77.0.1",
                                     mem=3072, ssh_password_opt_in=False, console_open=False, out=a.out, disk_gb=12, arch=a.arch,
                                     cpu=a.cpu, restarts=0, tpm="none", tpm_negative=False)
        self.serial = qt.ARCHS[a.arch]["serial"]

    # ---------------------------------------------------------------- plumbing
    def fresh_vars(self):
        if self.a.mode == "uefi":
            shutil.copy(qt.find_ovmf()[1], self.nvars)

    def args(self, iso, disks=(), extra_disks=()):
        r = qt.Runner(self.ns)
        r.disk = disks[0] if disks else "/dev/null"
        r.disk2, r.answers = "/dev/null", "/dev/null"
        args = r.qemu_args(iso, bool(disks), self.nvars)
        # the installed-disk drive of qemu-test is qcow2; ours are raw images (byte-exact hashes)
        out, skip = [], False
        for i, x in enumerate(args):
            if x == "-drive" and "if=virtio" in args[i + 1]:
                skip = True
                continue
            if skip:
                skip = False
                continue
            out.append(x)
        for d in list(disks) + list(extra_disks):
            out += ["-drive", f"file={d},if=virtio,format={'qcow2' if d.endswith('.qcow2') else 'raw'}"]
        return out

    def boot(self, name, iso=True, disks=(), extra_disks=()):
        self.fresh_vars()
        for attempt in range(3):                      # QEMU occasionally fails to start while another VM is shutting down
            try:
                vm = VM(name, self.args(self.a.iso if iso else None, disks, extra_disks), self.a.out)
                time.sleep(3)
                if vm.p.poll() is None:
                    return vm                          # still running after 3 s: QEMU started (a forwarded port may still be held by the last VM)
                vm.log.close()
            except SystemExit:
                pass
            time.sleep(8)
        raise SystemExit("QEMU would not start")

    def menu_ready(self, vm):
        # "Serial console (" is the LAST menu line. With an install on a local disk GRUB lists "Boot the INSTALLED system" first (09cee3c0),
        # and on BIOS the 80x24 serial viewport then no longer shows the last line (measured with a grub.cfg of that shape: 12 lines drawn,
        # no "Serial console"): every scenario with a disk waited the full 150 s, GRUB's 6 s countdown booted the installed system and the
        # hotkeys were typed into its login prompt (nightly 14922 / run 15133 forensic-banner, BIOS only). The first entry is always drawn.
        ok = vm.expect_raw(r"Serial console \(" + self.serial + r"|- Graphical install", T(150))
        time.sleep(1.5)
        return ok

    def pick(self, vm, key, serial_submenu=True):
        """GRUB hotkeys: s = serial-console submenu (kernel console on the UART), then the entry's digit.
        GRUB's 6 s countdown leaves little room, and a key that arrives while the menu is still being drawn can be lost:
        repeat until GRUB prints 'Booting `<entry>`'."""
        for attempt in range(4):
            if serial_submenu:
                vm.send("s")
                time.sleep(0.8)
            vm.send(key)
            want = {"1": "Graphical install", "2": "Install \\(text mode", "3": "Advanced", "4": "Automated", "5": "Rescue mode", "6": "Rescue \\(forensic",
                    "7": "Try it live \\(no", "8": "Try it live with", "9": "Safe graphics", "0": "Memory test"}[key]
            if vm.expect_raw(r"Booting `\w+ - " + want, 4.0, consume=False):
                return True
        return False

    def shell(self, vm, timeout=240):
        timeout = T(timeout)
        """wait for a root shell on the serial line (autologin / after the menu)"""
        end = time.time() + timeout
        while time.time() < end:
            vm.send("\recho SHELL-READY-$((20+22))\r")
            if vm.expect_raw(r"SHELL-READY-42", 6):
                return True
        return False

    def run(self, vm, cmd, timeout=90):
        timeout = T(timeout)
        tag = secrets.token_hex(3)
        vm.send(f"{cmd}; echo RC-{tag}-$?\r")
        m = vm.expect_raw(rf"RC-{tag}-(\d+)\r?\n", timeout, consume=False)
        if not m:
            return 255, "(timeout) " + vm.raw[-300:].decode(errors="replace")
        out = vm.raw[:m.start()].decode(errors="replace")
        with vm.lock:
            vm.raw = vm.raw[m.end():]
        return int(m.group(1)), out

    def finish(self, vm, poweroff=True):
        if poweroff and vm.alive():
            vm.send("\rpoweroff\r")
            end = time.time() + 90
            while vm.alive() and time.time() < end:
                time.sleep(1)
        if vm.alive():
            vm.p.kill()
        try:
            vm.p.wait(timeout=20)                     # reaped and its forwarded ports released before the next VM starts
        except Exception:  # noqa
            pass
        time.sleep(1)

    def sha(self, path):
        h = hashlib.sha256()
        with open(path, "rb") as f:
            while True:
                b = f.read(8 << 20)
                if not b:
                    break
                h.update(b)
        return h.hexdigest()

    # ---------------------------------------------------------------- installed disk
    def install_base(self):
        base = f"{self.a.out}/base.qcow2"
        if os.path.exists(base):
            return base
        a = self.a
        d = f"{a.out}/install"
        cmd = [sys.executable, "-u", os.path.join(HERE, "qemu-test.py"), "--iso", a.iso, "--project", a.project, "--init", a.init, "--mode", a.mode, "--media", a.media,
               "--flow", "auto", "--fs", "ext4", "--disk-gb", "12", "--keep-disks", "--arch", a.arch, "--out", d]
        t = time.time()
        # ONE retry of the base install: the install log of a failed first attempt is kept (install.log.1) and its tail is carried into the step
        # line, so a repeat failure still names its cause; a deterministic regression fails both attempts and the step stays red. (Patronus
        # aarch64 daily run 2553: a bare 'answer-file install (149s)' right after the mode-livepersist VM, the same ISO having installed fine
        # in the earlier scenarios of the same run.)
        tail = ""
        for attempt in (1, 2):
            if attempt == 2:
                shutil.rmtree(d, ignore_errors=True)
                time.sleep(20)                            # let the previous QEMU's forwarded ports and TCG threads go
            r = subprocess.run(cmd, capture_output=True, text=True)
            open(f"{a.out}/install.log" + ("" if attempt == 2 else ".1"), "w").write(r.stdout + r.stderr)
            if r.returncode == 0:
                break
            tail += " | attempt %d rc=%d, last install output: %s" % (attempt, r.returncode, " / ".join((r.stdout + r.stderr).strip().splitlines()[-12:])[-1500:])
        if r.returncode == 0:
            tail = " (first attempt failed:" + tail + ")" if tail else ""
        self.step("install-base-system", r.returncode == 0, f"answer-file install ({int(time.time()-t)}s){tail}")
        os.rename(f"{d}/target.qcow2", base)
        return base

    def disk_copy(self, name, raw=False):
        """raw=True: a full sparse copy (byte-exact SHA-256); otherwise a copy-on-write overlay of the base image (cheap)"""
        base = self.install_base()
        if raw:
            dst = f"{self.a.out}/{name}.raw"
            subprocess.check_call(["qemu-img", "convert", "-O", "raw", base, dst])
        else:
            dst = f"{self.a.out}/{name}.qcow2"
            subprocess.check_call(["qemu-img", "create", "-q", "-f", "qcow2", "-b", base, "-F", "qcow2", dst])
        return dst

    def untouched(self, overlay):
        """True when the guest wrote NOTHING to an overlay disk: no allocated cluster and identical virtual content"""
        m = json.loads(subprocess.check_output(["qemu-img", "map", "--output=json", overlay]))
        written = sum(e["length"] for e in m if e.get("data") and not e.get("zero") and e.get("depth", 0) == 0)
        r = subprocess.run(["qemu-img", "compare", "-f", "qcow2", "-F", "qcow2", overlay, f"{self.a.out}/base.qcow2"], capture_output=True, text=True)
        return written == 0 and r.returncode == 0, written

    # ---------------------------------------------------------------- tests
    def t_menu(self):
        vm = self.boot("menu")
        try:
            want = ["Graphical install", "Install (text mode)", "Advanced (expert) install", "Automated install", "Rescue mode",
                    "Rescue (forensic, no-touch", "Try it live (no install", "Try it live with persistence", "Safe graphics (nomodeset)", "Serial console"]
            if self.a.project and not self.a.no_memtest:
                want.append("Memory test")
            norm = lambda s: re.sub(r"[^a-z0-9]", "", s.lower())
            # The serial screen is captured by the reader thread the moment every entry is on it (VM.snap_when), not polled afterwards: under TCG
            # (aarch64 EDK2: slow redraws, serial output arriving in bursts) GRUB's 6 s countdown can expire before a polling read, and the harness
            # then saw 'Booting `...`' / a blank screen with all entries 'missing' (Live ISO run 1124, and again 16180 after a polled snapshot).
            # The assertion is unchanged; if the menu never completed on the screen, the last screen is read so a really missing entry still fails.
            vm.snap_when(lambda t: all(norm(w) in norm(t) for w in want), " ")
            self.step("grub-menu-reached", self.menu_ready(vm))
            end = time.time() + T(5)
            while vm.snap_text is None and time.time() < end:
                time.sleep(0.1)
            vm.send(" ")                                   # any key cancels GRUB's countdown (already sent by the capture hook; repeat is harmless): the VGA checks below must not race the default entry booting
            scr = vm.snap_text if vm.snap_text is not None else vm.screen()
            vm.shot("grub-menu")
            missing = [w for w in want if norm(w) not in norm(scr)]
            self.step("serial-menu-lists-every-entry", not missing, f"missing: {missing}; screen was: {' / '.join(l.strip() for l in scr.splitlines() if l.strip())[:700]!r}" if missing else f"{len(want)} entries on the serial console")
            self.step("menu-is-branded", self.title in scr, f"'{self.title} - ...' entries")
            self.step("graphical-install-is-first-and-default", re.search(r"Graphical install", scr) is not None and scr.find("Graphical install") < scr.find("Install (text mode)"))
            ppm = vm.grab() or b""
            m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", ppm)
            px = ppm[m.end():] if m else b""
            teal = sum(1 for i in range(0, len(px) - 2, 3) if px[i] < 60 and px[i + 1] > 120 and px[i + 2] > 120)
            lit = sum(1 for i in range(0, len(px) - 2, 3 * 7) if px[i] + px[i + 1] + px[i + 2] > 60)
            text = ""
            if self.a.mode == "bios":
                dump = f"{self.a.out}/vgatext.bin"
                vm.qmp("pmemsave", val=0xB8000, size=4000, filename=os.path.abspath(dump))
                time.sleep(1)
                raw = open(dump, "rb").read()
                text = "".join(chr(c) if 32 <= c < 127 else " " for c in raw[0::2])
            if len(norm(text)) > 200:                      # BIOS text mode: the VGA buffer holds the same entries as the serial menu
                missing = [w for w in want if norm(w) not in norm(text)]
                self.step("vga-text-screen-shows-the-same-entries", not missing, f"missing on VGA: {missing}" if missing else "VGA text buffer == serial menu entries")
            else:                                          # gfxterm with the product splash: the text is drawn as pixels
                self.step("vga-menu-drawn-with-splash", teal > 3000 or lit > 20000, f"graphical menu on the screen ({teal} highlight px, {lit} lit samples); the serial mirror lists the same entries")
        finally:
            self.finish(vm, False)

    MODES = [("1", "gui", None, "Graphical install -> GTK installer running in the cage kiosk on tty1 (the UART gets a root shell)"),
             ("2", "text", r"boot mode: text[\s\S]*(Language, keyboard|installer)", "Install (text mode)"),
             ("3", "expert", r"boot mode: expert", "Advanced (expert) install"),
             ("9", "safe", r"boot mode: text", "Safe graphics (nomodeset) -> text installer"),
             ("5", "rescue", r"RESCUE MODE", "Rescue mode"),
             ("6", "forensic", r"FORENSIC RESCUE \(no-touch\)", "Forensic rescue"),
             ("7", "live", r"LIVE-SESSION-READY", "Try it live"),
             ("8", "livepersist", r"No persistence partition", "Try it live with persistence (asks to create one)")]

    def t_modes(self):
        for key, name, pat, what in self.MODES:
            vm = self.boot(f"mode-{name}")
            try:
                if not self.menu_ready(vm):
                    self.step(f"mode-{name}", False, "no menu" + qt.serial_tail(vm))
                picked = self.pick(vm, key)
                # a red mode said nothing about WHERE it stopped (run 38459: mode-forensic uefi, mode-gui bios, no output): name it
                why = lambda: ("" if picked else " | GRUB never printed 'Booting' for the entry") + qt.serial_tail(vm)
                if pat is None:                                 # graphical install: the UART is a root shell, the GUI runs on tty1
                    ok = self.shell(vm)
                    end = time.time() + T(180)
                    out = ""
                    while ok and time.time() < end:
                        rc, out = self.run(vm, "echo MODE=$(cat /run/live-installer/mode) $(pgrep -f 'cage -s -- /usr/bin/live-installer' | head -1 | sed 's/^/CAGE=/')")
                        if re.search(r"CAGE=\d+", out):
                            break
                        time.sleep(3)
                    gui_ok = bool(ok and re.search(r"MODE=gui\b", out) and re.search(r"CAGE=\d+", out))
                    flat = re.sub(r"\s+", " ", out)[-120:]
                    self.step(f"mode-{name}", gui_ok, what + ("" if gui_ok else f" | shell={ok} {flat}" + why()))
                    if ok:
                        rc, osr = self.run(vm, "grep ^PRETTY_NAME= /etc/os-release")
                        self.step(f"live-os-release-says-live-{name}", bool(re.search(r"PRETTY_NAME=.*Live", osr)), osr.strip()[:100])
                        # the live session keeps its own login text (RAM), and not the installed host's authorized-use banner
                        rc, lm = self.run(vm, "cat /etc/motd; echo ---; ls /etc/issue.d /etc/ssh/sshd_config.d 2>&1")
                        self.step(f"live-keeps-its-own-motd-{name}", "live-installer" in lm and "20-horcrux-banner" not in lm and "50-horcrux-authorized" not in lm, re.sub(r"\s+", " ", lm)[:100])
                else:
                    ok = vm.expect_raw(pat, T(300))
                    self.step(f"mode-{name}", ok, what + ("" if ok else why()))
            finally:
                self.finish(vm, False)
        if not self.a.no_memtest:
            vm = self.boot("mode-memtest")
            try:
                self.menu_ready(vm)
                vm.send("0")                                   # memtest86+ (BIOS: serial console parameter given)
                if self.a.mode == "bios":
                    ok = vm.expect_raw(r"(?i)memtest86\+", T(120))
                    self.step("mode-memtest", ok, "memtest86+ banner on the serial console")
                else:
                    time.sleep(25)
                    ppm = vm.grab() or b""
                    m = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", ppm)
                    blue = 0
                    if m:
                        px = ppm[m.end():]
                        blue = sum(1 for i in range(0, len(px) - 2, 3 * 997) if px[i + 2] > 120 and px[i] < 60)
                    vm.shot("memtest")
                    self.step("mode-memtest", blue > 20 and vm.cyan_pixels(ppm) < 50, f"memtest86+ screen (blue samples {blue}) replaced the GRUB menu")
            finally:
                self.finish(vm, False)

    def t_forensic(self):
        disk = self.disk_copy("forensic-disk", raw=True)
        before = self.sha(disk)
        self.step("disk-hash-before", True, before[:16])
        # A loaded host can lose the GRUB hotkeys or stall the boot (nightly 14922 bios: banner not seen in 300 s although mode-forensic
        # passed minutes earlier in the same run): boot the entry once more before calling the banner missing. The assertion is unchanged;
        # a deterministic regression fails both attempts, and the step detail carries the serial tail.
        vm = None
        banner = False
        tail = ""
        for attempt in (1, 2):
            vm = self.boot("forensic", disks=[disk])
            self.menu_ready(vm)
            picked = self.pick(vm, "6")
            banner = bool(vm.expect_raw(r"FORENSIC RESCUE \(no-touch\)", T(300)))
            if banner:
                break
            tail += f" | attempt {attempt}: GRUB 'Booting' seen={picked}, serial tail: {vm.raw[-300:]!r}"
            print(f"[WARN] forensic-banner not seen (attempt {attempt}/2){tail[-400:]}", flush=True)
            if attempt == 1:
                self.finish(vm, False)
                time.sleep(10)
        try:
            self.step("forensic-banner", banner, "all disks read-only message" + ("" if banner else tail))
            self.step("forensic-menu", vm.expect_raw(r"Enter an option", T(60)))
            # 0 -> the live shell: inspect the state the session start left behind
            # the menu can swallow the first keystroke on a loaded host (BIOS runs 10240/10335): re-send "0" if no shell answers
            ok_shell = False
            for _try in range(3):
                vm.send("0\r")
                ok_shell = self.shell(vm, 100)
                if ok_shell:
                    break
            self.step("live-shell", ok_shell)
            rc, o = self.run(vm, "echo \"M=$(grep -E '^/dev/(vd|sd|nvme)' /proc/mounts | grep -v iso9660 | wc -l) S=$(tail -n +2 /proc/swaps | grep -vc ^/dev/zram) RO=$(blockdev --getro /dev/vda /dev/vda1 /dev/vda4 | tr -d '\\n')\"")
            mm = re.search(r"M=(\d+) S=(\d+) RO=(\d+)", o)
            nums = list(mm.groups()[:2]) if mm else []
            ro = mm and mm.group(3) == "111"
            detail = ""
            if not nums or nums[0] != "0":
                detail = re.sub(r"\s+", " ", self.run(vm, "grep -E '^/dev/(vd|sd|nvme)' /proc/mounts")[1])[:200]
            self.step("nothing-auto-mounted", nums and nums[0] == "0", f"disk mounts at session start: {nums[0] if nums else '?'} {detail}")
            self.step("swap-never-enabled", len(nums) > 1 and nums[1] == "0", "/proc/swaps lists no disk swap (zram is RAM-only and allowed)")
            self.step("block-layer-read-only", bool(ro), "blockdev --getro: 1 1 1 for the whole disk and its partitions")
            rc, o = self.run(vm, "dd if=/dev/zero of=/dev/vda4 bs=512 count=8 conv=notrunc 2>&1; echo DD-DONE; mount -o rw /dev/vda4 /mnt 2>&1; echo MOUNT-RC=$?; touch /mnt/x 2>&1; echo TOUCH-RC=$?; echo \"MNT=$(grep ' /mnt ' /proc/mounts)\"")
            # the guarantee is that nothing can be written: the device refuses the raw write, and the file system is either
            # not mounted at all (a dirty journal cannot be replayed on a read-only device, so the mount is refused) or is
            # mounted read-only and the touch fails. A read-write mount, or a touch that works, is the only failure.
            # the serial console echoes the typed command ("MNT=$(grep ...)"), so match only the real result lines
            tm = re.search(r"^TOUCH-RC=(\d+)", o, re.M)
            mnt = re.search(r"^MNT=(?!\$\()(.*)", o, re.M)
            mounted_rw = bool(mnt and re.search(r"[ ,]rw[ ,]", mnt.group(1) + " "))
            dd_refused = "Operation not permitted" in o or "Permission denied" in o
            touch_failed = bool(tm and tm.group(1) != "0")  # only meaningful when /mnt is the device (else it is the live tmpfs)
            mounted = bool(mnt and mnt.group(1).strip())
            self.step("write-attempts-fail", dd_refused and not mounted_rw and (touch_failed or not mounted),
                      "dd to the device refused; the file system is not mounted read-write (refused, or read-only with touch failing): " + re.sub(r"\s+", " ", o)[-300:])
            self.run(vm, "umount /mnt 2>/dev/null")
            vm.send("live-rescue forensic\r")
            vm.expect_raw(r"Enter an option", T(60))
            vm.send("2\r")
            m = vm.expect_raw(r"(\d+)\) (/dev/vda4)\s+ext4", T(30), consume=False)
            num = m.group(1).decode() if m else "1"
            vm.expect_raw(r"Mount which one read-only", 20)
            vm.send(num + "\r")
            self.step("readonly-mount", vm.expect_raw(r"Mounted READ-ONLY at (/mnt/rescue/\S+)", T(60)), "only on request")
            vm.expect_raw(r"Enter an option", 20)
            vm.send("3\r")
            vm.expect_raw(r"read-only chroot|Shell inside", T(30))
            time.sleep(1)
            rc, o = self.run(vm, "touch /should-fail 2>&1; ls /etc/os-release")
            self.step("read-only-root-in-chroot", "Read-only file system" in o and "/etc/os-release" in o, "touch in the chroot: Read-only file system")
            vm.send("exit\r")
            vm.expect_raw(r"Enter an option", T(30))
            vm.send("5\r")
            vm.expect_raw(r"Device to hash", 20)
            vm.send("/dev/vda4\r")
            h = vm.expect_raw(r"SHA256 /dev/vda4 ([0-9a-f]{64})", T(600))
            self.step("device-sha256", bool(h), "chain-of-custody hash of /dev/vda4 printed")
            vm.expect_raw(r"Enter an option", 20)
            vm.send("0\r")
            self.shell(vm)
            rc, o = self.run(vm, "cat /proc/mounts | grep -c 'vda' ; true")
            vm.send("\x03")
        finally:
            self.finish(vm)
        after = self.sha(disk)
        self.step("disk-hash-unchanged", after == before, f"{before[:16]} == {after[:16]}" if after == before else f"CHANGED {before[:16]} -> {after[:16]}")
        os.unlink(disk)

    def web_code(self, pw, wait=None, port=None, user=None, req_timeout=None):
        # the default wait is scaled for emulation (aarch64 TCG is ~3x slower; an unscaled 240 s gave `login -> 0` in the live session, run 2598/2874)
        end = time.time() + (T(240) if wait is None else wait)
        port = port or qt.FWD_WEB
        while True:
            sc, code, resp = http(port, "/api/auth/login", "POST", {"username": user or self.P.get("web_user", "admin"), "password": pw}, timeout=req_timeout or T(10))
            if code in (200, 401, 403) or time.time() >= end:
                return code
            time.sleep(5)

    def t_rescue(self):
        disk = self.disk_copy("rescue-disk")
        vm = self.boot("rescue", disks=[disk])
        try:
            self.menu_ready(vm)
            self.pick(vm, "5")
            self.step("rescue-banner", vm.expect_raw(r"RESCUE MODE", T(300)))
            m = vm.expect_raw(r"Installed systems found:\s*\r?\n\s*1\) ([^\r\n]*)\r?\n", T(120))
            self.step("finds-the-installed-system", bool(m) and b"/dev/vda4" in m.group(0), (m.group(1).decode()[:100] if m else "none"))
            self.step("mounted-for-work", vm.expect_raw(r"Mounted .* at /mnt/rescue/\S+", T(60)))
            vm.expect_raw(r"Enter an option", T(30))
            # --- backup + restore: make a config backup inside the chroot, change the config, restore the backup
            vm.send("1\r")
            vm.expect_raw(r"Shell inside the installed system", T(30))
            time.sleep(1)
            cfgdir = "/etc/" + self.a.project
            bcmd = (f"echo ORIGINAL > {cfgdir}/rescue-test.conf && python3 -c 'import sys; sys.path.insert(0,\"/usr/lib/live-installer\"); "
                    f"from liveinst import system as S, consolemenu as C; print(\"BACKUP\", C.Console(S.load_profile()).make_backup(\"rescuetest\"))' && "
                    f"echo CHANGED > {cfgdir}/rescue-test.conf")
            for attempt in (1, 2, 3):                   # the first command typed into a freshly started chroot shell is sometimes lost on a loaded host
                rc, o = self.run(vm, bcmd, 120 if attempt == 1 else 60)
                if "BACKUP /var/backups" in o:
                    break
                time.sleep(3)
                if "Enter an option" in o:              # the menu came back (the '1' was lost or the chroot shell exited): enter the chroot again
                    vm.send("\r")
                    vm.expect_raw(r"Enter an option", T(20))
                    vm.send("1\r")
                    vm.expect_raw(r"Shell inside the installed system", T(30))
                    time.sleep(1)
            self.step("backup-made-in-chroot", "BACKUP /var/backups" in o,
                      "config backup written inside the installed system by its own console-menu code" if "BACKUP /var/backups" in o
                      else f"rc={rc} attempt={attempt} output tail: {o[-600:]!r}")
            vm.send("exit\r")
            vm.expect_raw(r"Enter an option", T(30))
            vm.send("3\r")
            m = vm.expect_raw(r"(\d+)\) (\S*rescuetest\S*\.tar\.gz)", T(30), consume=False)
            self.step("restore-lists-the-backup", bool(m))
            vm.expect_raw(r"Backup to restore", 20)
            vm.send((m.group(1).decode() if m else "1") + "\r")
            vm.expect_raw(r"Type RESTORE", 20)
            vm.send("RESTORE\r")
            self.step("config-restored", vm.expect_raw(r"RESTORE-DONE", T(60)))
            vm.expect_raw(r"Enter an option", 20)
            vm.send("1\r")
            vm.expect_raw(r"Shell inside", T(30))
            time.sleep(1)
            rc, o = self.run(vm, f"cat {cfgdir}/rescue-test.conf")
            self.step("restore-brought-back-the-saved-file", "ORIGINAL" in o and "CHANGED" not in o, "the file changed after the backup has its backed-up content again")
            vm.send("exit\r")
            vm.expect_raw(r"Enter an option", T(30))
            # --- the forgotten admin password
            vm.send("2\r")
            vm.expect_raw(r"New admin password", 20)
            vm.send(PW2 + "\r")
            vm.expect_raw(r"Confirm", 20)
            vm.send(PW2 + "\r")
            vm.expect_raw(r"same password for the root", 20)
            vm.send("y\r")
            self.step("admin-password-reset", vm.expect_raw(r"PASSWORD-RESET-DONE", T(90)), "argon2id hash written into the product DB")
            vm.expect_raw(r"Enter an option", 20)
            # --- boot loader
            vm.send("4\r")
            self.step("bootloader-plan", vm.expect_raw(r"Firmware: (UEFI|BIOS)", T(30)))
            if self.a.mode == "bios":
                vm.expect_raw(r"Install GRUB to disk", 20)
                vm.send("\r")
            vm.expect_raw(r"Reinstall the boot loader", 20)
            vm.send("y\r")
            self.step("bootloader-reinstalled", vm.expect_raw(r"BOOTLOADER-DONE", T(240)), "grub-install + grub-mkconfig in the chroot")
            vm.expect_raw(r"Enter an option", 20)
            # --- fsck
            vm.send("5\r")
            self.step("fsck-ran", vm.expect_raw(r"FSCK-DONE", T(300)), "e2fsck on the unmounted root")
            vm.expect_raw(r"Mount the system again", 20)
            vm.send("n\r")
            vm.expect_raw(r"Enter an option", 20)
            vm.send("0\r")
            self.step("menu-exit-unmounts", vm.expect_raw(r"everything is unmounted", T(60)))
        finally:
            self.finish(vm)
        # ---- boot the repaired system from its own disk and log in to the web UI
        self.fresh_vars()
        vm = VM("rescue-installed", self.args(None, [disk]), self.a.out)
        try:
            self.step("installed-system-boots-after-rescue", vm.expect_raw(r"login:", T(420)), "bootloader works (menu)" if True else "")
            self.step("web-login-with-the-new-password", self.web_code(PW2) == 200, "POST /api/auth/login -> 200")
            # a refused login answers only after PAM (yescrypt, pam_faildelay) plus the web fail floor (4 s): on a loaded guest that outran the
            # 10 s per-request default, every attempt read as code 0 (server-openrc-aarch64, nightly 60510 reuse). Scale the wait, keep the assertion, say the code.
            wp = self.web_code("not-the-password", T(120), req_timeout=T(40))
            self.step("web-login-with-a-wrong-password-refused", wp in (401, 403), f"POST /api/auth/login with a wrong password -> {wp or 'no answer'}")
            vm.send("root\r")
            if vm.expect_raw("Password", 20):
                vm.send(PW2 + "\r")
                self.step("root-console-login-with-the-new-password", bool(vm.expect_raw(r"(Enter an option|# |\$ )", T(40))))
        finally:
            self.finish(vm, False)
        os.unlink(disk)

    def live_web_diag(self, vm):
        """No HTTP answer from the live session: print the guest's own view (product start log, services, listeners, addresses, boot-time
        log tail) so a flake is root-causable from the CI log instead of `login -> 0`."""
        if not self.shell(vm, 60):
            print("[DIAG] live-web: no root shell on the serial line", flush=True)
            return
        for label, cmd in (
            ("live-product.log", "tail -n 40 /var/log/live-product.log 2>&1"),
            ("services", "(rc-status -a 2>/dev/null || systemctl list-units --failed --no-pager 2>/dev/null) | tail -n 40"),
            ("listeners", "ss -ltnp 2>&1 | head -n 20"),
            ("addresses", "ip -4 -o addr; ip route; cat /run/live-installer/live-info 2>/dev/null | sed 's/\"password\": \"[^\"]*\"/password: <hidden>/'"),
            ("web log", "tail -n 40 /var/log/patronus/*.log /var/log/horcrux/*.log 2>&1 | tail -n 60"),
            ("dmesg", "dmesg | tail -n 15"),
        ):
            rc, o = self.run(vm, cmd, 60)
            print(f"[DIAG] live-web {label} (rc={rc}):\n" + "\n".join(o.replace("\r", "").splitlines()[-60:]), flush=True)

    def t_live(self):
        disk = self.disk_copy("live-disk")
        vm = self.boot("live", disks=[disk])
        try:
            self.menu_ready(vm)
            self.pick(vm, "7")
            self.step("live-session-ready", vm.expect_raw(r"LIVE-SESSION-READY", T(360), consume=False))
            raw = vm.raw.decode(errors="replace")
            pw = re.search(r"Admin password : (\S+)", raw)
            self.step("random-session-password-shown", bool(pw) and len(pw.group(1)) >= 12, "per-session password on the console, none baked in")
            # the login name the banner shows: PAM products (web_auth = pam) have no 'admin' and the installer's user does not exist in a live
            # session, the live session creates its own system account (live-admin); run 2026-11-13 logged in as pxadmin and got 401
            lu = re.search(r"Admin login\s*:\s*(\S+)", raw)
            user = lu.group(1) if lu else self.P.get("web_user", "admin")
            # Patronus: the live system has no static LAN address, its WAN-side (DHCP) port is the one QEMU forwards
            lp = qt.FWD_WAN if self.a.project == "patronus" else qt.FWD_WEB
            code = self.web_code(pw.group(1) if pw else "x", port=lp, user=user)
            if code not in (200, 401, 403):
                self.live_web_diag(vm)          # nothing answered: say why in the CI log (four unexplained `login -> 0` flakes before this)
            self.step("web-ui-up-in-live-session", code == 200, f"full product served from RAM: login {user} -> {code}")
            self.step("default-passwords-refused", self.web_code(self.P["old_pw"], T(60), port=lp, user=user) in (401, 403), f"the product's old default is not accepted for {user}")
            self.step("live-sshd-off", not qt.ssh_banner(qt.FWD_SSH).startswith("SSH-"), "no sshd in the live session")
            self.step("live-shell", self.shell(vm))
            rc, o = self.run(vm, "echo \"V=$(grep -c vda /proc/mounts) W=$(tail -n +2 /proc/swaps | grep -vc \"^/dev/zram\")\"")
            mm = re.search(r"V=(\d+) W=(\d+)", o)
            self.step("live-disks-not-mounted-no-swap", bool(mm) and mm.groups() == ("0", "0"), f"disk mounts {mm.group(1) if mm else '?'}, non-zram swap devices {mm.group(2) if mm else '?'} (zram is RAM-only: the product starts it on servers, see api/node_memory.rs)")
        finally:
            self.finish(vm)
        ok, written = self.untouched(disk)
        self.step("live-disk-unchanged", ok, f"{written} bytes written to the disk; virtual content identical to the installed image")
        os.unlink(disk)

    def t_persist(self):
        modes = [True] + ([False] if self.a.mode == "bios" else [])
        for enc in modes:
            tag = "enc" if enc else "plain"
            pdisk = f"{self.a.out}/persist-{tag}.raw"
            for attempt in (1, 2):
                subprocess.check_call(["qemu-img", "create", "-q", "-f", "raw", pdisk, "512M"])
                marker = secrets.token_hex(6)
                vm = self.boot(f"persist-{tag}-1", extra_disks=[pdisk])
                try:
                    self.menu_ready(vm)
                    self.pick(vm, "8")
                    offered = vm.expect_raw(r"Create one now", T(300))
                    if attempt == 1 and not offered:
                        print(f"[WARN] persist-{tag}: no 'Create one now' prompt (attempt 1/2); serial tail: {vm.raw[-300:]!r}", flush=True)
                        continue
                    self.step(f"persist-{tag}-offers-to-create", offered)
                    # pick() re-sends "s"+<digit> when GRUB's 'Booting' line is late (slow/loaded host); once the entry has booted those
                    # stray keys sit in the UART line buffer and the prompt reads "s8y" instead of "y" -> treated as N -> root shell,
                    # PERSISTENCE-CREATED never printed (Patronus x86 BIOS runs 866/12017, reproduced on a CI build host with the 11-04 ISO).
                    # ^U (VKILL) clears whatever the tty line discipline has buffered; the assertions are unchanged.
                    vm.send("\x15")
                    time.sleep(0.5)
                    vm.send("y\r")
                    vm.expect_raw(r"Encrypt it", 20)
                    vm.send(("y" if enc else "n") + "\r")
                    vm.expect_raw(r"Device \(empty", 20)
                    vm.send("/dev/vda\r")
                    if enc:
                        vm.expect_raw(r"New passphrase", T(60))
                        vm.send(PERSIST_PW + "\r")
                        vm.expect_raw(r"Repeat", 20)
                        vm.send(PERSIST_PW + "\r")
                    created = vm.expect_raw(r"PERSISTENCE-CREATED", T(240))
                    if attempt == 1 and not created:
                        # a lost keystroke / slow cryptsetup on a loaded runner: redo the whole flow once on a fresh disk; the assertion is unchanged
                        print(f"[WARN] persist-{tag}: PERSISTENCE-CREATED not seen (attempt 1/2); serial tail: {vm.raw[-600:]!r}", flush=True)
                        continue
                    self.step(f"persist-{tag}-created", created, "LUKS2 + ext4" if enc else "ext4")
                    self.step(f"persist-{tag}-shell", self.shell(vm))
                    rc, o = self.run(vm, f"echo {marker} > /root/keep.txt; echo {marker} > /etc/keep.conf; mkdir -p /var/lib/keepme && echo {marker} > /var/lib/keepme/f; sync; "
                                         f"blkid | grep -c -i 'persist'")
                    self.step(f"persist-{tag}-files-written", rc == 0)
                    break
                finally:
                    self.finish(vm)
            if enc:
                head = open(pdisk, "rb").read(4 << 20)          # the partition starts at 1 MiB: its first sector is the LUKS header
                self.step("persist-enc-disk-is-luks-not-plaintext", b"LUKS\xba\xbe" in head, "LUKS2 header on the partition")
                body = open(pdisk, "rb").read()
                self.step("persist-enc-marker-not-in-plaintext", marker.encode() not in body, "marker string absent from the raw device")
            vm = self.boot(f"persist-{tag}-2", extra_disks=[pdisk])
            try:
                self.menu_ready(vm)
                self.pick(vm, "8")
                if enc:
                    self.step("persist-enc-asks-passphrase", vm.expect_raw(r"Passphrase for the encrypted persistence", T(300)))
                    vm.send("wrong-passphrase\r")
                    self.step("persist-enc-wrong-passphrase-refused", vm.expect_raw(r"Wrong passphrase", T(60)))
                    vm.expect_raw(r"Passphrase for the encrypted persistence", T(30))
                    vm.send(PERSIST_PW + "\r")
                    self.step("persist-enc-unlocked", vm.expect_raw(r"PERSISTENCE-UNLOCKED", T(120)))
                else:
                    self.step("persist-plain-no-prompt", vm.expect_raw(r"LIVE-SESSION-READY", T(360), consume=False))
                self.step(f"persist-{tag}-shell-2", self.shell(vm))
                rc, o = self.run(vm, "cat /root/keep.txt /etc/keep.conf /var/lib/keepme/f | sort -u")
                self.step(f"persist-{tag}-files-survived-reboot", o.count(marker) >= 1 and rc == 0, "/root /etc /var/lib survive")
                rc, o = self.run(vm, "live-persist status")
                self.step(f"persist-{tag}-state-active", "active" in o)
            finally:
                self.finish(vm)
            os.unlink(pdisk)

    def settle(self, vm, minimum=6, timeout=120):
        """wait for the VGA picture to stop changing"""
        t0, prev, same = time.time(), None, 0
        while time.time() - t0 < timeout:
            g = vm.grab()
            if g and prev == g and time.time() - t0 > minimum:
                same += 1
                if same >= 2:
                    return True
            else:
                same = 0
            prev = g
            time.sleep(2)
        return False

    def t_shots(self):
        """VGA screenshots of the text menu and the rescue/forensic/live screens (VGA console, no serial)"""
        disk = self.disk_copy("shots-disk")
        for key, name in (("5", "rescue"), ("6", "forensic"), ("7", "live")):
            vm = self.boot(f"shot-{name}", disks=[disk])
            try:
                time.sleep(9 if self.a.mode == "uefi" else 4)
                kb = Kbd(vm, True)
                kb.text(key, 0.1)
                self.settle(vm, minimum=45 if name != "rescue" else 60, timeout=420)
                vm.shot(f"{name}-vga")
                self.step(f"screenshot-{name}", True, f"{self.a.out}/shot-{name}-{name}-vga.png")
            finally:
                self.finish(vm, False)
        os.unlink(disk)


def main():
    qt.arm_stall_guard()
    ap = argparse.ArgumentParser()
    ap.add_argument("--iso", required=True)
    ap.add_argument("--project", required=True, choices=list(qt.PROJECTS))
    ap.add_argument("--mode", choices=["uefi", "bios"], default="uefi")
    ap.add_argument("--media", choices=["usb", "cdrom"], default="usb")
    ap.add_argument("--arch", choices=list(qt.ARCHS), default=qt.HOST_ARCH)
    ap.add_argument("--init", choices=["openrc", "systemd"], default="openrc", help="init system of the ISO (its installed system runs the same one)")
    ap.add_argument("--slow", type=float, default=0)
    ap.add_argument("--cpu", default=os.environ.get("QEMU_TEST_CPU", "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16"))
    ap.add_argument("--only", default="menu,modes,forensic,rescue,live,persist")
    ap.add_argument("--no-memtest", action="store_true", help="the ISO carries no memtest86+ (not packaged for this arch)")
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    qt.ARCH = a.arch
    kvm = os.path.exists("/dev/kvm") and a.arch == qt.HOST_ARCH
    qt.SLOW = a.slow or float(os.environ.get("QEMU_SLOW", 0) or 0) or (1.0 if kvm else 3.0 if a.arch == qt.HOST_ARCH else 10.0)
    if a.mode == "bios" and not qt.ARCHS[a.arch]["bios"]:
        ap.error(f"{a.arch} has no legacy BIOS: use --mode uefi")
    if a.arch != "x86_64":
        a.no_memtest = True                         # memtest86+ is x86 only
    t = Tests(a)
    for name in a.only.split(","):
        print(f"=== {name} ({a.mode})", flush=True)
        getattr(t, "t_" + name)()
    print("ALL PASS", a.project, a.mode, a.only)


if __name__ == "__main__":
    main()
