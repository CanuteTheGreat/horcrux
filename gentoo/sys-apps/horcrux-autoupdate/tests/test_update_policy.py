"""Unit tests for horcrux-update-policy: version order, series, tracks, the Portage mask, the cluster gate (no Portage, no root, no network)"""
import importlib.machinery
import importlib.util
import json
import os
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "..", "files", "horcrux-update-policy")


def load():
    loader = importlib.machinery.SourceFileLoader("hxup", SCRIPT)
    m = importlib.util.module_from_spec(importlib.util.spec_from_loader("hxup", loader))
    loader.exec_module(m)
    return m


class Fixture(unittest.TestCase):
    def setUp(self):
        self.m = load()
        self.t = tempfile.TemporaryDirectory()
        d = self.t.name
        m = self.m
        m.ROOT = d
        m.MASK = d + "/etc/portage/package.mask/horcrux-update-policy"
        m.OLD_CHANNEL_MASK = d + "/etc/portage/package.mask/horcrux-channel"
        m.VDB = d + "/var/db/pkg"
        m.STATE_DIR = d + "/state"
        m.CONF = d + "/autoupdate.conf"
        self.repo = d + "/repo"
        os.environ["HX_UP_REPO"], os.environ["HX_UP_ARCH"] = self.repo, "amd64"
        os.environ.pop("HX_UP_POLICY_JSON", None)
        m.sh = lambda argv, timeout=60: (127, "no tools in tests")

    def tearDown(self):
        self.t.cleanup()

    def overlay(self, *versions, kw="amd64", pkg="app-emulation/horcrux-bin", extra="", template=False):
        """a release or release candidate carries the marker bump-horcrux-bin.sh --release writes; template=True: a plain X.Y.Z ebuild without it"""
        cat, pn = pkg.split("/")
        os.makedirs(f"{self.repo}/{pkg}", exist_ok=True)
        for v in versions:
            daily = "_pre" in v or "_p" in v
            mark = "" if daily or template or "horcrux-release-date" in extra else "# horcrux-release-date: 2026-12-29\n"
            with open(f"{self.repo}/{pkg}/{pn}-{v}.ebuild", "w") as f:
                f.write(f'{mark}{extra}\nKEYWORDS="{kw}"\n')

    def install(self, v, pkg="app-emulation/horcrux-bin", repo="horcrux"):
        cat, pn = pkg.split("/")
        os.makedirs(f"{self.m.VDB}/{cat}/{pn}-{v}", exist_ok=True)
        with open(f"{self.m.VDB}/{cat}/{pn}-{v}/repository", "w") as f:
            f.write(repo + "\n")

    def mask(self, track, updates, manual=False):
        self.m.write_mask({"track": track, "updates": updates}, manual=manual)
        try:
            lines = open(self.m.MASK).read().splitlines()
        except OSError:
            return set()
        return {ln.split()[0] for ln in lines if ln and not ln.startswith("#")}


class Versions(Fixture):
    def test_portage_order_of_the_scheme(self):
        order = ["0.1.0", "0.1.0_p202611262351", "0.2.0_pre202612230000", "0.2.0_rc1", "0.2.0", "0.2.1_pre202701010000", "0.2.1", "0.3.0", "1.0.0", "1.9", "2.0"]
        # the old daily 0.1.0_p is ABOVE the plain 0.1.0 (Portage's _p) and below every 0.2.0 build: every move on the path is an upgrade
        want = ["0.1.0", "0.1.0_p202611262351", "0.2.0_pre202612230000", "0.2.0_rc1", "0.2.0", "0.2.1_pre202701010000", "0.2.1", "0.3.0", "1.0.0", "1.9", "2.0"]
        for i, a in enumerate(want):
            for j, b in enumerate(want):
                self.assertEqual(self.m.vercmp(a, b), (i > j) - (i < j), (a, b))
        self.assertEqual(order, want)

    def test_series_edges(self):
        s = self.m.series_of
        self.assertEqual(s("0.2.4"), s("0.2.9"))
        self.assertNotEqual(s("0.2.4"), s("0.3.0"))   # before 1.0 the minor number is the series
        self.assertEqual(s("1.2.0"), s("1.5.3"))
        self.assertNotEqual(s("1.9"), s("2.0"))        # from 1.0 on the major number
        self.assertEqual(s("0.3.0_pre202612230000"), s("0.3.4"))
        self.assertEqual(self.m.series_text(s("0.3.1")), "0.3")
        self.assertEqual(self.m.series_text(s("1.9.2")), "1")

    def test_kinds(self):
        k = self.m.kind_of
        self.assertEqual([k("0.2.0"), k("0.2.0_rc2"), k("0.2.1_pre202701010000"), k("0.1.0_p202611262351")], ["stable", "testing", "daily", "daily"])


class Tracks(Fixture):
    def test_only_real_tracks_are_available_and_stable_waits_for_a_release(self):
        self.overlay("0.1.0_p202611262351", "0.2.0_pre202612230000", "9999")
        t = {x["track"]: x for x in self.m.tracks_index()}
        self.assertFalse(t["stable"]["available"])
        self.assertFalse(t["testing"]["available"])
        self.assertTrue(t["daily"]["available"])
        self.assertEqual(t["daily"]["version"], "0.2.0_pre202612230000")
        self.assertEqual(t["daily"]["date"], "2026-12-23T00:00:00Z")
        self.assertEqual(self.m.effective_track("stable", list(t.values())), "daily")

    def test_first_release_makes_stable_available_with_its_date(self):
        self.overlay("0.2.0_pre202612230000", "0.2.0", extra="# horcrux-release-date: 2026-12-29")
        t = {x["track"]: x for x in self.m.tracks_index()}
        self.assertTrue(t["stable"]["available"])
        self.assertEqual((t["stable"]["version"], t["stable"]["date"]), ("0.2.0", "2026-12-29"))
        self.assertEqual(t["daily"]["version"], "0.2.0")  # the release is newer than the dailies that led to it
        self.assertEqual(self.m.effective_track("stable", list(t.values())), "stable")

    def test_rc_is_testing_and_a_wrong_arch_is_not_offered(self):
        self.overlay("0.3.0_rc1", kw="arm64")
        self.assertFalse(any(x["available"] for x in self.m.tracks_index()))
        self.overlay("0.3.0_rc1")
        t = {x["track"]: x for x in self.m.tracks_index()}
        self.assertTrue(t["testing"]["available"] and not t["stable"]["available"])


class Mask(Fixture):
    def setUp(self):
        super().setUp()
        self.overlay("0.1.0_p202611262351", "0.2.0_pre202612230000", "0.2.0", "0.2.1_pre202701010000", "0.2.4", "0.3.0_rc1", "0.3.0", "0.3.1")
        self.pkg = "=app-emulation/horcrux-bin-"

    def masked(self, s):
        return {x[len(self.pkg):] for x in s if x.startswith(self.pkg)}

    def test_stable_masks_every_daily_and_rc_but_not_the_installed_build(self):
        self.install("0.2.0")
        m = self.masked(self.mask("stable", "all"))
        self.assertEqual(m, {"0.1.0_p202611262351", "0.2.0_pre202612230000", "0.2.1_pre202701010000", "0.3.0_rc1"})

    def test_track_change_never_downgrades(self):
        self.install("0.2.1_pre202701010000")  # a daily; the owner picks Stable
        m = self.masked(self.mask("stable", "all"))
        self.assertNotIn("0.2.1_pre202701010000", m)       # the installed build is never masked, so Portage keeps it
        self.assertNotIn("0.2.4", m)                       # and moves on once the release track passes it
        self.assertIn("0.3.0_rc1", m)

    def test_in_series_edge_0_2_4_to_0_3_0(self):
        self.install("0.2.1")
        m = self.masked(self.mask("stable", "in-series"))
        self.assertIn("0.3.0", m)
        self.assertIn("0.3.1", m)
        self.assertNotIn("0.2.4", m)

    def test_in_series_edge_1_9_to_2_0(self):
        self.overlay("1.9", "1.9.3", "2.0", "2.0.1")
        self.install("1.9")
        m = self.masked(self.mask("stable", "in-series"))
        self.assertEqual({v for v in m if v.startswith(("1.", "2."))}, {"2.0", "2.0.1"})
        m = self.masked(self.mask("stable", "all"))
        self.assertFalse({v for v in m if v.startswith(("1.", "2."))})

    def test_all_leaves_everything_on_the_track_open(self):
        self.install("0.2.0")
        self.assertEqual(self.masked(self.mask("daily", "all")), set())

    def test_none_masks_every_newer_build_and_every_other_overlay_package(self):
        self.install("0.2.1")
        self.install("1-r18", pkg="sys-apps/horcrux-core")
        self.install("1", pkg="app-misc/foreign", repo="gentoo")
        s = self.mask("daily", "none")
        self.assertEqual(self.masked(s), {"0.2.4", "0.3.0_rc1", "0.3.0", "0.3.1"})
        self.assertIn(">sys-apps/horcrux-core-1-r18", s)
        self.assertFalse([x for x in s if "foreign" in x], "packages of other repositories are not the Horcrux overlay's to hold")

    def test_manual_update_under_none_installs_what_in_series_would(self):
        self.install("0.2.1")
        m = self.masked(self.mask("daily", "none", manual=True))
        self.assertEqual(m, {"0.3.0_rc1", "0.3.0", "0.3.1"})

    def test_mask_follows_a_new_installed_series_and_is_idempotent(self):
        self.install("0.2.1")
        a = self.mask("daily", "in-series")
        self.assertIn("=app-emulation/horcrux-bin-0.3.0", a)
        self.assertFalse(self.m.write_mask({"track": "daily", "updates": "in-series"})[0], "unchanged = not rewritten")
        os.rename(f"{self.m.VDB}/app-emulation/horcrux-bin-0.2.1", f"{self.m.VDB}/app-emulation/horcrux-bin-0.3.0")
        b = self.mask("daily", "in-series")
        self.assertNotIn("=app-emulation/horcrux-bin-0.3.1", b)  # 0.3.0 -> 0.3.1 is in series

    def test_old_channel_mask_is_replaced(self):
        os.makedirs(os.path.dirname(self.m.OLD_CHANNEL_MASK))
        open(self.m.OLD_CHANNEL_MASK, "w").write("=x-1\n")
        self.install("0.2.0")
        self.mask("daily", "all")
        self.assertFalse(os.path.exists(self.m.OLD_CHANNEL_MASK))


class Status(Fixture):
    def test_notes_say_plainly_what_happens(self):
        self.overlay("0.3.1", "0.3.4", "0.4.0")
        self.install("0.3.4")
        s = self.m.build_status({"track": "daily", "updates": "in-series"})
        self.assertEqual((s["series"], s["newer_series"]["series"], s["next_version"]), ("0.3", "0.4", None))
        self.assertTrue(any("gets no more fixes" in n for n in s["notes"]))
        s = self.m.build_status({"track": "daily", "updates": "all"})
        self.assertEqual(s["next_version"], "0.4.0")
        s = self.m.build_status({"track": "daily", "updates": "none"})
        self.assertTrue(any("security fixes will not arrive" in n.lower() for n in s["notes"]))
        self.assertIsNone(s["next_run"])

    def test_an_update_that_waits_for_its_binary_is_said_on_the_page(self):
        """the owner sees "1 update waits for its ready-made package" (horcrux-wait-binary keeps the state)"""
        self.overlay("0.3.4")
        self.install("0.3.4")
        s = self.m.build_status({"track": "daily", "updates": "all"})
        self.assertFalse(any("ready-made package" in n for n in s["notes"]))
        os.makedirs(self.m.STATE_DIR, exist_ok=True)
        with open(self.m.STATE_DIR + "/wait-binary.json", "w") as f:
            json.dump({"waiting": [{"cp": "media-video/ffmpeg", "installed": "8.1.3-r1", "new": "8.1.4"}]}, f)
        s = self.m.build_status({"track": "daily", "updates": "all"})
        n = [n for n in s["notes"] if "ready-made package" in n]
        self.assertEqual(len(n), 1)
        self.assertIn("1 update waits for its ready-made package", n[0])
        self.assertIn("media-video/ffmpeg 8.1.3-r1 -> 8.1.4", n[0])

    def test_staying_until_the_track_passes_the_installed_build(self):
        self.overlay("0.2.0", "0.3.0_pre202701010000")
        self.install("0.3.0_pre202701010000")
        s = self.m.build_status({"track": "stable", "updates": "all"})
        self.assertTrue(any("Staying on 0.3.0_pre202701010000" in n for n in s["notes"]))
        self.assertIsNone(s["next_version"])

    def test_stable_without_release_says_so(self):
        self.overlay("0.2.0_pre202612230000")
        self.install("0.2.0_pre202612230000")
        s = self.m.build_status({"track": "stable", "updates": "all"})
        self.assertEqual(s["effective_track"], "daily")
        self.assertTrue(any("no release yet" in n for n in s["notes"]))


class Gate(Fixture):
    def n(self, name, version="0.3.1", **kw):
        return {"name": name, "online": True, "version": version, **kw}

    def test_standalone_and_same_series_pass(self):
        g = self.m.gate
        self.assertTrue(g("0.3.1", "0.3.2", [], {})[0])
        self.assertTrue(g("0.3.1", "0.3.2", [self.n("b")], {})[0])
        self.assertTrue(g("0.3.1", None, [self.n("b", updating=True)], {})[0], "nothing to install, nothing to wait for")

    def test_one_node_at_a_time(self):
        ok, why = self.m.gate("0.3.1", "0.3.2", [self.n("b", updating=True)], {})
        self.assertFalse(ok)
        self.assertIn("one node at a time", why)
        ok, why = self.m.gate("0.3.1", "0.3.2", [self.n("b", finished=1000)], {}, now=1000 + 60)
        self.assertFalse(ok)
        self.assertIn("healthy", why)
        self.assertTrue(self.m.gate("0.3.1", "0.3.2", [self.n("b", finished=1000)], {}, now=1000 + 3600)[0])
        self.assertFalse(self.m.gate("0.3.1", "0.3.2", [self.n("b", last_result="failed")], {})[0])

    def test_new_series_needs_a_declared_mixed_state(self):
        ok, why = self.m.gate("0.3.1", "0.4.0", [self.n("b")], {})
        self.assertFalse(ok)
        self.assertIn("not declared", why)
        compat = {"0.4": {"mixed_with": ["0.3"]}}
        self.assertTrue(self.m.gate("0.3.1", "0.4.0", [self.n("b")], compat)[0])
        # a node two series behind is not covered
        self.assertFalse(self.m.gate("0.3.1", "0.4.0", [self.n("b", "0.2.4")], compat)[0])
        # an unreachable node: the mixed state cannot be checked
        ok, why = self.m.gate("0.3.1", "0.4.0", [{"name": "c", "online": False, "version": None}], compat)
        self.assertFalse(ok)
        self.assertIn("cannot be reached", why)
        # the last node: everyone is already on the new series
        self.assertTrue(self.m.gate("0.3.1", "0.4.0", [self.n("b", "0.4.0")], compat)[0])

    def test_standalone_new_series_needs_no_check(self):
        self.assertTrue(self.m.gate("0.3.1", "0.4.0", [], {})[0])


class Peers(Fixture):
    def test_no_file_is_a_single_node_and_a_stale_file_blocks_a_series_change_only(self):
        self.m.PEERS_FILE = self.t.name + "/peers.json"
        self.assertEqual(self.m.peers(), [])
        import time
        with open(self.m.PEERS_FILE, "w") as f:
            json.dump({"at": time.time() - 3600, "nodes": [{"name": "b", "online": True, "version": "0.3.1"}]}, f)
        nodes = self.m.peers()
        self.assertFalse(nodes[0]["online"])
        self.assertTrue(self.m.gate("0.3.1", "0.3.2", nodes, {})[0])
        self.assertFalse(self.m.gate("0.3.1", "0.4.0", nodes, {"0.4": {"mixed_with": ["0.3"]}})[0])


class Fallback(Fixture):
    def test_conf_fallback_maps_the_old_keys(self):
        self.assertEqual(self.m.policy_from_conf()["updates"], "all")
        open(self.m.CONF, "w").write("ENABLED=no\n")
        self.assertEqual(self.m.policy_from_conf(), {"track": "daily", "updates": "none", "source": "conf-fallback"})
        open(self.m.CONF, "w").write("ENABLED=yes\nUPDATES=in-series\nTRACK=stable\n")
        p = self.m.policy_from_conf()
        self.assertEqual((p["track"], p["updates"]), ("stable", "in-series"))

    def test_last_known_answer_when_the_database_is_unreachable(self):
        os.makedirs(self.m.STATE_DIR)
        json.dump({"track": "stable", "updates": "none"}, open(self.m.STATE_DIR + "/policy.json", "w"))
        p = self.m.read_policy()
        self.assertEqual((p["updates"], p["source"]), ("none", "cache"))



class Aliases(Fixture):
    """alias ebuilds (ci/overlay-aliases.py): the identity of a build that was published once and pruned. They keep an installed build visible to Portage
    (no downgrade to the 0.1.0 template, no "masked or don't exist", 2026-12-27) and are never offered as an update."""

    def alias(self, *versions, pkg="app-emulation/horcrux-bin"):
        self.overlay(*versions, pkg=pkg, extra="# horcrux-alias: test")

    def test_an_alias_is_never_a_track_or_a_target(self):
        self.overlay("0.1.0", "0.2.0_pre202612270100")
        self.alias("0.2.0_pre202612250100", "0.9.0_pre202612280100")  # even one that sorts above everything
        tr = {t["track"]: t for t in self.m.tracks_index()}
        self.assertEqual(tr["daily"]["version"], "0.2.0_pre202612270100")
        self.assertEqual(tr["stable"]["version"], "0.1.0")
        self.assertNotIn("0.9.0_pre202612280100", [e["version"] for e in self.m.overlay_versions("app-emulation/horcrux-bin")])

    def test_the_installed_alias_is_never_masked_every_other_alias_always_is(self):
        self.overlay("0.1.0", "0.2.0_pre202612270100")
        self.alias("0.1.0_p202612260008", "0.1.0_p202612250100")
        self.install("0.1.0_p202612260008")
        for track in ("stable", "testing", "daily"):
            for upd in ("none", "in-series", "all"):
                m = self.mask(track, upd)
                self.assertNotIn("=app-emulation/horcrux-bin-0.1.0_p202612260008", m, (track, upd))
                self.assertIn("=app-emulation/horcrux-bin-0.1.0_p202612250100", m, (track, upd))

    def test_without_an_alias_the_pruned_build_is_not_there_to_keep_visible(self):
        # the state this change repairs: installed build pruned, nothing in the overlay carries its version
        self.overlay("0.1.0", "0.2.0_pre202612270100")
        self.install("0.1.0_p202612260008")
        self.assertNotIn("=app-emulation/horcrux-bin-0.1.0_p202612260008", self.mask("stable", "in-series"))
        self.assertEqual(self.m.installed_best("app-emulation/horcrux-bin"), "0.1.0_p202612260008")


class NoReleaseYet(Fixture):
    """2026-12-31: every default install (Stable, In-series) stayed on 0.1.0_p202612260008 while 0.2.0_pre202612311219 was published: the plain 0.1.0
    TEMPLATE counted as the first Stable release, so the "Stable has no release yet: Daily keeps going" fallback never came, and In-series then stopped
    the 0.1 -> 0.2 series step on its own."""
    BIN = "app-emulation/horcrux-bin"
    A = "=app-emulation/horcrux-bin-"

    def setUp(self):
        super().setUp()
        self.overlay("0.1.0", template=True)                       # the old template, as an old overlay still carries it
        self.overlay("0.1.0_p202612260008", "0.2.0_pre202612311219")
        self.install("0.1.0_p202612260008")

    def masked(self, track, updates):
        return {x[len(self.A):] for x in self.mask(track, updates) if x.startswith(self.A)}

    def test_a_plain_x_y_z_ebuild_without_the_release_marker_is_no_stable_build(self):
        t = {x["track"]: x for x in self.m.tracks_index()}
        self.assertFalse(t["stable"]["available"])
        self.assertFalse(t["testing"]["available"])
        self.assertEqual(t["daily"]["version"], "0.2.0_pre202612311219")
        self.assertEqual(self.m.effective_track("stable", self.m.tracks_index()), "daily")

    def test_the_default_install_gets_the_newest_daily_and_the_template_is_never_offered(self):
        m = self.masked("stable", "in-series")          # the defaults of a new install
        self.assertNotIn("0.2.0_pre202612311219", m)     # the step 0.1 -> 0.2 comes: no release exists, so In-series is not a reason to stop
        self.assertIn("0.1.0", m)                        # and the template is not a downgrade target
        st = self.m.build_status({"track": "stable", "updates": "in-series"})
        self.assertEqual(st["next_version"], "0.2.0_pre202612311219")
        self.assertTrue(st["fallback"])

    def test_what_the_owner_chose_stays_chosen(self):
        self.assertIn("0.2.0_pre202612311219", self.masked("stable", "none"))        # no updates stays no updates
        self.assertIn("0.2.0_pre202612311219", self.masked("daily", "in-series"))    # Daily is a track that exists: the series rule holds
        self.assertNotIn("0.2.0_pre202612311219", self.masked("daily", "all"))

    def test_the_first_real_release_brings_the_normal_rules_back(self):
        self.overlay("0.1.1")                                           # marked: a real release
        m = self.masked("stable", "in-series")
        self.assertIn("0.2.0_pre202612311219", m)                       # Stable exists now: dailies are not on the track
        self.assertNotIn("0.1.1", m)
        self.overlay("0.2.0")
        m = self.masked("stable", "in-series")
        self.assertIn("0.2.0", m)                                       # a new series is a release of another series: In-series holds it
        self.assertNotIn("0.1.1", m)
        self.assertFalse(self.m.build_status({"track": "stable", "updates": "in-series"})["fallback"])

    def test_release_marker_read_from_the_bump_script_format(self):
        self.overlay("0.2.0", extra="# horcrux-release-date: 2026-12-31")
        v = {e["version"]: e for e in self.m.overlay_versions(self.BIN)}
        self.assertEqual(v["0.2.0"]["date"], "2026-12-31")
        self.assertNotIn("0.1.0", v)                                    # the template is hidden from every list
        self.assertIn("0.1.0", {e["version"] for e in self.m.overlay_versions(self.BIN, aliases=True)})

    def test_a_newer_version_and_why_it_is_not_installed_is_said(self):
        def why(track, updates, inst=None):
            st = self.m.build_status({"track": track, "updates": updates})
            return st["pending"], st["notes"]
        p, notes = why("daily", "none")
        self.assertEqual(p["reason"], "updates-none")
        self.assertIn("0.2.0_pre202612311219", p["text"])
        self.assertIn("Updates is None", p["text"])
        self.assertIn(p["text"], notes)
        p, _ = why("daily", "in-series")
        self.assertEqual(p["reason"], "series")
        self.assertIn("Set Updates to All", p["text"])
        p, _ = why("daily", "all")
        self.assertEqual(p["reason"], "next-run")
        # a release exists on Stable: the newer daily is on another track, and the page says which
        self.overlay("0.1.1")
        self.install("0.1.1")
        p, _ = why("stable", "all")
        self.assertEqual(p["reason"], "track")
        self.assertIn("Daily track", p["text"])
        self.assertIn("Stable", p["text"])

    def test_nothing_pending_nothing_said(self):
        self.install("0.2.0_pre202612311219")
        st = self.m.build_status({"track": "stable", "updates": "in-series"})
        self.assertIsNone(st["pending"])


if __name__ == "__main__":
    unittest.main()
