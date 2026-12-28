#!/bin/bash
# Runs ON the rw-man node host (rw-man-02), never on the lane host. ETPhoneHome: the CI "Build Debug APK" job, in one capped container.
#   build.sh RW SHA12 KEY      source tree already unpacked in RW/src/SHA12 (RW = .../plphone/etphonehome)
# Result: RW/bundles/SHA12/{app-debug-hooks.apk, etph-build-info.txt, DONE}
#   app-debug-hooks.apk  tun-pipe (arm64 only: the phone) + `./gradlew -PbillingTestHooks=true assembleDebug`, debug-signed (committed debug key)
# ONE Android SDK + ONE gradle home for all Android apps of the lane: RW/../shared/{sdk,gradle}. The caller holds flock plphone/build.lock.
set -euo pipefail
RW=$1; S=$2; K=${3:-none}
SH=$(dirname "$RW")/shared
SRC=$RW/src/$S; OUT=$RW/bundles/$S
mkdir -p "$OUT" "$SH"/{sdk,gradle} "$RW"/{cargo,rustup}
rm -f "$OUT/DONE" "$OUT"/*.rc
IMG=catthehacker/ubuntu:act-26.04
cat > "$OUT/apk.sh" <<'E'
set -ex
export ANDROID_HOME=/sdk ANDROID_SDK_ROOT=/sdk GRADLE_USER_HOME=/gradle PATH=/root/.cargo/bin:$PATH
apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends build-essential openjdk-25-jdk-headless unzip curl ca-certificates >/dev/null
# Android SDK (shared, idempotent): the same components .forgejo/scripts/setup-android-sdk.sh + build-tun-pipe-android.sh install
NDK=27.2.12479018
if [ ! -x /sdk/cmdline-tools/latest/bin/sdkmanager ]; then
  mkdir -p /sdk/cmdline-tools
  curl -fsSL --retry 3 -o /tmp/cl.zip https://dl.google.com/android/repository/commandlinetools-linux-11076708_latest.zip
  unzip -q /tmp/cl.zip -d /sdk/cmdline-tools && mv /sdk/cmdline-tools/cmdline-tools /sdk/cmdline-tools/latest
fi
SM=/sdk/cmdline-tools/latest/bin/sdkmanager
{ yes || true; } | $SM --sdk_root=/sdk --licenses >/dev/null 2>&1 || true
[ -d /sdk/platforms/android-37.0 ] || $SM --sdk_root=/sdk "platforms;android-37.0" >/dev/null
[ -d /sdk/build-tools/37.0.0 ] || $SM --sdk_root=/sdk "build-tools;37.0.0" >/dev/null
[ -d /sdk/platform-tools ] || $SM --sdk_root=/sdk "platform-tools" >/dev/null
[ -d /sdk/ndk/$NDK ] || $SM --sdk_root=/sdk "ndk;$NDK" >/dev/null
# the root-mode helper for the phone's ABI (what build-tun-pipe-android.sh does for four ABIs)
bash ci/install-rust.sh aarch64-linux-android
BIN=/sdk/ndk/$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$BIN/aarch64-linux-android26-clang
( cd desktop && cargo build --release -p etphonehome-tun-pipe --bin tun-pipe --target aarch64-linux-android \
    --config 'profile.release.opt-level="z"' --config 'profile.release.strip=true' )
mkdir -p android/app/src/main/jniLibs/arm64-v8a
cp desktop/target/aarch64-linux-android/release/tun-pipe android/app/src/main/jniLibs/arm64-v8a/libtun_pipe.so
rm -rf desktop/target
cd android
./gradlew --no-daemon --max-workers=2 -PbillingTestHooks=true assembleDebug
cp app/build/outputs/apk/debug/app-debug.apk /out/app-debug-hooks.apk
cd ..
{
  echo "commit=$LANE_SHA"
  echo "version_name=$(sed -n 's/.*versionName "\(.*\)"/\1/p' android/app/build.gradle | head -1)"
  echo "version_code=$(sed -n 's/.*versionCode \([0-9]*\).*/\1/p' android/app/build.gradle | head -1)"
  echo "billing_test_hooks=true"
  echo "sha256_app_debug_apk=$(sha256sum /out/app-debug-hooks.apk | cut -d' ' -f1)"
  echo "built_at=$(date -u +%FT%TZ)"
} > /out/etph-build-info.txt
E
fin='bash /cmd.sh; rc=$?; chown -R $HU:$HG /out /w/android/app 2>/dev/null; exit $rc'
docker run --rm --name "hxpl-etph-apk-$S" --memory=8g --cpus=4 -v "$SRC:/w" -w /w -e HU="$(id -u)" -e HG="$(id -g)" -e HOME=/root \
  -e CARGO_HOME=/root/.cargo -e RUSTUP_HOME=/root/.rustup -e CARGO_TERM_COLOR=never -e CARGO_BUILD_JOBS=4 -e LANE_SHA="$S" \
  -e CARGO_PROFILE_RELEASE_DEBUG=0 \
  -v "$RW/cargo:/root/.cargo" -v "$RW/rustup:/root/.rustup" -v "$SH/sdk:/sdk" -v "$SH/gradle:/gradle" \
  -v "$OUT:/out" -v "$OUT/apk.sh:/cmd.sh:ro" "$IMG" bash -c "$fin" > "$OUT/apk.log" 2>&1 && rc=0 || rc=$?
echo $rc > "$OUT/apk.rc"
# the unpacked source (root-owned leftovers of gradle) goes away from a container
docker run --rm -v "$RW/src:/t" busybox sh -c "rm -rf /t/$S" || true
[ "$rc" = 0 ] || { echo "build failed (rc $rc), see $OUT/apk.log" >&2; exit 1; }
[ -s "$OUT/app-debug-hooks.apk" ] || { echo "no apk produced" >&2; exit 1; }
date -Is > "$OUT/DONE"
echo "bundle $S ready"
