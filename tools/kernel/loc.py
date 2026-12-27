#!/usr/bin/env python3
"""loc.py KERNEL_SRC_DIR OUT.json: lines of source the BUILT kernel was compiled from.
vmlinux = every object that went into vmlinux.a (the built-in part: runs at the host's privilege). modules = every other compiled .ko object.
Counts the .c/.S file of each object (code lines = not blank, not comment (own counter in this file, no cloc); raw physical lines are reported too).
Headers are NOT counted (they have no object of their own). Only files that are in the pristine source tarball are counted (argument 3 = the tarball):
sources the build GENERATES (consolemap, logo, certificate lists, ...) depend on the compiler and tools of the build host, so they would make the number differ between hosts.
They are listed under "generated_not_counted". "per_file" lists every counted file with its code lines, to diff two builds. Both numbers are published, with this caveat."""
import json, os, re, subprocess, sys

src = os.path.abspath(sys.argv[1])
pristine = None
if len(sys.argv) > 3:
    tl = subprocess.run(["tar", "tf", sys.argv[3]], capture_output=True, text=True, check=True).stdout.split("\n")
    pristine = {t.split("/", 1)[1] for t in tl if "/" in t and not t.endswith("/")}
def objs_of_archive(path):
    out = subprocess.run(["ar", "t", path], capture_output=True, text=True, cwd=src, check=True).stdout.split()
    return [o for o in out if o.endswith(".o")]
def source_for(obj):
    base = obj[:-2]
    for ext in (".c", ".S", ".s"):
        full = os.path.join(src, base + ext)   # thin archive members can be absolute paths, depending on how make was invoked
        if os.path.exists(full):
            return os.path.relpath(full, src)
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
generated = []
if pristine is not None:
    generated = sorted(f for f in builtin | mods if f not in pristine)
    builtin = {f for f in builtin if f in pristine}; mods = {f for f in mods if f in pristine}
def code_lines(path):
    """Lines holding something other than whitespace and comments (C and kernel assembly: /* */ and // comments, string and char literals respected).
    Our own counter on purpose: the number is published and checked in CI, and cloc's classification differed between versions (a 3 line difference
    between two CI images made the check fail with identical sources)."""
    n = 0; in_c = False
    with open(path, errors="replace") as fh:
        for line in fh:
            i, L, code = 0, len(line), False
            while i < L:
                if in_c:
                    j = line.find("*/", i)
                    if j < 0: i = L
                    else: in_c = False; i = j + 2
                    continue
                ch = line[i]
                if ch in " \t\r\n": i += 1
                elif line.startswith("/*", i): in_c = True; i += 2
                elif line.startswith("//", i): break
                elif ch in "\"'":
                    code = True; q = ch; i += 1
                    while i < L and line[i] != q: i += 2 if line[i] == "\\" else 1
                    i += 1
                else: code = True; i += 1
            n += code
    return n
def count(files, label):
    raw = 0; code = 0; by = {}; per = {}
    for f in sorted(files):
        p = os.path.join(src, f)
        with open(p, errors="replace") as fh:
            raw += sum(1 for _ in fh)
        c = code_lines(p); code += c; per[f] = c
        lang = "Assembly" if f.endswith((".S", ".s")) else "C"
        by[lang] = by.get(lang, 0) + c
    return {"files": len(files), "physical_lines": raw, "code_lines": code, "code_lines_by_language": by, "per_file": per}
res = {"counted": "sources of compiled objects (headers not counted)", "builtin": count(builtin, "builtin"), "modules": count(mods, "modules")}
res["generated_not_counted"] = generated
res["builtin_code_lines"] = res["builtin"]["code_lines"]
res["total_code_lines"] = (res["builtin"]["code_lines"] or 0) + (res["modules"]["code_lines"] or 0)
json.dump(res, open(sys.argv[2], "w"), indent=1)
print(json.dumps(res, indent=1))
