import os
import tempfile
import threading
import time
import unittest

from vmtest import imgstore


def mk(tmp):
    return imgstore.Store(directory=os.path.join(tmp, "store"))


def writer(counter, data=b"disk" * 1000):
    def build(paths):
        counter.append(1)
        for nm, p in paths.items():
            with open(p, "wb") as f:
                f.write(data if nm == "qcow2" else b"KEY")
    return build


class ImgStoreTest(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.TemporaryDirectory()
        self.tmp = self.t.name
        os.environ["VMT_IMG_MIN_FREE_GB"] = "0"
        os.environ.pop("VMT_IMG_FRESH", None)
        os.environ.pop("VMT_IMG_PEERS", None)

    def tearDown(self):
        self.t.cleanup()

    def test_key_is_stable_and_depends_on_every_input(self):
        a = imgstore.key_of("A", {"image": "sha256:1", "recipe": {"r.py": "x"}})
        self.assertEqual(a, imgstore.key_of("A", {"recipe": {"r.py": "x"}, "image": "sha256:1"}))
        self.assertNotEqual(a, imgstore.key_of("A", {"image": "sha256:2", "recipe": {"r.py": "x"}}))
        self.assertNotEqual(a, imgstore.key_of("A", {"image": "sha256:1", "recipe": {"r.py": "y"}}))
        self.assertTrue(a.startswith("A-"))

    def test_miss_builds_once_then_hits(self):
        st, n = mk(self.tmp), []
        p1, how1 = imgstore.ensure("A", "lin", {"i": 1}, writer(n), os.path.join(self.tmp, "o1"), store=st)
        p2, how2 = imgstore.ensure("A", "lin", {"i": 1}, writer(n), os.path.join(self.tmp, "o2"), store=st)
        self.assertEqual((how1, how2, len(n)), ("built", "hit", 1))
        self.assertEqual(open(p2["qcow2"], "rb").read(), b"disk" * 1000)
        self.assertEqual(open(p2["key"], "rb").read(), b"KEY")

    def test_new_key_of_a_lineage_replaces_the_old_one(self):
        st, n = mk(self.tmp), []
        imgstore.ensure("A", "lin", {"i": 1}, writer(n), os.path.join(self.tmp, "o"), store=st)
        imgstore.ensure("A", "other", {"i": 1}, writer(n), os.path.join(self.tmp, "o"), store=st)
        imgstore.ensure("A", "lin", {"i": 2}, writer(n), os.path.join(self.tmp, "o"), store=st)
        lin = sorted(e["lineage"] for e in st.entries())
        self.assertEqual(lin, ["lin", "other"])

    def test_two_jobs_one_builds_the_other_waits(self):
        st, n, res = mk(self.tmp), [], []
        building, release = threading.Event(), threading.Event()

        def slow(paths):
            n.append(1)
            building.set()
            release.wait(30)
            writer([])(paths)

        def job(i):
            res.append(imgstore.ensure("A", "lin", {"i": 1}, slow, os.path.join(self.tmp, f"o{i}"), store=st)[1])
        os.environ["VMT_IMG_POLL_S"] = "0.1"                   # poll fast
        try:
            a = threading.Thread(target=job, args=(0,))
            a.start()
            self.assertTrue(building.wait(30))                 # A holds the lock and is building
            b = threading.Thread(target=job, args=(1,))
            b.start()
            time.sleep(1)                                      # B is waiting on the lock
            release.set()
            a.join(60)
            b.join(60)
        finally:
            os.environ.pop("VMT_IMG_POLL_S", None)
        self.assertEqual(len(n), 1)
        self.assertEqual(sorted(res), ["built", "hit"])

    def test_a_copy_out_of_the_store_has_a_private_key(self):
        # run 73159 (2026-12-31): the key came out of the store as 0644, ssh ignores such a key, every case was "ssh not reachable" for 108 minutes
        st, n = mk(self.tmp), []
        imgstore.ensure("A", "lin", {"i": 1}, writer(n), os.path.join(self.tmp, "o1"), store=st)
        p, how = imgstore.ensure("A", "lin", {"i": 1}, writer(n), os.path.join(self.tmp, "o2"), store=st)
        self.assertEqual(how, "hit")
        self.assertEqual(os.stat(p["key"]).st_mode & 0o777, 0o600)
        self.assertEqual(os.stat(p["qcow2"]).st_mode & 0o777, 0o644)

    def test_ssh_channel_makes_its_key_private(self):
        from vmtest import guest
        k = os.path.join(self.tmp, "k")
        open(k, "w").write("x")
        os.chmod(k, 0o644)
        guest.SshChannel(1, k)
        self.assertEqual(os.stat(k).st_mode & 0o777, 0o600)

    def test_dead_builder_lock_is_taken_over(self):
        st = mk(self.tmp)
        st.usable()
        d = os.path.join(st.dir, "locks", "k.d")
        os.makedirs(d)
        open(os.path.join(d, "hb"), "w").close()
        old = time.time() - 3600
        os.utime(os.path.join(d, "hb"), (old, old))
        with st.lock("k", wait_s=5):
            pass
        self.assertFalse(os.path.exists(d))

    def test_fresh_run_ignores_the_store_and_writes(self):
        st, n = mk(self.tmp), []
        imgstore.ensure("A", "lin", {"i": 1}, writer(n), os.path.join(self.tmp, "o1"), store=st)
        _, how = imgstore.ensure("A", "lin", {"i": 1}, writer(n, b"newer" * 100), os.path.join(self.tmp, "o2"), store=st, fresh=True)
        self.assertEqual((how, len(n)), ("built-fresh", 2))
        p, how = imgstore.ensure("A", "lin", {"i": 1}, writer(n), os.path.join(self.tmp, "o3"), store=st)
        self.assertEqual((how, open(p["qcow2"], "rb").read()), ("hit", b"newer" * 100))

    def test_not_stored_when_the_disk_is_short(self):
        os.environ["VMT_IMG_MIN_FREE_GB"] = "100000000"
        st, n = mk(self.tmp), []
        _, how = imgstore.ensure("A", "lin", {"i": 1}, writer(n), os.path.join(self.tmp, "o"), store=st)
        self.assertEqual(how, "built-unstored")
        self.assertEqual(st.entries(), [])

    def test_build_that_writes_nothing_is_an_error_and_stores_nothing(self):
        st = mk(self.tmp)
        with self.assertRaises(RuntimeError):
            imgstore.ensure("A", "lin", {"i": 1}, lambda p: open(p["qcow2"], "wb").close(), os.path.join(self.tmp, "o"), store=st)
        self.assertEqual(st.entries(), [])

    def test_cap_and_age(self):
        st, n = mk(self.tmp), []
        for i, lin in enumerate(("a", "b", "c")):
            imgstore.ensure("A", lin, {"i": i}, writer(n, b"x" * (1 << 20)), os.path.join(self.tmp, "o"), store=st)
            time.sleep(1.1)
        gone = st.prune(max_gb=2.5 / 1024, keep=set())        # 2.5 MB: the oldest goes
        self.assertEqual(len(gone), 1)
        old = time.time() - 9 * 86400
        for e in st.entries():
            os.utime(os.path.join(st.dir, e["key"] + ".qcow2"), (old, old))
        self.assertEqual(len(st.prune(max_days=4, keep=set())), 2)

    def test_url_identity_prefers_the_pinned_sha(self):
        self.assertEqual(imgstore.url_identity("http://x/y", "abc"), "sha256:abc")


if __name__ == "__main__":
    unittest.main()
