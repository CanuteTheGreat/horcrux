"""The post-sync hook must be right and quiet (an owner desktop, 2026-12-31): the real NEEDED.ELF.2 of app-editors/neovim, dev-util/android-studio and
media-video/davinci-resolve (fixtures/, copied read-only from the affected machine) are no broken packages; a real gap is still found and repaired; the hook prints
nothing on a normal sync and calls emerge without Portage's debug variable."""
import bz2
import contextlib
import io
import json
import os
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from test_restore_dev import load, pkg, HERE

FIX = os.path.join(HERE, "fixtures")
X86 = ("x86_64", "x86_32")


def with_needed(root, cat, pv, text, contents=()):
    pkg(root, cat, pv, list(contents))
    with open(os.path.join(root, "var/db/pkg", cat, pv, "NEEDED.ELF.2"), "w") as f:
        f.write(text)


def fixture(name):
    with open(os.path.join(FIX, name + ".NEEDED.ELF.2")) as f:
        return f.read()


def libs(root, names, owner=("sys-libs", "host-libs-1")):
    """installed libraries: files on disk + an owning package"""
    os.makedirs(os.path.join(root, "usr/lib64"), exist_ok=True)
    lines = []
    for n in names:
        with open(os.path.join(root, "usr/lib64", n), "w") as f:
            f.write("x")
        lines.append(f"obj /usr/lib64/{n} abc 1\n")
    pkg(root, owner[0], owner[1], lines)


NVIM_LIBS = ("libluv.so.1", "libtree-sitter.so.0.26", "libutf8proc.so.3", "libunibilium.so.4", "libluajit-5.1.so.2", "libm.so.6", "libuv.so.1", "libc.so.6")


def host(root, lpeg=True):
    """the three packages of the affected desktop with the libraries of the host that exist there (nothing of what only a phone or Blackmagic's own tree has)"""
    libs(root, NVIM_LIBS)
    if lpeg:
        os.makedirs(os.path.join(root, "usr/lib64/lua/5.1"))
        with open(os.path.join(root, "usr/lib64/lua/5.1/lpeg.so"), "w") as f:
            f.write("x")
    with_needed(root, "app-editors", "neovim-0.12.6", fixture("neovim-0.12.6"))
    with_needed(root, "dev-util", "android-studio-2026.2.3.6", fixture("android-studio-2026.2.3.6"))
    with_needed(root, "media-video", "davinci-resolve-21.2.0", fixture("davinci-resolve-21.2.0"))


class Fixtures(unittest.TestCase):
    def setUp(self):
        self.m = load()
        self.p = patch.object(self.m, "native_abis", lambda: X86)
        self.p.start()

    def tearDown(self):
        self.p.stop()

    def test_the_old_logic_called_all_three_broken(self):
        """the measured false alarm: by base name alone these three miss libraries (kept as a record of WHY the filter exists)"""
        names = set()
        for n in ("neovim-0.12.6", "android-studio-2026.2.3.6", "davinci-resolve-21.2.0"):
            for ln in fixture(n).splitlines():
                names.update(x for x in ln.split(";")[4].split(",") if x)
        self.assertIn("/usr/lib64/lua/5.1/lpeg.so", names)
        self.assertIn("libandroid.so", names)
        self.assertIn("libQt5Bodymovin.so.5", names)

    def test_real_data_is_no_broken_package(self):
        with tempfile.TemporaryDirectory() as r:
            host(r)
            self.assertEqual(self.m.missing_libs(r), {})
            self.assertEqual(self.m.broken_consumers(r), {})

    def test_neovim_is_found_when_the_lpeg_path_really_is_gone(self):
        with tempfile.TemporaryDirectory() as r:
            host(r, lpeg=False)
            self.assertEqual(self.m.missing_libs(r), {"/usr/lib64/lua/5.1/lpeg.so": {"app-editors/neovim-0.12.6"}})
            self.assertEqual(self.m.broken_consumers(r), {"app-editors/neovim": "app-editors/neovim-0.12.6"})

    def test_a_real_gap_in_a_normal_program_is_still_found(self):
        with tempfile.TemporaryDirectory() as r:
            host(r)
            with_needed(r, "net-misc", "curl-8.23.0", "X86_64;/usr/bin/curl;;;libcurl.so.4,libnghttp3.so.9,libc.so.6;x86_64\n")
            self.assertEqual(self.m.broken_consumers(r), {"net-misc/curl": "net-misc/curl-8.23.0"})
            self.assertEqual(sorted(self.m.missing_libs(r)), ["libcurl.so.4", "libnghttp3.so.9"])

    def test_a_gap_inside_a_vendor_tree_of_a_normal_path_is_found_but_opt_is_not(self):
        with tempfile.TemporaryDirectory() as r:
            libs(r, ("libc.so.6",))
            with_needed(r, "app-misc", "vendor-1", "X86_64;/opt/vendor/bin/tool;;;libvendor.so.3;x86_64\n")
            self.assertEqual(self.m.missing_libs(r), {})
            with_needed(r, "app-misc", "native-1", "X86_64;/usr/bin/tool;;;libvendor.so.3;x86_64\n")
            self.assertEqual(self.m.missing_libs(r), {"libvendor.so.3": {"app-misc/native-1"}})

    def test_other_abi_is_no_gap(self):
        with tempfile.TemporaryDirectory() as r:
            with_needed(r, "app-misc", "agents-1", "AARCH64;/usr/share/agents/arm64/agent;;;libfoo.so.1;arm_64\nARM;/usr/share/agents/arm/agent;;;libfoo.so.1;arm_32\n")
            self.assertEqual(self.m.missing_libs(r), {})
            with_needed(r, "app-misc", "native-1", "X86_64;/usr/bin/n;;;libfoo.so.1;x86_64\n386;/usr/lib/n32;;;libfoo.so.1;x86_32\n")
            self.assertEqual(self.m.missing_libs(r), {"libfoo.so.1": {"app-misc/native-1"}})

    def test_own_library_path_is_looked_in(self):
        with tempfile.TemporaryDirectory() as r:
            os.makedirs(os.path.join(r, "usr/lib64/app/lib"))
            with open(os.path.join(r, "usr/lib64/app/lib/libown.so.1"), "w") as f:
                f.write("x")
            with_needed(r, "app-misc", "app-1", "X86_64;/usr/lib64/app/bin/tool;;$ORIGIN/../lib;libown.so.1,libgone.so.1;x86_64\n")
            self.assertEqual(self.m.missing_libs(r), {"libgone.so.1": {"app-misc/app-1"}})

    def test_qa_prebuilt_and_android_sonames(self):
        with tempfile.TemporaryDirectory() as r:
            with_needed(r, "app-misc", "bin-1", "X86_64;/usr/share/bin/blob;;;libblob.so.1;x86_64\n")
            self.assertEqual(self.m.missing_libs(r), {"libblob.so.1": {"app-misc/bin-1"}})
            with bz2.open(os.path.join(r, "var/db/pkg/app-misc/bin-1/environment.bz2"), "wt") as f:
                f.write('declare -- FOO="1"\ndeclare -a QA_PREBUILT=([0]="usr/share/bin/*" [1]="opt/x/*")\n')
            self.assertEqual(self.m.missing_libs(r), {})
            with_needed(r, "app-misc", "phone-1", "X86_64;/usr/bin/phonetool;;;liblog.so,libandroid.so,libc.so;x86_64\n")
            self.assertEqual(self.m.missing_libs(r), {})


class Hook(unittest.TestCase):
    def setUp(self):
        self.m = load()
        self.p = patch.object(self.m, "native_abis", lambda: X86)
        self.p.start()
        self.t = tempfile.TemporaryDirectory()
        self.r = self.t.name
        self.log = os.path.join(self.r, "hook.log")
        # a slimmed package (a .pc file, no header): the tool has something to plan for
        pkg(self.r, "dev-libs", "icu-78.1", ["obj /usr/lib64/pkgconfig/icu-uc.pc abc 1\n"])

    def tearDown(self):
        self.p.stop()
        self.t.cleanup()

    def hook(self, run, *extra):
        out = io.StringIO()
        with patch.object(self.m.subprocess, "run", run), contextlib.redirect_stdout(out):
            rc = self.m.main(["--hook", "--root", self.r, "--log", self.log] + list(extra))
        return rc, out.getvalue()

    def logtext(self):
        with open(self.log) as f:
            return f.read()

    def test_normal_sync_prints_nothing_and_never_reinstalls(self):
        host(self.r)
        cmds, envs = [], []

        def run(cmd, **kw):
            cmds.append(cmd)
            envs.append(kw.get("env"))
            return subprocess.CompletedProcess(cmd, 0, "", "")
        with patch.dict(os.environ, {"PORTAGE_DEBUG": "0", "USE": "", "PYTHON_TARGETS": "python3_14", "PORTAGE_REPOSITORIES": "[DEFAULT]", "PATH": "/usr/bin:/bin"}):
            rc, out = self.hook(run)
        self.assertEqual((rc, out), (0, ""))
        self.assertFalse([c for c in cmds if "--oneshot" in c], cmds)        # nothing is installed or reinstalled
        for e in envs:
            self.assertNotIn("PORTAGE_DEBUG", e)
            self.assertNotIn("USE", e)
            self.assertNotIn("PYTHON_TARGETS", e)
            self.assertNotIn("PORTAGE_REPOSITORIES", e)
            self.assertIn("PATH", e)

    def test_unchanged_state_is_skipped_without_a_single_command(self):
        host(self.r)
        calls = []

        def run(cmd, **kw):
            calls.append(cmd)
            return subprocess.CompletedProcess(cmd, 0, "", "")
        self.assertEqual(self.hook(run), (0, ""))
        first = len(calls)
        self.assertGreater(first, 0)            # the plan
        self.assertEqual(self.hook(run), (0, ""))
        self.assertEqual(len(calls), first)     # skipped
        self.assertIn("nothing changed", self.logtext())
        # a new world entry (or a changed repository) looks again
        os.makedirs(os.path.join(self.r, "var/lib/portage"))
        with open(os.path.join(self.r, "var/lib/portage/world"), "w") as f:
            f.write("app-misc/new\n")
        self.hook(run)
        self.assertGreater(len(calls), first)
        # --force looks although nothing changed
        n = len(calls)
        self.hook(run, "--force")
        self.assertGreater(len(calls), n)

    def test_repository_change_changes_the_fingerprint(self):
        os.makedirs(os.path.join(self.r, "var/db/repos/gentoo/metadata"))
        ts = os.path.join(self.r, "var/db/repos/gentoo/metadata/timestamp.chk")
        with open(ts, "w") as f:
            f.write("Thu, 31 Dec 2026 19:38:12 +0000\n")
        a = self.m.fingerprint(self.r)
        self.assertEqual(a, self.m.fingerprint(self.r))
        with open(ts, "w") as f:
            f.write("Thu, 31 Dec 2026 20:38:12 +0000\n")
        self.assertNotEqual(a, self.m.fingerprint(self.r))
        git = os.path.join(self.r, "var/db/repos/horcrux/.git/refs/heads")
        os.makedirs(git)
        with open(os.path.join(self.r, "var/db/repos/horcrux/.git/HEAD"), "w") as f:
            f.write("ref: refs/heads/main\n")
        with open(os.path.join(git, "main"), "w") as f:
            f.write("a" * 40 + "\n")
        b = self.m.fingerprint(self.r)
        with open(os.path.join(git, "main"), "w") as f:
            f.write("b" * 40 + "\n")
        self.assertNotEqual(b, self.m.fingerprint(self.r))

    def test_a_plan_that_fails_says_its_first_reason_in_the_log_only(self):
        host(self.r)
        text = ('\n!!! All binary packages that could satisfy "media-video/davinci-resolve:0" have been masked.\n'
                "!!! One of the following masked packages is required to complete your request:\n"
                "- media-video/davinci-resolve-21.2.0::canutethegreat-overlay (masked by: use flag configuration mismatch)\n\n"
                '(dependency required by "@selected" [set])\n(dependency required by "@world" [argument])\n')

        def run(cmd, **kw):
            return subprocess.CompletedProcess(cmd, 1, "", text)
        with patch.object(self.m, "HOOK_PLAN_WAIT", 0):
            rc, out = self.hook(run)
        self.assertEqual((rc, out), (0, ""))
        log = self.logtext()
        self.assertIn('!!! All binary packages that could satisfy "media-video/davinci-resolve:0" have been masked.', log)
        self.assertNotIn("dependency required by \"@selected\" [set]) |", log)
        self.assertFalse(os.path.exists(os.path.join(self.r, self.m.STAMP)) and self.m.load_stamp(self.r).get("clean"))      # not clean: tried again next sync

    def test_first_reason(self):
        f = self.m.first_reason
        self.assertEqual(f("\nCalculating dependencies ... done!\n!!! The ebuild selected has unmet requirements.\n(dependency required by x)\n"), "!!! The ebuild selected has unmet requirements.")
        self.assertEqual(f(""), "emerge gave no output")
        self.assertEqual(f("something odd\nmore\n"), "something odd")

    def test_real_gap_is_repaired_with_one_plain_line(self):
        libs(self.r, ("libc.so.6",))
        with_needed(self.r, "net-misc", "curl-8.23.0", "X86_64;/usr/bin/curl;;;libnghttp3.so.9,libc.so.6;x86_64\n")
        idx = os.path.join(self.r, "var/cache/edb/binhost/binhost.errant.solutions/amd64/openrc")
        os.makedirs(idx)
        with open(os.path.join(idx, "Packages"), "w") as f:
            f.write("CPV: net-libs/nghttp3-1.18.1\nBUILD_TIME: 15\nPROVIDES: x86_64: libnghttp3.so.9\n")
        cmds = []

        def run(cmd, **kw):
            cmds.append(cmd)
            if "=net-libs/nghttp3-1.18.1" in cmd:
                libs(self.r, ("libnghttp3.so.9",), ("net-libs", "nghttp3-1.18.1"))
            return subprocess.CompletedProcess(cmd, 0, "emerge noise that must not reach the terminal\n", "")
        rc, out = self.hook(run)
        self.assertEqual(rc, 0)
        self.assertEqual(len(out.strip().splitlines()), 1, out)
        self.assertIn("repaired", out)
        self.assertNotIn("noise", out)
        self.assertIn("noise", self.logtext())

    def test_an_unrepairable_gap_says_one_sentence_and_is_not_retried_every_sync(self):
        libs(self.r, ("libc.so.6",))
        with_needed(self.r, "net-misc", "curl-8.23.0", "X86_64;/usr/bin/curl;;;libnghttp3.so.9,libc.so.6;x86_64\n")
        cmds = []

        def run(cmd, **kw):
            cmds.append(cmd)
            return subprocess.CompletedProcess(cmd, 1, "!!! masked by: use flag configuration mismatch\n", "")
        rc, out = self.hook(run)
        lines = out.strip().splitlines()
        self.assertEqual(len(lines), 1, out)
        self.assertIn("net-misc/curl", lines[0])
        self.assertIn("emerge --oneshot net-misc/curl", lines[0])
        self.assertNotIn("masked by", out)
        n = len([c for c in cmds if "--oneshot" in c])
        self.assertGreater(n, 0)
        rc, out2 = self.hook(run)
        self.assertEqual(len(out2.strip().splitlines()), 1)                        # the owner is still told
        self.assertEqual(len([c for c in cmds if "--oneshot" in c]), n)           # but nothing is tried again

    def test_log_is_cut(self):
        with open(self.log, "w") as f:
            f.write("x\n" * 50)
        self.m.trim_log(self.log, keep=10)
        self.assertEqual(len(self.logtext().splitlines()), 50)      # small: kept
        with open(self.log, "w") as f:
            f.write("0123456789012345678901234567890123456789012345678901234567890123456789\n" * 100)
        self.m.trim_log(self.log, keep=10)
        self.assertEqual(len(self.logtext().splitlines()), 10)


class Env(unittest.TestCase):
    def test_clean_env(self):
        m = load()
        e = m.clean_env({"PATH": "/x", "HOME": "/h", "PORTAGE_DEBUG": "0", "USE": "", "LC_ALL": "C.UTF-8", "https_proxy": "p", "HX_RD_ROOT": "1", "VIDEO_CARDS": "intel"})
        self.assertEqual(e, {"PATH": "/x", "HOME": "/h", "https_proxy": "p", "HX_RD_ROOT": "1", "LC_MESSAGES": "C"})


if __name__ == "__main__":
    unittest.main()
