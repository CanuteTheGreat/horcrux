#!/usr/bin/env python3
"""Find installed overlay packages whose files need a system library that the package does not depend on.

Why (2026-12-26): sci-misc/comfyui bundles pip wheels; one wheel plugin links liboshmem.so.40 from sys-cluster/openmpi, which comfyui does not
depend on. When openmpi stopped shipping the library, Portage kept the old file as a preserved library and offered a rebuild of comfyui for ever:
the rebuild installs the same wheel with the same plugin, so `emerge @preserved-rebuild` never ends. The same holds for every package with
bundled binaries (-bin, venv, vendor trees).

Rule: every soname in a package's REQUIRES must be provided by the package itself, or by an installed package in the package's runtime
dependency closure (RDEPEND/PDEPEND, transitively) or in the closure of @system. Anything else is reported:
  OUTSIDE  a provider is installed but is not in the closure (the rebuild loop above)
  DANGLING nothing installed provides it (a wheel with a missing library; cannot loop, but never loads: --strict makes it fail too)

    bundled_needed_check.py [--repo horcrux --repo canutethegreat ...] [--all] [--strict] [--json] [cat/pkg ...]

Default: every installed package whose repository is not `gentoo`. Exit 1 when anything is reported. Needs Portage's Python.
"""
import argparse
import json
import re
import sys

# glibc and the gcc runtime: part of every system and often recorded with no PROVIDES at all (stage3 images), never the cause of a rebuild loop of
# ours. Matched by soname.
BASE_SONAME = re.compile(r"^(ld-linux[\w.-]*|libc|libm|libdl|libpthread|librt|libutil|libmvec|libresolv|libanl|libnsl|libgcc_s|libstdc\+\+|libquadmath|libgomp|libatomic)\.so(\.\d+)*$")


def parse_soname_list(text):
    """'x86_32: a.so x86_64: b.so c.so' (one line, or one line per arch) -> {(arch, soname)}"""
    out, arch = set(), None
    for tok in (text or "").split():
        if tok.endswith(":"):
            arch = tok[:-1].lower()
        elif arch:
            out.add((arch, tok))
    return out


def check(pkgs, provides, requires, closure_of, system_closure, preserved=None):
    """pkgs: cpvs to check; provides/requires: cpv -> {(arch, soname)}; closure_of(cpv) -> set of cpvs (incl. itself); system_closure: set of cpvs.
    Returns {cpv: {"outside": {soname: [provider cpv]}, "dangling": [soname]}} for the packages with a finding."""
    providers = {}
    for cpv, prov in provides.items():
        for key in prov:
            providers.setdefault(key, set()).add(cpv)
    # preserved copies are owned by no package any more: they count as provided BY THE OLD OWNER, who is not in the closure
    for soname, owner in (preserved or {}).items():
        providers.setdefault(("x86_64", soname), set()).add("preserved:" + owner)
    report = {}
    for cpv in pkgs:
        ok = closure_of(cpv) | system_closure | {cpv}
        outside, dangling = {}, []
        for key in sorted(requires.get(cpv, ())):
            if BASE_SONAME.match(key[1]):
                continue
            have = providers.get(key, set())
            if have & ok:
                continue
            if have:
                outside[key[1]] = sorted(have)
            else:
                dangling.append(key[1])
        if outside or dangling:
            report[cpv] = {"outside": outside, "dangling": dangling}
    return report


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repo", action="append", help="only packages installed from this repository (repeatable)")
    ap.add_argument("--all", action="store_true", help="also check ::gentoo packages")
    ap.add_argument("--strict", action="store_true", help="DANGLING sonames fail too")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("atoms", nargs="*")
    a = ap.parse_args()

    import portage
    from portage.dep import Atom, use_reduce
    root = portage.settings["EROOT"]
    db = portage.db[root]["vartree"].dbapi
    cache = {}

    def deps_of(cpv):
        if cpv in cache:
            return cache[cpv]
        rd, pd, use = db.aux_get(cpv, ["RDEPEND", "PDEPEND", "USE"])
        res = set()
        try:
            for atom in use_reduce(rd + " " + pd, uselist=use.split(), token_class=Atom, flat=True):
                if isinstance(atom, str) or atom.blocker:
                    continue
                res.update(db.match(atom))
        except Exception as e:  # unparsable metadata of an installed package: do not hide it
            print(f"warning: {cpv}: {e}", file=sys.stderr)
        cache[cpv] = res
        return res

    def closure(seeds):
        seen, todo = set(), list(seeds)
        while todo:
            c = todo.pop()
            if c in seen:
                continue
            seen.add(c)
            todo.extend(deps_of(c))
        return seen

    cpvs = db.cpv_all()
    provides = {c: parse_soname_list(db.aux_get(c, ["PROVIDES"])[0]) for c in cpvs}
    requires = {c: parse_soname_list(db.aux_get(c, ["REQUIRES"])[0]) for c in cpvs}
    from portage._sets import load_default_config
    sysatoms = load_default_config(portage.settings, portage.db[root]).getSets()["system"].getAtoms()
    system = closure([m for at in sysatoms for m in db.match(at)])

    if a.atoms:
        chosen = sorted({m for at in a.atoms for m in db.match(at)})
    else:
        chosen = []
        for c in cpvs:
            repo = db.aux_get(c, ["repository"])[0]
            if (a.repo and repo in a.repo) or (not a.repo and (a.all or repo != "gentoo")):
                chosen.append(c)
    preserved = {}
    try:
        for owner, paths in db._plib_registry.getPreservedLibs().items():
            for path in paths:
                preserved[path.rsplit("/", 1)[-1]] = owner
    except Exception as e:
        print(f"warning: preserved registry unreadable: {e}", file=sys.stderr)
    rep = check(chosen, provides, requires, lambda c: closure([c]), system, preserved)
    bad = {c: r for c, r in rep.items() if r["outside"] or (a.strict and r["dangling"])}
    if a.json:
        print(json.dumps({"checked": len(chosen), "report": rep}, indent=1, sort_keys=True))
    else:
        print(f"checked {len(chosen)} package(s)")
        for c, r in sorted(rep.items()):
            for s, p in sorted(r["outside"].items()):
                print(f"OUTSIDE  {c} needs {s} (from {', '.join(p)}, not a dependency)")
            for s in r["dangling"]:
                print(f"DANGLING {c} needs {s} (nothing installed provides it)")
        print("FAIL" if bad else "OK")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
