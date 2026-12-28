#!/bin/bash
# Occlumency frames (M4) end to end: hostile-guest tests of the trust frame, label, full screen, cursor, picture size and floods,
# against the real page the node serves for a real domain, in a real Chromium. Throwaway privileged sibling container, like
# domains_e2e.sh; nothing outside it is touched.
# Usage: frames_e2e.sh <horcrux-api binary> [image]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-frames-e2e-${HX_RUN_TAG:-$$}"
OUT=${FRAMES_OUT_HOST:-}
cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT
docker run -d --name "$NAME" --memory 3g --shm-size 512m --privileged "$IMAGE" sleep 3000 >/dev/null
hx_sibling_apt_prep "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$(dirname "$0")/frames_e2e.py" "$NAME":/tmp/frames_e2e.py
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-utils iproute2 curl python3 python3-venv libvirt0 acl util-linux >/dev/null
python3 -m venv /tmp/pw && /tmp/pw/bin/pip install -q playwright pillow && /tmp/pw/bin/playwright install --with-deps chromium >/dev/null 2>&1'
rc=0
docker exec "$NAME" bash -c '
set -euo pipefail
mkdir -p /tmp/iso && cd /tmp/iso
HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/tmp/iso \
HORCRUX_DATABASE_URL=sqlite:///tmp/iso/horcrux.db HORCRUX_SSL_DIR=/tmp/iso/ssl \
HORCRUX_VM_STORAGE=/tmp/iso/vms ADMIN_PASSWORD=admin RUST_LOG=info RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=1000 \
  nohup horcrux-api >> /tmp/iso/api.log 2>&1 &
for i in $(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && break; sleep 1; done
/tmp/pw/bin/python /tmp/frames_e2e.py || { echo "---- api.log"; tail -60 /tmp/iso/api.log; exit 1; }
' || rc=$?
if [ -n "$OUT" ]; then mkdir -p "$OUT"; docker cp "$NAME":/tmp/frames-out/. "$OUT"/ 2>/dev/null || true; fi
exit $rc
