#!/usr/bin/env python3
"""test-iso-plan.py: the image-build policy (ci/iso-plan.py): collected changes, one weekly build, no single change builds. Fake repo + fake markers, no network."""
import json, os, subprocess, sys, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
PLAN = os.path.join(HERE, "iso-plan.py")
REAL = json.load(open(os.path.join(HERE, "iso-inputs.json")))
# the test runs against a fixture config with the Horcrux layout so it is the same file in both repos; the real config is checked for shape below
FIXTURE = {"product": "x", "image_ids_from": ".forgejo/workflows/live-iso-*.yml", "include": ["build/live-iso/**"],
           "exclude": ["build/live-iso/common/tests/**", "build/live-iso/common/qemu-test.py", "**/*.md"],
           "variants_root": "build/live-iso/project/variants", "edition_dirs": ["gnome-light", "gnome", "kde", "xfce"],
           "edition_keeps": {"gnome-light": ["gnome"]}, "not_in_dailies": ["surface", "t2"]}
CFG = os.path.join(tempfile.mkdtemp(), "iso-inputs.json")
json.dump(FIXTURE, open(CFG, "w"))
IDS = "server-openrc-x86_64,kde-openrc-x86_64"


class T(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.d = tempfile.mkdtemp()
        cls.g("init", "-q")
        cls.g("config", "user.email", "t@t")
        cls.g("config", "user.name", "t")
        cls.commit("base", {"build/live-iso/common/overlay/a": "1", "docs/x.md": "1", "crates/x/lib.rs": "1"})
        cls.base = cls.g("rev-parse", "HEAD").strip()

    @classmethod
    def g(cls, *a):
        return subprocess.run(["git", *a], cwd=cls.d, text=True, capture_output=True, check=True).stdout

    @classmethod
    def commit(cls, msg, files):
        for p, c in files.items():
            os.makedirs(os.path.dirname(os.path.join(cls.d, p)), exist_ok=True)
            open(os.path.join(cls.d, p), "w").write(c + msg)
        cls.g("add", "-A")
        cls.g("commit", "-q", "-m", msg)

    def run_plan(self, *args, base=None, result="pass"):
        mk = os.path.join(self.d, "markers.json")
        sha = base or self.base
        json.dump({i: {"result": result, "sha": sha, "time": "2026-12-20T00:00:00Z"} for i in IDS.split(",")}, open(mk, "w"))
        out = os.path.join(self.d, "out.txt")
        open(out, "w").close()
        env = dict(os.environ, ISO_PLAN_ROOT=self.d, ISO_PLAN_CONFIG=CFG, ISO_PLAN_MARKERS=mk, ISO_PLAN_IDS=IDS, GITHUB_OUTPUT=out, GITHUB_STEP_SUMMARY=os.devnull)
        r = subprocess.run([sys.executable, PLAN, "gate", *args], cwd=self.d, env=env, text=True, capture_output=True)
        kv = dict(l.split("=", 1) for l in open(out).read().splitlines() if "=" in l)
        return r, kv

    def test_1_nothing_changed_weekly_builds_nothing(self):
        _, kv = self.run_plan("--event", "schedule")
        self.assertEqual(kv["go"], "no")

    def test_2_package_docs_test_changes_never_build(self):
        self.commit("a package and a crate", {"crates/x/lib.rs": "2", "docs/y.md": "2", "gentoo/sys-apps/foo/foo-1.ebuild": "2"})
        self.commit("a test", {"build/live-iso/common/tests/test_a.py": "2", "build/live-iso/common/qemu-test.py": "2"})
        _, kv = self.run_plan("--event", "schedule")
        self.assertEqual(kv["go"], "no", kv)

    def test_3_installer_change_is_collected_and_built_weekly_only(self):
        self.commit("installer: new page", {"build/live-iso/common/overlay/usr/lib/live-installer/liveinst/x.py": "3"})
        self.commit("kernel config", {"build/live-iso/common/portage/package.use/k": "3"})
        for ev in ("push", "pull_request", "create", "release", "workflow_run", "tag"):
            _, kv = self.run_plan("--event", ev)
            self.assertEqual(kv["go"], "no", ev)          # a single change (or any event but the weekly one) never starts a build
        r, kv = self.run_plan("--event", "schedule")
        self.assertEqual(kv["go"], "yes")
        self.assertEqual(set(kv["build_ids"].split(",")), set(IDS.split(",")))
        self.assertIn("installer: new page", r.stdout)
        self.assertIn("kernel config", r.stdout)

    def test_4_edition_only_change_builds_that_edition(self):
        self.commit("kde only", {"build/live-iso/project/variants/kde/packages.txt": "4"})
        _, kv = self.run_plan("--event", "schedule", base=self.g("rev-parse", "HEAD~1").strip())
        self.assertEqual(kv["build_ids"], "kde-openrc-x86_64")

    def test_5_manual_dispatch_rules(self):
        _, kv = self.run_plan("--event", "workflow_dispatch", "--mode", "daily")
        self.assertEqual(kv["go"], "no")                  # a full manual build is refused
        _, kv = self.run_plan("--event", "workflow_dispatch", "--mode", "dry")
        self.assertEqual(kv["go"], "no")                  # dry of the whole set too
        _, kv = self.run_plan("--event", "workflow_dispatch", "--mode", "dry", "--only", IDS)
        self.assertEqual(kv["go"], "no")                  # two variants = not a single-variant test
        _, kv = self.run_plan("--event", "workflow_dispatch", "--mode", "dry", "--only", "server-openrc-x86_64")
        self.assertEqual((kv["go"], kv["build_ids"]), ("yes", "server-openrc-x86_64"))
        _, kv = self.run_plan("--event", "workflow_dispatch", "--mode", "daily", "--urgent", "security")
        self.assertEqual(kv["go"], "no")                  # urgent needs a reason
        _, kv = self.run_plan("--event", "workflow_dispatch", "--mode", "daily", "--urgent", "feature", "--reason", "I really want it now")
        self.assertEqual(kv["go"], "no")                  # only the two exceptions exist
        _, kv = self.run_plan("--event", "workflow_dispatch", "--mode", "daily", "--urgent", "cannot-install", "--reason", "the installer crashes on every disk")
        self.assertEqual(kv["go"], "yes")

    def test_6_no_passing_image_is_built(self):
        _, kv = self.run_plan("--event", "schedule", base=self.g("rev-parse", "HEAD").strip(), result="fail")
        self.assertEqual(set(kv["build_ids"].split(",")), set(IDS.split(",")))

    def test_8_real_config_shape(self):
        self.assertTrue(REAL["include"] and all(p.endswith("/**") or "." in p for p in REAL["include"]))
        self.assertIn("urgent_markers", REAL)
        self.assertTrue(any(x.endswith("/tests/**") for x in REAL["exclude"]), "a test change never makes an image")

    def test_7_change_list_text(self):
        mk = os.path.join(self.d, "markers.json")
        env = dict(os.environ, ISO_PLAN_ROOT=self.d, ISO_PLAN_CONFIG=CFG, ISO_PLAN_MARKERS=mk, ISO_PLAN_IDS=IDS)
        r = subprocess.run([sys.executable, PLAN, "changes", "--id", "server-openrc-x86_64"], cwd=self.d, env=env, text=True, capture_output=True)
        self.assertIn("Changes in this image", r.stdout)
        self.assertIn("newest packages", r.stdout)


if __name__ == "__main__":
    unittest.main()
