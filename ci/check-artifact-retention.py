#!/usr/bin/env python3
"""Lint: every upload-artifact step must set retention-days (Ron 2026-12-23: CI artifacts are kept far too long).

Without it Forgejo keeps the artifact for the instance default (90 days upstream) and the git server disk fills.
For every step of every .forgejo/workflows/*.y*ml and .github/workflows/*.y*ml whose `uses:` is an upload-artifact action:
  * no `retention-days:` in the step's `with:`           -> refused
  * a literal value outside 1..14                       -> refused (policy: screenshots/debug 3, published build outputs 7,
                                                           files used inside one run 1, failure evidence 7)
  * an expression (`${{ ... }}`) is accepted as is.
No YAML library needed (the job containers do not all have one). Usage: check-artifact-retention.py [repo-root]
       check-artifact-retention.py --selftest
"""
import glob
import os
import re
import sys

MAX_DAYS = 14


def check_text(text, name="<text>"):
    """Return a list of 'file:line: message' for the upload-artifact steps in one workflow's text."""
    lines = text.split("\n")
    bad = []
    i = 0
    while i < len(lines):
        m = re.match(r"^(\s*)-\s", lines[i])
        if not m:
            i += 1
            continue
        ind = len(m.group(1))
        j = i + 1
        while j < len(lines):
            s = lines[j]
            if s.strip() and not s.lstrip().startswith("#") and (len(s) - len(s.lstrip())) <= ind:
                break
            j += 1
        block = lines[i:j]
        # the step's own keys only: a nested list inside `with:` is deeper than the dash line
        uses = [k for k, l in enumerate(block) if re.match(r"^\s*(-\s+)?uses:\s*['\"]?\S*upload-artifact", l)]
        if uses:
            ret = [l for l in block if re.match(r"^\s*retention-days:\s*\S", l)]
            at = i + uses[0] + 1
            if not ret:
                bad.append(f"{name}:{at}: upload-artifact step without retention-days")
            elif len(ret) > 1:  # two fixes added the key at once on 2026-12-25: a duplicate key makes the whole workflow invalid, it never runs
                bad.append(f"{name}:{at}: retention-days is set {len(ret)} times in one step (duplicate key: the workflow cannot be parsed)")
            else:
                val = ret[0].split(":", 1)[1].split("#")[0].strip().strip("'\"")
                if re.fullmatch(r"\d+", val) and not 1 <= int(val) <= MAX_DAYS:
                    bad.append(f"{name}:{at}: retention-days {val} is outside 1..{MAX_DAYS}")
        i += 1
    return bad


def selftest():
    ok = "      - uses: actions/upload-artifact@v3\n        with:\n          name: x\n          path: y\n          retention-days: 3\n"
    assert not check_text(ok)
    assert check_text(ok.replace("          retention-days: 3\n", ""))
    assert check_text(ok.replace("3", "90"))
    assert not check_text(ok.replace("3", "${{ inputs.days }}"))
    named = "      - name: Up\n        if: always()\n        uses: actions/upload-artifact@v3\n        with:\n          name: x\n          path: |\n            a\n            b\n"
    assert len(check_text(named)) == 1 and ":3:" in check_text(named)[0]
    assert not check_text(named + "          retention-days: 7\n")
    assert len(check_text(ok + "          retention-days: 3   # again\n")) == 1
    # a retention-days of the NEXT step must not satisfy this one
    two = named + "      - uses: actions/upload-artifact@v3\n        with:\n          retention-days: 1\n"
    assert len(check_text(two)) == 1
    assert not check_text("      - run: echo upload-artifact\n")
    print("check-artifact-retention selftest ok")


def main():
    if len(sys.argv) > 1 and sys.argv[1] == "--selftest":
        return selftest()
    root = sys.argv[1] if len(sys.argv) > 1 else "."
    files = sorted(glob.glob(os.path.join(root, ".forgejo/workflows/*.y*ml")) + glob.glob(os.path.join(root, ".github/workflows/*.y*ml")))
    bad = []
    n = 0
    for f in files:
        t = open(f, encoding="utf-8").read()
        n += len(re.findall(r"upload-artifact", t))
        bad += check_text(t, os.path.relpath(f, root))
    if bad:
        print("upload-artifact steps that must set retention-days (1..%d; screenshots/debug 3, published build outputs 7, one-run files 1, failure evidence 7):" % MAX_DAYS)
        print("\n".join(bad))
        sys.exit(1)
    print(f"artifact retention lint ok ({n} upload-artifact references in {len(files)} workflow files)")


main()
