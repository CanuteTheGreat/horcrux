"""ci/first-red.py against logs that were recorded: the legs of the migrate-old-installs runs 72583 and 74920 (Forgejo action_run_job + each leg's result.json)."""
import importlib.util
import json
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("first_red", os.path.join(HERE, "first-red.py"))
fr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fr)


def load(run):
    with open(os.path.join(HERE, "fixtures", "first-red", f"run-{run}.json")) as f:
        return json.load(f)["legs"]


def legs_finished_before(legs, me):
    """what the leg `me` sees when it starts: the other legs that had stopped by then (as the API shows them: status + artifact)"""
    t0 = next(l["started"] for l in legs if l["name"] == me)
    return [{"name": l["name"], "status": l["status"], "results": [l["result"]]} for l in legs if l["name"] != me and l["stopped"] <= t0]


def replay(run):
    """-> {leg: (skip, why)} for every leg of the run, each judged with the legs finished when it started"""
    legs = load(run)
    return {l["name"]: fr.decide(legs_finished_before(legs, l["name"])) for l in legs}


def leg(name, status, steps=None, ok=None):
    return {"name": name, "status": status, "results": [{"ok": (status == "success") if ok is None else ok, "steps": steps or []}]}


BAD = [{"step": "migrate-cli-present", "ok": False, "detail": "error: unrecognized subcommand 'migrate'"}]


class FirstRedTest(unittest.TestCase):
    def test_one_red_leg_stops_nothing(self):
        """a run that is red by chance in one leg must still show the results of the others"""
        self.assertEqual(fr.decide([leg("a", "failure", BAD), leg("b", "running")]), (False, "no failure shared by 2 finished legs"))
        self.assertFalse(fr.decide([leg("a", "failure", BAD)])[0])

    def test_two_legs_red_in_the_same_step_with_the_same_message_stop_the_next(self):
        skip, why = fr.decide([leg("a", "failure", BAD), leg("b", "failure", BAD), leg("c", "running")])
        self.assertTrue(skip)
        self.assertIn("migrate-cli-present in a, b", why)

    def test_two_reds_in_different_steps_or_messages_stop_nothing(self):
        other = [{"step": "bridge-installs", "ok": False, "detail": "x"}]
        self.assertFalse(fr.decide([leg("a", "failure", BAD), leg("b", "failure", other)])[0])
        same_step = [{"step": "migrate-cli-present", "ok": False, "detail": "error: no space left on device"}]
        self.assertFalse(fr.decide([leg("a", "failure", BAD), leg("b", "failure", same_step)])[0])

    def test_a_pass_through_the_step_means_it_is_not_every_leg(self):
        skip, why = fr.decide([leg("a", "failure", BAD), leg("b", "failure", BAD), leg("c", "success")])
        self.assertFalse(skip)
        self.assertIn("passed", why)

    def test_unknown_is_never_a_reason_to_skip(self):
        noart = {"name": "x", "status": "failure", "results": None}                    # lost runner, no artifact
        self.assertFalse(fr.decide([noart, noart, leg("a", "failure", BAD)])[0])
        self.assertFalse(fr.decide([leg("a", "failure", BAD), {"name": "b", "status": "cancelled", "results": None}])[0])

    def test_a_leg_that_was_skipped_is_not_a_pass(self):
        skipped = {"name": "s", "status": "success", "results": None}                  # green job, no result.json: it did not run
        self.assertTrue(fr.decide([leg("a", "failure", BAD), leg("b", "failure", BAD), skipped])[0])

    def test_numbers_paths_and_ids_do_not_make_two_messages_different(self):
        a = [{"step": "s", "ok": False, "detail": "timed out after 3600s in /tmp/migrate-out/baseline/x run 74920 sha 0123456789abcdef"}]
        b = [{"step": "s", "ok": False, "detail": "timed out after 1800s in /tmp/migrate-out/current/y run 76000 sha fedcba9876543210"}]
        self.assertTrue(fr.decide([leg("a", "failure", a), leg("b", "failure", b)])[0])

    def test_stage_failure_is_the_signature_and_comes_before_the_leg_own_result(self):
        stage = {"ok": False, "steps": [{"step": "bridge-installs", "ok": False, "detail": "blocked"}]}
        own = {"ok": True, "steps": []}
        self.assertEqual(fr.signature([stage, own])[0], "bridge-installs")

    # ---- the recorded runs ---------------------------------------------------------------------------------------------------
    def test_recorded_run_72583_four_legs_fail_the_same_way(self):
        """72583: four systemd/server legs failed `migrate-cli-present: unrecognized subcommand 'migrate'`. Had a leg started after the second of them stopped, it would not have."""
        legs = load(72583)
        sigs = {l["name"]: fr.signature([l["result"]]) for l in legs}
        same = [n for n, s in sigs.items() if s and s[0] == "migrate-cli-present"]
        self.assertEqual(sorted(same), ["current-gnome-systemd-zfs", "current-kde-systemd-zfs", "current-server-openrc-zfs", "current-server-systemd-zfs"])
        self.assertEqual(len({sigs[n] for n in same}), 1)
        finished = [{"name": n, "status": "failure", "results": [next(l["result"] for l in legs if l["name"] == n)]} for n in same[:2]]
        skip, why = fr.decide(finished)
        self.assertTrue(skip, why)
        # the other reds of that run are each alone: one of them never stops a leg
        self.assertEqual(len({s for s in sigs.values() if s}), 5)

    def test_recorded_run_72583_replayed_in_start_order_every_leg_had_started_before_the_second_red(self):
        """honest number: in 72583 all 8 legs started within 40 minutes, before the first two same reds stopped (1 h 20 min in): the rule would have saved nothing there"""
        self.assertEqual([n for n, (skip, _) in replay(72583).items() if skip], [])

    def test_recorded_run_74920_three_legs_passed_so_the_four_reds_are_not_every_leg(self):
        """74920: four legs failed power-cut-migrate-before-snapshot, three passed. That is a problem of some legs, the rule must not stop the others."""
        legs = load(74920)
        self.assertEqual(sorted(l["name"] for l in legs if l["status"] == "success"), ["baseline-openrc-ext4", "current-kde-systemd-zfs", "current-server-systemd-zfs"])
        finished = [{"name": l["name"], "status": l["status"], "results": [l["result"]]} for l in legs]
        skip, why = fr.decide(finished)
        self.assertFalse(skip, why)
        self.assertEqual([n for n, (s, _) in replay(74920).items() if s], [])

    def test_recorded_run_74920_without_the_green_legs_the_same_reds_would_stop_a_late_leg(self):
        legs = load(74920)
        reds = [{"name": l["name"], "status": "failure", "results": [l["result"]]} for l in legs if l["status"] == "failure"]
        self.assertEqual(len({fr.signature(r["results"]) for r in reds}), 1)           # the same step and message in all four
        self.assertTrue(fr.decide(reds)[0])


if __name__ == "__main__":
    unittest.main()
