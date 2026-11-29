#!/usr/bin/env python3
"""Static gate: a page that loads data must show the user when the load fails.

`if let Ok(x) = api::...await { set(x) }` with no else drops the error: the list stays empty and reads as
"there is nothing here", or a picker silently offers nothing. Handle the Err arm (the page's error banner or
`components::ui::LoadError`, which has a Retry button), or, for a load whose failure is harmless, put
`// load-optional: <why>` on the line above.
Existing cases in pages not yet converted are counted per file in load-errors-baseline.json; a file may not
gain new ones, and a file that dropped below its count must lower it (keeps the baseline honest).
usage: check_load_errors.py [UI_SRC_DIR] [--baseline FILE]   (exit 1 on findings)
"""
import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_SRC = os.path.join(HERE, "..", "..", "horcrux-api", "horcrux-ui", "src")
DEFAULT_BASELINE = os.path.join(HERE, "load-errors-baseline.json")
LOAD = re.compile(r"if let Ok\([^)]*\)\s*=\s*([^{;]*?api::[A-Za-z_0-9:<>]+[^{;]*?\.await)\s*\{")
MARKER = "load-optional:"


def swallowed(text):
    """1-based lines of `if let Ok(..) = api::..await {` blocks with no else and no marker above."""
    out = []
    for m in LOAD.finditer(text):
        i, depth = m.end(), 1
        while i < len(text) and depth:
            depth += {"{": 1, "}": -1}.get(text[i], 0)
            i += 1
        if text[i:i + 40].lstrip().startswith("else"):
            continue
        line_start = text.rfind("\n", 0, m.start()) + 1
        prev = text[text.rfind("\n", 0, max(line_start - 1, 0)) + 1:line_start]
        if MARKER in prev:
            continue
        out.append(text.count("\n", 0, m.start()) + 1)
    return out


def scan(src):
    found = {}
    for dp, _d, fs in os.walk(src):
        for f in sorted(fs):
            if f.endswith(".rs"):
                p = os.path.join(dp, f)
                lines = swallowed(open(p, encoding="utf-8").read())
                if lines:
                    found[os.path.relpath(p, src).replace(os.sep, "/")] = lines
    return found


def check(found, baseline):
    """(errors, stale) messages."""
    errors, stale = [], []
    for f, lines in sorted(found.items()):
        allowed = baseline.get(f, 0)
        if len(lines) > allowed:
            errors.append(f"{f}: {len(lines)} load(s) drop their error (baseline {allowed}), lines {lines}")
    for f, n in sorted(baseline.items()):
        have = len(found.get(f, []))
        if have < n:
            stale.append(f"{f}: baseline {n} but only {have} left: lower it in load-errors-baseline.json")
    return errors, stale


def main(argv):
    src, base = DEFAULT_SRC, DEFAULT_BASELINE
    args = list(argv)
    if "--baseline" in args:
        i = args.index("--baseline")
        base = args[i + 1]
        del args[i:i + 2]
    if args:
        src = args[0]
    baseline = json.load(open(base)) if os.path.exists(base) else {}
    errors, stale = check(scan(src), baseline)
    for e in errors + stale:
        print(e)
    if errors or stale:
        print("Handle the Err arm (error banner or components::ui::LoadError with Retry), or mark a harmless "
              "load with `// load-optional: <why>` on the line above.")
        return 1
    print(f"check_load_errors: OK ({sum(baseline.values())} baselined in {len(baseline)} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
