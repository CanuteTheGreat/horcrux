#!/bin/bash
# JustTheTip, the PUBLISHED artifact on the real phone (2.2.1 crashed at launch for every user because QA only ran debug builds).
# The lane has installed the release APK (R8-minified, real AdMob ids): main run = the build of the commit, debug-signed;
# release run = Play's universal APK over the store app. Here: pm clear, launch, 20 s, no crash / pid / MainActivity resumed,
# then the uiautomator tip flow (jtt_ui.py). Real ads are never requested: airplane mode is on from before the launch to the end
# (adb over USB survives it; the lane restores radios from its snapshot anyway).
#   env from the lane: ANDROID_SERIAL PL_OUT PL_PKG JTT_DEXCHECK_TXT/JTT_DEXCHECK_RC (main run only)
# exit 0 pass, 1 = a check ran and the APP failed (FAIL lines), 2 = environment trouble (INFRA).
set -uo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
PKG=${PL_PKG:-com.canutethegreat.justthetip}
OUT=${PL_OUT:-/tmp/jtt-release-launch}; mkdir -p "$OUT"
A() { adb -s "${ANDROID_SERIAL:?}" "$@"; }
fail=0
bad() { echo "FAIL $*"; fail=1; }
infra() { echo "INFRA $*"; exit 2; }
cleanup() { A shell cmd connectivity airplane-mode disable >/dev/null 2>&1; A shell pm clear "$PKG" >/dev/null 2>&1; }
trap cleanup EXIT

A get-state >/dev/null 2>&1 || infra "adb: phone not reachable"
A shell pm path "$PKG" >/dev/null 2>&1 || infra "$PKG is not installed (the lane's install step failed?)"
info=$(A shell dumpsys package "$PKG" | grep -E "versionName=|versionCode=|installerPackageName=|signatures=" | tr -s ' ' | tr '\n' ' ')
echo "installed: $info"
if [ -n "${JTT_DEXCHECK_RC:-}" ]; then
  if [ "$JTT_DEXCHECK_RC" != 0 ]; then bad "ci/check-release-dex.py --require failed on the release build (2.2.1 R8/WorkManager guard): $(tr '\n' ' ' < "${JTT_DEXCHECK_TXT:-/dev/null}" | cut -c1-300)"
  else echo "ok - release dex guard (check-release-dex.py --require): $(head -1 "$JTT_DEXCHECK_TXT")"; fi
fi
A shell input keyevent KEYCODE_WAKEUP; sleep 1; A shell wm dismiss-keyguard; sleep 1
A shell svc power stayon true
A shell cmd connectivity airplane-mode enable || infra "cannot enable airplane mode"
sleep 3
A shell am force-stop "$PKG"
A shell pm clear "$PKG" >/dev/null || infra "pm clear failed"
A logcat -c -b all || true
timeout 60 adb -s "$ANDROID_SERIAL" shell am start -W -n "$PKG/.MainActivity" || echo "am start did not complete (rc=$?)"
sleep 20
A logcat -d -b crash > "$OUT/crash.txt" || true
A logcat -d -b main -b system -v threadtime -t 4000 > "$OUT/logcat.txt" || true
if grep -q "Process: $PKG," "$OUT/crash.txt"; then bad "the release build crashed on launch: $(sed -n '/FATAL EXCEPTION/,$p' "$OUT/crash.txt" | head -8 | tr '\n' ' ' | cut -c1-500)"; fi
if [ -z "$(A shell pidof "$PKG" | tr -d '\r')" ]; then bad "$PKG is not running 20 s after launch"; fi
if ! A shell dumpsys activity activities | grep -E "topResumedActivity|mResumedActivity" | grep -q "$PKG/.MainActivity"; then
  bad "$PKG/.MainActivity is not the resumed activity: $(A shell dumpsys activity activities | grep -E 'topResumedActivity|mResumedActivity' | head -2 | tr -s ' ' | tr '\n' ' ')"
fi
A exec-out screencap -p > "$OUT/launch.png" 2>/dev/null || true
if [ $fail = 0 ]; then
  echo "ok - the release build launched to MainActivity without a crash"
  python3 -I "$HERE/jtt_ui.py" "$PKG" "$OUT"; rc=$?
  [ $rc = 0 ] || { [ $rc = 1 ] && fail=1 || exit $rc; }
  A logcat -d -b crash > "$OUT/crash-after.txt" || true
  grep -q "Process: $PKG," "$OUT/crash-after.txt" && bad "the app crashed during the UI flow: $(sed -n '/FATAL EXCEPTION/,$p' "$OUT/crash-after.txt" | head -8 | tr '\n' ' ' | cut -c1-500)"
fi
[ $fail = 0 ] && echo "PASS release launch + UI flow"
exit $fail
