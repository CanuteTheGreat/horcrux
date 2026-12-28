#!/usr/bin/env python3
"""No script cuts the workspace version by itself.

The workspace version is `X.Y.Z` or `X.Y.Z-dev`. Every target has its own rules (Gentoo, deb, rpm, apk, pacman, MSI, INF DriverVer, Apple,
Android, ISO volume ids ...) and ci/relkit.py is the ONE place that knows them (`relkit.py format FMT`). A script that reads Cargo.toml and
trims, appends or reuses the version on its own is how `0.2.0-dev` became `horcrux-guest-tools-iso-0.2.0-dev_p...ebuild` (2026-12-28,
"Invalid ebuild name" on every machine). This check fails on every tracked script, workflow or ebuild that:
  * reads the [workspace.package] block or `^version = "` of a Cargo.toml itself (use `relkit.py cargo-version`), or
  * cuts a `-dev` suffix off a version (`${v%-dev}`, `sed 's/-dev//'`, `.removesuffix("-dev")`).
Exceptions are listed below WITH the reason; each must only DISPLAY the version (no name, no package field, no ordering).
Usage: check-version-sources.py [ROOT]    (exit 1 on a violation, prints file:line)
"""
import os
import re
import subprocess
import sys

READ = re.compile(r"""workspace\\?\.package|\^version\s*=\s*\\?["']|\^version\\s|\bversion\\s\*=\\s\*""")
CUT = re.compile(r"""%-dev\b|-dev\)?\s*//|s[/|,#]-dev[/|,#]|removesuffix\(["']-dev|rstrip\(["']-dev|\.replace\(["']-dev|\$\{[A-Za-z_]+/-dev""")
SKIP_SUFFIX = (".rs", ".md", ".lock", ".json", ".txt", ".toml", ".svg", ".png", ".html")

# path -> why it may read the version itself
ALLOWED = {
    "ci/relkit.py": "the one place",
    "ci/check-version-sources.py": "this check",
    "ci/test_relkit_formats.py": "tests the check",
    "Cargo.toml": "the source",
    "build/live-iso/project/Dockerfile.app": "build-info VERSION= is the display text (`horcrux version`); changing it would rebuild every image",
    "gentoo/app-emulation/horcrux/horcrux-0.1.0.ebuild": "/usr/lib/horcrux-release HORCRUX_VERSION= display text, no name or ordering",
    "gentoo/app-emulation/horcrux/horcrux-9999.ebuild": "/usr/lib/horcrux-release HORCRUX_VERSION= display text, no name or ordering",
}


def tracked(root):
    out = subprocess.run(["git", "-C", root, "ls-files", "-z"], capture_output=True, text=True, check=True).stdout
    return [f for f in out.split("\0") if f]


def violations(root, files=None):
    bad = []
    for f in files if files is not None else tracked(root):
        if f in ALLOWED or f.endswith(SKIP_SUFFIX) or f.startswith(("docs/", "target/")):
            continue
        p = os.path.join(root, f)
        try:
            with open(p, encoding="utf-8") as fh:
                text = fh.read()
        except (UnicodeDecodeError, OSError):
            continue
        for n, line in enumerate(text.splitlines(), 1):
            if READ.search(line) and "Cargo.lock" not in line and "Cargo.toml" in text:
                bad.append("%s:%d reads the workspace version itself (use ci/relkit.py cargo-version / format): %s" % (f, n, line.strip()[:110]))
            elif CUT.search(line):
                bad.append("%s:%d cuts the -dev suffix itself (use ci/relkit.py format ...): %s" % (f, n, line.strip()[:110]))
    return bad


if __name__ == "__main__":
    root = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
    bad = violations(root)
    for b in bad:
        print("FAIL", b)
    print("%d script(s) cut the version themselves" % len(bad) if bad else "ok - every version comes from ci/relkit.py")
    sys.exit(1 if bad else 0)
