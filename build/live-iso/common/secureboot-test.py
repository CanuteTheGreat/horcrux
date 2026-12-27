#!/usr/bin/env python3
"""secureboot-test.py --iso X.iso --out DIR [--arch x86_64|aarch64] [--scenarios nokey,enroll,off]

UEFI Secure Boot gate for a signed live ISO (boot/secureboot-sign.sh), unattended, on the Secure Boot builds of the
firmware (OVMF/AAVMF ".ms": Microsoft keys in KEK/db, Secure Boot enabled). Everything goes over the serial console.

  nokey   Secure Boot ON, nothing enrolled: shim must refuse our GRUB ("Security Violation"), open MokManager, and GRUB
          must NOT run. (A firmware that boots an unknown signature would make the whole chain meaningless.)
  enroll  Secure Boot ON, nothing enrolled, then the user path exactly as documented: MokManager -> Enroll key from disk ->
          the medium -> ENROLL_THIS_KEY_IN_MOKMANAGER.cer -> Continue -> Yes -> Reboot. After the reboot GRUB starts, the
          kernel reports "Secure boot enabled" and the installer comes up. The enrolled key stays in the firmware's NVRAM.
  off     Secure Boot OFF (plain firmware build): the same shim chain still boots (no regression for SB-off machines).

The installed system under Secure Boot is covered by qemu-test.py --secure-boot mok (install + boot of the disk).
Exit 0 = every step passed; evidence (serial logs, result.json) in --out.
"""
import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import time

import bootwait

# Timeout factor for emulation (same rule as qemu-test.py: 1 with KVM, 3 for aarch64 TCG on an aarch64 host, 10 cross TCG). Every fixed wait below is a
# per-screen wait scaled by it; the waits whose length is the BOOT (kernel start, installer up) wait on progress instead (VM.expect_boot).
SLOW = 1.0


def boot_window():
    v = os.environ.get("QEMU_BOOT_STALL_SECS", "").strip()
    return float(v) if v else 200 * SLOW


FW = {
    "x86_64": dict(qemu="qemu-system-x86_64", sb=[("/usr/share/OVMF/OVMF_CODE_4M.secboot.fd", "/usr/share/OVMF/OVMF_VARS_4M.ms.fd"),
                                                  ("/usr/share/OVMF/OVMF_CODE_4M.ms.fd", "/usr/share/OVMF/OVMF_VARS_4M.ms.fd")],
                   plain=[("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd")], serial="ttyS0"),
    "aarch64": dict(qemu="qemu-system-aarch64", sb=[("/usr/share/AAVMF/AAVMF_CODE.ms.fd", "/usr/share/AAVMF/AAVMF_VARS.ms.fd")],
                    plain=[("/usr/share/AAVMF/AAVMF_CODE.no-secboot.fd", "/usr/share/AAVMF/AAVMF_VARS.fd"),
                           ("/usr/share/AAVMF/AAVMF_CODE.fd", "/usr/share/AAVMF/AAVMF_VARS.fd")], serial="ttyAMA0"),
}
KEYS = {"enter": b"\r", "down": b"\x1b[B", "up": b"\x1b[A", "space": b" "}
ANSI = re.compile(rb"\x1b\[[0-9;?]*[a-zA-Z]|\x1b[()][0-9A-Za-z]")
RESULTS = []


def step(name, ok, info=""):
    RESULTS.append({"name": name, "ok": bool(ok), "info": info})
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" ({info})" if info else ""), flush=True)
    return ok


def firmware(arch, sb):
    for code, vars_ in FW[arch]["sb" if sb else "plain"]:
        if os.path.exists(code) and os.path.exists(vars_):
            return code, vars_
    raise SystemExit(f"no {'Secure Boot' if sb else 'plain'} UEFI firmware for {arch} (apt: ovmf / qemu-efi-aarch64)")


SOCK_MAX = 100   # sun_path holds 108 bytes


def sock_path(out, name):
    """serial unix socket beside the logs when the path fits, else in a short per-process dir under /tmp (a deep CI workspace does not fit)"""
    p = os.path.join(out, f"{name}.ser")
    if len(p) <= SOCK_MAX:
        return p
    import atexit
    d = f"/tmp/hxsb-{os.getpid()}"
    if not os.path.isdir(d):
        os.makedirs(d, mode=0o700, exist_ok=True)
        atexit.register(shutil.rmtree, d, True)
    return os.path.join(d, f"{name}.ser")


class VM:
    def __init__(self, a, name, sb, vars_path):
        self.name, self.out = name, a.out
        code, _ = firmware(a.arch, sb)
        self.sock = sock_path(a.out, name)
        kvm = os.path.exists("/dev/kvm") and os.uname().machine == ("x86_64" if a.arch == "x86_64" else "aarch64")
        self.kvm = kvm
        if a.arch == "x86_64":
            mach = ["-machine", "q35,smm=on" + (",accel=kvm" if kvm else ""), "-cpu", "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16",
                    "-global", "driver=cfi.pflash01,property=secure,value=on"]
            cd = ["-drive", f"if=none,id=cd,file={a.iso},format=raw,media=cdrom,readonly=on", "-device", "ide-cd,bus=ide.0,drive=cd,bootindex=0"]
        else:
            # no NIC: the default virtio-net-pci of `virt` needs efi-virtio.rom, which the CI container's qemu lacks
            # ("failed to find romfile efi-virtio.rom", runs 6445/6370); this test only uses the serial console
            mach = ["-machine", "virt" + (",accel=kvm" if kvm else ""), "-cpu", "host" if kvm else "cortex-a72", "-nic", "none"]
            cd = ["-device", "virtio-scsi-pci,id=scsi0", "-drive", f"if=none,id=cd,file={a.iso},format=raw,media=cdrom,readonly=on",
                  "-device", "scsi-cd,bus=scsi0.0,drive=cd,bootindex=0"]
        self.log = open(os.path.join(a.out, f"{name}-serial.log"), "wb")
        cmd = [FW[a.arch]["qemu"], *mach, "-m", "3072", "-smp", "2",
                                   "-drive", f"if=pflash,format=raw,unit=0,readonly=on,file={code}",
                                   "-drive", f"if=pflash,format=raw,unit=1,file={vars_path}", *cd,
                                   "-display", "none", "-monitor", "none", "-device", "virtio-rng-pci",
                                   "-chardev", f"socket,id=s0,path={self.sock},server=on,wait=off", "-serial", "chardev:s0"]
        # QEMU can be slow to listen (or die at start under a loaded TCG runner): connect with retries while it is alive, retry the
        # whole start up to 3 times, and say what QEMU printed (the old single connect() gave a bare ConnectionRefusedError, run 6349/6370)
        err = ""
        self.s = None
        for attempt in range(3):
            if os.path.exists(self.sock):
                os.unlink(self.sock)
            errf = os.path.join(a.out, f"{name}-qemu.err")
            self.p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=open(errf, "wb"))
            for _ in range(300):
                try:
                    c = socket.socket(socket.AF_UNIX)
                    c.connect(self.sock)
                    self.s = c
                    break
                except OSError:
                    if self.p.poll() is not None:
                        break
                    time.sleep(0.1)
            if self.s is not None:
                break
            rc = self.p.poll()
            try:
                err = open(errf, "rb").read()[-600:].decode("utf-8", "replace").strip()
            except OSError:
                err = ""
            print(f"[WARN] {name}: no QEMU serial socket (attempt {attempt + 1}/3, qemu exit={rc}; stderr: {err or 'empty'})", flush=True)
            if rc is None:
                self.p.kill()
            self.p.wait()
            time.sleep(2)
        if self.s is None:
            self.log.close()
            raise SystemExit(f"{name}: cannot connect to the QEMU serial socket after 3 tries (stderr: {err or 'empty'})")
        self.s.settimeout(0.3)
        self.buf, self.mark = b"", 0

    def pump(self, t):
        end = time.time() + t
        while time.time() < end:
            try:
                d = self.s.recv(65536)
                if not d:
                    time.sleep(0.3)
                    continue
                self.buf += d
                self.log.write(d)
                self.log.flush()
            except socket.timeout:
                pass

    def text(self, frm=None):
        return ANSI.sub(b" ", self.buf[self.mark if frm is None else frm:]).decode("latin1")

    def expect_boot(self, rx, label):
        """wait for `rx` while the guest BOOTS: no time limit, ends on the match, on QEMU exiting, or when the guest shows no sign of life (no serial byte,
        QEMU disk write or CPU) for boot_window() s. Returns (match or None, info); info says where the boot stood (bootwait.failure_text)."""
        def probe():
            self.pump(1.0)
            m = re.search(rx, self.text())
            if m:
                self.mark = len(self.buf)
            return m
        return bootwait.wait_until(probe, bootwait.boot_guard(self, boot_window()), self.log.name, label=label, poll=0, alive=lambda: self.p.poll() is None,
                                   sleep=lambda s: None)

    def expect(self, rx, timeout):
        end = time.time() + timeout * SLOW
        while time.time() < end:
            m = re.search(rx, self.text())
            if m:
                self.mark = len(self.buf)
                return m
            self.pump(0.5)
        return None

    def key(self, k, settle=1.5):
        self.s.send(KEYS.get(k, k.encode()))
        self.pump(settle)

    def stop(self):
        if self.p.poll() is None:
            self.p.terminate()
            try:
                self.p.wait(20)
            except subprocess.TimeoutExpired:
                self.p.kill()
        self.log.close()


def fresh_vars(a, sb, name):
    _, tmpl = firmware(a.arch, sb)
    dst = os.path.join(a.out, f"{name}-VARS.fd")
    shutil.copy(tmpl, dst)
    code, _ = firmware(a.arch, sb)
    if a.arch != "x86_64" and os.path.getsize(dst) < os.path.getsize(code):
        with open(dst, "ab") as f:
            f.truncate(os.path.getsize(code))
    return dst


def menu_to_kernel(vm, a, prefix):
    """GRUB menu reached -> serial-console submenu (s) -> text install (2) -> the kernel starts (the menu entries boot `quiet`,
    so the kernel's own Secure Boot line is not on the console; Secure Boot state is asserted where it is observable: the
    refusal without a key here, and inside the installed system by qemu-test.py --secure-boot mok)"""
    ok = vm.expect(r"Serial console \(", 120)
    step(f"{prefix}-grub-menu-reached", ok, "shim verified our GRUB")
    if not ok:
        return False
    time.sleep(1)
    vm.key("s", 2)
    vm.key("2", 2)
    ok, info = vm.expect_boot(r"Linux version|OpenRC|systemd\[1\]|Welcome to|dracut|Choose the install type", f"{prefix} kernel")
    step(f"{prefix}-kernel-started", ok, "GRUB loaded the kernel (shim verified its signature)" if ok else bootwait.failure_text("the kernel did not start", info))
    bad = re.search(r"bad shim signature|you need to load the kernel first", vm.text(0))
    step(f"{prefix}-kernel-signature-accepted", not bad, bad.group(0) if bad else "no 'bad shim signature'")
    return bool(ok) and not bad


def scen_nokey(a):
    # Same lost-first-boot flake as the enroll scenario (nightly 13267 t2 gnome-light-systemd-x86_64: no Security Violation
    # text in 90 s on a loaded runner): restart from fresh NVRAM up to 3 times; every assertion stays as it was.
    for attempt in range(3):
        vm = VM(a, "nokey", True, fresh_vars(a, True, "nokey"))
        ok = vm.expect(r"Security Violation", 90)
        if ok:
            break
        print(f"[WARN] nokey: no shim Security Violation screen in 90 s (attempt {attempt + 1}/3), restarting the VM", flush=True)
        if attempt < 2:
            vm.stop()
    try:
        step("nokey-shim-refuses-unknown-signature", ok, "Verification failed: (0x1A) Security Violation")
        # The Enter that dismisses the Security Violation box is occasionally lost on a loaded runner (nightly 13134 t1
        # server-openrc-x86_64: box seen, MokManager never opened in 60 s, while the enroll scenario's identical
        # keystroke passed). Resend it every 20 s (3 tries); the assertion itself is unchanged.
        ok = None
        for _ in range(3):
            vm.key("enter")
            ok = vm.expect(r"Press any key to perform MOK management", 20)
            if ok:
                break
        step("nokey-mokmanager-opens", ok)
        vm.pump(25)                           # let MokManager's countdown run out: GRUB must still never start
        step("nokey-grub-never-runs", "GNU GRUB" not in vm.text(0) and "Serial console (" not in vm.text(0), "no GRUB output without the key")
    finally:
        vm.stop()


def mok_walk(vm, prefix, refused=False):
    """the documented enrollment path, keystroke by keystroke; refused=True: the caller already saw shim's Security Violation box"""
    seq = [(r"Security Violation", "enter", "shim refuses the unknown signature"),
           (r"Press any key to perform MOK management", "space", "MokManager countdown"),
           (r"Enroll hash from disk", ["down", "enter"], "menu: Enroll key from disk"),
           (r"EFIBOOT|\[PciRoot|[A-Z_]{4,}", "enter", "volume list: the boot medium"),
           (r"ENROLL_THIS_KEY_IN_MOKMANAGER\.cer", ["down", "enter"], "file list: the certificate"),
           (r"Continue", ["down", "enter"], "[Enroll MOK]: View key / Continue"),
           (r"Yes", ["down", "enter"], "Enroll the key(s)? Yes"),
           (r"Reboot", "enter", "Reboot")]
    prev = None
    for rx, keys, what in seq:
        if refused:
            ok = True
        else:
            # A keystroke is occasionally lost on a loaded runner (nightly 13701 t5 xfce-openrc-x86_64: the volume list never
            # appeared after the menu's Down+Enter). If the next screen does not show, resend the previous step's keys
            # (3 tries x 30 s); the assertion itself is unchanged.
            ok = vm.expect(rx, 30 if prev else 90)
            for _ in range(2):
                if ok or prev is None:
                    break
                print(f"[WARN] {prefix}-mokmanager: '{what}' screen not seen in 30 s, resending the previous keys", flush=True)
                for k in prev:
                    vm.key(k)
                ok = vm.expect(rx, 30)
            if not ok:
                ok = vm.expect(rx, 30)
        refused = False
        if not step(f"{prefix}-mokmanager: {what}", ok):
            return False
        time.sleep(1)
        prev = [keys] if isinstance(keys, str) else list(keys)
        for k in prev:
            vm.key(k)
    return True


def scen_enroll(a):
    # The very first boot occasionally never shows shim's "Security Violation" box on a loaded runner (gnome-light-openrc
    # nightly 12888 t2: box drawn, text never matched in 90 s; the same job passed 22/0 the day before and the identical
    # nokey boot just before it passed). Restart the VM from fresh NVRAM up to 3 times; every assertion stays as it was.
    for attempt in range(3):
        vars_path = fresh_vars(a, True, "enroll")
        vm = VM(a, "enroll", True, vars_path)
        seen = vm.expect(r"Security Violation", 90)
        if seen:
            break
        print(f"[WARN] enroll: no shim Security Violation screen in 90 s (attempt {attempt + 1}/3), restarting the VM", flush=True)
        if attempt < 2:
            vm.stop()
    try:
        if not mok_walk(vm, "enroll", refused=bool(seen)):
            return
        menu_to_kernel(vm, a, "enroll-after-reboot")
        ok, info = vm.expect_boot(r"Choose the install type|install type|Enter an option|\[1/\d+\] Language, keyboard", "enroll installer")   # the first screen since the install type follows the ISO edition
        step("enroll-installer-up-under-secure-boot", ok, "the live installer runs (signed kernel, signed modules)" if ok else bootwait.failure_text("the live installer did not come up", info))
        bad = re.search(r"Loading of unsigned module is rejected|bad shim signature", vm.text(0))
        step("enroll-no-signature-rejections", not bad, bad.group(0) if bad else "no unsigned module rejected, no bad kernel signature")
    finally:
        vm.stop()
    # the enrolled key survives a power cycle: boot again with the same NVRAM, no MokManager this time
    vm = VM(a, "enroll-2nd-boot", True, vars_path)
    try:
        ok = vm.expect(r"Serial console \(|Security Violation", 120)
        step("enroll-key-persists-next-boot", ok and "Serial" in ok.group(0), ok.group(0) if ok else "timeout")
    finally:
        vm.stop()


def scen_off(a):
    vm = VM(a, "sb-off", False, fresh_vars(a, False, "sb-off"))
    try:
        menu_to_kernel(vm, a, "off")
        ok, info = vm.expect_boot(r"Choose the install type|install type|Enter an option|\[1/\d+\] Language, keyboard", "off installer")   # the first screen since the install type follows the ISO edition
        step("off-installer-up", ok, "" if ok else bootwait.failure_text("the live installer did not come up", info))
    finally:
        vm.stop()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--iso", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--arch", default="x86_64", choices=list(FW))
    ap.add_argument("--scenarios", default="nokey,enroll,off")
    ap.add_argument("--slow", type=float, default=0, help="timeout multiplier for emulation (default: env QEMU_SLOW, else 1 with KVM / 3 aarch64 TCG / 10 cross TCG)")
    a = ap.parse_args()
    global SLOW
    host = "x86_64" if os.uname().machine == "x86_64" else "aarch64"
    kvm = os.path.exists("/dev/kvm") and a.arch == host
    SLOW = a.slow or float(os.environ.get("QEMU_SLOW", 0) or 0) or (1.0 if kvm else 3.0 if a.arch == host else 10.0)
    print(f"arch={a.arch} accel={'kvm' if kvm else 'tcg'} timeout-factor={SLOW}", flush=True)
    os.makedirs(a.out, exist_ok=True)
    r = subprocess.run(["xorriso", "-osirrox", "on", "-indev", a.iso, "-ls", "/"], capture_output=True, text=True)
    if "ENROLL_THIS_KEY_IN_MOKMANAGER.cer" not in r.stdout:
        step("iso-is-signed", False, "no ENROLL_THIS_KEY_IN_MOKMANAGER.cer: the ISO was built without a Secure Boot key")
    else:
        step("iso-is-signed", True, "certificate on the medium")
        for sc in a.scenarios.split(","):
            {"nokey": scen_nokey, "enroll": scen_enroll, "off": scen_off}[sc.strip()](a)
    for f in os.listdir(a.out):
        if f.endswith("-VARS.fd") or f.endswith(".ser"):
            os.unlink(os.path.join(a.out, f))
    with open(os.path.join(a.out, "result.json"), "w") as f:
        json.dump(RESULTS, f, indent=1)
    bad = [x for x in RESULTS if not x["ok"]]
    print(f"secureboot-test: {len(RESULTS) - len(bad)} passed, {len(bad)} failed")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
