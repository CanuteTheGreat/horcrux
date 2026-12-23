#!/bin/bash
# Default Windows 11 install from `os_type: windows11` alone: the built horcrux-api runs in a throwaway privileged
# sibling with real QEMU + KVM, OVMF/Secure Boot and swtpm, a DHCP bridge, and a real Windows 11 ISO (the CI cache
# volume, read only) with the virtio-win disc. Windows Setup must see the disk and the network card with no extra
# driver. Needs /dev/kvm, a Windows 11 ISO + virtio-win.iso (docker volume hxc-win-iso), ~6 GiB of memory, 40-90 min.
#
# Usage: horcrux-api/tests/win_install_e2e.sh <path-to-horcrux-api-binary> [image] [workdir]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image] [workdir]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
WORK=${3:-/var/lib/agent-work/hx-win-os-type}
HERE=$(cd "$(dirname "$0")" && pwd)
NAME="horcrux-winos-e2e-${HX_RUN_TAG:-$$}"
ISO_VOL=${HX_WIN_ISO_VOLUME:-hxc-win-iso}
[ -e /dev/kvm ] || { echo "no /dev/kvm: a Windows 11 install needs KVM"; exit 2; }
mkdir -p "$WORK/shots"
cleanup() { [ "${KEEP:-0}" = 1 ] || docker rm -f "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT
docker run -d --name "$NAME" --hostname winnode --privileged --device /dev/net/tun --device /dev/kvm \
  --memory "${HX_MEM:-8g}" -v "$ISO_VOL":/iso:ro -v "$WORK":/hx/win "$IMAGE" sleep 14400 >/dev/null
hx_sibling_apt_prep "$NAME"
bash "$HERE/../../ci/sysctl-guard.sh" harden "$NAME"
docker exec "$NAME" mkdir -p /hx /var/lib/hx/images /var/lib/hx/vms
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$HERE/vm_pending_e2e.py" "$NAME":/hx/vm_pending_e2e.py
docker cp "$HERE/win_install_e2e.py" "$NAME":/hx/win_install_e2e.py
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-utils ovmf swtpm iproute2 curl python3 libvirt0 dnsmasq-base genisoimage >/dev/null'
# the ISO library: the cached ISOs bind-mounted read only (a symlink out of the library is refused), never copied or changed
docker exec "$NAME" bash -c 'for f in win11-eval.iso virtio-win.iso; do touch /var/lib/hx/images/$f; mount --bind /iso/$f /var/lib/hx/images/$f; done'
docker exec -i "$NAME" bash -c 'cat > /hx/env.sh' <<'EOS'
export HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/var/lib/hx
export HORCRUX_DATABASE_URL=sqlite:///var/lib/hx/horcrux.db HORCRUX_SSL_DIR=/var/lib/hx/ssl
export HORCRUX_VM_STORAGE=/hx/win/vms ADMIN_PASSWORD=admin RUST_LOG=info
export RATE_LIMIT_MAX_REQUESTS=100000 AUTH_RATE_LIMIT_MAX_REQUESTS=100000
EOS
docker exec "$NAME" bash -c 'mkdir -p /hx/win/vms; rmdir /var/lib/hx/vms; ln -s /hx/win/vms /var/lib/hx/vms
  ip link add hxbr0 type bridge && ip addr add 10.77.0.1/24 dev hxbr0 && ip link set hxbr0 up
  nohup dnsmasq --no-daemon --interface=hxbr0 --bind-interfaces --dhcp-range=10.77.0.100,10.77.0.150,12h --port=0 \
    --dhcp-leasefile=/tmp/dnsmasq.leases >/tmp/dnsmasq.log 2>&1 &'
docker exec "$NAME" bash -c '. /hx/env.sh; nohup horcrux-api >> /var/lib/hx/api.log 2>&1 &
  for i in $(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && exit 0; sleep 1; done
  echo "API did not start"; tail -50 /var/lib/hx/api.log; exit 1'
rc=0
docker exec -e HX_SHOTS=/hx/win/shots "$NAME" python3 /hx/win_install_e2e.py || rc=$?
if [ $rc -ne 0 ]; then echo "---- api.log"; docker exec "$NAME" tail -80 /var/lib/hx/api.log || true; fi
exit $rc
