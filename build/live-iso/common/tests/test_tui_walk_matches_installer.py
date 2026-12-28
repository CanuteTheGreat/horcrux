"""The qemu text-installer walk (tui_walk.WALKED / TABS) must match the screens and fields the installer's own source offers for the Horcrux
profile. Red when someone adds a screen or a field to a screen without teaching the walk (nightly 61898: Track/Updates on Services)."""
import os
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, ".."))
sys.path.insert(0, os.path.join(HERE, "..", "overlay", "usr", "lib", "live-installer"))
PROFILE = os.path.join(HERE, "..", "..", "project", "overlay", "etc", "live-installer", "profile.toml")


@unittest.skipUnless(os.path.exists(PROFILE), "no project profile in this tree")
class WalkMatchesInstaller(unittest.TestCase):
    walk = None                      # tests may point this at another table

    @classmethod
    def setUpClass(cls):
        import tomllib
        from liveinst import stages as ST, system as S
        import tui_walk
        cls.W = cls.walk or tui_walk
        cls.TW = tui_walk
        with open(PROFILE, "rb") as f:
            cls.p = tomllib.load(f)
        cls.ST = ST
        cls.ctx = ST.Ctx(cls.p, S.default_config(cls.p), efi=True, ram_mb=8192)

    def test_profile_is_horcrux(self):
        if self.p.get("name") != "horcrux":
            self.skipTest("the walk table is the Horcrux server flow")

    def test_every_screen_of_the_installer_is_walked(self):
        if self.p.get("name") != "horcrux":
            self.skipTest("Horcrux flow only")
        real = [s.id for s in self.ST.stage_list(self.ctx, ui_only=True)]
        self.assertEqual(list(self.W.WALKED), real, "the installer's text screens changed: teach qemu-test.py screens() and tui_walk.WALKED")

    def test_every_screen_of_this_product_is_walked(self):
        # any product (Horcrux AND Patronus): the screens the walk expects for this profile are exactly the installer's text screens
        real = [s.id for s in self.ST.stage_list(self.ctx, ui_only=True)]
        self.assertEqual(self.TW.walked_for(self.p), real,
                         f"the {self.p.get('name')} installer's text screens changed: teach qemu-test.py screens() and tui_walk.walked_for()")

    def test_tab_counts_match_the_fields(self):
        # any product: the count the walk presses for this profile must equal the focus stops the installer's source offers
        for sid in self.W.TABS:
            if not self.ST.BY_ID[sid].applies(self.ctx):
                continue
            n = self.W.tabs(sid, self.p) if hasattr(self.W, "tabs") else self.W.TABS[sid]
            got = self.TW.focus_stops(self.ST.BY_ID[sid].fields(self.ctx))
            self.assertEqual(n, got, f"screen '{sid}' now has {got} focus stops, the walk presses TAB {n} times")


if __name__ == "__main__":
    unittest.main()
