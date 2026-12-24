"""sys-apps/horcrux-motd: dynamic installed-host login text + pre-login banner (no Portage needed)."""
import os
import re
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
PKG = os.path.abspath(os.path.join(HERE, ".."))
F = os.path.join(PKG, "files")
BANNER = "Authorized use only. Activity on this system is logged and monitored."


def run(api=True, web=True, enabled=True, init="openrc"):
    d = tempfile.mkdtemp()
    osr = os.path.join(d, "os-release")
    open(osr, "w").write('VERSION_ID=0.1.0\nBUILD_ID=202601010000\nVARIANT="Server"\nDOCUMENTATION_URL="https://example.invalid/docs/"\n')
    env = dict(os.environ, HORCRUX_OS_RELEASE=osr, HORCRUX_API_BIN=("/bin/sh" if api else "/nonexistent"),
               HORCRUX_WEB_JSON=os.path.join(d, "web.json"), HORCRUX_ROOT=d)
    if enabled:
        link = "etc/runlevels/default/horcrux-api" if init == "openrc" else "etc/systemd/system/multi-user.target.wants/horcrux-api.service"
        os.makedirs(os.path.join(d, os.path.dirname(link)))
        open(os.path.join(d, link), "w").close()
    if web:
        open(env["HORCRUX_WEB_JSON"], "w").write('{"port": 9443, "host": "x"}')
    return subprocess.run(["sh", os.path.join(F, "horcrux-motd")], env=env, capture_output=True, text=True, check=True).stdout


class Motd(unittest.TestCase):
    def test_hypervisor_facts(self):
        o = run()
        self.assertRegex(o, r"Horcrux 0\.1\.0 \(build 202601010000\)")
        self.assertRegex(o, r"Role\s*:\s*hypervisor")
        self.assertRegex(o, r"https://\S+:9443")
        self.assertIn("horcrux --help", o)

    def test_default_port_and_node_role(self):
        self.assertRegex(run(web=False), r"Web UI\s*: https://[^:/\s]+/\n")        # fresh install: 443, no port shown
        o = run(api=False)
        self.assertRegex(o, r"Role\s*:\s*node")
        self.assertNotIn("Web UI", o)

    def test_installed_but_off_says_so_and_names_the_command(self):
        for init in ("openrc", "systemd"):
            o = run(enabled=False, init=init)
            self.assertNotIn("Web UI", o)
            self.assertNotRegex(o, r"Role\s*:\s*hypervisor")
            self.assertIn("sudo horcrux-vm-host on", o)

    def test_enabled_on_systemd_shows_the_address(self):
        o = run(init="systemd")
        self.assertRegex(o, r"Role\s*:\s*hypervisor")
        self.assertIn("Web UI", o)

    def test_no_live_text_no_secrets(self):
        o = run()
        for bad in ("live-installer", "passwordless", "sshd is OFF", "Install to disk", "<this-ip>", "password"):
            self.assertNotIn(bad, o)

    def test_banner_files(self):
        self.assertEqual(open(os.path.join(F, "issue.net")).read().strip(), BANNER)
        self.assertRegex(open(os.path.join(F, "20-horcrux-banner.conf")).read(), r"(?m)^Banner /etc/issue\.net$")

    def test_profile_hook_skips_live_and_noninteractive(self):
        s = open(os.path.join(F, "horcrux-motd.sh")).read()
        self.assertIn("rd.live.image", s)
        self.assertIn("*i*", s)

    def test_ebuild_and_core_dependency(self):
        e = open(os.path.join(PKG, "horcrux-motd-1-r1.ebuild")).read()
        for p in ("/usr/libexec", "profile.d", "sshd_config.d", "issue.d", "pkg_postinst"):
            self.assertIn(p, e)
        core = os.path.join(PKG, "..", "horcrux-core")
        newest = sorted([f for f in os.listdir(core) if f.endswith(".ebuild")], key=lambda f: int(re.search(r"-r(\d+)", f).group(1)))[-1]
        self.assertIn("sys-apps/horcrux-motd", open(os.path.join(core, newest)).read())


if __name__ == "__main__":
    unittest.main()
