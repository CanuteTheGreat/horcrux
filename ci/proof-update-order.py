#!/usr/bin/env python3
"""The version order of the update checks, against real Portage (portage.versions.vercmp): ci/relkit.py, horcrux-update-policy (API/CLI/UI
read its output), horcrux-wait-binary and the Rust vercmp of the API (compiled from the real source). usage: proof-update-order.py VC-BINARY"""
import importlib.machinery
import importlib.util
import itertools
import os
import subprocess
import sys

ROOT = os.getcwd()
from portage.versions import vercmp as real  # noqa: E402


def load(path, name):
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    m = importlib.util.module_from_spec(spec)
    loader.exec_module(m)
    return m


rk = load(ROOT + "/ci/relkit.py", "relkit")
pol = load(ROOT + "/gentoo/sys-apps/horcrux-autoupdate/files/horcrux-update-policy", "pol")
wb = load(ROOT + "/gentoo/sys-apps/horcrux-autoupdate/files/horcrux-wait-binary", "wb")
rs = sys.argv[1]   # the Rust vercmp of horcrux-api (src/api/system_admin/portage_tree.rs), compiled from the real source by ci/proof-version-formats.sh
VS = ["0.1.0", "0.1.0_p202612232020", "0.1.5", "0.1.347", "0.2.0_pre", "0.2.0_pre202612281330", "0.2.0_pre202701020100", "0.2.0", "0.2.0-r1",
      "0.2.1_pre202701090100", "0.2.1", "0.3.0_rc1", "0.3.0", "1.0.0", "9999"]
impls = {"relkit": rk.vercmp, "update-policy": pol.vercmp, "wait-binary": wb.vercmp}
if os.path.exists(rs):
    impls["rust"] = lambda a, b: int(subprocess.run([rs, a, b], capture_output=True, text=True).stdout)
bad = 0
for a, b in itertools.permutations(VS, 2):
    want = real(a, b)
    for n, f in impls.items():
        got = f(a, b)
        if (got > 0) - (got < 0) != want:
            bad += 1
            print("DIFF %-13s %s vs %s: %s, Portage says %s" % (n, a, b, got, want))
print("%d comparisons x %d implementations (%s), %d differ from Portage" % (len(VS) * (len(VS) - 1), len(impls), ", ".join(impls), bad))
# the chain the task names: last published -> dev build -> release counts as an update everywhere
chain = ["0.1.0_p202612232020", "0.2.0_pre202612281330", "0.2.0_pre202701020100", "0.2.0"]
for a, b in zip(chain, chain[1:]):
    for n, f in impls.items():
        if f(b, a) <= 0 or f(a, b) >= 0:
            bad += 1
            print("NOT AN UPDATE for %s: %s -> %s" % (n, a, b))
# a Cargo version handed to a Portage-order check: 0.2.0-dev is the unstamped dev line = 0.2.0_pre
for n, f in impls.items():
    for cargo, rel, newer, older in (("0.2.0-dev", None, "0.2.0", "0.1.5"),):
        try:
            c = rk.to_portage(cargo)
            ok = f(c, "0.2.0") < 0 and f(c, "0.1.5") > 0 and f(c, "0.2.0_pre202612281330") < 0
        except Exception as e:  # noqa: BLE001
            ok = False
        if not ok:
            bad += 1
            print("Cargo 0.2.0-dev as %s is not between 0.1.5 and 0.2.0 for %s" % (rk.to_portage(cargo), n))
# the Rust vercmp of the API may also be handed the Cargo string itself (`horcrux version`, /api/health/detailed say 0.2.0-dev)
if "rust" in impls:
    for a, b, want in (("0.2.0-dev", "0.2.0", -1), ("0.2.0-dev", "0.2.0_pre202612281330", -1), ("0.2.0-dev", "0.1.5", 1), ("0.2.0", "0.2.0-dev", 1)):
        got = impls["rust"](a, b)
        if got != want:
            bad += 1
            print("RUST vercmp(%s, %s) = %s, want %s" % (a, b, got, want))
sys.exit(1 if bad else 0)
