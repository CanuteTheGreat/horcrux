#!/usr/bin/env python3
"""Privilege ratchet: how many places in the API process still start an external command, per operation family.

horcrux-api is moving off root (docs/HORCRUX-PRIVILEGES.md). Every `Command::new(` in production code of a crate the API links is a place
that may need a privilege. Code that lives in the root helper crates (horcrux-helper, horcrux-isolate) does not count: it runs in the
helper, behind a typed, checked operation. The recorded numbers (ci/privilege-ratchet.json) can only go down:

  check  (default)  recount; red when a family has MORE sites than recorded, or FEWER (then lower the file: `write`), or when the recorded
                    number is higher than on origin/main (a file edited upwards)
  write             rewrite the file with the current count (CI never does this)
  list FAMILY       print the sites of a family

Counted: `Command::new(` (std and tokio) and `Command::new` on a following line, outside `#[cfg(test)]` regions and tests/ directories.
"""
import json, os, re, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FILE = os.path.join(ROOT, "ci", "privilege-ratchet.json")
# family -> path prefixes (first match wins). Order of the operation families in docs/HORCRUX-PRIVILEGES.md.
FAMILIES = [
    ("vm", ["crates/horcrux-vm/"]),
    ("network", ["crates/horcrux-sdn/", "crates/horcrux-netvm/"]),
    ("storage", ["crates/horcrux-storage/", "crates/horcrux-backup/"]),
    ("services", ["horcrux-api/src/", "crates/horcrux-core/", "crates/horcrux-auth/", "crates/horcrux-monitoring/",
                  "crates/horcrux-cluster/", "crates/horcrux-policy/", "crates/horcrux-convert/", "crates/horcrux-relay/"]),
    ("containers_nas", ["crates/horcrux-container/", "crates/horcrux-nas/", "crates/horcrux-k8s/"]),
]
HELPER_SIDE = ("crates/horcrux-helper/", "crates/horcrux-isolate/")
PAT = re.compile(r"\bCommand::new\b")


def sites():
    out = {f: [] for f, _ in FAMILIES}
    files = subprocess.check_output(["git", "-C", ROOT, "ls-files", "*.rs"], text=True).split()
    for p in files:
        if p.startswith(HELPER_SIDE) or "/tests/" in p or p.startswith(("fuzz/", "tools/")) or p.endswith("/build.rs"):
            continue
        fam = next((f for f, pre in FAMILIES if p.startswith(tuple(pre))), None)
        if fam is None:
            continue
        try:
            lines = open(os.path.join(ROOT, p), encoding="utf-8", errors="replace").read().split("\n")
        except OSError:
            continue
        for i, l in enumerate(lines, 1):
            if l.strip().startswith("#[cfg(test)]"):
                break
            if PAT.search(l) and not l.strip().startswith("//"):
                out[fam].append(f"{p}:{i}")
    return out


def main_counts():
    try:
        subprocess.run(["git", "-C", ROOT, "fetch", "-q", "origin", "main"], check=False, timeout=60,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        s = subprocess.check_output(["git", "-C", ROOT, "show", "origin/main:ci/privilege-ratchet.json"],
                                    text=True, stderr=subprocess.DEVNULL)
        return json.loads(s)["counts"]
    except Exception:
        return None


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else "check"
    cur = sites()
    counts = {f: len(v) for f, v in cur.items()}
    if cmd == "list":
        print("\n".join(cur[sys.argv[2]]))
        return 0
    if cmd == "write":
        json.dump({"schema_version": 1, "counts": counts, "total": sum(counts.values())},
                  open(FILE, "w"), indent=2, sort_keys=True)
        open(FILE, "a").write("\n")
        print("written", counts)
        return 0
    rec = json.load(open(FILE))["counts"]
    bad = []
    for f, n in counts.items():
        r = rec.get(f)
        if r is None:
            bad.append(f"{f}: not in {FILE}")
        elif n > r:
            bad.append(f"{f}: {n} command call sites in the API process, ratchet allows {r}: a root-needing call came back. "
                       f"Do it through a helper operation (docs/HORCRUX-PRIVILEGES.md)")
        elif n < r:
            bad.append(f"{f}: only {n} left, ratchet says {r}: run `python3 ci/privilege-ratchet.py write` and commit (the number only goes down)")
    m = main_counts()
    if m:
        for f, r in rec.items():
            if f in m and r > m[f]:
                bad.append(f"{f}: recorded {r} is higher than {m[f]} on main: the ratchet was edited upwards")
    print("privilege ratchet:", " ".join(f"{f}={n}" for f, n in counts.items()), f"total={sum(counts.values())}")
    for b in bad:
        print("RED", b)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
