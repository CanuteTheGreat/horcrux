"""Pure-python checks of the upgrade test's binhost classification (lag vs real source builds)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
from vmtest import binhost as bh  # noqa: E402

PLAN = """
[ebuild     U  ] app-emulation/horcrux-guest-tools-iso-0.1.5_p2::horcrux [0.1.5_p1::horcrux] 3,888 KiB
[ebuild     U  ] sys-fs/zfs-kmod-2.4.4::gentoo [2.4.3] USE="x" 0 KiB
[ebuild     U  ] app-emulation/qemu-11.0.0-r1:0::gentoo [11.0.0] USE="pipewire" 0 KiB
[ebuild     U  ] sys-process/criu-4.2:0::gentoo [4.1-r1] 0 KiB
[ebuild     U  ] media-libs/harfbuzz-12.3.3::gentoo [12.3.2] 0 KiB
[ebuild     U  ] www-client/firefox-bin-162.0.2:rapid::gentoo [162.0.1:rapid::gentoo] 0 KiB
[binary     U  ] dev-libs/icu-78.2-1:0/78::gentoo [78.1] 0 KiB
"""
INDEX = bh.parse_index("CPV: app-emulation/qemu-11.0.0\nCPV: sys-process/criu-4.2\nCPV: media-libs/harfbuzz-12.3.4\nCPV: dev-libs/icu-78.2-1\n")


def vercmp(a, b):
    key = lambda v: [int(x) for x in v.replace("-r", ".").split(".") if x.isdigit()]  # noqa: E731
    return (key(a) > key(b)) - (key(a) < key(b))


class Classify(unittest.TestCase):
    def test_split(self):
        c = bh.classify_source_builds(PLAN, [INDEX], vercmp)
        self.assertEqual(c["expected"], ["app-emulation/horcrux-guest-tools-iso-0.1.5_p2", "sys-fs/zfs-kmod-2.4.4", "www-client/firefox-bin-162.0.2"])
        self.assertEqual(c["real"], ["sys-process/criu-4.2"])            # published, yet compiled: a product/config bug
        self.assertEqual(c["lag"], [("app-emulation/qemu-11.0.0-r1", "behind"), ("media-libs/harfbuzz-12.3.3", "ahead")])

    def test_transition_lane_arrives_with_the_update(self):
        """libva-intel-media-driver, nightly 16681: the plan wants USE=X, the openrc lane carries it without X (a USE mismatch Portage rightly compiles), the gnome
        lane carries it with X and horcrux-gnome-defaults in the same update adds that lane: one-time compile, not a binhost lag and not a standing bug"""
        plan = '[ebuild  N     ] media-libs/libva-intel-media-driver-26.3.5-r2::gentoo  USE="X redistributable -test" ABI_X86="(64) -32 (-x32)" 29,156 KiB\n'
        openrc = bh.parse_index("CPV: media-libs/libva-intel-media-driver-26.3.5-r2\nUSE: abi_x86_64 amd64 redistributable\n")
        gnome = bh.parse_index_use("CPV: media-libs/libva-intel-media-driver-26.3.5-r2\nUSE: X abi_x86_64 amd64 redistributable\n")
        c = bh.classify_source_builds(plan, [openrc], vercmp, arriving=[gnome])
        self.assertEqual((c["real"], c["transition"]), ([], ["media-libs/libva-intel-media-driver-26.3.5-r2"]))
        c = bh.classify_source_builds(plan, [openrc], vercmp)                      # no arriving lane: still a real mismatch
        self.assertEqual(c["real"], ["media-libs/libva-intel-media-driver-26.3.5-r2"])
        wrong = bh.parse_index_use("CPV: media-libs/libva-intel-media-driver-26.3.5-r2\nUSE: abi_x86_64 amd64 redistributable\n")
        c = bh.classify_source_builds(plan, [openrc], vercmp, arriving=[wrong])    # the arriving lane has the same USE mismatch: real
        self.assertEqual(c["real"], ["media-libs/libva-intel-media-driver-26.3.5-r2"])

    def test_lanes_and_uris(self):
        txt = "[a]\nsync-uri = https://binhost.errant.solutions/amd64/openrc\n[b]\nsync-uri = https://f002.backblazeb2.com/file/ctg-binhost/amd64/gnome\n[c]\nsync-uri = https://distfiles.gentoo.org/releases/amd64/binpackages/23.0/x86-64\n"
        self.assertEqual([bh.lane_of(u) for u in bh.binrepo_uris(txt)], ["amd64/openrc", "amd64/gnome", None])

    def test_ready_and_epoch(self):
        self.assertTrue(bh.lane_ready({"complete": True, "continue": False}))
        self.assertFalse(bh.lane_ready({"complete": False}))
        self.assertFalse(bh.lane_ready(None))
        self.assertEqual(bh.tree_epoch("Wed, 23 Dec 2026 17:15:00 +0000"), 1798046100)


if __name__ == "__main__":
    unittest.main()
