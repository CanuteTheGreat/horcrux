#!/usr/bin/env python3
"""Release alarm, light version (2026-12-31): an install with the DEFAULT update settings (Stable, In-series) must be offered the newest published
horcrux-bin by the normal update, from every build a published image can carry.

  check-default-install-updates.py OVERLAY [TOOL]

OVERLAY is a checkout of the overlay as machines sync it (the published horcrux-overlay, or gentoo/ of main); TOOL defaults to the
horcrux-update-policy of this checkout. The real tool writes the mask for every installed build; the newest version that is neither masked nor
an alias is what `emerge -uUND @world` takes. While no release exists (no plain X.Y.Z, no candidate) that must be the newest daily, from every older
installed build, whatever its series. Exit 1 with one line per build that would be left behind; the red is the release alarm: the published
packages do not reach the machines. The real-Portage version of the same check is tools/update-policy-proof/overlay_resolves.py (release_alarm).
"""
import importlib.machinery
import importlib.util
import os
import re
import shutil
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
OVERLAY = sys.argv[1]
TOOL = sys.argv[2] if len(sys.argv) > 2 else os.path.join(HERE, "..", "sys-apps", "horcrux-autoupdate", "files", "horcrux-update-policy")
PKG = "app-emulation/horcrux-bin"


def load(path):
    loader = importlib.machinery.SourceFileLoader("hxpolicy", path)
    spec = importlib.util.spec_from_loader("hxpolicy", loader)
    m = importlib.util.module_from_spec(spec)
    loader.exec_module(m)
    return m


def main():
    m = load(TOOL)
    tmp = tempfile.mkdtemp()
    try:
        m.ROOT = tmp
        m.VDB = tmp + "/var/db/pkg"
        m.MASK = tmp + "/etc/portage/package.mask/horcrux-update-policy"
        m.STATE_DIR = tmp + "/state"
        m.sh = lambda argv, timeout=60: (127, "no tools")
        os.environ["HX_UP_REPO"], os.environ["HX_UP_ARCH"] = OVERLAY, "amd64"
        everything = m.overlay_versions(PKG, repo=OVERLAY, aliases=True)          # what Portage sees in the overlay
        # "released" is decided HERE, from the files, not by the tool under test: a daily is released by being published, a release only with the marker
        for e in everything:
            with open(f"{OVERLAY}/{PKG}/horcrux-bin-{e['version']}.ebuild", errors="replace") as f:
                text = f.read()
            e["released"] = e["kind"] == "daily" or re.search(r"(?m)^#\s*horcrux-release(-date)?:", text) is not None
        offered = [e for e in everything if not e["alias"] and e.get("released", True) and e["keyworded"]]
        if not offered:
            print("FAIL: the overlay offers no released horcrux-bin at all")
            return 1
        if any(e["kind"] != "daily" for e in offered):
            print("ok   a release exists: the per-track proofs cover the default install")
            return 0
        newest = max((e["version"] for e in offered), key=lambda v: __import__("functools").cmp_to_key(m.vercmp)(v))
        policy = {"track": "stable", "updates": "in-series"}
        bad = 0
        checked = 0
        for e in everything:
            inst = e["version"]
            if not e["alias"] and not e.get("released", True):
                continue                                                           # a template is no installed build
            if m.vercmp(inst, newest) >= 0:
                continue
            shutil.rmtree(m.VDB, ignore_errors=True)
            os.makedirs(f"{m.VDB}/{PKG}-{inst}")
            with open(f"{m.VDB}/{PKG}-{inst}/repository", "w") as f:
                f.write("horcrux\n")
            atoms, _ = m.desired_mask(policy, repo=OVERLAY, arch="amd64")
            masked = {a[len("=" + PKG + "-"):] for a, _w in atoms if a.startswith("=" + PKG + "-")}
            visible = [x["version"] for x in everything if x["version"] not in masked and not x["alias"] and x.get("released", True) and x["keyworded"]]
            took = max(visible + [inst], key=lambda v: __import__("functools").cmp_to_key(m.vercmp)(v)) if visible or inst else None
            checked += 1
            if took != newest:
                bad += 1
                print(f"FAIL RELEASE ALARM: installed {inst}, default settings: the normal update takes {took}, the newest published is {newest}")
        if bad:
            print(f"FAIL: {bad} of {checked} installed builds are left behind by the default settings")
            return 1
        print(f"ok   every installed build ({checked}) with the default settings gets {newest}")
        return 0
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
