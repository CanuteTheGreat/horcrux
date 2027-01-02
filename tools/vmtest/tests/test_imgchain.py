"""The road as stored stages (vmtest/imgchain.py): a stage is taken from the store only when nothing it depends on changed, a changed or broken step
is built again and its checks decide, and the daily run walks everything. No QEMU: the builders are small shell commands that count their calls."""
import json
import os
import subprocess
import tempfile
import unittest
from unittest import mock

from vmtest import imgchain, imgstore

HERE = os.path.dirname(os.path.abspath(__file__))
SCENARIO = os.path.join(HERE, "..", "scenarios", "migrate_old_install.py")
REGION_FILE = """def g():
    return "install"


def f():
    # >>> recipe: common
    x = 1
    # <<< recipe: common
    # >>> recipe: B
    b = 1
    # <<< recipe: B
    # >>> recipe: C
    c = 1
    # <<< recipe: C
    # >>> recipe: D
    d = 1
    # <<< recipe: D
    tail = 1
"""


def builder(log, fail_stage=""):
    """a stage command: appends its name to `log`, writes the disk and the key, exits 1 when it is the stage that must fail"""
    def cmd(stage):
        sh = f'echo {stage} >> {log}; test "{fail_stage}" = {stage} && exit 1; printf "{stage}disk" > "$1"; printf KEY > "$2"'
        return ["sh", "-c", sh, "_", "@DISK@", "@KEY@"]
    return cmd


class ChainTest(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.TemporaryDirectory()
        self.tmp = self.t.name
        os.environ["VMT_IMG_MIN_FREE_GB"] = "0"
        os.environ.pop("VMT_IMG_FRESH", None)
        self.store = imgstore.Store(directory=os.path.join(self.tmp, "store"))
        self.scen = os.path.join(self.tmp, "scen.py")
        self.log = os.path.join(self.tmp, "calls.log")
        open(self.scen, "w").write(REGION_FILE)

    def tearDown(self):
        self.t.cleanup()

    def spec(self, fail_stage="", store_b=True):
        mk = builder(self.log, fail_stage)
        return {"stages": [
            {"stage": "A", "store": False, "recipe": [f"{self.scen}::g"], "cmd": mk("A")},
            {"stage": "B", "store": store_b, "recipe": [f"{self.scen}::@common+B"], "cmd": mk("B")},
            {"stage": "C", "store": False, "recipe": [f"{self.scen}::@common+C"], "daily": True, "cmd": mk("C")},
            {"stage": "D", "store": True, "recipe": [f"{self.scen}::@common+D"], "daily": True, "cmd": mk("D")},
        ]}

    def run_chain(self, spec=None, target="D", ident="sha256:1", fresh=None):
        ch = imgchain.Chain(spec or self.spec(), "leg", ident, {}, os.path.join(self.tmp, "work"), store=self.store, fresh=fresh, root="/")
        paths = ch.resolve(target)
        return ch, paths

    def calls(self):
        return open(self.log).read().split() if os.path.exists(self.log) else []

    def test_second_run_is_one_copy_and_builds_nothing(self):
        ch1, _ = self.run_chain()
        self.assertEqual(self.calls(), ["A", "B", "C", "D"])
        os.unlink(self.log)
        ch2, p = self.run_chain()
        self.assertEqual(self.calls(), [])
        self.assertEqual(ch2.how, {"D": "hit"})          # the parents were not even looked at
        self.assertEqual(open(p["qcow2"]).read(), "Ddisk")

    def test_changed_step_of_one_stage_rebuilds_that_stage_and_the_later_ones_only(self):
        self.run_chain()
        os.unlink(self.log)
        open(self.scen, "w").write(REGION_FILE.replace("c = 1", "c = 2"))     # an edit of a step of stage C
        ch, _ = self.run_chain()
        self.assertEqual(self.calls(), ["C", "D"])
        self.assertEqual(ch.how["B"], "hit")

    def test_the_leg_itself_is_not_part_of_any_recipe(self):
        self.run_chain()
        os.unlink(self.log)
        open(self.scen, "w").write(REGION_FILE.replace("tail = 1", "tail = 2"))   # an edit of the steps the leg runs itself (after stage D)
        ch, _ = self.run_chain()
        self.assertEqual((self.calls(), ch.how), ([], {"D": "hit"}))

    def test_a_broken_step_goes_red_and_the_saved_image_does_not_hide_it(self):
        """the owner's rule: a stored image must never hide a broken step. D is saved from the good recipe; the recipe of stage D is then broken
        (its steps changed and the new steps fail): the run is RED and nothing new is stored."""
        self.run_chain()
        good = {e["key"] for e in self.store.entries()}
        os.unlink(self.log)
        open(self.scen, "w").write(REGION_FILE.replace("d = 1", "d = broken()"))
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_chain(self.spec(fail_stage="D"))
        self.assertEqual(self.calls(), ["C", "D"])   # B was taken from the store, C is not stored (built again), D failed: red
        self.assertEqual({e["key"] for e in self.store.entries()} - good, set())

    def test_broken_step_in_a_stage_in_the_middle_stops_the_road(self):
        self.run_chain()
        os.unlink(self.log)
        open(self.scen, "w").write(REGION_FILE.replace("c = 1", "c = broken()"))
        with self.assertRaises(subprocess.CalledProcessError):
            self.run_chain(self.spec(fail_stage="C"))
        self.assertEqual(self.calls(), ["C"])        # D never starts: there is nothing to start it from

    def test_unchanged_recipe_same_image_is_the_same_key(self):
        a, _ = self.run_chain()
        b, _ = self.run_chain()
        self.assertEqual(a.keys, b.keys)
        c, _ = self.run_chain(ident="sha256:2")
        self.assertTrue(all(x != y for x, y in zip(a.keys, c.keys)))      # another published image: every stage is another key

    def test_the_daily_run_builds_every_stage_again_and_writes_the_result(self):
        self.run_chain()
        os.unlink(self.log)
        ch, _ = self.run_chain(fresh=True)
        self.assertEqual(self.calls(), ["A", "B", "C", "D"])
        self.assertEqual(ch.how["D"], "built-fresh")
        os.unlink(self.log)
        ch, _ = self.run_chain()
        self.assertEqual((self.calls(), ch.how), ([], {"D": "hit"}))

    def test_a_new_day_builds_the_stages_that_read_the_binhost(self):
        self.run_chain()
        os.unlink(self.log)
        with mock.patch.object(imgstore, "day_stamp", return_value="2099-01-01"):
            self.run_chain()
        self.assertEqual(self.calls(), ["C", "D"])      # B does not read the day, and is stored here

    def test_parent_copy_is_removed_after_the_child_is_built(self):
        _, _ = self.run_chain()
        left = sorted(os.listdir(os.path.join(self.tmp, "work", "images")))
        self.assertTrue(all(f.startswith("D-") for f in left), left)


class RegionTest(unittest.TestCase):
    def test_regions_hash_only_their_text(self):
        with tempfile.TemporaryDirectory() as d:
            f = os.path.join(d, "s.py")
            open(f, "w").write(REGION_FILE)
            h = {r: imgstore.recipe_hash(f"{f}::@{r}") for r in ("common", "B", "C", "D")}
            self.assertEqual(len(set(h.values())), 4)
            open(f, "w").write(REGION_FILE.replace("b = 1", "b = 2"))
            self.assertNotEqual(imgstore.recipe_hash(f"{f}::@B"), h["B"])
            self.assertEqual(imgstore.recipe_hash(f"{f}::@C"), h["C"])
            with self.assertRaises(SystemExit):
                imgstore.recipe_hash(f"{f}::@nope")

    def test_the_real_scenario_marks_every_stage(self):
        for r in ("common", "B", "C", "D"):
            self.assertTrue(imgstore.recipe_hash(f"{SCENARIO}::@{r}"))
        src = open(SCENARIO).read()
        # the leg's own steps (check, migrate, back, power cuts) are after the last region: an edit there never rebuilds an image
        self.assertGreater(src.index("5. check: read-only"), src.index("# <<< recipe: D"))

    def test_chain_file_points_at_real_things(self):
        spec = json.load(open(os.path.join(HERE, "..", "chains", "migrate-old-installs.json")))
        root = os.path.join(HERE, "..", "..", "..")
        self.assertEqual([s["stage"] for s in spec["stages"]], list("ABCD"))
        for s in spec["stages"]:
            for r in s.get("recipe", []):
                self.assertTrue(imgstore.recipe_hash(os.path.join(root, r.split("::")[0]) + ("::" + r.split("::", 1)[1] if "::" in r else "")))
            for t in s.get("tree", []):
                self.assertTrue(os.path.isdir(os.path.join(root, t)), t)


if __name__ == "__main__":
    unittest.main()
