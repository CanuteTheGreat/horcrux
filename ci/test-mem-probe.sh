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
# processes: the peak is reported; refused forks (pids.events max > 0) or a sampler that could not start a program turn `report` red with
# the line "job process limit"; a quiet job stays green
echo 34848 > "$t/cg/pids.max"; echo 28 > "$t/cg/pids.peak"; echo 5 > "$t/cg/pids.current"; printf 'max 0\n' > "$t/cg/pids.events"
rm -f "$t/probe/oomkills"
bash "$here/mem-probe.sh" start; sleep 1.5
out="$(bash "$here/mem-probe.sh" report 2>&1)" || { echo "FAIL: report red on a job without refused forks"; exit 1; }
echo "$out" | grep -q 'MEM-PROBE pids: peak 28 of limit 34848' || { echo "FAIL: no pids line"; exit 1; }
echo "$out" | grep -q 'job process limit' && { echo "FAIL: process-limit error without a refused fork"; exit 1; }
printf 'max 3\n' > "$t/cg/pids.events"
bash "$here/mem-probe.sh" start; sleep 1.5
if out="$(bash "$here/mem-probe.sh" report 2>&1)"; then echo "FAIL: report green although forks were refused"; exit 1; fi
echo "$out" | grep -q '::error::job process limit: 3 fork(s) were refused' || { echo "FAIL: no process-limit message"; exit 1; }
printf 'max 0\n' > "$t/cg/pids.events"
# a refused fork seen by the sampler's canary: red with the process-limit message
bash "$here/mem-probe.sh" start; sleep 1.5
echo "sampler could not fork after 7s" >> "$t/probe/forkfail"
if out="$(bash "$here/mem-probe.sh" report 2>&1)"; then echo "FAIL: report green although the sampler could not fork"; exit 1; fi
echo "$out" | grep -q 'job process limit: a process could not be started' || { echo "FAIL: no start-failure message"; exit 1; }
# bash itself says "fork: retry" in the sampler's stderr: red
bash "$here/mem-probe.sh" start; sleep 1.5
echo "mem-probe.sh: fork: retry: Resource temporarily unavailable" >> "$t/probe/loop.err"
if out="$(bash "$here/mem-probe.sh" report 2>&1)"; then echo "FAIL: report green although bash reported fork: retry"; exit 1; fi
echo "$out" | grep -q 'job process limit' || { echo "FAIL: no process-limit message for fork: retry"; exit 1; }
# NOT a process limit: a multi-call coreutils that refuses `date` (run 71718, 103 processes of 34848). The sampler must not call date at all
# (EPOCHSECONDS), and if a program were refused the job stays green: a `date` that always fails on the PATH.
mkdir -p "$t/bin"
printf '#!/bin/sh\necho "Security violation: Requested utility \`date\` does not match executable name" >&2\nexit 1\n' > "$t/bin/date"; chmod +x "$t/bin/date"
echo 103 > "$t/cg/pids.current"
# the sampler `report` killed may still be dying (a slow runner): wait for it, so `start` begins a fresh one and truncates the files of the cases above
for _ in $(seq 50); do [ "$(awk '{print $3}' "/proc/$(cat "$t/probe/pid")/stat" 2>/dev/null || echo Z)" = Z ] && break; sleep 0.2; done
PATH="$t/bin:$PATH" bash "$here/mem-probe.sh" start
: > "$t/probe/forkfail"; : > "$t/probe/loop.err"
# a loaded runner needs more than a second for one sample: wait (up to 30 s) until two samples are there
for _ in $(seq 150); do [ "$(wc -l < "$t/probe/samples")" -ge 2 ] && break; sleep 0.2; done
out="$(PATH="$t/bin:$PATH" bash "$here/mem-probe.sh" report 2>&1)" || { echo "FAIL: report red because date was refused: $out"; exit 1; }
echo "$out" | grep -q 'job process limit' && { echo "FAIL: process-limit error because date was refused"; exit 1; }
awk 'NF>=5 && $1>1000000000 {n++} END{exit !(n>=1)}' "$t/probe/samples" || { echo "FAIL: samples carry no real time stamp"; echo "--- samples:"; cat "$t/probe/samples"; echo "--- loop.err:"; cat "$t/probe/loop.err"; echo "--- pid $(cat "$t/probe/pid" 2>/dev/null): $(kill -0 "$(cat "$t/probe/pid")" 2>&1 && echo alive); bash $BASH_VERSION EPOCHSECONDS=${EPOCHSECONDS:-unset}"; echo "--- processes:"; ps -eo pid,ppid,stat,wchan:16,etimes,args 2>&1 | grep -E "mem-probe|sleep|ps -eo|awk" | grep -v grep | head -20; echo "--- ls:"; ls -la "$t/probe" "$t/bin"; exit 1; }
echo "mem-probe self-test ok"
