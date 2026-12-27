#!/usr/bin/env python3
"""loc.py KERNEL_SRC_DIR OUT.json: lines of source the BUILT kernel was compiled from.
vmlinux = every object that went into vmlinux.a (the built-in part: runs at the host's privilege). modules = every other compiled .ko object.
Counts the .c/.S file of each object (code lines = not blank, not comment, via cloc when present; raw physical lines are reported too).
Headers are NOT counted (they have no object of their own), nor generated files outside the source tree. Both numbers are published, with this caveat."""
import json, os, re, subprocess, sys

src = os.path.abspath(sys.argv[1])
def objs_of_archive(path):
    out = subprocess.run(["ar", "t", path], capture_output=True, text=True, cwd=src, check=True).stdout.split()
    return [o for o in out if o.endswith(".o")]
def source_for(obj):
    base = obj[:-2]
    for ext in (".c", ".S", ".s"):
        if os.path.exists(os.path.join(src, base + ext)):
            return base + ext
    return None
builtin = set()
for o in objs_of_archive(os.path.join(src, "vmlinux.a")):
    s = source_for(o)
    if s: builtin.add(s)
mods = set()
for root, _d, files in os.walk(src):
    for f in files:
        if f.endswith(".ko"):
            # the module's objects are listed in its .mod file next to it
            modf = os.path.join(root, f[:-3] + ".mod")
            if os.path.exists(modf):
                for o in open(modf).read().split():
                    s = source_for(o)
                    if s: mods.add(s)
mods -= builtin
def count(files, label):
    lst = os.path.join("/tmp", f"loc-{label}.lst")
    open(lst, "w").write("\n".join(os.path.join(src, f) for f in sorted(files)) + "\n")
    raw = 0
    for f in files:
        with open(os.path.join(src, f), errors="replace") as fh:
            raw += sum(1 for _ in fh)
    code = None
    try:
        r = subprocess.run(["cloc", "--quiet", "--json", "--list-file=" + lst], capture_output=True, text=True, check=True)
        j = json.loads(r.stdout)
        code = j["SUM"]["code"]
        by = {k: v["code"] for k, v in j.items() if k not in ("header", "SUM")}
    except Exception as e:
        by = {"cloc-error": str(e)[:80]}
    return {"files": len(files), "physical_lines": raw, "code_lines": code, "code_lines_by_language": by}
res = {"counted": "sources of compiled objects (headers not counted)", "builtin": count(builtin, "builtin"), "modules": count(mods, "modules")}
res["builtin_code_lines"] = res["builtin"]["code_lines"]
res["total_code_lines"] = (res["builtin"]["code_lines"] or 0) + (res["modules"]["code_lines"] or 0)
json.dump(res, open(sys.argv[2], "w"), indent=1)
print(json.dumps(res, indent=1))
