#!/usr/bin/env python3
"""Run a command (the rustc of a big crate, started by ci/rustc-big-lock.sh) and warn when its peak memory comes within 0.5 GiB of the
job container's memory limit.

  ci/rustc-peak.py CMD ARGS...

Why (2026-12-29, run 67031): horcrux-api (lib, all features) was killed at the 6 GiB limit of the kvm runner's job container with 5.85 GB
resident, a build that had been green hours before. Nothing had jumped; the crate needs ~5 GB and a build with full debuginfo 5.7+, so every
other workflow's build sat on the edge and failed at random. No budget was hit, because only a few ci.yml jobs run ci/mem-probe.sh.
This runs inside every job that installs Rust (ci/install-rust.sh), costs one getrusage call and prints one line per big crate:

  RUSTC-PEAK horcrux_api (lib): anon 4.20 GiB (rustc 4.20, job 4.31), rss 4.59 GiB = 4.93 GB; job limit 6.00 GiB, 1.69 GiB free
  (and a ::warning:: below 0.5 GiB free)

Two numbers: "rss" is the kernel's ru_maxrss of the compile (exact; it also counts the file-backed pages of the mapped dependency
metadata, ~0.7 GB), "anon" is the anonymous memory of the compile's process tree and of the whole job cgroup sampled every 50 ms (what the
kernel's OOM killer counts: run 67031 died with anon-rss 5.85 GB). The warning uses the larger of the two anon figures; rss is reported
for comparison with older measurements. The limit is the cgroup's (v2 memory.max, v1 memory.limit_in_bytes) or $RW_PEAK_LIMIT_BYTES
(the job cgroup is then not sampled); no limit = no warning. A compile the kernel killed is reported the same way, with exit 137.
Above RW_PEAK_FAIL_GB (6.0 GB) of the rustc tree the check `rustc-peak-budget` FAILS the job (exit 1) after the compile; from 80 % of it
(RW_PEAK_WARN_FRAC) it warns.
The line is also appended to $RW_PEAK_LOG (default /tmp/rw-rustc-peak.log). Never changes the exit status of the command, except for that budget failure.
"""
import os, resource, subprocess, sys, threading, time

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


def crate_budget(name):
    try:
        import json
        return float(json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "mem-budget.json"))).get("rustc_peak_gb", {}).get(name, 6.0))
    except (OSError, ValueError, AttributeError):
        return 6.0


def anon_bytes(pid, proportional):
    # A linker fork inherits rustc's pages until exec. RssAnon counts those
    # pages in both processes. Pss_Anon divides them among the mappings.
    # Keep the cheap status read for a lone compiler and older kernels.
    if proportional:
        try:
            with open(f"/proc/{pid}/smaps_rollup") as rollup:
                for line in rollup:
                    if line.startswith("Pss_Anon:"):
                        return int(line.split()[1]) * 1024
        except (OSError, ValueError):
            pass
    try:
        with open(f"/proc/{pid}/status") as status:
            for line in status:
                if line.startswith("RssAnon:"):
                    return int(line.split()[1]) * 1024
    except (OSError, ValueError):
        pass
    return 0


def tree_anon(pid):
    """Discover the tree before sampling so parent and child use the same accounting."""
    todo, seen = [pid], set()
    while todo:
        p = todo.pop()
        if p in seen:
            continue
        seen.add(p)
        try:
            tasks = os.listdir(f"/proc/{p}/task")
        except OSError:
            continue
        for t in tasks:
            try:
                with open(f"/proc/{p}/task/{t}/children") as children:
                    todo.extend(map(int, children.read().split()))
            except (OSError, ValueError):
                continue
    return sum(anon_bytes(p, len(seen) > 1) for p in seen)


def cgroup_anon():
    for f, key in (("/sys/fs/cgroup/memory.stat", "anon"), ("/sys/fs/cgroup/memory/memory.stat", "total_rss")):
        try:
            for l in open(f):
                k, _, v = l.partition(" ")
                if k == key:
                    return int(v)
        except OSError:
            pass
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
    use_cgroup = "RW_PEAK_LIMIT_BYTES" not in os.environ
    peaks = {"tree": 0, "job": 0}
    stop = threading.Event()

    seen = os.environ.get("RW_PEAK_SEEN_FILE")  # self-test hook: the sampler writes the largest tree figure it has seen here

    def sample(pid):
        while not stop.is_set():
            t = tree_anon(pid)
            if t > peaks["tree"] and seen:
                try:
                    with open(seen + ".tmp", "w") as f:
                        f.write(str(t))
                    os.replace(seen + ".tmp", seen)
                except OSError:
                    pass
            peaks["tree"] = max(peaks["tree"], t)
            if use_cgroup:
                peaks["job"] = max(peaks["job"], cgroup_anon())
            stop.wait(0.05)

    try:
        proc = subprocess.Popen(argv)
    except OSError as e:
        print("rustc-peak: cannot run %s: %s" % (argv[0], e), file=sys.stderr)
        return 127
    th = threading.Thread(target=sample, args=(proc.pid,), daemon=True)
    th.start()
    rc = proc.wait()
    stop.set()
    th.join(1)
    peak = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss * 1024  # Linux: kB
    lim = limit_bytes()
    gib = 2**30
    anon = max(peaks["tree"], peaks["job"])
    msg = "RUSTC-PEAK %s (%s): anon %.2f GiB (rustc %.2f, job %.2f), rss %.2f GiB = %.2f GB" % (
        name, kind, anon / gib, peaks["tree"] / gib, peaks["job"] / gib, peak / gib, peak / 1e9)
    if lim:
        msg += "; job limit %.2f GiB, %.2f GiB free" % (lim / gib, (lim - anon) / gib)
    if rc in (-9, 137):
        msg += "  (killed by the kernel, exit 137)"
    print(msg, file=sys.stderr)
    try:
        with open(os.environ.get("RW_PEAK_LOG", "/tmp/rw-rustc-peak.log"), "a") as f:
            f.write(msg + "\n")
    except OSError:
        pass
    if lim and anon > lim - HEADROOM:
        print("::warning title=rustc memory::%s. Within 0.5 GiB of the job's memory limit: the next growth of the crate kills this job at random. "
              "Cut the crate (ci/mem-budget.json, ci/rustc-big-lock.sh) before it does." % msg, file=sys.stderr)
    # the budget check "rustc-peak-budget" (2026-12-30): a compile of a big crate that needed more than RW_PEAK_FAIL_GB (default 6.0 GB = 5.59 GiB) of
    # anonymous memory fails the job that built it, so the branch that grows the crate is the red one and not a random later job at the kernel's limit
    # (Build-1 of main run 69561: the release build of horcrux-api needed 6.5 GiB and was killed in a 7 GiB container). The rustc process tree only,
    # not the job cgroup (other crates compile next to it). RW_PEAK_FAIL_GB=0 turns it off.
    # the budget of a crate: $RW_PEAK_FAIL_GB (the self-test, 0 = off) over "rustc_peak_gb" of ci/mem-budget.json (per crate, e.g. the web UI
    # crates 4.5) over 6.0
    try:
        budget = float(os.environ.get("RW_PEAK_FAIL_GB") or crate_budget(name)) * 1e9
    except ValueError:
        budget = 6.0e9
    # early warning (2026-12-31, horcrux-ui went from 5.5 to 6.16 GB in a week and only the failure told us): from 80 % of the budget on every
    # compile says so in a ::warning::, weeks before the check blocks a landing. RW_PEAK_WARN_FRAC changes the fraction (0 = off).
    try:
        frac = float(os.environ.get("RW_PEAK_WARN_FRAC", "0.8"))
    except ValueError:
        frac = 0.8
    if rc == 0 and budget > 0 and frac > 0 and frac * budget < peaks["tree"] <= budget:
        print("::warning title=rustc-peak-budget::rustc-peak-budget: %s (%s) needs %.2f GB of memory to compile (rustc process tree), %d %% of the "
              "%.1f GB budget (warning from %d %%). Split the crate or move heavy code out before it blocks a landing (docs/design/ui-crate-split.md, "
              "ci/rustc-peak.py)." % (name, kind, peaks["tree"] / 1e9, round(100 * peaks["tree"] / budget), budget / 1e9, round(100 * frac)),
              file=sys.stderr)
    if rc == 0 and budget > 0 and peaks["tree"] > budget:
        print("::error title=rustc-peak-budget::rustc-peak-budget: %s (%s) needed %.2f GB of memory to compile (rustc process tree), budget %.1f GB. "
              "Do not raise the job memory: split the crate or move the heavy code out (see ci/rustc-peak.py, ci/mem-budget.json)." % (
                  name, kind, peaks["tree"] / 1e9, budget / 1e9), file=sys.stderr)
        return 1
    return 128 - rc if rc < 0 else rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
