#!/usr/bin/env python3
"""Gate: a kernel-module binpkg (zfs, zfs-kmod, nvidia-drivers, anything linux-mod-r1/dist-kernel) must match the image's kernel.

Why: sys-fs/zfs-2.4.4 built against gentoo-kernel-bin was served to a source-kernel host (6.18.68-gentoo-dist). It installed its modules into
/lib/modules/6.18.68-gentoo-dist-bin and its postinst ran dracut for that nonexistent kernel: no initramfs, a kernel without ZFS (2026-12-18).

  check-kmod-binpkg-kver.py --kver REL [--rootfs DIR] [BINPKG|DIR ...]
    --kver REL   the image's kernel release (name of its /lib/modules/<REL>)
    --rootfs DIR a rootfs: /lib/modules must hold no kernel directory other than REL, and every *.ko under it lives in REL
    BINPKG|DIR   .gpkg.tar / .tbz2 / .xpak binpkgs (dirs are searched): every lib/modules/<X>/ they install must have X == REL
Exit 1 on any mismatch. Packages that install no modules are ignored.
"""
import argparse
import os
import re
import subprocess
import sys

MOD_RE = re.compile(r"^(?:\./)?(?:usr/)?lib/modules/([^/]+)/")


def tar_list(cmd, data=None):
    p = subprocess.run(cmd, input=data, capture_output=True)
    return p.stdout.decode("utf-8", "replace").splitlines() if p.returncode == 0 else None


def binpkg_paths(path):
    """installed paths of a binpkg: gpkg (outer tar -> */image.tar.<comp>) or legacy tbz2/xpak (compressed tar + trailer)"""
    outer = tar_list(["tar", "-tf", path])
    if outer is not None and any(re.search(r"/image\.tar", n) for n in outer):
        name = next(n for n in outer if re.search(r"/image\.tar", n))
        img = subprocess.run(["tar", "-xOf", path, name], capture_output=True)
        if img.returncode != 0:
            return None
        return tar_list(["tar", "-tf", "-"], img.stdout)
    return tar_list(["tar", "-tjf", path]) or outer


def kernels_of(paths):
    return {m.group(1) for m in (MOD_RE.match(p) for p in paths) if m}


def check_binpkg(path, kver):
    paths = binpkg_paths(path)
    if paths is None:
        return [f"{path}: cannot list contents (unreadable binpkg)"]
    bad = sorted(kernels_of(paths) - {kver})
    return [f"{path}: installs modules for kernel {k!r}, image kernel is {kver!r}" for k in bad]


def check_rootfs(root, kver):
    mods = os.path.join(root, "lib/modules")
    errs = []
    if not os.path.isdir(mods):
        return [f"{mods}: missing"]
    for d in sorted(os.listdir(mods)):
        full = os.path.join(mods, d)
        if d != kver and os.path.isdir(full) and any(f.endswith((".ko", ".ko.xz", ".ko.zst", ".ko.gz")) for _, _, fs in os.walk(full) for f in fs):
            errs.append(f"{full}: modules for kernel {d!r} but the image kernel is {kver!r}")
    return errs


def main(argv=None):
    ap = argparse.ArgumentParser()
    ap.add_argument("--kver", required=True)
    ap.add_argument("--rootfs")
    ap.add_argument("pkgs", nargs="*")
    a = ap.parse_args(argv)
    errs, n = [], 0
    if a.rootfs:
        errs += check_rootfs(a.rootfs, a.kver)
    for p in a.pkgs:
        files = [os.path.join(r, f) for r, _, fs in os.walk(p) for f in fs if re.search(r"\.(gpkg\.tar|tbz2|xpak)$", f)] if os.path.isdir(p) else [p]
        for f in sorted(files):
            n += 1
            errs += check_binpkg(f, a.kver)
    for e in errs:
        print("FAIL:", e, file=sys.stderr)
    print(f"check-kmod-binpkg-kver: kernel {a.kver}, {n} binpkg(s)" + (", rootfs " + a.rootfs if a.rootfs else "") + (": FAILED" if errs else ": ok"))
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main())
