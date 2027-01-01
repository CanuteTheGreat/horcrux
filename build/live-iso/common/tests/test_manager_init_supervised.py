"""The manager is the HA supervisor of its node: a killed/crashed horcrux-api must come back by itself, and a node that joined a cluster must start it at boot
(lab finding 2026-11-06, HA suite on the three test laptops)."""
import os
import re
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", ".."))


@unittest.skipUnless(os.path.isdir(os.path.join(ROOT, "horcrux-api")), "reads the Horcrux repo tree (vendored copies in other repos skip)")
class ManagerSupervised(unittest.TestCase):
    def test_init_script_is_supervised(self):
        s = open(os.path.join(ROOT, "build/live-iso/project/overlay/etc/init.d/horcrux-api")).read()
        self.assertRegex(s, r"(?m)^supervisor=supervise-daemon$")
        self.assertRegex(s, r"(?m)^respawn_max=0$")
        self.assertNotIn("command_background", s, "command_background is for unsupervised daemons")
        self.assertIn("output_log=", s)

    def test_cluster_create_and_join_enable_boot_start(self):
        s = open(os.path.join(ROOT, "horcrux-api/src/api/cluster_join.rs")).read()
        self.assertIn('init.enable("horcrux-api")', s)  # crate::init: OpenRC rc-update / systemctl enable
        self.assertEqual(len(re.findall(r"enable_boot_start\(\)\.await;", s)), 2, "create AND join must enable the manager at boot")


@unittest.skipUnless(os.path.isdir(os.path.join(ROOT, "horcrux-api")), "reads the Horcrux repo tree (vendored copies in other repos skip)")
class ManagerAssetPublished(unittest.TestCase):
    """app-emulation/horcrux-bin fetches releases/download/daily/horcrux-manager-daily-<arch>.tar.zst on an installed machine; the asset was never uploaded (404)"""

    def test_build_keeps_and_publish_uploads_the_manager_tarball(self):
        b = open(os.path.join(ROOT, "build/live-iso/build.sh")).read()
        self.assertIn('docker cp "$_mc:/out/usr/share/horcrux/prebuilt/." "$OUT/mgr/"', b)
        p = open(os.path.join(ROOT, "build/live-iso/common/publish-github.sh")).read()
        self.assertIn('horcrux-manager-daily-$ARCH.tar.zst', p)
        e = open(os.path.join(ROOT, "gentoo/app-emulation/horcrux-bin/files/horcrux-bin.ebuild.template")).read()
        self.assertIn("horcrux-manager-daily-$(uname -m).tar.zst", e)


@unittest.skipUnless(os.path.isdir(os.path.join(ROOT, "horcrux-api")), "reads the Horcrux repo tree (vendored copies in other repos skip)")
class HostConfdNotOverwritten(unittest.TestCase):
    """pqa laptop:*:config-updates (hogshead, gringotts, madammalkins): every horcrux-bin emerge left /etc/conf.d/._cfg0000_horcrux-api, the image's
    stock file, which dropped the lab's active lines when accepted"""

    def test_template_drops_the_packaged_confd_where_the_host_has_one(self):
        e = open(os.path.join(ROOT, "gentoo/app-emulation/horcrux-bin/files/horcrux-bin.ebuild.template")).read()
        m = re.search(r"pkg_preinst\(\) \{(.*?)\n\}", e, re.S)
        self.assertTrue(m, "pkg_preinst missing")
        self.assertIn("-e ${EROOT}/etc/conf.d/horcrux-api", m.group(1))
        self.assertIn('rm -f "${ED}"/etc/conf.d/horcrux-api', m.group(1))


if __name__ == "__main__":
    unittest.main()
