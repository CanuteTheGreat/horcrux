#!/usr/bin/env python3
"""Daily image plan: tell "waits for a binary" from "nobody builds this" (2027-01-02).

  plan-classify.py --plan PLAN.txt --plan-held PLAN2.txt --journal journal.json [--max-hours 24] [--now EPOCH] [--allow ci/plain-update-allow.txt] [--today YYYY-MM-DD]

PLAN.txt      `emerge -pvuUND --with-bdeps=y @world` on the published image, as the owner's machine would plan it right after a sync.
PLAN2.txt     the same plan AFTER `horcrux-wait-binary apply` (sys-apps/horcrux-autoupdate, repo.postsync.d/65-horcrux-wait-binary): what the machine really compiles.
journal.json  the binhost's tree journal (https://binhost.errant.solutions/watch/journal.json): per tree change its epoch and the cat/pkg that changed.

  * a compile that is STILL in PLAN2 is a real compile on the owner's machine (new package, rebuild for USE / slot operator, a fix that is never held, or a hold that was refused): RED.
  * a compile that is in PLAN but gone from PLAN2 is WAITING (the installed version stays): GREEN while its version is younger than --max-hours in the tree
    (the lane's binary is on its way: watcher 15 min + lane run; measured median 2-5 h), RED "nobody builds this" once it is older, or when the journal has no such change at all
    (then it has been in the tree for longer than the journal reaches back).
Exit 1 when anything is red. Allow-listed packages (ci/plain-update-allow.txt, reason + date) and ::horcrux / -bin lines are ignored, as in ci/plain-update-check.py."""
import argparse
import json
import os
import re
import sys
import time
import importlib.util

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location("puc", os.path.join(HERE, "plain-update-check.py"))


def compiles(text):
    """[(cp, version, kind)] of the ::gentoo source builds (not ::horcrux, not -bin). kind: update | new | rebuild."""
    out = []
    for ln in text.splitlines():
        m = re.match(r"\[ebuild\s+([A-Za-z~*%# ]*?)\s*\]\s+(\S+?)-(\d\S*?)(?::\S+?)?::(\S+)", ln)
        if not m:
            continue
        flags, cp, ver, repo = m.group(1), m.group(2), m.group(3), m.group(4)
        if repo == "horcrux" or re.search(r"-bin$", cp):
            continue
        kind = "update" if "U" in flags else ("new" if "N" in flags else "rebuild")
        out.append((cp, ver, kind))
    return out


def pulled_by(tree, cp):
    """the chains of packages that pull cp into the plan, from `emerge -pvt` output: [[parent, grandparent, ...]]. In a tree plan a dependency is indented deeper than its parent."""
    rows = []
    for ln in tree.splitlines():
        m = re.match(r"\[(?:ebuild|binary|nomerge)[^\]]*\](\s*)(\S+?)-\d\S*?(?::\S+?)?(?:::\S+)?(?:\s|$)", ln)
        if m:
            rows.append((len(m.group(1)), m.group(2)))
    chains = []
    for i, (ind, c) in enumerate(rows):
        if c != cp:
            continue
        chain, cur = [], ind
        for j in range(i - 1, -1, -1):
            if rows[j][0] < cur:
                chain.append(rows[j][1]); cur = rows[j][0]
                if cur == 0:
                    break
        if chain and chain not in chains:
            chains.append(chain)
    return chains


def tree_age_hours(journal, cp, now):
    """hours since the newest tree change of cat/pkg in the journal, or None when the journal has none."""
    best = None
    for e in journal.get("entries", []):
        if cp in e.get("packages", []):
            best = max(best or 0, int(e.get("epoch", 0)))
    return None if best is None else (now - best) / 3600.0


def classify(plan, held, journal, now, max_hours, allowed=(), no_compile=()):
    """no_compile: cat/pkg-ver names of ebuilds that only install files (the updater's own compiles() rule, decided on the image): a line in the plan, but nothing is compiled"""
    skip = {re.sub(r"-\d.*$", "", n) for n in no_compile}
    allowed = set(allowed) | skip
    raw = {c: (v, k) for c, v, k in compiles(plan) if c not in allowed}
    still = {c: (v, k) for c, v, k in compiles(held) if c not in allowed}
    red, waiting = [], []
    for c, (v, k) in sorted(still.items()):
        red.append((c, v, f"would be COMPILED on the machine after the hold ({'a new package' if k == 'new' else 'a rebuild (USE / slot operator)' if k == 'rebuild' else 'an update that is not held'}): no binary for this machine"))
    for c, (v, k) in sorted(raw.items()):
        if c in still:
            continue
        age = tree_age_hours(journal, c, now)
        if age is not None and age <= max_hours:
            waiting.append((c, v, age))
        elif age is None:
            red.append((c, v, f"nobody builds this: waits for a binary, but the tree has had {c}-{v} for longer than the journal reaches back"))
        else:
            red.append((c, v, f"nobody builds this: waits for a binary for {age:.0f} h (limit {max_hours} h)"))
    return red, waiting


def main(argv):
    ap = argparse.ArgumentParser()
    ap.add_argument("--plan", required=True); ap.add_argument("--plan-held", required=True); ap.add_argument("--journal", required=True)
    ap.add_argument("--tree", default=""); ap.add_argument("--no-compile", default=""); ap.add_argument("--max-hours", type=float, default=24.0); ap.add_argument("--now", type=int, default=int(time.time()))
    ap.add_argument("--allow", default=os.path.join(HERE, "plain-update-allow.txt")); ap.add_argument("--today")
    a = ap.parse_args(argv)
    allowed = set()
    sys.argv = ["x", a.plan, "--allow", a.allow] + (["--today", a.today] if a.today else [])
    puc = importlib.util.module_from_spec(spec); spec.loader.exec_module(puc)
    allow, bad = puc.load(a.allow)
    for b in bad:
        print("BAD ALLOW ENTRY", b)
    allowed = set(allow)
    with open(a.journal) as f:
        journal = json.load(f)
    with open(a.plan, errors="replace") as f:
        plan = f.read()
    with open(a.plan_held, errors="replace") as f:
        held = f.read()
    nc = []
    if a.no_compile and os.path.exists(a.no_compile):
        with open(a.no_compile) as f:
            nc = [ln.strip() for ln in f if ln.strip()]
    red, waiting = classify(plan, held, journal, a.now, a.max_hours, allowed, nc)
    for n in nc:
        print(f"NOTE {n}: the ebuild only installs files (no compile phase): nothing is compiled on the machine")
    for c, v, age in waiting:
        print(f"WAITS {c}-{v}: its binary is not published yet, the version is {age:.1f} h old in the tree (limit {a.max_hours:.0f} h); an installed system keeps the installed version, compiles nothing")
    tree = ""
    if a.tree and os.path.exists(a.tree):
        with open(a.tree, errors="replace") as f:
            tree = f.read()
    for c, v, why in red:
        print(f"RED {c}-{v}: {why}")
        for ch in pulled_by(tree, c)[:3]:
            print(f"    pulled in by: {' <- '.join(ch)}")
    print(f"plan-classify: {len(waiting)} waiting (younger than {a.max_hours:.0f} h), {len(red)} red")
    return 1 if red or bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
