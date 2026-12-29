#!/usr/bin/env python3
"""Per-crate rustc memory budget: yellow (a ::warning:: annotation, job stays green), never red.

  ci/mem-budget.py <crates-file>       called by `ci/mem-probe.sh report`; lines "<epoch> <crate>:<kind> <rss kB>"
                                       MEM_LIMIT_BYTES (the job container's memory.max, set by mem-probe.sh) turns on the headroom check:
                                       any rustc within 0.5 GiB of the limit warns, whatever its budget says (2026-12-28: horcrux-api
                                       crept up to the 6 GiB cap of the kvm runner and main went red at random; no budget had been hit)
  ci/mem-budget.py --update <file>...  print a fresh ci/mem-budget.json "budgets" block from measured crates files

A crate whose largest rustc grew more than 15 % over its budget in ci/mem-budget.json prints a warning that names the crate,
the kind of build (release / dev, -test, -check) and the budget; the job is NOT failed (a bigger crate is something to split,
not a reason to block a landing; the job container still has to hold it, so the warning is the time to act).
A crate that is over 3 GiB and has no budget gets the same warning, so a new heavy crate is noticed.
The budgets were measured 2026-12-24 (rustc peak RSS in a 7 GiB job container, ci/mem-probe.sh).  After a deliberate change
re-measure and edit the json in the same commit; the warning says how.
"""
import json, os, sys

GROWTH = 1.15
UNBUDGETED_GIB = 3.0
HEADROOM_GIB = 0.5
HERE = os.path.dirname(os.path.abspath(__file__))


def peaks(files):
    out = {}
    for f in files:
        try:
            for l in open(f):
                p = l.split()
                if len(p) == 3 and p[2].isdigit():
                    out[p[1]] = max(out.get(p[1], 0), int(p[2]) / 1048576)
        except OSError:
            pass
    return out


def main(argv):
    if argv and argv[0] == "--update":
        print(json.dumps({k: round(v, 2) for k, v in sorted(peaks(argv[1:]).items()) if v >= 1.0}, indent=2))
        return 0
    try:
        budgets = json.load(open(os.path.join(HERE, "mem-budget.json")))["budgets"]
    except (OSError, ValueError, KeyError):
        budgets = {}
    got = peaks(argv)
    yellow = []
    try:
        limit = int(os.environ.get("MEM_LIMIT_BYTES", "")) / 1073741824
    except ValueError:
        limit = 0  # "max" (no limit) or unset: no headroom check
    for k, v in sorted(got.items()):
        b = budgets.get(k)
        if limit > 0 and v > limit - HEADROOM_GIB:
            yellow.append("%s peaked at %.2f GiB, %.2f GiB under the job limit of %.2f GiB (warning from %.1f GiB headroom)" % (k, v, limit - v, limit, HEADROOM_GIB))
        elif b is not None and v > b * GROWTH:
            yellow.append("%s peaked at %.2f GiB, budget %.2f GiB (+%d %%, limit +15 %%)" % (k, v, b, round((v / b - 1) * 100)))
        elif b is None and v > UNBUDGETED_GIB:
            yellow.append("%s peaked at %.2f GiB and has no budget in ci/mem-budget.json" % (k, v))
    for y in yellow:
        print("::warning title=rustc memory budget::%s. Split the heavy functions/views or, if deliberate, re-measure and update ci/mem-budget.json" % y)
        print("MEM-BUDGET YELLOW " + y)
    if not yellow:
        print("MEM-BUDGET ok (%d crates measured, %d with a budget)" % (len(got), sum(1 for k in got if k in budgets)))
    summ = os.environ.get("GITHUB_STEP_SUMMARY")
    if summ and yellow:
        try:
            open(summ, "a").write("### rustc memory budget (yellow)\n" + "".join("- " + y + "\n" for y in yellow))
        except OSError:
            pass
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
