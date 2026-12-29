#!/usr/bin/env python3
"""Database compatibility of two builds across a sqlx / libsqlite3-sys upgrade.

  ci/db-compat.py OLD_BIN NEW_BIN [--rows N] [--keep DIR]

OLD_BIN and NEW_BIN are two builds of the same probe (`db_compat` example): `write DB ROUND N`
commits N rows of every kind and then dies by SIGABRT without closing (the -wal of a power cut stays
behind), `dump DB` prints `integrity=.. sqlite=.. digest=.. tables=..`. OLD is the previous release,
NEW is HEAD. Checked, each on throw-away COPIES of the files (a dump checkpoints the WAL):

  1. OLD writes (power cut, WAL left)        -> NEW opens it: same digest and counts as OLD reads
  2. NEW writes into that database (WAL left) -> OLD (the downgrade) reads it: same digest as NEW
  3. the WAL of step 2 cut inside its last frame (torn write of a power cut) -> OLD and NEW both open
     it, integrity ok, and agree on what survived
  4. OLD writes again on top of NEW's database (downgrade stays writable)  -> NEW reads all of it
  5. python's own sqlite3 reads every stage (independent reader): integrity_check ok

Exit 0 and one JSON line on success; any difference is a non-zero exit with the two lines printed.
"""
import argparse, json, os, shutil, sqlite3, subprocess, sys, tempfile

ap = argparse.ArgumentParser()
ap.add_argument("old"); ap.add_argument("new")
ap.add_argument("--rows", type=int, default=25)
ap.add_argument("--keep", default=None, help="keep the stage files in this (new, empty) directory")
a = ap.parse_args()
work = a.keep or tempfile.mkdtemp(prefix="dbcompat-")
os.makedirs(work, exist_ok=True)
db = os.path.join(work, "live", "horcrux.db")
os.makedirs(os.path.dirname(db), exist_ok=True)
results = {"stages": []}

def run(cmd, ok=(0,)):
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=600)
    return p

def write(binary, path, rnd):
    p = run([binary, "write", path, str(rnd), str(a.rows)])
    if p.returncode >= 0:
        sys.exit(f"write {binary} round {rnd}: expected death by SIGABRT, got rc={p.returncode}\n{p.stdout}{p.stderr}")
    if p.returncode != -6:
        sys.exit(f"write {binary} round {rnd}: died by signal {-p.returncode}, not SIGABRT\n{p.stderr}")
    wal = path + "-wal"
    if not (os.path.exists(wal) and os.path.getsize(wal) > 0):
        sys.exit(f"write {binary} round {rnd}: no -wal left after the power cut")

def stage(name):
    d = os.path.join(work, name)
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(d)
    for ext in ("", "-wal", "-shm"):
        if os.path.exists(db + ext):
            shutil.copy2(db + ext, os.path.join(d, "horcrux.db" + ext))
    return os.path.join(d, "horcrux.db")

def dump(binary, path, label):
    d = os.path.join(work, f"copy-{label}-{os.path.basename(binary)}")
    shutil.rmtree(d, ignore_errors=True); os.makedirs(d)
    for ext in ("", "-wal", "-shm"):
        if os.path.exists(path + ext):
            shutil.copy2(path + ext, os.path.join(d, "horcrux.db" + ext))
    p = run([binary, "dump", os.path.join(d, "horcrux.db")])
    if p.returncode != 0:
        sys.exit(f"dump {binary} on {label} failed rc={p.returncode}\n{p.stdout}{p.stderr}")
    line = p.stdout.strip().splitlines()[-1]
    kv = dict(x.split("=", 1) for x in line.split(" "))
    if kv["integrity"] != "ok":
        sys.exit(f"{label}: integrity_check on {binary}: {line}")
    return kv

def same(x, y, label):
    if x["digest"] != y["digest"] or x["tables"] != y["tables"]:
        sys.exit(f"{label}: old and new builds read different data:\n  {x}\n  {y}")
    results["stages"].append({"stage": label, "digest": x["digest"][:16], "tables": x["tables"][:160]})

def py_check(path, label):
    d = tempfile.mkdtemp(prefix="dbcompat-py-", dir=work)
    for ext in ("", "-wal", "-shm"):
        if os.path.exists(path + ext):
            shutil.copy2(path + ext, os.path.join(d, "horcrux.db" + ext))
    c = sqlite3.connect(os.path.join(d, "horcrux.db"))
    r = c.execute("PRAGMA integrity_check").fetchone()[0]
    c.close()
    if r != "ok":
        sys.exit(f"{label}: python sqlite3 integrity_check: {r}")

# 1
write(a.old, db, 1)
s1 = stage("stage1-old-power-cut")
py_check(s1, "stage1")
o, n = dump(a.old, s1, "s1"), dump(a.new, s1, "s1")
same(o, n, "1 old writes + power cut, new opens")
results["sqlite_old"], results["sqlite_new"] = o["sqlite"], n["sqlite"]
# 2
write(a.new, db, 2)
s2 = stage("stage2-new-power-cut")
py_check(s2, "stage2")
same(dump(a.new, s2, "s2"), dump(a.old, s2, "s2"), "2 new writes + power cut, old (downgrade) opens")
# 3
torn = stage("stage3-torn-wal")
wal = torn + "-wal"

def last_commit_frame(path, back=1):
    """Offset of the BACK-th last valid COMMIT frame of a WAL file and its frame size (header + page)."""
    import struct
    d = open(path, "rb").read()
    magic, ver, psize, seq, s1, s2 = struct.unpack(">IIIIII", d[:24])
    fsize = 24 + psize
    off, commits = 32, []
    while off + fsize <= len(d):
        pgno, dbsize, f1, f2 = struct.unpack(">IIII", d[off:off + 16])
        if pgno == 0 or (f1, f2) != (s1, s2):
            break
        if dbsize:
            commits.append(off)
        off += fsize
    return (commits[-min(back, len(commits))] if commits else None), fsize

full = dump(a.new, s2, "s2")
# eight committed transactions back: the last ones may only rewrite pages without a visible row
last, fsize = last_commit_frame(wal, back=8)
if last is None:
    sys.exit("stage 3: no commit frame in the WAL, cannot tear it")
cut = last + 24 + (fsize - 24) // 2   # inside the page of that transaction: it and everything after it is lost
size = os.path.getsize(wal)
with open(wal, "r+b") as f:
    f.truncate(cut)
o3, n3 = dump(a.old, torn, "s3"), dump(a.new, torn, "s3")
same(o3, n3, f"3 torn WAL ({size} -> {cut} bytes, inside a commit frame, up to the 8th from the end)")
if (o3["digest"], o3["tables"]) == (full["digest"], full["tables"]):
    sys.exit("stage 3: the torn WAL still shows everything: the cut did not reach a committed frame")
results["torn_wal_recovers_to_the_last_intact_transaction"] = True
# 4
write(a.old, db, 3)
s4 = stage("stage4-old-writes-on-new-db")
py_check(s4, "stage4")
same(dump(a.new, s4, "s4"), dump(a.old, s4, "s4"), "4 old writes on top of new's database, new reads")
results["ok"] = True
print(json.dumps(results))
if not a.keep:
    shutil.rmtree(work, ignore_errors=True)
