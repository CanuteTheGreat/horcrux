#!/usr/bin/env bash
# iso-stall-guard.sh [--stall-min N] [--poll S] [--watch GLOB]... -- CMD [ARGS...]
# Run CMD; kill its whole process group only when it makes NO PROGRESS for N minutes (default 120). There is no wall-clock cap:
# a build that keeps producing output / files / CPU runs as long as it needs (Ron 2026-11-30: kill on stall evidence, not time).
# Progress = ANY of (checked every --poll seconds, default 60):
#   1. CMD wrote a line to stdout/stderr
#   2. a file under a --watch glob (e.g. the ISO out dir) was modified within the last poll window
#   3. the CPU time (utime+stime) of CMD's process tree grew by >= ISO_STALL_CPU_TICKS (default 100 = 1 CPU-second) since the last poll
#   4. ISO_STALL_PROBE (optional shell command, e.g. a docker/BuildKit CPU probe) exits 0
# On stall: print "::error::iso-stall-guard: no progress ..." with the process tree, TERM the group, KILL after 30 s, exit 124.
# Otherwise exits with CMD's status. ISO_STALL_LOG appends one line per poll.
set -u
stall_min=${ISO_STALL_MIN:-120}; poll=${ISO_STALL_POLL:-60}; watch=()
while [ $# -gt 0 ]; do
  case $1 in
    --stall-min) stall_min=$2; shift 2 ;;
    --poll) poll=$2; shift 2 ;;
    --watch) watch+=("$2"); shift 2 ;;
    --) shift; break ;;
    *) break ;;
  esac
done
[ $# -gt 0 ] || { echo "usage: iso-stall-guard.sh [--stall-min N] [--poll S] [--watch GLOB] -- CMD..." >&2; exit 2; }
st=$(mktemp -d); trap 'rm -rf "$st"' EXIT
now() { printf '%(%s)T' -1; }
now > "$st/hb"; now > "$st/out"
last_signal=start
# CMD runs in its own session (so the whole group can be signalled); every output line refreshes $st/out
setsid bash -c 'o=$1; shift; "$@" 2>&1 | { while IFS= read -r l || [ -n "$l" ]; do printf "%s\n" "$l"; printf "%(%s)T" -1 > "$o"; done; }; exit "${PIPESTATUS[0]}"' _ "$st/out" "$@" &
cmd=$!
tree_cpu() { # utime+stime (clock ticks) over every process of CMD's session (CMD is its own session leader)
  awk -v sid="$cmd" 'FNR==1{ l=$0; sub(/^.*\) /,"",l); n=split(l,f," "); if (f[4]==sid) s+=f[12]+f[13] } END{print s+0}' /proc/[0-9]*/stat 2>/dev/null
}
prev_cpu=$(tree_cpu); cpu_ticks=${ISO_STALL_CPU_TICKS:-100}
log() { [ -n "${ISO_STALL_LOG:-}" ] && printf '%s %s\n' "$(date -Is)" "$*" >> "$ISO_STALL_LOG"; return 0; }
while kill -0 "$cmd" 2>/dev/null; do
  sleep "$poll" & wait $! 2>/dev/null
  kill -0 "$cmd" 2>/dev/null || break
  t=$(now); hb=$(cat "$st/hb"); o=$(cat "$st/out" 2>/dev/null || echo 0)
  [ "${o:-0}" -gt "$hb" ] && { hb=$o; last_signal=output; }
  for g in "${watch[@]:-}"; do [ -n "$g" ] || continue; for d in $g; do
    [ -e "$d" ] && [ -n "$(find "$d" -xdev -mmin "-$(( poll / 60 + 1 ))" -print -quit 2>/dev/null)" ] && { hb=$t; last_signal="files:$d"; }
  done; done
  c=$(tree_cpu)
  [ $(( c - prev_cpu )) -ge "$cpu_ticks" ] && { hb=$t; last_signal=cpu; }
  prev_cpu=$c
  if [ -n "${ISO_STALL_PROBE:-}" ] && bash -c "$ISO_STALL_PROBE" >/dev/null 2>&1; then hb=$t; last_signal=probe; fi
  echo "$hb" > "$st/hb"
  idle=$(( t - hb ))
  log "poll idle=${idle}s last=$last_signal cpu=$c"
  if [ "$idle" -ge "${ISO_STALL_SECS:-$(( stall_min * 60 ))}" ]; then
    echo "::error::iso-stall-guard: no progress (output, files, CPU, probe) for ${ISO_STALL_SECS:-$(( stall_min * 60 ))} s (last signal: $last_signal); killing the build"
    ps -o pid,ppid,etimes,time,args --forest -g "$cmd" 2>/dev/null | head -40
    log "STALL kill group $cmd"
    kill -TERM -- "-$cmd" 2>/dev/null; sleep "${ISO_STALL_KILL_GRACE:-30}"; kill -KILL -- "-$cmd" 2>/dev/null
    wait "$cmd" 2>/dev/null; exit 124
  fi
done
wait "$cmd"; exit $?
