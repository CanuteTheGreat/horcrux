#!/usr/bin/env python3
"""pkgcheck-error regression gate (QA 2026-11-30): two classes of pkgcheck *errors* that the overlay kept shipping.

  1. every IUSE flag of an ebuild must be described: a <use><flag name=..> entry in the package's metadata.xml, unless it is a
     real ::gentoo GLOBAL flag (GLOBAL below, a subset of gentoo's profiles/use.desc). Else pkgcheck: "unknown USE flag(s)".
  2. no `:=` slot operator inside an `|| ( )` group in a dependency variable (pkgcheck: "= slot operator used inside || block").
Usage: check-use-docs.py [overlay_dir]
"""
import os, re, sys

root = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
# global USE flags (gentoo profiles/use.desc) the overlay's ebuilds rely on; add here only after checking use.desc
GLOBAL = {"systemd", "gnome", "pam", "doc", "test", "debug", "selinux", "static-libs", "udev", "X", "wayland", "gtk", "kernel_linux",
          "bluetooth", "cups", "dbus", "elogind", "ssl", "sqlite", "zstd"}
# near-verbatim ::gentoo copies (their IUSE is mostly global flags / computed names; pkgcheck passes them)
EXEMPT = {"app-emulation/qemu", "sys-cluster/ceph"}
bad = []

def assign(text, name):
    return [m.group(1) for m in re.finditer(r'^\s*%s\+?="(.*?)"' % name, text, re.S | re.M)]

for d, _, files in sorted(os.walk(root)):
    for f in sorted(files):
        if not f.endswith(".ebuild"):
            continue
        path = os.path.join(d, f)
        if os.path.relpath(d, root) in EXEMPT:
            continue
        raw = open(path).read()
        if raw.lstrip().startswith("# horcrux-alias"):
            continue  # an alias of a pruned build (ci/overlay-aliases.py): the identity of what was installed then, flags long gone included
        text = "\n".join(l for l in raw.splitlines() if not l.lstrip().startswith("#"))
        meta = os.path.join(d, "metadata.xml")
        doc = set(re.findall(r'<flag\s+name="([^"]+)"', open(meta).read())) if os.path.exists(meta) else set()
        flags = set()
        for body in assign(text, "IUSE"):
            flags |= {w.lstrip("+-") for w in body.split()}
        for fl in sorted(x for x in flags - doc - GLOBAL if "$" not in x):
            bad.append("%s: IUSE flag '%s' not described in metadata.xml (add <use><flag name=\"%s\">...</flag></use>)" % (os.path.relpath(path, root), fl, fl))
        for var in ("DEPEND", "RDEPEND", "BDEPEND", "PDEPEND", "IDEPEND"):
            for body in assign(text, var):
                # innermost-out scan: any || ( ... ) group containing ':=' (nesting-aware)
                tokens = body.split(); depth_or = []
                prev = None
                for tok in tokens:
                    if tok == "(":
                        depth_or.append(prev == "||" or (bool(depth_or) and depth_or[-1]))
                    elif tok == ")":
                        depth_or.pop() if depth_or else None
                    elif tok.endswith(":=") or ":=" in tok:
                        if depth_or and depth_or[-1]:
                            bad.append("%s: %s has ':=' inside an || ( ) group: %s" % (os.path.relpath(path, root), var, tok))
                    prev = tok
if bad:
    print("pkgcheck-error gate FAILED:"); print("\n".join(bad)); sys.exit(1)
print("pkgcheck-error gate ok")
