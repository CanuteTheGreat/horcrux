#!/bin/bash
# Waiting for the supervisor to reach a state, judged by PROGRESS, not by a clock that guesses how slow the runner is.
# A nested VM boots in 10 s on a quiet host and in 60 s on a busy one; a boot-looping VM needs (crashes + 1) boots. The supervisor itself bounds every single
# boot (boot_secs) and every pause (backoff_secs), so "the state or the restart counter moved" is the honest sign that it is alive; a run that stands still for
# longer than one boot + one pause is stuck, and that is a product failure the test must report.
#
# wait_state STATUS_JSON WANT IDLE_SECS [TIMELINE_FILE]
#   0 = state WANT reached; 1 = nothing changed for IDLE_SECS (the last state is on stdout); 2 = the status file never appeared in IDLE_SECS.
#   Every change is appended to TIMELINE_FILE as "<seconds since start> <state> restarts=<n>".
wait_state() {
	local f=$1 want=$2 idle=$3 tl=${4:-/dev/null} t0 last_change cur prev="" now
	t0=$(date +%s); last_change=$t0
	while :; do
		cur=$(python3 -c "import json,sys; d=json.load(open(sys.argv[1])); print(d.get('state'), d.get('total_restarts'))" "$f" 2>/dev/null) || cur=""
		now=$(date +%s)
		if [ -n "$cur" ] && [ "$cur" != "$prev" ]; then
			echo "$((now-t0)) ${cur% *} restarts=${cur#* }" >> "$tl"; prev=$cur; last_change=$now
			[ "${cur% *}" = "$want" ] && return 0
		fi
		if [ $((now-last_change)) -ge "$idle" ]; then
			echo "${prev:-no-status}"; [ -z "$prev" ] && return 2; return 1
		fi
		sleep "${WAIT_POLL:-1}"
	done
}
