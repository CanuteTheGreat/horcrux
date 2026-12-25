#!/usr/bin/env python3
"""Tests for ci/iso-reuse.py against a fake Forgejo API (no network): the refusals and the happy path."""
import http.server, io, json, os, subprocess, sys, tempfile, threading, unittest, zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
SHA = "a" * 40


def zip_bytes(files):
    b = io.BytesIO()
    with zipfile.ZipFile(b, "w") as z:
        for k, v in files.items():
            z.writestr(k, v)
    return b.getvalue()


class H(http.server.BaseHTTPRequestHandler):
    runs = {}
    arts = {}
    blobs = {}

    def log_message(self, *a):
        pass

    def do_GET(self):
        p = self.path
        body = None
        pg = 1
        if "?page=" in p:
            p, pg = p.split("?page=")[0], int(p.split("?page=")[1])
        if p.startswith("/actions/runs/") and p.endswith("/artifacts"):
            rid = p.split("/")[3]
            body = json.dumps(self.arts.get(rid, [])[(pg - 1) * 3:pg * 3]).encode()   # like Forgejo, a page is only a slice (30 there)
        elif p.startswith("/actions/runs/"):
            r = self.runs.get(p.split("/")[3])
            body = json.dumps(r).encode() if r else None
        elif p.startswith("/actions/artifacts/") and p.endswith("/zip"):
            body = self.blobs.get(int(p.split("/")[3]))
        if body is None:
            self.send_response(404); self.end_headers(); return
        self.send_response(200); self.end_headers(); self.wfile.write(body)


def art(i, name, expired=False):
    return {"id": i, "name": name, "expired": expired}


class T(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        good = {"workflow_id": "live-iso-nightly.yml", "prettyref": "main", "trigger_event": "schedule", "commit_sha": SHA}
        H.runs = {"1": good, "2": dict(good, workflow_id="live-iso.yml"), "3": dict(good, prettyref="fix/x"),
                  "4": dict(good, trigger_event="push"), "5": dict(good, commit_sha="abc"), "6": good,
                  "7": dict(good, title="Live ISO reuse of run 1 (server-openrc-x86_64)"), "8": dict(good, title="Live ISO reuse of run 9 (server-openrc-x86_64)"),
                  "9": dict(good, trigger_event="workflow_dispatch", title="Live ISO nightly (all variants)"),
                  "10": dict(good, trigger_event="workflow_dispatch", title="Live ISO nightly (all variants)")}
        ok = zip_bytes({"phase-build.json": json.dumps({"result": "pass"})})
        bad = zip_bytes({"phase-build.json": json.dumps({"result": "fail", "failed_step": "size"})})
        H.arts = {"1": [art(10, "server-openrc-x86_64-handoff"), art(11, "server-openrc-x86_64-p-build"),
                        art(12, "xfce-openrc-x86_64-handoff", True), art(13, "xfce-openrc-x86_64-p-build"),
                        art(14, "kde-openrc-x86_64-handoff"), art(15, "kde-openrc-x86_64-p-build")],
                  "6": [],
                  "7": [art(20, "server-openrc-x86_64-p-t1"), art(21, "server-openrc-x86_64-p-t3"), art(22, "server-openrc-x86_64-p-t4"), art(23, "server-openrc-x86_64-p-t5")],
                  "8": [art(20, "server-openrc-x86_64-p-t1")],
                  "9": [art(20, "server-openrc-x86_64-p-t1"), art(21, "server-openrc-x86_64-p-t3"), art(23, "server-openrc-x86_64-p-t5"), art(24, "server-openrc-x86_64-p-t4")],
                  "10": [art(10, "server-openrc-x86_64-handoff"), art(20, "server-openrc-x86_64-p-t1")]}
        pt = lambda k, r: zip_bytes({f"phase-t{k}.json": json.dumps({"result": r})})
        H.blobs = {20: pt(1, "pass"), 21: pt(3, "pass"), 22: pt(4, "fail"), 23: pt(5, "pass"), 24: pt(4, "pass"), 11: ok, 13: ok, 15: bad, 10: zip_bytes({"handoff.tar": "x"})}
        cls.srv = http.server.HTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=cls.srv.serve_forever, daemon=True).start()
        cls.api = f"http://127.0.0.1:{cls.srv.server_port}"

    @classmethod
    def tearDownClass(cls):
        cls.srv.shutdown()

    def run_(self, *args):
        out = tempfile.NamedTemporaryFile("r", delete=False)
        r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "iso-reuse.py"), *args, "--api", self.api],
                           capture_output=True, text=True, env={"GITHUB_OUTPUT": out.name, "PATH": os.environ["PATH"]})
        return r, open(out.name).read()

    def test_ok_writes_build_sha(self):
        r, o = self.run_("check", "--run", "1", "--only", "server-openrc-x86_64")
        self.assertEqual(r.returncode, 0, r.stderr); self.assertIn(f"reuse_sha={SHA}", o)

    def refused(self, why, *args):
        r, o = self.run_(*args)
        self.assertEqual(r.returncode, 1); self.assertIn("refused", r.stderr); self.assertIn(why, r.stderr); self.assertEqual(o, "")

    def test_other_repo_or_unknown_run(self): self.refused("does not exist in this repository", "check", "--run", "99", "--only", "server-openrc-x86_64")
    def test_not_a_nightly(self): self.refused("not live-iso-nightly.yml", "check", "--run", "2", "--only", "server-openrc-x86_64")
    def test_not_main(self): self.refused("only main nightlies", "check", "--run", "3", "--only", "server-openrc-x86_64")
    def test_not_scheduled(self): self.refused("not a nightly", "check", "--run", "4", "--only", "server-openrc-x86_64")
    def test_bad_sha(self): self.refused("full commit sha", "check", "--run", "5", "--only", "server-openrc-x86_64")
    def test_non_numeric(self): self.refused("not a run id", "check", "--run", "../x", "--only", "server-openrc-x86_64")
    def test_expired(self): self.refused("no unexpired artifact", "check", "--run", "1", "--only", "xfce-openrc-x86_64")
    def test_no_artifacts(self): self.refused("no unexpired artifact", "check", "--run", "6", "--only", "server-openrc-x86_64")
    def test_failed_build_phase(self): self.refused("did not pass", "check", "--run", "1", "--only", "kde-openrc-x86_64")
    def test_needs_only(self): self.refused("give the image", "check", "--run", "1")
    def test_bad_image(self): self.refused("not an image id", "check", "--run", "1", "--only", "../etc")

    def test_handoff_on_a_later_page_is_found(self):
        # run 1 lists 6 artifacts, 3 per page: the kde pair is on page 2 (the real bug: server-openrc-aarch64 was artifact 31 of 31)
        r, o = self.run_("check", "--run", "1", "--only", "xfce-openrc-x86_64,server-openrc-x86_64")
        self.assertEqual(r.returncode, 1); self.assertIn("xfce-openrc-x86_64-handoff", r.stderr)   # expired one still refused
        d = tempfile.mkdtemp()
        r, _ = self.run_("fetch", "--run", "1", "--name", "kde-openrc-x86_64-p-build", "--dest", d)
        self.assertEqual(r.returncode, 0, r.stderr); self.assertTrue(os.path.exists(d + "/phase-build.json"))

    NM = "server-openrc-x86_64=5"

    def test_shards_from_a_reuse_run(self):
        # shard 2 re-run; 1,3,4,5 must be green in run 7 (4 is red there: refused), then shard 4 re-run too: accepted
        self.refused("did not pass", "check", "--run", "1", "--only", "server-openrc-x86_64", "--shards", "2", "--parts-run", "7", "--nshards-map", self.NM)
        r, o = self.run_("check", "--run", "1", "--only", "server-openrc-x86_64", "--shards", "2,4", "--parts-run", "7", "--nshards-map", self.NM)
        self.assertEqual(r.returncode, 0, r.stderr); self.assertIn("reuse_sha=", o)

    def test_parts_of_a_foreign_run_refused(self):
        self.refused("is not a reuse run of run 1", "check", "--run", "1", "--only", "server-openrc-x86_64", "--shards", "2", "--parts-run", "8", "--nshards-map", self.NM)

    def test_legacy_titled_reuse_run_accepted_only_without_own_build(self):
        r, o = self.run_("check", "--run", "1", "--only", "server-openrc-x86_64", "--shards", "2", "--parts-run", "9", "--nshards-map", self.NM)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.refused("is not a reuse run of run 1", "check", "--run", "1", "--only", "server-openrc-x86_64", "--shards", "2", "--parts-run", "10", "--nshards-map", self.NM)

    def test_missing_part_refused(self):
        self.refused("no unexpired artifact", "check", "--run", "1", "--only", "server-openrc-x86_64", "--shards", "2", "--parts-run", "1", "--nshards-map", self.NM)

    def test_fetch_unpacks(self):
        d = tempfile.mkdtemp()
        r, _ = self.run_("fetch", "--run", "1", "--name", "server-openrc-x86_64-handoff", "--dest", d + "/handoff")
        self.assertEqual(r.returncode, 0, r.stderr); self.assertTrue(os.path.exists(d + "/handoff/handoff.tar"))


if __name__ == "__main__":
    unittest.main()
