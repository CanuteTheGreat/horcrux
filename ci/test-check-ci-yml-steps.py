#!/usr/bin/env python3
"""Self-test of ci/check-ci-yml-steps.py."""
import importlib.util, os, unittest

spec = importlib.util.spec_from_file_location("c", os.path.join(os.path.dirname(os.path.abspath(__file__)), "check-ci-yml-steps.py"))
c = importlib.util.module_from_spec(spec); spec.loader.exec_module(c)

BASE = """name: ci
jobs:
  check:
    steps:
      - uses: actions/checkout@v4
      - run: echo a
  other:
    steps:
      - run: echo o
"""


class T(unittest.TestCase):
    def test_same_is_ok(self):
        self.assertEqual(c.problems(BASE, BASE), [])

    def test_new_step_in_lane_job_red(self):
        self.assertEqual(len(c.problems(BASE, BASE.replace("      - run: echo a\n", "      - run: echo a\n      - run: echo new\n"))), 1)

    def test_edited_step_in_lane_job_red_is_a_new_key_so_it_is_listed(self):
        # an edit changes the first line = looks like a new step: the escape hatch exists for it
        self.assertEqual(len(c.problems(BASE, BASE.replace("echo a", "echo b"))), 1)

    def test_step_in_other_job_ok(self):
        self.assertEqual(c.problems(BASE, BASE.replace("echo o\n", "echo o\n      - run: echo p\n")), [])

    def test_new_job_red(self):
        self.assertEqual(len(c.problems(BASE, BASE + "  fresh:\n    steps:\n      - run: x\n")), 1)

    def test_removed_step_ok(self):
        self.assertEqual(c.problems(BASE, BASE.replace("      - run: echo a\n", "")), [])

    def test_repo_ci_yml_parses_the_lane_jobs(self):
        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        j = c.steps_by_job(open(os.path.join(root, ".forgejo/workflows/ci.yml")).read())
        for job in c.LANE_JOBS:
            self.assertTrue(j.get(job), job)


if __name__ == "__main__":
    unittest.main()
