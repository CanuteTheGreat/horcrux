#!/bin/bash
# Guest PCI layout end to end: Horcrux VMs with pci_layout proxmox-q35 and
# proxmox-i440fx, started through the HTTP API with real QEMU (TCG) and real
# taps, must give the guest the same PCI tree as the command line Proxmox VE
# runs for the same VM (bridges, bus numbers, virtio card slots), read from
# QEMU with QMP query-pci; the default Horcrux layout must differ. Runs the
# built horcrux-api in a throwaway sibling container with CAP_NET_ADMIN and
# /dev/net/tun (its own network namespace; nothing on the runner is touched).
# Usage: horcrux-api/tests/pci_layout_e2e.sh <path-to-horcrux-api-binary> [image]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-pcil-e2e-${HX_RUN_TAG:-$$}"

cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT

docker run -d --name "$NAME" --cap-add NET_ADMIN --device /dev/net/tun --memory 2g "$IMAGE" sleep 1800 >/dev/null
hx_sibling_apt_prep "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$(dirname "$0")/pci_layout_e2e.py" "$NAME":/tmp/pci_layout_e2e.py
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-utils iproute2 curl python3 libvirt0 >/dev/null'

docker exec "$NAME" bash -c '
set -euo pipefail
mkdir -p /tmp/pl && cd /tmp/pl
HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_DATA_DIR=/tmp/pl \
HORCRUX_DATABASE_URL=sqlite:///tmp/pl/horcrux.db HORCRUX_SSL_DIR=/tmp/pl/ssl \
HORCRUX_VM_STORAGE=/tmp/pl/vms ADMIN_PASSWORD=admin RUST_LOG=info \
  nohup horcrux-api >> /tmp/pl/api.log 2>&1 &
for i in $(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && break; sleep 1; done
curl -skf https://127.0.0.1:8006/api/health >/dev/null || { echo "API did not start"; tail -50 /tmp/pl/api.log; exit 1; }
python3 /tmp/pci_layout_e2e.py || { echo "---- api.log"; tail -80 /tmp/pl/api.log; exit 1; }
'
