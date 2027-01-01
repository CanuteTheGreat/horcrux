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
                open(os.path.join(tree, b), "w").write("#!/bin/sh\n")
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
        open(os.path.join(self.work, ".forgejo/workflows/bump-horcrux-bin.yml"), "w").write("name: x\n")
        open(os.path.join(self.work, "packaged"), "w").write("1\n")
        g("add", "-A"); g("commit", "-q", "-m", "packaged commit")
        self.sha = g("rev-parse", "HEAD")
        open(os.path.join(self.work, "later"), "w").write("2\n")   # the checkout (script ref) is a LATER commit than the packaged one
        g("add", "-A"); g("commit", "-q", "-m", "later")
        g("push", "-q", "origin", "main")
        # overlay with an older build
        self.ov = os.path.join(self.t, "overlay")
        os.makedirs(os.path.join(self.ov, "app-emulation/horcrux-bin"))
        subprocess.run(["git", "init", "-q", "-b", "main", self.ov], check=True)
        open(os.path.join(self.ov, "app-emulation/horcrux-bin/horcrux-bin-0.2.0_pre202612261742.ebuild"), "w").write("x\n")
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
                open(os.path.join(root, f), "w").write("x")
        os.makedirs(os.path.join(root, "usr/share/horcrux"), exist_ok=True)
        open(os.path.join(root, "usr/share/horcrux/build-info"), "w").write("COMMIT=%s\nCHANNEL=daily\n" % (commit or self.sha))
        for i in range(many):
            os.makedirs(os.path.join(root, "usr/share/horcrux/ui/assets"), exist_ok=True)
            open(os.path.join(root, "usr/share/horcrux/ui/assets/f%05d.js" % i), "w").write("x")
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
        self.g("checkout", "-q", "-b", "side"); open(os.path.join(self.work, "s"), "w").write("s"); self.g("add", "-A"); self.g("commit", "-q", "-m", "side")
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


if __name__ == "__main__":
    unittest.main()
