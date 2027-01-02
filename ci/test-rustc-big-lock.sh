#!/usr/bin/env bash
# Self-test of ci/rustc-big-lock.sh: --install puts the lock in front of the cache step's wrapper, the lock runs the inner wrapper,
# and two big-crate compiles never overlap while other crates still do. No rustc needed.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
t="$(mktemp -d)"; trap 'rm -rf "$t"' EXIT
export TMPDIR="$t" GITHUB_WORKSPACE="$(dirname "$here")" GITHUB_ENV="$t/env"
: > "$GITHUB_ENV"
cat > "$t/inner" <<'IN'
#!/usr/bin/env bash
echo "inner $*" >> "$TMPDIR/inner.log"
echo S >> "$TMPDIR/events"
# MEET=1: stay until the other one has started too (up to 60 s, then the order shows that it never came); else stay long enough to be met
n=0
while [ "${MEET:-0}" = 1 ] && [ "$(grep -c S "$TMPDIR/events")" -lt 2 ] && [ $n -lt 600 ]; do sleep 0.1; n=$((n+1)); done
[ "${MEET:-0}" = 1 ] || sleep 1
echo E >> "$TMPDIR/events"
IN
chmod +x "$t/inner"
RUSTC_WRAPPER="$t/inner" bash "$here/rustc-big-lock.sh" --install > /dev/null
grep -qx "RW_INNER_WRAPPER=$t/inner" "$GITHUB_ENV" || { echo "FAIL: cache wrapper not kept as inner"; exit 1; }
grep -qx "RUSTC_WRAPPER=$here/rustc-big-lock.sh" "$GITHUB_ENV" || { echo "FAIL: lock not first"; exit 1; }
: > "$GITHUB_ENV"
RUSTC_WRAPPER="$here/rustc-big-lock.sh" bash "$here/rustc-big-lock.sh" --install > /dev/null
[ ! -s "$GITHUB_ENV" ] || { echo "FAIL: --install twice must change nothing"; exit 1; }
# the cache step wrote its wrapper to $GITHUB_ENV in the same step: the env var of the step does not show it
: > "$GITHUB_ENV"; echo "RUSTC_WRAPPER=$t/inner2" >> "$GITHUB_ENV"
RUSTC_WRAPPER="$here/rustc-big-lock.sh" bash "$here/rustc-big-lock.sh" --install > /dev/null
grep -qx "RW_INNER_WRAPPER=$t/inner2" "$GITHUB_ENV" || { echo "FAIL: wrapper written to GITHUB_ENV not kept as inner"; exit 1; }
export RW_INNER_WRAPPER="$t/inner"
# The ORDER of starts and ends is checked, never seconds: on a runner whose clock was set right in the middle two serialised
# seconds measured 1.67 (main run 74472, a Mac VM).
pair() { # crate crate: both at once; prints the events in order, e.g. "S E S E" (one after the other) or "S S E E" (overlap)
    : > "$t/events"
    bash "$here/rustc-big-lock.sh" rustc --crate-name "$1" &
    bash "$here/rustc-big-lock.sh" rustc --crate-name "$2" &
    wait
    tr '\n' ' ' < "$t/events" | sed 's/ $//'
}
two="$(MEET=0 pair horcrux_api horcrux_ui | tail -n1)"
other="$(MEET=1 pair serde tokio | tail -n1)"
echo "big pair: $two (must be S E S E), other pair: $other (must start with S S)"
[ "$two" = "S E S E" ] || { echo "FAIL: serialisation: two big crates at the same time"; exit 1; }
case "$other" in "S S "*) ;; *) echo "FAIL: serialisation: the other crates do not run in parallel"; exit 1;; esac
[ "$(wc -l < "$t/inner.log")" = 4 ] || { echo "FAIL: inner wrapper not run for every compile"; exit 1; }
# peak check (ci/rustc-peak.py): a "rustc" that holds 300 MB; limit 700 MB -> within 0.5 GiB -> warning; limit 4 GiB -> a line, no warning
cat > "$t/fat" <<'FAT'
#!/usr/bin/env python3
# holds 300 MB, says so (its own RssAnon once every page is touched) and stays until the sampler of ci/rustc-peak.py has reported seeing
# that much: no fixed sleep and no guess of a number (run 74012: the fake was let go at 250 MiB while the sampler had read 0.26 GiB of the
# 0.31 GiB, below the 80 % line of the warning test). A slow host just waits longer.
import os, sys, time
b = bytearray(300 * 2**20); b[::4096] = b"x" * len(b[::4096])
def anon():
    for l in open("/proc/self/status"):
        if l.startswith("RssAnon:"):
            return int(l.split()[1]) * 1024
    return 0
held = anon()
seen = os.environ.get("RW_PEAK_SEEN_FILE")
deadline = time.time() + 120
while seen and time.time() < deadline:
    try:
        if int(open(seen).read() or 0) >= held:
            break
    except (OSError, ValueError):
        pass
    time.sleep(0.02)
sys.exit(int(sys.argv[-1]))
FAT
chmod +x "$t/fat"; unset RW_INNER_WRAPPER; export RW_PEAK_LOG="$t/peak.log"
export RW_PEAK_SEEN_FILE="$t/seen"
rm -f "$t/seen"; out="$(RW_PEAK_LIMIT_BYTES=734003200 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_api --crate-type lib 0 2>&1)"
echo "$out" | grep -q '^RUSTC-PEAK horcrux_api (lib): .* job limit 0.68 GiB' || { echo "FAIL: no RUSTC-PEAK line: $out"; exit 1; }
echo "$out" | grep -q '^::warning title=rustc memory::' || { echo "FAIL: no warning at 0.4 GiB free: $out"; exit 1; }
rm -f "$t/seen"; out="$(RW_PEAK_LIMIT_BYTES=4294967296 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_api --crate-type lib 0 2>&1)"
echo "$out" | grep -q '^RUSTC-PEAK' || { echo "FAIL: no line with 3.7 GiB free"; exit 1; }
echo "$out" | grep -q '::warning' && { echo "FAIL: warning with 3.7 GiB free: $out"; exit 1; }
rm -f "$t/seen"; rc=0; RW_PEAK_LIMIT_BYTES=4294967296 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_api 3 >/dev/null 2>&1 || rc=$?
[ "$rc" = 3 ] || { echo "FAIL: exit status $rc changed (want 3)"; exit 1; }
[ "$(wc -l < "$t/peak.log")" = 3 ] || { echo "FAIL: peak log"; exit 1; }
# budget check "rustc-peak-budget": the 300 MB compile fails at a 0.2 GB budget (exit 1, ::error), passes at the default 6 GB and with the check off
rm -f "$t/seen"; rc=0; out="$(RW_PEAK_FAIL_GB=0.2 RW_PEAK_LIMIT_BYTES=4294967296 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_api --crate-type lib 0 2>&1)" || rc=$?
[ "$rc" = 1 ] || { echo "FAIL: budget exceeded but exit status $rc (want 1): $out"; exit 1; }
echo "$out" | grep -q '^::error title=rustc-peak-budget::' || { echo "FAIL: no budget error: $out"; exit 1; }
rm -f "$t/seen"; rc=0; RW_PEAK_FAIL_GB=0 RW_PEAK_LIMIT_BYTES=4294967296 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_api 0 >/dev/null 2>&1 || rc=$?
[ "$rc" = 0 ] || { echo "FAIL: budget check off but exit status $rc"; exit 1; }
rm -f "$t/seen"; rc=0; RW_PEAK_LIMIT_BYTES=4294967296 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_api 0 >/dev/null 2>&1 || rc=$?
[ "$rc" = 0 ] || { echo "FAIL: default budget (6 GB) failed a 300 MB compile: $rc"; exit 1; }
# early warning at 80 % of the budget: the 300 MB compile warns at a budget 10 % above its measured peak and still passes;
# well under 80 % (6 GB budget) there is no warning; at 0.2 GB it is the error and not the warning
# The budget is taken from what the sampler measures on THIS host, not from a number guessed for the 300 MB: Check run 23689 (2027-01-01, arm64) held 0.26 GiB of anonymous memory where the 0.36 GB budget assumed 0.31, so the compile sat just under the 80 % line and no warning came.
# One calibration run (check off) writes the exact tree peak to the seen file; the budget is that peak / 0.9, so the compile is at 90 % of it.
rm -f "$t/seen"; RW_PEAK_FAIL_GB=0 RW_PEAK_LIMIT_BYTES=4294967296 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_ui --crate-type rlib 0 >/dev/null 2>&1
budget_gb="$(python3 -I -c 'import sys; print("%.4f" % (int(open(sys.argv[1]).read()) / 0.9 / 1e9))' "$t/seen")" || { echo "FAIL: the calibration run left no peak in the seen file"; exit 1; }
rm -f "$t/seen"; rc=0; out="$(RW_PEAK_FAIL_GB=$budget_gb RW_PEAK_LIMIT_BYTES=4294967296 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_ui --crate-type rlib 0 2>&1)" || rc=$?
[ "$rc" = 0 ] || { echo "FAIL: at 90 % of the budget the compile must still pass, exit $rc: $out"; exit 1; }
echo "$out" | grep -q '^::warning title=rustc-peak-budget::' || { echo "FAIL: no warning at 80 % of the budget: $out"; exit 1; }
rm -f "$t/seen"; out="$(RW_PEAK_FAIL_GB=6 RW_PEAK_LIMIT_BYTES=4294967296 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_ui --crate-type rlib 0 2>&1)"
echo "$out" | grep -q 'title=rustc-peak-budget' && { echo "FAIL: budget warning at 5 % of the budget: $out"; exit 1; }
rm -f "$t/seen"; out="$(RW_PEAK_FAIL_GB=0.2 RW_PEAK_LIMIT_BYTES=4294967296 bash "$here/rustc-big-lock.sh" "$t/fat" --crate-name horcrux_ui --crate-type rlib 0 2>&1)" || true
echo "$out" | grep -q '^::warning title=rustc-peak-budget::' && { echo "FAIL: the warning came with the error: $out"; exit 1; }
echo "rustc-big-lock self-test ok"
