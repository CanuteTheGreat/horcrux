#!/usr/bin/env python3
"""iso-dispatch.py [--mode daily|dry] [--ref main] [--yes] [variant...]   ON-DEMAND ISO LANE (no stacking).

Dispatches live-iso-nightly.yml for just the named variants (`xfce` = xfce-openrc-x86_64; no variant = all). It never runs beside another ISO run:
the workflow is one concurrency group, so the run queues behind whatever is in flight. Before dispatching this prints the runs ahead and an honest
ETA (median of recent finished runs of the same shape, see iso-queue.py). A queued run that a newer queued run covers is skipped by its gate.
Needs FORGEJO_TOKEN (env) or ~/.ctg/state/forgejo.env."""
import json, os, subprocess, sys, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.environ.get("ISO_REPO", "CanuteTheGreat/horcrux")
BASE = os.environ.get("GITHUB_SERVER_URL", "https://git.canutethegreat.com")


def token():
    t = os.environ.get("FORGEJO_TOKEN")
    if t:
        return t
    for l in open(os.path.expanduser("~/.ctg/state/forgejo.env")):
        if l.startswith("FORGEJO_TOKEN="):
            return l.split("=", 1)[1].strip().strip('"\'')
    sys.exit("iso-dispatch: no FORGEJO_TOKEN")


def main(a):
    mode, ref, yes, toks = "daily", "main", False, []
    while a:
        x = a.pop(0)
        if x == "--mode": mode = a.pop(0)
        elif x == "--ref": ref = a.pop(0)
        elif x == "--yes": yes = True
        else: toks.append(x)
    env = dict(os.environ, GITHUB_REPOSITORY=REPO, GITHUB_SERVER_URL=BASE, FORGEJO_TOKEN=token(), PYTHONDONTWRITEBYTECODE="1")
    # eta reads the variant ids from the checkout of this script
    r = subprocess.run([sys.executable, "-I", os.path.join(HERE, "iso-queue.py"), "eta"] + toks, env=env)
    if r.returncode:
        return r.returncode
    body = {"ref": ref, "inputs": {"mode": mode, "variant": ",".join(toks)}}
    req = urllib.request.Request(f"{BASE}/api/v1/repos/{REPO}/actions/workflows/live-iso-nightly.yml/dispatches", method="POST",
                                 data=json.dumps(body).encode(), headers={"Authorization": "token " + env["FORGEJO_TOKEN"], "Content-Type": "application/json"})
    if not yes and not sys.stdin.isatty():
        pass   # non-interactive callers (agents) just dispatch: the gate/queue keep it from stacking
    urllib.request.urlopen(req, timeout=30)
    print(f"dispatched live-iso-nightly.yml on {ref}: mode={mode} variant={','.join(toks) or 'ALL'} (queues behind the runs listed above; never in parallel)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
