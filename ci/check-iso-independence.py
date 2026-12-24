#!/usr/bin/env python3
"""A variant that passes must publish even when another variant fails; a variant whose own tests fail must not publish.

Static check of the generated nightly (live-iso-nightly.yml), run by iso-guard:
  1. every iso_* job starts its `if:` with !cancelled() / always(): a red job earlier in a runner-lane chain (needs:) never skips the next one;
  2. no `if:` reads the result/outputs of ANOTHER image's job;
  3. a job may `needs` another image's job only as a lane predecessor (the chain that limits runner slots: its BUILD job, or the
     whole-image job on Patronus), never another image's test shards or publish job.
Exit 1 with the list when violated.
"""
import re
import sys

import yaml

wf = yaml.safe_load(open(".forgejo/workflows/live-iso-nightly.yml"))
jobs = wf["jobs"]
bad = []
isos = [j for j in jobs if j.startswith("iso_")]


def base(j):
    return re.sub(r"_(build|publish|t\d+)$", "", j)


for j in isos:
    cond = str(jobs[j].get("if", ""))
    need = jobs[j].get("needs", [])
    need = [need] if isinstance(need, str) else list(need)
    body = re.sub(r"^\$\{\{\s*|\s*\}\}$", "", cond.strip())
    if not (body.startswith("!cancelled()") or body.startswith("always()")):
        bad.append(f"{j}: `if:` must start with !cancelled() or always() (a failed upstream job would skip it): {cond[:80]}")
    mine = base(j)
    for m in re.finditer(r"needs\.(iso_[a-z0-9_]+?)\.(?:result|outputs)", cond):
        if base(m.group(1)) != mine:
            bad.append(f"{j}: `if:` depends on another image's job {m.group(1)}")
    for n in need:
        if n.startswith("iso_") and base(n) != mine and (n.endswith("_publish") or re.search(r"_t\d+$", n)):
            bad.append(f"{j}: needs {n}: another image's tests/publish must never gate this one")
print("iso nightly independence: %d jobs, %d problem(s)" % (len(isos), len(bad)))
for b in bad:
    print("  " + b)
sys.exit(1 if bad else 0)
