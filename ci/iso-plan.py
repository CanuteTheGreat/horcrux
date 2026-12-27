#!/usr/bin/env python3
"""iso-plan.py: decide whether an image build starts, and list the changes an image contains.

Rule (Ron 2026-12-26): changes to what lives in an image are COLLECTED; one build of the set per week, together with the weekly release, and
only when something in the image changed since the last passing image of that variant. A single change never starts a build. Everything that
is not part of the image (the product's program, every package) reaches people as a package: the installer updates the new system to the newest
packages during the install (build/live-iso/common/overlay/usr/lib/live-installer/liveinst/pkgupdate.py).

  iso-plan.py gate    --event schedule|workflow_dispatch|push|... [--only ids] [--mode daily|dry] [--urgent security|cannot-install --reason TEXT]
                      writes go= / build_ids= / reason= to $GITHUB_OUTPUT, the change list to $GITHUB_STEP_SUMMARY and ISO-CHANGES.md
  iso-plan.py changes --id <variant id> [--out FILE]      the change list of one image (since its last passing build), plain text
  iso-plan.py status                                      one line per image: last pass, changes waiting (for status tables / freshness checks)

Triggers that may start a build: the weekly schedule (changes waiting), an explicit `urgent` dispatch (security hole in the live system or installer,
or an image that cannot install any more; the reason is recorded in the image's change list), and a dry dispatch of exactly ONE variant (an
agent's single-variant test). Push, landing, tag, branch and every other event: go=no.
"""
import argparse
import datetime as dt
import fnmatch
import json
import os
import re
import subprocess
import sys
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.environ.get("ISO_PLAN_ROOT") or os.path.dirname(HERE)
CFG = json.load(open(os.environ.get("ISO_PLAN_CONFIG") or os.path.join(HERE, "iso-inputs.json")))
URGENT_KINDS = {"security", "cannot-install"}


def sh(*a):
    return subprocess.run(a, cwd=ROOT, text=True, capture_output=True)


def variant_ids():
    if os.environ.get("ISO_PLAN_IDS"):
        return os.environ["ISO_PLAN_IDS"].split(",")
    pat = CFG["image_ids_from"]
    d = os.path.split(pat)[0]
    rx = re.compile(r"^live-iso-(.+-(?:openrc|systemd)-[a-z0-9_]+)\.yml$")      # not live-iso-nightly.yml / live-iso.yml
    return sorted(m.group(1) for f in os.listdir(os.path.join(ROOT, d)) for m in [rx.match(f)] if m)


def pathspecs(vid=""):
    """the image inputs; for one image also minus the edition directories of the OTHER editions (a KDE-only change never rebuilds the server image)"""
    ex = list(CFG["exclude"])
    root = CFG.get("variants_root")
    if root:
        ex += [f"{root}/{d}/**" for d in CFG.get("not_in_dailies", [])]
        if vid:
            ed = re.split(r"-(?:openrc|systemd)-", vid)[0]
            keep = {ed, *CFG.get("edition_keeps", {}).get(ed, [])}
            ex += [f"{root}/{d}/**" for d in CFG.get("edition_dirs", []) if d not in keep]
    return [f":(glob){p}" for p in CFG["include"]] + [f":(exclude,glob){p}" for p in ex]


def marker(vid):
    """the `daily-status-<id>` marker body of this image (dict) or {}   (ISO_PLAN_MARKERS=<json file id -> body>: tests)"""
    if os.environ.get("ISO_PLAN_MARKERS"):
        return json.load(open(os.environ["ISO_PLAN_MARKERS"])).get(vid, {})
    srv = os.environ.get("GITHUB_SERVER_URL", "https://git.canutethegreat.com")
    repo = os.environ.get("GITHUB_REPOSITORY", f"CanuteTheGreat/{CFG['product']}")
    h = {}
    if os.environ.get("FORGEJO_TOKEN"):
        h["Authorization"] = "token " + os.environ["FORGEJO_TOKEN"]
    try:
        with urllib.request.urlopen(urllib.request.Request(f"{srv}/api/v1/repos/{repo}/releases/tags/daily-status-{vid}", headers=h), timeout=30) as r:
            return json.loads(json.load(r).get("body") or "{}")
    except Exception:
        return {}


def changes_since(sha, head="HEAD", vid=""):
    """[(sha, subject)] of commits that touched the image inputs after `sha` (all of them when sha is empty), newest first, no [skip ci] bot bumps"""
    rng = f"{sha}..{head}" if sha else head
    r = sh("git", "log", "--format=%H%x09%s%x09%b%x1e", "--no-merges", rng, "--", *pathspecs(vid))
    out = []
    for rec in r.stdout.split("\x1e"):
        rec = rec.strip("\n")
        if not rec:
            continue
        h, _, rest = rec.partition("\t")
        subj, _, body = rest.partition("\t")
        if "[skip ci]" in subj:
            continue
        out.append((h, subj, body))
    return out


def urgent_in(changes):
    """commits that say, in their own message, that they fix a security hole or an uninstallable image: `ISO-URGENT: security|cannot-install: why`"""
    res = []
    for h, subj, body in changes:
        m = re.search(r"(?m)^ISO-URGENT:\s*(security|cannot-install)\s*:\s*(.+)$", body)
        if m:
            res.append((h, m.group(1), m.group(2).strip()))
    return res


def plan_for(vid, head="HEAD"):
    mk = marker(vid)
    ok = mk.get("result") == "pass" and bool(mk.get("sha"))
    base = mk.get("sha", "")
    if base and sh("git", "cat-file", "-e", base + "^{commit}").returncode != 0:
        base = ""      # the old image's commit is not in this clone (rewritten history): everything counts
        ok = False
    # a FAILED last build still tells where it started from: its commit is the baseline of the list, and the image is built again (nothing passed since)
    ch = changes_since(base, head, vid)[:200]
    if ok:
        why = ("%d image change(s) waiting" % len(ch)) if ch else "no image change since the last image"
    else:
        why = "no passing image yet (last result: %s)" % mk.get("result", "none")
    return {"id": vid, "last_pass_sha": base if ok else "", "last_attempt_sha": base, "last_pass_time": mk.get("time", "") if ok else "",
            "last_result": mk.get("result", "none"), "changes": ch, "needs": (not ok) or bool(ch), "why": why}


def render(plans, reason):
    L = [f"# Image build plan ({reason})", ""]
    for p in plans:
        L.append(f"## {p['id']}: {'BUILD' if p['build'] else 'skip'} - {p['why']}")
        for h, s, _b in p["changes"][:60]:
            L.append(f"- {h[:10]} {s}")
        if len(p["changes"]) > 60:
            L.append(f"- ... and {len(p['changes']) - 60} more")
        L.append("")
    return "\n".join(L)


def change_list_text(vid, head="HEAD", urgent=None):
    p = plan_for(vid, head)
    L = [f"Changes in this image ({vid}), built from {sh('git', 'rev-parse', '--short=10', head).stdout.strip()}",
         f"since the last passing image {p['last_pass_sha'][:10] or '(none)'} {p['last_pass_time']}", ""]
    if urgent:
        L += [f"URGENT build: {urgent}", ""]
    if not p["changes"]:
        L.append("(no change to the image itself: this build only re-tests it)")
    for h, s, _b in p["changes"]:
        L.append(f"{h[:10]} {s}")
    L += ["", "Everything else (every package, the product's own program) is not in this list: the installer fetches the newest packages of the",
          "chosen update track during the installation, so a new image is only needed for the changes above."]
    return "\n".join(L) + "\n"


def out_kv(**kv):
    f = os.environ.get("GITHUB_OUTPUT")
    for k, v in kv.items():
        print(f"{k}={v}")
        if f:
            with open(f, "a") as fh:
                fh.write(f"{k}={v}\n")


def gate(a):
    ids = variant_ids()
    only = [x for x in (a.only or "").replace(" ", "").split(",") if x]
    ev = a.event
    urgent = (a.urgent or "").strip()
    if urgent and urgent not in URGENT_KINDS:
        out_kv(go="no", build_ids="", reason=f"urgent={urgent!r} is not one of {sorted(URGENT_KINDS)}")
        return 0
    if urgent and len((a.reason or "").strip()) < 10:
        out_kv(go="no", build_ids="", reason="an urgent build needs a reason text (what is the hole / why can the image not install)")
        return 0
    plans = []
    for vid in (only or ids):
        if vid not in ids:
            continue
        p = plan_for(vid)
        plans.append(p)
    if ev == "schedule":
        want, reason = [p for p in plans if p["needs"]], "weekly build of the collected image changes"
    elif ev == "workflow_dispatch" and urgent:
        want, reason = ([p for p in plans if p["needs"]] or plans[:0]), f"URGENT ({urgent}): {a.reason.strip()}"
        if only:
            want = plans
    elif ev == "workflow_dispatch" and a.mode == "dry" and len(only) == 1:
        want, reason = plans, "single-variant test build (dry: nothing is published)"
    else:
        want, reason = [], (f"{ev} never starts an image build: changes are collected for the weekly build. Test an installer change with the quick checks "
                            f"(build/live-iso/common/tests) or one local image of ONE variant (dispatch with only=<one id>, mode=dry); "
                            f"a real security hole or an image that cannot install: dispatch with urgent=security|cannot-install and a reason")
    for p in plans:
        p["build"] = p in want
        if not p["build"] and ev == "schedule" and not p["needs"]:
            p["why"] = "no image change since the last image"
    ids_go = ",".join(p["id"] for p in want)
    text = render(plans, reason)
    open(os.path.join(os.getcwd(), "ISO-CHANGES.md"), "w").write(text)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as fh:
            fh.write(text + "\n")
    print(text)
    out_kv(go="yes" if want else "no", build_ids=ids_go, reason=reason.replace("\n", " ")[:300])
    return 0 if want or not a.exit_code else 10


def status(a):
    for vid in variant_ids():
        p = plan_for(vid)
        print(f"{vid:34s} last={p['last_result']:5s} {p['last_pass_time'] or '-':22s} waiting={len(p['changes'])}")
    return 0


def main():
    ap = argparse.ArgumentParser()
    sp = ap.add_subparsers(dest="cmd", required=True)
    g = sp.add_parser("gate")
    g.add_argument("--event", required=True)
    g.add_argument("--only", default="")
    g.add_argument("--mode", default="dry")
    g.add_argument("--urgent", default="")
    g.add_argument("--reason", default="")
    g.add_argument("--exit-code", action="store_true", help="exit 10 when go=no (for a guard line in a step)")
    c = sp.add_parser("changes")
    c.add_argument("--id", required=True)
    c.add_argument("--out", default="")
    c.add_argument("--urgent", default="")
    sp.add_parser("status")
    a = ap.parse_args()
    if a.cmd == "gate":
        return gate(a)
    if a.cmd == "changes":
        t = change_list_text(a.id, urgent=a.urgent)
        (open(a.out, "w").write(t) if a.out else print(t, end=""))
        return 0
    return status(a)


if __name__ == "__main__":
    sys.exit(main())
