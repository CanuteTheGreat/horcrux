"""Desktop editions: the checkbox "Run virtual machines on this computer" (unticked by default), its answer-file key, the services it
switches (OpenRC and systemd), the web administrator group, the pre-filled Horcrux Console server, and that servers are untouched."""
import os
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.join(HERE, "..")
sys.path.insert(0, os.path.join(COMMON, "overlay", "usr", "lib", "live-installer"))
from liveinst import desktop as D  # noqa: E402
from liveinst import stages as ST  # noqa: E402
from liveinst import system as S  # noqa: E402

PROFILE = {"name": "horcrux", "title": "Horcrux", "filesystems": ["ext4", "xfs", "zfs", "xfs-luks"], "swap_mb": 0, "network_mode": "management",
           "services": ["horcrux-api", "horcrux-ha-fence", "libvirtd", "incus", "dbus", "sshd", "dhcpcd", "chronyd"], "web_scheme": "https", "web_port": 443,
           "default_hostname": "h.localdomain", "services_optional": ["incus", "libvirtd"], "web_auth": "pam"}

OLD_ANSWERS = """
[global]
install_type = "desktop"
hostname = "box.localdomain"
root_password_hash = "$6$x$y"
[user]
name = "alice"
password_hash = "$6$x$y"
[disk]
filesystem = "ext4"
"""


def answers(text):
    with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as f:
        f.write(text)
    try:
        return S.config_from_answers(PROFILE, f.name)
    finally:
        os.unlink(f.name)


class FakeInst:
    def __init__(self, root, c, init):
        self.target, self.c, self.logs, self.runs, self.p = root, c, [], [], PROFILE
        if init == "systemd":
            os.makedirs(root + "/usr/lib/systemd/system", exist_ok=True)
            os.makedirs(root + "/usr/sbin", exist_ok=True)
            os.symlink("../lib/systemd/systemd", root + "/usr/sbin/init")
            for s in D.VM_SERVICES:
                open(f"{root}/usr/lib/systemd/system/{s}.service", "w").close()
        else:
            os.makedirs(root + "/etc/init.d", exist_ok=True)
            for s in D.VM_SERVICES:
                open(f"{root}/etc/init.d/{s}", "w").close()

    def write(self, rel, text, mode=0o644, append=False):
        p = self.target + rel
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "a" if append else "w") as f:
            f.write(text)

    def run(self, cmd, **kw):
        self.runs.append(cmd)

    def log(self, m):
        self.logs.append(m)


class AnswerFile(unittest.TestCase):
    def test_old_answer_file_without_the_key_works_and_the_manager_stays_off(self):
        c = answers(OLD_ANSWERS)
        self.assertIs(c["run_vms"], False)
        self.assertEqual(c["install_type"], "desktop")
        self.assertEqual(c["user_name"], "alice")
        self.assertEqual(set(D.vm_services_held_back(c)), set(D.VM_SERVICES))

    def test_key_true_and_false(self):
        self.assertIs(answers(OLD_ANSWERS + "[desktop]\nrun_vms = true\n")["run_vms"], True)
        self.assertIs(answers(OLD_ANSWERS + "[desktop]\nrun_vms = false\n")["run_vms"], False)
        # a string is not a yes: only a real TOML true turns it on
        self.assertIs(answers(OLD_ANSWERS + '[desktop]\nrun_vms = "yes"\n')["run_vms"], False)

    def test_default_config_is_off(self):
        self.assertIs(S.default_config(PROFILE)["run_vms"], False)


class Services(unittest.TestCase):
    def test_desktop_unticked_holds_back_exactly_the_vm_services(self):
        c = {"install_type": "desktop", "run_vms": False}
        self.assertEqual(set(D.vm_services_held_back(c)), {"libvirtd", "horcrux-api", "horcrux-guests", "horcrux-ha-fence"})
        self.assertEqual(D.vm_services_held_back({"install_type": "desktop", "run_vms": True}), ())

    def test_server_never_holds_anything_back(self):
        self.assertEqual(D.vm_services_held_back({"install_type": "server", "run_vms": False}), ())
        self.assertEqual(D.vm_services_held_back({}), ())

    def test_services_page_does_not_list_the_vm_services_on_a_desktop(self):
        st = ST.ServicesStage()
        off = st.required(PROFILE, True, {"run_vms": False})
        self.assertNotIn("horcrux-api", off)
        self.assertNotIn("libvirtd", off)
        self.assertIn("chronyd", off)
        on = st.required(PROFILE, True, {"run_vms": True})
        self.assertIn("horcrux-api", on)
        self.assertNotIn("libvirtd", st.optional(PROFILE, True))      # the box owns libvirtd on a desktop
        self.assertIn("libvirtd", st.optional(PROFILE, False))        # a server keeps its optional list
        self.assertIn("horcrux-api", st.required(PROFILE, False))

    def test_apply_ticked_enables_all_unticked_disables_all_on_both_inits(self):
        for init in ("openrc", "systemd"):
            for on in (True, False):
                with tempfile.TemporaryDirectory() as r:
                    i = FakeInst(r, {"run_vms": on, "user_name": "alice", "install_type": "desktop"}, init)
                    D.apply_vm_choice(i)
                    verb = ("enable" if on else "disable") if init == "systemd" else ("add" if on else "del")
                    for s in D.VM_SERVICES:
                        want = ["systemctl", verb, s + ".service"] if init == "systemd" else ["rc-update", verb, s, "default"]
                        self.assertIn(want, i.runs, (init, on, s))
                    self.assertEqual(open(r + "/etc/horcrux/vm-host").read().strip(), "on" if on else "off")
                    cfg = r + "/home/alice/.config/horcrux/recent.toml"
                    self.assertEqual(os.path.exists(cfg), on)

    def test_a_service_the_image_lacks_is_skipped(self):
        with tempfile.TemporaryDirectory() as r:
            i = FakeInst(r, {"run_vms": True, "user_name": "alice"}, "openrc")
            os.remove(r + "/etc/init.d/horcrux-ha-fence")
            D.apply_vm_choice(i)
            self.assertNotIn(["rc-update", "add", "horcrux-ha-fence", "default"], i.runs)
            self.assertIn(["rc-update", "add", "horcrux-api", "default"], i.runs)


class Console(unittest.TestCase):
    def test_ticked_prefills_this_machine_and_pins_nothing(self):
        import tomllib
        with tempfile.TemporaryDirectory() as r:
            i = FakeInst(r, {"run_vms": True, "user_name": "alice"}, "openrc")
            D.apply_vm_choice(i)
            t = tomllib.load(open(r + "/home/alice/.config/horcrux/recent.toml", "rb"))
            self.assertEqual(t["node"], "https://localhost/")
            self.assertEqual(t["user"], "alice")
            self.assertEqual(t["trusted"], {})                      # the certificate check is not weakened: no pre-trusted fingerprint
            self.assertIn(["chown", "-R", "alice:alice", "/home/alice/.config/horcrux"], i.runs)


REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
VARIANTS = os.path.join(REPO, "build", "live-iso", "project", "variants")


@unittest.skipUnless(os.path.isdir(VARIANTS), "needs the Horcrux repo tree")
class NativeClient(unittest.TestCase):
    ATOM = "app-emulation/horcrux-console-bin"

    def test_every_desktop_edition_installs_it_with_a_gate(self):
        for v in ("gnome-light", "kde", "xfce"):
            t = open(os.path.join(VARIANTS, v, "Dockerfile")).read()
            line = next(l for l in t.splitlines() if "--select" in l and "-defaults" in l)
            self.assertIn(self.ATOM, line, v)
            self.assertIn("/usr/share/applications/horcrux-console.desktop", t, v)        # menu entry
            self.assertIn("icons/hicolor", t, v)                                         # icon

    def test_servers_and_the_core_never_get_it(self):
        for v in ("core",):
            self.assertNotIn("horcrux-console", open(os.path.join(VARIANTS, v, "Dockerfile")).read())
        for v in os.listdir(VARIANTS):
            if v in ("gnome-light", "desktop", "kde", "xfce", "gnome", "surface", "surface-kernel", "t2"):
                continue
            for dp, _d, fs in os.walk(os.path.join(VARIANTS, v)):
                for f in fs:
                    if f in ("Dockerfile", "packages.txt"):
                        self.assertNotIn("horcrux-console-bin", open(os.path.join(dp, f)).read(), os.path.join(dp, f))

    def test_existing_installs_are_not_changed_by_the_edition_packages(self):
        # the edition defaults packages must not depend on it: an installed desktop only gets the client when its owner installs it
        for d in ("gnome-extra/horcrux-gnome-defaults", "app-misc/horcrux-xfce-defaults", "app-misc/horcrux-kde-defaults"):
            p = os.path.join(REPO, "gentoo", d)
            for e in os.listdir(p):
                if e.endswith(".ebuild"):
                    self.assertNotIn("horcrux-console", open(os.path.join(p, e)).read(), os.path.join(p, e))

    def test_installer_keeps_it_in_world_for_new_desktop_installs(self):
        self.assertIn('("app-emulation", "horcrux-console-bin")', open(D.__file__).read())


class Page(unittest.TestCase):
    def setUp(self):
        self._v = D.available
        D.available = lambda root="/": True

    def tearDown(self):
        D.available = self._v

    def ctx(self, **kw):
        c = S.default_config(PROFILE)
        c.update(install_type="desktop", user_name="alice", user_fullname="Alice", **kw)
        return ST.Ctx(PROFILE, c) if hasattr(ST, "Ctx") else None

    def test_checkbox_is_there_unticked_with_one_plain_line(self):
        ctx = self.ctx()
        f = {x.key: x for x in ST.GnomeStage().fields(ctx)}
        self.assertEqual(f["vms"].kind, "check")
        self.assertEqual(f["vms"].label if hasattr(f["vms"], "label") else f["vms"].title, "Run virtual machines on this computer")
        self.assertFalse(f["vms"].value)
        self.assertIn("web page", f["vmsinfo"].label if hasattr(f["vmsinfo"], "label") else f["vmsinfo"].title)

    def test_commit_stores_the_choice_and_plan_names_it(self):
        ctx = self.ctx()
        st = ST.GnomeStage()
        st.commit(ctx, {"user": "alice", "full": "", "pw": "x", "pw2": "x", "auto": False, "vms": True})
        self.assertIs(ctx.c["run_vms"], True)
        self.assertIn("ON", " ".join(st.plan(ctx)))
        st.commit(ctx, {"user": "alice", "full": "", "pw": "x", "pw2": "x", "auto": False, "vms": False})
        self.assertIn("off", " ".join(st.plan(ctx)))

    def test_missing_virtualization_is_said_next_to_the_box_and_still_allowed(self):
        orig = D.cpu_virt
        try:
            D.cpu_virt = lambda: (False, "no virtualization here")
            f = {x.key: x for x in ST.GnomeStage().fields(self.ctx())}
            self.assertIn("vmswarn", f)
            self.assertEqual(f["vms"].kind, "check")               # still an ordinary, tickable box
            self.assertIsNone(f["vms"].visible)
            D.cpu_virt = lambda: (True, "")
            self.assertNotIn("vmswarn", {x.key: x for x in ST.GnomeStage().fields(self.ctx())})
        finally:
            D.cpu_virt = orig

    def test_cpu_virt_reads_flags(self):
        import builtins
        real = builtins.open
        for flags, kvm, want in (("fpu vmx sse", False, True), ("fpu svm", False, True), ("fpu sse", False, False)):
            def fake(path, *a, **k):
                if path == "/proc/cpuinfo":
                    import io
                    return io.StringIO("processor : 0\nflags\t\t: " + flags + "\n")
                return real(path, *a, **k)
            builtins.open = fake
            real_exists = os.path.exists
            os.path.exists = lambda p: kvm if p == "/dev/kvm" else real_exists(p)
            try:
                import platform
                m = platform.machine
                platform.machine = lambda: "x86_64"
                try:
                    self.assertIs(D.cpu_virt()[0], want, flags)
                finally:
                    platform.machine = m
            finally:
                builtins.open = real
                os.path.exists = real_exists


class Groups(unittest.TestCase):
    def groups(self, on, itype="desktop"):
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(r + "/etc")
            open(r + "/etc/group", "w").write("".join(f"{g}:x:{n}:\n" for n, g in enumerate(D.GROUPS + ["portage"], 10)))
            i = FakeInst(r, {"run_vms": on, "install_type": itype, "user_name": "alice", "user_password": "x" * 14, "user_fullname": "A"}, "openrc")
            D.create_user(i)
            ua = next(c for c in i.runs if c[0] == "useradd")
            return ua[ua.index("-G") + 1].split(",")

    def test_horcrux_admin_only_when_ticked(self):
        self.assertNotIn("horcrux-admin", self.groups(False))
        self.assertIn("horcrux-admin", self.groups(True))
        self.assertIn("wheel", self.groups(False))
        self.assertIn("libvirt", self.groups(False))                # unchanged

    def test_a_server_admin_keeps_horcrux_admin(self):
        self.assertIn("horcrux-admin", self.groups(False, itype="server"))


if __name__ == "__main__":
    unittest.main()


class FinishPage(unittest.TestCase):
    def test_desktop_off_shows_the_choice_and_no_web_address(self):
        from liveinst import app as A
        rows = dict(A.done_head_rows({"install_type": "desktop", "run_vms": False}, "https://x/", {"Login": "l"}))
        self.assertIn("off", rows["Virtual machines"])
        self.assertIn("horcrux-vm-host on", rows["Virtual machines"])
        self.assertNotIn("Web UI", rows)

    def test_desktop_on_shows_the_address(self):
        from liveinst import app as A
        rows = dict(A.done_head_rows({"install_type": "desktop", "run_vms": True, "user_name": "alice"}, "https://x/", {"Login": "l"}))
        self.assertEqual(rows["Web UI"], "https://x/")
        self.assertEqual(rows["Virtual machines"], "ON")

    def test_server_page_is_unchanged(self):
        from liveinst import app as A
        self.assertEqual(A.done_head_rows({"install_type": "server"}, "https://x/", {"Login": "l"}), [("Web UI", "https://x/"), ("Login", "l")])
