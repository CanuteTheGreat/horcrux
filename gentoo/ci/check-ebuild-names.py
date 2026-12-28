#!/usr/bin/env python3
"""Every ebuild in the overlay must have a name that Portage accepts (PMS 3.2): <pn>-<version>[-rN].ebuild in a directory named <pn>.

2026-12-28: `0.2.0-dev` of Cargo.toml went into horcrux-guest-tools-iso-0.2.0-dev_p202612280159.ebuild. Portage prints "Invalid ebuild name"
on every `emerge` of every installed machine and ignores the file, so the new package never reached anybody. Run by the script that cuts
ebuilds and by overlay-sync.yml right before the overlay is published.
Usage: check-ebuild-names.py [OVERLAY_DIR]   (default: the overlay this script is in)
"""
import os, re, sys

VERSION = r"\d+(\.\d+)*[a-z]?(_(alpha|beta|pre|rc|p)\d*)*(-r\d+)?"
PN = r"[A-Za-z0-9_][A-Za-z0-9+_-]*"


def bad_names(root):
    bad, n = [], 0
    for d, dirs, files in os.walk(root):
        dirs[:] = [x for x in dirs if x not in (".git", "files")]
        for f in files:
            if not f.endswith(".ebuild"):
                continue
            n += 1
            pn = os.path.basename(d)
            if not re.fullmatch(PN, pn) or not re.fullmatch(re.escape(pn) + "-" + VERSION + r"\.ebuild", f):
                bad.append(os.path.relpath(os.path.join(d, f), root))
    return sorted(bad), n


if __name__ == "__main__":
    root = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
    bad, n = bad_names(root)
    for b in bad:
        print("FAIL invalid ebuild name:", b)
    if n == 0:
        sys.exit("FAIL no ebuild found in " + root)
    print("%d of %d ebuild names are invalid" % (len(bad), n) if bad else "ok - %d ebuild names are valid" % n)
    sys.exit(1 if bad else 0)
