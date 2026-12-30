#!/usr/bin/env python3
"""The Ceph install must never start a multi-hour compile because its package pins and the published binary packages disagree.

Reads what the Ceph install writes (crates/horcrux-api-handlers/src/handlers/ceph_install.rs: the QEMU USE and keyword pin) and the package index of
every CTG binhost lane, and fails when a lane lacks
  * sys-cluster/ceph (newest version) built for the image's Python target and the install's default USE, or
  * the pinned QEMU version built with USE=rbd, or
  * Boost with the Python bindings for the image's Python target, or OpenBLAS with `cpudetection` (the install pins that flag): without
    them in the lane every node compiled both during the install, about an hour on a small VM (2026-12-28).
A binhost that cannot be reached is reported and skipped (exit 0): this checks consistency, not availability.
Usage: check-ceph-binhost.py [--index LANE=FILE ...]   (files replace the download, for tests)
"""
import re
import sys
import urllib.request
from pathlib import Path

BASE = "https://binhost.errant.solutions"
LANES = ["amd64/openrc", "amd64/systemd", "arm64/openrc", "arm64/systemd"]
PYTHON = "python_targets_python3_14"        # the images' profile builds Python 3.14 only
CEPH_USE = {"cephfs", "mgr", "radosgw", "ssl", "tcmalloc"}   # what a plain `emerge sys-cluster/ceph` on an image enables
SRC = Path(__file__).resolve().parents[2] / "crates/horcrux-api-handlers/src/handlers/ceph_install.rs"


def pin():
    t = SRC.read_text()
    m = re.search(r'QEMU_KEYWORD_ATOM: &str = "=app-emulation/qemu-([0-9.]+)\*"', t)
    if not m or 'QEMU_ATOM} rbd' not in t:
        sys.exit("check-ceph-binhost: cannot find the QEMU pin in ceph_install.rs (changed shape? update this check)")
    if "PYTHON_TARGETS" in t.split("pub fn use_pin()")[1].split("}\n")[0]:
        sys.exit("check-ceph-binhost: use_pin() forces a PYTHON_TARGETS the published binaries do not have")
    return m.group(1)


def entries(text):
    for b in text.split("\n\n"):
        d = dict(l.split(": ", 1) for l in b.splitlines() if ": " in l)
        if "CPV" in d:
            yield d


def vkey(cpv):
    return [int(x) if x.isdigit() else 0 for x in re.split(r"[.-]", cpv.rsplit("-", 1)[0] if cpv.count("-") > 2 else cpv)]


def main(argv):
    local = dict(a.split("=", 1) for a in argv if "=" in a)
    qver = pin()
    bad = []
    for lane in LANES:
        try:
            if lane in local:
                text = Path(local[lane]).read_text()
            else:
                text = urllib.request.urlopen(f"{BASE}/{lane}/Packages", timeout=60).read().decode()
        except Exception as e:  # noqa: BLE001
            print(f"{lane}: binhost not reachable ({e}); skipped")
            continue
        es = list(entries(text))
        ceph = [d for d in es if d["CPV"].startswith("sys-cluster/ceph-")]
        # the newest published version must carry a fitting build
        if not ceph:
            bad.append(f"{lane}: no sys-cluster/ceph at all")
        else:
            newest = max({d["CPV"] for d in ceph}, key=lambda c: [int(x) for x in re.findall(r"\d+", c.split("ceph-")[1])])
            ok = [d for d in ceph if d["CPV"] == newest and PYTHON in d["USE"].split() and CEPH_USE <= set(d["USE"].split())]
            print(f"{lane}: {newest}: {'fits' if ok else 'NO FITTING BUILD'}")
            if not ok:
                bad.append(f"{lane}: {newest} is not published with {PYTHON} and USE {sorted(CEPH_USE)}")
        q = [d for d in es if d["CPV"].startswith(f"app-emulation/qemu-{qver}") and "rbd" in d["USE"].split() and PYTHON in d["USE"].split()]
        print(f"{lane}: qemu-{qver}* with rbd: {'present' if q else 'MISSING'}")
        if not q:
            bad.append(f"{lane}: app-emulation/qemu-{qver}* is not published with USE=rbd and {PYTHON}")
        # the other two packages of the install the official store does not carry reliably (gentoo-binhost: sets/08-ceph-install-deps.txt)
        if lane.startswith("amd64/"):
            bo = [d for d in es if d["CPV"].startswith("dev-libs/boost-") and "python" in d["USE"].split() and PYTHON in d["USE"].split()]
            print(f"{lane}: boost with python: {'present' if bo else 'MISSING'}")
            if not bo:
                bad.append(f"{lane}: dev-libs/boost is not published with USE=python and {PYTHON}")
            ob = [d for d in es if d["CPV"].startswith("sci-libs/openblas-") and "cpudetection" in d["USE"].split()]
            print(f"{lane}: openblas with cpudetection: {'present' if ob else 'MISSING'}")
            if not ob:
                bad.append(f"{lane}: sci-libs/openblas is not published with USE=cpudetection")
    if bad:
        print("\n".join("FAIL " + b for b in bad))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
