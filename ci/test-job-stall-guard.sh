#!/usr/bin/env bash
# Self-test for job-stall-guard.sh (seconds scale). Exit 0 = all pass.
# a private pid namespace keeps other processes of a busy host out of the CPU/output counters
if [ -z "${JSG_NS:-}" ] && command -v unshare >/dev/null && unshare -Urpf --mount-proc true 2>/dev/null; then
  JSG_NS=1 exec unshare -Urpf --mount-proc bash "$0"
fi
G=$(cd "$(dirname "$0")" && pwd)/job-stall-guard.sh; fail=0
export JOB_STALL_NO_DOCKER=1 GITHUB_RUN_ID=11 GITHUB_JOB=selftest JOB_STALL_DIR=$(mktemp -d)/g JOB_STALL_POLL=1 JOB_STALL_SECS=4 JOB_STALL_KILL_GRACE=1 JOB_STALL_CPU_TICKS=20 GITHUB_WORKSPACE=$(mktemp -d)
export JOB_STALL_DIRS=$GITHUB_WORKSPACE
chk() { if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: got $2 want $3"; fail=1; fi; }
run() { # run CMD as a "step" (same bash flags act uses) while the guard watches; print its exit code
  bash "$G" start >/dev/null; bash --noprofile --norc -e -o pipefail <(printf '%s\n' "$1") >/dev/null 2>&1; rc=$?; bash "$G" report >"$JOB_STALL_DIR.out" 2>&1; echo $rc; }
mkdir -p /tmp/mem-probe; echo "0 Self-test step" > /tmp/mem-probe/marks
chk "silent hang is killed" "$([ "$(run 'sleep 30')" != 0 ] && echo killed)" killed
grep -q "Last step: Self-test step" "$JOB_STALL_DIR/stalled" && chk "message names the last step" 1 1 || chk "message names the last step" 0 1
chk "output is progress" "$(run 'for i in 1 2 3 4 5 6 7 8; do echo t$i; sleep 1; done')" 0
chk "cpu is progress" "$(run 'end=$((SECONDS+8)); while [ $SECONDS -lt $end ]; do :; done')" 0
chk "file change is progress" "$(run 'for i in 1 2 3 4 5 6 7 8; do date +%s%N > $GITHUB_WORKSPACE/f; sleep 1; done')" 0
# a process of ANOTHER job on the same host (other run id) is never touched by the kill
bash "$G" start >/dev/null; sleep 1; GITHUB_RUN_ID=22 sleep 9876 & foreign=$!
bash --noprofile --norc -e -o pipefail <(printf '%s\n' 'sleep 30') >/dev/null 2>&1; sleep 1
if kill -0 $foreign 2>/dev/null; then echo "ok   another job's process survives the stall kill"; kill $foreign; else echo "FAIL foreign process was killed"; fail=1; fi
bash "$G" report >/dev/null 2>&1
rm -f /tmp/mem-probe/marks; rmdir /tmp/mem-probe 2>/dev/null
exit $fail
