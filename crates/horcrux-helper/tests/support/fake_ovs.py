#!/usr/bin/env python3
# A stand-in for ovs-vsctl / ovs-ofctl. argv: STATE LOG PROG args...  (state json: {"bridges": {b: {"marked": bool}}, "ports": {p: {"bridge": b, "marked": bool}}}).
import json, sys
STATE, LOG, prog = sys.argv[1], sys.argv[2], sys.argv[3]
a = sys.argv[4:]
open(LOG, "a").write(prog + " " + " ".join(a) + "\n")
st = json.load(open(STATE))
def save(): json.dump(st, open(STATE, "w"))
def die(m): sys.stderr.write(m + "\n"); sys.exit(1)
if prog == "ovs-ofctl":
    sys.exit(0)
a = [x for x in a if x != "--if-exists"]
if a[:1] == ["--version"]: print("ovs-vsctl (Open vSwitch) 3.1.0")
elif a[0] == "list-br": print("\n".join(st["bridges"]))
elif a[0] == "list-ports": print("\n".join(p for p, v in st["ports"].items() if v["bridge"] == a[1]))
elif a[0] == "get":
    t, n = a[1], a[2]
    if a[3] == "protocols": print("[]")
    else:
        d = st["bridges"] if t == "bridge" else st["ports"]
        if n in d and d[n]["marked"]: print('"1"')
elif a[0] == "port-to-br":
    if a[1] not in st["ports"]: die("no port named " + a[1])
    print(st["ports"][a[1]]["bridge"])
elif a[0] == "add-br":
    if a[1] in st["bridges"]: die("bridge already exists")
    st["bridges"][a[1]] = {"marked": False}
elif a[0] == "del-br": st["bridges"].pop(a[1], None); st["ports"] = {p: v for p, v in st["ports"].items() if v["bridge"] != a[1]}
elif a[0] == "add-port":
    st["ports"][a[2]] = {"bridge": a[1], "marked": "external_ids:horcrux-managed=1" in a}
elif a[0] == "del-port": st["ports"].pop(a[2], None)
elif a[0] == "set" and a[1] == "bridge" and "external_ids:horcrux-managed=1" in a: st["bridges"][a[2]]["marked"] = True
elif a[0] in ("set", "set-fail-mode", "set-controller", "list"): pass
else: sys.exit(2)
save()
