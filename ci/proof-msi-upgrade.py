#!/usr/bin/env python3
"""Read real MSIs with msiinfo (msitools) and apply Windows Installer's upgrade rule to the Upgrade table rows the MSI itself carries.
usage: proof-msi-upgrade.py DIR VERSION...   (DIR/<VERSION>/horcrux-guest-tools-<VERSION>-x64.msi, oldest first)"""
import glob
import re
import subprocess
import sys

d, versions = sys.argv[1], sys.argv[2:]


def export(msi, table):
    out = subprocess.run(["msiinfo", "export", msi, table], capture_output=True, text=True, check=True).stdout.splitlines()
    return [ln.split("\t") for ln in out[3:] if ln.strip()]   # 3 header lines of an .idt


def tup(s):
    return tuple(int(x) for x in s.split(".")[:3])


msis = []
for v in versions:
    (f,) = glob.glob("%s/%s/horcrux-guest-tools-%s-x64.msi" % (d, v, v))
    pv = dict(export(f, "Property"))["ProductVersion"]
    assert re.fullmatch(r"\d+\.\d+\.\d+", pv) and tup(pv)[0] < 256 and tup(pv)[1] < 256 and tup(pv)[2] < 65536, (v, pv)
    print("%-10s ProductVersion %-9s %s" % (v, pv, f.split("/")[-1]))
    msis.append((v, pv, export(f, "Upgrade")))
# what is installed on machines today: the last published guest tools MSI carried the raw Cargo version as ProductVersion
legacy = [("published 0.1.5", "0.1.5", None)]
ok = True
for i, (vn, pn, up) in enumerate(msis):
    for j, (vo, po, _) in enumerate(legacy + msis):
        if vo == vn:
            continue
        detected = False
        for row in up:
            vmin, vmax, attr = row[1], row[2], int(row[4] or 0)
            if attr & 2:   # msidbUpgradeAttributesOnlyDetect: the downgrade guard, not the upgrade
                continue
            lo, hi = (tup(vmin) if vmin else (0, 0, 0)), (tup(vmax) if vmax else (999, 0, 0))
            below = (tup(po) >= lo if not (attr & 256) else tup(po) >= lo) and (tup(po) <= hi if attr & 512 else tup(po) < hi)
            detected |= below
        want = j < len(legacy) or (i > j - len(legacy))
        print("  installing %-9s over %-9s -> %s" % (vn, vo, "upgrade" if detected else "NOT an upgrade"), "" if detected == want else "   <-- WRONG")
        ok &= detected == want
sys.exit(0 if ok else 1)
