#!/bin/bash
# The wait for "failed" must follow progress: a slow boot loop that keeps moving is waited for, a stuck one is reported after IDLE_SECS.
# Red against the old `wait_for 150 <state is failed>` (a fixed clock): the fake supervisor below needs longer than the clock but never stands still.
set -u
HERE=$(cd "$(dirname "$0")" && pwd); . "$HERE/wait-lib.sh"
W=$(mktemp -d); trap 'rm -rf "$W"; kill $(jobs -p) 2>/dev/null' EXIT; export WAIT_POLL=0.2
S=$W/status.json; fail=0
put() { printf '{"state":"%s","total_restarts":%s}' "$1" "$2" > "$S.tmp"; mv "$S.tmp" "$S"; }
slow_loop() { # starting/backoff pairs, one step per $1 s, then failed
	put starting 0; for n in 1 2 3; do sleep "$1"; put backoff $n; sleep "$1"; put starting $n; done; sleep "$1"; put failed 4
}
# 1: 8 steps of 1 s = 8 s in total: more than a fixed 6 s clock, yet it never stands still for 3 s
rm -f "$S"; slow_loop 1 & 
wait_for_fixed() { local n=$1; shift; while [ "$n" -gt 0 ]; do "$@" && return 0; sleep 1; n=$((n-1)); done; return 1; }
if wait_for_fixed 6 grep -q '"failed"' "$S" 2>/dev/null; then echo "FAIL: the premise is wrong, the fixed clock was enough"; fail=1; else echo "ok: a fixed 6 s clock gives up on this loop (the old test's mistake)"; fi
wait; rm -f "$S"; slow_loop 1 &
if wait_state "$S" failed 3 "$W/tl" > /dev/null; then echo "ok: slow but moving loop is waited for"; else echo "FAIL: gave up on a loop that kept moving"; fail=1; fi
grep -q "failed restarts=4" "$W/tl" || { echo "FAIL: timeline lacks the end: $(cat $W/tl)"; fail=1; }
wait
# 2: a supervisor that stops moving in "starting" is reported, with its last state
rm -f "$S"; put starting 1
out=$(wait_state "$S" failed 2 "$W/tl2"); rc=$?
if [ $rc = 1 ] && [ "$out" = "starting 1" ]; then echo "ok: a stuck supervisor is reported as stuck in 'starting 1'"; else echo "FAIL: rc=$rc out=$out"; fail=1; fi
# 3: no status file at all
rm -f "$S"; out=$(wait_state "$S" failed 1 "$W/tl3"); rc=$?
[ $rc = 2 ] && echo "ok: missing status file is told apart" || { echo "FAIL: rc=$rc"; fail=1; }
exit $fail
