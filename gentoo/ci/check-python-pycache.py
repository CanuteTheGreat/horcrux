#!/usr/bin/env python3
"""Fail when an ebuild ships Python outside site-packages and does not clear the unowned bytecode an installed system already has there.

Why (upgrade-path nightly 60222, 2026-12-24): the ISO build deletes every *.pyc and drops them from Portage's package records
(build/live-iso/common/vdb-prune.py, "regenerated on first import"). The first run of a program as root writes them back, owned by no package.
Merging the next revision of the package that ships those modules then reports "Detected file collision(s) ... merged despite file
collisions" and, with FEATURES=collision-protect, refuses the whole merge. Packages that install into site-packages are covered by their
eclass; a package that puts Python in /usr/lib/<name>, /usr/share/<name> or /opt must remove the unowned bytecode itself, in pkg_setup:

    horcrux_drop_unowned_pyc /usr/lib/<name>          (the function is copied into each ebuild: see sys-apps/horcrux-be/horcrux-be-1-r7.ebuild)

What counts as "ships byte-compiled Python outside site-packages" (comments are ignored): only a package whose own merge installs *.pyc can collide
with a stray one. A package that installs .py with plain doins ships no bytecode, so its merge has nothing to collide with (the stale stray is
rewritten by Python on the next import), and a script run directly writes none.
  * `python_moduleinto /abs/path` (a relative argument is below site-packages: fine): python_domodule then installs and compiles there
  * `python_optimize <dir>` of a directory that is not site-packages
What counts as handled: the inline qfile/rm loop over /__pycache__/*.pyc in pkg_setup (horcrux-be-1-r7), a call `horcrux_drop_unowned_pyc <dir>` (any `*drop_unowned_pyc` call, not its definition), or a line
`# pyc-lint: allow <reason>` anywhere in the ebuild (the reason is required: say why no stray bytecode can exist, e.g. the package is never updated).

Usage: check-python-pycache.py [dir ...]   (default: the overlay this script lives in; run it against every overlay of ours:
horcrux, patronus, ctg-private-overlay, canutethegreat-overlay).  Exit 1 when a violation is found; prints file:line: reason.
"""
import os
import re
import sys

SKIP_DIRS = {".git", "target", "node_modules", "__pycache__", "tests", "orig"}
SITE = re.compile(r"site-packages|python_get_sitedir|python-exec|python_get_scriptdir|PYTHON_SITEDIR")
ALLOW = re.compile(r"#[ \t]*pyc-lint:[ \t]*allow[ \t]+\S+")
CALL = re.compile(r"^\s*[\w]*drop_unowned_pyc\s+(?!\(\))\S", re.M)
# the inline form (sys-apps/horcrux-be-1-r7): a pkg_setup loop over <dir>/__pycache__/*.pyc that asks qfile and rm's the unowned ones
INLINE = re.compile(r"/__pycache__/\*\.pyc.*?qfile.*?\brm\b|/__pycache__/\*\.pyc.*?\brm\b.*?qfile", re.S)


def strip(text):
    """the ebuild without comments (a # inside a quoted string is rare in these files; a line that starts with # is dropped, a trailing ` # ...` too)"""
    out = []
    for ln in text.splitlines():
        out.append("" if ln.lstrip().startswith("#") else re.sub(r"\s#\s.*$", "", ln))
    return out


def violations(text):
    lines = strip(text)
    found = []
    for i, ln in enumerate(lines, 1):
        m = re.match(r"\s*python_moduleinto\s+(\S+)", ln)
        if m and re.match(r"""["']?(/|\$\{?(EPREFIX|ED)\b)""", m.group(1)) and not SITE.search(m.group(1)):
            found.append((i, f"python_moduleinto {m.group(1)}: Python outside site-packages"))
        m = re.match(r"\s*python_optimize\s+(\S+)", ln)
        if m and not SITE.search(m.group(1)):
            found.append((i, f"python_optimize {m.group(1)}: Python outside site-packages"))
    return found


def handled(text):
    code = "\n".join(strip(text))
    return bool(ALLOW.search(text)) or bool(CALL.search(code)) or bool(INLINE.search(code))


def check_text(name, text):
    v = violations(text)
    if not v or handled(text):
        return []
    return [f"{name}:{ln}: {why}; call horcrux_drop_unowned_pyc <dir> from pkg_setup (see gentoo/ci/check-python-pycache.py) or add '# pyc-lint: allow <reason>'" for ln, why in v]


def main(argv):
    roots = argv[1:] or [os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")]
    bad, n = [], 0
    for root in roots:
        for dp, dirs, files in os.walk(root):
            dirs[:] = [d for d in dirs if d not in SKIP_DIRS]
            for f in files:
                if f.endswith(".ebuild"):
                    p = os.path.join(dp, f)
                    n += 1
                    bad += check_text(os.path.relpath(p), open(p, errors="replace").read())
    for b in bad:
        print(b)
    print(f"check-python-pycache: {n} ebuilds, {len(bad)} violation(s)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
