#!/usr/bin/env python3
"""A USE flag a Horcrux role package asks for (RDEPEND with [flag]) must be enabled for the host by horcrux-repo-config's horcrux-roles.use, or `emerge` of that
package stops with "Change USE" on a normal host. Run: python3 -I gentoo/sys-apps/horcrux-repo-config/tests/test_role_package_use.py"""
import os
import re
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))))


def rd(*p):
    return open(os.path.join(ROOT, "gentoo", *p)).read()


class RolePackageUse(unittest.TestCase):
    def test_netvm_needs_util_linux_caps_and_the_host_gets_it(self):
        eb = rd("sys-apps", "horcrux-netvm", "horcrux-netvm-1-r1.ebuild")
        self.assertRegex(eb, r"sys-apps/util-linux\[caps\]")
        use = rd("sys-apps", "horcrux-repo-config", "files", "horcrux-roles.use")
        self.assertRegex(use, r"(?m)^sys-apps/util-linux\s+caps\s*$")

    def test_every_use_dep_of_the_role_packages_is_enabled(self):
        use = rd("sys-apps", "horcrux-repo-config", "files", "horcrux-roles.use")
        enabled = {}
        for line in use.splitlines():
            line = line.split("#")[0].split()
            if len(line) >= 2 and "/" in line[0] and not line[0].endswith(":"):
                enabled.setdefault(line[0], set()).update(w for w in line[1:] if not w.startswith("-") and not w.endswith(":"))
        for pkg in ("horcrux-netvm", "horcrux-svcvm", "horcrux-occlumency", "horcrux-occlumency-policy", "horcrux-measured"):
            for f in os.listdir(os.path.join(ROOT, "gentoo", "sys-apps", pkg)):
                if not f.endswith(".ebuild"):
                    continue
                for atom, flags in re.findall(r"(?m)^\s+([a-z-]+/[a-z0-9_+-]+)\[([^\]]+)\]", rd("sys-apps", pkg, f)):
                    for fl in flags.split(","):
                        fl = fl.strip()
                        if fl and not fl.startswith(("-", "!")) and "?" not in fl:
                            self.assertIn(fl, enabled.get(atom, set()), f"{pkg} needs {atom}[{fl}] but horcrux-roles.use does not enable it")


if __name__ == "__main__":
    unittest.main()
