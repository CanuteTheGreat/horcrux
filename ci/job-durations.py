#!/usr/bin/env python3
"""Measure how long each workflow job usually takes (successful runs) and merge it into ci/job-durations.json.

  ci/job-durations.py <repo-name> [--runs 8] [--only ci.yml,rust-ci.yml]     needs FORGEJO_TOKEN (or ~/.ctg/state/forgejo.env)
usual_min = median of the successful runs, best_min = fastest (a quiet host). Hand-written keys (why_not_split, no_guard)
are kept. The lint ci/check-job-caps.py reads the table.
"""
import json
import os
import re
import statistics
import sys
import urllib.request

repo = sys.argv[1]
runs_n = int(sys.argv[sys.argv.index("--runs") + 1]) if "--runs" in sys.argv else 8
only = sys.argv[sys.argv.index("--only") + 1].split(",") if "--only" in sys.argv else None
tok = os.environ.get("FORGEJO_TOKEN")
if not tok:
    for l in open(os.path.expanduser("~/.ctg/state/forgejo.env")):
        if l.startswith("FORGEJO_TOKEN="):
            tok = l.split("=", 1)[1].strip().strip("'\"")
BASE = "https://git.canutethegreat.com"
H = {"Authorization": "token " + tok, "Content-Type": "application/json"}


def call(url, data=None):
    r = urllib.request.Request(url, data=data, headers=H, method="POST" if data else "GET")
    return json.load(urllib.request.urlopen(r, timeout=60))


def secs(s):
    t = 0
    for n, u in re.findall(r"(\d+)([hms])", s or ""):
        t += int(n) * {"h": 3600, "m": 60, "s": 1}[u]
    return t


def job_names(text):
    """{job key: regex of its display name}"""
    res, in_jobs, cur = {}, False, None
    for line in text.split("\n"):
        if re.match(r"^jobs:\s*$", line):
            in_jobs = True
            continue
        m = re.match(r"^  ([A-Za-z0-9_.-]+):\s*(#.*)?$", line) if in_jobs else None
        if m:
            cur = m.group(1)
            res[cur] = re.escape(cur)
        n = re.match(r"^    name:\s*(.+?)\s*$", line) if cur else None
        if n:
            nm = n.group(1).strip("'\"")
            res[cur] = ".*".join(re.escape(p) for p in re.split(r"\$\{\{.*?\}\}", nm))
    return res


out_path = "ci/job-durations.json"
table = json.load(open(out_path)) if os.path.exists(out_path) else {}
for fn in sorted(os.listdir(".forgejo/workflows")):
    if not fn.endswith(".yml") or (only and fn not in only):
        continue
    names = job_names(open(f".forgejo/workflows/{fn}").read())
    runs = call(f"{BASE}/api/v1/repos/CanuteTheGreat/{repo}/actions/runs?workflow_id={fn}&limit=60")
    runs = [r for r in runs.get("workflow_runs", runs) if r.get("status") == "success"][:runs_n]
    samples = {}
    for r in runs:
        try:
            st = call(f"{BASE}/{'CanuteTheGreat'}/{repo}/actions/runs/{r['index_in_repo']}/jobs/0/attempt/1", b'{"logCursors":[]}')
        except Exception as e:  # noqa: BLE001
            print(f"{fn} run {r['index_in_repo']}: {e}", file=sys.stderr)
            continue
        for j in st["state"]["run"]["jobs"]:
            if j["status"] != "success" or not j.get("duration"):
                continue
            for key, rx in names.items():
                if re.fullmatch(rx, j["name"]):
                    samples.setdefault(key, []).append(secs(j["duration"]) / 60)
                    break
    for key, v in samples.items():
        ent = table.setdefault(fn, {}).setdefault(key, {})
        ent.update(usual_min=round(statistics.median(v), 1), best_min=round(min(v), 1), samples=len(v))
    print(f"{fn}: {len(runs)} runs, {len(samples)} jobs measured")
json.dump(table, open(out_path, "w"), indent=1, sort_keys=True)
open(out_path, "a").write("\n")
