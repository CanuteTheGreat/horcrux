"""The QEMU gate's idea of the installed login text must follow the PRODUCT (gentoo/sys-apps/horcrux-motd), not a copy of it.

Runs the real horcrux-motd script (default port = fresh install, an explicit port = upgraded node) and the real issue.net through
login_text.installed_login_text_ok. Runs in iso-guard (cheap), so a product change of the text fails there, not in a 3.5 h nightly.
Skipped where the product tree is absent (Patronus carries the same common/)."""
import os
import subprocess
import sys
import tempfile
import unittest

COMMON = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, COMMON)
import login_text as LT  # noqa: E402

PKG = os.path.abspath(os.path.join(COMMON, "..", "..", "..", "gentoo", "sys-apps", "horcrux-motd"))


def product_output(web_json=None):
    d = tempfile.mkdtemp()
    osr = os.path.join(d, "os-release")
    open(osr, "w").write('VERSION_ID=0.1.0\nBUILD_ID=202601010000\nVARIANT="Server"\nDOCUMENTATION_URL="https://example.invalid/docs/"\n')
    link = os.path.join(d, "etc/runlevels/default/horcrux-api")
    os.makedirs(os.path.dirname(link)); open(link, "w").close()
    # the guest has a name with a domain (horcrux-t1.test.lan): pin it, a CI container has neither a domain nor a global IPv4 and the motd then prints <this-host>
    stub = os.path.join(d, "bin"); os.makedirs(stub)
    open(os.path.join(stub, "hostname"), "w").write("#!/bin/sh\necho horcrux-t1.test.lan\n"); os.chmod(os.path.join(stub, "hostname"), 0o755)
    env = dict(os.environ, PATH=stub + os.pathsep + os.environ["PATH"], HORCRUX_OS_RELEASE=osr, HORCRUX_API_BIN="/bin/sh", HORCRUX_ROOT=d, HORCRUX_WEB_JSON=os.path.join(d, "web.json"))
    if web_json:
        open(env["HORCRUX_WEB_JSON"], "w").write(web_json)
    motd = subprocess.run(["sh", os.path.join(PKG, "files", "horcrux-motd")], env=env, capture_output=True, text=True, check=True).stdout
    issue = open(os.path.join(PKG, "files", "issue.net")).read()
    return ("MOTD-BEGIN\n" + motd + "MOTD-END\nISSUE-BEGIN\n" + issue + "ISSUE-END\nbanner /etc/issue.net\n"
            "sys-apps/horcrux-motd: /etc/issue.net /usr/libexec/horcrux-motd\n")


@unittest.skipUnless(os.path.isdir(PKG), "no horcrux-motd product tree here")
class FromProduct(unittest.TestCase):
    def test_fresh_install_default_port(self):
        self.assertTrue(LT.installed_login_text_ok(product_output()), product_output())

    def test_upgraded_node_explicit_port(self):
        self.assertTrue(LT.installed_login_text_ok(product_output('{"port": 8006}')), product_output('{"port": 8006}'))

    def test_gate_still_refuses_bad_text(self):
        o = product_output()
        self.assertFalse(LT.installed_login_text_ok(o.replace("Web UI", "Console")))     # address line gone
        self.assertFalse(LT.installed_login_text_ok(o.replace("https://", "http://")))   # not https
        self.assertFalse(LT.installed_login_text_ok(o + "\nInstall to disk"))             # the live medium's text


if __name__ == "__main__":
    unittest.main()
