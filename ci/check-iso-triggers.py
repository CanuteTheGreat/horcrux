#!/usr/bin/env python3
"""check-iso-triggers.py: the 'image builds are collected, one build of the set per week' policy as a test (Ron 2026-12-07, tightened 2026-12-26).
 - exactly ONE workflow has a cron among the ISO workflows: live-iso-nightly.yml, ONCE A WEEK (a weekday, not `*`), building main HEAD, and only the images
   whose inputs changed (its gate job runs ci/iso-plan.py; every build job is conditioned on the plan's build_ids);
 - every per-variant live-iso-<img>.yml triggers ONLY on workflow_dispatch (no push of any kind, no tag, no PR, no schedule, no paths) and guards its build with iso-plan.py;
 - the nightly covers every per-variant file (a new variant must be added to the nightly, else it would never be built daily);
 - the nightly has the no-stacking gate, the stall guard and no hard wall-clock cap below 1440 min;
 - no other workflow outside the ISO set builds an ISO per push: any file mentioning ci-run.sh/build-iso.sh with push.branches/pull_request.
Usage: check-iso-triggers.py [workflows-dir]   exit 1 on a violation."""
import glob, os, re, sys
try:
    import yaml
except ImportError:
    yaml = None
WF = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".forgejo", "workflows")
bad = []

def on_of(path):
    d = yaml.safe_load(open(path))
    on = d.get(True, d.get("on"))      # PyYAML reads the key `on` as True
    return d, (on if isinstance(on, dict) else {x: {} for x in ([on] if isinstance(on, str) else on)})

per = sorted(glob.glob(os.path.join(WF, "live-iso-*-*-*.yml")))
nightly = os.path.join(WF, "live-iso-nightly.yml")
if yaml is None:
    print("PyYAML missing: install python3-yaml"); sys.exit(2)
for f in per:
    d, on = on_of(f); n = os.path.basename(f)
    if "schedule" in on: bad.append(f"{n}: has a schedule (only live-iso-nightly.yml may)")
    if "pull_request" in on: bad.append(f"{n}: builds on pull_request")
    for m in re.finditer(r"timeout-minutes:\s*(\d+)", open(f).read()):
        if int(m.group(1)) < 1440: bad.append(f"{n}: wall-clock cap timeout-minutes: {m.group(1)} (no fixed total limit: stalls are caught by iso-stall-guard.sh / common/stallguard.py)")
    p = on.get("push") or {}
    if "branches" in p or "paths" in p: bad.append(f"{n}: push builds branches/paths (only tags: ['v*'])")
    if "push" in on: bad.append(f"{n}: a push/tag trigger starts an image build per change (images are collected: weekly build only)")
    if "iso-plan.py gate" not in open(f).read(): bad.append(f"{n}: the build step has no ci/iso-plan.py guard (a manual run is a dry test of one variant or an urgent fix only)")
    if "workflow_dispatch" not in on: bad.append(f"{n}: no workflow_dispatch (manual build)")
    if re.search(r"\|\s*grep -q", open(f).read()): bad.append(f"{n}: '| grep -q' is forbidden by the CI lint (SIGPIPE under pipefail)")
if not os.path.exists(nightly):
    bad.append("live-iso-nightly.yml missing")
else:
    d, on = on_of(nightly); t = open(nightly).read()
    sch = on.get("schedule") or []
    if len(sch) != 1: bad.append(f"nightly: needs exactly one cron, has {len(sch)}")
    elif not re.fullmatch(r"\d+ \d+ \* \* [0-6]", sch[0]["cron"].strip()): bad.append(f"nightly: cron must be once a WEEK (m h * * <weekday>), got {sch[0]['cron']}")
    if set(on) - {"schedule", "workflow_dispatch"}: bad.append(f"nightly: only schedule + workflow_dispatch allowed, has {sorted(on)}")
    for f in per:
        img = os.path.basename(f)[len("live-iso-"):-4]
        if f"Nightly ISO build ({img})" not in t or f"Nightly ISO publish ({img})" not in t: bad.append(f"nightly does not build {img}")
    if "iso-nightly-gate.sh gate" not in t: bad.append("nightly: no no-stacking gate job")
    if "ci/iso-plan.py gate" not in t: bad.append("nightly: the gate job does not run ci/iso-plan.py (a build without a change would run)")
    nb = len(re.findall(r"name: Nightly ISO build \(", t))
    if nb == 0 or t.count("needs.gate.outputs.build_ids") < nb: bad.append("nightly: a build job is not conditioned on the plan's build_ids")
    if "iso-stall-guard.sh" not in t: bad.append("nightly: ci-run not wrapped by the stall guard")
    for m in re.finditer(r"timeout-minutes:\s*(\d+)", t):
        if int(m.group(1)) not in (10, 15) and int(m.group(1)) < 1440: bad.append(f"nightly: wall-clock cap timeout-minutes: {m.group(1)}")
iso_names = {os.path.basename(f) for f in per} | {"live-iso-nightly.yml"}
for f in glob.glob(os.path.join(WF, "*.y*ml")):
    n = os.path.basename(f)
    if n in iso_names: continue
    t = open(f).read()
    if re.search(r"live-iso/common/ci-run\.sh|build-iso\.sh", t) and not re.search(r"^on:\s*\n\s*workflow_dispatch", t, re.M):
        d, on = on_of(f)
        if set(on) - {"workflow_dispatch"}: bad.append(f"{n}: builds an ISO outside the nightly with triggers {sorted(on)}")
for b in bad: print("VIOLATION:", b)
print("ISO trigger policy: OK" if not bad else f"{len(bad)} violation(s)")
sys.exit(1 if bad else 0)
