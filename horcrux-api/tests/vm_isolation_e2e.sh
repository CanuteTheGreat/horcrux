#!/bin/bash
# Unprivileged, sandboxed QEMU end to end, for real QEMU (TCG) in a throwaway
# privileged sibling container (loop devices and tap devices are needed):
# every VM must run as its own non-root account under seccomp, and each
# feature (disks, UEFI, TPM, NIC, consoles, snapshots, save/restore,
# hot-plug, ...) must still work. Usage: vm_isolation_e2e.sh <horcrux-api binary> [image]
set -euo pipefail
. "$(dirname "${BASH_SOURCE[0]}")/sibling-apt.sh"
BIN=${1:?usage: $0 <horcrux-api binary> [image]}
IMAGE=${2:-catthehacker/ubuntu:act-26.04}
NAME="horcrux-iso-e2e-${HX_RUN_TAG:-$$}"
cleanup() { docker exec "$NAME" bash -c 'for l in $(losetup -j /tmp/iso/blk.img -O NAME -n 2>/dev/null); do losetup -d $l; done' >/dev/null 2>&1 || true; docker rm -f "$NAME" >/dev/null 2>&1 || true; }
trap cleanup EXIT
docker run -d --name "$NAME" --memory 3g --shm-size 256m --privileged "$IMAGE" sleep 3000 >/dev/null
hx_sibling_apt_prep "$NAME"
docker cp "$BIN" "$NAME":/usr/local/bin/horcrux-api
# the unprivileged console relay (its own process, own account), next to the API binary unless HX_RELAY_BIN says otherwise
RELAY=${HX_RELAY_BIN:-$(dirname "$BIN")/horcrux-relay}
[ -x "$RELAY" ] || { echo "no horcrux-relay binary at $RELAY (cargo build -p horcrux-relay)"; exit 1; }
docker cp "$RELAY" "$NAME":/usr/local/bin/horcrux-relay
docker cp "$(dirname "$0")/vm_isolation_e2e.py" "$NAME":/tmp/vm_isolation_e2e.py
docker exec "$NAME" bash -c 'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
  qemu-system-x86 qemu-utils iproute2 curl python3 libvirt0 acl util-linux ovmf swtpm swtpm-tools >/dev/null'
docker exec "$NAME" bash -c '
set -euo pipefail
mkdir -p /tmp/iso && cd /tmp/iso
cat > /tmp/iso/start-api.sh <<EOS
HORCRUX_HOST=127.0.0.1 HORCRUX_PORT=8006 HORCRUX_HTTP_REDIRECT_PORT=0 HORCRUX_DATA_DIR=/tmp/iso \\
HORCRUX_DATABASE_URL=sqlite:///tmp/iso/horcrux.db HORCRUX_SSL_DIR=/tmp/iso/ssl \\
HORCRUX_VM_STORAGE=/tmp/iso/vms ADMIN_PASSWORD=admin RUST_LOG=info \\
  nohup horcrux-api >> /tmp/iso/api.log 2>&1 &
echo \$! > /tmp/iso/api.pid
for i in \$(seq 1 60); do curl -skf https://127.0.0.1:8006/api/health >/dev/null && exit 0; sleep 1; done
echo "API did not start"; tail -50 /tmp/iso/api.log; exit 1
EOS
# consoles go through the relay: its own account, started before the API like the init systems do
useradd --system --no-create-home --home-dir /var/empty --shell /usr/sbin/nologin horcrux-relay
mkdir -p /run/horcrux-relay && chown horcrux-relay:horcrux-relay /run/horcrux-relay && chmod 700 /run/horcrux-relay
setpriv --reuid horcrux-relay --regid horcrux-relay --clear-groups --no-new-privs \
  /usr/local/bin/horcrux-relay --socket /run/horcrux-relay/relay.sock > /tmp/iso/relay.log 2>&1 &
echo $! > /tmp/iso/relay.pid
for i in $(seq 1 50); do [ -S /run/horcrux-relay/relay.sock ] && break; sleep 0.2; done
bash /tmp/iso/start-api.sh
python3 /tmp/vm_isolation_e2e.py || { echo "---- api.log"; tail -80 /tmp/iso/api.log; echo "---- relay.log"; tail -30 /tmp/iso/relay.log; for f in /var/run/horcrux-vm-*.qemu.log; do echo "---- $f"; tail -20 "$f"; done; dmesg 2>/dev/null | grep -i "audit.*SECCOMP" | tail -5; exit 1; }
'
