#!/bin/bash
# Real-effect proof of the helper memory limit (horcrux_common::helper_guard): a scanner bigger than its limit fails cleanly and
# the guest stand-in lives. Step 1 builds the test binary in a normal container; step 2 runs only that binary in a SMALL
# privileged container (3 GB, no swap) with a private cgroup namespace, so the test owns a cgroup v2 root.
# Usage: ci/cgroup-limit-e2e.sh [image]   (run on a build host, never on a hypervisor)
set -eu
IMG=${1:-rust:1-bookworm}
SRC=$(cd "$(dirname "$0")/.." && pwd)
T=${HX_TARGET_DIR:-hx-cgroup-e2e-target}; C=${HX_CARGO_HOME:-hx-cgroup-e2e-cargo}
RUN=(docker run --rm -v "$SRC":/src -v "$T":/src/target -v "$C":/cg -e CARGO_HOME=/cg -e CARGO_PROFILE_DEV_DEBUG=0 -w /src)
"${RUN[@]}" --memory=11g --memory-swap=11g "$IMG" bash -c '
set -eu
apt-get update -qq >/dev/null; apt-get install -y -qq clang libvirt-dev libpam0g-dev qemu-utils >/dev/null
cargo test -p horcrux-api --lib --no-run > /tmp/b.log 2>&1; tail -3 /tmp/b.log
sed -n "s/.*Executable unittests src.lib.rs (\(.*\))/\1/p" /tmp/b.log | head -1 > target/.e2e-bin
test -s target/.e2e-bin'
BIN=$(cat "$T/.e2e-bin")
"${RUN[@]}" --name "hx-cgroup-e2e-$$" --privileged --cgroupns=private --memory=3g --memory-swap=3g "$IMG" bash -c '
set -eu
apt-get update -qq >/dev/null; apt-get install -y -qq libvirt0 libpam0g >/dev/null
# cgroup v2 no-internal-processes rule: move everything out of the root, then hand out the controllers.
mkdir -p /sys/fs/cgroup/init
for i in 1 2 3; do for p in $(cat /sys/fs/cgroup/cgroup.procs); do echo $p > /sys/fs/cgroup/init/cgroup.procs 2>/dev/null || true; done; done
for c in memory cpu io; do echo +$c > /sys/fs/cgroup/cgroup.subtree_control 2>/dev/null || true; done
echo "controllers: $(cat /sys/fs/cgroup/cgroup.subtree_control)"
/src/'"$BIN"' --ignored --nocapture scanner_bigger_than_its_limit'
