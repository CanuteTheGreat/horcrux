#!/bin/bash
# Occlumency frames (M4) with a REAL guest: an Alpine guest in a real domain, viewed through the node's WebRTC console in Chromium,
# paints fake banners, writes the framebuffer and floods its console; the host's signed frame and label must stay. Throwaway
# privileged sibling container (like domains_e2e.sh); nothing outside it is touched. TCG is enough (no /dev/kvm needed).
# Usage: frames_guest_e2e.sh <horcrux-api binary> [image]   (FRAMES_OUT_HOST=<dir> copies the screenshots out; HXC_CACHE caches the ISO)
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-frames-guest-${HX_RUN_TAG:-$$}"
OUT=${FRAMES_OUT_HOST:-}
CACHE=${HXC_CACHE:-$HOME/.cache/hxc}
mkdir -p "$CACHE"
AISO="$CACHE/alpine-virt.iso"
if [ ! -s "$AISO" ]; then
  AMIRROR=${HXC_ALPINE_MIRROR:-https://dl-cdn.alpinelinux.org/alpine/latest-stable/releases/x86_64}
  meta=$(curl -fsSL --retry 3 "$AMIRROR/latest-releases.yaml")
  afile=$(printf '%s\n' "$meta" | awk '/flavor: alpine-virt/{f=1} f&&/file:/{print $2; exit}')
  asum=$(printf '%s\n' "$meta" | awk '/flavor: alpine-virt/{f=1} f&&/sha256:/{print $2; exit}')
  curl -fsSL --retry 3 -o "$AISO.part" "$AMIRROR/$afile"
  echo "$asum  $AISO.part" | sha256sum -c --quiet || { echo "FAIL Alpine ISO checksum"; exit 1; }
  mv "$AISO.part" "$AISO"
fi
cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT
docker run -d --name "$NAME" --memory 4g --shm-size 512m --privileged "$IMAGE" sleep 3000 >/dev/null
hx_sibling_apt_prep "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$AISO" "$NAME":/tmp/alpine-virt.iso
docker cp "$(dirname "$0")/frames_guest_e2e.py" "$NAME":/tmp/frames_guest_e2e.py
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-system-modules-opengl ffmpeg qemu-utils iproute2 curl python3 python3-venv libvirt0 acl util-linux >/dev/null
python3 -m venv /tmp/pw && /tmp/pw/bin/pip install -q playwright pillow && /tmp/pw/bin/playwright install --with-deps chromium >/dev/null 2>&1'
rc=0
docker exec "$NAME" bash -c '
set -euo pipefail
mkdir -p /tmp/iso && cd /tmp/iso
HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/tmp/iso \
HORCRUX_DATABASE_URL=sqlite:///tmp/iso/horcrux.db HORCRUX_SSL_DIR=/tmp/iso/ssl HORCRUX_CONSOLE_SETTINGS=/tmp/iso/console.json \
HORCRUX_VM_STORAGE=/tmp/iso/vms ADMIN_PASSWORD=admin RUST_LOG=info,horcrux_vm::console=debug RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=1000 \
  nohup horcrux-api >> /tmp/iso/api.log 2>&1 &
for i in $(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && break; sleep 1; done
/tmp/pw/bin/python -u /tmp/frames_guest_e2e.py || { echo "---- api.log"; tail -80 /tmp/iso/api.log; for f in /var/run/horcrux-vm-*.qemu.log; do echo "---- $f"; tail -20 "$f"; done; exit 1; }
' || rc=$?
if [ -n "$OUT" ]; then mkdir -p "$OUT"; docker cp "$NAME":/tmp/frames-out/. "$OUT"/ 2>/dev/null || true; fi
exit $rc
