#!/usr/bin/env python3
"""first-red.py: a matrix leg that has not started yet does not start when the legs that finished before it failed for a reason that hits every leg.

THE RULE (PM/Ron 2027-01-02: "no wasted slot time after the first red"; a run that is red by chance in one leg must still show the others):
  1. The SIGNATURE of a failed leg is (the first fatal step, its message): the first step of the leg's result.json (the stage builders' result.json first, in
     stage order, then the leg's own) that is neither ok nor advisory, with the message cut to 160 characters and the parts that change from leg to leg
     (numbers, hex ids, paths under /tmp and /var/lib, times) replaced. A leg that failed without a result.json (lost runner, no artifact) has NO signature.
  2. A leg about to start looks at the legs of its own run that are FINISHED. It does not start when
       * at least MIN_LEGS (2) of them failed with the SAME signature, and
       * none of the finished legs PASSED (a leg that went green through that step proves the step is not broken for every leg).
     Two independent legs failing in the same step with the same message is the evidence that the cause is not in the leg (the image, the package
     index, the binhost, the code under test). One failed leg never stops anything: that is a red by chance or a problem of that leg, and the
     others must run and show their results. Unknown is never a reason to skip (no signature, no artifact, API error = the leg starts).
  3. A leg that does not start says so in its RESULT line (`RESULT: SKIPPED first red: <step> in <legs>`), it takes no slot time (the step is the first one
     of the job), and it never counts as a pass for the rule above. The run is red anyway, because of the legs that failed.
  4. It only looks at legs that are FINISHED when it starts: the legs that run at the same time as the first red finish what they do (they may find
     another cause), and every leg that starts after the second same red does not start.
Usage (first step of a leg job): first-red.py --prefix 'Migrate (' --artifact-prefix migrate- [--min-legs 2]
env: GITHUB_RUN_ID GITHUB_REPOSITORY GITHUB_API_URL GH_TOKEN GITHUB_OUTPUT. Writes skip=true|false and why=... to $GITHUB_OUTPUT. Fails OPEN."""
import argparse
import io
import json
import os
import re
import sys
import urllib.request
import zipfile


def normalize(msg):
    m = str(msg or "").lower()
    m = re.sub(r"/(?:tmp|var/lib|var/tmp|root)/[^\s\"',;)]*", "/P", m)
    m = re.sub(r"\b[0-9a-f]{8,}\b", "H", m)
    m = re.sub(r"\d+", "N", m)
    m = re.sub(r"\s+", " ", m).strip()
    return m[:160]


def signature(results):
    """`results` = the result.json dicts of one leg in the order they ran (stage builders first). -> (step, message) of the first fatal step, or None"""
    for r in results:
        for s in r.get("steps", []):
            if not s.get("ok") and not s.get("advisory"):
                return (str(s.get("step")), normalize(s.get("detail")))
        if not r.get("ok"):
            return ("error", normalize(r.get("error")))
    return None


def decide(legs, min_legs=2):
    """legs: [{name, status: success|failure|..., results: [result.json dicts] or None}] of the run, the leg that asks NOT included.
    -> (skip, why)"""
    done = [l for l in legs if l["status"] in ("success", "failure")]
    passed = [l["name"] for l in done if l["status"] == "success" and l.get("results") and all(r.get("ok") for r in l["results"])]
    groups = {}
    for l in done:
        if l["status"] == "failure" and l.get("results"):
            sig = signature(l["results"])
            if sig:
                groups.setdefault(sig, []).append(l["name"])
    common = {s: names for s, names in groups.items() if len(names) >= min_legs}
    if not common:
        return False, "no failure shared by %d finished legs" % min_legs
    if passed:
        return False, "the same step failed in %s but %s passed: not a cause that hits every leg" % (sorted(common.values())[0], passed)
    sig, names = sorted(common.items(), key=lambda kv: -len(kv[1]))[0]
    return True, f"first red: {sig[0]} in {', '.join(sorted(names))}: {sig[1][:100]}"


# ---- the run's legs from Forgejo (jobs + artifacts) --------------------------------------------------------------------------
def api(path, tok, raw=False):
    base = os.environ.get("GITHUB_API_URL", "https://git.canutethegreat.com/api/v1").rstrip("/")
    u = path if path.startswith("http") else f"{base}/repos/{os.environ['GITHUB_REPOSITORY']}{path}"
    # download-allow: the Forgejo API of this repository (run metadata, artifact zips read with the job token): data that is parsed, never installed or run
    data = urllib.request.urlopen(urllib.request.Request(u, headers={"Authorization": "token " + tok, "Accept": "application/json"}), timeout=60).read()
    return data if raw else json.loads(data)


def results_of(zip_bytes):
    """the result.json files of a leg's artifact in the order they ran: stage builders (stage-A, stage-B, ...) first, the leg's own last"""
    zf = zipfile.ZipFile(io.BytesIO(zip_bytes))
    names = [n for n in zf.namelist() if n.endswith("result.json")]
    names.sort(key=lambda n: (0 if "/stage-" in n else 1, n))
    return [json.loads(zf.read(n)) for n in names]


def fetch_legs(run, tok, prefix, artifact_prefix, me):
    jobs = api(f"/actions/runs/{run}/jobs", tok)
    jobs = jobs if isinstance(jobs, list) else jobs.get("jobs", [])
    arts = api(f"/actions/runs/{run}/artifacts", tok)
    arts = arts if isinstance(arts, list) else arts.get("artifacts", [])
    legs = []
    for j in jobs:
        nm = j.get("name", "")
        if not (nm.startswith(prefix) and nm.endswith(")")):
            continue
        leg = nm[len(prefix):-1]
        if leg == me:
            continue
        item = {"name": leg, "status": j.get("status"), "results": None}
        if item["status"] in ("success", "failure"):
            a = next((x for x in arts if x["name"] == artifact_prefix + leg and not x.get("expired")), None)
            if a:
                try:
                    item["results"] = results_of(api(a["archive_download_url"], tok, raw=True))
                except Exception as e:
                    print(f"first-red: artifact of {leg}: {e}")
        legs.append(item)
    return legs


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--prefix", required=True, help="job name up to the leg name, e.g. 'Migrate ('")
    ap.add_argument("--artifact-prefix", required=True)
    ap.add_argument("--me", required=True, help="this leg's name")
    ap.add_argument("--min-legs", type=int, default=2)
    a = ap.parse_args(argv)
    skip, why = False, "no decision (error): the leg starts"
    try:
        skip, why = decide(fetch_legs(os.environ["GITHUB_RUN_ID"], os.environ["GH_TOKEN"], a.prefix, a.artifact_prefix, a.me), a.min_legs)
    except Exception as e:                      # fails open
        print(f"first-red: {e}")
    print(f"first-red: skip={str(skip).lower()} ({why})")
    if os.environ.get("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a") as f:
            f.write(f"skip={str(skip).lower()}\nwhy={why}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
