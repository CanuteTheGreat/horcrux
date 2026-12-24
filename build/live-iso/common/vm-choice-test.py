#!/usr/bin/env python3
"""QEMU test: the desktop installer's "Run virtual machines on this computer" box, and the Horcrux Console client.

  vm-choice-test.py --iso horcrux-<edition>-<init>-....iso --out DIR --box on|off|old

  --box on   the box ticked  ([desktop] run_vms = true): libvirtd, horcrux-api, horcrux-guests, horcrux-ha-fence enabled and running (OpenRC or systemd,
             from the ISO's name), the web page answers on 443 and the installed user can log in to it, the user is in horcrux-admin, a test VM starts,
             `horcrux-vm-host off` leaves that running VM alone, `on` turns it back, the choice survives a reboot, the login text shows the address;
             Horcrux Console opens in the desktop session with THIS machine pre-filled and logs in to the manager (certificate pinned by fingerprint).
  --box off  the box unticked ([desktop] run_vms = false): none of those services enabled or running, nothing on 443/80/8006, the user is NOT in
             horcrux-admin, the login text says "off" and names the command; survives a reboot; `horcrux-vm-host on` then turns it on (web login works)
             and `off --yes` turns it off again (nothing listens); Horcrux Console opens and listens on nothing.
  --box old  an OLD answer file (no run_vms key at all): installs and behaves like --box off.
Autologin is switched on in the test's answer file only so that the desktop session (and the client window) exists without typing at the greeter.
Evidence (result.json, screenshots) in --out; exit 0 = all steps passed.
"""
import argparse, importlib.util, json, os, re, subprocess, sys, time, types

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("zet", os.path.join(HERE, "zfs-enc-test.py"))
zet = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(zet)
qt = zet.qt
init_cmds = qt.init_cmds

USER = "owner"
USER_PW = zet.USER_PW
VM_SERVICES = ("libvirtd", "horcrux-api", "horcrux-guests", "horcrux-ha-fence")
DOMAIN_XML = ("<domain type='qemu'><name>hxc-test</name><memory unit='MiB'>64</memory><vcpu>1</vcpu>"
              "<os><type arch='x86_64' machine='pc'>hvm</type><boot dev='hd'/></os>"
              "<devices><graphics type='vnc' port='-1' autoport='yes'/></devices></domain>")


class VRun(zet.ZRun):
    def __init__(self, a):
        z = types.SimpleNamespace(**vars(a))
        z.fs, z.desktop, z.server, z.rtc_base, z.t2, z.hibernate = "ext4", True, False, "", "no", False
        z.ssh_unlock, z.fake_t2, z.expect_t2_refusal, z.public, z.de = False, False, False, False, a.de
        z.hibernate_mem = a.mem
        super().__init__(z)
        self.box = a.box

    # --- answers: a desktop install on ext4, autologin for the harness, the box as asked
    def toml(self, pubkey, pwhash):
        t = ["[global]", 'keyboard = "us"', 'timezone = "UTC"', 'hostname = "vmchoice.test.lan"', 'email = "ops@example.test"',
             f'root_password_hash = "{pwhash}"', f'ssh_keys = ["{pubkey}"]', "ssh_password_auth = false", 't2 = "no"', 'install_type = "desktop"', ""]
        if self.box in ("on", "off"):
            t += ["[desktop]", f"run_vms = {'true' if self.box == 'on' else 'false'}", ""]     # "old": no such key at all
        t += ["[disk]", 'filesystem = "ext4"', 'disks = ["/dev/vda"]', "", "[network.management]", 'mode = "dhcp"', ""]
        uh = subprocess.check_output(["openssl", "passwd", "-6", "-salt", "qemuuser1", USER_PW]).decode().strip()
        t += ["[user]", f'name = "{USER}"', f'password_hash = "{uh}"', "autologin = true", ""]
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
        toml = self.toml(self.pub, pwhash)
        qt.make_answer_image(self.answers, "horcrux", toml)
        open(f"{a.out}/answers.toml.txt", "w").write(re.sub(r"ssh-ed25519 \S+", "ssh-ed25519 KEY", toml))
        self.step("answer-file-built", True, f"box={self.box} ({'no run_vms key: an old answer file' if self.box == 'old' else 'run_vms in [desktop]'}), init={self.a.init}, de={self.de}")
        self.phase1(nvars)
        self.boot(nvars)
        self.res["ok"] = not getattr(self, "failed", [])
        json.dump(self.res, open(f"{a.out}/result.json", "w"), indent=1)
        if getattr(self, "failed", []):
            print("FAILED STEPS:", ", ".join(self.failed))
            sys.exit(1)
        print(f"ALL PASS vm-choice box={self.box} de={self.de} init={self.a.init}")

    # --- the installed system
    def boot(self, nvars):
        a = self.z
        qt.pflash_vars(nvars)
        vm = qt.VM("2-boot1", self.qemu_args(None, True, nvars), a.out)
        try:
            self.step("boot1-ssh", self.wait_ssh(600), "installed system is up (ext4, no passphrase)")
            self.session = None
            self.inject_scripts()
            rc, o = self.sh("cat /proc/1/comm; [ -d /run/systemd/system ] && echo SYSTEMD || echo NOT-SYSTEMD")
            self.step(f"init-is-{self.a.init}", ("SYSTEMD" in o.split()) == (self.a.init == "systemd") and "NOT-SYSTEMD" not in o.split() if self.a.init == "systemd" else "NOT-SYSTEMD" in o.split(),
                      "PID 1: " + o.strip().replace("\n", " "))
            self.state_checks("first-boot")
            if self.box == "on":
                self.on_checks()
            self.client_checks(vm)
            if self.box == "on":
                self.off_keeps_guests()
            else:
                self.turn_on_then_off()
            self.sh("sync; reboot", timeout=15)
            t = time.time()
            while vm.alive() and time.time() - t < 90:
                time.sleep(1)
            if vm.alive():
                vm.p.kill()
            # reboot: the same disk again; the choice must still hold
            qt.pflash_vars(nvars)
            vm = qt.VM("3-boot2", self.qemu_args(None, True, nvars), a.out)
            self.step("boot2-ssh-after-reboot", self.wait_ssh(600), "rebooted")
            self.state_checks("after-reboot")
        finally:
            if vm.alive():
                vm.p.kill()

    def inject_scripts(self):
        """the two packaged scripts of THIS branch (horcrux-core's horcrux-vm-host, horcrux-motd's login text) replace the copies in the tested image, so a
        run on a remastered nightly judges the branch's current files (the real image gets them from the packages it is built with)"""
        repo = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
        ok = []
        for rel, dest in (("gentoo/sys-apps/horcrux-core/files/horcrux-vm-host", "/usr/sbin/horcrux-vm-host"), ("gentoo/sys-apps/horcrux-motd/files/horcrux-motd", "/usr/libexec/horcrux-motd")):
            local = os.path.join(repo, rel)
            if os.path.exists(local):
                ok.append(qt.ssh_put(qt.FWD_SSH, self.key, local, dest)[0] == 0)
                self.sh(f"chmod 755 {dest}")
        self.step("branch-scripts-in-place", bool(ok) and all(ok), "horcrux-vm-host + horcrux-motd of this branch copied over the image's copies")

    def listening(self):
        rc, o = self.sh("ss -ltnpH 2>&1")
        return o

    def state_checks(self, tag):
        on = self.box == "on"
        rc, o = self.sh_until(init_cmds.enabled_list_sh(), lambda x: "NetworkManager" in x, f"enabled-{tag}")
        en = {s for s in VM_SERVICES if re.search(r"(^|[\s/])" + re.escape(s) + r"(\.service)?(\s|$)", o)}
        self.step(f"vm-services-{'enabled' if on else 'not-enabled'}-{tag}", (en == set(VM_SERVICES)) if on else not en,
                  f"enabled among the four: {sorted(en) or 'none'}")
        rc, o = self.sh_until(init_cmds.running_list_sh("libvirtd|horcrux-api|horcrux-guests|horcrux-ha-fence"),
                              lambda x: (not on) or "horcrux-api" in x, f"running-{tag}", tries=6, pause=15)
        run = {s for s in VM_SERVICES if s in o}
        if on:
            self.step(f"manager-and-libvirtd-running-{tag}", {"libvirtd", "horcrux-api"} <= run, f"running: {sorted(run)}")
        else:
            self.step(f"manager-and-libvirtd-not-running-{tag}", not run, f"running: {sorted(run) or 'none'}")
        ls = self.listening()
        web = re.findall(r":(443|80|8006)\s", ls)
        mgr = [l for l in ls.splitlines() if re.search(r"horcrux|libvirt|qemu", l)]
        if on:
            self.step(f"web-page-listens-443-{tag}", "443" in web, f"listeners {sorted(set(web))}")
        else:
            self.step(f"nothing-listens-for-the-manager-{tag}", not web and not mgr, f"web ports {sorted(set(web)) or 'none'}; manager sockets {len(mgr)}; all listeners: "
                      + " ".join(sorted({l.split()[3] for l in ls.splitlines() if len(l.split()) > 3})))
        rc, o = self.sh(f"cat /etc/horcrux/vm-host 2>&1; id -nG {USER}; horcrux-vm-host status 2>&1; /usr/libexec/horcrux-motd 2>&1 | sed -n 2,8p")
        lines = o.splitlines()
        self.step(f"choice-recorded-{tag}", lines and lines[0].strip() == ("on" if on else "off"), (lines[0] if lines else "")[:20])
        groups = lines[1].split() if len(lines) > 1 else []
        # `horcrux-vm-host off` never edits accounts: a user added by a later `on` stays in the group (nothing listens while the manager is off)
        want = on or getattr(self, "group_kept", False)
        self.step(f"horcrux-admin-membership-{tag}", ("horcrux-admin" in groups) == want, f"{USER} groups: {' '.join(groups)}")
        txt = "\n".join(lines[2:])
        if on:
            self.step(f"status-and-login-text-show-on-and-address-{tag}", re.search(r"ON\s+web page: https://", txt) and "Web UI" in txt and "hypervisor" in txt, txt.replace("\n", " | ")[:260])
        else:
            self.step(f"status-and-login-text-show-off-and-the-command-{tag}", "off" in txt and "sudo horcrux-vm-host on" in txt and "Web UI" not in txt, txt.replace("\n", " | ")[:260])
        rc, o = self.sh("test -x /usr/bin/horcrux-console && echo BIN; test -s /usr/share/applications/horcrux-console.desktop && echo MENU; "
                        "ls /usr/share/icons/hicolor/*/apps/horcrux-console.png | wc -l; pgrep -x horcrux-console | wc -l")
        n = o.split()
        self.step(f"console-client-installed-menu-icon-{tag}", "BIN" in n and "MENU" in n and int(n[-2]) >= 3, " ".join(n))

    def on_checks(self):
        sc, code, body = qt.http(qt.FWD_WEB, "/")
        self.step("web-page-answers-200", code == 200 and b"<" in body, f"/ -> {code}")
        bad = self.login_code("definitely-not-the-password-1")
        good = self.login_code(USER_PW)
        self.step("web-login-with-the-installed-user", good == 200 and bad == 401, f"right password -> {good}, wrong -> {bad}")
        rc, o = self.sh(f"cat > /tmp/hxc.xml <<'X'\n{DOMAIN_XML}\nX\nvirsh -c qemu:///system define /tmp/hxc.xml 2>&1 && virsh -c qemu:///system start hxc-test 2>&1; sleep 6; virsh -c qemu:///system domstate hxc-test 2>&1", timeout=120)
        self.step("test-vm-started", o.strip().endswith("running"), o.strip().replace("\n", " | ")[-160:])

    def login_code(self, pw):
        sc, code, resp = qt.http(qt.FWD_WEB, "/api/auth/login", "POST", {"username": USER, "password": pw}, timeout=40)
        return code

    def off_keeps_guests(self):
        rc, o = self.sh("horcrux-vm-host off </dev/null 2>&1; virsh -c qemu:///system domstate hxc-test 2>&1; horcrux-vm-host status", timeout=90)
        self.step("off-with-a-running-guest-stops-nothing", "left running" in o and "running" in o.split("left running")[-1] and "off" in o.splitlines()[-1], o.strip().replace("\n", " | ")[-300:])
        rc, o = self.sh_until(init_cmds.running_list_sh("horcrux-api|libvirtd"), lambda x: "horcrux-api" in x and "libvirtd" in x, "still-up", tries=2, pause=5)
        self.step("services-still-running-guest-not-orphaned", "horcrux-api" in o and "libvirtd" in o, o.strip().replace("\n", " ")[:120])
        rc, o = self.sh("horcrux-vm-host on 2>&1 | tail -3; horcrux-vm-host status", timeout=120)
        self.step("on-again-after-off", re.search(r"ON\s+web page", o) is not None, o.strip().replace("\n", " | ")[-200:])
        rc, o = self.sh("virsh -c qemu:///system destroy hxc-test 2>&1; virsh -c qemu:///system undefine hxc-test 2>&1", timeout=60)

    def turn_on_then_off(self):
        rc, o = self.sh("horcrux-vm-host on --user %s 2>&1 | tail -4" % USER, timeout=180)
        self.step("later-on-command-works", "ON" in o and "could not start" not in o, o.strip().replace("\n", " | ")[-200:])
        end, code = time.time() + qt.T(240), 0
        while time.time() < end:
            code = self.login_code(USER_PW)
            if code == 200:
                break
            time.sleep(6)
        self.step("later-on-web-login-works", code == 200, f"login -> {code}")
        rc, o = self.sh("id -nG %s" % USER)
        self.step("later-on-user-in-horcrux-admin", "horcrux-admin" in o.split(), o.strip())
        self.group_kept = True
        rc, o = self.sh("horcrux-vm-host off --yes 2>&1 | tail -3; sleep 5; horcrux-vm-host status", timeout=180)
        self.step("later-off-command-works", "off" in o.splitlines()[-1], o.strip().replace("\n", " | ")[-200:])
        ls = self.listening()
        self.step("later-off-nothing-listens", not re.findall(r":(443|80|8006)\s", ls), "no web port")

    # --- Horcrux Console in the desktop session
    def session_env(self):
        """env of the logged-in desktop session (autologin): from a session process of the user"""
        pat = {"kde": "plasmashell|kwin_wayland|startplasma", "xfce": "xfce4-session|xfwm4"}.get(self.de, "gnome-shell")
        end = time.time() + qt.T(420)
        while time.time() < end:
            rc, o = self.sh(f"pid=$(pgrep -u {USER} -n -f '{pat}' | head -1); [ -n \"$pid\" ] && tr '\\0' '\\n' < /proc/$pid/environ | grep -E "
                            f"'^(DISPLAY|WAYLAND_DISPLAY|XDG_RUNTIME_DIR|XAUTHORITY|DBUS_SESSION_BUS_ADDRESS|XDG_SESSION_TYPE|HOME)=' ; echo PID=$pid")
            env = dict(l.split("=", 1) for l in o.splitlines() if "=" in l and not l.startswith("PID="))
            if env.get("XDG_RUNTIME_DIR") and (env.get("DISPLAY") or env.get("WAYLAND_DISPLAY")):
                return env
            time.sleep(8)
        return None

    def client_checks(self, vm):
        env = self.session_env()
        self.step("desktop-session-up-for-the-client", bool(env), str(env)[:200] if env else "no session process for the autologin user")
        if not env:
            qt.dm_diag(self.sh, {"xfce": "lightdm", "kde": "sddm"}.get(self.de, "gdm"))
            return
        time.sleep(20)                       # the session settles (panel, wallpaper) so the client window is the thing on screen
        exports = " ".join(f"{k}={v}" for k, v in env.items())
        rc, o = self.sh(f"runuser -u {USER} -- env {exports} sh -c 'setsid horcrux-console >/tmp/hxc-console.log 2>&1 </dev/null & echo started'", timeout=60)
        time.sleep(25)
        rc, o = self.sh("pgrep -x horcrux-console >/dev/null && echo ALIVE; tail -5 /tmp/hxc-console.log; ss -ltnpH | grep -c horcrux-console")
        self.step("console-client-window-opens", "ALIVE" in o, o.strip().replace("\n", " | ")[:260])
        vm.shot(f"console-{self.de}-{self.box}")
        rc, o = self.sh("ss -ltnpuH | grep -c horcrux-console")
        self.step("console-client-listens-on-nothing", o.strip().splitlines()[-1] == "0", f"listeners owned by it: {o.strip()}")
        if self.box == "on":
            rc, o = self.sh(f"cat /home/{USER}/.config/horcrux/recent.toml 2>&1")
            self.step("console-client-offers-this-machine", 'node = "https://localhost/"' in o and f'user = "{USER}"' in o and "[trusted]" in o and "sha" not in o.lower(), o.strip().replace("\n", " | ")[:200])
            self.connect_check()
        rc, o = self.sh("pkill -x horcrux-console; sleep 2; pgrep -x horcrux-console | wc -l")
        self.sh("rm -f /tmp/hxc-console.log")

    def connect_check(self):
        """the client logs in to the manager of this very machine; the certificate is pinned by fingerprint, never skipped"""
        rc, o = self.sh("openssl s_client -connect 127.0.0.1:443 </dev/null 2>/dev/null | openssl x509 -noout -fingerprint -sha256 | cut -d= -f2")
        fp = o.strip().splitlines()[-1] if o.strip() else ""
        rc, o = self.sh(f"HORCRUX_PASSWORD='{USER_PW}' runuser -u {USER} -- env HORCRUX_PASSWORD='{USER_PW}' horcrux-console --node https://localhost --user {USER} "
                        f"--vm 100 --cert-sha256 '{fp}' --list-sessions 2>&1 | tail -3", timeout=90)
        # logged in = the API answered after the login (an empty session list, or an error about the VM, never a TLS/login error)
        tls_or_login = re.search(r"certificate|tls|401|login failed|unauthor|refused|handshake", o, re.I)
        self.step("console-client-connects-and-logs-in-to-the-test-server", bool(fp) and not tls_or_login, f"fp={fp[:23]}.. -> {o.strip()[-200:]}")
        rc, o = self.sh(f"HORCRUX_PASSWORD='{USER_PW}' runuser -u {USER} -- env HORCRUX_PASSWORD='{USER_PW}' horcrux-console --node https://localhost --user {USER} "
                        f"--vm 100 --cert-sha256 '{'00' * 32}' --list-sessions 2>&1 | tail -2", timeout=90)
        self.step("console-client-refuses-a-wrong-certificate", bool(re.search(r"certificate|fingerprint|tls|mismatch|trust", o, re.I)), o.strip()[-200:])


def main():
    qt.arm_deadline()
    ap = argparse.ArgumentParser()
    ap.add_argument("--iso", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--box", choices=["on", "off", "old"], required=True)
    ap.add_argument("--de", choices=["", "gnome", "xfce", "kde"], default="")
    ap.add_argument("--init", choices=["openrc", "systemd"], default="")
    ap.add_argument("--mem", type=int, default=6144)
    ap.add_argument("--cpu", default=os.environ.get("QEMU_TEST_CPU", "qemu64,+ssse3,+sse4.1,+sse4.2,+popcnt,+cx16"))
    ap.add_argument("--disk-gb", type=int, default=24)
    ap.add_argument("--keep-disks", action="store_true")
    a = ap.parse_args()
    a.de = a.de or next((d for d in ("xfce", "kde") if f"-{d}-" in os.path.basename(a.iso)), "gnome")
    a.init = a.init or ("systemd" if "systemd" in os.path.basename(a.iso) else "openrc")
    qt.ARCH = qt.HOST_ARCH
    qt.SLOW = float(os.environ.get("QEMU_SLOW", 0) or 0) or (1.0 if os.path.exists("/dev/kvm") else 3.0)
    a.mem, note = qt.fit_guest_mem(a.mem, qt.cgroup_mem_limit_mb())
    if note:
        print("NOTE " + note, flush=True)
    try:
        VRun(a).run()
    finally:
        if not a.keep_disks:
            for n in ("target.qcow2", "target2.qcow2", "answers.img", "OVMF_VARS.fd"):
                try:
                    os.unlink(os.path.join(a.out, n))
                except OSError:
                    pass


if __name__ == "__main__":
    main()
