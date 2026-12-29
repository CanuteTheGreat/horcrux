#!/usr/bin/env python3
"""One small file per CI lane: ci/lanes/<group>/<name>.sh (2026-12-27, job ci-hotspot-files).

Why: every branch that added a test lane edited .forgejo/workflows/ci.yml, so the landing train deferred all of them
behind each other (5 of 8 open branches on one file, 1.5-3 h per landing). A lane is now ONE NEW FILE in a directory that
ci.yml already reads; adding one touches no shared file.

Groups (directory name = where the lane runs):
  check       the Check job (linux-any, runs on the light tier too)
  overlay     the Overlay Manifests job (gentoo/ checks that need only python/bash)
  unit        the Unit tests job (after the cargo unit tests; cargo and the built tree are there)
  shard-<s>   Test shard <s> (it, s1..s4: the matrix of test-shards), full tier only, with the built binaries unpacked
A lane file is bash, run from the repo root with the job's environment; it starts with
  # lane: <name>          (must equal the file name without .sh)
  # why: <one line>
Run order: file name order. Every lane of the group runs even when one fails; the step is red when any lane is red.

Commands:
  run-lanes.py run <group>     run the lanes of a group (the CI step)
  run-lanes.py verify          RED when a lane would not be picked up: unknown group dir, shard not in the ci.yml matrix,
                               a file that is not NAME.sh, a header that does not match, an empty lane, or a ci.yml that
                               lacks the step that runs a group. Runs in the Check job, so also on the light tier.
  run-lanes.py list            print group/name for every lane
"""
import os
import re
import subprocess
import sys
import time

ROOT = os.environ.get("LANES_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LANES = "ci/lanes"
WF = ".forgejo/workflows/ci.yml"
# groups that run as one step of an existing job (2026-12-29: overlay and unit added, so a gentoo check or a cargo check is one new file too)
JOB_GROUPS = {"check": "the Check job (linux-any)", "overlay": "the Overlay Manifests job (python/bash only, no Portage)",
              "unit": "the Unit tests job (cargo available, after the unit tests)"}


def groups(root=ROOT):
    d = os.path.join(root, LANES)
    return sorted(g for g in os.listdir(d)) if os.path.isdir(d) else []


def lane_files(group, root=ROOT):
    d = os.path.join(root, LANES, group)
    return sorted(os.listdir(d)) if os.path.isdir(d) else []


def matrix_shards(ci):
    m = re.search(r"\n  test-shards:.*?\n      matrix:\n        shard: \[([^\]]*)\]", ci, re.S)
    return [s.strip() for s in m.group(1).split(",")] if m else []


def verify(root=ROOT):
    """Return the list of problems; empty = every lane file is picked up by exactly the step that runs it."""
    bad = []
    ci = open(os.path.join(root, WF)).read()
    shards = matrix_shards(ci)
    if not shards:
        bad.append("%s: cannot read the test-shards matrix" % WF)
    d = os.path.join(root, LANES)
    if not os.path.isdir(d):
        return bad + ["%s is missing" % LANES]
    for g in groups(root):
        gp = os.path.join(d, g)
        if not os.path.isdir(gp):
            if g == "README.md":
                continue
            bad.append("%s/%s: a file outside a group directory is never run" % (LANES, g))
            continue
        if g in JOB_GROUPS:
            if "run-lanes.py run %s\n" % g not in ci + "\n":
                bad.append("%s has no step `run-lanes.py run %s`: the lanes of %s/%s would not run" % (WF, g, LANES, g))
        elif g.startswith("shard-"):
            if g[6:] not in shards:
                bad.append("%s/%s: shard %r is not in the test-shards matrix %s: its lanes would never run" % (LANES, g, g[6:], shards))
        else:
            bad.append("%s/%s: unknown group (use %s or shard-<s>): its lanes would never run" % (LANES, g, ", ".join(sorted(JOB_GROUPS))))
    if shards and "run-lanes.py run shard-${{ matrix.shard }}" not in ci:
        bad.append("%s has no step `run-lanes.py run shard-${{ matrix.shard }}` in test-shards: shard lanes would not run" % WF)
    for g in groups(root):
        gp = os.path.join(d, g)
        if not os.path.isdir(gp):
            continue
        for f in lane_files(g, root):
            p = "%s/%s/%s" % (LANES, g, f)
            if f == ".gitkeep":
                continue
            if not re.fullmatch(r"[a-z0-9][a-z0-9._-]*\.sh", f):
                bad.append("%s: a lane is NAME.sh (lower case, digits, - _ .): this file would not be run" % p)
                continue
            text = open(os.path.join(gp, f)).read()
            m = re.search(r"^# lane: (\S+)\s*$", text, re.M)
            if not m or m.group(1) != f[:-3]:
                bad.append("%s: header `# lane: %s` is missing or names another lane" % (p, f[:-3]))
            if not re.search(r"^# why: \S", text, re.M):
                bad.append("%s: header `# why: <one line>` is missing" % p)
            body = [l for l in text.splitlines() if l.strip() and not l.lstrip().startswith("#")]
            if not body:
                bad.append("%s: the lane has no command (an empty lane would pass without testing)" % p)
    return bad


def run(group, root=ROOT):
    files = [f for f in lane_files(group, root) if f.endswith(".sh")]
    stray = [f for f in lane_files(group, root) if not f.endswith(".sh") and f != ".gitkeep"]
    failed = ["%s (not a NAME.sh lane file)" % f for f in stray]
    if os.path.isdir(os.path.join(root, LANES)) and group not in groups(root):
        print("::error::no lane group %s" % group)
        return 1
    print("lane group %s: %d lane(s): %s" % (group, len(files), " ".join(f[:-3] for f in files) or "-"), flush=True)
    for f in files:
        name = f[:-3]
        mp = os.path.join(root, "ci/mem-probe.sh")
        if os.path.exists(mp):
            subprocess.run(["bash", mp, "mark", "lane " + name], cwd=root)
        print("::group::lane %s/%s" % (group, name), flush=True)
        t = time.time()
        rc = subprocess.run(["bash", "-e", "-o", "pipefail", os.path.join(root, LANES, group, f)], cwd=root).returncode
        print("::endgroup::", flush=True)
        print("lane %s/%s: %s in %ds" % (group, name, "ok" if rc == 0 else "FAILED rc=%d" % rc, time.time() - t), flush=True)
        if rc:
            print("::error::lane %s/%s failed (rc=%d)" % (group, name, rc))
            failed.append(name)
    if failed:
        print("RED: %d lane(s) of %s failed: %s" % (len(failed), group, ", ".join(failed)))
        return 1
    return 0


def main(argv):
    if argv[:1] == ["verify"]:
        bad = verify()
        for b in bad:
            print("::error::" + b)
        print("lanes: %d group(s), %d problem(s)" % (len(groups()), len(bad)))
        return 1 if bad else 0
    if argv[:1] == ["list"]:
        for g in groups():
            for f in lane_files(g):
                if f.endswith(".sh"):
                    print("%s/%s" % (g, f[:-3]))
        return 0
    if len(argv) == 2 and argv[0] == "run":
        return run(argv[1])
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
