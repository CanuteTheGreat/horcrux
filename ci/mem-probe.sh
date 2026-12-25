#!/usr/bin/env bash
# CI build-memory probe: records the job container's memory use so every
# Rust job reports what it really needs (target: <= 6 GB per job).
#
#   ci/mem-probe.sh start          start a 1 s sampler (background)
#   ci/mem-probe.sh mark <label>   start a new segment (call at the top of a step)
#   ci/mem-probe.sh report         print per-segment peaks + the cgroup's memory.peak
#
# Per segment it reports: wall time, peak cgroup memory (memory.current,
# includes page cache), peak anonymous memory (what really has to fit; page
# cache is reclaimable) and the largest single process (usually one rustc or
# the linker) with its RSS. Works with cgroup v2 (private cgroupns, the
# Docker default) and falls back to cgroup v1 counters.
set -u
dir=/tmp/mem-probe
cg=/sys/fs/cgroup

read_mem() {
    if [ -r "$cg/memory.current" ]; then
        cur=$(cat "$cg/memory.current")
        anon=$(awk '$1=="anon"{print $2}' "$cg/memory.stat")
    elif [ -r "$cg/memory/memory.usage_in_bytes" ]; then
        cur=$(cat "$cg/memory/memory.usage_in_bytes")
        anon=$(awk '$1=="total_rss"{print $2}' "$cg/memory/memory.stat")
    else
        cur=0
        anon=0
    fi
}

case "${1:-}" in
start)
    mkdir -p "$dir"
    : > "$dir/samples"
    : > "$dir/crates"
    echo "$(date +%s) setup" > "$dir/marks"
    if [ -f "$dir/pid" ] && kill -0 "$(cat "$dir/pid")" 2>/dev/null; then
        exit 0
    fi
    nohup setsid "$0" _loop > /dev/null 2>&1 &
    echo $! > "$dir/pid"
    ;;
_loop)
    while :; do
        read_mem
        # One ps per second. Line 1 of the output is the largest process (a rustc is named after its crate: rustc:horcrux_api);
        # the rest are the big rustc processes as "<crate>:<kind> <rss kB>" for the per-crate memory budget (ci/mem-budget.py).
        # kind = release|dev + -test (--test), -bin (a binary: the final link and any LTO) or -check (metadata only: cargo check / clippy)
        ps -eo rss=,comm=,args= --sort=-rss 2>/dev/null | head -12 | awk -v now="$(date +%s)" -v out="$dir/crates" '
            { c = $2; k = ""
              if (c == "rustc") {
                  n = ""; kind = "dev"; link = 0; bin = 0
                  for (i = 3; i <= NF; i++) {
                      if ($i == "--crate-name") n = $(i + 1)
                      if ($i ~ /^opt-level=/ || $i == "-Copt-level") kind = "release"
                      if ($i ~ /^--emit=.*link/) link = 1
                      if ($i == "--test") kind = kind "-test"
                      if ($i == "--crate-type" && $(i + 1) == "bin") bin = 1
                  }
                  if (bin && kind !~ /test/) kind = kind "-bin"
                  if (!link && kind !~ /test/) kind = kind "-check"
                  c = "rustc:" n; k = n ":" kind
              }
              if (NR == 1) top = $1 " " c
              if (k != "" && $1 > 262144) print now, k, $1 >> out
            }
            END { print top > "/dev/stdout" }' > "$dir/top"
        top=$(cat "$dir/top")
        echo "$(date +%s) ${cur:-0} ${anon:-0} ${top:-0 ?}" >> "$dir/samples"
        sleep 1
    done
    ;;
mark)
    mkdir -p "$dir"
    echo "$(date +%s) ${2:-step}" >> "$dir/marks"
    ;;
report)
    [ -f "$dir/pid" ] && kill "$(cat "$dir/pid")" 2>/dev/null
    peak=""
    [ -r "$cg/memory.peak" ] && peak=$(cat "$cg/memory.peak")
    [ -z "$peak" ] && [ -r "$cg/memory/memory.max_usage_in_bytes" ] && peak=$(cat "$cg/memory/memory.max_usage_in_bytes")
    limit=""
    [ -r "$cg/memory.max" ] && limit=$(cat "$cg/memory.max")
    python3 - "$dir" "${peak:-}" "${limit:-}" <<'EOF'
import sys
d, peak, limit = sys.argv[1], sys.argv[2], sys.argv[3]
gib = lambda b: f"{b/2**30:5.2f} GiB"
marks = []
for l in open(f"{d}/marks"):
    p = l.split(None, 1)
    if len(p) == 2:
        marks.append((int(p[0]), p[1].strip()))
samples = []
for l in open(f"{d}/samples"):
    p = l.split()
    if len(p) >= 5:
        samples.append((int(p[0]), int(p[1]), int(p[2]), int(p[3]) * 1024, p[4]))
end = samples[-1][0] if samples else marks[-1][0]
print("MEM-PROBE segment | wall | peak cgroup mem | peak anon | largest process")
tot = [0, 0, (0, "")]
for i, (t0, label) in enumerate(marks):
    t1 = marks[i + 1][0] if i + 1 < len(marks) else end + 1
    seg = [s for s in samples if t0 <= s[0] < t1]
    if not seg:
        continue
    cur = max(s[1] for s in seg)
    anon = max(s[2] for s in seg)
    top = max(seg, key=lambda s: s[3])
    tot[0] = max(tot[0], cur)
    tot[1] = max(tot[1], anon)
    if top[3] > tot[2][0]:
        tot[2] = (top[3], top[4])
    print(f"MEM-PROBE {label:28} | {t1 - t0:5d}s | {gib(cur)} | {gib(anon)} | {gib(top[3])} {top[4]}")
print(f"MEM-PROBE {'JOB TOTAL':28} | {end - marks[0][0]:5d}s | {gib(tot[0])} | {gib(tot[1])} | {gib(tot[2][0])} {tot[2][1]}")
if peak:
    print(f"MEM-PROBE cgroup memory.peak = {gib(int(peak))} (limit {limit or '?'})")
EOF
    # Per-crate peak RSS of every rustc over 1 GiB, then the budget check (a warning, never a red job)
    if [ -s "$dir/crates" ]; then
        sort -k2,2 -k3,3nr "$dir/crates" | awk '!seen[$2]++ && $3 >= 1048576 {printf "MEM-PROBE crate %-34s peak %.2f GiB\n", $2, $3/1048576}'
        python3 "$(dirname "$0")/mem-budget.py" "$dir/crates" || true
    fi
    # Did the kernel ever have to kill anything in this cgroup? memory.peak at the limit is
    # normal (page cache fills the cap and is reclaimed); only oom_kill > 0 means the cap hurt.
    if [ -r "$cg/memory.events" ]; then
        echo "MEM-PROBE memory.events: $(tr '\n' ' ' < "$cg/memory.events")"
        echo "MEM-PROBE memory.stat: $(awk '$1=="anon"||$1=="file"||$1=="shmem"{printf "%s=%.2fGiB ", $1, $2/2^30}' "$cg/memory.stat")"
    fi
    # CPU-minutes the job container's cgroup used (cgroup v2 cpu.stat). Sibling containers started through the
    # host's docker socket are not in this cgroup, so this counts the job's own work (compilers, tests, browsers).
    if [ -r "$cg/cpu.stat" ]; then
        awk '$1=="usage_usec"{u=$2} $1=="user_usec"{us=$2} $1=="system_usec"{sy=$2} END{printf "MEM-PROBE CPU-MIN %.2f (user %.2f + system %.2f)\n", u/6e7, us/6e7, sy/6e7}' "$cg/cpu.stat"
    fi
    ;;
*)
    echo "usage: $0 start | mark <label> | report" >&2
    exit 2
    ;;
esac
