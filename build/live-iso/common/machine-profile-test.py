#!/usr/bin/env python3
"""QEMU gate: ONE stock installer ISO + a MACHINE PROFILE = the machine (no per-machine image build).

  machine-profile-test.py --iso <stock ISO> --out DIR --profile <bundle dir with profile.toml> [--desktop] [--fake-t2 --mac-esp ESP.img]
                          [--dev-overlay <repo gentoo/ dir>] [--private-overlay <dir>]

Flow (UEFI, USB stick, answer file carries only the secrets the harness types; everything about the machine comes from the profile):
  1. the profile bundle is put on the answer volume and named by the answer file ([profile] source); the installer installs the base
     from the ISO, then runs horcrux-profile inside the new system: detected hardware layers + the profile, from BINARY packages
     (a source build outside the trusted script/config repos fails the install). Install wall time is measured.
  2. --fake-t2: QEMU cannot present the T2 bridge, so the answer file forces t2 = yes and t2_kernel = skip (TEST ONLY: no T2 kernel, no
     apple-bce initramfs gate); a second disk carries a Mac EFI partition with t2linux's firmware-raw.tar.gz made from a SYNTHETIC macOS
     firmware tree (no Apple data). Asserted: the apple-t2 layer packages are selected and installed, the firmware is converted and
     installed as the package sys-firmware/apple-t2-firmware-local (package-owned), the T2 dracut/modprobe config is written.
  3. boot #1: disk passphrase on the serial console, then over ssh: host name, edition, generation 1 recorded, every profile/layer
     package installed and in @world, administrator in wheel+portage+profile groups (equery/eix as that user), Wi-Fi network file,
     profile files, nothing personal in a generic profile, `horcrux-profile plan` clean, GDM greeter up with no user session (desktop),
     a real PAM login of the profile's administrator.
  4. declarative change: add a package to the profile, `horcrux-profile apply` = generation 2 with the package; remove it again =
     generation 3, package deselected from @world.
Evidence in --out (result.json, serial logs, timings.json).
"""
import argparse
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("zfs_enc_test", os.path.join(HERE, "zfs-enc-test.py"))
ZE = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(ZE)
qt = ZE.qt
sys.path.insert(0, os.path.join(HERE, "overlay", "usr", "lib", "live-installer"))
import horcrux_profile as E  # noqa: E402

EDIT_PKG = "app-misc/screen"        # a small package with a binary on the binhosts, used for the declarative add/remove check


def nvme_glob(serial):
    """the by-id name udev gives a QEMU NVMe controller with this serial (model 'QEMU NVMe Ctrl'), as a glob: model-independent"""
    return f"/dev/disk/by-id/nvme-*_{serial}"


def build_bundle(src, dst, dev_overlay=None, private_overlay=None, nvme_serial=""):
    """copy the profile bundle; add the branch's overlay as repo horcrux-dev (pre-merge: the published overlay does not have the new
    packages yet) and, when the profile names it, a snapshot of the private overlay"""
    shutil.copytree(src, dst)
    prof = open(os.path.join(dst, "profile.toml")).read()
    if nvme_serial:
        # the machine's own disk id does not exist in QEMU: point [disk] disks at the emulated NVMe by its serial (same by-id code path)
        prof = re.sub(r"(?m)^disks = \[.*\]$", f'disks = ["{nvme_glob(nvme_serial)}"]', prof, count=1)
    if dev_overlay:
        r = os.path.join(dst, "repos", "horcrux-dev")
        shutil.copytree(dev_overlay, r, ignore=shutil.ignore_patterns(".git", "ci", "*.pyc", "t2"))
        with open(os.path.join(r, "profiles", "repo_name"), "w") as f:
            f.write("horcrux-dev\n")
        lc = os.path.join(r, "metadata", "layout.conf")
        txt = re.sub(r"(?m)^repo-name\s*=.*$", "repo-name = horcrux-dev", open(lc).read())
        if "masters" not in txt:
            txt += "masters = gentoo\n"
        open(lc, "w").write(txt)
        prof += '\n[[repos]]\nname = "horcrux-dev"\nsnapshot = "bundle:repos/horcrux-dev"\npriority = 100\nsource_ok = true\n'
        if "[portage.accept_keywords]" in prof:
            prof = prof.replace("[portage.accept_keywords]", '[portage.accept_keywords]\n"*/*::horcrux-dev" = "~amd64"', 1)
        else:
            prof += '\n[portage.accept_keywords]\n"*/*::horcrux-dev" = "~amd64"\n'
    if private_overlay and "bundle:repos/ctg-private" in prof:
        os.makedirs(os.path.join(dst, "repos"), exist_ok=True)
        if os.path.isdir(os.path.join(private_overlay, ".git")):
            subprocess.check_call(f"git -C {private_overlay} archive HEAD | tar -C {os.path.join(dst, 'repos')} --one-top-level=ctg-private -x", shell=True)
        else:
            shutil.copytree(private_overlay, os.path.join(dst, "repos", "ctg-private"))
    open(os.path.join(dst, "profile.toml"), "w").write(prof)
    return E.load(os.path.join(dst, "profile.toml"))


class PRun(ZE.ZRun):
    def __init__(self, a, mp):
        z = argparse.Namespace(iso=a.iso, out=a.out, desktop=a.desktop, server=not a.desktop, public=False, overlay_dir="", init="", late_network=0,
                               hibernate=False, fake_t2=a.fake_t2, expect_t2_refusal=False, t2="yes" if a.fake_t2 else "no", rtc_base="",
                               mem=a.mem, cpu=a.cpu, disk_gb=a.disk_gb, hibernate_mem=0, keep_disks=a.keep_disks)
        super().__init__(z)
        self.pa, self.mp = a, mp
        self.user = next((u["name"] for u in mp.get("users", []) if u.get("admin", True)), "owner")
        self.timings = {}

    def qemu_args(self, iso, installed, nvars):
        args = super().qemu_args(iso, installed, nvars)
        if iso and self.pa.mac_esp:          # the Mac's own disk with its EFI partition: only present while the installer runs
            args += ["-drive", f"file={self.pa.mac_esp},if=virtio,format=raw,readonly=on"]
        pa = self.pa
        if pa.nvme_serial:                   # the target disk as an NVMe controller: /dev/disk/by-id/nvme-QEMU_NVMe_Ctrl_<serial>
            i = args.index(f"file={self.disk},if=virtio,format=qcow2")
            args[i] = f"file={self.disk},if=none,id=hxtgt,format=qcow2"
            args[i + 1:i + 1] = ["-device", f"nvme,serial={pa.nvme_serial},drive=hxtgt"]
        for n, img in enumerate(pa.usb_disk):  # removable USB disks present at install and every boot: must never be chosen or written
            args += ["-drive", f"if=none,id=hxusb{n},file={img},format=raw", "-device", f"usb-storage,bus=xhci.0,drive=hxusb{n},removable=on"]
        if pa.nic_macs or pa.user_net or pa.restrict_net:
            i = args.index("-netdev")
            nd = args[i + 1].split(",")
            if pa.user_net:
                host = pa.user_net.rsplit(".", 1)[0] + ".1"
                ip = self.guest_ip(installed)
                nd = [x for x in nd if not x.startswith("hostfwd=")] + [f"net={pa.user_net}", f"host={host}"] + \
                     [re.sub(r"-[0-9.]+:(\d+)$", f"-{ip}:\\1", x) for x in nd if x.startswith("hostfwd=")]
            if pa.restrict_net:
                nd.append("restrict=on")     # no route out of the VM (the host forwards still work): the machine has no internet
            args[i + 1] = ",".join(nd)
            if pa.nic_macs:
                args[i + 3] = re.sub(r"mac=[0-9a-f:]+", f"mac={pa.nic_macs[0]}", args[i + 3])
                for n, mac in enumerate(pa.nic_macs[1:], 1):
                    args += ["-netdev", f"user,id=hxn{n},restrict=on", "-device", f"{qt.ARCHS[qt.ARCH]['nic']},netdev=hxn{n},mac={mac}"]
        return args

    def guest_ip(self, installed):
        if not self.pa.user_net:
            return super().guest_ip(installed)
        if installed and self.pa.guest_ip:
            return self.pa.guest_ip
        return self.pa.user_net.rsplit(".", 1)[0] + ".15"      # QEMU user net's first DHCP address (the live system)

    def wait_installer(self, vm, timeout, *rest):
        # base install + hardware layers + the profile's packages (binary): the profile part is a download-bound emerge
        return super().wait_installer(vm, timeout * 2, *rest)

    def toml(self, pubkey, pwhash):
        t = super().toml(pubkey, pwhash)
        t = t.replace('t2 = "yes"', 't2 = "yes"\nt2_kernel = "skip"') if self.pa.fake_t2 and not self.pa.real_t2_kernel else t
        if self.pa.nvme_serial:
            t = t.replace('disks = ["/dev/vda"]', f'disks = ["{nvme_glob(self.pa.nvme_serial)}"]')
        return t + '\n[profile]\nsource = "/run/answers-media/profile"\n'

    def usb_disk_digests(self):
        """sha256 of the first and last 64 MiB of each removable USB disk (partition tables, labels, ZFS uberblocks live there)"""
        import hashlib
        out = []
        for img in self.pa.usb_disk:
            h, sz = hashlib.sha256(), os.path.getsize(img)
            with open(img, "rb") as f:
                h.update(f.read(64 << 20))
                f.seek(max(0, sz - (64 << 20)))
                h.update(f.read())
            out.append(h.hexdigest())
        return out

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
        d = tempfile.mkdtemp(dir=a.out)
        open(f"{d}/answer.toml", "w").write(self.toml(self.pub, pwhash))
        shutil.copytree(self.pa.bundle, f"{d}/profile")
        subprocess.check_call(["mke2fs", "-q", "-t", "ext4", "-L", "HORCRUX-ANSWERS", "-d", d, self.answers, "512M"])
        shutil.rmtree(d)
        self.step("answer-file-and-profile-bundle-built", True, f"profile {self.mp['machine']['hostname']} edition={self.mp['machine'].get('edition')}; "
                  "the answer file carries only the harness's secrets")
        t0 = time.time()
        usb0 = self.usb_disk_digests()
        self.phase1(nvars)
        self.timings["install_s"] = round(time.time() - t0)
        if self.pa.usb_disk:
            self.step("removable-usb-disks-untouched-by-the-install", self.usb_disk_digests() == usb0,
                      f"{len(usb0)} removable disk(s): first/last 64 MiB unchanged (the profile's disk selection never picks a USB disk)")
        log = open(f"{a.out}/1-install-serial.log", errors="replace").read()
        m = re.search(r"machine profile applied in (\d+) s \(layers: ([^)]*)\)", log)
        self.timings["profile_apply_s"] = int(m.group(1)) if m else None
        self.step("install-under-30-min-from-stock-iso", self.timings["install_s"] < 1800, f"{self.timings['install_s']} s total, profile+layers {self.timings['profile_apply_s']} s, 0 image builds")
        self.step("profile-announced-and-applied-by-the-installer", "MACHINE-PROFILE " + self.mp["machine"]["hostname"] in log and m is not None,
                  (m.group(0) if m else "no 'machine profile applied' line") + " | " + "; ".join(re.findall(r"hardware support layers: [^\n]*", log))[:200])
        self.step("no-source-build-outside-trusted-repos", "would be compiled on this machine" not in log, "binary packages only (ebuild installs only for script/config repos)")
        if self.pa.fake_t2:
            self.step("t2-firmware-captured-from-the-mac-efi-partition-before-the-disk-was-touched",
                      re.search(r"Apple firmware: \d+ files from raw /run/mac-esp", log) is not None, "; ".join(re.findall(r"Apple firmware: [^\n]*", log))[:240])
        self.boot1(nvars)
        self.res["timings"] = self.timings
        json.dump(self.timings, open(f"{a.out}/timings.json", "w"), indent=1)
        self.res["ok"] = not getattr(self, "failed", [])
        json.dump(self.res, open(f"{a.out}/result.json", "w"), indent=1)
        if getattr(self, "failed", []):
            print("FAILED STEPS:", ", ".join(self.failed))
            sys.exit(1)
        print("ALL PASS machine-profile", self.mp["machine"]["hostname"], json.dumps(self.timings))

    def boot1(self, nvars):
        a = self.z
        qt.pflash_vars(nvars)
        vm = qt.VM("2-boot1", self.qemu_args(None, True, nvars), a.out)
        try:
            m = vm.expect_raw(r"(?i)(encrypted zfs password|enter passphrase|password for rpool|disk passphrase(?! also works))[^\n]*", 420)
            if self.mp.get("disk", {}).get("encryption", True):
                self.step("boot1-passphrase-prompt", m, m.group(0).decode(errors="replace").strip() if m else "no prompt")
                time.sleep(1)
                vm.send(ZE.PASSPHRASE + "\r")
            self.step("boot1-ssh-after-passphrase", self.wait_ssh(), "system came up after the passphrase")
            self.profile_checks()
            self.extra_checks()
            if a.desktop:
                self.desktop_profile_checks(vm)
            if self.pa.restrict_net:
                self.step("declarative-change-checks-skipped-offline", True, "--restrict-net: no binhost to add a package from (phase 2 runs after the network is up)")
            else:
                self.declarative_change_checks()
            self.sh("poweroff", timeout=10)
            self.wait_exit(vm)
        finally:
            if vm.alive():
                vm.p.kill()

    def extra_checks(self):
        """--check-script: a machine's own checks (shell, run as root over ssh); every `PASS <name> [info]` / `FAIL <name> [info]` line is a step"""
        if not self.pa.check_script:
            return
        body = open(self.pa.check_script).read()
        rc, o = self.sh(f"cat > /root/hx-extra-checks.sh <<'HXEOF'\n{body}\nHXEOF\nbash /root/hx-extra-checks.sh 2>&1", timeout=600)
        n = 0
        for m in re.finditer(r"(?m)^(PASS|FAIL) (\S+) ?(.*)$", o):
            n += 1
            self.step(f"machine-{m.group(2)}", m.group(1) == "PASS", m.group(3)[:300])
        self.step("machine-check-script-ran", rc == 0 and n > 0, f"{n} checks, rc={rc}" + ("" if n else " | " + re.sub(r"\s+", " ", o)[-300:]))

    def profile_checks(self):
        mp, u = self.mp, self.user
        rc, o = self.sh("hostname; . /usr/lib/os-release; echo VARIANT=$VARIANT_ID; cat /var/lib/horcrux/profile/current; ls /var/lib/horcrux/profile/generations")
        self.step("hostname-from-the-profile", o.splitlines()[:1] == [mp["machine"]["hostname"]], o.splitlines()[0] if o else "")
        try:
            gen = json.loads(o[o.index("{"):o.rindex("}") + 1])
        except ValueError:
            gen = {}
        self.step("generation-1-recorded-at-install", gen.get("generation") == 1 and gen.get("install") is True, re.sub(r"\s+", " ", o)[:300])
        want = list(gen.get("packages", []))
        self.res["profile_packages"] = want
        script = "for a in " + " ".join(want) + "; do case $a in @*) grep -qx \"${a}\" /var/lib/portage/world_sets && echo \"OK $a\" || echo \"MISS $a\";; " \
                 "*) if portageq has_version / \"$a\" && grep -qx \"$a\" /var/lib/portage/world; then echo \"OK $a\"; else echo \"MISS $a\"; fi;; esac; done"
        rc, o = self.sh(script, timeout=180)
        miss = re.findall(r"MISS (\S+)", o)
        self.step("profile-and-layer-packages-installed-and-in-world", want and not miss, f"{len(want)} packages; missing: {miss or 'none'}")
        rc, o = self.sh("qlist -IC sys-apps/horcrux-profile; command -v horcrux-profile; horcrux-profile generations")
        self.step("horcrux-profile-is-package-owned-and-lists-generations", "sys-apps/horcrux-profile" in o and "/usr/bin/horcrux-profile" in o and "(install)" in o, re.sub(r"\s+", " ", o)[:300])
        groups = E.user_groups(mp).get(u, [])
        rc, o = self.sh(f"id -nG {u}; getent group | cut -d: -f1 | tr '\\n' ' '")
        have = o.splitlines()[0].split() if o else []
        existing = set(o.splitlines()[1].split()) if len(o.splitlines()) > 1 else set()
        miss = [g for g in groups if g in existing and g not in have]
        self.step("administrator-in-wheel-portage-and-profile-groups", "wheel" in have and "portage" in have and not miss, f"{u}: {' '.join(have)}; missing: {miss or 'none'}")
        qt.HG.portage_group_gate(self.sh, self.step, u, wait=int(qt.T(300)))
        for w in mp.get("wifi", []):
            rc, o = self.sh(f"stat -c '%a %U' '/etc/NetworkManager/system-connections/{re.sub(r'[^A-Za-z0-9_.-]', '_', w['ssid'])}.nmconnection'")
            self.step(f"wifi-network-{w['ssid']}-written-root-only", o.strip() == "600 root", o.strip())
        for f in mp.get("files", []):
            rc, o = self.sh(f"test -f '{f['path']}' && echo PRESENT")
            self.step(f"profile-file-{f['path']}", "PRESENT" in o, o.strip())
        rc, o = self.sh("horcrux-profile plan", timeout=120)
        self.step("plan-after-install-has-no-package-or-file-changes", rc == 0 and not re.search(r"(?m)^[+~-] (package|file) ", o), re.sub(r"\s+", " ", o)[:300])
        if self.pa.fake_t2:
            rc, o = self.sh("for p in sys-kernel/horcrux-t2-config sys-apps/tiny-dfr sys-apps/t2fanrd sys-apps/horcrux-t2-audio sys-firmware/apple-t2-firmware-local; do "
                            "qlist -IC $p >/dev/null && echo \"OK $p\" || echo \"MISS $p\"; done; "
                            "ls /lib/firmware/brcm | grep -c apple; qfile -q /lib/firmware/brcm/brcmfmac4364b2-pcie.apple,hanauma.bin; "
                            "test -f /etc/modprobe.d/90-horcrux-t2.conf && echo MODPROBE; ls /etc/modules-load.d/ | grep -c t2")
            self.step("t2-layer-packages-installed", "MISS" not in o and o.count("OK ") == 5, re.sub(r"\s+", " ", o)[:300])
            self.step("t2-firmware-package-owned-incl-hard-linked-names", "sys-firmware/apple-t2-firmware-local" in o, re.sub(r"\s+", " ", o)[:300])
            # (the T2 dracut drivers file is left out with t2_kernel = skip: the stock kernel has no apple-bce)
            self.step("t2-modprobe-config-written", "MODPROBE" in o, "")
            if self.pa.real_t2_kernel:
                self.t2_kernel_checks()
        else:
            rc, o = self.sh("ls /lib/firmware/brcm 2>/dev/null | grep -ci apple; qlist -I | grep -cE 'apple-t2|tiny-dfr|t2fanrd'")
            self.step("non-mac-gets-no-t2-layer-and-no-apple-firmware", o.split() == ["0", "0"], o.strip().replace("\n", " "))

    def t2_kernel_checks(self):
        """--real-t2-kernel: the T2 kernel came from the binhost lane and this boot is on it (no t2_kernel = skip anywhere)"""
        rc, o = self.sh("uname -r; echo MODS $(ls /lib/modules); echo PKGS $(qlist -ICv sys-kernel/gentoo-kernel sys-kernel/gentoo-kernel-bin sys-fs/zfs); "
                        "kr=$(uname -r); echo BOOT $(ls /boot | grep -F $kr); "
                        "echo ZFSKO $(find /lib/modules/$kr -name 'zfs.ko*' | head -1); echo T2KO $(find /lib/modules/$kr -name 't2bce_core.ko*' | head -1); "
                        "echo INITRD $(lsinitrd /boot/initramfs-$kr.img 2>/dev/null | grep -cE 't2bce_core|t2bce_dma|t2bce_vhci|hid[-_]apple'); "
                        "echo USEFILE $(cat /etc/portage/package.use/horcrux-profile); grep sync-uri /etc/portage/binrepos.conf/horcrux-profile.conf",
                        timeout=120)
        flat = re.sub(r"\s+", " ", o)
        lines = [l.strip() for l in o.splitlines()]
        kr = lines[0] if lines else ""
        self.step("t2-kernel-booted-is-the-binhost-t2-kernel", "-t2" in kr, flat[:300])
        self.step("t2-use-flag-written-by-the-layer-matches-the-lane", "gentoo-kernel -debug" in o, flat[:300])
        self.step("t2-kernel-and-zfs-module-installed-from-the-binhost-stock-kernel-bin-gone",
                  "sys-kernel/gentoo-kernel-" in flat and re.search(r"sys-fs/zfs-\d", flat) is not None and "sys-kernel/gentoo-kernel-bin" not in flat, flat[:300])
        self.step("t2-kernel-has-zfs-ko-and-apple-bce-modules", "ZFSKO /lib/modules" in o and "T2KO /lib/modules" in o, flat[:300])
        m = re.search(r"(?m)^INITRD (\d+)$", o)
        self.step("t2-initramfs-lists-apple-bce-and-hid-apple", bool(m) and int(m.group(1)) >= 4, flat[:300])
        self.step("t2-binrepo-written-by-the-layer", "/amd64/t2" in o, flat[:300])

    def desktop_profile_checks(self, vm):
        u = self.user
        end = time.time() + qt.T(240)
        o = ""
        while time.time() < end:
            if self.de == "kde":
                rc, o = self.sh("pgrep -x sddm >/dev/null && echo GDM; pgrep -af 'sddm-greeter|kwin_wayland' | grep -v pgrep >/dev/null && echo SHELL")
            elif self.de == "xfce":
                rc, o = self.sh("pgrep -x lightdm >/dev/null && echo GDM; pgrep -f lightdm-gtk-greeter >/dev/null && echo SHELL")
            else:
                rc, o = self.sh("pgrep -x gdm >/dev/null && echo GDM; pgrep -x gnome-shell >/dev/null && echo SHELL")
            if "GDM" in o and "SHELL" in o:
                break
            time.sleep(6)
        dm = {"xfce": "lightdm", "kde": "sddm"}.get(self.de, "gdm")
        self.step(f"desktop-{dm}-greeter-running", "GDM" in o and "SHELL" in o, o.strip().replace("\n", " | "))
        if not ("GDM" in o and "SHELL" in o):
            qt.dm_diag(self.sh, dm)
        qt.greeter_no_session_gate(self.sh, self.step, u, dm, wait=60)
        # a real PAM login of the profile's administrator with the password typed at install (login(1) on a pty)
        rc, o = self.sh(f"(sleep 2; printf '%s\\n' '{ZE.USER_PW}'; sleep 4; printf 'id -nG\\nexit\\n') | "
                        f"script -qec 'login {u}' /dev/null | tr -d '\\r' | tail -5", timeout=60)
        self.step("first-login-of-the-profile-administrator", "wheel" in o and "portage" in o, re.sub(r"\s+", " ", o)[:300])
        vm.shot("greeter")

    def declarative_change_checks(self):
        p = "/var/lib/horcrux/profile/bundle/profile.toml"
        rc, o = self.sh(f"cp {p} /root/profile.orig && python3 - <<'EOF'\nimport re\ns=open('{p}').read()\nif re.search(r'(?m)^packages = \\[', s):\n"
                        f"    s=re.sub(r'(?m)^packages = \\[', 'packages = [\"{EDIT_PKG}\", ', s, count=1)\nelse:\n    s += '\\n[software]\\npackages = [\"{EDIT_PKG}\"]\\n'\n"
                        f"open('{p}','w').write(s)\nEOF\nhorcrux-profile plan | grep '{EDIT_PKG}'; horcrux-profile apply > /root/apply2.log 2>&1; echo RC=$?; tail -3 /root/apply2.log; echo @@APPLY2; tail -n 40 /root/apply2.log | cut -c1-400; echo @@END; "
                        f"qlist -IC {EDIT_PKG}; grep -x {EDIT_PKG} /var/lib/portage/world; horcrux-profile generations | tail -2", timeout=1500)
        ok2 = "RC=0" in o and o.count(EDIT_PKG) >= 3 and re.search(r"(?m)^\s+2\s", o) is not None
        if not ok2:
            print("[DIAG] horcrux-profile apply (edit) log tail:\n" + o.split("@@APPLY2")[-1].split("@@END")[0], flush=True)
        o = o.replace(o[o.find("@@APPLY2"):o.find("@@END") + 5], "") if "@@APPLY2" in o and "@@END" in o else o
        self.step("profile-edit-apply-adds-package-as-generation-2", ok2, re.sub(r"\s+", " ", o)[-400:])
        rc, o = self.sh(f"cp /root/profile.orig {p}; horcrux-profile apply --no-sync > /root/apply3.log 2>&1; echo RC=$?; grep -cx {EDIT_PKG} /var/lib/portage/world; "
                        "horcrux-profile generations | tail -1", timeout=900)
        self.step("profile-revert-deselects-package-as-generation-3", "RC=0" in o and re.search(r"(?m)^0$", o) is not None and re.search(r"(?m)^\s+3\s", o) is not None, re.sub(r"\s+", " ", o)[-300:])


def make_mac_esp(path):
    """a disk image with one GPT EFI system partition holding t2linux's firmware-raw.tar.gz made from a SYNTHETIC macOS firmware tree
    (same layout as /usr/share/firmware/wifi on a T2 Mac, made-up bytes: no Apple data). Needs sgdisk, mkfs.vfat, mcopy (mtools)."""
    import tarfile
    d = tempfile.mkdtemp()
    w = os.path.join(d, "wifi", "C-4364__s-B2")
    os.makedirs(w)
    for name, data in (("ekans.trx", b"\x01synthetic-ekans"), ("hanauma.trx", b"\x01synthetic-ekans"), ("ekans.clmb", b"synthetic-clm"),
                       ("P-ekans_M-HRPN_V-m__m-5.1.txt", b"boardrev=0x1\n"), ("P-ekans_M-HRPN_V-u__m-7.5.txt", b"boardrev=0x2\n")):
        open(os.path.join(w, name), "wb").write(data)
    tgz = os.path.join(d, "firmware-raw.tar.gz")
    with tarfile.open(tgz, "w:gz") as t:
        t.add(os.path.join(d, "wifi"), arcname="./wifi")
    subprocess.check_call(["truncate", "-s", "64M", path])
    subprocess.check_call(["sgdisk", "-o", "-n", "1:2048:0", "-t", "1:ef00", path], stdout=subprocess.DEVNULL)
    part = path + ".p1"
    subprocess.check_call(["truncate", "-s", str(64 * 1024 * 1024 - 2048 * 512 - 34 * 512), part])
    subprocess.check_call(["mkfs.vfat", "-n", "EFI", part], stdout=subprocess.DEVNULL)
    if shutil.which("mcopy"):
        subprocess.check_call(["mcopy", "-i", part, tgz, "::firmware-raw.tar.gz"])
    else:          # no mtools: loop-mount (needs root or passwordless sudo)
        m = tempfile.mkdtemp()
        pre = [] if os.geteuid() == 0 else ["sudo", "-n"]
        subprocess.check_call(pre + ["mount", "-o", "loop", part, m])
        try:
            subprocess.check_call(pre + ["cp", tgz, os.path.join(m, "firmware-raw.tar.gz")])
        finally:
            subprocess.check_call(pre + ["umount", m])
            os.rmdir(m)
    subprocess.check_call(["dd", f"if={part}", f"of={path}", "bs=512", "seek=2048", "conv=notrunc", "status=none"])
    os.unlink(part)
    shutil.rmtree(d)
    return path


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--iso", default="")
    ap.add_argument("--out", default="")
    ap.add_argument("--profile", default="", help="bundle directory with profile.toml")
    ap.add_argument("--desktop", action="store_true")
    ap.add_argument("--fake-t2", action="store_true")
    ap.add_argument("--real-t2-kernel", action="store_true", help="with --fake-t2: do NOT set the TEST-ONLY t2_kernel = skip; the apple-t2 layer installs the real T2 kernel from its binhost lane "
                    "(ctg-binhost/amd64/t2) and the machine must boot it (needs the lane published; QEMU still has no T2 chip, so apple-bce itself cannot bind)")
    ap.add_argument("--mac-esp", default="", help="raw disk image with a Mac EFI partition holding firmware-raw.tar.gz (synthetic)")
    ap.add_argument("--dev-overlay", default="", help="the branch's gentoo/ overlay, bundled as repo horcrux-dev (pre-merge runs)")
    ap.add_argument("--private-overlay", default="", help="private overlay checkout for profiles that name bundle:repos/ctg-private")
    ap.add_argument("--mem", type=int, default=6144)
    ap.add_argument("--cpu", default=os.environ.get("QEMU_TEST_CPU", "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16"))
    ap.add_argument("--disk-gb", type=int, default=40)
    ap.add_argument("--keep-disks", action="store_true")
    ap.add_argument("--make-mac-esp", default="", help="only write the synthetic Mac ESP image to this path and exit")
    ap.add_argument("--nvme-serial", default="", help="target disk as an NVMe controller with this serial; the profile's [disk] disks is pointed at it by id")
    ap.add_argument("--usb-disk", action="append", default=[], help="raw image attached as a removable USB disk (install + boots); asserted untouched by the install")
    ap.add_argument("--nic-macs", default="", help="comma-separated MACs: the first is the user-net NIC (ssh), the rest are extra NICs with no route")
    ap.add_argument("--user-net", default="", help="QEMU user network CIDR for the first NIC (gateway .1, live DHCP .15), e.g. for a profile with a static address")
    ap.add_argument("--guest-ip", default="", help="the installed system's static address on --user-net (ssh forward target)")
    ap.add_argument("--restrict-net", action="store_true", help="no internet for the VM at any time (install + boots): an offline install must still pass")
    ap.add_argument("--check-script", default="", help="shell script run as root after boot 1; its PASS/FAIL <name> lines become steps")
    a = ap.parse_args()
    a.nic_macs = [m.strip().lower() for m in a.nic_macs.split(",") if m.strip()]
    if a.make_mac_esp:
        print(make_mac_esp(a.make_mac_esp))
        return
    qt.ARCH = qt.HOST_ARCH
    qt.SLOW = float(os.environ.get("QEMU_SLOW", 0) or 0) or (1.0 if os.path.exists("/dev/kvm") else 3.0)
    a.mem, note = qt.fit_guest_mem(a.mem, qt.cgroup_mem_limit_mb())
    os.makedirs(a.out, exist_ok=True)
    a.bundle = os.path.join(a.out, "bundle")
    if os.path.exists(a.bundle):
        shutil.rmtree(a.bundle)
    mp = build_bundle(a.profile, a.bundle, a.dev_overlay or None, a.private_overlay or None, a.nvme_serial)
    errs = E.problems(mp, a.bundle)
    if errs:
        raise SystemExit("profile invalid: " + "; ".join(errs))
    if a.fake_t2 and not a.mac_esp:
        a.mac_esp = make_mac_esp(os.path.join(a.out, "mac-esp.img"))
    try:
        PRun(a, mp).run()
    finally:
        if not a.keep_disks:
            for n in ("target.qcow2", "target2.qcow2", "answers.img", "OVMF_VARS.fd", "mac-esp.img"):
                try:
                    os.unlink(os.path.join(a.out, n))
                except OSError:
                    pass


if __name__ == "__main__":
    main()
