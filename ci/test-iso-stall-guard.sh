#!/usr/bin/env bash
# Self-test for iso-stall-guard.sh (seconds-scale via ISO_STALL_SECS). Exit 0 = all pass.
G=$(cd "$(dirname "$0")" && pwd)/iso-stall-guard.sh; fail=0
export ISO_STALL_POLL=1 ISO_STALL_KILL_GRACE=1 ISO_STALL_CPU_TICKS=20
chk() { if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: got $2 want $3"; fail=1; fi; }
# 1. silent hang (sleep) is killed after the stall window with 124
ISO_STALL_SECS=4 bash "$G" -- sleep 60 >/dev/null 2>&1; chk "silent hang killed (124)" $? 124
# 2. chatty slow command is NOT killed even though it outlives the window
ISO_STALL_SECS=3 bash "$G" -- bash -c 'for i in 1 2 3 4 5 6 7 8; do echo tick $i; sleep 1; done' >/dev/null 2>&1; chk "output = progress (0)" $? 0
# 3. silent but CPU-busy command is NOT killed
ISO_STALL_SECS=3 bash "$G" -- bash -c 'end=$((SECONDS+8)); while [ $SECONDS -lt $end ]; do :; done' >/dev/null 2>&1; chk "cpu = progress (0)" $? 0
# 4. silent, idle, but files change under --watch: NOT killed
d=$(mktemp -d); ( for i in 1 2 3 4 5 6 7 8; do sleep 1; date +%s%N > "$d/f"; done ) &
ISO_STALL_SECS=3 bash "$G" --watch "$d" -- sleep 8 >/dev/null 2>&1; chk "file growth = progress (0)" $? 0; rm -rf "$d"
# 5. exit status is passed through
bash "$G" -- bash -c 'echo hi; exit 7' >/dev/null 2>&1; chk "exit status passthrough (7)" $? 7
# 6. a hang's children are killed too (no orphan sleep)
ISO_STALL_SECS=3 bash "$G" -- bash -c 'sleep 7777 & wait' >/dev/null 2>&1; sleep 1
if ps -eo comm=,args= | awk '$1=="sleep" && $2=="7777"{f=1} END{exit !f}'; then echo "FAIL orphan left"; pkill -x -f '^sleep 7777$'; fail=1; else echo "ok   no orphan after stall kill"; fi
exit $fail
