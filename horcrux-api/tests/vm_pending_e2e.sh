#!/bin/bash
# Edit a RUNNING VM for real: the built horcrux-api runs in a throwaway privileged sibling container with real QEMU
# (KVM when the runner has it) and a real Debian cloud-image guest on a real bridge. vm_pending_e2e.py hot-plugs memory,
# CPUs, a disk and a network card into the running guest (the guest sees each), keeps a restart-only edit pending, and
# applies it at the next start. Nothing on the runner host is touched.
#
# Usage: horcrux-api/tests/vm_pending_e2e.sh <path-to-horcrux-api-binary> [image] [debian-cloud-image.qcow2]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image] [debian qcow2]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
DEB=${3:-}
HERE=$(cd "$(dirname "$0")" && pwd)
NAME="horcrux-pend-e2e-${HX_RUN_TAG:-$$}"
DEB_URL=${DEB_URL:-https://cloud.debian.org/images/cloud/trixie/latest/debian-13-genericcloud-amd64.qcow2}

cleanup() { [ "${KEEP:-0}" = 1 ] || docker rm -f "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT

DEV=(--device /dev/net/tun)
if [ -e /dev/kvm ] && [ "${HX_NO_KVM:-0}" != 1 ]; then DEV+=(--device /dev/kvm); echo "KVM: yes"; else echo "KVM: no (TCG)"; fi
docker run -d --name "$NAME" --hostname pendnode --privileged "${DEV[@]}" --memory "${HX_MEM:-5g}" "$IMAGE" sleep 7200 >/dev/null
hx_sibling_apt_prep "$NAME"
bash "$HERE/../../ci/sysctl-guard.sh" harden "$NAME"
docker exec "$NAME" mkdir -p /hx /var/lib/hx/images /var/lib/hx/vms
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$HERE/vm_pending_e2e.py" "$NAME":/hx/vm_pending_e2e.py
if [ -n "$DEB" ]; then docker cp "$DEB" "$NAME":/hx/debian.qcow2
else docker exec "$NAME" curl -sfL --retry 3 -o /hx/debian.qcow2 "$DEB_URL"; fi
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-utils iproute2 curl python3 libvirt0 dnsmasq-base genisoimage >/dev/null'
docker exec -i "$NAME" bash -c 'cat > /hx/env.sh' <<'EOS'
export HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/var/lib/hx
export HORCRUX_DATABASE_URL=sqlite:///var/lib/hx/horcrux.db HORCRUX_SSL_DIR=/var/lib/hx/ssl
export HORCRUX_VM_STORAGE=/var/lib/hx/vms ADMIN_PASSWORD=admin RUST_LOG=info
export RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=100000
EOS
# a bridge with DHCP for the guest (10.77.0.0/24, the node is .1)
docker exec "$NAME" bash -c 'ip link add hxbr0 type bridge && ip addr add 10.77.0.1/24 dev hxbr0 && ip link set hxbr0 up
  nohup dnsmasq --no-daemon --interface=hxbr0 --bind-interfaces --dhcp-range=10.77.0.100,10.77.0.150,12h --port=0 \
    --dhcp-leasefile=/tmp/dnsmasq.leases >/tmp/dnsmasq.log 2>&1 &'
docker exec "$NAME" bash -c '. /hx/env.sh; nohup horcrux-api >> /var/lib/hx/api.log 2>&1 &
  for i in $(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && exit 0; sleep 1; done
  echo "API did not start"; tail -50 /var/lib/hx/api.log; exit 1'
rc=0
docker exec "$NAME" python3 /hx/vm_pending_e2e.py || rc=$?
if [ $rc -ne 0 ]; then echo "---- api.log"; docker exec "$NAME" tail -120 /var/lib/hx/api.log || true; fi
exit $rc
