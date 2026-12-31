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
# Seconds since the epoch without starting a program: bash's own EPOCHSECONDS. The job image's multi-call coreutils once refused one
# `date` call ("Security violation: Requested utility `date` does not match executable name", run 71718, pids.current 103) and the
# probe called that a process limit. `date` is only the fallback for a bash older than 5.0.
now_s() { now=${EPOCHSECONDS:-}; [ -n "$now" ] || now=$(date +%s); }
# A killed sampler stays a zombie when the container's PID 1 does not reap (act: `tail -f`), and kill -0 succeeds on a zombie: look at the state.
sampler_alive() {
    kill -0 "$1" 2>/dev/null || return 1
    local st; st=$(awk '{print $3}' "/proc/$1/stat" 2>/dev/null)
    [ "$st" != Z ] && [ "$st" != X ]
}
dir=${MEM_PROBE_DIR:-/tmp/mem-probe}
cg=${MEM_PROBE_CGROUP:-/sys/fs/cgroup}   # the override is for ci/test-mem-probe.sh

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
    now_s; echo "$now setup" > "$dir/marks"
    if [ -f "$dir/pid" ] && sampler_alive "$(cat "$dir/pid")"; then
        exit 0
    fi
    : > "$dir/forkfail"
    : > "$dir/loop.err"
    rm -f "$dir/pids-peak"
    # the sampler's own stderr is kept: a shell whose fork is refused says so there ("fork: retry: Resource temporarily unavailable")
    nohup setsid "$0" _loop > /dev/null 2> "$dir/loop.err" &
    echo $! > "$dir/pid"
    ;;
_loop)
    ppeak=0
    while :; do
        read_mem
        # Process count of the job's cgroup (builtin read: no fork) and a fork canary: the sampler forks a subshell every second;
        # a refused fork shows up as a failed subshell. Both end in `report`, which turns the job red (2026-12-30: a test fake
        # answered without its own program, "basename" had not started; nothing in the job said why).
        if [ -r "$cg/pids.current" ]; then
            read -r pcur < "$cg/pids.current"
            if [ "${pcur:-0}" -gt "$ppeak" ]; then ppeak=$pcur; echo "$ppeak" > "$dir/pids-peak"; fi
        fi
        now_s; stamp=$now
        # the fork canary: a subshell is a fork and nothing else; only a refused fork (EAGAIN, bash: "fork: retry") fails it. A program
        # that exits non-zero or refuses to run (a multi-call utility) is not a process limit, so no program is started for this.
        ( : ) 2>> "$dir/loop.err" || echo "sampler could not fork after ${SECONDS}s, pids.current ${pcur:-?}" >> "$dir/forkfail"
        # One ps per second. Line 1 of the output is the largest process (a rustc is named after its crate: rustc:horcrux_api);
        # the rest are the big rustc processes as "<crate>:<kind> <rss kB>" for the per-crate memory budget (ci/mem-budget.py).
        # kind = release|dev + -test (--test), -bin (a binary: the final link and any LTO) or -check (metadata only: cargo check / clippy)
        ps -eo rss=,comm=,args= --sort=-rss 2>/dev/null | head -12 | awk -v now="$stamp" -v out="$dir/crates" '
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
        echo "${stamp:-0} ${cur:-0} ${anon:-0} ${top:-0 ?}" >> "$dir/samples"
        # The kernel killed something in this container (its own memory limit): the victim is the biggest process, so name the
        # largest one of the sample before the kill. `report` prints it as "job memory limit: PROGRAM, SIZE" (ci/host-oom.py reads it).
        if [ -r "$cg/memory.events" ]; then
            kills=$(awk '$1=="oom_kill"{print $2}' "$cg/memory.events")
            if [ "${kills:-0}" -gt "${lastkills:-0}" ]; then
                now_s; echo "$now ${prevtop:-0 ?} kills=$kills" >> "$dir/oomkills"
            fi
            lastkills=${kills:-0}
        fi
        prevtop="${top:-0 ?}"
        sleep 1
    done
    ;;
mark)
    mkdir -p "$dir"
    now_s; echo "$now ${2:-step}" >> "$dir/marks"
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
        MEM_LIMIT_BYTES="$limit" python3 "$(dirname "$0")/mem-budget.py" "$dir/crates" || true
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
    # Processes: the peak against the cgroup's limit, and the red result when a fork was refused. A refused fork makes a shell
    # carry on with an empty answer (a test fake that logs nothing and exits 0), so it must stop the job with its own message.
    failrc=0
    if [ -r "$cg/pids.max" ]; then
        pmax=$(cat "$cg/pids.max")
        pk=""
        [ -r "$cg/pids.peak" ] && pk=$(cat "$cg/pids.peak")
        [ -z "$pk" ] && [ -r "$dir/pids-peak" ] && pk=$(cat "$dir/pids-peak")
        echo "MEM-PROBE pids: peak ${pk:-?} of limit $pmax ($(tr '\n' ' ' < "$cg/pids.events" 2>/dev/null))"
        refused=$(awk '$1=="max"{print $2}' "$cg/pids.events" 2>/dev/null)
        if [ "${refused:-0}" -gt 0 ] 2>/dev/null; then
            echo "::error::job process limit: $refused fork(s) were refused at the job container's limit of $pmax processes (peak ${pk:-?}); tests that ran meanwhile can give wrong answers, this is not a test failure"
            failrc=1
        fi
    fi
    if [ -s "$dir/forkfail" ] || grep -q -E 'fork: retry|Cannot fork|Resource temporarily unavailable' "$dir/loop.err" 2>/dev/null; then
        echo "::error::job process limit: a process could not be started in this job ($(head -1 "$dir/forkfail" 2>/dev/null; head -1 "$dir/loop.err" 2>/dev/null | tr '\n' ' ')); tests that ran meanwhile can give wrong answers, this is not a test failure"
        failrc=1
    fi
    # A job the kernel cut down at its own memory limit says so in its own last lines, so nobody reads it as a flaky test
    # (the landing train looks for this exact text: "job memory limit: PROGRAM, SIZE").
    kills=""
    [ -r "$cg/memory.events" ] && kills=$(awk '$1=="oom_kill"{print $2}' "$cg/memory.events")
    if [ "${kills:-0}" -gt 0 ] 2>/dev/null; then
        n=0
        lim=""
        case "$limit" in ''|*[!0-9]*) ;; *) lim="$((limit / 1073741824)) GiB" ;; esac
        if [ -s "$dir/oomkills" ]; then
            while read -r _ rss prog _; do
                n=$((n + 1))
                echo "job memory limit: ${prog#rustc:}, $(awk -v k="$rss" 'BEGIN{printf "%.1f GiB", k/1048576}')  (killed by the kernel at the job container's ${lim:+$lim }limit; not a test failure)"
            done < "$dir/oomkills"
        fi
        if [ "$n" -eq 0 ]; then
            echo "job memory limit: unknown program, size unknown  (oom_kill $kills in the job container's memory.events; not a test failure)"
        fi
        echo "::error::job memory limit: the kernel killed $kills process(es) of this job at its memory limit; this is not a test failure"
    fi
    [ "$failrc" = 0 ] || exit 1
    ;;
*)
    echo "usage: $0 start | mark <label> | report" >&2
    exit 2
    ;;
esac
