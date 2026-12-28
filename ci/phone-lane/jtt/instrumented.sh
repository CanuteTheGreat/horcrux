#!/bin/bash
# JustTheTip instrumented suite (debug build, Google TEST ad ids) on the real phone: ScreenshotsTest, then the whole suite with
# `am instrument -w`; pass iff "OK (N tests)" with N >= JTT_MIN_TESTS (ci.yml's emulator-phone job expects 26). Vendored from
# ~/.ctg/state/justthetip/phone-qa.sh. The lane installed .debug and .debug.test (-r -g -t).
# exit 0 pass, 1 = tests failed (FAIL lines), 2 = environment trouble (INFRA).
set -uo pipefail
OUT=${PL_OUT:-/tmp/jtt-instrumented}; mkdir -p "$OUT"
APP=com.canutethegreat.justthetip.debug
TEST=$APP.test
MIN=${JTT_MIN_TESTS:-1}
A() { adb -s "${ANDROID_SERIAL:?}" "$@"; }
infra() { echo "INFRA $*"; exit 2; }
cleanup() { A shell cmd uimode night "$ORIG" >/dev/null 2>&1; A shell am force-stop $TEST >/dev/null 2>&1; A shell am force-stop $APP >/dev/null 2>&1; }
A get-state >/dev/null 2>&1 || infra "adb: phone not reachable"
ORIG=$(A shell cmd uimode night | grep -oE 'yes|no|auto' | head -1); ORIG=${ORIG:-auto}
trap cleanup EXIT
A shell pm path $APP >/dev/null 2>&1 && A shell pm path $TEST >/dev/null 2>&1 || infra "debug and test APKs are not installed"
A shell input keyevent KEYCODE_WAKEUP; sleep 1; A shell wm dismiss-keyguard; A shell svc power stayon true
A shell mkdir -p /data/local/tmp/jtt-shots
RUNNER=$(A shell pm list instrumentation | tr -d '\r' | grep -o "$TEST[^ ]*AndroidJUnitRunner" | head -1)
[ -n "$RUNNER" ] || infra "no instrumentation runner for $TEST"
echo "runner: $RUNNER"
# A lingering instrumentation process keeps UiAutomation registered ("already registered!"/"Not connected!"): force-stop before every run, retry once.
reset_ui() { A shell am force-stop $TEST; A shell am force-stop $APP; sleep 3; }
run_inst() { out=$1; shift; for try in 1 2; do reset_ui; A shell am instrument -w "$@" > "$out" 2>&1; grep -qE 'already registered|Not connected' "$out" || break; echo "UiAutomation conflict, retry ($try)"; done; }
fail=0
run_inst "$OUT/instrument-screenshots.txt" -e class com.canutethegreat.justthetip.ScreenshotsTest "$RUNNER"
tail -4 "$OUT/instrument-screenshots.txt"
rm -rf "$OUT/shots"; A pull /data/local/tmp/jtt-shots "$OUT/shots" >/dev/null 2>&1; ls "$OUT/shots" 2>/dev/null | head -20
grep -qE "FAILURES|INSTRUMENTATION_FAILED|Process crashed" "$OUT/instrument-screenshots.txt" && { echo "FAIL ScreenshotsTest failed: $(grep -E 'FAILURES|INSTRUMENTATION_FAILED|Process crashed|Test failed' "$OUT/instrument-screenshots.txt" | head -3 | tr '\n' ' ')"; fail=1; }
run_inst "$OUT/instrument-all.txt" "$RUNNER"
tail -6 "$OUT/instrument-all.txt"
n=$(grep -oE '^OK \([0-9]+ tests?\)' "$OUT/instrument-all.txt" | grep -oE '[0-9]+' | head -1)
if [ -z "$n" ]; then
  if grep -qE 'FAILURES|INSTRUMENTATION_FAILED|Process crashed|Tests run:' "$OUT/instrument-all.txt"; then
    echo "FAIL the instrumented suite did not end OK: $(grep -E 'Tests run:|FAILURES|INSTRUMENTATION_FAILED|Process crashed|^[0-9]+\) ' "$OUT/instrument-all.txt" | head -6 | tr '\n' ' ')"; fail=1
  else infra "no result from the instrumented suite: $(tail -3 "$OUT/instrument-all.txt" | tr '\n' ' ')"; fi
elif [ "$n" -lt "$MIN" ]; then echo "FAIL only $n instrumented tests ran, expected at least $MIN (a test class was dropped?)"; fail=1
else echo "ok - instrumented suite: OK ($n tests)"; fi
[ $fail = 0 ] && echo "PASS instrumented suite"
exit $fail
