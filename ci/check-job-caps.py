#!/usr/bin/env python3
"""Lint: no fixed time cap that can cut a healthy job (Ron 2026-12-24: kill on evidence of no progress, never on a clock).

For every job of every .forgejo/workflows/*.yml:
  * timeout-minutes of 45 up to 169  -> refused: use 170 (the runner's own limit is 3 h) and a stall guard
  * timeout-minutes of 170 or more   -> allowed, but the job needs a stall guard (ci/job-stall-guard.sh or
                                        ci/iso-stall-guard.sh) or an entry "no_guard": "<why>" in ci/job-durations.json
  * timeout-minutes below 45         -> allowed only when ci/job-durations.json records the job's usual duration and the
                                        cap is at least 3 times that (a new fixed cap below 3x is how run 58886 died)
  * a job whose best recorded duration is over 60 min needs "why_not_split": "<reason>" in ci/job-durations.json
`ci/job-durations.py` (re)measures the table from the Forgejo runs. Usage: check-job-caps.py [repo-root]
"""
import json
import os
import re
import sys

root = sys.argv[1] if len(sys.argv) > 1 else "."
wf_dir = os.path.join(root, ".forgejo", "workflows")
table_path = os.path.join(root, "ci", "job-durations.json")
table = json.load(open(table_path)) if os.path.exists(table_path) else {}
MIN_CAP, LONG_CAP, FACTOR, SPLIT_OVER = 45, 170, 3, 60


def jobs_of(text):
    """{job key: (cap or None, job text)} from the 2-space-indented keys under `jobs:` (no YAML library needed)."""
    out, cur, buf, in_jobs = {}, None, [], False
    for line in text.split("\n"):
        if re.match(r"^jobs:\s*$", line):
            in_jobs = True
            continue
        if not in_jobs:
            continue
        if re.match(r"^\S", line) and line.strip() and not line.startswith("#"):
            break
        m = re.match(r"^  ([A-Za-z0-9_.-]+):\s*(#.*)?$", line)
        if m:
            if cur:
                out[cur] = "\n".join(buf)
            cur, buf = m.group(1), []
        elif cur:
            buf.append(line)
    if cur:
        out[cur] = "\n".join(buf)
    res = {}
    for k, body in out.items():
        m = re.search(r"^    timeout-minutes:\s*(\d+)\b", body, re.M)
        res[k] = (int(m.group(1)) if m else None, body)
    return res


bad = []
for fn in sorted(os.listdir(wf_dir)) if os.path.isdir(wf_dir) else []:
    if not fn.endswith(".yml"):
        continue
    for job, (cap, body) in jobs_of(open(os.path.join(wf_dir, fn)).read()).items():
        ent = table.get(fn, {}).get(job, {})
        where = f"{fn}:{job}"
        if ent.get("best_min", 0) > SPLIT_OVER and not ent.get("why_not_split"):
            bad.append(f"{where}: usually {ent['best_min']} min on a quiet host (> {SPLIT_OVER}): split it or record why_not_split in ci/job-durations.json")
        if cap is None:
            continue
        if MIN_CAP <= cap < LONG_CAP:
            bad.append(f"{where}: timeout-minutes {cap}: a fixed cap of {MIN_CAP}..{LONG_CAP - 1} min cuts healthy jobs on a loaded host; use {LONG_CAP} plus a stall guard")
        elif cap >= LONG_CAP:
            if "stall-guard" not in body and not ent.get("no_guard"):
                bad.append(f"{where}: timeout-minutes {cap} without a stall guard step (ci/job-stall-guard.sh start) or a no_guard reason")
        else:
            usual = ent.get("usual_min")
            if usual is None:
                bad.append(f"{where}: timeout-minutes {cap} but no usual duration in ci/job-durations.json (run ci/job-durations.py)")
            elif cap < FACTOR * usual:
                bad.append(f"{where}: timeout-minutes {cap} is below {FACTOR}x the usual {usual} min")
for fn, jobs in table.items():
    if fn.startswith("_"):
        continue
    if not os.path.exists(os.path.join(wf_dir, fn)):
        bad.append(f"ci/job-durations.json names {fn}, which does not exist")
if bad:
    print("check-job-caps: FAIL")
    print("\n".join("  " + b for b in bad))
    sys.exit(1)
print("check-job-caps: PASS")
