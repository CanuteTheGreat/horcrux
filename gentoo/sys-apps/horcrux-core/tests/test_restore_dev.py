import importlib.machinery
import importlib.util
import os
import tempfile
import unittest
from unittest.mock import patch
import subprocess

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

    def test_missing_desktop_headers(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            pkg(r, "media-video", "pipewire-1.6.1-r1", ["obj /usr/include/kept.h abc 1\n"])
            pkg(r, "dev-libs", "icu-78.1", [])
            c = m.candidates(r)
            for build, provider in (("app-emulation/qemu-10.2.3-r4", "media-video/pipewire"),
                                    ("media-libs/harfbuzz-12.3.2", "dev-libs/icu")):
                self.assertEqual(m.needed(c, [build], lambda _: set()), {provider})
                for header in m.REQUIRED_HEADERS[provider]:
                    path = os.path.join(r, "usr/include", header)
                    os.makedirs(os.path.dirname(path), exist_ok=True)
                    open(path, "w").close()
            self.assertEqual(m.candidates(r), {})

    def test_current_provider_missing_from_merge_order(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            pkg(r, "media-video", "pipewire-1.6.1", [])
            commands = []

            def run(cmd, **kwargs):
                commands.append(cmd)
                if "@world" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, "[ebuild R ] app-emulation/qemu-10.2.3\n")
                if "--pretend" not in cmd:
                    for h in m.REQUIRED_HEADERS["media-video/pipewire"]:
                        path = os.path.join(r, "usr/include", h)
                        os.makedirs(os.path.dirname(path), exist_ok=True)
                        open(path, "w").close()
                return subprocess.CompletedProcess(cmd, 0, "")

            with patch.object(m, "portage_deps", return_value=lambda _: set()), patch.object(m.subprocess, "run", run):
                self.assertEqual(m.main(["--root", r, "--quiet", "--strict"]), 0)
            self.assertIn("media-video/pipewire", commands[-1])
            self.assertNotIn("--pretend", commands[-1])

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

    def test_broken_consumers(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(os.path.join(r, "usr/lib64"))
            pkg(r, "net-libs", "nghttp3-1.15", ["obj /usr/lib64/libnghttp3.so.10 abc 1\n"])          # the restore left only the new soname
            open(os.path.join(r, "usr/lib64/libnghttp3.so.10"), "w").write("x")
            pkg(r, "net-misc", "curl-8.20.0", ["obj /usr/lib64/libcurl.so.4 abc 1\n"])
            open(os.path.join(r, "var/db/pkg/net-misc/curl-8.20.0/NEEDED.ELF.2"), "w").write("X86_64;/usr/lib64/libcurl.so.4;libcurl.so.4;;libnghttp3.so.9,libc.so.6\n")
            pkg(r, "sys-libs", "glibc-2.43", ["obj /usr/lib64/libc.so.6 abc 1\n"])
            open(os.path.join(r, "usr/lib64/libc.so.6"), "w").write("x")
            self.assertEqual(m.broken_consumers(r), {"net-misc/curl": "net-misc/curl-8.20.0"})

    def test_interrupted_restore_is_repaired_from_the_provider(self):
        """a library lost to an interrupted earlier run (libcurl wants libnghttp3.so.9, nothing installed provides it) is repaired FIRST: the binary that PROVIDES
        it (PROVIDES line of the cached binhost index) is installed alone; reinstalling curl with --nodeps cannot bring net-libs/nghttp3 back"""
        m = load()
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(os.path.join(r, "usr/lib64"))
            pkg(r, "net-misc", "curl-8.23.0", ["obj /usr/lib64/libcurl.so.4 abc 1\n"])
            open(os.path.join(r, "var/db/pkg/net-misc/curl-8.23.0/NEEDED.ELF.2"), "w").write("X86_64;/usr/lib64/libcurl.so.4;libcurl.so.4;;libnghttp3.so.9\n")
            idx = os.path.join(r, "var/cache/edb/binhost/binhost.example/amd64/openrc")
            os.makedirs(idx)
            open(os.path.join(idx, "Packages"), "w").write(
                "CPV: net-libs/nghttp3-1.18.0\nBUILD_TIME: 10\nPROVIDES: x86_64: libnghttp3.so.9\n\n"
                "CPV: net-libs/nghttp3-1.19.0\nBUILD_TIME: 20\nPROVIDES: x86_64: libnghttp3.so.10\n\n"
                "CPV: net-libs/nghttp3-1.18.1\nBUILD_TIME: 15\nPROVIDES: x86_64: libnghttp3.so.9\n")
            cmds = []

            def run(cmd, **kwargs):
                cmds.append(cmd)
                if "=net-libs/nghttp3-1.18.1" in cmd:
                    pkg(r, "net-libs", "nghttp3-1.18.1", ["obj /usr/lib64/libnghttp3.so.9 abc 1\n"])
                    open(os.path.join(r, "usr/lib64/libnghttp3.so.9"), "w").write("x")
                return subprocess.CompletedProcess(cmd, 0, "")
            with patch.object(m.subprocess, "run", run):
                self.assertEqual(m.main(["--root", r, "--quiet"]), 0)
            self.assertEqual(m.broken_consumers(r), {})
            self.assertEqual(len(cmds), 1)                                    # the provider alone fixed it: no consumer reinstall, no with-deps run
            self.assertIn("--nodeps", cmds[0])
            self.assertIn("--usepkgonly", cmds[0])
            self.assertEqual(cmds[0][-1], "=net-libs/nghttp3-1.18.1")        # the newest build that still provides the soname the consumer needs


if __name__ == "__main__":
    unittest.main()
