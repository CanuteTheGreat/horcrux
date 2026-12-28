#!/bin/bash
# Runs ON the rw-man node host (rw-man-02), never on the lane host: builds SSHerpa's two APKs for one commit in ONE capped
# container (catthehacker/ubuntu:act-26.04, JDK 25 from apt) with the SDK and the gradle cache shared by all the phone-lane
# Android apps (SHARED/sdk, SHARED/gradle; the lane holds SHARED/build.lock, so one build at a time).
#   build.sh RW SHA12 KEY       source tree already unpacked in RW/src/SHA12 (RW = SHARED/ssherpa)
# Result: RW/bundles/SHA12/{app-debug.apk, app-release.apk, DONE}
#   app-debug.apk    :android:app:assembleDebug -> app.ssherpa.debug (installs beside the store app; DIRECT_PRO + test Pro keys)
#   app-release.apk  assembleRelease -PdebugSignedRelease=true: the R8-shrunk release build, debug-signed, applicationId app.ssherpa
# Flags as .forgejo/workflows/build-debug-apk.yml / ci.yml (memory caps, in-process kotlin, retry loop around gradle).
set -euo pipefail
RW=$1; S=$2
SH=$(dirname "$RW")/shared
SRC=$RW/src/$S; OUT=$RW/bundles/$S
mkdir -p "$OUT" "$SH"/{sdk,gradle}
rm -f "$OUT/DONE" "$OUT"/*.rc
IMG=catthehacker/ubuntu:act-26.04

cat > "$OUT/apk.sh" <<'E'
set -ex
export ANDROID_HOME=/root/android-sdk GRADLE_USER_HOME=/gradle
apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends openjdk-25-jdk-headless unzip curl ca-certificates >/dev/null
export JAVA_HOME=$(dirname "$(dirname "$(readlink -f "$(which javac)")")")
SDKM=$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager
if [ ! -x "$SDKM" ]; then
  rm -rf "$ANDROID_HOME/cmdline-tools"
  bash .forgejo/scripts/setup-android-sdk.sh        # cmdline tools + licenses + platform + build-tools of this repo
elif [ ! -d "$ANDROID_HOME/platforms/android-37.1" ] || [ ! -d "$ANDROID_HOME/build-tools/36.0.0" ]; then
  yes | "$SDKM" --sdk_root="$ANDROID_HOME" --licenses >/dev/null 2>&1 || true
  "$SDKM" --sdk_root="$ANDROID_HOME" "platform-tools" "platforms;android-37.1" "build-tools;36.0.0" >/dev/null
fi
chmod +x ./gradlew
G=(--console=plain --no-daemon --max-workers=2 "-Dorg.gradle.jvmargs=-Xmx3072m -XX:MaxMetaspaceSize=768m" -Dorg.gradle.parallel=false -Pkotlin.compiler.execution.strategy=in-process)
gr() { for a in 1 2 3; do ./gradlew "$@" "${G[@]}" && return 0; ./gradlew --stop || true; sleep $((a * 15)); done; return 1; }
gr :android:app:assembleDebug
cp android/app/build/outputs/apk/debug/app-debug.apk /out/app-debug.apk
gr :android:app:assembleRelease -PdebugSignedRelease=true
cp android/app/build/outputs/apk/release/app-release.apk /out/app-release.apk
E
fin='bash /cmd.sh; rc=$?; chown -R $HU:$HG /out 2>/dev/null; exit $rc'
docker rm -f "hxpl-ssherpa-$S" >/dev/null 2>&1 || true
docker run --rm --name "hxpl-ssherpa-$S" --memory=8g --cpus=4 -v "$SRC:/w" -w /w -e HU="$(id -u)" -e HG="$(id -g)" -e HOME=/root \
  -v "$SH/sdk:/root/android-sdk" -v "$SH/gradle:/gradle" -v "$OUT:/out" -v "$OUT/apk.sh:/cmd.sh:ro" "$IMG" bash -c "$fin" > "$OUT/apk.log" 2>&1 && rc=0 || rc=$?
echo $rc > "$OUT/apk.rc"
# the unpacked source and its gradle output are not needed once built; the container left root-owned files in it
docker run --rm -v "$RW/src:/t" busybox sh -c "rm -rf /t/$S" || true
[ "$rc" = 0 ] || { echo "build failed (rc $rc), see $OUT/apk.log" >&2; exit 1; }
[ -s "$OUT/app-debug.apk" ] && [ -s "$OUT/app-release.apk" ] || { echo "apks missing" >&2; exit 1; }
date -Is > "$OUT/DONE"
echo "bundle $S ready"
