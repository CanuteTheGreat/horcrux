#!/usr/bin/env bash
# job-stall-guard.sh start | report   (Ron 2026-12-24: no fixed time limits; kill on evidence of no progress)
# `start` (first step of a job, after checkout) launches a detached watchdog inside the job container. It polls every
# JOB_STALL_POLL s (default 60) and counts as progress ANY of:
#   1. CPU time of the job's processes grew (utime+stime incl. reaped children, /proc)
#   2. at least JOB_STALL_IO_BYTES (default 256) more bytes were written by the job's processes since the last poll
#      (/proc/PID/io wchar: step output, logs, files). Emulators (qemu-system-*) are not counted: they write an eventfd
#      counter all the time, however idle the guest is. A trickle below the limit (an idle virtual switch writing its pcap)
#      is not progress either (run 71550: 6106 bytes of pcap in 3 h 20 min kept "idle=0s last=output" alive for 3 h 20 min
#      with the whole step blocked in a send)
#   3. a file changed under the workspace, /tmp, $HOME/.cargo (and JOB_STALL_DIRS), disk images, packet captures and
#      sockets of VMs excepted (an idle guest writes its journal and answers ARP; JOB_STALL_NOISE adds more -name patterns)
#   4. a sibling container of this run (name contains $HX_RUN_TAG, else the run id) used CPU or logged a line
# No progress for JOB_STALL_MIN minutes (default 20): the watchdog writes a message naming the last step (the last
# `mem-probe.sh mark`, else the running step script matched in the workflow), stops the run's tagged sibling containers and
# TERM/KILLs the step processes, so the job fails with that message instead of waiting for a clock.
# `report` (last step, if: always()) prints the stall message, if any. Self-test: ci/test-job-stall-guard.sh
set -u
dir=${JOB_STALL_DIR:-/tmp/job-stall-guard}
poll=${JOB_STALL_POLL:-60}
stall=${JOB_STALL_SECS:-$(( ${JOB_STALL_MIN:-20} * 60 ))}

# a process belongs to THIS job when its environment carries this job's run id, job id and workspace (on a runner that
# is not containerised the host also holds other jobs' processes: those are never touched). Unset variables are not checked.
mine() {
  local v e; e=$(tr '\0' '\n' < /proc/$1/environ 2>/dev/null) || return 1
  for v in GITHUB_RUN_ID GITHUB_JOB GITHUB_WORKSPACE; do
    [ -n "${!v:-}" ] && { grep -qxF "$v=${!v}" <<<"$e" || return 1; }
  done; return 0
}
own_pids() { ps -eo pid=,ppid= | awk -v me="$WATCH_PID" '{pp[$1]=$2} END{for (p in pp) { q=p; while (q>1) { if (q==me) { print p; break } q=pp[q] } } }' | tr '\n' ' '; }
cpu_ticks() { # utime+stime+cutime+cstime (reaped children included) of every process except the watchdog and its helpers
  local own; own=$(own_pids)
  awk -v own=" $own " 'FNR==1{ pid=FILENAME; gsub(/[^0-9]/,"",pid); if (index(own," " pid " ")) next; l=$0; sub(/^.*\) /,"",l); split(l,f," "); s+=f[12]+f[13]+f[14]+f[15] } END{print s+0}' /proc/[0-9]*/stat 2>/dev/null
}
io_bytes() { # bytes written by every process except the watchdog and its helpers (they write our own log)
  local own d pid files=()
  own=$(own_pids)
  # kernels without task io accounting (no /proc/PID/io): a changing set of processes (a loop that spawns its commands) stands in for output
  [ -r /proc/self/io ] || { ps -eo pid=,ppid= | awk -v me="$WATCH_PID" '{pp[$1]=$2} END{for (p in pp) { q=p; o=0; while (q>1) { if (q==me) { o=1; break } q=pp[q] } if (!o) print p } }' | sort -n | cksum; return; }
  for d in /proc/[0-9]*; do
    pid=${d#/proc/}; case " $own " in *" $pid "*) continue;; esac
    comm=; read -r comm < "$d/comm" 2>/dev/null; case $comm in qemu-system*) continue;; esac
    files+=("$d/io")
  done
  cat "${files[@]}" 2>/dev/null | awk '/^wchar/{s+=$2} END{print s+0}'
}
last_step() {
  local l; l=$(tail -n1 /tmp/mem-probe/marks 2>/dev/null | cut -d' ' -f2-)
  [ -n "$l" ] && { echo "$l"; return; }
  # no mem-probe marks: name the step whose script is running (act runs each `run:` as a script file)
  local pid f first n
  for pid in $(pgrep -f 'bash.*-e.*-o pipefail' 2>/dev/null); do
    f=$(tr '\0' '\n' < /proc/$pid/cmdline 2>/dev/null | tail -n1); [ -f "$f" ] || continue
    first=$(grep -v '^[[:space:]]*\(#\|$\)' "$f" | head -n1 | sed 's/^[[:space:]]*//')
    [ -n "$first" ] || continue
    n=$(awk -v job="${GITHUB_JOB:-}" -v pat="$first" 'FNR==1{cur=""} $0 ~ /^  [a-z0-9_-]+:$/ {cur=$1; sub(":","",cur)} (job==""||cur==job) && /- name:/ {nm=$0; sub(/^.*- name: */,"",nm)} (job==""||cur==job) && index($0,pat) && $0 !~ /- name:/ {print nm; exit}' "${GITHUB_WORKSPACE:-.}"/.forgejo/workflows/*.yml 2>/dev/null)
    [ -n "$n" ] && { echo "$n"; return; }
  done
  echo "unknown (job ${GITHUB_JOB:-?})"
}
sibling_activity() { # 0 when a sibling container of this run used CPU or logged recently: named with HX_RUN_TAG, else with the run id
  [ -z "${JOB_STALL_NO_DOCKER:-}" ] && command -v docker >/dev/null 2>&1 || return 1
  local ids id rx
  if [ -n "${HX_RUN_TAG:-}" ]; then rx=${HX_RUN_TAG}
  elif [ -n "${GITHUB_RUN_ID:-}" ]; then rx="[-_.]${GITHUB_RUN_ID}([-_.]|\$)"
  else return 1; fi
  ids=$(docker ps -q --filter "name=${rx}" 2>/dev/null) || return 1
  [ -n "$ids" ] || return 1
  for id in $ids; do
    [ -n "$(docker logs --since "$(( poll * 2 ))s" "$id" 2>&1 | head -c1)" ] && return 0
  done
  docker stats --no-stream --format '{{.CPUPerc}}' $ids 2>/dev/null | awk -F% '$1+0>=3{f=1} END{exit !f}'
}
files_changed() {
  local d; for d in ${JOB_STALL_DIRS:-${GITHUB_WORKSPACE:-.} /tmp $HOME/.cargo}; do
    [ -d "$d" ] || continue
    # shellcheck disable=SC2086 # JOB_STALL_NOISE is a list of -name patterns
    [ -n "$(find "$d" -xdev \( -path "$dir" -o -path /tmp/mem-probe \) -prune -o -type f -newer "$dir/mark" \
        ! -name '*.pcap' ! -name '*.qcow2' ! -name '*.qcow' ! -name '*.img' ! -name '*.raw' ! -name '*.vmdk' ! -name '*.sock' ${JOB_STALL_NOISE:-} -print -quit 2>/dev/null)" ] && return 0
  done; return 1
}
watch() {
  WATCH_PID=$BASHPID
  WATCH_START=$(awk '{l=$0; sub(/^.*\) /,"",l); split(l,f," "); print f[20]}' /proc/$WATCH_PID/stat)
  local hb c i prev_c prev_i t sig=start
  hb=$(date +%s); prev_c=$(cpu_ticks); prev_i=$(io_bytes)
  while :; do
    # `wait` returns at once on TERM (report stops the watchdog): a plain `sleep` would keep it, and its children, alive for a poll
    sleep "$poll" & wait $! || exit 0
    t=$(date +%s)
    c=$(cpu_ticks); i=$(io_bytes)
    [ "$c" -ge $(( prev_c + ${JOB_STALL_CPU_TICKS:-100} )) ] && { hb=$t; sig=cpu; }
    case $i$prev_i in
      *[!0-9]*) [ "$i" != "$prev_i" ] && { hb=$t; sig=output; } ;;   # no io accounting: the set of processes stands in for output
      *) [ "$i" -ge $(( prev_i + ${JOB_STALL_IO_BYTES:-256} )) ] && { hb=$t; sig=output; } ;;
    esac
    files_changed && { hb=$t; sig=files; }
    sibling_activity && { hb=$t; sig=sibling-container; }
    prev_c=$c; prev_i=$i; touch "$dir/mark"
    echo "$(date -Is) idle=$(( t - hb ))s last=$sig step=$(last_step)" >> "$dir/log"
    if [ $(( t - hb )) -ge "$stall" ]; then
      msg="STALL: job ${GITHUB_JOB:-?} made no progress (no output, no CPU, no file change, no sibling-container activity) for $(( (t - hb) / 60 )) min. Last step: $(last_step). Last progress signal: $sig. Ending the job."
      echo "$msg" > "$dir/stalled"
      ps -eo pid,ppid,etimes,time,args --forest 2>/dev/null | head -60 >> "$dir/stalled"
      victims=$(for p in $(ps -eo pid=,ppid= | awk -v me="$WATCH_PID" '{pp[$1]=$2} END{for (p in pp) { q=p; o=0; while (q>1) { if (q==me) { o=1; break } q=pp[q] } if (!o && p>1) print p } }' | sort -n); do st=$(awk '{l=$0; sub(/^.*\) /,"",l); split(l,f," "); print f[20]}' /proc/$p/stat 2>/dev/null); [ "${st:-0}" -ge "$WATCH_START" ] && mine "$p" && echo "$p"; done | tr '\n' ' ')
      # show it in the step that is running right now (its stdout is the job log)
      for p in $victims; do case $(tr '\0' ' ' < /proc/$p/cmdline 2>/dev/null) in *pipefail*) echo "::error::$msg" > /proc/$p/fd/1 2>/dev/null;; esac; done
      [ -z "${JOB_STALL_NO_DOCKER:-}" ] && command -v docker >/dev/null 2>&1 && [ -n "${HX_RUN_TAG:-}" ] && docker ps -q --filter "name=${HX_RUN_TAG}" 2>/dev/null | xargs -r docker rm -f >/dev/null 2>&1
      # end the step: every process started since the guard began, except this watchdog (the runner's docker exec then fails the step)
      kill -TERM $victims 2>/dev/null
      sleep "${JOB_STALL_KILL_GRACE:-20}"
      kill -KILL $victims 2>/dev/null
      exit 0
    fi
  done
}
case ${1:-} in
  start)
    [ -d /proc/self ] && [ -r /proc/stat ] || { echo "job-stall-guard: no /proc on this runner, not watching (the job cap still applies)"; exit 0; }
    rm -rf "$dir"; mkdir -p "$dir"; touch "$dir/mark"
    ( watch ) </dev/null >/dev/null 2>&1 &
    echo "$!" > "$dir/pid"; disown 2>/dev/null
    echo "job-stall-guard: watching job ${GITHUB_JOB:-?}; no progress for $(( stall / 60 )) min ends it (log $dir/log)"
    ;;
  watch) watch ;;
  report)
    [ -f "$dir/stalled" ] && { echo "::error::$(head -n1 "$dir/stalled")"; echo "--- process tree at the stall ---"; tail -n +2 "$dir/stalled"; }
    [ -f "$dir/pid" ] && kill -KILL "$(cat "$dir/pid")" 2>/dev/null   # KILL: a watchdog that inherited an ignored TERM must still stop
    tail -n 5 "$dir/log" 2>/dev/null; exit 0 ;;
  *) echo "usage: $0 start|report" >&2; exit 2 ;;
esac
