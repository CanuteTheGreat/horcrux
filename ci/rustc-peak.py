#!/usr/bin/env python3
"""Run a command (the rustc of a big crate, started by ci/rustc-big-lock.sh) and warn when its peak memory comes within 0.5 GiB of the
job container's memory limit.

  ci/rustc-peak.py CMD ARGS...

Why (2026-12-29, run 67031): horcrux-api (lib, all features) was killed at the 6 GiB limit of the kvm runner's job container with 5.85 GB
resident, a build that had been green hours before. Nothing had jumped; the crate needs ~5 GB and a build with full debuginfo 5.7+, so every
other workflow's build sat on the edge and failed at random. No budget was hit, because only a few ci.yml jobs run ci/mem-probe.sh.
This runs inside every job that installs Rust (ci/install-rust.sh), costs one getrusage call and prints one line per big crate:

  RUSTC-PEAK horcrux_api (lib): 4.93 GB = 4.59 GiB of the job limit 6.00 GiB, 1.41 GiB free     (and a ::warning:: below 0.5 GiB free)

The peak is the kernel's ru_maxrss of the compile (exact, not sampled). The limit is the cgroup's (v2 memory.max, v1
memory.limit_in_bytes) or $RW_PEAK_LIMIT_BYTES; no limit = no warning. A compile the kernel killed is reported the same way, with exit 137.
The line is also appended to $RW_PEAK_LOG (default /tmp/rw-rustc-peak.log). Never changes the exit status of the command.
"""
import os, resource, subprocess, sys

HEADROOM = 0.5 * 2**30


def limit_bytes():
    v = os.environ.get("RW_PEAK_LIMIT_BYTES", "")
    if v.isdigit():
        return int(v)
    for f in ("/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes"):
        try:
            v = open(f).read().strip()
        except OSError:
            continue
        if v.isdigit() and int(v) < 2**50:  # "max" or a huge number = unlimited
            return int(v)
    return 0


def main(argv):
    if not argv:
        return 2
    name, kind = "?", "lib"
    for i, a in enumerate(argv):
        if a == "--crate-name" and i + 1 < len(argv):
            name = argv[i + 1]
        if a == "--crate-type" and i + 1 < len(argv):
            kind = argv[i + 1]
        if a == "--test":
            kind = "test"
    try:
        rc = subprocess.call(argv)
    except OSError as e:
        print("rustc-peak: cannot run %s: %s" % (argv[0], e), file=sys.stderr)
        return 127
    peak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss * 1024  # Linux: kB
    lim = limit_bytes()
    gib = 2**30
    msg = "RUSTC-PEAK %s (%s): %.2f GB = %.2f GiB" % (name, kind, peak / 1e9, peak / gib)
    if lim:
        msg += " of the job limit %.2f GiB, %.2f GiB free" % (lim / gib, (lim - peak) / gib)
    if rc in (-9, 137):
        msg += "  (killed by the kernel, exit 137)"
    print(msg, file=sys.stderr)
    try:
        with open(os.environ.get("RW_PEAK_LOG", "/tmp/rw-rustc-peak.log"), "a") as f:
            f.write(msg + "\n")
    except OSError:
        pass
    if lim and peak > lim - HEADROOM:
        print("::warning title=rustc memory::%s. Within 0.5 GiB of the job's memory limit: the next growth of the crate kills this job at random. "
              "Cut the crate (ci/mem-budget.json, ci/rustc-big-lock.sh) before it does." % msg, file=sys.stderr)
    return 128 - rc if rc < 0 else rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
