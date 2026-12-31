"""site/gating.py: an unreadable GitHub answer must never become "not published" (2026-12-31: anonymous API calls from the shared runner address are
limited to 60 an hour; HTTP 403 turned every systemd row into "coming soon" and failed the claims check on main, run 72561 / patronus deploy-site 72491)."""
import io
import json
import os
import sys
import tempfile
import unittest
import urllib.error
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "..", "site"))
import gating  # noqa: E402

REPO = "horcrux"
ISO = "horcrux-server-openrc-daily-x86_64.iso"
SD = gating.systemd_name(ISO)
CAND = [ISO, ISO + ".sha256", SD, SD + ".sha256"]


def http(code, url="u"):
    return urllib.error.HTTPError(url, code, "x", {}, io.BytesIO(b""))


class FakeNet:
    """urlopen stand-in: api.github.com -> `api` (an exception or a json dict), github.com/.../download/... -> `present` names (404 otherwise) or `down`"""
    def __init__(self, api, present=(), down=False):
        self.api, self.present, self.down, self.calls = api, set(present), down, []

    def __call__(self, req, timeout=None):
        url = req.full_url if hasattr(req, "full_url") else req
        self.calls.append(url)
        if "api.github.com" in url:
            if isinstance(self.api, Exception):
                raise self.api
            return io.BytesIO(json.dumps(self.api).encode())
        if "/releases/download/" in url:
            if self.down:
                raise urllib.error.URLError("no route")
            name = url.rsplit("/", 1)[1]
            if name in self.present:
                return io.BytesIO(b"")
            raise http(404, url)
        raise http(404, url)        # the site's own snapshot: not there


class Gating(unittest.TestCase):
    def setUp(self):
        for d in (gating._API, gating._SNAP, gating.SOURCE, gating.LISTS):
            d.clear()
        self.env = mock.patch.dict(os.environ, {}, clear=False)
        self.env.start()
        for k in ("DL_ASSETS_JSON", "SITE_ASSETS_SOURCE", "SITE_SNAPSHOT_URL", "DL_INFO_JSON"):
            os.environ.pop(k, None)
        self.tmp = tempfile.mkdtemp()
        self.base = os.path.join(self.tmp, "release-snapshot.json")
        json.dump({"saved": "2026-12-30", "releases": {"daily": {"assets": CAND}}}, open(self.base, "w"))
        self.p1 = mock.patch.object(gating, "BASELINE", self.base)
        self.p1.start()

    def tearDown(self):
        self.p1.stop()
        self.env.stop()

    def test_403_then_the_download_links_answer_the_list_is_complete(self):
        net = FakeNet(http(403), present=CAND)
        with mock.patch.object(gating.urllib.request, "urlopen", net):
            a = gating.release_assets(REPO, candidates=CAND)
        self.assertEqual(a, set(CAND))
        self.assertTrue(gating.systemd_listed(ISO, a))
        self.assertEqual(gating.SOURCE["daily"], "probe")

    def test_403_and_a_name_that_is_really_404_stays_absent(self):
        net = FakeNet(http(403), present=[ISO, ISO + ".sha256"])        # the systemd twin is not published
        with mock.patch.object(gating.urllib.request, "urlopen", net):
            a = gating.release_assets(REPO, candidates=CAND)
        self.assertTrue(gating.openrc_listed(ISO, a))
        self.assertFalse(gating.systemd_listed(ISO, a))                  # a true "coming soon" is still possible

    def test_403_and_no_answer_from_the_download_links_keeps_the_last_known_list_and_warns(self):
        net = FakeNet(http(403), down=True)
        err = io.StringIO()
        with mock.patch.object(gating.urllib.request, "urlopen", net), mock.patch("sys.stderr", err):
            a = gating.release_assets(REPO, candidates=CAND)
        self.assertEqual(a, set(CAND))                                    # the committed baseline: systemd stays listed
        self.assertTrue(gating.systemd_listed(ISO, a))
        self.assertIn("keeping the last known list", err.getvalue())
        self.assertEqual(gating.SOURCE["daily"], "baseline")

    def test_an_answer_that_is_not_404_is_never_read_as_absent(self):
        net = FakeNet(http(403))
        orig = net.__call__
        def call(req, timeout=None):
            if "/releases/download/" in req.full_url and req.full_url.endswith(SD):
                raise http(429)                                           # rate limited on one link: the question is open
            return orig(req, timeout)
        net.present = set(CAND)
        with mock.patch.object(gating.urllib.request, "urlopen", call):
            a = gating.release_assets(REPO, candidates=CAND)
        self.assertEqual(a, set(CAND))                                    # fell through to the last known list, not to "no systemd"
        self.assertEqual(gating.SOURCE["daily"], "baseline")

    def test_nothing_known_at_all_is_unknown_not_empty(self):
        os.remove(self.base)
        net = FakeNet(http(403), down=True)
        with mock.patch.object(gating.urllib.request, "urlopen", net), mock.patch("sys.stderr", io.StringIO()):
            a = gating.release_assets(REPO, candidates=CAND)
        self.assertIsNone(a)                                              # build.py shows "availability not checked", never "coming soon"
        self.assertEqual(gating.SOURCE["daily"], "none")

    def test_cache_mode_does_not_touch_github(self):
        os.environ["SITE_ASSETS_SOURCE"] = "cache"
        os.environ["SITE_SNAPSHOT_URL"] = ""
        def boom(*a, **k):
            raise AssertionError("network used in cache mode")
        with mock.patch.object(gating.urllib.request, "urlopen", boom):
            a = gating.release_assets(REPO, candidates=CAND)
            self.assertEqual(gating.image_info(REPO), {})
        self.assertEqual(a, set(CAND))

    def test_the_api_is_asked_once_per_release(self):
        api = {"assets": [{"name": n} for n in CAND]}
        net = FakeNet(api)
        with mock.patch.object(gating.urllib.request, "urlopen", net):
            gating.release_assets(REPO)
            gating.image_info(REPO)
            gating.asset_dates(REPO)
        self.assertEqual(sum("api.github.com" in c for c in net.calls), 1)
        self.assertEqual(gating.SOURCE["daily"], "api")

    def test_snapshot_is_redated_only_by_a_real_read(self):
        os.environ["SITE_SNAPSHOT_URL"] = ""
        with mock.patch.object(gating.urllib.request, "urlopen", FakeNet(http(403), down=True)), mock.patch("sys.stderr", io.StringIO()):
            gating.release_assets(REPO, candidates=CAND)
            kept = json.loads(gating.snapshot_text(REPO))
        self.assertEqual(kept["saved"], "2026-12-30")                     # copied, not re-dated: it ages out
        for d in (gating._API, gating._SNAP, gating.SOURCE, gating.LISTS):
            d.clear()
        with mock.patch.object(gating.urllib.request, "urlopen", FakeNet(http(403), present=CAND)), mock.patch("sys.stderr", io.StringIO()):
            gating.release_assets(REPO, candidates=CAND)
            fresh = json.loads(gating.snapshot_text(REPO))
        self.assertNotEqual(fresh["saved"], "2026-12-30")
        self.assertEqual(sorted(fresh["releases"]["daily"]["assets"]), sorted(CAND))

    def test_a_snapshot_of_the_site_that_is_older_than_14_days_is_not_used(self):
        old = {"saved": "2020-01-01", "releases": {"daily": {"assets": [ISO]}}}
        net = FakeNet(http(403), down=True)
        orig = net.__call__
        def call(req, timeout=None):
            if req.full_url.endswith("release-snapshot.json"):
                return io.BytesIO(json.dumps(old).encode())
            return orig(req, timeout)
        with mock.patch.object(gating.urllib.request, "urlopen", call), mock.patch("sys.stderr", io.StringIO()):
            a = gating.release_assets(REPO, candidates=CAND)
        self.assertEqual(a, set(CAND))                                    # the committed baseline, not the stale site copy

    def test_the_committed_baseline_is_a_snapshot_of_this_repo(self):
        d = json.load(open(os.path.join(HERE, "..", "..", "site", "release-snapshot.json")))
        site = json.load(open(os.path.join(HERE, "..", "..", "site", "site.json")))
        names = set(d["releases"]["daily"]["assets"])
        for _, f in site["isos"]:
            self.assertIn(f, names, "the OpenRC ISO of every row is in the baseline")


if __name__ == "__main__":
    unittest.main()
