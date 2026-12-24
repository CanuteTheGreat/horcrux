#!/usr/bin/env python3
"""Unmerge build-only packages that no installed package needs at run time (size strip of the public GNOME edition).

Why not `emerge --depclean --with-bdeps=n <atoms>` alone: on 2026-12-23 it left llvm 21 + 23, clang 22/23, compiler-rt, openmp, libclc,
mesa_clc, spirv-llvm-translator and cargo-c in the image (~190 MB of ISO) and the ISO went over GitHub's 2 GiB asset limit. Portage's own
view of "needed" includes the build-time dependencies of packages that were source-built in this layer, and the depclean output was never
looked at. This script decides from the INSTALLED database only (RDEPEND + PDEPEND of every installed package, which are already USE-resolved),
slot-aware, and prints why each kept candidate stays. A candidate is removed only when no package outside the removal set runtime-depends on
it (atoms inside `|| ( )` count as dependencies: conservative).

usage: prune-buildonly.py [--root /] [--cat llvm-core]... [--pkg dev-util/mesa_clc]... [--keep llvm-core/llvm:22]... [--ignore-deps-of llvm-core/llvm:22] [--apply]
Without --apply it only prints the plan. With --apply it runs `emerge --unmerge` on the plan; a failed unmerge is reported, never fatal here
(the variant's size gate decides whether the image is still too big).
"""
import argparse
import os
import re
import subprocess
import sys

VER = re.compile(r"-(\d[^-]*(?:-r\d+)?)\*?$")


def split_pf(pf):
    m = VER.search(pf)
    return (pf[:m.start()], m.group(1)) if m else (pf, "")


def read(path):
    try:
        with open(path, errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def installed(root):
    """{cat/pn:slot -> {"cat","pn","pf","slot","deps": [(cat/pn, slot|None)]}} keyed by cat/pf"""
    pkgs = {}
    base = os.path.join(root, "var/db/pkg")
    for cat in sorted(os.listdir(base)):
        cdir = os.path.join(base, cat)
        if not os.path.isdir(cdir):
            continue
        for pf in sorted(os.listdir(cdir)):
            d = os.path.join(cdir, pf)
            if not os.path.isfile(os.path.join(d, "SLOT")):
                continue
            pn, ver = split_pf(pf)
            slot = read(os.path.join(d, "SLOT")).strip().split("/")[0]
            pkgs[f"{cat}/{pf}"] = {"cat": cat, "pn": pn, "pf": pf, "slot": slot, "name": f"{cat}/{pn}",
                                   "deps": parse_deps(read(os.path.join(d, "RDEPEND")) + " " + read(os.path.join(d, "PDEPEND")))}
    return pkgs


def parse_deps(text):
    out = []
    for tok in text.split():
        if tok in ("(", ")", "||") or tok.endswith("?") or tok.startswith("!"):
            continue
        a = re.sub(r"\[.*$", "", tok)               # USE deps
        slot = None
        if ":" in a:
            a, s = a.split(":", 1)
            slot = s.split("/")[0].rstrip("=*") or None
        a = re.sub(r"^[<>=~]+", "", a)
        m = re.match(r"^([a-z0-9+_.-]+)/(.+)$", a)
        if not m:
            continue
        pn, _ = split_pf(m.group(2).rstrip("*"))
        out.append((f"{m.group(1)}/{pn}", slot))
    return out


def plan(pkgs, cats, names, keep, ignore=()):
    ignored = set()
    for k in ignore:
        n, _, sl = k.partition(":")
        ignored |= {key for key, p in pkgs.items() if p["name"] == n and (not sl or p["slot"] == sl)}
    keepset = set()
    for k in keep:
        n, _, s = k.partition(":")
        for key, p in pkgs.items():
            if p["name"] == n and (not s or p["slot"] == s):
                keepset.add(key)
    cand = {k for k, p in pkgs.items() if k not in keepset and (p["cat"] in cats or p["name"] in names)}
    why = {}
    changed = True
    while changed:
        changed = False
        for key in sorted(cand):
            p = pkgs[key]
            for okey, o in pkgs.items():
                if okey in cand or okey == key or okey in ignored:
                    continue
                for dn, ds in o["deps"]:
                    if dn == p["name"] and (ds is None or ds == p["slot"]):
                        why[key] = okey
                        cand.discard(key)
                        changed = True
                        break
                if key not in cand:
                    break
    return sorted(cand), why, keepset


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--root", default="/")
    ap.add_argument("--cat", action="append", default=[])
    ap.add_argument("--pkg", action="append", default=[])
    ap.add_argument("--keep", action="append", default=[])
    ap.add_argument("--ignore-deps-of", action="append", default=[], help="protected packages whose own PDEPEND/RDEPEND on a candidate does not keep it (llvm:22 PDEPENDs >=llvmgold-22, which llvmgold-23 satisfies)")
    ap.add_argument("--apply", action="store_true")
    a = ap.parse_args()
    pkgs = installed(a.root)
    remove, why, keepset = plan(pkgs, set(a.cat), set(a.pkg), a.keep, a.ignore_deps_of)
    for k in sorted(why):
        print(f"keep {k}: needed at run time by {why[k]}")
    for k in sorted(keepset):
        print(f"keep {k}: protected")
    for k in remove:
        print(f"remove {k}")
    if not a.apply or not remove:
        return 0
    rc = subprocess.call(["emerge", "--unmerge", "--ask=n", "--quiet"] + [f"={k}" for k in remove])
    if rc != 0:
        print(f"WARNING: emerge --unmerge exited {rc}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
