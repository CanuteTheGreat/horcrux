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
# Frames: HXA_FRAMES=1 runs the Occlumency frame/label/ask checks instead (hx_console_android_frames_e2e.py): a real domain's frame and
#        label drawn by the app, the grey NO DOMAIN LABEL bar, the picture hidden for a wrong record, the node's questions.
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
mkdir -p "$ANDROID_AVD_HOME"
echo no | "$SDK/cmdline-tools/latest/bin/avdmanager" create avd -n hxa -k "$IMG" -d pixel_6 --force >/dev/null
# landscape-sized screen like a phone turned sideways is not needed: portrait phone defaults
. "$HERE/android-emulator-lib.sh"
hxa_capacity_gate "$HERE" "$OUT"     # a host without idle cores: NOT RUN (exit 75), not a red
EMU_CORES=$(hxa_emu_cores)
# Memory is sized from what this job may really use (a CI job's cgroup limit, 6 GB on
# the kvm runner, not the host's RAM): the emulator and the Debian guest are anonymous
# memory, and the rest of the limit is the page cache of the mmap'd system and disk
# images. With 3 GB + 1.5 GB (+ their overhead) in a 6 GB limit the cache has no room:
# the job hit memory.max ~3700 times a minute and re-read its images at ~210 MB/s
# (CI runs 39089 and 39120). HXA_EMU_MB / HXA_GUEST_MB override.
MEMMAX=$(cat /sys/fs/cgroup/memory.max 2>/dev/null); case "$MEMMAX" in ''|max|*[!0-9]*) MEMMAX=$(( $(awk '/MemTotal/{print $2}' /proc/meminfo) * 1024 ));; esac
MEMMAX_MB=$(( MEMMAX / 1048576 ))
if [ "$MEMMAX_MB" -ge 11000 ]; then DEF_EMU=3072; DEF_GUEST=1536; else DEF_EMU=2048; DEF_GUEST=1024; fi
EMU_MB=${HXA_EMU_MB:-$DEF_EMU}; export HXA_GUEST_MB=${HXA_GUEST_MB:-$DEF_GUEST}
"$SDK/emulator/emulator" -avd hxa -no-window -no-audio -no-boot-anim -no-snapshot -gpu swiftshader_indirect \
  -memory "$EMU_MB" -cores "$EMU_CORES" -netdelay none -netspeed full > "$OUT/emulator.log" 2>&1 &
EMU=$!
# What the host looked like during the run (an emulator that freezes on a
# loaded runner is told from an app that blocks by this and the ANR evidence)
# the job's own limits and, every 30 s, who reads the disk and how close the job is to its memory limit
{ echo "cgroup: memory.max=$(cat /sys/fs/cgroup/memory.max 2>/dev/null) cpu.max=$(cat /sys/fs/cgroup/cpu.max 2>/dev/null) cpuset=$(cat /sys/fs/cgroup/cpuset.cpus.effective 2>/dev/null) /dev/shm=$(df -m /dev/shm | awk 'NR==2{print $2}')MB"; } > "$OUT/cgroup.log"
( while :; do
    { echo "== $(date +%T)"
      echo "memory.current=$(cat /sys/fs/cgroup/memory.current 2>/dev/null) $(tr '\n' ' ' < /sys/fs/cgroup/memory.events 2>/dev/null)"
      grep -E '^(anon|file|file_mapped|workingset_refault_file|pgmajfault) ' /sys/fs/cgroup/memory.stat 2>/dev/null | tr '\n' ' '; echo
      echo "psi: $(tr '\n' ' ' < /sys/fs/cgroup/memory.pressure 2>/dev/null) $(tr '\n' ' ' < /sys/fs/cgroup/io.pressure 2>/dev/null)"
      for p in /proc/[0-9]*; do r=$(awk '/^read_bytes/{print int($2/1048576)}' "$p/io" 2>/dev/null); [ -n "$r" ] && echo "$r MB read by $(cat "$p/comm" 2>/dev/null) (pid ${p#/proc/})"; done | sort -rn | head -4
    } >> "$OUT/cgroup.log" 2>/dev/null; sleep 30; done ) &
CGPID=$!
{ echo "host: $(nproc) cpus, $(free -m | awk '/Mem:/{print $2" MB RAM, "$7" MB available"}'), emulator -cores $EMU_CORES -memory $EMU_MB, guest VM $HXA_GUEST_MB MB, memory.max $MEMMAX_MB MB"; } > "$OUT/load.log"
( while :; do echo "$(date +%T) load $(cut -d' ' -f1-3 /proc/loadavg) $(vmstat 1 2 | tail -1) own_cpu_s=$(awk '/usage_usec/{print int($2/1e6)}' /sys/fs/cgroup/cpu.stat 2>/dev/null) mem_max_hits=$(awk '/^max /{print $2}' /sys/fs/cgroup/memory.events 2>/dev/null) refault=$(awk '/^workingset_refault_file /{print $2}' /sys/fs/cgroup/memory.stat 2>/dev/null) anon_mb=$(awk '/^anon /{print int($2/1048576)}' /sys/fs/cgroup/memory.stat 2>/dev/null) own_read_mb=$(awk '{for(i=1;i<=NF;i++) if($i ~ /^rbytes=/){split($i,a,"=");s+=a[2]}} END{print int(s/1e6)}' /sys/fs/cgroup/io.stat 2>/dev/null)"; sleep 5; done >> "$OUT/load.log" 2>/dev/null ) &
LOADPID=$!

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
  kill "${LOADPID:-0}" "${CGPID:-0}" 2>/dev/null || true
  "$ADB" emu kill >/dev/null 2>&1 || true
  sleep 2
  kill "$EMU" 2>/dev/null || true
  [ -f "$DATA/api.pid" ] && kill "$(cat "$DATA/api.pid")" 2>/dev/null || true
  pkill -f "[q]emu-system-x86_64.*$DATA" 2>/dev/null || true
  sleep 1
  rm -rf "$DATA"
}
trap cleanup EXIT

if [ "${HXA_FRAMES:-0}" != 1 ]; then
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
fi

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
# Let the freshly booted system settle before the app starts. sys.boot_completed
# only says system_server is up: for minutes afterwards Google Play services,
# the launcher and System UI run first-boot jobs (package verification, dex
# optimisation) with software GL, and a process that cannot answer input in 5 s
# gets an "isn't responding" dialog that steals focus from whatever the test
# touches (ANR evidence of failing runs: anr/*; always launcher, gms or
# System UI in the first minutes, never our app). So wait until the guest CPU
# has been >= 70% idle for 6 consecutive 2 s samples and no "Not Responding"
# dialog holds the focus (at most 5 minutes; then go on and let the checks
# speak). Any dialog meanwhile is answered with Back (= Wait).
#
# hide_error_dialogs: the ANR dialogs of OTHER processes (launcher, Play
# services, System UI) are cosmetic on a throwaway test device but, on a runner
# whose own CPU is stolen by neighbours, they pop up over the app under test and
# make every screenshot/tap check read the dialog. They are hidden; the ANR
# itself stays in the log, and the e2e fails if the log names OUR app
# ("the app itself never hit an ANR").
"$ADB" shell settings put global hide_error_dialogs 1 || true
quiet=0
for i in $(seq 1 150); do
  if "$ADB" shell dumpsys window 2>/dev/null | grep -q "mCurrentFocus=.*Not Responding"; then
    "$ADB" shell input keyevent KEYCODE_BACK || true; quiet=0; continue
  fi
  idle=$("$ADB" shell 'a=$(head -1 /proc/stat); sleep 2; b=$(head -1 /proc/stat); echo $a $b' 2>/dev/null | awk '{for(k=2;k<=9;k++){ta+=$k;tb+=$(k+11)} d=tb-ta; print (d>0)?int(100*($16-$5)/d):0}')
  echo "$(date +%T) idle ${idle:-?}" >> "$OUT/settle.log"
  if [ "${idle:-0}" -ge 70 ]; then quiet=$((quiet+1)); else quiet=0; fi
  [ "$quiet" -ge 6 ] && break
done
echo "settle: guest idle ${idle:-?}% after $i samples (quiet streak $quiet)"
[ "$quiet" -ge 6 ] || hxa_not_run "$OUT" "the emulator did not settle (guest idle ${idle:-?}%, quiet streak $quiet of 6 after $i samples)"
"$ADB" exec-out screencap -p > "$OUT/booted.png" 2>/dev/null || true
echo "ok - Android $API_LEVEL emulator booted ($("$ADB" shell getprop ro.product.model | tr -d '\r'))"
# The app reaches the node as 10.0.2.2 over the emulator's own network. Run 66045:
# the emulator booted WITHOUT one (ConnectivityService: "NetReassign [c 1] [a 0]"
# = no active network; the app's every login ended at once in "error sending
# request for https://10.0.2.2:8006"), so frames, Files, gamepad, latency and the
# rest all failed together although the node and the app were fine. Check the
# one thing they all depend on first, give the emulator's Wi-Fi/data a nudge if
# it is not there, and name that cause instead of seven product-looking FAILs.
# (a TCP connect to the node itself, or, where the image has no nc, an ICMP answer)
net_ok() { "$ADB" shell '(echo | toybox nc -w 3 10.0.2.2 8006 >/dev/null 2>&1 || ping -c 1 -W 3 10.0.2.2 >/dev/null 2>&1) && echo up' 2>/dev/null | grep -q up; }
for round in 1 2 3 4 5 6; do
  net_ok && break
  echo "emulator network: no answer from 10.0.2.2 (try $round/6), toggling Wi-Fi and data"
  "$ADB" shell 'svc wifi disable; sleep 2; svc wifi enable; svc data enable' >/dev/null 2>&1 || true
  sleep 8
done
if ! net_ok; then
  echo "FAIL the emulator has no network to the host (10.0.2.2 does not answer): not a fault of the app or the node; every check that needs the node would fail"
  "$ADB" shell dumpsys connectivity 2>/dev/null | grep -iE "NetworkAgentInfo|Active default|validated|WIFI|state:" | head -20
  "$ADB" shell ip addr 2>/dev/null | head -20; "$ADB" shell ip route 2>/dev/null | head
  exit 1
fi
echo "ok - the emulator reaches the host (10.0.2.2)"
"$ADB" install -r -g "$APK" >/dev/null
echo "ok - app installed"

rc=0
if [ "${HXA_FRAMES:-0}" = 1 ]; then
  # Occlumency frames: the node, a real domain and a plain VM live in a privileged sibling (hx_console_android_frames_run.sh)
  bash "$HERE/hx_console_android_frames_run.sh" "$BIN" "$ADB" "$OUT" "$DATA/images/alpine-virt.iso" || rc=$?
  timeout 60 "$ADB" logcat -d -s HorcruxConsole HorcruxVideo HorcruxAudio AndroidRuntime > "$OUT/logcat.txt" 2>/dev/null || true
  kill "$LOADPID" "$CGPID" 2>/dev/null || true
  [ $rc -eq 0 ] || { echo "---- logcat (tail)"; tail -60 "$OUT/logcat.txt"; }
  exit $rc
fi
HXA_ADB="$ADB" HXC_ALPINE_ISO="$DATA/images/alpine-virt.iso" HXA_OUT="$OUT" HXA_TOOLS_ISO="$TOOLS_ISO" HXA_LINUX_IMAGE="$LIN_IMG" python3 -u "$HERE/hx_console_android_e2e.py" || rc=$?
if [ -n "$REL_APK" ] && [ $rc -eq 0 ]; then
  "$ADB" uninstall solutions.errant.horcrux >/dev/null 2>&1 || true
  "$ADB" install -r -g "$REL_APK" >/dev/null
  echo "ok - release build installed"
  HXA_ADB="$ADB" HXA_RELEASE=1 HXC_ALPINE_ISO="$DATA/images/alpine-virt.iso" HXA_OUT="$OUT/release" \
    python3 -u "$HERE/hx_console_android_e2e.py" || rc=$?
fi
timeout 60 "$ADB" logcat -d -s HorcruxConsole HorcruxVideo HorcruxAudio AndroidRuntime > "$OUT/logcat.txt" 2>/dev/null || true
kill "$LOADPID" "$CGPID" 2>/dev/null || true
if [ $rc -ne 0 ]; then
  echo "---- logcat (tail)"; tail -60 "$OUT/logcat.txt"
  echo "---- api.log (tail)"; tail -80 "$DATA/api.log"
fi
cp "$DATA/api.log" "$OUT/api.log" 2>/dev/null || true
exit $rc
