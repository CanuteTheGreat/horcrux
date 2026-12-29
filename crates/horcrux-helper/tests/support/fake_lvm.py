#!/usr/bin/env python3
# A stand-in for the LVM tools in the helper's tests. argv: STATE LOG VERB args... (state: json {"vgs": {vg: {"lvs": {lv: {...}}}}}).
# Only what the helper's operations call is understood; anything else exits 2 so a test notices a new call shape.
import json, sys
STATE, LOG, verb = sys.argv[1], sys.argv[2], sys.argv[3]
a = sys.argv[4:]
open(LOG, "a").write(verb + " " + " ".join(a) + "\n")
st = json.load(open(STATE))
def save(): json.dump(st, open(STATE, "w"))
def die(m, c=5): sys.stderr.write(m + "\n"); sys.exit(c)
def val(flag):
    return a[a.index(flag) + 1] if flag in a else None
def lvs_of(vg):
    if vg not in st["vgs"]: die("Volume group \"%s\" not found" % vg)
    return st["vgs"][vg]["lvs"]
if verb == "lvs":
    vg = a[-1]; cols = val("-o").split(",")
    for n, r in lvs_of(vg).items():
        m = {"lv_name": n, "lv_tags": ",".join(r.get("tags", [])), "lv_attr": r.get("attr", "-wi-a-----"), "origin": r.get("origin", ""), "lv_size": str(r.get("size", 0))}
        print("  " + "|".join(m[c] for c in cols))
elif verb == "vgs":
    vg = a[-1]; lvs_of(vg); print("  10737418240 5368709120")
elif verb == "lvcreate":
    size = int(val("-L").rstrip("b")); tags = [a[i + 1] for i, x in enumerate(a) if x == "--addtag"]
    if "-s" in a:
        vg, origin = a[-1].split("/"); lvs = lvs_of(vg)
        if origin not in lvs: die("origin missing")
        lvs[val("-n")] = {"tags": tags, "attr": "swi-a-s---", "origin": origin, "size": size}
    else:
        lvs = lvs_of(a[-1])
        if val("-n") in lvs: die("exists")
        lvs[val("-n")] = {"tags": tags, "size": size}
elif verb == "lvremove":
    vg, lv = a[-1].split("/"); del lvs_of(vg)[lv]
elif verb == "lvrename":
    lvs = lvs_of(a[0]); lvs[a[2]] = lvs.pop(a[1])
elif verb == "lvconvert":
    vg, lv = a[-1].split("/"); lvs = lvs_of(vg); r = lvs.pop(lv)
    if not r.get("origin"): die("not a snapshot")
elif verb == "lvextend":
    vg, lv = a[-1].split("/"); lvs_of(vg)[lv]["size"] = int(val("-L").rstrip("b"))
elif verb == "lvchange":
    vg, lv = a[-1].split("/"); r = lvs_of(vg)[lv]
    if "--addtag" in a: r.setdefault("tags", []).append(val("--addtag"))
else:
    sys.exit(2)
save()
