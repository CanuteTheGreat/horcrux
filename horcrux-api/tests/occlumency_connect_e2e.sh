#!/bin/bash
# Occlumency policy <-> domains with REAL QEMU guests on REAL bridges (privileged sibling container with /dev/kvm and
# /dev/vhost-vsock): one domain list, no start without rules, the ask flow over AF_VSOCK, a file into the fixed folder, a link
# that opens in a real Firefox, a hostile guest on a real bridge, and what a compromised QEMU process can reach.
# Nested KVM, not real hardware.
#
# Usage: occlumency_connect_e2e.sh <horcrux-api binary> <horcrux-guest-agent (musl, static)> [horcrux CLI]
# Env:   OCC_KEEP=1  keep the sibling container for debugging (remove it by name afterwards)
#        HX_RUN_TAG   unique suffix for container names (default: pid)
#        HX_REQUIRE_VSOCK=1  a host without /dev/vhost-vsock is a FAILURE (CI), else a NOTICE and exit 0
#        OCC_OUT     where the evidence goes (default /tmp/occ-connect-out)
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
BIN=$(readlink -f "${1:?usage: $0 <horcrux-api> <guest-agent> [horcrux-cli]}")
AGENT=$(readlink -f "${2:?usage: $0 <horcrux-api> <guest-agent> [horcrux-cli]}")
CLI=${3:+$(readlink -f "$3")}
IMAGE=${HX_IMAGE:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-occ-conn-${HX_RUN_TAG:-$$}"
OUT=${OCC_OUT:-/tmp/occ-connect-out}
mkdir -p "$OUT"
# the guest image is the slow part and does not change between runs of one CI cache
IMGDIR=${OCC_IMG_CACHE:-/var/tmp/occ-connect-img}
HOSTLOCK=occ-connect.lock
cleanup() {
  [ "${OCC_KEEP:-0}" = 1 ] || docker rm -f "$NAME" >/dev/null 2>&1 || true
  [ "${HAVE_LOCK:-0}" != 1 ] || docker run --rm -v /var/tmp:/vt "$IMAGE" rmdir "/vt/$HOSTLOCK" >/dev/null 2>&1 || true
}
trap cleanup EXIT
# vsock context ids and the broker's ports (4100-4102) are host-wide, not per container: one run at a time per HOST. The lock is a
# directory in the HOST's /var/tmp (made through docker, since this script itself may run in a job container); one older than
# 5 hours is a dead run's and is taken over.
for i in $(seq 1 540); do
  if docker run --rm -v /var/tmp:/vt "$IMAGE" mkdir "/vt/$HOSTLOCK" 2>/dev/null; then HAVE_LOCK=1; break; fi
  docker run --rm -v /var/tmp:/vt "$IMAGE" sh -c "find /vt/$HOSTLOCK -maxdepth 0 -mmin +300 -exec rmdir {} +" >/dev/null 2>&1 || true
  sleep 20
done
[ "${HAVE_LOCK:-0}" = 1 ] || { echo "FAIL could not get the host lock for vsock tests in 3 hours"; exit 1; }
# the HOST's device, asked through a privileged container (a CI job container may not show the host's /dev entries)
if ! docker run --rm --privileged -v /lib/modules:/lib/modules:ro "$IMAGE" sh -c 'modprobe vhost_vsock 2>/dev/null; test -e /dev/vhost-vsock'; then
  echo "NOTICE: this host has no /dev/vhost-vsock (module vhost_vsock): the vsock parts cannot run here"
  [ "${HX_REQUIRE_VSOCK:-0}" != 1 ] || { echo "FAIL HX_REQUIRE_VSOCK=1 and no vhost-vsock"; exit 1; }
  exit 0
fi
docker run --rm --privileged "$IMAGE" test -e /dev/kvm || echo "NOTICE: no /dev/kvm: the guests run under TCG (slow)"
mkdir -p "$IMGDIR" 2>/dev/null || true
docker run -d --name "$NAME" --privileged --memory 7g --shm-size 512m -v /lib/modules:/lib/modules:ro \
  -v "$IMGDIR:/img" -e HX_RUN_TAG="${HX_RUN_TAG:-$$}" "$IMAGE" sleep 14400 >/dev/null
hx_sibling_apt_prep "$NAME"
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
  qemu-system-x86 qemu-utils qemu-system-modules-opengl iproute2 nftables curl python3 libvirt0 acl util-linux kmod procps socat ca-certificates >/dev/null'
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$AGENT" "$NAME":/usr/local/bin/horcrux-guest-agent.musl
[ -z "$CLI" ] || docker cp "$CLI" "$NAME":/usr/local/bin/horcrux
for f in occlumency_connect_e2e.py occ_guest_hostile.py hx_qga.py; do docker cp "$HERE/$f" "$NAME":/tmp/$f; done
docker cp "$HERE/../../ci/linux-test-image.py" "$NAME":/tmp/linux-test-image.py
docker exec "$NAME" bash -c 'modprobe vhost_vsock 2>/dev/null || true; ls -l /dev/kvm /dev/vhost-vsock /dev/vsock 2>&1 | head'
# the guest image: Debian's nocloud image + what the test needs (cached in $IMGDIR, keyed by the package list)
PKGS="fdisk qemu-guest-agent python3 xclip xvfb x11-utils xdotool firefox-esr iproute2 procps util-linux"
docker exec -e HXL_PACKAGES="$PKGS" -e HXL_CACHE=/img "$NAME" bash -c '
  set -e
  key=$(printf %s "$HXL_PACKAGES" | sha256sum | cut -c1-12)
  if [ ! -s /img/occ-guest-$key.qcow2 ]; then
    python3 /tmp/linux-test-image.py /img/occ-guest-$key.qcow2
  fi
  ln -sf /img/occ-guest-$key.qcow2 /tmp/guest.qcow2'
set +e
docker exec -e OCC_OUT=/out "$NAME" bash -c 'mkdir -p /out; cd /tmp; python3 -u /tmp/occlumency_connect_e2e.py' 2>&1 | tee "$OUT/e2e.log"
rc=${PIPESTATUS[0]}
docker cp "$NAME":/out/. "$OUT"/ >/dev/null 2>&1 || true
if [ $rc -ne 0 ]; then
  echo "---- api.log (tail)"; docker exec "$NAME" tail -60 /tmp/iso/api.log 2>/dev/null || true
  for f in $(docker exec "$NAME" sh -c 'ls /var/run/horcrux-vm-*.qemu.log 2>/dev/null'); do echo "---- $f"; docker exec "$NAME" tail -20 "$f" || true; done
fi
exit $rc
