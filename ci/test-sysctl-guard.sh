#!/usr/bin/env bash
# The sampler of ci/sysctl-guard.sh: a real change is recorded, an unreadable value is not (run 72714: "absent (was 0)").
set -uo pipefail
cd "$(dirname "$0")/.."
t=$(mktemp -d); p=
trap '[ -n "$p" ] && kill "$p" 2>/dev/null; rm -rf "$t"' EXIT
mkdir -p "$t/proc" "$t/bin"
u=apparmor_restrict_unprivileged_userns; c=apparmor_restrict_unprivileged_unconfined
echo 0 > "$t/proc/$u"; echo 0 > "$t/proc/$c"; printf '%s=0\n%s=0\n' "$u" "$c" > "$t/before"; : > "$t/flips"
printf '#!/bin/sh\nexit 0\n' > "$t/bin/docker"; printf '#!/bin/sh\nexit 1\n' > "$t/bin/cat"; chmod +x "$t/bin/docker" "$t/bin/cat"   # no docker, and a cat that cannot run
HX_SYSCTL_PROC=$t/proc HX_SYSCTL_BEFORE=$t/before HX_SYSCTL_FLIPS=$t/flips HX_SYSCTL_PIDF=$t/pid PATH="$t/bin:$PATH" bash ci/sysctl-guard.sh sampler & p=$!
sleep 1; rm "$t/proc/$c"; sleep 1; echo 0 > "$t/proc/$c"; sleep 0.6
[ ! -s "$t/flips" ] || { echo "FAIL: an unreadable value was called a flip"; cat "$t/flips"; exit 1; }
echo 1 > "$t/proc/$u"
for _ in 1 2 3 4 5 6 7 8 9 10; do [ -s "$t/flips" ] && break; sleep 0.5; done
grep -q "$u=1 (was 0)" "$t/flips" || { echo "FAIL: a real flip was missed"; exit 1; }
echo "sysctl-guard sampler: unreadable is no flip, a real flip is seen"
