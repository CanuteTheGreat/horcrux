#!/usr/bin/env python3
"""kvm-gate.py: decide whether a heavy KVM workflow runs now (PM 2026-12-30: space the big VM workflows, drop no test).
usage: kvm-gate.py --workflow FILE --job NAME_PREFIX [--gap-h 6] [--weekly-h 168] [--paths 'glob,glob'] [--legs a,b,c]
env: GITHUB_EVENT_NAME GITHUB_REF GITHUB_SHA GITHUB_REPOSITORY GITHUB_RUN_ID GITHUB_API_URL GH_TOKEN GITHUB_OUTPUT (or KVM_GATE_NOW for tests)
Rules (writes run=true|false and why=... to $GITHUB_OUTPUT, prints the same; fails OPEN: any error means run=true):
  workflow_dispatch                 run (someone asked for it)
  head commit subject names a security fix (RUSTSEC, CVE-, security)  run at once
  push that changes only workflow files, this one at most in retention-days / names / comments   skip (ci/vm-push-gate.py)
  push on main                      run unless a run of this workflow STARTED on main in the last --gap-h hours; the skipped commit is
                                    tested by the next scheduled run (below), so nothing is dropped, only found later (at most one gap + one night)
  schedule                          with --legs: when none of the rules below says run, run ONE leg, rotating by day of year (all legs
                                    in len(legs) days); run when (a) the last REAL run on main (one whose --job really ran, not a gate skip) is not green, or
                                    (b) a file matching --paths changed since that run's commit, or (c) there is no real green run in --weekly-h hours
Anything else (a branch push) runs: the jobs' own `if` handles branches."""
import argparse, fnmatch, json, os, re, subprocess, sys, time, urllib.request, urllib.parse, datetime

def now(): return float(os.environ.get("KVM_GATE_NOW") or time.time())
def ts(s):
    try: return datetime.datetime.fromisoformat(s).timestamp()
    except Exception: return 0.0
def api(path, tok):
    u = os.environ.get("GITHUB_API_URL", "https://git.canutethegreat.com/api/v1").rstrip("/") + "/repos/" + os.environ["GITHUB_REPOSITORY"] + path
    r = urllib.request.Request(u, headers={"Authorization": "token " + tok, "Accept": "application/json"})
    return json.load(urllib.request.urlopen(r, timeout=30))
def decide(a, env):
    r = _decide(a, env)
    return r if len(r) == 3 else (r[0], r[1], "")
def _decide(a, env):
    ev = env.get("GITHUB_EVENT_NAME", ""); ref = env.get("GITHUB_REF", ""); tok = env.get("GH_TOKEN", "")
    if ev == "workflow_dispatch": return True, "dispatch: asked for"
    try: subj = subprocess.run(["git", "log", "-1", "--format=%s"], capture_output=True, text=True, timeout=30).stdout
    except Exception: subj = ""
    if re.search(r"RUSTSEC|CVE-\d|security", subj, re.I): return True, "security fix goes first"
    if ev == "push":
        # PM 2026-12-31: a push that only touches workflow files (retention-days, names, comments) starts no VM test (ci/vm-push-gate.py)
        import importlib.util
        sp = importlib.util.spec_from_file_location("vmpg", os.path.join(os.path.dirname(os.path.abspath(__file__)), "vm-push-gate.py")); vmpg = importlib.util.module_from_spec(sp); sp.loader.exec_module(vmpg)
        run, why = vmpg.decide(".forgejo/workflows/" + a.workflow, env)
        if not run: return False, why
    if ev == "push" and ref != "refs/heads/main": return True, "branch push: the job conditions decide"
    if ev not in ("push", "schedule"): return True, "event " + ev
    runs = api("/actions/runs?" + urllib.parse.urlencode({"workflow_id": a.workflow, "limit": 50}), tok).get("workflow_runs") or []
    me = str(env.get("GITHUB_RUN_ID", "")); mn = str(env.get("GITHUB_RUN_NUMBER", "-"))
    runs = [r for r in runs if r.get("prettyref") == "main" and str(r.get("id")) != me and str(r.get("index_in_repo")) != mn and r.get("status") not in ("cancelled", "skipped")]
    t = now()
    if ev == "push":
        for r in runs:
            st = ts(r.get("started") or "")
            if st and t - st < a.gap_h * 3600 and r.get("status") in ("running", "waiting", "success", "failure"):
                return False, f"a run of this workflow started {(t - st) / 3600:.1f} h ago (gap {a.gap_h} h); the next scheduled run tests this commit"
        return True, "no run in the last %s h" % a.gap_h
    # schedule
    if a.schedule_always: return True, "schedule: this workflow tests the product of the day, always runs"
    last = None
    for r in runs:
        if r.get("status") not in ("success", "failure"): continue
        jobs = api("/actions/runs/%s/jobs" % r["id"], tok)
        jobs = jobs if isinstance(jobs, list) else jobs.get("jobs", [])
        if any(j.get("name", "").startswith(a.job) and j.get("status") in ("success", "failure") for j in jobs):
            last = r; break
    if not last: return True, "no real run on main yet"
    if last["status"] != "success" and a.rerun_red: return True, "the last real run (%s) was red: run again" % last["commit_sha"][:8]
    if t - ts(last.get("stopped") or last.get("started") or "") > a.weekly_h * 3600: return True, "no real green run in %s h" % a.weekly_h
    paths = [p for p in (a.paths or "").split(",") if p]
    r = subprocess.run(["git", "diff", "--name-only", last["commit_sha"], "HEAD"], capture_output=True, text=True, timeout=60)
    if r.returncode != 0: return True, "last green commit not in the checkout"
    hit = [f for f in r.stdout.split() if any(fnmatch.fnmatchcase(f, p) or (p.endswith("/**") and f.startswith(p[:-2])) for p in paths)]
    if hit: return True, "changed since the last green run (%s): %s" % (last["commit_sha"][:8], ", ".join(hit[:3]))
    why = "nothing it covers changed since the last green run %s" % last["commit_sha"][:8]
    legs = [x for x in (a.legs or "").split(",") if x]
    if legs:
        d = datetime.datetime.fromtimestamp(t).timetuple().tm_yday
        return True, why + "; one rotating leg today: " + legs[d % len(legs)], legs[d % len(legs)]
    return False, why
if __name__ == "__main__":
    p = argparse.ArgumentParser(); p.add_argument("--workflow", required=True); p.add_argument("--job", required=True)
    p.add_argument("--gap-h", type=float, default=6); p.add_argument("--weekly-h", type=float, default=168); p.add_argument("--paths", default=""); p.add_argument("--legs", default=""); p.add_argument("--schedule-always", action="store_true"); p.add_argument("--no-rerun-red", dest="rerun_red", action="store_false")
    a = p.parse_args()
    try: run, why, leg = decide(a, os.environ)
    except Exception as e: run, why, leg = True, "gate error, failing open: %r" % (e,), ""
    line = "run=%s\nleg=%s\nwhy=%s" % ("true" if run else "false", leg, why.replace("\n", " "))
    print(line)
    if os.environ.get("GITHUB_OUTPUT"): open(os.environ["GITHUB_OUTPUT"], "a").write(line + "\n")
