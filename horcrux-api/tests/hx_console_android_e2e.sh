#!/bin/bash
# Horcrux Console Android app (phase C7) end to end: a real node with a real
# QEMU guest (Alpine, no guest tools), viewed by the real Android app on an
# Android emulator (KVM). Driver: hx_console_android_e2e.py.
#
# Usage: horcrux-api/tests/hx_console_android_e2e.sh <horcrux-api binary> <app APK built with -PautotestHooks=true> [release APK]
#        With a release APK (R8-shrunk, any signature) the same emulator and
#        node then run the release checks (HXA_RELEASE=1: the app's own
#        screens, no test hooks).
# Files step (C5): HXA_TOOLS_ISO (the guest tools CD, ci/build-guest-tools-iso.sh)
#        and HXA_LINUX_IMAGE (ci/linux-test-image.py: Debian with FFmpeg,
#        qemu-guest-agent and CUPS) run the file/drive transfer and guest
#        printer checks against a Debian guest with the Horcrux guest tools
#        (debug pass only); without them that step is skipped.
# Env:   ANDROID_HOME (SDK with cmdline-tools; emulator + system image are
#        installed here), HXA_API (emulator API level, default 34),
#        HXC_CACHE (ISO cache), HXA_OUT (logs, screenshots, results)
set -euo pipefail
BIN=$(readlink -f "${1:?usage: $0 <horcrux-api binary> <apk>}")
APK=$(readlink -f "${2:?usage: $0 <horcrux-api binary> <apk>}")
REL_APK=""
[ -n "${3:-}" ] && REL_APK=$(readlink -f "$3")
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
CACHE=${HXC_CACHE:-$HOME/.cache/hxc}
OUT=${HXA_OUT:-/tmp/hxa-e2e}
API_LEVEL=${HXA_API:-34}
SDK=${ANDROID_HOME:-$HOME/android-sdk}
DATA=$(mktemp -d /tmp/hxa-data.XXXXXX)
SUDO=""; [ "$(id -u)" = 0 ] || SUDO=sudo
mkdir -p "$CACHE" "$OUT"
[ -w /dev/kvm ] || $SUDO chmod 666 /dev/kvm 2>/dev/null || true
[ -r /dev/kvm ] || { echo "FAIL /dev/kvm is needed for the Android emulator"; exit 1; }

need=()
command -v qemu-system-x86_64 >/dev/null || need+=(qemu-system-x86 qemu-utils qemu-system-modules-opengl)
command -v curl >/dev/null || need+=(curl)
command -v ffmpeg >/dev/null || need+=(ffmpeg)   # the node's video encoder
command -v java >/dev/null || need+=(openjdk-17-jdk-headless)
ldd "$BIN" 2>/dev/null | grep -q 'libvirt.so.* not found' && need+=(libvirt0)
# the emulator's own shared-library needs (headless, no audio)
for l in libpulse0 libnss3 libxcomposite1 libxcursor1 libxdamage1 libxi6 libxtst6 libgl1 libxkbfile1 libbsd0; do
  dpkg -s "$l" >/dev/null 2>&1 || need+=("$l")
done
if [ ${#need[@]} -gt 0 ]; then
  for i in 1 2 3; do
    $SUDO apt-get update -qq >/dev/null 2>&1 || true
    apt-cache policy curl | grep -q 'Candidate: [0-9]' && break
    sleep 10
  done
  $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends "${need[@]}" >/dev/null
fi
qemu-system-x86_64 -display help | grep -qx dbus || { echo "FAIL QEMU has no D-Bus display module"; exit 1; }

# -- Android emulator and system image (SDK packages, cached in the SDK dir)
SM="$SDK/cmdline-tools/latest/bin/sdkmanager"
IMG="system-images;android-$API_LEVEL;google_apis;x86_64"
[ -x "$SDK/emulator/emulator" ] && [ -d "$SDK/system-images/android-$API_LEVEL/google_apis/x86_64" ] || \
  "$SM" --sdk_root="$SDK" "emulator" "platform-tools" "$IMG" >/dev/null
export ANDROID_SDK_ROOT="$SDK" ANDROID_AVD_HOME="$DATA/avd"
ADB="$SDK/platform-tools/adb"
echo no | "$SDK/cmdline-tools/latest/bin/avdmanager" create avd -n hxa -k "$IMG" -d pixel_6 --force >/dev/null
# landscape-sized screen like a phone turned sideways is not needed: portrait phone defaults
"$SDK/emulator/emulator" -avd hxa -no-window -no-audio -no-boot-anim -no-snapshot -gpu swiftshader_indirect \
  -memory 3072 -cores 2 -netdelay none -netspeed full > "$OUT/emulator.log" 2>&1 &
EMU=$!

# Alpine "virt" ISO (boots to a shell; test fixture, downloaded at test time)
AMIRROR=${HXC_ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/x86_64}
AISO="$CACHE/alpine-virt.iso"
if [ ! -s "$AISO" ]; then
  meta=$(curl -fsSL --retry 3 "$AMIRROR/latest-releases.yaml")
  afile=$(printf '%s\n' "$meta" | awk '/flavor: alpine-virt/{f=1} f&&/file:/{print $2; exit}')
  asum=$(printf '%s\n' "$meta" | awk '/flavor: alpine-virt/{f=1} f&&/sha256:/{print $2; exit}')
  curl -fsSL --retry 3 -o "$AISO.part" "$AMIRROR/$afile"
  echo "$asum  $AISO.part" | sha256sum -c --quiet || { echo "FAIL Alpine ISO checksum"; exit 1; }
  mv "$AISO.part" "$AISO"
fi
mkdir -p "$DATA/images" "$DATA/guest-tools" && cp "$AISO" "$DATA/images/alpine-virt.iso"
TOOLS_ISO=""; LIN_IMG=""
if [ -s "${HXA_TOOLS_ISO:-}" ] && [ -s "${HXA_LINUX_IMAGE:-}" ]; then
  cp "$HXA_TOOLS_ISO" "$DATA/guest-tools/horcrux-guest-tools.iso"; TOOLS_ISO="$DATA/guest-tools/horcrux-guest-tools.iso"
  ln "$HXA_LINUX_IMAGE" "$DATA/images/debian-test.qcow2" 2>/dev/null || cp --sparse=always "$HXA_LINUX_IMAGE" "$DATA/images/debian-test.qcow2"
  LIN_IMG="$DATA/images/debian-test.qcow2"
fi

cleanup() {
  "$ADB" emu kill >/dev/null 2>&1 || true
  sleep 2
  kill "$EMU" 2>/dev/null || true
  [ -f "$DATA/api.pid" ] && kill "$(cat "$DATA/api.pid")" 2>/dev/null || true
  pkill -f "[q]emu-system-x86_64.*$DATA" 2>/dev/null || true
  sleep 1
  rm -rf "$DATA"
}
trap cleanup EXIT

# The node listens on every address: the emulator reaches the host as
# 10.0.2.2 (its user-mode network), TCP and UDP.
env HORCRUX_HOST=0.0.0.0 HORCRUX_PORT=8006 HORCRUX_DATA_DIR="$DATA" \
  HORCRUX_DATABASE_URL="sqlite://$DATA/horcrux.db" HORCRUX_SSL_DIR="$DATA/ssl" \
  HORCRUX_VM_STORAGE="$DATA/vms" HORCRUX_CONSOLE_SETTINGS="$DATA/console.json" \
  ADMIN_PASSWORD=admin RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=1000 \
  RUST_LOG="${HXC_RUST_LOG:-info,horcrux_vm::console=debug}" \
  nohup "$BIN" >> "$DATA/api.log" 2>&1 &
echo $! > "$DATA/api.pid"
for i in $(seq 1 90); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && break; sleep 1; done
curl -skf https://127.0.0.1:8006/api/health >/dev/null || { echo "FAIL API did not start"; tail -50 "$DATA/api.log"; exit 1; }
echo "ok - node up"

"$ADB" wait-for-device
for i in $(seq 1 180); do
  [ "$("$ADB" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && break
  sleep 2
done
[ "$("$ADB" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] || { echo "FAIL the emulator did not boot"; tail -40 "$OUT/emulator.log"; exit 1; }
"$ADB" shell settings put global window_animation_scale 0
"$ADB" shell settings put global transition_animation_scale 0
"$ADB" shell settings put global animator_duration_scale 0
"$ADB" shell input keyevent 82 || true
# no first-use "viewing full screen" hint over the console (a throwaway device)
"$ADB" shell settings put secure immersive_mode_confirmations confirmed || true
# let the freshly booted system settle (launcher, first-boot jobs) before the app
# starts; on a busy host System UI can answer slowly at first: its "isn't
# responding" dialog is dismissed with Back (= Wait), never by closing System UI
for i in $(seq 1 30); do
  "$ADB" shell dumpsys window 2>/dev/null | grep -q "mCurrentFocus=.*Not Responding" || break
  "$ADB" shell input keyevent KEYCODE_BACK || true
  sleep 2
done
sleep 10
"$ADB" exec-out screencap -p > "$OUT/booted.png" 2>/dev/null || true
echo "ok - Android $API_LEVEL emulator booted ($("$ADB" shell getprop ro.product.model | tr -d '\r'))"
"$ADB" install -r -g "$APK" >/dev/null
echo "ok - app installed"

rc=0
HXA_ADB="$ADB" HXC_ALPINE_ISO="$DATA/images/alpine-virt.iso" HXA_OUT="$OUT" HXA_TOOLS_ISO="$TOOLS_ISO" HXA_LINUX_IMAGE="$LIN_IMG" python3 -u "$HERE/hx_console_android_e2e.py" || rc=$?
if [ -n "$REL_APK" ] && [ $rc -eq 0 ]; then
  "$ADB" uninstall solutions.errant.horcrux >/dev/null 2>&1 || true
  "$ADB" install -r -g "$REL_APK" >/dev/null
  echo "ok - release build installed"
  HXA_ADB="$ADB" HXA_RELEASE=1 HXC_ALPINE_ISO="$DATA/images/alpine-virt.iso" HXA_OUT="$OUT/release" \
    python3 -u "$HERE/hx_console_android_e2e.py" || rc=$?
fi
"$ADB" logcat -d -s HorcruxConsole HorcruxVideo HorcruxAudio AndroidRuntime > "$OUT/logcat.txt" 2>/dev/null || true
if [ $rc -ne 0 ]; then
  echo "---- logcat (tail)"; tail -60 "$OUT/logcat.txt"
  echo "---- api.log (tail)"; tail -80 "$DATA/api.log"
fi
cp "$DATA/api.log" "$OUT/api.log" 2>/dev/null || true
exit $rc
