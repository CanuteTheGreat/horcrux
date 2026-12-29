#!/bin/bash
# Clipboard only through the policy ask, END TO END with a REAL guest agent: two real domains (Debian guests running the real
# horcrux-guest-agent with Xvfb + xclip), a live WebRTC console session viewed by Chromium (web) and by the real native client
# (horcrux-console, headless), asks answered no/yes, a user who may not answer gets 403, and a domain-to-domain copy over the vsock
# broker. Privileged sibling container (like occlumency_connect_e2e.sh); nested KVM, not real hardware.
#
# Usage: clipboard_e2e.sh <horcrux-api> <horcrux-guest-agent (musl, static)> <horcrux-console (desktop client)>
# Env:   OCC_KEEP=1 keep the sibling; HX_RUN_TAG unique suffix; HX_REQUIRE_VSOCK=1 a host without /dev/vhost-vsock is a FAILURE;
#        OCC_OUT evidence directory (default /tmp/clipboard-e2e-out); OCC_IMG_CACHE guest image cache
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=$(readlink -f "${1:?usage: $0 <horcrux-api> <guest-agent> <horcrux-console>}")
AGENT=$(readlink -f "${2:?usage: $0 <horcrux-api> <guest-agent> <horcrux-console>}")
DESK=$(readlink -f "${3:?usage: $0 <horcrux-api> <guest-agent> <horcrux-console>}")
IMAGE=${HX_IMAGE:-catthehacker/ubuntu:act-26.04}
NAME="${HX_NAME_PREFIX:-horcrux}-clip-e2e-${HX_RUN_TAG:-$$}"
OUT=${OCC_OUT:-/tmp/clipboard-e2e-out}
mkdir -p "$OUT"
IMGDIR=${OCC_IMG_CACHE:-/var/tmp/occ-connect-img}
HOSTLOCK=occ-connect.lock   # the same lock as the connect e2e: vsock context ids and the broker's ports are host-wide
cleanup() {
  [ "${OCC_KEEP:-0}" = 1 ] || docker rm -f "$NAME" >/dev/null 2>&1 || true
  [ "${HAVE_LOCK:-0}" != 1 ] || docker run --rm -v /var/tmp:/vt "$IMAGE" rmdir "/vt/$HOSTLOCK" >/dev/null 2>&1 || true
}
trap cleanup EXIT
for i in $(seq 1 540); do
  if docker run --rm -v /var/tmp:/vt "$IMAGE" mkdir "/vt/$HOSTLOCK" 2>/dev/null; then HAVE_LOCK=1; break; fi
  docker run --rm -v /var/tmp:/vt "$IMAGE" sh -c "find /vt/$HOSTLOCK -maxdepth 0 -mmin +300 -exec rmdir {} +" >/dev/null 2>&1 || true
  sleep 20
done
[ "${HAVE_LOCK:-0}" = 1 ] || { echo "FAIL could not get the host lock for vsock tests in 3 hours"; exit 1; }
if ! docker run --rm --privileged -v /lib/modules:/lib/modules:ro "$IMAGE" sh -c 'modprobe vhost_vsock 2>/dev/null; test -e /dev/vhost-vsock'; then
  echo "NOTICE: this host has no /dev/vhost-vsock (module vhost_vsock): this test cannot run here"
  [ "${HX_REQUIRE_VSOCK:-0}" != 1 ] || { echo "FAIL HX_REQUIRE_VSOCK=1 and no vhost-vsock"; exit 1; }
  exit 0
fi
docker run --rm --privileged "$IMAGE" test -e /dev/kvm || echo "NOTICE: no /dev/kvm: the guests run under TCG (slow)"
mkdir -p "$IMGDIR" 2>/dev/null || true
docker run -d --name "$NAME" --privileged --memory "${CLIP_MEM:-6g}" --shm-size 512m -v /lib/modules:/lib/modules:ro \
  -v "$IMGDIR:/img" -e HX_RUN_TAG="${HX_RUN_TAG:-$$}" "$IMAGE" sleep 14400 >/dev/null
hx_sibling_apt_prep "$NAME"
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
  qemu-system-x86 qemu-utils qemu-system-modules-opengl iproute2 nftables curl python3 python3-venv libvirt0 libpam0g acl util-linux kmod procps socat ca-certificates \
  ffmpeg libxkbcommon0 libasound2t64 >/dev/null
python3 -m venv /tmp/pw && /tmp/pw/bin/pip install -q playwright && /tmp/pw/bin/playwright install --with-deps chromium >/dev/null 2>&1'
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$AGENT" "$NAME":/usr/local/bin/horcrux-guest-agent.musl
docker cp "$DESK" "$NAME":/usr/local/bin/horcrux-console
for f in clipboard_e2e.py hx_qga.py; do docker cp "$HERE/$f" "$NAME":/tmp/$f; done
docker cp "$HERE/../../ci/linux-test-image.py" "$NAME":/tmp/linux-test-image.py
docker exec "$NAME" bash -c 'modprobe vhost_vsock 2>/dev/null || true; ls -l /dev/kvm /dev/vhost-vsock 2>&1 | head'
PKGS="fdisk qemu-guest-agent python3 xclip xvfb x11-utils iproute2 procps util-linux"
docker exec -e HXL_PACKAGES="$PKGS" -e HXL_CACHE=/img "$NAME" bash -c '
  set -e
  key=$(printf %s "$HXL_PACKAGES" | sha256sum | cut -c1-12)
  if [ ! -s /img/clip-guest-$key.qcow2 ]; then
    python3 /tmp/linux-test-image.py /img/clip-guest-$key.qcow2
  fi
  ln -sf /img/clip-guest-$key.qcow2 /tmp/guest.qcow2'
set +e
docker exec -e OCC_OUT=/out "$NAME" bash -c 'mkdir -p /out; cd /tmp; /tmp/pw/bin/python -u /tmp/clipboard_e2e.py' 2>&1 | tee "$OUT/e2e.log"
rc=${PIPESTATUS[0]}
docker cp "$NAME":/out/. "$OUT"/ >/dev/null 2>&1 || true
if [ $rc -ne 0 ]; then
  echo "---- api.log (console, ask, clipboard lines)"; docker exec "$NAME" sh -c "grep -ai 'hxc\|ask\|clip\|gate' /tmp/iso/api.log | tail -60 | cut -c1-400" 2>/dev/null || true
  echo "---- policy audit"; docker exec "$NAME" sh -c 'tail -20 /var/log/horcrux/occlumency-policy.audit.jsonl' 2>/dev/null || true
  for f in $(docker exec "$NAME" sh -c 'ls /var/run/horcrux-vm-*.qemu.log 2>/dev/null'); do echo "---- $f"; docker exec "$NAME" tail -20 "$f" || true; done
fi
exit $rc
