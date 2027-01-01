#!/usr/bin/env bash
# build-retry-on-stall.sh <command...>   (Build Web UI, 2026-12-31)
# A good `trunk build` takes 4-16 min on every runner type. About 1.5% of the ~700 builds a week stood still inside rustc
# for 10-20 min on a stalled host (12-30 and 12-31: the lib crate ended in
# 80 s, then the bin crate made no progress until the job limit killed the job) and passed on the same commit on another
# host. A command that runs longer than BUILD_ATTEMPT_SECS (default 960) is killed with its whole process group and run
# once more (BUILD_ATTEMPTS, default 2); the second run continues from the crates that are compiled already.
# Only a timeout (124) or a kill (137) is retried: a compile error fails at once, so no real regression is hidden.
set -u
secs=${BUILD_ATTEMPT_SECS:-960}; attempts=${BUILD_ATTEMPTS:-2}; n=1
while :; do
  rc=0
  timeout -k "${BUILD_KILL_SECS:-30}" "$secs" "$@" || rc=$?
  [ "$rc" -eq 0 ] && exit 0
  if [ "$n" -ge "$attempts" ] || { [ "$rc" -ne 124 ] && [ "$rc" -ne 137 ]; }; then exit "$rc"; fi
  echo "::warning title=build stalled::attempt $n of '$1' exceeded ${secs}s (exit $rc) on $(hostname); killing leftovers and running it again"
  pkill -9 -x rustc 2>/dev/null; pkill -9 -x cargo 2>/dev/null
  n=$((n+1))
done
