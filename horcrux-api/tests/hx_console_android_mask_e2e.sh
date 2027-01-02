#!/bin/bash
# Boots an Android emulator (KVM), installs the app and runs hx_console_android_mask_e2e.py:
# the password field is masked on the real screen, also after rotation. No node needed.
# Usage: hx_console_android_mask_e2e.sh <app APK (release or debug)>
# Env:   ANDROID_HOME (SDK with cmdline-tools), HXA_API (default 34), HXA_OUT (screenshots, log)
set -euo pipefail
APK=$(readlink -f "${1:?usage: $0 <apk>}")
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
OUT=${HXA_OUT:-/tmp/hxa-mask}
API_LEVEL=${HXA_API:-34}
SDK=${ANDROID_HOME:-$HOME/android-sdk}
mkdir -p "$OUT"
. "$HERE/android-emulator-lib.sh"
[ -w /dev/kvm ] || chmod 666 /dev/kvm 2>/dev/null || true
[ -r /dev/kvm ] || { echo "FAIL /dev/kvm is needed for the Android emulator"; exit 1; }
SM="$SDK/cmdline-tools/latest/bin/sdkmanager"
IMG="system-images;android-$API_LEVEL;google_apis;x86_64"
[ -x "$SDK/emulator/emulator" ] && [ -d "$SDK/system-images/android-$API_LEVEL/google_apis/x86_64" ] || \
  "$SM" --sdk_root="$SDK" "emulator" "platform-tools" "$IMG" >/dev/null
DATA=$(mktemp -d /tmp/hxa-mask-data.XXXXXX)
export ANDROID_SDK_ROOT="$SDK" ANDROID_AVD_HOME="$DATA/avd"
export HXA_ADB="$SDK/platform-tools/adb" HXA_OUT="$OUT"
ADB="$HXA_ADB"
hxa_capacity_gate "$HERE" "$OUT"     # a host without idle cores: NOT RUN (exit 75), not a red
EMU_CORES=$(hxa_emu_cores); EMU_MB=${HXA_EMU_MB:-2048}
hxa_host_facts "$OUT" "$EMU_CORES" "$EMU_MB"
echo no | "$SDK/cmdline-tools/latest/bin/avdmanager" create avd -n hxm -k "$IMG" -d pixel_6 --force >/dev/null
"$SDK/emulator/emulator" -avd hxm -no-window -no-audio -no-boot-anim -no-snapshot -gpu swiftshader_indirect \
  -memory "$EMU_MB" -cores "$EMU_CORES" -netdelay none -netspeed full > "$OUT/emulator.log" 2>&1 &
EMU=$!
trap '"$ADB" emu kill >/dev/null 2>&1 || true; sleep 2; kill $EMU 2>/dev/null || true; rm -rf "$DATA"' EXIT
"$ADB" wait-for-device
for i in $(seq 1 180); do
  [ "$("$ADB" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && break
  sleep 2
done
hxa_settle "$ADB" "$OUT"     # by condition: system UI answers, no ANR dialog, guest >= 70 % idle; else NOT RUN
"$ADB" shell settings put global window_animation_scale 0 || true
"$ADB" shell settings put global transition_animation_scale 0 || true
"$ADB" shell settings put global animator_duration_scale 0 || true
"$ADB" install -r "$APK" | tail -1
python3 "$HERE/hx_console_android_mask_e2e.py" 2>&1 | tee "$OUT/mask-e2e.log"
