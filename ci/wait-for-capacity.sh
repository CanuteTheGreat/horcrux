#!/usr/bin/env bash
# SHARED RULE: this file is the same as .forgejo/scripts/wait-for-capacity.sh in the etphonehome repo (run 76560 there, 76924 here).
# Change both together (default: 4 idle cores for the emulator, exit 75 = NOT RUN); nothing checks the two copies against each other.
# Wait until this host has idle CPU for an Android emulator, instead of booting one on a starved box.
#
# Why (run 54994, 2026-12-21): both attempts ran on rw-man-06 (8 cores, load 18-20, four qemu guests). The
# API 34 emulator took 305-370 s to boot (94-138 s on rw-man-00a-kvm2, same commit), system_server answered
# uiautomator with empty trees, and every UI-driven check after that failed. Retrying a UI dump does not give
# the guest its CPU back; not booting until the host has the cores does.
#
# What it measures (run 63220, 2026-12-27, rw-man-02 with other jobs all day): the CPU that is IDLE right
# now, from two /proc/stat readings SAMPLE seconds apart (idle + iowait, all cores of the host). Needed:
# `need` idle cores (default 4: the emulator's 2 vCPUs + qemu/adb/desktop client; capped at half of the
# cores this container may use) for STABLE consecutive samples. The 1-minute load average was used before:
# it counts every runnable and uninterruptible task of every container and trails reality by minutes, so a
# host that had cores free but had been busy a minute ago was reported as starved.
#
# A host without room is NOT a failed test and NOT a pass: the script ends with exit code 75 and prints
# "NOT RUN: ...". The caller must not count that level as run (android-emulator.yml fails the job, and
# its last step names every level that did not run). Waiting never holds the only KVM slot for hours:
# CAPACITY_TOTAL_WAIT (default 2400 s) is ONE budget for all API levels of a job, kept in CAPACITY_STATE
# (a file), so three starved levels cost 40 minutes together, not 3 x 25.
#
# usage: wait-for-capacity.sh [need-cores]
# env:   CAPACITY_TOTAL_WAIT  seconds all calls sharing CAPACITY_STATE may wait together (default 2400)
#        CAPACITY_MAX_WAIT    seconds one call may wait (default 1500)
#        CAPACITY_STATE       file holding the seconds already waited (default: none, per-call budget only)
#        CAPACITY_STABLE      consecutive good samples required (default 3)
#        CAPACITY_SAMPLE      seconds per sample (default 15)
#        CAPACITY_SKIP=1      do not wait (local runs)
# Exit: 0 go | 75 NOT RUN (no room within the budget)
set -u
NEED=${1:-4}
MAX=${CAPACITY_MAX_WAIT:-1500}
TOTAL=${CAPACITY_TOTAL_WAIT:-2400}
STABLE=${CAPACITY_STABLE:-3}
SAMPLE=${CAPACITY_SAMPLE:-15}
STATE=${CAPACITY_STATE:-}
[ "${CAPACITY_SKIP:-0}" = 1 ] && exit 0

# /proc/stat is HOST-wide, but nproc is what this job container is pinned to. Run 1967 (2026-12-24): the
# container saw 4 cores on a 8-24 core runner host. Count the host's cores from /proc/stat itself; cap
# `need` by what the container can use.
CONT=$(nproc)
CORES=$(grep -c '^cpu[0-9]' /proc/stat 2>/dev/null || echo "$CONT")
[ "$CORES" -lt "$CONT" ] && CORES=$CONT
[ "$NEED" -gt $((CONT / 2)) ] && NEED=$((CONT / 2))
[ "$NEED" -lt 1 ] && NEED=1

used=0
[ -n "$STATE" ] && [ -s "$STATE" ] && used=$(cat "$STATE" 2>/dev/null || echo 0)
case "$used" in '' | *[!0-9]*) used=0 ;; esac
budget=$((TOTAL - used))
[ "$budget" -gt "$MAX" ] && budget=$MAX
[ "$budget" -lt 0 ] && budget=0

cpu_line() { awk '/^cpu /{t=0; for(i=2;i<=NF;i++) t+=$i; print $5+$6, t}' /proc/stat; } # idle+iowait, total
idle_cores() { # measured over $SAMPLE seconds
  local i0 t0 i1 t1
  read -r i0 t0 < <(cpu_line); sleep "$SAMPLE"; read -r i1 t1 < <(cpu_line)
  awk -v c="$CORES" -v i="$((i1 - i0))" -v t="$((t1 - t0))" 'BEGIN{printf "%.1f", (t>0)?c*i/t:0}'
}
record() { [ -n "$STATE" ] && echo $((used + $1)) >"$STATE"; }

start=$(date +%s)
good=0
while :; do
  idle=$(idle_cores)
  waited=$(( $(date +%s) - start ))
  if awk -v a="$idle" -v n="$NEED" 'BEGIN{exit !(a>=n)}'; then
    good=$((good + 1))
    if [ "$good" -ge "$STABLE" ]; then
      record "$waited"
      echo "capacity: $CORES cores, $idle idle, $NEED needed: go (waited ${waited}s, $(hostname))"
      exit 0
    fi
  else
    good=0
  fi
  if [ "$waited" -ge "$budget" ]; then
    record "$waited"
    echo "NOT RUN: no room for an emulator on $(hostname): $CORES cores, $idle idle, $NEED needed for ${waited}s (budget ${budget}s of ${TOTAL}s for this job, ${used}s already used). This is neither a pass nor a product failure."
    exit 75
  fi
  [ $((waited % 120)) -lt $((SAMPLE + 1)) ] && echo "capacity: waiting for $NEED idle cores ($CORES cores, $idle idle, ${waited}s of ${budget}s)"
done
