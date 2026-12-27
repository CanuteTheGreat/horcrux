"""One version everywhere (docs/VERSIONING.md): the order proof of the channel scheme, the weekly release job's gates."""
import importlib.util
import os
import sys
import re
import subprocess
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from overlay_ebuilds import real_ebuilds  # noqa: E402

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", "..", ".."))
CI = os.path.join(REPO, "ci")
HAVE = os.path.isfile(os.path.join(CI, "relkit.py"))


def load(fn, name):
    sp = importlib.util.spec_from_file_location(name, os.path.join(CI, fn))
    m = importlib.util.module_from_spec(sp)
    sp.loader.exec_module(m)
    return m


@unittest.skipUnless(HAVE, "Horcrux repo tree only")
class Order(unittest.TestCase):
    def setUp(self):
        self.rk = load("relkit.py", "relkit")

    def test_every_transition_of_the_scheme_is_an_upgrade(self):
        lines = []
        self.assertTrue(self.rk.check_order(lines.append), "\n".join(lines))

    def test_pairs_match_portage_rules(self):
        v = self.rk.vercmp
        self.assertEqual(v("0.2.0", "0.2.0_pre202612240100"), 1)       # _pre is below its release
        self.assertEqual(v("0.2.0_p1", "0.2.0"), 1)                     # _p is above it (Patronus daily scheme, shown for contrast)
        self.assertEqual(v("0.1.0_p999912312359", "0.2.0_pre200001010000"), -1)
        self.assertEqual(v("0.2.1_pre202701090100", "0.2.0"), 1)
        self.assertEqual(v("0.9.0", "0.10.0"), -1)
        self.assertEqual(v("0.2.1_pre1", "9999"), -1)

    def test_cargo_version_and_dailies_agree(self):
        cargo = self.rk.cargo_version(os.path.join(REPO, "Cargo.toml"))
        base = self.rk.base_of(cargo)
        self.assertRegex(cargo, r"^\d+\.\d+\.\d+(-dev)?$")
        pv = self.rk.daily_pv("202612240100", base)
        self.assertEqual(pv, base + "_pre202612240100")
        self.assertEqual(self.rk.next_dev("0.2.0"), "0.2.1-dev")
        # newest daily/release ebuilds in the overlay are not above what Cargo says is coming
        d = os.path.join(REPO, "gentoo", "app-emulation", "horcrux-bin")
        vs = [f[len("horcrux-bin-"):-len(".ebuild")] for f in real_ebuilds(d) if re.match(r"horcrux-bin-[0-9].*\.ebuild$", f)]
        vs = [x for x in vs if x != "0.1.0"]
        top = self.rk.sort_versions(vs)[-1]
        self.assertLessEqual(self.rk.vercmp(top, base), 0, "overlay has %s but Cargo.toml says %s" % (top, cargo)) if "_pre" in top else None


@unittest.skipUnless(HAVE, "Horcrux repo tree only")
class WeeklyJob(unittest.TestCase):
    def setUp(self):
        self.rw = load("release-weekly.py", "release_weekly")

    def test_window_is_tuesday_morning_pacific_in_both_seasons(self):
        import datetime as dt
        u = dt.timezone.utc
        self.assertIsNone(self.rw.time_gate(False, dt.datetime(2026, 12, 29, 16, 17, tzinfo=u)))   # PST: 08:17
        self.assertIsNone(self.rw.time_gate(False, dt.datetime(2026, 7, 7, 15, 17, tzinfo=u)))     # PDT: 08:17
        self.assertIsNotNone(self.rw.time_gate(False, dt.datetime(2026, 12, 29, 15, 17, tzinfo=u)))  # the other cron slot in winter: 07:17
        self.assertIsNotNone(self.rw.time_gate(False, dt.datetime(2026, 12, 30, 16, 17, tzinfo=u)))  # Wednesday
        self.assertIsNone(self.rw.time_gate(True, dt.datetime(2026, 12, 30, 16, 17, tzinfo=u)))

    def test_first_release_gates_name_the_lanes(self):
        import json
        g = json.load(open(os.path.join(CI, "release-gates.json")))
        self.assertEqual(len(g["first_release"]), 5)
        for x in g["first_release"]:
            self.assertTrue(os.path.exists(os.path.join(REPO, x["path"])), x["path"])
        self.assertEqual(g["baseline_tag"], "v0.1.0")

    def test_workflow_fires_in_both_dst_slots(self):
        wf = open(os.path.join(REPO, ".forgejo", "workflows", "release-weekly.yml")).read()
        self.assertIn("'17 15 * * 2'", wf)
        self.assertIn("'17 16 * * 2'", wf)


if __name__ == "__main__":
    unittest.main()
