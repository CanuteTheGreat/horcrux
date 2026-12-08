import importlib.machinery
import importlib.util
import os
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))


def load():
    l = importlib.machinery.SourceFileLoader("rd", os.path.join(HERE, "..", "files", "horcrux-restore-dev"))
    s = importlib.util.spec_from_loader("rd", l)
    m = importlib.util.module_from_spec(s)
    l.exec_module(m)
    return m


def pkg(root, cat, pv, lines):
    d = os.path.join(root, "var/db/pkg", cat, pv)
    os.makedirs(d)
    open(os.path.join(d, "CONTENTS"), "w").write("".join(lines))


class T(unittest.TestCase):
    def test_candidates_and_closure(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            pkg(r, "dev-libs", "icu-78.1", ["obj /usr/lib64/pkgconfig/icu-uc.pc abc 1\n", "sym /usr/lib64/libicuuc.so -> libicuuc.so.78 1\n"])          # slimmed
            pkg(r, "dev-libs", "libfoo-1.0", ["obj /usr/include/foo.h abc 1\n", "obj /usr/lib64/pkgconfig/foo.pc abc 1\n"])                                # headers present
            pkg(r, "app-misc", "tool-1", ["obj /usr/bin/tool abc 1\n"])                                                                                    # no dev interface
            pkg(r, "dev-libs", "glib-2.88", ["obj /usr/lib64/pkgconfig/glib-2.0.pc abc 1\n"])                                                              # slimmed, only via icu
            c = m.candidates(r)
            self.assertEqual(sorted(c), ["dev-libs/glib", "dev-libs/icu"])
            deps = {"media-libs/harfbuzz-12.3.2": {"dev-libs/icu", "dev-libs/libfoo"}, "dev-libs/icu": {"dev-libs/glib"}}
            self.assertEqual(m.needed(c, ["media-libs/harfbuzz-12.3.2"], lambda x: deps.get(x, set())), {"dev-libs/icu", "dev-libs/glib"})
            self.assertEqual(m.needed(c, [], lambda x: set()), set())
            # reached only through a virtual (virtual/libudev -> systemd-utils): the walk goes through non-candidates too
            deps2 = {"dev-libs/libinput-1": {"virtual/libudev"}, "virtual/libudev": {"dev-libs/icu"}}
            self.assertEqual(m.needed(c, ["dev-libs/libinput-1"], lambda x: deps2.get(x, set())), {"dev-libs/icu"})

    def test_plan_parser(self):
        m = load()
        txt = "[binary   R    ] dev-libs/a-1\n[ebuild  N     ] media-libs/harfbuzz-12.3.2:0/6.0.0::gentoo  USE=\"x\" 18 KiB\n[ebuild     U  ] sys-apps/openrc-0.64.4::gentoo [0.64.1]\n"
        self.assertEqual(m.plan_source_builds(txt), ["media-libs/harfbuzz-12.3.2", "sys-apps/openrc-0.64.4"])

    def test_partly_kept_headers_still_count_when_the_size_shrank(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(os.path.join(r, "usr/include"))
            open(os.path.join(r, "usr/include/kept.h"), "w").write("x" * 10)
            pkg(r, "media-libs", "gst-1.0", ["obj /usr/include/kept.h abc 1\n", "obj /usr/lib64/pkgconfig/gst.pc abc 1\n"])
            open(os.path.join(r, "var/db/pkg/media-libs/gst-1.0/SIZE"), "w").write("100000\n")      # installed 100 kB, 10 bytes left
            pkg(r, "media-libs", "whole-1.0", ["obj /usr/include/w.h abc 1\n", "obj /usr/lib64/pkgconfig/w.pc abc 1\n"])
            open(os.path.join(r, "usr/include/w.h"), "w").write("y" * 50)
            open(os.path.join(r, "var/db/pkg/media-libs/whole-1.0/SIZE"), "w").write("50\n")
            self.assertEqual(sorted(m.candidates(r)), ["media-libs/gst"])

    def test_slot_atoms(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            for pv, slot in (("llvm-22.1.8", "22/22.1"), ("llvm-21.1.8", "21/21.1")):
                pkg(r, "llvm-core", pv, ["obj /usr/lib/llvm/x/lib64/libLLVM.so abc 1\n"])
                open(os.path.join(r, "var/db/pkg/llvm-core", pv, "SLOT"), "w").write(slot + "\n")
            self.assertEqual(m.slot_atoms(r, "llvm-core/llvm"), ["llvm-core/llvm:21", "llvm-core/llvm:22"])
            self.assertEqual(m.slot_atoms(r, "dev-libs/none"), ["dev-libs/none"])

    def test_binary_atoms(self):
        m = load()
        txt = "[binary   R    ] dev-libs/icu-78.1-1:0/78::gentoo  USE=x\n[ebuild   R    ] app-emulation/spice-0.16.0:0/0::gentoo\n[binary  N g   ] x11-libs/gtk+-3.24.52-5:3/3::gentoo\n"
        self.assertEqual(m.binary_atoms(txt), ["dev-libs/icu", "x11-libs/gtk+"])

    def test_pruned_list(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            pkg(r, "dev-libs", "zlib-1.3", ["obj /usr/bin/x abc 1\n"])
            os.makedirs(os.path.join(r, "usr/share/horcrux"))
            open(os.path.join(r, "usr/share/horcrux/pruned-dev.list"), "w").write("# x\ndev-libs/zlib-1.3\nnot-installed/foo-1\n")
            self.assertEqual(list(m.candidates(r)), ["dev-libs/zlib"])


if __name__ == "__main__":
    unittest.main()
