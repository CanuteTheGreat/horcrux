"""JustTheTip driver: there is no server and no account, the other side of the phone is nothing.
up() returns an empty env (plus the build's R8 guard result when the run has a bundle); command() maps a scenario kind to
the script in jtt/. The scenarios clean up after themselves; whatever they miss is put back by the lane's restore
(packages in pkgs, radios, night mode, display, new top-level files in /sdcard and /data/local/tmp)."""
import os
import subprocess
import sys

import lane as L

JTT = os.path.join(L.HERE, "jtt")


def up(ctx):
    env = {}
    job = ctx["job"]
    if job.get("bundle") and job.get("kind") == "main":
        # the build's check-release-dex.py --require result (2.2.1 R8/WorkManager guard) travels with the bundle
        dst = f"{ctx['out']}/dex-check"
        r = subprocess.run(["scp", "-q", "-o", "BatchMode=yes", f"{L.NODE_HOST}:{job['bundle']}/dex-check.txt", dst + ".txt"], capture_output=True)
        r2 = subprocess.run(["ssh", "-o", "BatchMode=yes", L.NODE_HOST, f"cat {job['bundle']}/dex-check.rc"], capture_output=True, text=True)
        if r.returncode == 0 and r2.returncode == 0:
            env["JTT_DEXCHECK_TXT"] = dst + ".txt"
            env["JTT_DEXCHECK_RC"] = r2.stdout.strip()
    return env


def command(ctx, sc, env):
    kind = sc["kind"]
    if kind == "release-launch":
        return ["bash", f"{JTT}/release_launch.sh"], env
    if kind == "instrumented":
        env["JTT_MIN_TESTS"] = str(sc.get("min_tests", 1))
        return ["bash", f"{JTT}/instrumented.sh"], env
    raise L.Infra(f"unknown scenario kind {kind}")


def down(ctx):
    pass
