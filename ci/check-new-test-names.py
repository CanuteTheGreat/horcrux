#!/usr/bin/env python3
"""Every name a branch ADDS to ci/test-names.txt is a Rust test of this tree and is not #[ignore]d.

ci/check-test-names.py (a landing run) wants each listed name to have passed as a libtest line `test NAME ... ok`. A name of a
Python unittest, a renamed test or an ignored one never does, and found out only after a full landing run (run 70710, 2026-12-30).

  ci/check-new-test-names.py [BASE]     BASE = the ref to compare with (default origin/main)
  ci/check-new-test-names.py --selftest
"""
import pathlib
import re
import subprocess
import sys

LIST = "ci/test-names.txt"
SKIP = {"target", "node_modules", ".git"}


def added(base):
    mb = subprocess.run(["git", "merge-base", base, "HEAD"], capture_output=True, text=True).stdout.strip() or base
    d = subprocess.run(["git", "diff", "-U0", mb, "--", LIST], capture_output=True, text=True, check=True).stdout
    return [l[1:] for l in d.splitlines() if l.startswith("+") and not l.startswith("+++")]


def tests_in(text):
    """{fn name: ignored?} for every #[test] / #[tokio::test] ... fn in the text (attributes read upward from the fn)."""
    out = {}
    lines = text.splitlines()
    for i, l in enumerate(lines):
        m = re.match(r"\s*(?:pub\s+)?(?:async\s+)?fn\s+(\w+)\s*\(", l)
        if not m:
            continue
        attrs, j = [], i - 1
        while j >= 0 and (lines[j].strip().startswith(("#[", "///", "//")) or not lines[j].strip()):
            if lines[j].strip().startswith("#["):
                attrs.append(lines[j].strip())
            if not lines[j].strip() and j < i - 1 and attrs:
                break
            j -= 1
        if any(re.match(r"#\[(?:\w+::)*test\b", a) for a in attrs):
            out[m.group(1)] = out.get(m.group(1), False) or any(a.startswith("#[ignore") for a in attrs)
    return out


def check(names, tests):
    bad = []
    for n in names:
        shard, _, name = n.partition(" ")
        fn = name.split("::")[-1]
        if not name:
            bad.append(f"{n!r}: not '<shard> <test name>'")
        elif fn not in tests:
            bad.append(f"{n}: no #[test] fn {fn} in this tree (a Python unittest, a renamed test or a macro-made test never prints 'test {name} ... ok')")
        elif tests[fn]:
            bad.append(f"{n}: the test is #[ignore]d, it never passes in a shard")
    return bad


def selftest():
    t = tests_in('#[test]\nfn a() {}\n\n#[test]\n#[ignore = "x"]\nfn b() {}\n/// doc\n#[tokio::test]\nasync fn c() {}\nfn helper() {}\n')
    assert t == {"a": False, "b": True, "c": False}, t
    bad = check(["it a", "it m::b", "it c", "it helper", "it gone"], t)
    assert len(bad) == 3 and "ignore" in bad[0] and "helper" in bad[1] and "gone" in bad[2], bad
    v = vanished(["it m::a", "it m::gone", "it m::helper"], t)
    assert len(v) == 2 and "gone" in v[0] and "helper" in v[1], v
    print("check-new-test-names self-test ok")


def listed_at(base):
    """Names in the list at BASE (the tree this branch started from)."""
    r = subprocess.run(["git", "show", f"{base}:{LIST}"], capture_output=True, text=True)
    return [l for l in r.stdout.splitlines() if l.strip() and not l.startswith("#")]


def vanished(old_names, tests):
    """Names listed at BASE whose #[test] fn is no longer in this tree (deleted or renamed): the landing run would
    wait for 'test NAME ... ok' forever ("Missing passing executions", run 75276, 2026-01-01)."""
    return [
        f"{n}: listed in {LIST} on the base, but no #[test] fn {n.partition(' ')[2].split('::')[-1]} in this tree "
        "(deleted or renamed; bring the test back, or remove the name from the list in the same commit with a reason)"
        for n in old_names
        if n.partition(" ")[2] and n.partition(" ")[2].split("::")[-1] not in tests
    ]


def main():
    if "--selftest" in sys.argv:
        return selftest()
    base = next((a for a in sys.argv[1:] if not a.startswith("-")), "origin/main")
    new = added(base)
    tests = {}
    for p in pathlib.Path(".").rglob("*.rs"):
        if SKIP & set(p.parts):
            continue
        for k, v in tests_in(p.read_text(errors="replace")).items():
            tests[k] = tests.get(k, False) and v if k in tests else v
    current = set(open(LIST).read().split("\n"))
    gone = vanished([n for n in listed_at(base) if n in current], tests)
    bad = check(new, tests) + gone
    if bad:
        print("\n".join(bad), file=sys.stderr)
        sys.exit(1)
    print(f"{len(new)} added test name(s) exist and run; no listed test has vanished")


main()
