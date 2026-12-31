#!/usr/bin/env python3
# A stand-in for `zfs` and `zpool` in the helper's tests: state in STATE (json), every call appended to LOG.
# Only what the helper's operations call is understood; anything else exits 2 so a test notices a new call shape.
import json, os, sys
STATE, LOG = sys.argv[1], sys.argv[2]
argv = sys.argv[3:]
prog = os.path.basename(sys.argv[0])
open(LOG, "a").write(prog + " " + " ".join(argv) + "\n")
st = json.load(open(STATE))
D = st["datasets"]
def save():
    json.dump(st, open(STATE, "w"))
def die(m, c=1):
    sys.stderr.write(m + "\n"); sys.exit(c)
def opts(a):
    o, rest, i = {}, [], 0
    while i < len(a):
        if a[i] == "--":
            rest += a[i + 1:]; break
        if a[i] in ("-o", "-t", "-V", "-i"):
            o.setdefault(a[i], []).append(a[i + 1]); i += 2; continue
        if a[i].startswith("-"):
            o[a[i]] = True; i += 1; continue
        rest.append(a[i]); i += 1
    return o, rest
if prog.startswith("zpool"):
    sub = argv[0]
    if sub == "scrub": sys.exit(0)
    if sub == "list": print("tank\t10G\t1G\t9G\tONLINE\t10%"); sys.exit(0)
    if sub == "status": print("  pool: " + argv[-1]); sys.exit(0)
    sys.exit(2)
sub, o, rest = argv[0], *opts(argv[1:])
def props(name, prop):
    d = D[name]["props"].get(prop)
    return d if d else ["-", "-"]
if sub == "version": print("zfs-2.2.0"); sys.exit(0)
if sub == "get":
    cols = o.get("-o", ["name,property,value,source"])[0]
    if "-p" in o and not "-o" in o:
        for p in rest[0].split(","): print(f"{rest[1]}\t{p}\t1\t-")
        sys.exit(0)
    if cols == "property,value":
        name = rest[-1]
        if name not in D: die(f"cannot open '{name}': dataset does not exist")
        if "-s" in o:
            for k, (v, s) in D[name]["props"].items():
                if s == "local": print(f"{k}\t{v}")
            sys.exit(0)
        for p in rest[0].split(","):
            v = D[name]["type"] if p == "type" else D[name].get("volsize", 0) if p == "volsize" else D[name].get("mounted", "no") if p == "mounted" else props(name, p)[0]
            print(f"{p}\t{v}")
        sys.exit(0)
    prop, name = rest[0], rest[1]
    names = [n for n in D if n == name or (("-r" in o) and n.startswith(name + "/"))]
    if not names: die(f"cannot open '{name}': dataset does not exist")
    for n in sorted(names):
        if cols == "value":
            print(D[n].get("volsize", 0) if prop == "volsize" else props(n, prop)[0])
        else:
            v, s = props(n, prop); print(f"{n}\t{v}\t{s}")
    sys.exit(0)
if sub == "list":
    cols = o.get("-o", [""])[0]
    name = rest[0]
    names = [n for n in D if n == name or (("-r" in o) and n.startswith(name + "/"))]
    if not names: die(f"cannot open '{name}': dataset does not exist")
    for n in sorted(names):
        if cols == "name,type,mounted": print(f"{n}\t{D[n]['type']}\t{D[n].get('mounted','no')}")
        elif cols == "used,avail": print("1073741824\t10737418240")
        else: print(n)
    sys.exit(0)
if sub == "create":
    name = rest[0]
    if name in D: die("dataset already exists")
    parent = name.rsplit("/", 1)[0]
    if "/" in parent and parent not in D: die("parent does not exist")
    pr = {}
    for kv in o.get("-o", []):
        k, v = kv.split("=", 1); pr[k] = [v, "local"]
    D[name] = {"type": "volume", "props": pr, "volsize": int(o["-V"][0])} if "-V" in o else {"type": "filesystem", "props": pr}
    save(); sys.exit(0)
if sub == "destroy":
    name = rest[0]
    base = name.split("@")[0]
    if base not in D: die("dataset does not exist")
    kids = [n for n in D if n.startswith(base + "/")]
    if kids and "-r" not in o: die("filesystem has children")
    if "@" in name: sys.exit(0)
    for n in kids + [base]: del D[n]
    save(); sys.exit(0)
if sub in ("snapshot", "rollback"): sys.exit(0)
if sub == "rename":
    D[rest[1]] = D.pop(rest[0]); save(); sys.exit(0)
if sub == "inherit":
    D[rest[1]]["props"].pop(rest[0], None); save(); sys.exit(0)
if sub == "clone":
    pr = {}
    for kv in o.get("-o", []):
        k, v = kv.split("=", 1); pr[k] = [v, "local"]
    D[rest[1]] = {"type": "volume", "props": pr, "volsize": 1048576}; save(); sys.exit(0)
if sub == "set":
    k, v = rest[0].split("=", 1); name = rest[1]
    if k == "volsize": D[name]["volsize"] = int(v)
    else: D[name]["props"][k] = [v, "local"]
    save(); sys.exit(0)
if sub == "send": sys.stdout.write("STREAM"); sys.exit(0)
if sub == "receive":
    data = sys.stdin.read(); name = rest[0]
    D[name] = {"type": "volume", "props": {}, "volsize": 1048576}; save(); sys.exit(0)
sys.exit(2)
