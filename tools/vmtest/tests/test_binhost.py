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

    def test_second_use_variant_not_published_yet_is_lag_not_real(self):
        """upgrade-path nightly 64108: ffmpeg-8.1.4 is published only with the server USE, the desktop USE the guest plans exists for 8.1.3-r1 only. The version IS in the
        index, so a version-only test said CAUSE=real; comparing USE says: the second variant is on its way (lag). A USE that no version of the package ever had stays real."""
        plan = '[ebuild     U  ] media-video/ffmpeg-8.1.4:0/60.62.62::gentoo [8.1.3-r1] USE="X alsa cairo opengl -test" 0 KiB\n'
        txt = ("CPV: media-video/ffmpeg-8.1.4\nUSE: alsa abi_x86_64 amd64\n\n"                  # server variant of the new version
               "CPV: media-video/ffmpeg-8.1.3-r1\nUSE: X alsa cairo opengl abi_x86_64 amd64\n\n"   # desktop variant of the old one
               "CPV: media-video/ffmpeg-8.1.3-r1\nUSE: alsa abi_x86_64 amd64\n")
        c = bh.classify_source_builds(plan, [bh.parse_index(txt)], vercmp, use_indexes=[bh.parse_index_use(txt)])
        self.assertEqual((c["real"], c["lag"]), ([], [("media-video/ffmpeg-8.1.4", "variant")]))
        # the desktop variant of the new version is published: Portage would take it, so a compile now is a real bug
        both = txt + "\nCPV: media-video/ffmpeg-8.1.4\nUSE: X alsa cairo opengl abi_x86_64 amd64\n"
        c = bh.classify_source_builds(plan, [bh.parse_index(both)], vercmp, use_indexes=[bh.parse_index_use(both)])
        self.assertEqual((c["real"], c["lag"]), (["media-video/ffmpeg-8.1.4"], []))
        # no version of the package ever had this USE: the mismatch is ours, real
        never = "CPV: media-video/ffmpeg-8.1.4\nUSE: alsa abi_x86_64 amd64\n\nCPV: media-video/ffmpeg-8.1.3-r1\nUSE: alsa abi_x86_64 amd64\n"
        c = bh.classify_source_builds(plan, [bh.parse_index(never)], vercmp, use_indexes=[bh.parse_index_use(never)])
        self.assertEqual((c["real"], c["lag"]), (["media-video/ffmpeg-8.1.4"], []))

    def test_nightly_16681_followup_gtk_and_shell(self):
        """hand run 2026-12-24: gtk-4 published by the openrc lane without X and not yet by the arriving gnome lane (lane lag); gnome-shell's binary is published but
        ignored because evolution-data-server, which has no binary yet, is rebuilt (dependency lag). Neither is CAUSE=real. A 'changed dependencies' build alone
        (hand run7: binary built against older deps, nothing else compiled) is dep lag too: the binhost rebuilds it; it fails as binhost-lag after the budget."""
        plan = ('[ebuild  N     ] gui-libs/gtk-4.22.5-r2:4::gentoo  USE="X colord -broadway" 0 KiB\n'
                '[ebuild  r  U  ] gnome-extra/evolution-data-server-3.62.1:0/68::gentoo [3.60.2] USE="gtk" 0 KiB\n'
                '[ebuild  rR    ] gnome-base/gnome-shell-50.6::gentoo  USE="elogind" 0 KiB\n'
                '\n!!! The following binary packages have been ignored due to changed dependencies:\n\n     gnome-base/gnome-shell-50.6::gentoo\n\nNOTE: x\n')
        txt = "CPV: gui-libs/gtk-4.22.5-r2\nUSE: abi_x86_64 amd64 colord\n\nCPV: gnome-base/gnome-shell-50.6\nUSE: elogind\n"
        gnome_old = bh.parse_index_use("CPV: gui-libs/gtk-4.22.4\nUSE: X colord\n")
        c = bh.classify_source_builds(plan, [bh.parse_index(txt)], vercmp, arriving=[gnome_old], use_indexes=[bh.parse_index_use(txt)])
        self.assertEqual(c["real"], [])
        self.assertEqual(sorted(c["lag"]), [("gnome-base/gnome-shell-50.6", "dep"), ("gnome-extra/evolution-data-server-3.62.1", "behind"), ("gui-libs/gtk-4.22.5-r2", "lane")])
        plan2 = plan.replace("[ebuild  N     ] gui-libs/gtk-4.22.5-r2:4::gentoo  USE=\"X colord -broadway\" 0 KiB\n", "").replace("[ebuild  r  U  ] gnome-extra/evolution-data-server-3.62.1:0/68::gentoo [3.60.2] USE=\"gtk\" 0 KiB\n", "")
        c = bh.classify_source_builds(plan2, [bh.parse_index(txt)], vercmp, use_indexes=[bh.parse_index_use(txt)])
        self.assertEqual(c["real"], [])
        self.assertEqual(c["lag"], [("gnome-base/gnome-shell-50.6", "dep")])

    def test_changed_deps_build_the_arriving_lane_carries_is_a_transition(self):
        """run 60222 current: gnome-shell's official binary is ignored for changed dependencies, and the gnome lane the update adds carries exactly this build
        (same USE). The guest consults that lane only after the update: a 3h wait for the official binary can never end it. One-time source build, not lag."""
        plan = ('[ebuild  rR    ] gnome-base/gnome-shell-50.6::gentoo  USE="elogind ibus" 0 KiB\n'
                '\n!!! The following binary packages have been ignored due to changed dependencies:\n\n     gnome-base/gnome-shell-50.6::gentoo\n\nNOTE: x\n')
        off = "CPV: gnome-base/gnome-shell-50.6\nUSE: elogind ibus\n"
        lane = bh.parse_index_use("CPV: gnome-base/gnome-shell-50.6\nUSE: elogind ibus amd64\n")
        c = bh.classify_source_builds(plan, [bh.parse_index(off)], vercmp, arriving=[lane], use_indexes=[bh.parse_index_use(off)])
        self.assertEqual((c["lag"], c["real"], c["transition"]), ([], [], ["gnome-base/gnome-shell-50.6"]))
        other = bh.parse_index_use("CPV: gnome-base/gnome-shell-50.6\nUSE: elogind\n")      # the lane's build has other USE: still dep lag
        c = bh.classify_source_builds(plan, [bh.parse_index(off)], vercmp, arriving=[other], use_indexes=[bh.parse_index_use(off)])
        self.assertEqual(c["lag"], [("gnome-base/gnome-shell-50.6", "dep")])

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
