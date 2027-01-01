#!/usr/bin/env bash
# Self-test of build-retry-on-stall.sh with scaled-down times: stall once -> retried and green; stall twice -> red;
# compile error -> red at once, not retried; green first time -> one run.
set -u
S=$(cd "$(dirname "$0")" && pwd)/build-retry-on-stall.sh; d=$(mktemp -d); trap 'rm -rf "$d"' EXIT; fail=0
chk() { [ "$2" = "$3" ] || { echo "FAIL $1: got '$2' want '$3'"; fail=1; }; }
cat > "$d/stall-once" <<EOF
#!/bin/bash
n=\$(cat $d/n 2>/dev/null || echo 0); echo \$((n+1)) > $d/n
[ \$n -eq 0 ] && { sleep 30 & wait; }; exit 0
EOF
cat > "$d/stall-always" <<EOF
#!/bin/bash
echo x >> $d/n2; sleep 30 & wait
EOF
cat > "$d/broken" <<EOF
#!/bin/bash
echo x >> $d/n3; exit 101
EOF
chmod +x "$d"/stall-once "$d"/stall-always "$d"/broken
export BUILD_ATTEMPT_SECS=2 BUILD_KILL_SECS=1
bash "$S" "$d/stall-once" >/dev/null 2>&1; chk stall-once-rc $? 0; chk stall-once-runs "$(cat $d/n)" 2
bash "$S" "$d/stall-always" >/dev/null 2>&1; chk stall-always-rc $? 124; chk stall-always-runs "$(wc -l < $d/n2)" 2
bash "$S" "$d/broken" >/dev/null 2>&1; chk broken-rc $? 101; chk broken-runs "$(wc -l < $d/n3)" 1
bash "$S" true; chk ok-rc $? 0
[ $fail = 0 ] && echo OK; exit $fail
