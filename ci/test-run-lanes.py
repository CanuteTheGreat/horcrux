#!/usr/bin/env python3
"""Self-test of ci/run-lanes.py: a lane that is not picked up must be RED, a good lane runs, a failing lane fails the group."""
import importlib.util, os, shutil, sys, tempfile, unittest

spec = importlib.util.spec_from_file_location("rl", os.path.join(os.path.dirname(os.path.abspath(__file__)), "run-lanes.py"))
rl = importlib.util.module_from_spec(spec); spec.loader.exec_module(rl)

CI = """jobs:
  check:
    steps:
      - run: python3 -I ci/run-lanes.py run check
  test-shards:
    strategy:
      matrix:
        shard: [it, s1, s2]
    steps:
      - run: python3 -I ci/run-lanes.py run shard-${{ matrix.shard }}
"""


def lane(name, body="echo hi", why="x"):
    return "#!/usr/bin/env bash\n# lane: %s\n# why: %s\n%s\n" % (name, why, body)


class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        os.makedirs(self.d + "/.forgejo/workflows"); os.makedirs(self.d + "/ci/lanes/check"); os.makedirs(self.d + "/ci/lanes/shard-s1")
        open(self.d + "/.forgejo/workflows/ci.yml", "w").write(CI)

    def tearDown(self):
        shutil.rmtree(self.d)

    def put(self, g, f, text):
        os.makedirs(self.d + "/ci/lanes/" + g, exist_ok=True)
        open("%s/ci/lanes/%s/%s" % (self.d, g, f), "w").write(text)

    def test_good(self):
        self.put("shard-s1", "a.sh", lane("a"))
        self.assertEqual(rl.verify(self.d), [])
        self.assertEqual(rl.run("shard-s1", self.d), 0)

    def test_unknown_group_red(self):
        self.put("shard-s9", "a.sh", lane("a")); self.put("nightly", "b.sh", lane("b"))
        bad = " ".join(rl.verify(self.d))
        self.assertIn("shard-s9", bad); self.assertIn("nightly", bad)

    def test_wrong_name_or_header_red(self):
        self.put("check", "A.sh", lane("A")); self.put("check", "b.txt", "x"); self.put("check", "c.sh", lane("other"))
        self.put("check", "d.sh", "#!/bin/sh\n# lane: d\ntrue\n")
        bad = rl.verify(self.d)
        self.assertEqual(len(bad), 4, bad)

    def test_empty_lane_red(self):
        self.put("check", "e.sh", lane("e", body=""))
        self.assertTrue(any("no command" in b for b in rl.verify(self.d)))

    def test_ci_without_step_red(self):
        self.put("check", "a.sh", lane("a"))
        open(self.d + "/.forgejo/workflows/ci.yml", "w").write(CI.replace("run check", "run chek"))
        self.assertTrue(any("run check" in b for b in rl.verify(self.d)))

    def test_overlay_and_unit_groups_need_their_step(self):
        for g in ("overlay", "unit"):
            self.put(g, "a.sh", lane("a"))
            self.assertTrue(any("run-lanes.py run %s" % g in b for b in rl.verify(self.d)), g)
        open(self.d + "/.forgejo/workflows/ci.yml", "w").write(CI + "  o:\n    steps:\n      - run: python3 -I ci/run-lanes.py run overlay\n      - run: python3 -I ci/run-lanes.py run unit\n")
        self.assertEqual(rl.verify(self.d), [])

    def test_failing_lane_runs_all_and_fails(self):
        self.put("shard-s1", "a.sh", lane("a", body="touch %s/ran-a; exit 3" % self.d))
        self.put("shard-s1", "b.sh", lane("b", body="touch %s/ran-b" % self.d))
        self.assertEqual(rl.run("shard-s1", self.d), 1)
        self.assertTrue(os.path.exists(self.d + "/ran-b"))

    def test_stray_file_fails_run(self):
        self.put("shard-s1", "a.sh", lane("a")); self.put("shard-s1", "notes.txt", "x")
        self.assertEqual(rl.run("shard-s1", self.d), 1)

    def test_repo_is_clean(self):
        self.assertEqual(rl.verify(rl.ROOT), [])


if __name__ == "__main__":
    unittest.main()
