#!/bin/bash
# The manager API as the plain account `horcrux`, with the finished privilege families (VM start, network)
# done by the root helper `horcrux-helperd`. RED when one of those families needs root in the API again.
# Phase A (root API, only to create VM records and disks: that is the storage family, not done yet);
# Phase B: the API is restarted as `horcrux` with HORCRUX_HELPER=on, the VM directories belong to root.
# Usage: unprivileged_api_e2e.sh <horcrux-api binary> [image]   (horcrux-helperd must sit next to it, or HX_HELPERD_BIN)
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-unpriv-e2e-${HX_RUN_TAG:-$$}"
cleanup() { docker rm -f "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT
HELPERD=${HX_HELPERD_BIN:-$(dirname "$BIN")/horcrux-helperd}
RELAY=${HX_RELAY_BIN:-$(dirname "$BIN")/horcrux-relay}
[ -x "$HELPERD" ] || { echo "no horcrux-helperd at $HELPERD (cargo build -p horcrux-helper --bin horcrux-helperd)"; exit 1; }
docker run -d --name "$NAME" --memory 3g --shm-size 256m --privileged "$IMAGE" sleep 3000 >/dev/null
hx_sibling_apt_prep "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
docker cp "$HELPERD" "$NAME":/usr/local/bin/horcrux-helperd
[ -x "$RELAY" ] && docker cp "$RELAY" "$NAME":/usr/local/bin/horcrux-relay
docker cp "$(dirname "$0")/unprivileged_api_e2e.py" "$NAME":/tmp/unprivileged_api_e2e.py
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-utils iproute2 nftables curl python3 libvirt0 acl util-linux >/dev/null'
docker exec "$NAME" bash -c '
set -euo pipefail
mkdir -p /var/lib/horcrux/vms /var/lib/horcrux-data
cat > /tmp/api-env <<EOS
export HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/var/lib/horcrux-data
export HORCRUX_DATABASE_URL=sqlite:///var/lib/horcrux-data/horcrux.db HORCRUX_SSL_DIR=/var/lib/horcrux-data/ssl
export HORCRUX_VM_STORAGE=/var/lib/horcrux/vms ADMIN_PASSWORD=admin RUST_LOG=info
EOS
wait_api() { for i in $(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && return 0; sleep 1; done; echo "API did not start"; tail -50 /tmp/api.log; return 1; }

echo "== phase A: root API creates the VM records and disks"
ip link add isobr0 type bridge; ip link set isobr0 up
. /tmp/api-env
nohup horcrux-api > /tmp/api.log 2>&1 &
echo $! > /tmp/api.pid
wait_api
python3 /tmp/unprivileged_api_e2e.py prepare
kill $(cat /tmp/api.pid); for i in $(seq 1 50); do kill -0 $(cat /tmp/api.pid) 2>/dev/null || break; sleep 0.2; done

echo "== phase B: API as the plain account, helper as root"
useradd --system --no-create-home --home-dir /var/empty --shell /usr/sbin/nologin horcrux
chown -R horcrux:horcrux /var/lib/horcrux-data
# the VM directories belong to root and are closed to the API account (the helper refuses anything else)
chown -R root:root /var/lib/horcrux; chmod 755 /var/lib/horcrux /var/lib/horcrux/vms
mkdir -p /etc/horcrux/helper && chmod 755 /etc/horcrux /etc/horcrux/helper
printf "api_user = \"horcrux\"\n" > /etc/horcrux/helper/policy.toml; chmod 644 /etc/horcrux/helper/policy.toml
nohup horcrux-helperd > /tmp/helper.log 2>&1 &
echo $! > /tmp/helper.pid
for i in $(seq 1 50); do [ -S /run/horcrux-helper/helper.sock ] && break; sleep 0.2; done
[ -S /run/horcrux-helper/helper.sock ] || { echo "helper did not start"; cat /tmp/helper.log; exit 1; }
. /tmp/api-env
HORCRUX_HELPER=on HORCRUX_HELPER_SOCKET=/run/horcrux-helper/helper.sock \
  setpriv --reuid horcrux --regid horcrux --clear-groups --no-new-privs --inh-caps=-all --bounding-set=-all \
  nohup horcrux-api > /tmp/api.log 2>&1 &
echo $! > /tmp/api.pid
wait_api
python3 /tmp/unprivileged_api_e2e.py run || { echo "---- api.log"; tail -80 /tmp/api.log; echo "---- helper.log"; tail -40 /tmp/helper.log; ls -l /var/run/horcrux-vm-* /var/lib/horcrux/vms /var/lib/horcrux/vms/sidecars 2>&1 | head -40; getfacl /var/run/horcrux-vm-*.pid 2>&1 | head -12; ps -eo user,pid,args | grep "[q]emu" | cut -c1-200; for f in /var/run/horcrux-vm-*.qemu.log; do echo "---- $f"; tail -20 "$f"; done; exit 1; }
'
