#!/usr/bin/env python3
"""The whole-path lane must never run on a push (the VM test queue is short of slots) and must run weekly and on demand; its scenario must name the phases the
workflow offers. Run: python3 -I tools/vmtest/test_whole_path_lane.py"""
import os
import re
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
WF = open(os.path.join(ROOT, ".forgejo/workflows/occlumency-whole-path.yml")).read()
SC = open(os.path.join(ROOT, "tools/vmtest/scenarios/occlumency_whole_path.py")).read()


class Lane(unittest.TestCase):
    def on_block(self):
        m = re.search(r"(?m)^on:\n((?:[ \t]+.*\n|\n)+)", WF)
        self.assertTrue(m, "no on: block")
        return m.group(1)

    def test_not_on_push_or_pull_request(self):
        on = self.on_block()
        for bad in ("push:", "pull_request:", "pull_request_target:"):
            self.assertNotIn(bad, on, f"the lane must not run on {bad[:-1]}")

    def test_weekly_and_on_demand(self):
        on = self.on_block()
        self.assertRegex(on, r"cron: '\d+ \d+ \* \* 0'")
        self.assertIn("workflow_dispatch:", on)

    def test_a_skipped_matrix_leg_runs_no_step_and_guests_fit_the_job_memory(self):
        # run 71299: with only=openrc the systemd leg still ran its always() steps and failed; the guest asked for more than the job's 7 GiB cap
        self.assertNotRegex(WF, r"if: always\(\)")
        self.assertEqual(WF.count("github.event.inputs.only == matrix.init"), WF.count("- name:") + WF.count("- uses:") - WF.count("actions/checkout@v4") * 0 - 0)
        m = re.search(r"--arg mem=(\d+)", WF)
        self.assertTrue(m and int(m.group(1)) <= 6144, "guest memory must stay well under the 7168 MB job cap")

    def test_one_slot_at_a_time_and_both_inits(self):
        self.assertIn("max-parallel: 1", WF)
        self.assertIn("init: [openrc, systemd]", WF)

    def test_phases_offered_by_the_workflow_exist_in_the_scenario(self):
        offered = re.search(r"stop after a phase \(([^)]*)\)", WF).group(1).split(";")[0].split(",")
        phases = re.search(r"PHASES = \[([^\]]*)\]", SC).group(1)
        for p in [x.strip() for x in offered]:
            self.assertIn(f'"{p}"', phases, p)

    def test_the_lab_difference_is_named(self):
        self.assertIn("LAB DIFFERENCE", SC)


class UpdateFirst(unittest.TestCase):
    """A user with an older image gets the new program by the normal package update; the lane proves that order and the guide says it."""

    def test_the_update_proves_a_newer_manager_before_the_role(self):
        upd = SC.index("manager-updated-by-the-normal-update")
        self.assertLess(SC.index("UPDATE_CMD"), upd)
        self.assertLess(upd, SC.index('m.phase("the role'))

    def test_a_step_that_times_out_leaves_its_evidence(self):
        self.assertIn("-timeout.txt", SC)

    def test_the_guide_says_update_before_the_role(self):
        g = open(os.path.join(ROOT, "docs/OCCLUMENCY-QUICKSTART.md")).read()
        self.assertRegex(g, r"(?i)update first, before step 3")

    def test_the_series_policy_is_opened_before_the_manager_update(self):
        self.assertLess(SC.index("horcrux updates set --track daily --updates all"), SC.index('bg("world", UPDATE_CMD'))
        g = open(os.path.join(ROOT, "docs/OCCLUMENCY-QUICKSTART.md")).read()
        self.assertLess(g.index("horcrux updates set --track daily --updates all"), g.index("--oneshot --update $(qlist -IC"))

    def test_the_lane_builds_the_desktop_template_before_the_walk(self):
        self.assertLess(WF.index("tools/domains-real/build-template.sh desktop v1 /tmp/serve/desktop-v1.qcow2"), WF.index("python3 -u -m vmtest run scenarios/occlumency_whole_path.py"))
        self.assertIn("--arg serve=/tmp/serve", WF)



class DomainGuestSocket(unittest.TestCase):
    """Run 76067: the agent socket is named after the domain's first disk, so a glob on the domain id found none."""

    def test_socket_comes_from_the_domains_own_qemu(self):
        a = SC.index("def qga_socket(")
        body = SC[a:SC.index("def guest(", a)]
        self.assertIn("[q]emu-system", body)
        self.assertIn("*.qga.sock", body)
        self.assertNotIn("*{dom_id(nm)}*qga*", SC)

    def test_a_desktop_that_does_not_come_up_leaves_evidence(self):
        self.assertIn("def domain_diag(", SC)
        self.assertRegex(SC, r"except Timeout:\s+both = False\s+domain_diag\(nm\)")

if __name__ == "__main__":
    unittest.main()
