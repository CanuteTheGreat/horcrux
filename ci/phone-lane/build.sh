#!/bin/bash
# Runs ON the rw-man node host (rw-man-02), never on the lane host: builds everything the phone lane
# needs for one commit, in capped containers with persistent cargo/gradle/SDK caches.
#   build.sh RW SHA12 IMGKEY      source tree already unpacked in RW/src/SHA12
# Result: RW/bundles/SHA12/{app-debug-hooks.apk, app-release.apk, horcrux-api, images -> RW/images-cache/IMGKEY, DONE}
#   app-debug-hooks.apk  -PautotestHooks=true debug build (the e2e's first pass, the soak)
#   app-release.apk      the R8-shrunk release build, debug-signed (the e2e's release pass)
#   horcrux-api          the node (--all-features, as ci.yml builds it)
#   images/              Alpine virt ISO, the Debian test image, the guest tools CD (rebuilt only when their inputs change)
set -euo pipefail
RW=$1; S=$2; K=$3
SRC=$RW/src/$S; OUT=$RW/bundles/$S; IM=$RW/images-cache/$K
mkdir -p "$OUT" "$IM" "$RW"/{target-apk,sdk,gradle,target-node,target-img}
mkdir -p "$RW"/{cargo,rustup}   # ONE toolchain/registry dir: the steps run one after the other (a shared disk budget: <15 GB here)
rm -f "$OUT/DONE" "$OUT"/*.rc
IMG=catthehacker/ubuntu:act-26.04
common=(--rm -v "$SRC:/w" -w /w -e HU="$(id -u)" -e HG="$(id -g)" -e CARGO_TERM_COLOR=never -e HOME=/root
        -e CARGO_HOME=/root/.cargo -e RUSTUP_HOME=/root/.rustup)
cr() { echo -v "$RW/cargo:/root/.cargo" -v "$RW/rustup:/root/.rustup"; }
export_dbg='-e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_PROFILE_TEST_DEBUG=0'   # no debug info: the target dirs are a third the size

cat > "$OUT/apk.sh" <<'E'
set -ex
export ANDROID_HOME=/sdk GRADLE_USER_HOME=/gradle PATH=/root/.cargo/bin:$PATH
apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends build-essential clang libvirt-dev libpam0g-dev openjdk-25-jdk-headless unzip curl python3 >/dev/null
bash ci/install-rust.sh aarch64-linux-android
bash horcrux-mobile-android/setup-android-sdk.sh
ABIS=arm64-v8a bash horcrux-mobile-android/build-native.sh
cd horcrux-mobile-android
./gradlew --no-daemon -PautotestHooks=true assembleDebug
cp app/build/outputs/apk/debug/app-debug.apk /out/app-debug-hooks.apk
./gradlew --no-daemon -PreleaseDebugSigned=true assembleRelease
cp app/build/outputs/apk/release/app-release.apk /out/app-release.apk
E
cat > "$OUT/node.sh" <<'E'
set -ex
export PATH=/root/.cargo/bin:$PATH
apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends build-essential clang libvirt-dev libpam0g-dev curl python3 >/dev/null
bash ci/install-rust.sh
cargo build -p horcrux-api --all-features
cp "$CARGO_TARGET_DIR/debug/horcrux-api" /out/horcrux-api
E
cat > "$OUT/img.sh" <<'E'
set -ex
export PATH=/root/.cargo/bin:$PATH
apt-get update -qq; DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends build-essential clang libvirt-dev libpam0g-dev qemu-system-x86 qemu-utils qemu-system-modules-opengl xorriso ffmpeg curl python3 >/dev/null
bash ci/install-rust.sh x86_64-unknown-linux-musl
cargo build -p horcrux-guest-tools --release --target x86_64-unknown-linux-musl
bash ci/build-guest-tools-pkgs.sh
: > /tmp/placeholder-x64.msi
MSI=/tmp/placeholder-x64.msi bash ci/build-guest-tools-iso.sh
cp dist/horcrux-guest-tools.iso /img/
HXL_MOBILE=1 python3 -u ci/linux-test-image.py /img/debian-test.qcow2.part
mv /img/debian-test.qcow2.part /img/debian-test.qcow2
A=https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/x86_64
meta=$(curl -fsSL --retry 3 $A/latest-releases.yaml)
f=$(printf '%s\n' "$meta" | awk '/flavor: alpine-virt/{f=1} f&&/file:/{print $2; exit}')
curl -fsSL --retry 3 -o /img/alpine-virt.iso $A/$f
E
fin='bash /cmd.sh; rc=$?; chown -R $HU:$HG /out /img /w/horcrux-mobile-android/app 2>/dev/null; exit $rc'
run_step() {   # name memory cpus extra-docker-args... ; the step's target dir is deleted right after it
  local n=$1 mem=$2 cpus=$3; shift 3
  docker run "${common[@]}" $(cr $n) $export_dbg --name "hxpl-$n-$S" --memory=$mem --cpus=$cpus -e CARGO_BUILD_JOBS=$cpus "$@" \
    -v "$OUT:/out" -v "$OUT/$n.sh:/cmd.sh:ro" "$IMG" bash -c "$fin" > "$OUT/$n.log" 2>&1; echo $? > "$OUT/$n.rc"
  rm -rf "$RW/target-$n"/* "$RW/target-$n"/.[!.]* 2>/dev/null || docker run --rm -v "$RW/target-$n:/t" busybox sh -c 'rm -rf /t/* /t/.[!.]*' || true
}
run_step apk 8g 4 -v "$RW/target-apk:/w/target" -v "$RW/sdk:/sdk" -v "$RW/gradle:/gradle"
run_step node 8g 4 -e CARGO_TARGET_DIR=/target -v "$RW/target-node:/target"
if [ ! -s "$IM/horcrux-guest-tools.iso" ] || [ ! -s "$IM/debian-test.qcow2" ] || [ ! -s "$IM/alpine-virt.iso" ]; then
  run_step img 6g 3 --device /dev/kvm -e CARGO_TARGET_DIR=/target -v "$RW/target-img:/target" -v "$IM:/img"
else
  echo 0 > "$OUT/img.rc"
fi
rc=0
for p in apk node img; do [ "$(cat "$OUT/$p.rc")" = 0 ] || { echo "build step $p failed (rc $(cat "$OUT/$p.rc")), see $OUT/$p.log" >&2; rc=1; }; done
[ $rc = 0 ] || exit $rc
ln -sfn "$IM" "$OUT/images"
# the unpacked source is not needed once built; gradle/kotlin leave root-owned files in it, so remove it from a container
docker run --rm -v "$RW/src:/t" busybox sh -c "rm -rf /t/$S" || true
date -Is > "$OUT/DONE"
echo "bundle $S ready"
