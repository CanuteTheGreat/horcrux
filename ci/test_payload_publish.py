"""The payload (ci/payload-publish.sh, .forgejo/workflows/payload-daily.yml): what keeps it from publishing something wrong (2026-12-30)."""
import hashlib
import os
import re
import shutil
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
BIN = os.path.join(ROOT, "gentoo", "app-emulation", "horcrux-bin")
WF = os.path.join(ROOT, ".forgejo", "workflows")


def read(*p):
    with open(os.path.join(ROOT, *p)) as f:
        return f.read()


class Wiring(unittest.TestCase):
    def test_the_script_parses_and_says_what_it_does(self):
        self.assertEqual(subprocess.run(["bash", "-n", os.path.join(HERE, "payload-publish.sh")]).returncode, 0)
        r = subprocess.run(["bash", os.path.join(HERE, "payload-publish.sh")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 64)
        self.assertIn("gate", r.stdout)

    def test_a_red_check_publishes_nothing(self):
        w = read(".forgejo", "workflows", "payload-daily.yml")
        self.assertIn("needs: [gate, build-x86_64, build-aarch64, check]", w)   # publish
        self.assertIn("init: [openrc, systemd]", w)
        self.assertIn("max-parallel: 1", w)
        self.assertIn("payload_update.py", w)
        self.assertNotRegex(w, r"(?m)^  push:")   # never on push: schedule + dispatch only
        self.assertRegex(w, r"(?m)^  schedule:")

    def test_only_the_secrets_of_the_release_jobs(self):
        used = set(re.findall(r"secrets\.([A-Z_]+)", read(".forgejo", "workflows", "payload-daily.yml")))
        self.assertEqual(used, {"GH_RELEASE_TOKEN", "RELEASE_SIGNING_KEY", "GITHUB_TOKEN"})
        # the live-iso release jobs use the same two
        iso = read(".forgejo", "workflows", "live-iso-server-openrc-x86_64.yml")
        for s in ("GH_RELEASE_TOKEN", "RELEASE_SIGNING_KEY"):
            self.assertIn("secrets." + s, iso)

    def test_every_binary_the_package_installs_is_built_and_tarred(self):
        d = read("build", "live-iso", "project", "Dockerfile.app")
        for b in ("horcrux", "horcrux-api", "horcrux-relay", "horcrux-helperd"):
            self.assertIn("/cache/target/release/%s" % b, d)
            self.assertIn("usr/bin/%s" % b, d)
        self.assertIn("-p horcrux-helper", d)
        eb = read("gentoo", "app-emulation", "horcrux-bin", "horcrux-bin-0.1.0.ebuild")
        # what the ebuild installs conditionally on the tarball having it
        for b in re.findall(r"\[\[ -x \$\{S\}/usr/bin/(horcrux-[a-z]+) \]\]", eb):
            self.assertIn("usr/bin/%s" % b, d, "the ebuild expects %s in the tarball" % b)
        self.assertIn("horcrux-helperd", read("ci", "payload-publish.sh"))

    def test_images_do_not_publish_a_competing_manager_tarball(self):
        b = read("build", "live-iso", "build.sh")
        self.assertRegex(b, r'(?s)GITHUB_REF_TYPE:-\}" = tag \]; then\s+mkdir -p "\$OUT/mgr"')

    def test_the_stamp_rule_never_goes_backwards(self):
        s = read("ci", "payload-publish.sh")
        self.assertIn("never publish older", s)
        self.assertIn("is not newer than what is out", s)   # also checked again right before the first upload
        self.assertIn("Security-Fix", s)
        self.assertIn("sign-artifacts.sh", s)
        self.assertIn("ci.yml", s)


@unittest.skipUnless(shutil.which("zstd") and shutil.which("bash") and shutil.which("python3"), "needs zstd, bash")
class BumpAndEbuild(unittest.TestCase):
    def test_bump_immutable_cuts_a_version_that_pins_its_own_asset(self):
        with tempfile.TemporaryDirectory() as w:
            d = os.path.join(w, "app-emulation", "horcrux-bin")
            os.makedirs(d)
            shutil.copy(os.path.join(BIN, "horcrux-bin-0.1.0.ebuild"), d)
            sx, sa = "a" * 64, "b" * 64
            r = subprocess.run(["bash", os.path.join(BIN, "bump-horcrux-bin.sh"), "--dir", d, "--immutable", "--base", "0.2.0", "--stamp", "202612301710",
                                "--sha256-x86_64", sx, "--sha256-aarch64", sa], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            e = open(os.path.join(d, "horcrux-bin-0.2.0_pre202612301710.ebuild")).read()
            self.assertIn('HORCRUX_MANAGER_IMMUTABLE="1"', e)
            self.assertIn('HORCRUX_MANAGER_SHA256_x86_64="%s"' % sx, e)
            # an older stamp is refused: Portage versions only go up
            r = subprocess.run(["bash", os.path.join(BIN, "bump-horcrux-bin.sh"), "--dir", d, "--immutable", "--base", "0.2.0", "--stamp", "202612290000",
                                "--sha256-x86_64", "c" * 64, "--sha256-aarch64", sa], capture_output=True, text=True)
            self.assertEqual(r.returncode, 2, r.stdout + r.stderr)

    def _src_unpack(self, want, immutable):
        eb = read("gentoo", "app-emulation", "horcrux-bin", "horcrux-bin-0.1.0.ebuild")
        m = re.search(r"(?ms)^_tarball_name\(\).*?^src_unpack\(\) \{.*?^\}\n", eb)
        with tempfile.TemporaryDirectory() as w:
            tree = os.path.join(w, "tree")
            for d in ("usr/bin", "usr/share/horcrux/ui"):
                os.makedirs(os.path.join(tree, d))
            for b in ("usr/bin/horcrux-api", "usr/bin/horcrux"):
                open(os.path.join(tree, b), "w").write("#!/bin/sh\n")
                os.chmod(os.path.join(tree, b), 0o755)
            tb = os.path.join(w, "t.tar.zst")
            subprocess.run(["tar", "--zstd", "-cf", tb, "-C", tree, "."], check=True)
            real = hashlib.sha256(open(tb, "rb").read()).hexdigest()
            script = f"""set -u
einfo() {{ echo "einfo: $*"; }}; ewarn() {{ echo "ewarn: $*"; }}; die() {{ echo "die: $*"; exit 1; }}
curl() {{ echo "url: ${{@: -1}}"; while [ $# -gt 1 ]; do [ "$1" = -o ] && out=$2; shift; done; cp {tb} "$out"; }}
uname() {{ echo x86_64; }}
PVR=0.2.0_pre202612301710; PV=0.2.0_pre202612301710; EPREFIX={w}/none; T={w}; WORKDIR={w}/work; S=$WORKDIR/root
HORCRUX_MANAGER_SHA256_x86_64={real if want is None else want}
{'HORCRUX_MANAGER_IMMUTABLE=1' if immutable else ''}
HORCRUX_MANAGER_TARBALL=; HORCRUX_MANAGER_URL=
{m.group(0)}
src_unpack
"""
            return subprocess.run(["bash", "-c", script], capture_output=True, text=True)

    def test_a_payload_version_fetches_its_immutable_asset(self):
        r = self._src_unpack(None, True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("/releases/download/daily/horcrux-manager-0.2.0_pre202612301710-x86_64.tar.zst", r.stdout)
        self.assertNotIn("ewarn", r.stdout)

    def test_a_payload_version_refuses_other_bytes(self):
        r = self._src_unpack("0" * 64, True)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("does not match the checksum", r.stdout)

    def test_an_older_cut_still_installs_a_republished_rolling_asset(self):
        r = self._src_unpack("0" * 64, False)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("ewarn: the daily manager tarball was republished", r.stdout)
        self.assertIn("horcrux-manager-daily-x86_64.tar.zst", r.stdout)


if __name__ == "__main__":
    unittest.main()
