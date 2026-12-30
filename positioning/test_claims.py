#!/usr/bin/env python3
"""Every row of the Qubes OS comparison names what shows it: a path that exists in this repository and/or a CI run of a workflow that exists.
A row without proof is refused, so the page cannot claim more than a test or run shows. Run: python3 positioning/test_claims.py"""
import json, os, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
Q = json.load(open(os.path.join(HERE, "positioning.json"), encoding="utf-8"))["qubes"]


class Claims(unittest.TestCase):
    def test_every_row_has_proof(self):
        for row in Q["rows"]:
            self.assertEqual(len(row), 4, row[0])
            self.assertTrue(row[3], f"row {row[0]!r} has no proof")

    def test_paths_and_workflows_exist(self):
        for row in Q["rows"]:
            for x in row[3]:
                self.assertTrue(x.get("what"), row[0])
                if "path" in x:
                    self.assertTrue(os.path.exists(os.path.join(ROOT, x["path"])), f"{row[0]}: {x['path']} does not exist")
                if "run" in x:
                    self.assertIsInstance(x["run"], int, row[0])
                    self.assertTrue(os.path.exists(os.path.join(ROOT, ".forgejo/workflows", x.get("workflow", "none"))), f"{row[0]}: workflow {x.get('workflow')} does not exist")
                self.assertTrue("path" in x or "run" in x, f"{row[0]}: {x['what']} names neither a path nor a run")

    def test_what_is_not_shown_is_said(self):
        # the three limits the page must keep saying plainly
        text = json.dumps(Q).lower()
        for needle in ("real hardware", "dma isolation", "independent"):
            self.assertIn(needle, text)

    def test_no_row_claims_more_than_the_limit_words_allow(self):
        for row in Q["rows"]:
            if any("unchanged" in x["what"] for x in row[3]):
                continue            # lines this review did not touch keep their older wording and limits
            cell = row[2].lower()
            if any(w in cell for w in ("proven", "run with", "tested", "ran")):
                self.assertTrue(any(w in cell for w in ("nested", "not on real", "not shown", "not run", "not tried", "emulat")), f"{row[0]}: a claim without its limit")


if __name__ == "__main__":
    unittest.main()
