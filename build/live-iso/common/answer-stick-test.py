#!/usr/bin/env python3
"""answer-stick-test.py --iso X.iso --out DIR [--scenarios nonic,foreign] [--hotplug-after S] [--mem MB]

QEMU proof of the one-machine unattended-install stick (tools/answer-stick/mk-answer-stick.py) for a ONE-PORT machine
(madammalkins, Surface Pro 1, 2026-12-08: its only USB port holds the stick, so the install runs with NO network card at all and
the USB network adapter is plugged in only after the stick is pulled out). The stick is a removable usb-storage device on xHCI,
the target an NVMe disk, OVMF UEFI, SMBIOS strings of the machine.

  nonic    NO NIC in the VM. [match] on DMI only -> AUTOINSTALL-MATCH, the install finishes with no network at all (xfs-luks, no
           hardware layers: hw_layers = "none"; with layers or a profile the stick needs the profile's [offline] payload,
           [unlock] ssh), the screen says INSTALL DONE (remove the stick, plug in the network adapter), the VM restarts into the
           installed disk (not the stick), the initramfs shows its waiting banner; the stick is pulled out (device_del), and only
           after --hotplug-after seconds (default 90; 360 proves "an adapter plugged in 5+ minutes later") a USB CDC-Ethernet adapter
           is hot-plugged (device_add usb-net): the initramfs gets a DHCP lease on it, the passphrase is supplied over ssh with the
           test key (forced command, no typing on the console), the installed system boots and its sshd accepts the key.
  foreign  same stick on a machine with foreign SMBIOS strings (and a NIC): GRUB shows seen vs. expected, the installer REFUSES
           before any disk access, the screen/serial carry the AUTOINSTALL-REPORT (this machine reports / the stick expects), the
           report is on the stick (AUTOINSTALL-REFUSED.txt on the answers volume), 0 data clusters were written to the NVMe disk.

Needs: qemu-system-x86_64 + KVM, OVMF, qemu-img, ssh/ssh-keygen, openssl, and mk-answer-stick.py's tools (sfdisk, sgdisk, mkfs.vfat,
mtools, mke2fs, fakeroot, xorriso, unsquashfs, blkid) plus debugfs. The ISO's signed GRUB must have the smbios module (or --assume-machine
is used and the GRUB pick is not tested; the installer's [match] still decides). Throw-away secrets only (generated per run).
"""
import argparse, glob, importlib.util, json, os, re, shutil, socket, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
MK = os.path.join(REPO, "tools", "answer-stick", "mk-answer-stick.py")
spec = importlib.util.spec_from_file_location("qt", os.path.join(HERE, "qemu-test.py"))
qt = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qt)

SURFACE = ("Microsoft Corporation", "Surface with Windows 8 Pro")
FOREIGN = ("Dell Inc.", "Latitude 7490")
PASS_FILE = "luks-passphrase"


class Run:
    def __init__(self, a):
        self.a, self.res, self.failed = a, {"steps": {}}, []
        os.makedirs(a.out, exist_ok=True)

    def step(self, name, ok, info=""):
        self.res["steps"][name] = {"ok": bool(ok), "info": info}
        print(f"[{'PASS' if ok else 'FAIL'}] {name} {info}", flush=True)
        json.dump(self.res, open(os.path.join(self.a.out, "result.json"), "w"), indent=1)
        if not ok:
            self.failed.append(name)
        return ok

    # --- the stick
    def machine_dir(self):
        d = os.path.join(self.a.out, "machine")
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d, mode=0o700)
        self.key = os.path.join(self.a.out, "test_key")
        for f in (self.key, self.key + ".pub"):
            if os.path.exists(f):
                os.unlink(f)
        subprocess.check_call(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "answer-stick-test", "-f", self.key])
        pub = open(self.key + ".pub").read().strip()
        self.passphrase = "stick-" + os.urandom(9).hex()
        with open(os.path.join(self.a.out, PASS_FILE), "w") as f:
            f.write(self.passphrase)
        uh = subprocess.check_output(["openssl", "passwd", "-6", "-salt", "stickuser", "stick-user-pw"]).decode().strip()
        t = ["[match]", f'dmi = {{ sys_vendor = "{SURFACE[0]}", product_name = "{SURFACE[1]}" }}', "",
             "[media]", "consume = true", "boot_disk_next = true", "",
             "[global]", 'keyboard = "us"', 'timezone = "UTC"', 'hostname = "onepoint"', 'email = "ops@example.test"',
             f'ssh_keys = ["{pub}"]', "ssh_password_auth = false", f'install_type = "{self.a.install_type}"',
             # no machine profile here, and no hardware layers: their packages come from the binhost (a real one-port machine's stick
             # carries them in the profile's [offline] payload: horcrux-profile stage-offline); a CI host has an Intel CPU (intel-cpu layer)
             'hw_layers = "none"', "",
             "[disk]", 'filesystem = "xfs-luks"', 'disks = ["first"]', 'swap = "auto"', f'luks_passphrase = "{self.passphrase}"', "",
             "[network.management]", 'mode = "dhcp"', "",
             "[unlock]", "ssh = true", f'ssh_keys = ["{pub}"]', "net_wait_s = 30", "",
             "[user]", 'name = "owner"', f'password_hash = "{uh}"', ""]
        with open(os.path.join(d, "answer.toml"), "w") as f:
            f.write("\n".join(t))
        os.chmod(os.path.join(d, "answer.toml"), 0o600)
        return d

    def build_stick(self):
        d = self.machine_dir()
        self.stick = os.path.join(self.a.out, "stick.img")
        cmd = [sys.executable, MK, "--out", self.stick, "--iso", f"img={self.a.iso}", "--machine", f"onepoint:img={d}",
               "--arg", "console=tty0", "--arg", "console=ttyS0,115200"]
        if self.a.assume_machine:
            cmd += ["--assume-machine", "onepoint"]
        r = subprocess.run(cmd, capture_output=True, text=True)
        self.step("stick-built", r.returncode == 0 and os.path.exists(self.stick), (r.stdout + r.stderr).strip()[-300:])
        if r.returncode != 0:
            sys.exit(1)
        # a stick with [match] macs is refused by the tool (one-port machines run the install with no NIC)
        bad = os.path.join(self.a.out, "machine-macs")
        shutil.rmtree(bad, ignore_errors=True)
        shutil.copytree(d, bad)
        p = os.path.join(bad, "answer.toml")
        s = open(p).read().replace("[media]", 'macs = ["7c:c2:c6:48:86:80"]\n\n[media]', 1)
        open(p, "w").write(s)
        r = subprocess.run([sys.executable, MK, "--out", os.path.join(self.a.out, "macs.img"), "--iso", f"img={self.a.iso}",
                            "--machine", f"onepoint:img={bad}"], capture_output=True, text=True)
        self.step("stick-with-mac-match-refused", r.returncode != 0 and "macs" in r.stderr and not os.path.exists(os.path.join(self.a.out, "macs.img")),
                  r.stderr.strip()[-200:])

    # --- one VM
    def vm(self, name, smbios, nic):
        w = os.path.join(self.a.out, name)
        shutil.rmtree(w, ignore_errors=True)
        os.makedirs(w)
        subprocess.check_call(["qemu-img", "create", "-q", "-f", "qcow2", f"{w}/nvme.qcow2", "40G"])
        subprocess.check_call(["qemu-img", "create", "-q", "-f", "qcow2", "-F", "raw", "-b", self.stick, f"{w}/stick.qcow2"])
        qt.pflash_vars(f"{w}/vars.fd")
        code, _ = qt.find_ovmf()
        args = ["qemu-system-x86_64", "-name", name, "-machine", "q35,accel=kvm", "-cpu", "host", "-m", str(self.a.mem), "-smp", "2",
                "-drive", f"if=pflash,format=raw,readonly=on,file={code}", "-drive", f"if=pflash,format=raw,file={w}/vars.fd",
                "-smbios", f"type=1,manufacturer={smbios[0]},product={smbios[1]}",
                "-device", "qemu-xhci,id=xhci",
                "-drive", f"if=none,id=stick,file={w}/stick.qcow2,format=qcow2",
                "-device", "usb-storage,bus=xhci.0,drive=stick,removable=on,bootindex=1,id=stickdev",
                "-drive", f"if=none,id=nv,file={w}/nvme.qcow2,format=qcow2", "-device", "nvme,drive=nv,serial=HXSTICK01,bootindex=2",
                "-object", "rng-random,id=rng,filename=/dev/urandom", "-device", "virtio-rng-pci,rng=rng",
                "-display", "none", "-vga", "std", "-serial", f"file:{w}/serial.log",
                "-monitor", f"unix:{w}/mon.sock,server,nowait"]
        if nic:
            args += ["-netdev", f"user,id=n0,restrict=on,hostfwd=tcp:127.0.0.1:{self.a.port + 1}-:22", "-device", "e1000e,netdev=n0"]
        else:
            args += ["-nic", "none"]
        p = subprocess.Popen(args, stderr=open(f"{w}/qemu.log", "w"))
        self.procs.append(p)
        return p, w

    def mon(self, w, cmd):
        s = socket.socket(socket.AF_UNIX)
        for _ in range(50):
            try:
                s.connect(f"{w}/mon.sock")
                break
            except OSError:
                time.sleep(0.2)
        time.sleep(0.3)
        s.recv(65536)
        s.sendall((cmd + "\n").encode())
        time.sleep(1.5)
        s.settimeout(1)
        out = b""
        try:
            while True:
                d = s.recv(65536)
                if not d:
                    break
                out += d
        except OSError:
            pass
        s.close()
        return out.decode(errors="replace")

    @staticmethod
    def serial(w):
        try:
            b = open(f"{w}/serial.log", "rb").read()
        except OSError:
            return ""
        return re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", b.decode(errors="replace")).replace("\r", "\n")

    def wait(self, p, w, regex, timeout, since=0):
        t0 = time.time()
        while time.time() - t0 < timeout:
            s = self.serial(w)[since:]
            m = re.search(regex, s)
            if m:
                return m
            if p.poll() is not None:
                return re.search(regex, self.serial(w)[since:])
            time.sleep(3)
        return None

    def ssh(self, port, user, cmd, stdin=None, timeout=60):
        o = ["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR",
             "-o", "ConnectTimeout=10", "-i", self.key, "-p", str(port)]
        try:
            r = subprocess.run(["ssh"] + o + [f"{user}@127.0.0.1", cmd], input=stdin, capture_output=True, text=True, timeout=timeout)
            return r.returncode, r.stdout + r.stderr
        except subprocess.TimeoutExpired:
            return 124, "timeout"

    # --- scenarios
    def nonic(self):
        p, w = self.vm("nonic", SURFACE, nic=False)
        m = self.wait(p, w, r"AUTOINSTALL-(OK|FAILED|REFUSED)[^\n]*", self.a.install_timeout)
        out = self.serial(w)
        self.step("nonic-grub-picked-the-machine", "Different strings" not in out and "AUTOINSTALL-MATCH" in out,
                  "GRUB matched the SMBIOS strings, installer AUTOINSTALL-MATCH")
        self.step("nonic-no-network-card-in-the-live-system", not re.search(r"\b(eth\d|en[ops]\w+)\b: (link|renamed)", out),
                  "no NIC came up in the live system")
        if not self.step("nonic-install-finished-without-network", m and m.group(1) == "OK",
                         (m.group(0) if m else "no AUTOINSTALL-OK") + " :: " + " | ".join(re.findall(r"AUTOINSTALL-FAILED[^\n]{0,200}", out))[:400]):
            return
        n = len(out)
        self.step("nonic-screen-says-install-done", self.wait(p, w, r"AUTOINSTALL-DONE remove the stick, plug in the network adapter", 120) is not None)
        # the restart must start the INSTALLED disk (BootNext), not the stick again: the initramfs banner, no second GRUB stick menu
        mb = self.wait(p, w, r"WAITING TO BE UNLOCKED OVER THE NETWORK", 300, since=n)
        after = self.serial(w)[n:]
        self.step("nonic-restart-into-the-installed-disk", mb is not None and "Install onepoint unattended" not in after and "AUTOINSTALL-START" not in after,
                  "initramfs banner after the restart, no stick menu / second install")
        # Ron pulls the stick, plugs the USB network adapter in (minutes later)
        r = self.mon(w, "device_del stickdev")
        self.step("nonic-stick-removed", "rror" not in r, r.strip()[-120:])
        time.sleep(self.a.hotplug_after)
        port = self.a.port
        self.mon(w, f"netdev_add user,id=h0,hostfwd=tcp:127.0.0.1:{port}-:22")
        r = self.mon(w, "device_add usb-net,netdev=h0,bus=xhci.0,id=usbnic,mac=7c:c2:c6:00:5e:01")
        self.step("nonic-usb-nic-hotplugged", "rror" not in r, f"after {self.a.hotplug_after} s at the prompt: {r.strip()[-120:]}")
        ok, o = False, ""
        t0 = time.time()
        while time.time() - t0 < 300:
            rc, o = self.ssh(port, "root", "unlock", stdin=self.passphrase + "\n")
            if rc == 0 and "unlocked" in o:
                ok = True
                break
            time.sleep(10)
        self.step("nonic-ssh-unlock-over-the-hotplugged-adapter", ok, f"{time.time() - t0:.0f} s after the plug: {o.strip()[-160:]}")
        if not ok:
            return
        ok, o = False, ""
        t0 = time.time()
        while time.time() - t0 < 600:
            rc, o = self.ssh(port, "root", "hostname; findmnt -no SOURCE,FSTYPE /; lsblk -rno TYPE,FSTYPE | sort -u | tr '\\n' ' '; cat /proc/cmdline")
            if rc == 0 and "onepoint" in o:
                ok = True
                break
            time.sleep(10)
        self.step("nonic-installed-system-up-on-luks", ok and "crypt" in o, o.strip()[-300:])

    def foreign(self):
        p, w = self.vm("foreign", FOREIGN, nic=True)
        m = self.wait(p, w, r"AUTOINSTALL-POWEROFF refused[^\n]*", 420)
        out = self.serial(w)
        self.step("foreign-grub-shows-seen-vs-expected", self.a.assume_machine or ("This machine reports: product_name='Latitude 7490'" in out
                  and "This stick expects (onepoint)" in out), " | ".join(re.findall(r"This (?:machine reports|stick expects)[^\n]*", out))[:300])
        self.step("foreign-refused", m is not None and "AUTOINSTALL-REFUSED" in out and not re.search(r"AUTOINSTALL-(PLAN|PROGRESS)", out),
                  " | ".join(re.findall(r"AUTOINSTALL-REFUSED[^\n]{0,160}", out))[:300])
        rep = "\n".join(re.findall(r"AUTOINSTALL-REPORT [^\n]*", out))
        self.step("foreign-report-on-screen", "THIS MACHINE REPORTS" in rep and "Latitude 7490" in rep and "THE STICK EXPECTS" in rep
                  and SURFACE[1] in rep and "DIFFERENT" in rep, rep[:400].replace("\n", " | "))
        self.step("foreign-report-written-to-the-stick", "AUTOINSTALL-REPORT written to AUTOINSTALL-REFUSED.txt" in out)
        time.sleep(5)
        self.mon(w, "quit")
        try:
            p.wait(30)
        except subprocess.TimeoutExpired:
            p.kill()
        mp = json.loads(subprocess.check_output(["qemu-img", "map", "--output=json", f"{w}/nvme.qcow2"]))
        n = sum(1 for e in mp if e.get("data") and e.get("depth", 0) == 0)
        self.step("foreign-nothing-written-to-the-disk", n == 0, f"{n} data extents on the NVMe disk")
        # the report on the answers volume (ext4, last partition of the stick), read with debugfs: nothing mounted
        raw = f"{w}/stick.raw"
        subprocess.check_call(["qemu-img", "convert", "-O", "raw", f"{w}/stick.qcow2", raw])
        pt = json.loads(subprocess.check_output(["sfdisk", "-J", raw]))["partitiontable"]
        last = pt["partitions"][-1]
        ss = pt.get("sectorsize", 512)
        part = f"{w}/answers.part"
        with open(raw, "rb") as f, open(part, "wb") as o:
            f.seek(last["start"] * ss)
            o.write(f.read(last["size"] * ss))
        os.unlink(raw)
        r = subprocess.run(["debugfs", "-R", "cat /AUTOINSTALL-REFUSED.txt", part], capture_output=True, text=True)
        txt = r.stdout
        self.step("foreign-report-file-on-the-stick-says-why", "Latitude 7490" in txt and SURFACE[1] in txt and "network cards:" in txt,
                  txt.strip().replace("\n", " | ")[:300])
        r = subprocess.run(["debugfs", "-R", "cat /machines/onepoint/answer.toml", part], capture_output=True, text=True)
        self.step("foreign-entry-left-intact", "[match]" in r.stdout, "the refused machine did not consume the entry")
        os.unlink(part)

    def run(self):
        self.procs = []
        try:
            self.build_stick()
            for sc in self.a.scenarios.split(","):
                getattr(self, sc)()
        finally:
            for p in self.procs:
                if p.poll() is None:
                    p.kill()
            if not self.a.keep:
                for f in glob.glob(f"{self.a.out}/*/nvme.qcow2") + glob.glob(f"{self.a.out}/*/stick.qcow2") + [os.path.join(self.a.out, "stick.img")]:
                    try:
                        os.unlink(f)
                    except OSError:
                        pass
        self.res["ok"] = not self.failed
        json.dump(self.res, open(os.path.join(self.a.out, "result.json"), "w"), indent=1)
        if self.failed:
            print("FAILED STEPS:", ", ".join(self.failed))
            return 1
        print("ALL PASS answer-stick", self.a.scenarios)
        return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--iso", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--scenarios", default="nonic,foreign")
    ap.add_argument("--hotplug-after", type=int, default=90, help="seconds at the unlock prompt before the USB NIC is plugged in")
    ap.add_argument("--mem", type=int, default=3900, help="MiB (madammalkins has 3.8 GB)")
    ap.add_argument("--port", type=int, default=2297)
    ap.add_argument("--install-type", default="desktop")
    ap.add_argument("--install-timeout", type=int, default=2400)
    ap.add_argument("--assume-machine", action="store_true", help="images whose signed GRUB has no smbios: skip the GRUB pick")
    ap.add_argument("--keep", action="store_true")
    a = ap.parse_args()
    a.out = os.path.abspath(a.out)
    sys.exit(Run(a).run())


if __name__ == "__main__":
    main()
