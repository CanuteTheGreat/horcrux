#!/usr/bin/env python3
"""Fail the image build as early as the size is knowable: at the end of the variant layer, before the kernel/zfs work, the assembly and the QEMU matrix.

The ISO is delivered as a GitHub release asset and GitHub refuses 2 GiB (2147483648 bytes). Run 323124/323131 (2026-12-23) found out only after the
whole 4-5 h build that the gnome-light ISO was 2232571904 bytes. The ISO is the xz squashfs of this tree plus a fixed boot/EFI part, so its size can be
estimated from the tree: ISO ~= RATIO * (bytes of regular files, hard links once) + OVERHEAD_MB. RATIO/OVERHEAD were measured on the published
2026-12-18 images (gnome-light 7066678395 B of files -> 2100111360 B ISO, kde 6874466764 -> 2064308224, xfce 6360006949 -> 1825570816: the part that is not
squashfs is 146.6-146.8 MB in all three, squashfs/files 0.264-0.279).

usage: size-guard.py BUDGET_FILE [ROOT]     BUDGET_FILE has KEY=VALUE lines: ISO_BUDGET_MB, RATIO, OVERHEAD_MB (see size-budget).
exit 1 (with the biggest directories and packages) when the estimate is over ISO_BUDGET_MB; always prints the estimate.
"""
import os
import subprocess
import sys


def budget(path):
    kv = {}
    for line in open(path):
        line = line.split("#")[0].strip()
        if "=" in line:
            k, v = line.split("=", 1)
            kv[k.strip()] = float(v)
    for k in ("ISO_BUDGET_MB", "RATIO", "OVERHEAD_MB"):
        if k not in kv:
            raise SystemExit(f"size-guard: {path} lacks {k}")
    return kv


def tree_bytes(root):
    seen, total, top = set(), 0, {}
    dev = os.stat(root).st_dev
    for dp, dn, fn in os.walk(root):
        dn[:] = [d for d in dn if os.lstat(os.path.join(dp, d)).st_dev == dev and os.path.join(dp, d) not in ("/proc", "/sys", "/dev")]
        for f in fn:
            try:
                st = os.lstat(os.path.join(dp, f))
            except OSError:
                continue
            if not os.path.isfile(os.path.join(dp, f)) or os.path.islink(os.path.join(dp, f)):
                continue
            if st.st_nlink > 1:
                if (st.st_dev, st.st_ino) in seen:
                    continue
                seen.add((st.st_dev, st.st_ino))
            total += st.st_size
            rel = os.path.relpath(dp, root).split(os.sep)
            key = "/" + "/".join(rel[:3]) if rel[0] != "." else "/"
            top[key] = top.get(key, 0) + st.st_size
    return total, top


def estimate_mb(files_bytes, kv):
    return kv["RATIO"] * files_bytes / 1e6 + kv["OVERHEAD_MB"]


def main():
    kv = budget(sys.argv[1])
    root = sys.argv[2] if len(sys.argv) > 2 else "/"
    total, top = tree_bytes(root)
    est = estimate_mb(total, kv)
    print(f"size-guard: {total / 1e6:.0f} MB of files -> estimated ISO {est:.0f} MB (budget {kv['ISO_BUDGET_MB']:.0f} MB, GitHub limit 2147 MB)")
    if est <= kv["ISO_BUDGET_MB"]:
        return 0
    print("size-guard: OVER BUDGET. Biggest directories (MB):")
    for k, v in sorted(top.items(), key=lambda x: -x[1])[:25]:
        print(f"  {v / 1e6:7.0f} {k}")
    if os.path.isdir(os.path.join(root, "var/db/pkg")) and root == "/":
        sizes = subprocess.run("qsize -S 2>/dev/null | sort -t, -k3 -n -r | head -25", shell=True, capture_output=True, text=True).stdout
        print("size-guard: biggest packages:\n" + sizes)
    print(f"size-guard: the image must shrink by about {(est - kv['ISO_BUDGET_MB']) / kv['RATIO']:.0f} MB of files (or the budget and its measurement must be reviewed)")
    return 1


if __name__ == "__main__":
    sys.exit(main())
