#!/bin/bash
# Occlumency frames on the Android app: runs inside hx_console_android_e2e.sh (HXA_FRAMES=1) after the emulator booted and the app is
# installed. The node, a REAL domain (signed label) and a plain VM run in a throwaway privileged sibling container that shares this job's
# network namespace (so the emulator reaches the node as 10.0.2.2, like in the other Android e2e); nothing outside it is touched.
# Usage: hx_console_android_frames_run.sh <horcrux-api binary> <adb> <out dir> <alpine iso>
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=$1; ADB=$2; OUT=$3; ISO=$4
IMAGE=${HX_IMAGE:-catthehacker/ubuntu:act-26.04}
NAME="hxa-frames-${HX_RUN_TAG:-$$}"
NET=host
docker inspect "$(hostname)" >/dev/null 2>&1 && NET="container:$(hostname)"
cleanup() {
  docker cp "$NAME":/tmp/iso/api.log "$OUT/api.log" >/dev/null 2>&1 || true
  docker rm -f "$NAME" >/dev/null 2>&1 || true
}
trap cleanup EXIT
docker run -d --name "$NAME" --network "$NET" --privileged --memory 3g --shm-size 512m "$IMAGE" sleep 7200 >/dev/null
hx_sibling_apt_prep "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker exec "$NAME" mkdir -p /tmp/iso/images /etc/horcrux /var/log/horcrux
docker cp "$ISO" "$NAME":/tmp/alpine-virt.iso
docker cp "$ISO" "$NAME":/tmp/iso/images/alpine-virt.iso
docker exec "$NAME" bash -c 'echo "role = \"occlumency\"" > /etc/horcrux/role.toml'
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
  qemu-system-x86 qemu-system-modules-opengl ffmpeg qemu-utils iproute2 curl python3 libvirt0 acl util-linux >/dev/null'
docker exec -d "$NAME" bash -c 'mkdir -p /tmp/iso && cd /tmp/iso && exec env HORCRUX_HOST=0.0.0.0 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/tmp/iso \
  HORCRUX_DATABASE_URL=sqlite:///tmp/iso/horcrux.db HORCRUX_SSL_DIR=/tmp/iso/ssl HORCRUX_CONSOLE_SETTINGS=/tmp/iso/console.json HORCRUX_VM_STORAGE=/tmp/iso/vms \
  ADMIN_PASSWORD=admin RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=1000 RUST_LOG=info,horcrux_vm::console=debug \
  horcrux-api >> /tmp/iso/api.log 2>&1'
for i in $(seq 1 90); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && break; sleep 1; done
curl -skf https://127.0.0.1:8006/api/health >/dev/null || { echo "FAIL the node in the sibling did not start"; docker exec "$NAME" tail -40 /tmp/iso/api.log; exit 1; }
echo "ok - node up in the sibling (network: $NET)"
rc=0
HXA_SIB="$NAME" HXA_ADB="$ADB" HXA_OUT="$OUT" python3 -u "$HERE/hx_console_android_frames_e2e.py" || rc=$?
exit $rc
