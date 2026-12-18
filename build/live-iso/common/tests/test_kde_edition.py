"""The KDE Plasma edition (variant kde, package app-misc/horcrux-kde-defaults): public, no autologin, SDDM wired through the installer's desktop profile,
OpenRC and systemd both first-class (the same variant builds both).

Run: python3 -m unittest discover -s build/live-iso/common/tests
These read the Horcrux repo tree; the vendored copy of common/ in Patronus has none of it, so they skip there.
"""
import os
import re
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.join(HERE, "..")
REPO = os.path.abspath(os.path.join(HERE, "..", "..", "..", ".."))
sys.path.insert(0, os.path.join(COMMON, "overlay", "usr", "lib", "live-installer"))
from liveinst import autologin as AL  # noqa: E402
from liveinst import desktop as D  # noqa: E402
from liveinst import initsys as IS  # noqa: E402

VAR = os.path.join(REPO, "build", "live-iso", "project", "variants", "kde")
PKG = os.path.join(REPO, "gentoo", "app-misc", "horcrux-kde-defaults")
WF = os.path.join(REPO, ".forgejo", "workflows")
HAVE = os.path.isdir(VAR) and os.path.isdir(PKG)

BROWSERS = ("www-client/falkon", "www-client/chromium", "www-client/brave-bin", "www-client/google-chrome", "www-client/vivaldi", "kde-apps/konqueror", "www-client/firefox")


def atoms(path):
    out = []
    for line in open(path):
        line = line.split("#")[0].strip()
        if line:
            out.append(re.sub(r"^(openrc|systemd)\?\s+", "", line).split()[0].split("::")[0])
    return out


def ebuild():
    f = sorted(x for x in os.listdir(PKG) if x.endswith(".ebuild"))[-1]
    return open(os.path.join(PKG, f)).read()


def rdepend():
    m = re.search(r'RDEPEND="(.*?)"', ebuild(), re.S)
    return [x.strip() for x in m.group(1).split() if x.strip()]


def read(*p):
    return open(os.path.join(*p)).read()


@unittest.skipUnless(HAVE, "Horcrux repo tree only")
class KdeEdition(unittest.TestCase):
    def test_nothing_personal_in_the_public_edition(self):
        forb = set(atoms(os.path.join(REPO, "build", "live-iso", "project", "public-forbidden.txt")))
        self.assertEqual(sorted(set(atoms(os.path.join(VAR, "packages.txt"))) & forb), [])
        self.assertEqual(sorted(set(re.sub(r"\[.*", "", x) for x in rdepend()) & forb), [])

    def test_edition_sits_on_the_core_and_pulls_sddm_plasma_and_firefox_only(self):
        rd = rdepend()
        self.assertIn("sys-apps/horcrux-core", rd)
        for need in ("kde-plasma/plasma-meta", "kde-plasma/kwin-x11", "gui-apps/sddm", "kde-plasma/kwallet-pam", "www-client/firefox-bin", "net-misc/horcrux-nm-wifi"):
            self.assertIn(need, rd)
        # every fix every install needs lives in the core: none of the core's packages is repeated here
        for moved in ("net-misc/chrony", "net-misc/horcrux-chrony-nm", "sys-apps/horcrux-repo-config", "sys-fs/zfs"):
            self.assertNotIn(moved, rd)
        allatoms = set(re.sub(r"\[.*", "", x) for x in rd) | set(atoms(os.path.join(VAR, "packages.txt")))
        for b in BROWSERS:
            if b != "www-client/firefox":
                self.assertNotIn(b, allatoms)
        for dm in ("gnome-base/gdm", "x11-misc/lightdm"):
            self.assertNotIn(dm, allatoms)

    def test_dependency_strings_are_clean_atoms(self):
        for tok in rdepend():
            self.assertRegex(tok, r"^(!systemd\?|\(|\)|[a-z0-9][a-z0-9+_.-]*/[A-Za-z0-9+_.*-]+(\[[a-z0-9,+_-]+\])?)$", tok)
        self.assertNotRegex(re.search(r'RDEPEND="(.*?)"', ebuild(), re.S).group(1), r"#")

    def test_no_autologin_shipped_and_wayland_default_with_x11_fallback(self):
        for dp, _, fs in os.walk(os.path.join(PKG, "files")):
            for f in fs:
                if "sddm" in dp or f.endswith(".conf"):
                    self.assertEqual(AL._active_lines("/etc/sddm.conf.d/" + f, read(dp, f)), [], os.path.join(dp, f))
        conf = read(PKG, "files", "root", "etc", "sddm.conf.d", "50-horcrux.conf")
        self.assertNotRegex(conf, r"(?mi)^\s*\[Autologin\]")
        self.assertNotRegex(conf, r"(?mi)^\s*User\s*=\s*\S")
        # the greeter's Wayland compositor comes from sddm-gentoo-config[kwin]; the X11 session package is part of the edition
        self.assertIn("gui-apps/sddm-gentoo-config[kwin]", rdepend())
        self.assertIn("kde-plasma/kwin-x11", rdepend())
        self.assertRegex(read(VAR, "portage", "package.use", "kde"), r"(?m)^gui-apps/sddm-gentoo-config kwin$")

    def test_image_markers_say_kde_with_sddm(self):
        d = os.path.join(VAR, "overlay", "usr", "share", "horcrux", "desktop")
        self.assertEqual(read(d, "installed").strip(), "kde")
        self.assertEqual(read(d, "display-manager").strip(), "sddm")
        svc = [s for s, _ in D.parse_services(read(d, "services.list"))]
        for need in ("elogind", "dbus", "NetworkManager", "display-manager"):
            self.assertIn(need, svc)

    def test_release_edition_is_kde(self):
        self.assertIn("sys-apps/horcrux-release kde", read(VAR, "portage", "package.use", "horcrux-release"))
        self.assertIn("sys-apps/horcrux-release kde", read(PKG, "files", "root", "etc", "portage", "package.use", "horcrux-release-edition"))

    def test_both_inits_are_first_class(self):
        df = read(VAR, "Dockerfile")
        self.assertIn("desktop/plasma/systemd", df)
        self.assertIn("23.0/desktop/plasma ", df + " ")
        self.assertNotIn("OpenRC only", df)
        self.assertTrue(os.path.isfile(os.path.join(VAR, "portage", "package.use", "init-openrc")))
        self.assertTrue(os.path.isfile(os.path.join(VAR, "portage", "package.use", "init-systemd")))
        self.assertIn("gui-apps/sddm elogind -systemd", read(VAR, "portage", "package.use", "init-openrc"))
        self.assertIn("gui-apps/sddm systemd -elogind", read(VAR, "portage", "package.use", "init-systemd"))
        self.assertIn("!systemd? ( sys-auth/elogind )", ebuild())

    def test_dockerfile_gates_are_present(self):
        df = read(VAR, "Dockerfile")
        for gate in ("horcrux-kwallet-pam check", "VARIANT_ID=kde", "DisplayServer=wayland", "plasmax11.desktop", "/usr/share/wayland-sessions/plasma.desktop", "public-forbidden.txt",
                     "autologin.audit", "display-manager-init"):
            self.assertIn(gate, df, gate)

    def test_workflows_build_the_kde_variant_on_both_inits(self):
        for init in ("openrc", "systemd"):
            w = read(WF, f"live-iso-kde-{init}-x86_64.yml")
            self.assertRegex(w, r"(?m)^\s+VARIANT: kde$")
            if init == "systemd":
                self.assertRegex(w, r"(?m)^\s+INIT: systemd$")
            else:
                self.assertNotRegex(w, r"(?m)^\s+INIT: systemd$")            # OpenRC is the default
            self.assertIn(f"ci-already-published.sh kde-{init}-x86_64", w)
            self.assertRegex(w, r"RELEASE_SIGNING_KEY: \$\{\{ secrets\.RELEASE_SIGNING_KEY \}\}")
            self.assertIn("workflow_dispatch", w)
            self.assertIn("v*", w)
        n = read(WF, "live-iso-nightly.yml")
        for init in ("openrc", "systemd"):
            self.assertIn(f"kde-{init}-x86_64", n)

    def test_kwallet_pam_script_check_and_fix(self):
        script = os.path.join(PKG, "files", "root", "usr", "libexec", "horcrux-kwallet-pam")
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(r + "/etc/pam.d")
            os.makedirs(r + "/lib64/security")
            open(r + "/lib64/security/pam_kwallet5.so", "w").write("")
            open(r + "/etc/pam.d/sddm", "w").write("auth substack system-login\nsession substack system-login\n")
            open(r + "/etc/pam.d/sddm-autologin", "w").write("auth required pam_env.so\nsession include system-local-login\n")
            run = lambda m: subprocess.run(["sh", script, m, r], capture_output=True, text=True)
            self.assertEqual(run("check").returncode, 1)
            self.assertEqual(run("fix").returncode, 0)
            self.assertEqual(run("check").returncode, 0)
            sess = read(r, "etc", "pam.d", "sddm")
            self.assertGreater(sess.index("auto_start"), sess.index("session substack"))
            first = (read(r, "etc", "pam.d", "sddm"), read(r, "etc", "pam.d", "sddm-autologin"))
            run("fix")
            self.assertEqual(first, (read(r, "etc", "pam.d", "sddm"), read(r, "etc", "pam.d", "sddm-autologin")), "idempotent")
            # the session line before logind is reported
            open(r + "/etc/pam.d/sddm", "w").write("-session optional pam_kwallet5.so auto_start\n-auth optional pam_kwallet5.so\nsession substack system-login\n")
            self.assertEqual(run("check").returncode, 1)
        # Gentoo's own sddm PAM files (gui-apps/sddm) are already right
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(r + "/etc/pam.d")
            os.makedirs(r + "/lib64/security")
            open(r + "/lib64/security/pam_kwallet5.so", "w").write("")
            open(r + "/etc/pam.d/sddm", "w").write("auth substack system-login\n-auth optional pam_kwallet5.so\nsession substack system-login\n-session optional pam_kwallet5.so auto_start\n")
            open(r + "/etc/pam.d/sddm-autologin", "w").write("-auth optional pam_kwallet5.so\nsession include system-local-login\n-session optional pam_kwallet5.so auto_start\n")
            self.assertEqual(subprocess.run(["sh", script, "check", r]).returncode, 0)


class SddmInstaller(unittest.TestCase):
    def test_display_manager_reads_sddm(self):
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(os.path.join(r, "usr/share/horcrux/desktop"))
            open(os.path.join(r, "usr/share/horcrux/desktop/display-manager"), "w").write("sddm\n")
            self.assertEqual(D.display_manager(r), "sddm")

    def test_systemd_target_enables_sddm_and_graphical_target(self):
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(r + "/usr/lib/systemd/system")
            open(r + "/usr/lib/systemd/system/sddm.service", "w").write("")
            os.makedirs(r + "/usr/sbin", exist_ok=True)
            os.symlink("../lib/systemd/systemd", r + "/usr/sbin/init")

            class Inst:
                target = r
                runs = []

                def run(self, cmd, **kw):
                    self.runs.append(cmd)

            i = Inst()
            self.assertEqual(IS.display_manager_unit(r), "sddm.service")
            IS.enable(i, "display-manager")
            self.assertIn(["systemctl", "enable", "sddm.service"], i.runs)
            self.assertIn(["systemctl", "set-default", "graphical.target"], i.runs)

    def test_opt_in_autologin_is_one_well_known_sddm_file_and_scrubbed_by_default(self):
        class Inst:
            def __init__(self, root):
                self.target, self.logs, self.runs = root, [], []

            def write(self, rel, text, append=False):
                p = self.target + rel
                os.makedirs(os.path.dirname(p), exist_ok=True)
                open(p, "a" if append else "w").write(text)

            def run(self, cmd, **kw):
                self.runs.append(cmd)

            def log(self, m):
                self.logs.append(m)

        with tempfile.TemporaryDirectory() as r:
            i = Inst(r)
            AL.enable_sddm(i, "owner")
            self.assertEqual({h[0] for h in AL.audit(r)}, {"/etc/sddm.conf.d/60-horcrux-autologin.conf"})
            self.assertTrue(any(l.startswith("WARNING") for l in i.logs))
            self.assertEqual(AL.scrub(r), ["/etc/sddm.conf.d/60-horcrux-autologin.conf"])
            self.assertEqual(AL.audit(r), [])
            self.assertFalse(os.path.exists(r + "/etc/sddm.conf.d/60-horcrux-autologin.conf"))

    def test_kde_defaults_package_joins_the_installed_world(self):
        src = open(os.path.join(COMMON, "overlay", "usr", "lib", "live-installer", "liveinst", "desktop.py")).read()
        self.assertIn('("app-misc", "horcrux-kde-defaults")', src)


if __name__ == "__main__":
    unittest.main()
