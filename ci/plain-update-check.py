#!/usr/bin/env python3
# VENDORED from gentoo-binhost scripts/plain-update-check.py (the binhost lanes run the same check on their own plan). The allow list next to it is THIS repo's: a plain update of a published Horcrux image may compile only what it names, with a reason and a date.
"""A plain update of a published image must plan 0 source builds.
  plain-update-check.py PLAN.txt [--allow config/plain-update-allow.txt] [--today YYYY-MM-DD]
PLAN.txt = output of `emerge -pvuUND --newuse @world` run on the installed image. Every `[ebuild ...]` line is a source build; allowed only when
the package is in the allow list WITH a reason and a date (not older than 90 days). Exit 1 and the list of offenders otherwise."""
import re, sys, argparse, datetime
ap = argparse.ArgumentParser(); ap.add_argument("plan"); ap.add_argument("--allow", default=__file__.rsplit("/", 1)[0] + "/plain-update-allow.txt"); ap.add_argument("--today")
ap.add_argument("--ignore-repo", action="append", default=[], help="a [ebuild] line of this repo is our own package, not a compile of ::gentoo (horcrux, patronus-image)")
ap.add_argument("--ignore-bin", action="store_true", help="a -bin package unpacks a vendor tarball: downloaded, not compiled")
a = ap.parse_args()
today = datetime.date.fromisoformat(a.today) if a.today else datetime.date.today()
def load(path):
    ok, bad = {}, []
    for ln in open(path):
        ln = ln.strip()
        if not ln or ln.startswith("#"): continue
        p = [x.strip() for x in ln.split("|")]
        if len(p) != 3 or not p[1] or not re.fullmatch(r"\d{4}-\d\d-\d\d", p[2]): bad.append(ln); continue
        d = datetime.date.fromisoformat(p[2])
        if (today - d).days > 90: bad.append("expired: " + ln); continue
        ok[p[0]] = p[1]
    return ok, bad
def source_builds(text):
    out = []
    for ln in text.splitlines():
        m = re.match(r"\[ebuild[^\]]*\]\s+(\S+?)-\d", ln)
        if not m: continue
        rep = re.search(r"::([\w.-]+)", ln.split("]", 1)[1])
        if rep and rep.group(1) in a.ignore_repo: continue
        if a.ignore_bin and m.group(1).endswith("-bin"): continue
        out.append(m.group(1))
    return out
if __name__ == "__main__":
    allow, bad = load(a.allow)
    srcs = source_builds(open(a.plan).read())
    off = [s for s in srcs if s not in allow]
    for b in bad: print("BAD ALLOW ENTRY", b)
    for s in off: print("SOURCE BUILD in plain update:", s)
    print(f"plain update: {len(srcs)} source builds, {len(srcs)-len(off)} allowed")
    sys.exit(1 if off or bad else 0)
