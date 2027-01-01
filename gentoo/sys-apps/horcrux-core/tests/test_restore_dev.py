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

    def test_ctg_published_and_binary_plan_lines(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            for host, lane, body in (("binhost.errant.solutions", "amd64/openrc", "CPV: dev-libs/cowsql-1.15.9\nBUILD_TIME: 1\n\nCPV: sys-apps/foo-2-r1\n"),
                                     ("distfiles.gentoo.org", "releases/amd64/binpackages/23.0/x86-64", "CPV: dev-libs/official-1.0\n")):
                d = os.path.join(r, "var/cache/edb/binhost", host, lane)
                os.makedirs(d)
                open(os.path.join(d, "Packages"), "w").write(body)
            self.assertEqual(m.ctg_published(r), {"dev-libs/cowsql", "sys-apps/foo"})            # the official binhost's index does not count
        plan = ("[binary    gU ~] dev-libs/cowsql-1.15.10-1::gentoo [1.15.9::gentoo] USE=\"-test\" 130 KiB\n"
                "[binary  N g   ] dev-ruby/pp-0.6.3-r1-1::gentoo  USE=\"-doc\" 40 KiB\n[ebuild  N     ] app-misc/x-1::gentoo\n")
        self.assertEqual(m.plan_binary_cpvs(plan), ["dev-libs/cowsql-1.15.10", "dev-ruby/pp-0.6.3-r1"])      # build numbers dropped, -rN kept

    def _main_run(self, m, r, plan, deps, commands, with_binary=True):
        def run(cmd, **kwargs):
            commands.append(cmd)
            if "@world" in cmd:
                return subprocess.CompletedProcess(cmd, 0, plan)
            if "--pretend" in cmd:      # what the binhost has a binary for
                return subprocess.CompletedProcess(cmd, 0, "".join(f"[binary  N     ] {a.split(':')[0]}-1.0-1::gentoo\n" for a in cmd if "/" in a and not a.startswith("-") and a != "@world") if with_binary else "")
            return subprocess.CompletedProcess(cmd, 0, "")
        with patch.object(m, "portage_deps", return_value=lambda x: deps.get(x, set())), patch.object(m.subprocess, "run", run):
            return m.main(["--root", r, "--quiet", "--strict"])

    def test_package_our_binhost_publishes_counts_as_a_source_build(self):
        """nightly 60222: the binhost front end answered 530, so cowsql (published there) was compiled on the slimmed image and failed on raft.h:
        the headers of what it needs are restored while the binary is still planned"""
        m = load()
        with tempfile.TemporaryDirectory() as r:
            pkg(r, "dev-libs", "raft-0.22.1", ["obj /usr/lib64/pkgconfig/raft.pc abc 1\n", "sym /usr/lib64/libraft.so -> libraft.so.2 1\n"])        # slimmed: no /usr/include
            idx = os.path.join(r, "var/cache/edb/binhost/binhost.errant.solutions/amd64/openrc")
            os.makedirs(idx)
            open(os.path.join(idx, "Packages"), "w").write("CPV: dev-libs/cowsql-1.15.9\n")
            plan = "[binary    gU ~] dev-libs/cowsql-1.15.10-1::gentoo [1.15.9::gentoo] USE=\"-test\" 130 KiB\n"
            cmds = []
            self._main_run(m, r, plan, {"dev-libs/cowsql-1.15.10": {"dev-libs/raft"}}, cmds)
            restore = [c for c in cmds if "@world" not in c and "--pretend" not in c]
            self.assertEqual(len(restore), 1)
            self.assertIn("dev-libs/raft", restore[0])
            # a binary from the official binhost counts as well: it can be gone at run time (polkit-128-r1, 2026-12-18 gnome-light image: "Can't find expat.h")
            os.remove(os.path.join(idx, "Packages")); open(os.path.join(idx, "Packages"), "w").write("CPV: dev-libs/other-1\n")
            cmds = []
            self._main_run(m, r, plan, {"dev-libs/cowsql-1.15.10": {"dev-libs/raft"}}, cmds)
            self.assertEqual(len([c for c in cmds if "@world" not in c and "--pretend" not in c]), 1)

    def test_the_tools_own_source_build_has_its_dependencies(self):
        """nightly 60222: evolution-data-server was compiled with --nodeps (no cmake), mutter likewise (no graphene): the gnome-shell build after them found no
        clutter/clutter.h. The fallback build resolves dependencies and build dependencies and is never --nodeps"""
        m = load()
        with tempfile.TemporaryDirectory() as r:
            pkg(r, "gnome-extra", "evolution-data-server-3.60.2", ["obj /usr/lib64/pkgconfig/camel-1.2.pc abc 1\n"])
            plan = ("[ebuild  r  U  ] gnome-extra/evolution-data-server-3.62.1:0/68::gentoo [3.60.2:0/67::gentoo]\n"
                    "[ebuild  rR    ] gnome-base/gnome-shell-50.6::gentoo\n")
            cmds = []
            self._main_run(m, r, plan, {"gnome-base/gnome-shell-50.6": {"gnome-extra/evolution-data-server"}}, cmds, with_binary=False)
            builds = [c for c in cmds if "@world" not in c and "--pretend" not in c and "gnome-extra/evolution-data-server" in c]
            self.assertEqual(len(builds), 1, cmds)
            self.assertNotIn("--nodeps", builds[0])
            self.assertIn("--with-bdeps=y", builds[0])
            self.assertNotIn("--usepkgonly", builds[0])

    def test_build_mode_restores_what_one_build_needs_without_a_plan(self):
        """sys-auth/polkit-128-r1 compiled on the 2026-12-18 gnome-light image (the binhost lagged): "Can't find expat.h". The Portage hook calls the tool with
        --build right before such a build: no world plan, only the dependencies of that package"""
        m = load()
        with tempfile.TemporaryDirectory() as r:
            pkg(r, "dev-libs", "expat-2.11.0", ["obj /usr/lib64/pkgconfig/expat.pc abc 1\n"])        # slimmed: no /usr/include
            cmds = []

            def run(cmd, **kwargs):
                cmds.append(cmd)
                if "--pretend" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, "[binary  N     ] dev-libs/expat-2.11.0-1::gentoo\n")
                return subprocess.CompletedProcess(cmd, 0, "")
            with patch.object(m, "portage_deps", return_value=lambda x: {"dev-libs/expat"} if x == "sys-auth/polkit-128-r1" else set()), patch.object(m.subprocess, "run", run):
                m.main(["--root", r, "--quiet", "--strict", "--build", "sys-auth/polkit-128-r1"])
            self.assertFalse([c for c in cmds if "@world" in c], cmds)
            restore = [c for c in cmds if "--pretend" not in c and "--usepkgonly" in c]
            self.assertEqual(len(restore), 1, cmds)
            self.assertIn("dev-libs/expat", " ".join(restore[0]))

    def test_consumer_reinstall_never_compiles(self):
        """repair step 2 reinstalls the consumers with --nodeps: binaries only (vte, thermald and gnome-console were compiled without dependencies)"""
        m = load()
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(os.path.join(r, "usr/lib64"))
            pkg(r, "gui-libs", "vte-0.84.1", ["obj /usr/lib64/libvte-2.91-gtk4.so.0 abc 1\n"])
            open(os.path.join(r, "var/db/pkg/gui-libs/vte-0.84.1/NEEDED.ELF.2"), "w").write("X86_64;/usr/lib64/libvte-2.91-gtk4.so.0;libvte-2.91-gtk4.so.0;;libcairo.so.2\n")
            cmds = []
            def run(cmd, **kwargs):
                cmds.append(cmd)
                return subprocess.CompletedProcess(cmd, 0, "")
            with patch.object(m.subprocess, "run", run):
                m.main(["--root", r, "--quiet"])
            consumer = [c for c in cmds if "gui-libs/vte" in c and "--nodeps" in c]
            self.assertTrue(consumer, cmds)
            self.assertIn("--usepkgonly", consumer[0])


    def _index(self, r, text):
        d = os.path.join(r, "var/cache/edb/binhost/binhost.errant.solutions/amd64/openrc")
        os.makedirs(d, exist_ok=True)
        open(os.path.join(d, "Packages"), "w").write(text)

    def test_would_break_judges_requires_against_installed_and_planned_libraries(self):
        """2026-12-27: a binhost curl needs libnghttp3.so.9, which nothing installed provides: it must not be merged without its provider"""
        m = load()
        with tempfile.TemporaryDirectory() as r:
            pkg(r, "sys-libs", "glibc-2.42", ["obj /usr/lib64/libc.so.6 abc 1\n"])
            os.makedirs(os.path.join(r, "usr/lib64"))
            open(os.path.join(r, "usr/lib64/libc.so.6"), "w").write("x")
            self._index(r, "CPV: net-misc/curl-8.23.0-r1\nREQUIRES: x86_64: libc.so.6 libnghttp3.so.9\n\n"
                           "CPV: net-libs/nghttp3-1.18.1\nPROVIDES: x86_64: libnghttp3.so.9\nREQUIRES: x86_64: libc.so.6\n\n"
                           "CPV: app-misc/old-1\nREQUIRES: x86_64: libc.so.6\n")
            idx, prov = m.binhost_index(r), m.provided_sonames(r)
            self.assertEqual(prov, {"libc.so.6"})
            self.assertEqual(m.would_break(["net-misc/curl-8.23.0-r1"], idx, prov), {"net-misc/curl-8.23.0-r1": ["libnghttp3.so.9"]})
            # the provider planned in the same merge satisfies it; an unknown binary is not judged
            self.assertEqual(m.would_break(["net-libs/nghttp3-1.18.1", "net-misc/curl-8.23.0-r1"], idx, prov), {})
            self.assertEqual(m.would_break(["dev-libs/unknown-1"], idx, prov), {})
            self.assertEqual(m.would_break(["app-misc/old-1"], idx, prov), {})

    def test_would_break_judges_the_variant_that_fits_this_machine(self):
        """two USE variants of one version (run 69779): the newest needs libselinux.so.1 which is not installed, the older one does not; the plan takes the fitting one"""
        m = load()
        idx = {"sys-apps/util-linux-2.42.4": [({"libselinux.so.1", "libc.so.6"}, set()), ({"libc.so.6"}, set())]}
        self.assertEqual(m.would_break(["sys-apps/util-linux-2.42.4"], idx, {"libc.so.6"}), {})
        idx = {"sys-apps/util-linux-2.42.4": [({"libselinux.so.1"}, set())]}
        self.assertEqual(m.would_break(["sys-apps/util-linux-2.42.4"], idx, set()), {"sys-apps/util-linux-2.42.4": ["libselinux.so.1"]})

    def test_safe_binary_merge_leaves_out_a_binary_that_would_break_a_program(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            idx = {"net-misc/curl-8.23.0-r1": ({"libnghttp3.so.9"}, set()), "dev-libs/icu-78.1": ({"libc.so.6"}, set())}
            cmds, said = [], []

            def run(cmd, **kw):
                cmds.append(cmd)
                out = ""
                if "--pretend" in cmd:      # a plan WITHOUT the provider: portage thinks curl's dependency is already satisfied
                    out = "".join(f"[binary  R    ] {a.split(':')[0]}-{'8.23.0-r1' if 'curl' in a else '78.1'}-1::gentoo\n" for a in cmd if "/" in a and not a.startswith("-"))
                return subprocess.CompletedProcess(cmd, 0, out, "")
            merged, skipped = m.safe_binary_merge(["net-misc/curl:0", "dev-libs/icu:0"], said.append, r, runner=run, index=idx, provided={"libc.so.6"})
            self.assertEqual((merged, skipped), (["dev-libs/icu:0"], ["net-misc/curl:0"]))
            real = [c for c in cmds if "--pretend" not in c]
            self.assertEqual(len(real), 1)
            self.assertIn("dev-libs/icu:0", real[0])
            self.assertNotIn("net-misc/curl:0", real[0])
            self.assertNotIn("--nodeps", real[0])                 # dependencies come with the binary: a library is merged before its users
            self.assertTrue(any("libnghttp3.so.9" in x for x in said), said)
            # when the whole plan is safe it is ONE emerge
            cmds.clear()
            merged, skipped = m.safe_binary_merge(["dev-libs/icu:0"], said.append, r, runner=run, index=idx, provided={"libc.so.6"})
            self.assertEqual((merged, skipped, len([c for c in cmds if "--pretend" not in c])), (["dev-libs/icu:0"], [], 1))

    def test_a_few_unsafe_binaries_do_not_turn_one_merge_into_one_run_per_atom(self):
        # nightly 19412: 2 unsafe binaries (tar, gnome-keyring) among ~450 atoms sent the tool into one plan + one emerge per atom for 3 hours
        m = load()
        with tempfile.TemporaryDirectory() as r:
            names = [f"dev-libs/lib{i}" for i in range(40)] + ["app-arch/tar", "gnome-base/gnome-keyring"]
            idx = {f"{n}-1": ({"libselinux.so.1"} if n in ("app-arch/tar", "gnome-base/gnome-keyring") else {"libc.so.6"}, set()) for n in names}
            atoms = [n + ":0" for n in names]
            cmds, said = [], []

            def run(cmd, **kw):
                cmds.append(cmd)
                out = ""
                if "--pretend" in cmd:
                    out = "".join(f"[binary  R    ] {a.split(':')[0]}-1-1::gentoo\n" for a in cmd if "/" in a and not a.startswith("-"))
                return subprocess.CompletedProcess(cmd, 0, out, "")
            merged, skipped = m.safe_binary_merge(atoms, said.append, r, runner=run, index=idx, provided={"libc.so.6"})
            self.assertEqual(sorted(skipped), ["app-arch/tar:0", "gnome-base/gnome-keyring:0"])
            self.assertEqual(len(merged), 40)
            self.assertLessEqual(len(cmds), 4, len(cmds))             # two plans and one merge, not 42 of each
            self.assertEqual(len([c for c in cmds if "--pretend" not in c]), 1)
            self.assertEqual(len([x for x in said if "libselinux.so.1" in x]), 2, said)

    def test_marker_is_written_while_working_and_removed_after(self):
        m = load()
        with tempfile.TemporaryDirectory() as r:
            with m.Marker("working", r) as mk:
                path = os.path.join(r, "run/horcrux-package-update")
                self.assertEqual(open(path).read().strip(), "working")
                with m.Marker("inner", r):                  # nested: the outer text stays, the inner one does not remove it
                    pass
                self.assertTrue(os.path.exists(path))
            self.assertFalse(os.path.exists(path))


    def test_binary_merges_run_in_parallel_and_it_can_be_turned_off(self):
        m = load()
        with patch.dict(os.environ, {"HORCRUX_RESTORE_JOBS": "4"}):
            self.assertEqual(m.parallel_opts(), ["--jobs=4", "--load-average=6"])
        for off in ("1", "0x", "x"):
            with patch.dict(os.environ, {"HORCRUX_RESTORE_JOBS": off}):
                self.assertEqual(m.parallel_opts(), [])
        with patch.dict(os.environ, {"HORCRUX_RESTORE_JOBS": ""}), patch("os.cpu_count", return_value=1):
            self.assertEqual(m.parallel_opts(), [])
        with patch.dict(os.environ, {"HORCRUX_RESTORE_JOBS": ""}), patch("os.cpu_count", return_value=24):
            self.assertEqual(m.parallel_opts(), ["--jobs=4", "--load-average=6"])
        seen = []

        def runner(args, **kw):
            seen.append(list(args))
            return subprocess.CompletedProcess(args, 0, "", "")
        with patch.dict(os.environ, {"HORCRUX_RESTORE_JOBS": "3"}):
            m.safe_binary_merge(["dev-libs/a:0"], lambda x: None, runner=runner, index={}, provided=set())
        self.assertTrue(seen and all("--jobs=3" in a for a in seen), seen)
        self.assertTrue(all("--nodeps" not in a for a in seen), "a parallel merge is ordered by dependencies: never --nodeps")


if __name__ == "__main__":
    unittest.main()
