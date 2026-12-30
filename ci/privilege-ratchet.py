#!/usr/bin/env python3
"""Privilege ratchet: how many places in the API process still start an external command, per operation family.

horcrux-api is moving off root (docs/HORCRUX-PRIVILEGES.md). Every `Command::new(` in production code of a crate the API links is a place
that may need a privilege. Code that lives in the root helper crates (horcrux-helper, horcrux-isolate) does not count: it runs in the
helper, behind a typed, checked operation.

The check compares THIS tree with its merge base on origin/main, so a number somebody else lands first never breaks a branch:

  "this change adds N root-needing calls in family X"  ->  red, unless the branch says why on its own line in ci/privilege-ratchet.txt:

      add <family> <N> <why>

  A line counts only while it is new relative to the merge base (after the landing it is history). The file has merge=union
  (.gitattributes), so two branches that each add a line do not conflict. A change that removes calls is always fine.
  ci/privilege-ratchet.json holds the counts as information only (what is left); it is never compared, `write` refreshes it.

  check  (default)  compare with the merge base; on main itself (nothing to compare) only report
  write             rewrite the information file with the current count
  list FAMILY       print the sites of a family
  diff              print added/removed sites against the merge base

Counted: `Command::new(` and `<Alias>Command::new(` (std and tokio, also under a `use ... as AsyncCommand` name) and `Command::new` on a following line, outside `#[cfg(test)]` regions and tests/ directories.
"""
import json, os, re, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FILE = os.path.join(ROOT, "ci", "privilege-ratchet.json")
TXT = os.path.join(ROOT, "ci", "privilege-ratchet.txt")
# family -> path prefixes (first match wins). Order of the operation families in docs/HORCRUX-PRIVILEGES.md.
FAMILIES = [
    ("vm", ["crates/horcrux-vm/"]),
    ("network", ["crates/horcrux-sdn/", "crates/horcrux-netvm/"]),
    ("storage", ["crates/horcrux-storage/", "crates/horcrux-backup/"]),
    ("services", ["horcrux-api/src/", "crates/horcrux-api-handlers/", "crates/horcrux-core/", "crates/horcrux-auth/", "crates/horcrux-monitoring/",
                  "crates/horcrux-cluster/", "crates/horcrux-policy/", "crates/horcrux-convert/", "crates/horcrux-relay/"]),
    ("containers_nas", ["crates/horcrux-container/", "crates/horcrux-nas/", "crates/horcrux-k8s/"]),
]
HELPER_SIDE = ("crates/horcrux-helper/", "crates/horcrux-isolate/")
# `Command::new` and every alias of the type that ends in `Command` (`AsyncCommand::new`, `StdCommand::new`, `tokio::process::Command::new`)
PAT = re.compile(r"Command::new\b")


def git(*a):
    return subprocess.check_output(["git", "-C", ROOT, *a], text=True, errors="replace", stderr=subprocess.DEVNULL)


def counted(p):
    return not (p.startswith(HELPER_SIDE) or "/tests/" in p or p.startswith(("fuzz/", "tools/")) or p.endswith("/build.rs"))


def scan(text, p, fam, out):
    for i, l in enumerate(text.split("\n"), 1):
        if l.strip().startswith("#[cfg(test)]"):
            break
        if PAT.search(l) and not l.strip().startswith("//"):
            out[fam].append(f"{p}:{i}")


def sites(rev=None):
    """Sites per family in the working tree (rev None) or in the tree of `rev`."""
    out = {f: [] for f, _ in FAMILIES}
    files = git("ls-tree", "-r", "--name-only", rev).split("\n") if rev else git("ls-files", "*.rs").split("\n")
    for p in files:
        if not p.endswith(".rs") or not counted(p):
            continue
        fam = next((f for f, pre in FAMILIES if p.startswith(tuple(pre))), None)
        if fam is None:
            continue
        try:
            text = git("show", f"{rev}:{p}") if rev else open(os.path.join(ROOT, p), encoding="utf-8", errors="replace").read()
        except (OSError, subprocess.CalledProcessError):
            continue
        scan(text, p, fam, out)
    return out


def merge_base():
    subprocess.run(["git", "-C", ROOT, "fetch", "-q", "origin", "main"], check=False, timeout=90,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for ref in ("origin/main", "main"):
        try:
            return git("merge-base", "HEAD", ref).strip()
        except subprocess.CalledProcessError:
            continue
    return None


def allowances(rev):
    """{family: N} from the `add` lines of ci/privilege-ratchet.txt in `rev` (None = working tree); lines as a multiset."""
    try:
        text = git("show", f"{rev}:ci/privilege-ratchet.txt") if rev else open(TXT).read()
    except (OSError, subprocess.CalledProcessError):
        return []
    out = []
    for l in text.split("\n"):
        m = re.match(r"^add\s+(\w+)\s+(\d+)\s+(\S.*)$", l.strip())
        if m:
            out.append((m.group(1), int(m.group(2)), m.group(3)))
    return out


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else "check"
    cur = sites()
    counts = {f: len(v) for f, v in cur.items()}
    if cmd == "list":
        print("\n".join(cur[sys.argv[2]]))
        return 0
    if cmd == "write":
        json.dump({"schema_version": 2, "info": "what is left, for people; never compared (ci/privilege-ratchet.py compares with the merge base)",
                   "counts": counts, "total": sum(counts.values())}, open(FILE, "w"), indent=2, sort_keys=True)
        open(FILE, "a").write("\n")
        print("written", counts)
        return 0
    print("privilege ratchet:", " ".join(f"{f}={n}" for f, n in counts.items()), f"total={sum(counts.values())}")
    base = merge_base()
    head = git("rev-parse", "HEAD").strip()
    if not base or base == head:
        print("nothing to compare with (on main, or no origin/main): information only")
        return 0
    # This light job already has the full history needed for both ratchets.
    if cmd == "check":
        subprocess.run([sys.executable, "-I", "ci/feature-ratchet.py", base], cwd=ROOT, check=True)
    old = {f: len(v) for f, v in sites(base).items()}
    if cmd == "diff":
        oldsites = sites(base)
        for f in counts:
            a = {x.split(":")[0] for x in cur[f]}
            print(f, "now", counts[f], "at merge base", old[f])
        return 0
    prev = allowances(base)
    new = list(allowances(None))
    for x in prev:
        if x in new:
            new.remove(x)  # multiset difference: only lines this change added
    allowed = {}
    for f, n, _ in new:
        allowed[f] = allowed.get(f, 0) + n
    bad = []
    for f, n in counts.items():
        add = n - old[f]
        if add > allowed.get(f, 0):
            bad.append(f"this change adds {add} root-needing command call(s) in family {f} ({old[f]} at the merge base {base[:8]}, {n} now) and says "
                       f"nothing about it. Do the operation through the helper (docs/HORCRUX-PRIVILEGES.md), or add one line to "
                       f"ci/privilege-ratchet.txt: `add {f} {add} <why it cannot go through the helper yet>`. Sites: `python3 ci/privilege-ratchet.py list {f}`")
        elif add < 0:
            print(f"{f}: {-add} call(s) fewer than at the merge base: good")
        if allowed.get(f, 0) > max(add, 0):
            print(f"note: ci/privilege-ratchet.txt allows {allowed[f]} more call(s) in {f} than this change adds; remove the line or lower it")
    for b in bad:
        print("RED", b)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
