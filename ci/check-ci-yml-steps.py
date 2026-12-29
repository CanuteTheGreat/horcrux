#!/usr/bin/env python3
"""RED when a change adds a step to a ci.yml job that already has a lane group, or adds a whole job (2026-12-29).

Why: every new check that was added to .forgejo/workflows/ci.yml made the landing train defer all other branches that touched
it (ci.yml: 60 waits, 39 branch-hours in 3 days, mostly "new step"/"new job"). A check is one new file in ci/lanes/<group>/ now
(see ci/lanes/README.md); ci.yml stays untouched. Editing an existing step, or a job that has no lane group, is fine.
Escape hatch (a change that really must add a step or a job, e.g. a new lane group): `[ci-yml-step-ok]` in a commit message of the range.
Compares ci.yml of HEAD with the merge-base with origin/main (fetched here, depth-limited). No base (no network, shallow) = ok, never a false red.
"""
import os, re, subprocess, sys

WF = ".forgejo/workflows/ci.yml"
LANE_JOBS = {"check", "overlay-manifests", "unit", "test-shards"}
OK = "[ci-yml-step-ok]"


def steps_by_job(text):
    """{job: {step key: count}} from the text (no yaml library in the job image); a step key is the first line of the step."""
    jobs, job, in_jobs = {}, None, False
    for l in text.split("\n"):
        if re.match(r"^jobs:\s*$", l):
            in_jobs = True
            continue
        if not in_jobs:
            continue
        m = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", l)
        if m:
            job = m.group(1)
            jobs.setdefault(job, {})
            continue
        if job and re.match(r"^      - ", l):
            k = re.sub(r"\s+", " ", l.strip())
            jobs[job][k] = jobs[job].get(k, 0) + 1
    return jobs


def problems(old, new):
    o, n = steps_by_job(old), steps_by_job(new)
    bad = []
    for job in sorted(n):
        if job not in o:
            bad.append("new job `%s` in %s: a check that fits a lane group is a file in ci/lanes/<group>/ instead" % (job, WF))
            continue
        if job not in LANE_JOBS:
            continue
        for k, c in n[job].items():
            if c > o[job].get(k, 0):
                bad.append("job `%s` gets a new step `%s` in %s: add ci/lanes/%s/NAME.sh instead (see ci/lanes/README.md)"
                           % (job, k[:70], WF, {"check": "check", "overlay-manifests": "overlay", "unit": "unit", "test-shards": "shard-<s>"}[job]))
    return bad


def git(*a):
    r = subprocess.run(("git",) + a, capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else None


def main():
    if not os.path.exists(WF):
        return 0
    subprocess.run(["git", "fetch", "-q", "--depth=300", "origin", "main"], capture_output=True, timeout=120)
    base = git("merge-base", "HEAD", "FETCH_HEAD")
    if not base or not base.strip():
        print("check-ci-yml-steps: no merge-base with origin/main here, skipped")
        return 0
    base = base.strip()
    if git("rev-parse", "HEAD").strip() == base:
        print("check-ci-yml-steps: HEAD is on main, nothing to compare")
        return 0
    old = git("show", "%s:%s" % (base, WF))
    if old is None:
        return 0
    if OK in (git("log", "--format=%B", "%s..HEAD" % base) or ""):
        print("check-ci-yml-steps: %s in a commit message, not checked" % OK)
        return 0
    bad = problems(old, open(WF).read())
    for b in bad:
        print("::error::" + b)
    print("check-ci-yml-steps: %d problem(s)" % len(bad))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
