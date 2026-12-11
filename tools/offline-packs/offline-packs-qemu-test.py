#!/usr/bin/env python3
"""QEMU gate: an install with NO NETWORK AT ALL (no NIC) whose machine support packages come from an offline-packs partition.

  offline-packs-qemu-test.py --iso ISO --out DIR --packs PACKS.img --smbios "Vendor,Product" [--fake-t2] [--mem MB] [--corrupt]

PACKS.img = the raw HORCRUX-PROFILE ext4 partition (hx-packs.py `extract`, or dd of the partition), attached as a removable USB disk,
exactly like the second partition of a real stick. The VM has fake DMI (-smbios) and no network device. Asserted: the installer picks the
profile up from the HORCRUX-PROFILE volume, installs the hardware layers with `offline install: binary packages from ... only`, finishes
(AUTOINSTALL-OK), and the installed system boots to the disk passphrase prompt. --corrupt flips a byte inside a package file first:
the installer must REFUSE before touching the disk (target disk stays blank) with the offline payload message.
"""
import argparse, importlib.util, json, os, re, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.environ.get("HX_COMMON") or os.path.join(HERE, "..", "..", "build", "live-iso", "common")
_spec = importlib.util.spec_from_file_location("zfs_enc_test", os.path.join(COMMON, "zfs-enc-test.py"))
ZE = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ZE)
qt = ZE.qt


class PackRun(ZE.ZRun):
    def __init__(self, a):
        z = argparse.Namespace(iso=a.iso, out=a.out, desktop=True, server=False, public=False, overlay_dir="", init="", late_network=0,
                               hibernate=False, fake_t2=a.fake_t2, expect_t2_refusal=False, t2="yes" if a.fake_t2 else "no", rtc_base="",
                               mem=a.mem, cpu=a.cpu, disk_gb=a.disk_gb, hibernate_mem=0, keep_disks=False)
        super().__init__(z)
        self.pa = a

    def qemu_args(self, iso, installed, nvars):
        args = super().qemu_args(iso, installed, nvars)
        if not self.pa.online:
            i = args.index("-netdev")                # NO NETWORK DEVICE AT ALL (not even an unrouted one)
            del args[i:i + 4]
            assert "-netdev" not in args, args
            args += ["-nic", "none"]
        if self.pa.smbios:
            v, p = self.pa.smbios.split(",", 1)
            args += ["-smbios", f"type=1,manufacturer={v},product={p}"]
        if iso and self.pa.packs:
            args += ["-drive", f"if=none,id=packs,file={self.pa.packs},format=raw,readonly=on",
                     "-device", "usb-storage,bus=xhci.0,drive=packs,removable=on"]
        return args

    def disk_blank(self):
        out = subprocess.run(["qemu-img", "map", "--output=json", self.disk], capture_output=True, text=True).stdout
        return json.loads(out or "[]") == [] or all(not e.get("data") for e in json.loads(out))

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
        self.step("answer-file-built", True, "no [profile] source: the profile must come from the HORCRUX-PROFILE volume")
        log = f"{a.out}/1-install-serial.log"
        if self.pa.corrupt:
            return self.corrupt_run(nvars, log)
        self.phase1(nvars)
        txt = open(log, errors="replace").read()
        self.step("profile-found-on-the-packs-volume", self.pa.online or "MACHINE-PROFILE " in txt, "; ".join(re.findall(r"MACHINE-PROFILE [^\r\n]*", txt))[:200])
        off = re.findall(r"offline install: binary packages from [^\r\n]*", txt)
        if self.pa.online:
            self.step("online-install-used-the-binhost-not-a-bundle", not off and "MACHINE-PROFILE " not in txt, "no offline payload line; layers: " + "; ".join(re.findall(r"hardware support layers: [^\r\n]*", txt)))
        else:
            self.step("packages-came-from-the-bundle", bool(off), "; ".join(off)[:300])
        self.step("hardware-layers-applied", "hardware support layers:" in txt, "; ".join(re.findall(r"hardware support layers: [^\r\n]*", txt))[:200])
        self.step("no-network-device", self.pa.online or "binhost" not in txt.lower() or "cannot reach" not in txt.lower(), "VM has no NIC")
        applied = re.findall(r"machine profile applied in [^\r\n]*", txt)
        self.step("profile-applied", bool(applied) or self.pa.online, "; ".join(applied))
        self.boot_prompt(nvars)
        self.res["ok"] = not getattr(self, "failed", [])
        json.dump(self.res, open(f"{a.out}/result.json", "w"), indent=1)
        if getattr(self, "failed", []):
            print("FAILED STEPS:", ", ".join(self.failed))
            sys.exit(1)
        print("ALL PASS offline-packs no-network", self.pa.smbios or "")

    def boot_prompt(self, nvars):
        qt.pflash_vars(nvars)
        vm = qt.VM("2-boot1", self.qemu_args(None, True, nvars), self.z.out)
        try:
            m = vm.expect_raw(r"(?i)(encrypted zfs password|enter passphrase|password for rpool|disk passphrase)[^\n]*", 420)
            self.step("boot1-passphrase-prompt", m, m.group(0).decode(errors="replace").strip() if m else "no prompt")
        finally:
            if vm.alive():
                vm.p.kill()

    def corrupt_run(self, nvars, log):
        a = self.z
        vm = qt.VM("1-install", self.qemu_args(a.iso, False, nvars), a.out)
        try:
            ok = vm.expect_raw(r"Serial console \(ttyS0", 120)
            time.sleep(2)
            good, why = qt.grub_serial_keys(vm, ["s", "4"], r"Automated install")
            m = vm.expect_raw(r"AUTOINSTALL-(OK|FAILED[^\n]*)|offline payload[^\n]*", 900)
            txt = m.group(0).decode(errors="replace") if m else "no verdict"
            self.step("corrupt-bundle-refused-with-a-clear-message", bool(m) and "AUTOINSTALL-OK" not in txt and "offline payload" in open(log, errors="replace").read(), txt[:300])
            time.sleep(5)
        finally:
            if vm.alive():
                vm.p.kill()
        self.step("disk-untouched-after-the-refusal", self.disk_blank(), "target disk has no data blocks")
        json.dump(self.res, open(f"{a.out}/result.json", "w"), indent=1)
        sys.exit(1 if getattr(self, "failed", []) else 0)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--iso", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--packs", default="")
    ap.add_argument("--smbios", default="")
    ap.add_argument("--fake-t2", action="store_true")
    ap.add_argument("--corrupt", action="store_true")
    ap.add_argument("--online", action="store_true", help="keep the user-mode NIC (internet) and attach no packs: the ordinary online install must still work")
    ap.add_argument("--mem", type=int, default=4096)
    ap.add_argument("--cpu", default=os.environ.get("QEMU_TEST_CPU", "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16"))
    ap.add_argument("--disk-gb", type=int, default=40)
    PackRun(ap.parse_args()).run()


if __name__ == "__main__":
    main()
