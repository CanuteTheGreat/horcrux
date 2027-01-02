"""The payload (ci/payload-publish.sh, .forgejo/workflows/payload-daily.yml): what keeps it from publishing something wrong (2026-12-30)."""
import hashlib
import os
import re
import shutil
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
BIN = os.path.join(ROOT, "gentoo", "app-emulation", "horcrux-bin")
WF = os.path.join(ROOT, ".forgejo", "workflows")


def read(*p):
    with open(os.path.join(ROOT, *p)) as f:
        return f.read()


def put(path, text):
    """write and CLOSE: an unclosed file is three lines of ResourceWarning, and the tarballs here have 4000 files each. The 148000 lines
    took a slow server longer to accept than the job may run, and a finished, green job was counted as red (76613, 76627, 76631)."""
    with open(path, "w") as f:
        f.write(text)


class Wiring(unittest.TestCase):
    def test_the_script_parses_and_says_what_it_does(self):
        self.assertEqual(subprocess.run(["bash", "-n", os.path.join(HERE, "payload-publish.sh")]).returncode, 0)
        r = subprocess.run(["bash", os.path.join(HERE, "payload-publish.sh")], capture_output=True, text=True)
        self.assertEqual(r.returncode, 64)
        self.assertIn("gate", r.stdout)

    def test_a_red_check_publishes_nothing(self):
        w = read(".forgejo", "workflows", "payload-daily.yml")
        self.assertIn("needs: [gate, build-x86_64, build-aarch64, check]", w)   # publish
        self.assertIn("init: [openrc, systemd]", w)
        self.assertIn("max-parallel: 1", w)
        self.assertIn("payload_update.py", w)
        self.assertNotRegex(w, r"(?m)^  push:")   # never on push: schedule + dispatch only
        self.assertRegex(w, r"(?m)^  schedule:")

    def test_only_the_secrets_of_the_release_jobs(self):
        used = set(re.findall(r"secrets\.([A-Z_]+)", read(".forgejo", "workflows", "payload-daily.yml")))
        self.assertEqual(used, {"GH_RELEASE_TOKEN", "RELEASE_SIGNING_KEY", "GITHUB_TOKEN"})
        # the live-iso release jobs use the same two
        iso = read(".forgejo", "workflows", "live-iso-server-openrc-x86_64.yml")
        for s in ("GH_RELEASE_TOKEN", "RELEASE_SIGNING_KEY"):
            self.assertIn("secrets." + s, iso)

    def test_every_binary_the_package_installs_is_built_and_tarred(self):
        d = read("build", "live-iso", "project", "Dockerfile.app")
        for b in ("horcrux", "horcrux-api", "horcrux-relay", "horcrux-helperd"):
            self.assertIn("/cache/target/release/%s" % b, d)
            self.assertIn("usr/bin/%s" % b, d)
        self.assertIn("-p horcrux-helper", d)
        eb = read("gentoo", "app-emulation", "horcrux-bin", "files", "horcrux-bin.ebuild.template")
        # what the ebuild installs conditionally on the tarball having it
        for b in re.findall(r"\[\[ -x \$\{S\}/usr/bin/(horcrux-[a-z]+) \]\]", eb):
            self.assertIn("usr/bin/%s" % b, d, "the ebuild expects %s in the tarball" % b)
        self.assertIn("horcrux-helperd", read("ci", "payload-publish.sh"))

    def test_images_do_not_publish_a_competing_manager_tarball(self):
        b = read("build", "live-iso", "build.sh")
        self.assertRegex(b, r'(?s)GITHUB_REF_TYPE:-\}" = tag \]; then\s+mkdir -p "\$OUT/mgr"')

    def test_the_stamp_rule_never_goes_backwards(self):
        s = read("ci", "payload-publish.sh")
        self.assertIn("never publish older", s)
        self.assertIn("is not newer than what is out", s)   # also checked again right before the first upload
        self.assertIn("Security-Fix", s)
        self.assertIn("sign-artifacts.sh", s)
        self.assertIn("ci.yml", s)


@unittest.skipUnless(shutil.which("zstd") and shutil.which("bash") and shutil.which("python3"), "needs zstd, bash")
class BumpAndEbuild(unittest.TestCase):
    def test_bump_immutable_cuts_a_version_that_pins_its_own_asset(self):
        with tempfile.TemporaryDirectory() as w:
            d = os.path.join(w, "app-emulation", "horcrux-bin")
            os.makedirs(d)
            os.makedirs(os.path.join(d, "files"))
            shutil.copy(os.path.join(BIN, "files", "horcrux-bin.ebuild.template"), os.path.join(d, "files"))
            sx, sa = "a" * 64, "b" * 64
            r = subprocess.run(["bash", os.path.join(BIN, "bump-horcrux-bin.sh"), "--dir", d, "--immutable", "--base", "0.2.0", "--stamp", "202612301710",
                                "--sha256-x86_64", sx, "--sha256-aarch64", sa], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            e = open(os.path.join(d, "horcrux-bin-0.2.0_pre202612301710.ebuild")).read()
            self.assertIn('HORCRUX_MANAGER_IMMUTABLE="1"', e)
            self.assertIn('HORCRUX_MANAGER_SHA256_x86_64="%s"' % sx, e)
            # an older stamp is refused: Portage versions only go up
            r = subprocess.run(["bash", os.path.join(BIN, "bump-horcrux-bin.sh"), "--dir", d, "--immutable", "--base", "0.2.0", "--stamp", "202612290000",
                                "--sha256-x86_64", "c" * 64, "--sha256-aarch64", sa], capture_output=True, text=True)
            self.assertEqual(r.returncode, 2, r.stdout + r.stderr)

    def _src_unpack(self, want, immutable):
        eb = read("gentoo", "app-emulation", "horcrux-bin", "files", "horcrux-bin.ebuild.template")
        m = re.search(r"(?ms)^_tarball_name\(\).*?^src_unpack\(\) \{.*?^\}\n", eb)
        with tempfile.TemporaryDirectory() as w:
            tree = os.path.join(w, "tree")
            for d in ("usr/bin", "usr/share/horcrux/ui"):
                os.makedirs(os.path.join(tree, d))
            for b in ("usr/bin/horcrux-api", "usr/bin/horcrux"):
                put(os.path.join(tree, b), "#!/bin/sh\n")
                os.chmod(os.path.join(tree, b), 0o755)
            tb = os.path.join(w, "t.tar.zst")
            subprocess.run(["tar", "--zstd", "-cf", tb, "-C", tree, "."], check=True)
            real = hashlib.sha256(open(tb, "rb").read()).hexdigest()
            script = f"""set -u
einfo() {{ echo "einfo: $*"; }}; ewarn() {{ echo "ewarn: $*"; }}; die() {{ echo "die: $*"; exit 1; }}
curl() {{ echo "url: ${{@: -1}}"; while [ $# -gt 1 ]; do [ "$1" = -o ] && out=$2; shift; done; cp {tb} "$out"; }}
uname() {{ echo x86_64; }}
PVR=0.2.0_pre202612301710; PV=0.2.0_pre202612301710; EPREFIX={w}/none; T={w}; WORKDIR={w}/work; S=$WORKDIR/root
HORCRUX_MANAGER_SHA256_x86_64={real if want is None else want}
{'HORCRUX_MANAGER_IMMUTABLE=1' if immutable else ''}
HORCRUX_MANAGER_TARBALL=; HORCRUX_MANAGER_URL=
{m.group(0)}
src_unpack
"""
            return subprocess.run(["bash", "-c", script], capture_output=True, text=True)

    def test_a_payload_version_fetches_its_immutable_asset(self):
        r = self._src_unpack(None, True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("/releases/download/daily/horcrux-manager-0.2.0_pre202612301710-x86_64.tar.zst", r.stdout)
        self.assertNotIn("ewarn", r.stdout)

    def test_a_payload_version_refuses_other_bytes(self):
        r = self._src_unpack("0" * 64, True)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("does not match the checksum", r.stdout)

    def test_an_older_cut_still_installs_a_republished_rolling_asset(self):
        r = self._src_unpack("0" * 64, False)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("ewarn: the daily manager tarball was republished", r.stdout)
        self.assertIn("horcrux-manager-daily-x86_64.tar.zst", r.stdout)



CURL_STUB = r"""#!/usr/bin/env python3
# a curl that answers what payload-publish.sh asks for from canned data (no network): GitHub release listing, Forgejo ci runs / run / artifacts
import json, os, sys
a = sys.argv[1:]
url = [x for x in a if x.startswith("http")][0]
out = a[a.index("-o") + 1] if "-o" in a else None
sha = os.environ["STUB_SHA"]
if "/releases/tags/" in url:
    body = {"id": 1, "assets": json.loads(os.environ.get("STUB_ASSETS", "[]"))}
elif "/releases/1/assets" in url:
    body = json.loads(os.environ.get("STUB_ASSETS", "[]"))
elif "workflow_id=ci.yml" in url:
    body = {"workflow_runs": [{"id": 7, "prettyref": "main", "event": "push", "commit_sha": sha}]} if os.environ.get("STUB_CI", "green") == "green" else {"workflow_runs": []}
elif url.endswith("/actions/runs/72256"):
    body = {"prettyref": os.environ.get("STUB_RUN_REF", "main"), "workflow_id": "payload-daily.yml"}
else:
    sys.stderr.write("stub curl: unexpected " + url + "\n"); sys.exit(22)
data = json.dumps(body)
if out:
    open(out, "w").write(data)
else:
    sys.stdout.write(data)
"""


class PublishStep(unittest.TestCase):
    """`payload-publish.sh publish` as a rehearsal: the checkout is the script's ref (NOT the packaged commit), the file list is long, nothing is uploaded."""

    def setUp(self):
        self.t = tempfile.mkdtemp()
        g = lambda *a, cwd=None: subprocess.run(["git", "-c", "user.email=t@t", "-c", "user.name=t", *a], cwd=cwd or self.work, check=True, capture_output=True, text=True).stdout.strip()
        self.g = g
        self.origin = os.path.join(self.t, "origin.git")
        self.work = os.path.join(self.t, "work")
        subprocess.run(["git", "init", "-q", "--bare", "-b", "main", self.origin], check=True)
        os.makedirs(self.work)
        subprocess.run(["git", "init", "-q", "-b", "main", self.work], check=True)
        g("remote", "add", "origin", self.origin)
        os.makedirs(os.path.join(self.work, "ci"))
        os.makedirs(os.path.join(self.work, "build/live-iso/common"))
        shutil.copy(os.path.join(HERE, "payload-publish.sh"), os.path.join(self.work, "ci"))
        shutil.copy(os.path.join(HERE, "payload-paths.txt"), os.path.join(self.work, "ci"))
        shutil.copy(os.path.join(ROOT, "build/live-iso/common/sign-artifacts.sh"), os.path.join(self.work, "build/live-iso/common"))
        os.makedirs(os.path.join(self.work, ".forgejo/workflows"))
        put(os.path.join(self.work, ".forgejo/workflows/bump-horcrux-bin.yml"), "name: x\n")
        put(os.path.join(self.work, "packaged"), "1\n")
        g("add", "-A"); g("commit", "-q", "-m", "packaged commit")
        self.sha = g("rev-parse", "HEAD")
        put(os.path.join(self.work, "later"), "2\n")   # the checkout (script ref) is a LATER commit than the packaged one
        g("add", "-A"); g("commit", "-q", "-m", "later")
        g("push", "-q", "origin", "main")
        # overlay with an older build
        self.ov = os.path.join(self.t, "overlay")
        os.makedirs(os.path.join(self.ov, "app-emulation/horcrux-bin"))
        subprocess.run(["git", "init", "-q", "-b", "main", self.ov], check=True)
        put(os.path.join(self.ov, "app-emulation/horcrux-bin/horcrux-bin-0.2.0_pre202612261742.ebuild"), "x\n")
        g("add", "-A", cwd=self.ov); g("commit", "-q", "-m", "o", cwd=self.ov)
        self.bin = os.path.join(self.t, "bin"); os.makedirs(self.bin)
        with open(os.path.join(self.bin, "curl"), "w") as f:
            f.write(CURL_STUB)
        os.chmod(os.path.join(self.bin, "curl"), 0o755)
        self.dir = os.path.join(self.t, "payload")

    def tearDown(self):
        shutil.rmtree(self.t)

    def tarball(self, name, commit=None, many=4000, drop=None):
        """a manager tarball with a LONG file list (grep -q on it used to close the pipe early) and build-info naming `commit`"""
        root = os.path.join(self.t, "root-" + name)
        shutil.rmtree(root, ignore_errors=True)
        files = ["usr/bin/horcrux", "usr/bin/horcrux-api", "usr/bin/horcrux-relay", "usr/bin/horcrux-helperd", "usr/share/horcrux/ui/index.html"]
        for f in files:
            if f != drop:
                os.makedirs(os.path.dirname(os.path.join(root, f)), exist_ok=True)
                put(os.path.join(root, f), "x")
        os.makedirs(os.path.join(root, "usr/share/horcrux"), exist_ok=True)
        put(os.path.join(root, "usr/share/horcrux/build-info"), "COMMIT=%s\nCHANNEL=daily\n" % (commit or self.sha))
        for i in range(many):
            os.makedirs(os.path.join(root, "usr/share/horcrux/ui/assets"), exist_ok=True)
            put(os.path.join(root, "usr/share/horcrux/ui/assets/f%05d.js" % i), "x")
        os.makedirs(self.dir, exist_ok=True)
        out = os.path.join(self.dir, name)
        subprocess.run("tar -C %s -cf - usr | zstd -q -1 -o %s" % (root, out), shell=True, check=True)

    def publish(self, env=None, rehearse=True):
        e = dict(os.environ, PATH=self.bin + ":" + os.environ["PATH"], PAYLOAD_SHA=self.sha, PAYLOAD_PV="0.2.0_pre202612311219", PAYLOAD_STAMP="202612311219",
                 STUB_SHA=self.sha, OVERLAY_URL="file://" + self.ov, FORGEJO_URL="http://forgejo.invalid", GITHUB_REF="refs/heads/main")
        if rehearse:
            e["PAYLOAD_REHEARSE"] = "yes"
        e.update(env or {})
        for k in ("GH_RELEASE_TOKEN", "RELEASE_SIGNING_KEY"):
            if k not in (env or {}):
                e.pop(k, None)
        return subprocess.run(["bash", "ci/payload-publish.sh", "publish", self.dir], cwd=self.work, env=e, capture_output=True, text=True)

    def good(self):
        for a in ("x86_64", "aarch64"):
            self.tarball("horcrux-payload-src-%s-%s.tar.zst" % (self.sha[:12], a))

    def test_rehearsal_passes_with_a_long_list_and_a_checkout_that_is_not_the_packaged_commit(self):
        self.good()
        self.assertNotEqual(self.g("rev-parse", "HEAD"), self.sha)
        r = self.publish()
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("0.2.0_pre202612311219 from " + self.sha, r.stdout)
        self.assertIn("DRY: gh_upload", r.stdout)
        self.assertNotIn("uploaded", r.stdout)

    def test_a_tarball_of_another_commit_is_refused(self):
        self.tarball("horcrux-payload-src-%s-x86_64.tar.zst" % self.sha[:12], commit="0" * 40)
        self.tarball("horcrux-payload-src-%s-aarch64.tar.zst" % self.sha[:12])
        r = self.publish()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("build-info does not name commit", r.stdout)

    def test_a_tarball_without_the_helper_is_refused(self):
        self.tarball("horcrux-payload-src-%s-x86_64.tar.zst" % self.sha[:12], drop="usr/bin/horcrux-helperd")
        self.tarball("horcrux-payload-src-%s-aarch64.tar.zst" % self.sha[:12])
        r = self.publish()
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("is not a manager tarball", r.stdout)

    def test_a_commit_that_is_not_on_main_or_has_no_green_ci_is_refused(self):
        self.good()
        self.g("checkout", "-q", "-b", "side"); put(os.path.join(self.work, "s"), "s"); self.g("add", "-A"); self.g("commit", "-q", "-m", "side")
        side = self.g("rev-parse", "HEAD")
        r = self.publish({"PAYLOAD_SHA": side, "STUB_SHA": side})
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("not an ancestor of origin/main", r.stdout)
        r = self.publish({"STUB_CI": "red"})
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("no green ci.yml push run", r.stdout)

    def test_a_payload_that_is_not_newer_than_what_is_out_is_refused(self):
        self.good()
        r = self.publish({"PAYLOAD_STAMP": "202612261742", "PAYLOAD_PV": "0.2.0_pre202612261742"})
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("not newer than what is out", r.stdout)

    def test_only_a_run_of_main_may_publish_or_sign(self):
        self.good()
        r = self.publish({"GITHUB_REF": "refs/heads/some-branch", "GH_RELEASE_TOKEN": "x", "RELEASE_SIGNING_KEY": "x"}, rehearse=False)
        self.assertEqual(r.returncode, 1)
        self.assertIn("only done by a run of refs/heads/main", r.stdout)
        self.assertNotIn("signing", r.stdout)

    def test_the_artifact_of_a_run_must_come_from_main(self):
        e = dict(os.environ, PATH=self.bin + ":" + os.environ["PATH"], PAYLOAD_SHA=self.sha, STUB_SHA=self.sha, FORGEJO_URL="http://forgejo.invalid",
                 PAYLOAD_REQUIRE_MAIN="yes", STUB_RUN_REF="payload-publish-fix")
        r = subprocess.run(["bash", "ci/payload-publish.sh", "fetch", "x86_64", self.dir, "72256"], cwd=self.work, env=e, capture_output=True, text=True)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("not a run of payload-daily.yml on main", r.stdout)

    def test_the_publish_job_runs_on_main_only(self):
        w = read(".forgejo", "workflows", "payload-daily.yml")
        job = w[w.index("\n  publish:"):]
        self.assertIn("github.ref == 'refs/heads/main'", job)
        self.assertIn("PAYLOAD_REQUIRE_MAIN", job)
        self.assertIn("fetch-depth: 0", job)


GATE_STUB = r"""#!/usr/bin/env python3
# a curl for `payload-publish.sh gate`: Forgejo ci runs, payload-daily runs, artifact listings and artifact zips from canned data (no network)
import json, os, sys, zipfile
a = sys.argv[1:]
url = [x for x in a if x.startswith("http")][0]
out = a[a.index("-o") + 1] if "-o" in a else None
E = lambda k, d: json.loads(os.environ.get(k, d))
if "/releases/tags/" in url:
    body = {"id": 1, "assets": E("STUB_ASSETS", "[]")}
elif "workflow_id=ci.yml" in url:
    body = {"workflow_runs": [{"id": 7, "prettyref": "main", "event": "push", "commit_sha": os.environ["STUB_SHA"]}]}
elif "workflow_id=payload-daily.yml" in url:
    rs = sorted(E("STUB_RUNS", "[]"), key=lambda r: r["id"], reverse=True)   # newest first, cut at limit= like Forgejo
    lim = int(url.split("limit=")[1].split("&")[0]) if "limit=" in url else len(rs)
    body = {"workflow_runs": rs[:lim]}
elif url.endswith("/artifacts") and "/actions/runs/" in url:
    body = E("STUB_ARTS", "{}").get(url.split("/actions/runs/")[1].split("/")[0], [])
elif url.endswith("/zip") and "/actions/artifacts/" in url:
    names = E("STUB_ZIPS", "{}").get(url.split("/actions/artifacts/")[1].split("/")[0])
    if names is None:
        sys.exit(22)
    with zipfile.ZipFile(out, "w") as z:
        for n in names:
            z.writestr(n, "x")
    sys.exit(0)
elif "/releases/download/" in url and url.endswith(".meta"):
    # GitHub answers a release asset with a redirect: without -L curl writes an empty file and exits 0
    follow = any(x == "--location" or (x.startswith("-") and not x.startswith("--") and "L" in x) for x in a)
    open(out, "w").write(os.environ.get("STUB_META", "") if follow else ""); sys.exit(0)
else:
    sys.stderr.write("stub curl: unexpected " + url + "\n"); sys.exit(22)
data = json.dumps(body)
open(out, "w").write(data) if out else sys.stdout.write(data)
"""


class GateStep(unittest.TestCase):
    """`payload-publish.sh gate` (2026-12-31, runs 73132 / 73371: the same commit and version were built twice, 1-3 h of x86 each):
    an earlier run that holds this commit's payload is reused, a version whose check was red with the same test scripts is not started again,
    and a red run is remembered even after more than 10 later runs of the 15-minute ticks."""
    STAMP = "202612312205"
    PV = "0.2.0_pre" + STAMP

    def setUp(self):
        import json
        self.json = json
        self.t = tempfile.mkdtemp()
        self.work = os.path.join(self.t, "work")
        self.origin = os.path.join(self.t, "origin.git")
        subprocess.run(["git", "init", "-q", "--bare", "-b", "main", self.origin], check=True)
        os.makedirs(self.work)
        subprocess.run(["git", "init", "-q", "-b", "main", self.work], check=True)
        self.env_git = dict(os.environ, GIT_COMMITTER_DATE="2026-12-31T22:05:00+00:00", GIT_AUTHOR_DATE="2026-12-31T22:05:00+00:00")
        self.g("remote", "add", "origin", self.origin)
        for d in ("ci", "build/live-iso/project", "tools/vmtest", "gentoo/app-emulation/horcrux-bin", ".forgejo/workflows"):
            os.makedirs(os.path.join(self.work, d))
        for f in ("payload-publish.sh", "payload-paths.txt", "payload-check-paths.txt", "relkit.py"):
            shutil.copy(os.path.join(HERE, f), os.path.join(self.work, "ci", f))
        # only what the BUILD needs from the payload's commit: NOT tools/vmtest/scenarios/payload_update.py, NOT the workflow
        for f in ("build/live-iso/project/Dockerfile.app", "ci/job-stall-guard.sh", "ci/apt-install.sh", "tools/vmtest/x.py", "gentoo/app-emulation/horcrux-bin/b"):
            put(os.path.join(self.work, f), "1\n")
        shutil.copy(os.path.join(ROOT, "Cargo.toml"), os.path.join(self.work, "Cargo.toml"))   # the real one: the version is read by ci/relkit.py only
        base = subprocess.run(["python3", "-I", os.path.join(HERE, "relkit.py"), "base"], cwd=self.work, capture_output=True, text=True, check=True).stdout.strip()
        self.PV = "%s_pre%s" % (base, self.STAMP)
        self.commit("payload commit")
        self.sha = self.g("rev-parse", "HEAD")
        self.g("push", "-q", "origin", "main")
        self.ov = os.path.join(self.t, "overlay")
        os.makedirs(os.path.join(self.ov, "app-emulation/horcrux-bin"))
        subprocess.run(["git", "init", "-q", "-b", "main", self.ov], check=True)
        put(os.path.join(self.ov, "app-emulation/horcrux-bin/horcrux-bin-0.2.0_pre202612261742.ebuild"), "x\n")
        self.g("add", "-A", cwd=self.ov); self.g("commit", "-q", "-m", "o", cwd=self.ov)
        self.bin = os.path.join(self.t, "bin"); os.makedirs(self.bin)
        with open(os.path.join(self.bin, "curl"), "w") as f:
            f.write(GATE_STUB)
        os.chmod(os.path.join(self.bin, "curl"), 0o755)
        self.out = os.path.join(self.t, "out")

    def tearDown(self):
        shutil.rmtree(self.t)

    def g(self, *a, cwd=None):
        return subprocess.run(["git", "-c", "user.email=t@t", "-c", "user.name=t", *a], cwd=cwd or self.work, check=True, capture_output=True, text=True, env=self.env_git).stdout.strip()

    def commit(self, msg):
        self.g("add", "-A"); self.g("commit", "-q", "-m", msg)

    def gate(self, runs=(), arts=None, zips=None, env=None):
        e = dict(os.environ, PATH=self.bin + ":" + os.environ["PATH"], STUB_SHA=self.sha, OVERLAY_URL="file://" + self.ov, FORGEJO_URL="http://forgejo.invalid",
                 GITHUB_OUTPUT=self.out, STUB_RUNS=self.json.dumps(list(runs)), STUB_ARTS=self.json.dumps(arts or {}), STUB_ZIPS=self.json.dumps(zips or {}))
        e.update(env or {})
        open(self.out, "w").close()
        r = subprocess.run(["bash", "ci/payload-publish.sh", "gate"], cwd=self.work, env=e, capture_output=True, text=True)
        o = dict(l.split("=", 1) for l in open(self.out).read().splitlines() if "=" in l)
        return r, o

    def run_(self, i, status="failure", ref="main", ago_h=30.0):
        import datetime
        t = (datetime.datetime.now().astimezone() - datetime.timedelta(hours=ago_h)).isoformat()
        return dict(id=i, status=status, prettyref=ref, stopped=t, created=t)

    def arts(self, *names_ids):
        return [dict(id=i, name=n, expired=False) for n, i in names_ids]

    def tools(self):
        return self.gate()[1]["tools"]

    # --- at most one payload a day ---------------------------------------------------------------------------------------------------------
    def last_payload(self, hours_ago, meta=True):
        """a payload of the current commit is out since `hours_ago`; main then moves on by a commit that changes the product"""
        import time
        last, pv = self.sha, "0.2.0_pre202612311219"
        put(os.path.join(self.work, "build/live-iso/project/Dockerfile.app"), "2\n")
        self.commit("product change"); self.g("push", "-q", "origin", "main"); self.sha = self.g("rev-parse", "HEAD")
        return {"STUB_ASSETS": self.json.dumps([{"name": "horcrux-payload-%s.meta" % pv, "id": 1}]),
                "STUB_META": "version=%s\ncommit=%s\npublished=%d\n" % (pv, last, time.time() - hours_ago * 3600) if meta else ""}

    def test_a_change_waits_when_the_last_payload_is_recent(self):
        r, o = self.gate(env=self.last_payload(2))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(o["go"], "no", o)
        self.assertIn("only 2 h old", o["reason"])

    def test_a_change_goes_out_after_a_day(self):
        r, o = self.gate(env=self.last_payload(30))
        self.assertEqual(o["go"], "yes", r.stdout + r.stderr)
        self.assertIn("30 h old", o["reason"])

    def test_an_unreadable_meta_is_not_a_first_payload(self):
        r, o = self.gate(env=self.last_payload(2, meta=False))
        self.assertEqual(o["go"], "no", r.stdout + r.stderr)
        self.assertIn("cannot be read", o["reason"])

    # --- reuse -------------------------------------------------------------------------------------------------------------------------------
    def test_a_payload_run_of_the_same_commit_is_reused_not_built_again(self):
        src = lambda a: "horcrux-payload-src-%s-%s.tar.zst" % (self.sha[:12], a)
        r, o = self.gate([self.run_(73132)], {"73132": self.arts(("payload-x86_64", 11), ("payload-aarch64", 12), ("payload-check-openrc", 13))},
                         {"11": [src("x86_64")], "12": [src("aarch64")]})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual((o["go"], o["payload_run"], o["pv"]), ("yes", "73132", self.PV))
        self.assertIn("reusing the payload built by run 73132", o["reason"])

    def test_a_payload_of_another_commit_or_an_incomplete_run_is_not_reused(self):
        src = lambda a, c=None: "horcrux-payload-src-%s-%s.tar.zst" % ((c or self.sha)[:12], a)
        other = "0" * 40
        r, o = self.gate([self.run_(1)], {"1": self.arts(("payload-x86_64", 11), ("payload-aarch64", 12))}, {"11": [src("x86_64", other)], "12": [src("aarch64", other)]})
        self.assertEqual((o["go"], o["payload_run"]), ("yes", ""))
        r, o = self.gate([self.run_(1)], {"1": self.arts(("payload-x86_64", 11))}, {"11": [src("x86_64")]})   # no aarch64 payload
        self.assertEqual(o["payload_run"], "")
        r, o = self.gate([self.run_(1)], {"1": [dict(id=11, name="payload-x86_64", expired=True), dict(id=12, name="payload-aarch64", expired=True)]},
                         {"11": [src("x86_64")], "12": [src("aarch64")]})
        self.assertEqual(o["payload_run"], "")

    def test_only_a_run_of_main_is_reused_unless_the_run_is_a_dry_run(self):
        src = lambda a: "horcrux-payload-src-%s-%s.tar.zst" % (self.sha[:12], a)
        a, z = {"1": self.arts(("payload-x86_64", 11), ("payload-aarch64", 12))}, {"11": [src("x86_64")], "12": [src("aarch64")]}
        self.assertEqual(self.gate([self.run_(1, ref="hotfix/x")], a, z)[1]["payload_run"], "")
        self.assertEqual(self.gate([self.run_(1, ref="hotfix/x")], a, z, {"PAYLOAD_DRY": "yes", "PAYLOAD_SHA_OVERRIDE": self.sha})[1]["payload_run"], "1")

    def test_a_run_named_by_hand_wins(self):
        r, o = self.gate([], env={"PAYLOAD_RUN_INPUT": "73132"})
        self.assertEqual((o["go"], o["payload_run"]), ("yes", "73132"))

    # --- a red check is remembered -----------------------------------------------------------------------------------------------------------------
    def test_a_version_whose_check_was_red_with_the_same_scripts_is_not_started_again(self):
        tools = self.tools()
        red = {"73132": self.arts(("payload-verdict-failure-%s-%s-systemd" % (self.PV, tools), 20))}
        r, o = self.gate([self.run_(73132, ago_h=30)], red)   # 30 h ago: the 6 h wait is over, the memory is not
        self.assertEqual(o["go"], "no", r.stdout)
        self.assertIn("was red with the same test scripts", o["reason"])
        self.assertIn("run 73132", o["reason"])
        self.assertIn("systemd", o["reason"])

    def test_other_scripts_another_version_force_or_a_named_run_start_it_again(self):
        tools = self.tools()
        mk = lambda pv, tl: {"73132": self.arts(("payload-verdict-failure-%s-%s-systemd" % (pv, tl), 20))}
        self.assertEqual(self.gate([self.run_(73132, ago_h=30)], mk(self.PV, "0" * 12))[1]["go"], "yes")             # the check scripts changed
        self.assertEqual(self.gate([self.run_(73132, ago_h=30)], mk("0.2.0_pre202612312000", tools))[1]["go"], "yes")  # another version
        self.assertEqual(self.gate([self.run_(73132, ago_h=30)], mk(self.PV, tools), env={"PAYLOAD_FORCE": "yes"})[1]["go"], "yes")
        self.assertEqual(self.gate([self.run_(73132, ago_h=30)], mk(self.PV, tools), env={"PAYLOAD_RUN_INPUT": "73132"})[1]["go"], "yes")
        self.assertEqual(self.gate([self.run_(73132, ago_h=30)], mk(self.PV, tools), env={"PAYLOAD_DRY": "yes"})[1]["go"], "yes")

    def test_the_scripts_hash_follows_the_check_paths_only(self):
        a = self.tools()
        put(os.path.join(self.work, "tools/vmtest/x.py"), "changed\n"); self.commit("check script")
        b = self.tools()
        open(os.path.join(self.work, "Cargo.toml"), "a").write("# product\n"); self.commit("product")
        self.assertNotEqual(a, b)
        self.assertEqual(b, self.tools())

    # --- the window of the retry wait (73371) ------------------------------------------------------------------------------------------------------
    def test_a_red_run_is_not_forgotten_after_ten_later_ticks(self):
        ticks = [self.run_(73140 + i, status="cancelled", ago_h=1.5) for i in range(12)]
        r, o = self.gate([self.run_(73132, ago_h=1.0)] + ticks)   # 73132 is the 13th run back: the old window (limit=10) did not reach it
        self.assertEqual(o["go"], "no", r.stdout)
        self.assertIn("73132 failed", o["reason"])

    def test_no_wait_after_the_scripts_of_the_check_changed(self):
        tools = self.tools()
        old = {"73132": self.arts(("payload-verdict-failure-0.2.0_pre202612312000-%s-systemd" % ("0" * 12), 20))}
        self.assertEqual(self.gate([self.run_(73132, ago_h=1.0)], old)[1]["go"], "yes")
        same = {"73132": self.arts(("payload-verdict-failure-0.2.0_pre202612312000-%s-systemd" % tools, 20))}
        self.assertEqual(self.gate([self.run_(73132, ago_h=1.0)], same)[1]["go"], "no")

    # --- the payload's commit carries only what the build needs ------------------------------------------------------------------------------------
    def test_the_payload_commit_needs_no_check_scripts(self):
        r, o = self.gate()
        self.assertEqual(o["go"], "yes", r.stdout + r.stderr)
        self.assertFalse(os.path.exists(os.path.join(self.work, "tools/vmtest/scenarios/payload_update.py")))
        os.remove(os.path.join(self.work, "ci/apt-install.sh")); self.commit("drop a build file")
        self.sha = self.g("rev-parse", "HEAD"); self.g("push", "-q", "origin", "main")
        r, o = self.gate()
        self.assertEqual(o["go"], "no")
        self.assertIn("ci/apt-install.sh", o["reason"])


class WorkflowWiring(unittest.TestCase):
    """The check runs the scripts of the workflow's own ref; only the product comes from the payload's commit; nothing is built when a payload exists."""
    w = read(".forgejo", "workflows", "payload-daily.yml")

    def job(self, name):
        i = self.w.index("\n  %s:\n" % name)
        j = self.w.find("\n  build-", i + 5) if name == "gate" else None
        nxt = [self.w.find("\n  %s:\n" % n, i + 5) for n in ("build-x86_64", "build-aarch64", "check", "publish")]
        nxt = [x for x in nxt if x > i]
        return self.w[i:min(nxt) if nxt else len(self.w)]

    def test_the_check_job_checks_out_the_workflows_own_ref_not_the_payload_commit(self):
        check = self.job("check")
        first = check[check.index("actions/checkout@v4"):check.index("Job stall guard")]
        self.assertNotIn("needs.gate.outputs.sha }}\n", first)
        self.assertIn("github.event.inputs.dry == 'yes' && github.event.inputs.sha || ''", first)

    def test_the_build_jobs_still_build_the_payload_commit(self):
        for j in ("build-x86_64", "build-aarch64"):
            b = self.job(j)
            self.assertIn("ref: ${{ needs.gate.outputs.sha }}", b)
            self.assertIn("needs.gate.outputs.payload_run == ''", b)

    def test_the_payload_run_comes_from_the_gate_everywhere(self):
        self.assertNotIn("github.event.inputs.payload_run ==", self.w)
        self.assertNotIn("github.event.inputs.payload_run !=", self.w)
        self.assertIn("payload_run: ${{ steps.g.outputs.payload_run }}", self.w)
        self.assertIn("PAYLOAD_RUN_INPUT: ${{ github.event.inputs.payload_run }}", self.w)
        self.assertIn("fetch x86_64 payload-in ${{ needs.gate.outputs.payload_run }}", self.w)
        self.assertIn("fetch aarch64 /tmp/payload-work ${{ needs.gate.outputs.payload_run }}", self.w)

    def test_the_check_leaves_a_verdict_the_gate_reads(self):
        check = self.job("check")
        self.assertIn("id: inst", check)
        self.assertIn("name: payload-verdict-${{ steps.inst.outcome }}-${{ needs.gate.outputs.pv }}-${{ needs.gate.outputs.tools }}-${{ matrix.init }}", check)
        self.assertIn("payload-verdict-failure-", read("ci", "payload-publish.sh"))
        self.assertIn("payload_update.py", read("ci", "payload-check-paths.txt") + check)
        self.assertIn("tools/vmtest", read("ci", "payload-check-paths.txt"))
        self.assertIn("ci/payload-publish.sh", read("ci", "payload-check-paths.txt"))

    def test_the_workflow_is_valid_yaml(self):
        try:
            import yaml
        except ImportError:
            self.skipTest("no yaml")
        d = yaml.safe_load(self.w)
        self.assertEqual(list(d["jobs"]), ["gate", "build-x86_64", "build-aarch64", "check", "publish"])


if __name__ == "__main__":
    unittest.main()
