#!/bin/bash
# Runs ON rw-man-02 (docker only, no java on the host), never on the lane host. JustTheTip build for the phone lane:
#   build.sh RW SHA12 KEY       source tree already unpacked in RW/src/SHA12; RW = <plphone>/justthetip
# Result: RW/bundles/SHA12/{app-debug.apk, app-debug-androidTest.apk, app-release-debugsigned.apk, dex-check.txt, dex-check.rc, DONE}
#   app-debug.apk / app-debug-androidTest.apk   .debug package, Google TEST ad ids (the instrumented suite)
#   app-release-debugsigned.apk                 the R8-minified release build (what ships, real AdMob ids), re-signed with a local
#                                               debug key like ci/release-launch-smoke.sh does (cannot update over the Play-signed app)
#   dex-check.txt/.rc                           ci/check-release-dex.py --require on the unsigned release APK (2.2.1 R8/WorkManager guard);
#                                               rc != 0 is an app finding, reported by the release scenario as a FAIL line
# ONE Android SDK + ONE gradle home shared by the three Android lane apps (<plphone>/shared/{sdk,gradle}); the caller holds
# plphone/build.lock (flock), so one build at a time. The per-sha source and build outputs are deleted when done.
set -euo pipefail
RW=$1; S=$2
SH=$(dirname "$RW")/shared
SRC=$RW/src/$S; OUT=$RW/bundles/$S
mkdir -p "$OUT" "$SH"/{sdk,gradle} "$RW/keys"
rm -f "$OUT/DONE" "$OUT"/*.rc "$OUT"/*.apk
IMG=catthehacker/ubuntu:act-26.04
cat > "$OUT/apk.sh" <<'E'
set -ex
export HOME=/root ANDROID_HOME=/root/android-sdk ANDROID_SDK_ROOT=/root/android-sdk GRADLE_USER_HOME=/gradle
apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends openjdk-25-jdk-headless unzip curl python3 >/dev/null
bash ci/setup-android-sdk.sh
BT=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
./gradlew --no-daemon --console=plain :androidApp:assembleDebug :androidApp:assembleDebugAndroidTest :androidApp:assembleRelease
cp androidApp/build/outputs/apk/debug/androidApp-debug.apk /out/app-debug.apk
cp androidApp/build/outputs/apk/androidTest/debug/androidApp-debug-androidTest.apk /out/app-debug-androidTest.apk
REL=$(ls androidApp/build/outputs/apk/release/*.apk | head -1)
# the 2.2.1 guard: a failure is a finding for the app, not for the build
set +e
python3 ci/check-release-dex.py --require "$REL" > /out/dex-check.txt 2>&1; echo $? > /out/dex-check.rc
set -e
cat /out/dex-check.txt
KS=/keys/debug.keystore
[ -f "$KS" ] || keytool -genkeypair -keystore "$KS" -storepass android -keypass android -alias androiddebugkey \
  -dname "CN=Android Debug,O=Android,C=US" -keyalg RSA -keysize 2048 -validity 10000 >/dev/null 2>&1
"$BT/apksigner" sign --ks "$KS" --ks-pass pass:android --key-pass pass:android --ks-key-alias androiddebugkey \
  --out /out/app-release-debugsigned.apk "$REL"
"$BT/apksigner" verify /out/app-release-debugsigned.apk
E
fin='bash /cmd.sh; rc=$?; chown -R '"$(id -u):$(id -g)"' /out /keys 2>/dev/null; exit $rc'
rc=0
docker run --rm --name "hxpl-justthetip-$S" --memory=8g --cpus=4 -w /w -v "$SRC:/w" -v "$OUT:/out" -v "$RW/keys:/keys" \
  -v "$SH/sdk:/root/android-sdk" -v "$SH/gradle:/gradle" -v "$OUT/apk.sh:/cmd.sh:ro" "$IMG" bash -c "$fin" > "$OUT/apk.log" 2>&1 || rc=$?
echo $rc > "$OUT/apk.rc"
# gradle leaves root-owned files in the source: delete the per-sha source and build outputs from a container
docker run --rm -v "$RW/src:/t" busybox sh -c "rm -rf /t/$S" || true
if [ $rc != 0 ]; then echo "build failed (rc $rc), see $OUT/apk.log" >&2; tail -20 "$OUT/apk.log" >&2; exit 1; fi
for f in app-debug.apk app-debug-androidTest.apk app-release-debugsigned.apk; do [ -s "$OUT/$f" ] || { echo "missing $f" >&2; exit 1; }; done
rm -f "$OUT/apk.sh"
date -Is > "$OUT/DONE"
echo "bundle $S ready"
