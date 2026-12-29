#!/usr/bin/env bash
# Self-test of the "job memory limit: PROGRAM, SIZE" line of ci/mem-probe.sh report (a fake cgroup directory, no kernel kill needed).
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
t="$(mktemp -d)"; trap 'rm -rf "$t"' EXIT
export MEM_PROBE_CGROUP="$t/cg" MEM_PROBE_DIR="$t/probe"
mkdir -p "$t/cg" "$t/probe"
printf 'low 0\nhigh 0\nmax 5\noom 1\noom_kill 0\n' > "$t/cg/memory.events"
echo 7516192768 > "$t/cg/memory.max"; echo 7000000000 > "$t/cg/memory.peak"
printf 'anon 1000\nfile 1000\nshmem 0\n' > "$t/cg/memory.stat"; echo 1000 > "$t/cg/memory.current"
bash "$here/mem-probe.sh" start
sleep 2.5
bash "$here/mem-probe.sh" mark "kill step"
# the kernel kills the biggest process: the counter moves
printf 'low 0\nhigh 0\nmax 5\noom 2\noom_kill 1\n' > "$t/cg/memory.events"
sleep 2.5
out="$(bash "$here/mem-probe.sh" report)"
# (never echo the fake report: a real job log must not contain a "job memory limit:" line of a self-test)
echo "$out" | tail -3 | grep -q '^job memory limit: .*, [0-9.]* GiB' || { echo "FAIL: no 'job memory limit: PROGRAM, SIZE' line in the last lines"; exit 1; }
echo "$out" | tail -3 | grep -q '7 GiB limit' || { echo "FAIL: limit missing"; exit 1; }
# no kill: no such line
printf 'oom_kill 0\n' > "$t/cg/memory.events"; rm -f "$t/probe/oomkills"
bash "$here/mem-probe.sh" start; sleep 1.5
if bash "$here/mem-probe.sh" report 2>&1 | grep -q 'job memory limit'; then echo "FAIL: line printed without a kill"; exit 1; fi
# headroom check: a rustc within 0.5 GiB of the job limit warns (5.6 GiB of 6 GiB), 5.0 GiB of 6 GiB does not, no limit = no check
printf '1 horcrux_api:dev %s\n' "$((5900 * 1024))" > "$t/crates-hi"; printf '1 horcrux_api:dev %s\n' "$((5000 * 1024))" > "$t/crates-ok"
MEM_LIMIT_BYTES=6442450944 python3 "$here/mem-budget.py" "$t/crates-hi" | grep -q 'MEM-BUDGET YELLOW .*under the job limit' || { echo "FAIL: no headroom warning"; exit 1; }
MEM_LIMIT_BYTES=6442450944 python3 "$here/mem-budget.py" "$t/crates-ok" | grep -q 'under the job limit' && { echo "FAIL: headroom warning at 1.4 GiB free"; exit 1; }
MEM_LIMIT_BYTES=max python3 "$here/mem-budget.py" "$t/crates-hi" | grep -q 'under the job limit' && { echo "FAIL: headroom check without a limit"; exit 1; }
echo "mem-probe self-test ok"
