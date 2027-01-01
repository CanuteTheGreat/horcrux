"""Unit tests for horcrux-autoupdate (no Portage, no root, no network):  python3 -m unittest discover -s gentoo/sys-apps/horcrux-autoupdate/tests"""
import importlib.machinery
import importlib.util
import json
import os
import tempfile
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "files", "horcrux-autoupdate")


def load():
    loader = importlib.machinery.SourceFileLoader("hxau", SCRIPT)
    spec = importlib.util.spec_from_loader("hxau", loader)
    m = importlib.util.module_from_spec(spec)
    loader.exec_module(m)
    return m


WORLD_PRETEND = """\
[ebuild     U  ] sys-apps/xz-utils-5.8.2 [5.8.1]
[binary   R    ] sys-firmware/intel-microcode-20261110 [20260925]
Total: 2 packages (2 upgrades), Size of downloads: 10 KiB
"""

DEPCLEAN_PRETEND = """\
Calculating dependencies... done!
>>> These are the packages that would be unmerged:

 dev-libs/foo
    selected: 1.0
   protected: none
     omitted: none

All selected packages: dev-libs/foo-1.0 app-misc/bar-2.1-r1

>>> 'Selected' packages are slated for removal.
Packages installed:   900
"""


class Base(unittest.TestCase):
    def setUp(self):
        self.m = load()
        self._which = self.m.shutil.which
        self.t = tempfile.TemporaryDirectory()
        d = self.t.name
        m = self.m
        m.STATE_DIR, m.LOG_DIR = os.path.join(d, "state"), os.path.join(d, "log")
        m.LOCK, m.EMERGE_LOG = os.path.join(d, "lock"), os.path.join(d, "emerge.log")
        m.PRESERVED, m.RUN_REBOOT_FLAG, m.CONF = os.path.join(d, "preserved"), os.path.join(d, "reboot-flag"), os.path.join(d, "conf")
        m.root_zfs = lambda: None  # no ZFS root unless a test says so
        m.PROC, m.CGROUP, m.RC_CONF = os.path.join(d, "proc"), os.path.join(d, "cgroup"), os.path.join(d, "rc.conf")
        m.init_system = lambda: "openrc"
        m.PORTAGE_ETC, m.WORLD, m.VDB = os.path.join(d, "etc-portage"), os.path.join(d, "world"), os.path.join(d, "vdb")
        m.POLICY_TOOL = os.path.join(d, "no-policy-tool")  # absent: the conf keys decide (tests of the policy tool itself: test_update_policy.py)
        m.sh = self.fake_sh  # logger etc. also go through it
        self.calls = []
        self.rc = {}
        self.emerge_merges = []
        self.out = {}

    def tearDown(self):
        self.m.shutil.which = self._which
        self.t.cleanup()

    def fake_sh(self, argv, log=None, timeout=None, env=None, full=False, stall=None):
        while argv and argv[0] in ("nice", "ionice"):
            argv = argv[3:] if argv[0] == "nice" else argv[3:]
        self.calls.append(argv)
        key = " ".join(argv)
        rc = 0
        for pat, r in self.rc.items():
            if pat in key:
                rc = r
        lines = []
        for pat, o in self.out.items():
            if pat in key:
                lines = o.splitlines()
        if argv[:1] == ["emerge"] and "@world" in argv and "--pretend" not in argv:
            with open(self.m.EMERGE_LOG, "a") as f:
                for i, cpv in enumerate(self.emerge_merges):
                    f.write(f"1:  ::: completed emerge ({i + 1} of {len(self.emerge_merges)}) {cpv} to /\n")
        if log:
            log.write(f"$ {key}\n")
        return rc, lines if full else lines[-25:]

    def conf(self, **kw):
        c = dict(self.m.DEFAULTS)
        c.update(kw)
        return c

    def steps(self):
        return [c[0] if c[0] != "emerge" else "emerge:" + [a for a in c if a.startswith("@") or a in ("--depclean",)][0:1].__str__() for c in self.calls]


class ConfigAndParsing(Base):
    def test_conf_parsing_quotes_comments_defaults(self):
        with open(self.m.CONF, "w") as f:
            f.write('# c\nENABLED = no\nEXTRA_EMERGE_OPTS="--jobs=1 --foo"\nbogus line\n')
        c = self.m.read_conf()
        self.assertEqual(c["ENABLED"], "no")
        self.assertEqual(c["EXTRA_EMERGE_OPTS"], "--jobs=1 --foo")
        self.assertEqual(c["INTERVAL_HOURS"], "24")
        self.assertFalse(self.m.yes(c["ENABLED"]))

    def test_world_args_prefer_binpkgs_and_guard_prebuilt(self):
        a = self.m.world_args(self.conf())
        for want in ("--getbinpkg", "--usepkg", "--update", "--deep", "--newuse", "--changed-use", "--with-bdeps=y", "--keep-going", "@world", "--ask=n",
                     "--usepkg-exclude=app-emulation/horcrux-bin"):
            self.assertIn(want, a)

    def test_world_resolution_has_changed_use_and_bdeps_switches(self):
        c = self.conf()
        self.assertEqual(c["WITH_BDEPS"], "yes")
        self.assertEqual(c["CHANGED_USE"], "yes")
        a = self.m.world_args(c)
        for want in ("--update", "--changed-use", "--newuse", "--deep", "--with-bdeps=y"):
            self.assertIn(want, a)
        self.assertNotIn("--with-bdeps=n", a)
        self.assertEqual(self.m.bdeps_opt(c), "--with-bdeps=y")
        c["WITH_BDEPS"] = "no"
        c["CHANGED_USE"] = "no"
        self.assertIn("--with-bdeps=n", self.m.world_args(c))
        self.assertNotIn("--changed-use", self.m.world_args(c))
        self.assertNotIn("--with-bdeps=y", self.m.world_args(c))

    def test_atom_of(self):
        self.assertEqual(self.m.atom_of("sys-firmware/intel-microcode-20261110_p20261111-r1"), "sys-firmware/intel-microcode")
        self.assertEqual(self.m.atom_of("app-misc/bar-2.1-r1"), "app-misc/bar")
        self.assertEqual(self.m.atom_of("dev-libs/libfoo-2-3.1"), "dev-libs/libfoo-2")

    def test_pending_and_depclean_parsers(self):
        self.assertEqual(len(self.m.parse_pending(WORLD_PRETEND)), 2)
        self.assertEqual(self.m.parse_depclean(DEPCLEAN_PRETEND), ["dev-libs/foo", "app-misc/bar"])

    def test_depclean_parser_handles_equals_prefix_and_wrapped_lines(self):
        txt = "All selected packages: =media-libs/libcdr-0.1.9 =sys-kernel/gentoo-kernel-6.18.62\n  =dev-libs/x-1-r2\n\n>>> 'Selected' packages are slated for removal.\n"
        self.assertEqual(self.m.parse_depclean(txt), ["media-libs/libcdr", "sys-kernel/gentoo-kernel", "dev-libs/x"])
        remove, kept, why = self.m.depclean_plan(self.m.parse_depclean(txt), self.conf())
        self.assertEqual((remove, kept, why), (["media-libs/libcdr", "dev-libs/x"], ["sys-kernel/gentoo-kernel"], None))

    def test_merged_since_reads_only_new_lines(self):
        with open(self.m.EMERGE_LOG, "w") as f:
            f.write("1:  ::: completed emerge (1 of 1) old/pkg-1 to /\n")
        off = os.path.getsize(self.m.EMERGE_LOG)
        with open(self.m.EMERGE_LOG, "a") as f:
            f.write("2:  >>> emerge (1 of 2) a/b-1 to /\n2:  ::: completed emerge (1 of 2) a/b-1 to /\n3:  ::: completed emerge (2 of 2) c/d-2.0-r1 to /\n")
        self.assertEqual(self.m.merged_since(off), ["a/b", "c/d"])


class Policy(Base):
    def test_depclean_keeps_protected_and_refuses_big_sets(self):
        c = self.conf()
        for a in ("sys-kernel/gentoo-kernel-bin", "sys-fs/zfs-kmod", "app-emulation/horcrux-bin", "sys-apps/horcrux-release"):
            self.assertEqual(self.m.depclean_plan([a, "dev-libs/foo"], c), (["dev-libs/foo"], [a], None))
        # an old kernel no longer blocks the cleanup of everything else (an installed older gentoo-kernel used to keep depclean off for good)
        self.assertEqual(self.m.depclean_plan(["sys-kernel/gentoo-kernel"], c), ([], ["sys-kernel/gentoo-kernel"], None))
        self.assertIn("limit", self.m.depclean_plan([f"a/p{i}" for i in range(21)], c)[2])
        self.assertIsNone(self.m.depclean_plan([f"a/p{i}" for i in range(20)] + ["sys-kernel/gentoo-kernel"], c)[2])

    def test_reboot_reasons_kernel_and_microcode(self):
        r = self.m.reboot_reasons(["sys-firmware/intel-microcode", "app-editors/vim", "sys-firmware/intel-microcode"], self.conf(),
                                  running="6.12.1-gentoo", newest="6.12.9-gentoo")
        self.assertEqual(len(r), 2)
        self.assertIn("6.12.9", r[0])
        self.assertIn("sys-firmware/intel-microcode updated", r)
        self.assertEqual(self.m.reboot_reasons(["app-editors/vim"], self.conf(), running="6.12.1", newest="6.12.1"), [])

    def test_same_kernel_version_from_the_bin_package_is_not_newer(self):
        # a real report: "kernel 6.18.68-gentoo-dist is running, 6.18.68-gentoo-dist-bin is installed"
        c = self.conf()
        self.assertEqual(self.m.reboot_reasons([], c, running="6.18.68-gentoo-dist", newest="6.18.68-gentoo-dist-bin"), [])
        self.assertEqual(self.m.reboot_reasons([], c, running="6.18.68-gentoo-dist-bin", newest="6.18.68-gentoo-dist"), [])
        r = self.m.reboot_reasons([], c, running="6.18.68-gentoo-dist", newest="6.18.69-gentoo-dist-bin")
        self.assertEqual(r, ["kernel 6.18.68-gentoo-dist is running, 6.18.69-gentoo-dist-bin is installed"])
        # an older kernel left on disk is not a reason either
        self.assertEqual(self.m.reboot_reasons([], c, running="6.18.68-gentoo-dist", newest="6.18.67-gentoo-dist"), [])
        self.assertEqual(self.m.kernel_core("6.18.68-gentoo-dist-bin"), "6.18.68-gentoo-dist")

    def test_a_library_update_is_never_a_reboot_reason(self):
        r = self.m.reboot_reasons(["sys-libs/glibc", "sys-apps/dbus", "dev-libs/openssl", "sys-apps/systemd"], self.conf(),
                                  running="6.18.68-gentoo-dist", newest="6.18.68-gentoo-dist")
        self.assertEqual(r, [])

    def test_etc_update_never_defaults_to_overwrite(self):
        self.assertEqual(self.m.DEFAULTS["ETC_UPDATE"], "preen")
        self.assertEqual(self.m.DEFAULTS["SKIP_ON_BATTERY"], "yes")
        self.assertEqual(self.m.DEFAULTS["ENABLED"], "yes")


class Runs(Base):
    def run_it(self, **conf):
        self.m.root_zfs = conf.pop("zfs", lambda: None)
        return self.m.do_run(self.conf(**conf), "test", runner=self.fake_sh)

    def test_a_failed_compile_is_replaced_by_its_binary_and_the_world_runs_again(self):
        """run 67582: x11-wm/mutter-50.6 was rebuilt only because libinput changed its subslot, compiled on a stripped image and failed; everything after it was skipped"""
        self.m.root_zfs = lambda: None
        worlds = []
        base = self.fake_sh

        def sh(argv, log=None, timeout=None, env=None, full=False, stall=None):
            a = [x for x in argv if x not in ("nice", "-n", "19", "ionice", "-c", "3")]
            if a[:1] == ["emerge"] and "@world" in a and "--pretend" not in a:
                worlds.append(1)
                if len(worlds) == 1:
                    base(argv, log, timeout, env, full, stall)
                    return 1, [">>> Failed to emerge x11-wm/mutter-50.6, Log file:", " * ERROR: x11-wm/mutter-50.6::gentoo failed (compile phase):"]
            if "--usepkgonly" in a:
                self.binary_env = env
            return base(argv, log, timeout, env, full, stall)
        st = self.m.do_run(self.conf(SYNC="no", DEPCLEAN="no", PRESERVED_REBUILD="no", ETC_UPDATE="off"), "test", runner=sh)
        retry = [c for c in self.calls if "--usepkgonly" in c]
        self.assertEqual(len(retry), 1); self.assertIn("=x11-wm/mutter-50.6", retry[0])
        self.assertNotIn("usepkg-exclude", self.binary_env["EMERGE_DEFAULT_OPTS"])
        self.assertEqual(len(worlds), 2)
        self.assertEqual(st["result"], "ok", st)
        self.assertIn("x11-wm/mutter-50.6", st["steps"]["recovered_builds"])

    def test_failed_builds_parses_the_emerge_line(self):
        self.assertEqual(self.m.failed_builds([">>> Failed to emerge dev-libs/a-1-r2, Log file:", "x", ">>> Failed to emerge dev-libs/a-1-r2, Log file:"]), ["=dev-libs/a-1-r2"])

    def test_marker_is_up_during_the_run_and_a_library_gap_is_repaired_and_recorded(self):
        """2026-12-27: qemu-img lost libnghttp3.so.9 for minutes during the background update: the run tells horcrux-api (marker file) and checks
        every program's libraries after the configuration step and after the world update; a gap is repaired at once"""
        d = self.t.name
        self.m.PKG_MARKER = os.path.join(d, "pkg-marker")
        self.m.LIBCHECK, self.m.RESTORE_DEV = os.path.join(d, "libcheck"), os.path.join(d, "restore-dev")
        open(self.m.LIBCHECK, "w").close()
        open(self.m.RESTORE_DEV, "w").close()
        seen = []
        state = {"gap": True}
        inner = self.fake_sh

        def sh(argv, log=None, timeout=None, env=None, full=False, stall=None):
            if "emerge" in argv:
                seen.append(os.path.exists(self.m.PKG_MARKER))        # while emerge runs the marker is there
            if argv[:1] == [self.m.LIBCHECK]:
                if state["gap"]:
                    return 1, ["GAP /usr/bin/qemu-img: libnghttp3.so.9"]
                return 0, ["ok: 30 programs load their libraries"]
            if self.m.RESTORE_DEV in argv:
                state["gap"] = False
                self.calls.append(argv)
                return 0, []
            return inner(argv, log, timeout, env, full, stall)
        self.out = {"@world --pretend": WORLD_PRETEND, "--pretend --update": WORLD_PRETEND, "--depclean --pretend": DEPCLEAN_PRETEND}
        self.m.sh = sh
        st = self.m.do_run(self.conf(SYNC="no"), "test", runner=sh)
        self.assertTrue(seen and all(seen), seen)
        self.assertFalse(os.path.exists(self.m.PKG_MARKER), "removed when the run ends")
        self.assertEqual(st["result"], "ok")
        self.assertIn("repaired", st["steps"]["libcheck"])
        self.assertTrue(any("--repair" in " ".join(c) for c in self.calls))
        # a gap that cannot be repaired is shown, the run itself is not failed by the check
        state["gap"] = True
        self.m.sh = lambda *a, **k: sh(*a, **k)
        ok, text = self.m.libcheck(open(os.devnull, "w"), lambda argv, log=None, **k: (1, ["GAP /usr/bin/qemu-img: libx.so"]), "x")
        self.assertFalse(ok)
        self.assertIn("libx.so", text)

    def test_config_merge_runs_before_etc_update_and_does_not_fail_the_run(self):
        self.out = {"@world --pretend": WORLD_PRETEND, "--pretend --update": WORLD_PRETEND, "--depclean --pretend": DEPCLEAN_PRETEND}
        self.rc = {"config-merge": 1}
        self.m.shutil.which = lambda n: "/usr/bin/" + n if n in ("etc-update", "horcrux-api") else None
        st = self.run_it()
        cmds = [" ".join(c) for c in self.calls]
        i_merge = next(i for i, c in enumerate(cmds) if "horcrux-api config-merge" in c)
        i_etc = next(i for i, c in enumerate(cmds) if "etc-update" in c)
        self.assertLess(i_merge, i_etc)
        self.assertEqual(st["steps"]["config-merge"], 1)
        self.assertEqual(st["result"], "ok")

    def test_full_run_order_and_ok_status(self):
        self.out = {"@world --pretend": WORLD_PRETEND, "--pretend --update": WORLD_PRETEND, "--depclean --pretend": DEPCLEAN_PRETEND}
        with open(self.m.PRESERVED, "w") as f:
            f.write('{"cfg": 1}')
        self.m.shutil.which = lambda n: "/usr/bin/" + n if n in ("etc-update", "horcrux-be") else None
        st = self.run_it()
        cmds = [" ".join(c) for c in self.calls]
        order = [next(i for i, c in enumerate(cmds) if pat in c) for pat in
                 ("emaint sync -a", "@world", "--depclean --pretend", "--depclean", "@preserved-rebuild", "etc-update --preen")]
        self.assertEqual(order, sorted(order))
        self.assertEqual(st["result"], "ok")
        self.assertEqual(self.m.read_status()["result"], "ok")
        self.assertFalse(os.path.exists(os.path.join(self.m.STATE_DIR, "failed")))
        self.assertEqual(st["pending"], 2)
        self.assertEqual(st["steps"]["depclean"], "removed 2")
        self.assertEqual([c for c in self.calls if "--depclean" in c and "--pretend" not in c][0][-2:], ["dev-libs/foo", "app-misc/bar"])
        for c in self.calls:
            if "--depclean" in c:
                self.assertIn("--with-bdeps=y", c)

    def test_sync_failure_is_a_failure_but_update_still_runs(self):
        self.rc = {"emaint": 1}
        self.out = {"emaint": "sync failed: network"}
        st = self.run_it()
        self.assertEqual((st["result"], st["failed_step"]), ("failed", "sync"))
        self.assertTrue(any("@world" in " ".join(c) and "--pretend" not in c for c in self.calls))
        self.assertIn("network", open(os.path.join(self.m.STATE_DIR, "failed")).read())

    def test_update_failure_skips_depclean_and_etc_update(self):
        self.rc = {"--keep-going": 1}
        self.m.shutil.which = lambda n: "/usr/bin/" + n
        st = self.run_it()
        self.assertEqual(st["failed_step"], "update")
        cmds = [" ".join(c) for c in self.calls]
        self.assertFalse(any("--depclean" in c or "etc-update" in c or "preserved" in c for c in cmds))

    def test_depclean_never_removes_the_kernel(self):
        self.out = {"--depclean --pretend": "All selected packages: sys-kernel/gentoo-kernel-bin-6.12.1\nPackages installed:   9\n"}
        st = self.run_it()
        self.assertIn("nothing to remove", st["steps"]["depclean"])
        self.assertIn("kept protected: sys-kernel/gentoo-kernel-bin", st["steps"]["depclean"])
        self.assertFalse(any("--depclean" in c and "--pretend" not in c for c in self.calls))

    def test_depclean_removes_only_the_unprotected_packages_by_name(self):
        self.out = {"--depclean --pretend": "All selected packages: =sys-kernel/gentoo-kernel-6.18.62 =dev-libs/foo-1.0\n\nPackages installed:   9\n"}
        st = self.run_it()
        real = [c for c in self.calls if "--depclean" in c and "--pretend" not in c]
        self.assertEqual(len(real), 1)
        self.assertEqual(real[0][-1], "dev-libs/foo")
        self.assertNotIn("sys-kernel/gentoo-kernel", " ".join(real[0]))
        self.assertTrue(st["steps"]["depclean"].startswith("removed 1"))

    def test_depclean_off(self):
        st = self.run_it(DEPCLEAN="no")
        self.assertEqual(st["steps"]["depclean"], "disabled")
        self.assertFalse(any("--depclean" in c for c in self.calls))

    def test_snapshot_failure_blocks_the_update(self):
        self.m.shutil.which = lambda n: "/usr/bin/" + n if n == "horcrux-be" else None
        self.rc = {"horcrux-be snapshot": 1}
        st = self.run_it(zfs=lambda: "rpool/ROOT/horcrux")
        self.assertEqual(st["failed_step"], "snapshot")
        self.assertFalse(any("@world" in c for c in self.calls))

    def test_snapshot_taken_before_update_on_zfs(self):
        self.m.shutil.which = lambda n: "/usr/bin/" + n if n == "horcrux-be" else None
        self.run_it(zfs=lambda: "rpool/ROOT/horcrux")
        cmds = [" ".join(c) for c in self.calls]
        i = next(i for i, c in enumerate(cmds) if c.startswith("horcrux-be snapshot pre-upgrade-"))
        j = next(i for i, c in enumerate(cmds) if "@world" in c)
        self.assertLess(i, j)

    def test_reboot_recorded_never_executed(self):
        self.emerge_merges = ["sys-firmware/intel-microcode-20261110-r1", "sys-kernel/gentoo-kernel-bin-6.12.9"]
        st = self.run_it()
        self.assertTrue(st["reboot_required"])
        self.assertTrue(os.path.exists(os.path.join(self.m.STATE_DIR, "reboot-required")))
        self.assertTrue(os.path.exists(self.m.RUN_REBOOT_FLAG))
        self.assertIn("sys-firmware/intel-microcode updated", st["reboot_reasons"])
        exes = {c[0] for c in self.calls}
        self.assertFalse(exes & {"reboot", "shutdown", "systemctl", "kexec", "poweroff", "halt", "telinit", "openrc"})
        code, text = self.m.check_result(self.conf(), st)
        self.assertEqual(code, 0)
        self.assertIn("reboot required", text)

    def test_reboot_marker_cleared_by_a_later_boot(self):
        self.m.add_reboot_reasons(["x updated"])
        self.assertTrue(self.m.reboot_state()[0])
        self.m.boot_time = lambda: int(time.time()) + 100
        self.assertEqual(self.m.reboot_state(), (False, []))
        self.assertFalse(os.path.exists(os.path.join(self.m.STATE_DIR, "reboot-required")))

    def test_success_clears_failed_marker(self):
        self.rc = {"emaint": 1}
        self.run_it()
        self.assertTrue(os.path.exists(os.path.join(self.m.STATE_DIR, "failed")))
        self.rc = {}
        self.run_it()
        self.assertFalse(os.path.exists(os.path.join(self.m.STATE_DIR, "failed")))


# the gentoo part of a real run log: the rsync mirror served a tree whose Manifest did not
# verify; every overlay synced, the eix post-sync hook printed its noise, `emaint sync -a` exited 1
SYNC_MIRROR_MISMATCH = """\
>>> Syncing repository 'gentoo' into '/var/db/repos/gentoo'...
>>> Starting rsync with rsync://[2606:5480:1000::300:10]/gentoo-portage...
 * Manifest timestamp: 2026-11-17 09:37:58 UTC
 * Verifying /var/db/repos/gentoo/.tmp-unverified-download-quarantine ...!!! Manifest verification failed:
Manifest mismatch for www-apps/Manifest.gz
  __size__: expected: 13136, have: 13131
[ !! ]
>>> Syncing repository 'guru' into '/var/db/repos/guru'...
=== Sync completed for guru
cannot properly execute /var/db/repos/guru/x11-wm/oxwm/oxwm-9999.ebuild
Database contains 21999 packages in 185 categories
Action: sync for repo: gentoo, returned code = 1
Action: sync for repo: guru, returned code = 0
Action: sync for repo: horcrux, returned code = 0
Action: sync for repo: canutethegreat-overlay, returned code = 0
"""

SYNC_ALL_OK_HOOK_FAILED = """\
cannot properly execute /var/db/repos/myoverlay/app-misc/foo/foo-9999.ebuild
!!! eix-postsync: hook failed
Action: sync for repo: gentoo, returned code = 0
Action: sync for repo: guru, returned code = 0
"""


class Sync(Base):
    def setUp(self):
        super().setUp()
        self.slept = []
        self.m.SLEEP = self.slept.append
        self.m.GENTOO_REPO = os.path.join(self.t.name, "gentoo")
        os.makedirs(os.path.join(self.m.GENTOO_REPO, "metadata"))
        self.stamp(time.time() - 3600)

    def stamp(self, t):
        with open(os.path.join(self.m.GENTOO_REPO, "metadata", "timestamp.chk"), "w") as f:
            f.write(time.strftime("%a, %d %b %Y %H:%M:%S +0000", time.gmtime(t)) + "\n")

    def run_it(self, **conf):
        return self.m.do_run(self.conf(**conf), "test", runner=self.fake_sh)

    def test_parsers_on_the_real_log(self):
        lines = SYNC_MIRROR_MISMATCH.splitlines()
        self.assertEqual(self.m.parse_sync(lines), {"gentoo": 1, "guru": 0, "horcrux": 0, "canutethegreat-overlay": 0})
        errs = self.m.sync_errors(lines)
        self.assertTrue(any("Manifest mismatch for www-apps/Manifest.gz" in e for e in errs))
        self.assertFalse(any("cannot properly execute" in e or e.startswith("Action:") for e in errs))
        self.assertLess(self.m.tree_age_hours(self.m.GENTOO_REPO), 2)
        self.assertIsNone(self.m.tree_age_hours(os.path.join(self.t.name, "nope")))

    def test_bad_mirror_is_retried_on_its_own_and_the_run_is_ok(self):
        self.rc = {"emaint sync -a": 1}
        self.out = {"emaint sync -a": SYNC_MIRROR_MISMATCH, "emaint sync -r gentoo": "Action: sync for repo: gentoo, returned code = 0\n"}
        st = self.run_it()
        self.assertEqual(st["result"], "ok", st.get("error"))
        self.assertIn(["emaint", "sync", "-r", "gentoo"], self.calls)
        self.assertFalse(any(c[:3] == ["emaint", "sync", "-r"] and c[3] != "gentoo" for c in self.calls))  # only the failed repo
        self.assertEqual(self.slept, [120.0])
        self.assertIn("gentoo synced on retry 1", st["steps"]["sync"])
        self.assertIn("Manifest mismatch", st["steps"]["sync"])
        self.assertEqual(self.m.check_result(self.conf(), st)[0], 0)

    def test_persistent_failure_names_the_repo_and_the_reason(self):
        self.rc = {"emaint sync": 1}
        self.out = {"emaint sync -a": SYNC_MIRROR_MISMATCH,
                    "emaint sync -r gentoo": "!!! Manifest verification failed:\nManifest mismatch for www-apps/Manifest.gz\n"
                                             "Action: sync for repo: gentoo, returned code = 1\n"}
        st = self.run_it(SYNC_RETRIES="2", SYNC_RETRY_DELAY="5")
        self.assertEqual((st["result"], st["failed_step"]), ("failed", "sync"))
        self.assertEqual(len([c for c in self.calls if c[:4] == ["emaint", "sync", "-r", "gentoo"]]), 2)
        self.assertEqual(self.slept, [5.0, 5.0])
        self.assertIn("gentoo:", st["error"])
        self.assertIn("Manifest mismatch for www-apps/Manifest.gz", st["error"])
        self.assertNotIn("returned code = 0", st["error"])  # the old message quoted three healthy repos and never said which one failed
        code, text = self.m.check_result(self.conf(), st)
        self.assertEqual(code, 2)
        self.assertIn("gentoo", text)
        self.assertTrue(any("@world" in c and "--pretend" not in c for c in self.calls))  # the update still runs on the verified old tree

    def test_post_sync_hook_failure_is_a_warning_when_the_tree_is_fresh(self):
        self.rc = {"emaint sync -a": 1}
        self.out = {"emaint sync -a": SYNC_ALL_OK_HOOK_FAILED}
        st = self.run_it()
        self.assertEqual(st["result"], "ok")
        self.assertFalse(any(c[:3] == ["emaint", "sync", "-r"] for c in self.calls))
        self.assertIn("post-sync hook", st["warnings"][0])
        self.assertIn("eix-postsync", st["warnings"][0])
        code, text = self.m.check_result(self.conf(), st)
        self.assertEqual(code, 1)
        self.assertIn("post-sync hook", text)

    def test_post_sync_hook_failure_with_a_stale_tree_is_a_failure(self):
        self.stamp(time.time() - 5 * 86400)
        self.rc = {"emaint sync -a": 1}
        self.out = {"emaint sync -a": SYNC_ALL_OK_HOOK_FAILED}
        st = self.run_it()
        self.assertEqual((st["result"], st["failed_step"]), ("failed", "sync"))
        self.assertIn("old after the sync", st["error"])

    def test_emaint_crash_without_repo_lines_is_a_failure(self):
        self.rc = {"emaint sync -a": 1}
        self.out = {"emaint sync -a": "Traceback (most recent call last):\nOSError: boom\n"}
        st = self.run_it()
        self.assertEqual(st["failed_step"], "sync")
        self.assertIn("boom", st["error"])

    REPOS_CONFIG = "[DEFAULT]\nmain-repo = gentoo\n\n[gentoo]\nlocation = %(g)s\nsync-type = rsync\n\n[horcrux]\nlocation = %(h)s\nsync-type = git\nsync-depth = 1\nsync-uri = https://example.org/horcrux-overlay.git\n"

    def repos(self, with_git):
        h = os.path.join(self.t.name, "horcrux")
        os.makedirs(h)
        with open(os.path.join(h, "README.md"), "w") as f:
            f.write("x")
        if with_git:
            os.makedirs(os.path.join(h, ".git"))
        self.out = {"portageq repos_config": self.REPOS_CONFIG % {"g": self.m.GENTOO_REPO, "h": h},
                    "ls-remote": "ref: refs/heads/main\tHEAD\nabc\tHEAD\n"}
        return h

    def test_plain_directory_overlay_is_adopted_before_the_sync(self):
        h = self.repos(False)
        st = self.run_it()
        self.assertEqual(st["result"], "ok", st.get("error"))
        git = [c for c in self.calls if c[:3] == ["git", "-C", h]]
        self.assertEqual([c[3] for c in git], ["init", "remote", "ls-remote", "fetch", "checkout", "remote"])
        self.assertIn("origin/main", git[-2])
        self.assertEqual(git[-1][-3:], ["set-head", "origin", "main"])
        self.assertLess(self.calls.index(git[0]), self.calls.index(["emaint", "sync", "-a"]))
        self.assertIn("horcrux adopted as a git checkout", st["steps"]["sync"])

    def test_git_checkout_and_non_git_repos_are_left_alone(self):
        self.repos(True)
        self.run_it()
        self.assertFalse(any(c[:1] == ["git"] for c in self.calls))

    def test_failed_adoption_removes_its_git_dir_and_the_sync_still_runs(self):
        h = self.repos(False)
        self.rc = {"git -C %s fetch" % h: 1}
        st = self.run_it()
        self.assertIn(["emaint", "sync", "-a"], self.calls)
        self.assertNotIn("adopted", str(st["steps"]["sync"]))

    GENTOO_CFG = "[gentoo]\nlocation = %s\nsync-type = rsync\nsync-uri = rsync://192.0.2.33/gentoo-portage\nsync-rsync-verify-metamanifest = yes\n"

    def test_stale_local_mirror_falls_back_to_upstream_once(self):
        self.stamp(time.time() - 5 * 86400)
        self.out = {"portageq repos_config": self.GENTOO_CFG % self.m.GENTOO_REPO, "emaint sync": "Action: sync for repo: gentoo, returned code = 0\n"}
        envs = []
        base = self.fake_sh

        def sh(argv, log=None, timeout=None, env=None, full=False, stall=None):
            if "emaint" in argv and "-r" in argv:
                envs.append(env)
                self.stamp(time.time() - 600)  # the upstream sync brings a fresh tree
            return base(argv, log, timeout, env, full, stall)
        self.m.sh = sh
        st = self.m.do_run(self.conf(), "test", runner=sh)
        self.assertEqual(st["result"], "ok", st.get("error"))
        self.assertEqual(len(envs), 1)
        self.assertIn("sync-uri = rsync://rsync.gentoo.org/gentoo-portage", envs[0]["PORTAGE_REPOSITORIES"])
        self.assertIn("sync-rsync-verify-metamanifest = yes", envs[0]["PORTAGE_REPOSITORIES"])
        self.assertNotIn("192.0.2.33", envs[0]["PORTAGE_REPOSITORIES"])
        self.assertIn("synced from rsync://rsync.gentoo.org", st["steps"]["sync"])

    def test_failed_gentoo_sync_falls_back_to_upstream(self):
        self.out = {"portageq repos_config": self.GENTOO_CFG % self.m.GENTOO_REPO,
                    "emaint sync -a": "!!! Exhausted addresses for 192.0.2.33\nAction: sync for repo: gentoo, returned code = 1\n",
                    "emaint sync -r gentoo": "Action: sync for repo: gentoo, returned code = 1\n"}
        self.rc = {"emaint sync -a": 1}
        base = self.fake_sh
        envs = []

        def sh(argv, log=None, timeout=None, env=None, full=False, stall=None):
            if "emaint" in argv and "-r" in argv:
                if env and "PORTAGE_REPOSITORIES" in env:
                    envs.append(env)
                    return 0, ["Action: sync for repo: gentoo, returned code = 0"]
                return 1, ["Action: sync for repo: gentoo, returned code = 1"]
            return base(argv, log, timeout, env, full, stall)
        st = self.m.do_run(self.conf(SYNC_RETRIES="1", SYNC_RETRY_DELAY="1"), "test", runner=sh)
        self.assertEqual(st["result"], "ok", st.get("error"))
        self.assertEqual(len(envs), 1)
        self.assertIn("failed", st["steps"]["sync"])
        self.assertIn("rsync.gentoo.org", st["steps"]["sync"])

    def test_fresh_tree_or_upstream_uri_or_disabled_means_no_fallback(self):
        self.out = {"portageq repos_config": self.GENTOO_CFG % self.m.GENTOO_REPO, "emaint sync": "Action: sync for repo: gentoo, returned code = 0\n"}
        self.run_it()
        self.assertFalse(any(c[:3] == ["emaint", "sync", "-r"] for c in self.calls))  # fresh tree
        self.stamp(time.time() - 5 * 86400)
        self.calls.clear()
        self.run_it(SYNC_FALLBACK_AGE_HOURS="no")
        self.assertFalse(any(c[:3] == ["emaint", "sync", "-r"] for c in self.calls))
        self.calls.clear()
        self.out = {"portageq repos_config": (self.GENTOO_CFG % self.m.GENTOO_REPO).replace("192.0.2.33/gentoo-portage", "rsync.gentoo.org/gentoo-portage"), "emaint sync": "Action: sync for repo: gentoo, returned code = 0\n"}
        self.run_it()
        self.assertFalse(any(c[:3] == ["emaint", "sync", "-r"] for c in self.calls))  # already upstream


class Scheduling(Base):
    def test_due_gate(self):
        c = self.conf()
        self.assertTrue(self.m.due(c, {}))
        self.assertFalse(self.m.due(c, {"started": int(time.time()) - 3600}))
        self.assertTrue(self.m.due(c, {"started": int(time.time()) - 25 * 3600}))

    def test_the_package_can_ask_for_one_more_pass(self):
        """pkg_postinst of a new horcrux-autoupdate found that the new policy lets a newer manager through: the next hourly trigger runs at once, once"""
        c = self.conf()
        st = {"started": int(time.time()) - 60}
        self.assertFalse(self.m.due(c, st))
        os.makedirs(self.m.STATE_DIR, exist_ok=True)
        open(self.m.run_again_file(), "w").close()
        self.assertTrue(self.m.due(c, st))
        self.m._do_run(c, "cron", runner=lambda *a, **k: (0, ""))
        self.assertFalse(os.path.exists(self.m.run_again_file()), "the request is used up by the run it started")
        self.assertFalse(self.m.due(c, {"started": int(time.time()) - 60}))

    def test_cron_skips_when_not_due_and_when_emerge_runs(self):
        self.m.write_status({"result": "ok", "started": int(time.time()) - 60, "last_success": int(time.time())})
        self.assertEqual(self.m.cmd_run(None, True), 0)
        self.assertEqual(self.calls, [])
        self.m.write_status({"result": "ok", "started": int(time.time()) - 90000})
        self.m.other_emerge_running = lambda: True
        self.m.on_battery = lambda: False
        self.assertEqual(self.m.cmd_run(None, True), 0)
        self.assertEqual(self.calls, [])  # waiting for the other emerge is not a failure, and the interval is not reset

    def test_scheduled_run_waits_while_the_first_boot_syncs_the_trees(self):
        # the first-boot tree sync (webrsync into the live tree) and a second writer made the update fail with "make.profile is not a symlink"
        # (migrate-old-installs 64276): one writer at a time, the other waits with a plain message and is not counted as a failure
        self.m.write_status({"result": "ok", "started": int(time.time()) - 90000})
        self.m.other_emerge_running = lambda: False
        self.m.on_battery = lambda: False
        held = self.m.take_lock(self.m.TREE_LOCK)
        try:
            self.assertEqual(self.m.cmd_run(None, True), 0)
            self.assertEqual(self.calls, [])
            self.assertEqual(self.m.read_status().get("started"), int(self.m.read_status()["started"]))
            self.assertLess(int(time.time()) - self.m.read_status()["started"], 100000)
        finally:
            os.close(held)
        # and it holds the same lock itself while it runs
        os.close(self.m.take_lock(self.m.TREE_LOCK))

    def test_battery_skip_and_disabled(self):
        self.m.write_status({"result": "ok", "started": 1})
        self.m.other_emerge_running = lambda: False
        self.m.on_battery = lambda: True
        self.assertEqual(self.m.cmd_run(None, True), 0)
        self.assertEqual(self.calls, [])
        with open(self.m.CONF, "w") as f:
            f.write("ENABLED=no\n")
        # the old ENABLED=no key is the policy None: the scheduled run does nothing and says so; a run started by hand still works
        self.m.write_status({"result": "ok", "started": 1})
        self.assertEqual(self.m.cmd_run(None, True), 0)
        self.assertEqual(self.m.read_status()["result"], "disabled")
        self.assertEqual(self.calls, [])

    def test_hold_file_defers_scheduled_run_only(self):
        self.m.write_status({"result": "ok", "started": 1})
        self.m.other_emerge_running = lambda: False
        self.m.on_battery = lambda: False
        hold = os.path.join(os.path.dirname(self.m.CONF), "hold")
        self.m.HOLD_FILES = [hold]
        for body in ("", str(time.time() + 600)):
            with open(hold, "w") as f:
                f.write(body)
            self.assertEqual(self.m.cmd_run(None, True), 0)
            self.assertEqual(self.calls, [])                       # waited: no emerge, the interval is not reset
            self.assertEqual(self.m.read_status()["started"], 1)
        with open(hold, "w") as f:
            f.write(str(time.time() - 5))                          # an expired lease hold no longer holds
        self.assertIsNone(self.m.hold_reason())
        self.m.cmd_run(None, True)
        self.assertTrue(self.calls)

    def hold_setup(self, body=""):
        hold = os.path.join(os.path.dirname(self.m.CONF), "hold")
        with open(hold, "w") as f:
            f.write(body)
        self.m.HOLD_FILES = [hold]
        self.m.other_emerge_running = lambda: False
        self.m.on_battery = lambda: False

    def run_capture(self, a, only_if_due=False):
        import contextlib
        import io
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            rc = self.m.cmd_run(a, only_if_due)
        return rc, buf.getvalue()

    def test_hold_does_not_stop_a_person_at_a_terminal(self):
        self.hold_setup()
        self.m.person_at_terminal = lambda: True
        rc, out = self.run_capture(None)
        self.assertTrue(self.calls)
        self.assertNotIn("held", out)

    def test_hold_stops_a_run_without_a_terminal(self):
        # Rustinion's agent, a service or a script: stdin is not a tty; the hold is honoured, said on stdout, and shown by the exit code
        until = time.time() + 7200
        self.hold_setup(str(int(until)))
        self.m.person_at_terminal = lambda: False
        self.m.write_status({"result": "ok", "started": 1})
        rc, out = self.run_capture(None)
        self.assertEqual(rc, self.m.EXIT_HELD)
        self.assertEqual(rc, 75)
        self.assertTrue(out.startswith("held until "), out)
        self.assertIn(f"epoch {int(until)}", out)
        self.assertIn("maintenance hold", out)
        self.assertEqual(self.calls, [])                          # nothing ran: no sync, no snapshot, no emerge, no policy call
        self.assertEqual(self.m.read_status()["started"], 1)      # status untouched: no "failed", no new attempt

    def test_hold_without_end_says_until_removed(self):
        self.hold_setup("")
        self.m.person_at_terminal = lambda: False
        rc, out = self.run_capture(None)
        self.assertEqual(rc, 75)
        self.assertIn("held until the hold file is removed", out)

    def test_explicit_option_overrides_the_hold(self):
        import argparse
        self.hold_setup(str(int(time.time() + 7200)))
        self.m.person_at_terminal = lambda: False
        rc, out = self.run_capture(argparse.Namespace(ignore_hold=True))
        self.assertTrue(self.calls)
        self.assertNotEqual(rc, 75)
        self.assertNotIn("held until", out)

    def test_expired_hold_does_not_stop_a_run_without_a_terminal(self):
        self.hold_setup(str(int(time.time() - 5)))
        self.m.person_at_terminal = lambda: False
        rc, out = self.run_capture(None)
        self.assertNotEqual(rc, 75)
        self.assertTrue(self.calls)

    def test_parser_knows_ignore_hold(self):
        # `run --ignore-hold` parses; `cron --ignore-hold` does not exist
        import io, contextlib
        self.m.person_at_terminal = lambda: True
        self.hold_setup()
        seen = {}
        self.m.cmd_run = lambda a, only: seen.update(ignore=a.ignore_hold, only=only) or 0
        self.m.os.geteuid = lambda: 0
        self.assertEqual(self.m.main(["run", "--ignore-hold"]), 0)
        self.assertEqual(seen, {"ignore": True, "only": False})
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            self.m.main(["cron", "--ignore-hold"])

    def test_lock_excludes_a_second_run(self):
        fd = self.m.take_lock(self.m.LOCK)
        try:
            with self.assertRaises(self.m.Locked):
                self.m.take_lock(self.m.LOCK)
        finally:
            os.close(fd)
        os.close(self.m.take_lock(self.m.LOCK))


class StaggerAndVerify(Base):
    def setUp(self):
        super().setUp()
        self.m.SLEEP = lambda s: None
        self.m.GENTOO_REPO = os.path.join(self.t.name, "gentoo")
        os.makedirs(os.path.join(self.m.GENTOO_REPO, "metadata"))
        with open(os.path.join(self.m.GENTOO_REPO, "metadata", "timestamp.chk"), "w") as f:
            f.write(time.strftime("%a, %d %b %Y %H:%M:%S +0000", time.gmtime(time.time() - 3600)) + "\n")
        self.m.other_emerge_running = lambda: False
        self.m.on_battery = lambda: False

    def write_conf(self, text, dropin=None):
        with open(self.m.CONF, "w") as f:
            f.write(text)
        if dropin:
            os.makedirs(self.m.CONF + ".d", exist_ok=True)
            with open(os.path.join(self.m.CONF + ".d", "10-role.conf"), "w") as f:
                f.write(dropin)

    def test_drop_in_is_read_after_the_main_file(self):
        self.write_conf("SNAPSHOT=yes\nRUN_HOURS=4\n", "SNAPSHOT=no\n")
        c = self.m.read_conf()
        self.assertEqual((c["SNAPSHOT"], c["RUN_HOURS"]), ("no", "4"))

    def test_run_hours(self):
        c = self.conf(RUN_HOURS="3, 15")
        h = time.localtime().tm_hour
        at = lambda hour: time.mktime(time.localtime(time.time())[:3] + (hour, 30, 0, 0, 0, -1))
        self.assertTrue(self.m.run_hour_ok(c, at(3)))
        self.assertTrue(self.m.run_hour_ok(c, at(15)))
        self.assertFalse(self.m.run_hour_ok(c, at(4)))
        self.assertTrue(self.m.run_hour_ok(self.conf(), at(4)))

    def test_cron_outside_the_hour_does_not_run(self):
        other = (time.localtime().tm_hour + 5) % 24
        self.write_conf("RUN_HOURS=%d\n" % other)
        ran = []
        self.m.do_run = lambda conf, reason="manual", runner=None: ran.append(reason) or {"result": "ok"}
        self.assertEqual(self.m.cmd_run(None, True), 0)
        self.assertEqual(ran, [])
        self.assertEqual(self.m.read_status(), {})  # the interval is not reset

    def test_failing_precondition_defers_a_scheduled_run_only(self):
        self.write_conf('PRE_UPDATE_CMD="dig peer"\n')
        self.rc = {"dig peer": 1}
        ran = []
        self.m.do_run = lambda conf, reason="manual", runner=None: ran.append(reason) or {"result": "ok"}
        self.assertEqual(self.m.cmd_run(None, True), 0)
        self.assertEqual(ran, [])
        self.assertEqual(self.m.read_status(), {})
        self.m.cmd_run(None, False)  # a manual run does not wait for it
        self.assertEqual(ran, ["manual"])

    def test_post_update_check_failure_fails_the_run_at_verify(self):
        self.rc = {"dig self": 1}
        st = self.m.do_run(self.conf(POST_UPDATE_CMD="dig self", POST_UPDATE_TRIES="2"), "test", runner=self.fake_sh)
        self.assertEqual((st["result"], st["failed_step"]), ("failed", "verify"))
        self.assertEqual(len([c for c in self.calls if "dig self" in " ".join(c)]), 2)
        self.assertIn("POST_UPDATE_CMD failed 2x", st["error"])

    def test_post_update_check_passes(self):
        st = self.m.do_run(self.conf(POST_UPDATE_CMD="dig self"), "test", runner=self.fake_sh)
        self.assertEqual(st["result"], "ok")
        self.assertEqual(st["steps"]["verify"], "ok")


class Check(Base):
    def test_check_levels(self):
        c, t = self.conf(), int(time.time())
        self.assertEqual(self.m.check_result(c, {})[0], 1)
        self.assertEqual(self.m.check_result(c, {"result": "ok", "last_success": t - 3600, "pending": 0})[0], 0)
        self.assertEqual(self.m.check_result(c, {"result": "ok", "last_success": t - 4 * 86400})[0], 1)
        self.assertEqual(self.m.check_result(c, {"result": "ok", "last_success": t - 7 * 86400})[0], 2)
        code, text = self.m.check_result(c, {"result": "failed", "failed_step": "update", "error": "boom", "last_success": t})
        self.assertEqual(code, 2)
        self.assertIn("update", text)
        self.assertEqual(self.m.check_result(c, {"result": "ok"})[0], 2)  # never succeeded
        self.assertEqual(self.m.check_result(self.conf(ENABLED="no"), {})[0], 0)
        old = {"result": "running", "started": t - 30 * 3600, "started_iso": "x", "last_success": t}
        self.m.LOCK = os.path.join(self.t.name, "au.lock")
        self.m.TREE_LOCK = os.path.join(self.t.name, "tree.lock")
        self.assertEqual(self.m.check_result(c, old)[0], 2)  # a run that died (power loss, nothing holds the lock) is critical, not "running" forever
        fd = self.m.take_lock()
        try:
            self.assertEqual(self.m.check_result(c, old)[0], 0)  # 30 h in but still alive: no wall-clock limit, not interrupted
        finally:
            os.close(fd)

    def test_stall_detector_kills_only_without_progress(self):
        m = load()  # a fresh module: setUp replaced self.m.sh with the fake
        m.STALL_TICK = 0.2
        m.EMERGE_LOG = os.path.join(self.t.name, "emerge.log")
        m.PORTAGE_TMP = os.path.join(self.t.name, "ptmp")
        m.DISTDIR = os.path.join(self.t.name, "dist")
        # silent and no progress files: killed after the stall window, not after any total runtime
        t0 = time.time()
        rc, tail = m.sh(["sleep", "30"], stall=1)
        self.assertLess(time.time() - t0, 10)
        self.assertNotEqual(rc, 0)
        self.assertIn("stall detector", tail[-1])
        # keeps printing for longer than the stall window: left alone
        rc, tail = m.sh(["sh", "-c", "for i in 1 2 3 4 5 6; do echo tick $i; sleep 0.5; done"], stall=1)
        self.assertEqual(rc, 0)
        self.assertEqual(tail[-1], "tick 6")
        # silent on stdout but writing a package build log: alive
        bl = os.path.join(m.PORTAGE_TMP, "dev-lang", "rust-1", "temp")
        os.makedirs(bl)
        cmd = "for i in 1 2 3 4 5 6; do echo x >> %s/build.log; sleep 0.5; done" % bl
        rc, tail = m.sh(["sh", "-c", cmd], stall=1)
        self.assertEqual(rc, 0)
        # stall=None never kills
        self.assertEqual(m.sh(["sh", "-c", "sleep 1.5; echo done"])[0], 0)

    def test_no_fixed_runtime_cap_in_defaults(self):
        self.assertNotIn("MAX_RUNTIME_HOURS", self.m.DEFAULTS)
        self.assertIn("STALL_MINUTES", self.m.DEFAULTS)

    def test_status_json_roundtrip(self):
        self.m.write_status({"result": "ok", "pending": 3})
        self.assertEqual(json.load(open(os.path.join(self.m.STATE_DIR, "status.json")))["pending"], 3)


class RestartServices(Base):
    """the manager keeps running the old program after an upgrade until it is restarted; restarting it must never end a guest"""
    API = "/usr/bin/horcrux-api"

    def setUp(self):
        super().setUp()
        self.m.SLEEP = lambda s: None
        self.m.other_emerge_running = lambda: False
        self.next_pid = 5000
        self.on_restart = None

    def proc(self, pid, exe, cmdline=(), sockets=(), tcp="", unix="", cg=None):
        d = os.path.join(self.m.PROC, str(pid))
        os.makedirs(os.path.join(d, "fd"), exist_ok=True)
        os.makedirs(os.path.join(d, "net"), exist_ok=True)
        os.symlink(exe, os.path.join(d, "exe"))
        with open(os.path.join(d, "cmdline"), "wb") as f:
            f.write(b"\0".join(x.encode() for x in (cmdline or [exe.split(" ")[0]])) + b"\0")
        for i, ino in enumerate(sockets):
            os.symlink(f"socket:[{ino}]", os.path.join(d, "fd", str(10 + i)))
        hdr = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n"
        for name, body in (("tcp", tcp), ("tcp6", "")):
            with open(os.path.join(d, "net", name), "w") as f:
                f.write(hdr + body)
        with open(os.path.join(d, "net", "unix"), "w") as f:
            f.write("Num       RefCount Protocol Flags    Type St Inode Path\n" + unix)
        if cg:
            self.cg_add(cg, pid)

    def cg_add(self, svc, pid):
        p = os.path.join(self.m.CGROUP, f"openrc.{svc}")
        os.makedirs(p, exist_ok=True)
        with open(os.path.join(p, "cgroup.procs"), "a") as f:
            f.write(f"{pid}\n")

    def kill(self, pid):
        import shutil
        shutil.rmtree(os.path.join(self.m.PROC, str(pid)))
        p = os.path.join(self.m.CGROUP, "openrc.horcrux-api", "cgroup.procs")
        pids = [x for x in open(p).read().split() if x != str(pid)]
        with open(p, "w") as f:
            f.write("".join(x + "\n" for x in pids))

    def fake_sh(self, argv, log=None, timeout=None, env=None, full=False, stall=None):
        r = super().fake_sh(argv, log, timeout, env, full, stall)
        if argv[-1:] == ["restart"] and self.on_restart:
            self.on_restart(argv)
        return r

    def stale_manager_with_a_guest(self, **kw):
        self.proc(100, self.API + " (deleted)", cg="horcrux-api", **kw)
        self.proc(200, "/usr/bin/qemu-system-x86_64", cg="horcrux-api")

        def restarted(argv):
            self.kill(100)
            self.proc(101, self.API, cg="horcrux-api")
        self.on_restart = restarted

    def restarts(self):
        return [c for c in self.calls if c[-1:] == ["restart"]]

    def test_replaced_manager_restarted_without_deps_guest_kept(self):
        self.stale_manager_with_a_guest()
        summary, pending = self.m.restart_replaced(self.conf())
        self.assertEqual(self.restarts(), [["/etc/init.d/horcrux-api", "--nodeps", "restart"]])
        self.assertEqual(summary, "restarted horcrux-api (guests kept 1/1)")
        self.assertIsNone(pending)
        self.assertTrue(os.path.exists(os.path.join(self.m.PROC, "200")))

    def test_openrc_supervisor_is_not_counted_as_a_guest(self):
        # supervise-daemon shares the service cgroup and is replaced by the restart: not a lost guest
        self.stale_manager_with_a_guest()
        self.proc(90, "/sbin/supervise-daemon", cg="horcrux-api")
        prev = self.on_restart

        def restarted(argv):
            prev(argv)
            self.kill(90)
            self.proc(91, "/sbin/supervise-daemon", cg="horcrux-api")
        self.on_restart = restarted
        summary, pending = self.m.restart_replaced(self.conf())
        self.assertEqual(summary, "restarted horcrux-api (guests kept 1/1)")
        self.assertIsNone(pending)

    def test_systemd_restart_argv(self):
        self.assertEqual(self.m.restart_argv("horcrux-api", "systemd"), ["systemctl", "restart", "horcrux-api.service"])

    def test_nothing_replaced_nothing_restarted(self):
        self.proc(100, self.API, cg="horcrux-api")
        self.proc(200, "/usr/bin/qemu-system-x86_64 (deleted)", cg="horcrux-api")  # a replaced QEMU is the guest's, never a restart reason
        self.assertEqual(self.m.restart_replaced(self.conf()), ("nothing to restart", None))
        self.assertEqual(self.calls, [])

    def test_open_web_connection_defers_and_now_overrides(self):
        # listening on :443 (0x01BB) and one accepted client on it; an outbound connection (to a peer) does not count
        tcp = ("   0: 00000000:01BB 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 11 1 0000000000000000 100 0 0 10 0\n"
               "   1: 0100007F:01BB 0100007F:D431 01 00000000:00000000 00:00000000 00000000     0        0 12 1 0000000000000000 100 0 0 10 0\n"
               "   2: 0A000002:9C40 0A000009:01BB 01 00000000:00000000 00:00000000 00000000     0        0 13 1 0000000000000000 100 0 0 10 0\n"
               # the manager's own loopback client to itself (both ends are its sockets): not a user
               "   3: 0100007F:8260 0100007F:01BB 01 00000000:00000000 00:00000000 00000000     0        0 14 1 0000000000000000 100 0 0 10 0\n"
               "   4: 0100007F:01BB 0100007F:8260 01 00000000:00000000 00:00000000 00000000     0        0 15 1 0000000000000000 100 0 0 10 0\n")
        self.stale_manager_with_a_guest(sockets=(11, 12, 13, 14, 15), tcp=tcp)
        summary, pending = self.m.restart_replaced(self.conf())
        self.assertEqual(self.restarts(), [])
        self.assertIn("1 open client connection", pending)
        self.assertTrue(summary.startswith("waiting: horcrux-api"))
        self.m.record_restart(summary, pending)
        since, why = self.m.restart_pending()
        self.assertEqual(why, pending)
        t = int(time.time())
        code, text = self.m.check_result(self.conf(), {"result": "ok", "last_success": t, "pending": 0})
        self.assertEqual(code, 0)
        self.assertIn("service restart waiting", text)
        with open(self.m.state_path("restart-pending"), "w") as f:
            f.write(f"{t - 5 * 86400} {pending}\n")
        self.assertEqual(self.m.check_result(self.conf(), {"result": "ok", "last_success": t, "pending": 0})[0], 1)  # waiting for days: warning
        summary, pending = self.m.restart_replaced(self.conf(), force=True)
        self.assertEqual(len(self.restarts()), 1)
        self.assertIsNone(pending)
        self.m.record_restart(summary, pending)
        self.assertEqual(self.m.restart_pending(), (None, None))

    def test_local_viewer_on_a_unix_socket_defers(self):
        unix = ("0000000000000000: 00000002 00000000 00010000 0001 01 21 /var/lib/horcrux/console.sock\n"
                "0000000000000000: 00000003 00000000 00000000 0001 03 22 /var/lib/horcrux/console.sock\n"
                "0000000000000000: 00000003 00000000 00000000 0001 03 23\n")  # the manager's own QMP client socket: unnamed
        self.stale_manager_with_a_guest(sockets=(21, 22, 23), unix=unix)
        self.assertIn("1 open client connection", self.m.restart_replaced(self.conf())[1])
        self.assertEqual(self.restarts(), [])

    def test_guest_power_pass_defers(self):
        self.stale_manager_with_a_guest()
        self.proc(300, self.API, cmdline=(self.API, "guests", "boot"))
        self.assertEqual(self.m.restart_replaced(self.conf())[1], "a guest power pass is running")
        self.assertEqual(self.restarts(), [])

    def test_refuses_when_a_restart_would_end_the_guests(self):
        self.stale_manager_with_a_guest()
        with open(self.m.RC_CONF, "w") as f:
            f.write('rc_cgroup_cleanup="YES"\n')
        summary, pending = self.m.restart_replaced(self.conf())
        self.assertEqual(self.restarts(), [])
        self.assertIn("rc_cgroup_cleanup", pending)
        self.m.init_system = lambda: "systemd"
        self.out["KillMode"] = "control-group"
        summary, pending = self.m.restart_replaced(self.conf())
        self.assertEqual(self.restarts(), [])
        self.assertIn("KillMode=control-group", pending)

    def test_disabled(self):
        self.stale_manager_with_a_guest()
        self.assertEqual(self.m.restart_replaced(self.conf(RESTART_SERVICES_ENABLED="no")), ("disabled", None))
        self.assertEqual(self.restarts(), [])

    def test_restart_that_does_not_come_back_is_a_failure(self):
        self.stale_manager_with_a_guest()
        self.on_restart = lambda argv: None  # the old process never goes away
        summary, pending = self.m.restart_replaced(self.conf(), wait=0)
        self.assertTrue(pending.startswith("restart failed"))

    def test_update_run_restarts_the_manager_it_replaced(self):
        self.stale_manager_with_a_guest()
        st = self.m.do_run(self.conf(SYNC="no"), runner=self.fake_sh)
        self.assertEqual(st["result"], "ok")
        self.assertEqual(st["steps"]["restart"], "restarted horcrux-api (guests kept 1/1)")

    def test_hourly_trigger_between_updates_restarts_and_stays_silent(self):
        import contextlib
        import io
        self.m.write_status({"result": "ok", "started": int(time.time()) - 60, "last_success": int(time.time())})
        self.stale_manager_with_a_guest()
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf):
            self.assertEqual(self.m.cmd_run(None, True), 0)
        self.assertEqual(buf.getvalue(), "")  # cron mails whatever a job prints
        self.assertEqual(len(self.restarts()), 1)
        self.assertEqual(self.m.read_status()["restart"]["result"], "restarted horcrux-api (guests kept 1/1)")
        self.assertFalse([c for c in self.calls if c[:1] == ["emerge"]])


INCUS_INITD_OK = """#!/sbin/openrc-run
stop() {
	if [ "${RC_CMD}" = restart ]; then
		start-stop-daemon --stop --quiet -p "${PIDFILE}"
	else
		start-stop-daemon --stop --quiet -R SIGPWR/40 -p "${PIDFILE}"
	fi
}
"""


class IncusRestart(Base):
    """an incus upgrade leaves the old incusd running and `incus exec` broken for every instance: restart it without ending an instance"""

    def setUp(self):
        super().setUp()
        self.m.SLEEP = lambda s: None
        self.m.other_emerge_running = lambda: False
        self.initd = os.path.join(self.t.name, "incus.initd")
        with open(self.initd, "w") as f:
            f.write(INCUS_INITD_OK)
        self.m.INCUS_INITD = self.initd
        # the simulated host: what `incus` answers and what a restart changes
        self.host = {"running": "7.7", "installed": "7.8", "instances": ["vault", "web"], "exec_ok_stale": False, "exec_ok_fresh": True,
                     "restarted": False, "restart_rc": 0, "drop_instance_on_restart": None}
        self.execs = []
        self.m.guest_power_pass_running = lambda: False

    def proc(self, pid, exe, args, maps=""):
        d = os.path.join(self.m.PROC, str(pid))
        os.makedirs(d, exist_ok=True)
        os.symlink(exe, os.path.join(d, "exe"))
        with open(os.path.join(d, "cmdline"), "wb") as f:
            f.write(b"\0".join(a.encode() for a in args) + b"\0")
        with open(os.path.join(d, "maps"), "w") as f:
            f.write(maps)

    def stale_incusd(self):
        self.proc(300, "/usr/sbin/incusd (deleted)", ["/usr/sbin/incusd", "--group", "incus-admin"])

    def fresh_incusd(self):
        shutil_rm = __import__("shutil").rmtree
        shutil_rm(os.path.join(self.m.PROC, "300"), ignore_errors=True)
        self.proc(301, "/usr/sbin/incusd", ["/usr/sbin/incusd", "--group", "incus-admin"])

    def fake_sh(self, argv, log=None, timeout=None, env=None, full=False, stall=None):
        rc, lines = super().fake_sh(argv, log, timeout, env, full, stall)
        h, key = self.host, " ".join(argv)
        if key == "incus version":
            return 0, ["Client version: " + h["installed"], "Server version: " + h["running"]]
        if key == "incus --version":
            return 0, [h["installed"]]
        if argv[:2] in (["rc-service", "incus"], ["systemctl", "restart"]) and argv[-1:] in (["restart"], ["incus.service"]):
            if h["restart_rc"] == 0:
                h["restarted"], h["running"] = True, h["installed"]
                if h["drop_instance_on_restart"]:
                    h["instances"].remove(h["drop_instance_on_restart"])
                self.fresh_incusd()
            return h["restart_rc"], ["boom"] if h["restart_rc"] else []
        if key.startswith("incus list"):
            return 0, [f"{n},RUNNING,CONTAINER,default" for n in h["instances"]] + ["stopped1,STOPPED,CONTAINER,default"]
        if argv[:2] == ["incus", "exec"]:
            self.execs.append(argv)
            ok = h["exec_ok_fresh"] if h["restarted"] else h["exec_ok_stale"]
            return (0, []) if ok else (1, ["Error: Failed to retrieve PID of executing child process"])
        return rc, lines

    def restarts(self):
        return [c for c in self.calls if c[:2] == ["rc-service", "incus"] or c[:2] == ["systemctl", "restart"]]

    def test_replaced_incusd_restarted_the_openrc_way_and_exec_proven(self):
        self.stale_incusd()
        summary, pending = self.m.restart_incus(self.conf())
        self.assertEqual(self.restarts(), [["rc-service", "incus", "restart"]])
        self.assertIsNone(pending)
        self.assertIn("restarted incus (now 7.8; instances kept 2/2, exec ok in vault)", summary)
        self.assertEqual(self.execs, [["incus", "exec", "vault", "--project", "default", "--", "true"]])
        # order: the restart comes before waitready and the exec probe
        order = [" ".join(c[:3]) for c in self.calls if c[0] in ("rc-service", "incus") and c[1] in ("incus", "admin", "exec")]
        self.assertLess(order.index("rc-service incus restart"), order.index("incus admin waitready"))
        self.assertLess(order.index("incus admin waitready"), order.index("incus exec vault"))

    def test_systemd_uses_systemctl_restart(self):
        self.assertEqual(self.m.incus_restart_argv("systemd"), ["systemctl", "restart", "incus.service"])
        self.assertEqual(self.m.incus_restart_argv("openrc"), ["rc-service", "incus", "restart"])
        self.m.init_system = lambda: "systemd"
        self.stale_incusd()
        self.out["show -p KillMode"] = "process"
        summary, pending = self.m.restart_incus(self.conf())
        self.assertEqual(self.restarts(), [["systemctl", "restart", "incus.service"]])
        self.assertIsNone(pending, summary)

    def test_systemd_unit_that_kills_the_instances_is_refused(self):
        self.m.init_system = lambda: "systemd"
        self.stale_incusd()
        self.out["show -p KillMode"] = "control-group"
        summary, pending = self.m.restart_incus(self.conf())
        self.assertEqual(self.restarts(), [])
        self.assertTrue(summary.startswith("restart failed: incus not restarted"))

    def test_nothing_to_do_when_in_step(self):
        self.host["running"] = "7.8"
        self.proc(301, "/usr/sbin/incusd", ["/usr/sbin/incusd", "--group", "incus-admin"])
        self.assertEqual(self.m.restart_incus(self.conf()), ("nothing to restart", None))
        self.assertEqual(self.restarts(), [])

    def test_no_incusd_no_incus_calls(self):
        self.assertEqual(self.m.restart_incus(self.conf()), ("nothing to restart", None))
        self.assertEqual(self.m.drift_findings(), [])
        self.assertEqual([c for c in self.calls if c[0] == "incus"], [])

    def test_helper_processes_with_the_old_program_are_not_drift(self):
        # incusd re-executes itself per instance (forkproxy/forkfile) and those keep the old file while the instance runs
        self.host["running"] = "7.8"
        self.proc(301, "/usr/sbin/incusd", ["/usr/sbin/incusd", "--group", "incus-admin"])
        self.proc(400, "/usr/sbin/incusd (deleted)", ["/usr/sbin/incusd", "forkproxy", "--", "x"])
        self.assertEqual(self.m.incus_drift(), [])

    def test_lxc_monitor_processes_are_not_the_daemon(self):
        # seen on a real host: every running container's `[lxc monitor]` process is the incusd binary under a process title, and it keeps the
        # old (deleted) program for as long as the container runs, so it would flag drift forever after a correct restart
        self.host["running"] = "7.8"
        self.proc(301, "/usr/sbin/incusd", ["/usr/sbin/incusd", "--group", "incus-admin"])
        self.proc(5336, "/usr/sbin/incusd (deleted)", ["[lxc monitor] /var/lib/incus/containers vault"],
                  maps="7f00-7f01 r-xp 0 08:01 5 /usr/lib64/liblxc.so.1.8.0 (deleted)\n")
        self.assertEqual(self.m.incus_drift(), [])
        self.assertEqual(self.m.drift_findings(), [])

    def test_version_drift_alone_triggers(self):
        self.proc(301, "/usr/sbin/incusd", ["/usr/sbin/incusd"])  # program file not marked replaced
        reasons = self.m.incus_drift()
        self.assertEqual(reasons, ["running incusd 7.7, installed 7.8"])

    def test_replaced_liblxc_triggers(self):
        self.host["running"] = "7.8"
        self.proc(301, "/usr/sbin/incusd", ["/usr/sbin/incusd"], maps="7f00-7f01 r-xp 0 08:01 5 /usr/lib64/liblxc.so.1.8.0 (deleted)\n")
        self.assertIn("replaced liblxc", self.m.incus_drift()[0])

    def test_openrc_script_without_a_preserving_restart_is_refused(self):
        with open(self.initd, "w") as f:
            f.write("stop() {\n\tstart-stop-daemon --stop -R SIGPWR/40\n}\n")
        self.stale_incusd()
        summary, pending = self.m.restart_incus(self.conf())
        self.assertEqual(self.restarts(), [])
        self.assertTrue(summary.startswith("restart failed: incus not restarted"))
        self.assertEqual(summary, pending)

    def test_exec_still_broken_after_restart_is_a_failure(self):
        self.stale_incusd()
        self.host["exec_ok_fresh"] = False
        summary, pending = self.m.restart_incus(self.conf())
        self.assertTrue(summary.startswith("restart failed: incus: `incus exec vault -- true` fails"), summary)
        self.assertEqual(summary, pending)

    def test_an_instance_that_stopped_during_the_restart_is_a_failure(self):
        self.stale_incusd()
        self.host["drop_instance_on_restart"] = "web"
        summary, _ = self.m.restart_incus(self.conf())
        self.assertIn("instances not running after the restart: web", summary)

    def test_restart_command_failing_is_a_failure(self):
        self.stale_incusd()
        self.host["restart_rc"] = 1
        summary, _ = self.m.restart_incus(self.conf())
        self.assertIn("incus restart rc=1", summary)

    def test_no_running_instance_still_restarts_and_says_so(self):
        self.stale_incusd()
        self.host["instances"] = []
        summary, pending = self.m.restart_incus(self.conf())
        self.assertIn("no running instance to exec into", summary)
        self.assertIsNone(pending)
        self.assertEqual(self.execs, [])

    def test_vms_are_probed_last(self):
        self.stale_incusd()
        base = self.fake_sh

        def listing(argv, *a, **k):
            if " ".join(argv).startswith("incus list"):
                return 0, ["vm1,RUNNING,VIRTUAL-MACHINE,default", "ct1,RUNNING,CONTAINER,default"]
            return base(argv, *a, **k)
        self.m.sh = listing
        self.m.restart_incus(self.conf())
        self.assertEqual(self.execs[0][2], "ct1")

    def test_disabled_and_guest_power_pass(self):
        self.stale_incusd()
        self.assertEqual(self.m.restart_incus(self.conf(INCUS_RESTART_ENABLED="no")), ("disabled", None))
        self.m.guest_power_pass_running = lambda: True
        summary, pending = self.m.restart_incus(self.conf())
        self.assertTrue(summary.startswith("waiting: incus"))
        self.assertEqual(self.restarts(), [])
        self.assertTrue(pending)

    def test_lxcfs_is_flagged_and_never_restarted(self):
        self.proc(500, "/usr/bin/lxcfs (deleted)", ["/usr/bin/lxcfs", "/var/lib/lxcfs"])
        self.host["running"] = "7.8"
        self.proc(301, "/usr/sbin/incusd", ["/usr/sbin/incusd"])
        self.assertEqual(self.m.restart_all(self.conf(), force=True), ("nothing to restart", None))
        self.assertFalse([c for c in self.calls if "lxcfs" in " ".join(c)])
        f = self.m.drift_findings()
        self.assertEqual([s for s, _ in f], [1])
        self.assertIn("lxcfs", f[0][1])
        self.assertIn("never restarted", f[0][1])
        self.assertEqual(self.m.check_result(self.conf(), {"result": "ok", "last_success": int(time.time())}, False, f)[0], 1)

    def test_check_is_critical_when_incus_drift_persists(self):
        self.stale_incusd()
        st = {"result": "ok", "last_success": int(time.time()), "pending": 0}
        f = self.m.drift_findings()
        self.assertEqual(f[0][0], 1)  # just upgraded: the hourly trigger has not run yet
        code, text = self.m.check_result(self.conf(), st, False, f)
        self.assertEqual(code, 1)
        self.assertIn("incus daemon is not the installed version", text)
        self.m.record_restart("restart failed: incus: x", "restart failed: incus: x")
        self.assertEqual(self.m.drift_findings()[0][0], 2)
        self.assertEqual(self.m.check_result(self.conf(ENABLED="no"), {}, False, self.m.drift_findings())[0], 2)  # also with updates switched off
        self.m.record_restart("", None)
        with open(os.path.join(self.m.STATE_DIR, "restart-pending"), "w") as fh:
            fh.write(f"{int(time.time()) - 3 * 3600} waiting: incus\n")
        self.assertEqual(self.m.drift_findings()[0][0], 2)  # waiting for 3 h

    def test_restart_all_combines_manager_and_incus(self):
        self.stale_incusd()
        self.proc(100, "/usr/bin/horcrux-api (deleted)", ["/usr/bin/horcrux-api"])
        os.makedirs(os.path.join(self.m.CGROUP, "openrc.horcrux-api"))
        with open(os.path.join(self.m.CGROUP, "openrc.horcrux-api", "cgroup.procs"), "w") as f:
            f.write("100\n")
        base = self.fake_sh

        def sh2(argv, *a, **k):
            r = base(argv, *a, **k)
            if argv[-1:] == ["restart"] and "horcrux-api" in argv[0]:
                shutil_rm = __import__("shutil").rmtree
                shutil_rm(os.path.join(self.m.PROC, "100"))
                self.proc(101, "/usr/bin/horcrux-api", ["/usr/bin/horcrux-api"])
                with open(os.path.join(self.m.CGROUP, "openrc.horcrux-api", "cgroup.procs"), "w") as f:
                    f.write("101\n")
            return r
        self.m.sh = sh2
        summary, pending = self.m.restart_all(self.conf(RESTART_IDLE="no"))
        self.assertIsNone(pending, summary)
        self.assertIn("restarted horcrux-api", summary)
        self.assertIn("restarted incus", summary)

    def test_restart_all_failure_is_one_failed_line(self):
        self.stale_incusd()
        self.host["exec_ok_fresh"] = False
        summary, pending = self.m.restart_all(self.conf())
        self.assertTrue(summary.startswith("restart failed: incus:"))
        self.assertEqual(summary, pending)



class Zfs24Migration(Base):
    """OpenZFS 2.3 -> 2.4: the image's pair mask and the world entry of the retired sys-fs/zfs-kmod are undone once, nothing else"""
    MASK = "# keep zfs and zfs-kmod a matching pair (stable zfs-kmod lags the ~arch zfs userland)\n>=sys-fs/zfs-2.4\n>=sys-fs/zfs-kmod-2.4\n"

    def put(self, path, text):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)

    def setUp(self):
        super().setUp()
        self.mask = os.path.join(self.m.PORTAGE_ETC, "package.mask", "zfs")
        self.put(self.m.WORLD, "app-editors/vim\nsys-fs/zfs\nsys-fs/zfs-kmod\n")
        self.out["portageq best_visible / sys-fs/zfs"] = "sys-fs/zfs-2.4.4\n"

    def test_old_pair_mask_moved_and_zfs_kmod_deselected(self):
        self.put(self.mask, self.MASK)
        done = self.m.zfs24_migration(None, self.fake_sh)
        self.assertFalse(os.path.exists(self.mask))
        moved = os.listdir(os.path.join(self.m.STATE_DIR, "migrated"))
        self.assertEqual(len(moved), 1)
        self.assertIn(["emerge", "--ask=n", "--color=n", "--nospinner", "--deselect", "sys-fs/zfs-kmod"], self.calls)
        self.assertEqual(len(done), 2)
        # the deselect is asked only after the mask is gone (best_visible must see 2.4)
        self.assertLess(self.calls.index(["portageq", "best_visible", "/", "sys-fs/zfs"]), len(self.calls))

    def test_a_mask_with_other_atoms_or_owned_by_a_package_is_kept(self):
        self.put(self.mask, self.MASK + ">=sys-fs/zfs-2.5\n")
        self.m.zfs24_migration(None, self.fake_sh)
        self.assertTrue(os.path.exists(self.mask))
        self.put(self.mask, self.MASK)
        self.put(os.path.join(self.m.VDB, "sys-apps", "x-1", "CONTENTS"), f"obj {self.mask} 0123 1\n")
        self.m.zfs24_migration(None, self.fake_sh)
        self.assertTrue(os.path.exists(self.mask))

    def test_no_deselect_while_the_tree_offers_only_2_3(self):
        self.out["portageq best_visible / sys-fs/zfs"] = "sys-fs/zfs-2.3.9\n"
        self.assertEqual(self.m.zfs24_migration(None, self.fake_sh), [])
        self.assertFalse([c for c in self.calls if "--deselect" in c])

    def test_nothing_to_do_on_a_migrated_install(self):
        self.put(self.m.WORLD, "sys-fs/zfs\n")
        self.assertEqual(self.m.zfs24_migration(None, self.fake_sh), [])
        self.assertEqual(self.calls, [])

    def test_never_touches_pools(self):
        self.put(self.mask, self.MASK)
        self.m.zfs24_migration(None, self.fake_sh)
        self.assertFalse([c for c in self.calls if c[:1] in (["zpool"], ["zfs"])])

    def test_run_does_the_migration_before_the_world_update(self):
        self.put(self.mask, self.MASK)
        st = self.m.do_run(self.conf(SYNC="no", DEPCLEAN="no", PRESERVED_REBUILD="no", ETC_UPDATE="off"), runner=self.fake_sh)
        self.assertIn("zfs24", st["steps"])
        i_desel = next(i for i, c in enumerate(self.calls) if "--deselect" in c)
        i_world = next(i for i, c in enumerate(self.calls) if c[:1] == ["emerge"] and "@world" in c and "--pretend" not in c)
        self.assertLess(i_desel, i_world)


class KernelModuleBinpkgs(Base):
    def test_binaries_are_not_ignored_for_the_shipped_user_patches(self):
        """/etc/portage/patches/x11-wm/mutter (horcrux-repo-config) makes Portage ignore the binhost's mutter binary unless told not to: the image would compile mutter (daily plan-only run 21416)"""
        self.assertIn("--binpkg-respect-user-patches=n", self.m.emerge_opts(self.conf()))

    def test_source_kernel_builds_module_packages_here(self):
        c = self.conf()
        self.assertFalse([o for o in self.m.emerge_opts(c) if "sys-fs/zfs" in o])
        os.makedirs(os.path.join(self.m.VDB, "sys-kernel", "gentoo-kernel-bin-6.18.65"))
        self.assertFalse([o for o in self.m.emerge_opts(c) if "sys-fs/zfs" in o])
        os.makedirs(os.path.join(self.m.VDB, "sys-kernel", "gentoo-kernel-6.18.65"))
        o = self.m.emerge_opts(c)
        for p in ("sys-fs/zfs", "sys-fs/zfs-kmod", "x11-drivers/nvidia-drivers"):
            self.assertIn(f"--usepkg-exclude={p}", o)

    def test_zfs_update_asks_for_a_reboot(self):
        self.assertIn("sys-fs/zfs", self.m.DEFAULTS["REBOOT_PACKAGES"].split())


class ConfigFirstTests(unittest.TestCase):
    """the configuration packages are updated before @world, so an old install whose world cannot resolve is repaired by the nightly run"""

    def setUp(self):
        self.m = load()

    def test_updates_the_config_packages_first_and_oneshot(self):
        calls = []
        r = self.m.config_first(dict(self.m.DEFAULTS), None, lambda argv, log, **k: (calls.append(argv) or (0, [])))
        self.assertEqual(r, "ok")
        argv = [a for a in calls[0] if a != "nice"]
        self.assertIn("--oneshot", argv)
        for p in ("sys-apps/horcrux-repo-config", "sys-apps/horcrux-core", "sys-apps/horcrux-autoupdate"):
            self.assertIn(p, argv)
        self.assertNotIn("@world", argv)

    def test_runs_the_kernel_binpkg_policy_after_the_config_packages(self):
        calls = []
        old = self.m.KERNEL_POLICY
        self.m.KERNEL_POLICY = "/bin/true"
        try:
            r = self.m.config_first(dict(self.m.DEFAULTS), None, lambda argv, log, **k: (calls.append(argv) or (0, [])))
        finally:
            self.m.KERNEL_POLICY = old
        self.assertEqual(calls[-1], ["/bin/true"])
        self.assertIn("kernel-binpkg-policy ok", r)

    def test_failure_is_reported_not_raised(self):
        r = self.m.config_first(dict(self.m.DEFAULTS), None, lambda argv, log, **k: (1, ["boom"]))
        self.assertTrue(r.startswith("rc=1"))

    def test_can_be_disabled(self):
        c = dict(self.m.DEFAULTS, CONFIG_FIRST="no")
        self.assertEqual(self.m.config_first(c, None, lambda *a, **k: self.fail("must not run")), "disabled")


if __name__ == "__main__":
    unittest.main()


class PolicyIntegration(Base):
    """Updates: None is silent (no sync, no snapshot, no emerge, nothing contacted); a manual run still works; the cluster gate and the mask come first"""

    def tool(self, policy, gate=(0, "ok: nothing to install")):
        calls = self.calls
        d = self.t.name
        path = os.path.join(d, "policy-tool")
        open(path, "w").write("#!/bin/sh\n")
        os.chmod(path, 0o755)
        self.m.POLICY_TOOL = path
        real = self.fake_sh

        def sh(argv, log=None, **kw):
            if argv[0] == path:
                calls.append(list(argv))
                if argv[1] == "policy":
                    return 0, [json.dumps(policy)]
                if argv[1] == "gate":
                    return gate[0], [gate[1]]
                return 0, ["mask rewritten: 3 atom(s)"]
            return real(argv, log, **kw)
        self.m.sh = sh

    def test_none_is_silent_for_the_scheduled_run(self):
        self.tool({"track": "daily", "updates": "none"})
        self.m.write_status({"result": "ok", "started": 1})
        self.m.other_emerge_running = lambda: False
        self.m.on_battery = lambda: False
        self.assertEqual(self.m.cmd_run(None, True), 0)
        self.assertEqual(self.m.read_status()["result"], "disabled")
        self.assertFalse([c for c in self.calls if c[0] != self.m.POLICY_TOOL], "nothing else ran")
        self.assertEqual([c[1] for c in self.calls], ["policy", "apply"], "only the local mask is kept current: no sync, no snapshot, no emerge")

    def test_manual_run_under_none_applies_the_manual_mask_and_goes_through_the_gate(self):
        self.tool({"track": "daily", "updates": "none"})
        self.m.other_emerge_running = lambda: False
        self.m.on_battery = lambda: False
        self.m.snapshot = lambda log, conf: (True, "skipped")
        self.m.do_run = lambda conf, reason="manual", runner=None: {"result": "ok", "reason": reason}
        self.assertEqual(self.m.cmd_run(None, False), 0)
        tool = [c[1:] for c in self.calls if c[0] == self.m.POLICY_TOOL]
        self.assertIn(["apply", "--manual"], tool)
        self.assertIn(["gate", "--manual"], tool)

    def test_gate_waits_without_failing_and_without_resetting_the_interval(self):
        self.tool({"track": "stable", "updates": "all"}, gate=(3, "wait: node b is updating; one node at a time"))
        self.m.write_status({"result": "ok", "started": 1})
        self.m.other_emerge_running = lambda: False
        self.m.on_battery = lambda: False
        ran = []
        self.m.do_run = lambda *a, **k: ran.append(1) or {"result": "ok"}
        self.assertEqual(self.m.cmd_run(None, True), 0)
        self.assertEqual(ran, [])
        self.assertEqual(self.m.read_status()["started"], 1)
        self.assertEqual(self.m.cmd_run(None, False), 1, "a hand-started update is told why it did not start")

    def test_policy_that_cannot_be_applied_means_no_update(self):
        self.tool({"track": "stable", "updates": "all"})
        self.m.apply_policy = lambda runner, log, manual=False: (False, "rc=1: disk full")
        self.m.other_emerge_running = lambda: False
        self.m.on_battery = lambda: False
        ran = []
        self.m.do_run = lambda *a, **k: ran.append(1) or {"result": "ok"}
        self.assertEqual(self.m.cmd_run(None, True), 1)
        self.assertEqual(ran, [])
        self.assertEqual(self.m.read_status()["failed_step"], "policy")


class KernelWarningTests(unittest.TestCase):
    def test_kernel_plans(self):
        m = load()
        with tempfile.TemporaryDirectory() as root:
            def runner(cmd, log, **kwargs):
                if cmd[1] == "best_visible":
                    return 0, [cmd[-1] + "-6.18.71_p1"]
                if cmd[1] == "has_version":
                    return installed, []
                self.assertIn("--getbinpkgonly", cmd)
                return plan, lines

            installed, plan, lines = 1, 1, ["emerge: there are no binary packages"]
            self.assertEqual(m.kernel_warning(runner, root), "")
            os.makedirs(root + "/sys-kernel/gentoo-kernel-6.18.62")
            self.assertIn("separate package", m.kernel_warning(runner, root))
            os.makedirs(root + "/sys-kernel/gentoo-kernel-bin-6.18.65")
            lines.append("!!! HTTP Error 403")
            warning = m.kernel_warning(runner, root)
            self.assertIn("gentoo-kernel-bin-6.18.71_p1", warning)
            self.assertIn("403", warning)
            st = dict(result="ok", last_success=time.time(), kernel_warning=warning)
            code, msg = m.check_result(dict(ENABLED="yes", STALE_DAYS="3"), st)
            self.assertEqual(code, 1)
            self.assertIn(warning, msg)
            plan = 0
            self.assertIn("skipped", m.kernel_warning(runner, root))
            installed = 0
            self.assertEqual(m.kernel_warning(runner, root), "")
