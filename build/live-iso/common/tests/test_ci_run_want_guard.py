"""ci-run.sh run_tests: every test block must be gated by `want NAME`. A block without it runs in EVERY nightly shard and in the publish
job's planning pass (PLANNING=1 only suppresses blocks that call want): the answer-stick-one-port test (added 2026-12-08 without it) ran
5x per image + once more in publish, ~20-50 min each, and its flakes turned 4 of 5 gnome-light shards and the publish job red (run 44598)."""
import os
import re
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SRC = open(os.path.join(HERE, "..", "ci-run.sh")).read()


def run_tests_body():
    m = re.search(r"^run_tests\(\) \{[^\n]*\n(.*?)^\}\n", SRC, re.S | re.M)
    assert m, "run_tests() missing from ci-run.sh"
    return m.group(1)


class WantGuard(unittest.TestCase):
    def test_answer_stick_block_is_gated_by_want(self):
        body = run_tests_body()
        m = re.search(r"^  if [^\n]*\n(?:    #[^\n]*\n)+    name=answer-stick-one-port\n", body, re.M)
        self.assertTrue(m, "answer-stick-one-port block not found in run_tests")
        self.assertIn("want answer-stick-one-port", m.group(0).split("\n", 1)[0], "the block must be `&& want answer-stick-one-port`")

    def test_answer_stick_is_planned_and_costed(self):
        self.assertIn("want answer-stick-one-port", SRC)
        self.assertRegex(SRC, r"answer-stick-one-port\) base=\d+")


class IsoSurvivesPhaseAll(unittest.TestCase):
    """PHASE=all (single-variant workflows, dispatches) must keep the ISO the build step made: an unconditional `ISO=""` before the
    test/publish unpack skipped the whole QEMU matrix and ran sbom.py with `--from-iso ""` (TypeError, run 15116, 2026-12-21)."""
    def test_iso_is_reset_only_for_test_and_publish(self):
        self.assertNotRegex(SRC, r"(?m)^ISO=\"\"\s*$")
        self.assertRegex(SRC, r'case \$PHASE in test\|publish\) ISO="" ;; esac')


class BootModesMenuReady(unittest.TestCase):
    """boot-modes-test.py menu_ready must not depend on the LAST GRUB menu line alone: with an installed disk the extra first entry pushes
    "Serial console (" out of the BIOS serial viewport and every disk scenario waited 150 s until GRUB booted the installed system."""
    def test_menu_ready_accepts_the_first_entry(self):
        src = open(os.path.join(HERE, "..", "boot-modes-test.py")).read()
        m = re.search(r"def menu_ready\(self, vm\):\n(.*?)\n    def ", src, re.S)
        self.assertTrue(m, "menu_ready missing")
        self.assertIn("- Graphical install", m.group(1))


if __name__ == "__main__":
    unittest.main()
