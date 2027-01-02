#!/usr/bin/env python3
"""No database is opened below synchronous=FULL without a written reason (PM 2027-01-01, migrate-old-installs run 74920:
a confirmed save was lost in a power cut because the node database ran with synchronous=NORMAL).

Production Rust code only (everything from the first `#[cfg(test)]` of a file, and tests/ folders, is skipped).
  1. a file that opens a SQLite database must be listed in ci/db-open-sites.txt with what it may lose;
  2. a file listed as `full` must set SqliteSynchronous::Full (or PRAGMA synchronous = FULL/EXTRA);
  3. `.synchronous(` / `PRAGMA synchronous` below FULL needs `durability-allow: <reason>` on the line or within 4 lines above.
Usage: python3 -I ci/check-db-durability.py [--selftest]
"""
import os
import re
import sys
import tempfile

OPEN = re.compile(r"SqliteConnectOptions|SqlitePoolOptions|SqlitePool::connect|SqliteConnection::connect|rusqlite|Connection::open\(|sqlite3_open")
SYNC_SET = re.compile(r"\.synchronous\(|PRAGMA\s+synchronous", re.I)
SYNC_OK = re.compile(r"SqliteSynchronous::(Full|Extra)|synchronous\s*=\s*(FULL|EXTRA|2|3)\b|\"synchronous\",\s*\"(FULL|EXTRA)\"", re.I)
SKIP_DIRS = {"target", ".git", "node_modules", "tests", "benches", "examples", "fuzz", "vendor"}


def production_lines(path):
    out = []
    with open(path, encoding="utf-8", errors="replace") as f:
        for n, line in enumerate(f, 1):
            if re.match(r"\s*#\[cfg\((test|all\(test\b)", line):
                break
            out.append((n, line.rstrip("\n")))
    return out


def inventory(root):
    inv = {}
    with open(os.path.join(root, "ci", "db-open-sites.txt")) as f:
        for ln in f:
            if ln.strip() and not ln.startswith("#"):
                p = [x.strip() for x in ln.split("|", 2)]
                if len(p) == 3 and p[2]:
                    inv[p[0]] = p[1]
                else:
                    print(f"::error::ci/db-open-sites.txt: '{ln.strip()[:80]}' needs `path | level | what may be lost` (a reason is required)")
                    inv[None] = "bad"
    return inv


def check(root):
    inv = inventory(root)
    errs = []
    if None in inv:
        errs.append("bad inventory line")
    for base, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if d not in SKIP_DIRS]
        for fn in files:
            if not fn.endswith(".rs") or fn in ("tests.rs",) or fn.endswith("_tests.rs"):
                continue
            path = os.path.join(base, fn)
            rel = os.path.relpath(path, root)
            lines = production_lines(path)
            opens = [n for n, l in lines if OPEN.search(l) and not l.lstrip().startswith("//") and "sqlite::memory:" not in l]
            if opens and rel not in inv:
                errs.append(f"{rel}:{opens[0]}: opens a SQLite database and is not in ci/db-open-sites.txt (say what it stores and what may be lost; "
                            f"anything with settings, users, secrets, licences, audit or cluster state must be synchronous=FULL)")
            text = [l for _, l in lines]
            if inv.get(rel) == "full" and not any(SYNC_OK.search(l) for l in text):
                errs.append(f"{rel}: listed as `full` in ci/db-open-sites.txt but sets no synchronous=FULL")
            for i, (n, l) in enumerate(lines):
                if SYNC_SET.search(l) and not l.lstrip().startswith("//") and not SYNC_OK.search(l):
                    window = [x for _, x in lines[max(0, i - 4): i + 1]]
                    if not any("durability-allow:" in x for x in window):
                        errs.append(f"{rel}:{n}: synchronous below FULL without a `durability-allow: <reason>` comment")
    for e in errs:
        print("::error::" + e)
    if errs:
        return 1
    print("check-db-durability: ok")
    return 0


def selftest():
    def tree(files):
        d = tempfile.mkdtemp()
        os.makedirs(os.path.join(d, "ci"))
        for p, t in files.items():
            os.makedirs(os.path.dirname(os.path.join(d, p)), exist_ok=True)
            open(os.path.join(d, p), "w").write(t)
        return d

    inv = "a/src/db.rs | full | the node db\n"
    good = "let o = SqliteConnectOptions::new().synchronous(SqliteSynchronous::Full);\n"
    cases = [
        ("good", {"ci/db-open-sites.txt": inv, "a/src/db.rs": good}, 0),
        ("normal is refused", {"ci/db-open-sites.txt": inv, "a/src/db.rs": good + ".synchronous(SqliteSynchronous::Normal)\n"}, 1),
        ("normal with a reason", {"ci/db-open-sites.txt": inv, "a/src/db.rs": good + "// durability-allow: metrics only\n.synchronous(SqliteSynchronous::Normal)\n"}, 0),
        ("a new database file", {"ci/db-open-sites.txt": inv, "a/src/db.rs": good, "b/src/new.rs": "let p = SqlitePoolOptions::new();\n"}, 1),
        ("a full site that forgot FULL", {"ci/db-open-sites.txt": inv, "a/src/db.rs": "let o = SqliteConnectOptions::new();\n"}, 1),
        ("PRAGMA below FULL", {"ci/db-open-sites.txt": inv, "a/src/db.rs": good + 'sqlx::query("PRAGMA synchronous = OFF");\n'}, 1),
        ("only in a test module", {"ci/db-open-sites.txt": inv, "a/src/db.rs": good, "b/src/t.rs": "fn x() {}\n#[cfg(test)]\nmod t { fn y() { SqlitePoolOptions::new(); } }\n"}, 0),
        ("an inventory line without a reason", {"ci/db-open-sites.txt": "a/src/db.rs | full |\n", "a/src/db.rs": good}, 1),
    ]
    bad = 0
    for name, files, want in cases:
        r = check(tree(files))
        print(f"selftest {name}: {'ok' if (r != 0) == (want != 0) else 'WRONG'}")
        bad += (r != 0) != (want != 0)
    return 1 if bad else 0


if __name__ == "__main__":
    if "--selftest" in sys.argv:
        sys.exit(selftest())
    sys.exit(check(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")))
