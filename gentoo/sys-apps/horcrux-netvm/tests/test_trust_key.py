#!/usr/bin/env python3
"""The host pins the release key at the path the net VM config defaults to; the package must put it there (via the key package) or `netvm image adopt` fails.
Run: python3 -I gentoo/sys-apps/horcrux-netvm/tests/test_trust_key.py"""
import glob
import os
import re
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))))


class TrustKey(unittest.TestCase):
    def test_config_default_path_is_installed_by_the_newest_ebuild(self):
        cfg = open(os.path.join(ROOT, "crates/horcrux-netvm/src/config.rs")).read()
        path = re.search(r'fn d_key\(\) -> PathBuf \{\s*"([^"]+)"', cfg).group(1)
        ebs = sorted(glob.glob(os.path.join(ROOT, "gentoo/sys-apps/horcrux-netvm/horcrux-netvm-*.ebuild")))
        eb = open(ebs[-1]).read()
        self.assertIn("dosym", eb, f"{ebs[-1]} installs nothing at {path}")
        self.assertIn(path, eb)
        self.assertIn("sec-keys/openpgp-keys-errantsolutions", eb)

    def test_the_key_package_carries_the_repository_key(self):
        a = open(os.path.join(ROOT, "keys/release-signing.asc"), "rb").read()
        b = open(os.path.join(ROOT, "gentoo/sec-keys/openpgp-keys-errantsolutions/files/errantsolutions.asc"), "rb").read()
        self.assertEqual(a, b)


if __name__ == "__main__":
    unittest.main()
