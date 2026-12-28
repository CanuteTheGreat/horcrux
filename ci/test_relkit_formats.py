#!/usr/bin/env python3
"""Every format of ci/relkit.py: a dev build is newer than the last release and older than the release it leads up to, judged by the
TARGET's own tool when it is installed (dpkg, rpm, apk, vercmp of pacman, Portage), else by the numeric rule of the format (MSI, DriverVer,
Android). ci/proof-version-formats.sh runs the same chain with every tool in real containers and builds the real packages.
And: no script cuts the version itself (ci/check-version-sources.py), the check detects what it is for.
Run: python3 -m unittest ci/test_relkit_formats.py
"""
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def load(name, fn):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, fn))
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


rk = load("relkit", "relkit.py")
cvs = load("check_version_sources", "check-version-sources.py")
# the chain of Cargo versions in the order users meet them: last published release, its dev line, the release, the next dev line ...
CHAIN = ["0.1.5", "0.2.0-dev", "0.2.0", "0.2.1-dev", "0.2.1", "0.3.0-dev", "0.3.0", "1.0.0-dev", "1.0.0"]


def tuple_of(s):
    return tuple(int(x) for x in s.split("."))


def run(*a):
    return subprocess.run(a, capture_output=True, text=True)


class Formats(unittest.TestCase):
    def pairs(self, fmt):
        return [(rk.FORMATS[fmt](a), rk.FORMATS[fmt](b)) for a, b in zip(CHAIN, CHAIN[1:])]

    def test_numeric_formats_grow(self):
        for fmt in ("msi", "driver"):
            vs = [tuple_of(rk.FORMATS[fmt](v)) for v in CHAIN]
            self.assertEqual(vs, sorted(set(vs)), fmt)
        codes = [int(rk.FORMATS["android-code"](v)) for v in CHAIN]
        self.assertEqual(codes, sorted(set(codes)))
        self.assertGreater(codes[1], 8, "the last published versionCode was 8")
        # an MSI compares its first three fields only
        self.assertEqual(len({tuple_of(rk.fmt_msi(v))[:3] for v in CHAIN}), len(CHAIN))
        self.assertTrue(all(0 <= x < 65536 for v in CHAIN for x in tuple_of(rk.fmt_driver(v))))
        self.assertTrue(all(tuple_of(rk.fmt_msi(v))[0] < 256 and tuple_of(rk.fmt_msi(v))[1] < 256 for v in CHAIN))

    def test_text_shapes(self):
        self.assertEqual(rk.fmt_deb("0.2.0-dev"), "0.2.0~dev")
        self.assertEqual(rk.fmt_rpm("0.2.0"), "0.2.0")
        self.assertEqual(rk.fmt_apk("0.2.0-dev"), "0.2.0_pre")
        self.assertEqual(rk.fmt_apple("0.2.0-dev"), "0.2.0")
        self.assertEqual(rk.fmt_android_name("0.2.0-dev"), "0.2.0-dev")
        self.assertEqual(rk.fmt_image_pv("0.2.0-dev", "202612281330"), "0.2.0_pre202612281330")
        self.assertEqual(rk.fmt_image_pv("0.2.0", "202612281330"), "0.2.0_p202612281330")
        self.assertEqual(rk.fmt_volid("0.2.0-dev"), "HORCRUX_0_2_0_DEV")
        for bad in ("0.2.0-rc1", "0.2", "v0.2.0", "0.2.0-dev_p1", ""):
            with self.assertRaises(ValueError):
                rk.fmt_deb(bad)
        for fmt, f in rk.FORMATS.items():
            for v in CHAIN:
                s = f(v)
                if fmt in ("deb", "rpm", "apk", "pacman", "msi", "driver", "apple", "volid"):
                    self.assertNotIn("-", s, "%s of %s" % (fmt, v))

    @unittest.skipUnless(shutil.which("dpkg"), "no dpkg")
    def test_dpkg(self):
        for a, b in self.pairs("deb"):
            self.assertEqual(run("dpkg", "--compare-versions", a, "lt", b).returncode, 0, "%s < %s" % (a, b))

    @unittest.skipUnless(shutil.which("apk"), "no apk")
    def test_apk(self):
        for a, b in self.pairs("apk"):
            self.assertEqual(run("apk", "version", "-t", a, b).stdout.strip(), "<", "%s < %s" % (a, b))

    @unittest.skipUnless(shutil.which("vercmp"), "no pacman vercmp")
    def test_pacman(self):
        for a, b in self.pairs("pacman"):
            self.assertEqual(run("vercmp", a, b).stdout.strip(), "-1", "%s < %s" % (a, b))

    def test_rpm(self):
        try:
            import rpm
        except ImportError:
            self.skipTest("no rpm python module")
        for a, b in self.pairs("rpm"):
            self.assertEqual(rpm.labelCompare(("0", a, "1"), ("0", b, "1")), -1, "%s < %s" % (a, b))

    def test_portage(self):
        pvs = [rk.fmt_image_pv(v, "202612281330") if v.endswith("-dev") else v for v in CHAIN]
        self.assertEqual(rk.sort_versions(pvs), pvs)
        try:
            from portage.versions import vercmp
        except ImportError:
            return
        for a, b in zip(pvs, pvs[1:]):
            self.assertEqual(vercmp(a, b), -1, "%s < %s" % (a, b))
        # the guest tools image of a release is above its release and below the next dev line
        self.assertEqual(vercmp("0.2.0_p202701010000", "0.2.1_pre202701020000"), -1)

    def test_cli(self):
        r = run(sys.executable, "-I", os.path.join(HERE, "relkit.py"), "format", "deb", "0.2.0-dev")
        self.assertEqual((r.returncode, r.stdout.strip()), (0, "0.2.0~dev"))
        self.assertEqual(run(sys.executable, "-I", os.path.join(HERE, "relkit.py"), "format", "deb", "0.2.0-bogus").returncode, 64)
        self.assertEqual(run(sys.executable, "-I", os.path.join(HERE, "relkit.py"), "format", "nope", "0.2.0").returncode, 64)

    def test_every_format_of_the_real_workspace_version(self):
        v = rk.cargo_version(os.path.join(ROOT, "Cargo.toml"))
        for fmt, f in rk.FORMATS.items():
            f(v)
        rk.fmt_image_pv(v, "202612281330")


class NoScriptCutsTheVersion(unittest.TestCase):
    def test_repository(self):
        bad = cvs.violations(ROOT)
        self.assertEqual(bad, [], "\n".join(bad))

    def test_the_check_sees_what_it_is_for(self):
        with tempfile.TemporaryDirectory() as d:
            files = {}
            for name, body in {
                "a.sh": 'V=$(sed -n \'/^\\[workspace.package\\]/,/^\\[/{s/^version *= *"\\(.*\\)"/\\1/p}\' Cargo.toml)\n',
                "b.sh": "grep '^version = \"' Cargo.toml | head -1\n",
                "c.sh": 'pv=${cargo_ver%-dev}_pre$stamp   # Cargo.toml\n',
                "d.py": 'v = open("Cargo.toml").read().split()[0].removesuffix("-dev")\n',
                "e.sh": 'V=$(python3 -I ci/relkit.py format deb)\n',
            }.items():
                open(os.path.join(d, name), "w").write(body)
                files[name] = name
            got = cvs.violations(d, list(files))
            self.assertEqual(sorted({g.split(":")[0] for g in got}), ["a.sh", "b.sh", "c.sh", "d.py"], got)


if __name__ == "__main__":
    unittest.main()
