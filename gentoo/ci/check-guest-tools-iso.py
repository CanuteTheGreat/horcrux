#!/usr/bin/env python3
"""Guard the guest-tools-ISO shipping contract (the bug: the node looked for the CD at its default path and nothing installed it).

1. The path the node reads by default (horcrux-common/src/console.rs, [console] guest_tools_iso) must be exactly the path the
   package installs to (HX_TOOLS_DIR/HX_TOOLS_NAME in ci/guest-tools-iso.ebuild.in and in every cut ebuild).
2. An ebuild may only RDEPEND on app-emulation/horcrux-guest-tools-iso when that package has at least one cut ebuild; an atom with
   no ebuild makes every `emerge horcrux-bin` fail with "no ebuilds to satisfy".
3. The in-guest agent package (app-emulation/horcrux-guest-tools) is never a dependency of the node: it is the wrong package.
Usage: check-guest-tools-iso.py [repo_root]   (default: the repo this script is in)
"""
import glob, os, re, sys

root = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
bad = []
def read(p):
    with open(os.path.join(root, p)) as f:
        return f.read()

m = re.search(r'guest_tools_iso:\s*"([^"]+)"\.into\(\)', read("horcrux-common/src/console.rs"))
if not m:
    sys.exit("check-guest-tools-iso: cannot find the guest_tools_iso default in horcrux-common/src/console.rs")
default = m.group(1)

def installed_path(text, where):
    d = re.search(r'^HX_TOOLS_DIR="([^"]+)"', text, re.M)
    n = re.search(r'^HX_TOOLS_NAME="([^"]+)"', text, re.M)
    if not (d and n):
        bad.append(f"{where}: HX_TOOLS_DIR/HX_TOOLS_NAME not set")
        return None
    return d.group(1).rstrip("/") + "/" + n.group(1)

pkgdir = os.path.join("gentoo", "app-emulation", "horcrux-guest-tools-iso")
cut = sorted(glob.glob(os.path.join(root, pkgdir, "horcrux-guest-tools-iso-*.ebuild")))
for path, where in [(os.path.join("ci", "guest-tools-iso.ebuild.in"), "ci/guest-tools-iso.ebuild.in")] + \
                    [(os.path.relpath(c, root), os.path.relpath(c, root)) for c in cut]:
    got = installed_path(read(path), where)
    if got and got != default:
        bad.append(f"{where} installs {got} but the node reads {default}: pick one and make both agree")

for d, _, files in os.walk(os.path.join(root, "gentoo")):
    for f in files:
        if not f.endswith(".ebuild"):
            continue
        p = os.path.join(d, f)
        text = "\n".join(l for l in open(p).read().splitlines() if not l.lstrip().startswith("#"))
        deps = " ".join(x.group(1) for x in re.finditer(r'^(?:R|P)DEPEND\+?="(.*?)"', text, re.S | re.M))
        rel = os.path.relpath(p, root)
        if re.search(r'app-emulation/horcrux-guest-tools(?![-\w])', deps) and "horcrux-guest-tools-iso" not in rel and os.path.basename(d) != "horcrux-guest-tools":
            bad.append(f"{rel} depends on app-emulation/horcrux-guest-tools (the in-guest agent); the node needs app-emulation/horcrux-guest-tools-iso")
        if "app-emulation/horcrux-guest-tools-iso" in deps and not cut:
            bad.append(f"{rel} depends on app-emulation/horcrux-guest-tools-iso but {pkgdir} has no ebuild yet: cut one first (ci/bump-guest-tools-iso.sh)")

for b in bad:
    print("FAIL", b)
print(f"{len(bad)} problem(s)" if bad else f"ok - the node default and the package agree on {default}")
sys.exit(1 if bad else 0)
