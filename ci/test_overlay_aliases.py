"""ci/overlay-aliases.py: a pruned build becomes an alias, the gate refuses an overlay that lost a published build (2026-12-27)."""
import importlib.util
import os
import shutil
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "overlay-aliases.py")
spec = importlib.util.spec_from_file_location("overlay_aliases", SCRIPT)
oa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(oa)

BIN = '''# Copyright 2026 Errant Solutions
EAPI=8

inherit pam systemd

DESCRIPTION="Horcrux manager"
HOMEPAGE="https://example.invalid"
HORCRUX_MANAGER_SHA256_x86_64="%s"
RESTRICT="network-sandbox mirror strip"
LICENSE="GPL-2"
SLOT="0"
KEYWORDS="amd64 arm64 riscv"
IUSE="+lxc san +security"
RDEPEND="
	app-arch/zstd
	security? ( app-containers/grype-bin )
	lxc? ( app-containers/lxc[caps,tools] )
!app-emulation/horcrux
"
BDEPEND="app-arch/zstd net-misc/curl"

src_unpack() { die "this must not be in an alias"; }
src_install() { echo hello; }
'''


def git(d, *a):
    subprocess.run(["git", "-C", d, "-c", "user.name=t", "-c", "user.email=t@t", *a], check=True, capture_output=True)


class Aliases(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.mkdtemp()
        self.g = os.path.join(self.t, "gentoo")
        for p in oa.PACKAGES:
            os.makedirs(os.path.join(self.g, p))
        git(self.t, "init", "-q")

    def tearDown(self):
        shutil.rmtree(self.t)

    def put(self, pkg, v, text=None):
        pn = pkg.split("/")[1]
        with open(os.path.join(self.g, pkg, f"{pn}-{v}.ebuild"), "w") as f:
            f.write(text or BIN % v)

    def commit(self, msg):
        git(self.t, "add", "-A")
        git(self.t, "commit", "-q", "-m", msg, "--allow-empty")

    def test_render_keeps_what_portage_needs_and_nothing_else(self):
        a = oa.render(BIN % "x")
        self.assertTrue(a.startswith("# horcrux-alias"))
        for keep in ('EAPI=8', 'inherit pam systemd', 'IUSE="+lxc san +security"', 'KEYWORDS="amd64 arm64 riscv"', "security? ( app-containers/grype-bin )",
                     "!app-emulation/horcrux", 'BDEPEND="app-arch/zstd net-misc/curl"', "pkg_pretend"):
            self.assertIn(keep, a)
        for gone in ("src_install", "this must not be in an alias", "HORCRUX_MANAGER_SHA256", "RESTRICT", "SRC_URI"):
            self.assertNotIn(gone, a)
        self.assertEqual(oa.render(a), a, "rendering an alias again must not change it")
        subprocess.run(["bash", "-n", "/dev/stdin"], input=a, text=True, check=True)

    def test_gate_is_red_when_a_published_build_lost_its_ebuild_and_green_with_the_alias(self):
        for pkg in oa.PACKAGES:
            self.put(pkg, "0.1.0")
            self.put(pkg, "0.1.0_p202612260008")
            self.put(pkg, "0.1.0_p202612261440")
        self.commit("published")
        for pkg in oa.PACKAGES:  # the old prune: delete
            os.unlink(os.path.join(self.g, pkg, pkg.split("/")[1] + "-0.1.0_p202612260008.ebuild"))
        self.commit("prune")
        r = subprocess.run(["python3", "-I", SCRIPT, "check", self.g, "--repo", self.t], capture_output=True, text=True)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("0.1.0_p202612260008", r.stdout)
        # write brings back the missing ones from the history, the gate turns green
        w = subprocess.run(["python3", "-I", SCRIPT, "write", self.g, "--repo", self.t], capture_output=True, text=True)
        self.assertEqual(w.returncode, 0, w.stderr)
        self.assertIn("wrote 2", w.stdout)
        r = subprocess.run(["python3", "-I", SCRIPT, "check", self.g, "--repo", self.t], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout)
        a = open(os.path.join(self.g, "app-emulation/horcrux-bin/horcrux-bin-0.1.0_p202612260008.ebuild")).read()
        self.assertTrue(oa.is_alias(a))
        self.assertIn('IUSE="+lxc san +security"', a)  # the IUSE of the build as it was, not of today's template

    def test_horizon_prunes_only_old_aliases_and_the_gate_stops_demanding_them(self):
        hz = os.path.join(self.g, "app-emulation/horcrux-bin/alias-horizon")
        for pkg in oa.PACKAGES:
            for v in ("0.1.0", "0.1.0_p202612100000", "0.1.0_p202612200000", "0.2.0_pre202612261742"):
                self.put(pkg, v)
        self.commit("published")
        for pkg in oa.PACKAGES:
            for v in ("0.1.0_p202612100000", "0.1.0_p202612200000"):
                oa.convert(os.path.join(self.g, pkg, pkg.split("/")[1] + "-" + v + ".ebuild"))
        open(hz, "w").write("# horizon\n202612171228\n")
        self.commit("aliases")
        r = subprocess.run(["python3", "-I", SCRIPT, "prune", self.g], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("removed 2 ", r.stdout)  # one old alias per package
        left = sorted(os.listdir(os.path.join(self.g, "app-emulation/horcrux-bin")))
        self.assertNotIn("horcrux-bin-0.1.0_p202612100000.ebuild", left)
        for keep in ("horcrux-bin-0.1.0.ebuild", "horcrux-bin-0.1.0_p202612200000.ebuild", "horcrux-bin-0.2.0_pre202612261742.ebuild"):
            self.assertIn(keep, left)  # newer alias, template and real build are untouched
        # the gate does not demand the pruned one although git history has it
        r = subprocess.run(["python3", "-I", SCRIPT, "check", self.g, "--repo", self.t], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout)
        # without the horizon file the same tree is red again
        os.unlink(hz)
        r = subprocess.run(["python3", "-I", SCRIPT, "check", self.g, "--repo", self.t], capture_output=True, text=True)
        self.assertEqual(r.returncode, 1, r.stdout)
        # a real (non-alias) old ebuild is never removed by prune
        open(hz, "w").write("202701010000\n")
        self.put("app-emulation/horcrux-bin", "0.1.0_p202612010000")
        subprocess.run(["python3", "-I", SCRIPT, "prune", self.g], capture_output=True, text=True)
        self.assertTrue(os.path.exists(os.path.join(self.g, "app-emulation/horcrux-bin/horcrux-bin-0.1.0_p202612010000.ebuild")))

    def test_the_template_and_the_live_ebuild_are_not_builds(self):
        self.put("app-emulation/horcrux-bin", "0.1.0")
        self.put("app-emulation/horcrux-bin", "9999")
        self.commit("x")
        os.unlink(os.path.join(self.g, "app-emulation/horcrux-bin/horcrux-bin-0.1.0.ebuild"))
        os.unlink(os.path.join(self.g, "app-emulation/horcrux-bin/horcrux-bin-9999.ebuild"))
        self.commit("y")
        self.assertEqual(oa.history_versions(self.t, "app-emulation/horcrux-bin"), set())

    def test_a_malformed_alias_is_refused_even_without_history(self):
        self.put("app-emulation/horcrux-bin", "0.1.0_p202612260008", "# horcrux-alias: broken\nEAPI=8\nSRC_URI=\"https://x\"\n")
        r = subprocess.run(["python3", "-I", SCRIPT, "check", self.g, "--repo", os.path.join(self.t, "nogit")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("not a well-formed alias", r.stdout)


if __name__ == "__main__":
    unittest.main()
