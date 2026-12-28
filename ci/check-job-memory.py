#!/usr/bin/env python3
"""A job's container --memory must not exceed the smallest limit of the runners that carry its runs-on label(s) (ci/runner-memory.txt).

Why (2026-12-28, run 66498): build-api, build-ws and unit moved to `arm64` but kept --memory=7g; the arm64 runners allow 6g, and the
runner refuses such a job in 1 second. A `${{ cond && 'a' || 'b' }}` runs-on counts BOTH labels (either may be chosen).
Usage: ci/check-job-memory.py [repo-root]"""
import glob, os, re, sys

UNIT = {"": 1 / 1073741824, "k": 1 / 1048576, "m": 1 / 1024, "g": 1, "t": 1024}  # docker: no unit = bytes


def limits(root):
    out = {}
    for ln in open(os.path.join(root, "ci", "runner-memory.txt")):
        s = ln.split("#", 1)[0].split()
        if len(s) == 2:
            out[s[0]] = float(s[1])
    return out


def gib(txt):
    m = re.fullmatch(r"(\d+(?:\.\d+)?)([kmgt]?)b?", txt.lower())
    return float(m.group(1)) * UNIT[m.group(2)] if m else None


def check(files, root):
    lim = limits(root)
    bad, n = [], 0
    for f in files:
        job, labels, mem, in_ro = None, set(), [], False
        def flush():
            nonlocal n
            if job and mem:
                n += 1
                for g, line in mem:
                    for l in sorted(labels):
                        if l in lim and g > lim[l] + 1e-9:
                            bad.append(f"{os.path.relpath(f, root)}:{line} job {job}: --memory {g:g}g > {lim[l]:g}g limit of runners with label {l}")
        for i, ln in enumerate(open(f), 1):
            m = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", ln)
            if m:
                flush(); job, labels, mem = m.group(1), set(), []
                continue
            if re.match(r"^\s+runs-on:", ln):
                labels |= {t for t in re.findall(r"[A-Za-z0-9_-]+", ln.split("runs-on:", 1)[1].split(" #", 1)[0]) if t in lim}
                in_ro = True
                continue
            if in_ro and re.match(r"^\s+-\s+\S+", ln):  # block-list form
                labels |= {t for t in re.findall(r"[A-Za-z0-9_-]+", ln.split("#", 1)[0]) if t in lim}
                continue
            in_ro = False
            for mm in re.finditer(r"(?:--memory[= ]|-m )(\d+(?:\.\d+)?[kKmMgGtT]?)\b", ln) if "options:" in ln else []:
                g = gib(mm.group(1))
                if g is not None:
                    mem.append((g, i))
        flush()
    return bad, n


if __name__ == "__main__":
    root = sys.argv[1] if len(sys.argv) > 1 else os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    bad, n = check(sorted(glob.glob(os.path.join(root, ".forgejo/workflows/*.y*ml"))), root)
    for b in bad:
        print("RED", b)
    print(f"check-job-memory: {n} job(s) with a --memory option, {len(bad)} over a runner limit")
    sys.exit(1 if bad else 0)
