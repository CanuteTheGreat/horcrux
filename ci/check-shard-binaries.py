#!/usr/bin/env python3
"""Every binary a Test-shard step or an e2e script runs from target/debug must travel in the hx-bins-api artifact.

The shards do not build: they download hx-bins-api and copy the binaries back. A new binary that the build step
compiles but the pack/unpack lines miss shows up only in the shards, an hour into a landing run (horcrux-relay,
2026-12-26: all four shards red at the vm_isolation step). This lint takes the names from what the shards use and
checks all three places: built (`--bin NAME`), packed (`cp target/debug/NAME hxbins-api/NAME`), unpacked
(`cp hxbins-api/NAME target/debug/NAME`).
"""
import glob
import re
import sys

ci = open(".forgejo/workflows/ci.yml").read()
start = ci.index("Unpack the prebuilt binaries")
shard_part = ci[start:]
# lanes are one file each (ci/run-lanes.py): what they run counts like a shard step
for f in glob.glob("ci/lanes/shard-*/*.sh"):
    shard_part += open(f).read()
names = set(re.findall(r"target/debug/(horcrux[\w-]*)", shard_part))
for f in glob.glob("horcrux-api/tests/*.sh") + glob.glob("horcrux-api/tests/*.py"):
    names |= set(re.findall(r'dirname "\$BIN"\)/(horcrux[\w-]*)', open(f).read()))
bad = []
for n in sorted(names):
    for what, pat in (
        ("built by the build job (--bin)", rf"--bin {re.escape(n)}\b"),
        ("packed (cp target/debug/N hxbins-api/N)", rf"cp target/debug/{re.escape(n)} hxbins-api/{re.escape(n)}\b"),
        ("unpacked (cp hxbins-api/N target/debug/N)", rf"cp hxbins-api/{re.escape(n)} target/debug/{re.escape(n)}\b"),
    ):
        if not re.search(pat, ci):
            bad.append(f"{n}: not {what}")
for b in bad:
    print("FAIL:", b)
print(f"shard binaries: {len(names)} checked ({', '.join(sorted(names))}), {len(bad)} problem(s)")
sys.exit(1 if bad else 0)
