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
shift  # the fake "rustc" argument
exec sleep "$SLEEP"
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
export RW_INNER_WRAPPER="$t/inner" SLEEP=1
start=$(date +%s.%N)
bash "$here/rustc-big-lock.sh" rustc --crate-name horcrux_api &
bash "$here/rustc-big-lock.sh" rustc --crate-name horcrux_ui &
wait
two=$(awk -v a="$(date +%s.%N)" -v b="$start" 'BEGIN{printf "%.2f", a-b}')
start=$(date +%s.%N)
bash "$here/rustc-big-lock.sh" rustc --crate-name serde &
bash "$here/rustc-big-lock.sh" rustc --crate-name tokio &
wait
other=$(awk -v a="$(date +%s.%N)" -v b="$start" 'BEGIN{printf "%.2f", a-b}')
echo "big pair ${two}s (must be >= 2), other pair ${other}s (must be < 2)"
awk -v a="$two" -v b="$other" 'BEGIN{exit !(a >= 1.9 && b < 1.9)}' || { echo "FAIL: serialisation"; exit 1; }
[ "$(wc -l < "$t/inner.log")" = 4 ] || { echo "FAIL: inner wrapper not run for every compile"; exit 1; }
echo "rustc-big-lock self-test ok"
