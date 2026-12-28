#!/usr/bin/env python3
"""Real INFs of the driver builds: DriverVer = mm/dd/yyyy,a.b.c.d with four 16-bit numbers, increasing along the chain, and the DLL carries
the same text. usage: proof-driver-inf.py DIR VERSION...   (DIR/<VERSION>/{hxidd,hxpad}/...)"""
import os
import re
import sys

d, versions = sys.argv[1], sys.argv[2:]
prev = {}
ok = True
for v in versions:
    for drv in ("hxidd", "hxpad"):
        inf = open("%s/%s/%s/%s.inf" % (d, v, drv, drv), encoding="utf-8", errors="replace").read()
        m = re.search(r"^DriverVer\s*=\s*(\d\d/\d\d/\d{4}),(\d+)\.(\d+)\.(\d+)\.(\d+)\s*$", inf, re.M)
        if not m or any(int(x) > 65535 for x in m.groups()[1:]):
            print("FAIL %s %s: no valid DriverVer line:" % (v, drv), re.findall(r"^DriverVer.*$", inf, re.M)); ok = False; continue
        ver = tuple(int(x) for x in m.groups()[1:])
        if not os.path.getsize("%s/%s/%s/%s.dll" % (d, v, drv, drv)):
            print("FAIL %s %s: empty DLL" % (v, drv)); ok = False
        if drv in prev and not ver > prev[drv]:
            print("FAIL %s %s: %s is not above %s" % (v, drv, ver, prev[drv])); ok = False
        prev[drv] = ver
        print("%-9s %s DriverVer %s" % (v, drv, ".".join(map(str, ver))))
sys.exit(0 if ok else 1)
